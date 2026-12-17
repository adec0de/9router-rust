//! CLI tools: model per tool disimpan server-side (settings.cliToolModels / claudeModels),
//! endpoint GET berbentuk legacy (settings/config), POST menyimpan + menerapkan ke file lokal
//! bila request berasal dari loopback (dashboard lokal) — persis dua mode legacy (remote seats vs TUI lokal).

use crate::db;
use crate::state::AppState;
use crate::tool_config::{self, ToolCtx};
use crate::util::{api_error, api_ok, DashboardAuth};
use axum::extract::{ConnectInfo, State};
use axum::http::HeaderMap;
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::net::SocketAddr;

fn claude_tiers(
    settings: &nine_router_core::settings::Settings,
) -> BTreeMap<String, Option<String>> {
    let mut out: BTreeMap<String, Option<String>> = BTreeMap::new();
    let obj = settings
        .get("claudeModels")
        .and_then(|v| v.as_object().cloned());
    for tier in ["fable", "opus", "sonnet", "haiku"] {
        let val = obj
            .as_ref()
            .and_then(|m| m.get(tier))
            .and_then(|v| v.as_str())
            .map(|s| s.to_string());
        out.insert(tier.to_string(), val);
    }
    out
}

fn tool_model(settings: &nine_router_core::settings::Settings, tool: &str) -> Option<String> {
    if tool == "claude" {
        return claude_tiers(settings).values().find_map(|v| v.clone());
    }
    settings
        .get("cliToolModels")
        .and_then(|v| v.get(tool).and_then(|x| x.as_str()).map(|s| s.to_string()))
}

fn origin_from_headers(headers: &HeaderMap, _state: &AppState) -> String {
    let host = headers
        .get("host")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("localhost");
    format!("http://{host}")
}

fn tool_get_response(
    state: &AppState,
    tool: &str,
    settings: &nine_router_core::settings::Settings,
    headers: &HeaderMap,
) -> Response {
    Json(tool_get_value(state, tool, settings, headers)).into_response()
}

fn tool_get_value(
    state: &AppState,
    tool: &str,
    settings: &nine_router_core::settings::Settings,
    headers: &HeaderMap,
) -> Value {
    let origin = origin_from_headers(headers, state);
    let model = tool_model(settings, tool);
    let v1 = format!("{origin}/v1");
    let body: Value = match tool {
        "claude" => {
            let tiers = claude_tiers(settings);
            let mut env = json!({"ANTHROPIC_BASE_URL": v1, "ANTHROPIC_AUTH_TOKEN": ""});
            for (tier, key) in [
                ("fable", "ANTHROPIC_DEFAULT_FABLE_MODEL"),
                ("opus", "ANTHROPIC_DEFAULT_OPUS_MODEL"),
                ("sonnet", "ANTHROPIC_DEFAULT_SONNET_MODEL"),
                ("haiku", "ANTHROPIC_DEFAULT_HAIKU_MODEL"),
            ] {
                if let Some(Some(m)) = tiers.get(tier) {
                    env[key] = json!(m);
                }
            }
            json!({"success": true, "settings": {"hasCompletedOnboarding": true, "env": env}, "models": tiers})
        }
        "codex" => {
            let m = model.unwrap_or_default();
            let config = format!(
                "model = {m:?}\nmodel_provider = \"9router\"\n\n[model_providers.9router]\nname = \"9Router\"\nbase_url = {v1:?}\nwire_api = \"responses\"\n"
            );
            json!({"success": true, "config": config, "model": m})
        }
        "opencode" => {
            let m = model.clone().unwrap_or_default();
            json!({"success": true, "config": {
                "model": format!("9router/{m}"),
                "provider": {"9router": {"npm": "@ai-sdk/openai-compatible", "options": {"baseURL": v1, "apiKey": ""}, "models": {m.clone(): {"name": m}}}}
            }, "model": model})
        }
        "droid" => {
            let m = model.clone().unwrap_or_default();
            json!({"success": true, "settings": {"customModels": [{"model": m, "id": "custom:9Router-0", "baseUrl": v1, "apiKey": "", "displayName": m, "provider": "openai"}]}, "model": model})
        }
        "crush" => {
            let m = model.clone().unwrap_or_default();
            json!({"success": true, "config": {"providers": {"9router": {"type": "openai-compat", "base_url": v1, "api_key": "", "models": [{"id": m, "name": m}]}}}, "model": model})
        }
        "cline" => {
            let m = model.clone().unwrap_or_default();
            json!({"success": true, "settings": {"actModeApiProvider": "openai", "planModeApiProvider": "openai", "openAiBaseUrl": origin, "openAiModelId": m, "planModeOpenAiModelId": m}, "model": model})
        }
        "pi" => {
            let m = model.clone().unwrap_or_default();
            json!({"success": true, "config": {"providers": {"9router": {"baseUrl": v1, "apiKey": "", "api": "openai-completions", "models": [{"id": m, "name": m}]}}}, "model": model})
        }
        "kilo" => {
            json!({"success": true, "auth": {"openai-compatible": {"type": "api-key", "apiKey": "", "baseUrl": v1, "model": model.clone().unwrap_or_default()}}, "model": model})
        }
        "omp" => {
            json!({"success": true, "config": {"providers": {"9router": {"baseUrl": v1, "apiKey": "", "api": "openai-completions", "authHeader": true, "disableStrictTools": true, "discovery": {"type": "proxy"}}}}, "model": model})
        }
        _ => json!({"success": true, "model": model}),
    };
    body
}

async fn tool_settings_get(state: &AppState, tool: &'static str, headers: &HeaderMap) -> Response {
    let settings = state.settings.read().await.clone();
    tool_get_response(state, tool, &settings, headers)
}

async fn tool_settings_post(
    state: &AppState,
    tool: &'static str,
    headers: &HeaderMap,
    peer_loopback: bool,
    body: &Value,
) -> Response {
    let mut settings = state.settings.read().await.clone();
    // Update claude tiers bila diberikan.
    if tool == "claude" {
        let mut tiers = settings
            .get("claudeModels")
            .and_then(|v| v.as_object().cloned())
            .unwrap_or_default();
        let src = body
            .get("models")
            .or_else(|| body.get("claudeModels"))
            .or_else(|| body.get("tiers"));
        if let Some(obj) = src.and_then(|v| v.as_object()) {
            for (k, v) in obj {
                tiers.insert(k.clone(), v.clone());
            }
        }
        // Field datar --opus/--sonnet/... dari dashboard juga diterima.
        for tier in ["fable", "opus", "sonnet", "haiku"] {
            if let Some(v) = body.get(tier) {
                tiers.insert(tier.to_string(), v.clone());
            }
        }
        settings.set("claudeModels", Value::Object(tiers));
    }
    let new_model = body
        .get("model")
        .and_then(|v| v.as_str())
        .map(|s| s.to_string());
    if let Some(m) = &new_model {
        if tool != "claude" {
            let mut all = settings
                .get("cliToolModels")
                .and_then(|v| v.as_object().cloned())
                .unwrap_or_default();
            all.insert(tool.to_string(), json!(m));
            settings.set("cliToolModels", Value::Object(all));
        } else if let Some(main) = body.get("mainModel").and_then(|v| v.as_str()) {
            let _ = main;
        }
    }
    if let Err(e) = db::save_settings(&state.pool, &settings, "admin", "").await {
        return api_error(500, e.to_string());
    }
    *state.settings.write().await = settings.clone();

    let apply_local = body
        .get("applyLocal")
        .and_then(|v| v.as_bool())
        .unwrap_or(peer_loopback);
    let mut applied: Value = json!({"applied": false});
    if apply_local {
        // Resolve API key: dari body, apiKeyId, atau key aktif pertama (buat bila belum ada).
        let api_key: Option<String> = match body.get("apiKey").and_then(|v| v.as_str()) {
            Some(k) if !k.is_empty() => Some(k.to_string()),
            _ => {
                let row: Option<crate::db::ApiKeyRow> =
                    match body.get("apiKeyId").and_then(|v| v.as_str()) {
                        Some(id) => sqlx::query_as("SELECT * FROM apiKeys WHERE id=?")
                            .bind(id)
                            .fetch_optional(&state.pool)
                            .await
                            .unwrap_or(None),
                        None => sqlx::query_as(
                            "SELECT * FROM apiKeys WHERE isActive=1 ORDER BY createdAt ASC LIMIT 1",
                        )
                        .fetch_optional(&state.pool)
                        .await
                        .unwrap_or(None),
                    };
                match row {
                    Some(k) => Some(k.key),
                    None => {
                        // Buat key khusus CLI lokal agar quick setup tetap berfungsi tanpa key manual.
                        let machine_id = crate::util::machine_id(&state.cfg.data_dir);
                        let (key, _) =
                            nine_router_core::auth::generate_api_key_with_machine(&machine_id);
                        let id = uuid::Uuid::new_v4().to_string();
                        let _ = sqlx::query("INSERT INTO apiKeys(id,key,name,machineId,isActive,createdAt,lookupHash,keyHash,keyDisplay) VALUES(?,?,?,?,1,?,?,?,?)")
                            .bind(&id)
                            .bind(&key)
                            .bind(format!("cli-{}", hostname_short()))
                            .bind(&machine_id)
                            .bind(db::now_iso())
                            .bind(nine_router_core::auth::lookup_hash(&key))
                            .bind(nine_router_core::auth::lookup_hash(&key))
                            .bind(nine_router_core::auth::mask_key(&key))
                            .execute(&state.pool)
                            .await;
                        Some(key)
                    }
                }
            }
        };
        if let Some(key) = api_key {
            let ctx = ToolCtx {
                base_url: origin_from_headers(headers, state),
                api_key: key,
                model: new_model.clone().or_else(|| tool_model(&settings, tool)),
                claude_models: claude_tiers(&settings),
            };
            match tool_config::apply_tool(tool, &ctx) {
                Ok(status) => {
                    applied = json!({"applied": true, "status": serde_json::to_value(status).unwrap_or(json!({}))});
                }
                Err(e) => {
                    applied = json!({"applied": false, "error": e.to_string()});
                }
            }
        }
    }
    let mut final_body = tool_get_value(state, tool, &settings, headers);
    if let Value::Object(ref mut m) = final_body {
        m.insert("apply".into(), applied.clone());
        if let Some(err) = applied.get("error") {
            m.insert("applyError".into(), err.clone());
        }
    }
    Json(final_body).into_response()
}

fn hostname_short() -> String {
    std::env::var("HOSTNAME").unwrap_or_else(|_| "localhost".into())
}

// Handler eksplisit per tool (axum butuh fungsi terpisah; routing mendaftarkannya).
pub async fn claude_get(
    State(state): State<AppState>,
    _auth: DashboardAuth,
    headers: HeaderMap,
) -> Response {
    tool_settings_get(&state, "claude", &headers).await
}
pub async fn claude_post(
    State(state): State<AppState>,
    _auth: DashboardAuth,
    headers: HeaderMap,
    peer: ConnectInfo<SocketAddr>,
    Json(body): Json<Value>,
) -> Response {
    tool_settings_post(&state, "claude", &headers, peer.0.ip().is_loopback(), &body).await
}
pub async fn codex_get(
    State(state): State<AppState>,
    _auth: DashboardAuth,
    headers: HeaderMap,
) -> Response {
    tool_settings_get(&state, "codex", &headers).await
}
pub async fn codex_post(
    State(state): State<AppState>,
    _auth: DashboardAuth,
    headers: HeaderMap,
    peer: ConnectInfo<SocketAddr>,
    Json(body): Json<Value>,
) -> Response {
    tool_settings_post(&state, "codex", &headers, peer.0.ip().is_loopback(), &body).await
}
pub async fn opencode_get(
    State(state): State<AppState>,
    _auth: DashboardAuth,
    headers: HeaderMap,
) -> Response {
    tool_settings_get(&state, "opencode", &headers).await
}
pub async fn opencode_post(
    State(state): State<AppState>,
    _auth: DashboardAuth,
    headers: HeaderMap,
    peer: ConnectInfo<SocketAddr>,
    Json(body): Json<Value>,
) -> Response {
    tool_settings_post(
        &state,
        "opencode",
        &headers,
        peer.0.ip().is_loopback(),
        &body,
    )
    .await
}
pub async fn droid_get(
    State(state): State<AppState>,
    _auth: DashboardAuth,
    headers: HeaderMap,
) -> Response {
    tool_settings_get(&state, "droid", &headers).await
}
pub async fn droid_post(
    State(state): State<AppState>,
    _auth: DashboardAuth,
    headers: HeaderMap,
    peer: ConnectInfo<SocketAddr>,
    Json(body): Json<Value>,
) -> Response {
    tool_settings_post(&state, "droid", &headers, peer.0.ip().is_loopback(), &body).await
}
pub async fn crush_get(
    State(state): State<AppState>,
    _auth: DashboardAuth,
    headers: HeaderMap,
) -> Response {
    tool_settings_get(&state, "crush", &headers).await
}
pub async fn crush_post(
    State(state): State<AppState>,
    _auth: DashboardAuth,
    headers: HeaderMap,
    peer: ConnectInfo<SocketAddr>,
    Json(body): Json<Value>,
) -> Response {
    tool_settings_post(&state, "crush", &headers, peer.0.ip().is_loopback(), &body).await
}
pub async fn cline_get(
    State(state): State<AppState>,
    _auth: DashboardAuth,
    headers: HeaderMap,
) -> Response {
    tool_settings_get(&state, "cline", &headers).await
}
pub async fn cline_post(
    State(state): State<AppState>,
    _auth: DashboardAuth,
    headers: HeaderMap,
    peer: ConnectInfo<SocketAddr>,
    Json(body): Json<Value>,
) -> Response {
    tool_settings_post(&state, "cline", &headers, peer.0.ip().is_loopback(), &body).await
}
pub async fn pi_get(
    State(state): State<AppState>,
    _auth: DashboardAuth,
    headers: HeaderMap,
) -> Response {
    tool_settings_get(&state, "pi", &headers).await
}
pub async fn pi_post(
    State(state): State<AppState>,
    _auth: DashboardAuth,
    headers: HeaderMap,
    peer: ConnectInfo<SocketAddr>,
    Json(body): Json<Value>,
) -> Response {
    tool_settings_post(&state, "pi", &headers, peer.0.ip().is_loopback(), &body).await
}
pub async fn kilo_get(
    State(state): State<AppState>,
    _auth: DashboardAuth,
    headers: HeaderMap,
) -> Response {
    tool_settings_get(&state, "kilo", &headers).await
}
pub async fn kilo_post(
    State(state): State<AppState>,
    _auth: DashboardAuth,
    headers: HeaderMap,
    peer: ConnectInfo<SocketAddr>,
    Json(body): Json<Value>,
) -> Response {
    tool_settings_post(&state, "kilo", &headers, peer.0.ip().is_loopback(), &body).await
}
pub async fn omp_get(
    State(state): State<AppState>,
    _auth: DashboardAuth,
    headers: HeaderMap,
) -> Response {
    tool_settings_get(&state, "omp", &headers).await
}
pub async fn omp_post(
    State(state): State<AppState>,
    _auth: DashboardAuth,
    headers: HeaderMap,
    peer: ConnectInfo<SocketAddr>,
    Json(body): Json<Value>,
) -> Response {
    tool_settings_post(&state, "omp", &headers, peer.0.ip().is_loopback(), &body).await
}

/// GET /api/cli-tools/all-statuses
pub async fn all_statuses(State(state): State<AppState>, _auth: DashboardAuth) -> Response {
    let settings = state.settings.read().await.clone();
    let mut tools = serde_json::Map::new();
    for id in tool_config::TOOL_ORDER {
        let status = tool_config::inspect_tool(id);
        tools.insert(
            id.to_string(),
            json!({
                "serverModel": tool_model(&settings, id),
                "status": serde_json::to_value(&status).unwrap_or(json!({})),
                "configured": status.configured
            }),
        );
    }
    Json(json!({
        "success": true,
        "tools": tools,
        "shared": tool_model(&settings, "opencode"),
        "claudeModels": claude_tiers(&settings)
    }))
    .into_response()
}

/// GET|POST /api/cli-tools/antigravity-mitm (+ /alias subroute)
pub async fn antigravity_mitm_get(State(state): State<AppState>, _auth: DashboardAuth) -> Response {
    let aliases = db::kv_get(&state.pool, "mitmAlias", "antigravity")
        .await
        .ok()
        .flatten()
        .unwrap_or(json!({}));
    let settings = state.settings.read().await.clone();
    Json(json!({"success": true, "aliases": aliases, "mitmEnabled": settings.mitm_enabled}))
        .into_response()
}

pub async fn antigravity_mitm_post(
    State(state): State<AppState>,
    _auth: DashboardAuth,
    Json(body): Json<Value>,
) -> Response {
    let aliases = body.get("aliases").cloned().unwrap_or(json!({}));
    match db::kv_set(&state.pool, "mitmAlias", "antigravity", &aliases).await {
        Ok(()) => api_ok(json!({"aliases": aliases})),
        Err(e) => api_error(500, e.to_string()),
    }
}

pub async fn antigravity_mitm_alias(
    State(state): State<AppState>,
    _auth: DashboardAuth,
    Json(body): Json<Value>,
) -> Response {
    let from = body
        .get("from")
        .and_then(|v| v.as_str())
        .unwrap_or_default()
        .to_string();
    let to = body
        .get("to")
        .and_then(|v| v.as_str())
        .map(|s| s.to_string());
    if from.is_empty() {
        return api_error(400, "from is required");
    }
    let mut aliases = db::kv_get(&state.pool, "mitmAlias", "antigravity")
        .await
        .ok()
        .flatten()
        .unwrap_or(json!({}));
    if let Value::Object(ref mut m) = aliases {
        match to {
            Some(t) => {
                m.insert(from.clone(), json!(t));
            }
            None => {
                m.remove(&from);
            }
        }
    }
    match db::kv_set(&state.pool, "mitmAlias", "antigravity", &aliases).await {
        Ok(()) => api_ok(json!({"aliases": aliases})),
        Err(e) => api_error(500, e.to_string()),
    }
}

// ---------- Cowork & profiles (kv-backed, additive) ----------

pub async fn cowork_settings_get(State(state): State<AppState>, _auth: DashboardAuth) -> Response {
    let v = db::kv_get(&state.pool, "cowork", "settings")
        .await
        .ok()
        .flatten()
        .unwrap_or(json!({}));
    Json(json!({"success": true, "settings": v})).into_response()
}

pub async fn cowork_settings_post(
    State(state): State<AppState>,
    _auth: DashboardAuth,
    Json(body): Json<Value>,
) -> Response {
    let merged = body.get("settings").cloned().unwrap_or(body.clone());
    match db::kv_set(&state.pool, "cowork", "settings", &merged).await {
        Ok(()) => api_ok(json!({"settings": merged})),
        Err(e) => api_error(500, e.to_string()),
    }
}

pub async fn cowork_mcp_registry(State(state): State<AppState>, _auth: DashboardAuth) -> Response {
    let v = db::kv_get(&state.pool, "cowork", "mcpRegistry")
        .await
        .ok()
        .flatten()
        .unwrap_or(json!({"servers": []}));
    Json(json!({"success": true, "registry": v})).into_response()
}

pub async fn cowork_mcp_tools(State(state): State<AppState>, _auth: DashboardAuth) -> Response {
    let v = db::kv_get(&state.pool, "cowork", "mcpTools")
        .await
        .ok()
        .flatten()
        .unwrap_or(json!([]));
    Json(json!({"success": true, "tools": v})).into_response()
}

macro_rules! profiles_handlers {
    ($get_name:ident, $post_name:ident, $scope_key:literal) => {
        pub async fn $get_name(State(state): State<AppState>, _auth: DashboardAuth) -> Response {
            let v = db::kv_get(&state.pool, "profiles", $scope_key).await.ok().flatten().unwrap_or(json!([]));
            Json(json!({"success": true, "profiles": v})).into_response()
        }
        pub async fn $post_name(State(state): State<AppState>, _auth: DashboardAuth, Json(body): Json<Value>) -> Response {
            let mut list = db::kv_get(&state.pool, "profiles", $scope_key).await.ok().flatten().and_then(|v| v.as_array().cloned()).unwrap_or_default();
            let name = body.get("name").and_then(|v| v.as_str()).unwrap_or_default().to_string();
            if name.is_empty() {
                let _ = &mut list;
                return api_error(400, "name is required");
            }
            list.retain(|p| p.get("name").and_then(|v| v.as_str()) != Some(name.as_str()));
            list.push(body.clone());
            match db::kv_set(&state.pool, "profiles", $scope_key, &json!(list)).await {
                Ok(()) => api_ok(json!({"profiles": list})),
                Err(e) => api_error(500, e.to_string()),
            }
        }
    };
}

profiles_handlers!(codex_profiles_get, codex_profiles_post, "codex");
profiles_handlers!(hermes_profiles_get, hermes_profiles_post, "hermes");

/// Handler generik tool settings lain dari manifest legacy (devin, grok-build, forge, jcode, smelt,
/// deepseek-tui, copilot, openclaw): nama tool diturunkan dari segmen path terakhir.
pub async fn generic_tool_settings(
    State(state): State<AppState>,
    _auth: DashboardAuth,
    uri: axum::http::Uri,
) -> Response {
    let last = uri.path().rsplit('/').next().unwrap_or_default();
    let tool = last.strip_suffix("-settings").unwrap_or(last).to_string();
    let settings = state.settings.read().await.clone();
    let resolved = tool_config::resolve_tool_id(&tool)
        .unwrap_or("")
        .to_string();
    let configured = if resolved.is_empty() {
        false
    } else {
        tool_config::inspect_tool(&resolved).configured
    };
    Json(json!({"success": true, "tool": tool, "model": tool_model(&settings, &tool), "configured": configured})).into_response()
}
