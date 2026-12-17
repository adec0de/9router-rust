//! Models: daftar model (catalog + custom + combos), catalog-sync dari models.dev,
//! alias, disabled, availability, test satu model, pricing, tags.

use crate::state::AppState;
use crate::util::{api_error, api_ok, DashboardAuth};
use axum::extract::{Query, State};
use axum::response::{IntoResponse, Response};
use axum::Json;
use nine_router_core::catalog::ModelCatalog;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::time::{Duration, Instant};

/// GET /api/models?provider=&search=
pub async fn list_models(
    State(state): State<AppState>,
    _auth: DashboardAuth,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    let provider_filter = q.get("provider").cloned().unwrap_or_default();
    let search = q
        .get("search")
        .cloned()
        .unwrap_or_default()
        .to_ascii_lowercase();
    let include_disabled = q
        .get("includeDisabled")
        .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
        .unwrap_or(false);
    let catalog = state.catalog.read().await.clone();

    let disabled_map = db_disabled_map(&state).await;
    let mut models: Vec<Value> = Vec::new();
    for m in &catalog.models {
        if !provider_filter.is_empty() && !m.provider_alias.eq_ignore_ascii_case(&provider_filter) {
            continue;
        }
        if !search.is_empty() && !m.id.to_ascii_lowercase().contains(&search) {
            continue;
        }
        let disabled = disabled_map
            .get(&m.provider_alias)
            .map(|list| list.iter().any(|x| x == &m.model_id))
            .unwrap_or(false);
        if disabled && !include_disabled {
            continue;
        }
        models.push(json!({
            "id": m.model_id,
            "fullId": m.id,
            "provider": m.provider_alias,
            "providerAlias": m.provider_alias,
            "vision": m.vision,
            "pdf": m.pdf,
            "audioInput": m.audio_input,
            "videoInput": m.video_input,
            "price": m.price,
            "disabled": disabled
        }));
    }
    // Custom models (kv)
    if let Ok(customs) = crate::db::kv_list_scope(&state.pool, "customModels").await {
        for (_, v) in customs {
            let alias = v
                .get("providerAlias")
                .and_then(|x| x.as_str())
                .unwrap_or_default()
                .to_string();
            let mid = v
                .get("id")
                .and_then(|x| x.as_str())
                .unwrap_or_default()
                .to_string();
            if !provider_filter.is_empty() && !alias.eq_ignore_ascii_case(&provider_filter) {
                continue;
            }
            models.push(json!({
                "id": mid, "fullId": format!("{alias}/{mid}"), "provider": alias, "providerAlias": alias,
                "vision": v.get("vision").and_then(|x| x.as_bool()).unwrap_or(false),
                "custom": true, "type": v.get("type").cloned().unwrap_or(json!("llm"))
            }));
        }
    }
    // Combos sebagai model virtual.
    let combos: Vec<crate::db::ComboRow> = sqlx::query_as("SELECT * FROM combos")
        .fetch_all(&state.pool)
        .await
        .unwrap_or_default();
    for c in &combos {
        models.push(json!({
            "id": c.name, "fullId": c.name, "provider": "combo", "providerAlias": "combo",
            "combo": true, "models": c.models_list(), "kind": c.kind
        }));
    }
    Json(json!({"success": true, "models": models, "total": models.len()})).into_response()
}

async fn db_disabled_map(state: &AppState) -> HashMap<String, Vec<String>> {
    let mut map = HashMap::new();
    if let Ok(all) = crate::db::kv_list_scope(&state.pool, "disabledModels").await {
        for (provider, v) in all {
            let list = v
                .as_array()
                .map(|a| {
                    a.iter()
                        .filter_map(|x| x.as_str().map(|s| s.to_string()))
                        .collect()
                })
                .unwrap_or_default();
            map.insert(provider, list);
        }
    }
    map
}

/// GET /api/models/availability
pub async fn models_availability(State(state): State<AppState>, _auth: DashboardAuth) -> Response {
    let catalog = state.catalog.read().await.clone();
    let conns: Vec<crate::db::ConnectionRow> =
        sqlx::query_as("SELECT provider FROM providerConnections WHERE isActive=1")
            .fetch_all(&state.pool)
            .await
            .unwrap_or_default();
    let connected: Vec<String> = conns.iter().map(|c| c.provider.clone()).collect();
    let mut per_provider: HashMap<String, usize> = HashMap::new();
    for m in &catalog.models {
        *per_provider.entry(m.provider_alias.clone()).or_insert(0) += 1;
    }
    let availability: Vec<Value> = per_provider
        .iter()
        .map(|(alias, count)| {
            let is_connected = connected.iter().any(|c| {
                c.eq_ignore_ascii_case(alias)
                    || nine_router_core::providers::PROVIDER_ALIASES
                        .iter()
                        .any(|(a, pid, _)| {
                            (a.eq_ignore_ascii_case(c) && pid.eq_ignore_ascii_case(alias))
                                || (a.eq_ignore_ascii_case(alias) && pid.eq_ignore_ascii_case(c))
                        })
            });
            json!({"provider": alias, "models": count, "connected": is_connected})
        })
        .collect();
    Json(json!({
        "success": true,
        "totalModels": catalog.models.len(),
        "connectedProviders": connected,
        "availability": availability
    }))
    .into_response()
}

/// POST /api/models/test {model, prompt?} — ping satu model lewat gateway internal.
pub async fn test_model(
    State(state): State<AppState>,
    _auth: DashboardAuth,
    Json(body): Json<Value>,
) -> Response {
    let model = body
        .get("model")
        .and_then(|v| v.as_str())
        .unwrap_or_default()
        .to_string();
    if model.is_empty() {
        return api_error(400, "model is required");
    }
    let prompt = body
        .get("prompt")
        .and_then(|v| v.as_str())
        .unwrap_or("Say OK");
    let payload = json!({
        "model": model,
        "messages": [{"role":"user","content": prompt}],
        "max_tokens": 16,
        "stream": false
    });
    let started = Instant::now();
    match crate::gateway::handle_chat_canonical(
        &state,
        None,
        &payload,
        "/api/models/test",
        "127.0.0.1",
    )
    .await
    {
        Ok(crate::gateway::ChatOutcome::Json {
            canonical,
            usage,
            provider,
            ..
        }) => {
            let text = canonical
                .pointer("/choices/0/message/content")
                .and_then(|v| v.as_str())
                .unwrap_or_default();
            api_ok(json!({
                "ok": true,
                "model": model,
                "provider": provider,
                "latencyMs": started.elapsed().as_millis() as u64,
                "promptTokens": usage.prompt_tokens,
                "completionTokens": usage.completion_tokens,
                "preview": truncate(text, 300)
            }))
        }
        Ok(_) => api_error(502, "unexpected stream outcome for test"),
        Err(e) => api_ok(
            json!({"ok": false, "model": model, "status": e.status, "error": e.body.get("error").and_then(|x| x.get("message")).cloned().unwrap_or(json!(null)), "latencyMs": started.elapsed().as_millis() as u64}),
        ),
    }
}

fn truncate(s: &str, n: usize) -> String {
    s.chars().take(n).collect()
}

/// POST /api/models/custom {providerAlias,id,type?} · DELETE body sama.
pub async fn upsert_custom_model(
    State(state): State<AppState>,
    _auth: DashboardAuth,
    Json(body): Json<Value>,
) -> Response {
    let alias = body
        .get("providerAlias")
        .or_else(|| body.get("provider"))
        .and_then(|v| v.as_str())
        .unwrap_or_default()
        .to_string();
    let mid = body
        .get("id")
        .and_then(|v| v.as_str())
        .unwrap_or_default()
        .to_string();
    if alias.is_empty() || mid.is_empty() {
        return api_error(400, "providerAlias and id are required");
    }
    let mtype = body
        .get("type")
        .and_then(|v| v.as_str())
        .unwrap_or("llm")
        .to_string();
    let key = format!("{alias}|{mid}|{mtype}");
    let mut entry = body.clone();
    if let Value::Object(ref mut m) = entry {
        m.insert("providerAlias".into(), json!(alias));
        m.insert("id".into(), json!(mid));
        m.insert("type".into(), json!(mtype));
    }
    match crate::db::kv_set(&state.pool, "customModels", &key, &entry).await {
        Ok(()) => api_ok(json!({"custom": entry})),
        Err(e) => api_error(500, e.to_string()),
    }
}

pub async fn delete_custom_model(
    State(state): State<AppState>,
    _auth: DashboardAuth,
    Json(body): Json<Value>,
) -> Response {
    let alias = body
        .get("providerAlias")
        .or_else(|| body.get("provider"))
        .and_then(|v| v.as_str())
        .unwrap_or_default()
        .to_string();
    let mid = body
        .get("id")
        .and_then(|v| v.as_str())
        .unwrap_or_default()
        .to_string();
    let mtype = body
        .get("type")
        .and_then(|v| v.as_str())
        .unwrap_or("llm")
        .to_string();
    let key = format!("{alias}|{mid}|{mtype}");
    match crate::db::kv_delete(&state.pool, "customModels", &key).await {
        Ok(()) => api_ok(json!({})),
        Err(e) => api_error(500, e.to_string()),
    }
}

/// POST /api/models/alias {alias, model} · DELETE {alias}
pub async fn upsert_model_alias(
    State(state): State<AppState>,
    _auth: DashboardAuth,
    Json(body): Json<Value>,
) -> Response {
    let alias = body
        .get("alias")
        .and_then(|v| v.as_str())
        .unwrap_or_default()
        .to_string();
    let model = body
        .get("model")
        .or_else(|| body.get("target"))
        .and_then(|v| v.as_str())
        .unwrap_or_default()
        .to_string();
    if alias.is_empty() || model.is_empty() {
        return api_error(400, "alias and model are required");
    }
    match crate::db::kv_set(&state.pool, "modelAliases", &alias, &json!(model)).await {
        Ok(()) => api_ok(json!({"alias": alias, "model": model})),
        Err(e) => api_error(500, e.to_string()),
    }
}

pub async fn delete_model_alias(
    State(state): State<AppState>,
    _auth: DashboardAuth,
    Json(body): Json<Value>,
) -> Response {
    let alias = body
        .get("alias")
        .and_then(|v| v.as_str())
        .unwrap_or_default()
        .to_string();
    match crate::db::kv_delete(&state.pool, "modelAliases", &alias).await {
        Ok(()) => api_ok(json!({})),
        Err(e) => api_error(500, e.to_string()),
    }
}

/// GET|POST /api/models/disabled
pub async fn get_disabled(State(state): State<AppState>, _auth: DashboardAuth) -> Response {
    let map = db_disabled_map(&state).await;
    Json(json!({"success": true, "disabled": map})).into_response()
}

pub async fn set_disabled(
    State(state): State<AppState>,
    _auth: DashboardAuth,
    Json(body): Json<Value>,
) -> Response {
    let provider = body
        .get("provider")
        .or_else(|| body.get("providerAlias"))
        .and_then(|v| v.as_str())
        .unwrap_or_default()
        .to_string();
    let model_id = body
        .get("modelId")
        .or_else(|| body.get("model"))
        .and_then(|v| v.as_str())
        .unwrap_or_default()
        .to_string();
    let disabled = body
        .get("disabled")
        .and_then(|v| v.as_bool())
        .unwrap_or(true);
    if provider.is_empty() || model_id.is_empty() {
        return api_error(400, "provider and modelId are required");
    }
    let current = crate::db::kv_get(&state.pool, "disabledModels", &provider)
        .await
        .ok()
        .flatten()
        .and_then(|v| v.as_array().cloned())
        .unwrap_or_default();
    let mut list: Vec<String> = current
        .iter()
        .filter_map(|x| x.as_str().map(|s| s.to_string()))
        .collect();
    if disabled && !list.iter().any(|x| x == &model_id) {
        list.push(model_id.clone());
    } else if !disabled {
        list.retain(|x| x != &model_id);
    }
    match crate::db::kv_set(&state.pool, "disabledModels", &provider, &json!(list)).await {
        Ok(()) => api_ok(json!({"provider": provider, "disabled": list})),
        Err(e) => api_error(500, e.to_string()),
    }
}

/// GET /api/pricing · POST {provider,model,input,output} override harga lokal.
pub async fn get_pricing(State(state): State<AppState>, _auth: DashboardAuth) -> Response {
    let catalog = state.catalog.read().await.clone();
    let mut pricing: HashMap<String, Value> = catalog.prices.clone();
    if let Ok(overrides) = crate::db::kv_list_scope(&state.pool, "pricing").await {
        for (k, v) in overrides {
            pricing.insert(k, v);
        }
    }
    Json(json!({"success": true, "pricing": pricing})).into_response()
}

pub async fn set_pricing(
    State(state): State<AppState>,
    _auth: DashboardAuth,
    Json(body): Json<Value>,
) -> Response {
    let provider = body
        .get("provider")
        .and_then(|v| v.as_str())
        .unwrap_or_default()
        .to_string();
    let model = body
        .get("model")
        .and_then(|v| v.as_str())
        .unwrap_or_default()
        .to_string();
    if provider.is_empty() || model.is_empty() {
        return api_error(400, "provider and model are required");
    }
    let key = format!("{provider}:{model}");
    let value = json!({
        "input": body.get("input").and_then(|v| v.as_f64()).unwrap_or(0.0),
        "output": body.get("output").and_then(|v| v.as_f64()).unwrap_or(0.0)
    });
    match crate::db::kv_set(&state.pool, "pricing", &key, &value).await {
        Ok(()) => api_ok(json!({"provider": provider, "model": model, "price": value})),
        Err(e) => api_error(500, e.to_string()),
    }
}

/// GET /api/tags — gaya Ollama untuk kompatibilitas tool lokal.
pub async fn tags(State(state): State<AppState>, _auth: DashboardAuth) -> Response {
    let models = crate::gateway::list_gateway_models(&state, None).await;
    let tags: Vec<Value> = models
        .iter()
        .map(|m| {
            let id = m.get("id").and_then(|v| v.as_str()).unwrap_or_default();
            json!({
                "name": id, "model": id, "modified_at": "", "size": 0, "digest": "",
                "details": {"format": "unknown", "family": m.get("owned_by").and_then(|v| v.as_str()).unwrap_or(""), "parameter_size": "?"}
            })
        })
        .collect();
    Json(json!({"models": tags})).into_response()
}

// ---------- Catalog sync (models.dev) ----------

const MODELS_DEV_URL: &str = "https://models.dev/api.json";
const CATALOG_SYNC_INTERVAL_MS: i64 = 86_400_000;

/// Transformasi dokumen models.dev -> format katalog v3 legacy.
pub fn transform_models_dev(raw: &Value) -> Value {
    // Bentuk condensed mentah (raw) juga disimpan legacy: {provider:{model:{i:[...],c,o,r}}}
    let mut models = serde_json::Map::new();
    let mut providers = serde_json::Map::new();
    let mut prices = serde_json::Map::new();
    let mut condensed = serde_json::Map::new();
    let Some(root) = raw.as_object() else {
        return json!({"v": 3, "models": {}, "providers": {}, "prices": {}});
    };
    for (provider_id, pdata) in root {
        let Some(pmodels) = pdata.get("models").and_then(|v| v.as_object()) else {
            continue;
        };
        let mut pmeta = serde_json::Map::new();
        let mut craw = serde_json::Map::new();
        for (model_id, m) in pmodels {
            let modalities = m
                .pointer("/modalities/input")
                .and_then(|v| v.as_array())
                .map(|a| {
                    a.iter()
                        .filter_map(|x| x.as_str().map(|s| s.to_string()))
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default();
            let mut caps = serde_json::Map::new();
            if modalities.iter().any(|x| x == "image") {
                caps.insert("vision".into(), json!(true));
            }
            if modalities.iter().any(|x| x == "pdf") {
                caps.insert("pdf".into(), json!(true));
            }
            if modalities.iter().any(|x| x == "audio") {
                caps.insert("audioInput".into(), json!(true));
            }
            if modalities.iter().any(|x| x == "video") {
                caps.insert("videoInput".into(), json!(true));
            }
            let key = format!("{provider_id}:{model_id}");
            models.insert(key.clone(), Value::Object(caps));
            let ctx = m.pointer("/limit/context").and_then(|v| v.as_i64());
            let out_lim = m.pointer("/limit/output").and_then(|v| v.as_i64());
            let mut meta = serde_json::Map::new();
            if let Some(c) = ctx {
                meta.insert("contextWindow".into(), json!(c));
            }
            if let Some(o) = out_lim {
                meta.insert("maxOutput".into(), json!(o));
            }
            pmeta.insert(model_id.clone(), Value::Object(meta));
            if let Some(cost) = m.get("cost") {
                let mut price = serde_json::Map::new();
                let put = |price: &mut serde_json::Map<String, Value>,
                           to: &str,
                           from: &str,
                           cost: &Value| {
                    if let Some(v) = cost.get(from).and_then(|x| x.as_f64()) {
                        price.insert(to.into(), json!(v));
                    }
                };
                put(&mut price, "input", "input", cost);
                put(&mut price, "output", "output", cost);
                put(&mut price, "reasoning", "reasoning", cost);
                put(&mut price, "cached", "cache_read", cost);
                put(&mut price, "cache_creation", "cache_write", cost);
                prices.insert(key.clone(), Value::Object(price));
            }
            craw.insert(
                model_id.clone(),
                json!({"i": modalities, "c": ctx, "o": out_lim, "r": m.pointer("/reasoning").and_then(|v| v.as_bool()).unwrap_or(false)}),
            );
        }
        providers.insert(provider_id.clone(), Value::Object(pmeta));
        condensed.insert(provider_id.clone(), Value::Object(craw));
    }
    json!({
        "v": 3,
        "syncedAt": chrono::Utc::now().timestamp_millis(),
        "models": models,
        "providers": providers,
        "prices": prices,
        "_condensed": condensed
    })
}

/// GET /api/models/catalog-sync — status sinkronisasi.
pub async fn catalog_sync_get(State(state): State<AppState>, _auth: DashboardAuth) -> Response {
    let catalog = state.catalog.read().await.clone();
    let file = state
        .cfg
        .catalog_candidates()
        .into_iter()
        .find(|p| p.exists());
    let bytes = file
        .as_ref()
        .and_then(|p| std::fs::metadata(p).ok())
        .map(|m| m.len())
        .unwrap_or(0);
    api_ok(json!({
        "file": file.map(|p| p.display().to_string()).unwrap_or_default(),
        "url": MODELS_DEV_URL,
        "intervalMs": CATALOG_SYNC_INTERVAL_MS,
        "catalog": {"syncedAt": catalog.synced_at_ms, "models": catalog.models.len(), "providers": catalog.providers.len(), "bytes": bytes}
    }))
}

/// POST /api/models/catalog-sync — fetch models.dev dengan ETag, tulis katalog v3 + raw.
pub async fn catalog_sync_post(State(state): State<AppState>, _auth: DashboardAuth) -> Response {
    match sync_catalog(&state).await {
        Ok(msg) => api_ok(json!({"synced": true, "message": msg})),
        Err(e) => api_error(502, e),
    }
}

pub async fn sync_catalog(state: &AppState) -> Result<String, String> {
    let mut req = state
        .http
        .get(MODELS_DEV_URL)
        .timeout(Duration::from_secs(60));
    if let Some(path) = state
        .cfg
        .catalog_candidates()
        .into_iter()
        .find(|p| p.exists())
    {
        if let Ok(text) = std::fs::read_to_string(&path) {
            if let Ok(v) = serde_json::from_str::<Value>(&text) {
                if let Some(etag) = v.get("etag").and_then(|x| x.as_str()) {
                    if !etag.is_empty() {
                        req = req.header("If-None-Match", etag);
                    }
                }
            }
        }
    }
    let resp = req
        .send()
        .await
        .map_err(|e| format!("models.dev fetch failed: {e}"))?;
    if resp.status().as_u16() == 304 {
        return Ok("catalog unchanged (304)".into());
    }
    if !resp.status().is_success() {
        return Err(format!("models.dev HTTP {}", resp.status().as_u16()));
    }
    let etag = resp
        .headers()
        .get("etag")
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default()
        .to_string();
    let raw: Value = resp
        .json()
        .await
        .map_err(|e| format!("invalid models.dev JSON: {e}"))?;
    let mut transformed = transform_models_dev(&raw);
    let condensed = transformed
        .as_object_mut()
        .and_then(|m| m.remove("_condensed"))
        .unwrap_or(json!({}));
    if let Value::Object(ref mut m) = transformed {
        m.insert("etag".into(), json!(etag));
    }
    let catalog_path = state.cfg.data_dir.join("model-catalog.json");
    let raw_path = state.cfg.data_dir.join("model-catalog-raw.json");
    if let Some(parent) = catalog_path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    std::fs::write(
        &catalog_path,
        serde_json::to_string(&transformed).map_err(|e| e.to_string())?,
    )
    .map_err(|e| format!("write catalog: {e}"))?;
    let _ = std::fs::write(
        &raw_path,
        serde_json::to_string(&condensed).unwrap_or_default(),
    );
    let parsed = ModelCatalog::parse(&transformed);
    let count = parsed.models.len();
    *state.catalog.write().await = parsed;
    Ok(format!("catalog synchronized: {count} models"))
}
