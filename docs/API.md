# Referensi API — 9Router Rust

Basis: `http://<host>:20128`. Dokumen mesin: `GET /api/openapi.json`, UI: `GET /api/docs`.

## Autentikasi

| Jalur | Mekanisme | Header/Cookie |
|---|---|---|
| Dashboard (`/api/*` sensitif) | JWT HS256 24 jam | Cookie `auth_token` atau `Authorization: Bearer <jwt>` atau header TUI `x-9r-cli-token` |
| Gateway (`/v1/*`) | API key `sk-{machineId}-{keyId6}-{crc8}` | `Authorization: Bearer sk-…` (atau JWT admin; atau tanpa key bila `requireApiKey=false`) |

Login: `POST /api/auth/login {"password":"…"}` → `{success, token}` + cookie.
Setup pertama: `POST /api/init {"password":"…"}` (localhost saja, hanya bila belum ada password).
Status: `GET /api/auth/status` → `{requireLogin, authMode, oidcConfigured, samlConfigured, hasPassword, loginMethod, authenticated}`.

## Gateway (OpenAI-compat)

```
GET  /v1/models                       → {object:"list", data:[{id,object:"model",owned_by}]}
GET  /v1/models/{id} | /v1/models/info?model=
POST /v1/chat/completions             {model, messages, stream?, tools?, max_tokens?, temperature?}
POST /v1/messages                     Anthropic Messages (model = alias/model)
POST /v1/messages/count_tokens        {input_tokens} (heuristik chars/4)
POST /v1/responses | /responses | /codex/{*}   Responses API
POST /v1/responses/compact            ringkasan konteks
POST /v1/embeddings | /v1/images/generations | /v1/audio/speech | /v1/search
POST /v1/audio/transcriptions         multipart/form-data (file + model)
GET  /v1/audio/voices?model=el/…
POST /v1/videos/generations|edits|extensions     → header x-9router-connection-id
GET  /v1/videos/{id}                  (header opsional x-connection-id)
GET  /v1/videos/{id}/content          unduh mp4 hasil generate
POST /v1/web/fetch {url, format?}     → teks bersih (SSRF guard)
POST /v1/systemone                    alias chat
GET  /v1beta/models                   Gemini list
POST /v1beta/models/{model}:generateContent | :streamGenerateContent?alt=sse
```

`model` = `"alias/model"` (alias adalah provider), nama combo, atau alias user
(`/api/models/alias`). Streaming: `stream:true` → SSE; format dikonversi otomatis
(OpenAI chunks untuk upstream Anthropic/Gemini/Responses; event Anthropic/Responses/Gemini
untuk client tsb). Header respons: `x-9r-provider`, `x-9r-model`, `x-9router-connection-id`.

Error gateway berbentuk OpenAI: `{"error":{"message","type","code"}}`; dashboard:
`{"success":false,"error":"…"}`.

## Dashboard API (ringkas)

| Area | Endpoint utama |
|---|---|
| Meta | `GET /api/health`, `GET /api/version`, `POST /api/version/update`, `POST /api/shutdown`, `GET /metrics` |
| Settings | `GET/PATCH /api/settings` (ganti password: `{currentPassword,newPassword}`), `GET /api/settings/require-login`, `GET/POST /api/settings/database {action:"backup"\|"export"}`, `POST /api/settings/proxy-test` |
| Keys | `GET/POST /api/keys`, `GET/PATCH/DELETE /api/keys/{id}` (POST → 201 `{key}`) |
| Providers | `GET/POST /api/providers`, `GET/PATCH/DELETE /api/providers/{id}`, `POST /api/providers/{id}/test`, `POST /api/providers/test-batch`, `POST /api/providers/validate`, `GET /api/providers/{id}/models`, `GET/POST /api/providers/{id}/overrides`, `GET /api/providers/client`, `GET /api/providers/suggested-models?provider=` |
| Nodes | `GET/POST /api/provider-nodes`, `POST /api/provider-nodes/validate`, `PATCH/DELETE /api/provider-nodes/{id}` |
| Proxy pools | `GET/POST /api/proxy-pools`, `POST /api/proxy-pools/{id}/test`, `PATCH/DELETE /api/proxy-pools/{id}` (deploy platform: 501) |
| OAuth | `GET/POST /api/oauth/{provider}/authorize`, `POST /api/oauth/{provider}/{exchange,poll,device-code}`, import spesifik (codex/cursor/kiro/zed/gitlab/iflow/commandcode/xiaomi-mimo/grok-cli) — detail di FEATURE_INVENTORY.md |
| Combos | `GET/POST /api/combos`, `GET /api/combos/presets`, `GET/PATCH/DELETE /api/combos/{id}` |
| Models | `GET /api/models?provider=&search=`, `GET /api/models/availability`, `GET/POST /api/models/catalog-sync`, `POST/DELETE /api/models/custom`, `POST/DELETE /api/models/alias`, `GET/POST /api/models/disabled`, `POST /api/models/test`, `GET/POST /api/pricing`, `GET /api/tags` |
| Usage | `GET /api/usage/{stats,history,chart,logs,providers,request-logs,request-details,stream}`, `GET /api/usage/{connectionId}` |
| Tunnel | `GET /api/tunnel/status`, `POST /api/tunnel/{enable,disable}`, `GET /api/tunnel/tailscale-check`, `POST /api/tunnel/{tailscale-enable,tailscale-disable,tailscale-install}` |
| Headroom/PxPipe | `GET /api/headroom/status`, `POST /api/headroom/{start,stop,restart}`, `GET /api/headroom/extras`, `ANY /api/headroom/proxy/{*path}`; pxpipe sejenis (`status/health/start/stop/restart/install/logs/stats`) |
| Translator | `GET /api/translator/load`, `POST /api/translator/{save,translate,send}`, `GET /api/translator/console-logs[/stream]` |
| CLI tools | `GET /api/cli-tools/all-statuses`, `GET/POST /api/cli-tools/{claude,codex,opencode,droid,crush,cline,pi,kilo,omp}-settings`, `GET/POST /api/cli-tools/antigravity-mitm[/alias]`, profiles & cowork kv |
| MITM | `GET /api/mitm/status`, `POST /api/mitm/{enable,disable}`, `GET/POST /api/mitm/aliases` |
| Skills | `GET/POST /api/skills`, `GET/DELETE /api/skills/{name}`, `POST /api/skills/active` |
| Observability | `GET /api/notifications`, `POST /api/notifications/{id}/read`, `POST /api/notifications/read-all`, `GET/POST /api/webhooks`, `GET /api/audit-log`, `GET /api/security-log`, `GET /api/guardrails`, `GET /api/quota/free-tier`, `GET /api/token-saver/stats` |
| Media | `GET /api/media-providers/tts/voices`, `GET /api/media-providers/tts/{elevenlabs,deepgram,inworld,minimax}/voices` |
| Locale | `GET/POST /api/locale` |

## CLI

```
9router-rust [--port N] [--host H] [--no-browser] [--log] [--tray] [--background] [--tui] [--skip-update] [--data-dir D]
9router-rust connect <url> [--tools a,b] [--password P] [--save] [--key-name N] [--api-key K]
                    [--model alias/model] [--fable M] [--opus M] [--sonnet M] [--haiku M] [--print-env] [--reset]
9router-rust show [tool...] [--tools a,b] [--json]
9router-rust xai video --prompt "..." [--output video.mp4] [--model xai/...] [--duration S]
                    [--aspect-ratio W:H] [--resolution R] [--image file|url] [--timeout SEC] [--port N] [--api-key K]
9router-rust doctor [--data-dir D] [-p N]
9router-rust migrate --from <legacy-db|dir> [--data-dir D]
```
