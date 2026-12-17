//! Providers: koneksi provider (providerConnections), provider nodes, proxy pools,
//! uji koneksi nyata ke upstream, registry provider untuk dashboard.

use crate::db::{self, ConnectionRow, NodeRow, ProxyPoolRow};
use crate::serializers::{connection_json, node_json, proxy_json};
use crate::state::AppState;
use crate::util::{api_error, api_ok, DashboardAuth};
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;
use futures_util::future::join_all;
use nine_router_core::providers::{
    extract_credentials, lookup, resolve_base_url, PROVIDER_ALIASES,
};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::time::{Duration, Instant};

fn conn_upstream_url(c: &ConnectionRow) -> Option<String> {
    resolve_base_url(&c.data_value(), &c.provider)
}

async fn find_connection(state: &AppState, id: &str) -> Option<ConnectionRow> {
    match sqlx::query_as("SELECT * FROM providerConnections WHERE id=?")
        .bind(id)
        .fetch_optional(&state.pool)
        .await
    {
        Ok(r) => r,
        Err(e) => {
            tracing::warn!("find_connection({id}) decode error: {e}");
            None
        }
    }
}

async fn test_upstream(base: &str, data: &Value, provider: &str) -> (bool, u16, u64, String) {
    let base = base.trim_end_matches('/');
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(15))
        .build()
        .unwrap_or_else(|_| reqwest::Client::new());
    let (api_key, access) = extract_credentials(data);
    let cred = access.or(api_key);
    let started = Instant::now();
    // Coba daftar model dulu (paling informatif), lalu root.
    let models_url = if base.ends_with("/v1") || base.ends_with("/v1beta/openai") {
        format!("{base}/models")
    } else {
        format!("{base}/v1/models")
    };
    let mut req = client.get(&models_url);
    if provider == "anthropic" || provider == "cc" {
        req = req
            .header("x-api-key", cred.clone().unwrap_or_default())
            .header("anthropic-version", "2023-06-01");
        // Anthropic tidak punya /models publik lama; tetap dicoba, fallback ke /v1/models dengan header di atas.
    } else if let Some(c) = &cred {
        req = req.bearer_auth(c);
    }
    match req.send().await {
        Ok(r) => {
            let status = r.status().as_u16();
            let latency = started.elapsed().as_millis() as u64;
            if (200..300).contains(&status) {
                let text = r.text().await.unwrap_or_default();
                let count = serde_json::from_str::<Value>(&text)
                    .ok()
                    .and_then(|v| v.get("data").and_then(|d| d.as_array()).map(|a| a.len()))
                    .unwrap_or(0);
                (true, status, latency, format!("{count} models"))
            } else {
                (false, status, latency, format!("HTTP {status}"))
            }
        }
        Err(e) => (
            false,
            0,
            started.elapsed().as_millis() as u64,
            format!("network error: {e}"),
        ),
    }
}

/// GET /api/providers — registry + koneksi terpasang.
pub async fn list_providers(State(state): State<AppState>, _auth: DashboardAuth) -> Response {
    let conns: Vec<ConnectionRow> = sqlx::query_as(
        "SELECT * FROM providerConnections ORDER BY provider, priority IS NULL, priority ASC",
    )
    .fetch_all(&state.pool)
    .await
    .unwrap_or_default();
    let catalog = state.catalog.read().await.clone();
    let mut model_counts: HashMap<String, usize> = HashMap::new();
    for m in &catalog.models {
        *model_counts.entry(m.provider_alias.clone()).or_insert(0) += 1;
    }
    let mut providers: Vec<Value> = Vec::new();
    for (alias, pid, category) in PROVIDER_ALIASES {
        let def = lookup(alias);
        let mine: Vec<&ConnectionRow> = conns
            .iter()
            .filter(|c| {
                c.provider.eq_ignore_ascii_case(alias) || c.provider.eq_ignore_ascii_case(pid)
            })
            .collect();
        providers.push(json!({
            "alias": alias,
            "provider": pid,
            "id": pid,
            "name": def.map(|d| d.display_name).unwrap_or(pid),
            "category": category,
            "authType": def.map(|d| d.auth_kind).unwrap_or("apikey"),
            "format": def.map(|d| d.format.as_str()),
            "baseUrl": def.and_then(|d| d.default_base_url),
            "connectedCount": mine.len(),
            "isConnected": !mine.is_empty(),
            "connections": mine.iter().map(|c| json!({"id": c.id, "name": c.name, "email": c.email, "isActive": c.is_active()})).collect::<Vec<_>>(),
            "catalogModels": model_counts.get(*alias).copied().unwrap_or_else(|| model_counts.get(*pid).copied().unwrap_or(0))
        }));
    }
    Json(json!({
        "success": true,
        "providers": providers,
        "connections": conns.iter().map(connection_json).collect::<Vec<_>>(),
        "data": conns.iter().map(connection_json).collect::<Vec<_>>()
    }))
    .into_response()
}

/// GET /api/providers/client — registry ramping untuk pemilih provider di UI.
pub async fn providers_client(State(state): State<AppState>, _auth: DashboardAuth) -> Response {
    list_providers(axum::extract::State(state), _auth).await
}

/// POST /api/providers {provider,authType,name?,email?,priority?,data}
pub async fn create_provider(
    State(state): State<AppState>,
    _auth: DashboardAuth,
    Json(body): Json<Value>,
) -> Response {
    let provider = body
        .get("provider")
        .or_else(|| body.get("alias"))
        .and_then(|v| v.as_str())
        .unwrap_or_default()
        .trim()
        .to_string();
    if provider.is_empty() {
        return api_error(400, "provider (alias) is required");
    }
    let id = uuid::Uuid::new_v4().to_string();
    let now = db::now_iso();
    let data = body.get("data").cloned().unwrap_or(json!({}));
    let r = sqlx::query("INSERT INTO providerConnections(id,provider,authType,name,email,priority,isActive,data,createdAt,updatedAt) VALUES(?,?,?,?,?,?,?,?,?,?)")
        .bind(&id)
        .bind(&provider)
        .bind(body.get("authType").and_then(|v| v.as_str()).unwrap_or("apikey"))
        .bind(body.get("name").and_then(|v| v.as_str()))
        .bind(body.get("email").and_then(|v| v.as_str()))
        .bind(body.get("priority").and_then(|v| v.as_i64()))
        .bind(if body.get("isActive").and_then(|v| v.as_bool()).unwrap_or(true) { 1 } else { 0 })
        .bind(data.to_string())
        .bind(&now)
        .bind(&now)
        .execute(&state.pool)
        .await;
    match r {
        Ok(_) => match find_connection(&state, &id).await {
            Some(c) => {
                let mut resp = Json(json!({"success": true, "connection": connection_json(&c), "provider": connection_json(&c)})).into_response();
                *resp.status_mut() = StatusCode::CREATED;
                resp
            }
            None => api_error(500, "created connection not found"),
        },
        Err(e) => api_error(500, e.to_string()),
    }
}

/// GET /api/providers/{id} — id koneksi, atau alias bila bukan id koneksi.
pub async fn get_provider(
    State(state): State<AppState>,
    _auth: DashboardAuth,
    Path(id): Path<String>,
) -> Response {
    if let Some(c) = find_connection(&state, &id).await {
        return Json(json!({"success": true, "connection": connection_json(&c), "provider": connection_json(&c)})).into_response();
    }
    let rows: Vec<ConnectionRow> =
        sqlx::query_as("SELECT * FROM providerConnections WHERE provider=?")
            .bind(&id)
            .fetch_all(&state.pool)
            .await
            .unwrap_or_default();
    if rows.is_empty() {
        return api_error(404, "provider connection not found");
    }
    Json(json!({"success": true, "provider": id, "connections": rows.iter().map(connection_json).collect::<Vec<_>>()}))
        .into_response()
}

/// PATCH /api/providers/{id} — data di-merge dangkal agar secret tak terhapus tak sengaja.
pub async fn update_provider(
    State(state): State<AppState>,
    _auth: DashboardAuth,
    Path(id): Path<String>,
    Json(body): Json<Value>,
) -> Response {
    let Some(existing) = find_connection(&state, &id).await else {
        return api_error(404, "provider connection not found");
    };
    let mut data = existing.data_value();
    if let Some(new_data) = body.get("data").and_then(|v| v.as_object()) {
        if let Value::Object(ref mut map) = data {
            for (k, v) in new_data {
                // Nilai mask "sk-…" dari UI tidak menimpa secret asli.
                if let Value::String(s) = v {
                    if s.contains('…') && map.contains_key(k) {
                        continue;
                    }
                }
                map.insert(k.clone(), v.clone());
            }
        }
    }
    let active = body
        .get("isActive")
        .and_then(|v| v.as_bool())
        .map(|b| if b { 1 } else { 0 })
        .unwrap_or(if existing.is_active() { 1 } else { 0 });
    let r = sqlx::query("UPDATE providerConnections SET provider=?,authType=?,name=?,email=?,priority=?,isActive=?,data=?,updatedAt=? WHERE id=?")
        .bind(body.get("provider").and_then(|v| v.as_str()).unwrap_or(&existing.provider))
        .bind(body.get("authType").and_then(|v| v.as_str()).unwrap_or(&existing.auth_type))
        .bind(body.get("name").and_then(|v| v.as_str()).or(existing.name.as_deref()))
        .bind(body.get("email").and_then(|v| v.as_str()).or(existing.email.as_deref()))
        .bind(body.get("priority").and_then(|v| v.as_i64()).or(existing.priority))
        .bind(active)
        .bind(data.to_string())
        .bind(db::now_iso())
        .bind(&id)
        .execute(&state.pool)
        .await;
    match r {
        Ok(_) => match find_connection(&state, &id).await {
            Some(c) => {
                Json(json!({"success": true, "connection": connection_json(&c)})).into_response()
            }
            None => api_error(404, "provider connection not found"),
        },
        Err(e) => api_error(500, e.to_string()),
    }
}

pub async fn delete_provider(
    State(state): State<AppState>,
    _auth: DashboardAuth,
    Path(id): Path<String>,
) -> Response {
    match sqlx::query("DELETE FROM providerConnections WHERE id=?")
        .bind(&id)
        .execute(&state.pool)
        .await
    {
        Ok(r) if r.rows_affected() > 0 => api_ok(json!({})),
        Ok(_) => api_error(404, "provider connection not found"),
        Err(e) => api_error(500, e.to_string()),
    }
}

/// POST /api/providers/validate {provider?,baseUrl?,apiKey?} atau {id}
pub async fn validate_provider(
    State(state): State<AppState>,
    _auth: DashboardAuth,
    Json(body): Json<Value>,
) -> Response {
    let (provider, base, data) = if let Some(id) = body.get("id").and_then(|v| v.as_str()) {
        match find_connection(&state, id).await {
            Some(c) => (c.provider.clone(), conn_upstream_url(&c), c.data_value()),
            None => return api_error(404, "connection not found"),
        }
    } else {
        let provider = body
            .get("provider")
            .and_then(|v| v.as_str())
            .unwrap_or_default()
            .to_string();
        let base = body
            .get("baseUrl")
            .and_then(|v| v.as_str())
            .map(|s| s.to_string())
            .or_else(|| resolve_base_url(&body, &provider));
        let mut data = json!({});
        if let Some(k) = body.get("apiKey").and_then(|v| v.as_str()) {
            data["apiKey"] = json!(k);
        }
        (provider, base, data)
    };
    let Some(base) = base else {
        return api_ok(
            json!({"valid": false, "success": false, "error": "no baseUrl resolvable for provider"}),
        );
    };
    let (ok, status, latency, message) = test_upstream(&base, &data, &provider).await;
    api_ok(
        json!({"valid": ok, "success": ok, "status": status, "latencyMs": latency, "message": message, "provider": provider, "baseUrl": base}),
    )
}

/// POST /api/providers/{id}/test
pub async fn test_provider(
    State(state): State<AppState>,
    _auth: DashboardAuth,
    Path(id): Path<String>,
) -> Response {
    let conn = match find_connection(&state, &id).await {
        Some(c) => c,
        None => {
            // Perlakukan sebagai alias: ambil koneksi aktif pertama alias itu.
            let rows: Vec<ConnectionRow> = sqlx::query_as("SELECT * FROM providerConnections WHERE provider=? AND isActive=1 ORDER BY priority IS NULL, priority ASC")
                .bind(&id)
                .fetch_all(&state.pool)
                .await
                .unwrap_or_default();
            match rows.into_iter().next() {
                Some(c) => c,
                None => return api_error(404, "provider connection not found"),
            }
        }
    };
    let Some(base) = conn_upstream_url(&conn) else {
        return api_ok(
            json!({"success": false, "status": 0, "message": "no baseUrl configured for this connection"}),
        );
    };
    let (ok, status, latency, message) =
        test_upstream(&base, &conn.data_value(), &conn.provider).await;
    {
        let key = conn.id.clone();
        let mut map = state.health.lock().await;
        map.entry(key).or_default().record(ok, latency as f64);
    }
    api_ok(
        json!({"success": ok, "ok": ok, "status": status, "latencyMs": latency, "message": message, "connectionId": conn.id, "provider": conn.provider}),
    )
}

/// POST /api/providers/test-batch {ids:[...]} atau {provider}
pub async fn test_batch(
    State(state): State<AppState>,
    _auth: DashboardAuth,
    Json(body): Json<Value>,
) -> Response {
    let mut ids: Vec<String> = body
        .get("ids")
        .and_then(|v| v.as_array())
        .map(|a| {
            a.iter()
                .filter_map(|x| x.as_str().map(|s| s.to_string()))
                .collect()
        })
        .unwrap_or_default();
    if ids.is_empty() {
        if let Some(provider) = body.get("provider").and_then(|v| v.as_str()) {
            let rows: Vec<ConnectionRow> =
                sqlx::query_as("SELECT id FROM providerConnections WHERE provider=?")
                    .bind(provider)
                    .fetch_all(&state.pool)
                    .await
                    .unwrap_or_default();
            ids = rows.into_iter().map(|r| r.id).collect();
        }
    }
    let futs = ids.iter().map(|id| {
        let state = state.clone();
        let id = id.clone();
        async move {
            let Some(conn) = find_connection(&state, &id).await else {
                return (id.clone(), json!({"success": false, "error": "not found"}));
            };
            let Some(base) = conn_upstream_url(&conn) else {
                return (id.clone(), json!({"success": false, "error": "no baseUrl"}));
            };
            let (ok, status, latency, message) =
                test_upstream(&base, &conn.data_value(), &conn.provider).await;
            (
                id.clone(),
                json!({"success": ok, "status": status, "latencyMs": latency, "message": message}),
            )
        }
    });
    let results: Vec<(String, Value)> = join_all(futs).await;
    let map: std::collections::HashMap<String, Value> = results.into_iter().collect();
    api_ok(json!({"results": map}))
}

/// GET /api/providers/{id}/models — model upstream, fallback catalog.
pub async fn provider_models(
    State(state): State<AppState>,
    _auth: DashboardAuth,
    Path(id): Path<String>,
) -> Response {
    let conn = find_connection(&state, &id).await;
    let (provider, base, data) = match &conn {
        Some(c) => (c.provider.clone(), conn_upstream_url(c), c.data_value()),
        None => (id.clone(), resolve_base_url(&json!({}), &id), json!({})),
    };
    if let Some(base) = base {
        let base = base.trim_end_matches('/');
        let models_url = if base.ends_with("/v1") {
            format!("{base}/models")
        } else {
            format!("{base}/v1/models")
        };
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(15))
            .build()
            .unwrap_or_else(|_| state.http.clone());
        let (api_key, access) = extract_credentials(&data);
        let mut req = client.get(&models_url);
        if let Some(c) = access.or(api_key) {
            req = req.bearer_auth(c);
        }
        if let Ok(r) = req.send().await {
            if r.status().is_success() {
                if let Ok(v) = r.json::<Value>().await {
                    let arr = v
                        .get("data")
                        .and_then(|d| d.as_array())
                        .cloned()
                        .unwrap_or_default();
                    let models: Vec<Value> = arr
                        .iter()
                        .map(|m| json!({"id": m.get("id").and_then(|x| x.as_str()).unwrap_or_default(), "provider": provider, "raw": m}))
                        .collect();
                    return Json(json!({"success": true, "models": models, "source": "upstream"}))
                        .into_response();
                }
            }
        }
    }
    let catalog = state.catalog.read().await.clone();
    let models: Vec<Value> = catalog
        .models
        .iter()
        .filter(|m| m.provider_alias.eq_ignore_ascii_case(&provider))
        .map(
            |m| json!({"id": m.model_id, "fullId": m.id, "provider": provider, "vision": m.vision}),
        )
        .collect();
    Json(json!({"success": true, "models": models, "source": "catalog"})).into_response()
}

/// GET /api/providers/{id}/test-models — alias dari models dengan probed flag kosong (tanpa ping mahal).
pub async fn provider_test_models(
    State(state): State<AppState>,
    auth: DashboardAuth,
    Path(id): Path<String>,
) -> Response {
    provider_models(axum::extract::State(state), auth, Path(id)).await
}

/// GET /api/providers/suggested-models?provider=xxx
pub async fn suggested_models(
    State(state): State<AppState>,
    _auth: DashboardAuth,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    let provider = q.get("provider").cloned().unwrap_or_default();
    let catalog = state.catalog.read().await.clone();
    let mut models: Vec<Value> = catalog
        .models
        .iter()
        .filter(|m| provider.is_empty() || m.provider_alias.eq_ignore_ascii_case(&provider))
        .take(200)
        .map(|m| json!({"id": m.model_id, "fullId": m.id, "provider": m.provider_alias, "vision": m.vision, "pdf": m.pdf, "audioInput": m.audio_input, "videoInput": m.video_input, "price": m.price}))
        .collect();
    if models.is_empty() {
        // Turunkan dari PROVIDER_ALIASES + known defs bila catalog belum disinkron.
        models = PROVIDER_ALIASES
            .iter()
            .filter(|(a, _, _)| provider.is_empty() || a.eq_ignore_ascii_case(&provider))
            .map(|(a, pid, _)| json!({"provider": a, "providerId": pid}))
            .take(200)
            .collect::<Vec<_>>();
    }
    Json(json!({"success": true, "models": models})).into_response()
}

/// GET /api/providers/kilo/free-models — coba endpoint publik Kilo, fallback catalog alias kilo.
pub async fn kilo_free_models(State(state): State<AppState>, _auth: DashboardAuth) -> Response {
    let url = std::env::var("KILO_MODELS_URL")
        .unwrap_or_else(|_| "https://kilo.ai/api/models".to_string());
    match tokio::time::timeout(Duration::from_secs(10), state.http.get(&url).send()).await {
        Ok(Ok(r)) if r.status().is_success() => {
            if let Ok(v) = r.json::<Value>().await {
                return Json(json!({"success": true, "models": v, "source": "upstream"}))
                    .into_response();
            }
            api_error(502, "invalid upstream response")
        }
        _ => {
            let catalog = state.catalog.read().await.clone();
            let models: Vec<Value> = catalog
                .models
                .iter()
                .filter(|m| {
                    ["kilo", "kilocode", "kgw", "kilo-gateway"]
                        .contains(&m.provider_alias.to_ascii_lowercase().as_str())
                })
                .map(|m| json!({"id": m.id}))
                .collect();
            Json(json!({"success": true, "models": models, "source": "catalog", "note": "upstream unavailable, catalog fallback"})).into_response()
        }
    }
}

/// GET/POST /api/providers/{id}/overrides — settings.providerOverrides[provider].
pub async fn get_overrides(
    State(state): State<AppState>,
    _auth: DashboardAuth,
    Path(id): Path<String>,
) -> Response {
    let alias = find_alias_for(&state, &id)
        .await
        .unwrap_or_else(|| id.clone());
    let settings = state.settings.read().await.clone();
    let all = settings.get("providerOverrides").unwrap_or(json!({}));
    let overrides = all
        .get(&id)
        .or_else(|| all.get(&alias))
        .cloned()
        .unwrap_or(json!({}));
    Json(json!({"success": true, "provider": alias, "overrides": overrides})).into_response()
}

pub async fn set_overrides(
    State(state): State<AppState>,
    _auth: DashboardAuth,
    Path(id): Path<String>,
    Json(body): Json<Value>,
) -> Response {
    let alias = find_alias_for(&state, &id)
        .await
        .unwrap_or_else(|| id.clone());
    let mut settings = state.settings.read().await.clone();
    let mut all = settings.get("providerOverrides").unwrap_or(json!({}));
    let new_obj = body.get("overrides").cloned().unwrap_or(body.clone());
    let merge_obj = new_obj.as_object().cloned().unwrap_or_default();
    if let Value::Object(ref mut map) = all {
        let entry = map.entry(alias.clone()).or_insert_with(|| json!({}));
        if let Value::Object(em) = entry {
            for (k, v) in &merge_obj {
                em.insert(k.clone(), v.clone());
            }
        }
    }
    settings.set("providerOverrides", all);
    match db::save_settings(&state.pool, &settings, "admin", "").await {
        Ok(()) => {
            *state.settings.write().await = settings;
            Json(json!({"success": true, "provider": alias})).into_response()
        }
        Err(e) => api_error(500, e.to_string()),
    }
}

async fn find_alias_for(state: &AppState, id: &str) -> Option<String> {
    if let Some(c) = find_connection(state, id).await {
        return Some(c.provider);
    }
    None
}

// ---------- Provider nodes ----------

pub async fn list_nodes(State(state): State<AppState>, _auth: DashboardAuth) -> Response {
    let rows: Vec<NodeRow> = sqlx::query_as("SELECT * FROM providerNodes ORDER BY createdAt DESC")
        .fetch_all(&state.pool)
        .await
        .unwrap_or_default();
    Json(json!({"success": true, "nodes": rows.iter().map(node_json).collect::<Vec<_>>(), "data": rows.iter().map(node_json).collect::<Vec<_>>()}))
        .into_response()
}

pub async fn create_node(
    State(state): State<AppState>,
    _auth: DashboardAuth,
    Json(body): Json<Value>,
) -> Response {
    let id = uuid::Uuid::new_v4().to_string();
    let now = db::now_iso();
    let data = body.get("data").cloned().unwrap_or(json!({}));
    let r = sqlx::query("INSERT INTO providerNodes(id,type,name,data,createdAt,updatedAt,rpmLimit,tpmLimit,concurrencyLimit,tokenQuota,queueTimeoutMs,quotaResetId,contractExpiresAt) VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?)")
        .bind(&id)
        .bind(body.get("type").and_then(|v| v.as_str()))
        .bind(body.get("name").and_then(|v| v.as_str()))
        .bind(data.to_string())
        .bind(&now)
        .bind(&now)
        .bind(body.get("rpmLimit").and_then(|v| v.as_i64()).unwrap_or(0))
        .bind(body.get("tpmLimit").and_then(|v| v.as_i64()).unwrap_or(0))
        .bind(body.get("concurrencyLimit").and_then(|v| v.as_i64()).unwrap_or(0))
        .bind(body.get("tokenQuota").and_then(|v| v.as_i64()).unwrap_or(0))
        .bind(body.get("queueTimeoutMs").and_then(|v| v.as_i64()).unwrap_or(0))
        .bind(body.get("quotaResetId").and_then(|v| v.as_i64()).unwrap_or(0))
        .bind(body.get("contractExpiresAt").and_then(|v| v.as_str()).unwrap_or(""))
        .execute(&state.pool)
        .await;
    match r {
        Ok(_) => {
            let row: Option<NodeRow> = sqlx::query_as("SELECT * FROM providerNodes WHERE id=?")
                .bind(&id)
                .fetch_optional(&state.pool)
                .await
                .unwrap_or(None);
            match row {
                Some(n) => {
                    let mut resp =
                        Json(json!({"success": true, "node": node_json(&n)})).into_response();
                    *resp.status_mut() = StatusCode::CREATED;
                    resp
                }
                None => api_error(500, "node not found after create"),
            }
        }
        Err(e) => api_error(500, e.to_string()),
    }
}

pub async fn update_node(
    State(state): State<AppState>,
    _auth: DashboardAuth,
    Path(id): Path<String>,
    Json(body): Json<Value>,
) -> Response {
    let existing: Option<NodeRow> = sqlx::query_as("SELECT * FROM providerNodes WHERE id=?")
        .bind(&id)
        .fetch_optional(&state.pool)
        .await
        .unwrap_or(None);
    let Some(existing) = existing else {
        return api_error(404, "provider node not found");
    };
    let mut data = existing.data_value();
    if let Some(new_data) = body.get("data").and_then(|v| v.as_object()) {
        if let Value::Object(ref mut map) = data {
            for (k, v) in new_data {
                if let Value::String(s) = v {
                    if s.contains('…') && map.contains_key(k) {
                        continue;
                    }
                }
                map.insert(k.clone(), v.clone());
            }
        }
    }
    let r = sqlx::query("UPDATE providerNodes SET type=?,name=?,data=?,updatedAt=?,rpmLimit=?,tpmLimit=?,concurrencyLimit=?,tokenQuota=? WHERE id=?")
        .bind(body.get("type").and_then(|v| v.as_str()).or(existing.node_type.as_deref()))
        .bind(body.get("name").and_then(|v| v.as_str()).or(existing.name.as_deref()))
        .bind(data.to_string())
        .bind(db::now_iso())
        .bind(body.get("rpmLimit").and_then(|v| v.as_i64()).unwrap_or(existing.rpm_limit.unwrap_or(0)))
        .bind(body.get("tpmLimit").and_then(|v| v.as_i64()).unwrap_or(existing.tpm_limit.unwrap_or(0)))
        .bind(body.get("concurrencyLimit").and_then(|v| v.as_i64()).unwrap_or(existing.concurrency_limit.unwrap_or(0)))
        .bind(body.get("tokenQuota").and_then(|v| v.as_i64()).unwrap_or(existing.token_quota.unwrap_or(0)))
        .bind(&id)
        .execute(&state.pool)
        .await;
    match r {
        Ok(_) => {
            let row: Option<NodeRow> = sqlx::query_as("SELECT * FROM providerNodes WHERE id=?")
                .bind(&id)
                .fetch_optional(&state.pool)
                .await
                .unwrap_or(None);
            match row {
                Some(n) => Json(json!({"success": true, "node": node_json(&n)})).into_response(),
                None => api_error(404, "provider node not found"),
            }
        }
        Err(e) => api_error(500, e.to_string()),
    }
}

pub async fn delete_node(
    State(state): State<AppState>,
    _auth: DashboardAuth,
    Path(id): Path<String>,
) -> Response {
    match sqlx::query("DELETE FROM providerNodes WHERE id=?")
        .bind(&id)
        .execute(&state.pool)
        .await
    {
        Ok(r) if r.rows_affected() > 0 => api_ok(json!({})),
        Ok(_) => api_error(404, "provider node not found"),
        Err(e) => api_error(500, e.to_string()),
    }
}

/// POST /api/provider-nodes/validate {type?,baseUrl,apiKey?}
pub async fn validate_node(
    State(_state): State<AppState>,
    _auth: DashboardAuth,
    Json(body): Json<Value>,
) -> Response {
    let base = body
        .get("baseUrl")
        .or_else(|| body.get("data").and_then(|d| d.get("baseUrl")))
        .and_then(|v| v.as_str())
        .unwrap_or_default()
        .to_string();
    if base.is_empty() {
        return api_ok(json!({"valid": false, "success": false, "error": "baseUrl is required"}));
    }
    let mut data = json!({});
    if let Some(k) = body.get("apiKey").and_then(|v| v.as_str()) {
        data["apiKey"] = json!(k);
    }
    let (ok, status, latency, message) = test_upstream(&base, &data, "").await;
    api_ok(
        json!({"valid": ok, "success": ok, "status": status, "latencyMs": latency, "message": message}),
    )
}

// ---------- Proxy pools ----------

pub async fn list_proxy_pools(State(state): State<AppState>, _auth: DashboardAuth) -> Response {
    let rows: Vec<ProxyPoolRow> =
        sqlx::query_as("SELECT * FROM proxyPools ORDER BY createdAt DESC")
            .fetch_all(&state.pool)
            .await
            .unwrap_or_default();
    Json(json!({"success": true, "proxyPools": rows.iter().map(proxy_json).collect::<Vec<_>>(), "data": rows.iter().map(proxy_json).collect::<Vec<_>>()}))
        .into_response()
}

pub async fn create_proxy_pool(
    State(state): State<AppState>,
    _auth: DashboardAuth,
    Json(body): Json<Value>,
) -> Response {
    let id = uuid::Uuid::new_v4().to_string();
    let now = db::now_iso();
    let data = body.get("data").cloned().unwrap_or(json!({}));
    let r = sqlx::query("INSERT INTO proxyPools(id,isActive,testStatus,data,createdAt,updatedAt) VALUES(?,?,?, ?,?,?)")
        .bind(&id)
        .bind(if body.get("isActive").and_then(|v| v.as_bool()).unwrap_or(true) { 1 } else { 0 })
        .bind("unknown")
        .bind(data.to_string())
        .bind(&now)
        .bind(&now)
        .execute(&state.pool)
        .await;
    match r {
        Ok(_) => {
            let row: Option<ProxyPoolRow> = sqlx::query_as("SELECT * FROM proxyPools WHERE id=?")
                .bind(&id)
                .fetch_optional(&state.pool)
                .await
                .unwrap_or(None);
            match row {
                Some(p) => {
                    let mut resp =
                        Json(json!({"success": true, "proxyPool": proxy_json(&p)})).into_response();
                    *resp.status_mut() = StatusCode::CREATED;
                    resp
                }
                None => api_error(500, "proxy pool not found after create"),
            }
        }
        Err(e) => api_error(500, e.to_string()),
    }
}

pub async fn update_proxy_pool(
    State(state): State<AppState>,
    _auth: DashboardAuth,
    Path(id): Path<String>,
    Json(body): Json<Value>,
) -> Response {
    let existing: Option<ProxyPoolRow> = sqlx::query_as("SELECT * FROM proxyPools WHERE id=?")
        .bind(&id)
        .fetch_optional(&state.pool)
        .await
        .unwrap_or(None);
    let Some(existing) = existing else {
        return api_error(404, "proxy pool not found");
    };
    let active = body
        .get("isActive")
        .and_then(|v| v.as_bool())
        .map(|b| if b { 1 } else { 0 })
        .unwrap_or(if existing.is_active() { 1 } else { 0 });
    let data = body
        .get("data")
        .cloned()
        .unwrap_or_else(|| existing.data_value());
    let r = sqlx::query("UPDATE proxyPools SET isActive=?,data=?,updatedAt=? WHERE id=?")
        .bind(active)
        .bind(data.to_string())
        .bind(db::now_iso())
        .bind(&id)
        .execute(&state.pool)
        .await;
    match r {
        Ok(_) => {
            let row: Option<ProxyPoolRow> = sqlx::query_as("SELECT * FROM proxyPools WHERE id=?")
                .bind(&id)
                .fetch_optional(&state.pool)
                .await
                .unwrap_or(None);
            match row {
                Some(p) => {
                    Json(json!({"success": true, "proxyPool": proxy_json(&p)})).into_response()
                }
                None => api_error(404, "proxy pool not found"),
            }
        }
        Err(e) => api_error(500, e.to_string()),
    }
}

pub async fn delete_proxy_pool(
    State(state): State<AppState>,
    _auth: DashboardAuth,
    Path(id): Path<String>,
) -> Response {
    match sqlx::query("DELETE FROM proxyPools WHERE id=?")
        .bind(&id)
        .execute(&state.pool)
        .await
    {
        Ok(r) if r.rows_affected() > 0 => api_ok(json!({})),
        Ok(_) => api_error(404, "proxy pool not found"),
        Err(e) => api_error(500, e.to_string()),
    }
}

/// POST /api/proxy-pools/{id}/test — fetch nyata lewat proxy tsb.
pub async fn test_proxy_pool(
    State(state): State<AppState>,
    _auth: DashboardAuth,
    Path(id): Path<String>,
    Json(body): Json<Value>,
) -> Response {
    let row: Option<ProxyPoolRow> = sqlx::query_as("SELECT * FROM proxyPools WHERE id=?")
        .bind(&id)
        .fetch_optional(&state.pool)
        .await
        .unwrap_or(None);
    let Some(row) = row else {
        return api_error(404, "proxy pool not found");
    };
    let data = row.data_value();
    let proxy_url = data
        .get("url")
        .or_else(|| data.get("proxy"))
        .or_else(|| data.get("address"))
        .and_then(|v| v.as_str())
        .unwrap_or_default()
        .to_string();
    let target_url = body
        .get("url")
        .and_then(|v| v.as_str())
        .unwrap_or("https://example.com");
    let client = if proxy_url.is_empty() {
        state.http.clone()
    } else {
        match reqwest::Proxy::all(&proxy_url) {
            Ok(p) => reqwest::Client::builder()
                .proxy(p)
                .timeout(Duration::from_secs(20))
                .build()
                .unwrap_or_else(|_| state.http.clone()),
            Err(e) => {
                return api_ok(
                    json!({"success": false, "error": format!("invalid proxy url: {e}")}),
                )
            }
        }
    };
    let started = Instant::now();
    let (ok, status, message) = match client
        .get(target_url)
        .timeout(Duration::from_secs(20))
        .send()
        .await
    {
        Ok(r) => {
            let s = r.status().as_u16();
            let _ = r.bytes().await;
            ((200..300).contains(&s), s, format!("HTTP {s}"))
        }
        Err(e) => (false, 0, format!("network error: {e}")),
    };
    let latency = started.elapsed().as_millis() as u64;
    let test_status = if ok {
        format!("ok ({latency}ms)")
    } else {
        format!("failed: {message}")
    };
    let _ = sqlx::query("UPDATE proxyPools SET testStatus=?, updatedAt=? WHERE id=?")
        .bind(&test_status)
        .bind(db::now_iso())
        .bind(&id)
        .execute(&state.pool)
        .await;
    api_ok(
        json!({"success": ok, "ok": ok, "status": status, "latencyMs": latency, "message": message, "testStatus": test_status}),
    )
}

/// Deploy proxy ke platform eksternal — tidak diimplementasikan di build Rust (butuh CLI/token platform).
pub async fn deploy_proxy_pool_unsupported(
    State(_state): State<AppState>,
    _auth: DashboardAuth,
) -> Response {
    api_error(501, "proxy-pool deploy is not available in the Rust build; add the deployed proxy URL manually as a proxy pool entry")
}

/// POST /api/providers/web-login — login browser (playwright) tidak tersedia di build Rust.
pub async fn web_login_unsupported(
    State(_state): State<AppState>,
    _auth: DashboardAuth,
    Json(_body): Json<Value>,
) -> Response {
    api_error(501, "web login (browser automation) is not available in the Rust build; use token/cookie import for web providers")
}
