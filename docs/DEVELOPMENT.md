# Development — 9Router Rust

## Prasyarat

- Rust stable terbaru (`rustup default stable`, minimal 1.85 per `rust-version` workspace).
- Tidak ada dependensi sistem lain untuk build (TLS memakai ring/rustls murni).
- Di mesin non-glibc (mis. Termux/Android aarch64, atau kontainer musl), toolchain host
  `aarch64-unknown-linux-musl` diperlukan karena target `-gnu` standar menaut ke glibc yang
  tidak ada di sana:

  ```bash
  rustup toolchain install stable-aarch64-unknown-linux-musl --profile minimal
  cargo +stable-aarch64-unknown-linux-musl check --workspace   # build-script ikut host musl (self-contained)
  ```

  Hasilnya binary musl statis yang juga dapat disalin ke mesin Linux lain (x86_64 gunakan
  `x86_64-unknown-linux-musl` dengan cara yang sama bila ingin binary statis portabel).

## Perintah harian

```bash
cargo fmt --check          # format
cargo clippy --workspace --all-targets -- -D warnings
cargo check --workspace
cargo test --workspace
cargo run -p nine-router -- doctor
cargo run -p nine-router -- --host 127.0.0.1 --port 20128 --no-browser   # serve pengembangan
```

Data pengembangan diarahkan ke folder terpisah agar tidak menyentuh `~/.9router` produksi:

```bash
DATA_DIR=$PWD/tmp/dev-data cargo run -p nine-router -- serve --host 127.0.0.1 --port 20129 --no-browser
# lalu: curl -X POST localhost:20129/api/init -d '{"password":"dev-password"}'
```

## Struktur & konvensi

- `crates/core` — domain murni tanpa I/O web/DB; perubahan di sini harus lulus unit test modul.
- `crates/server` — axum + sqlx + CLI. Handler tipis: validasi → service/gateway → serializer.
- Semua query SQL memakai parameter binding. Semua secret hanya dari env/file 0600.
- Komentar kode berbahasa Indonesia untuk keputusan non-obvious; identifier tetap English.
- File baru yang exported wajib docblock (tujuan, parameter, return, side-effect).

## Testing

- Unit test di tiap modul core + server (auth, translate, RTK, catalog, settings, tool_config, gateway limit/cache).
- Integration test di `crates/server/src/tests_integration.rs` (modul `#[cfg(test)]` pada
  binary crate, dijalankan `cargo test --workspace`): spin router axum di atas SQLite temp,
  uji login → buat provider (mock upstream HTTP lokal) → buat key → `/v1/models`, chat
  non-stream & stream, `/v1/messages`, combo fallback, usage tercatat. Tanpa jaringan eksternal.
- Benchmark opsional: `cargo bench` tidak dikonfigurasi khusus; ukur lewat `/metrics`
  dan log latensi `x-9r-*` pada beban nyata (hindari premature optimization).

## Debug

- `RUST_LOG=debug 9router-rust serve ...` (tracing-subscriber env-filter).
- `9router-rust doctor` untuk diagnosis instalasi (DB, catalog, secret, port).
- Log konsol gateway dapat dilihat live di dashboard Console Log / `/api/translator/console-logs/stream`.
