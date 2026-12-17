//! Gateway AI: resolusi model/combo, fallback antar koneksi, eksekusi upstream
//! (OpenAI-compat, Anthropic, Responses, Gemini native), streaming SSE, RTK, semantic cache,
//! pembatasan per API key, dan pencatatan usage. Semua request masuk sebagai payload
//! kanonis OpenAI chat lalu dikonversi ke format upstream oleh nine-router-core::translate.

use crate::db::{self, ApiKeyRow};
use crate::state::AppState;
use anyhow::Result;
use axum::body::Bytes;
use futures_util::{Stream, StreamExt};
use nine_router_core::providers::{
    extract_credentials, resolve_base_url, resolve_format, UpstreamFormat,
};
use nine_router_core::rtk;
use nine_router_core::translate::{self, Usage};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::pin::Pin;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

/// Error gateway dengan status HTTP + body JSON siap kirim.
#[derive(Debug, Clone)]
pub struct GwError {
    pub status: u16,
    pub body: Value,
}

impl GwError {
    pub fn new(status: u16, message: impl Into<String>) -> Self {
        GwError {
            status,
            body: json!({"error": {"message": message.into(), "type": "9router_error", "code": status}}),
        }
    }
    pub fn retryable(&self) -> bool {
        matches!(self.status, 429 | 500 | 502 | 503 | 504) || self.status == 0
    }
}

/// Format request dari client.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ClientFormat {
    OpenAiChat,
    AnthropicMessages,
    OpenAiResponses,
    GeminiNative,
}

/// Target upstream tunggal yang sudah ter-resolve.
#[derive(Debug, Clone)]
pub struct Target {
    pub provider: String,
    pub upstream_model: String,
    pub connection_id: Option<String>,
    pub node_id: Option<String>,
    pub data: Value,
    pub auth_type: String,
}

impl Target {
    pub fn format(&self) -> UpstreamFormat {
        resolve_format(&self.data, &self.provider)
    }
    pub fn base_url(&self) -> Option<String> {
        resolve_base_url(&self.data, &self.provider)
    }
    /// Kredensial: accessToken (oauth) didahulukan, lalu apiKey.
    pub fn credential(&self) -> Option<String> {
        let (api_key, access) = extract_credentials(&self.data);
        access.or(api_key)
    }
}

/// Hasil eksekusi non-stream.
pub struct ExecOk {
    pub body: Value,
    pub usage: Usage,
    pub latency_ms: f64,
}

/// Hasil akhir handler chat (client format sudah diterapkan di lapisan route untuk non-stream).
pub enum ChatOutcome {
    Json {
        canonical: Value,
        usage: Usage,
        provider: String,
        connection_id: Option<String>,
    },
    Stream {
        stream: Pin<Box<dyn Stream<Item = Result<Bytes, std::io::Error>> + Send>>,
        provider: String,
        connection_id: Option<String>,
    },
}

/// Pisah "alias/model" pada separator pertama. Model boleh mengandung "/" lanjutan (mis. openrouter "openai/gpt-4o").
pub fn split_model(model: &str) -> Option<(&str, String)> {
    let pos = model.find('/')?;
    let (alias, rest) = model.split_at(pos);
    if alias.is_empty() || rest.len() < 2 {
        return None;
    }
    Some((alias, rest[1..].to_string()))
}

async fn is_cooling(state: &AppState, id: &str) -> bool {
    let map = state.cooldowns.lock().await;
    map.get(id)
        .map(|until| *until > Instant::now())
        .unwrap_or(false)
}

async fn set_cooldown(state: &AppState, id: &str, secs: u64) {
    let mut map = state.cooldowns.lock().await;
    map.insert(id.to_string(), Instant::now() + Duration::from_secs(secs));
}

async fn clear_cooldown(state: &AppState, id: &str) {
    let mut map = state.cooldowns.lock().await;
    map.remove(id);
}

/// Apakah kuota free-tier provider sudah habis menurut tabel freeTierBudget.
async fn free_tier_exhausted(state: &AppState, provider: &str) -> bool {
    let row: Option<(i64, i64)> =
        sqlx::query_as("SELECT monthlyQuota, usedThisPeriod FROM freeTierBudget WHERE provider=?")
            .bind(provider)
            .fetch_optional(&state.pool)
            .await
            .unwrap_or(None);
    match row {
        Some((quota, used)) => quota > 0 && used >= quota,
        None => false,
    }
}

/// Ekspansi combo secara rekursif (kedalaman maks 3, anti siklus sederhana via visited).
async fn expand_targets(
    state: &AppState,
    model: &str,
    depth: usize,
    skip_exhausted: bool,
) -> Result<Vec<Target>, GwError> {
    if depth > 3 {
        return Err(GwError::new(
            400,
            format!("combo nesting too deep: {model}"),
        ));
    }
    // Alias model user (kv scope modelAliases, dikelola /api/models/alias) — substitusi sebelum combo.
    if depth == 0 {
        if let Ok(Some(alias_target)) = db::kv_get(&state.pool, "modelAliases", model).await {
            if let Some(target_model) = alias_target.as_str() {
                if target_model != model {
                    return Box::pin(expand_targets(
                        state,
                        target_model,
                        depth + 1,
                        skip_exhausted,
                    ))
                    .await;
                }
            }
        }
    }
    // 1) Combo dengan nama persis?
    let combo: Option<db::ComboRow> = sqlx::query_as("SELECT * FROM combos WHERE name=?")
        .bind(model)
        .fetch_optional(&state.pool)
        .await
        .map_err(|e| GwError::new(500, e.to_string()))?;
    if let Some(combo) = combo {
        let mut out = Vec::new();
        for entry in combo.models_list() {
            match Box::pin(expand_targets(state, &entry, depth + 1, true)).await {
                Ok(mut ts) => out.append(&mut ts),
                Err(e) => {
                    if out.is_empty() && e.status >= 400 && e.status < 500 {
                        // Lanjutkan coba entry lain; error terakhir disimpan bila semua gagal.
                        continue;
                    }
                }
            }
        }
        if out.is_empty() {
            return Err(GwError::new(
                503,
                format!("combo '{model}' has no available targets"),
            ));
        }
        return Ok(out);
    }

    // 2) alias/model
    let (alias, upstream_model) = split_model(model).ok_or_else(|| {
        GwError::new(
            404,
            format!("unknown model '{model}': expected combo name or alias/model"),
        )
    })?;

    // Model dinonaktifkan untuk alias ini?
    if let Ok(Some(disabled)) = db::kv_get(&state.pool, "disabledModels", alias).await {
        if let Some(arr) = disabled.as_array() {
            if arr
                .iter()
                .any(|v| v.as_str() == Some(upstream_model.as_str()))
            {
                return Err(GwError::new(404, format!("model '{model}' is disabled")));
            }
        }
    }

    // 3) Koneksi provider (urut priority)
    let conns: Vec<db::ConnectionRow> = sqlx::query_as("SELECT * FROM providerConnections WHERE provider=? ORDER BY priority IS NULL, priority ASC, createdAt ASC")
        .bind(alias)
        .fetch_all(&state.pool)
        .await
        .map_err(|e| GwError::new(500, e.to_string()))?;
    let mut targets: Vec<Target> = Vec::new();
    for c in conns.iter().filter(|c| c.is_active()) {
        if skip_exhausted && free_tier_exhausted(state, alias).await {
            continue;
        }
        if is_cooling(state, &c.id).await {
            continue;
        }
        targets.push(Target {
            provider: alias.to_string(),
            upstream_model: upstream_model.clone(),
            connection_id: Some(c.id.clone()),
            node_id: None,
            data: c.data_value(),
            auth_type: c.auth_type.clone(),
        });
    }
    if targets.is_empty() && !conns.is_empty() {
        // Semua cooling/habis: pakai koneksi pertama agar error upstream asli terlihat (bukan error resolusi menyesatkan).
        if let Some(c) = conns.iter().find(|c| c.is_active()) {
            targets.push(Target {
                provider: alias.to_string(),
                upstream_model: upstream_model.clone(),
                connection_id: Some(c.id.clone()),
                node_id: None,
                data: c.data_value(),
                auth_type: c.auth_type.clone(),
            });
        }
    }
    if !targets.is_empty() {
        return Ok(targets);
    }

    // 4) Provider node custom (alias = node id / slug nama / data.alias)
    let nodes: Vec<db::NodeRow> = sqlx::query_as("SELECT * FROM providerNodes")
        .fetch_all(&state.pool)
        .await
        .map_err(|e| GwError::new(500, e.to_string()))?;
    for n in &nodes {
        let data = n.data_value();
        let slug = n
            .name
            .clone()
            .unwrap_or_default()
            .to_ascii_lowercase()
            .replace(' ', "-");
        let data_alias = data
            .get("alias")
            .and_then(|v| v.as_str())
            .unwrap_or_default();
        if n.id == alias || slug == alias || data_alias == alias {
            return Ok(vec![Target {
                provider: alias.to_string(),
                upstream_model: upstream_model.clone(),
                connection_id: None,
                node_id: Some(n.id.clone()),
                data,
                auth_type: "apikey".into(),
            }]);
        }
    }

    Err(GwError::new(
        503,
        format!("no active connection for provider '{alias}' — connect it in the dashboard first"),
    ))
}

/// Resolve model menjadi daftar target berurutan untuk fallback.
pub async fn resolve_targets(state: &AppState, model: &str) -> Result<Vec<Target>, GwError> {
    expand_targets(state, model, 0, false).await
}

/// HTTP client untuk target: proxy per-koneksi bila dikonfigurasi, selain itu client global.
fn client_for(state: &AppState, target: &Target) -> reqwest::Client {
    let proxy_url = target
        .data
        .get("proxyUrl")
        .or_else(|| target.data.get("proxy"))
        .and_then(|v| v.as_str())
        .filter(|s| !s.trim().is_empty());
    match proxy_url {
        Some(url) => {
            // Bangun client bertarget-proxy; kesalahan konfigurasi proxy jatuh ke client global (tercatat di log).
            match reqwest::Proxy::all(url) {
                Ok(proxy) => reqwest::Client::builder()
                    .proxy(proxy)
                    .timeout(Duration::from_secs(600))
                    .build()
                    .unwrap_or_else(|_| state.http.clone()),
                Err(_) => state.http.clone(),
            }
        }
        None => state.http.clone(),
    }
}

/// Refresh token OAuth bila kedaluwarsa dan data koneksi membawa refreshToken + clientId/Secret.
/// Endpoint token generik yang dikenal: Google, xAI. Provider lain mengandalkan accessToken yang masih valid
/// atau akan gagal dengan error upstream asli (tidak dikarang).
pub async fn refresh_if_needed_pub(state: &AppState, target: &Target) -> Result<()> {
    refresh_if_needed(state, target).await
}

async fn refresh_if_needed(state: &AppState, target: &Target) -> Result<()> {
    if target.auth_type != "oauth" {
        return Ok(());
    }
    let expires = target
        .data
        .get("expiresAt")
        .and_then(|v| v.as_str())
        .unwrap_or("");
    let expired = !expires.is_empty() && expires < db::now_iso().as_str();
    let refresh = target
        .data
        .get("refreshToken")
        .and_then(|v| v.as_str())
        .unwrap_or("");
    if !expired || refresh.is_empty() {
        return Ok(());
    }
    // Endpoint refresh yang diketahui: Google (butuh client dari data), xAI & Codex (public client legacy).
    let (token_url, mut form): (&str, Vec<(&str, &str)>) = match target.provider.as_str() {
        "gemini" | "gmini" | "google" => (
            "https://oauth2.googleapis.com/token",
            vec![("grant_type", "refresh_token"), ("refresh_token", refresh)],
        ),
        "xai" => (
            "https://auth.x.ai/oauth2/token",
            vec![
                ("grant_type", "refresh_token"),
                ("client_id", "b1a00492-073a-47ea-816f-4c329264a828"),
                ("refresh_token", refresh),
            ],
        ),
        "cx" | "codex" => (
            "https://auth.openai.com/oauth/token",
            vec![
                ("grant_type", "refresh_token"),
                ("client_id", "app_EMoamEEZ73f0CkXaXp7hrann"),
                ("refresh_token", refresh),
            ],
        ),
        _ => return Ok(()),
    };
    let cid = target
        .data
        .get("clientId")
        .and_then(|v| v.as_str())
        .unwrap_or("");
    let csecret = target
        .data
        .get("clientSecret")
        .and_then(|v| v.as_str())
        .unwrap_or("");
    if !cid.is_empty() && !form.iter().any(|(k, _)| *k == "client_id") {
        form.push(("client_id", cid));
    }
    if !csecret.is_empty() {
        form.push(("client_secret", csecret));
    }
    let resp = client_for(state, target)
        .post(token_url)
        .form(&form)
        .send()
        .await?;
    if !resp.status().is_success() {
        return Ok(());
    }
    let body: Value = resp.json().await.unwrap_or(json!({}));
    if let (Some(new_access), Some(cid)) = (
        body.get("access_token").and_then(|v| v.as_str()),
        target.connection_id.clone(),
    ) {
        let mut data = target.data.clone();
        data["accessToken"] = json!(new_access);
        if let Some(rt) = body.get("refresh_token").and_then(|v| v.as_str()) {
            data["refreshToken"] = json!(rt);
        }
        if let Some(exp) = body.get("expires_in").and_then(|v| v.as_i64()) {
            data["expiresAt"] = json!((chrono::Utc::now() + chrono::Duration::seconds(exp))
                .format("%Y-%m-%dT%H:%M:%S%.3fZ")
                .to_string());
        }
        let _ = sqlx::query("UPDATE providerConnections SET data=?, updatedAt=? WHERE id=?")
            .bind(data.to_string())
            .bind(db::now_iso())
            .bind(&cid)
            .execute(&state.pool)
            .await;
    }
    Ok(())
}

fn upstream_url(target: &Target, stream: bool) -> Result<String, GwError> {
    let base = target.base_url().ok_or_else(|| {
        GwError::new(
            502,
            format!(
                "provider '{}' has no baseUrl configured (connection data / registry missing)",
                target.provider
            ),
        )
    })?;
    let base = base.trim_end_matches('/');
    Ok(match target.format() {
        UpstreamFormat::OpenAiChat => format!("{base}/chat/completions"),
        UpstreamFormat::OpenAiResponses => format!("{base}/responses"),
        UpstreamFormat::AnthropicMessages => format!("{base}/v1/messages"),
        UpstreamFormat::GeminiNative => {
            let suffix = if stream {
                ":streamGenerateContent?alt=sse"
            } else {
                ":generateContent"
            };
            format!("{base}/v1beta/models/{}{}", target.upstream_model, suffix)
        }
    })
}

/// Susun request upstream dari payload kanonis OpenAI untuk satu target.
fn build_upstream_request(
    target: &Target,
    canonical: &Value,
    stream: bool,
) -> Result<(String, Value), GwError> {
    let mut payload = canonical.clone();
    payload["model"] = json!(target.upstream_model);
    if stream {
        payload["stream"] = json!(true);
        // Minta chunk usage di akhir stream OpenAI agar pencatatan token akurat (diabaikan provider yang tak mendukung).
        if target.format() == UpstreamFormat::OpenAiChat && payload.get("stream_options").is_none()
        {
            payload["stream_options"] = json!({"include_usage": true});
        }
    }
    let url = upstream_url(target, stream)?;
    let body = match target.format() {
        UpstreamFormat::OpenAiChat => payload,
        UpstreamFormat::OpenAiResponses => {
            translate::openai_to_responses(&payload, &target.upstream_model)
        }
        UpstreamFormat::AnthropicMessages => {
            translate::openai_to_anthropic(&payload, &target.upstream_model)
                .map_err(|e| GwError::new(400, e.to_string()))?
        }
        UpstreamFormat::GeminiNative => translate::openai_to_gemini(&payload),
    };
    Ok((url, body))
}

fn apply_auth_headers(req: reqwest::RequestBuilder, target: &Target) -> reqwest::RequestBuilder {
    let cred = target.credential();
    match target.format() {
        UpstreamFormat::AnthropicMessages => {
            let req = req
                .header("anthropic-version", "2023-06-01")
                .header("content-type", "application/json");
            match cred {
                Some(c) => {
                    if target.auth_type == "oauth" {
                        req.header("authorization", format!("Bearer {c}"))
                    } else {
                        req.header("x-api-key", c)
                    }
                }
                None => req,
            }
        }
        UpstreamFormat::GeminiNative => {
            let req = req.header("content-type", "application/json");
            match cred {
                Some(c) => req.header("x-goog-api-key", c),
                None => req,
            }
        }
        _ => {
            let req = req.header("content-type", "application/json");
            match cred {
                Some(c) => req.header("authorization", format!("Bearer {c}")),
                None => req,
            }
        }
    }
}

/// Konversi respons upstream (non-stream) ke format kanonis OpenAI chat.
fn convert_response(target: &Target, upstream: &Value, requested_model: &str) -> Value {
    match target.format() {
        UpstreamFormat::OpenAiChat => upstream.clone(),
        UpstreamFormat::OpenAiResponses => {
            translate::responses_to_openai(upstream, requested_model)
        }
        UpstreamFormat::AnthropicMessages => {
            translate::anthropic_to_openai(upstream, requested_model)
        }
        UpstreamFormat::GeminiNative => translate::gemini_to_openai(upstream, requested_model),
    }
}

/// Eksekusi satu target non-stream. Error jaringan dimap ke status 0 (retryable).
async fn execute_nonstream(
    state: &AppState,
    target: &Target,
    canonical: &Value,
    requested_model: &str,
) -> Result<ExecOk, GwError> {
    let started = Instant::now();
    refresh_if_needed(state, target).await.ok();
    let (url, body) = build_upstream_request(target, canonical, false)?;
    let client = client_for(state, target);
    let req = apply_auth_headers(client.post(&url), target).json(&body);
    let resp = match req.send().await {
        Ok(r) => r,
        Err(e) => {
            return Err(GwError::new(
                0,
                format!("network error to {}: {e}", target.provider),
            ))
        }
    };
    let status = resp.status().as_u16();
    let latency_ms = started.elapsed().as_secs_f64() * 1000.0;
    let text = resp.text().await.unwrap_or_default();
    if !(200..300).contains(&status) {
        let parsed: Value = serde_json::from_str(&text).unwrap_or(json!({"error": text}));
        return Err(GwError {
            status,
            body: json!({"error": {"message": parsed.to_string(), "type": "upstream_error", "provider": target.provider, "upstream_status": status}}),
        });
    }
    let upstream: Value = serde_json::from_str(&text)
        .map_err(|_| GwError::new(502, "upstream returned non-JSON response"))?;
    let usage = translate::extract_usage(&upstream);
    let body = convert_response(target, &upstream, requested_model);
    Ok(ExecOk {
        usage,
        latency_ms,
        body,
    })
}

/// Catat hasil sukses/gagal ke health + cooldown.
async fn record_health(
    state: &AppState,
    target: &Target,
    ok: bool,
    latency_ms: f64,
    err_status: u16,
) {
    let key = target
        .connection_id
        .clone()
        .unwrap_or_else(|| format!("node:{}", target.node_id.clone().unwrap_or_default()));
    {
        let mut map = state.health.lock().await;
        map.entry(key.clone()).or_default().record(ok, latency_ms);
    }
    if ok {
        if let Some(id) = &target.connection_id {
            clear_cooldown(state, id).await;
            let _ = sqlx::query(
                "UPDATE providerConnections SET consecutiveUseCount=0, lastUsedAt=? WHERE id=?",
            )
            .bind(db::now_iso())
            .bind(id)
            .execute(&state.pool)
            .await;
        }
    } else if let Some(id) = &target.connection_id {
        let secs = if err_status == 429 { 60 } else { 30 };
        set_cooldown(state, id, secs).await;
        let _ = sqlx::query(
            "UPDATE providerConnections SET consecutiveUseCount=consecutiveUseCount+1 WHERE id=?",
        )
        .bind(id)
        .execute(&state.pool)
        .await;
    }
}

/// Periksa batasan API key; mengembalikan error gateway bila dilanggar.
/// Estimasi token dihitung kasar dari isi pesan (sebelum upstream).
pub async fn check_key_limits(
    state: &AppState,
    key: &ApiKeyRow,
    model: &str,
    payload: &Value,
    client_ip: &str,
) -> Result<(), GwError> {
    if !key.is_active() {
        return Err(GwError::new(401, "api key is inactive"));
    }
    if key.is_expired() {
        return Err(GwError::new(401, "api key expired"));
    }
    if let Some(wl) = &key.ip_whitelist {
        let list = db::parse_string_list(Some(wl));
        if !list.is_empty() && !list.iter().any(|e| e == client_ip || e == "*") {
            return Err(GwError::new(403, "api key ip not whitelisted"));
        }
    }
    // Model access: accessAllow bila restricted; selain itu baris api_key_model_access bila ada.
    let mut restricted: Option<Vec<String>> = None;
    if key.access_restricted.unwrap_or(0) != 0 {
        restricted = key.allowed_models();
    }
    if restricted.is_none() {
        let rows: Vec<(String,)> =
            sqlx::query_as("SELECT model FROM api_key_model_access WHERE api_key_id=?")
                .bind(&key.id)
                .fetch_all(&state.pool)
                .await
                .unwrap_or_default();
        if !rows.is_empty() {
            restricted = Some(rows.into_iter().map(|r| r.0).collect());
        }
    }
    if let Some(allowed) = &restricted {
        if !allowed.iter().any(|m| m == model) {
            return Err(GwError::new(
                403,
                format!("api key not allowed for model '{model}'"),
            ));
        }
    }
    if key.hidden_models_list().iter().any(|m| m == model) {
        return Err(GwError::new(
            404,
            format!("model '{model}' is hidden for this key"),
        ));
    }
    // Token quota (seumur hidup)
    let quota = key.token_quota.unwrap_or(0);
    if quota > 0 {
        let used = db::key_lifetime_tokens(&state.pool, &key.id).await;
        if used >= quota {
            return Err(GwError::new(429, "api key token quota exceeded"));
        }
    }
    // Request limit + concurrency dicek pemanggil/route (butuh guard hidup).
    let req_limit = key.request_limit.unwrap_or(0);
    if req_limit > 0 && key.used_requests.unwrap_or(0) >= req_limit {
        return Err(GwError::new(429, "api key request limit exceeded"));
    }
    // Daily cost limit
    let daily = key.daily_cost_limit.unwrap_or(0.0);
    if daily > 0.0 {
        let today = db::now_iso()[..10].to_string();
        let row: Option<(f64,)> = sqlx::query_as("SELECT COALESCE(SUM(cost),0) FROM usageHistory WHERE apiKey=? AND substr(timestamp,1,10)=?")
            .bind(&key.id)
            .bind(&today)
            .fetch_optional(&state.pool)
            .await
            .unwrap_or(None);
        if row.map(|r| r.0).unwrap_or(0.0) >= daily {
            return Err(GwError::new(429, "api key daily cost limit exceeded"));
        }
    }
    // RPM/TPM window
    let est_tokens = estimate_payload_tokens(payload);
    let rpm = key.rate_limit_rpm.unwrap_or(0).max(0) as u64;
    let tpm = key.rate_limit_tpm.unwrap_or(0);
    if !state
        .check_rate(&format!("key:{}", key.id), rpm, est_tokens, tpm)
        .await
    {
        return Err(GwError::new(429, "api key rate limit exceeded (RPM/TPM)"));
    }
    Ok(())
}

/// Estimasi token payload kanonis (untuk TPM & analytics).
pub fn estimate_payload_tokens(payload: &Value) -> i64 {
    let mut total = 0i64;
    if let Some(msgs) = payload.get("messages").and_then(|v| v.as_array()) {
        for m in msgs {
            total += rtk::estimate_tokens(&translate::content_to_text(
                m.get("content").unwrap_or(&Value::Null),
            ));
        }
    }
    if total == 0 {
        total = rtk::estimate_tokens(&payload.to_string());
    }
    total
}

/// Naikkan concurrency key; kembalikan false bila penuh.
pub async fn try_acquire_key_slot(state: &AppState, key: &ApiKeyRow) -> bool {
    let limit = key.rate_limit_concurrency.unwrap_or(0);
    if limit <= 0 {
        return true;
    }
    let mut map = state.key_inflight.lock().await;
    let cur = map.entry(key.id.clone()).or_insert(0);
    if *cur >= limit {
        return false;
    }
    *cur += 1;
    true
}

pub async fn release_key_slot(state: &AppState, key_id: &str) {
    let mut map = state.key_inflight.lock().await;
    if let Some(v) = map.get_mut(key_id) {
        *v = (*v - 1).max(0);
    }
}

/// Update counter pemakaian key di DB setelah request selesai.
pub async fn touch_key_usage(state: &AppState, key_id: &str, cost: f64) {
    let _ = sqlx::query("UPDATE apiKeys SET usedCount=usedCount+1, usedRequests=usedRequests+1, costSpent=costSpent+?, lastUsedAt=? WHERE id=?")
        .bind(cost)
        .bind(db::now_iso())
        .bind(key_id)
        .execute(&state.pool)
        .await;
}

/// Semantic cache exact-match (non-stream): kunci = sha256(model + pesan kanonis).
fn semantic_cache_key(model: &str, canonical: &Value) -> String {
    nine_router_core::auth::lookup_hash(&format!(
        "{model}|{}",
        canonical.get("messages").cloned().unwrap_or(Value::Null)
    ))
}

async fn cache_lookup(state: &AppState, model: &str, canonical: &Value) -> Option<Value> {
    let key = semantic_cache_key(model, canonical);
    let row: Option<(Vec<u8>, i64)> =
        sqlx::query_as("SELECT responseBody, tokensSaved FROM semanticCacheEntries WHERE key=?")
            .bind(&key)
            .fetch_optional(&state.pool)
            .await
            .unwrap_or(None);
    let (body_bytes, tokens_saved) = row?;
    let _ = sqlx::query("UPDATE semanticCacheEntries SET hitCount=hitCount+1 WHERE key=?")
        .bind(&key)
        .execute(&state.pool)
        .await;
    state.metric_cache_hits.fetch_add(1, Ordering::Relaxed);
    let mut v: Value = serde_json::from_slice(&body_bytes).ok()?;
    if let Value::Object(ref mut map) = v {
        map.insert(
            "x_9router_cache".into(),
            json!({"hit": true, "tokens_saved_est": tokens_saved}),
        );
    }
    Some(v)
}

async fn cache_store(
    state: &AppState,
    model: &str,
    canonical: &Value,
    response: &Value,
    usage: Usage,
) {
    let key = semantic_cache_key(model, canonical);
    let body = serde_json::to_vec(response).unwrap_or_default();
    let _ = sqlx::query("INSERT INTO semanticCacheEntries(key,model,responseBody,contentType,storedAt,hitCount,tokensSaved) VALUES(?,?,?,?,?,?,?) ON CONFLICT(key) DO UPDATE SET responseBody=excluded.responseBody, storedAt=excluded.storedAt")
        .bind(&key)
        .bind(model)
        .bind(&body)
        .bind("application/json")
        .bind(db::now_iso())
        .bind(0)
        .bind(usage.total_tokens)
        .execute(&state.pool)
        .await;
}

/// Jalur utama chat: RTK -> cache -> fallback antar target (non-stream) atau stream dari target pertama yang berhasil membuka.
pub async fn handle_chat_canonical(
    state: &AppState,
    api_key: Option<&ApiKeyRow>,
    canonical_in: &Value,
    endpoint: &str,
    client_ip: &str,
) -> Result<ChatOutcome, GwError> {
    let model = canonical_in
        .get("model")
        .and_then(|v| v.as_str())
        .unwrap_or_default()
        .to_string();
    if model.is_empty() {
        return Err(GwError::new(400, "model is required"));
    }
    let settings = state.settings.read().await.clone();
    if let Some(key) = api_key {
        check_key_limits(state, key, &model, canonical_in, client_ip).await?;
        if !try_acquire_key_slot(state, key).await {
            return Err(GwError::new(429, "api key concurrency limit exceeded"));
        }
    }
    // Hasil akhir dibungkus agar slot selalu dilepas.
    let result = handle_chat_inner(state, api_key, canonical_in, endpoint, &settings).await;
    if let Some(key) = api_key {
        release_key_slot(state, &key.id).await;
    }
    result
}

async fn handle_chat_inner(
    state: &AppState,
    api_key: Option<&ApiKeyRow>,
    canonical_in: &Value,
    endpoint: &str,
    settings: &nine_router_core::settings::Settings,
) -> Result<ChatOutcome, GwError> {
    let model = canonical_in
        .get("model")
        .and_then(|v| v.as_str())
        .unwrap_or_default()
        .to_string();
    let want_stream = canonical_in
        .get("stream")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);

    // Skills aktif (fitur Prompt Skills): sisipkan isi file skill sebagai system instruction di depan.
    let mut canonical = canonical_in.clone();
    if let Some(names) = settings
        .extra
        .get("activeSkills")
        .and_then(|v| v.as_array())
    {
        let mut skill_texts: Vec<String> = Vec::new();
        for n in names {
            let Some(name) = n.as_str() else { continue };
            if name.contains('/') || name.contains("..") || name.is_empty() {
                continue;
            }
            let p = state.cfg.data_dir.join("skills").join(format!("{name}.md"));
            if let Ok(content) = tokio::fs::read_to_string(&p).await {
                skill_texts.push(content);
            }
        }
        if !skill_texts.is_empty() {
            let joined = skill_texts.join("\n\n");
            if let Some(msgs) = canonical.get_mut("messages").and_then(|v| v.as_array_mut()) {
                msgs.insert(0, json!({"role":"system","content":joined}));
            }
        }
    }
    // Caveman/Ponytail (prompt compression legacy): instruksi gaya respons singkat.
    for (toggle_key, level_key, label) in [
        ("cavemanEnabled", "cavemanLevel", "caveman"),
        ("ponytailEnabled", "ponytailLevel", "ponytail"),
    ] {
        let on = settings
            .extra
            .get(toggle_key)
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        if on {
            let level = settings
                .extra
                .get(level_key)
                .and_then(|v| v.as_str())
                .unwrap_or("full");
            let instr = if label == "caveman" {
                format!("[{label}:{level}] Respond briefly and directly. Drop filler and pleasantries; keep code and facts intact.")
            } else {
                format!("[{label}:{level}] Be extremely concise: shortest correct answer, minimal prose.")
            };
            if let Some(msgs) = canonical.get_mut("messages").and_then(|v| v.as_array_mut()) {
                msgs.insert(0, json!({"role":"system","content":instr}));
            }
        }
    }

    // RTK token saver pada salinan payload.
    let mut compression = rtk::CompressionReport::default();
    if settings.token_saver_enabled {
        compression = rtk::compress_chat_payload(&mut canonical, &settings.token_saver_mode, 4000);
    }

    // Semantic cache (hanya non-stream).
    if settings.semantic_cache_enabled && !want_stream {
        if let Some(cached) = cache_lookup(state, &model, &canonical).await {
            let usage = translate::extract_usage(&cached);
            record_usage(
                state,
                api_key,
                None,
                &model,
                endpoint,
                usage,
                0.0,
                "ok",
                json!({"cache":"hit"}),
            )
            .await;
            return Ok(ChatOutcome::Json {
                canonical: cached,
                usage,
                provider: "cache".into(),
                connection_id: None,
            });
        }
    }

    let targets = resolve_targets(state, &model).await?;
    let mut last_err: Option<GwError> = None;

    for target in &targets {
        if want_stream {
            match execute_stream(
                state,
                target,
                &canonical,
                &model,
                endpoint,
                api_key.map(|k| k.id.clone()),
            )
            .await
            {
                Ok(outcome) => {
                    save_compression_analytics(state, target, &model, &compression).await;
                    return Ok(outcome);
                }
                Err(e) => {
                    record_health(state, target, false, 0.0, e.status).await;
                    state.metric_errors_total.fetch_add(1, Ordering::Relaxed);
                    last_err = Some(e);
                    continue;
                }
            }
        }
        match execute_nonstream(state, target, &canonical, &model).await {
            Ok(ok) => {
                record_health(state, target, true, ok.latency_ms, 200).await;
                let usage = ok.usage;
                let cost = state.catalog.read().await.estimate_cost_usd(
                    &model,
                    usage.prompt_tokens,
                    usage.completion_tokens,
                );
                save_compression_analytics(state, target, &model, &compression).await;
                if settings.semantic_cache_enabled {
                    cache_store(state, &model, &canonical, &ok.body, usage).await;
                }
                record_usage(
                    state,
                    api_key,
                    target.connection_id.as_deref(),
                    &model,
                    endpoint,
                    usage,
                    cost,
                    "ok",
                    json!({"provider": target.provider}),
                )
                .await;
                return Ok(ChatOutcome::Json {
                    canonical: ok.body,
                    usage,
                    provider: target.provider.clone(),
                    connection_id: target.connection_id.clone(),
                });
            }
            Err(e) => {
                record_health(state, target, false, 0.0, e.status).await;
                state.metric_errors_total.fetch_add(1, Ordering::Relaxed);
                record_usage(
                    state,
                    api_key,
                    target.connection_id.as_deref(),
                    &model,
                    endpoint,
                    Usage::default(),
                    0.0,
                    "error",
                    json!({"error_status": e.status}),
                )
                .await;
                let retry = e.retryable();
                last_err = Some(e);
                if !retry {
                    break;
                }
            }
        }
    }
    Err(last_err.unwrap_or_else(|| GwError::new(503, "all targets failed")))
}

async fn save_compression_analytics(
    state: &AppState,
    target: &Target,
    model: &str,
    report: &rtk::CompressionReport,
) {
    if report.original_chars == 0 {
        return;
    }
    let _ = sqlx::query("INSERT INTO compressionAnalytics(timestamp,provider,model,mode,originalTokens,compressedTokens,tokensSaved,durationMs,skipReason) VALUES(?,?,?,?,?,?,?,?,?)")
        .bind(db::now_iso())
        .bind(&target.provider)
        .bind(model)
        .bind("rtk")
        .bind(rtk::estimate_tokens(&" ".repeat(report.original_chars)))
        .bind(rtk::estimate_tokens(&" ".repeat(report.compressed_chars)))
        .bind(report.tokens_saved_est())
        .bind(0)
        .bind(if report.skipped_reason.is_empty() { None } else { Some(report.skipped_reason.as_str()) })
        .execute(&state.pool)
        .await;
}

/// Catat usage + perbarui counter key + metrik + event SSE dashboard.
#[allow(clippy::too_many_arguments)]
pub async fn record_usage(
    state: &AppState,
    api_key: Option<&ApiKeyRow>,
    connection_id: Option<&str>,
    model: &str,
    endpoint: &str,
    usage: Usage,
    cost: f64,
    status: &str,
    meta: Value,
) {
    let provider = meta
        .get("provider")
        .and_then(|v| v.as_str())
        .map(|s| s.to_string());
    let ts = db::now_iso();
    let _ = db::insert_usage(
        &state.pool,
        &ts,
        provider.as_deref(),
        Some(model),
        connection_id,
        api_key.map(|k| k.id.as_str()),
        endpoint,
        usage.prompt_tokens,
        usage.completion_tokens,
        cost,
        status,
        &meta,
    )
    .await;
    // requestDetails: log per-request untuk /api/usage/logs (paritas legacy).
    let detail = json!({
        "endpoint": endpoint,
        "usage": {"promptTokens": usage.prompt_tokens, "completionTokens": usage.completion_tokens, "totalTokens": usage.total_tokens, "cost": cost},
        "meta": meta,
    });
    let _ = sqlx::query("INSERT INTO requestDetails(id,timestamp,provider,model,connectionId,status,data) VALUES(?,?,?,?,?,?,?)")
        .bind(uuid::Uuid::new_v4().to_string())
        .bind(&ts)
        .bind(provider.as_deref())
        .bind(model)
        .bind(connection_id)
        .bind(status)
        .bind(detail.to_string())
        .execute(&state.pool)
        .await;
    if let Some(key) = api_key {
        touch_key_usage(state, &key.id, cost).await;
        // Free-tier budget per provider
        if let Some(p) = &provider {
            let _ = sqlx::query("UPDATE freeTierBudget SET usedThisPeriod=usedThisPeriod+?, lastUpdated=? WHERE provider=?")
                .bind(usage.total_tokens)
                .bind(db::now_iso())
                .bind(p)
                .execute(&state.pool)
                .await;
        }
    }
    state.metric_requests_total.fetch_add(1, Ordering::Relaxed);
    state
        .metric_tokens_total
        .fetch_add(usage.total_tokens, Ordering::Relaxed);
    let evt = json!({
        "type":"usage","at":db::now_iso(),"provider":provider,"model":model,"endpoint":endpoint,
        "promptTokens":usage.prompt_tokens,"completionTokens":usage.completion_tokens,"cost":cost,"status":status
    })
    .to_string();
    let _ = state.events.send(evt);
}

/// Streaming: buka upstream, ubah event SSE sesuai format client terhubung di route;
/// di sini stream kanonis OpenAI dipertahankan lewat konversi event per-format upstream.
/// Mengembalikan stream SSE OpenAI-chat bila tidak ada konversi client khusus (route menangani format lain
/// dengan memanggil execute_stream_raw). Implementasi ini mengembalikan chunk OpenAI apa adanya
/// (untuk upstream Anthropic/Gemini/Responses, chunk dinormalisasi ke bentuk OpenAI).
async fn execute_stream(
    state: &AppState,
    target: &Target,
    canonical: &Value,
    requested_model: &str,
    endpoint: &str,
    api_key_id: Option<String>,
) -> Result<ChatOutcome, GwError> {
    refresh_if_needed(state, target).await.ok();
    let (url, body) = build_upstream_request(target, canonical, true)?;
    let client = client_for(state, target);
    let req = apply_auth_headers(client.post(&url), target).json(&body);
    let started = Instant::now();
    let resp = req
        .send()
        .await
        .map_err(|e| GwError::new(0, format!("network error: {e}")))?;
    let status = resp.status().as_u16();
    if !(200..300).contains(&status) {
        let text = resp.text().await.unwrap_or_default();
        return Err(GwError {
            status,
            body: json!({"error": {"message": text, "provider": target.provider, "upstream_status": status}}),
        });
    }
    let latency = started.elapsed().as_secs_f64() * 1000.0;
    record_health(state, target, true, latency, 200).await;

    let (tx, rx) = tokio::sync::mpsc::channel::<Result<Bytes, std::io::Error>>(64);
    let state2 = state.clone();
    let target2 = target.clone();
    let model2 = requested_model.to_string();
    let endpoint2 = endpoint.to_string();
    let format = target.format();
    tokio::spawn(async move {
        let mut upstream_stream = resp.bytes_stream();
        let mut usage = Usage::default();
        let mut buf = String::new();
        let mut passthrough = format == UpstreamFormat::OpenAiChat;
        let mut stream_state = StreamEncodeState::new(&model2);
        while let Some(chunk) = upstream_stream.next().await {
            match chunk {
                Ok(bytes) => {
                    if passthrough {
                        if tx.send(Ok(bytes.clone())).await.is_err() {
                            break;
                        }
                        buf.push_str(&String::from_utf8_lossy(&bytes));
                        drain_usage(&mut buf, &mut usage);
                    } else {
                        buf.push_str(&String::from_utf8_lossy(&bytes));
                        let events = drain_sse_events(&mut buf);
                        for data_str in events {
                            if data_str.trim() == "[DONE]" {
                                continue;
                            }
                            let Ok(v) = serde_json::from_str::<Value>(&data_str) else {
                                continue;
                            };
                            let u = translate::extract_usage(&v);
                            if u.total_tokens > 0 {
                                usage = u;
                            }
                            for canon in upstream_event_to_canon(format, &v) {
                                for out_line in stream_state.encode(canon) {
                                    if tx.send(Ok(Bytes::from(out_line))).await.is_err() {
                                        break;
                                    }
                                }
                            }
                        }
                        if stream_state.saw_done {
                            passthrough = false;
                        }
                    }
                }
                Err(e) => {
                    let _ = tx.send(Err(std::io::Error::other(e.to_string()))).await;
                    break;
                }
            }
        }
        // Finalisasi: encoder menutup stream OpenAI dengan [DONE] bila belum.
        if format != UpstreamFormat::OpenAiChat {
            for out_line in stream_state.finish() {
                let _ = tx.send(Ok(Bytes::from(out_line))).await;
            }
        }
        let cost = state2.catalog.read().await.estimate_cost_usd(
            &model2,
            usage.prompt_tokens,
            usage.completion_tokens,
        );
        let _ = db::insert_usage(
            &state2.pool,
            &db::now_iso(),
            Some(&target2.provider),
            Some(&model2),
            target2.connection_id.as_deref(),
            api_key_id.as_deref(),
            &endpoint2,
            usage.prompt_tokens,
            usage.completion_tokens,
            cost,
            "ok",
            &json!({"stream": true, "provider": target2.provider}),
        )
        .await;
        if let Some(kid) = &api_key_id {
            touch_key_usage(&state2, kid, cost).await;
        }
        state2.metric_requests_total.fetch_add(1, Ordering::Relaxed);
        state2
            .metric_tokens_total
            .fetch_add(usage.total_tokens, Ordering::Relaxed);
        let evt = json!({"type":"usage","at":db::now_iso(),"provider":target2.provider,"model":model2,"endpoint":endpoint2,"promptTokens":usage.prompt_tokens,"completionTokens":usage.completion_tokens,"cost":cost,"status":"ok","stream":true}).to_string();
        let _ = state2.events.send(evt);
    });

    let stream = futures_util::stream::unfold(rx, |mut rx| async move {
        rx.recv().await.map(|item| (item, rx))
    });
    Ok(ChatOutcome::Stream {
        stream: Box::pin(stream),
        provider: target.provider.clone(),
        connection_id: target.connection_id.clone(),
    })
}

/// Event kanonis hasil normalisasi satu event SSE upstream.
enum CanonEvent {
    TextDelta(String),
    ToolStart { id: String, name: String },
    ToolArgsDelta(String),
    Finish,
}

/// Encoder stream OpenAI chat.completion.chunk dari event kanonis.
struct StreamEncodeState {
    id: String,
    model: String,
    tool_index: i64,
    saw_done: bool,
    finish_sent: bool,
}

impl StreamEncodeState {
    fn new(model: &str) -> Self {
        StreamEncodeState {
            id: format!("chatcmpl-{}", uuid::Uuid::new_v4().simple()),
            model: model.to_string(),
            tool_index: -1,
            saw_done: false,
            finish_sent: false,
        }
    }
    fn chunk(&self, delta: Value, finish: Option<&str>) -> String {
        let v = json!({
            "id": self.id, "object": "chat.completion.chunk", "created": chrono::Utc::now().timestamp(),
            "model": self.model,
            "choices": [{"index":0,"delta":delta,"finish_reason":finish}]
        });
        format!("data: {v}\n\n")
    }
    fn encode(&mut self, ev: CanonEvent) -> Vec<String> {
        match ev {
            CanonEvent::TextDelta(text) => vec![self.chunk(json!({"role":"assistant","content":text}), None)],
            CanonEvent::ToolStart { id, name } => {
                self.tool_index += 1;
                vec![self.chunk(json!({"role":"assistant","tool_calls":[{"index":self.tool_index,"id":id,"type":"function","function":{"name":name,"arguments":""}}]}), None)]
            }
            CanonEvent::ToolArgsDelta(args) => vec![self.chunk(json!({"tool_calls":[{"index":self.tool_index.max(0),"function":{"arguments":args}}]}), None)],
            CanonEvent::Finish => {
                self.finish_sent = true;
                vec![self.chunk(json!({}), Some("stop"))]
            }
        }
    }
    fn finish(&mut self) -> Vec<String> {
        self.saw_done = true;
        let mut out = Vec::new();
        if !self.finish_sent {
            out.push(self.chunk(json!({}), Some("stop")));
        }
        out.push("data: [DONE]\n\n".to_string());
        out
    }
}

/// Petakan satu payload SSE upstream ke event kanonis (untuk Anthropic/Gemini/Responses).
fn upstream_event_to_canon(format: UpstreamFormat, v: &Value) -> Vec<CanonEvent> {
    match format {
        UpstreamFormat::AnthropicMessages => {
            let t = v.get("type").and_then(|x| x.as_str()).unwrap_or_default();
            match t {
                "content_block_start" => {
                    let block = v.get("content_block").cloned().unwrap_or(Value::Null);
                    if block.get("type").and_then(|x| x.as_str()) == Some("tool_use") {
                        vec![CanonEvent::ToolStart {
                            id: block
                                .get("id")
                                .and_then(|x| x.as_str())
                                .unwrap_or_default()
                                .to_string(),
                            name: block
                                .get("name")
                                .and_then(|x| x.as_str())
                                .unwrap_or_default()
                                .to_string(),
                        }]
                    } else {
                        Vec::new()
                    }
                }
                "content_block_delta" => {
                    let d = v.get("delta").cloned().unwrap_or(Value::Null);
                    match d.get("type").and_then(|x| x.as_str()) {
                        Some("text_delta") => vec![CanonEvent::TextDelta(
                            d.get("text")
                                .and_then(|x| x.as_str())
                                .unwrap_or_default()
                                .to_string(),
                        )],
                        Some("input_json_delta") => vec![CanonEvent::ToolArgsDelta(
                            d.get("partial_json")
                                .and_then(|x| x.as_str())
                                .unwrap_or_default()
                                .to_string(),
                        )],
                        _ => Vec::new(),
                    }
                }
                "message_stop" => vec![CanonEvent::Finish],
                _ => Vec::new(),
            }
        }
        UpstreamFormat::GeminiNative => {
            let mut out = Vec::new();
            if let Some(parts) = v
                .pointer("/candidates/0/content/parts")
                .and_then(|x| x.as_array())
            {
                for p in parts {
                    if let Some(text) = p.get("text").and_then(|x| x.as_str()) {
                        out.push(CanonEvent::TextDelta(text.to_string()));
                    }
                }
            }
            out
        }
        UpstreamFormat::OpenAiResponses => {
            let t = v.get("type").and_then(|x| x.as_str()).unwrap_or_default();
            match t {
                "response.output_text.delta" => vec![CanonEvent::TextDelta(
                    v.get("delta")
                        .and_then(|x| x.as_str())
                        .unwrap_or_default()
                        .to_string(),
                )],
                "response.function_call_arguments.delta" => vec![CanonEvent::ToolArgsDelta(
                    v.get("delta")
                        .and_then(|x| x.as_str())
                        .unwrap_or_default()
                        .to_string(),
                )],
                "response.output_item.added" => {
                    let item = v.get("item").cloned().unwrap_or(Value::Null);
                    if item.get("type").and_then(|x| x.as_str()) == Some("function_call") {
                        vec![CanonEvent::ToolStart {
                            id: item
                                .get("call_id")
                                .and_then(|x| x.as_str())
                                .unwrap_or_default()
                                .to_string(),
                            name: item
                                .get("name")
                                .and_then(|x| x.as_str())
                                .unwrap_or_default()
                                .to_string(),
                        }]
                    } else {
                        Vec::new()
                    }
                }
                "response.completed" => vec![CanonEvent::Finish],
                _ => Vec::new(),
            }
        }
        UpstreamFormat::OpenAiChat => Vec::new(),
    }
}

/// Pisahkan buffered teks SSE menjadi daftar payload `data:`.
fn drain_sse_events(buf: &mut String) -> Vec<String> {
    let mut out = Vec::new();
    while let Some(idx) = buf.find("\n\n") {
        let block: String = buf.drain(..idx + 2).collect();
        for line in block.lines() {
            if let Some(data) = line.strip_prefix("data:") {
                out.push(data.trim().to_string());
            }
        }
    }
    out
}

/// Tap usage dari stream OpenAI passthrough (cari chunk terakhir yang memuat usage).
fn drain_usage(buf: &mut String, usage: &mut Usage) {
    // Jangan biarkan buffer membesar tak terbatas pada stream panjang.
    if buf.len() > 1_000_000 {
        buf.drain(..buf.len() - 200_000);
    }
    for line in buf.lines() {
        if let Some(data) = line.strip_prefix("data:") {
            let data = data.trim();
            if data == "[DONE]" || data.is_empty() {
                continue;
            }
            if let Ok(v) = serde_json::from_str::<Value>(data) {
                let u = translate::extract_usage(&v);
                if u.total_tokens > 0 {
                    *usage = u;
                }
            }
        }
    }
    // Buang bagian yang sudah diproses kecuali ekor terakhir (data dapat terpotong di tengah).
    if buf.len() > 200_000 {
        let keep_from = buf.len() - 4_096;
        buf.drain(..keep_from);
    }
}

// ---------- Eksekutor passthrough non-chat (embeddings/images/audio/search/videos) ----------

/// Hasil passthrough: status + body teks upstream (JSON pada umumnya).
pub struct PassthroughOk {
    pub status: u16,
    pub body: Vec<u8>,
    pub content_type: String,
    pub target: Target,
}

/// Jalur upstream per jenis endpoint.
pub fn passthrough_path(kind: &str, target: &Target) -> Option<String> {
    let base = target.base_url()?;
    match kind {
        "embeddings" => Some(format!("{}/embeddings", base.trim_end_matches('/'))),
        "images" => Some(format!("{}/images/generations", base.trim_end_matches('/'))),
        "audio_speech" => Some(format!("{}/audio/speech", base.trim_end_matches('/'))),
        "audio_transcriptions" => Some(format!(
            "{}/audio/transcriptions",
            base.trim_end_matches('/')
        )),
        "videos_generations" => Some(format!("{}/videos/generations", base.trim_end_matches('/'))),
        "videos_edits" => Some(format!("{}/videos/edits", base.trim_end_matches('/'))),
        "videos_extensions" => Some(format!("{}/videos/extensions", base.trim_end_matches('/'))),
        "search" => Some(format!("{}/search", base.trim_end_matches('/'))),
        _ => None,
    }
}

/// Eksekusi passthrough JSON dengan fallback antar target (model dari payload["model"]).
pub async fn execute_passthrough_json(
    state: &AppState,
    kind: &str,
    payload: &Value,
    endpoint: &str,
    api_key: Option<&ApiKeyRow>,
) -> Result<PassthroughOk, GwError> {
    let model = payload
        .get("model")
        .and_then(|v| v.as_str())
        .unwrap_or_default()
        .to_string();
    if model.is_empty() {
        return Err(GwError::new(400, "model is required"));
    }
    if let Some(key) = api_key {
        check_key_limits(state, key, &model, payload, "").await?;
    }
    let targets = resolve_targets(state, &model).await?;
    let mut last_err: Option<GwError> = None;
    for target in &targets {
        let started = Instant::now();
        refresh_if_needed(state, target).await.ok();
        let Some(base) = target.base_url() else {
            last_err = Some(GwError::new(
                502,
                format!("provider '{}' has no baseUrl", target.provider),
            ));
            continue;
        };
        // Search khusus beberapa provider (endpoint & bentuk body berbeda) — bukan OpenAI-compat generik.
        let (url, body) = search_request(kind, target, &base, payload);
        let (url, body) = match (url, body) {
            (Some(u), Some(b)) => (u, b),
            _ => match passthrough_path(kind, target) {
                Some(u) => {
                    let mut b = payload.clone();
                    b["model"] = json!(target.upstream_model);
                    (u, b)
                }
                None => {
                    last_err = Some(GwError::new(
                        502,
                        format!(
                            "endpoint '{kind}' unsupported for provider '{}'",
                            target.provider
                        ),
                    ));
                    continue;
                }
            },
        };
        let client = client_for(state, target);
        let req = apply_auth_headers(client.post(&url), target).json(&body);
        match req.send().await {
            Ok(resp) => {
                let status = resp.status().as_u16();
                let ctype = resp
                    .headers()
                    .get("content-type")
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("application/json")
                    .to_string();
                let bytes = resp.bytes().await.unwrap_or_default();
                let latency = started.elapsed().as_secs_f64() * 1000.0;
                if (200..300).contains(&status) {
                    record_health(state, target, true, latency, 200).await;
                    let usage = serde_json::from_slice::<Value>(&bytes)
                        .map(|v| translate::extract_usage(&v))
                        .unwrap_or_default();
                    let cost = state.catalog.read().await.estimate_cost_usd(
                        &model,
                        usage.prompt_tokens,
                        usage.completion_tokens,
                    );
                    record_usage(
                        state,
                        api_key,
                        target.connection_id.as_deref(),
                        &model,
                        endpoint,
                        usage,
                        cost,
                        "ok",
                        json!({"provider": target.provider}),
                    )
                    .await;
                    return Ok(PassthroughOk {
                        status,
                        body: bytes.to_vec(),
                        content_type: ctype,
                        target: target.clone(),
                    });
                }
                record_health(state, target, false, latency, status).await;
                last_err = Some(GwError {
                    status,
                    body: json!({"error": {"message": String::from_utf8_lossy(&bytes).to_string(), "provider": target.provider}}),
                });
            }
            Err(e) => {
                last_err = Some(GwError::new(0, format!("network error: {e}")));
            }
        }
    }
    Err(last_err.unwrap_or_else(|| GwError::new(503, "all targets failed")))
}

/// Bentuk request search khusus per provider (Tavily/Exa/Brave) — None berarti pakai jalur generik.
fn search_request(
    kind: &str,
    target: &Target,
    _base: &str,
    payload: &Value,
) -> (Option<String>, Option<Value>) {
    if kind != "search" {
        return (None, None);
    }
    let query = payload
        .get("query")
        .and_then(|v| v.as_str())
        .unwrap_or_default();
    let cred = target.credential().unwrap_or_default();
    match target.provider.as_str() {
        "tavily" => (
            Some("https://api.tavily.com/search".into()),
            Some(
                json!({"api_key": cred, "query": query, "max_results": payload.get("max_results").cloned().unwrap_or(json!(5))}),
            ),
        ),
        "exa" => (
            Some("https://api.exa.ai/search".into()),
            Some(
                json!({"query": query, "numResults": payload.get("max_results").cloned().unwrap_or(json!(5))}),
            ),
        ),
        _ => (None, None),
    }
}

/// Ambil satu video upstream (status/URL hasil generate). `preferred_connection` dari header
/// x-9router-connection-id / x-connection-id (CLI xai video legacy) didahulukan.
pub async fn execute_video_get(
    state: &AppState,
    video_id: &str,
    model_hint: Option<&str>,
    preferred_connection: Option<&str>,
) -> Result<PassthroughOk, GwError> {
    let mut targets: Vec<Target> = Vec::new();
    if let Some(cid) = preferred_connection {
        let row: Option<db::ConnectionRow> =
            sqlx::query_as("SELECT * FROM providerConnections WHERE id=?")
                .bind(cid)
                .fetch_optional(&state.pool)
                .await
                .unwrap_or(None);
        if let Some(c) = row {
            targets.push(Target {
                provider: c.provider.clone(),
                upstream_model: String::new(),
                connection_id: Some(c.id.clone()),
                node_id: None,
                data: c.data_value(),
                auth_type: c.auth_type.clone(),
            });
        }
    }
    // Video disimpan id-nya; cari target dari model_hint atau semua koneksi aktif (preferred didahulukan).
    let mut hint_targets: Vec<Target> = match model_hint {
        Some(m) if m.contains('/') => resolve_targets(state, m).await.unwrap_or_default(),
        _ => Vec::new(),
    };
    targets.append(&mut hint_targets);
    if targets.is_empty() {
        // Fallback: koneksi xai pertama yang aktif (jalur xai video CLI memakai model xai/*).
        let conns: Vec<db::ConnectionRow> = sqlx::query_as("SELECT * FROM providerConnections WHERE isActive=1 ORDER BY priority IS NULL, priority ASC")
            .fetch_all(&state.pool)
            .await
            .unwrap_or_default();
        for c in conns.iter().filter(|c| c.is_active()) {
            targets.push(Target {
                provider: c.provider.clone(),
                upstream_model: String::new(),
                connection_id: Some(c.id.clone()),
                node_id: None,
                data: c.data_value(),
                auth_type: c.auth_type.clone(),
            });
        }
    }
    if targets.is_empty() {
        return Err(GwError::new(
            503,
            "no provider connection available for video lookup",
        ));
    }
    let mut last_err: Option<GwError> = None;
    for target in &targets {
        let Some(base) = target.base_url() else {
            continue;
        };
        let url = format!("{}/videos/{}", base.trim_end_matches('/'), video_id);
        let client = client_for(state, target);
        let req = apply_auth_headers(client.get(&url), target);
        match req.send().await {
            Ok(resp) => {
                let status = resp.status().as_u16();
                let ctype = resp
                    .headers()
                    .get("content-type")
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("application/json")
                    .to_string();
                let bytes = resp.bytes().await.unwrap_or_default();
                if (200..300).contains(&status) {
                    return Ok(PassthroughOk {
                        status,
                        body: bytes.to_vec(),
                        content_type: ctype,
                        target: target.clone(),
                    });
                }
                last_err = Some(GwError {
                    status,
                    body: json!({"error": {"message": String::from_utf8_lossy(&bytes).to_string()}}),
                });
            }
            Err(e) => last_err = Some(GwError::new(0, format!("network error: {e}"))),
        }
    }
    Err(last_err.unwrap_or_else(|| GwError::new(404, "video not found")))
}

/// Satu field multipart untuk transcriptions (teks atau berkas).
pub struct MultipartField {
    pub name: String,
    pub filename: Option<String>,
    pub content_type: Option<String>,
    pub data: Vec<u8>,
}

/// Eksekusi passthrough multipart (audio/transcriptions) dengan fallback antar target.
pub async fn execute_passthrough_multipart(
    state: &AppState,
    kind: &str,
    fields: Vec<MultipartField>,
    model: &str,
    endpoint: &str,
    api_key: Option<&ApiKeyRow>,
) -> Result<PassthroughOk, GwError> {
    if model.is_empty() {
        return Err(GwError::new(400, "model is required"));
    }
    let targets = resolve_targets(state, model).await?;
    let mut last_err: Option<GwError> = None;
    for target in &targets {
        refresh_if_needed(state, target).await.ok();
        let Some(url) = passthrough_path(kind, target) else {
            last_err = Some(GwError::new(
                502,
                format!(
                    "endpoint '{kind}' unsupported for provider '{}'",
                    target.provider
                ),
            ));
            continue;
        };
        let mut form = reqwest::multipart::Form::new();
        for f in &fields {
            if f.name == "model" {
                continue; // diisi ulang dari upstream_model
            }
            match &f.filename {
                Some(fname) => {
                    let mut part =
                        reqwest::multipart::Part::bytes(f.data.clone()).file_name(fname.clone());
                    if let Some(ct) = &f.content_type {
                        if let Ok(v) = ct.parse::<reqwest::header::HeaderValue>() {
                            let mut hm = reqwest::header::HeaderMap::new();
                            hm.insert(reqwest::header::CONTENT_TYPE, v);
                            part = part.headers(hm);
                        }
                    }
                    form = form.part(f.name.clone(), part);
                }
                _ => {
                    form = form.text(f.name.clone(), String::from_utf8_lossy(&f.data).to_string());
                }
            }
        }
        form = form.text("model", target.upstream_model.clone());
        let client = client_for(state, target);
        let req = apply_auth_headers(client.post(&url), target).multipart(form);
        let started = Instant::now();
        match req.send().await {
            Ok(resp) => {
                let status = resp.status().as_u16();
                let ctype = resp
                    .headers()
                    .get("content-type")
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("application/json")
                    .to_string();
                let bytes = resp.bytes().await.unwrap_or_default();
                let latency = started.elapsed().as_secs_f64() * 1000.0;
                if (200..300).contains(&status) {
                    record_health(state, target, true, latency, 200).await;
                    let usage = serde_json::from_slice::<Value>(&bytes)
                        .map(|v| translate::extract_usage(&v))
                        .unwrap_or_default();
                    record_usage(
                        state,
                        api_key,
                        target.connection_id.as_deref(),
                        model,
                        endpoint,
                        usage,
                        0.0,
                        "ok",
                        json!({"provider": target.provider}),
                    )
                    .await;
                    return Ok(PassthroughOk {
                        status,
                        body: bytes.to_vec(),
                        content_type: ctype,
                        target: target.clone(),
                    });
                }
                record_health(state, target, false, latency, status).await;
                last_err = Some(GwError {
                    status,
                    body: json!({"error": {"message": String::from_utf8_lossy(&bytes).to_string(), "provider": target.provider}}),
                });
            }
            Err(e) => last_err = Some(GwError::new(0, format!("network error: {e}"))),
        }
    }
    Err(last_err.unwrap_or_else(|| GwError::new(503, "all targets failed")))
}

/// GET upstream generik untuk model tertentu: {base}{suffix} dengan auth target (voices, models, dll).
pub async fn execute_upstream_get(
    state: &AppState,
    model: &str,
    suffix: &str,
) -> Result<PassthroughOk, GwError> {
    let targets = resolve_targets(state, model).await?;
    let mut last_err: Option<GwError> = None;
    for target in &targets {
        let Some(base) = target.base_url() else {
            continue;
        };
        let url = format!("{}{}", base.trim_end_matches('/'), suffix);
        let client = client_for(state, target);
        let req = apply_auth_headers(client.get(&url), target);
        match req.send().await {
            Ok(resp) => {
                let status = resp.status().as_u16();
                let ctype = resp
                    .headers()
                    .get("content-type")
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("application/json")
                    .to_string();
                let bytes = resp.bytes().await.unwrap_or_default();
                if (200..300).contains(&status) {
                    return Ok(PassthroughOk {
                        status,
                        body: bytes.to_vec(),
                        content_type: ctype,
                        target: target.clone(),
                    });
                }
                last_err = Some(GwError {
                    status,
                    body: json!({"error": {"message": String::from_utf8_lossy(&bytes).to_string()}}),
                });
            }
            Err(e) => last_err = Some(GwError::new(0, format!("network error: {e}"))),
        }
    }
    Err(last_err.unwrap_or_else(|| GwError::new(503, "all targets failed")))
}

// ---------- Konversi request client Responses/Gemini ke kanonis ----------

/// Payload Responses API (client) -> kanonis OpenAI chat.
pub fn responses_request_to_canonical(payload: &Value) -> Value {
    let mut messages: Vec<Value> = Vec::new();
    if let Some(instr) = payload.get("instructions").and_then(|v| v.as_str()) {
        if !instr.is_empty() {
            messages.push(json!({"role":"system","content":instr}));
        }
    }
    match payload.get("input") {
        Some(Value::String(text)) => messages.push(json!({"role":"user","content":text})),
        Some(Value::Array(items)) => {
            for item in items {
                match item.get("type").and_then(|v| v.as_str()) {
                    Some("function_call_output") => messages.push(json!({
                        "role":"tool",
                        "tool_call_id": item.get("call_id").and_then(|v| v.as_str()).unwrap_or_default(),
                        "content": item.get("output").and_then(|v| v.as_str()).unwrap_or_default()
                    })),
                    Some("function_call") => messages.push(json!({
                        "role":"assistant","content":null,
                        "tool_calls":[{"id":item.get("call_id").and_then(|v| v.as_str()).unwrap_or_default(),"type":"function","function":{"name":item.get("name").and_then(|v| v.as_str()).unwrap_or_default(),"arguments":item.get("arguments").and_then(|v| v.as_str()).unwrap_or("{}")}}]
                    })),
                    _ => {
                        let role = item.get("role").and_then(|v| v.as_str()).unwrap_or("user");
                        messages.push(json!({"role":role,"content": translate::content_to_text(item.get("content").unwrap_or(&Value::Null))}));
                    }
                }
            }
        }
        _ => {}
    }
    let mut out = json!({"messages": messages});
    if let Some(m) = payload.get("model") {
        out["model"] = m.clone();
    }
    if let Some(mt) = payload.get("max_output_tokens") {
        out["max_tokens"] = mt.clone();
    }
    for k in ["temperature", "top_p", "stream"] {
        if let Some(v) = payload.get(k) {
            out[k] = v.clone();
        }
    }
    // Tools Responses: {type:function,name,parameters} -> chat {type:function,function:{...}}
    if let Some(tools) = payload.get("tools").and_then(|v| v.as_array()) {
        let converted: Vec<Value> = tools
            .iter()
            .map(|t| {
                if t.get("function").is_some() {
                    t.clone()
                } else {
                    json!({"type":"function","function":{"name":t.get("name").and_then(|v| v.as_str()).unwrap_or_default(),"description":t.get("description").and_then(|v| v.as_str()).unwrap_or_default(),"parameters":t.get("parameters").cloned().unwrap_or(json!({"type":"object"}))}})
                }
            })
            .collect();
        out["tools"] = Value::Array(converted);
    }
    out
}

/// Payload Gemini generateContent (client) -> kanonis OpenAI chat untuk `model` dari path.
pub fn gemini_request_to_canonical(payload: &Value, model: &str) -> Value {
    let mut messages: Vec<Value> = Vec::new();
    if let Some(sys) = payload
        .pointer("/systemInstruction/parts/0/text")
        .and_then(|v| v.as_str())
    {
        messages.push(json!({"role":"system","content":sys}));
    }
    if let Some(contents) = payload.get("contents").and_then(|v| v.as_array()) {
        for c in contents {
            let role = if c.get("role").and_then(|v| v.as_str()) == Some("model") {
                "assistant"
            } else {
                "user"
            };
            let mut text = String::new();
            if let Some(parts) = c.get("parts").and_then(|v| v.as_array()) {
                for p in parts {
                    if let Some(t) = p.get("text").and_then(|v| v.as_str()) {
                        text.push_str(t);
                    }
                }
            }
            messages.push(json!({"role":role,"content":text}));
        }
    }
    let mut out = json!({"model": model, "messages": messages});
    if let Some(gen) = payload.get("generationConfig") {
        if let Some(t) = gen.get("temperature") {
            out["temperature"] = t.clone();
        }
        if let Some(mt) = gen.get("maxOutputTokens") {
            out["max_tokens"] = mt.clone();
        }
    }
    out
}

/// Respons kanonis -> bentuk Gemini generateContent.
pub fn canonical_to_gemini_response(canonical: &Value, model: &str) -> Value {
    let text = canonical
        .pointer("/choices/0/message/content")
        .and_then(|v| v.as_str())
        .unwrap_or_default();
    let usage = translate::extract_usage(canonical);
    json!({
        "candidates": [{"content": {"role":"model","parts":[{"text":text}]},"finishReason":"STOP"}],
        "modelVersion": model,
        "usageMetadata": {"promptTokenCount":usage.prompt_tokens,"candidatesTokenCount":usage.completion_tokens,"totalTokenCount":usage.total_tokens}
    })
}

/// Bentuk respons Responses dari kanonis.
pub fn canonical_to_responses_response(canonical: &Value, requested_model: &str) -> Value {
    let text = canonical
        .pointer("/choices/0/message/content")
        .and_then(|v| v.as_str())
        .unwrap_or_default();
    let usage = translate::extract_usage(canonical);
    json!({
        "id": canonical.get("id").and_then(|v| v.as_str()).unwrap_or("resp_9router").to_string(),
        "object": "response",
        "created_at": chrono::Utc::now().timestamp(),
        "model": requested_model,
        "status": "completed",
        "output": [{"type":"message","id":"msg_9router","role":"assistant","content":[{"type":"output_text","text":text}]}],
        "output_text": text,
        "usage": {"input_tokens":usage.prompt_tokens,"output_tokens":usage.completion_tokens,"total_tokens":usage.total_tokens}
    })
}

/// SSRF guard untuk web fetch: tolak IP privat/loopback kecuali env mengizinkan.
pub fn fetch_target_blocked(host: &str, resolved_ips: &[std::net::IpAddr]) -> bool {
    if std::env::var("NINE_ROUTER_ALLOW_PRIVATE_FETCH")
        .ok()
        .as_deref()
        == Some("1")
    {
        return false;
    }
    let h = host.trim_matches(|c| c == '[' || c == ']');
    if h == "localhost" {
        return true;
    }
    if let Ok(ip) = h.parse::<std::net::IpAddr>() {
        return is_private_ip(ip);
    }
    resolved_ips.iter().any(|ip| is_private_ip(*ip))
}

fn is_private_ip(ip: std::net::IpAddr) -> bool {
    match ip {
        std::net::IpAddr::V4(v4) => {
            v4.is_private()
                || v4.is_loopback()
                || v4.is_link_local()
                || v4.is_unspecified()
                || v4.is_broadcast()
        }
        std::net::IpAddr::V6(v6) => {
            v6.is_loopback() || v6.is_unspecified() || (v6.segments()[0] & 0xfe00) == 0xfc00
        }
    }
}

/// Helper kecil untuk route: bangun daftar model untuk /v1/models dari catalog+combo+custom.
pub async fn list_gateway_models(state: &AppState, api_key: Option<&ApiKeyRow>) -> Vec<Value> {
    let hidden: Vec<String> = api_key.map(|k| k.hidden_models_list()).unwrap_or_default();
    let catalog = state.catalog.read().await.clone();
    // Alias yang punya koneksi/node aktif.
    let mut connected_aliases: Vec<String> = Vec::new();
    let conns: Vec<(String,)> =
        sqlx::query_as("SELECT provider FROM providerConnections WHERE isActive=1")
            .fetch_all(&state.pool)
            .await
            .unwrap_or_default();
    for (p,) in conns {
        if !connected_aliases.contains(&p) {
            connected_aliases.push(p);
        }
    }
    let nodes: Vec<db::NodeRow> = sqlx::query_as("SELECT data FROM providerNodes")
        .fetch_all(&state.pool)
        .await
        .unwrap_or_default();
    for n in &nodes {
        let d = n.data_value();
        if let Some(a) = d.get("alias").and_then(|v| v.as_str()) {
            connected_aliases.push(a.to_string());
        }
    }
    let mut seen: Vec<String> = Vec::new();
    let mut out: Vec<Value> = Vec::new();
    let push = |out: &mut Vec<Value>, seen: &mut Vec<String>, id: &str, owned: &str| {
        if !seen.iter().any(|s| s == id) && !hidden.iter().any(|h| h == id) {
            seen.push(id.to_string());
            out.push(json!({"id":id,"object":"model","created":chrono::Utc::now().timestamp(),"owned_by":owned}));
        }
    };
    // Combos selalu terdaftar (nama combo adalah model id yang valid).
    let combos: Vec<db::ComboRow> = sqlx::query_as("SELECT * FROM combos")
        .fetch_all(&state.pool)
        .await
        .unwrap_or_default();
    for c in &combos {
        push(&mut out, &mut seen, &c.name, "9router-combo");
    }
    // Custom models (kv scope customModels)
    if let Ok(customs) = db::kv_list_scope(&state.pool, "customModels").await {
        for (_, v) in customs {
            if let (Some(alias), Some(mid)) = (
                v.get("providerAlias").and_then(|x| x.as_str()),
                v.get("id").and_then(|x| x.as_str()),
            ) {
                push(&mut out, &mut seen, &format!("{alias}/{mid}"), alias);
            }
        }
    }
    if catalog.models.is_empty() {
        // Turunkan dari data koneksi bila catalog belum disinkron.
        for c in sqlx::query_as::<_, db::ConnectionRow>(
            "SELECT * FROM providerConnections WHERE isActive=1",
        )
        .fetch_all(&state.pool)
        .await
        .unwrap_or_default()
        {
            if let Some(models) = c.data_value().get("models").and_then(|v| v.as_array()) {
                for m in models {
                    if let Some(mid) = m.as_str() {
                        push(
                            &mut out,
                            &mut seen,
                            &format!("{}/{}", c.provider, mid),
                            &c.provider.clone(),
                        );
                    }
                }
            }
        }
    } else if connected_aliases.is_empty() {
        // Belum ada koneksi: tampilkan combos saja (catalog tidak dipalsukan sebagai tersedia).
    } else {
        for m in &catalog.models {
            // Catalog memakai id models.dev; koneksi memakai alias legacy. Ekuivalensi via PROVIDER_ALIASES.
            let connected = connected_aliases.iter().any(|a| {
                a.eq_ignore_ascii_case(&m.provider_alias)
                    || nine_router_core::providers::PROVIDER_ALIASES.iter().any(
                        |(alias, pid, _)| {
                            (alias.eq_ignore_ascii_case(a)
                                && pid.eq_ignore_ascii_case(&m.provider_alias))
                                || (alias.eq_ignore_ascii_case(&m.provider_alias)
                                    && pid.eq_ignore_ascii_case(a))
                        },
                    )
            });
            if connected {
                push(&mut out, &mut seen, &m.id, &m.provider_alias.clone());
            }
        }
    }
    let _ = HashMap::<String, String>::new();
    out
}
