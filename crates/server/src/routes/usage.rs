//! Usage & observability: stats/history/chart/logs/stream SSE, notifikasi, webhook,
//! teams, audit/security log, guardrail read model.

use crate::db;
use crate::state::AppState;
use crate::util::{api_error, api_ok, pagination, DashboardAuth};
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use axum::Json;
use futures_util::stream::{self, Stream};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::convert::Infallible;
use std::time::Duration;

fn usage_row_json(row: &sqlx::sqlite::SqliteRow) -> Value {
    use sqlx::Row;
    json!({
        "id": row.try_get::<i64, _>("id").unwrap_or(0),
        "timestamp": row.try_get::<String, _>("timestamp").unwrap_or_default(),
        "provider": row.try_get::<Option<String>, _>("provider").unwrap_or(None),
        "model": row.try_get::<Option<String>, _>("model").unwrap_or(None),
        "connectionId": row.try_get::<Option<String>, _>("connectionId").unwrap_or(None),
        "apiKey": row.try_get::<Option<String>, _>("apiKey").unwrap_or(None),
        "endpoint": row.try_get::<Option<String>, _>("endpoint").unwrap_or(None),
        "promptTokens": row.try_get::<i64, _>("promptTokens").unwrap_or(0),
        "completionTokens": row.try_get::<i64, _>("completionTokens").unwrap_or(0),
        "cost": row.try_get::<f64, _>("cost").unwrap_or(0.0),
        "status": row.try_get::<Option<String>, _>("status").unwrap_or(None),
        "meta": serde_json::from_str::<Value>(&row.try_get::<String, _>("meta").unwrap_or_default()).unwrap_or(json!({}))
    })
}

/// GET /api/usage/stats
pub async fn usage_stats(State(state): State<AppState>, _auth: DashboardAuth) -> Response {
    // COUNT/SUM integer didecode sebagai i64 (decode INTEGER→f64 di sqlx SQLite gagal dan menelan error).
    let count_q = |sql: &'static str| {
        let pool = state.pool.clone();
        async move {
            let row: Option<(i64,)> = sqlx::query_as(sql)
                .fetch_optional(&pool)
                .await
                .unwrap_or(None);
            row.map(|r| r.0).unwrap_or(0)
        }
    };
    let today = db::now_iso()[..10].to_string();
    let today_requests = {
        let pool = state.pool.clone();
        let today = today.clone();
        async move {
            let row: Option<(i64,)> =
                sqlx::query_as("SELECT COUNT(*) FROM usageHistory WHERE substr(timestamp,1,10)=?")
                    .bind(&today)
                    .fetch_optional(&pool)
                    .await
                    .unwrap_or(None);
            row.map(|r| r.0).unwrap_or(0)
        }
    };
    let cost_row: Option<(f64,)> =
        sqlx::query_as("SELECT COALESCE(SUM(cost),0.0) FROM usageHistory")
            .fetch_optional(&state.pool)
            .await
            .unwrap_or(None);
    let cost = cost_row.map(|r| r.0).unwrap_or(0.0);
    let (t_req, t_today, tokens, errors) = tokio::join!(
        count_q("SELECT COUNT(*) FROM usageHistory"),
        today_requests,
        count_q("SELECT COALESCE(SUM(promptTokens+completionTokens),0) FROM usageHistory"),
        count_q("SELECT COUNT(*) FROM usageHistory WHERE status!='ok'")
    );
    let success_rate = if t_req > 0 {
        (((t_req - errors) as f64 / t_req as f64) * 1000.0).round() / 10.0
    } else {
        0.0
    };
    Json(json!({
        "success": true,
        "stats": {
            "totalRequests": t_req,
            "todayRequests": t_today,
            "totalTokens": tokens,
            "totalCostUsd": cost,
            "errors": errors,
            "successRate": success_rate
        }
    }))
    .into_response()
}

/// GET /api/usage/history?page&limit&provider&model&status&q
pub async fn usage_history(
    State(state): State<AppState>,
    _auth: DashboardAuth,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    let (offset, limit) = pagination(&q);
    let provider = q.get("provider").cloned().unwrap_or_default();
    let model = q.get("model").cloned().unwrap_or_default();
    let status = q.get("status").cloned().unwrap_or_default();
    let where_sql =
        "WHERE (provider LIKE ? OR ?='') AND (model LIKE ? OR ?='') AND (status LIKE ? OR ?='')";
    let total: Option<(i64,)> =
        sqlx::query_as(&format!("SELECT COUNT(*) FROM usageHistory {where_sql}"))
            .bind(format!("%{provider}%"))
            .bind(&provider)
            .bind(format!("%{model}%"))
            .bind(&model)
            .bind(format!("%{status}%"))
            .bind(&status)
            .fetch_optional(&state.pool)
            .await
            .unwrap_or(None);
    let rows = sqlx::query(&format!("SELECT id,timestamp,provider,model,connectionId,apiKey,endpoint,promptTokens,completionTokens,cost,status,tokens,meta FROM usageHistory {where_sql} ORDER BY id DESC LIMIT ? OFFSET ?"))
        .bind(format!("%{provider}%"))
        .bind(&provider)
        .bind(format!("%{model}%"))
        .bind(&model)
        .bind(format!("%{status}%"))
        .bind(&status)
        .bind(limit)
        .bind(offset)
        .fetch_all(&state.pool)
        .await
        .unwrap_or_default();
    Json(json!({
        "success": true,
        "history": rows.iter().map(usage_row_json).collect::<Vec<_>>(),
        "data": rows.iter().map(usage_row_json).collect::<Vec<_>>(),
        "total": total.map(|r| r.0).unwrap_or(0),
        "page": offset / limit.max(1) + 1,
        "limit": limit
    }))
    .into_response()
}

/// GET /api/usage/chart?days=
pub async fn usage_chart(
    State(state): State<AppState>,
    _auth: DashboardAuth,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    let days: i64 = q
        .get("days")
        .and_then(|v| v.parse().ok())
        .unwrap_or(30)
        .clamp(1, 365);
    let rows = sqlx::query("SELECT substr(timestamp,1,10) AS day, COUNT(*) AS req, COALESCE(SUM(promptTokens),0) AS pt, COALESCE(SUM(completionTokens),0) AS ct, COALESCE(SUM(cost),0) AS c FROM usageHistory GROUP BY day ORDER BY day DESC LIMIT ?")
        .bind(days)
        .fetch_all(&state.pool)
        .await
        .unwrap_or_default();
    use sqlx::Row;
    let mut data: Vec<Value> = rows
        .iter()
        .map(|r| {
            let pt = r.try_get::<i64, _>("pt").unwrap_or(0);
            let ct = r.try_get::<i64, _>("ct").unwrap_or(0);
            json!({
                "date": r.try_get::<String, _>("day").unwrap_or_default(),
                "requests": r.try_get::<i64, _>("req").unwrap_or(0),
                "promptTokens": pt,
                "completionTokens": ct,
                "totalTokens": pt + ct,
                "cost": r.try_get::<f64, _>("c").unwrap_or(0.0)
            })
        })
        .collect();
    data.reverse();
    Json(json!({"success": true, "data": data})).into_response()
}

/// GET /api/usage/logs — requestDetails terbaru.
pub async fn usage_logs(
    State(state): State<AppState>,
    _auth: DashboardAuth,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    let (offset, limit) = pagination(&q);
    let rows = sqlx::query("SELECT id,timestamp,provider,model,connectionId,status,data FROM requestDetails ORDER BY timestamp DESC LIMIT ? OFFSET ?")
        .bind(limit)
        .bind(offset)
        .fetch_all(&state.pool)
        .await
        .unwrap_or_default();
    use sqlx::Row;
    let logs: Vec<Value> = rows
        .iter()
        .map(|r| json!({
            "id": r.try_get::<String, _>("id").unwrap_or_default(),
            "timestamp": r.try_get::<String, _>("timestamp").unwrap_or_default(),
            "provider": r.try_get::<Option<String>, _>("provider").unwrap_or(None),
            "model": r.try_get::<Option<String>, _>("model").unwrap_or(None),
            "connectionId": r.try_get::<Option<String>, _>("connectionId").unwrap_or(None),
            "status": r.try_get::<Option<String>, _>("status").unwrap_or(None),
            "data": serde_json::from_str::<Value>(&r.try_get::<String, _>("data").unwrap_or_default()).unwrap_or(json!({}))
        }))
        .collect();
    Json(json!({"success": true, "logs": logs, "data": logs})).into_response()
}

/// GET /api/usage/request-logs — alias history (shape legacy).
pub async fn request_logs(
    state: State<AppState>,
    auth: DashboardAuth,
    q: Query<HashMap<String, String>>,
) -> Response {
    usage_history(state, auth, q).await
}

/// GET /api/usage/request-details?id=&connectionId=
pub async fn request_details(
    State(state): State<AppState>,
    _auth: DashboardAuth,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    if let Some(id) = q.get("id") {
        let row = sqlx::query("SELECT id,timestamp,provider,model,connectionId,status,data FROM requestDetails WHERE id=?")
            .bind(id)
            .fetch_optional(&state.pool)
            .await
            .unwrap_or(None);
        return match row {
            Some(r) => {
                use sqlx::Row;
                Json(json!({"success": true, "data": serde_json::from_str::<Value>(&r.try_get::<String, _>("data").unwrap_or_default()).unwrap_or(json!({
                    "id": r.try_get::<String, _>("id").unwrap_or_default(), "timestamp": r.try_get::<String, _>("timestamp").unwrap_or_default()
                }))}))
                .into_response()
            }
            None => api_error(404, "request detail not found"),
        };
    }
    let conn_id = q.get("connectionId").cloned().unwrap_or_default();
    let (offset, limit) = pagination(&q);
    let mut query = sqlx::query("SELECT id,timestamp,provider,model,connectionId,status,data FROM requestDetails WHERE (connectionId=? OR ?='') ORDER BY timestamp DESC LIMIT ? OFFSET ?");
    query = query.bind(&conn_id).bind(&conn_id).bind(limit).bind(offset);
    let rows = query.fetch_all(&state.pool).await.unwrap_or_default();
    use sqlx::Row;
    let data: Vec<Value> = rows
        .iter()
        .map(|r| {
            serde_json::from_str::<Value>(&r.try_get::<String, _>("data").unwrap_or_default())
                .unwrap_or(json!({"id": r.try_get::<String, _>("id").unwrap_or_default()}))
        })
        .collect();
    Json(json!({"success": true, "data": data})).into_response()
}

/// GET /api/usage/providers
pub async fn usage_providers(State(state): State<AppState>, _auth: DashboardAuth) -> Response {
    let rows = sqlx::query("SELECT provider, COUNT(*) AS req, COALESCE(SUM(promptTokens+completionTokens),0) AS tok, COALESCE(SUM(cost),0) AS c FROM usageHistory GROUP BY provider ORDER BY tok DESC")
        .fetch_all(&state.pool)
        .await
        .unwrap_or_default();
    use sqlx::Row;
    let data: Vec<Value> = rows
        .iter()
        .map(|r| {
            json!({
                "provider": r.try_get::<Option<String>, _>("provider").unwrap_or(None),
                "requests": r.try_get::<i64, _>("req").unwrap_or(0),
                "tokens": r.try_get::<i64, _>("tok").unwrap_or(0),
                "cost": r.try_get::<f64, _>("c").unwrap_or(0.0)
            })
        })
        .collect();
    Json(json!({"success": true, "providers": data, "data": data})).into_response()
}

/// GET /api/usage/stream — SSE event usage realtime.
pub async fn usage_stream(State(state): State<AppState>, _auth: DashboardAuth) -> Response {
    let mut rx = state.events.subscribe();
    let stream: std::pin::Pin<Box<dyn Stream<Item = Result<Event, Infallible>> + Send>> =
        Box::pin(async_stream_events(&mut rx).await);
    Sse::new(stream)
        .keep_alive(
            KeepAlive::new()
                .interval(Duration::from_secs(15))
                .text("ping"),
        )
        .into_response()
}

async fn async_stream_events(
    rx: &mut tokio::sync::broadcast::Receiver<String>,
) -> impl Stream<Item = Result<Event, Infallible>> {
    let (tx, rx_stream) = tokio::sync::mpsc::channel::<Result<Event, Infallible>>(64);
    let mut rx2 = rx.resubscribe();
    tokio::spawn(async move {
        loop {
            match rx2.recv().await {
                Ok(line) => {
                    let _ = tx.send(Ok(Event::default().data(line))).await;
                }
                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                Err(_) => break,
            }
        }
    });
    stream::unfold(rx_stream, |mut rx_stream| async move {
        rx_stream.recv().await.map(|item| (item, rx_stream))
    })
}

/// GET /api/usage/{connectionId} — ringkasan per koneksi.
pub async fn usage_by_connection(
    State(state): State<AppState>,
    _auth: DashboardAuth,
    Path(id): Path<String>,
) -> Response {
    let conn: Option<crate::db::ConnectionRow> =
        sqlx::query_as("SELECT * FROM providerConnections WHERE id=?")
            .bind(&id)
            .fetch_optional(&state.pool)
            .await
            .unwrap_or(None);
    let Some(conn) = conn else {
        return api_error(404, "connection not found");
    };
    let row: Option<(i64, i64, f64)> = sqlx::query_as("SELECT COUNT(*), COALESCE(SUM(promptTokens+completionTokens),0), COALESCE(SUM(cost),0) FROM usageHistory WHERE connectionId=?")
        .bind(&id)
        .fetch_optional(&state.pool)
        .await
        .unwrap_or(None);
    let (req, tok, cost) = row.unwrap_or((0, 0, 0.0));
    let health = state.health.lock().await.get(&id).cloned();
    Json(json!({
        "success": true,
        "connection": crate::serializers::connection_json(&conn),
        "usage": {"requests": req, "tokens": tok, "costUsd": cost},
        "health": health.map(|h| json!({"successRate": h.success_ewma, "latencyMs": h.latency_ms_ewma, "samples": h.samples}))
    }))
    .into_response()
}

/// Reset kuota provider: tidak ada API publik untuk me-reset kuota Claude/Codex dari sisi router.
/// Mengembalikan 501 jujur + mencatat audit (bukan sukses palsu).
pub async fn quota_reset_unsupported(
    State(state): State<AppState>,
    _auth: DashboardAuth,
    Path(id): Path<String>,
) -> Response {
    let _ = db::write_audit(
        &state.pool,
        "admin",
        "usage.quota-reset.unsupported",
        &id,
        "",
        "",
        "",
    )
    .await;
    api_error(501, "quota reset is not available: upstream providers do not expose a reset API to the router; quotas reset on their own schedule")
}

// ---------- Notifications ----------

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct NotificationRow {
    pub id: String,
    pub at: String,
    #[sqlx(rename = "dedupeKey")]
    pub dedupe_key: Option<String>,
    #[sqlx(rename = "type")]
    pub ntype: String,
    pub severity: String,
    pub title: String,
    pub body: Option<String>,
    #[sqlx(rename = "readAt")]
    pub read_at: Option<String>,
    #[sqlx(rename = "ackAt")]
    pub ack_at: Option<String>,
}

fn notification_json(n: &NotificationRow) -> Value {
    json!({
        "id": n.id, "at": n.at, "dedupeKey": n.dedupe_key.clone().unwrap_or_default(),
        "type": n.ntype, "severity": n.severity, "title": n.title, "body": n.body.clone().unwrap_or_default(),
        "readAt": n.read_at.clone().unwrap_or_default(), "ackAt": n.ack_at.clone().unwrap_or_default(),
        "read": n.read_at.as_ref().map(|s| !s.is_empty()).unwrap_or(false)
    })
}

pub async fn list_notifications(
    State(state): State<AppState>,
    _auth: DashboardAuth,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    let (offset, limit) = pagination(&q);
    let rows: Vec<NotificationRow> =
        sqlx::query_as("SELECT * FROM notifications ORDER BY at DESC LIMIT ? OFFSET ?")
            .bind(limit)
            .bind(offset)
            .fetch_all(&state.pool)
            .await
            .unwrap_or_default();
    let unread: Option<(i64,)> =
        sqlx::query_as("SELECT COUNT(*) FROM notifications WHERE readAt='' OR readAt IS NULL")
            .fetch_optional(&state.pool)
            .await
            .unwrap_or(None);
    Json(json!({
        "success": true,
        "notifications": rows.iter().map(notification_json).collect::<Vec<_>>(),
        "unreadCount": unread.map(|r| r.0).unwrap_or(0)
    }))
    .into_response()
}

pub async fn create_notification(
    State(state): State<AppState>,
    _auth: DashboardAuth,
    Json(body): Json<Value>,
) -> Response {
    let title = body
        .get("title")
        .and_then(|v| v.as_str())
        .unwrap_or_default()
        .to_string();
    if title.is_empty() {
        return api_error(400, "title is required");
    }
    let dedupe = body
        .get("dedupeKey")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    match db::insert_notification(
        &state.pool,
        body.get("type").and_then(|v| v.as_str()).unwrap_or("info"),
        body.get("severity")
            .and_then(|v| v.as_str())
            .unwrap_or("info"),
        &title,
        body.get("body").and_then(|v| v.as_str()).unwrap_or(""),
        &dedupe,
    )
    .await
    {
        Ok(()) => {
            fire_webhooks(&state, "notification", &json!({"title": title})).await;
            api_ok(json!({}))
        }
        Err(e) => api_error(500, e.to_string()),
    }
}

pub async fn read_notification(
    State(state): State<AppState>,
    _auth: DashboardAuth,
    Path(id): Path<String>,
) -> Response {
    match sqlx::query("UPDATE notifications SET readAt=? WHERE id=?")
        .bind(db::now_iso())
        .bind(&id)
        .execute(&state.pool)
        .await
    {
        Ok(_) => api_ok(json!({})),
        Err(e) => api_error(500, e.to_string()),
    }
}

pub async fn read_all_notifications(
    State(state): State<AppState>,
    _auth: DashboardAuth,
) -> Response {
    match sqlx::query("UPDATE notifications SET readAt=? WHERE readAt='' OR readAt IS NULL")
        .bind(db::now_iso())
        .execute(&state.pool)
        .await
    {
        Ok(_) => api_ok(json!({})),
        Err(e) => api_error(500, e.to_string()),
    }
}

/// Kirim event ke webhook target aktif yang cocok (filterEvents "*" atau nama event).
pub async fn fire_webhooks(state: &AppState, event_type: &str, payload: &Value) {
    #[derive(sqlx::FromRow)]
    struct Hook {
        url: String,
        #[sqlx(rename = "filterEvents")]
        filter_events: Option<String>,
    }
    let hooks: Vec<Hook> =
        sqlx::query_as("SELECT id,url,filterEvents FROM webhookTargets WHERE enabled=1")
            .fetch_all(&state.pool)
            .await
            .unwrap_or_default();
    for hook in hooks {
        let filter = hook.filter_events.clone().unwrap_or_else(|| "*".into());
        let matched = filter
            .split(',')
            .any(|f| f.trim() == "*" || f.trim() == event_type);
        if matched {
            let body = json!({"event": event_type, "at": db::now_iso(), "data": payload});
            let _ = state
                .http
                .post(&hook.url)
                .timeout(Duration::from_secs(5))
                .json(&body)
                .send()
                .await;
        }
    }
}

// ---------- Webhooks CRUD ----------

#[derive(Debug, Clone, sqlx::FromRow)]
struct WebhookRow {
    id: String,
    #[sqlx(rename = "type")]
    wtype: String,
    url: String,
    enabled: Option<i64>,
    #[sqlx(rename = "filterEvents")]
    filter_events: Option<String>,
    #[sqlx(rename = "createdAt")]
    created_at: String,
}

fn webhook_json(w: &WebhookRow) -> Value {
    json!({
        "id": w.id, "type": w.wtype, "url": w.url, "enabled": w.enabled.unwrap_or(1) != 0,
        "filterEvents": w.filter_events.clone().unwrap_or_else(|| "*".into()), "createdAt": w.created_at
    })
}

pub async fn list_webhooks(State(state): State<AppState>, _auth: DashboardAuth) -> Response {
    let rows: Vec<WebhookRow> = sqlx::query_as("SELECT id,type,url,enabled,filterEvents,createdAt FROM webhookTargets ORDER BY createdAt DESC")
        .fetch_all(&state.pool)
        .await
        .unwrap_or_default();
    Json(json!({"success": true, "webhooks": rows.iter().map(webhook_json).collect::<Vec<_>>()}))
        .into_response()
}

pub async fn create_webhook(
    State(state): State<AppState>,
    _auth: DashboardAuth,
    Json(body): Json<Value>,
) -> Response {
    let id = uuid::Uuid::new_v4().to_string();
    let url = body
        .get("url")
        .and_then(|v| v.as_str())
        .unwrap_or_default()
        .to_string();
    if url.is_empty() {
        return api_error(400, "url is required");
    }
    let r = sqlx::query("INSERT INTO webhookTargets(id,type,url,enabled,filterEvents,createdAt) VALUES(?,?,?,?,?,?)")
        .bind(&id)
        .bind(body.get("type").and_then(|v| v.as_str()).unwrap_or("generic"))
        .bind(&url)
        .bind(if body.get("enabled").and_then(|v| v.as_bool()).unwrap_or(true) { 1 } else { 0 })
        .bind(body.get("filterEvents").or_else(|| body.get("filter_events")).and_then(|v| v.as_str()).unwrap_or("*"))
        .bind(db::now_iso())
        .execute(&state.pool)
        .await;
    match r {
        Ok(_) => {
            let mut resp = Json(json!({"success": true, "id": id})).into_response();
            *resp.status_mut() = StatusCode::CREATED;
            resp
        }
        Err(e) => api_error(500, e.to_string()),
    }
}

pub async fn delete_webhook(
    State(state): State<AppState>,
    _auth: DashboardAuth,
    Path(id): Path<String>,
) -> Response {
    match sqlx::query("DELETE FROM webhookTargets WHERE id=?")
        .bind(&id)
        .execute(&state.pool)
        .await
    {
        Ok(r) if r.rows_affected() > 0 => api_ok(json!({})),
        Ok(_) => api_error(404, "webhook not found"),
        Err(e) => api_error(500, e.to_string()),
    }
}

// ---------- Teams ----------

#[derive(Debug, Clone, sqlx::FromRow)]
struct TeamRow {
    id: String,
    name: String,
    description: Option<String>,
    status: String,
    max_budget_usd: f64,
    budget_duration: Option<String>,
    budget_reset_at: Option<String>,
    archived_at: Option<String>,
    created_at: String,
    updated_at: String,
}

fn team_json(t: &TeamRow) -> Value {
    json!({
        "id": t.id, "name": t.name, "description": t.description.clone().unwrap_or_default(), "status": t.status,
        "maxBudgetUsd": t.max_budget_usd, "budgetDuration": t.budget_duration.clone().unwrap_or_default(),
        "budgetResetAt": t.budget_reset_at.clone().unwrap_or_default(), "archivedAt": t.archived_at.clone().unwrap_or_default(),
        "createdAt": t.created_at, "updatedAt": t.updated_at
    })
}

pub async fn list_teams(State(state): State<AppState>, _auth: DashboardAuth) -> Response {
    let rows: Vec<TeamRow> = sqlx::query_as("SELECT * FROM teams ORDER BY created_at DESC")
        .fetch_all(&state.pool)
        .await
        .unwrap_or_default();
    Json(json!({"success": true, "teams": rows.iter().map(team_json).collect::<Vec<_>>()}))
        .into_response()
}

pub async fn create_team(
    State(state): State<AppState>,
    _auth: DashboardAuth,
    Json(body): Json<Value>,
) -> Response {
    let id = uuid::Uuid::new_v4().to_string();
    let now = db::now_iso();
    let r = sqlx::query("INSERT INTO teams(id,name,description,status,max_budget_usd,budget_duration,created_at,updated_at) VALUES(?,?,?,?,?,?,?,?)")
        .bind(&id)
        .bind(body.get("name").and_then(|v| v.as_str()).unwrap_or("Team"))
        .bind(body.get("description").and_then(|v| v.as_str()).unwrap_or(""))
        .bind(body.get("status").and_then(|v| v.as_str()).unwrap_or("active"))
        .bind(body.get("maxBudgetUsd").and_then(|v| v.as_f64()).unwrap_or(0.0))
        .bind(body.get("budgetDuration").and_then(|v| v.as_str()).unwrap_or(""))
        .bind(&now)
        .bind(&now)
        .execute(&state.pool)
        .await;
    match r {
        Ok(_) => {
            let row: Option<TeamRow> = sqlx::query_as("SELECT * FROM teams WHERE id=?")
                .bind(&id)
                .fetch_optional(&state.pool)
                .await
                .unwrap_or(None);
            match row {
                Some(t) => {
                    let mut resp =
                        Json(json!({"success": true, "team": team_json(&t)})).into_response();
                    *resp.status_mut() = StatusCode::CREATED;
                    resp
                }
                None => api_error(500, "team not found after create"),
            }
        }
        Err(e) => api_error(500, e.to_string()),
    }
}

pub async fn delete_team(
    State(state): State<AppState>,
    _auth: DashboardAuth,
    Path(id): Path<String>,
) -> Response {
    match sqlx::query("DELETE FROM teams WHERE id=?")
        .bind(&id)
        .execute(&state.pool)
        .await
    {
        Ok(r) if r.rows_affected() > 0 => api_ok(json!({})),
        Ok(_) => api_error(404, "team not found"),
        Err(e) => api_error(500, e.to_string()),
    }
}

// ---------- Audit / security / guardrails (read model) ----------

pub async fn list_audit(
    State(state): State<AppState>,
    _auth: DashboardAuth,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    let (offset, limit) = pagination(&q);
    let rows = sqlx::query("SELECT * FROM auditLog ORDER BY id DESC LIMIT ? OFFSET ?")
        .bind(limit)
        .bind(offset)
        .fetch_all(&state.pool)
        .await
        .unwrap_or_default();
    use sqlx::Row;
    let data: Vec<Value> = rows
        .iter()
        .map(|r| {
            json!({
                "id": r.try_get::<i64, _>("id").unwrap_or(0),
                "timestamp": r.try_get::<String, _>("timestamp").unwrap_or_default(),
                "actor": r.try_get::<String, _>("actor").unwrap_or_default(),
                "action": r.try_get::<String, _>("action").unwrap_or_default(),
                "target": r.try_get::<String, _>("target").unwrap_or_default(),
                "ip": r.try_get::<String, _>("ip").unwrap_or_default(),
                "entryHash": r.try_get::<String, _>("entryHash").unwrap_or_default()
            })
        })
        .collect();
    Json(json!({"success": true, "auditLog": data, "data": data})).into_response()
}

pub async fn list_security(
    State(state): State<AppState>,
    _auth: DashboardAuth,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    let (offset, limit) = pagination(&q);
    let rows = sqlx::query("SELECT * FROM securityLog ORDER BY id DESC LIMIT ? OFFSET ?")
        .bind(limit)
        .bind(offset)
        .fetch_all(&state.pool)
        .await
        .unwrap_or_default();
    use sqlx::Row;
    let data: Vec<Value> = rows
        .iter()
        .map(|r| {
            json!({
                "id": r.try_get::<i64, _>("id").unwrap_or(0),
                "at": r.try_get::<String, _>("at").unwrap_or_default(),
                "type": r.try_get::<String, _>("type").unwrap_or_default(),
                "severity": r.try_get::<String, _>("severity").unwrap_or_default(),
                "ip": r.try_get::<String, _>("ip").unwrap_or_default(),
                "actor": r.try_get::<String, _>("actor").unwrap_or_default(),
                "method": r.try_get::<String, _>("method").unwrap_or_default(),
                "path": r.try_get::<String, _>("path").unwrap_or_default(),
                "status": r.try_get::<i64, _>("status").unwrap_or(0),
                "detail": r.try_get::<String, _>("detail").unwrap_or_default()
            })
        })
        .collect();
    Json(json!({"success": true, "securityLog": data, "data": data})).into_response()
}

/// GET /api/quota/free-tier — budget free-tier per provider.
pub async fn free_tier_list(State(state): State<AppState>, _auth: DashboardAuth) -> Response {
    let rows = sqlx::query("SELECT provider,monthlyQuota,resetDay,usedThisPeriod,lastUpdated FROM freeTierBudget ORDER BY provider")
        .fetch_all(&state.pool)
        .await
        .unwrap_or_default();
    use sqlx::Row;
    let data: Vec<Value> = rows
        .iter()
        .map(|r| {
            let quota = r.try_get::<i64, _>("monthlyQuota").unwrap_or(0);
            let used = r.try_get::<i64, _>("usedThisPeriod").unwrap_or(0);
            json!({
                "provider": r.try_get::<String, _>("provider").unwrap_or_default(),
                "monthlyQuota": quota,
                "resetDay": r.try_get::<i64, _>("resetDay").unwrap_or(1),
                "usedThisPeriod": used,
                "lastUpdated": r.try_get::<String, _>("lastUpdated").unwrap_or_default(),
                "remaining": if quota > 0 { (quota - used).max(0) } else { 0 },
                "exhausted": quota > 0 && used >= quota
            })
        })
        .collect();
    Json(json!({"success": true, "budgets": data, "data": data})).into_response()
}

/// GET /api/token-saver/stats — agregat RTK compressionAnalytics.
pub async fn token_saver_stats(State(state): State<AppState>, _auth: DashboardAuth) -> Response {
    let row: Option<(i64, i64, i64, f64)> = sqlx::query_as("SELECT COUNT(*), COALESCE(SUM(originalTokens),0), COALESCE(SUM(tokensSaved),0), COALESCE(AVG(durationMs),0) FROM compressionAnalytics")
        .fetch_optional(&state.pool)
        .await
        .unwrap_or(None);
    let (count, original, saved, avg_ms) = row.unwrap_or((0, 0, 0, 0.0));
    let by_mode = sqlx::query("SELECT mode, COUNT(*) AS n, COALESCE(SUM(tokensSaved),0) AS saved FROM compressionAnalytics GROUP BY mode")
        .fetch_all(&state.pool)
        .await
        .unwrap_or_default();
    use sqlx::Row;
    let modes: Vec<Value> = by_mode
        .iter()
        .map(|r| json!({"mode": r.try_get::<String, _>("mode").unwrap_or_default(), "requests": r.try_get::<i64, _>("n").unwrap_or(0), "tokensSaved": r.try_get::<i64, _>("saved").unwrap_or(0)}))
        .collect();
    Json(json!({
        "success": true,
        "stats": {"requests": count, "originalTokens": original, "tokensSaved": saved, "avgDurationMs": avg_ms, "byMode": modes}
    }))
    .into_response()
}

pub async fn list_guardrails(State(state): State<AppState>, _auth: DashboardAuth) -> Response {
    let policies = sqlx::query("SELECT * FROM guardrail_policies ORDER BY created_at DESC")
        .fetch_all(&state.pool)
        .await
        .unwrap_or_default();
    let logs = sqlx::query("SELECT * FROM guardrail_logs ORDER BY created_at DESC LIMIT 100")
        .fetch_all(&state.pool)
        .await
        .unwrap_or_default();
    use sqlx::Row;
    let policies_v: Vec<Value> = policies
        .iter()
        .map(|r| json!({
            "id": r.try_get::<String, _>("id").unwrap_or_default(),
            "tenantId": r.try_get::<String, _>("tenant_id").unwrap_or_default(),
            "scope": r.try_get::<String, _>("scope").unwrap_or_default(),
            "scopeId": r.try_get::<String, _>("scope_id").unwrap_or_default(),
            "name": r.try_get::<String, _>("name").unwrap_or_default(),
            "enabled": r.try_get::<i64, _>("enabled").unwrap_or(1) != 0,
            "config": serde_json::from_str::<Value>(&r.try_get::<String, _>("config").unwrap_or_default()).unwrap_or(json!({}))
        }))
        .collect();
    let logs_v: Vec<Value> = logs
        .iter()
        .map(|r| {
            json!({
                "id": r.try_get::<String, _>("id").unwrap_or_default(),
                "detector": r.try_get::<String, _>("detector").unwrap_or_default(),
                "action": r.try_get::<String, _>("action").unwrap_or_default(),
                "severity": r.try_get::<String, _>("severity").unwrap_or_default(),
                "createdAt": r.try_get::<String, _>("created_at").unwrap_or_default()
            })
        })
        .collect();
    Json(json!({"success": true, "policies": policies_v, "logs": logs_v})).into_response()
}
