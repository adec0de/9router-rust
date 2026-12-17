# Database — 9Router Rust

SQLite dapat dipakai bersama dengan instalasi legacy 9router 0.5.128. File:
`<DATA_DIR>/db/data.sqlite` (WAL). Migrasi sqlx `20261217000001_legacy_compatible_schema.sql`
berisi seluruh DDL legacy dengan `IF NOT EXISTS`, sehingga aman dijalankan di DB lama
(tabel `_sqlx_migrations` akan ditambahkan; tidak ada tabel lama yang diubah strukturnya).

## Tabel utama (36)

| Tabel | Isi |
|---|---|
| `_meta` | `schemaVersion`, `appVersion`, `rustAppVersion` |
| `settings` | satu baris JSON blob (semua konfigurasi; `password`=bcrypt, `passwordHash`=Argon2id) |
| `settingsHistory` | riwayat perubahan settings (tanpa password) |
| `providerConnections` | koneksi provider; kredensial di `data` JSON (+ kolom DEK ciphertext warisan) |
| `providerNodes` | provider custom OpenAI-compat |
| `proxyPools` | pool proxy keluar |
| `apiKeys` | key gateway + batasan (RPM/TPM/concurrency/quota/budget/IP/model ACL/expiry) |
| `api_key_model_access`, `apiKeyBillingTeams` | ACL model & tim billing per key |
| `plans`, `teams` | paket & tim (budget) |
| `combos` | rantai fallback (`models` = JSON array string) |
| `kv` | key-value per scope: `modelAliases`, `customModels`, `disabledModels`, `pricing`, `mitmAlias`, `locale`, `translator`, `cowork`, `profiles`, `oauthSessions`, `qoderSessions`, `mimoSessions`, `quotaPing`, `pxpipe`, `freeProviderRadar` |
| `usageHistory`, `usageDaily`, `requestDetails` | pencatatan request & agregat harian |
| `compressionAnalytics` | statistik RTK/headroom |
| `semanticCacheEntries` | cache respons exact-match |
| `freeTierBudget`, `freeTierRecovery`, `freeProviderHealth`, `freeProviderRadar` | anggaran & kesehatan free-tier |
| `files`, `batches` | Files/Batches API (kolom BLOB) |
| `guardrail_policies`, `guardrail_logs` | kebijakan guardrail (read-model di API) |
| `auditLog` | audit hash-chain (`prevHash/entryHash` SHA-256) |
| `securityLog` | event keamanan (login gagal/lock dll.) |
| `notifications`, `webhookTargets` | notifikasi & webhook |
| `dashboardTokens` | token dashboard scoped (read) warisan |
| `thoughtSignatures`, `webexecSessions`, `upstream_leases`, `providerLedgerCarryover`, `usageLedgerCarryover` | state internal provider/web |

Index (57) dibuat identik dengan legacy; query usage memakai index `idx_uh_*`,
koneksi memakai `idx_pc_provider*`, audit memakai `idx_audit_*`.

## Migrasi dari legacy

```bash
# Opsi A — langsung pakai DATA_DIR lama (paling sederhana):
DATA_DIR=$HOME/.9router 9router-rust

# Opsi B — impor sadar dengan backup otomatis database tujuan:
9router-rust migrate --from $HOME/.9router/db/data.sqlite
# atau --from <dir> berisi db/data.sqlite + jwt-secret (disalin bila target belum punya)
```

`migrate` menyalin file DB (+ `-wal` bila ada), menjalankan migrasi idempotent,
lalu memverifikasi jumlah baris tabel kunci. Database tujuan yang sudah ada
dibackup ke `<DATA_DIR>/db/backups/pre-migrate-<ts>.sqlite` terlebih dahulu.
Backup lain: dashboard Settings → Database → Backup (`VACUUM INTO`),
atau salin file saat server berhenti (WAL: sertakan `-wal`/`-shm` atau checkpoint dulu).

## Catatan kompatibilitas

- Kolom `apiKeys.key` tetap plaintext seperti legacy (diperlukan alur `connect`
  lama yang membaca ulang key). `lookupHash`/`keyHash` diisi SHA-256 untuk pencarian
  cepat. Jaga file DB dengan izin 0600 di direktori 0700.
- `providerConnections.data` dapat berisi `accessToken/refreshToken/apiKey/cookie`
  plaintext seperti legacy. Wrapper DEK legacy (`secretWrappedDEK`…) tidak dibaca Rust.
- Nilai `settings.data` yang tidak dikenal Rust dipertahankan apa adanya (round-trip).
