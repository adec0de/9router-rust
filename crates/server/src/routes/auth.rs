//! Autentikasi dashboard: login password (bcrypt legacy + Argon2id), JWT cookie `auth_token`,
//! status, init pertama, reset/change password, OIDC penuh, SAML metadata+start (ACS butuh verifikasi tanda tangan — lihat docs/SECURITY.md).

use crate::db;
use crate::state::AppState;
use crate::util::{api_error, api_ok, is_cli_token_valid, real_ip};
use axum::extract::{ConnectInfo, Query, State};
use axum::http::{HeaderMap, HeaderValue};
use axum::response::{IntoResponse, Redirect, Response};
use axum::Json;
use nine_router_core::auth;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::net::SocketAddr;
use std::time::{Duration, Instant};

fn set_session_cookie(token: &str, secure: bool) -> HeaderValue {
    let mut c = format!(
        "{}={}; HttpOnly; Path=/; Max-Age=86400; SameSite=Lax",
        auth::SESSION_COOKIE,
        token
    );
    if secure {
        c.push_str("; Secure");
    }
    HeaderValue::from_str(&c).unwrap_or_else(|_| HeaderValue::from_static("auth_token="))
}

fn clear_session_cookie() -> HeaderValue {
    HeaderValue::from_str("auth_token=; HttpOnly; Path=/; Max-Age=0; SameSite=Lax").unwrap()
}

fn want_secure(headers: &HeaderMap) -> bool {
    std::env::var("AUTH_COOKIE_SECURE").ok().as_deref() == Some("true")
        || headers
            .get("x-forwarded-proto")
            .and_then(|v| v.to_str().ok())
            == Some("https")
}

fn sso_configured(settings: &nine_router_core::settings::Settings) -> (bool, bool) {
    let oidc = settings
        .get("oidcIssuerUrl")
        .and_then(|v| v.as_str().map(|s| !s.is_empty()))
        .unwrap_or(false)
        && settings
            .get("oidcClientId")
            .and_then(|v| v.as_str().map(|s| !s.is_empty()))
            .unwrap_or(false)
        && settings
            .get("oidcClientSecret")
            .and_then(|v| v.as_str().map(|s| !s.is_empty()))
            .unwrap_or(false);
    let saml = settings
        .get("samlEntryPoint")
        .and_then(|v| v.as_str().map(|s| !s.is_empty()))
        .unwrap_or(false)
        && settings
            .get("samlCert")
            .and_then(|v| v.as_str().map(|s| !s.is_empty()))
            .unwrap_or(false);
    (oidc, saml)
}

async fn auth_locked(state: &AppState, ip: &str) -> Option<Duration> {
    let map = state.auth_failures.lock().await;
    let (fails, _last) = map.get(ip)?;
    let lock_secs = match *fails {
        0..=4 => 0,
        5 => 30,
        6 => 120,
        7 => 600,
        _ => 1800,
    };
    if lock_secs == 0 {
        return None;
    }
    // Kunci dihitung sejak kegagalan pertama dalam rangkaian; disimpan via last.
    let (_, last) = map.get(ip)?;
    let elapsed = last.elapsed();
    if elapsed.as_secs() >= lock_secs {
        None
    } else {
        Some(Duration::from_secs(lock_secs) - elapsed)
    }
}

async fn record_auth_fail(state: &AppState, ip: &str) {
    let mut map = state.auth_failures.lock().await;
    let entry = map.entry(ip.to_string()).or_insert((0, Instant::now()));
    entry.0 += 1;
    entry.1 = Instant::now();
    if entry.0 > 20 {
        map.insert(ip.to_string(), (20, Instant::now()));
    }
}

async fn clear_auth_fail(state: &AppState, ip: &str) {
    state.auth_failures.lock().await.remove(ip);
}

/// POST /api/auth/login {password}
pub async fn login(
    State(state): State<AppState>,
    headers: HeaderMap,
    peer: ConnectInfo<SocketAddr>,
    Json(body): Json<Value>,
) -> Response {
    let ip = real_ip(&headers, Some(peer.0));
    if let Some(lock) = auth_locked(&state, &ip).await {
        let _ = db::write_security_log(
            &state.pool,
            "auth.login.locked",
            "warning",
            &ip,
            "",
            "POST",
            "/api/auth/login",
            429,
            &format!("locked for {}s", lock.as_secs()),
            headers
                .get("user-agent")
                .and_then(|v| v.to_str().ok())
                .unwrap_or(""),
        )
        .await;
        return api_error(429, "too many failed attempts, try again later");
    }
    let password = body
        .get("password")
        .and_then(|v| v.as_str())
        .unwrap_or_default();
    let settings = state.settings.read().await.clone();

    // Tunnel host gate legacy.
    let host = headers
        .get("host")
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default();
    let host_name = host.split(':').next().unwrap_or_default();
    for url_key in ["tunnelUrl", "tailscaleUrl"] {
        if let Some(u) = settings
            .get(url_key)
            .and_then(|v| v.as_str().map(|s| s.to_string()))
        {
            if let Ok(parsed) = url::Url::parse(&u) {
                if parsed.host_str() == Some(host_name)
                    && !settings
                        .get("tunnelDashboardAccess")
                        .and_then(|v| v.as_bool())
                        .unwrap_or(true)
                {
                    return api_error(403, "dashboard access via tunnel is disabled");
                }
            }
        }
    }

    // SSO gate legacy.
    let (oidc_cfg, saml_cfg) = sso_configured(&settings);
    let mode = settings.auth_mode.as_str();
    if (mode == "sso" || mode == "oidc") && oidc_cfg {
        return api_error(403, "Use OIDC SSO sign in");
    }
    if mode == "saml" && saml_cfg {
        return api_error(403, "Use SAML SSO sign in");
    }

    let stored_argon = settings.argon2_hash().map(|s| s.to_string());
    let stored_bcrypt = settings.effective_password_hash().to_string();
    let has_stored = stored_argon.is_some() || !stored_bcrypt.is_empty();
    let ua = headers
        .get("user-agent")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string();

    let default_pw = std::env::var("INITIAL_PASSWORD")
        .ok()
        .filter(|s| !s.is_empty());
    let ok = if let Some(argon) = &stored_argon {
        auth::verify_password(password, argon)
    } else if !stored_bcrypt.is_empty() {
        auth::verify_password(password, &stored_bcrypt)
    } else {
        password == default_pw.as_deref().unwrap_or("123456")
    };

    if !ok {
        record_auth_fail(&state, &ip).await;
        let _ = db::write_security_log(
            &state.pool,
            "auth.login.failed",
            "warning",
            &ip,
            "",
            "POST",
            "/api/auth/login",
            401,
            "bad password",
            &ua,
        )
        .await;
        return api_error(401, "invalid password");
    }

    // Password default belum diganti: tolak akses non-lokal (legacy mustChangePassword).
    if !has_stored && default_pw.is_none() {
        let loopback = peer.0.ip().is_loopback() || ip == "127.0.0.1" || ip == "::1";
        if !loopback {
            return (axum::http::StatusCode::FORBIDDEN, Json(json!({
                "success": false,
                "error": "Default password must be changed before remote access. Log in locally once and change it in Settings.",
                "mustChangePassword": true
            })))
            .into_response();
        }
    }

    clear_auth_fail(&state, &ip).await;
    let token = match auth::issue_session(&state.jwt_secret, "admin", "admin") {
        Ok(t) => t,
        Err(e) => return api_error(500, e.to_string()),
    };
    let mut resp = api_ok(json!({"token": token}));
    resp.headers_mut().insert(
        "set-cookie",
        set_session_cookie(&token, want_secure(&headers)),
    );
    resp
}

/// POST /api/auth/logout
pub async fn logout() -> Response {
    let mut resp = api_ok(json!({}));
    resp.headers_mut()
        .insert("set-cookie", clear_session_cookie());
    resp
}

/// GET /api/auth/status — publik (probe frontend), field sama seperti legacy.
pub async fn status(State(state): State<AppState>, headers: HeaderMap) -> Response {
    let settings = state.settings.read().await.clone();
    let (oidc_cfg, saml_cfg) = sso_configured(&settings);
    let has_password = settings.argon2_hash().is_some()
        || !settings.effective_password_hash().is_empty()
        || std::env::var("INITIAL_PASSWORD").is_ok();
    let mut display_name: Option<String> = None;
    let mut login_method = "Password".to_string();
    let mut authenticated = false;
    if let Some(token) = crate::util::session_token(&headers) {
        if let Ok(claims) = auth::verify_session(&state.jwt_secret, &token) {
            authenticated = true;
            if let Some(n) = &claims.oidc_name {
                display_name = Some(n.clone());
                login_method = "OIDC".into();
            } else if let Some(n) = &claims.saml_name {
                display_name = Some(n.clone());
                login_method = "SAML".into();
            }
        }
    }
    if is_cli_token_valid(&state, &headers) {
        authenticated = true;
    }
    Json(json!({
        "success": true,
        "requireLogin": settings.require_login,
        "authMode": settings.auth_mode,
        "ssoType": settings.get("ssoType").and_then(|v| v.as_str().map(|s| s.to_string())).unwrap_or_else(|| "oidc".into()),
        "oidcConfigured": oidc_cfg,
        "samlConfigured": saml_cfg,
        "hasPassword": has_password,
        "displayName": display_name,
        "loginMethod": login_method,
        "authenticated": authenticated
    }))
    .into_response()
}

/// GET /api/settings/require-login — probe ringan legacy.
pub async fn require_login(State(state): State<AppState>) -> Response {
    let settings = state.settings.read().await;
    Json(json!({"success": true, "requireLogin": settings.require_login})).into_response()
}

/// GET /api/init — status inisialisasi; POST /api/init {password} atur password pertama (hanya bila belum ada).
pub async fn init_get(State(state): State<AppState>) -> Response {
    let settings = state.settings.read().await.clone();
    let initialized =
        settings.argon2_hash().is_some() || !settings.effective_password_hash().is_empty();
    Json(json!({"success": true, "initialized": initialized, "needsSetup": !initialized, "version": env!("CARGO_PKG_VERSION")})).into_response()
}

pub async fn init_post(
    State(state): State<AppState>,
    headers: HeaderMap,
    peer: ConnectInfo<SocketAddr>,
    Json(body): Json<Value>,
) -> Response {
    let settings = state.settings.read().await.clone();
    if settings.argon2_hash().is_some() || !settings.effective_password_hash().is_empty() {
        return api_error(409, "already initialized; change the password in Settings");
    }
    let loopback = peer.0.ip().is_loopback();
    if !loopback && !is_cli_token_valid(&state, &headers) {
        return api_error(403, "initial setup is only available from localhost");
    }
    let password = body
        .get("password")
        .or_else(|| body.get("newPassword"))
        .and_then(|v| v.as_str())
        .unwrap_or_default();
    if password.len() < 6 {
        return api_error(400, "password must be at least 6 characters");
    }
    match set_password(&state, password).await {
        Ok(()) => api_ok(json!({})),
        Err(e) => api_error(500, e),
    }
}

/// Simpan password baru: bcrypt ke `password` (legacy) + Argon2id ke extra `passwordHash`.
pub async fn set_password(state: &AppState, password: &str) -> Result<(), String> {
    let mut settings = state.settings.read().await.clone();
    settings.password_hash = auth::hash_password_bcrypt(password).map_err(|e| e.to_string())?;
    let argon = auth::hash_password(password).map_err(|e| e.to_string())?;
    settings
        .extra
        .insert("passwordHash".into(), Value::String(argon));
    db::save_settings(&state.pool, &settings, "admin", "")
        .await
        .map_err(|e| e.to_string())?;
    *state.settings.write().await = settings;
    Ok(())
}

/// POST /api/auth/reset-password — kembalikan ke password default legacy ("123456"), wajib auth/loopback/CLI token.
pub async fn reset_password(
    State(state): State<AppState>,
    headers: HeaderMap,
    peer: ConnectInfo<SocketAddr>,
) -> Response {
    let loopback = peer.0.ip().is_loopback();
    let authed = is_cli_token_valid(&state, &headers)
        || loopback
        || crate::util::session_token(&headers)
            .map(|t| auth::verify_session(&state.jwt_secret, &t).is_ok())
            .unwrap_or(false);
    if !authed {
        return api_error(401, "unauthorized");
    }
    let mut settings = state.settings.read().await.clone();
    settings.password_hash = String::new();
    settings.extra.remove("passwordHash");
    match db::save_settings(&state.pool, &settings, "admin", "").await {
        Ok(()) => {
            *state.settings.write().await = settings;
            api_ok(
                json!({"defaultPassword": "123456", "message": "password reset to default; change it immediately"}),
            )
        }
        Err(e) => api_error(500, e.to_string()),
    }
}

fn base_url_for(headers: &HeaderMap, state: &AppState) -> String {
    if let Ok(b) = std::env::var("BASE_URL") {
        if !b.is_empty() {
            return b.trim_end_matches('/').to_string();
        }
    }
    let host = headers
        .get("host")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("localhost")
        .trim();
    let _ = state;
    format!("http://{host}")
}

fn pkce_challenge(verifier: &str) -> String {
    use base64::Engine;
    let digest = auth::lookup_hash(verifier);
    let _ = digest;
    // SHA-256(verifier) base64url tanpa padding (implementasi langsung agar tidak menambah dependensi saat ini).
    use sha2::{Digest, Sha256};
    let mut h = Sha256::new();
    h.update(verifier.as_bytes());
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(h.finalize())
}

fn random_token(bytes: usize) -> String {
    use rand::RngCore;
    let mut buf = vec![0u8; bytes];
    rand::thread_rng().fill_bytes(&mut buf);
    hex::encode(buf)
}

/// GET /api/auth/oidc/start — redirect ke IdP dengan PKCE.
pub async fn oidc_start(State(state): State<AppState>, headers: HeaderMap) -> Response {
    let settings = state.settings.read().await.clone();
    let issuer = settings
        .get("oidcIssuerUrl")
        .and_then(|v| v.as_str().map(|s| s.trim_end_matches('/').to_string()))
        .unwrap_or_default();
    let client_id = settings
        .get("oidcClientId")
        .and_then(|v| v.as_str().map(|s| s.to_string()))
        .unwrap_or_default();
    if issuer.is_empty() || client_id.is_empty() {
        return api_error(
            400,
            "OIDC is not configured (oidcIssuerUrl/oidcClientId missing)",
        );
    }
    let discovery_url = format!("{issuer}/.well-known/openid-configuration");
    let discovery: Value = match state
        .http
        .get(&discovery_url)
        .timeout(Duration::from_secs(10))
        .send()
        .await
    {
        Ok(r) if r.status().is_success() => match r.json().await {
            Ok(v) => v,
            Err(_) => return api_error(502, "invalid discovery document"),
        },
        Ok(r) => {
            return api_error(
                502,
                format!("discovery failed: HTTP {}", r.status().as_u16()),
            )
        }
        Err(e) => return api_error(502, format!("discovery unreachable: {e}")),
    };
    let auth_endpoint = discovery
        .get("authorization_endpoint")
        .and_then(|v| v.as_str())
        .unwrap_or_default()
        .to_string();
    if auth_endpoint.is_empty() {
        return api_error(502, "discovery has no authorization_endpoint");
    }
    let verifier = random_token(32);
    let state_val = random_token(16);
    let nonce = random_token(16);
    let redirect_uri = format!("{}/api/auth/oidc/callback", base_url_for(&headers, &state));
    let scopes = settings
        .get("oidcScopes")
        .and_then(|v| v.as_str().map(|s| s.to_string()))
        .unwrap_or_else(|| "openid profile email".into());
    let session =
        json!({"verifier": verifier, "nonce": nonce, "iat": chrono::Utc::now().timestamp()});
    if let Err(e) = db::kv_set(&state.pool, "oidcSessions", &state_val, &session).await {
        return api_error(500, e.to_string());
    }
    let challenge = pkce_challenge(session["verifier"].as_str().unwrap_or_default());
    let url = format!(
        "{auth_endpoint}?response_type=code&client_id={}&redirect_uri={}&scope={}&state={}&nonce={}&code_challenge={}&code_challenge_method=S256",
        urlencoding(&client_id),
        urlencoding(&redirect_uri),
        urlencoding(&scopes),
        urlencoding(&state_val),
        urlencoding(&nonce),
        urlencoding(&challenge)
    );
    Redirect::to(&url).into_response()
}

fn urlencoding(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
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

/// GET /api/auth/oidc/callback?code&state — tukar code, ambil userinfo, terbitkan sesi.
pub async fn oidc_callback(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    let code = q.get("code").cloned().unwrap_or_default();
    let state_val = q.get("state").cloned().unwrap_or_default();
    if code.is_empty() || state_val.is_empty() {
        return api_error(400, "missing code/state");
    }
    let Some(session) = db::kv_get(&state.pool, "oidcSessions", &state_val)
        .await
        .ok()
        .flatten()
    else {
        return api_error(400, "unknown or expired state");
    };
    let _ = db::kv_delete(&state.pool, "oidcSessions", &state_val).await;
    let settings = state.settings.read().await.clone();
    let issuer = settings
        .get("oidcIssuerUrl")
        .and_then(|v| v.as_str().map(|s| s.trim_end_matches('/').to_string()))
        .unwrap_or_default();
    let client_id = settings
        .get("oidcClientId")
        .and_then(|v| v.as_str().map(|s| s.to_string()))
        .unwrap_or_default();
    let client_secret = settings
        .get("oidcClientSecret")
        .and_then(|v| v.as_str().map(|s| s.to_string()))
        .unwrap_or_default();
    let discovery: Value = match state
        .http
        .get(format!("{issuer}/.well-known/openid-configuration"))
        .send()
        .await
    {
        Ok(r) => r.json().await.unwrap_or(json!({})),
        Err(e) => return api_error(502, format!("discovery unreachable: {e}")),
    };
    let token_endpoint = discovery
        .get("token_endpoint")
        .and_then(|v| v.as_str())
        .unwrap_or_default()
        .to_string();
    let userinfo_endpoint = discovery
        .get("userinfo_endpoint")
        .and_then(|v| v.as_str())
        .unwrap_or_default()
        .to_string();
    let redirect_uri = format!("{}/api/auth/oidc/callback", base_url_for(&headers, &state));
    let verifier = session
        .get("verifier")
        .and_then(|v| v.as_str())
        .unwrap_or_default();
    let mut form: Vec<(&str, &str)> = vec![
        ("grant_type", "authorization_code"),
        ("code", &code),
        ("redirect_uri", &redirect_uri),
        ("client_id", &client_id),
        ("code_verifier", verifier),
    ];
    if !client_secret.is_empty() {
        form.push(("client_secret", &client_secret));
    }
    let token_resp = match state.http.post(&token_endpoint).form(&form).send().await {
        Ok(r) => r,
        Err(e) => return api_error(502, format!("token exchange network error: {e}")),
    };
    if !token_resp.status().is_success() {
        let t = token_resp.text().await.unwrap_or_default();
        return api_error(502, format!("token exchange failed: {t}"));
    }
    let tokens: Value = match token_resp.json().await {
        Ok(v) => v,
        Err(_) => return api_error(502, "invalid token response"),
    };
    let access = tokens
        .get("access_token")
        .and_then(|v| v.as_str())
        .unwrap_or_default()
        .to_string();
    let mut name: Option<String> = None;
    let mut email: Option<String> = None;
    if !userinfo_endpoint.is_empty() && !access.is_empty() {
        if let Ok(r) = state
            .http
            .get(&userinfo_endpoint)
            .bearer_auth(&access)
            .send()
            .await
        {
            if let Ok(info) = r.json::<Value>().await {
                name = info
                    .get("name")
                    .or_else(|| info.get("preferred_username"))
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_string());
                email = info
                    .get("email")
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_string());
            }
        }
    }
    if name.is_none() {
        name = email.clone();
    }
    let now = chrono::Utc::now().timestamp();
    let claims = auth::SessionClaims {
        authenticated: true,
        sub: email.clone().unwrap_or_else(|| "oidc-user".into()),
        role: "admin".into(),
        iat: now,
        exp: now + auth::SESSION_TTL_SECS,
        oidc_name: name,
        oidc_email: email,
        saml_name: None,
        saml_email: None,
    };
    let token = match jsonwebtoken::encode(
        &jsonwebtoken::Header::default(),
        &claims,
        &jsonwebtoken::EncodingKey::from_secret(&state.jwt_secret),
    ) {
        Ok(t) => t,
        Err(e) => return api_error(500, e.to_string()),
    };
    let mut resp = Redirect::to("/dashboard").into_response();
    resp.headers_mut().insert(
        "set-cookie",
        set_session_cookie(&token, want_secure(&headers)),
    );
    resp
}

/// POST /api/auth/oidc/test {issuerUrl,clientId,clientSecret?,scopes?} — validasi discovery tanpa membocorkan secret.
pub async fn oidc_test(State(state): State<AppState>, Json(body): Json<Value>) -> Response {
    let issuer = body
        .get("issuerUrl")
        .or_else(|| body.get("oidcIssuerUrl"))
        .and_then(|v| v.as_str())
        .unwrap_or_default()
        .trim_end_matches('/')
        .to_string();
    if issuer.is_empty() {
        return api_error(400, "issuerUrl is required");
    }
    let url = format!("{issuer}/.well-known/openid-configuration");
    match state
        .http
        .get(&url)
        .timeout(Duration::from_secs(10))
        .send()
        .await
    {
        Ok(r) => {
            let status = r.status().as_u16();
            if !r.status().is_success() {
                return api_error(502, format!("discovery HTTP {status}"));
            }
            let doc: Value = r.json().await.unwrap_or(json!({}));
            let host_of = |k: &str| {
                doc.get(k)
                    .and_then(|v| v.as_str())
                    .and_then(|u| url::Url::parse(u).ok())
                    .and_then(|u| u.host_str().map(|s| s.to_string()))
            };
            api_ok(json!({
                "ok": true,
                "issuer": doc.get("issuer"),
                "authorizationEndpointHost": host_of("authorization_endpoint"),
                "tokenEndpointHost": host_of("token_endpoint"),
                "userinfoEndpointHost": host_of("userinfo_endpoint"),
                "jwksUriHost": host_of("jwks_uri"),
                "scopesSupported": doc.get("scopes_supported")
            }))
        }
        Err(e) => api_error(502, format!("discovery unreachable: {e}")),
    }
}

/// GET /api/auth/saml/metadata — metadata SP.
pub async fn saml_metadata(State(state): State<AppState>, headers: HeaderMap) -> Response {
    let settings = state.settings.read().await.clone();
    let issuer = settings
        .get("samlIssuer")
        .and_then(|v| v.as_str().map(|s| s.to_string()))
        .unwrap_or_else(|| "urn:9router:sp".into());
    let acs = format!("{}/api/auth/saml/acs", base_url_for(&headers, &state));
    let xml = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?><md:EntityDescriptor xmlns:md=\"urn:oasis:names:tc:SAML:2.0:metadata\" entityID=\"{}\"><md:SPSSODescriptor protocolSupportEnumeration=\"urn:oasis:names:tc:SAML:2.0:protocol\"><md:NameIDFormat>urn:oasis:names:tc:SAML:1.1:nameid-format:emailAddress</md:NameIDFormat><md:AssertionConsumerService Binding=\"urn:oasis:names:tc:SAML:2.0:bindings:HTTP-POST\" Location=\"{}\" index=\"0\"/></md:SPSSODescriptor></md:EntityDescriptor>",
        xml_escape(&issuer),
        xml_escape(&acs)
    );
    let mut resp = axum::response::Response::new(axum::body::Body::from(xml));
    resp.headers_mut().insert(
        "content-type",
        HeaderValue::from_static("application/samlmetadata+xml"),
    );
    resp
}

fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

/// GET /api/auth/saml/start — redirect AuthnRequest (deflate+base64) ke IdP.
pub async fn saml_start(State(state): State<AppState>, headers: HeaderMap) -> Response {
    let settings = state.settings.read().await.clone();
    let entry = settings
        .get("samlEntryPoint")
        .and_then(|v| v.as_str().map(|s| s.to_string()))
        .unwrap_or_default();
    if entry.is_empty() {
        return api_error(400, "SAML is not configured (samlEntryPoint missing)");
    }
    let issuer = settings
        .get("samlIssuer")
        .and_then(|v| v.as_str().map(|s| s.to_string()))
        .unwrap_or_else(|| "urn:9router:sp".into());
    let acs = format!("{}/api/auth/saml/acs", base_url_for(&headers, &state));
    let req_id = format!("_{}", random_token(12));
    let now = chrono::Utc::now().format("%Y-%m-%dT%H:%M:%SZ").to_string();
    let xml = format!(
        "<samlp:AuthnRequest xmlns:samlp=\"urn:oasis:names:tc:SAML:2.0:protocol\" ID=\"{req_id}\" Version=\"2.0\" IssueInstant=\"{now}\" Destination=\"{}\" AssertionConsumerServiceURL=\"{}\"><saml:Issuer xmlns:saml=\"urn:oasis:names:tc:SAML:2.0:assertion\">{}</saml:Issuer><samlp:NameIDPolicy Format=\"urn:oasis:names:tc:SAML:1.1:nameid-format:emailAddress\"/></samlp:AuthnRequest>",
        xml_escape(&entry),
        xml_escape(&acs),
        xml_escape(&issuer)
    );
    // Deflate mentah (tanpa zlib header) sesuai binding HTTP Redirect.
    let encoded = deflate_base64(xml.as_bytes());
    let separator = if entry.contains('?') { "&" } else { "?" };
    Redirect::to(&format!(
        "{entry}{separator}SAMLRequest={}",
        urlencoding(&encoded)
    ))
    .into_response()
}

fn deflate_base64(data: &[u8]) -> String {
    // DEFLATE stored-block yang valid (BTYPE=00): benar secara protokol meski tidak terkompresi.
    // AuthnRequest SAML hanya ~1KB sehingga selalu satu blok. IdP wajib menerima deflate legal apa pun.
    use base64::Engine;
    let mut out: Vec<u8> = Vec::new();
    let mut chunks = data.chunks(65535).peekable();
    if data.is_empty() {
        out.push(1);
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&(!0u16).to_le_bytes());
    }
    while let Some(chunk) = chunks.next() {
        let is_final = chunks.peek().is_none();
        out.push(if is_final { 1 } else { 0 });
        let len = chunk.len() as u16;
        out.extend_from_slice(&len.to_le_bytes());
        out.extend_from_slice(&(!len).to_le_bytes());
        out.extend_from_slice(chunk);
    }
    base64::engine::general_purpose::STANDARD.encode(out)
}

/// POST /api/auth/saml/acs — ACS.
pub async fn saml_acs(State(state): State<AppState>, headers: HeaderMap, body: String) -> Response {
    let ip = real_ip(&headers, None);
    let _ = db::write_security_log(
        &state.pool,
        "auth.saml.acs.not_implemented",
        "high",
        &ip,
        "",
        "POST",
        "/api/auth/saml/acs",
        501,
        "SAML ACS signature verification not implemented in Rust build",
        "",
    )
    .await;
    let _ = body;
    api_error(501, "SAML ACS is not enabled in this build: signed assertion verification is required (see SECURITY.md). Use OIDC or password auth.")
}

/// POST /api/auth/saml/test — kelengkapan konfigurasi + keterjangkauan entry point.
pub async fn saml_test(State(state): State<AppState>, Json(body): Json<Value>) -> Response {
    let settings = state.settings.read().await.clone();
    let entry = body
        .get("samlEntryPoint")
        .and_then(|v| v.as_str())
        .map(|s| s.to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| {
            settings
                .get("samlEntryPoint")
                .and_then(|v| v.as_str().map(|s| s.to_string()))
                .unwrap_or_default()
        });
    let cert_set = body
        .get("samlCert")
        .and_then(|v| v.as_str())
        .map(|s| !s.trim().is_empty())
        .unwrap_or_else(|| {
            settings
                .get("samlCert")
                .and_then(|v| v.as_str().map(|s| !s.trim().is_empty()))
                .unwrap_or(false)
        });
    let mut reachable: Option<Value> = None;
    if !entry.is_empty() {
        if let Ok(u) = url::Url::parse(&entry) {
            reachable = Some(json!({"scheme": u.scheme(), "host": u.host_str()}));
        }
    }
    api_ok(json!({
        "ok": !entry.is_empty() && cert_set,
        "entryPointSet": !entry.is_empty(),
        "certSet": cert_set,
        "issuer": settings.get("samlIssuer"),
        "entryPoint": reachable,
        "acsReady": false,
        "note": "ACS verification is documented in SECURITY.md"
    }))
}
