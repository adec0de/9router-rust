//! Util HTTP server: error JSON konsisten, IP asli klien (logika custom-server legacy),
//! extractor autentikasi dashboard (JWT cookie `auth_token` / Bearer / header CLI-TUI),
//! extractor API key gateway, machine-id & cli-secret, serta helper masking.

use crate::db::{self, ApiKeyRow};
use crate::state::AppState;
use axum::extract::FromRequestParts;
use axum::http::{request::Parts, HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use nine_router_core::auth::{self, SessionClaims};
use serde_json::{json, Value};
use std::net::SocketAddr;

/// Response JSON error gaya dashboard legacy: {success:false,error:"..."}.
pub fn api_error(status: u16, message: impl Into<String>) -> Response {
    let code = StatusCode::from_u16(status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
    (
        code,
        Json(json!({"success": false, "error": message.into()})),
    )
        .into_response()
}

/// Response JSON error gaya OpenAI (gateway /v1).
pub fn gw_error(status: u16, message: impl Into<String>) -> Response {
    let code = StatusCode::from_u16(status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
    (code, Json(json!({"error": {"message": message.into(), "type": "invalid_request_error", "code": status}}))).into_response()
}

/// Sukses dashboard: {success:true, ...}.
pub fn api_ok(extra: Value) -> Response {
    let mut base = json!({"success": true});
    if let Value::Object(map) = extra {
        if let Value::Object(ref mut b) = base {
            b.extend(map);
        }
    }
    (StatusCode::OK, Json(base)).into_response()
}

/// IP klien sebenarnya — porting logika custom-server.js legacy:
/// header forwarding hanya dipercaya bila peer TCP adalah loopback (local reverse proxy).
pub fn real_ip(headers: &HeaderMap, peer: Option<SocketAddr>) -> String {
    let socket_ip = peer.map(|p| p.ip().to_string()).unwrap_or_default();
    let is_loopback_peer = peer.map(|p| p.ip().is_loopback()).unwrap_or(false);
    if is_loopback_peer {
        if let Some(xri) = headers.get("x-real-ip").and_then(|v| v.to_str().ok()) {
            if !xri.trim().is_empty() {
                return xri.trim().to_string();
            }
        }
        if let Some(xff) = headers.get("x-forwarded-for").and_then(|v| v.to_str().ok()) {
            let first = xff.split(',').next().unwrap_or("").trim();
            if !first.is_empty() {
                return first.to_string();
            }
        }
    }
    if socket_ip.is_empty() {
        "unknown".to_string()
    } else {
        socket_ip
    }
}

fn header_str<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers
        .get(name)
        .and_then(|v| v.to_str().ok())
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
}

fn cookie_value(headers: &HeaderMap, name: &str) -> Option<String> {
    let cookie = header_str(headers, "cookie")?;
    for part in cookie.split(';') {
        let part = part.trim();
        if let Some(v) = part.strip_prefix(&format!("{name}=")) {
            return Some(v.trim().to_string());
        }
    }
    None
}

/// Token sesi dari cookie auth_token atau Authorization: Bearer.
pub fn session_token(headers: &HeaderMap) -> Option<String> {
    if let Some(c) = cookie_value(headers, auth::SESSION_COOKIE) {
        return Some(c);
    }
    header_str(headers, "authorization")
        .and_then(|a| a.strip_prefix("Bearer "))
        .map(|s| s.trim().to_string())
}

/// machine-id untuk API key & CLI token: file <data>/machine-id bila ada; di Linux fallback /etc/machine-id;
/// selain itu generate dan simpan per sesi proses (agar konsisten selama proses hidup).
pub fn machine_id(data_dir: &std::path::Path) -> String {
    let file = data_dir.join("machine-id");
    if let Ok(content) = std::fs::read_to_string(&file) {
        let trimmed = content.trim().to_string();
        if !trimmed.is_empty() {
            return trimmed;
        }
    }
    if cfg!(target_os = "linux") {
        if let Ok(content) = std::fs::read_to_string("/etc/machine-id") {
            let trimmed = content.trim().to_string();
            if !trimmed.is_empty() {
                let _ = std::fs::write(&file, &trimmed);
                return trimmed;
            }
        }
    }
    let generated = uuid::Uuid::new_v4().to_string();
    let _ = std::fs::create_dir_all(data_dir);
    let _ = std::fs::write(&file, &generated);
    generated
}

/// <data>/auth/cli-secret: baca bila ada, buat 32-byte hex 0600 bila belum (sama seperti legacy).
pub fn cli_secret(data_dir: &std::path::Path) -> String {
    let file = data_dir.join("auth").join("cli-secret");
    if let Ok(content) = std::fs::read_to_string(&file) {
        let trimmed = content.trim().to_string();
        if !trimmed.is_empty() {
            return trimmed;
        }
    }
    let generated =
        uuid::Uuid::new_v4().simple().to_string() + &uuid::Uuid::new_v4().simple().to_string();
    let _ = std::fs::create_dir_all(file.parent().unwrap_or(data_dir));
    let _ = std::fs::write(&file, &generated);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o600));
    }
    generated
}

/// Apakah header x-9r-cli-token cocok (TUI lokal legacy)?
pub fn is_cli_token_valid(state: &AppState, headers: &HeaderMap) -> bool {
    let Some(presented) = header_str(headers, "x-9r-cli-token") else {
        return false;
    };
    let mid = machine_id(&state.cfg.data_dir);
    let expected = auth::cli_token(&mid, &cli_secret(&state.cfg.data_dir));
    presented == expected
}

/// Ekstractor autentikasi dashboard. Bila requireLogin=false semua request lolos sebagai admin lokal.
#[allow(dead_code)] // klaim disimpan untuk logging/RBAC masa depan; saat ini hanya gerbang auth.
pub struct DashboardAuth(pub SessionClaims);

impl Default for DashboardAuth {
    fn default() -> Self {
        DashboardAuth(SessionClaims {
            authenticated: true,
            sub: "admin".into(),
            role: "admin".into(),
            iat: 0,
            exp: 0,
            oidc_name: None,
            oidc_email: None,
            saml_name: None,
            saml_email: None,
        })
    }
}

impl FromRequestParts<AppState> for DashboardAuth {
    type Rejection = Response;

    async fn from_request_parts(parts: &mut Parts, state: &AppState) -> Result<Self, Response> {
        let settings = state.settings.read().await.clone();
        if !settings.require_login {
            return Ok(DashboardAuth::default());
        }
        if is_cli_token_valid(state, &parts.headers) {
            return Ok(DashboardAuth::default());
        }
        // Tunnel host gate legacy untuk /api/auth/* ditangani di handler login.
        if let Some(token) = session_token(&parts.headers) {
            match auth::verify_session(&state.jwt_secret, &token) {
                Ok(claims) if claims.authenticated || !claims.sub.is_empty() || claims.exp > 0 => {
                    return Ok(DashboardAuth(claims))
                }
                _ => {}
            }
        }
        Err(api_error(401, "unauthorized"))
    }
}

/// Hasil autentikasi gateway /v1.
pub enum GatewayAuth {
    Key(Box<ApiKeyRow>),
    /// JWT dashboard valid (operator lokal) — melewati batasan key.
    Admin,
    /// Tanpa key karena requireApiKey=false.
    Anon,
}

impl GatewayAuth {
    pub fn key_row(&self) -> Option<&ApiKeyRow> {
        match self {
            GatewayAuth::Key(k) => Some(k.as_ref()),
            _ => None,
        }
    }
}

impl FromRequestParts<AppState> for GatewayAuth {
    type Rejection = Response;

    async fn from_request_parts(parts: &mut Parts, state: &AppState) -> Result<Self, Response> {
        let settings = state.settings.read().await.clone();
        let presented = header_str(&parts.headers, "authorization")
            .and_then(|a| a.strip_prefix("Bearer "))
            .map(|s| s.trim().to_string())
            .or_else(|| header_str(&parts.headers, "x-api-key").map(|s| s.to_string()));
        if let Some(raw) = presented {
            if raw.starts_with("sk-") {
                // Lookup cepat via lookupHash, fallback kolom key plaintext (DB legacy).
                let hash = auth::lookup_hash(&raw);
                let row: Option<db::ApiKeyRow> =
                    sqlx::query_as("SELECT * FROM apiKeys WHERE lookupHash=? OR key=? LIMIT 1")
                        .bind(&hash)
                        .bind(&raw)
                        .fetch_optional(&state.pool)
                        .await
                        .unwrap_or(None);
                return match row {
                    Some(k) => Ok(GatewayAuth::Key(Box::new(k))),
                    None => Err(gw_error(401, "invalid api key")),
                };
            }
            // Bukan sk- : coba sebagai JWT dashboard.
            if let Ok(claims) = auth::verify_session(&state.jwt_secret, &raw) {
                let _ = claims;
                return Ok(GatewayAuth::Admin);
            }
            return Err(gw_error(401, "invalid api key"));
        }
        // Cookie sesi dashboard juga diterima (browser operator).
        if let Some(token) = cookie_value(&parts.headers, auth::SESSION_COOKIE) {
            if auth::verify_session(&state.jwt_secret, &token).is_ok() {
                return Ok(GatewayAuth::Admin);
            }
        }
        if !settings.require_api_key {
            return Ok(GatewayAuth::Anon);
        }
        Err(gw_error(401, "missing api key"))
    }
}

/// Parse pagination ?page=&limit= (default page=1 limit=50, maks 500).
pub fn pagination(query: &std::collections::HashMap<String, String>) -> (i64, i64) {
    let page: i64 = query
        .get("page")
        .and_then(|v| v.parse().ok())
        .unwrap_or(1)
        .max(1);
    let limit: i64 = query
        .get("limit")
        .or_else(|| query.get("perPage"))
        .and_then(|v| v.parse().ok())
        .unwrap_or(50)
        .clamp(1, 500);
    ((page - 1) * limit, limit)
}
