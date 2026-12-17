//! 9router-rust — binary utama: serve (default), connect, show, xai video, doctor, migrate.
//! Tujuan: rewrite Rust penuh dari aplikasi legacy 9router 0.5.128 (Next.js + Node CLI).
//! Input: flag CLI + env (DATA_DIR/PORT/HOST/NINE_ROUTER_PASSWORD/JWT_SECRET/API_KEY_SECRET).
//! Output: HTTP gateway + dashboard di :20128 (default), data di ~/.9router (kompatibel legacy).

mod cli;
mod config;
mod db;
mod frontend;
mod gateway;
mod mitm;
mod routes;
mod scheduler;
mod serializers;
mod state;
mod tool_config;
mod util;

#[cfg(test)]
mod tests_integration;

use anyhow::Result;
use clap::{Args, Parser, Subcommand};
use config::AppConfig;
use nine_router_core::auth as core_auth;
use nine_router_core::catalog::ModelCatalog;
use serde_json::json;
use state::AppState;
use std::collections::HashMap;
use std::io::Write;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, BufReader};
use tracing::{info, warn};

#[derive(Parser, Debug)]
#[command(
    name = "9router-rust",
    version,
    about = "9Router Rust — AI gateway & token saver (rewrite of 9router 0.5.128)"
)]
struct Cli {
    #[command(subcommand)]
    command: Option<Cmd>,
}

#[derive(Debug, Subcommand)]
enum Cmd {
    /// Start server (default bila tanpa subcommand)
    Serve(ServeArgs),
    /// Configure local CLI tools against a 9router server
    Connect(cli::ConnectArgs),
    /// Show each CLI tool's current 9router config
    Show(cli::ShowArgs),
    /// xAI video generation via the running gateway
    Xai {
        #[command(subcommand)]
        action: cli::XaiCmd,
    },
    /// Diagnose installation
    Doctor {
        #[arg(long)]
        data_dir: Option<std::path::PathBuf>,
        #[arg(short = 'p', long)]
        port: Option<u16>,
    },
    /// Import a legacy SQLite database into the Rust data dir
    Migrate {
        #[arg(long)]
        from: std::path::PathBuf,
        #[arg(long)]
        data_dir: Option<std::path::PathBuf>,
    },
}

/// Argumen server (paritas flag launcher legacy).
#[derive(Debug, Args, Clone, Default)]
pub struct ServeArgs {
    #[arg(short = 'p', long)]
    pub port: Option<u16>,
    #[arg(short = 'H', long)]
    pub host: Option<String>,
    #[arg(short = 'n', long = "no-browser")]
    pub no_browser: bool,
    /// Open the dashboard in the default browser once at startup.
    #[arg(long)]
    pub browser: bool,
    #[arg(short = 'l', long)]
    pub log: bool,
    /// Accepted for compatibility; the Rust build has no npm update channel (see /api/version/update).
    #[arg(long = "skip-update")]
    pub skip_update: bool,
    /// Background mode. The Rust build has no system-tray icon library dependency, so this runs
    /// the server in the foreground with a warning (use --background to detach instead).
    #[arg(short = 't', long)]
    pub tray: bool,
    /// Detach into the background (spawns a detached copy of this binary).
    #[arg(long)]
    pub background: bool,
    /// Interactive terminal menu (legacy TUI).
    #[arg(long)]
    pub tui: bool,
    #[arg(long)]
    pub data_dir: Option<std::path::PathBuf>,
}

fn lan_ip() -> Option<String> {
    // Trik soket UDP: connect() tidak mengirim paket, hanya memilih antarmuka keluar.
    let sock = std::net::UdpSocket::bind("0.0.0.0:0").ok()?;
    sock.connect("8.8.8.8:80").ok()?;
    Some(sock.local_addr().ok()?.ip().to_string())
}

fn open_browser(url: &str) {
    let cmd: std::process::Command = if cfg!(target_os = "macos") {
        let mut c = std::process::Command::new("open");
        c.arg(url);
        c
    } else if cfg!(windows) {
        let mut c = std::process::Command::new("cmd");
        c.args(["/C", "start", "", url]);
        c
    } else {
        let mut c = std::process::Command::new("xdg-open");
        c.arg(url);
        c
    };
    let mut cmd = cmd;
    cmd.stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    let _ = cmd.spawn();
}

fn pid_file_path(data_dir: &std::path::Path) -> std::path::PathBuf {
    data_dir.join("launcher.pid")
}

fn stop_previous_instance(data_dir: &std::path::Path, port: u16) {
    let path = pid_file_path(data_dir);
    let Ok(text) = std::fs::read_to_string(&path) else {
        return;
    };
    let Ok(v) = serde_json::from_str::<serde_json::Value>(&text) else {
        return;
    };
    let old_pid = v.get("cliPid").and_then(|x| x.as_i64());
    let old_port = v
        .get("port")
        .and_then(|x| x.as_u64())
        .unwrap_or(port as u64) as u16;
    if let Some(pid) = old_pid {
        if pid > 0 && (pid as u32) != std::process::id() {
            // Cek hidup via kill -0 (unix) lalu SIGTERM.
            let alive = std::process::Command::new("kill")
                .args(["-0", &pid.to_string()])
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .status()
                .map(|s| s.success())
                .unwrap_or(false);
            if alive {
                info!("stopping previous 9router instance (pid {pid}, port {old_port})");
                let _ = std::process::Command::new("kill")
                    .args(["-TERM", &pid.to_string()])
                    .status();
            }
        }
    }
    let _ = std::fs::remove_file(&path);
}

fn write_pid_file(data_dir: &std::path::Path, port: u16) {
    let record = json!({"cliPid": std::process::id(), "serverPid": std::process::id(), "port": port, "exe": "9router-rust"});
    let _ = std::fs::write(pid_file_path(data_dir), record.to_string());
}

fn remove_pid_file_if_owner(data_dir: &std::path::Path) {
    let path = pid_file_path(data_dir);
    if let Ok(text) = std::fs::read_to_string(&path) {
        if let Ok(v) = serde_json::from_str::<serde_json::Value>(&text) {
            if v.get("cliPid").and_then(|x| x.as_i64()) == Some(std::process::id() as i64) {
                let _ = std::fs::remove_file(&path);
            }
        }
    }
}

#[tokio::main]
async fn main() {
    // Tanpa subcommand eksplisit, perlakukan `9router-rust --port X` sebagai `serve` (paritas launcher lama).
    let mut argv: Vec<String> = std::env::args().collect();
    let first = argv.get(1).cloned();
    let known = matches!(
        first.as_deref(),
        Some(
            "serve"
                | "connect"
                | "show"
                | "xai"
                | "doctor"
                | "migrate"
                | "--help"
                | "-h"
                | "--version"
                | "-v"
                | "help"
        )
    );
    if !known && argv.len() >= 2 {
        argv.insert(1, "serve".to_string());
    } else if argv.len() < 2 {
        argv.push("serve".to_string());
    }
    let cli = Cli::parse_from(argv);

    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()),
        )
        .with_writer(std::io::stderr)
        .init();

    let exit_code = match cli.command {
        Some(Cmd::Connect(args)) => cli::run_connect(args).await,
        Some(Cmd::Show(args)) => cli::run_show(args).await,
        Some(Cmd::Xai { action }) => match action {
            cli::XaiCmd::Video(args) => cli::run_xai_video(args).await,
        },
        Some(Cmd::Doctor { data_dir, port }) => cli::run_doctor(data_dir, port).await,
        Some(Cmd::Migrate { from, data_dir }) => cli::run_migrate(from, data_dir).await,
        Some(Cmd::Serve(args)) => match run_serve(args).await {
            Ok(()) => 0,
            Err(e) => {
                eprintln!("❌ server error: {e:#}");
                1
            }
        },
        None => match run_serve(ServeArgs::default()).await {
            Ok(()) => 0,
            Err(e) => {
                eprintln!("❌ server error: {e:#}");
                1
            }
        },
    };
    std::process::exit(exit_code);
}

async fn run_serve(args: ServeArgs) -> Result<()> {
    // --background: spawn detached copy of ourselves then exit (legacy "hide" flow).
    if args.background {
        let exe = std::env::current_exe()?;
        let mut cmd = std::process::Command::new(exe);
        cmd.arg("serve");
        if let Some(p) = args.port {
            cmd.args(["--port", &p.to_string()]);
        }
        if let Some(h) = &args.host {
            cmd.args(["--host", h]);
        }
        if args.no_browser {
            cmd.arg("--no-browser");
        }
        if let Some(d) = &args.data_dir {
            cmd.args(["--data-dir", &d.display().to_string()]);
        }
        cmd.stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null());
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            unsafe {
                cmd.pre_exec(|| {
                    // Lepaskan dari sesi terminal agar tidak ikut mati saat terminal ditutup.
                    #[allow(unused_unsafe)]
                    {
                        libc_setsid();
                    }
                    Ok(())
                });
            }
        }
        let child = cmd.spawn()?;
        println!("🚀 9router-rust running in background (pid {})", child.id());
        return Ok(());
    }
    if args.tray {
        warn!("--tray: system tray icon is not available in this build; the server keeps running in the foreground. Use --background to detach.");
    }

    let cfg = AppConfig::from_env(args.port, args.host.clone(), args.data_dir.clone());
    let _ = tokio::fs::create_dir_all(&cfg.data_dir).await;

    stop_previous_instance(&cfg.data_dir, cfg.port);

    // Catalog (legacy file) bila ada.
    let mut catalog = ModelCatalog::default();
    for cand in cfg.catalog_candidates() {
        if let Ok(text) = tokio::fs::read_to_string(&cand).await {
            catalog = ModelCatalog::from_json_text(&text);
            break;
        }
    }
    let pool = db::connect(&cfg).await?;

    // Settings + password awal dari env bila belum terinisialisasi.
    let mut settings = db::get_settings(&pool).await?;
    if settings.effective_password_hash().is_empty() && settings.argon2_hash().is_none() {
        if let Some(initial) = &cfg.initial_password {
            settings.password_hash = core_auth::hash_password_bcrypt(initial).unwrap_or_default();
            settings.extra.insert(
                "passwordHash".into(),
                serde_json::Value::String(core_auth::hash_password(initial).unwrap_or_default()),
            );
            let _ = db::save_settings(&pool, &settings, "system", "").await;
            info!("initial dashboard password set from NINE_ROUTER_PASSWORD");
        }
    }
    // Sinkron env outbound proxy bila aktif.
    if settings
        .get("outboundProxyEnabled")
        .and_then(|v| v.as_bool())
        .unwrap_or(false)
    {
        if let Some(u) = settings
            .get("outboundProxyUrl")
            .and_then(|v| v.as_str().map(|s| s.to_string()))
        {
            if !u.is_empty() {
                std::env::set_var("HTTP_PROXY", &u);
                std::env::set_var("HTTPS_PROXY", &u);
            }
        }
    }

    // JWT secret: env JWT_SECRET (legacy) mengalahkan file.
    let jwt_secret: Vec<u8> = match std::env::var("JWT_SECRET") {
        Ok(v) if !v.is_empty() => v.into_bytes(),
        _ => core_auth::load_or_create_secret(&cfg.jwt_secret_path()),
    };

    let http_client = reqwest::Client::builder()
        .timeout(Duration::from_secs(600))
        .build()
        .unwrap_or_else(|_| reqwest::Client::new());

    let (events_tx, _) = tokio::sync::broadcast::channel::<String>(1024);
    let state = AppState {
        cfg: cfg.clone(),
        pool: pool.clone(),
        http: http_client,
        catalog: Arc::new(tokio::sync::RwLock::new(catalog)),
        settings: Arc::new(tokio::sync::RwLock::new(settings)),
        jwt_secret: Arc::new(jwt_secret),
        rate: Arc::new(tokio::sync::Mutex::new(HashMap::new())),
        auth_failures: Arc::new(tokio::sync::Mutex::new(HashMap::new())),
        key_inflight: Arc::new(tokio::sync::Mutex::new(HashMap::new())),
        cooldowns: Arc::new(tokio::sync::Mutex::new(HashMap::new())),
        health: Arc::new(tokio::sync::Mutex::new(HashMap::new())),
        events: events_tx,
        console_log: Arc::new(tokio::sync::Mutex::new(std::collections::VecDeque::new())),
        started_at: std::time::Instant::now(),
        shutdown_requested: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        shutdown_notify: Arc::new(tokio::sync::Notify::new()),
        mitm_abort: Arc::new(tokio::sync::Mutex::new(None)),
        metric_requests_total: Arc::new(std::sync::atomic::AtomicU64::new(0)),
        metric_errors_total: Arc::new(std::sync::atomic::AtomicU64::new(0)),
        metric_tokens_total: Arc::new(std::sync::atomic::AtomicI64::new(0)),
        metric_cache_hits: Arc::new(std::sync::atomic::AtomicU64::new(0)),
    };

    scheduler::spawn_all(&state);

    // MITM autostart tertunda bila settings mengaktifkannya (legacy starts deferred ~3s).
    {
        let st = state.clone();
        let enabled = st.settings.read().await.mitm_enabled;
        if enabled {
            tokio::spawn(async move {
                tokio::time::sleep(Duration::from_secs(3)).await;
                if let Err(e) = mitm::start(&st).await {
                    warn!("MITM autostart failed: {e:#}");
                }
            });
        }
    }

    let router = routes::build_router(state.clone()).await;
    let addr = format!("{}:{}", cfg.host, cfg.port);
    let listener = tokio::net::TcpListener::bind(&addr)
        .await
        .with_context_helper(&format!("bind {addr}"))?;
    write_pid_file(&cfg.data_dir, cfg.port);

    let display_host = if cfg.host == "0.0.0.0" {
        "localhost".to_string()
    } else {
        cfg.host.clone()
    };
    println!(
        "\n🚀 9router-rust v{} (legacy-compatible with 9router 0.5.128 data)",
        env!("CARGO_PKG_VERSION")
    );
    println!("   Dashboard: http://{display_host}:{}/dashboard", cfg.port);
    println!("   Gateway:   http://{display_host}:{}/v1", cfg.port);
    if cfg.host == "0.0.0.0" {
        if let Some(ip) = lan_ip() {
            println!("\x1b[33m⚠ Network-exposed: reachable at http://{ip}:{} (bound 0.0.0.0). Use --host 127.0.0.1 for local-only.\x1b[0m", cfg.port);
        }
    }
    if args.browser && !args.no_browser {
        open_browser(&format!("http://{display_host}:{}/dashboard", cfg.port));
    }
    let _ = std::io::stdout().flush();

    let shutdown_state = state.clone();
    let (shutdown_tx, shutdown_rx) = tokio::sync::watch::channel(false);
    let watcher_state = state.clone();
    let watcher_tx = shutdown_tx.clone();
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(Duration::from_millis(200)).await;
            if watcher_state.shutdown_requested.load(Ordering::Relaxed) {
                let _ = watcher_tx.send(true);
                break;
            }
        }
    });
    let _ = shutdown_state;

    let server_task = tokio::spawn(async move {
        axum::serve(
            listener,
            router.into_make_service_with_connect_info::<std::net::SocketAddr>(),
        )
        .with_graceful_shutdown(async move {
            let mut rx = shutdown_rx.clone();
            let _ = rx.changed().await;
        })
        .await
    });

    if args.tui {
        run_tui_menu(&state, &cfg).await;
        state.shutdown_requested.store(true, Ordering::Relaxed);
    } else {
        // Tunggu Ctrl+C atau /api/shutdown.
        tokio::select! {
            _ = tokio::signal::ctrl_c() => { println!("\nExiting..."); }
            _ = async {
                loop {
                    tokio::time::sleep(Duration::from_millis(250)).await;
                    if state.shutdown_requested.load(Ordering::Relaxed) { break; }
                }
            } => { println!("\nShutting down (requested via API)..."); }
        }
        state.shutdown_requested.store(true, Ordering::Relaxed);
    }

    let _ = tokio::time::timeout(Duration::from_secs(5), server_task).await;
    // Bersihkan MITM bila jalan.
    mitm::stop(&state).await;
    remove_pid_file_if_owner(&cfg.data_dir);
    Ok(())
}

trait WithContextHelper<T> {
    fn with_context_helper(self, ctx: &str) -> anyhow::Result<T>;
}
impl<T, E: std::fmt::Display> WithContextHelper<T> for Result<T, E> {
    fn with_context_helper(self, ctx: &str) -> anyhow::Result<T> {
        self.map_err(|e| anyhow::anyhow!("{ctx}: {e}"))
    }
}

#[cfg(unix)]
fn libc_setsid() {
    // setsid(2) via libc yang sudah tertaut lewat dependensi (hindari dependensi baru).
    extern "C" {
        fn setsid() -> i32;
    }
    unsafe {
        setsid();
    }
}

/// Menu terminal interaktif (porting ringan terminalUI.js legacy).
async fn run_tui_menu(state: &AppState, cfg: &AppConfig) {
    let stdin = tokio::io::stdin();
    let mut lines = BufReader::new(stdin).lines();
    println!("\n📡 9Router Terminal UI (Rust)");
    loop {
        // Header segar tiap iterasi menu.
        let tunnel_url = state
            .settings
            .read()
            .await
            .get("tunnelUrl")
            .and_then(|v| v.as_str().map(|s| s.to_string()))
            .unwrap_or_default();
        let tunnel_on = state.settings.read().await.tunnel_enabled;
        println!(
            "Endpoint: {}/v1 · Tunnel: {}",
            if tunnel_on && !tunnel_url.is_empty() {
                tunnel_url.clone()
            } else {
                format!("http://localhost:{}", cfg.port)
            },
            if tunnel_on { "ON" } else { "OFF (local only)" }
        );
        let keys: Vec<crate::db::ApiKeyRow> =
            sqlx::query_as("SELECT * FROM apiKeys ORDER BY createdAt ASC")
                .fetch_all(&state.pool)
                .await
                .unwrap_or_default();
        for k in &keys {
            println!("Key: {} ({})", k.name.clone().unwrap_or_default(), k.key);
        }
        println!("\n1) Web UI (open browser)\n2) Providers\n3) API Keys\n4) Combos\n5) Settings — toggle RTK\n6) Exit");
        print!("Choose: ");
        let _ = std::io::stdout().flush();
        let Ok(Some(choice)) = lines.next_line().await else {
            break;
        };
        match choice.trim() {
            "1" => {
                open_browser(&format!("http://localhost:{}/dashboard", cfg.port));
                println!("Opened dashboard. Press Enter to return to menu.");
                let _ = lines.next_line().await;
            }
            "2" => {
                let rows: Vec<crate::db::ConnectionRow> =
                    sqlx::query_as("SELECT * FROM providerConnections ORDER BY provider")
                        .fetch_all(&state.pool)
                        .await
                        .unwrap_or_default();
                if rows.is_empty() {
                    println!("(no connections — add them in the web UI)");
                }
                for r in &rows {
                    println!(
                        "- {} ({}) {}",
                        r.provider,
                        r.auth_type,
                        r.name
                            .clone()
                            .unwrap_or_else(|| r.email.clone().unwrap_or_default())
                    );
                }
            }
            "3" => {
                for k in &keys {
                    println!(
                        "- {} ({})",
                        k.name.clone().unwrap_or_default(),
                        core_auth::mask_key(&k.key)
                    );
                }
                if keys.is_empty() {
                    println!("(no keys)");
                }
            }
            "4" => {
                let rows: Vec<crate::db::ComboRow> =
                    sqlx::query_as("SELECT * FROM combos ORDER BY name")
                        .fetch_all(&state.pool)
                        .await
                        .unwrap_or_default();
                for r in &rows {
                    println!("- {}: {}", r.name, r.models_list().join(" → "));
                }
                if rows.is_empty() {
                    println!("(no combos)");
                }
            }
            "5" => {
                let mut settings = state.settings.read().await.clone();
                settings.token_saver_enabled = !settings.token_saver_enabled;
                let on = settings.token_saver_enabled;
                if let Err(e) = db::save_settings(&state.pool, &settings, "tui", "").await {
                    println!("save failed: {e}");
                } else {
                    *state.settings.write().await = settings;
                    println!("RTK token saver: {}", if on { "ON" } else { "OFF" });
                }
            }
            "6" | "" => break,
            other => println!("Unknown choice: {other}"),
        }
    }
}
