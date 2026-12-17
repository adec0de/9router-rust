# Arsitektur — 9Router Rust

## Prinsip

1. **Format data legacy dipertahankan, implementasi diganti total.** DB SQLite yang
   sama (nama tabel/kolom/blob JSON identik) dapat dibuka versi lama & baru.
   Password disimpan bcrypt (kompatibel) **dan** Argon2id (verifikasi Rust lebih dulu).
2. **Satu payload kanonis.** Semua format client (OpenAI Chat, Anthropic Messages,
   OpenAI Responses, Gemini) diterjemahkan ke OpenAI Chat kanonis di gateway,
   lalu ke format upstream. Streaming dinormalisasi sebagai event kanonis
   (TextDelta/ToolStart/ToolArgs/Finish) lalu di-encode per format client.
3. **Tidak ada fitur palsu.** Yang belum bisa dieksekusi mengembalikan 501/404/409
   dengan alasan terstruktur (lihat FEATURE_INVENTORY.md), bukan data karangan.
4. **Satu binary, tanpa runtime eksternal.** Tidak ada Node, tidak ada `node_modules`
   yang dijahit saat runtime, tidak ada unduhan sidecar otomatis.

## Workspace

```
Cargo.toml                  workspace (2 crate)
crates/core  (nine-router-core)
  auth.rs                   Argon2id + bcrypt, JWT HS256 (cookie auth_token), API key
                            sk-{machineId}-{keyId6}-{crc8} (HMAC), cli-token TUI
  catalog.rs                parser model-catalog.json v0/v2/v3 models.dev + estimasi biaya
  providers.rs              registry KNOWN_PROVIDERS (baseUrl/format/auth) + 146 alias legacy
  rtk.rs                    RTK token saver (ANSI strip, dedupe, head/tail truncation)
  settings.rs               settings bertipe + blob legacy round-trip (password=bcrypt)
  translate.rs              OpenAI↔Anthropic↔Responses↔Gemini, extract_usage, count heuristik
  error.rs                  CoreError (thiserror)
crates/server (nine-router, [[bin]] 9router-rust)
  main.rs                   clap dispatch (serve default), launcher PID, TUI, background
  config.rs                 env config (DATA_DIR/PORT/HOST)
  state.rs                  AppState: pool, catalog, settings cache, rate/cooldown/health, SSE bus
  db.rs                     sqlx SQLite: settings/audit(hash-chain)/security/kv/usage/notifications
  gateway.rs                resolusi combo, fallback, eksekusi upstream, RTK hook, cache,
                            batas per-key, streaming pipeline, passthrough non-chat, web-fetch SSRF
  mitm.rs                   CA rcgen + SNI + /etc/hosts + intercept HTTP/1.1 manual + passthrough TLS
  scheduler.rs              token refresh 5m, quota ping 60s, catalog harian, free-tier radar per jam
  tool_config.rs            9 CLI tools: inspect/apply/reset file config asli (persis spec legacy)
  serializers.rs            row DB -> JSON API
  util.rs                   real-IP (logika custom-server), extractor Dashboard/Gateway auth
  cli.rs                    connect/show/xai video/doctor/migrate
  routes/                   auth, settings, keys, providers, oauth, combos, models, usage,
                            cli_tools, gateway_routes, misc (tunnel/headroom/pxpipe/translator/skills/mitm/metrics)
  frontend/index.html       SPA dashboard tertanam (include_str!)
  migrations/…0001          skema identik legacy (IF NOT EXISTS, aman di DB lama)
crates/server/src/tests_integration.rs  integration test (router axum + SQLite temp + mock upstream)
```

## Pemilihan library (dan alasannya)

| Kebutuhan | Pilihan | Alasan |
|---|---|---|
| Runtime async | tokio 1 | Ekosistem axum/sqlx/reqwest standar |
| Web framework | axum 0.8 + tower-http 0.6 | Routing typed, middleware composable (CORS/gzip/limit), extractor stateful untuk auth |
| DB | sqlx 0.8 (sqlite, WAL, migrate) | Aman (parameter binding), migrasi idempotent di atas DB legacy, pool async |
| HTTP client | reqwest 0.12 (rustls, socks, stream) | Streaming SSE, proxy per-klien, tanpa OpenSSL native |
| CLI | clap 4 derive | Subcommand serve/connect/show/xai/doctor/migrate, help terstruktur |
| Password | argon2 0.5 + bcrypt 0.15 | Argon2id untuk hash baru; bcrypt agar field `password` tetap kompatibel dua-arah |
| JWT | jsonwebtoken 9 | HS256 sama seperti legacy (jose), validasi exp bawaan |
| Kripto tambahan | hmac+sha2, x25519-dalek, aes-gcm, rcgen, rustls | CRC API key legacy, login MiMo ECDH, MITM CA/SNI |
| Observability | tracing + subscriber (env-filter) | Log terstruktur ke stderr, kompatibel RUST_LOG |
| Config TOML tool | toml 0.8 | Baca/tulis `~/.codex/config.toml` tanpa shell-out |
| Serialisasi | serde/serde_json | Blob legacy dipertahankan; Value fleksibel untuk data koneksi |

Sengaja **tidak** memakai: utoipa (dokumen OpenAPI dibuat eksplisit sebagai JSON —
kontrol penuh tanpa risiko churn versi axum), Leptos/Dioxus/WASM (dashboard operator
tidak butuh SSR/WASM; SPA statis tertanam menjaga binary kecil & build cepat),
SeaQuery (query builder tidak diperlukan — query sqlx eksplisit lebih mudah diaudit),
crate `config` (env dibaca langsung, lebih sedikit permukaan kegagalan), validator
(validasi DTO dilakukan eksplisit di handler agar pesan error konsisten gaya legacy).

## Aliran request gateway

```
Client ──Bearer sk-…──▶ GatewayAuth extractor (lookupHash / key, JWT admin, atau anon bila requireApiKey=false)
  ──▶ konversi ke kanonis OpenAI (translate/penerjemah gateway_routes)
  ──▶ batas per-key: expiry, IP whitelist, model allow/hidden, kuota token, daily USD, RPM/TPM, concurrency slot
  ──▶ skills aktif + caveman/ponytail system injection
  ──▶ RTK compress tool results (bila rtkEnabled) + analytics
  ──▶ semantic cache exact-match (non-stream, bila aktif)
  ──▶ resolve_targets: alias model -> expand combo (rekursif ≤3, alias substitution,
      skip free-tier exhausted saat dari combo, skip cooldown) -> koneksi per alias
      urut priority -> fallback providerNodes custom
  ──▶ per target: refresh OAuth bila perlu -> upstream (format sesuai transport)
      sukses: health EWMA ok, cooldown clear, usage+requestDetails+freeTierBudget,
              key counters, event SSE, metrics
      gagal retryable (429/5xx/network): cooldown 30–60s, health fail, target berikutnya
      gagal non-retryable: berhenti, error diteruskan
  ──▶ konversi balik ke format client (termasuk streaming event pipeline)
```

## Aliran autentikasi dashboard

Browser/login → `POST /api/auth/login` → verifikasi (Argon2id → bcrypt → default
hanya bila belum ada hash) → lockout eskalasi per IP → JWT cookie `auth_token`
(24 jam, secret `JWT_SECRET` env atau file `~/.9router/jwt-secret`) → extractor
`DashboardAuth` (cookie/Bearer/`x-9r-cli-token` untuk TUI lokal; bypass bila
`requireLogin=false`). OIDC: PKCE + discovery + userinfo → JWT dengan klaim
`oidc/firebase`. Rate-limit tambahan 30 percobaan/menit/IP di middleware.

## Keamanan (ringkas, detail di SECURITY.md)

Secure headers (nosniff, DENY frame, no-referrer), CORS dari settings (default `*`
mengikuti legacy untuk alat lokal — pertimbangkan mempersempit di produksi),
parameter binding di semua query, mask secret di log/show, file 0600 untuk
secret/connect.env/backup tool, SSRF guard web-fetch, MITM sudo hanya bila perlu,
tidak ada eksekusi shell dari network (tailscale/pxpipe install manual).

## Frontend

SPA hash-router satu file (`crates/server/frontend/index.html`, ~2,5k baris):
sidebar responsif, dark/light persisten, toast, skeleton, empty/error states,
modal form untuk providers/keys/combos/proxy/skills, canvas chart usage,
streaming chat SSE, console live EventSource, i18n EN/ID. Tanpa build step —
`include_str!` saat kompilasi binary.
