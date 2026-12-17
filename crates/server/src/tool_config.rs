//! Definisi konfigurasi lokal CLI tools (claude, codex, opencode, droid, crush, kilo, cline, pi, omp).
//! Porting persis spec `connectTools.js` legacy 0.5.128: path file, key yang ditulis/dihapus,
//! backup satu kali `<file>.bak-9router`, mode berkas 0600, JSON indent 2.
//! Dipakai bersama oleh perintah CLI `connect`/`show` dan endpoint dashboard `/api/cli-tools/*`.

use anyhow::{Context, Result};
use serde::Serialize;
use serde_json::{json, Map, Value};
use std::collections::BTreeMap;
use std::path::PathBuf;

/// Urutan tool resmi legacy.
pub const TOOL_ORDER: [&str; 9] = [
    "claude", "codex", "opencode", "droid", "crush", "kilo", "cline", "pi", "omp",
];
/// Label manusiawi per tool.
pub const TOOL_NAMES: &[(&str, &str)] = &[
    ("claude", "Claude Code"),
    ("codex", "Codex CLI"),
    ("opencode", "OpenCode"),
    ("droid", "Factory Droid"),
    ("crush", "Crush"),
    ("kilo", "Kilo Code"),
    ("cline", "Cline"),
    ("pi", "Pi Coding Agent"),
    ("omp", "Oh My Pi (OMP)"),
];

/// Resolve alias input user ke id kanonis.
pub fn resolve_tool_id(input: &str) -> Option<&'static str> {
    let s = input.trim().to_ascii_lowercase();
    match s.as_str() {
        "claude" | "claude-code" | "claudecode" => Some("claude"),
        "factory" | "droid" => Some("droid"),
        "kilocode" | "kilo" => Some("kilo"),
        "pi" | "pi-coding-agent" => Some("pi"),
        "omp" | "oh-my-pi" => Some("omp"),
        "codex" => Some("codex"),
        "opencode" => Some("opencode"),
        "crush" => Some("crush"),
        "cline" => Some("cline"),
        _ => None,
    }
}

pub fn tool_display_name(id: &str) -> &'static str {
    TOOL_NAMES
        .iter()
        .find(|(k, _)| *k == id)
        .map(|(_, v)| *v)
        .unwrap_or("Tool")
}

/// Status terbaca dari file konfigurasi satu tool (untuk `show` & dashboard).
#[derive(Debug, Clone, Serialize)]
pub struct ToolStatus {
    pub id: String,
    pub name: String,
    pub files: Vec<String>,
    pub configured: bool,
    #[serde(rename = "baseUrl")]
    pub base_url: Option<String>,
    /// API key ter-mask (tidak pernah plaintext di output show/dashboard list).
    #[serde(rename = "apiKey")]
    pub api_key_masked: Option<String>,
    pub models: BTreeMap<String, String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub active: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// Key mentah untuk keperluan internal (TUI/header) — tidak diserialisasi.
    #[serde(skip)]
    pub api_key_raw: Option<String>,
}

impl ToolStatus {
    fn empty(id: &str, files: Vec<PathBuf>) -> Self {
        ToolStatus {
            id: id.to_string(),
            name: tool_display_name(id).to_string(),
            files: files.iter().map(|p| p.display().to_string()).collect(),
            configured: false,
            base_url: None,
            api_key_masked: None,
            models: BTreeMap::new(),
            active: None,
            error: None,
            api_key_raw: None,
        }
    }
    fn finish(mut self) -> Self {
        if let Some(raw) = &self.api_key_raw {
            self.api_key_masked = Some(nine_router_core::auth::mask_key(raw));
        }
        self.configured =
            self.base_url.is_some() || self.api_key_raw.is_some() || !self.models.is_empty();
        self
    }
}

/// Konteks penulisan dari perintah connect.
#[derive(Debug, Clone)]
pub struct ToolCtx {
    /// Origin server tanpa "/v1" (helper v1() menambahkannya bila perlu).
    pub base_url: String,
    pub api_key: String,
    pub model: Option<String>,
    /// Tier Claude: fable/opus/sonnet/haiku -> model atau None (key dihapus).
    pub claude_models: BTreeMap<String, Option<String>>,
}

fn home() -> PathBuf {
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."))
}

fn v1(base: &str) -> String {
    let base = base.trim_end_matches('/');
    if base.ends_with("/v1") {
        base.to_string()
    } else {
        format!("{base}/v1")
    }
}

fn backup_once(path: &std::path::Path) -> Result<()> {
    let bak = PathBuf::from(format!("{}.bak-9router", path.display()));
    if path.exists() && !bak.exists() {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::copy(path, &bak)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&bak, std::fs::Permissions::from_mode(0o600));
        }
    }
    Ok(())
}

fn write_file_0600(path: &std::path::Path, content: &str) -> Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    backup_once(path)?;
    // Tulis via temp lalu rename agar tidak ada file terpotong saat crash.
    let tmp = path.with_extension("tmp-9router");
    std::fs::write(&tmp, content)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600));
    }
    std::fs::rename(&tmp, path)?;
    Ok(())
}

fn write_json(path: &std::path::Path, value: &Value) -> Result<()> {
    write_file_0600(path, &format!("{}\n", serde_json::to_string_pretty(value)?))
}

/// Baca JSON config; toleran trailing comma (JSONC sederhana seperti legacy).
fn read_json(path: &std::path::Path) -> Result<Value> {
    let text = std::fs::read_to_string(path).with_context(|| format!("read {}", path.display()))?;
    if text.trim().is_empty() {
        return Ok(json!({}));
    }
    match serde_json::from_str::<Value>(&text) {
        Ok(v) => Ok(v),
        Err(_) => {
            let re = regex::Regex::new(r",(\s*[}\]])").unwrap();
            let cleaned = re.replace_all(&text, "$1");
            serde_json::from_str::<Value>(&cleaned)
                .with_context(|| format!("parse {}", path.display()))
        }
    }
}

/// Baca JSON bila ada; None bila file tidak ada.
fn read_json_opt(path: &std::path::Path) -> Option<Value> {
    if !path.exists() {
        return None;
    }
    read_json(path).ok()
}

fn obj_mut(v: &mut Value) -> &mut Map<String, Value> {
    if !v.is_object() {
        *v = json!({});
    }
    v.as_object_mut().unwrap()
}

fn get_path<'a>(v: &'a Value, path: &[&str]) -> Option<&'a Value> {
    let mut cur = v;
    for p in path {
        cur = cur.get(*p)?;
    }
    Some(cur)
}

fn get_str(v: &Value, path: &[&str]) -> Option<String> {
    get_path(v, path)
        .and_then(|x| x.as_str())
        .filter(|s| !s.is_empty())
        .map(|s| s.to_string())
}

fn ensure_parent_obj<'a>(v: &'a mut Value, key: &str) -> &'a mut Map<String, Value> {
    let map = obj_mut(v);
    let entry = map.entry(key.to_string()).or_insert_with(|| json!({}));
    if !entry.is_object() {
        *entry = json!({});
    }
    entry.as_object_mut().unwrap()
}

/// Hapus key; kembalikan true bila ada yang terhapus.
fn remove_keys(v: &mut Value, keys: &[&str]) -> bool {
    let Some(map) = v.as_object_mut() else {
        return false;
    };
    let mut touched = false;
    for k in keys {
        if map.remove(*k).is_some() {
            touched = true;
        }
    }
    touched
}

// ---------- Path per tool ----------

fn claude_path() -> PathBuf {
    home().join(".claude").join("settings.json")
}
fn codex_path() -> PathBuf {
    home().join(".codex").join("config.toml")
}
fn opencode_path() -> PathBuf {
    home()
        .join(".config")
        .join("opencode")
        .join("opencode.json")
}
fn droid_path() -> PathBuf {
    home().join(".factory").join("settings.json")
}
fn crush_path() -> PathBuf {
    match std::env::var_os("XDG_CONFIG_HOME") {
        Some(x) if !x.is_empty() => PathBuf::from(x).join("crush").join("crush.json"),
        _ => home().join(".config").join("crush").join("crush.json"),
    }
}
fn kilo_path() -> PathBuf {
    home()
        .join(".local")
        .join("share")
        .join("kilo")
        .join("auth.json")
}
fn cline_state_path() -> PathBuf {
    home().join(".cline").join("data").join("globalState.json")
}
fn cline_secrets_path() -> PathBuf {
    home().join(".cline").join("data").join("secrets.json")
}
fn pi_agent_path() -> PathBuf {
    home().join(".pi").join("agent").join("models.json")
}
fn pi_legacy_path() -> PathBuf {
    home().join(".pi").join("models.json")
}
fn pi_path() -> PathBuf {
    let agent = pi_agent_path();
    if agent.exists() {
        agent
    } else if pi_legacy_path().exists() {
        pi_legacy_path()
    } else {
        agent
    }
}
fn omp_path() -> PathBuf {
    home().join(".omp").join("agent").join("models.yml")
}

/// Daftar file yang disentuh satu tool.
pub fn tool_files(id: &str) -> Vec<PathBuf> {
    match id {
        "claude" => vec![claude_path()],
        "codex" => vec![codex_path()],
        "opencode" => vec![opencode_path()],
        "droid" => vec![droid_path()],
        "crush" => vec![crush_path()],
        "kilo" => vec![kilo_path()],
        "cline" => vec![cline_state_path(), cline_secrets_path()],
        "pi" => vec![pi_path()],
        "omp" => vec![omp_path()],
        _ => Vec::new(),
    }
}

// ---------- Inspect ----------

/// Baca status satu tool dari disk (tidak pernah Err — error masuk field `error`).
pub fn inspect_tool(id: &str) -> ToolStatus {
    let files = tool_files(id);
    let mut st = ToolStatus::empty(id, files.clone());
    let result: Result<()> = (|| {
        match id {
            "claude" => {
                if let Some(cfg) = read_json_opt(&files[0]) {
                    st.base_url = get_str(&cfg, &["env", "ANTHROPIC_BASE_URL"]);
                    st.api_key_raw = get_str(&cfg, &["env", "ANTHROPIC_AUTH_TOKEN"]);
                    for (name, key) in [
                        ("main", "ANTHROPIC_MODEL"),
                        ("fable", "ANTHROPIC_DEFAULT_FABLE_MODEL"),
                        ("opus", "ANTHROPIC_DEFAULT_OPUS_MODEL"),
                        ("sonnet", "ANTHROPIC_DEFAULT_SONNET_MODEL"),
                        ("haiku", "ANTHROPIC_DEFAULT_HAIKU_MODEL"),
                    ] {
                        if let Some(m) = get_str(&cfg, &["env", key]) {
                            st.models.insert(name.into(), m);
                        }
                    }
                }
            }
            "codex" => {
                let path = &files[0];
                if path.exists() {
                    inspect_codex(path, &mut st)?;
                }
            }
            "opencode" => {
                if let Some(cfg) = read_json_opt(&files[0]) {
                    st.base_url = get_str(&cfg, &["provider", "9router", "options", "baseURL"]);
                    st.api_key_raw = get_str(&cfg, &["provider", "9router", "options", "apiKey"]);
                    if let Some(m) = get_str(&cfg, &["model"]) {
                        st.models.insert("main".into(), m.clone());
                        st.active = Some(m.starts_with("9router/"));
                    }
                    if let Some(m) = get_str(&cfg, &["agent", "explorer", "model"]) {
                        st.models.insert("explorer".into(), m);
                    }
                    if let Some(models) = get_path(&cfg, &["provider", "9router", "models"])
                        .and_then(|v| v.as_object())
                    {
                        if !models.is_empty() {
                            st.models.insert(
                                "available".into(),
                                models.keys().cloned().collect::<Vec<_>>().join(", "),
                            );
                        }
                    }
                }
            }
            "droid" => {
                if let Some(cfg) = read_json_opt(&files[0]) {
                    if let Some(arr) = cfg.get("customModels").and_then(|v| v.as_array()) {
                        let ours: Vec<&Value> = arr
                            .iter()
                            .filter(|e| {
                                e.get("id")
                                    .and_then(|v| v.as_str())
                                    .map(|s| s.starts_with("custom:9Router"))
                                    .unwrap_or(false)
                            })
                            .collect();
                        if let Some(first) = ours.first() {
                            st.base_url = first
                                .get("baseUrl")
                                .and_then(|v| v.as_str())
                                .map(|s| s.to_string());
                            st.api_key_raw = first
                                .get("apiKey")
                                .and_then(|v| v.as_str())
                                .map(|s| s.to_string());
                            if let Some(m) = first.get("model").and_then(|v| v.as_str()) {
                                st.models.insert("main".into(), m.to_string());
                            }
                            if ours.len() > 1 {
                                let names: Vec<String> = ours
                                    .iter()
                                    .filter_map(|e| {
                                        e.get("model")
                                            .and_then(|v| v.as_str())
                                            .map(|s| s.to_string())
                                    })
                                    .collect();
                                st.models.insert("available".into(), names.join(", "));
                            }
                        }
                    }
                }
            }
            "crush" => {
                if let Some(cfg) = read_json_opt(&files[0]) {
                    st.base_url = get_str(&cfg, &["providers", "9router", "base_url"]);
                    st.api_key_raw = get_str(&cfg, &["providers", "9router", "api_key"]);
                    if let Some(mid) = get_path(&cfg, &["providers", "9router", "models"])
                        .and_then(|v| v.as_array())
                        .and_then(|a| a.first())
                        .and_then(|m| m.get("id"))
                        .and_then(|v| v.as_str())
                    {
                        st.models.insert("main".into(), mid.to_string());
                    }
                }
            }
            "kilo" => {
                if let Some(cfg) = read_json_opt(&files[0]) {
                    st.base_url = get_str(&cfg, &["auth", "openai-compatible", "baseUrl"]);
                    st.api_key_raw = get_str(&cfg, &["auth", "openai-compatible", "apiKey"]);
                    if let Some(m) = get_str(&cfg, &["auth", "openai-compatible", "model"]) {
                        st.models.insert("main".into(), m);
                    }
                }
            }
            "cline" => {
                if let Some(cfg) = read_json_opt(&files[0]) {
                    let provider = get_str(&cfg, &["actModeApiProvider"]);
                    st.active = Some(provider.as_deref() == Some("openai"));
                    st.base_url = get_str(&cfg, &["openAiBaseUrl"]);
                    if let Some(m) = get_str(&cfg, &["openAiModelId"]) {
                        st.models.insert("act".into(), m);
                    }
                    if let Some(m) = get_str(&cfg, &["planModeOpenAiModelId"]) {
                        st.models.insert("plan".into(), m);
                    }
                }
                if let Some(sec) = read_json_opt(&cline_secrets_path()) {
                    st.api_key_raw = get_str(&sec, &["openAiApiKey"]);
                }
            }
            "pi" => {
                if let Some(cfg) = read_json_opt(&files[0]) {
                    st.base_url = get_str(&cfg, &["providers", "9router", "baseUrl"]);
                    st.api_key_raw = get_str(&cfg, &["providers", "9router", "apiKey"]);
                    if let Some(models) = get_path(&cfg, &["providers", "9router", "models"])
                        .and_then(|v| v.as_array())
                    {
                        let ids: Vec<String> = models
                            .iter()
                            .filter_map(|m| {
                                m.as_str().map(|s| s.to_string()).or_else(|| {
                                    m.get("id").and_then(|v| v.as_str()).map(|s| s.to_string())
                                })
                            })
                            .collect();
                        if let Some(first) = ids.first() {
                            st.models.insert("main".into(), first.clone());
                        }
                        if ids.len() > 1 {
                            st.models.insert("available".into(), ids.join(", "));
                        }
                    }
                }
            }
            "omp" => {
                let text = std::fs::read_to_string(&files[0]).unwrap_or_default();
                if text.contains("9router:")
                    && text.contains("discovery:")
                    && text.contains("proxy")
                {
                    st.models
                        .insert("main".into(), "(all server models, via discovery)".into());
                    st.base_url = parse_yaml_scalar(&text, "baseUrl");
                    st.api_key_raw = parse_yaml_scalar(&text, "apiKey");
                    st.active = Some(true);
                }
            }
            _ => {}
        }
        Ok(())
    })();
    if let Err(e) = result {
        st.error = Some(format!("{e:#}"));
    }
    st.finish()
}

fn inspect_codex(path: &std::path::Path, st: &mut ToolStatus) -> Result<()> {
    let text = std::fs::read_to_string(path)?;
    if text.trim().is_empty() {
        return Ok(());
    }
    let doc: toml::Value = text.parse().context("parse codex toml")?;
    let model_provider = doc
        .get("model_provider")
        .and_then(|v| v.as_str())
        .unwrap_or_default()
        .to_string();
    st.active = Some(model_provider == "9router");
    if let Some(m) = doc.get("model").and_then(|v| v.as_str()) {
        st.models.insert("main".into(), m.to_string());
    }
    if let Some(m) = doc
        .get("agents")
        .and_then(|a| a.get("default_subagent_model"))
        .and_then(|v| v.as_str())
    {
        st.models.insert("subagent".into(), m.to_string());
    }
    if let Some(pv) = doc.get("model_providers").and_then(|p| p.get("9router")) {
        st.base_url = pv
            .get("base_url")
            .and_then(|v| v.as_str())
            .map(|s| s.to_string());
        if let Some(auth) = pv
            .get("http_headers")
            .and_then(|h| h.get("Authorization"))
            .and_then(|v| v.as_str())
        {
            st.api_key_raw = Some(auth.strip_prefix("Bearer ").unwrap_or(auth).to_string());
        }
    }
    Ok(())
}

/// Ambil nilai skalar YAML sederhana "key: value" pertama yang cocok (untuk file omp kecil).
fn parse_yaml_scalar(text: &str, key: &str) -> Option<String> {
    for line in text.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix(&format!("{key}:")) {
            let v = rest.trim().trim_matches('"').trim_matches('\'');
            if !v.is_empty() {
                return Some(v.to_string());
            }
        }
    }
    None
}

// ---------- Write (connect) ----------

/// Pasang konfigurasi 9router ke satu tool sesuai spec legacy.
pub fn apply_tool(id: &str, ctx: &ToolCtx) -> Result<ToolStatus> {
    let base_v1 = v1(&ctx.base_url);
    match id {
        "claude" => {
            let path = claude_path();
            let mut cfg = read_json_opt(&path).unwrap_or_else(|| json!({}));
            obj_mut(&mut cfg).insert("hasCompletedOnboarding".into(), json!(true));
            let env = ensure_parent_obj(&mut cfg, "env");
            env.insert("ANTHROPIC_BASE_URL".into(), json!(base_v1));
            env.insert("ANTHROPIC_AUTH_TOKEN".into(), json!(ctx.api_key));
            for (tier, env_key) in [
                ("fable", "ANTHROPIC_DEFAULT_FABLE_MODEL"),
                ("opus", "ANTHROPIC_DEFAULT_OPUS_MODEL"),
                ("sonnet", "ANTHROPIC_DEFAULT_SONNET_MODEL"),
                ("haiku", "ANTHROPIC_DEFAULT_HAIKU_MODEL"),
            ] {
                match ctx.claude_models.get(tier).and_then(|v| v.as_ref()) {
                    Some(model) => {
                        env.insert(env_key.into(), json!(model));
                    }
                    None => {
                        env.remove(env_key);
                    }
                }
            }
            write_json(&path, &cfg)?;
        }
        "codex" => {
            let model = ctx.model.clone().unwrap_or_default();
            let path = codex_path();
            let mut doc: toml::Value = if path.exists() {
                std::fs::read_to_string(&path)?
                    .parse()
                    .unwrap_or_else(|_| toml::Value::Table(Default::default()))
            } else {
                toml::Value::Table(Default::default())
            };
            let table = doc
                .as_table_mut()
                .context("codex config root must be a table")?;
            table.insert("model".into(), toml::Value::String(model.clone()));
            table.insert(
                "model_provider".into(),
                toml::Value::String("9router".into()),
            );
            let mut provider = toml::value::Table::new();
            provider.insert("name".into(), toml::Value::String("9Router".into()));
            provider.insert("base_url".into(), toml::Value::String(base_v1.clone()));
            provider.insert("wire_api".into(), toml::Value::String("responses".into()));
            let mut headers = toml::value::Table::new();
            headers.insert(
                "Authorization".into(),
                toml::Value::String(format!("Bearer {}", ctx.api_key)),
            );
            provider.insert("http_headers".into(), toml::Value::Table(headers));
            let providers = table
                .entry("model_providers")
                .or_insert_with(|| toml::Value::Table(Default::default()));
            if !providers.is_table() {
                *providers = toml::Value::Table(Default::default());
            }
            providers
                .as_table_mut()
                .unwrap()
                .insert("9router".into(), toml::Value::Table(provider));
            let agents = table
                .entry("agents")
                .or_insert_with(|| toml::Value::Table(Default::default()));
            if !agents.is_table() {
                *agents = toml::Value::Table(Default::default());
            }
            let agents = agents.as_table_mut().unwrap();
            agents.insert("default_subagent_model".into(), toml::Value::String(model));
            agents.remove("subagent");
            write_file_0600(&path, &doc.to_string())?;
        }
        "opencode" => {
            let model = ctx.model.clone().unwrap_or_default();
            let path = opencode_path();
            let mut cfg = read_json_opt(&path).unwrap_or_else(|| json!({}));
            let provider_map = ensure_parent_obj(&mut cfg, "provider");
            let existing = provider_map
                .get("9router")
                .cloned()
                .unwrap_or_else(|| json!({"npm": "@ai-sdk/openai-compatible"}));
            let mut entry = existing;
            if entry.get("npm").is_none() {
                entry["npm"] = json!("@ai-sdk/openai-compatible");
            }
            entry["options"] = json!({"baseURL": base_v1, "apiKey": ctx.api_key});
            entry["models"] = json!({model.clone(): {"name": model, "modalities": {"input": ["text", "image"], "output": ["text"]}}});
            provider_map.insert("9router".into(), entry);
            cfg["model"] = json!(format!("9router/{model}"));
            let agent = ensure_parent_obj(&mut cfg, "agent");
            agent.insert("explorer".into(), json!({"description": "Fast explorer subagent for codebase exploration", "mode": "subagent", "model": format!("9router/{model}")}));
            write_json(&path, &cfg)?;
        }
        "droid" => {
            let model = ctx.model.clone().unwrap_or_default();
            let path = droid_path();
            let mut cfg = read_json_opt(&path).unwrap_or_else(|| json!({}));
            let mut models: Vec<Value> = cfg
                .get("customModels")
                .and_then(|v| v.as_array().cloned())
                .unwrap_or_default();
            models.retain(|e| {
                !e.get("id")
                    .and_then(|v| v.as_str())
                    .map(|s| s.starts_with("custom:9Router"))
                    .unwrap_or(false)
            });
            let entry = json!({
                "model": model, "id": "custom:9Router-0", "index": 0, "baseUrl": base_v1,
                "apiKey": ctx.api_key, "displayName": model, "maxOutputTokens": 131072,
                "noImageSupport": false, "provider": "openai"
            });
            models.insert(0, entry);
            for (i, m) in models.iter_mut().enumerate() {
                m["index"] = json!(i);
            }
            cfg["customModels"] = Value::Array(models);
            write_json(&path, &cfg)?;
        }
        "crush" => {
            let model = ctx.model.clone().unwrap_or_default();
            let path = crush_path();
            let mut cfg = read_json_opt(&path).unwrap_or_else(|| json!({}));
            let providers = ensure_parent_obj(&mut cfg, "providers");
            providers.insert(
                "9router".into(),
                json!({
                    "type": "openai-compat", "base_url": base_v1, "api_key": ctx.api_key,
                    "models": [{"id": model, "name": model, "context_window": 128000}]
                }),
            );
            write_json(&path, &cfg)?;
        }
        "kilo" => {
            let model = ctx.model.clone().unwrap_or_default();
            let path = kilo_path();
            let mut cfg = read_json_opt(&path).unwrap_or_else(|| json!({}));
            let auth = ensure_parent_obj(&mut cfg, "auth");
            auth.insert("openai-compatible".into(), json!({"type": "api-key", "apiKey": ctx.api_key, "baseUrl": base_v1, "model": model}));
            write_json(&path, &cfg)?;
        }
        "cline" => {
            let model = ctx.model.clone().unwrap_or_default();
            let state_path = cline_state_path();
            let mut cfg = read_json_opt(&state_path).unwrap_or_else(|| json!({}));
            let m = obj_mut(&mut cfg);
            m.insert("actModeApiProvider".into(), json!("openai"));
            m.insert("planModeApiProvider".into(), json!("openai"));
            m.insert(
                "openAiBaseUrl".into(),
                json!(ctx.base_url.trim_end_matches('/')),
            );
            m.insert("openAiModelId".into(), json!(model.clone()));
            m.insert("planModeOpenAiModelId".into(), json!(model));
            write_json(&state_path, &cfg)?;
            let secrets_path = cline_secrets_path();
            let mut sec = read_json_opt(&secrets_path).unwrap_or_else(|| json!({}));
            obj_mut(&mut sec).insert("openAiApiKey".into(), json!(ctx.api_key));
            write_json(&secrets_path, &sec)?;
        }
        "pi" => {
            let model = ctx.model.clone().unwrap_or_default();
            let path = pi_path();
            let mut cfg = read_json_opt(&path).unwrap_or_else(|| json!({}));
            let providers = ensure_parent_obj(&mut cfg, "providers");
            let mut entry = providers
                .get("9router")
                .cloned()
                .unwrap_or_else(|| json!({}));
            if !entry.is_object() {
                entry = json!({});
            }
            entry["baseUrl"] = json!(base_v1);
            entry["apiKey"] = json!(ctx.api_key);
            entry["api"] = json!("openai-completions");
            entry["models"] =
                json!([{"id": model, "name": model, "contextWindow": 128000, "maxTokens": 16384}]);
            providers.insert("9router".into(), entry);
            write_json(&path, &cfg)?;
        }
        "omp" => {
            let path = omp_path();
            let existing = std::fs::read_to_string(&path).unwrap_or_default();
            let cleaned = strip_omp_provider_block(&existing);
            let block = format!(
                "providers:\n  9router:\n    baseUrl: {}\n    apiKey: {}\n    api: openai-completions\n    authHeader: true\n    disableStrictTools: true\n    discovery:\n      type: proxy\n",
                base_v1, ctx.api_key
            );
            let content = if cleaned.trim().is_empty() {
                block
            } else {
                format!(
                    "{}{}",
                    cleaned.trim_end(),
                    if cleaned.ends_with('\n') {
                        "\n"
                    } else {
                        "\n\n"
                    }
                ) + &block
            };
            write_file_0600(&path, &content)?;
        }
        _ => return Err(anyhow::anyhow!("unknown tool: {id}")),
    }
    Ok(inspect_tool(id))
}

/// Hapus blok `  9router:` di bawah `providers:` dari teks YAML omp (indentasi 2 spasi).
fn strip_omp_provider_block(text: &str) -> String {
    let mut out: Vec<&str> = Vec::new();
    let mut skipping = false;
    for line in text.lines() {
        if line == "  9router:" {
            skipping = true;
            continue;
        }
        if skipping
            && (line.starts_with("  ") && !line.starts_with("    ") && !line.trim().is_empty())
        {
            skipping = false;
        }
        if !skipping {
            out.push(line);
        }
    }
    // Bila providers: menjadi kosong, buang juga baris providers: terakhir.
    while out
        .last()
        .map(|l| l.trim() == "providers:")
        .unwrap_or(false)
    {
        out.pop();
    }
    out.join("\n")
}

// ---------- Reset ----------

/// Lepaskan konfigurasi 9router dari satu tool. Mengembalikan true bila ada yang diubah.
pub fn reset_tool(id: &str) -> Result<bool> {
    match id {
        "claude" => {
            let path = claude_path();
            let Some(mut cfg) = read_json_opt(&path) else {
                return Ok(false);
            };
            let mut touched = remove_keys(&mut cfg, &["__never__"]); // placeholder no-op
            if let Some(env) = cfg.get_mut("env").and_then(|v| v.as_object_mut()) {
                touched = true;
                for k in [
                    "ANTHROPIC_BASE_URL",
                    "ANTHROPIC_AUTH_TOKEN",
                    "ANTHROPIC_MODEL",
                    "ANTHROPIC_DEFAULT_FABLE_MODEL",
                    "ANTHROPIC_DEFAULT_OPUS_MODEL",
                    "ANTHROPIC_DEFAULT_SONNET_MODEL",
                    "ANTHROPIC_DEFAULT_HAIKU_MODEL",
                ] {
                    env.remove(k);
                }
                if env.is_empty() {
                    cfg.as_object_mut().unwrap().remove("env");
                }
            }
            if touched {
                write_json(&path, &cfg)?;
            }
            Ok(touched)
        }
        "codex" => {
            let path = codex_path();
            if !path.exists() {
                return Ok(false);
            }
            let text = std::fs::read_to_string(&path)?;
            if text.trim().is_empty() {
                return Ok(false);
            }
            let mut doc: toml::Value = text
                .parse()
                .unwrap_or_else(|_| toml::Value::Table(Default::default()));
            let Some(table) = doc.as_table_mut() else {
                return Ok(false);
            };
            let mut touched = false;
            if table.get("model_provider").and_then(|v| v.as_str()) == Some("9router") {
                table.remove("model");
                table.remove("model_provider");
                touched = true;
            }
            if let Some(providers) = table
                .get_mut("model_providers")
                .and_then(|v| v.as_table_mut())
            {
                if providers.remove("9router").is_some() {
                    touched = true;
                }
                if providers.is_empty() {
                    table.remove("model_providers");
                }
            }
            if let Some(agents) = table.get_mut("agents").and_then(|v| v.as_table_mut()) {
                if agents.remove("default_subagent_model").is_some()
                    || agents.remove("subagent").is_some()
                {
                    touched = true;
                }
                if agents.is_empty() {
                    table.remove("agents");
                }
            }
            if touched {
                write_file_0600(&path, &doc.to_string())?;
            }
            Ok(touched)
        }
        "opencode" => {
            let path = opencode_path();
            let Some(mut cfg) = read_json_opt(&path) else {
                return Ok(false);
            };
            let mut touched = false;
            if let Some(providers) = cfg.get_mut("provider").and_then(|v| v.as_object_mut()) {
                if providers.remove("9router").is_some() {
                    touched = true;
                }
                if providers.is_empty() {
                    cfg.as_object_mut().unwrap().remove("provider");
                }
            }
            if let Some(m) = cfg
                .get("model")
                .and_then(|v| v.as_str())
                .map(|s| s.starts_with("9router/"))
            {
                if m {
                    cfg.as_object_mut().unwrap().remove("model");
                    touched = true;
                }
            }
            if let Some(explorer_model) = get_str(&cfg, &["agent", "explorer", "model"]) {
                if explorer_model.starts_with("9router/") {
                    if let Some(agent) = cfg.get_mut("agent").and_then(|v| v.as_object_mut()) {
                        agent.remove("explorer");
                        touched = true;
                        if agent.is_empty() {
                            cfg.as_object_mut().unwrap().remove("agent");
                        }
                    }
                }
            }
            if touched {
                write_json(&path, &cfg)?;
            }
            Ok(touched)
        }
        "droid" => {
            let path = droid_path();
            let Some(mut cfg) = read_json_opt(&path) else {
                return Ok(false);
            };
            let before = cfg
                .get("customModels")
                .and_then(|v| v.as_array())
                .map(|a| a.len())
                .unwrap_or(0);
            if let Some(arr) = cfg.get_mut("customModels").and_then(|v| v.as_array_mut()) {
                arr.retain(|e| {
                    !e.get("id")
                        .and_then(|v| v.as_str())
                        .map(|s| s.starts_with("custom:9Router"))
                        .unwrap_or(false)
                });
                if arr.is_empty() {
                    cfg.as_object_mut().unwrap().remove("customModels");
                }
            }
            let after = cfg
                .get("customModels")
                .and_then(|v| v.as_array())
                .map(|a| a.len())
                .unwrap_or(0);
            let touched = after != before;
            if touched {
                write_json(&path, &cfg)?;
            }
            Ok(touched)
        }
        "crush" => {
            let path = crush_path();
            let Some(mut cfg) = read_json_opt(&path) else {
                return Ok(false);
            };
            let mut touched = false;
            if let Some(providers) = cfg.get_mut("providers").and_then(|v| v.as_object_mut()) {
                if providers.remove("9router").is_some() {
                    touched = true;
                }
                if providers.is_empty() {
                    cfg.as_object_mut().unwrap().remove("providers");
                }
            }
            if touched {
                write_json(&path, &cfg)?;
            }
            Ok(touched)
        }
        "kilo" => {
            let path = kilo_path();
            let Some(mut cfg) = read_json_opt(&path) else {
                return Ok(false);
            };
            let mut touched = false;
            if let Some(auth) = cfg.get_mut("auth").and_then(|v| v.as_object_mut()) {
                if auth.remove("openai-compatible").is_some() || auth.remove("9router").is_some() {
                    touched = true;
                }
            }
            if touched {
                write_json(&path, &cfg)?;
            }
            Ok(touched)
        }
        "cline" => {
            let state_path = cline_state_path();
            let Some(mut cfg) = read_json_opt(&state_path) else {
                return Ok(false);
            };
            if get_str(&cfg, &["actModeApiProvider"]).as_deref() != Some("openai") {
                return Ok(false);
            }
            let m = obj_mut(&mut cfg);
            m.remove("openAiBaseUrl");
            m.remove("openAiModelId");
            m.remove("planModeOpenAiModelId");
            m.insert("actModeApiProvider".into(), json!("cline"));
            m.insert("planModeApiProvider".into(), json!("cline"));
            write_json(&state_path, &cfg)?;
            let secrets_path = cline_secrets_path();
            if let Some(mut sec) = read_json_opt(&secrets_path) {
                if sec
                    .as_object_mut()
                    .map(|o| o.remove("openAiApiKey").is_some())
                    .unwrap_or(false)
                {
                    write_json(&secrets_path, &sec)?;
                }
            }
            Ok(true)
        }
        "pi" => {
            let path = pi_path();
            let Some(mut cfg) = read_json_opt(&path) else {
                return Ok(false);
            };
            let mut touched = false;
            if let Some(providers) = cfg.get_mut("providers").and_then(|v| v.as_object_mut()) {
                if providers.remove("9router").is_some() {
                    touched = true;
                }
                if providers.is_empty() {
                    cfg.as_object_mut().unwrap().remove("providers");
                }
            }
            if touched {
                write_json(&path, &cfg)?;
            }
            Ok(touched)
        }
        "omp" => {
            let path = omp_path();
            if !path.exists() {
                return Ok(false);
            }
            let text = std::fs::read_to_string(&path)?;
            let cleaned = strip_omp_provider_block(&text);
            if cleaned == text {
                return Ok(false);
            }
            write_file_0600(&path, &cleaned)?;
            Ok(true)
        }
        _ => Err(anyhow::anyhow!("unknown tool: {id}")),
    }
}
