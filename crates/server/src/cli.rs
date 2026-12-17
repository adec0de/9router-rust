//! Perintah CLI non-server: connect, show, xai video, doctor, migrate.
//! Tersangka porting dari src/cli/commands/{connect,connectTools,show,xaiVideo}.js legacy 0.5.128,
//! termasuk detail interaksinya (cookie auth_token, reuse key `cli-<hostname>`, backup file, exit codes).

use crate::tool_config::{self, ToolCtx};
use anyhow::{Context, Result};
use clap::{Args, Subcommand};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::io::{IsTerminal, Write};
use std::time::Duration;

/// Subperintah xai.
#[derive(Debug, Subcommand)]
pub enum XaiCmd {
    /// Generate video Grok Imagine lewat gateway yang sedang berjalan.
    Video(XaiVideoArgs),
}

/// Argumen `9router xai video`.
#[derive(Debug, Args)]
pub struct XaiVideoArgs {
    #[arg(long)]
    pub prompt: Option<String>,
    #[arg(short = 'o', long, default_value = "video.mp4")]
    pub output: String,
    #[arg(long, default_value = "xai/grok-imagine-video")]
    pub model: String,
    #[arg(long)]
    pub duration: Option<i64>,
    #[arg(long = "aspect-ratio")]
    pub aspect_ratio: Option<String>,
    #[arg(long)]
    pub resolution: Option<String>,
    #[arg(long)]
    pub image: Option<String>,
    #[arg(long, default_value_t = 600)]
    pub timeout: u64,
    #[arg(short = 'p', long, default_value_t = 20128)]
    pub port: u16,
    #[arg(short = 'H', long, default_value = "127.0.0.1")]
    pub host: String,
    #[arg(long = "api-key")]
    pub api_key: Option<String>,
    #[arg(long = "poll-interval-ms", default_value_t = 5000, hide = true)]
    pub poll_interval_ms: u64,
}

/// Argumen `9router connect`.
#[derive(Debug, Args)]
pub struct ConnectArgs {
    /// URL server 9router (mis. http://localhost:20128)
    pub url: Option<String>,
    #[arg(long)]
    pub tools: Option<String>,
    #[arg(long)]
    pub password: Option<String>,
    #[arg(long)]
    pub save: bool,
    #[arg(long = "key-name")]
    pub key_name: Option<String>,
    #[arg(long = "api-key")]
    pub api_key: Option<String>,
    #[arg(long)]
    pub model: Option<String>,
    #[arg(long)]
    pub fable: Option<String>,
    #[arg(long)]
    pub opus: Option<String>,
    #[arg(long)]
    pub sonnet: Option<String>,
    #[arg(long)]
    pub haiku: Option<String>,
    #[arg(long = "print-env")]
    pub print_env: bool,
    #[arg(long)]
    pub reset: bool,
}

/// Argumen `9router show`.
#[derive(Debug, Args)]
pub struct ShowArgs {
    /// Nama tool (boleh banyak)
    pub tools: Vec<String>,
    #[arg(long = "tools")]
    pub tools_flag: Option<String>,
    #[arg(long)]
    pub json: bool,
}

fn hostname() -> String {
    std::env::var("HOSTNAME").unwrap_or_else(|_| {
        std::env::var("COMPUTERNAME").unwrap_or_else(|_| "localhost".to_string())
    })
}

fn data_dir_default() -> std::path::PathBuf {
    crate::config::AppConfig::data_dir()
}

fn read_connect_env(data_dir: &std::path::Path) -> Option<(String, String)> {
    let text = std::fs::read_to_string(data_dir.join("connect.env")).ok()?;
    let mut server: Option<String> = None;
    let mut password: Option<String> = None;
    for line in text.lines() {
        if let Some(v) = line.strip_prefix("NINE_ROUTER_SERVER=") {
            server = serde_json::from_str(v).ok();
        } else if let Some(v) = line.strip_prefix("NINE_ROUTER_PASSWORD=") {
            password = serde_json::from_str(v).ok();
        }
    }
    Some((server?, password?))
}

fn write_connect_env(data_dir: &std::path::Path, server: &str, password: &str) -> Result<()> {
    std::fs::create_dir_all(data_dir)?;
    let content = format!(
        "NINE_ROUTER_SERVER={}\nNINE_ROUTER_PASSWORD={}\n",
        serde_json::to_string(server)?,
        serde_json::to_string(password)?
    );
    let path = data_dir.join("connect.env");
    std::fs::write(&path, content)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600));
    }
    Ok(())
}

fn normalize_server_url(input: &str) -> Result<String> {
    let with_scheme = if input.contains("://") {
        input.to_string()
    } else {
        format!("http://{input}")
    };
    let url =
        url::Url::parse(&with_scheme).with_context(|| format!("invalid server URL: {input}"))?;
    Ok(url
        .origin()
        .ascii_serialization()
        .trim_end_matches('/')
        .to_string())
}

fn is_local_origin(origin: &str) -> bool {
    origin.contains("localhost") || origin.contains("127.0.0.1") || origin.contains("[::1]")
}

#[allow(clippy::too_many_arguments)]
async fn fetch_server_model(
    http: &reqwest::Client,
    origin: &str,
    cookie: &str,
    tool: &str,
) -> Option<String> {
    let route = match tool {
        "claude" => "claude-settings",
        "codex" => "codex-settings",
        "opencode" => "opencode-settings",
        "droid" => "droid-settings",
        "crush" => "crush-settings",
        "cline" => "cline-settings",
        "pi" => "pi-settings",
        _ => return None,
    };
    let url = format!("{origin}/api/cli-tools/{route}");
    let resp = http
        .get(&url)
        .header("Cookie", cookie)
        .timeout(Duration::from_secs(15))
        .send()
        .await
        .ok()?;
    if !resp.status().is_success() {
        return None;
    }
    let v: Value = resp.json().await.ok()?;
    server_model_of(tool, &v)
}

fn server_model_of(tool: &str, data: &Value) -> Option<String> {
    match tool {
        "claude" => data
            .pointer("/settings/env/ANTHROPIC_MODEL")
            .and_then(|v| v.as_str())
            .map(|s| s.to_string()),
        "codex" => {
            let config = data.get("config").and_then(|v| v.as_str())?;
            let doc: toml::Value = config.parse().ok()?;
            if doc.get("model_provider").and_then(|v| v.as_str()) == Some("9router") {
                doc.get("model")
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_string())
            } else {
                None
            }
        }
        "opencode" => data
            .pointer("/config/model")
            .and_then(|v| v.as_str())
            .map(|s| s.strip_prefix("9router/").unwrap_or(s).to_string()),
        "droid" => data
            .pointer("/settings/customModels")
            .and_then(|v| v.as_array())
            .and_then(|arr| {
                arr.iter().find(|e| {
                    e.get("id")
                        .and_then(|x| x.as_str())
                        .map(|s| s.starts_with("custom:9Router"))
                        .unwrap_or(false)
                })
            })
            .and_then(|e| {
                e.get("model")
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_string())
            }),
        "crush" => data
            .pointer("/config/providers/9router/models/0/id")
            .and_then(|v| v.as_str())
            .map(|s| s.to_string()),
        "cline" => {
            if data
                .pointer("/settings/actModeApiProvider")
                .and_then(|v| v.as_str())
                == Some("openai")
            {
                data.pointer("/settings/openAiModelId")
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_string())
            } else {
                None
            }
        }
        "pi" => data
            .pointer("/config/providers/9router/models/0")
            .and_then(|v| {
                v.as_str()
                    .map(|s| s.to_string())
                    .or_else(|| v.get("id").and_then(|x| x.as_str()).map(|s| s.to_string()))
            }),
        _ => None,
    }
}

fn server_claude_tiers(data: &Value) -> BTreeMap<String, Option<String>> {
    let mut out = BTreeMap::new();
    for (tier, key) in [
        ("fable", "ANTHROPIC_DEFAULT_FABLE_MODEL"),
        ("opus", "ANTHROPIC_DEFAULT_OPUS_MODEL"),
        ("sonnet", "ANTHROPIC_DEFAULT_SONNET_MODEL"),
        ("haiku", "ANTHROPIC_DEFAULT_HAIKU_MODEL"),
    ] {
        let v = data
            .pointer(&format!("/settings/env/{key}"))
            .and_then(|x| x.as_str())
            .map(|s| s.to_string());
        out.insert(tier.to_string(), v);
    }
    out
}

fn resolve_tools(csv: Option<&str>) -> Vec<&'static str> {
    let Some(csv) = csv else { return Vec::new() };
    let mut out: Vec<&'static str> = Vec::new();
    for part in csv.split(',').map(|s| s.trim()).filter(|s| !s.is_empty()) {
        if part.eq_ignore_ascii_case("all") {
            return tool_config::TOOL_ORDER.to_vec();
        }
        if let Some(id) = tool_config::resolve_tool_id(part) {
            if !out.contains(&id) {
                out.push(id);
            }
        }
    }
    out
}

/// `9router connect` — konfigurasi tool lokal menuju server (lokal/remote).
pub async fn run_connect(args: ConnectArgs) -> i32 {
    // Reset tidak butuh jaringan.
    if args.reset {
        let tools = resolve_tools(args.tools.as_deref());
        let targets = if tools.is_empty() {
            tool_config::TOOL_ORDER.to_vec()
        } else {
            tools
        };
        let mut failed = false;
        for id in &targets {
            match tool_config::reset_tool(id) {
                Ok(true) => println!(
                    "✅ {}: removed 9router settings",
                    tool_config::tool_display_name(id)
                ),
                Ok(false) => println!("• {}: nothing to reset", tool_config::tool_display_name(id)),
                Err(e) => {
                    failed = true;
                    println!("❌ {}: {e:#}", tool_config::tool_display_name(id));
                }
            }
        }
        return if failed { 1 } else { 0 };
    }

    let Some(url_raw) = args.url.clone() else {
        eprintln!(
            "Usage: 9router connect <server-url> [--tools claude,codex] [--model alias/model]"
        );
        return 1;
    };
    let origin = match normalize_server_url(&url_raw) {
        Ok(o) => o,
        Err(e) => {
            eprintln!("❌ {e:#}");
            return 1;
        }
    };
    if origin.starts_with("http://") && !is_local_origin(&origin) {
        eprintln!("⚠️  Plain HTTP to a non-local server: the dashboard password and API key will be sent unencrypted. Use a trusted LAN/VPN or HTTPS.");
    }

    // Pilih tool (prompt interaktif sederhana bila TTY dan tidak ada --tools).
    let mut tool_ids = resolve_tools(args.tools.as_deref());
    if tool_ids.is_empty() {
        if std::io::stdin().is_terminal() {
            eprintln!(
                "Select tools (comma separated, Enter = claude): {}",
                tool_config::TOOL_ORDER.join(", ")
            );
            let mut line = String::new();
            let _ = std::io::stdin().read_line(&mut line);
            let line = line.trim();
            if line.is_empty() {
                tool_ids = vec!["claude"];
            } else {
                tool_ids = resolve_tools(Some(line));
                if tool_ids.is_empty() {
                    eprintln!("Cancelled");
                    return 130;
                }
            }
        } else {
            tool_ids = vec!["claude"];
        }
    }

    let http = reqwest::Client::builder()
        .timeout(Duration::from_secs(30))
        .build()
        .unwrap_or_else(|_| reqwest::Client::new());
    let data_dir = data_dir_default();
    let saved = read_connect_env(&data_dir);

    // API key: dari flag, atau login + reuse/create.
    let (api_key, cookie) = if let Some(k) = &args.api_key {
        (k.clone(), String::new())
    } else {
        let password = args
            .password
            .clone()
            .or_else(|| std::env::var("NINE_ROUTER_PASSWORD").ok())
            .or_else(|| {
                saved
                    .as_ref()
                    .filter(|(srv, _)| srv == &origin)
                    .map(|(_, pw)| pw.clone())
            });
        let password = match password {
            Some(p) => p,
            None => {
                if !std::io::stdin().is_terminal() {
                    eprintln!("❌ dashboard password required (use --password, NINE_ROUTER_PASSWORD, or run in a terminal)");
                    return 1;
                }
                eprint!("9router dashboard password: ");
                let _ = std::io::stderr().flush();
                let mut line = String::new();
                if std::io::stdin().read_line(&mut line).is_err() {
                    return 130;
                }
                line.trim().to_string()
            }
        };
        let login_url = format!("{origin}/api/auth/login");
        let resp = match http
            .post(&login_url)
            .json(&json!({"password": password}))
            .send()
            .await
        {
            Ok(r) => r,
            Err(e) => {
                eprintln!("❌ login failed: {e}");
                return 1;
            }
        };
        let status = resp.status();
        let cookie_header = resp
            .headers()
            .get_all("set-cookie")
            .iter()
            .filter_map(|v| v.to_str().ok())
            .collect::<Vec<_>>()
            .join("; ");
        let body: Value = resp.json().await.unwrap_or(json!({}));
        if !status.is_success() || body.get("success").and_then(|v| v.as_bool()) != Some(true) {
            let err = body
                .get("error")
                .and_then(|v| v.as_str())
                .unwrap_or("invalid credentials");
            eprintln!("❌ login failed: {}", sanitize(err));
            return 1;
        }
        // Cookie sesi dari Set-Cookie auth_token (alur legacy).
        let cookie = extract_auth_token_cookie(&cookie_header)
            .map(|t| format!("auth_token={t}"))
            .unwrap_or_default();
        if args.save {
            let already = saved
                .as_ref()
                .map(|(srv, pw)| srv == &origin && pw == &password)
                .unwrap_or(false);
            if !already {
                let _ = write_connect_env(&data_dir, &origin, &password);
            }
        }
        // Reuse / buat API key `cli-<hostname>`.
        let key_name = args
            .key_name
            .clone()
            .unwrap_or_else(|| format!("cli-{}", hostname()))
            .chars()
            .take(64)
            .collect::<String>();
        let keys_resp = http
            .get(format!("{origin}/api/keys"))
            .header("Cookie", &cookie)
            .send()
            .await;
        let mut found_key: Option<String> = None;
        if let Ok(r) = keys_resp {
            if r.status().is_success() {
                if let Ok(v) = r.json::<Value>().await {
                    let arr = v
                        .get("keys")
                        .or_else(|| v.get("data"))
                        .and_then(|x| x.as_array())
                        .cloned()
                        .unwrap_or_default();
                    for k in &arr {
                        let active = k.get("isActive").and_then(|x| x.as_bool()).unwrap_or(true);
                        if active
                            && k.get("name").and_then(|x| x.as_str()) == Some(key_name.as_str())
                        {
                            // Klien CLI lama membaca field `key` penuh dari respons ini.
                            if let Some(full) = k.get("key").and_then(|x| x.as_str()) {
                                found_key = Some(full.to_string());
                            }
                        }
                    }
                }
            }
        }
        let api_key = match found_key {
            Some(k) => k,
            None => {
                match http
                    .post(format!("{origin}/api/keys"))
                    .header("Cookie", &cookie)
                    .json(&json!({"name": key_name}))
                    .send()
                    .await
                {
                    Ok(r) => {
                        let st = r.status();
                        let v: Value = r.json().await.unwrap_or(json!({}));
                        if !(st.as_u16() == 201 || st.is_success())
                            || v.get("key").and_then(|x| x.as_str()).is_none()
                        {
                            eprintln!(
                                "❌ failed to create API key: {}",
                                sanitize(
                                    v.get("error")
                                        .and_then(|x| x.as_str())
                                        .unwrap_or("unknown error")
                                )
                            );
                            return 1;
                        }
                        v.get("key")
                            .and_then(|x| x.as_str())
                            .unwrap_or_default()
                            .to_string()
                    }
                    Err(e) => {
                        eprintln!("❌ failed to create API key: {e}");
                        return 1;
                    }
                }
            }
        };
        println!(
            "🔑 API key {} (reused/created)",
            nine_router_core::auth::mask_key(&api_key)
        );
        (api_key, cookie)
    };

    // Model dari server (bila login, bukan --api-key murni).
    let mut server_models: BTreeMap<String, String> = BTreeMap::new();
    let mut claude_server_tiers: BTreeMap<String, Option<String>> = BTreeMap::new();
    if !cookie.is_empty() {
        let mut need_opencode = tool_ids.iter().any(|t| *t != "omp" && *t != "claude");
        let _ = &mut need_opencode;
        let mut fetch_tools: Vec<&str> = tool_ids.clone();
        if !fetch_tools.contains(&"opencode")
            && tool_ids
                .iter()
                .any(|t| ["codex", "droid", "crush", "cline", "pi", "kilo"].contains(t))
        {
            fetch_tools.push("opencode");
        }
        for tool in &fetch_tools {
            if let Some(m) = fetch_server_model(&http, &origin, &cookie, tool).await {
                server_models.insert(tool.to_string(), m);
            }
        }
        // Tier claude khusus.
        if tool_ids.contains(&"claude") {
            if let Ok(r) = http
                .get(format!("{origin}/api/cli-tools/claude-settings"))
                .header("Cookie", &cookie)
                .send()
                .await
            {
                if r.status().is_success() {
                    if let Ok(v) = r.json::<Value>().await {
                        claude_server_tiers = server_claude_tiers(&v);
                    }
                }
            }
        }
    }
    let shared_model = server_models.get("opencode").cloned();

    // Validasi model ke /v1/models.
    let mut available_models: Option<Vec<String>> = None;
    match http
        .get(format!("{origin}/v1/models"))
        .bearer_auth(&api_key)
        .timeout(Duration::from_secs(15))
        .send()
        .await
    {
        Ok(r) if r.status().as_u16() == 401 => {
            eprintln!("❌ /v1/models rejected the API key (401)");
            return 1;
        }
        Ok(r) if r.status().is_success() => {
            if let Ok(v) = r.json::<Value>().await {
                available_models = Some(
                    v.get("data")
                        .and_then(|x| x.as_array())
                        .map(|a| {
                            a.iter()
                                .filter_map(|m| {
                                    m.get("id").and_then(|x| x.as_str()).map(|s| s.to_string())
                                })
                                .collect()
                        })
                        .unwrap_or_default(),
                );
            }
        }
        _ => {}
    }
    let check_model = |label: &str, model: &str| {
        if let Some(list) = &available_models {
            let wanted = model.strip_suffix("[1m]").unwrap_or(model);
            if !list.iter().any(|m| m == wanted) {
                eprintln!("⚠️  Model '{model}' ({label}) is not listed by the server");
            }
        }
    };

    let claude_models: BTreeMap<String, Option<String>> = {
        let mut m = BTreeMap::new();
        for tier in ["fable", "opus", "sonnet", "haiku"] {
            let flag_val = match tier {
                "fable" => &args.fable,
                "opus" => &args.opus,
                "sonnet" => &args.sonnet,
                "haiku" => &args.haiku,
                _ => unreachable!(),
            };
            let chosen = flag_val
                .clone()
                .or_else(|| claude_server_tiers.get(tier).and_then(|v| v.clone()));
            if let Some(c) = &chosen {
                check_model(tier, c);
            }
            m.insert(tier.to_string(), chosen);
        }
        m
    };

    let mut any_failed = false;
    let mut any_skipped = false;
    for tool in &tool_ids {
        let needs_model = *tool != "omp" && *tool != "claude";
        let chosen_model: Option<String> = if *tool == "claude" || *tool == "omp" {
            None
        } else {
            args.model
                .clone()
                .or_else(|| server_models.get(*tool).cloned())
                .or_else(|| shared_model.clone())
        };
        if needs_model {
            match &chosen_model {
                None => {
                    any_skipped = true;
                    println!(
                        "⚠️  {}: skipped (no model available from server — pass --model)",
                        tool_config::tool_display_name(tool)
                    );
                    continue;
                }
                Some(m) => check_model(tool, m),
            }
        }
        let ctx = ToolCtx {
            base_url: origin.clone(),
            api_key: api_key.clone(),
            model: chosen_model.clone(),
            claude_models: claude_models.clone(),
        };
        match tool_config::apply_tool(tool, &ctx) {
            Ok(status) => {
                println!(
                    "✅ {}: configured ({})",
                    tool_config::tool_display_name(tool),
                    status.files.join(", ")
                );
            }
            Err(e) => {
                any_failed = true;
                println!("❌ {}: {e:#}", tool_config::tool_display_name(tool));
            }
        }
    }

    if args.print_env {
        println!("OPENAI_BASE_URL={origin}/v1");
        println!("OPENAI_API_KEY={api_key}");
    }
    if any_failed || any_skipped {
        eprintln!("Done with errors/skips.");
        return 1;
    }
    println!(
        "Undo anytime: 9router connect --reset --tools {}",
        tool_ids.join(",")
    );
    0
}

fn extract_auth_token_cookie(set_cookie: &str) -> Option<String> {
    for part in set_cookie.split(';') {
        let part = part.trim();
        if let Some(v) = part.strip_prefix("auth_token=") {
            return Some(v.trim().to_string());
        }
    }
    // Header bisa berisi beberapa cookie digabung koma — cari pola di mana pun.
    if let Some(start) = set_cookie.find("auth_token=") {
        let rest = &set_cookie[start + "auth_token=".len()..];
        let end = rest
            .find(|c: char| c == ';' || c == ',' || c.is_whitespace())
            .unwrap_or(rest.len());
        return Some(rest[..end].to_string());
    }
    None
}

fn sanitize(s: &str) -> String {
    s.chars().filter(|c| !c.is_control()).collect()
}

/// `9router show` — baca konfigurasi lokal (offline).
pub async fn run_show(args: ShowArgs) -> i32 {
    let mut tool_ids = resolve_tools(args.tools_flag.as_deref());
    for t in &args.tools {
        if t.eq_ignore_ascii_case("all") {
            tool_ids = tool_config::TOOL_ORDER.to_vec();
            break;
        }
        if let Some(id) = tool_config::resolve_tool_id(t) {
            if !tool_ids.contains(&id) {
                tool_ids.push(id);
            }
        } else {
            eprintln!("⚠️  unknown tool: {t}");
        }
    }
    if tool_ids.is_empty() {
        tool_ids = tool_config::TOOL_ORDER.to_vec();
    }
    let statuses: Vec<tool_config::ToolStatus> = tool_ids
        .iter()
        .map(|id| tool_config::inspect_tool(id))
        .collect();
    if args.json {
        let arr: Vec<Value> = statuses
            .iter()
            .map(|s| serde_json::to_value(s).unwrap_or(json!({})))
            .collect();
        println!(
            "{}",
            serde_json::to_string_pretty(&Value::Array(arr)).unwrap_or_default()
        );
    } else {
        for s in &statuses {
            if let Some(err) = &s.error {
                println!("❌ {}", s.name);
                println!("   Error: {err}");
                continue;
            }
            let mark = if s.configured { "✅" } else { "•" };
            println!("{mark} {}", s.name);
            if !s.files.is_empty() {
                println!("   File:     {}", s.files.join(", "));
            }
            if let Some(base) = &s.base_url {
                println!("   Base URL: {base}");
            }
            if let Some(key) = &s.api_key_masked {
                println!("   API key:  {key}");
            }
            if !s.models.is_empty() {
                println!("   Models:");
                for (k, v) in &s.models {
                    println!("     {k}  {v}");
                }
            }
            if !s.configured {
                println!("   (not configured)");
            }
        }
    }
    if statuses.iter().any(|s| s.error.is_some()) {
        1
    } else {
        0
    }
}

// ---------- xai video ----------

fn image_data_uri(image: &str) -> Result<String> {
    if image.starts_with("http://") || image.starts_with("https://") || image.starts_with("data:") {
        return Ok(image.to_string());
    }
    let bytes = std::fs::read(image).with_context(|| format!("read image {image}"))?;
    use base64::Engine;
    let mime = if image.ends_with(".webp") {
        "image/webp"
    } else if image.ends_with(".jpg") || image.ends_with(".jpeg") {
        "image/jpeg"
    } else {
        "image/png"
    };
    Ok(format!(
        "data:{mime};base64,{}",
        base64::engine::general_purpose::STANDARD.encode(bytes)
    ))
}

fn sanitize_bearer(s: &str) -> String {
    let re = regex::Regex::new(r"Bearer\s+\S+").unwrap();
    re.replace_all(s, "Bearer [redacted]").to_string()
}

/// `9router xai video --prompt ... --output video.mp4`
pub async fn run_xai_video(args: XaiVideoArgs) -> i32 {
    let prompt = match args.prompt {
        Some(p) if !p.trim().is_empty() => p,
        _ => {
            eprintln!("❌ --prompt is required. See: 9router xai video --help");
            return 1;
        }
    };
    let base = format!("http://{}:{}", args.host, args.port);
    let http = reqwest::Client::builder()
        .timeout(Duration::from_secs(60))
        .build()
        .unwrap_or_else(|_| reqwest::Client::new());
    let api_key = args
        .api_key
        .clone()
        .or_else(|| std::env::var("NINE_ROUTER_API_KEY").ok())
        .filter(|s| !s.is_empty());

    let mut payload = json!({"model": args.model, "prompt": prompt});
    if let Some(d) = args.duration {
        payload["duration"] = json!(d);
    }
    if let Some(a) = &args.aspect_ratio {
        payload["aspect_ratio"] = json!(a);
    }
    if let Some(r) = &args.resolution {
        payload["resolution"] = json!(r);
    }
    if let Some(img) = &args.image {
        match image_data_uri(img) {
            Ok(uri) => payload["image"] = json!({"url": uri}),
            Err(e) => {
                eprintln!("❌ {e:#}");
                return 1;
            }
        }
    }
    let mut req = http
        .post(format!("{base}/v1/videos/generations"))
        .json(&payload);
    if let Some(k) = &api_key {
        req = req.bearer_auth(k);
    }
    let resp = match req.send().await {
        Ok(r) => r,
        Err(e) => {
            eprintln!("❌ request failed: {}", sanitize_bearer(&e.to_string()));
            return 1;
        }
    };
    let status = resp.status().as_u16();
    let connection_id = resp
        .headers()
        .get("x-9router-connection-id")
        .and_then(|v| v.to_str().ok())
        .map(|s| s.to_string());
    let body: Value = resp.json().await.unwrap_or(json!({}));
    if status != 200 {
        let msg = body
            .get("error")
            .and_then(|v| v.get("message"))
            .and_then(|v| v.as_str())
            .unwrap_or("request rejected")
            .to_string();
        eprintln!("❌ HTTP {status}: {}", sanitize_bearer(&msg));
        if status == 400 && msg.to_ascii_lowercase().contains("no credentials") {
            eprintln!("Hint: connect the xAI provider in the dashboard first (Providers → xAI).");
        }
        return 1;
    }
    let request_id = body
        .get("request_id")
        .and_then(|v| v.as_str())
        .unwrap_or_default()
        .to_string();
    if request_id.is_empty() {
        eprintln!(
            "❌ gateway response has no request_id: {}",
            sanitize_bearer(&body.to_string())
        );
        return 1;
    }
    println!("🎬 Video job {request_id} started");

    let deadline = std::time::Instant::now() + Duration::from_secs(args.timeout);
    let part_path = format!("{}.part", args.output);
    loop {
        if std::time::Instant::now() > deadline {
            eprintln!("❌ timed out after {}s", args.timeout);
            let _ = std::fs::remove_file(&part_path);
            return 1;
        }
        // Poll dengan interupsi Ctrl+C (SIGINT -> exit 130 seperti legacy).
        let sleep = tokio::time::sleep(Duration::from_millis(args.poll_interval_ms));
        tokio::select! {
            _ = sleep => {}
            _ = tokio::signal::ctrl_c() => {
                let _ = std::fs::remove_file(&part_path);
                eprintln!("\nAborted.");
                return 130;
            }
        }
        let mut preq = http.get(format!("{base}/v1/videos/{}", urlenc_path(&request_id)));
        if let Some(k) = &api_key {
            preq = preq.bearer_auth(k);
        }
        if let Some(cid) = &connection_id {
            preq = preq.header("x-connection-id", cid);
        }
        let presp = match preq.send().await {
            Ok(r) => r,
            Err(e) => {
                eprintln!(
                    "⚠️  poll error (retrying): {}",
                    sanitize_bearer(&e.to_string())
                );
                continue;
            }
        };
        let pstatus = presp.status().as_u16();
        if pstatus == 429 || pstatus == 503 {
            continue;
        }
        if pstatus >= 400 {
            let text = presp.text().await.unwrap_or_default();
            eprintln!("❌ poll failed HTTP {pstatus}: {}", sanitize_bearer(&text));
            let _ = std::fs::remove_file(&part_path);
            return 1;
        }
        let pbody: Value = presp.json().await.unwrap_or(json!({}));
        if let Some(progress) = pbody.get("progress") {
            println!("… progress: {progress}");
        }
        let status_str = pbody
            .get("status")
            .and_then(|v| v.as_str())
            .unwrap_or_default()
            .to_string();
        if matches!(status_str.as_str(), "done" | "completed") {
            let url = pbody
                .pointer("/result/video/url")
                .or_else(|| pbody.pointer("/result/video/file_output/public_url"))
                .and_then(|v| v.as_str())
                .unwrap_or_default()
                .to_string();
            if url.is_empty() {
                eprintln!("❌ completed but no video URL in response");
                let _ = std::fs::remove_file(&part_path);
                return 1;
            }
            match http
                .get(&url)
                .timeout(Duration::from_secs(300))
                .send()
                .await
            {
                Ok(r) if r.status().is_success() => match r.bytes().await {
                    Ok(bytes) => {
                        if std::fs::write(&part_path, &bytes).is_ok()
                            && std::fs::rename(&part_path, &args.output).is_ok()
                        {
                            println!("✅ Saved {}", args.output);
                            return 0;
                        }
                        eprintln!("❌ failed to save output");
                        let _ = std::fs::remove_file(&part_path);
                        return 1;
                    }
                    Err(e) => {
                        eprintln!("❌ download failed: {e}");
                        let _ = std::fs::remove_file(&part_path);
                        return 1;
                    }
                },
                Ok(r) => {
                    eprintln!("❌ download HTTP {}", r.status().as_u16());
                    let _ = std::fs::remove_file(&part_path);
                    return 1;
                }
                Err(e) => {
                    eprintln!("❌ download failed: {}", sanitize_bearer(&e.to_string()));
                    let _ = std::fs::remove_file(&part_path);
                    return 1;
                }
            }
        }
        if matches!(
            status_str.as_str(),
            "failed" | "error" | "expired" | "cancelled"
        ) {
            let msg = pbody
                .pointer("/error/message")
                .or_else(|| pbody.get("error"))
                .map(|v| v.as_str().unwrap_or("video generation failed").to_string())
                .unwrap_or_else(|| "video generation failed".to_string());
            eprintln!("❌ {}", sanitize_bearer(&msg));
            let _ = std::fs::remove_file(&part_path);
            return 1;
        }
    }
}

fn urlenc_path(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char)
            }
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

// ---------- doctor / migrate ----------

/// `9router doctor` — pemeriksaan kesiapan instalasi.
pub async fn run_doctor(data_dir: Option<std::path::PathBuf>, port: Option<u16>) -> i32 {
    let cfg = crate::config::AppConfig::from_env(port, None, data_dir);
    let mut failures = 0;
    let check = |name: &str, ok: bool, detail: &str, failures: &mut i32| {
        if ok {
            println!("✅ {name}: {detail}");
        } else {
            println!("❌ {name}: {detail}");
            *failures += 1;
        }
    };
    println!("9router-rust doctor (data dir: {})", cfg.data_dir.display());
    check(
        "data dir",
        cfg.data_dir.exists() || std::fs::create_dir_all(&cfg.data_dir).is_ok(),
        &cfg.data_dir.display().to_string(),
        &mut failures,
    );
    // DB
    match crate::db::connect(&cfg).await {
        Ok(pool) => {
            let ver: Option<(String,)> =
                sqlx::query_as("SELECT value FROM _meta WHERE key='schemaVersion'")
                    .fetch_optional(&pool)
                    .await
                    .unwrap_or(None);
            check(
                "database",
                true,
                &format!(
                    "{} (schemaVersion {})",
                    cfg.db_path().display(),
                    ver.map(|r| r.0).unwrap_or_else(|| "?".into())
                ),
                &mut failures,
            );
            let conns: Option<(i64,)> = sqlx::query_as("SELECT COUNT(*) FROM providerConnections")
                .fetch_optional(&pool)
                .await
                .unwrap_or(None);
            println!(
                "ℹ️  provider connections: {}",
                conns.map(|r| r.0).unwrap_or(0)
            );
        }
        Err(e) => check("database", false, &format!("{e:#}"), &mut failures),
    }
    // Catalog
    let mut catalog_ok = false;
    let mut catalog_detail = "no catalog file found".to_string();
    for cand in cfg.catalog_candidates() {
        if let Ok(text) = std::fs::read_to_string(&cand) {
            let cat = nine_router_core::catalog::ModelCatalog::from_json_text(&text);
            catalog_ok = !cat.models.is_empty();
            catalog_detail = format!("{} ({} models)", cand.display(), cat.models.len());
            break;
        }
    }
    if catalog_ok {
        println!("✅ model catalog: {catalog_detail}");
    } else {
        println!("⚠️  model catalog: {catalog_detail} — run catalog sync from the dashboard");
    }
    // JWT secret
    let jwt_exists = cfg.jwt_secret_path().exists() || std::env::var("JWT_SECRET").is_ok();
    if jwt_exists {
        println!("✅ jwt secret: present");
    } else {
        println!("⚠️  jwt secret: will be generated on first server start");
    }
    // Port
    match tokio::net::TcpListener::bind((cfg.host.as_str(), cfg.port)).await {
        Ok(_) => println!("✅ port {}: free", cfg.port),
        Err(_) => {
            println!("❌ port {}: already in use (server running?)", cfg.port);
            failures += 1;
        }
    }
    println!("ℹ️  rustc: {}", rustc_version());
    if failures > 0 {
        println!("Doctor finished with {failures} failure(s).");
        1
    } else {
        println!("All checks passed.");
        0
    }
}

fn rustc_version() -> String {
    std::process::Command::new("rustc")
        .arg("--version")
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .unwrap_or_else(|_| "unknown (not in PATH)".to_string())
}

/// `9router migrate --from <db|dir>` — salin DB legacy ke data dir Rust (dengan backup).
pub async fn run_migrate(from: std::path::PathBuf, data_dir: Option<std::path::PathBuf>) -> i32 {
    let cfg = crate::config::AppConfig::from_env(None, None, data_dir);
    let src_db = if from.is_dir() {
        let a = from.join("db/data.sqlite");
        let b = from.join("data.sqlite");
        if a.exists() {
            a
        } else {
            b
        }
    } else {
        from.clone()
    };
    if !src_db.exists() {
        eprintln!("❌ legacy database not found: {}", src_db.display());
        return 1;
    }
    println!(
        "Migrating {} -> {}",
        src_db.display(),
        cfg.db_path().display()
    );
    if let Some(parent) = cfg.db_path().parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    if cfg.db_path().exists() {
        let backups = cfg.data_dir.join("db/backups");
        let _ = std::fs::create_dir_all(&backups);
        let ts = chrono::Utc::now().format("%Y%m%d-%H%M%S").to_string();
        let dest = backups.join(format!("pre-migrate-{ts}.sqlite"));
        match std::fs::copy(cfg.db_path(), &dest) {
            Ok(_) => println!("ℹ️  existing DB backed up to {}", dest.display()),
            Err(e) => {
                eprintln!("❌ backup failed: {e}");
                return 1;
            }
        }
    }
    match std::fs::copy(&src_db, cfg.db_path()) {
        Ok(_) => println!("✅ database copied"),
        Err(e) => {
            eprintln!("❌ copy failed: {e}");
            return 1;
        }
    }
    // Salin WAL bila ada agar transaksi terakhir tidak hilang.
    let wal = std::path::PathBuf::from(format!("{}-wal", src_db.display()));
    if wal.exists() {
        let dest = std::path::PathBuf::from(format!("{}-wal", cfg.db_path().display()));
        let _ = std::fs::copy(&wal, dest);
    }
    // jwt-secret: salin hanya bila target belum punya (sesi lama tetap valid).
    let src_jwt = if from.is_dir() {
        from.join("jwt-secret")
    } else {
        from.parent()
            .map(|p| p.join("jwt-secret"))
            .unwrap_or_default()
    };
    if src_jwt.exists()
        && !cfg.jwt_secret_path().exists()
        && std::fs::copy(&src_jwt, cfg.jwt_secret_path()).is_ok()
    {
        println!("✅ jwt-secret copied");
    }
    match crate::db::connect(&cfg).await {
        Ok(pool) => {
            let tables = [
                "apiKeys",
                "providerConnections",
                "combos",
                "usageHistory",
                "settings",
            ];
            for t in tables {
                let row: Option<(i64,)> = sqlx::query_as(&format!("SELECT COUNT(*) FROM {t}"))
                    .fetch_optional(&pool)
                    .await
                    .unwrap_or(None);
                println!("ℹ️  {t}: {} rows", row.map(|r| r.0).unwrap_or(0));
            }
            println!(
                "✅ migration complete — start the server with: 9router-rust --port {}",
                cfg.port
            );
            0
        }
        Err(e) => {
            eprintln!("❌ migration validation failed: {e:#}");
            1
        }
    }
}
