//! Pengaturan: GET/PATCH settings (termasuk ganti password), proxy-test, database backup/export.

use crate::db;
use crate::state::AppState;
use crate::util::{api_error, api_ok, DashboardAuth};
use axum::extract::State;
use axum::response::{IntoResponse, Response};
use axum::Json;
use nine_router_core::auth;
use serde_json::{json, Value};
use std::time::{Duration, Instant};

/// GET /api/settings
pub async fn get_settings(State(state): State<AppState>, _auth: DashboardAuth) -> Response {
    let settings = state.settings.read().await.clone();
    let mut v = settings.to_public_json();
    // Default legacy yang selalu diekspos frontend dashboard modern.
    if let Value::Object(ref mut m) = v {
        for (k, val) in [
            ("requireApiKey", json!(settings.require_api_key)),
            ("authMode", json!(settings.auth_mode)),
            ("rtkEnabled", json!(settings.token_saver_enabled)),
            ("mitmEnabled", json!(settings.mitm_enabled)),
            ("mitmPort", json!(settings.mitm_port)),
            ("tunnelEnabled", json!(settings.tunnel_enabled)),
            (
                "semanticCacheEnabled",
                json!(settings.semantic_cache_enabled),
            ),
        ] {
            m.entry(k.to_string()).or_insert(val);
        }
    }
    Json(v).into_response()
}

/// PATCH /api/settings — merge parsial aman; {currentPassword,newPassword} untuk ganti password.
pub async fn patch_settings(
    State(state): State<AppState>,
    _auth: DashboardAuth,
    Json(body): Json<Value>,
) -> Response {
    let mut settings = state.settings.read().await.clone();

    if let Some(new_pw) = body.get("newPassword").and_then(|v| v.as_str()) {
        let current = body
            .get("currentPassword")
            .and_then(|v| v.as_str())
            .unwrap_or_default();
        let stored_argon = settings.argon2_hash().map(|s| s.to_string());
        let stored_bcrypt = settings.effective_password_hash().to_string();
        let ok = if let Some(a) = &stored_argon {
            auth::verify_password(current, a)
        } else if !stored_bcrypt.is_empty() {
            auth::verify_password(current, &stored_bcrypt)
        } else {
            current == "123456" || current == std::env::var("INITIAL_PASSWORD").unwrap_or_default()
        };
        if !ok {
            return api_error(401, "current password is incorrect");
        }
        if new_pw.len() < 6 {
            return api_error(400, "new password must be at least 6 characters");
        }
        match crate::routes::auth::set_password(&state, new_pw).await {
            Ok(()) => {}
            Err(e) => return api_error(500, e),
        }
        settings = state.settings.read().await.clone();
    }

    let Some(obj) = body.as_object() else {
        return api_error(400, "settings body must be a JSON object");
    };
    let mitm_was = settings.mitm_enabled;
    for (k, v) in obj {
        if k == "password" || k == "passwordHash" || k == "currentPassword" || k == "newPassword" {
            continue; // secret hanya lewat alur ganti password di atas
        }
        settings.set(k, v.clone());
    }
    if let Err(e) = db::save_settings(&state.pool, &settings, "admin", "").await {
        return api_error(500, e.to_string());
    }

    // Sinkronisasi outbound proxy ke env proses (perilaku runtime legacy) + note agar client berikutnya memakainya.
    sync_outbound_proxy_env(&settings);

    *state.settings.write().await = settings.clone();

    // MITM hidup/mati mengikuti toggle (best-effort; error dilaporkan di respons).
    let mut mitm_note = Value::Null;
    if settings.mitm_enabled && !mitm_was {
        match crate::mitm::start(&state).await {
            Ok(()) => mitm_note = json!("started"),
            Err(e) => mitm_note = json!(format!("failed to start: {e}")),
        }
    } else if !settings.mitm_enabled && mitm_was {
        crate::mitm::stop(&state).await;
        mitm_note = json!("stopped");
    }

    let mut resp = settings.to_public_json();
    if let Value::Object(ref mut m) = resp {
        m.insert("mitmAction".into(), mitm_note);
    }
    Json(resp).into_response()
}

fn sync_outbound_proxy_env(settings: &nine_router_core::settings::Settings) {
    let enabled = settings
        .get("outboundProxyEnabled")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let url = settings
        .get("outboundProxyUrl")
        .and_then(|v| v.as_str().map(|s| s.to_string()))
        .unwrap_or_default();
    let no_proxy = settings
        .get("outboundNoProxy")
        .and_then(|v| v.as_str().map(|s| s.to_string()))
        .unwrap_or_default();
    if enabled && !url.is_empty() {
        for k in [
            "HTTP_PROXY",
            "HTTPS_PROXY",
            "ALL_PROXY",
            "NINE_ROUTER_PROXY_URL",
        ] {
            std::env::set_var(k, &url);
        }
        if !no_proxy.is_empty() {
            std::env::set_var("NO_PROXY", &no_proxy);
        }
    } else {
        for k in ["HTTP_PROXY", "HTTPS_PROXY", "ALL_PROXY"] {
            std::env::remove_var(k);
        }
    }
}

/// POST /api/settings/proxy-test {url?, proxyUrl?}
pub async fn proxy_test(
    State(state): State<AppState>,
    _auth: DashboardAuth,
    Json(body): Json<Value>,
) -> Response {
    let url = body
        .get("url")
        .and_then(|v| v.as_str())
        .unwrap_or("https://example.com")
        .to_string();
    let proxy_url = body
        .get("proxyUrl")
        .or_else(|| body.get("proxy"))
        .and_then(|v| v.as_str())
        .map(|s| s.to_string());
    let client = match &proxy_url {
        Some(p) => match reqwest::Proxy::all(p) {
            Ok(proxy) => reqwest::Client::builder()
                .proxy(proxy)
                .timeout(Duration::from_secs(15))
                .build()
                .unwrap_or_else(|_| state.http.clone()),
            Err(e) => return api_error(400, format!("invalid proxy: {e}")),
        },
        None => state.http.clone(),
    };
    let started = Instant::now();
    match client
        .get(&url)
        .timeout(Duration::from_secs(15))
        .send()
        .await
    {
        Ok(r) => {
            let status = r.status().as_u16();
            let _ = r.bytes().await;
            api_ok(
                json!({"ok": true, "status": status, "latencyMs": started.elapsed().as_millis() as u64, "url": url}),
            )
        }
        Err(e) => api_ok(
            json!({"ok": false, "error": e.to_string(), "latencyMs": started.elapsed().as_millis() as u64, "url": url}),
        ),
    }
}

/// GET /api/settings/database — info DB & backup terakhir.
pub async fn database_info(State(state): State<AppState>, _auth: DashboardAuth) -> Response {
    let db_path = state.cfg.db_path();
    let meta = db::get_settings_blob(&state.pool).await.unwrap_or_default();
    let _ = meta;
    let version: Option<(String,)> =
        sqlx::query_as("SELECT value FROM _meta WHERE key='schemaVersion'")
            .fetch_optional(&state.pool)
            .await
            .unwrap_or(None);
    let rust_version: Option<(String,)> =
        sqlx::query_as("SELECT value FROM _meta WHERE key='rustAppVersion'")
            .fetch_optional(&state.pool)
            .await
            .unwrap_or(None);
    let size = std::fs::metadata(&db_path).map(|m| m.len()).unwrap_or(0);
    api_ok(json!({
        "path": db_path.display().to_string(),
        "sizeBytes": size,
        "schemaVersion": version.map(|r| r.0).unwrap_or_default(),
        "rustAppVersion": rust_version.map(|r| r.0).unwrap_or_default(),
        "journalMode": "WAL"
    }))
}

/// POST /api/settings/database {action:"backup"|"export"}
pub async fn database_action(
    State(state): State<AppState>,
    _auth: DashboardAuth,
    Json(body): Json<Value>,
) -> Response {
    let action = body
        .get("action")
        .and_then(|v| v.as_str())
        .unwrap_or("backup");
    match action {
        "backup" => {
            let backups = state.cfg.data_dir.join("db").join("backups");
            if let Err(e) = tokio::fs::create_dir_all(&backups).await {
                return api_error(500, e.to_string());
            }
            let ts = chrono::Utc::now().format("%Y%m%d-%H%M%S").to_string();
            let dest = backups.join(format!("backup-{ts}.sqlite"));
            match sqlx::query(&format!("VACUUM INTO '{}'", dest.display()))
                .execute(&state.pool)
                .await
            {
                Ok(_) => api_ok(json!({"backupPath": dest.display().to_string()})),
                Err(e) => api_error(500, format!("backup failed: {e}")),
            }
        }
        "export" => {
            // Export subset aman (tanpa plaintext API key).
            let settings = state.settings.read().await.clone();
            let combos: Vec<db::ComboRow> = sqlx::query_as("SELECT * FROM combos")
                .fetch_all(&state.pool)
                .await
                .unwrap_or_default();
            let conns: Vec<db::ConnectionRow> = sqlx::query_as("SELECT * FROM providerConnections")
                .fetch_all(&state.pool)
                .await
                .unwrap_or_default();
            api_ok(json!({
                "exportedAt": db::now_iso(),
                "settings": settings.to_public_json(),
                "combos": combos.iter().map(crate::serializers::combo_json).collect::<Vec<_>>(),
                "providerConnections": conns.iter().map(crate::serializers::connection_json).collect::<Vec<_>>()
            }))
        }
        _ => api_error(400, "unknown action (backup|export)"),
    }
}
