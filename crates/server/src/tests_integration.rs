//! Integration test end-to-end (in-process): server axum + SQLite temp + mock upstream lokal.
//! Menguji alur nyata: init password → login cookie → buat provider (mock) → buat API key →
//! /v1/models, chat non-stream & stream, /v1/messages terjemahan, combo fallback, usage tercatat.

use crate::config::AppConfig;
use crate::state::AppState;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tower::ServiceExt;

/// Mock upstream OpenAI-compatible minimal di loopback.
async fn spawn_mock_upstream() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = listener.accept().await else {
                continue;
            };
            tokio::spawn(async move {
                let mut buf: Vec<u8> = Vec::new();
                let mut tmp = [0u8; 4096];
                // Baca header.
                loop {
                    if buf.windows(4).any(|w| w == b"\r\n\r\n") {
                        break;
                    }
                    match sock.read(&mut tmp).await {
                        Ok(0) | Err(_) => return,
                        Ok(n) => buf.extend_from_slice(&tmp[..n]),
                    }
                }
                let head_end = buf.windows(4).position(|w| w == b"\r\n\r\n").unwrap() + 4;
                let head = String::from_utf8_lossy(&buf[..head_end]).to_string();
                let mut content_len = 0usize;
                for line in head.lines() {
                    if let Some(v) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                        content_len = v.trim().parse().unwrap_or(0);
                    }
                }
                let mut body: Vec<u8> = buf[head_end..].to_vec();
                while body.len() < content_len {
                    match sock.read(&mut tmp).await {
                        Ok(0) | Err(_) => break,
                        Ok(n) => body.extend_from_slice(&tmp[..n]),
                    }
                }
                let first = head.lines().next().unwrap_or_default().to_string();
                let req_body: Value = serde_json::from_slice(&body).unwrap_or(json!({}));
                let wants_stream = req_body
                    .get("stream")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false);
                let (status, ctype, payload): (u16, &str, Vec<u8>) = if first.contains("/v1/models")
                    || first.contains("GET /models")
                {
                    (
                        200,
                        "application/json",
                        br#"{"data":[{"id":"mock-1"}]}"#.to_vec(),
                    )
                } else if wants_stream {
                    let sse = "data: {\"id\":\"chatcmpl-mock\",\"object\":\"chat.completion.chunk\",\"choices\":[{\"delta\":{\"role\":\"assistant\",\"content\":\"stream-\"}}]}\n\ndata: {\"id\":\"chatcmpl-mock\",\"object\":\"chat.completion.chunk\",\"choices\":[{\"delta\":{\"content\":\"ok\"}}]}\n\ndata: [DONE]\n\n";
                    (200, "text/event-stream", sse.as_bytes().to_vec())
                } else {
                    let model = req_body
                        .get("model")
                        .and_then(|v| v.as_str())
                        .unwrap_or("mock-1");
                    let payload = json!({
                        "id": "chatcmpl-mock",
                        "object": "chat.completion",
                        "model": model,
                        "choices": [{"index":0,"message":{"role":"assistant","content":"hello from mock"},"finish_reason":"stop"}],
                        "usage": {"prompt_tokens": 11, "completion_tokens": 4, "total_tokens": 15}
                    });
                    (200, "application/json", payload.to_string().into_bytes())
                };
                let resp = format!("HTTP/1.1 {status} OK\r\nContent-Type: {ctype}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", payload.len());
                let _ = sock.write_all(resp.as_bytes()).await;
                let _ = sock.write_all(&payload).await;
                let _ = sock.flush().await;
            });
        }
    });
    format!("http://{addr}/v1")
}

async fn build_test_state(data_dir: std::path::PathBuf) -> (AppState, String) {
    let cfg = AppConfig {
        data_dir: data_dir.clone(),
        host: "127.0.0.1".into(),
        port: 0,
        initial_password: None,
    };
    let pool = crate::db::connect(&cfg).await.unwrap();
    let settings = crate::db::get_settings(&pool).await.unwrap();
    let jwt = nine_router_core::auth::load_or_create_secret(&cfg.jwt_secret_path());
    let (events_tx, _) = tokio::sync::broadcast::channel::<String>(256);
    let state = AppState {
        cfg,
        pool,
        http: reqwest::Client::builder()
            .timeout(Duration::from_secs(10))
            .build()
            .unwrap(),
        catalog: Arc::new(tokio::sync::RwLock::new(
            nine_router_core::catalog::ModelCatalog::default(),
        )),
        settings: Arc::new(tokio::sync::RwLock::new(settings)),
        jwt_secret: Arc::new(jwt),
        rate: Arc::new(tokio::sync::Mutex::new(HashMap::new())),
        auth_failures: Arc::new(tokio::sync::Mutex::new(HashMap::new())),
        key_inflight: Arc::new(tokio::sync::Mutex::new(HashMap::new())),
        cooldowns: Arc::new(tokio::sync::Mutex::new(HashMap::new())),
        health: Arc::new(tokio::sync::Mutex::new(HashMap::new())),
        events: events_tx,
        console_log: Arc::new(tokio::sync::Mutex::new(std::collections::VecDeque::new())),
        started_at: std::time::Instant::now(),
        shutdown_requested: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        shutdown_notify: Arc::new(tokio::sync::Notify::new()),
        mitm_abort: Arc::new(tokio::sync::Mutex::new(None)),
        metric_requests_total: Arc::new(std::sync::atomic::AtomicU64::new(0)),
        metric_errors_total: Arc::new(std::sync::atomic::AtomicU64::new(0)),
        metric_tokens_total: Arc::new(std::sync::atomic::AtomicI64::new(0)),
        metric_cache_hits: Arc::new(std::sync::atomic::AtomicU64::new(0)),
    };
    let label = data_dir.display().to_string();
    (state, label)
}

fn req_with_peer(
    method: &str,
    uri: &str,
    body: Option<Value>,
    headers: Vec<(&str, String)>,
) -> Request<Body> {
    let mut builder = Request::builder().method(method).uri(uri);
    for (k, v) in headers {
        builder = builder.header(k, v);
    }
    let mut req = match body {
        Some(v) => builder
            .header("content-type", "application/json")
            .body(Body::from(v.to_string()))
            .unwrap(),
        None => builder.body(Body::empty()).unwrap(),
    };
    req.extensions_mut()
        .insert(axum::extract::ConnectInfo(SocketAddr::from((
            [127, 0, 0, 1],
            54321,
        ))));
    req
}

async fn body_json(resp: axum::response::Response) -> (StatusCode, Value) {
    let status = resp.status();
    let bytes = axum::body::to_bytes(resp.into_body(), 10 * 1024 * 1024)
        .await
        .unwrap_or_default();
    let v: Value = serde_json::from_slice(&bytes)
        .unwrap_or(json!({"_raw": String::from_utf8_lossy(&bytes).to_string()}));
    (status, v)
}

async fn body_text(resp: axum::response::Response) -> (StatusCode, String) {
    let status = resp.status();
    let bytes = axum::body::to_bytes(resp.into_body(), 10 * 1024 * 1024)
        .await
        .unwrap_or_default();
    (status, String::from_utf8_lossy(&bytes).to_string())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn end_to_end_gateway_flow() {
    let dir = std::env::temp_dir().join(format!("9router-test-{}", std::process::id()));
    let _ = tokio::fs::remove_dir_all(&dir).await;
    tokio::fs::create_dir_all(&dir).await.unwrap();
    let (state, _label) = build_test_state(dir.clone()).await;
    // Password awal langsung (jalur set_password yang sama dengan handler).
    crate::routes::auth::set_password(&state, "test-password-123")
        .await
        .unwrap();
    let router = crate::routes::build_router(state.clone()).await;

    // 1) Tanpa auth: dashboard ditolak.
    let resp = router
        .clone()
        .oneshot(req_with_peer("GET", "/api/providers", None, vec![]))
        .await
        .unwrap();
    assert_eq!(
        resp.status(),
        StatusCode::UNAUTHORIZED,
        "unauthenticated providers must be 401"
    );

    // 2) Login.
    let resp = router
        .clone()
        .oneshot(req_with_peer(
            "POST",
            "/api/auth/login",
            Some(json!({"password":"test-password-123"})),
            vec![],
        ))
        .await
        .unwrap();
    let (status, v) = body_json(resp).await;
    assert_eq!(status, StatusCode::OK, "login body: {v}");
    let token = v.get("token").and_then(|x| x.as_str()).unwrap().to_string();
    let cookie = format!("auth_token={token}");

    // 3) Mock upstream + provider koneksi.
    let mock_base = spawn_mock_upstream().await;
    let resp = router
        .clone()
        .oneshot(req_with_peer(
            "POST",
            "/api/providers",
            Some(json!({
                "provider":"mock","authType":"apikey","name":"Mock",
                "data":{"apiKey":"test-key","baseUrl":mock_base,"models":["mock-1"]}
            })),
            vec![("cookie", cookie.clone())],
        ))
        .await
        .unwrap();
    let (status, v) = body_json(resp).await;
    assert_eq!(status, StatusCode::CREATED, "create provider: {v}");

    // 4) API key gateway.
    let resp = router
        .clone()
        .oneshot(req_with_peer(
            "POST",
            "/api/keys",
            Some(json!({"name":"test-key"})),
            vec![("cookie", cookie.clone())],
        ))
        .await
        .unwrap();
    let (status, v) = body_json(resp).await;
    assert_eq!(status, StatusCode::CREATED, "create key: {v}");
    let api_key = v.get("key").and_then(|x| x.as_str()).unwrap().to_string();
    assert!(api_key.starts_with("sk-"));

    // 5) /v1/models dengan key.
    let resp = router
        .clone()
        .oneshot(req_with_peer(
            "GET",
            "/v1/models",
            None,
            vec![("authorization", format!("Bearer {api_key}"))],
        ))
        .await
        .unwrap();
    let (status, v) = body_json(resp).await;
    assert_eq!(status, StatusCode::OK, "models: {v}");
    let ids: Vec<String> = v
        .get("data")
        .and_then(|x| x.as_array())
        .map(|a| {
            a.iter()
                .filter_map(|m| m.get("id").and_then(|i| i.as_str()).map(|s| s.to_string()))
                .collect()
        })
        .unwrap_or_default();
    assert!(
        ids.contains(&"mock/mock-1".to_string()),
        "models list must contain mock/mock-1, got {ids:?}"
    );

    // 6) Chat non-stream.
    let resp = router
        .clone()
        .oneshot(req_with_peer(
            "POST",
            "/v1/chat/completions",
            Some(json!({
                "model":"mock/mock-1","messages":[{"role":"user","content":"hi"}]
            })),
            vec![("authorization", format!("Bearer {api_key}"))],
        ))
        .await
        .unwrap();
    let (status, v) = body_json(resp).await;
    assert_eq!(status, StatusCode::OK, "chat: {v}");
    assert_eq!(
        v.pointer("/choices/0/message/content")
            .and_then(|x| x.as_str()),
        Some("hello from mock")
    );
    assert_eq!(
        v.pointer("/usage/total_tokens").and_then(|x| x.as_i64()),
        Some(15)
    );

    // 7) Chat stream.
    let resp = router
        .clone()
        .oneshot(req_with_peer(
            "POST",
            "/v1/chat/completions",
            Some(json!({
                "model":"mock/mock-1","stream":true,"messages":[{"role":"user","content":"hi"}]
            })),
            vec![("authorization", format!("Bearer {api_key}"))],
        ))
        .await
        .unwrap();
    let (status, text) = body_text(resp).await;
    assert_eq!(status, StatusCode::OK, "stream chat");
    assert!(
        text.contains("stream-"),
        "stream must contain delta text: {text}"
    );
    assert!(
        text.contains("[DONE]"),
        "stream must end with [DONE]: {text}"
    );

    // 8) Anthropic messages terjemahan.
    let resp = router
        .clone()
        .oneshot(req_with_peer(
            "POST",
            "/v1/messages",
            Some(json!({
                "model":"mock/mock-1","max_tokens":64,"messages":[{"role":"user","content":"hi"}]
            })),
            vec![("authorization", format!("Bearer {api_key}"))],
        ))
        .await
        .unwrap();
    let (status, v) = body_json(resp).await;
    assert_eq!(status, StatusCode::OK, "messages: {v}");
    assert_eq!(
        v.pointer("/content/0/text").and_then(|x| x.as_str()),
        Some("hello from mock")
    );

    // 9) Combo fallback: koneksi pertama mati (port 1), kedua mock hidup.
    let resp = router
        .clone()
        .oneshot(req_with_peer(
            "POST",
            "/api/providers",
            Some(json!({
                "provider":"fa","authType":"apikey","name":"Bad","priority":0,
                "data":{"apiKey":"x","baseUrl":"http://127.0.0.1:1/v1"}
            })),
            vec![("cookie", cookie.clone())],
        ))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::CREATED);
    let resp = router
        .clone()
        .oneshot(req_with_peer(
            "POST",
            "/api/providers",
            Some(json!({
                "provider":"fa","authType":"apikey","name":"Good","priority":5,
                "data":{"apiKey":"test-key","baseUrl":mock_base}
            })),
            vec![("cookie", cookie.clone())],
        ))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::CREATED);
    let resp = router
        .clone()
        .oneshot(req_with_peer(
            "POST",
            "/api/combos",
            Some(json!({"name":"fb-test","models":["fa/mock-1"]})),
            vec![("cookie", cookie.clone())],
        ))
        .await
        .unwrap();
    let (status, v) = body_json(resp).await;
    assert_eq!(status, StatusCode::CREATED, "combo: {v}");

    let resp = router
        .clone()
        .oneshot(req_with_peer(
            "POST",
            "/v1/chat/completions",
            Some(json!({
                "model":"fb-test","messages":[{"role":"user","content":"hi"}]
            })),
            vec![("authorization", format!("Bearer {api_key}"))],
        ))
        .await
        .unwrap();
    let (status, v) = body_json(resp).await;
    assert_eq!(
        status,
        StatusCode::OK,
        "combo fallback chat must succeed via second target: {v}"
    );
    assert_eq!(
        v.pointer("/choices/0/message/content")
            .and_then(|x| x.as_str()),
        Some("hello from mock")
    );

    // 10) Usage tercatat di DB.
    let count: Option<(i64,)> =
        sqlx::query_as("SELECT COUNT(*) FROM usageHistory WHERE status='ok'")
            .fetch_optional(&state.pool)
            .await
            .unwrap();
    assert!(
        count.map(|r| r.0).unwrap_or(0) >= 3,
        "usage rows must be recorded"
    );

    let _ = tokio::fs::remove_dir_all(&dir).await;
}
