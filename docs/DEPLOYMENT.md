# Deployment — 9Router Rust

## Build

```bash
cargo build --release
# hasil: target/release/9router-rust (satu binary statis untuk platform tsb)
```

## Menjalankan

```bash
# Lokal saja (default direkomendasikan di desktop):
./9router-rust serve --host 127.0.0.1 --port 20128

# Server/VPS (di belakang reverse proxy TLS):
INITIAL_PASSWORD=ganti-sekarang HOSTNAME=127.0.0.1 ./9router-rust serve --port 20128
```

Perhatian: flag lama `--host 0.0.0.0` mengekspos dashboard+gateway ke jaringan.
Banner startup memperingatkan dengan IP LAN. Di produksi bind ke loopback dan
terbitkan lewat reverse proxy (nginx/Caddy/Cloudflare Tunnel menu Endpoint).

## Environment

| Var | Fungsi |
|---|---|
| `DATA_DIR` | Folder data (DB, catalog, secret, skills, backups). Default `~/.9router` |
| `PORT` / `HOST` / `HOSTNAME` | Override port/host (flag CLI menang) |
| `NINE_ROUTER_PASSWORD` | Password dashboard awal (di-hash saat pertama jalan) |
| `JWT_SECRET` | Secret JWT (mengalahkan file jwt-secret) |
| `API_KEY_SECRET` | Secret CRC format API key baru |
| `INITIAL_PASSWORD` | Password default pengganti `"123456"` (paritas legacy) |
| `AUTH_COOKIE_SECURE=true` | Cookie sesi selalu `Secure` |
| `BASE_URL` | URL publik untuk callback OIDC/SAML |
| `TRUST_PROXY=true` | Percaya XFF dari proxy (real-IP legacy) |
| `NINE_ROUTER_ALLOW_PRIVATE_FETCH=1` | Izinkan web/fetch ke IP privat (dev saja) |
| `DISABLE_BACKGROUND_TOKEN_REFRESH=1` | Matikan scheduler refresh OAuth |
| `RUST_LOG` | Level log tracing (`info`, `debug`, …) |

## systemd (contoh)

```ini
# /etc/systemd/system/9router.service
[Unit]
Description=9Router Rust gateway
After=network.target

[Service]
ExecStart=/usr/local/bin/9router-rust serve --host 127.0.0.1 --port 20128
Environment=DATA_DIR=/var/lib/9router
Environment=NINE_ROUTER_PASSWORD=            # kosongkan; set lewat /api/init
Restart=on-failure
# Blokir tulis di luar data dir bila perlu dengan hardening tambahan.

[Install]
WantedBy=multi-user.target
```

## Docker (contoh)

```dockerfile
FROM rust:1-slim AS build
WORKDIR /src
COPY . .
RUN cargo build --release
FROM debian:bookworm-slim
COPY --from=build /src/target/release/9router-rust /usr/local/bin/9router-rust
VOLUME ["/data"]
EXPOSE 20128
ENTRYPOINT ["9router-rust", "serve", "--host", "0.0.0.0", "--data-dir", "/data"]
```

Jalankan dengan `-p 127.0.0.1:20128:20128 -v $HOME/.9router:/data` agar data lama langsung terpakai.

## Migrasi dari npm legacy

1. Berhenti dari instance lama (`POST /api/version/shutdown` atau Ctrl+C launcher).
2. Backup: `cp ~/.9router/db/data.sqlite backups/9router-legacy-<tanggal>.sqlite` (+ `-wal` bila ada).
3. Jalankan Rust dengan `DATA_DIR` yang sama, atau `9router-rust migrate --from <db-legacy-file>`.
4. Verifikasi: dashboard login dengan password lama, `GET /v1/models` dengan key lama, `9router-rust doctor`.
5. Kembalikan binary lama bila perlu rollback — DB tidak diubah strukturnya oleh Rust
   (selain tabel `_sqlx_migrations` dan nilai `_meta.rustAppVersion`).

## MITM di produksi

Butuh port 443 (root/CAP_NET_BIND_SERVICE) dan izin tulis `/etc/hosts`.
Install `rootCA.crt` (`<DATA_DIR>/mitm/`) ke trust store OS/browser target.
Nonaktifkan MITM (`mitmEnabled=false`) bila perangkat tidak memerlukannya.
