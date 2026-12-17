//! Konfigurasi runtime dari environment (secret tidak pernah dari flag/file config biasa).
//! Env: DATA_DIR, PORT, HOST/HOSTNAME, NINE_ROUTER_PASSWORD (password awal dashboard), NINE_ROUTER_URL.

use std::path::PathBuf;

/// Konfigurasi server Rust.
#[derive(Debug, Clone)]
pub struct AppConfig {
    pub data_dir: PathBuf,
    pub host: String,
    pub port: u16,
    /// Password awal dari env; bila ada dan settings belum punya hash, langsung di-hash saat init pertama.
    pub initial_password: Option<String>,
}

impl AppConfig {
    /// Direktori data legacy-compatible: $DATA_DIR atau ~/.9router (Windows: %APPDATA%/9router).
    pub fn data_dir() -> PathBuf {
        if let Ok(d) = std::env::var("DATA_DIR") {
            if !d.is_empty() {
                return PathBuf::from(d);
            }
        }
        if cfg!(windows) {
            if let Ok(appdata) = std::env::var("APPDATA") {
                return PathBuf::from(appdata).join("9router");
            }
        }
        let home = std::env::var_os("HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("."));
        home.join(".9router")
    }

    pub fn from_env(port: Option<u16>, host: Option<String>, data_dir: Option<PathBuf>) -> Self {
        let env_port = std::env::var("PORT").ok().and_then(|v| v.parse().ok());
        let env_host = std::env::var("HOSTNAME")
            .ok()
            .or_else(|| std::env::var("HOST").ok());
        AppConfig {
            data_dir: data_dir.unwrap_or_else(Self::data_dir),
            host: host.or(env_host).unwrap_or_else(|| "0.0.0.0".to_string()),
            port: port.or(env_port).unwrap_or(20128),
            initial_password: std::env::var("NINE_ROUTER_PASSWORD")
                .ok()
                .filter(|s| !s.is_empty()),
        }
    }

    pub fn db_path(&self) -> PathBuf {
        self.data_dir.join("db").join("data.sqlite")
    }

    /// Cari model-catalog.json: DATA_DIR/model-catalog.json, lalu DATA_DIR/db/model-catalog.json (legacy).
    pub fn catalog_candidates(&self) -> Vec<PathBuf> {
        vec![
            self.data_dir.join("model-catalog.json"),
            self.data_dir.join("db").join("model-catalog.json"),
        ]
    }

    pub fn jwt_secret_path(&self) -> PathBuf {
        self.data_dir.join("jwt-secret")
    }

    pub fn mitm_dir(&self) -> PathBuf {
        self.data_dir.join("mitm")
    }

    pub fn tunnel_dir(&self) -> PathBuf {
        self.data_dir.join("tunnel")
    }
}
