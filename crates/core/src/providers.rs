//! Registry provider bawaan: base URL default + format upstream + jenis auth.
//! Daftar ini diekstrak dari bundle legacy & README 9router 0.5.128 (40+ provider, 300+ alias di catalog).
//! Provider tanpa base URL dikenal di sini harus membawa `baseUrl` sendiri di data koneksi (openai-compatible custom) —
//! gateway menolak beroperasi tanpa itu daripada menebak URL (tidak ada mock).

/// Format upstream yang didukung gateway Rust.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UpstreamFormat {
    /// POST {base}/chat/completions (standar OpenAI & mayoritas provider kompatibel).
    OpenAiChat,
    /// POST {base}/v1/messages (Anthropic asli).
    AnthropicMessages,
    /// POST {base}/responses (OpenAI Responses / Codex).
    OpenAiResponses,
    /// POST {base}/v1beta/models/{model}:generateContent (Gemini API native).
    GeminiNative,
}

impl UpstreamFormat {
    pub fn parse(s: &str) -> Option<Self> {
        match s.to_ascii_lowercase().as_str() {
            "openai" | "openai-chat" | "chat-completions" => Some(Self::OpenAiChat),
            "anthropic" | "claude-messages" => Some(Self::AnthropicMessages),
            "responses" | "codex" => Some(Self::OpenAiResponses),
            "gemini" | "gemini-native" => Some(Self::GeminiNative),
            _ => None,
        }
    }
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::OpenAiChat => "openai",
            Self::AnthropicMessages => "anthropic",
            Self::OpenAiResponses => "responses",
            Self::GeminiNative => "gemini",
        }
    }
}

/// Metadata provider dikenal: base URL default (tanpa path endpoint) + format upstream.
pub struct ProviderDef {
    pub alias: &'static str,
    pub display_name: &'static str,
    pub default_base_url: Option<&'static str>,
    pub format: UpstreamFormat,
    /// `apikey` | `oauth` | `free` (tanpa kredensial) | `cookie`/`web` (butuh sesi browser — tidak didukung jalur API-key).
    pub auth_kind: &'static str,
}

const OAI: UpstreamFormat = UpstreamFormat::OpenAiChat;

/// Provider API-key utama (jalur yang benar-benar dapat dieksekusi gateway Rust).
pub const KNOWN_PROVIDERS: &[ProviderDef] = &[
    ProviderDef {
        alias: "openai",
        display_name: "OpenAI",
        default_base_url: Some("https://api.openai.com/v1"),
        format: UpstreamFormat::OpenAiResponses,
        auth_kind: "apikey",
    },
    ProviderDef {
        alias: "oai",
        display_name: "OpenAI (alias)",
        default_base_url: Some("https://api.openai.com/v1"),
        format: OAI,
        auth_kind: "apikey",
    },
    ProviderDef {
        alias: "anthropic",
        display_name: "Anthropic",
        default_base_url: Some("https://api.anthropic.com"),
        format: UpstreamFormat::AnthropicMessages,
        auth_kind: "apikey",
    },
    ProviderDef {
        alias: "cc",
        display_name: "Claude (compat)",
        default_base_url: Some("https://api.anthropic.com"),
        format: UpstreamFormat::AnthropicMessages,
        auth_kind: "apikey",
    },
    ProviderDef {
        alias: "gemini",
        display_name: "Google Gemini",
        default_base_url: Some("https://generativelanguage.googleapis.com"),
        format: UpstreamFormat::GeminiNative,
        auth_kind: "apikey",
    },
    ProviderDef {
        alias: "gmini",
        display_name: "Gemini (OpenAI-compat)",
        default_base_url: Some("https://generativelanguage.googleapis.com/v1beta/openai"),
        format: OAI,
        auth_kind: "apikey",
    },
    ProviderDef {
        alias: "groq",
        display_name: "Groq",
        default_base_url: Some("https://api.groq.com/openai/v1"),
        format: OAI,
        auth_kind: "apikey",
    },
    ProviderDef {
        alias: "openrouter",
        display_name: "OpenRouter",
        default_base_url: Some("https://openrouter.ai/api/v1"),
        format: OAI,
        auth_kind: "apikey",
    },
    ProviderDef {
        alias: "deepseek",
        display_name: "DeepSeek",
        default_base_url: Some("https://api.deepseek.com/v1"),
        format: OAI,
        auth_kind: "apikey",
    },
    ProviderDef {
        alias: "mistral",
        display_name: "Mistral",
        default_base_url: Some("https://api.mistral.ai/v1"),
        format: OAI,
        auth_kind: "apikey",
    },
    ProviderDef {
        alias: "cohere",
        display_name: "Cohere",
        default_base_url: Some("https://api.cohere.ai/v1"),
        format: OAI,
        auth_kind: "apikey",
    },
    ProviderDef {
        alias: "together",
        display_name: "Together AI",
        default_base_url: Some("https://api.together.xyz/v1"),
        format: OAI,
        auth_kind: "apikey",
    },
    ProviderDef {
        alias: "fireworks",
        display_name: "Fireworks AI",
        default_base_url: Some("https://api.fireworks.ai/inference/v1"),
        format: OAI,
        auth_kind: "apikey",
    },
    ProviderDef {
        alias: "cerebras",
        display_name: "Cerebras",
        default_base_url: Some("https://api.cerebras.ai/v1"),
        format: OAI,
        auth_kind: "apikey",
    },
    ProviderDef {
        alias: "sambanova",
        display_name: "SambaNova",
        default_base_url: Some("https://api.sambanova.ai/v1"),
        format: OAI,
        auth_kind: "apikey",
    },
    ProviderDef {
        alias: "nvidia",
        display_name: "NVIDIA NIM",
        default_base_url: Some("https://integrate.api.nvidia.com/v1"),
        format: OAI,
        auth_kind: "apikey",
    },
    ProviderDef {
        alias: "huggingface",
        display_name: "Hugging Face",
        default_base_url: Some("https://router.huggingface.co/v1"),
        format: OAI,
        auth_kind: "apikey",
    },
    ProviderDef {
        alias: "ollama",
        display_name: "Ollama (local)",
        default_base_url: Some("http://localhost:11434/v1"),
        format: OAI,
        auth_kind: "free",
    },
    ProviderDef {
        alias: "xai",
        display_name: "xAI / Grok",
        default_base_url: Some("https://api.x.ai/v1"),
        format: OAI,
        auth_kind: "oauth",
    },
    ProviderDef {
        alias: "qwen",
        display_name: "Qwen (DashScope compat)",
        default_base_url: Some("https://dashscope-intl.aliyuncs.com/compatible-mode/v1"),
        format: OAI,
        auth_kind: "apikey",
    },
    ProviderDef {
        alias: "glm",
        display_name: "GLM (Zhipu compat)",
        default_base_url: Some("https://open.bigmodel.cn/api/paas/v4"),
        format: OAI,
        auth_kind: "apikey",
    },
    ProviderDef {
        alias: "ocg",
        display_name: "OpenCode Go / Free",
        default_base_url: Some("https://opencode.ai/zen/v1"),
        format: OAI,
        auth_kind: "free",
    },
    ProviderDef {
        alias: "opencode",
        display_name: "OpenCode Free",
        default_base_url: None,
        format: OAI,
        auth_kind: "free",
    },
    ProviderDef {
        alias: "kr",
        display_name: "Kiro AI",
        default_base_url: None,
        format: UpstreamFormat::AnthropicMessages,
        auth_kind: "oauth",
    },
    ProviderDef {
        alias: "codex",
        display_name: "Muse (Responses)",
        default_base_url: Some("https://api.openai.com/v1"),
        format: UpstreamFormat::OpenAiResponses,
        auth_kind: "oauth",
    },
    ProviderDef {
        alias: "copilot",
        display_name: "Muse",
        default_base_url: Some("https://api.githubcopilot.com"),
        format: OAI,
        auth_kind: "oauth",
    },
    // Tambahan dari registry legacy 0.5.128 (base URL per transport yang terverifikasi di bundle).
    ProviderDef {
        alias: "cx",
        display_name: "Muse alias",
        default_base_url: Some("https://chatgpt.com/backend-api/codex"),
        format: UpstreamFormat::OpenAiResponses,
        auth_kind: "oauth",
    },
    ProviderDef {
        alias: "samba",
        display_name: "SambaNova",
        default_base_url: Some("https://api.sambanova.ai/v1"),
        format: OAI,
        auth_kind: "apikey",
    },
    ProviderDef {
        alias: "siliconflow",
        display_name: "SiliconFlow",
        default_base_url: Some("https://api.siliconflow.cn/v1"),
        format: OAI,
        auth_kind: "apikey",
    },
    ProviderDef {
        alias: "hf",
        display_name: "Hugging Face",
        default_base_url: Some("https://router.huggingface.co/v1"),
        format: OAI,
        auth_kind: "apikey",
    },
    ProviderDef {
        alias: "cf",
        display_name: "Cloudflare Workers AI",
        default_base_url: None,
        format: OAI,
        auth_kind: "apikey",
    },
    ProviderDef {
        alias: "vertex",
        display_name: "Google Vertex AI",
        default_base_url: Some("https://aiplatform.googleapis.com"),
        format: OAI,
        auth_kind: "oauth",
    },
    ProviderDef {
        alias: "br",
        display_name: "AWS Bedrock",
        default_base_url: None,
        format: OAI,
        auth_kind: "apikey",
    },
    ProviderDef {
        alias: "azure",
        display_name: "Azure OpenAI",
        default_base_url: None,
        format: OAI,
        auth_kind: "apikey",
    },
    ProviderDef {
        alias: "ollama-local",
        display_name: "Ollama Local",
        default_base_url: Some("http://localhost:11434/v1"),
        format: OAI,
        auth_kind: "free",
    },
    ProviderDef {
        alias: "volcengine-ark",
        display_name: "Volcengine Ark",
        default_base_url: Some("https://ark.cn-beijing.volces.com/api/v3"),
        format: OAI,
        auth_kind: "apikey",
    },
    ProviderDef {
        alias: "voyage",
        display_name: "Voyage AI",
        default_base_url: Some("https://api.voyageai.com/v1"),
        format: OAI,
        auth_kind: "apikey",
    },
    ProviderDef {
        alias: "tavily",
        display_name: "Tavily Search",
        default_base_url: Some("https://api.tavily.com"),
        format: OAI,
        auth_kind: "apikey",
    },
    ProviderDef {
        alias: "exa",
        display_name: "Exa Search",
        default_base_url: Some("https://api.exa.ai"),
        format: OAI,
        auth_kind: "apikey",
    },
    ProviderDef {
        alias: "elevenlabs",
        display_name: "ElevenLabs",
        default_base_url: Some("https://api.elevenlabs.io"),
        format: OAI,
        auth_kind: "apikey",
    },
    ProviderDef {
        alias: "el",
        display_name: "ElevenLabs",
        default_base_url: Some("https://api.elevenlabs.io"),
        format: OAI,
        auth_kind: "apikey",
    },
    ProviderDef {
        alias: "deepgram",
        display_name: "Deepgram",
        default_base_url: Some("https://api.deepgram.com"),
        format: OAI,
        auth_kind: "apikey",
    },
    ProviderDef {
        alias: "fal",
        display_name: "fal.ai",
        default_base_url: Some("https://fal.run"),
        format: OAI,
        auth_kind: "apikey",
    },
    ProviderDef {
        alias: "replicate",
        display_name: "Replicate",
        default_base_url: Some("https://api.replicate.com/v1"),
        format: OAI,
        auth_kind: "apikey",
    },
];

/// Seluruh alias provider legacy 0.5.128 (146 provider dari registry bundle chunk 168.js):
/// (alias, provider-id, kategori). Dipakai daftar provider dashboard & validasi.
/// Eksekusi upstream tetap membutuhkan baseUrl dari registry di atas atau dari data koneksi.
pub const PROVIDER_ALIASES: &[(&str, &str, &str)] = &[
    ("ag", "antigravity", "oauth"),
    ("cc", "claude", "oauth"),
    ("cx", "codex", "oauth"),
    ("gcli", "grok-cli", "oauth"),
    ("glm", "glm", "oauth"),
    ("kimi", "kimi", "oauth"),
    ("xiaomi-mimo", "xiaomi-mimo", "oauth"),
    ("cl", "cline", "oauth"),
    ("clinepass", "clinepass", "oauth"),
    ("cu", "cursor", "oauth"),
    ("gh", "github", "oauth"),
    ("if", "iflow", "oauth"),
    ("kc", "kilocode", "oauth"),
    ("qd", "qoder", "oauth"),
    ("qdcn", "qoder-cn", "oauth"),
    ("xai", "xai", "oauth"),
    ("zd", "zed", "oauth"),
    ("cbcn", "codebuddy-cn", "oauth"),
    ("cbai", "codebuddy-intl", "oauth"),
    ("muse", "muse", "oauth"),
    ("mm", "minimax-code", "oauth"),
    ("mmg", "minimax-code-global", "oauth"),
    ("gc", "gemini-cli", "free"),
    ("kr", "kiro", "free"),
    ("mmf", "mimo-free", "free"),
    ("oc", "opencode", "free"),
    ("grok-web", "grok-web", "webCookie"),
    ("perplexity-web", "perplexity-web", "webCookie"),
    ("deepseek-web", "deepseek-web", "webCookie"),
    ("gemini-web", "gemini-web", "webCookie"),
    ("muse-web", "muse-web", "webCookie"),
    ("chatgpt-web", "chatgpt-web", "webCookie"),
    ("uc", "uc-web", "webCookie"),
    ("searxng", "searxng", "freeTier"),
    ("byteplus", "byteplus", "freeTier"),
    ("cloudflare-ai", "cloudflare-ai", "freeTier"),
    ("coqui", "coqui", "freeTier"),
    ("edge-tts", "edge-tts", "freeTier"),
    ("gemini", "gemini", "freeTier"),
    ("google-tts", "google-tts", "freeTier"),
    ("kimchi", "kimchi", "freeTier"),
    ("local-device", "local-device", "freeTier"),
    ("nvidia", "nvidia", "freeTier"),
    ("ollama", "ollama", "freeTier"),
    ("openrouter", "openrouter", "freeTier"),
    ("vertex", "vertex", "freeTier"),
    ("poolside", "poolside", "freeTier"),
    ("nous", "nous", "freeTier"),
    ("af", "api-airforce", "freeTier"),
    ("bzl", "bazaarlink", "freeTier"),
    ("kgw", "kilo-gateway", "freeTier"),
    ("agnes", "agnes", "freeTier"),
    ("tortoise", "tortoise", "freeTier"),
    ("deepseek", "deepseek", "apikey"),
    ("minimax-cn", "minimax-cn", "apikey"),
    ("minimax", "minimax", "apikey"),
    ("xiaomi-tokenplan", "xiaomi-tokenplan", "apikey"),
    ("alitp-intl", "alitp-intl", "apikey"),
    ("alicode-intl", "alicode-intl", "apikey"),
    ("alicode", "alicode", "apikey"),
    ("anthropic", "anthropic", "apikey"),
    ("assemblyai", "assemblyai", "apikey"),
    ("polly", "aws-polly", "apikey"),
    ("azure", "azure", "apikey"),
    ("black-forest-labs", "black-forest-labs", "apikey"),
    ("blackbox", "blackbox", "apikey"),
    ("brave", "brave-search", "apikey"),
    ("cartesia", "cartesia", "apikey"),
    ("cerebras", "cerebras", "apikey"),
    ("chutes", "chutes", "apikey"),
    ("cohere", "cohere", "apikey"),
    ("comfyui", "comfyui", "apikey"),
    ("commandcode", "commandcode", "apikey"),
    ("deepgram", "deepgram", "apikey"),
    ("el", "elevenlabs", "apikey"),
    ("exa", "exa", "apikey"),
    ("fal-ai", "fal-ai", "apikey"),
    ("featherless", "featherless", "apikey"),
    ("firecrawl", "firecrawl", "apikey"),
    ("fireworks", "fireworks", "apikey"),
    ("gpse", "google-pse", "apikey"),
    ("groq", "groq", "apikey"),
    ("huggingface", "huggingface", "apikey"),
    ("hyperbolic", "hyperbolic", "apikey"),
    ("inworld", "inworld", "apikey"),
    ("jina", "jina-ai", "apikey"),
    ("jina-reader", "jina-reader", "apikey"),
    ("qianfan", "baidu", "apikey"),
    ("llm7", "llm7", "apikey"),
    ("mistral", "mistral", "apikey"),
    ("nanobanana", "nanobanana", "apikey"),
    ("nebius", "nebius", "apikey"),
    ("ollama-local", "ollama-local", "apikey"),
    ("ollama-search", "ollama-search", "apikey"),
    ("openai", "openai", "apikey"),
    ("opencode-go", "opencode-go", "apikey"),
    ("ocz", "opencode-zen", "apikey"),
    ("perplexity", "perplexity", "apikey"),
    ("perplexity-agent", "perplexity-agent", "apikey"),
    ("playht", "playht", "apikey"),
    ("recraft", "recraft", "apikey"),
    ("runwayml", "runwayml", "apikey"),
    ("sdwebui", "sdwebui", "apikey"),
    ("searchapi", "searchapi", "apikey"),
    ("serper", "serper", "apikey"),
    ("siliconflow", "siliconflow", "apikey"),
    ("sensenova", "sensenova", "apikey"),
    ("sensenova-intl", "sensenova-intl", "apikey"),
    ("stability-ai", "stability-ai", "apikey"),
    ("tavily", "tavily", "apikey"),
    ("together", "together", "apikey"),
    ("topaz", "topaz", "apikey"),
    ("venice", "venice", "apikey"),
    ("vercel-ai-gateway", "vercel-ai-gateway", "apikey"),
    ("vertex-partner", "vertex-partner", "apikey"),
    ("volcengine-ark", "volcengine-ark", "apikey"),
    ("voyage-ai", "voyage-ai", "apikey"),
    ("youcom", "youcom", "apikey"),
    ("alims-intl", "alims-intl", "apikey"),
    ("bm", "bluesminds", "apikey"),
    ("glm-cn", "glm-cn", "apikey"),
    ("samba", "sambanova", "apikey"),
    ("hunyuan", "tencent", "apikey"),
    ("morph", "morph", "apikey"),
    ("tokenrouter", "tokenrouter", "apikey"),
    ("selfhosted-stt", "selfhosted-stt", "apikey"),
    ("selfhosted-tts", "selfhosted-tts", "apikey"),
    ("selfhosted-embedding", "selfhosted-embedding", "apikey"),
    ("fish", "fish-audio", "apikey"),
    ("xquik", "xquik", "apikey"),
    ("tokenharbor", "tokenharbor", "apikey"),
    ("dahl", "dahl", "apikey"),
    ("atria", "atria", "apikey"),
    ("bai", "bai", "apikey"),
    ("tinyfish", "tinyfish", "apikey"),
    ("v1m", "v1m", "apikey"),
    ("br", "bedrock", "apikey"),
    ("brx", "bedrock-xai", "apikey"),
    ("veoaifree-web", "veoaifree-web", "apikey"),
    ("runcrate", "runcrate", "apikey"),
    ("nace", "nace", "apikey"),
    ("synthetic", "synthetic", "apikey"),
    ("opendesign-go", "opendesign-go", "apikey"),
    ("deeprelay", "deeprelay", "apikey"),
    ("qwencloud", "qwencloud", "apikey"),
];

/// Cari definisi provider dari alias (case-insensitive).
pub fn lookup(alias: &str) -> Option<&'static ProviderDef> {
    KNOWN_PROVIDERS
        .iter()
        .find(|p| p.alias.eq_ignore_ascii_case(alias))
}

/// Tentukan format upstream dari data koneksi, lalu alias provider, lalu default OpenAI-compat.
pub fn resolve_format(data: &serde_json::Value, provider_alias: &str) -> UpstreamFormat {
    for key in ["format", "apiFormat", "upstreamFormat", "type"] {
        if let Some(f) = data
            .get(key)
            .and_then(|v| v.as_str())
            .and_then(UpstreamFormat::parse)
        {
            return f;
        }
    }
    lookup(provider_alias)
        .map(|p| p.format)
        .unwrap_or(UpstreamFormat::OpenAiChat)
}

/// Tentukan base URL upstream: data koneksi didahulukan, lalu default registry.
pub fn resolve_base_url(data: &serde_json::Value, provider_alias: &str) -> Option<String> {
    for key in ["baseUrl", "baseURL", "apiBase", "endpoint", "url"] {
        if let Some(u) = data.get(key).and_then(|v| v.as_str()) {
            let u = u.trim().trim_end_matches('/');
            if !u.is_empty() {
                return Some(u.to_string());
            }
        }
    }
    lookup(provider_alias)
        .and_then(|p| p.default_base_url)
        .map(|s| s.to_string())
}

/// Ekstrak kredensial upstream dari data koneksi (berbagai nama field legacy).
/// Mengembalikan (apiKey, accessToken) — mana pun yang tersedia.
pub fn extract_credentials(data: &serde_json::Value) -> (Option<String>, Option<String>) {
    let get = |keys: &[&str]| {
        keys.iter().find_map(|k| {
            data.get(*k)
                .and_then(|v| v.as_str())
                .filter(|s| !s.trim().is_empty())
                .map(|s| s.to_string())
        })
    };
    let api_key = get(&["apiKey", "api_key", "key", "token", "secret"]);
    let access = get(&["accessToken", "access_token", "oauthToken", "sessionToken"]);
    (api_key, access)
}
