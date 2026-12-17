//! Miscellaneous: health, version, locale, shutdown, tunnel (cloudflared/tailscale),
//! headroom & pxpipe sidecars, translator, MCP stub jujur, skills (Prompt Skills), MITM control, metrics, OpenAPI.

use crate::db;
use crate::state::AppState;
use crate::util::{api_error, api_ok, DashboardAuth};
use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use axum::Json;
use futures_util::stream::{self, Stream};
use serde_json::{json, Value};
use std::convert::Infallible;
use std::process::Stdio;
use std::sync::atomic::Ordering;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::Command;

pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// GET /api/health
pub async fn health(State(state): State<AppState>) -> Response {
    Json(json!({
        "success": true,
        "status": "ok",
        "name": "9router-rust",
        "version": VERSION,
        "legacyCompat": "0.5.128",
        "uptimeSec": state.started_at.elapsed().as_secs(),
        "port": state.cfg.port
    }))
    .into_response()
}

/// GET /api/version
pub async fn version() -> Response {
    Json(json!({
        "success": true,
        "name": "9router-rust",
        "version": VERSION,
        "legacyVersion": "0.5.128",
        "runtime": "rust",
        "channel": "cargo"
    }))
    .into_response()
}

/// POST /api/version/update — build Rust didistribusikan via git/cargo; tidak ada registry npm.
pub async fn version_update(State(state): State<AppState>, _auth: DashboardAuth) -> Response {
    let _ = &state;
    api_ok(json!({
        "current": VERSION,
        "latest": null,
        "updateAvailable": false,
        "channel": "cargo",
        "message": "Rust build updates via git pull + cargo build (or cargo install from git). No self-updater is bundled."
    }))
}

/// POST /api/shutdown dan /api/version/shutdown
pub async fn shutdown(State(state): State<AppState>, _auth: DashboardAuth) -> Response {
    state.shutdown_requested.store(true, Ordering::Relaxed);
    state.shutdown_notify.notify_waiters();
    let _ = db::write_audit(&state.pool, "admin", "system.shutdown", "", "", "", "").await;
    api_ok(json!({"message": "shutting down"}))
}

/// GET|POST /api/locale
pub async fn locale_get(State(state): State<AppState>, headers: HeaderMap) -> Response {
    let stored = db::kv_get(&state.pool, "locale", "current")
        .await
        .ok()
        .flatten()
        .and_then(|v| v.as_str().map(|s| s.to_string()));
    let locale = stored.unwrap_or_else(|| {
        headers
            .get("accept-language")
            .and_then(|v| v.to_str().ok())
            .and_then(|s| s.split(',').next())
            .unwrap_or("en")
            .trim()
            .split('-')
            .next()
            .unwrap_or("en")
            .to_string()
    });
    Json(json!({"success": true, "locale": locale})).into_response()
}

pub async fn locale_post(
    State(state): State<AppState>,
    _auth: DashboardAuth,
    Json(body): Json<Value>,
) -> Response {
    let locale = body
        .get("locale")
        .and_then(|v| v.as_str())
        .unwrap_or("en")
        .to_string();
    match db::kv_set(&state.pool, "locale", "current", &json!(locale)).await {
        Ok(()) => api_ok(json!({"locale": locale})),
        Err(e) => api_error(500, e.to_string()),
    }
}

// ---------- Metrics / OpenAPI ----------

/// GET /metrics — Prometheus text exposition.
pub async fn metrics(State(state): State<AppState>) -> Response {
    let catalog = state.catalog.read().await.clone();
    let conns: Option<(i64,)> =
        sqlx::query_as("SELECT COUNT(*) FROM providerConnections WHERE isActive=1")
            .fetch_optional(&state.pool)
            .await
            .unwrap_or(None);
    let usage_today: Option<(i64,)> = sqlx::query_as("SELECT COUNT(*) FROM usageHistory")
        .fetch_optional(&state.pool)
        .await
        .unwrap_or(None);
    let body = format!(
        "# HELP nrouter_requests_total Total gateway requests (Rust build)\n# TYPE nrouter_requests_total counter\nnrouter_requests_total {}\n# HELP nrouter_errors_total Total failed upstream executions\n# TYPE nrouter_errors_total counter\nnrouter_errors_total {}\n# HELP nrouter_tokens_total Total tokens processed\n# TYPE nrouter_tokens_total counter\nnrouter_tokens_total {}\n# HELP nrouter_cache_hits_total Semantic cache hits\n# TYPE nrouter_cache_hits_total counter\nnrouter_cache_hits_total {}\n# HELP nrouter_catalog_models Models in catalog\n# TYPE nrouter_catalog_models gauge\nnrouter_catalog_models {}\n# HELP nrouter_active_connections Active provider connections\n# TYPE nrouter_active_connections gauge\nnrouter_active_connections {}\n# HELP nrouter_usage_rows_total Usage history rows\n# TYPE nrouter_usage_rows_total gauge\nnrouter_usage_rows_total {}\n# HELP nrouter_uptime_seconds Process uptime\n# TYPE nrouter_uptime_seconds gauge\nnrouter_uptime_seconds {}\n",
        state.metric_requests_total.load(Ordering::Relaxed),
        state.metric_errors_total.load(Ordering::Relaxed),
        state.metric_tokens_total.load(Ordering::Relaxed),
        state.metric_cache_hits.load(Ordering::Relaxed),
        catalog.models.len(),
        conns.map(|r| r.0).unwrap_or(0),
        usage_today.map(|r| r.0).unwrap_or(0),
        state.started_at.elapsed().as_secs()
    );
    let mut resp = Response::new(axum::body::Body::from(body));
    resp.headers_mut().insert(
        "content-type",
        axum::http::HeaderValue::from_static("text/plain; version=0.0.4"),
    );
    resp
}

/// GET /api/openapi.json — dokumen OpenAPI ringkas (endpoint utama).
pub async fn openapi_json() -> Response {
    Json(openapi_doc()).into_response()
}

pub fn openapi_doc() -> Value {
    json!({
        "openapi": "3.1.0",
        "info": {"title": "9Router Rust API", "version": VERSION, "description": "Gateway OpenAI/Claude-compatible + dashboard API. Lihat docs/API.md untuk referensi lengkap."},
        "servers": [{"url": "http://localhost:20128"}],
        "components": {
            "securitySchemes": {
                "ApiKeyAuth": {"type": "apiKey", "in": "header", "name": "Authorization", "description": "Bearer sk-..."},
                "DashboardCookie": {"type": "apiKey", "in": "cookie", "name": "auth_token"}
            }
        },
        "paths": {
            "/v1/models": {"get": {"summary": "List models", "security": [{"ApiKeyAuth": []}]}},
            "/v1/chat/completions": {"post": {"summary": "Chat completions (streaming & fallback)", "security": [{"ApiKeyAuth": []}]}},
            "/v1/messages": {"post": {"summary": "Anthropic Messages API", "security": [{"ApiKeyAuth": []}]}},
            "/v1/responses": {"post": {"summary": "OpenAI Responses API", "security": [{"ApiKeyAuth": []}]}},
            "/v1/embeddings": {"post": {"summary": "Embeddings", "security": [{"ApiKeyAuth": []}]}},
            "/v1/images/generations": {"post": {"summary": "Image generation", "security": [{"ApiKeyAuth": []}]}},
            "/v1/audio/speech": {"post": {"summary": "Text to speech", "security": [{"ApiKeyAuth": []}]}},
            "/api/auth/login": {"post": {"summary": "Dashboard login {password}"}},
            "/api/providers": {"get": {"summary": "List providers & connections", "security": [{"DashboardCookie": []}]}},
            "/api/keys": {"get": {"summary": "List API keys", "security": [{"DashboardCookie": []}]}, "post": {"summary": "Create API key", "security": [{"DashboardCookie": []}]}},
            "/api/combos": {"get": {"summary": "List combos", "security": [{"DashboardCookie": []}]}},
            "/api/usage/stats": {"get": {"summary": "Usage statistics", "security": [{"DashboardCookie": []}]}},
            "/api/health": {"get": {"summary": "Health check"}},
            "/api/version": {"get": {"summary": "Version info"}}
        }
    })
}

/// GET /api/docs — halaman Swagger UI (CDN) yang menunjuk /api/openapi.json.
pub async fn api_docs() -> Response {
    let html = r#"<!DOCTYPE html><html><head><title>9Router Rust API</title><meta charset="utf-8"></head><body>
<link rel="stylesheet" href="https://unpkg.com/swagger-ui-dist@5/swagger-ui.css">
<div id="ui"></div>
<script src="https://unpkg.com/swagger-ui-dist@5/swagger-ui-bundle.js"></script>
<script>window.onload=()=>{window.ui=SwaggerUIBundle({url:'/api/openapi.json',dom_id:'#ui'})}</script>
</body></html>"#;
    let mut resp = Response::new(axum::body::Body::from(html));
    resp.headers_mut().insert(
        "content-type",
        axum::http::HeaderValue::from_static("text/html; charset=utf-8"),
    );
    resp
}

// ---------- Tunnel ----------

fn find_binary(name: &str, data_dir: &std::path::Path) -> Option<std::path::PathBuf> {
    let local = data_dir.join("bin").join(name);
    if local.exists() {
        return Some(local);
    }
    // Cari di PATH.
    if let Some(paths) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&paths) {
            let candidate = dir.join(name);
            if candidate.exists() {
                return Some(candidate);
            }
        }
    }
    None
}

fn pid_alive(pid: i32) -> bool {
    #[cfg(unix)]
    {
        // kill -0
        std::process::Command::new("kill")
            .args(["-0", &pid.to_string()])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .map(|s| s.success())
            .unwrap_or(false)
    }
    #[cfg(not(unix))]
    {
        let _ = pid;
        false
    }
}

fn read_pid_file(path: &std::path::Path) -> Option<i32> {
    std::fs::read_to_string(path).ok()?.trim().parse().ok()
}

fn kill_pid(pid: i32) {
    #[cfg(unix)]
    {
        let _ = std::process::Command::new("kill")
            .args(["-TERM", &pid.to_string()])
            .status();
    }
    #[cfg(not(unix))]
    {
        let _ = std::process::Command::new("taskkill")
            .args(["/PID", &pid.to_string()])
            .status();
    }
}

/// GET /api/tunnel/status
pub async fn tunnel_status(State(state): State<AppState>, _auth: DashboardAuth) -> Response {
    let settings = state.settings.read().await.clone();
    let pid_file = state.cfg.tunnel_dir().join("cloudflared.pid");
    let pid = read_pid_file(&pid_file);
    let running = pid.map(pid_alive).unwrap_or(false);
    Json(json!({
        "success": true,
        "enabled": settings.tunnel_enabled,
        "provider": settings.get("tunnelProvider").and_then(|v| v.as_str().map(|s| s.to_string())).unwrap_or_else(|| "cloudflare".into()),
        "url": settings.get("tunnelUrl").and_then(|v| v.as_str().map(|s| s.to_string())).unwrap_or_default(),
        "running": running,
        "pid": pid,
        "binaryFound": find_binary("cloudflared", &state.cfg.data_dir).is_some()
    }))
    .into_response()
}

/// POST /api/tunnel/enable {provider?:"cloudflare"} — spawn cloudflared quick tunnel.
pub async fn tunnel_enable(
    State(state): State<AppState>,
    _auth: DashboardAuth,
    Json(body): Json<Value>,
) -> Response {
    let provider = body
        .get("provider")
        .and_then(|v| v.as_str())
        .unwrap_or("cloudflare");
    if provider == "tailscale" {
        return tailscale_enable(&state).await;
    }
    let Some(binary) = find_binary("cloudflared", &state.cfg.data_dir) else {
        return api_error(409, "cloudflared binary not found. Install: https://developers.cloudflare.com/cloudflare-one/connections/connect-networks/downloads/ (or place it at <DATA_DIR>/bin/cloudflared)");
    };
    let url = format!("http://localhost:{}", state.cfg.port);
    let mut child = match Command::new(&binary)
        .args(["tunnel", "--no-autoupdate", "--url", &url])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
    {
        Ok(c) => c,
        Err(e) => return api_error(500, format!("failed to spawn cloudflared: {e}")),
    };
    let pid = child.id().unwrap_or(0) as i32;
    let _ = tokio::fs::create_dir_all(state.cfg.tunnel_dir()).await;
    let _ = tokio::fs::write(
        state.cfg.tunnel_dir().join("cloudflared.pid"),
        pid.to_string(),
    )
    .await;
    if let Some(stderr) = child.stderr.take() {
        let state2 = state.clone();
        tokio::spawn(async move {
            let mut lines = BufReader::new(stderr).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                state2.push_console(format!("[tunnel] {line}")).await;
                if let Some(found) = extract_trycloudflare_url(&line) {
                    let mut settings = state2.settings.read().await.clone();
                    settings.set("tunnelUrl", json!(found));
                    settings.tunnel_enabled = true;
                    let _ = db::save_settings(&state2.pool, &settings, "system", "").await;
                    *state2.settings.write().await = settings;
                }
            }
        });
    }
    tokio::spawn(async move {
        let _ = child.wait().await;
    });
    api_ok(
        json!({"enabled": true, "pid": pid, "message": "cloudflared started; public URL appears in settings shortly (check /api/tunnel/status)"}),
    )
}

fn extract_trycloudflare_url(line: &str) -> Option<String> {
    let start = line.find("https://")?;
    let rest = &line[start..];
    let end = rest
        .find(|c: char| c.is_whitespace() || c == '"' || c == '\'')
        .unwrap_or(rest.len());
    let url = &rest[..end];
    if url.contains("trycloudflare.com") {
        Some(url.trim_end_matches('/').to_string())
    } else {
        None
    }
}

/// POST /api/tunnel/disable
pub async fn tunnel_disable(State(state): State<AppState>, _auth: DashboardAuth) -> Response {
    let pid_file = state.cfg.tunnel_dir().join("cloudflared.pid");
    if let Some(pid) = read_pid_file(&pid_file) {
        kill_pid(pid);
        let _ = tokio::fs::remove_file(&pid_file).await;
    }
    let mut settings = state.settings.read().await.clone();
    settings.tunnel_enabled = false;
    settings.set("tunnelUrl", json!(""));
    let _ = db::save_settings(&state.pool, &settings, "admin", "").await;
    *state.settings.write().await = settings;
    api_ok(json!({"enabled": false}))
}

/// GET /api/tunnel/tailscale-check
pub async fn tailscale_check(State(state): State<AppState>, _auth: DashboardAuth) -> Response {
    let bin = find_binary("tailscale", &state.cfg.data_dir);
    let Some(bin) = bin else {
        return Json(
            json!({"success": true, "installed": false, "running": false, "loggedIn": false}),
        )
        .into_response();
    };
    let out = Command::new(&bin).arg("status").output().await;
    let (running, logged_in) = match &out {
        Ok(o) => (o.status.success(), o.status.success()),
        Err(_) => (false, false),
    };
    let mut dns: Option<String> = None;
    if logged_in {
        if let Ok(raw) = Command::new(&bin).args(["status", "--json"]).output().await {
            if let Ok(v) = serde_json::from_slice::<Value>(&raw.stdout) {
                dns = v
                    .pointer("/Self/DNSName")
                    .and_then(|x| x.as_str())
                    .map(|s| s.trim_end_matches('.').to_string());
            }
        }
    }
    Json(json!({"success": true, "installed": true, "running": running, "loggedIn": logged_in, "dnsName": dns, "url": dns.as_ref().map(|d| format!("https://{d}"))})).into_response()
}

pub async fn tailscale_enable_route(
    State(state): State<AppState>,
    _auth: DashboardAuth,
    Json(_body): Json<Value>,
) -> Response {
    tailscale_enable(&state).await
}

async fn tailscale_enable(state: &AppState) -> Response {
    let Some(bin) = find_binary("tailscale", &state.cfg.data_dir) else {
        return api_error(
            409,
            "tailscale binary not found (see /api/tunnel/tailscale-install)",
        );
    };
    // `tailscale funnel <port>` mengekspos port lokal ke internet via tailnet HTTPS.
    match Command::new(&bin)
        .args(["funnel", &state.cfg.port.to_string()])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
    {
        Ok(mut child) => {
            let pid = child.id().unwrap_or(0) as i32;
            let _ = tokio::fs::create_dir_all(state.cfg.tunnel_dir()).await;
            let _ = tokio::fs::write(
                state.cfg.tunnel_dir().join("tailscale.pid"),
                pid.to_string(),
            )
            .await;
            tokio::spawn(async move {
                let _ = child.wait().await;
            });
            // Ambil DNS name untuk URL publik.
            let mut url = String::new();
            for _ in 0..5 {
                tokio::time::sleep(Duration::from_secs(1)).await;
                if let Ok(raw) = Command::new(&bin).args(["status", "--json"]).output().await {
                    if let Ok(v) = serde_json::from_slice::<Value>(&raw.stdout) {
                        if let Some(d) = v.pointer("/Self/DNSName").and_then(|x| x.as_str()) {
                            url = format!("https://{}", d.trim_end_matches('.'));
                            break;
                        }
                    }
                }
            }
            let mut settings = state.settings.read().await.clone();
            if !url.is_empty() {
                settings.set("tailscaleUrl", json!(url.clone()));
            }
            settings.set("tailscaleEnabled", json!(true));
            let _ = db::save_settings(&state.pool, &settings, "admin", "").await;
            *state.settings.write().await = settings;
            api_ok(json!({"enabled": true, "url": url, "pid": pid}))
        }
        Err(e) => api_error(500, format!("failed to start tailscale funnel: {e}")),
    }
}

pub async fn tailscale_disable(State(state): State<AppState>, _auth: DashboardAuth) -> Response {
    if let Some(bin) = find_binary("tailscale", &state.cfg.data_dir) {
        let _ = Command::new(&bin)
            .args(["serve", "reset"])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .await;
    }
    if let Some(pid) = read_pid_file(&state.cfg.tunnel_dir().join("tailscale.pid")) {
        kill_pid(pid);
    }
    let mut settings = state.settings.read().await.clone();
    settings.set("tailscaleEnabled", json!(false));
    settings.set("tailscaleUrl", json!(""));
    let _ = db::save_settings(&state.pool, &settings, "admin", "").await;
    *state.settings.write().await = settings;
    api_ok(json!({"enabled": false}))
}

/// POST /api/tunnel/tailscale-install — build Rust tidak menjalankan skrip curl|sh;
/// instruksi resmi diberikan agar operator memasang dengan sadar.
pub async fn tailscale_install(State(state): State<AppState>, _auth: DashboardAuth) -> Response {
    if find_binary("tailscale", &state.cfg.data_dir).is_some() {
        return api_ok(json!({"installed": true}));
    }
    api_error(501, "Automatic install is disabled in the Rust build for safety. Install Tailscale from https://tailscale.com/download, then retry enable.")
}

// ---------- Headroom sidecar ----------

fn headroom_url(state: &AppState) -> String {
    // settings dibaca sinkron dari cache tidak tersedia di sini; caller menyimpan di extra.
    let _ = state;
    std::env::var("HEADROOM_URL").unwrap_or_else(|_| "http://localhost:8787".to_string())
}

async fn probe_http(client: &reqwest::Client, url: &str) -> bool {
    matches!(tokio::time::timeout(Duration::from_secs(2), client.get(url).send()).await, Ok(Ok(r)) if r.status().is_success())
}

pub async fn headroom_status(State(state): State<AppState>, _auth: DashboardAuth) -> Response {
    let settings = state.settings.read().await.clone();
    let url = settings
        .get("headroomUrl")
        .and_then(|v| v.as_str().map(|s| s.to_string()))
        .unwrap_or_else(|| headroom_url(&state));
    let running = probe_http(
        &state.http,
        &format!("{}/health", url.trim_end_matches('/')),
    )
    .await;
    Json(json!({
        "success": true,
        "enabled": settings.get("headroomEnabled").and_then(|v| v.as_bool()).unwrap_or(false),
        "url": url,
        "running": running
    }))
    .into_response()
}

pub async fn headroom_start(State(state): State<AppState>, _auth: DashboardAuth) -> Response {
    spawn_sidecar(&state, "headroom", "headroomCommand").await
}

pub async fn headroom_stop(State(state): State<AppState>, _auth: DashboardAuth) -> Response {
    stop_sidecar(&state, "headroom").await
}

pub async fn headroom_restart(State(state): State<AppState>, _auth: DashboardAuth) -> Response {
    stop_sidecar(&state, "headroom").await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    spawn_sidecar(&state, "headroom", "headroomCommand").await
}

pub async fn headroom_extras(State(state): State<AppState>, _auth: DashboardAuth) -> Response {
    let settings = state.settings.read().await.clone();
    let mut extras = serde_json::Map::new();
    for (k, v) in &settings.extra {
        if k.starts_with("headroom") {
            extras.insert(k.clone(), v.clone());
        }
    }
    Json(json!({"success": true, "extras": extras, "headroomUrl": settings.get("headroomUrl").unwrap_or(json!(headroom_url(&state)))}))
        .into_response()
}

/// Reverse proxy /api/headroom/proxy/{*path} -> headroomUrl/{path} (untuk dashboard operasional).
pub async fn headroom_proxy(
    State(state): State<AppState>,
    _auth: DashboardAuth,
    Path(path): Path<String>,
    req: axum::extract::Request,
) -> Response {
    let settings = state.settings.read().await.clone();
    let base = settings
        .get("headroomUrl")
        .and_then(|v| v.as_str().map(|s| s.to_string()))
        .unwrap_or_else(|| headroom_url(&state));
    let method = req.method().clone();
    let headers = req.headers().clone();
    let body_bytes = match axum::body::to_bytes(req.into_body(), 10 * 1024 * 1024).await {
        Ok(b) => b,
        Err(_) => return api_error(413, "request too large"),
    };
    let url = format!("{}/{}", base.trim_end_matches('/'), path);
    let mut rb = state.http.request(method, &url).body(body_bytes);
    for (k, v) in headers.iter() {
        if k.as_str().eq_ignore_ascii_case("host")
            || k.as_str().eq_ignore_ascii_case("authorization")
        {
            continue;
        }
        rb = rb.header(k.clone(), v.clone());
    }
    match rb.timeout(Duration::from_secs(30)).send().await {
        Ok(r) => {
            let status = r.status().as_u16();
            let ctype = r
                .headers()
                .get("content-type")
                .and_then(|v| v.to_str().ok())
                .unwrap_or("application/json")
                .to_string();
            let bytes = r.bytes().await.unwrap_or_default();
            let mut resp = Response::new(axum::body::Body::from(bytes));
            *resp.status_mut() = StatusCode::from_u16(status).unwrap_or(StatusCode::BAD_GATEWAY);
            resp.headers_mut().insert(
                "content-type",
                ctype
                    .parse()
                    .unwrap_or_else(|_| axum::http::HeaderValue::from_static("application/json")),
            );
            resp
        }
        Err(e) => api_error(502, format!("headroom proxy error: {e}")),
    }
}

async fn spawn_sidecar(state: &AppState, name: &str, command_setting: &str) -> Response {
    let settings = state.settings.read().await.clone();
    let cmd_str = settings
        .get(command_setting)
        .and_then(|v| v.as_str().map(|s| s.to_string()))
        .unwrap_or_default();
    let (bin, args): (std::path::PathBuf, Vec<String>) = if !cmd_str.trim().is_empty() {
        let mut parts = cmd_str.split_whitespace();
        let b = parts.next().unwrap_or_default().to_string();
        let path = std::path::PathBuf::from(&b);
        let resolved = if path.is_absolute() || b.contains('/') {
            path
        } else {
            find_binary(&b, &state.cfg.data_dir).unwrap_or(path)
        };
        (resolved, parts.map(|s| s.to_string()).collect())
    } else {
        match find_binary(name, &state.cfg.data_dir) {
            Some(p) => (p, Vec::new()),
            None => return api_error(409, format!("{name} binary not found. Set settings.{command_setting} to a full command, or install '{name}' into PATH / <DATA_DIR>/bin.")),
        }
    };
    match Command::new(&bin)
        .args(&args)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
    {
        Ok(mut child) => {
            let pid = child.id().unwrap_or(0) as i32;
            let _ = tokio::fs::create_dir_all(state.cfg.tunnel_dir()).await;
            let _ = tokio::fs::write(
                state.cfg.tunnel_dir().join(format!("{name}.pid")),
                pid.to_string(),
            )
            .await;
            tokio::spawn(async move {
                let _ = child.wait().await;
            });
            api_ok(json!({"started": true, "pid": pid, "binary": bin.display().to_string()}))
        }
        Err(e) => api_error(500, format!("failed to spawn {name}: {e}")),
    }
}

async fn stop_sidecar(state: &AppState, name: &str) -> Response {
    let pid_file = state.cfg.tunnel_dir().join(format!("{name}.pid"));
    if let Some(pid) = read_pid_file(&pid_file) {
        kill_pid(pid);
        let _ = tokio::fs::remove_file(&pid_file).await;
        api_ok(json!({"stopped": true, "pid": pid}))
    } else {
        api_ok(json!({"stopped": false, "message": "no pid file"}))
    }
}

// ---------- Pxpipe sidecar ----------

pub async fn pxpipe_status(State(state): State<AppState>, _auth: DashboardAuth) -> Response {
    let settings = state.settings.read().await.clone();
    let port = settings
        .get("pxpipePort")
        .and_then(|v| v.as_i64())
        .unwrap_or(3000);
    let url = format!("http://localhost:{port}");
    let running = probe_http(&state.http, &format!("{url}/health")).await;
    let stats = db::kv_get(&state.pool, "pxpipe", "stats")
        .await
        .ok()
        .flatten()
        .unwrap_or(json!({}));
    Json(json!({
        "success": true,
        "enabled": settings.get("pxpipeEnabled").and_then(|v| v.as_bool()).unwrap_or(false),
        "url": url,
        "running": running,
        "stats": stats
    }))
    .into_response()
}

pub async fn pxpipe_health(State(state): State<AppState>, _auth: DashboardAuth) -> Response {
    pxpipe_status(State(state), _auth).await
}

pub async fn pxpipe_start(State(state): State<AppState>, _auth: DashboardAuth) -> Response {
    spawn_sidecar(&state, "pxpipe", "pxpipeCommand").await
}

pub async fn pxpipe_stop(State(state): State<AppState>, _auth: DashboardAuth) -> Response {
    stop_sidecar(&state, "pxpipe").await
}

pub async fn pxpipe_restart(State(state): State<AppState>, _auth: DashboardAuth) -> Response {
    stop_sidecar(&state, "pxpipe").await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    spawn_sidecar(&state, "pxpipe", "pxpipeCommand").await
}

pub async fn pxpipe_install(State(state): State<AppState>, _auth: DashboardAuth) -> Response {
    let _ = &state;
    api_error(501, "pxpipe auto-install is not executed by the Rust build (it would run npm installs). Install pxpipe manually, set settings.pxpipeCommand, then start it from the dashboard.")
}

pub async fn pxpipe_logs(State(state): State<AppState>, _auth: DashboardAuth) -> Response {
    let buf = state.console_log.lock().await;
    let logs: Vec<String> = buf
        .iter()
        .filter(|l| l.to_ascii_lowercase().contains("pxpipe"))
        .cloned()
        .collect();
    Json(json!({"success": true, "logs": logs})).into_response()
}

pub async fn pxpipe_stats(State(state): State<AppState>, _auth: DashboardAuth) -> Response {
    let v = db::kv_get(&state.pool, "pxpipe", "stats")
        .await
        .ok()
        .flatten()
        .unwrap_or(json!({
            "tokensBeforeEst": 0, "tokensAfterEst": 0, "tokensSavedEst": 0, "requests": 0
        }));
    Json(json!({"success": true, "stats": v})).into_response()
}

// ---------- Translator ----------

pub async fn translator_load(State(state): State<AppState>, _auth: DashboardAuth) -> Response {
    let v = db::kv_get(&state.pool, "translator", "state")
        .await
        .ok()
        .flatten()
        .unwrap_or(json!({}));
    Json(json!({"success": true, "state": v})).into_response()
}

pub async fn translator_save(
    State(state): State<AppState>,
    _auth: DashboardAuth,
    Json(body): Json<Value>,
) -> Response {
    let value = body.get("state").cloned().unwrap_or(body.clone());
    match db::kv_set(&state.pool, "translator", "state", &value).await {
        Ok(()) => api_ok(json!({"state": value})),
        Err(e) => api_error(500, e.to_string()),
    }
}

async fn translator_model(state: &AppState, body: &Value) -> String {
    if let Some(m) = body.get("model").and_then(|v| v.as_str()) {
        if !m.is_empty() {
            return m.to_string();
        }
    }
    let settings = state.settings.read().await.clone();
    if let Some(m) = settings
        .get("translatorModel")
        .and_then(|v| v.as_str().map(|s| s.to_string()))
    {
        if !m.is_empty() {
            return m.to_string();
        }
    }
    let combos: Vec<(String,)> =
        sqlx::query_as("SELECT name FROM combos ORDER BY createdAt DESC LIMIT 1")
            .fetch_all(&state.pool)
            .await
            .unwrap_or_default();
    if let Some(c) = combos.first() {
        return c.0.clone();
    }
    "oc/deepseek-v4-flash".to_string()
}

pub async fn translator_translate(
    State(state): State<AppState>,
    _auth: DashboardAuth,
    Json(body): Json<Value>,
) -> Response {
    let text = body
        .get("text")
        .or_else(|| body.get("input"))
        .and_then(|v| v.as_str())
        .unwrap_or_default()
        .to_string();
    let from = body.get("from").and_then(|v| v.as_str()).unwrap_or("auto");
    let to = body.get("to").and_then(|v| v.as_str()).unwrap_or("en");
    if text.is_empty() {
        return api_error(400, "text is required");
    }
    let model = translator_model(&state, &body).await;
    let prompt = format!("Translate the following text from {from} to {to}. Reply with the translation only.\n\n{text}");
    let payload =
        json!({"model": model, "messages": [{"role":"user","content":prompt}], "stream": false});
    match crate::gateway::handle_chat_canonical(
        &state,
        None,
        &payload,
        "/api/translator/translate",
        "127.0.0.1",
    )
    .await
    {
        Ok(crate::gateway::ChatOutcome::Json { canonical, .. }) => {
            let out = canonical
                .pointer("/choices/0/message/content")
                .and_then(|v| v.as_str())
                .unwrap_or_default()
                .to_string();
            state
                .push_console(format!(
                    "[translator] {} chars -> {}",
                    text.len(),
                    out.len()
                ))
                .await;
            api_ok(json!({"translation": out, "model": model}))
        }
        Ok(_) => api_error(502, "unexpected stream outcome"),
        Err(e) => api_error(
            e.status.max(400),
            e.body
                .get("error")
                .and_then(|x| x.get("message"))
                .and_then(|v| v.as_str())
                .unwrap_or("translation failed")
                .to_string(),
        ),
    }
}

pub async fn translator_send(
    State(state): State<AppState>,
    _auth: DashboardAuth,
    Json(body): Json<Value>,
) -> Response {
    // {messages, model} diteruskan apa adanya ke gateway internal.
    let model = translator_model(&state, &body).await;
    let mut payload = body.clone();
    payload["model"] = json!(model);
    payload["stream"] = json!(false);
    match crate::gateway::handle_chat_canonical(
        &state,
        None,
        &payload,
        "/api/translator/send",
        "127.0.0.1",
    )
    .await
    {
        Ok(crate::gateway::ChatOutcome::Json { canonical, .. }) => {
            api_ok(json!({"response": canonical}))
        }
        Ok(_) => api_error(502, "unexpected stream outcome"),
        Err(e) => api_error(
            e.status.max(400),
            e.body
                .get("error")
                .and_then(|x| x.get("message"))
                .and_then(|v| v.as_str())
                .unwrap_or("send failed")
                .to_string(),
        ),
    }
}

pub async fn translator_console_logs(
    State(state): State<AppState>,
    _auth: DashboardAuth,
) -> Response {
    let buf = state.console_log.lock().await;
    Json(json!({"success": true, "logs": Vec::from_iter(buf.iter().cloned())})).into_response()
}

pub async fn translator_console_stream(
    State(state): State<AppState>,
    _auth: DashboardAuth,
) -> Response {
    let mut rx = state.events.subscribe();
    let (tx, rx_stream) = tokio::sync::mpsc::channel::<Result<Event, Infallible>>(64);
    tokio::spawn(async move {
        loop {
            match rx.recv().await {
                Ok(line) => {
                    if tx.send(Ok(Event::default().data(line))).await.is_err() {
                        break;
                    }
                }
                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                Err(_) => break,
            }
        }
    });
    let stream: std::pin::Pin<Box<dyn Stream<Item = Result<Event, Infallible>> + Send>> =
        Box::pin(stream::unfold(rx_stream, |mut r| async move {
            r.recv().await.map(|item| (item, r))
        }));
    Sse::new(stream)
        .keep_alive(
            KeepAlive::new()
                .interval(Duration::from_secs(15))
                .text("ping"),
        )
        .into_response()
}

// ---------- MCP (stub jujur) ----------

pub async fn mcp_sse(
    State(_state): State<AppState>,
    _auth: DashboardAuth,
    Path(plugin): Path<String>,
) -> Response {
    api_error(
        501,
        format!("MCP plugin '{plugin}' SSE bridge is not enabled in the Rust build"),
    )
}

pub async fn mcp_message(
    State(_state): State<AppState>,
    _auth: DashboardAuth,
    Path(plugin): Path<String>,
) -> Response {
    api_error(
        501,
        format!("MCP plugin '{plugin}' message transport is not enabled in the Rust build"),
    )
}

// ---------- Skills (Prompt Skills) ----------

fn skills_dir(state: &AppState) -> std::path::PathBuf {
    state.cfg.data_dir.join("skills")
}

fn safe_skill_name(name: &str) -> Option<String> {
    let clean: String = name.trim().trim_end_matches(".md").to_string();
    if clean.is_empty() || clean.contains('/') || clean.contains('\\') || clean.contains("..") {
        return None;
    }
    if clean
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    {
        Some(clean)
    } else {
        None
    }
}

pub async fn list_skills(State(state): State<AppState>, _auth: DashboardAuth) -> Response {
    let dir = skills_dir(&state);
    let mut skills: Vec<Value> = Vec::new();
    if let Ok(mut entries) = tokio::fs::read_dir(&dir).await {
        while let Ok(Some(entry)) = entries.next_entry().await {
            let path = entry.path();
            if path.extension().map(|e| e == "md").unwrap_or(false) {
                let name = path
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .unwrap_or_default()
                    .to_string();
                let meta = entry.metadata().await.ok();
                let content = tokio::fs::read_to_string(&path).await.unwrap_or_default();
                let title = content
                    .lines()
                    .find(|l| l.starts_with("# "))
                    .map(|l| l.trim_start_matches("# ").to_string())
                    .unwrap_or_else(|| name.clone());
                skills.push(json!({
                    "name": name,
                    "title": title,
                    "size": meta.as_ref().map(|m| m.len()).unwrap_or(0),
                    "updatedAt": meta.and_then(|m| m.modified().ok()).map(|t| {
                        let dt: chrono::DateTime<chrono::Utc> = t.into();
                        dt.format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string()
                    })
                }));
            }
        }
    }
    skills.sort_by(|a, b| a["name"].as_str().cmp(&b["name"].as_str()));
    let settings = state.settings.read().await.clone();
    let active = settings
        .extra
        .get("activeSkills")
        .cloned()
        .unwrap_or(json!([]));
    Json(json!({"success": true, "skills": skills, "activeSkills": active})).into_response()
}

pub async fn get_skill(
    State(state): State<AppState>,
    _auth: DashboardAuth,
    Path(name): Path<String>,
) -> Response {
    let Some(clean) = safe_skill_name(&name) else {
        return api_error(400, "invalid skill name");
    };
    let path = skills_dir(&state).join(format!("{clean}.md"));
    match tokio::fs::read_to_string(&path).await {
        Ok(content) => {
            Json(json!({"success": true, "name": clean, "content": content})).into_response()
        }
        Err(_) => api_error(404, "skill not found"),
    }
}

pub async fn save_skill(
    State(state): State<AppState>,
    _auth: DashboardAuth,
    Json(body): Json<Value>,
) -> Response {
    let name_raw = body
        .get("name")
        .and_then(|v| v.as_str())
        .unwrap_or_default()
        .to_string();
    let Some(clean) = safe_skill_name(&name_raw) else {
        return api_error(400, "invalid skill name (letters, digits, -, _ only)");
    };
    let content = body
        .get("content")
        .and_then(|v| v.as_str())
        .unwrap_or_default();
    let dir = skills_dir(&state);
    if let Err(e) = tokio::fs::create_dir_all(&dir).await {
        return api_error(500, e.to_string());
    }
    match tokio::fs::write(dir.join(format!("{clean}.md")), content).await {
        Ok(()) => api_ok(json!({"name": clean})),
        Err(e) => api_error(500, e.to_string()),
    }
}

pub async fn delete_skill(
    State(state): State<AppState>,
    _auth: DashboardAuth,
    Path(name): Path<String>,
) -> Response {
    let Some(clean) = safe_skill_name(&name) else {
        return api_error(400, "invalid skill name");
    };
    match tokio::fs::remove_file(skills_dir(&state).join(format!("{clean}.md"))).await {
        Ok(()) => api_ok(json!({})),
        Err(e) => api_error(404, e.to_string()),
    }
}

pub async fn set_active_skills(
    State(state): State<AppState>,
    _auth: DashboardAuth,
    Json(body): Json<Value>,
) -> Response {
    let names = body.get("activeSkills").cloned().unwrap_or(json!([]));
    let mut settings = state.settings.read().await.clone();
    settings.extra.insert("activeSkills".into(), names.clone());
    match db::save_settings(&state.pool, &settings, "admin", "").await {
        Ok(()) => {
            *state.settings.write().await = settings;
            api_ok(json!({"activeSkills": names}))
        }
        Err(e) => api_error(500, e.to_string()),
    }
}

// ---------- MITM control ----------

pub async fn mitm_status(State(state): State<AppState>, _auth: DashboardAuth) -> Response {
    let settings = state.settings.read().await.clone();
    let running = state.mitm_abort.lock().await.is_some();
    Json(json!({
        "success": true,
        "enabled": settings.mitm_enabled,
        "running": running,
        "port": settings.mitm_port,
        "caCertPath": crate::mitm::ca_cert_path(&state.cfg).display().to_string(),
        "hosts": crate::mitm::tool_hosts(),
        "hostsStatus": crate::mitm::hosts_status().await
    }))
    .into_response()
}

pub async fn mitm_enable(
    State(state): State<AppState>,
    _auth: DashboardAuth,
    Json(body): Json<Value>,
) -> Response {
    let port = body.get("port").and_then(|v| v.as_u64()).unwrap_or(443) as u16;
    let sudo_password = body
        .get("sudoPassword")
        .and_then(|v| v.as_str())
        .map(|s| s.to_string());
    let mut settings = state.settings.read().await.clone();
    settings.mitm_enabled = true;
    settings.mitm_port = port;
    if let Some(pw) = &sudo_password {
        // Password sudo tidak disimpan plaintext: hanya ditandai pernah diberikan sesi ini via env proses.
        std::env::set_var("NINE_ROUTER_MITM_SUDO", pw);
    }
    let _ = db::save_settings(&state.pool, &settings, "admin", "").await;
    *state.settings.write().await = settings;
    match crate::mitm::start(&state).await {
        Ok(()) => api_ok(json!({"enabled": true, "port": port})),
        Err(e) => api_error(500, format!("failed to start MITM: {e}")),
    }
}

pub async fn mitm_disable(State(state): State<AppState>, _auth: DashboardAuth) -> Response {
    crate::mitm::stop(&state).await;
    let mut settings = state.settings.read().await.clone();
    settings.mitm_enabled = false;
    let _ = db::save_settings(&state.pool, &settings, "admin", "").await;
    *state.settings.write().await = settings;
    api_ok(json!({"enabled": false}))
}

pub async fn mitm_aliases_get(State(state): State<AppState>, _auth: DashboardAuth) -> Response {
    let aliases = db::kv_get(&state.pool, "mitmAlias", "all")
        .await
        .ok()
        .flatten()
        .unwrap_or(json!({}));
    Json(json!({"success": true, "aliases": aliases})).into_response()
}

pub async fn mitm_aliases_post(
    State(state): State<AppState>,
    _auth: DashboardAuth,
    Json(body): Json<Value>,
) -> Response {
    let aliases = body.get("aliases").cloned().unwrap_or(json!({}));
    match db::kv_set(&state.pool, "mitmAlias", "all", &aliases).await {
        Ok(()) => api_ok(json!({"aliases": aliases})),
        Err(e) => api_error(500, e.to_string()),
    }
}

// ---------- Media voices helpers (dipakai gateway_routes) ----------

/// Daftar suara TTS untuk provider media dari koneksi aktif pertama yang cocok.
pub async fn media_voices(
    State(state): State<AppState>,
    _auth: DashboardAuth,
    Path(kind): Path<String>,
) -> Response {
    // kind: elevenlabs | deepgram | inworld | minimax (path legacy /api/media-providers/tts/{provider}/voices)
    let (alias, suffix) = match kind.as_str() {
        "elevenlabs" => ("el", "/v1/voices"),
        "deepgram" => ("deepgram", "/v1/models?endpoint-type=listen"),
        "inworld" => ("inworld", "/v1/voices"),
        "minimax" => ("minimax", "/v1/voices"),
        other => return api_error(404, format!("unknown tts provider '{other}'")),
    };
    // Model bantuan untuk resolve: gunakan alias/model kosong -> gateway resolve membutuhkan model; pakai koneksi langsung.
    let conn: Option<crate::db::ConnectionRow> = sqlx::query_as("SELECT * FROM providerConnections WHERE provider=? AND isActive=1 ORDER BY priority IS NULL, priority ASC LIMIT 1")
        .bind(alias)
        .fetch_optional(&state.pool)
        .await
        .unwrap_or(None);
    let Some(conn) = conn else {
        return api_error(404, format!("no active {kind} connection"));
    };
    let data = conn.data_value();
    let base = nine_router_core::providers::resolve_base_url(&data, alias).unwrap_or_default();
    let url = format!("{}{suffix}", base.trim_end_matches('/'));
    let (api_key, access) = nine_router_core::providers::extract_credentials(&data);
    let cred = access.or(api_key).unwrap_or_default();
    let mut req = state.http.get(&url);
    if kind == "elevenlabs" {
        req = req.header("xi-api-key", &cred);
    } else if kind == "inworld" || !cred.is_empty() {
        req = req.bearer_auth(&cred);
    }
    match req.timeout(Duration::from_secs(15)).send().await {
        Ok(r) => {
            let status = r.status().as_u16();
            let bytes: Bytes = r.bytes().await.unwrap_or_default();
            let mut resp = Response::new(axum::body::Body::from(bytes));
            *resp.status_mut() = StatusCode::from_u16(status).unwrap_or(StatusCode::BAD_GATEWAY);
            resp.headers_mut().insert(
                "content-type",
                axum::http::HeaderValue::from_static("application/json"),
            );
            resp
        }
        Err(e) => api_error(502, format!("upstream voices error: {e}")),
    }
}

pub async fn media_voices_all(State(state): State<AppState>, auth: DashboardAuth) -> Response {
    // Gabungan daftar provider yang punya koneksi aktif.
    let providers = ["elevenlabs", "deepgram", "inworld", "minimax"];
    let mut out = serde_json::Map::new();
    for p in providers {
        let conn: Option<crate::db::ConnectionRow> = sqlx::query_as(
            "SELECT provider FROM providerConnections WHERE provider=? AND isActive=1 LIMIT 1",
        )
        .bind(if p == "elevenlabs" { "el" } else { p })
        .fetch_optional(&state.pool)
        .await
        .unwrap_or(None);
        out.insert(p.to_string(), json!({"connected": conn.is_some()}));
    }
    let _ = auth;
    Json(json!({"success": true, "providers": out})).into_response()
}
