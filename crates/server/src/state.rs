//! State global aplikasi (AppState) yang dibagikan ke semua handler axum.
//! Berisi connection pool SQLite, HTTP client upstream, catalog in-memory,
//! cache settings, rate-limiter, cooldown provider, dan bus event untuk SSE dashboard.

use crate::config::AppConfig;
use nine_router_core::catalog::ModelCatalog;
use nine_router_core::settings::Settings;
use sqlx::sqlite::SqlitePool;
use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64};
use std::sync::Arc;
use std::time::Instant;
use tokio::sync::{broadcast, Mutex, Notify, RwLock};

/// Sampel kesehatan satu koneksi provider (EWMA latency + rasio sukses) untuk routing & dashboard.
#[derive(Debug, Default, Clone)]
pub struct HealthSample {
    pub success_ewma: f64,
    pub latency_ms_ewma: f64,
    pub samples: u64,
}

impl HealthSample {
    pub fn record(&mut self, ok: bool, latency_ms: f64) {
        let alpha = 0.2;
        self.success_ewma = if self.samples == 0 {
            if ok {
                1.0
            } else {
                0.0
            }
        } else {
            self.success_ewma * (1.0 - alpha) + if ok { 1.0 } else { 0.0 } * alpha
        };
        self.latency_ms_ewma = if self.samples == 0 {
            latency_ms
        } else {
            self.latency_ms_ewma * (1.0 - alpha) + latency_ms * alpha
        };
        self.samples += 1;
    }
}

/// Jendela rate-limit 60 detik per kunci (IP untuk auth, apiKeyId untuk gateway).
#[derive(Debug)]
pub struct RateWindow {
    pub window_start: Instant,
    pub count: u64,
    pub tokens: i64,
}

impl Default for RateWindow {
    fn default() -> Self {
        RateWindow {
            window_start: Instant::now(),
            count: 0,
            tokens: 0,
        }
    }
}

/// State aplikasi yang di-clone ke setiap handler (semua field Arc/mutex internal).
#[derive(Clone)]
pub struct AppState {
    pub cfg: AppConfig,
    pub pool: SqlitePool,
    pub http: reqwest::Client,
    pub catalog: Arc<RwLock<ModelCatalog>>,
    pub settings: Arc<RwLock<Settings>>,
    pub jwt_secret: Arc<Vec<u8>>,
    pub rate: Arc<Mutex<HashMap<String, RateWindow>>>,
    /// Kegagalan login per IP: (jumlah gagal berurutan, waktu gagal terakhir) — lock eskalasi ala legacy.
    pub auth_failures: Arc<Mutex<HashMap<String, (u32, Instant)>>>,
    pub key_inflight: Arc<Mutex<HashMap<String, i64>>>,
    /// connectionId -> Instant sampai cooldown berakhir (setelah 429/5xx upstream).
    pub cooldowns: Arc<Mutex<HashMap<String, Instant>>>,
    pub health: Arc<Mutex<HashMap<String, HealthSample>>>,
    /// Suara SSE: event JSON per request selesai + log konsol translator.
    pub events: broadcast::Sender<String>,
    /// Ring-buffer log konsol (untuk /api/translator/console-logs).
    pub console_log: Arc<Mutex<VecDeque<String>>>,
    pub started_at: Instant,
    /// Diminta berhenti secara graceful lewat /api/shutdown.
    pub shutdown_requested: Arc<AtomicBool>,
    pub shutdown_notify: Arc<Notify>,
    /// Handle task MITM bila aktif.
    pub mitm_abort: Arc<Mutex<Option<tokio::task::AbortHandle>>>,
    /// Counter metrik Prometheus.
    pub metric_requests_total: Arc<AtomicU64>,
    pub metric_errors_total: Arc<AtomicU64>,
    pub metric_tokens_total: Arc<AtomicI64>,
    pub metric_cache_hits: Arc<AtomicU64>,
}

impl AppState {
    /// Catat baris log konsol + broadcast ke subscriber SSE.
    pub async fn push_console(&self, line: String) {
        {
            let mut buf = self.console_log.lock().await;
            if buf.len() > 500 {
                buf.pop_front();
            }
            buf.push_back(line.clone());
        }
        let _ = self.events.send(line);
    }

    /// Cek + catat satu request dalam jendela rate-limit. Mengembalikan false bila melebihi batas.
    pub async fn check_rate(
        &self,
        key: &str,
        limit_rpm: u64,
        add_tokens: i64,
        limit_tpm: i64,
    ) -> bool {
        if limit_rpm == 0 && limit_tpm == 0 {
            return true;
        }
        let mut map = self.rate.lock().await;
        let now = Instant::now();
        let w = map.entry(key.to_string()).or_insert_with(|| RateWindow {
            window_start: now,
            count: 0,
            tokens: 0,
        });
        if now.duration_since(w.window_start).as_secs() >= 60 {
            w.window_start = now;
            w.count = 0;
            w.tokens = 0;
        }
        if limit_rpm > 0 && w.count >= limit_rpm {
            return false;
        }
        if limit_tpm > 0 && w.tokens + add_tokens >= limit_tpm {
            return false;
        }
        w.count += 1;
        w.tokens += add_tokens;
        true
    }
}
