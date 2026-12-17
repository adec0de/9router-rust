//! CRUD API key gateway (/api/keys) + plans (/api/plans, format tabel legacy).

use crate::db::{self, ApiKeyRow};
use crate::serializers::api_key_json;
use crate::state::AppState;
use crate::util::{api_error, api_ok, DashboardAuth};
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;
use nine_router_core::auth;
use serde_json::{json, Value};

const KEY_COLUMNS: &str = "SELECT * FROM apiKeys";

pub async fn list_keys(State(state): State<AppState>, _auth: DashboardAuth) -> Response {
    let rows: Vec<ApiKeyRow> =
        match sqlx::query_as(&format!("{KEY_COLUMNS} ORDER BY createdAt DESC"))
            .fetch_all(&state.pool)
            .await
        {
            Ok(r) => r,
            Err(e) => return api_error(500, e.to_string()),
        };
    Json(json!({"success": true, "keys": rows.iter().map(api_key_json).collect::<Vec<_>>(), "data": rows.iter().map(api_key_json).collect::<Vec<_>>()}))
        .into_response()
}

async fn find_key(state: &AppState, id: &str) -> Option<ApiKeyRow> {
    sqlx::query_as("SELECT * FROM apiKeys WHERE id=?")
        .bind(id)
        .fetch_optional(&state.pool)
        .await
        .unwrap_or(None)
}

pub async fn get_key(
    State(state): State<AppState>,
    _auth: DashboardAuth,
    Path(id): Path<String>,
) -> Response {
    match find_key(&state, &id).await {
        Some(k) => Json(json!({"success": true, "key": api_key_json(&k)})).into_response(),
        None => api_error(404, "api key not found"),
    }
}

/// POST /api/keys {name?, machineId?, ...limits} — 201 dengan key plaintext (sekali tampil penuh untuk admin).
pub async fn create_key(
    State(state): State<AppState>,
    _auth: DashboardAuth,
    Json(body): Json<Value>,
) -> Response {
    let settings = state.settings.read().await.clone();
    let _ = settings;
    let machine_id = body
        .get("machineId")
        .and_then(|v| v.as_str())
        .map(|s| s.to_string())
        .unwrap_or_else(|| crate::util::machine_id(&state.cfg.data_dir));
    let (key, _key_id) = auth::generate_api_key_with_machine(&machine_id);
    let id = uuid::Uuid::new_v4().to_string();
    let now = db::now_iso();
    let name = body
        .get("name")
        .and_then(|v| v.as_str())
        .unwrap_or("Default Key");
    let lookup = auth::lookup_hash(&key);
    let result = sqlx::query(
        "INSERT INTO apiKeys(id,key,name,machineId,isActive,createdAt,rateLimitRPM,rateLimitTPM,rateLimitConcurrency,tokenQuota,queueTimeoutMs,keyHash,lookupHash,keyDisplay,expiresAt,hiddenModels,accessRestricted,accessAllow,ipWhitelist,permissions,systemPrompt,requestLimit,limitMicros,dailyCostLimit,planId,billingTeamId) VALUES(?,?,?,?,1,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?)",
    )
    .bind(&id)
    .bind(&key)
    .bind(name)
    .bind(&machine_id)
    .bind(now.clone())
    .bind(body.get("rateLimitRPM").and_then(|v| v.as_i64()).unwrap_or(0))
    .bind(body.get("rateLimitTPM").and_then(|v| v.as_i64()).unwrap_or(0))
    .bind(body.get("rateLimitConcurrency").and_then(|v| v.as_i64()).unwrap_or(0))
    .bind(body.get("tokenQuota").and_then(|v| v.as_i64()).unwrap_or(0))
    .bind(body.get("queueTimeoutMs").and_then(|v| v.as_i64()).unwrap_or(0))
    .bind(&lookup)
    .bind(&lookup)
    .bind(auth::mask_key(&key))
    .bind(body.get("expiresAt").and_then(|v| v.as_str()).unwrap_or(""))
    .bind(stringify_list(body.get("hiddenModels")))
    .bind(if body.get("accessRestricted").and_then(|v| v.as_bool()).unwrap_or(false) { 1 } else { 0 })
    .bind(body.get("accessAllow").map(|v| stringify_list(Some(v))).filter(|s| !s.is_empty()))
    .bind(body.get("ipWhitelist").map(|v| stringify_list(Some(v))).unwrap_or_default())
    .bind(body.get("permissions").map(|v| v.to_string()).unwrap_or_default())
    .bind(body.get("systemPrompt").and_then(|v| v.as_str()).unwrap_or(""))
    .bind(body.get("requestLimit").and_then(|v| v.as_i64()).unwrap_or(0))
    .bind(body.get("limitMicros").and_then(|v| v.as_i64()).unwrap_or(0))
    .bind(body.get("dailyCostLimit").and_then(|v| v.as_f64()).unwrap_or(0.0))
    .bind(body.get("planId").and_then(|v| v.as_str()).unwrap_or(""))
    .bind(body.get("billingTeamId").and_then(|v| v.as_str()).unwrap_or(""))
    .execute(&state.pool)
    .await;
    match result {
        Ok(_) => match find_key(&state, &id).await {
            Some(k) => {
                let mut resp =
                    Json(json!({"success": true, "key": k.key.clone(), "data": api_key_json(&k)}))
                        .into_response();
                *resp.status_mut() = StatusCode::CREATED;
                resp
            }
            None => api_error(500, "created key not found"),
        },
        Err(e) => api_error(500, e.to_string()),
    }
}

fn stringify_list(v: Option<&Value>) -> String {
    match v {
        Some(Value::Array(items)) => Value::Array(items.clone()).to_string(),
        Some(Value::String(s)) => s.clone(),
        Some(other) => other.to_string(),
        None => String::new(),
    }
}

/// PATCH /api/keys/{id} — update field yang diberikan.
pub async fn update_key(
    State(state): State<AppState>,
    _auth: DashboardAuth,
    Path(id): Path<String>,
    Json(body): Json<Value>,
) -> Response {
    let Some(existing) = find_key(&state, &id).await else {
        return api_error(404, "api key not found");
    };
    let mut sets: Vec<String> = Vec::new();
    let mut binds: Vec<Value> = Vec::new();
    let push = |sets: &mut Vec<String>, binds: &mut Vec<Value>, col: &str, val: Value| {
        sets.push(format!("{col}=?"));
        binds.push(val);
    };
    if let Some(v) = body.get("name").and_then(|x| x.as_str()) {
        push(&mut sets, &mut binds, "name", json!(v));
    }
    if let Some(v) = body.get("isActive").and_then(|x| x.as_bool()) {
        push(
            &mut sets,
            &mut binds,
            "isActive",
            json!(if v { 1 } else { 0 }),
        );
    }
    if let Some(v) = body.get("expiresAt").and_then(|x| x.as_str()) {
        push(&mut sets, &mut binds, "expiresAt", json!(v));
    }
    if let Some(v) = body.get("rateLimitRPM").and_then(|x| x.as_i64()) {
        push(&mut sets, &mut binds, "rateLimitRPM", json!(v));
    }
    if let Some(v) = body.get("rateLimitTPM").and_then(|x| x.as_i64()) {
        push(&mut sets, &mut binds, "rateLimitTPM", json!(v));
    }
    if let Some(v) = body.get("rateLimitConcurrency").and_then(|x| x.as_i64()) {
        push(&mut sets, &mut binds, "rateLimitConcurrency", json!(v));
    }
    if let Some(v) = body.get("tokenQuota").and_then(|x| x.as_i64()) {
        push(&mut sets, &mut binds, "tokenQuota", json!(v));
    }
    if let Some(v) = body.get("requestLimit").and_then(|x| x.as_i64()) {
        push(&mut sets, &mut binds, "requestLimit", json!(v));
    }
    if let Some(v) = body.get("limitMicros").and_then(|x| x.as_i64()) {
        push(&mut sets, &mut binds, "limitMicros", json!(v));
    }
    if let Some(v) = body.get("dailyCostLimit").and_then(|x| x.as_f64()) {
        push(&mut sets, &mut binds, "dailyCostLimit", json!(v));
    }
    if let Some(v) = body.get("planId").and_then(|x| x.as_str()) {
        push(&mut sets, &mut binds, "planId", json!(v));
    }
    if body.get("hiddenModels").is_some() {
        push(
            &mut sets,
            &mut binds,
            "hiddenModels",
            json!(stringify_list(body.get("hiddenModels"))),
        );
    }
    if body.get("accessAllow").is_some() {
        push(
            &mut sets,
            &mut binds,
            "accessAllow",
            json!(stringify_list(body.get("accessAllow"))),
        );
    }
    if body.get("accessRestricted").is_some() {
        let v = body
            .get("accessRestricted")
            .and_then(|x| x.as_bool())
            .unwrap_or(false);
        push(
            &mut sets,
            &mut binds,
            "accessRestricted",
            json!(if v { 1 } else { 0 }),
        );
    }
    if body.get("ipWhitelist").is_some() {
        push(
            &mut sets,
            &mut binds,
            "ipWhitelist",
            json!(stringify_list(body.get("ipWhitelist"))),
        );
    }
    if body.get("permissions").is_some() {
        push(
            &mut sets,
            &mut binds,
            "permissions",
            json!(body
                .get("permissions")
                .map(|v| v.to_string())
                .unwrap_or_default()),
        );
    }
    if let Some(v) = body.get("systemPrompt").and_then(|x| x.as_str()) {
        push(&mut sets, &mut binds, "systemPrompt", json!(v));
    }
    if sets.is_empty() {
        return Json(json!({"success": true, "key": api_key_json(&existing)})).into_response();
    }
    let sql = format!("UPDATE apiKeys SET {} WHERE id=?", sets.join(", "));
    let mut query = sqlx::query(&sql);
    for b in &binds {
        query = bind_value(query, b);
    }
    query = query.bind(&id);
    match query.execute(&state.pool).await {
        Ok(_) => match find_key(&state, &id).await {
            Some(k) => Json(json!({"success": true, "key": api_key_json(&k)})).into_response(),
            None => api_error(404, "api key not found"),
        },
        Err(e) => api_error(500, e.to_string()),
    }
}

fn bind_value<'a>(
    q: sqlx::query::Query<'a, sqlx::Sqlite, sqlx::sqlite::SqliteArguments<'a>>,
    v: &'a Value,
) -> sqlx::query::Query<'a, sqlx::Sqlite, sqlx::sqlite::SqliteArguments<'a>> {
    match v {
        Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                q.bind(i)
            } else if let Some(f) = n.as_f64() {
                q.bind(f)
            } else {
                q.bind(n.to_string())
            }
        }
        Value::Bool(b) => q.bind(if *b { 1i64 } else { 0i64 }),
        Value::String(s) => q.bind(s.clone()),
        Value::Null => q.bind(Option::<String>::None),
        other => q.bind(other.to_string()),
    }
}

pub async fn delete_key(
    State(state): State<AppState>,
    _auth: DashboardAuth,
    Path(id): Path<String>,
) -> Response {
    match sqlx::query("DELETE FROM apiKeys WHERE id=?")
        .bind(&id)
        .execute(&state.pool)
        .await
    {
        Ok(r) => {
            if r.rows_affected() == 0 {
                api_error(404, "api key not found")
            } else {
                api_ok(json!({}))
            }
        }
        Err(e) => api_error(500, e.to_string()),
    }
}

// ---------- Plans (tabel legacy; endpoint additive untuk dashboard) ----------

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct PlanRow {
    pub id: String,
    pub tenant_id: String,
    pub name: String,
    pub description: Option<String>,
    pub limit_micros: i64,
    pub limit_tokens: i64,
    pub rpm_limit: i64,
    pub tpm_limit: i64,
    pub concurrency_limit: i64,
    pub period: String,
    pub alert_pct: i64,
    pub hard_cutoff: i64,
    pub allowed_models: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}

pub fn plan_json(p: &PlanRow) -> Value {
    json!({
        "id": p.id, "tenantId": p.tenant_id, "name": p.name, "description": p.description.clone().unwrap_or_default(),
        "limitMicros": p.limit_micros, "limitTokens": p.limit_tokens, "rpmLimit": p.rpm_limit, "tpmLimit": p.tpm_limit,
        "concurrencyLimit": p.concurrency_limit, "period": p.period, "alertPct": p.alert_pct, "hardCutoff": p.hard_cutoff != 0,
        "allowedModels": db::parse_string_list(p.allowed_models.as_deref()),
        "createdAt": p.created_at, "updatedAt": p.updated_at
    })
}

pub async fn list_plans(State(state): State<AppState>, _auth: DashboardAuth) -> Response {
    let rows: Vec<PlanRow> = sqlx::query_as("SELECT * FROM plans ORDER BY created_at")
        .fetch_all(&state.pool)
        .await
        .unwrap_or_default();
    Json(json!({"success": true, "plans": rows.iter().map(plan_json).collect::<Vec<_>>()}))
        .into_response()
}

pub async fn create_plan(
    State(state): State<AppState>,
    _auth: DashboardAuth,
    Json(body): Json<Value>,
) -> Response {
    let id = body
        .get("id")
        .and_then(|v| v.as_str())
        .map(|s| s.to_string())
        .unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
    let now = db::now_iso();
    let r = sqlx::query("INSERT INTO plans(id,tenant_id,name,description,limit_micros,limit_tokens,rpm_limit,tpm_limit,concurrency_limit,period,alert_pct,hard_cutoff,allowed_models,created_at,updated_at) VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?,?,?)")
        .bind(&id)
        .bind(body.get("tenantId").and_then(|v| v.as_str()).unwrap_or("default"))
        .bind(body.get("name").and_then(|v| v.as_str()).unwrap_or("Plan"))
        .bind(body.get("description").and_then(|v| v.as_str()).unwrap_or(""))
        .bind(body.get("limitMicros").and_then(|v| v.as_i64()).unwrap_or(0))
        .bind(body.get("limitTokens").and_then(|v| v.as_i64()).unwrap_or(0))
        .bind(body.get("rpmLimit").and_then(|v| v.as_i64()).unwrap_or(0))
        .bind(body.get("tpmLimit").and_then(|v| v.as_i64()).unwrap_or(0))
        .bind(body.get("concurrencyLimit").and_then(|v| v.as_i64()).unwrap_or(0))
        .bind(body.get("period").and_then(|v| v.as_str()).unwrap_or("monthly"))
        .bind(body.get("alertPct").and_then(|v| v.as_i64()).unwrap_or(80))
        .bind(if body.get("hardCutoff").and_then(|v| v.as_bool()).unwrap_or(true) { 1 } else { 0 })
        .bind(stringify_list(body.get("allowedModels")))
        .bind(&now)
        .bind(&now)
        .execute(&state.pool)
        .await;
    match r {
        Ok(_) => {
            let row: Option<PlanRow> = sqlx::query_as("SELECT * FROM plans WHERE id=?")
                .bind(&id)
                .fetch_optional(&state.pool)
                .await
                .unwrap_or(None);
            match row {
                Some(p) => {
                    let mut resp =
                        Json(json!({"success": true, "plan": plan_json(&p)})).into_response();
                    *resp.status_mut() = StatusCode::CREATED;
                    resp
                }
                None => api_error(500, "plan not found after create"),
            }
        }
        Err(e) => api_error(500, e.to_string()),
    }
}

pub async fn delete_plan(
    State(state): State<AppState>,
    _auth: DashboardAuth,
    Path(id): Path<String>,
) -> Response {
    match sqlx::query("DELETE FROM plans WHERE id=?")
        .bind(&id)
        .execute(&state.pool)
        .await
    {
        Ok(r) if r.rows_affected() > 0 => api_ok(json!({})),
        Ok(_) => api_error(404, "plan not found"),
        Err(e) => api_error(500, e.to_string()),
    }
}
