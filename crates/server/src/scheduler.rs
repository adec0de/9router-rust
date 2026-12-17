//! Scheduler latar belakang:
//! - backgroundTokenRefresh (5 menit, lead ≥30 menit) — refresh OAuth proaktif,
//! - quotaAutoPing claude/codex (60 detik tick, throttle 10 menit per koneksi),
//! - catalog sync harian dari models.dev,
//! - free-tier radar per jam (ringkasan kesehatan provider dari usageHistory).

use crate::db::{self, ConnectionRow};
use crate::gateway::{self, Target};
use crate::state::AppState;
use serde_json::{json, Value};
use std::time::Duration;

/// Mulai semua scheduler sebagai task terpisah (hidup selama proses).
pub fn spawn_all(state: &AppState) {
    let s = state.clone();
    tokio::spawn(async move { background_token_refresh_loop(s).await });
    let s = state.clone();
    tokio::spawn(async move { quota_auto_ping_loop(s).await });
    let s = state.clone();
    tokio::spawn(async move { catalog_sync_loop(s).await });
    let s = state.clone();
    tokio::spawn(async move { free_tier_radar_loop(s).await });
}

fn target_from_connection(c: &ConnectionRow) -> Target {
    Target {
        provider: c.provider.clone(),
        upstream_model: String::new(),
        connection_id: Some(c.id.clone()),
        node_id: None,
        data: c.data_value(),
        auth_type: c.auth_type.clone(),
    }
}

async fn background_token_refresh_loop(state: AppState) {
    if std::env::var("DISABLE_BACKGROUND_TOKEN_REFRESH")
        .map(|v| matches!(v.as_str(), "1" | "true" | "yes" | "on"))
        .unwrap_or(false)
    {
        return;
    }
    tokio::time::sleep(Duration::from_secs(10)).await;
    let mut interval = tokio::time::interval(Duration::from_secs(300));
    loop {
        interval.tick().await;
        let affected = {
            let sensitive_delay_ms: i64 = std::env::var("BG_REFRESH_GOOGLE_DELAY_MS")
                .ok()
                .and_then(|v| v.parse().ok())
                .unwrap_or(12_000);
            let normal_delay_ms: i64 = std::env::var("BG_REFRESH_DELAY_MS")
                .ok()
                .and_then(|v| v.parse().ok())
                .unwrap_or(1500);
            let rows: Vec<ConnectionRow> = sqlx::query_as(
                "SELECT * FROM providerConnections WHERE isActive=1 AND authType='oauth'",
            )
            .fetch_all(&state.pool)
            .await
            .unwrap_or_default();
            let now = db::now_iso();
            let lead_cutoff = (chrono::Utc::now() + chrono::Duration::minutes(30))
                .format("%Y-%m-%dT%H:%M:%S%.3fZ")
                .to_string();
            let mut count = 0;
            for conn in &rows {
                let data = conn.data_value();
                let refresh = data
                    .get("refreshToken")
                    .and_then(|v| v.as_str())
                    .unwrap_or_default();
                let expires = data
                    .get("expiresAt")
                    .and_then(|v| v.as_str())
                    .unwrap_or_default();
                if refresh.is_empty()
                    || expires.is_empty()
                    || expires > lead_cutoff.as_str()
                    || expires < now.as_str() && false
                {
                    continue;
                }
                if expires > lead_cutoff.as_str() {
                    continue;
                }
                let target = target_from_connection(conn);
                let _ = gateway::refresh_if_needed_pub(&state, &target).await;
                count += 1;
                let sensitive = matches!(
                    conn.provider.as_str(),
                    "ag" | "antigravity" | "gc" | "gemini-cli"
                );
                let delay = if sensitive {
                    sensitive_delay_ms
                } else {
                    normal_delay_ms
                };
                tokio::time::sleep(Duration::from_millis(delay.max(0) as u64)).await;
            }
            count
        };
        if affected > 0 {
            state
                .push_console(format!(
                    "[bg-refresh] checked oauth connections, refreshed {affected}"
                ))
                .await;
        }
    }
}

async fn quota_auto_ping_loop(state: AppState) {
    let mut interval = tokio::time::interval(Duration::from_secs(60));
    loop {
        interval.tick().await;
        let settings = state.settings.read().await.clone();
        for (settings_key, alias, ping_model) in [
            ("claudeAutoPing", "cc", "claude-haiku-4-5-20251001"),
            ("codexAutoPing", "cx", "gpt-5.6-terra"),
        ] {
            let Some(cfg) = settings.get(settings_key) else {
                continue;
            };
            let opted: Vec<String> = collect_opted_connections(&cfg, &state).await;
            for conn_id in opted {
                // Throttle 10 menit per koneksi via kv state.
                let state_key = conn_id.clone();
                let last: Option<Value> = db::kv_get(&state.pool, "quotaPing", &state_key)
                    .await
                    .ok()
                    .flatten();
                let last_ts = last
                    .as_ref()
                    .and_then(|v| v.get("updatedAt"))
                    .and_then(|v| v.as_str())
                    .unwrap_or("");
                if !last_ts.is_empty() {
                    if let Ok(parsed) = chrono::DateTime::parse_from_rfc3339(last_ts) {
                        if chrono::Utc::now()
                            .signed_duration_since(parsed.with_timezone(&chrono::Utc))
                            .num_minutes()
                            < 10
                        {
                            continue;
                        }
                    }
                }
                let conn: Option<ConnectionRow> =
                    sqlx::query_as("SELECT * FROM providerConnections WHERE id=? AND isActive=1")
                        .bind(&conn_id)
                        .fetch_optional(&state.pool)
                        .await
                        .unwrap_or(None);
                let Some(conn) = conn else { continue };
                if conn.provider != alias {
                    continue;
                }
                let payload = json!({
                    "model": format!("{alias}/{ping_model}"),
                    "messages": [{"role":"user","content":"hi"}],
                    "max_tokens": 1,
                    "stream": false
                });
                match gateway::handle_chat_canonical(
                    &state,
                    None,
                    &payload,
                    "/internal/quota-auto-ping",
                    "127.0.0.1",
                )
                .await
                {
                    Ok(_) => {
                        let _ = db::kv_set(
                            &state.pool,
                            "quotaPing",
                            &state_key,
                            &json!({"updatedAt": db::now_iso(), "status": "ok"}),
                        )
                        .await;
                    }
                    Err(e) => {
                        let _ = db::kv_set(&state.pool, "quotaPing", &state_key, &json!({"updatedAt": db::now_iso(), "status": format!("error {}", e.status)})).await;
                    }
                }
            }
        }
    }
}

async fn collect_opted_connections(cfg: &Value, state: &AppState) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    if let Some(conns) = cfg.get("connections").and_then(|v| v.as_object()) {
        for (id, v) in conns {
            if v.as_bool().unwrap_or(false) {
                out.push(id.clone());
            }
        }
    }
    if let Some(schedules) = cfg.get("schedules").and_then(|v| v.as_object()) {
        for id in schedules.keys() {
            if !out.contains(id) {
                out.push(id.clone());
            }
        }
    }
    let _ = state;
    out
}

async fn catalog_sync_loop(state: AppState) {
    let mut interval = tokio::time::interval(Duration::from_secs(86_400));
    interval.tick().await; // lewati tick pertama agar start cepat
    loop {
        interval.tick().await;
        match crate::routes::models::sync_catalog(&state).await {
            Ok(msg) => {
                state.push_console(format!("[catalog] {msg}")).await;
            }
            Err(e) => {
                state
                    .push_console(format!("[catalog] sync failed: {e}"))
                    .await;
            }
        }
    }
}

async fn free_tier_radar_loop(state: AppState) {
    let mut interval = tokio::time::interval(Duration::from_secs(3600));
    interval.tick().await;
    loop {
        interval.tick().await;
        // Hitung ulang kesehatan provider dari usageHistory 24 jam terakhir (best-effort).
        let rows = sqlx::query("SELECT provider, COUNT(*) AS total, SUM(CASE WHEN status='ok' THEN 1 ELSE 0 END) AS ok FROM usageHistory WHERE timestamp >= datetime('now','-1 day') GROUP BY provider")
            .fetch_all(&state.pool)
            .await
            .unwrap_or_default();
        use sqlx::Row;
        for row in &rows {
            let provider = row.try_get::<Option<String>, _>("provider").unwrap_or(None);
            let Some(provider) = provider else { continue };
            let total = row.try_get::<i64, _>("total").unwrap_or(0);
            let ok = row
                .try_get::<Option<i64>, _>("ok")
                .unwrap_or(None)
                .unwrap_or(0);
            let rate = if total > 0 {
                ok as f64 / total as f64
            } else {
                0.0
            };
            let _ = db::kv_set(
                &state.pool,
                "freeProviderRadar",
                &provider,
                &json!({"successRate24h": rate, "requests24h": total, "updatedAt": db::now_iso()}),
            )
            .await;
            let _ = sqlx::query("INSERT INTO freeProviderHealth(provider,outcomes,updatedAt) VALUES(?,?,?) ON CONFLICT(provider) DO UPDATE SET outcomes=excluded.outcomes, updatedAt=excluded.updatedAt")
                .bind(&provider)
                .bind(json!([{"at": db::now_iso(), "ok": rate > 0.5}]).to_string())
                .bind(db::now_iso())
                .execute(&state.pool)
                .await;
        }
    }
}
