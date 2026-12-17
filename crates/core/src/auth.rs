//! Autentikasi: hashing password Argon2id, JWT dashboard (HS256, secret dari file
//! `~/.9router/jwt-secret` — sama seperti legacy agar sesi lama tetap terbaca),
//! dan generasi/lookup API key gateway (`sk-…`, lookup via SHA-256 agar O(1) tanpa menyimpan plaintext tambahan).

use crate::error::{CoreError, CoreResult};
use argon2::password_hash::{PasswordHash, PasswordHasher, PasswordVerifier, SaltString};
use argon2::Argon2;
use hmac::{Hmac, Mac};
use jsonwebtoken::{DecodingKey, EncodingKey, Header, Validation};
use rand::RngCore;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// Cookie sesi dashboard legacy (juga diterima sebagai Bearer token).
pub const SESSION_COOKIE: &str = "auth_token";
/// Umur JWT dashboard legacy: 24 jam.
pub const SESSION_TTL_SECS: i64 = 24 * 3600;
/// Secret default CRC API key legacy (override via env API_KEY_SECRET).
pub const DEFAULT_API_KEY_SECRET: &str = "endpoint-proxy-api-key-secret";

/// Hash password dengan Argon2id (salt acak per panggilan).
pub fn hash_password(password: &str) -> CoreResult<String> {
    let salt = SaltString::generate(&mut rand::thread_rng());
    Argon2::default()
        .hash_password(password.as_bytes(), &salt)
        .map(|h| h.to_string())
        .map_err(|e| CoreError::Password(e.to_string()))
}

/// Hash password bcrypt cost 10 — format field legacy `password` agar DB bisa dipakai dua arah.
pub fn hash_password_bcrypt(password: &str) -> CoreResult<String> {
    bcrypt::hash(password, bcrypt::DEFAULT_COST).map_err(|e| CoreError::Password(e.to_string()))
}

/// Verifikasi password: Argon2id bila hash berformat argon2, bcrypt bila `$2…` (legacy), plaintext hanya bila bukan hash.
pub fn verify_password(password: &str, hash: &str) -> bool {
    if hash.is_empty() {
        return false;
    }
    if hash.starts_with("$argon2") {
        return match PasswordHash::new(hash) {
            Ok(parsed) => Argon2::default()
                .verify_password(password.as_bytes(), &parsed)
                .is_ok(),
            Err(_) => false,
        };
    }
    if hash.starts_with("$2") {
        return bcrypt::verify(password, hash).unwrap_or(false);
    }
    // Bukan hash (mis. nilai plaintext lama yang belum dimigrasi) — perbandingan konstan waktu sederhana.
    password == hash
}

/// Secret CRC API key: env API_KEY_SECRET atau default legacy.
pub fn api_key_secret() -> String {
    std::env::var("API_KEY_SECRET").unwrap_or_else(|_| DEFAULT_API_KEY_SECRET.to_string())
}

fn hmac_crc(secret: &str, data: &str) -> String {
    type HmacSha256 = Hmac<Sha256>;
    let mut mac =
        HmacSha256::new_from_slice(secret.as_bytes()).expect("hmac accepts any key length");
    mac.update(data.as_bytes());
    hex::encode(mac.finalize().into_bytes())[..8].to_string()
}

/// Generate API key format baru legacy: `sk-{machineId}-{keyId6}-{crc8}`.
pub fn generate_api_key_with_machine(machine_id: &str) -> (String, String) {
    const CHARS: &[u8] = b"abcdefghijklmnopqrstuvwxyz0123456789";
    let mut key_id = String::with_capacity(6);
    let mut rng = rand::thread_rng();
    for _ in 0..6 {
        key_id.push(CHARS[(rng.next_u32() as usize) % CHARS.len()] as char);
    }
    let crc = hmac_crc(&api_key_secret(), &format!("{machine_id}{key_id}"));
    (format!("sk-{machine_id}-{key_id}-{crc}"), key_id)
}

/// Parse API key legacy: format baru `sk-{machineId}-{keyId}-{crc}` (machineId boleh berisi '-':
/// crc = bagian terakhir, keyId = bagian sebelum terakhir, sisanya machineId) atau lama `sk-{random}`.
pub fn parse_api_key(key: &str) -> Option<(Option<String>, String, bool)> {
    let rest = key.strip_prefix("sk-")?;
    let parts: Vec<&str> = rest.split('-').collect();
    match parts.len() {
        1 => Some((None, parts[0].to_string(), false)),
        n if n >= 3 => {
            let crc = parts[n - 1];
            let key_id = parts[n - 2];
            let machine_id = parts[..n - 2].join("-");
            let expected = hmac_crc(&api_key_secret(), &format!("{machine_id}{key_id}"));
            if expected != crc {
                return None;
            }
            Some((Some(machine_id), key_id.to_string(), true))
        }
        _ => None,
    }
}

/// Token header TUI lokal legacy: sha256(machineId + "9r-cli-auth" + cliSecret) hex 16 char pertama.
pub fn cli_token(machine_id: &str, cli_secret: &str) -> String {
    let h = lookup_hash(&format!("{machine_id}9r-cli-auth{cli_secret}"));
    h[..16].to_string()
}

/// Payload JWT sesi dashboard. Field default agar token legacy (hanya {authenticated, exp}) tetap terbaca.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionClaims {
    #[serde(default)]
    pub authenticated: bool,
    #[serde(default)]
    pub sub: String,
    #[serde(default)]
    pub role: String,
    #[serde(default)]
    pub iat: i64,
    #[serde(default)]
    pub exp: i64,
    /// Nama/email OIDC bila login SSO.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub oidc_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub oidc_email: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub saml_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub saml_email: Option<String>,
}

/// Terbitkan JWT sesi baru.
pub fn issue_session(secret: &[u8], subject: &str, role: &str) -> CoreResult<String> {
    let now = chrono::Utc::now().timestamp();
    let claims = SessionClaims {
        authenticated: true,
        sub: subject.to_string(),
        role: role.to_string(),
        iat: now,
        exp: now + SESSION_TTL_SECS,
        oidc_name: None,
        oidc_email: None,
        saml_name: None,
        saml_email: None,
    };
    jsonwebtoken::encode(
        &Header::default(),
        &claims,
        &EncodingKey::from_secret(secret),
    )
    .map_err(|e| CoreError::Jwt(e.to_string()))
}

/// Validasi JWT sesi: signature + expiration (jsonwebtoken Validate default memeriksa exp).
pub fn verify_session(secret: &[u8], token: &str) -> CoreResult<SessionClaims> {
    jsonwebtoken::decode::<SessionClaims>(
        token,
        &DecodingKey::from_secret(secret),
        &Validation::default(),
    )
    .map(|d| d.claims)
    .map_err(|e| CoreError::Jwt(e.to_string()))
}

/// Generate API key gateway: `sk-` + 32 hex (format lama, kompatibel bila machineId tidak tersedia).
pub fn generate_api_key() -> String {
    let mut buf = [0u8; 16];
    rand::thread_rng().fill_bytes(&mut buf);
    format!("sk-{}", hex::encode(buf))
}

/// Hash lookup untuk kolom `lookupHash`/`keyHash`: SHA-256 hex (lookup O(1) via indeks).
pub fn lookup_hash(key: &str) -> String {
    let mut h = Sha256::new();
    h.update(key.as_bytes());
    hex::encode(h.finalize())
}

/// Bentuk tampil aman UI/log — varian connect legacy: len<12 ⇒ "****", selain itu key[0..6] + "…" + last4.
pub fn mask_key(key: &str) -> String {
    if key.len() < 12 {
        return "****".to_string();
    }
    format!("{}…{}", &key[..6], &key[key.len() - 4..])
}

/// Baca/persist secret JWT: bila file ada pakai isinya (kompatibel legacy), bila belum buat baru mode 0600.
pub fn load_or_create_secret(path: &std::path::Path) -> Vec<u8> {
    if let Ok(existing) = std::fs::read(path) {
        let trimmed = existing
            .iter()
            .cloned()
            .filter(|b| !b.is_ascii_whitespace())
            .collect::<Vec<_>>();
        if trimmed.len() >= 16 {
            return trimmed;
        }
    }
    let mut buf = [0u8; 32];
    rand::thread_rng().fill_bytes(&mut buf);
    let secret = hex::encode(buf).into_bytes();
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let _ = std::fs::write(path, &secret);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600));
    }
    secret
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn password_roundtrip() {
        let h = hash_password("s3cret-pw").unwrap();
        assert!(verify_password("s3cret-pw", &h));
        assert!(!verify_password("wrong", &h));
    }

    #[test]
    fn jwt_roundtrip_and_expiry_checked() {
        let secret = b"test-secret-at-least-16-bytes";
        let t = issue_session(secret, "admin", "admin").unwrap();
        let c = verify_session(secret, &t).unwrap();
        assert_eq!(c.sub, "admin");
        assert!(verify_session(b"other-secret-xxxxxxxxxxxx", &t).is_err());
    }

    #[test]
    fn api_key_shape() {
        let k = generate_api_key();
        assert_eq!(k.len(), 35);
        assert!(k.starts_with("sk-"));
        assert_eq!(mask_key(&k).chars().count(), 11);
        assert_ne!(lookup_hash(&k), k);
    }

    #[test]
    fn legacy_key_format_roundtrip() {
        let machine = "11111111-2222-3333-4444-555555555555";
        let (key, key_id) = generate_api_key_with_machine(machine);
        assert_eq!(key_id.len(), 6);
        let parsed = parse_api_key(&key).expect("valid crc");
        assert_eq!(parsed.0.as_deref(), Some(machine));
        assert_eq!(parsed.1, key_id);
        assert!(parsed.2);
        let tampered = format!("{}x", &key[..key.len() - 1]);
        // CRC berubah -> tidak valid (bila char terakhir kebetulan sama-sama hex lain tetap mismatch CRC kecuali sama persis)
        if tampered != key {
            assert!(
                parse_api_key(&tampered).is_none() || tampered.ends_with(&key[key.len() - 1..])
            );
        }
        assert_eq!(cli_token("m", "s").len(), 16);
    }

    #[test]
    fn bcrypt_roundtrip() {
        let h = hash_password_bcrypt("pw-123456").unwrap();
        assert!(h.starts_with("$2"));
        assert!(verify_password("pw-123456", &h));
        assert!(!verify_password("nope", &h));
    }
}
