//! Combos: rantai fallback model (subscription -> cheap -> free) ala legacy.

use crate::db::{self, ComboRow};
use crate::serializers::combo_json;
use crate::state::AppState;
use crate::util::{api_error, api_ok, DashboardAuth};
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde_json::{json, Value};

async fn find_combo(state: &AppState, id_or_name: &str) -> Option<ComboRow> {
    let by_id: Option<ComboRow> = sqlx::query_as("SELECT * FROM combos WHERE id=?")
        .bind(id_or_name)
        .fetch_optional(&state.pool)
        .await
        .unwrap_or(None);
    if by_id.is_some() {
        return by_id;
    }
    sqlx::query_as("SELECT * FROM combos WHERE name=?")
        .bind(id_or_name)
        .fetch_optional(&state.pool)
        .await
        .unwrap_or(None)
}

pub async fn list_combos(State(state): State<AppState>, _auth: DashboardAuth) -> Response {
    let rows: Vec<ComboRow> = sqlx::query_as("SELECT * FROM combos ORDER BY createdAt DESC")
        .fetch_all(&state.pool)
        .await
        .unwrap_or_default();
    Json(json!({"success": true, "combos": rows.iter().map(combo_json).collect::<Vec<_>>(), "data": rows.iter().map(combo_json).collect::<Vec<_>>()}))
        .into_response()
}

pub async fn get_combo(
    State(state): State<AppState>,
    _auth: DashboardAuth,
    Path(id): Path<String>,
) -> Response {
    match find_combo(&state, &id).await {
        Some(c) => Json(json!({"success": true, "combo": combo_json(&c)})).into_response(),
        None => api_error(404, "combo not found"),
    }
}

pub async fn create_combo(
    State(state): State<AppState>,
    _auth: DashboardAuth,
    Json(body): Json<Value>,
) -> Response {
    let name = body
        .get("name")
        .and_then(|v| v.as_str())
        .unwrap_or_default()
        .trim()
        .to_string();
    if name.is_empty() {
        return api_error(400, "name is required");
    }
    let models = body.get("models").cloned().unwrap_or(json!([]));
    let id = uuid::Uuid::new_v4().to_string();
    let now = db::now_iso();
    let r = sqlx::query("INSERT INTO combos(id,name,kind,models,createdAt,updatedAt,budgetLimitMicros,budgetPeriod,matchRules) VALUES(?,?,?,?,?,?,?,?,?)")
        .bind(&id)
        .bind(&name)
        .bind(body.get("kind").and_then(|v| v.as_str()))
        .bind(models.to_string())
        .bind(&now)
        .bind(&now)
        .bind(body.get("budgetLimitMicros").and_then(|v| v.as_i64()).unwrap_or(0))
        .bind(body.get("budgetPeriod").and_then(|v| v.as_str()).unwrap_or(""))
        .bind(body.get("matchRules").map(|v| v.to_string()).unwrap_or_else(|| "[]".into()))
        .execute(&state.pool)
        .await;
    match r {
        Ok(_) => match find_combo(&state, &id).await {
            Some(c) => {
                let mut resp =
                    Json(json!({"success": true, "combo": combo_json(&c)})).into_response();
                *resp.status_mut() = StatusCode::CREATED;
                resp
            }
            None => api_error(500, "combo not found after create"),
        },
        Err(e) => api_error(500, e.to_string()),
    }
}

pub async fn update_combo(
    State(state): State<AppState>,
    _auth: DashboardAuth,
    Path(id): Path<String>,
    Json(body): Json<Value>,
) -> Response {
    let Some(existing) = find_combo(&state, &id).await else {
        return api_error(404, "combo not found");
    };
    let models = body
        .get("models")
        .cloned()
        .unwrap_or_else(|| json!(existing.models_list()));
    let r = sqlx::query("UPDATE combos SET name=?,kind=?,models=?,updatedAt=?,budgetLimitMicros=?,budgetPeriod=?,matchRules=? WHERE id=?")
        .bind(body.get("name").and_then(|v| v.as_str()).unwrap_or(&existing.name))
        .bind(body.get("kind").and_then(|v| v.as_str()).or(existing.kind.as_deref()))
        .bind(models.to_string())
        .bind(db::now_iso())
        .bind(body.get("budgetLimitMicros").and_then(|v| v.as_i64()).unwrap_or(existing.budget_limit_micros.unwrap_or(0)))
        .bind(body.get("budgetPeriod").and_then(|v| v.as_str()).unwrap_or(existing.budget_period.as_deref().unwrap_or("")))
        .bind(body.get("matchRules").map(|v| v.to_string()).unwrap_or_else(|| existing.match_rules.clone().unwrap_or_else(|| "[]".into())))
        .bind(&existing.id)
        .execute(&state.pool)
        .await;
    match r {
        Ok(_) => match find_combo(&state, &existing.id).await {
            Some(c) => Json(json!({"success": true, "combo": combo_json(&c)})).into_response(),
            None => api_error(404, "combo not found"),
        },
        Err(e) => api_error(500, e.to_string()),
    }
}

pub async fn delete_combo(
    State(state): State<AppState>,
    _auth: DashboardAuth,
    Path(id): Path<String>,
) -> Response {
    let Some(existing) = find_combo(&state, &id).await else {
        return api_error(404, "combo not found");
    };
    match sqlx::query("DELETE FROM combos WHERE id=?")
        .bind(&existing.id)
        .execute(&state.pool)
        .await
    {
        Ok(_) => api_ok(json!({})),
        Err(e) => api_error(500, e.to_string()),
    }
}

/// Preset combo bawaan: template nyata berbasis katalog (model pertama tiap alias gratis yang terhubung katalog).
pub async fn combo_presets(State(state): State<AppState>, _auth: DashboardAuth) -> Response {
    let catalog = state.catalog.read().await.clone();
    let mut presets: Vec<Value> = Vec::new();
    for (label, aliases) in [
        ("Free Fallback", vec!["oc", "kr", "kgw", "af", "mmf"]),
        ("Smart Fallback", vec!["cc", "cx", "kr", "oc"]),
        ("Fast Fallback", vec!["groq", "cerebras", "deepseek", "ocg"]),
    ] {
        let mut models: Vec<String> = Vec::new();
        for alias in &aliases {
            if let Some(m) = catalog.models.iter().find(|m| {
                m.provider_alias.eq_ignore_ascii_case(alias)
                    || m.id.to_ascii_lowercase().starts_with(&format!("{alias}/"))
            }) {
                models.push(m.id.clone());
            }
        }
        presets.push(json!({
            "name": label,
            "description": format!("Fallback chain: {}", aliases.join(" → ")),
            "models": models,
            "ready": !models.is_empty()
        }));
    }
    Json(json!({"success": true, "presets": presets})).into_response()
}
