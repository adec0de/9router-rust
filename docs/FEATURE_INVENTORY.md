# Feature Inventory & Parity Checklist — 9Router Rust

Sumber kebenaran rute: `audit/legacy-routes-manifest.json` (208 rute Next).
Status: ✅ terimplementasi & diuji · 🟡 terimplementasi parsial (transport inti jalan,
eksekutor khusus menyusul) · ⛔ 501 eksplisit dengan alasan (bukan mock) · ➕ fitur baru Rust.

## A. Gateway publik (`/v1/*`, `/api/v1/*`, rewrite lama)

| Rute legacy | Rust | Status | Catatan |
|---|---|---|---|
| GET `/v1/models`, `/v1/models/info`, `/v1/models/{id}` | sama | ✅ | Dari catalog+combo+custom; disaring hiddenModels per key |
| POST `/v1/chat/completions` (+stream) | sama | ✅ | Fallback combo/koneksi, cooldown 429/5xx, RTK, semantic cache, usage |
| POST `/api/v1/api/chat` | `/v1/api/chat` | ✅ | Alias chat |
| POST `/v1/messages`, `/v1/messages/count_tokens` | sama | ✅ | Anthropic↔OpenAI; count_tokens heuristik chars/4 |
| POST `/v1/responses`, `/v1/responses/compact`, `/responses`, `/codex/*` | sama | ✅ | Terjemahan Responses↔Chat; compact = ringkasan |
| POST `/v1/embeddings`, `/v1/images/generations` | sama | ✅ | Passthrough OpenAI-compat per koneksi |
| POST `/v1/audio/speech`, GET `/v1/audio/voices` | sama | ✅ | Passthrough; voices via GET upstream |
| POST `/v1/audio/transcriptions` | sama | ✅ | Multipart diteruskan (model diganti upstream_model) |
| POST `/v1/videos/{generations,edits,extensions}`, GET `/v1/videos/{id}` | sama | ✅ | + header `x-9router-connection-id`; GET `/v1/videos/{id}/content` ➕ unduh file |
| POST `/v1/search` | sama | ✅ | Generik `/search`; Tavily/Exa bentuk khusus |
| POST `/v1/web/fetch` | sama | ✅ | SSRF guard (tolak IP privat kecuali env), HTML→teks |
| POST `/v1/systemone` | sama | 🟡 | Diperlakukan sebagai chat alias dengan model bawaan |
| GET `/v1beta/models`, POST `...{model}:generateContent/streamGenerateContent` | sama (+`/api/v1beta`) | ✅ | Gemini native ↔ kanonis OpenAI |
| Rewrite `/v1/v1/*` | sebagian eksplisit | 🟡 | models/chat/responses/messages; sisanya 404 JSON |

## B. Dashboard API (`/api/*`)

| Kelompok | Rute | Status | Catatan |
|---|---|---|---|
| Health/version | `health`, `version`, `version/update` (POST), `version/shutdown`, `shutdown` | ✅/🟡 | update: channel cargo (tidak ada registry npm) |
| Init/auth | `auth/login,logout,status,reset-password`, `init`, `settings/require-login` | ✅ | Cookie `auth_token`, lockout eskalasi, mustChangePassword |
| OIDC | `auth/oidc/{start,callback,test}` | ✅ | PKCE S256, discovery, userinfo |
| SAML | `auth/saml/{metadata,start}` ✅ · `acs` ⛔ · `test` 🟡 | ⛔ ACS | Verifikasi XMLDSig wajib — sengaja 501 aman, lihat SECURITY.md |
| Settings | `settings` GET/PATCH, `settings/database`, `settings/proxy-test` | ✅ | Ganti password via current/new; backup VACUUM INTO; export subset |
| Keys | `keys`, `keys/[id]` | ✅ | Format `sk-{machineId}-{keyId6}-{crc8}` legacy; limits lengkap |
| Plans | (tidak ada rute legacy; tabel ada) | ➕ | CRUD additive dari tabel `plans` |
| Providers | `providers`, `providers/[id]{,/models,/overrides,/test,/test-models}`, `providers/{validate,test-batch,client,suggested-models,kilo/free-models}` | ✅/🟡 | test = GET /models upstream; kilo fallback catalog |
| Web login | `providers/web-login` | ⛔ 501 | Butuh browser automation (playwright) — token import tersedia |
| Provider nodes | `provider-nodes`, `provider-nodes/[id]`, `provider-nodes/validate` | ✅ | Node custom OpenAI-compat dapat di-route gateway |
| Proxy pools | `proxy-pools`, `proxy-pools/[id]{,/test}` | ✅ | Test fetch nyata lewat proxy |
| Proxy deploy | `proxy-pools/{cloudflare,deno,netlify,vercel}-deploy` | ⛔ 501 | Butuh CLI/token platform; tambah manual |
| OAuth generik | `oauth/[provider]/[action]`, `oauth/[provider]/authorize` | ✅/🟡 | xAI, Codex, Qoder nyata; provider lain 501 |
| OAuth spesifik | codex import/bulk, grok-cli bulk, gitlab pat, iflow cookie, kiro {api-key,import*,social*}, cursor {import,auto-import}, zed, commandcode auto, xiaomi-mimo {api-key,auto-import,login/start·status·callback} | ✅/🟡/⛔ | social Kiro ⛔; auto-import membaca file lokal & melaporkan path yang dicoba |
| Combos | `combos`, `combos/[id]`, `combos/presets` | ✅ | Preset diturunkan dari katalog live |
| Models | `models`, `models/{availability,catalog-sync,custom,alias,disabled,test}`, `pricing`, `tags` | ✅ | Sync models.dev + ETag (interval 24 jam di scheduler) |
| Usage | `usage/{stats,history,chart,logs,providers,request-logs,request-details,stream,[connectionId]}` | ✅ | Stream = SSE broadcast |
| Quota reset | `usage/[connectionId]/{claude-reset,codex-reset-credits}` | ⛔ 501 | Provider tidak menyediakan API reset ke router |
| Tunnel | `tunnel/{status,enable,disable,tailscale-check,tailscale-enable,tailscale-disable,tailscale-install}` | ✅/🟡 | cloudflared nyata; tailscale funnel nyata; install manual (tidak curl\|sh) |
| Headroom | `headroom/{status,start,stop,restart,extras}`, `headroom/proxy/[...path]` | 🟡 | Proxy nyata; start butuh `headroomCommand`/binary |
| PxPipe | `pxpipe/{status,health,start,stop,restart,install,logs,stats}` | 🟡 | Start butuh `pxpipeCommand`; install manual (keamanan) |
| Translator | `translator/{load,save,translate,send,console-logs,console-logs/stream}` | ✅ | Translate/send lewat gateway internal |
| MCP | `mcp/[plugin]/{sse,message}` | ⛔ 501 | Jembatan plugin MCP tidak di-porting |
| Locale | `locale` | 🟡 | EN/ID di UI; endpoint simpan locale |
| Media voices | `media-providers/tts/{voices,{provider}/voices}` untuk elevenlabs/deepgram/inworld/minimax | 🟡 | Provider TTS khusus lain (edge-tts dll.) belum |
| CLI tools | `cli-tools/{all-statuses,*-settings}` 17 tool + profiles + cowork | ✅/🟡 | 9 tool inti penuh (tulis file asli); tool lain generik |
| Antigravity MITM alias | `cli-tools/antigravity-mitm{,/alias}` | ✅ | kv `mitmAlias` |

## C. Halaman dashboard legacy → Rust

`/` ✅ · `/login` ✅ · `/landing` ✅ · `/callback` ✅ ·
`/dashboard` ✅ · `basic-chat` ✅ · `cli-tools{,/[toolId]}` ✅ (daftar+quick setup) ·
`combos` ✅ · `console-log` ✅ · `endpoint` ✅ · `media-providers/*` 🟡 (voices) ·
`mitm` ✅ · `profile` ✅ · `providers{,/new,/[id]}` ✅ (modal, bukan rute terpisah) ·
`proxy-pools` ✅ · `pxpipe` ✅ · `quota` ✅ · `skills` ✅ ➕ · `token-saver` ✅ ·
`translator` ✅ · `usage` ✅ · `settings/pricing` ✅

## D. CLI

| Perintah | Status |
|---|---|
| `9router` (serve) `--port/--host/--no-browser/--log/--skip-update/--tray`, PID record, stop instance lama, banner LAN-exposed | ✅ (tray: warning jujur, tidak ada ikon) |
| Menu interaktif (Web UI/Terminal/Hide/Exit) | 🟡 `--tui` (menu angka: Web/Providers/Keys/Combos/Settings/Exit); `--background` untuk hide |
| `connect <url> --tools/--password/--save/--key-name/--api-key/--model/--{fable,opus,sonnet,haiku}/--print-env/--reset` | ✅ persis spec legacy (cookie `auth_token`, file `connect.env`, backup `.bak-9router`) |
| `show [tools] [--json]` | ✅ offline, mask first6…last4 |
| `xai video --prompt/--output/--model/--duration/--aspect-ratio/--resolution/--image/--timeout/--port/--host/--api-key` | ✅ create→poll (header connection-id)→unduh `.part` atomik |
| `doctor`, `migrate --from` | ➕ baru |

## E. Fitur baru Rust (fitur keren)

- ✅ Prometheus `/metrics` + counter request/error/token/cache.
- ✅ Semantic exact-match cache (kolom `semanticCacheEntries` kini benar-benar dipakai).
- ✅ Provider health EWMA (sukses/latensi) terekspos di usage koneksi.
- ✅ Free-tier radar: kesehatan 24 jam per provider ditulis scheduler ke `freeProviderRadar`.
- ✅ Prompt Skills: file markdown yang disuntikkan sebagai system prompt (toggle per skill).
- ✅ Webhook dispatch untuk notifikasi (tabel `webhookTargets` kini berfungsi).
- ✅ `doctor` & `migrate` subcommand; OpenAPI `/api/openapi.json` + `/api/docs`.
- ✅ Streaming SSE translator otomatis terkonversi antar format (OpenAI→Anthropic/Responses/Gemini).
- ✅ Audit hash-chain & security log untuk aksi sensitif.

## F. Yang sengaja tidak di-porting (dengan alasan)

1. **Eksekutor web-cookie/browser** (gemini-web, grok-web, deepseek-web PoW, chatgpt-web,
   perplexity-web, muse-web, uc-web, veo-free): butuh playwright + browser anti-deteksi;
   bundle lama tidak menyertakan source-nya. Import cookie/token tetap tersedia.
2. **Eksekutor khusus non-HTTP** (Cursor BidiAppend eventstream, Kiro Amazon eventstream,
   Antigravity cloudcode protobuf-ish, Bedrock SigV4, Vertex ADC): jalur API-key generik
   (OpenAI/Anthropic/Gemini transport) tetap jalan untuk provider yang punya transport tsb.
3. **SAML ACS**: menolak assertion tak terverifikasi lebih aman daripada menerima.
4. **Tray icon & self-updater npm**: tidak relevan untuk binary Rust; `--background` menggantikan tray-hide.
5. **30 bahasa i18n literal**: UI Rust EN/ID; locale endpoint tetap ada.

## G. Eksekutor provider: cakupan nyata

Gateway Rust mengeksekusi transport: **openai-chat**, **anthropic-messages**,
**openai-responses**, **gemini-native** untuk provider apa pun yang koneksinya
memiliki `baseUrl` (+apiKey/accessToken) atau termasuk registry KNOWN_PROVIDERS.
OAuth refresh otomatis untuk Google/xAI/Codex. Provider di luar itu (Cursor/Kiro/
Antigravity/Vertex/Bedrock native, web-cookie) membutuhkan koneksi dengan transport
kompatibel yang dipilih pemilik akun (mis. baseUrl Anthropic/OpenAI endpoint provider tsb)
atau menunggu porting eksekutor khusus — kegagalan ditampilkan sebagai error upstream asli, bukan hasil palsu.
