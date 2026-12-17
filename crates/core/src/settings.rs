//! Settings aplikasi — disimpan legacy sebagai satu JSON blob di tabel `settings(id=1, data)`.
//! Rust mempertahankan format blob yang sama (kompatibel dua arah dengan DB lama),
//! tapi menyediakan accessor bertipe + default untuk key yang dikenal.
//! Key tak dikenal dipertahankan apa adanya (tidak dibuang saat round-trip).

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

/// Nama field settings bertipe yang dikelola Rust. Sisanya disimpan di `extra`.
/// rename_all camelCase agar blob identik dengan konvensi legacy (passwordHash, requireLogin, ...).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Settings {
    /// Password dashboard legacy: bcrypt hash di key `password` (kompatibel DB lama).
    /// Hash Argon2id baru disimpan server di key extra `passwordHash` dan diverifikasi lebih dulu.
    #[serde(rename = "password")]
    pub password_hash: String,
    #[serde(default = "default_true")]
    pub require_login: bool,
    #[serde(default = "default_true", rename = "requireApiKey")]
    pub require_api_key: bool,
    #[serde(default)]
    pub mitm_enabled: bool,
    #[serde(default = "default_mitm_port")]
    pub mitm_port: u16,
    #[serde(default)]
    pub tunnel_enabled: bool,
    #[serde(rename = "rtkEnabled")]
    pub token_saver_enabled: bool,
    #[serde(default = "default_token_saver_mode")]
    pub token_saver_mode: String,
    #[serde(default)]
    pub semantic_cache_enabled: bool,
    #[serde(default = "default_cors_origins")]
    pub cors_origins: String,
    #[serde(default = "default_auth_mode", rename = "authMode")]
    pub auth_mode: String,
    /// Semua key lain dari blob legacy, agar tidak hilang saat disimpan ulang.
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

fn default_true() -> bool {
    true
}

fn default_auth_mode() -> String {
    "password".into()
}

fn default_mitm_port() -> u16 {
    443
}

fn default_token_saver_mode() -> String {
    "balanced".into()
}

fn default_cors_origins() -> String {
    "*".into()
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            password_hash: String::new(),
            require_login: true,
            require_api_key: true,
            mitm_enabled: false,
            mitm_port: 443,
            tunnel_enabled: false,
            // Legacy default rtkEnabled=true (token saver aktif secara default).
            token_saver_enabled: true,
            token_saver_mode: "balanced".into(),
            semantic_cache_enabled: false,
            cors_origins: "*".into(),
            auth_mode: "password".into(),
            extra: Map::new(),
        }
    }
}

impl Settings {
    /// Parse dari blob JSON DB. Blob kosong/"{}" menghasilkan default.
    pub fn from_blob(blob: &str) -> Self {
        if blob.trim().is_empty() {
            return Self::default();
        }
        serde_json::from_str(blob).unwrap_or_default()
    }

    /// Serialisasi balik ke blob JSON untuk disimpan ke DB (termasuk key extra).
    pub fn to_blob(&self) -> String {
        serde_json::to_string(self).unwrap_or_else(|_| "{}".into())
    }

    /// Hash password efektif (field legacy `password`, bcrypt).
    pub fn effective_password_hash(&self) -> &str {
        &self.password_hash
    }

    /// Hash Argon2id bila server Rust pernah menyimpannya di extra `passwordHash`.
    pub fn argon2_hash(&self) -> Option<&str> {
        self.extra
            .get("passwordHash")
            .and_then(|v| v.as_str())
            .filter(|s| s.starts_with("$argon2"))
    }

    /// Ambil key arbitrer dari settings (termasuk key bertipe sebagai Value).
    pub fn get(&self, key: &str) -> Option<Value> {
        if let Some(v) = self.extra.get(key) {
            return Some(v.clone());
        }
        let blob = serde_json::to_value(self).ok()?;
        blob.get(key).cloned()
    }

    /// Set key arbitrer; key bertipe tetap ditulis ke field bertipe via re-parse.
    pub fn set(&mut self, key: &str, value: Value) {
        let mut blob = serde_json::to_value(&*self).unwrap_or(Value::Object(Map::new()));
        if let Value::Object(ref mut map) = blob {
            map.insert(key.to_string(), value);
        }
        if let Ok(parsed) = serde_json::from_value::<Settings>(blob) {
            *self = parsed;
        }
    }

    /// Value untuk respons API: settings publik tanpa hash password.
    pub fn to_public_json(&self) -> Value {
        let mut v = serde_json::to_value(self).unwrap_or(Value::Object(Map::new()));
        if let Value::Object(ref mut map) = v {
            map.remove("password");
            map.remove("passwordHash");
            map.remove("mitmSudoEncrypted");
            map.insert(
                "passwordSet".into(),
                Value::Bool(!self.effective_password_hash().is_empty()),
            );
        }
        v
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_preserves_unknown_key() {
        let s = Settings::from_blob(r#"{"requireLogin":false,"futureKey":42}"#);
        // requireLogin (camelCase legacy) tidak sama dengan require_login -> harus ada di extra, tidak crash.
        let blob = s.to_blob();
        assert!(blob.contains("futureKey"));
    }

    #[test]
    fn defaults_require_login() {
        let s = Settings::from_blob("{}");
        assert!(s.require_login);
        assert!(s.require_api_key);
        assert!(s.token_saver_enabled);
        assert_eq!(s.mitm_port, 443);
        assert_eq!(s.auth_mode, "password");
    }

    #[test]
    fn legacy_password_key_parsed() {
        let s = Settings::from_blob(r#"{"password":"$2b$10$abc","requireApiKey":false}"#);
        assert_eq!(s.effective_password_hash(), "$2b$10$abc");
        assert!(!s.require_api_key);
        assert!(s.to_blob().contains("\"password\""));
        assert!(!s.to_public_json().to_string().contains("$2b$"));
    }
}
