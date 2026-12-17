//! Frontend dashboard tertanam: satu SPA HTML/CSS/JS di-embed ke binary (include_str!).
//! Alasan bukan Leptos/WASM: dashboard operator ini identik kebutuhannya dengan REST API yang sama;
//! SPA statis tanpa build step menjaga binary kecil, kompilasi cepat, dan tidak ada mismatch versi WASM.
//! Lihat docs/ARCHITECTURE.md untuk trade-off lengkap.

use axum::http::HeaderValue;
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde_json::json;

/// HTML aplikasi tunggal (semua route halaman mengembalikan dokumen yang sama; routing hash di JS).
pub const INDEX_HTML: &str = include_str!("../frontend/index.html");

/// GET halaman SPA.
pub async fn index() -> Response {
    let mut resp = Response::new(axum::body::Body::from(INDEX_HTML));
    resp.headers_mut().insert(
        "content-type",
        HeaderValue::from_static("text/html; charset=utf-8"),
    );
    resp.headers_mut()
        .insert("cache-control", HeaderValue::from_static("no-cache"));
    resp
}

/// GET /manifest.webmanifest — PWA minimal.
pub async fn manifest() -> Response {
    Json(json!({
        "name": "9Router Rust",
        "short_name": "9Router",
        "start_url": "/dashboard",
        "display": "standalone",
        "background_color": "#0b1020",
        "theme_color": "#7c6cff",
        "icons": [{"src": "/favicon.ico", "sizes": "any", "type": "image/svg+xml"}]
    }))
    .into_response()
}

/// GET /favicon.ico — SVG inline (route lama menunjuk ico; browser menerima SVG).
pub async fn favicon() -> Response {
    let svg = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 64 64"><defs><linearGradient id="g" x1="0" y1="0" x2="1" y2="1"><stop offset="0" stop-color="#7c6cff"/><stop offset="1" stop-color="#22d3ee"/></linearGradient></defs><rect width="64" height="64" rx="14" fill="url(#g)"/><text x="32" y="42" font-family="Arial" font-size="28" font-weight="bold" fill="#ffffff" text-anchor="middle">9r</text></svg>"##;
    let mut resp = Response::new(axum::body::Body::from(svg));
    resp.headers_mut()
        .insert("content-type", HeaderValue::from_static("image/svg+xml"));
    resp
}

/// GET /sw.js — service worker minimal: network-first, cache hanya shell GET.
pub async fn service_worker() -> Response {
    let js = "self.addEventListener('fetch',e=>{if(e.request.method==='GET'&&!e.request.url.includes('/api/')){e.respondWith(fetch(e.request).catch(()=>caches.match(e.request)))}});";
    let mut resp = Response::new(axum::body::Body::from(js));
    resp.headers_mut().insert(
        "content-type",
        HeaderValue::from_static("application/javascript"),
    );
    resp
}
