# Changelog — 9Router Rust

## 1.0.0 — 2026-12-17

Rewrite penuh Rust dari 9router 0.5.128 (Next.js/Node). Generasi baru, satu binary.

### Baru
- Workspace Rust nyata: `nine-router-core` (domain, translasi, RTK, catalog, auth)
  + `nine-router` (axum, sqlx, CLI, MITM, scheduler, SPA tertanam).
- Gateway OpenAI/Anthropic/Responses/Gemini dengan satu pipeline kanonis,
  streaming terkonversi antar format, combo fallback + cooldown + health EWMA.
- Dashboard SPA modern (dark/light, responsif, toast/skeleton/empty states):
  providers, combos, keys, models, usage+chart, quota, proxy pools, CLI tools,
  endpoint+tunnel, token saver, translator, basic chat (streaming), console log
  live, MITM, media voices, Prompt Skills, PxPipe, pricing, profile.
- CLI paritas legacy: serve (flag lama, PID record, stop instance lama),
  `connect` (9 tool, backup file asli, `connect.env`), `show`, `xai video`,
  ditambah `doctor` dan `migrate`.
- Catalog sync models.dev (ETag, v3) + scheduler harian; background token refresh;
  quota auto-ping Claude/Codex; free-tier radar.
- Fitur baru: Prompt Skills, semantic cache aktif, webhook dispatch,
  Prometheus `/metrics`, OpenAPI `/api/openapi.json`, audit hash-chain,
  unduh konten video, video content endpoint.
- MITM Rust: CA rcgen + SNI leaf, edit hosts, intercept antigravity/copilot,
  passthrough TLS transparan, health endpoint.

### Keamanan
- Argon2id (baru) + bcrypt (field legacy `password`) untuk password dashboard.
- JWT cookie `auth_token` 24 jam kompatibel legacy; lockout login eskalasi;
  secure headers; SSRF guard web/fetch; audit & security log; secret 0600.
- SAML ACS sengaja menolak assertion tak terverifikasi (501) — lihat SECURITY.md.

### Kompatibilitas
- DB SQLite lama dapat dibuka langsung (skema identik, migrasi idempotent).
- `migrate --from` untuk impor dengan backup otomatis.
- API key lama & format baru (`sk-{machineId}-{keyId6}-{crc8}`) sama-sama diterima.

### Diketahui belum (501 eksplisit, bukan mock)
- Eksekutor web-cookie/browser & eventstream native Cursor/Kiro/Antigravity.
- SAML ACS; deploy proxy-pool otomatis; MCP plugin bridge; tray icon; updater npm.
Detail status per rute ada di `docs/FEATURE_INVENTORY.md`.
