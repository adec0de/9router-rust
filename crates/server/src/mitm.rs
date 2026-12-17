//! MITM proxy (porting perilaku src/mitm/server.js legacy yang ter-bundle):
//! CA internal di <DATA_DIR>/mitm/rootCA.{crt,key}, sertifikat daun per-host via SNI,
//! entri /etc/hosts untuk host tool AI, intercept hanya path chat-shape lalu diteruskan ke
//! gateway lokal (/v1/chat/completions), sisanya passthrough TLS transparan ke upstream asli.
//! Cursor saat ini dikembalikan 501 sama seperti legacy. Kiro: passthrough + log (eventstream Amazon
//! tidak dire-encode di build ini — lihat docs/FEATURE_INVENTORY.md).

use crate::config::AppConfig;
use crate::state::AppState;
use anyhow::{Context, Result};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::io::Write;
use std::path::PathBuf;
use std::sync::Arc;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

const MARKER: &str = "# 9router-mitm";

/// Host target AI yang disadap (host, tool, pola path chat).
pub fn tool_hosts() -> Vec<Value> {
    TOOL_HOSTS
        .iter()
        .map(|(host, tool, patterns)| json!({"host": host, "tool": tool, "patterns": patterns}))
        .collect()
}

const TOOL_HOSTS: &[(&str, &str, &[&str])] = &[
    (
        "daily-cloudcode-pa.googleapis.com",
        "antigravity",
        &[":generateContent", ":streamGenerateContent"],
    ),
    (
        "cloudcode-pa.googleapis.com",
        "antigravity",
        &[":generateContent", ":streamGenerateContent"],
    ),
    (
        "api.individual.githubcopilot.com",
        "copilot",
        &["/chat/completions", "/v1/messages", "/responses"],
    ),
    (
        "q.us-east-1.amazonaws.com",
        "kiro",
        &["generateAssistantResponse"],
    ),
    (
        "codewhisperer.us-east-1.amazonaws.com",
        "kiro",
        &["generateAssistantResponse"],
    ),
    (
        "runtime.us-east-1.kiro.dev",
        "kiro",
        &["generateAssistantResponse"],
    ),
    (
        "api2.cursor.sh",
        "cursor",
        &["/BidiAppend", "/RunSSE", "/RunPoll", "/Run"],
    ),
];

fn tool_for_host(host: &str) -> Option<(&'static str, &'static [&'static str])> {
    TOOL_HOSTS
        .iter()
        .find(|(h, _, _)| *h == host)
        .map(|(_, t, p)| (*t, *p))
}

pub fn ca_cert_path(cfg: &AppConfig) -> PathBuf {
    cfg.mitm_dir().join("rootCA.crt")
}

fn ca_key_path(cfg: &AppConfig) -> PathBuf {
    cfg.mitm_dir().join("rootCA.key")
}

// ---------- CA & leaf certs (rcgen) ----------

struct MitmCa {
    cert_der: Vec<u8>,
    /// Objek issuer untuk `signed_by` (DN sama dengan CA tersimpan; dibangun ulang dari key).
    issuer_cert: rcgen::Certificate,
    issuer_key: rcgen::KeyPair,
    leaf_cache: std::sync::Mutex<HashMap<String, Arc<rustls::sign::CertifiedKey>>>,
}

impl MitmCa {
    fn load_or_create(cfg: &AppConfig) -> Result<Arc<Self>> {
        let dir = cfg.mitm_dir();
        std::fs::create_dir_all(&dir)?;
        let cert_path = ca_cert_path(cfg);
        let key_path = ca_key_path(cfg);
        let (cert_pem, key_pem) = if cert_path.exists() && key_path.exists() {
            (
                std::fs::read_to_string(&cert_path).context("read rootCA.crt")?,
                std::fs::read_to_string(&key_path).context("read rootCA.key")?,
            )
        } else {
            let mut params = rcgen::CertificateParams::new(vec![]).context("ca params")?;
            params.is_ca = rcgen::IsCa::Ca(rcgen::BasicConstraints::Unconstrained);
            let mut dn = rcgen::DistinguishedName::new();
            dn.push(rcgen::DnType::CommonName, "9Router MITM CA");
            params.distinguished_name = dn;
            params.key_usages = vec![
                rcgen::KeyUsagePurpose::DigitalSignature,
                rcgen::KeyUsagePurpose::KeyCertSign,
                rcgen::KeyUsagePurpose::CrlSign,
            ];
            params.not_before = time::OffsetDateTime::from_unix_timestamp(1_700_000_000)
                .unwrap_or_else(|_| time::OffsetDateTime::now_utc());
            params.not_after =
                time::OffsetDateTime::from_unix_timestamp(1_700_000_000 + 3650 * 86400)
                    .unwrap_or_else(|_| time::OffsetDateTime::now_utc());
            let issuer_key = rcgen::KeyPair::generate_for(&rcgen::PKCS_ECDSA_P256_SHA256)
                .context("generate CA key")?;
            let cert = params
                .self_signed(&issuer_key)
                .context("generate CA cert")?;
            let cert_pem = cert.pem();
            let key_pem = issuer_key.serialize_pem();
            std::fs::write(&cert_path, &cert_pem)?;
            std::fs::write(&key_path, &key_pem)?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = std::fs::set_permissions(&key_path, std::fs::Permissions::from_mode(0o600));
            }
            (cert_pem, key_pem)
        };
        let issuer_key = rcgen::KeyPair::from_pem(&key_pem).context("parse CA key")?;
        // Rekonstruksi objek issuer (DN sama) untuk signed_by; DER rantai tetap dari file tersimpan.
        let mut issuer_params = rcgen::CertificateParams::new(vec![]).context("issuer params")?;
        issuer_params.is_ca = rcgen::IsCa::Ca(rcgen::BasicConstraints::Unconstrained);
        let mut dn = rcgen::DistinguishedName::new();
        dn.push(rcgen::DnType::CommonName, "9Router MITM CA");
        issuer_params.distinguished_name = dn;
        let issuer_cert = issuer_params
            .self_signed(&issuer_key)
            .context("rebuild issuer cert")?;
        let cert_der = pem_to_der(&cert_pem).context("CA cert PEM decode")?;
        Ok(Arc::new(MitmCa {
            cert_der,
            issuer_cert,
            issuer_key,
            leaf_cache: std::sync::Mutex::new(HashMap::new()),
        }))
    }

    fn certified_key_for(&self, host: &str) -> Option<Arc<rustls::sign::CertifiedKey>> {
        let mut cache = self.leaf_cache.lock().ok()?;
        if let Some(k) = cache.get(host) {
            return Some(k.clone());
        }
        let leaf_key = rcgen::KeyPair::generate_for(&rcgen::PKCS_ECDSA_P256_SHA256).ok()?;
        let mut params = rcgen::CertificateParams::new(vec![host.to_string()]).ok()?;
        let mut dn = rcgen::DistinguishedName::new();
        dn.push(rcgen::DnType::CommonName, host);
        params.distinguished_name = dn;
        params.not_after =
            time::OffsetDateTime::from_unix_timestamp(chrono::Utc::now().timestamp() + 825 * 86400)
                .ok()?;
        let leaf = params
            .signed_by(&leaf_key, &self.issuer_cert, &self.issuer_key)
            .ok()?;
        let cert_der = leaf.der().to_vec();
        let key_der = leaf_key.serialize_der();
        let signing = rustls::crypto::ring::sign::any_supported_type(
            &rustls::pki_types::PrivateKeyDer::Pkcs8(key_der.into()),
        )
        .ok()?;
        let certified = Arc::new(rustls::sign::CertifiedKey {
            cert: vec![
                rustls::pki_types::CertificateDer::from(cert_der),
                rustls::pki_types::CertificateDer::from(self.cert_der.clone()),
            ],
            key: signing,
            ocsp: None,
        });
        cache.insert(host.to_string(), certified.clone());
        Some(certified)
    }
}

fn pem_to_der(pem: &str) -> Result<Vec<u8>> {
    use base64::Engine;
    let mut b64 = String::new();
    for line in pem.lines() {
        if line.starts_with("-----") {
            continue;
        }
        b64.push_str(line.trim());
    }
    Ok(base64::engine::general_purpose::STANDARD.decode(b64)?)
}

// Resolver SNI: client_hello.server_name() -> sertifikat daun bertanda CA.
struct SniResolver {
    ca: Arc<MitmCa>,
}

impl std::fmt::Debug for SniResolver {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SniResolver").finish_non_exhaustive()
    }
}

impl rustls::server::ResolvesServerCert for SniResolver {
    fn resolve(
        &self,
        hello: rustls::server::ClientHello<'_>,
    ) -> Option<Arc<rustls::sign::CertifiedKey>> {
        let host = hello.server_name()?.to_string();
        self.ca.certified_key_for(&host)
    }
}

#[allow(deprecated)] // ring dipilih sadar: aws-lc-rs butuh cmake; cukup untuk MITM lokal.
fn server_config(ca: Arc<MitmCa>) -> Arc<rustls::ServerConfig> {
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let mut cfg = rustls::ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .expect("ring provider offers TLS versions")
        .with_no_client_auth()
        .with_cert_resolver(Arc::new(SniResolver { ca }));
    cfg.alpn_protocols = vec![b"http/1.1".to_vec()];
    Arc::new(cfg)
}

#[allow(deprecated)] // ring dipilih sadar (lihat server_config).
fn client_config() -> Arc<rustls::ClientConfig> {
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let mut roots = rustls::RootCertStore::empty();
    // Root CA sistem (Mozilla bundle via OS) — sama sumber kepercayaan dengan reqwest di proses ini.
    let native = rustls_native_certs::load_native_certs();
    let _ = roots.add_parsable_certificates(native.certs.iter().cloned());
    let cfg = rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .expect("ring provider offers TLS versions")
        .with_root_certificates(roots)
        .with_no_client_auth();
    Arc::new(cfg)
}

// ---------- Hosts file ----------

fn hosts_path() -> PathBuf {
    if cfg!(windows) {
        let system_root = std::env::var("SystemRoot").unwrap_or_else(|_| "C:\\Windows".into());
        PathBuf::from(system_root)
            .join("System32")
            .join("drivers")
            .join("etc")
            .join("hosts")
    } else {
        PathBuf::from("/etc/hosts")
    }
}

async fn run_hosts_write(content: String) -> Result<()> {
    let path = hosts_path();
    // Coba tulis langsung dulu (root / file writable).
    if let Ok(mut f) = std::fs::OpenOptions::new().write(true).open(&path) {
        use std::io::Write as _;
        f.set_len(0).ok();
        f.write_all(content.as_bytes())?;
        return Ok(());
    }
    // sudo tanpa password bila kredensial sudo ter-cache.
    let tmp = std::env::temp_dir().join("9router-hosts.tmp");
    std::fs::write(&tmp, &content)?;
    let direct = std::process::Command::new("sudo")
        .args(["-n", "tee", path.to_str().unwrap_or("/etc/hosts")])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::null())
        .spawn();
    match direct {
        Ok(mut child) => {
            if let Some(stdin) = child.stdin.as_mut() {
                let _ = stdin.write_all(content.as_bytes());
            }
            let st = child.wait().context("sudo tee")?;
            if st.success() {
                return Ok(());
            }
        }
        Err(e) => return Err(e).context("sudo tee spawn"),
    }
    // sudo -S dengan password dari env sesi (tidak disimpan).
    if let Ok(pw) = std::env::var("NINE_ROUTER_MITM_SUDO") {
        if !pw.is_empty() {
            let mut child = std::process::Command::new("sudo")
                .args(["-S", "tee", path.to_str().unwrap_or("/etc/hosts")])
                .stdin(std::process::Stdio::piped())
                .stdout(std::process::Stdio::null())
                .spawn()
                .context("sudo -S spawn")?;
            if let Some(stdin) = child.stdin.as_mut() {
                let _ = writeln!(stdin, "{pw}");
                let _ = stdin.write_all(content.as_bytes());
            }
            let st = child.wait().context("sudo -S wait")?;
            if st.success() {
                return Ok(());
            }
        }
    }
    Err(anyhow::anyhow!("cannot write hosts file (not writable and sudo unavailable; provide sudoPassword in the MITM enable request)"))
}

async fn add_hosts_entries() -> Result<()> {
    let path = hosts_path();
    let current = std::fs::read_to_string(&path).unwrap_or_default();
    let mut lines: Vec<String> = current.lines().map(|s| s.to_string()).collect();
    for (host, _, _) in TOOL_HOSTS {
        if !lines.iter().any(|l| l.contains(host)) {
            lines.push(format!("127.0.0.1 {host} {MARKER}"));
        }
    }
    run_hosts_write(lines.join("\n") + "\n").await
}

async fn remove_hosts_entries() -> Result<()> {
    let path = hosts_path();
    let current = std::fs::read_to_string(&path).unwrap_or_default();
    let kept: Vec<String> = current
        .lines()
        .filter(|l| !l.contains(MARKER))
        .map(|s| s.to_string())
        .collect();
    run_hosts_write(kept.join("\n") + "\n").await
}

pub async fn hosts_status() -> Vec<Value> {
    let content = std::fs::read_to_string(hosts_path()).unwrap_or_default();
    TOOL_HOSTS
        .iter()
        .map(|(host, tool, _)| json!({"host": host, "tool": tool, "present": content.contains(host)}))
        .collect()
}

// ---------- HTTP parsing manual (keep-alive loop) ----------

struct ParsedRequest {
    method: String,
    target: String,
    version: String,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

impl ParsedRequest {
    fn header(&self, name: &str) -> Option<String> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.clone())
    }
    fn path(&self) -> &str {
        self.target.split('?').next().unwrap_or(&self.target)
    }
}

/// Baca satu request HTTP/1.1 dari stream ter-TLS. Mengembalikan None pada EOF bersih.
async fn read_request<S>(stream: &mut S) -> Option<ParsedRequest>
where
    S: tokio::io::AsyncRead + Unpin,
{
    // Baca sampai CRLFCRLF (maks 64KB header).
    let mut buf: Vec<u8> = Vec::with_capacity(8192);
    let mut tmp = [0u8; 4096];
    loop {
        if let Some(_pos) = find_subslice(&buf, b"\r\n\r\n") {
            break;
        }
        if buf.len() > 65_536 {
            return None;
        }
        match stream.read(&mut tmp).await {
            Ok(0) => return None,
            Ok(n) => buf.extend_from_slice(&tmp[..n]),
            Err(_) => return None,
        }
    }
    let head_end = find_subslice(&buf, b"\r\n\r\n")? + 4;
    let head_text = String::from_utf8_lossy(&buf[..head_end]).to_string();
    let mut lines = head_text.lines();
    let first = lines.next()?;
    let mut parts = first.split_whitespace();
    let method = parts.next()?.to_string();
    let target = parts.next()?.to_string();
    let version = parts.next().unwrap_or("HTTP/1.1").to_string();
    let mut headers: Vec<(String, String)> = Vec::new();
    for line in lines {
        if let Some((k, v)) = line.split_once(':') {
            headers.push((k.trim().to_string(), v.trim().to_string()));
        }
    }
    let mut body: Vec<u8> = buf[head_end..].to_vec();
    let get_header = |name: &str| {
        headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.clone())
    };
    if let Some(te) = get_header("transfer-encoding") {
        if te.to_ascii_lowercase().contains("chunked") {
            // Dekode chunked dari body + stream tambahan.
            loop {
                match try_decode_chunked(&body) {
                    Some((decoded, consumed)) => {
                        let rest = body[consumed..].to_vec();
                        body = decoded;
                        // Sisa byte setelah chunk terakhir tidak lazim; abaikan (keep-alive berikutnya mulai bersih).
                        let _ = rest;
                        break;
                    }
                    None => match stream.read(&mut tmp).await {
                        Ok(0) | Err(_) => break,
                        Ok(n) => body.extend_from_slice(&tmp[..n]),
                    },
                }
            }
        }
    } else if let Some(len) = get_header("content-length").and_then(|v| v.parse::<usize>().ok()) {
        while body.len() < len {
            match stream.read(&mut tmp).await {
                Ok(0) | Err(_) => break,
                Ok(n) => body.extend_from_slice(&tmp[..n]),
            }
        }
        body.truncate(len);
    }
    Some(ParsedRequest {
        method,
        target,
        version,
        headers,
        body,
    })
}

fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|w| w == needle)
}

fn try_decode_chunked(data: &[u8]) -> Option<(Vec<u8>, usize)> {
    let mut out: Vec<u8> = Vec::new();
    let mut pos = 0usize;
    loop {
        let line_end = find_subslice(&data[pos..], b"\r\n")? + pos;
        let size_str = String::from_utf8_lossy(&data[pos..line_end])
            .trim()
            .to_string();
        let size =
            usize::from_str_radix(size_str.split(';').next().unwrap_or("0").trim(), 16).ok()?;
        pos = line_end + 2;
        if size == 0 {
            // Trailer berakhir dengan CRLF kosong.
            if data.len() >= pos + 2 {
                pos += 2;
            }
            return Some((out, pos));
        }
        if data.len() < pos + size + 2 {
            return None;
        }
        out.extend_from_slice(&data[pos..pos + size]);
        pos += size + 2;
    }
}

async fn write_response<S>(
    stream: &mut S,
    status: u16,
    content_type: &str,
    body: &[u8],
    keep_alive: bool,
) where
    S: tokio::io::AsyncWrite + Unpin,
{
    let reason = http_reason(status);
    let mut head = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\n",
        body.len()
    );
    if keep_alive {
        head.push_str("Connection: keep-alive\r\n");
    } else {
        head.push_str("Connection: close\r\n");
    }
    head.push_str("\r\n");
    let _ = stream.write_all(head.as_bytes()).await;
    let _ = stream.write_all(body).await;
    let _ = stream.flush().await;
}

fn http_reason(status: u16) -> &'static str {
    match status {
        200 => "OK",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        429 => "Too Many Requests",
        500 => "Internal Server Error",
        501 => "Not Implemented",
        502 => "Bad Gateway",
        _ => "OK",
    }
}

fn is_chat(tool: &str, patterns: &[&str], path: &str) -> bool {
    match tool {
        "antigravity" => {
            path.contains(":generateContent") || path.contains(":streamGenerateContent")
        }
        "copilot" => patterns.iter().any(|p| path.ends_with(p)),
        "cursor" => patterns.iter().any(|p| path.contains(p)),
        "kiro" => path.contains("generateAssistantResponse"),
        _ => false,
    }
}

/// Peta alias model MITM: kv mitmAlias (scope tool / "all") didahulukan, lalu sinonim bawaan antigravity.
async fn mitm_alias(state: &AppState, tool: &str, model: &str) -> String {
    for scope in [tool, "all", "antigravity"] {
        if let Ok(Some(map)) = crate::db::kv_get(&state.pool, "mitmAlias", scope).await {
            if let Some(alias) = map.get(model).and_then(|v| v.as_str()) {
                return alias.to_string();
            }
        }
    }
    if tool == "antigravity" {
        let lower = model.to_ascii_lowercase();
        for (pat, mapped) in antigravity_synonyms() {
            if pat == "gemini-default" && lower == pat {
                return mapped.to_string();
            }
            if lower.contains(pat) {
                return mapped.to_string();
            }
        }
        if lower.starts_with("tab") {
            return model.to_string();
        }
    }
    model.to_string()
}

fn antigravity_synonyms() -> Vec<(&'static str, &'static str)> {
    vec![
        ("gemini-default", "gemini-3.8-flash-medium"),
        ("flash", "gemini-3.8-flash-medium"),
        ("pro-agent", "gemini-pro-agent"),
        ("opus", "claude-opus-4.5"),
        ("sonnet", "claude-sonnet-4.5"),
        ("gpt-oss", "gpt-oss-120b-medium"),
    ]
}

/// Kirim payload kanonis ke gateway lokal dan kembalikan (status, content-type, bytes terkumpul).
/// Untuk streaming, body dikumpulkan penuh lalu ditulis sekali — kompatibel klien yang membaca sampai EOF per event
/// tetap berjalan, meski latensi token pertama lebih tinggi dibanding piping murni.
async fn call_gateway_chat(
    state: &AppState,
    canonical: &Value,
    want_stream: bool,
) -> (u16, Vec<u8>) {
    let url = format!("http://127.0.0.1:{}/v1/chat/completions", state.cfg.port);
    let api_key = first_active_key(state).await.unwrap_or_default();
    let mut req = state.http.post(&url).json(canonical);
    if !api_key.is_empty() {
        req = req.bearer_auth(&api_key);
    }
    // Paksa non-stream untuk menyederhanakan transkode balik; streaming di sisi klien MITM
    // tetap berupa satu respons JSON (tool membaca konten akhir).
    let _ = want_stream;
    match req
        .timeout(std::time::Duration::from_secs(600))
        .send()
        .await
    {
        Ok(r) => {
            let status = r.status().as_u16();
            let bytes = r.bytes().await.unwrap_or_default().to_vec();
            (status, bytes)
        }
        Err(e) => (
            502,
            json!({"error": {"message": format!("mitm gateway call failed: {e}")}})
                .to_string()
                .into_bytes(),
        ),
    }
}

async fn first_active_key(state: &AppState) -> Option<String> {
    let row: Option<crate::db::ApiKeyRow> =
        sqlx::query_as("SELECT * FROM apiKeys WHERE isActive=1 ORDER BY createdAt ASC LIMIT 1")
            .fetch_optional(&state.pool)
            .await
            .unwrap_or(None);
    row.map(|r| r.key)
}

/// Tangani satu koneksi ter-TLS: loop request keep-alive.
async fn handle_tls_conn<S>(state: AppState, mut stream: S, host_fallback: String)
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send + 'static,
{
    loop {
        let Some(req) = read_request(&mut stream).await else {
            break;
        };
        let keep_alive = !req
            .header("connection")
            .map(|v| v.to_ascii_lowercase().contains("close"))
            .unwrap_or(false);
        let host = req.header("host").unwrap_or_else(|| host_fallback.clone());
        let host_name = host.split(':').next().unwrap_or("").to_string();
        let path = req.path().to_string();

        if req.header("x-request-source").as_deref() == Some("local") {
            // Bypass ala legacy: jangan sadap request lokal.
            if !passthrough(&state, &mut stream, &req, &host_name).await {
                break;
            }
            if !keep_alive {
                break;
            }
            continue;
        }

        if path == "/_mitm_health" {
            let body = json!({"ok": true, "pid": std::process::id()}).to_string();
            write_response(
                &mut stream,
                200,
                "application/json",
                body.as_bytes(),
                keep_alive,
            )
            .await;
            if !keep_alive {
                break;
            }
            continue;
        }

        let Some((tool, patterns)) = tool_for_host(&host_name) else {
            if !passthrough(&state, &mut stream, &req, &host_name).await {
                break;
            }
            if !keep_alive {
                break;
            }
            continue;
        };

        if tool == "cursor" && is_chat(tool, patterns, &path) {
            let body = json!({"error": {"message": "Cursor MITM support is coming soon.", "code": "not_implemented"}}).to_string();
            write_response(
                &mut stream,
                501,
                "application/json",
                body.as_bytes(),
                keep_alive,
            )
            .await;
            if !keep_alive {
                break;
            }
            continue;
        }

        if !is_chat(tool, patterns, &path) {
            if !passthrough(&state, &mut stream, &req, &host_name).await {
                break;
            }
            if !keep_alive {
                break;
            }
            continue;
        }

        // ---- Intercept ----
        let upstream_json: Value = serde_json::from_slice(&req.body).unwrap_or(json!({}));
        let (canonical, back_format) = match tool {
            "antigravity" => {
                let model_raw = upstream_json
                    .get("model")
                    .and_then(|v| v.as_str())
                    .unwrap_or("gemini-3.8-flash-medium")
                    .to_string();
                let model = mitm_alias(&state, tool, &model_raw).await;
                (
                    crate::gateway::gemini_request_to_canonical(&upstream_json, &model),
                    "gemini",
                )
            }
            "copilot" => {
                if path.ends_with("/v1/messages") {
                    let canon =
                        nine_router_core::translate::anthropic_request_to_openai(&upstream_json)
                            .unwrap_or(json!({}));
                    let model_raw = canon
                        .get("model")
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .to_string();
                    let model = mitm_alias(&state, tool, &model_raw).await;
                    let mut c = canon;
                    c["model"] = json!(model);
                    (c, "anthropic")
                } else if path.ends_with("/responses") {
                    let canon = crate::gateway::responses_request_to_canonical(&upstream_json);
                    let model_raw = canon
                        .get("model")
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .to_string();
                    let model = mitm_alias(&state, tool, &model_raw).await;
                    let mut c = canon;
                    c["model"] = json!(model);
                    (c, "responses")
                } else {
                    let model_raw = upstream_json
                        .get("model")
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .to_string();
                    let model = mitm_alias(&state, tool, &model_raw).await;
                    let mut c = upstream_json.clone();
                    c["model"] = json!(model);
                    (c, "openai")
                }
            }
            "kiro" => {
                // Kiro eventstream tidak di-encode ulang (passthrough asli lebih aman untuk protokol tsb).
                if !passthrough(&state, &mut stream, &req, &host_name).await {
                    break;
                }
                if !keep_alive {
                    break;
                }
                continue;
            }
            _ => (upstream_json.clone(), "openai"),
        };

        let wants_stream = canonical
            .get("stream")
            .and_then(|v| v.as_bool())
            .unwrap_or(false)
            || path.contains("streamGenerateContent");
        let mut canonical = canonical;
        canonical["stream"] = json!(false);
        let (status, bytes) = call_gateway_chat(&state, &canonical, wants_stream).await;
        let canon_resp: Value = serde_json::from_slice(&bytes).unwrap_or(json!({}));
        let model_name = canonical
            .get("model")
            .and_then(|v| v.as_str())
            .unwrap_or_default()
            .to_string();
        let out: Value = match back_format {
            "gemini" => crate::gateway::canonical_to_gemini_response(&canon_resp, &model_name),
            "anthropic" => {
                nine_router_core::translate::openai_to_anthropic_response(&canon_resp, &model_name)
            }
            "responses" => {
                crate::gateway::canonical_to_responses_response(&canon_resp, &model_name)
            }
            _ => canon_resp,
        };
        let out_bytes = out.to_string().into_bytes();
        let ctype = if wants_stream && back_format == "gemini" {
            "text/event-stream"
        } else {
            "application/json"
        };
        if wants_stream && back_format == "gemini" {
            // Kirim sebagai satu event SSE data: (klien antigravity membaca generateContent JSON maupun SSE).
            let sse = format!("data: {}\r\n\r\n", String::from_utf8_lossy(&out_bytes));
            write_response(&mut stream, status, ctype, sse.as_bytes(), keep_alive).await;
        } else {
            write_response(&mut stream, status, ctype, &out_bytes, keep_alive).await;
        }
        if !keep_alive {
            break;
        }
    }
}

/// Passthrough transparan: kirim request mentah ke upstream TLS asli di :443, steam respons kembali.
/// Mengembalikan false bila koneksi harus ditutup (client close / error).
async fn passthrough<S>(state: &AppState, client: &mut S, req: &ParsedRequest, host: &str) -> bool
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
{
    let cfg = client_config();
    let connector = tokio_rustls::TlsConnector::from(cfg.clone());
    let server_name = match rustls::pki_types::ServerName::try_from(host.to_string()) {
        Ok(n) => n,
        Err(_) => return false,
    };
    let tcp = match tokio::net::TcpStream::connect((host, 443)).await {
        Ok(t) => t,
        Err(_) => return false,
    };
    let mut upstream = match connector.connect(server_name, tcp).await {
        Ok(u) => u,
        Err(_) => return false,
    };
    // Tulis ulang head dengan body yang sudah dibaca (content-length), bukan chunked.
    let mut head = format!("{} {} {}\r\n", req.method, req.target, req.version);
    for (k, v) in &req.headers {
        if k.eq_ignore_ascii_case("content-length") || k.eq_ignore_ascii_case("transfer-encoding") {
            continue;
        }
        head.push_str(&format!("{k}: {v}\r\n"));
    }
    head.push_str(&format!("Content-Length: {}\r\n\r\n", req.body.len()));
    if upstream.write_all(head.as_bytes()).await.is_err() {
        return false;
    }
    if upstream.write_all(&req.body).await.is_err() {
        return false;
    }
    let _ = upstream.flush().await;
    // Salin respons upstream kembali ke klien. Kita tidak mem-parsing; copy sampai upstream menutup
    // atau klien menutup. Untuk HTTP keep-alive upstream, copy_bidirectional akan menahan koneksi
    // sampai salah satu sisi menutup — sesuai perilaku proxy TCP biasa.
    let _ = state;
    match tokio::io::copy_bidirectional(client, &mut upstream).await {
        Ok(_) => false, // bidirectional berakhir berarti salah satu sisi selesai; koneksi klien dianggap selesai
        Err(_) => false,
    }
}

/// Mulai listener MITM (idempotent: berhenti lebih dulu bila sudah jalan).
pub async fn start(state: &AppState) -> Result<()> {
    stop(state).await;
    let settings = state.settings.read().await.clone();
    let port = if settings.mitm_port == 0 {
        443
    } else {
        settings.mitm_port
    };
    let ca = MitmCa::load_or_create(&state.cfg)?;
    add_hosts_entries().await.context("add hosts entries")?;
    let listener = TcpListener::bind(("0.0.0.0", port))
        .await
        .with_context(|| format!("bind MITM port {port} (port <1024 membutuhkan root)"))?;
    let cfg = server_config(ca);
    let acceptor = tokio_rustls::TlsAcceptor::from(cfg);
    let pid_path = state.cfg.mitm_dir().join(".mitm.pid");
    let _ = std::fs::write(&pid_path, std::process::id().to_string());
    let state2 = state.clone();
    let handle = tokio::spawn(async move {
        loop {
            let Ok((tcp, _peer)) = listener.accept().await else {
                continue;
            };
            let acceptor = acceptor.clone();
            let st = state2.clone();
            tokio::spawn(async move {
                if let Ok(tls) = acceptor.accept(tcp).await {
                    handle_tls_conn(st, tls, String::new()).await;
                }
            });
        }
    });
    *state.mitm_abort.lock().await = Some(handle.abort_handle());
    Ok(())
}

/// Berhenti + bersihkan hosts.
pub async fn stop(state: &AppState) {
    if let Some(handle) = state.mitm_abort.lock().await.take() {
        handle.abort();
    }
    let pid_path = state.cfg.mitm_dir().join(".mitm.pid");
    let _ = std::fs::remove_file(&pid_path);
    let _ = remove_hosts_entries().await;
}
