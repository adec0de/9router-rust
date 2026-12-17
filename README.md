<div align="center">

# ⚡ 9Router Rust

### Every AI subscription. One endpoint. Zero downtime.

**A blazing-fast Rust rewrite of [9Router](https://github.com/decolua/9router)** — the free AI router & token saver.
Route Claude Code, Codex, Cursor, OpenCode, Cline and any OpenAI/Claude-compatible tool through **140+ providers** and **6,800+ models** with automatic fallback, RTK token saving and per-key budgets. One static binary, no Node.js.

[![Latest Release](https://img.shields.io/github/v/release/adec0de/9router-rust?style=flat-square)](https://github.com/adec0de/9router-rust/releases)
[![CI](https://img.shields.io/github/actions/workflow/status/adec0de/9router-rust/ci.yml?style=flat-square)](https://github.com/adec0de/9router-rust/actions/workflows/ci.yml)
[![License: MIT](https://img.shields.io/badge/License-MIT-yellow.svg?style=flat-square)](LICENSE)
[![Rust](https://img.shields.io/badge/Rust-1.85%2B-orange?style=flat-square)](https://www.rust-lang.org)
[![Platform](https://img.shields.io/badge/Linux-aarch64-lightgrey?style=flat-square)](#-installation)

</div>

---

## 🚀 Install — one command

```bash
curl -fsSL https://raw.githubusercontent.com/adec0de/9router-rust/main/install.sh | sh
```

Then start it and open the dashboard:

```bash
9router-rust
# Dashboard → http://localhost:20128/dashboard
```

> First run asks you to set a dashboard password (localhost only; the legacy demo default `123456` works from localhost until you change it). Connect any provider, create an API key, and point your tools at `http://localhost:20128/v1`.

**Already using the original 9Router?** Your data just works — point `DATA_DIR` at `~/.9router` or run `9router-rust migrate --from ~/.9router/db/data.sqlite`. Existing API keys, combos, providers and catalog keep working.

<details>
<summary>📦 Other install options</summary>

```bash
# From source (needs Rust stable)
git clone https://github.com/adec0de/9router-rust.git
cd 9router-rust && cargo build --release
cp target/release/9router-rust ~/.local/bin/

# Docker
docker build -t 9router-rust .
docker run -d -p 127.0.0.1:20128:20128 -v "$HOME/.9router:/data" 9router-rust
```

A prebuilt Linux aarch64 binary with SHA-256 checksum is attached to every [GitHub Release](https://github.com/adec0de/9router-rust/releases). On other architectures the same one-command installer automatically builds from source with Cargo.
</details>

---

## Why 9Router Rust?

Stop wasting money, tokens and hitting limits mid-coding:

- ❌ Subscription quota expires unused every month
- ❌ Rate limits stop you mid-session
- ❌ Tool outputs (git diffs, greps, build logs…) burn tokens fast
- ❌ One expensive API subscription per provider

9Router Rust solves it:

- ✅ **RTK Token Saver** — compresses tool results before they reach the model (save 20–40% tokens)
- ✅ **Maximize subscriptions** — track quota & budgets, spend every allowance before it resets
- ✅ **Auto-fallback combos** — subscription → cheap → free chain, zero downtime
- ✅ **Multi-account** — round-robin & priority routing across your accounts per provider
- ✅ **Universal** — OpenAI, Anthropic Messages, Responses & Gemini APIs in one gateway

## ⚡ Quick start

1. **Run it** (one command above) and open `http://localhost:20128/dashboard`
2. **Providers → Connect** — e.g. Kiro AI (free), OpenCode (no auth), or paste any API key / OAuth token
3. **API Keys → Create key** and copy it
4. **Point your CLI tool** at the gateway:

```
Endpoint: http://localhost:20128/v1
API Key:  sk-…            (from the dashboard)
Model:    kr/claude-sonnet-4.5     — or a combo name like my9model-free
```

Or let the CLI wire your local tools for you (writes real config files, backs up originals once as `*.bak-9router`):

```bash
9router-rust connect http://localhost:20128 --tools claude,codex,opencode
9router-rust show            # inspect what every tool is configured to use
9router-rust xai video --prompt "a cat riding a skateboard" --output video.mp4
```

## ✨ Features

| Area | Highlights |
|---|---|
| **Gateway** | `/v1/chat/completions`, `/v1/messages`, `/v1/responses`, `/v1beta/models`, embeddings, images, audio (speech/transcriptions/voices), videos, search, web fetch — streaming SSE with automatic format translation between OpenAI ↔ Anthropic ↔ Responses ↔ Gemini |
| **Providers** | 146 provider aliases (API-key, OAuth, free-tier & no-auth), custom OpenAI-compatible nodes, provider nodes, proxy pools, per-connection priority & cooldown, OAuth refresh (Google/xAI/Codex), Qoder device flow, Xiaomi MiMo ECDH login |
| **Combos** | Fallback chains with sticky round-robin; preset combos generated from the live catalog |
| **Token saving** | RTK compression of tool results (ANSI strip, dedupe, head/tail truncation, analytics), exact-match semantic cache, Caveman/Ponytail prompt compression, Headroom & PxPipe sidecar management |
| **Keys & budgets** | Per-key RPM/TPM/concurrency, token quota, request & daily-cost limits, IP whitelist, model allow-list/hidden models, expiry, plans & teams, webhooks |
| **Dashboard** | Modern responsive UI (dark/light): providers, combos, keys, models + catalog sync from models.dev, usage charts, quota/free-tier radar, proxy pools, CLI tools, endpoint & tunnel (Cloudflare/Tailscale), MITM, translator, basic chat, console logs, Prompt Skills, pricing |
| **MITM proxy** | Local CA + per-host certificates + hosts-file integration intercepting Antigravity/Copilot endpoints, transparent TLS passthrough otherwise |
| **Security** | Argon2id + bcrypt passwords, JWT sessions (legacy-compatible), login lockout escalation, secure headers, SSRF guard, hash-chained audit log, security log, 0600 secret files |
| **Ops** | Prometheus `/metrics`, OpenAPI docs at `/api/docs`, `doctor` diagnostics, one-command `migrate` from legacy DBs, Docker & systemd examples |

## 🖥️ CLI

```bash
9router-rust [--port N] [--host H] [--no-browser] [--tui] [--background] [--data-dir D]   # serve (default)
9router-rust connect <url> [--tools claude,codex,…] [--model alias/model] [--reset]        # configure local AI CLIs
9router-rust show [tool…] [--json]                                                         # inspect local tool configs
9router-rust xai video --prompt "…" [--output video.mp4]                                   # Grok Imagine video
9router-rust doctor                                                                        # diagnose installation
9router-rust migrate --from <legacy-db>                                                    # import legacy SQLite DB
```

Supported local tools for `connect`: **Claude Code · Codex · OpenCode · Factory Droid · Crush · Kilo · Cline · Pi · Oh My Pi**.

## 🏗️ Architecture

Cargo workspace, strictly layered — see [`docs/ARCHITECTURE.md`](docs/ARCHITECTURE.md):

```
crates/core     domain purity: auth (Argon2id/bcrypt/JWT), providers registry,
                model catalog, format translation, RTK compression, settings
crates/server   Axum gateway + dashboard API, SQLx/SQLite (legacy-identical schema),
                MITM, background schedulers, CLI, embedded SPA dashboard
migrations/     idempotent legacy-compatible schema (safe on existing DBs)
```

Key decisions: one canonical OpenAI-chat pipeline inside the gateway (convert in/out per client format), streaming as normalized events, parameters-bound SQL everywhere, embedded static frontend (no build step, tiny binary). Full rationale in the docs.

## 📚 Documentation

- [Audit of the original app](docs/AUDIT.md) · [Feature parity checklist](docs/FEATURE_INVENTORY.md)
- [Architecture](docs/ARCHITECTURE.md) · [API reference](docs/API.md)
- [Database](docs/DATABASE.md) · [Security](docs/SECURITY.md)
- [Development](docs/DEVELOPMENT.md) · [Deployment](docs/DEPLOYMENT.md) · [Changelog](CHANGELOG.md)

## 🛠️ Development

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo build --release
```

CI runs the same checks on every push (see workflow badge above). Integration tests spin the real router against a temp SQLite DB and a local mock upstream — no external network needed.

## 🙏 Acknowledgements

This project is an independent Rust rewrite of **[9Router](https://github.com/decolua/9router)** by [decolua](https://github.com/decolua) and contributors — the original free AI router & token saver for AI coding tools.

**All credit for the original concept, product and implementation belongs to the original 9Router team.** This Rust edition exists to carry the same idea forward as a single static binary with a modernized architecture, security model and UI/UX. It is interoperable with the original's data directory and API formats, and is not affiliated with or endorsed by the original project. Please support the original project upstream as well.

Model catalog data is synced from [models.dev](https://models.dev).

## 📄 License

MIT — see [LICENSE](LICENSE). Same license as the original project.

---

<div align="center">
<sub>Built with Rust 🦀 · Axum · SQLx · SQLite · Tokio — for everyone who codes with AI every day.</sub>
</div>
