# Audit Aplikasi Legacy — 9Router 0.5.128

Tanggal audit: 2026-12-17. Metode: inspeksi instalasi global
`/usr/local/lib/node_modules/9router` (symlink `/usr/local/sbin/9router`),
manifest rute `.next-cli-build/app-path-routes-manifest.json`, skema SQLite live
`~/.9router/db/data.sqlite`, file sumber yang tidak ter-bundle (`src/cli/**`,
sebagian `app/src/**`, `src/mitm/server.js` ter-bundle), dan chunk server Next.js
untuk registry provider/settings/auth. Source repository upstream tidak tersedia
di mesin ini; paket npm yang terpasang adalah satu-satunya sumber kebenaran.

## 1. Identitas & bentuk distribusi

| Aspek | Nilai |
|---|---|
| Nama/paket | `9router` npm, versi `0.5.128`, MIT |
| Launcher | `cli.js` (Node, 945 baris): spawn server standalone, PID record `~/.9router/launcher.pid`, spinner/menu interaktif, tray (systray2/PowerShell), restart-on-crash maks 2x |
| Runtime server | Next.js 16.4.6 standalone (`app/server.js` + `.next-cli-build/`), React 19.2, di belakang wrapper `custom-server.js` (sanitasi header `x-9r-real-ip`/peer-token) |
| Bahasa | JavaScript/TypeScript ter-bundle (minified) + CLI JS tidak ter-bundle |
| Data dir | `~/.9router` (Win: `%APPDATA%/9router`), Docker: `DATA_DIR` |
| DB | SQLite satu file `db/data.sqlite` (WAL terlihat: `-wal/-shm`), adapter berganti: better-sqlite3 → sql.js → bun:sqlite → node:sqlite; runtime deps dijahit ke `~/.9router/runtime/node_modules` oleh `hooks/sqliteRuntime.js` |
| Port default | 20128 (dashboard & gateway), MITM 443, updater helper 20129 |
| Tanpa server saat ini | Proses tidak berjalan saat audit (probe `127.0.0.1:20128` refused); PID record lama masih ada |

## 2. Arsitektur legacy

```
CLI (Node) ──spawn──▶ Next standalone (custom-server.js → server.js)
                        ├─ Dashboard React (/_dashboard_*, /login, /landing)
                        ├─ API dashboard /api/* (208 rute, lihat FEATURE_INVENTORY.md)
                        ├─ Gateway /api/v1/* (+ rewrites /v1/*, /codex/*, /responses, /v1beta/*)
                        ├─ Eksekutor provider (open-sse): format openai/claude/gemini/
                        │   responses/codex/antigravity/kiro/cursor/vertex + web-cookie browser
                        ├─ SQLite (settings blob JSON, providerConnections, combos,
                        │   apiKeys, usageHistory, kv, auditLog hash-chain, … 36 tabel)
                        ├─ MITM terpisah (src/mitm/server.js, port 443, CA sendiri,
                        │   edit /etc/hosts, intercept antigravity/copilot/kiro/cursor)
                        └─ Scheduler: backgroundTokenRefresh (5 mnt), quotaAutoPing (60 dtk)
```

Konfigurasi disimpan sebagai **satu blob JSON** di `settings(id=1)`. Default
terlengkap terekstrak dari bundle (`getSettings()` chunk 9100): di antaranya
`requireLogin:true, requireApiKey:true, rtkEnabled:true, comboStrategy:"fallback",
stickyRoundRobinLimit:3, comboStickyRoundRobinLimit:1, headroomUrl (env HEADROOM_URL
atau http://localhost:8787), pxpipeMinChars:25000, caveman/ponytail off,
oidc*/saml* kosong, outboundProxy* off, capacityAdapter {vision on, audioInput on}`.

## 3. Autentikasi & otorisasi legacy

- Password dashboard: hash **bcrypt** (cost 10) di settings key `password`;
  bila kosong, plaintext dibandingkan dengan env `INITIAL_PASSWORD` atau default `"123456"`.
  Login dari non-lokal dengan password default ditolak (`mustChangePassword`).
- JWT HS256 (`jose`), cookie **`auth_token`** (httpOnly, SameSite Lax, 24 jam),
  secret dari env `JWT_SECRET` atau file `~/.9router/jwt-secret` (32 byte hex, 0600).
- Rate-limit login: 5 gagal → lock eskalasi 30s/120s/600s/1800s per IP
  (IP dari `x-9r-real-ip` bertoken peer, atau XFF bila `TRUST_PROXY=true`).
- Gate host tunnel: bila `tunnelDashboardAccess=false`, dashboard via host tunnel ditolak.
- SSO: OIDC (discovery `<issuer>/.well-known/openid-configuration`, PKCE) dan SAML
  (SP metadata, ACS) dapat dipilih lewat `authMode`; password login ditolak 403 bila SSO aktif.
- API key gateway: format baru `sk-{machineId}-{keyId6}-{crc8}` (HMAC-SHA256,
  secret env `API_KEY_SECRET` atau default legacy), format lama `sk-{random}`.
  Kolom `key` plaintext + `lookupHash/keyHash/keyDisplay` di skema.
- Token CLI-TUI lokal: header `x-9r-cli-token = sha256(machineId+"9r-cli-auth"+cliSecret)[..16]`,
  secret di `~/.9router/auth/cli-secret`.
- Tidak ada sistem multi-user/RBAC di legacy: satu password admin + API key dengan
  batasan per-key (RPM/TPM/concurrency, kuota token, request limit, budget USD,
  IP whitelist, model allow-list/hidden, expiry, machineId).

## 4. Database (36 tabel + 57 index)

Skema lengkap hasil dump di `audit/schema.sql`; ringkasan baris saat audit:
`apiKeys:1`, `combos:4` (my9model-free/cooldown/smart/fast, semuanya `models=[]`),
`plans:1` (default), `freeTierBudget:37`, `settings:1` (`{}`), `_meta:4`
(schemaVersion=1, appVersion=0.5.128, backupSchemaVersion=2), sisanya 0 baris.
Tabel penting: `providerConnections` (kredensial di kolom `data` JSON + kolom
terenkripsi DEK opsional), `providerNodes`, `proxyPools`, `usageHistory`,
`requestDetails`, `compressionAnalytics` (RTK/headroom), `semanticCacheEntries`,
`files`/`batches` (Files/Batches API), `guardrail_policies/logs`, `teams`,
`apiKeyBillingTeams`, `webhookTargets`, `notifications`, `dashboardTokens`,
`thoughtSignatures`, `webexecSessions`, `upstream_leases`, `kv`, `auditLog`
(`prevHash/entryHash`), `securityLog`, `settingsHistory`.

Backup DB pra-audit disimpan di `/root/backups/9router-legacy-20261217-data.sqlite`.

## 5. Gateway & provider

- 146 provider di registry (93 apikey, 22 oauth, 20 freeTier, 7 webCookie, 4 free)
  — daftar alias lengkap di `crates/core/src/providers.rs` (`PROVIDER_ALIASES`).
- Format upstream: openai (27), claude (22), openai-responses (10), dan ±25 format
  khusus (antigravity, gemini-cli, kiro, cursor, vertex, ollama, commandcode,
  grok-web/dst ke-deepikan web, TTS/STT khusus, …). Eksekutor khusus ditulis per
  provider; sisanya generic executor berdasarkan `transport.format`.
- Model catalog disinkron dari **models.dev** (`https://models.dev/api.json`, ETag,
  interval 24 jam) ke `model-catalog.json` v3: saat audit 6.815 model / 327 provider
  (`~/.9router/model-catalog.json`). Harga per 1M token dari `cost` models.dev.
- RTK token saver (default aktif): kompres tool_result (Claude blocks, OpenAI tool
  messages, Responses function_call_output, Kiro toolResults) dengan filter bernama
  (git-diff/status/log, build-log summarizer, ANSI strip, line truncation).
  Headroom (proxy eksternal) dan PxPipe (screenshot tool output ≥25k char) adalah
  compressor pendamping terpisah.
- Combo fallback: urutan model dicoba bergantian; strategi fallback + sticky
  round-robin terbatas (`stickyRoundRobinLimit`).
- Fitur lain yang terdeteksi dari rute: quota auto-ping Claude/Codex, background
  token refresh OAuth, caveman/ponytail prompt compression, capacity adapter
  (vision/pdf/audio/video model routing), provider thinking overrides,
  custom prompt, reaAllow, observability batching.

## 6. MITM legacy

`app/src/mitm/server.js` adalah build ter-bundle (334KB): dengar **port 443**,
CA internal `<DATA_DIR>/mitm/rootCA.{crt,key}` (node-forge), sertifikat daun per-SNI,
edit `/etc/hosts` (sudo), alias model dari `<DATA_DIR>/mitm/aliases.json` + sinonim
bawaan antigravity, teruskan chat-shape ke `${MITM_ROUTER_BASE:-http://localhost:20128}/v1/chat/completions`,
sisanya passthrough TLS transparan (resolver DNS缓存 8.8.8.8). Host: antigravity
(`daily-cloudcode-pa.googleapis.com`, `cloudcode-pa.googleapis.com`), copilot
(`api.individual.githubcopilot.com`), kiro (`q.us-east-1…`, `codewhisperer…`,
`runtime.us-east-1.kiro.dev`), cursor (`api2.cursor.sh`, saat ini 501).

## 7. Isu legacy yang diperbaiki di rewrite

1. Ketergantungan runtime rapuh (sql.js/better-sqlite3 dijahit ke folder lain,
   tray binary Go tak bertanda tangan, Next standalone 72MB + React dari npm global).
2. Password default `"123456"` dan plaintext fallback bila hash kosong.
3. `custom-server.js` memanipulasi `http.createServer` global (rapuh terhadap upgrade Node).
4. settings blob tanpa skema tervalidasi; perubahan tidak tercatat konsisten.
5. Beberapa endpoint sensitif mengandalkan asumsi server lokal (loopback) tanpa gate eksplisit.
6. Header keamanan & rate-limit gateway terbatas; metrik Prometheus tidak tersedia.
7. Frontend monolit Next (bundle besar, SSR untuk dashboard lokal yang tidak membutuhkannya).
