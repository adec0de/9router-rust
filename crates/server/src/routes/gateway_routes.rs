//! Handler gateway /v1 (dan alias /api/v1, /codex, /responses, /v1beta, /v1/v1):
//! chat completions, Anthropic messages, Responses, Gemini native, embeddings, images,
//! audio, videos, search, web/fetch, systemone. Streaming dikonversi antar format secara inkremental.

use crate::gateway::{self, ChatOutcome, ClientFormat, GwError, PassthroughOk};
use crate::state::AppState;
use crate::util::{gw_error, real_ip, GatewayAuth};
use axum::body::Bytes;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use futures_util::{Stream, StreamExt};
use nine_router_core::translate;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::pin::Pin;

fn client_ip(headers: &HeaderMap, parts_peer: Option<std::net::SocketAddr>) -> String {
    real_ip(headers, parts_peer)
}

fn gw_to_response(e: GwError) -> Response {
    let status = if e.status == 0 { 502 } else { e.status };
    (
        StatusCode::from_u16(status).unwrap_or(StatusCode::BAD_GATEWAY),
        Json(e.body),
    )
        .into_response()
}

fn passthrough_response(ok: PassthroughOk) -> Response {
    let mut resp = Response::new(axum::body::Body::from(ok.body));
    *resp.status_mut() = StatusCode::from_u16(ok.status).unwrap_or(StatusCode::OK);
    if let Ok(ct) = ok.content_type.parse() {
        resp.headers_mut().insert("content-type", ct);
    }
    if let Some(cid) = &ok.target.connection_id {
        resp.headers_mut().insert(
            "x-9router-connection-id",
            cid.parse()
                .unwrap_or_else(|_| axum::http::HeaderValue::from_static("")),
        );
    }
    resp.headers_mut().insert(
        "x-9r-provider",
        ok.target
            .provider
            .parse()
            .unwrap_or_else(|_| axum::http::HeaderValue::from_static("")),
    );
    resp
}

fn stream_response(
    stream: Pin<Box<dyn Stream<Item = Result<Bytes, std::io::Error>> + Send>>,
    provider: &str,
    model: &str,
    connection_id: &Option<String>,
) -> Response {
    let mut resp = axum::body::Body::from_stream(stream).into_response();
    let h = resp.headers_mut();
    h.insert(
        "content-type",
        axum::http::HeaderValue::from_static("text/event-stream"),
    );
    h.insert(
        "cache-control",
        axum::http::HeaderValue::from_static("no-cache"),
    );
    h.insert(
        "x-accel-buffering",
        axum::http::HeaderValue::from_static("no"),
    );
    if let Ok(v) = provider.parse() {
        h.insert("x-9r-provider", v);
    }
    if let Ok(v) = model.parse() {
        h.insert("x-9r-model", v);
    }
    if let Some(cid) = connection_id {
        if let Ok(v) = cid.parse() {
            h.insert("x-9router-connection-id", v);
        }
    }
    resp
}

/// Konversi stream OpenAI-chunk kanonis ke format client lain (anthropic/responses/gemini) secara tekstual.
/// Tool calls diteruskan sebagai blok/delta sesederhana mungkin (teks adalah jalur utama CLI).
fn transform_stream(
    inner: Pin<Box<dyn Stream<Item = Result<Bytes, std::io::Error>> + Send>>,
    client: ClientFormat,
    model: &str,
) -> Pin<Box<dyn Stream<Item = Result<Bytes, std::io::Error>> + Send>> {
    if client == ClientFormat::OpenAiChat {
        return inner;
    }
    let (tx, rx) = tokio::sync::mpsc::channel::<Result<Bytes, std::io::Error>>(64);
    let model = model.to_string();
    tokio::spawn(async move {
        let mut upstream = inner;
        let mut buf = String::new();
        let mut anthropic_started = false;
        let mut responses_started = false;
        let mut full_text = String::new();
        let msg_id = format!("msg_{}", uuid::Uuid::new_v4().simple());
        while let Some(chunk) = upstream.next().await {
            match chunk {
                Ok(bytes) => {
                    buf.push_str(&String::from_utf8_lossy(&bytes));
                    while let Some(idx) = buf.find("\n\n") {
                        let block: String = buf.drain(..idx + 2).collect();
                        for line in block.lines() {
                            let Some(data) = line.strip_prefix("data:") else {
                                continue;
                            };
                            let data = data.trim();
                            if data == "[DONE]" {
                                // Penutup per format client.
                                let tail = match client {
                                    ClientFormat::AnthropicMessages => {
                                        let mut s = String::new();
                                        if anthropic_started {
                                            s.push_str(&format!(
                                                "event: content_block_stop\ndata: {}\n\n",
                                                json!({"type":"content_block_stop","index":0})
                                            ));
                                            s.push_str(&format!("event: message_delta\ndata: {}\n\n", json!({"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"output_tokens":0}})));
                                            s.push_str(&format!(
                                                "event: message_stop\ndata: {}\n\n",
                                                json!({"type":"message_stop"})
                                            ));
                                        }
                                        s
                                    }
                                    ClientFormat::OpenAiResponses => {
                                        let mut s = String::new();
                                        if responses_started {
                                            s.push_str(&format!("event: response.output_text.done\ndata: {}\n\n", json!({"type":"response.output_text.done","item_id":msg_id,"output_index":0,"content_index":0,"text":full_text})));
                                            s.push_str(&format!("event: response.completed\ndata: {}\n\n", json!({"type":"response.completed","response":{"id":msg_id,"object":"response","model":model,"status":"completed","output":[{"type":"message","content":[{"type":"output_text","text":full_text}]}]}})));
                                        }
                                        s
                                    }
                                    ClientFormat::GeminiNative => String::new(),
                                    ClientFormat::OpenAiChat => String::new(),
                                };
                                if !tail.is_empty() {
                                    let _ = tx.send(Ok(Bytes::from(tail))).await;
                                }
                                continue;
                            }
                            let Ok(v) = serde_json::from_str::<Value>(data) else {
                                continue;
                            };
                            let delta_text = v
                                .pointer("/choices/0/delta/content")
                                .and_then(|x| x.as_str())
                                .unwrap_or_default()
                                .to_string();
                            if delta_text.is_empty() {
                                continue;
                            }
                            full_text.push_str(&delta_text);
                            let out = match client {
                                ClientFormat::AnthropicMessages => {
                                    let mut s = String::new();
                                    if !anthropic_started {
                                        anthropic_started = true;
                                        s.push_str(&format!("event: message_start\ndata: {}\n\n", json!({"type":"message_start","message":{"id":msg_id,"type":"message","role":"assistant","model":model,"content":[],"stop_reason":null,"usage":{"input_tokens":0,"output_tokens":0}}})));
                                        s.push_str(&format!("event: content_block_start\ndata: {}\n\n", json!({"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}})));
                                    }
                                    s.push_str(&format!("event: content_block_delta\ndata: {}\n\n", json!({"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":delta_text}})));
                                    s
                                }
                                ClientFormat::OpenAiResponses => {
                                    let mut s = String::new();
                                    if !responses_started {
                                        responses_started = true;
                                        s.push_str(&format!("event: response.created\ndata: {}\n\n", json!({"type":"response.created","response":{"id":msg_id,"object":"response","model":model,"status":"in_progress"}})));
                                        s.push_str(&format!("event: response.output_item.added\ndata: {}\n\n", json!({"type":"response.output_item.added","output_index":0,"item":{"type":"message","id":msg_id,"role":"assistant","content":[]}})));
                                        s.push_str(&format!("event: response.content_part.added\ndata: {}\n\n", json!({"type":"response.content_part.added","item_id":msg_id,"output_index":0,"content_index":0,"part":{"type":"output_text","text":""}})));
                                    }
                                    s.push_str(&format!("event: response.output_text.delta\ndata: {}\n\n", json!({"type":"response.output_text.delta","item_id":msg_id,"output_index":0,"content_index":0,"delta":delta_text})));
                                    s
                                }
                                ClientFormat::GeminiNative => {
                                    format!(
                                        "data: {}\n\n",
                                        json!({"candidates":[{"content":{"role":"model","parts":[{"text":delta_text}]}}]})
                                    )
                                }
                                ClientFormat::OpenAiChat => String::new(),
                            };
                            if tx.send(Ok(Bytes::from(out))).await.is_err() {
                                return;
                            }
                        }
                    }
                }
                Err(e) => {
                    let _ = tx.send(Err(e)).await;
                    return;
                }
            }
        }
    });
    Box::pin(futures_util::stream::unfold(rx, |mut rx| async move {
        rx.recv().await.map(|item| (item, rx))
    }))
}

async fn chat_like(
    state: &AppState,
    auth: GatewayAuth,
    canonical: Value,
    endpoint: &str,
    ip: &str,
    client_format: ClientFormat,
) -> Response {
    let model = canonical
        .get("model")
        .and_then(|v| v.as_str())
        .unwrap_or_default()
        .to_string();
    match gateway::handle_chat_canonical(state, auth.key_row(), &canonical, endpoint, ip).await {
        Ok(ChatOutcome::Json {
            canonical: body,
            provider,
            connection_id,
            ..
        }) => {
            let out = match client_format {
                ClientFormat::OpenAiChat => body,
                ClientFormat::AnthropicMessages => {
                    translate::openai_to_anthropic_response(&body, &model)
                }
                ClientFormat::OpenAiResponses => {
                    gateway::canonical_to_responses_response(&body, &model)
                }
                ClientFormat::GeminiNative => gateway::canonical_to_gemini_response(&body, &model),
            };
            let mut resp = Json(out).into_response();
            if let Ok(v) = provider.parse() {
                resp.headers_mut().insert("x-9r-provider", v);
            }
            if let Some(cid) = connection_id {
                if let Ok(v) = cid.parse() {
                    resp.headers_mut().insert("x-9router-connection-id", v);
                }
            }
            resp
        }
        Ok(ChatOutcome::Stream {
            stream,
            provider,
            connection_id,
            ..
        }) => {
            let transformed = transform_stream(stream, client_format, &model);
            stream_response(transformed, &provider, &model, &connection_id)
        }
        Err(e) => gw_to_response(e),
    }
}

/// GET /v1/models
pub async fn list_models(State(state): State<AppState>, auth: GatewayAuth) -> Response {
    let models = gateway::list_gateway_models(&state, auth.key_row()).await;
    Json(json!({"object": "list", "data": models})).into_response()
}

/// GET /v1/models/info?model=
pub async fn models_info(
    State(state): State<AppState>,
    auth: GatewayAuth,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    let wanted = q.get("model").cloned().unwrap_or_default();
    let models = gateway::list_gateway_models(&state, auth.key_row()).await;
    if wanted.is_empty() {
        return Json(json!({"object": "list", "data": models})).into_response();
    }
    match models
        .iter()
        .find(|m| m.get("id").and_then(|v| v.as_str()) == Some(wanted.as_str()))
    {
        Some(m) => Json(m.clone()).into_response(),
        None => gw_error(404, "model not found"),
    }
}

/// GET /v1/models/{*rest}
pub async fn model_info(
    State(state): State<AppState>,
    auth: GatewayAuth,
    Path(rest): Path<String>,
) -> Response {
    let wanted = rest.trim_start_matches("models/").to_string();
    let models = gateway::list_gateway_models(&state, auth.key_row()).await;
    match models
        .iter()
        .find(|m| m.get("id").and_then(|v| v.as_str()) == Some(wanted.as_str()))
    {
        Some(m) => Json(m.clone()).into_response(),
        None => gw_error(404, "model not found"),
    }
}

/// POST /v1/chat/completions (+ /v1/api/chat)
pub async fn chat_completions(
    State(state): State<AppState>,
    auth: GatewayAuth,
    headers: HeaderMap,
    peer: axum::extract::ConnectInfo<std::net::SocketAddr>,
    Json(body): Json<Value>,
) -> Response {
    let ip = client_ip(&headers, Some(peer.0));
    chat_like(
        &state,
        auth,
        body,
        "/v1/chat/completions",
        &ip,
        ClientFormat::OpenAiChat,
    )
    .await
}

/// POST /v1/messages (Anthropic)
pub async fn anthropic_messages(
    State(state): State<AppState>,
    auth: GatewayAuth,
    headers: HeaderMap,
    peer: axum::extract::ConnectInfo<std::net::SocketAddr>,
    Json(body): Json<Value>,
) -> Response {
    let ip = client_ip(&headers, Some(peer.0));
    let canonical = match translate::anthropic_request_to_openai(&body) {
        Ok(v) => v,
        Err(e) => return gw_error(400, e.to_string()),
    };
    chat_like(
        &state,
        auth,
        canonical,
        "/v1/messages",
        &ip,
        ClientFormat::AnthropicMessages,
    )
    .await
}

/// POST /v1/messages/count_tokens — heuristik murni (chars/4), sama seperti legacy.
pub async fn count_tokens(_auth: GatewayAuth, Json(body): Json<Value>) -> Response {
    let mut chars = 0usize;
    fn walk(v: &Value, chars: &mut usize) {
        match v {
            Value::String(s) => *chars += s.chars().count(),
            Value::Array(a) => a.iter().for_each(|x| walk(x, chars)),
            Value::Object(m) => m.iter().for_each(|(_, x)| walk(x, chars)),
            _ => {}
        }
    }
    if let Some(msgs) = body.get("messages") {
        walk(msgs, &mut chars);
    }
    if let Some(sys) = body.get("system") {
        walk(sys, &mut chars);
    }
    let input_tokens = ((chars as f64) / 4.0).ceil() as i64;
    Json(json!({"input_tokens": input_tokens})).into_response()
}

/// POST /v1/responses (+ /responses, /codex/{*} dalam bentuk alias route)
pub async fn responses(
    State(state): State<AppState>,
    auth: GatewayAuth,
    headers: HeaderMap,
    peer: axum::extract::ConnectInfo<std::net::SocketAddr>,
    Json(body): Json<Value>,
) -> Response {
    let ip = client_ip(&headers, Some(peer.0));
    let canonical = gateway::responses_request_to_canonical(&body);
    chat_like(
        &state,
        auth,
        canonical,
        "/v1/responses",
        &ip,
        ClientFormat::OpenAiResponses,
    )
    .await
}

/// POST /v1/responses/compact — ringkas konteks menjadi teks ringkasan (format Responses).
pub async fn responses_compact(
    State(state): State<AppState>,
    auth: GatewayAuth,
    headers: HeaderMap,
    peer: axum::extract::ConnectInfo<std::net::SocketAddr>,
    Json(body): Json<Value>,
) -> Response {
    let ip = client_ip(&headers, Some(peer.0));
    let mut canonical = gateway::responses_request_to_canonical(&body);
    if let Some(msgs) = canonical.get_mut("messages").and_then(|v| v.as_array_mut()) {
        msgs.insert(0, json!({"role":"system","content":"Summarize the conversation so far into a compact context summary for continuing work. Preserve decisions, file paths, and open tasks. Reply with the summary only."}));
    }
    canonical["stream"] = json!(false);
    chat_like(
        &state,
        auth,
        canonical,
        "/v1/responses/compact",
        &ip,
        ClientFormat::OpenAiResponses,
    )
    .await
}

/// POST /v1/systemone — alias chat dengan model bawaan (kompatibilitas rewrite legacy).
pub async fn systemone(
    State(state): State<AppState>,
    auth: GatewayAuth,
    headers: HeaderMap,
    peer: axum::extract::ConnectInfo<std::net::SocketAddr>,
    Json(body): Json<Value>,
) -> Response {
    let ip = client_ip(&headers, Some(peer.0));
    let mut payload = body.clone();
    if payload
        .get("model")
        .and_then(|v| v.as_str())
        .map(|s| s.is_empty())
        .unwrap_or(true)
    {
        let combos: Vec<crate::db::ComboRow> =
            sqlx::query_as("SELECT name FROM combos ORDER BY createdAt DESC LIMIT 1")
                .fetch_all(&state.pool)
                .await
                .unwrap_or_default();
        if let Some(c) = combos.first() {
            payload["model"] = json!(c.name);
        }
    }
    if payload.get("messages").is_none() {
        if let Some(text) = payload.get("prompt").and_then(|v| v.as_str()) {
            payload["messages"] = json!([{"role":"user","content":text}]);
        }
    }
    chat_like(
        &state,
        auth,
        payload,
        "/v1/systemone",
        &ip,
        ClientFormat::OpenAiChat,
    )
    .await
}

async fn passthrough_json(
    state: &AppState,
    auth: GatewayAuth,
    kind: &str,
    endpoint: &str,
    body: Value,
) -> Response {
    match gateway::execute_passthrough_json(state, kind, &body, endpoint, auth.key_row()).await {
        Ok(ok) => passthrough_response(ok),
        Err(e) => gw_to_response(e),
    }
}

pub async fn embeddings(
    State(state): State<AppState>,
    auth: GatewayAuth,
    Json(body): Json<Value>,
) -> Response {
    passthrough_json(&state, auth, "embeddings", "/v1/embeddings", body).await
}

pub async fn images_generations(
    State(state): State<AppState>,
    auth: GatewayAuth,
    Json(body): Json<Value>,
) -> Response {
    passthrough_json(&state, auth, "images", "/v1/images/generations", body).await
}

pub async fn audio_speech(
    State(state): State<AppState>,
    auth: GatewayAuth,
    Json(body): Json<Value>,
) -> Response {
    passthrough_json(&state, auth, "audio_speech", "/v1/audio/speech", body).await
}

pub async fn search(
    State(state): State<AppState>,
    auth: GatewayAuth,
    Json(body): Json<Value>,
) -> Response {
    passthrough_json(&state, auth, "search", "/v1/search", body).await
}

pub async fn videos_generations(
    State(state): State<AppState>,
    auth: GatewayAuth,
    Json(body): Json<Value>,
) -> Response {
    passthrough_json(
        &state,
        auth,
        "videos_generations",
        "/v1/videos/generations",
        body,
    )
    .await
}

pub async fn videos_edits(
    State(state): State<AppState>,
    auth: GatewayAuth,
    Json(body): Json<Value>,
) -> Response {
    passthrough_json(&state, auth, "videos_edits", "/v1/videos/edits", body).await
}

pub async fn videos_extensions(
    State(state): State<AppState>,
    auth: GatewayAuth,
    Json(body): Json<Value>,
) -> Response {
    passthrough_json(
        &state,
        auth,
        "videos_extensions",
        "/v1/videos/extensions",
        body,
    )
    .await
}

/// POST /v1/audio/transcriptions (multipart)
pub async fn audio_transcriptions(
    State(state): State<AppState>,
    auth: GatewayAuth,
    mut multipart: axum::extract::Multipart,
) -> Response {
    let mut fields: Vec<gateway::MultipartField> = Vec::new();
    let mut model = String::new();
    while let Ok(Some(field)) = multipart.next_field().await {
        let name = field.name().unwrap_or_default().to_string();
        let filename = field.file_name().map(|s| s.to_string());
        let content_type = field.content_type().map(|s| s.to_string());
        let bytes = match field.bytes().await {
            Ok(b) => b.to_vec(),
            Err(_) => continue,
        };
        if name == "model" {
            model = String::from_utf8_lossy(&bytes).trim().to_string();
        }
        fields.push(gateway::MultipartField {
            name,
            filename,
            content_type,
            data: bytes,
        });
    }
    match gateway::execute_passthrough_multipart(
        &state,
        "audio_transcriptions",
        fields,
        &model,
        "/v1/audio/transcriptions",
        auth.key_row(),
    )
    .await
    {
        Ok(ok) => passthrough_response(ok),
        Err(e) => gw_to_response(e),
    }
}

/// GET /v1/audio/voices?model=el/...
pub async fn audio_voices(
    State(state): State<AppState>,
    _auth: GatewayAuth,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    let model = q
        .get("model")
        .cloned()
        .unwrap_or_else(|| "el/elevenlabs".to_string());
    match gateway::execute_upstream_get(&state, &model, "/v1/voices").await {
        Ok(ok) => passthrough_response(ok),
        Err(e) => gw_to_response(e),
    }
}

/// GET /v1/videos/{id}
pub async fn video_get(
    State(state): State<AppState>,
    _auth: GatewayAuth,
    Path(id): Path<String>,
    headers: HeaderMap,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    let preferred = headers
        .get("x-connection-id")
        .or_else(|| headers.get("x-9router-connection-id"))
        .and_then(|v| v.to_str().ok())
        .map(|s| s.to_string());
    let model_hint = q.get("model").map(|s| s.as_str());
    match gateway::execute_video_get(&state, &id, model_hint, preferred.as_deref()).await {
        Ok(ok) => passthrough_response(ok),
        Err(e) => gw_to_response(e),
    }
}

fn find_video_url(v: &Value) -> Option<String> {
    for ptr in [
        "/result/video/url",
        "/result/video/file_output/public_url",
        "/video/url",
        "/url",
        "/output/video/url",
        "/file_output/public_url",
    ] {
        if let Some(u) = v.pointer(ptr).and_then(|x| x.as_str()) {
            if u.starts_with("http") {
                return Some(u.to_string());
            }
        }
    }
    None
}

/// GET /v1/videos/{id}/content — unduh berkas video hasil generate.
pub async fn video_content(
    State(state): State<AppState>,
    _auth: GatewayAuth,
    Path(id): Path<String>,
    headers: HeaderMap,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    let preferred = headers
        .get("x-connection-id")
        .or_else(|| headers.get("x-9router-connection-id"))
        .and_then(|v| v.to_str().ok())
        .map(|s| s.to_string());
    let model_hint = q.get("model").map(|s| s.as_str());
    let ok = match gateway::execute_video_get(&state, &id, model_hint, preferred.as_deref()).await {
        Ok(ok) => ok,
        Err(e) => return gw_to_response(e),
    };
    let v: Value = serde_json::from_slice(&ok.body).unwrap_or(json!({}));
    if let Some(url) = find_video_url(&v) {
        match state
            .http
            .get(&url)
            .timeout(std::time::Duration::from_secs(120))
            .send()
            .await
        {
            Ok(r) if r.status().is_success() => {
                let bytes = r.bytes().await.unwrap_or_default();
                let mut resp = Response::new(axum::body::Body::from(bytes));
                resp.headers_mut().insert(
                    "content-type",
                    axum::http::HeaderValue::from_static("video/mp4"),
                );
                resp.headers_mut().insert(
                    "content-disposition",
                    format!("attachment; filename=\"{id}.mp4\"")
                        .parse()
                        .unwrap_or_else(|_| axum::http::HeaderValue::from_static("attachment")),
                );
                return resp;
            }
            Ok(r) => return gw_error(r.status().as_u16(), "upstream video download failed"),
            Err(e) => return gw_error(502, format!("video download network error: {e}")),
        }
    }
    // Fallback: endpoint content upstream langsung.
    let base = ok.target.base_url().unwrap_or_default();
    let url = format!("{}/videos/{}/content", base.trim_end_matches('/'), id);
    match state
        .http
        .get(&url)
        .timeout(std::time::Duration::from_secs(120))
        .send()
        .await
    {
        Ok(r) if r.status().is_success() => {
            let bytes = r.bytes().await.unwrap_or_default();
            let mut resp = Response::new(axum::body::Body::from(bytes));
            resp.headers_mut().insert(
                "content-type",
                axum::http::HeaderValue::from_static("video/mp4"),
            );
            resp
        }
        _ => gw_error(404, "no downloadable video URL in upstream status"),
    }
}

fn strip_html(html: &str) -> String {
    // Crate regex tidak mendukung backreference — script & style dibuang dengan pola terpisah.
    let re_script = regex::Regex::new(r"(?is)<script[\s\S]*?</script>").unwrap();
    let re_style = regex::Regex::new(r"(?is)<style[\s\S]*?</style>").unwrap();
    let after_script = re_script.replace_all(html, " ");
    let no_script = re_style.replace_all(&after_script, " ");
    let re_tag = regex::Regex::new(r"<[^>]+>").unwrap();
    let text = re_tag.replace_all(&no_script, " ");
    let re_ws = regex::Regex::new(r"\s+").unwrap();
    re_ws.replace_all(&text, " ").trim().to_string()
}

fn extract_title(html: &str) -> String {
    if let Some(start) = html.to_ascii_lowercase().find("<title>") {
        let rest = &html[start + 7..];
        if let Some(end) = rest.to_ascii_lowercase().find("</title>") {
            return rest[..end].trim().to_string();
        }
    }
    String::new()
}

/// POST /v1/web/fetch {url} — ambil & bersihkan halaman (SSRF guard).
pub async fn web_fetch(
    State(state): State<AppState>,
    _auth: GatewayAuth,
    Json(body): Json<Value>,
) -> Response {
    let url = body
        .get("url")
        .and_then(|v| v.as_str())
        .unwrap_or_default()
        .to_string();
    let parsed = match url::Url::parse(&url) {
        Ok(u) => u,
        Err(_) => return gw_error(400, "invalid url"),
    };
    if parsed.scheme() != "http" && parsed.scheme() != "https" {
        return gw_error(400, "only http/https urls are allowed");
    }
    let host = parsed.host_str().unwrap_or_default().to_string();
    // DNS resolution + SSRF guard (kecuali diizinkan env).
    let port = parsed.port_or_known_default().unwrap_or(443);
    let resolved: Vec<std::net::IpAddr> = match tokio::net::lookup_host((host.clone(), port)).await
    {
        Ok(addrs) => addrs.map(|a| a.ip()).collect(),
        Err(e) => return gw_error(502, format!("dns resolution failed: {e}")),
    };
    if gateway::fetch_target_blocked(&host, &resolved) {
        return gw_error(403, "fetch to private/loopback addresses is blocked (set NINE_ROUTER_ALLOW_PRIVATE_FETCH=1 to allow in trusted environments)");
    }
    let format = body
        .get("format")
        .and_then(|v| v.as_str())
        .unwrap_or("text")
        .to_string();
    match state
        .http
        .get(&url)
        .header("User-Agent", "9Router-Rust/1.0 (+web-fetch)")
        .timeout(std::time::Duration::from_secs(30))
        .send()
        .await
    {
        Ok(r) => {
            let status = r.status().as_u16();
            let ctype = r
                .headers()
                .get("content-type")
                .and_then(|v| v.to_str().ok())
                .unwrap_or_default()
                .to_string();
            let bytes = r.bytes().await.unwrap_or_default();
            let text_raw = String::from_utf8_lossy(&bytes).to_string();
            let title = extract_title(&text_raw);
            let text = if format == "html" {
                text_raw.clone()
            } else {
                strip_html(&text_raw)
            };
            let truncated: String = text.chars().take(200_000).collect();
            Json(json!({
                "success": true, "url": url, "status": status, "contentType": ctype,
                "title": title, "text": truncated, "truncated": text.chars().count() > 200_000
            }))
            .into_response()
        }
        Err(e) => gw_error(502, format!("fetch failed: {e}")),
    }
}

/// GET /v1 — info gateway.
pub async fn gateway_root() -> Response {
    Json(json!({"success": true, "name": "9router-rust", "version": crate::routes::misc::VERSION, "models": "/v1/models", "chat": "/v1/chat/completions"})).into_response()
}

// ---------- Gemini native (/v1beta) ----------

/// GET /v1beta/models
pub async fn gemini_list_models(State(state): State<AppState>, auth: GatewayAuth) -> Response {
    let models = gateway::list_gateway_models(&state, auth.key_row()).await;
    let data: Vec<Value> = models
        .iter()
        .map(|m| {
            let id = m.get("id").and_then(|v| v.as_str()).unwrap_or_default();
            json!({"name": format!("models/{id}"), "displayName": id, "supportedGenerationMethods": ["generateContent", "streamGenerateContent"]})
        })
        .collect();
    Json(json!({"models": data})).into_response()
}

fn parse_gemini_path(rest: &str) -> (String, bool, Option<String>) {
    // rest: "models/{model}:generateContent" | "models/{model}:streamGenerateContent"
    let clean = rest.trim_start_matches("models/");
    if let Some(model) = clean.strip_suffix(":generateContent") {
        (model.to_string(), false, None)
    } else if let Some(model) = clean.strip_suffix(":streamGenerateContent") {
        (model.to_string(), true, None)
    } else {
        // GET model info: seluruh rest adalah nama model.
        (clean.to_string(), false, Some(clean.to_string()))
    }
}

/// POST /v1beta/models/{*rest}
pub async fn gemini_generate(
    State(state): State<AppState>,
    auth: GatewayAuth,
    headers: HeaderMap,
    peer: axum::extract::ConnectInfo<std::net::SocketAddr>,
    Path(rest): Path<String>,
    Query(q): Query<HashMap<String, String>>,
    Json(body): Json<Value>,
) -> Response {
    let (model, is_stream_path, _) = parse_gemini_path(&rest);
    let wants_stream = is_stream_path || q.get("alt").map(|v| v == "sse").unwrap_or(false);
    let mut canonical = gateway::gemini_request_to_canonical(&body, &model);
    canonical["stream"] = json!(wants_stream);
    let ip = client_ip(&headers, Some(peer.0));
    chat_like(
        &state,
        auth,
        canonical,
        "/v1beta/models",
        &ip,
        ClientFormat::GeminiNative,
    )
    .await
}

/// GET /v1beta/models/{*rest} — info satu model.
pub async fn gemini_model_info(
    State(state): State<AppState>,
    auth: GatewayAuth,
    Path(rest): Path<String>,
) -> Response {
    let (model, _, _) = parse_gemini_path(&rest);
    let models = gateway::list_gateway_models(&state, auth.key_row()).await;
    match models
        .iter()
        .find(|m| m.get("id").and_then(|v| v.as_str()) == Some(model.as_str()))
    {
        Some(m) => {
            Json(json!({"name": format!("models/{model}"), "displayName": model, "model": m}))
                .into_response()
        }
        None => gw_error(404, "model not found"),
    }
}
