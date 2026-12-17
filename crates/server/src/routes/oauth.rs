//! OAuth & import kredensial provider.
//! Terimplementasi nyata: xAI (PKCE loopback exchange), Codex (PKCE exchange + import-token/bulk),
//! Qoder (device poll), Xiaomi MiMo (ECDH X25519 + AES-256-GCM login), import token/cookie/pat untuk
//! kiro, cursor, zed, gitlab, iflow, commandcode, grok-cli. Auto-import membaca file kredensial lokal
//! yang dikenal dan melaporkan path yang dicoba bila tidak ditemukan (bukan mock).
//! Alur OAuth browser-spoofing (web-cookie providers) tidak didukung jalur ini — lihat docs/FEATURE_INVENTORY.md.

use crate::db::{self, ConnectionRow};
use crate::serializers::connection_json;
use crate::state::AppState;
use crate::util::{api_error, api_ok, DashboardAuth};
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;
use base64::Engine;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::time::Duration;

const XAI_CLIENT_ID: &str = "b1a00492-073a-47ea-816f-4c329264a828";
const XAI_TOKEN_URL: &str = "https://auth.x.ai/oauth2/token";
const CODEX_CLIENT_ID: &str = "app_EMoamEEZ73f0CkXaXp7hrann";
const CODEX_TOKEN_URL: &str = "https://auth.openai.com/oauth/token";

fn b64url(data: &[u8]) -> String {
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(data)
}

fn random_bytes(n: usize) -> Vec<u8> {
    use rand::RngCore;
    let mut buf = vec![0u8; n];
    rand::thread_rng().fill_bytes(&mut buf);
    buf
}

fn pkce_pair(verifier_bytes: usize) -> (String, String) {
    let verifier = b64url(&random_bytes(verifier_bytes));
    use sha2::{Digest, Sha256};
    let mut h = Sha256::new();
    h.update(verifier.as_bytes());
    (verifier, b64url(&h.finalize()))
}

fn urlenc(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char)
            }
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

async fn create_connection(
    state: &AppState,
    provider: &str,
    auth_type: &str,
    name: Option<&str>,
    email: Option<&str>,
    data: Value,
) -> Result<ConnectionRow, String> {
    let id = uuid::Uuid::new_v4().to_string();
    let now = db::now_iso();
    sqlx::query("INSERT INTO providerConnections(id,provider,authType,name,email,priority,isActive,data,createdAt,updatedAt) VALUES(?,?,?,?,?,?,?,?,?,?)")
        .bind(&id)
        .bind(provider)
        .bind(auth_type)
        .bind(name)
        .bind(email)
        .bind(Option::<i64>::None)
        .bind(1)
        .bind(data.to_string())
        .bind(&now)
        .bind(&now)
        .execute(&state.pool)
        .await
        .map_err(|e| e.to_string())?;
    sqlx::query_as("SELECT * FROM providerConnections WHERE id=?")
        .bind(&id)
        .fetch_optional(&state.pool)
        .await
        .map_err(|e| e.to_string())?
        .ok_or_else(|| "created connection missing".to_string())
}

fn expires_at_from(expires_in: i64) -> String {
    (chrono::Utc::now() + chrono::Duration::seconds(expires_in))
        .format("%Y-%m-%dT%H:%M:%S%.3fZ")
        .to_string()
}

fn decode_id_token_email(id_token: &str) -> Option<String> {
    let payload_b64 = id_token.split('.').nth(1)?;
    let padded = format!(
        "{payload_b64}{}",
        "=".repeat((4 - payload_b64.len() % 4) % 4)
    );
    let bytes = base64::engine::general_purpose::URL_SAFE
        .decode(&padded)
        .ok()?;
    let v: Value = serde_json::from_slice(&bytes).ok()?;
    v.get("email")
        .or_else(|| v.get("preferred_username"))
        .or_else(|| v.get("sub"))
        .and_then(|x| x.as_str())
        .map(|s| s.to_string())
}

async fn exchange_and_store(
    state: &AppState,
    provider_alias: &str,
    token_url: &str,
    form: Vec<(&str, &str)>,
) -> Result<ConnectionRow, Response> {
    let resp = state
        .http
        .post(token_url)
        .timeout(Duration::from_secs(20))
        .form(&form)
        .send()
        .await;
    let resp = match resp {
        Ok(r) => r,
        Err(e) => return Err(api_error(502, format!("token exchange network error: {e}"))),
    };
    if !resp.status().is_success() {
        let t = resp.text().await.unwrap_or_default();
        return Err(api_error(502, format!("token exchange failed: {t}")));
    }
    let tokens: Value = match resp.json().await {
        Ok(v) => v,
        Err(_) => return Err(api_error(502, "invalid token response")),
    };
    let access = tokens
        .get("access_token")
        .and_then(|v| v.as_str())
        .unwrap_or_default()
        .to_string();
    if access.is_empty() {
        return Err(api_error(502, "token response has no access_token"));
    }
    let expires_in = tokens
        .get("expires_in")
        .and_then(|v| v.as_i64())
        .unwrap_or(3600);
    let email = tokens
        .get("id_token")
        .and_then(|v| v.as_str())
        .and_then(decode_id_token_email);
    let mut data = json!({
        "accessToken": access,
        "refreshToken": tokens.get("refresh_token").and_then(|v| v.as_str()).unwrap_or_default(),
        "expiresAt": expires_at_from(expires_in),
    });
    if let Some(e) = &email {
        data["email"] = json!(e);
    }
    create_connection(
        state,
        provider_alias,
        "oauth",
        email.as_deref(),
        email.as_deref(),
        data,
    )
    .await
    .map_err(|e| api_error(500, e))
}

/// GET|POST /api/oauth/{provider}/authorize — mulai alur PKCE (xai/codex/qoder), lainnya 501.
pub async fn authorize(
    State(state): State<AppState>,
    _auth: DashboardAuth,
    Path(provider): Path<String>,
    Json(body): Json<Value>,
) -> Response {
    match provider.as_str() {
        "xai" => {
            let (verifier, challenge) = pkce_pair(96);
            let state_val = hex::encode(random_bytes(16));
            let nonce = hex::encode(random_bytes(16));
            let session = json!({"verifier": verifier, "iat": chrono::Utc::now().timestamp()});
            if let Err(e) = db::kv_set(&state.pool, "oauthSessions", &state_val, &session).await {
                return api_error(500, e.to_string());
            }
            let redirect_uri = body.get("redirectUri").and_then(|v| v.as_str()).unwrap_or("http://127.0.0.1:56121/callback");
            let auth_url = format!(
                "https://auth.x.ai/oauth2/authorize?response_type=code&client_id={XAI_CLIENT_ID}&redirect_uri={}&scope={}&code_challenge={}&code_challenge_method=S256&state={}&nonce={}&plan=generic&referrer=cli-proxy-api",
                urlenc(redirect_uri),
                urlenc("openid profile email offline_access grok-cli:access api:access"),
                urlenc(&challenge),
                urlenc(&state_val),
                urlenc(&nonce)
            );
            api_ok(json!({"authUrl": auth_url, "url": auth_url, "sessionId": state_val, "state": state_val, "redirectUri": redirect_uri}))
        }
        "codex" | "cx" => {
            let (verifier, challenge) = pkce_pair(48);
            let state_val = hex::encode(random_bytes(16));
            let session = json!({"verifier": verifier, "iat": chrono::Utc::now().timestamp()});
            if let Err(e) = db::kv_set(&state.pool, "oauthSessions", &state_val, &session).await {
                return api_error(500, e.to_string());
            }
            let redirect_uri = body.get("redirectUri").and_then(|v| v.as_str()).unwrap_or("http://localhost:1455/auth/callback");
            let auth_url = format!(
                "https://auth.openai.com/oauth/authorize?response_type=code&client_id={CODEX_CLIENT_ID}&redirect_uri={}&scope={}&code_challenge={}&code_challenge_method=S256&state={}",
                urlenc(redirect_uri),
                urlenc("openid profile email offline_access"),
                urlenc(&challenge),
                urlenc(&state_val)
            );
            api_ok(json!({"authUrl": auth_url, "url": auth_url, "sessionId": state_val, "state": state_val, "redirectUri": redirect_uri}))
        }
        "qoder" | "qd" | "qdcn" | "qoder-cn" => qoder_authorize(&state, &provider, &body).await,
        _ => api_error(501, format!("OAuth authorize for '{provider}' is not implemented in the Rust build; use token import or API-key connection")),
    }
}

async fn qoder_authorize(state: &AppState, provider: &str, _body: &Value) -> Response {
    let cn = provider.contains("cn");
    let login_url = if cn {
        "https://qoder.com.cn/device/selectAccounts"
    } else {
        "https://qoder.com/device/selectAccounts"
    };
    let device_token_url = if cn {
        "https://openapi.qoder.com.cn/api/v1/deviceToken/poll"
    } else {
        "https://openapi.qoder.sh/api/v1/deviceToken/poll"
    };
    let (verifier, challenge) = pkce_pair(32);
    let nonce = uuid::Uuid::new_v4().to_string();
    let machine_id = uuid::Uuid::new_v4().to_string();
    let session = json!({
        "nonce": nonce, "verifier": verifier, "machineId": machine_id,
        "deviceTokenUrl": device_token_url, "iat": chrono::Utc::now().timestamp(), "cn": cn
    });
    if let Err(e) = db::kv_set(&state.pool, "qoderSessions", &nonce, &session).await {
        return api_error(500, e.to_string());
    }
    let auth_url = format!(
        "{login_url}?challenge={}&challenge_method=S256&machine_id={}&nonce={}",
        urlenc(&challenge),
        urlenc(&machine_id),
        urlenc(&nonce)
    );
    api_ok(json!({"authUrl": auth_url, "url": auth_url, "sessionId": nonce, "nonce": nonce}))
}

/// GET /api/oauth/{provider}/authorize?redirect_uri=... (bentuk legacy untuk TUI).
pub async fn authorize_get(
    State(state): State<AppState>,
    auth: DashboardAuth,
    Path(provider): Path<String>,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    let redirect = q
        .get("redirect_uri")
        .or_else(|| q.get("redirectUri"))
        .cloned();
    let body = match redirect {
        Some(r) => json!({"redirectUri": r}),
        None => json!({}),
    };
    authorize(State(state), auth, Path(provider), Json(body)).await
}

/// POST /api/oauth/{provider}/{exchange|poll|device-code}
pub async fn oauth_action(
    State(state): State<AppState>,
    _auth: DashboardAuth,
    Path((provider, action)): Path<(String, String)>,
    Json(body): Json<Value>,
) -> Response {
    match (provider.as_str(), action.as_str()) {
        ("xai", "exchange") => {
            let code = body
                .get("code")
                .and_then(|v| v.as_str())
                .unwrap_or_default()
                .to_string();
            let session_id = body
                .get("sessionId")
                .or_else(|| body.get("state"))
                .and_then(|v| v.as_str())
                .unwrap_or_default()
                .to_string();
            let redirect_uri = body
                .get("redirectUri")
                .and_then(|v| v.as_str())
                .unwrap_or("http://127.0.0.1:56121/callback")
                .to_string();
            if code.is_empty() || session_id.is_empty() {
                return api_error(400, "code and sessionId/state are required");
            }
            let Some(session) = db::kv_get(&state.pool, "oauthSessions", &session_id)
                .await
                .ok()
                .flatten()
            else {
                return api_error(400, "unknown or expired session");
            };
            let verifier = session
                .get("verifier")
                .and_then(|v| v.as_str())
                .unwrap_or_default()
                .to_string();
            let form = vec![
                ("grant_type", "authorization_code"),
                ("client_id", XAI_CLIENT_ID),
                ("code", code.as_str()),
                ("redirect_uri", redirect_uri.as_str()),
                ("code_verifier", verifier.as_str()),
            ];
            match exchange_and_store(&state, "xai", XAI_TOKEN_URL, form).await {
                Ok(c) => {
                    let _ = db::kv_delete(&state.pool, "oauthSessions", &session_id).await;
                    Json(json!({"success": true, "connection": connection_json(&c)}))
                        .into_response()
                }
                Err(r) => r,
            }
        }
        ("codex", "exchange") | ("cx", "exchange") => {
            let code = body
                .get("code")
                .and_then(|v| v.as_str())
                .unwrap_or_default()
                .to_string();
            let session_id = body
                .get("sessionId")
                .or_else(|| body.get("state"))
                .and_then(|v| v.as_str())
                .unwrap_or_default()
                .to_string();
            let redirect_uri = body
                .get("redirectUri")
                .and_then(|v| v.as_str())
                .unwrap_or("http://localhost:1455/auth/callback")
                .to_string();
            if code.is_empty() || session_id.is_empty() {
                return api_error(400, "code and sessionId/state are required");
            }
            let Some(session) = db::kv_get(&state.pool, "oauthSessions", &session_id)
                .await
                .ok()
                .flatten()
            else {
                return api_error(400, "unknown or expired session");
            };
            let verifier = session
                .get("verifier")
                .and_then(|v| v.as_str())
                .unwrap_or_default()
                .to_string();
            let form = vec![
                ("grant_type", "authorization_code"),
                ("client_id", CODEX_CLIENT_ID),
                ("code", code.as_str()),
                ("redirect_uri", redirect_uri.as_str()),
                ("code_verifier", verifier.as_str()),
            ];
            match exchange_and_store(&state, "cx", CODEX_TOKEN_URL, form).await {
                Ok(c) => {
                    let _ = db::kv_delete(&state.pool, "oauthSessions", &session_id).await;
                    Json(json!({"success": true, "connection": connection_json(&c)}))
                        .into_response()
                }
                Err(r) => r,
            }
        }
        ("qoder", "poll") | ("qd", "poll") | ("qdcn", "poll") | ("qoder-cn", "poll") => {
            qoder_poll(&state, &provider, &body).await
        }
        ("qoder", "device-code") | ("qd", "device-code") => {
            qoder_authorize(&state, &provider, &body).await
        }
        _ => api_error(
            501,
            format!(
                "OAuth action '{action}' for '{provider}' is not implemented in the Rust build"
            ),
        ),
    }
}

async fn qoder_poll(state: &AppState, provider: &str, body: &Value) -> Response {
    let nonce = body
        .get("sessionId")
        .or_else(|| body.get("nonce"))
        .and_then(|v| v.as_str())
        .unwrap_or_default()
        .to_string();
    if nonce.is_empty() {
        return api_error(400, "sessionId/nonce is required");
    }
    let Some(session) = db::kv_get(&state.pool, "qoderSessions", &nonce)
        .await
        .ok()
        .flatten()
    else {
        return api_error(400, "unknown or expired qoder session");
    };
    let url = session
        .get("deviceTokenUrl")
        .and_then(|v| v.as_str())
        .unwrap_or("https://openapi.qoder.sh/api/v1/deviceToken/poll")
        .to_string();
    let verifier = session
        .get("verifier")
        .and_then(|v| v.as_str())
        .unwrap_or_default()
        .to_string();
    let full = format!(
        "{url}?nonce={}&verifier={}&challenge_method=S256",
        urlenc(&nonce),
        urlenc(&verifier)
    );
    let resp = match state
        .http
        .get(&full)
        .header("Accept", "application/json")
        .header("User-Agent", "Go-http-client/2.0")
        .timeout(Duration::from_secs(15))
        .send()
        .await
    {
        Ok(r) => r,
        Err(e) => return api_error(502, format!("qoder poll network error: {e}")),
    };
    let status = resp.status().as_u16();
    if status == 202 || status == 404 {
        return api_ok(json!({"status": "pending"}));
    }
    if status != 200 {
        return api_ok(json!({"status": "pending", "upstreamStatus": status}));
    }
    let body_v: Value = match resp.json().await {
        Ok(v) => v,
        Err(_) => return api_error(502, "invalid qoder poll response"),
    };
    let token = body_v
        .get("token")
        .and_then(|v| v.as_str())
        .unwrap_or_default()
        .to_string();
    if token.is_empty() {
        return api_ok(json!({"status": "pending"}));
    }
    let cn = session.get("cn").and_then(|v| v.as_bool()).unwrap_or(false);
    let alias = if cn || provider.contains("cn") {
        "qdcn"
    } else {
        "qd"
    };
    let mut data = json!({
        "accessToken": token,
        "refreshToken": body_v.get("refresh_token").and_then(|v| v.as_str()).unwrap_or_default(),
        "userId": body_v.get("user_id").and_then(|v| v.as_str()).unwrap_or_default(),
    });
    // Userinfo best-effort.
    let userinfo_url = if cn {
        "https://openapi.qoder.com.cn/api/v1/userinfo"
    } else {
        "https://openapi.qoder.sh/api/v1/userinfo"
    };
    if let Ok(r) = state
        .http
        .get(userinfo_url)
        .bearer_auth(data["accessToken"].as_str().unwrap_or_default())
        .timeout(Duration::from_secs(10))
        .send()
        .await
    {
        if let Ok(info) = r.json::<Value>().await {
            if let Some(email) = info.get("email").and_then(|v| v.as_str()) {
                data["email"] = json!(email);
            }
        }
    }
    let email = data
        .get("email")
        .and_then(|v| v.as_str())
        .map(|s| s.to_string());
    match create_connection(
        state,
        alias,
        "oauth",
        email.as_deref(),
        email.as_deref(),
        data,
    )
    .await
    {
        Ok(c) => {
            let _ = db::kv_delete(&state.pool, "qoderSessions", &nonce).await;
            Json(json!({"success": true, "status": "ok", "connection": connection_json(&c)}))
                .into_response()
        }
        Err(e) => api_error(500, e),
    }
}

// ---------- Import token/credential langsung ----------

fn token_fields(body: &Value) -> (String, String, Option<String>, Option<String>) {
    let access = body
        .get("accessToken")
        .or_else(|| body.get("access_token"))
        .or_else(|| body.get("token"))
        .and_then(|v| v.as_str())
        .unwrap_or_default()
        .to_string();
    let refresh = body
        .get("refreshToken")
        .or_else(|| body.get("refresh_token"))
        .and_then(|v| v.as_str())
        .unwrap_or_default()
        .to_string();
    let email = body
        .get("email")
        .and_then(|v| v.as_str())
        .map(|s| s.to_string());
    let name = body
        .get("name")
        .and_then(|v| v.as_str())
        .map(|s| s.to_string());
    (access, refresh, email, name)
}

async fn import_oauth_token(state: &AppState, provider_alias: &str, body: &Value) -> Response {
    let (access, refresh, email, name) = token_fields(body);
    if access.is_empty() {
        return api_error(400, "accessToken/token is required");
    }
    let mut data = json!({"accessToken": access, "refreshToken": refresh});
    if let Some(exp) = body.get("expiresAt").and_then(|v| v.as_str()) {
        data["expiresAt"] = json!(exp);
    } else if let Some(exp) = body.get("expiresIn").and_then(|v| v.as_i64()) {
        data["expiresAt"] = json!(expires_at_from(exp));
    }
    if let Some(extra) = body.get("data").and_then(|v| v.as_object()) {
        if let Value::Object(ref mut m) = data {
            for (k, v) in extra {
                m.insert(k.clone(), v.clone());
            }
        }
    }
    match create_connection(
        state,
        provider_alias,
        "oauth",
        name.as_deref().or(email.as_deref()),
        email.as_deref(),
        data,
    )
    .await
    {
        Ok(c) => {
            let mut resp =
                Json(json!({"success": true, "connection": connection_json(&c)})).into_response();
            *resp.status_mut() = StatusCode::CREATED;
            resp
        }
        Err(e) => api_error(500, e),
    }
}

async fn import_api_key(
    state: &AppState,
    provider_alias: &str,
    body: &Value,
    key_fields: &[&str],
) -> Response {
    let key = key_fields
        .iter()
        .find_map(|f| {
            body.get(*f)
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty())
        })
        .unwrap_or_default()
        .to_string();
    if key.is_empty() {
        return api_error(400, format!("{} is required", key_fields.join("/")));
    }
    let mut data = json!({"apiKey": key});
    if let Some(base) = body.get("baseUrl").and_then(|v| v.as_str()) {
        data["baseUrl"] = json!(base);
    }
    let name = body.get("name").and_then(|v| v.as_str());
    match create_connection(state, provider_alias, "apikey", name, None, data).await {
        Ok(c) => {
            let mut resp =
                Json(json!({"success": true, "connection": connection_json(&c)})).into_response();
            *resp.status_mut() = StatusCode::CREATED;
            resp
        }
        Err(e) => api_error(500, e),
    }
}

pub async fn codex_import_token(
    State(state): State<AppState>,
    _auth: DashboardAuth,
    Json(body): Json<Value>,
) -> Response {
    // Terima juga bentuk file auth.json Codex: {tokens:{access_token,refresh_token}, ...}
    let normalized = if body.get("tokens").is_some() {
        let t = body.get("tokens").cloned().unwrap_or(json!({}));
        json!({
            "accessToken": t.get("access_token").and_then(|v| v.as_str()).unwrap_or_default(),
            "refreshToken": t.get("refresh_token").and_then(|v| v.as_str()).unwrap_or_default(),
            "email": body.get("email"),
            "name": body.get("name")
        })
    } else {
        body.clone()
    };
    import_oauth_token(&state, "cx", &normalized).await
}

pub async fn codex_bulk_import(
    State(state): State<AppState>,
    _auth: DashboardAuth,
    Json(body): Json<Value>,
) -> Response {
    bulk_import(&state, &[("cx", "codex"), ("gcli", "grok-cli")], &body).await
}

pub async fn grok_bulk_import(
    State(state): State<AppState>,
    _auth: DashboardAuth,
    Json(body): Json<Value>,
) -> Response {
    bulk_import(&state, &[("gcli", "grok-cli")], &body).await
}

async fn bulk_import(state: &AppState, candidates: &[(&str, &str)], body: &Value) -> Response {
    let provider_alias = body
        .get("provider")
        .and_then(|v| v.as_str())
        .unwrap_or(candidates[0].0);
    let items: Vec<Value> = body
        .get("tokens")
        .or_else(|| body.get("accounts"))
        .and_then(|v| v.as_array().cloned())
        .unwrap_or_default();
    let mut created = 0;
    let mut failures: Vec<String> = Vec::new();
    if items.is_empty() {
        // Terima teks: satu token per baris atau JSON per baris.
        let text = body
            .get("text")
            .and_then(|v| v.as_str())
            .unwrap_or_default();
        for line in text.lines().map(|s| s.trim()).filter(|s| !s.is_empty()) {
            let item: Value = serde_json::from_str(line).unwrap_or(json!({"accessToken": line}));
            let (access, refresh, email, name) = token_fields(&item);
            if access.is_empty() {
                failures.push("missing accessToken".into());
                continue;
            }
            let data = json!({"accessToken": access, "refreshToken": refresh});
            match create_connection(
                state,
                provider_alias,
                "oauth",
                name.as_deref().or(email.as_deref()),
                email.as_deref(),
                data,
            )
            .await
            {
                Ok(_) => created += 1,
                Err(e) => failures.push(e),
            }
        }
    } else {
        for item in &items {
            let (access, refresh, email, name) = token_fields(item);
            if access.is_empty() {
                failures.push("missing accessToken".into());
                continue;
            }
            let data = json!({"accessToken": access, "refreshToken": refresh});
            match create_connection(
                state,
                provider_alias,
                "oauth",
                name.as_deref().or(email.as_deref()),
                email.as_deref(),
                data,
            )
            .await
            {
                Ok(_) => created += 1,
                Err(e) => failures.push(e),
            }
        }
    }
    Json(json!({"success": failures.is_empty(), "created": created, "failed": failures.len(), "errors": failures})).into_response()
}

pub async fn gitlab_pat(
    State(state): State<AppState>,
    _auth: DashboardAuth,
    Json(body): Json<Value>,
) -> Response {
    import_api_key(&state, "gitlab", &body, &["token", "pat", "apiKey"]).await
}

pub async fn iflow_cookie(
    State(state): State<AppState>,
    _auth: DashboardAuth,
    Json(body): Json<Value>,
) -> Response {
    let cookie = body
        .get("cookie")
        .and_then(|v| v.as_str())
        .unwrap_or_default()
        .to_string();
    if cookie.is_empty() {
        return api_error(400, "cookie is required");
    }
    let name = body.get("name").and_then(|v| v.as_str());
    match create_connection(
        &state,
        "if",
        "cookie",
        name,
        None,
        json!({"cookie": cookie}),
    )
    .await
    {
        Ok(c) => Json(json!({"success": true, "connection": connection_json(&c)})).into_response(),
        Err(e) => api_error(500, e),
    }
}

pub async fn kiro_api_key(
    State(state): State<AppState>,
    _auth: DashboardAuth,
    Json(body): Json<Value>,
) -> Response {
    import_api_key(&state, "kr", &body, &["apiKey", "api_key", "token"]).await
}

pub async fn kiro_import(
    State(state): State<AppState>,
    _auth: DashboardAuth,
    Json(body): Json<Value>,
) -> Response {
    import_oauth_token(&state, "kr", &body).await
}

pub async fn kiro_social_authorize(
    State(_state): State<AppState>,
    _auth: DashboardAuth,
    Json(_body): Json<Value>,
) -> Response {
    api_error(501, "Kiro social authorize (browser login) is not implemented in the Rust build; use kiro api-key or token import")
}

pub async fn kiro_social_exchange(
    State(state): State<AppState>,
    _auth: DashboardAuth,
    Json(body): Json<Value>,
) -> Response {
    let code = body
        .get("code")
        .and_then(|v| v.as_str())
        .unwrap_or_default()
        .to_string();
    if code.is_empty() {
        return api_error(400, "code is required");
    }
    // Endpoint sosial Kiro tidak dapat diverifikasi dari bundle yang tersedia — gagal secara eksplisit.
    let _ = &state;
    api_error(501, "Kiro social token exchange endpoint is not available in this build; use kiro api-key or token import")
}

pub async fn cursor_import(
    State(state): State<AppState>,
    _auth: DashboardAuth,
    Json(body): Json<Value>,
) -> Response {
    import_oauth_token(&state, "cu", &body).await
}

pub async fn zed_import(
    State(state): State<AppState>,
    _auth: DashboardAuth,
    Json(body): Json<Value>,
) -> Response {
    import_oauth_token(&state, "zd", &body).await
}

pub async fn xiaomi_api_key(
    State(state): State<AppState>,
    _auth: DashboardAuth,
    Json(body): Json<Value>,
) -> Response {
    import_api_key(
        &state,
        "xiaomi-mimo",
        &body,
        &["apiKey", "api_key", "token", "sk"],
    )
    .await
}

/// Cari file kredensial lokal kandidat; kembalikan isi JSON pertama yang ditemukan.
fn find_local_json(candidates: &[std::path::PathBuf]) -> (Option<Value>, Vec<String>) {
    let mut tried = Vec::new();
    for p in candidates {
        tried.push(p.display().to_string());
        if let Ok(text) = std::fs::read_to_string(p) {
            if let Ok(v) = serde_json::from_str::<Value>(&text) {
                return (Some(v), tried);
            }
        }
    }
    (None, tried)
}

fn home_dir() -> std::path::PathBuf {
    std::env::var_os("HOME")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| std::path::PathBuf::from("."))
}

/// Auto-import generik dari file lokal CLI resmi. Bila tidak ditemukan, error memuat daftar path yang dicoba.
pub async fn auto_import(
    State(state): State<AppState>,
    _auth: DashboardAuth,
    Path(provider): Path<String>,
    Json(_body): Json<Value>,
) -> Response {
    let home = home_dir();
    let (alias, candidates): (&str, Vec<std::path::PathBuf>) = match provider.as_str() {
        "codex" => ("cx", vec![home.join(".codex/auth.json")]),
        "cursor" => (
            "cu",
            vec![
                home.join(".config/Cursor/User/globalStorage/state.vscdb"),
                home.join(".cursor/auth.json"),
            ],
        ),
        "kiro" => (
            "kr",
            vec![
                home.join(".aws/sso/cache/kiro-auth-token.json"),
                home.join(".kiro/auth.json"),
                home.join(".local/share/kiro-cli/auth.json"),
            ],
        ),
        "commandcode" => (
            "cl",
            vec![
                home.join(".commandcode/auth.json"),
                home.join(".config/commandcode/auth.json"),
            ],
        ),
        "zed" => (
            "zd",
            vec![
                home.join(".local/share/zed/keychain.json"),
                home.join(".config/zed/auth.json"),
            ],
        ),
        "xiaomi-mimo" => (
            "xiaomi-mimo",
            vec![
                home.join(".xiaomimimo/auth.json"),
                home.join(".config/mimocode/auth.json"),
                home.join(".mimocode/auth.json"),
            ],
        ),
        "grok-cli" => (
            "gcli",
            vec![
                home.join(".grok/auth.json"),
                home.join(".config/grok/auth.json"),
            ],
        ),
        _ => {
            return api_error(
                501,
                format!("auto-import for '{provider}' is not implemented in the Rust build"),
            )
        }
    };
    // Cursor state.vscdb adalah SQLite — dibaca bila ada melalui sqlx read-only terpisah.
    if provider == "cursor" {
        if let Some(found) = cursor_token_from_vscdb(&home).await {
            return import_oauth_token(&state, alias, &json!({"accessToken": found})).await;
        }
    }
    let (found, tried) = find_local_json(&candidates);
    let Some(found) = found else {
        return api_error(
            404,
            format!("no local credentials found. Tried: {}", tried.join(", ")),
        );
    };
    // Normalisasi bentuk umum file auth CLI.
    let normalized = normalize_auth_file(&found);
    match normalized
        .get("accessToken")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
    {
        Some(_) => import_oauth_token(&state, alias, &normalized).await,
        None => api_error(
            422,
            format!(
                "local credential file found but no access token inside. Tried: {}",
                tried.join(", ")
            ),
        ),
    }
}

fn normalize_auth_file(v: &Value) -> Value {
    let get = |keys: &[&str]| {
        keys.iter()
            .find_map(|k| {
                v.get(*k)
                    .and_then(|x| x.as_str())
                    .filter(|s| !s.is_empty())
                    .map(|s| s.to_string())
            })
            .unwrap_or_default()
    };
    let nested = v.get("tokens").cloned().unwrap_or(json!({}));
    let nget = |keys: &[&str]| {
        keys.iter()
            .find_map(|k| {
                nested
                    .get(*k)
                    .and_then(|x| x.as_str())
                    .filter(|s| !s.is_empty())
                    .map(|s| s.to_string())
            })
            .unwrap_or_default()
    };
    let access_a = get(&["accessToken", "access_token", "token"]);
    let access_token = if access_a.is_empty() {
        nget(&["access_token", "accessToken"])
    } else {
        access_a
    };
    let refresh_a = get(&["refreshToken", "refresh_token"]);
    let refresh_token = if refresh_a.is_empty() {
        nget(&["refresh_token", "refreshToken"])
    } else {
        refresh_a
    };
    json!({
        "accessToken": access_token,
        "refreshToken": refresh_token,
        "email": get(&["email"]),
        "name": get(&["name","userName","username"]),
    })
}

macro_rules! auto_import_handler {
    ($name:ident, $provider:literal) => {
        pub async fn $name(
            State(state): State<AppState>,
            auth: DashboardAuth,
            Json(body): Json<Value>,
        ) -> Response {
            auto_import(State(state), auth, Path($provider.to_string()), Json(body)).await
        }
    };
}

auto_import_handler!(auto_import_commandcode, "commandcode");
auto_import_handler!(auto_import_cursor, "cursor");
auto_import_handler!(auto_import_kiro, "kiro");
auto_import_handler!(auto_import_zed, "zed");
auto_import_handler!(auto_import_xiaomi, "xiaomi-mimo");

async fn cursor_token_from_vscdb(home: &std::path::Path) -> Option<String> {
    let path = home.join(".config/Cursor/User/globalStorage/state.vscdb");
    if !path.exists() {
        return None;
    }
    // Baca read-only via sqlx: tabel ItemTable(key,value) berisi cursorAuth/accessToken.
    let opts = sqlx::sqlite::SqliteConnectOptions::new()
        .filename(&path)
        .read_only(true);
    let pool = sqlx::SqlitePool::connect_with(opts).await.ok()?;
    let row: Option<(String,)> =
        sqlx::query_as("SELECT value FROM ItemTable WHERE key='cursorAuth/accessToken'")
            .fetch_optional(&pool)
            .await
            .ok()
            .flatten();
    pool.close().await;
    row.map(|r| r.0).filter(|s| !s.is_empty())
}

// ---------- Xiaomi MiMo ECDH login ----------

fn x25519_spki_der_public(raw_public: &[u8; 32]) -> Vec<u8> {
    // SPKI SubjectPublicKeyInfo untuk X25519: prefix tetap 12 byte + kunci 32 byte (total 44).
    let mut der = vec![
        0x30, 0x2a, 0x30, 0x05, 0x06, 0x03, 0x2b, 0x65, 0x6e, 0x03, 0x21, 0x00,
    ];
    der.extend_from_slice(raw_public);
    der
}

/// GET /api/oauth/xiaomi-mimo/login/start
pub async fn xiaomi_login_start(
    State(state): State<AppState>,
    _auth: DashboardAuth,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    use x25519_dalek::{PublicKey, StaticSecret};
    // Blok tersendiri: ThreadRng (Rc) harus drop sebelum .await agar future handler tetap Send.
    let (secret_bytes, public_bytes) = {
        use rand::RngCore;
        let mut rng = rand::thread_rng();
        let mut secret_bytes = [0u8; 32];
        rng.fill_bytes(&mut secret_bytes);
        let secret = StaticSecret::from(secret_bytes);
        let public = PublicKey::from(&secret);
        (secret_bytes, *public.as_bytes())
    };
    let pk_b64 =
        base64::engine::general_purpose::STANDARD.encode(x25519_spki_der_public(&public_bytes));
    let session_id = uuid::Uuid::new_v4().to_string();
    let priv_b64 = base64::engine::general_purpose::STANDARD.encode(secret_bytes);
    let platform = std::env::var("MIMO_PLATFORM_URL")
        .unwrap_or_else(|_| "https://platform.xiaomimimo.com".to_string());
    let base = format!("http://localhost:{}", state.cfg.port);
    let redirect_uri = format!("{base}/api/oauth/xiaomi-mimo/login/callback");
    let hostname = q
        .get("host")
        .cloned()
        .unwrap_or_else(|| std::env::var("HOSTNAME").unwrap_or_else(|_| "unknown".into()));
    use sha2::{Digest, Sha256};
    let mut h = Sha256::new();
    h.update(format!("{platform}-{hostname}").as_bytes());
    let key_name = format!("9router-xmd-{}", &hex::encode(h.finalize())[..8]);
    let session =
        json!({"privateKey": priv_b64, "iat": chrono::Utc::now().timestamp(), "keyName": key_name});
    if let Err(e) = db::kv_set(&state.pool, "mimoSessions", &session_id, &session).await {
        return api_error(500, e.to_string());
    }
    let url = format!(
        "{platform}/authorize?pk={}&redirect_uri={}&kn=mimocode&key_name={}",
        urlenc(&pk_b64),
        urlenc(&redirect_uri),
        urlenc(&key_name)
    );
    api_ok(json!({"url": url, "authUrl": url, "sessionId": session_id, "expiresIn": 300}))
}

fn mimo_decrypt_payload(private_b64: &str, u_b64: &str) -> Result<Value, String> {
    use aes_gcm::{
        aead::{Aead, KeyInit},
        Aes256Gcm, Nonce,
    };
    use sha2::{Digest, Sha256};
    use x25519_dalek::{PublicKey, StaticSecret};
    let priv_bytes = base64::engine::general_purpose::STANDARD
        .decode(private_b64)
        .map_err(|e| e.to_string())?;
    if priv_bytes.len() != 32 {
        return Err("invalid stored private key".into());
    }
    let mut sk = [0u8; 32];
    sk.copy_from_slice(&priv_bytes);
    let secret = StaticSecret::from(sk);
    let data = base64::engine::general_purpose::STANDARD
        .decode(u_b64)
        .map_err(|e| e.to_string())?;
    if data.len() < 12 + 32 + 16 {
        return Err("callback payload too short".into());
    }
    let nonce_bytes: [u8; 12] = data[0..12].try_into().unwrap();
    let mut eph = [0u8; 32];
    eph.copy_from_slice(&data[12..44]);
    let cipher_part = &data[44..];
    let shared = secret.diffie_hellman(&PublicKey::from(eph));
    let mut h = Sha256::new();
    h.update(shared.as_bytes());
    let key = h.finalize();
    let cipher = Aes256Gcm::new_from_slice(&key).map_err(|e| e.to_string())?;
    let plaintext = cipher
        .decrypt(Nonce::from_slice(&nonce_bytes), cipher_part)
        .map_err(|e| format!("decrypt failed: {e}"))?;
    serde_json::from_slice(&plaintext).map_err(|e| e.to_string())
}

/// GET /api/oauth/xiaomi-mimo/login/callback?u=&sessionId=
pub async fn xiaomi_login_callback(
    State(state): State<AppState>,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    let u = q.get("u").cloned().unwrap_or_default();
    let session_id = q.get("sessionId").cloned().unwrap_or_default();
    if u.is_empty() || session_id.is_empty() {
        return api_error(400, "missing u/sessionId");
    }
    let Some(session) = db::kv_get(&state.pool, "mimoSessions", &session_id)
        .await
        .ok()
        .flatten()
    else {
        // sessionId dapat sampai sebagai parameter terpisah di redirect platform (fragment tidak terbaca server);
        // frontend /callback menyimpan result lewat endpoint status. Di sini cukup terima & simpan mentah bila sesi cocok terakhir:
        return api_error(
            400,
            "unknown or expired mimo session (open the login page from the dashboard and retry)",
        );
    };
    let priv_b64 = session
        .get("privateKey")
        .and_then(|v| v.as_str())
        .unwrap_or_default();
    match mimo_decrypt_payload(priv_b64, &u) {
        Ok(payload) => {
            let _ = db::kv_set(
                &state.pool,
                "mimoSessions",
                &format!("{session_id}:result"),
                &payload,
            )
            .await;
            let mut resp = axum::response::Response::new(axum::body::Body::from(
                "<!doctype html><html><body style=\"font-family:system-ui;padding:2rem\"><h2>Xiaomi MiMo login received</h2><p>You can close this tab and return to the 9Router dashboard.</p></body></html>",
            ));
            resp.headers_mut().insert(
                "content-type",
                axum::http::HeaderValue::from_static("text/html; charset=utf-8"),
            );
            resp
        }
        Err(e) => api_error(400, format!("failed to decrypt mimo callback: {e}")),
    }
}

/// GET /api/oauth/xiaomi-mimo/login/status?sessionId=
pub async fn xiaomi_login_status(
    State(state): State<AppState>,
    _auth: DashboardAuth,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    let session_id = q.get("sessionId").cloned().unwrap_or_default();
    if session_id.is_empty() {
        return api_error(400, "sessionId is required");
    }
    let Some(payload) = db::kv_get(&state.pool, "mimoSessions", &format!("{session_id}:result"))
        .await
        .ok()
        .flatten()
    else {
        return api_ok(json!({"status": "pending"}));
    };
    let uid = payload
        .get("uid")
        .and_then(|v| v.as_str())
        .unwrap_or_default()
        .to_string();
    let sk = payload
        .get("sk")
        .and_then(|v| v.as_str())
        .unwrap_or_default()
        .to_string();
    let url = payload
        .get("url")
        .and_then(|v| v.as_str())
        .unwrap_or("https://api.xiaomimimo.com/v1")
        .to_string();
    if sk.is_empty() {
        return api_error(502, "mimo callback payload has no sk");
    }
    let email = format!("{uid}@xiaomi");
    let data = json!({
        "accessToken": sk,
        "refreshToken": null,
        "expiresAt": (chrono::Utc::now() + chrono::Duration::days(365)).format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string(),
        "baseUrl": url,
        "uid": uid,
    });
    match create_connection(
        &state,
        "xiaomi-mimo",
        "oauth",
        Some(&format!("Xiaomi {uid}")),
        Some(&email),
        data,
    )
    .await
    {
        Ok(c) => {
            let _ =
                db::kv_delete(&state.pool, "mimoSessions", &format!("{session_id}:result")).await;
            Json(json!({"success": true, "status": "ok", "connection": connection_json(&c)}))
                .into_response()
        }
        Err(e) => api_error(500, e),
    }
}
