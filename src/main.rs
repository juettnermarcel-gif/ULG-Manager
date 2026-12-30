mod api;
mod assets;
mod auth;
mod config;
mod files;
mod fs_safe;
mod monitor;
mod process;
mod query;
mod samba;
mod scheduler;
mod services;
mod tailscale;
mod terminal;
mod updater;
mod zip_stream;

use std::path::PathBuf;
use std::sync::Arc;

use axum::extract::DefaultBodyLimit;
use axum::middleware;
use axum::routing::{get, post, put};
use axum::Router;
use tokio::sync::RwLock;
use tracing::info;

use crate::auth::SessionStore;
use crate::config::{load_or_init_config, AppConfig};
use crate::monitor::ResourceMonitor;
use crate::process::ProcessManager;
use crate::query::PlayerQueryManager;
use crate::updater::UpdateManager;

pub struct AppState {
    pub config_path: PathBuf,
    pub config: RwLock<AppConfig>,
    pub sessions: SessionStore,
    pub processes: ProcessManager,
    pub monitor: ResourceMonitor,
    pub queries: PlayerQueryManager,
    pub updater: UpdateManager,
}

struct CliOptions {
    config_path: PathBuf,
    bind_override: Option<String>,
    password_override: Option<String>,
}

fn parse_cli() -> CliOptions {
    let mut config_path = std::env::var("GAMESERVER_GUI_CONFIG")
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from("config.json"));
    let mut bind_override = std::env::var("GAMESERVER_GUI_BIND").ok();
    let mut password_override = std::env::var("GAMESERVER_GUI_PASSWORD").ok();

    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "-c" | "--config" => {
                if let Some(val) = args.next() {
                    config_path = PathBuf::from(val);
                }
            }
            "-b" | "--bind" => {
                if let Some(val) = args.next() {
                    bind_override = Some(val);
                }
            }
            "-p" | "--password" => {
                if let Some(val) = args.next() {
                    password_override = Some(val);
                }
            }
            "-h" | "--help" => {
                println!(
                    "gameserver-gui - Ultra-Light Gameserver Web-GUI\n\n\
                     OPTIONEN:\n\
                       -c, --config <PFAD>     Pfad zur config.json (Standard: ./config.json)\n\
                       -b, --bind <IP:PORT>    Listen-Adresse (Standard: 0.0.0.0:8080)\n\
                       -p, --password <PASS>   Passwort initial setzen oder zurücksetzen\n\
                       -h, --help              Diese Hilfe anzeigen\n\n\
                     UMGEBUNGSVARIABLEN:\n\
                       GAMESERVER_GUI_CONFIG, GAMESERVER_GUI_BIND, GAMESERVER_GUI_PASSWORD"
                );
                std::process::exit(0);
            }
            other => {
                eprintln!("Unbekannte Option: {} (nutze --help)", other);
                std::process::exit(2);
            }
        }
    }

    CliOptions {
        config_path,
        bind_override,
        password_override,
    }
}

fn main() {
    // Use 2 Tokio worker threads for a minimal RAM footprint while remaining fully concurrent.
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("Tokio-Runtime konnte nicht gestartet werden");

    runtime.block_on(async_main());
}

async fn async_main() {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "gameserver_gui=info".into()),
        )
        .with_target(false)
        .compact()
        .init();

    let opts = parse_cli();
    let (cfg, generated_pw) = match load_or_init_config(
        &opts.config_path,
        opts.bind_override.as_deref(),
        opts.password_override.as_deref(),
    ) {
        Ok(v) => v,
        Err(e) => {
            eprintln!("Fehler beim Laden der Konfiguration: {}", e);
            std::process::exit(1);
        }
    };

    let bind_addr = cfg.bind_addr.clone();

    if let Some(pw) = generated_pw {
        println!("============================================================");
        println!("  ERSTSTART: Neue Konfiguration erstellt ({})", opts.config_path.display());
        println!("  Initiales Login-Passwort: {}", pw);
        println!("  (Kann jederzeit in der Web-GUI unter Einstellungen geändert werden)");
        println!("============================================================");
    } else if opts.password_override.is_some() {
        info!("Passwort wurde über CLI/Env aktualisiert.");
    }

    let state = Arc::new(AppState {
        config_path: opts.config_path,
        config: RwLock::new(cfg),
        sessions: SessionStore::new(),
        processes: ProcessManager::new(),
        monitor: ResourceMonitor::new(),
        queries: PlayerQueryManager::new(),
        updater: UpdateManager::new(),
    });

    scheduler::spawn_restart_scheduler(Arc::clone(&state));

    // Public auth endpoints
    let public_api = Router::new()
        .route("/api/auth/status", get(auth::auth_status))
        .route("/api/auth/login", post(auth::login))
        .route("/api/auth/logout", post(auth::logout));

    // Streaming upload routes with body limit disabled (chunks go straight to disk)
    let upload_api = Router::new()
        .route("/api/servers/{id}/files/upload", post(files::upload_files))
        .route("/api/system/update/upload", post(updater::upload_update))
        .layer(DefaultBodyLimit::disable());

    // Protected API routes (default 4 MiB JSON body limit for text editor saves)
    let protected_api = Router::new()
        .route("/api/auth/password", post(auth::change_password))
        .route("/api/host/reboot", post(api::host_reboot))
        .route("/api/host/shutdown", post(api::host_shutdown))
        .route("/api/system/update/status", get(updater::get_status))
        .route("/api/system/update/rollback", post(updater::rollback_update))
        .route("/api/tailscale/status", get(tailscale::get_status))
        .route("/api/tailscale/up", post(tailscale::tailscale_up))
        .route("/api/tailscale/down", post(tailscale::tailscale_down))
        .route("/api/tailscale/logout", post(tailscale::tailscale_logout))
        .route("/api/samba/status", get(samba::get_status))
        .route("/api/samba/start", post(samba::start_samba))
        .route("/api/samba/stop", post(samba::stop_samba))
        .route("/api/samba/autostart", post(samba::set_autostart))
        .route("/api/services", get(services::get_services_overview))
        .route("/api/services/control", post(services::control_service))
        .route("/api/services/ram-saver", post(services::gaming_ram_saver))
        .route("/api/services/vacuum-logs", post(services::vacuum_journal))
        .route("/api/terminal/ws", get(terminal::terminal_ws))
        .route("/api/servers", get(api::list_servers).post(api::create_server))
        .route("/api/servers/reorder", put(api::reorder_servers))
        .route(
            "/api/servers/{id}",
            put(api::update_server).delete(api::delete_server),
        )
        .route("/api/servers/{id}/schedule", put(api::update_server_schedule))
        .route("/api/servers/{id}/start", post(api::start_server))
        .route("/api/servers/{id}/stop", post(api::stop_server))
        .route("/api/servers/{id}/restart", post(api::restart_server))
        .route("/api/servers/{id}/command", post(api::send_server_command))
        .route("/api/servers/{id}/console/ws", get(api::console_ws))
        .route(
            "/api/servers/{id}/files",
            get(files::list_files).delete(files::delete_item),
        )
        .route("/api/servers/{id}/files/download", get(files::download_file))
        .route("/api/servers/{id}/files/download-dir", get(files::download_dir))
        .route(
            "/api/servers/{id}/files/content",
            get(files::read_file_content).put(files::write_file_content),
        )
        .route("/api/servers/{id}/files/mkdir", post(files::create_dir))
        .route("/api/servers/{id}/files/touch", post(files::create_file))
        .route("/api/servers/{id}/files/rename", post(files::rename_item))
        .route("/api/servers/{id}/files/extract", post(files::extract_archive))
        .layer(DefaultBodyLimit::max(4 * 1024 * 1024))
        .merge(upload_api)
        .route_layer(middleware::from_fn_with_state(
            Arc::clone(&state),
            auth::require_auth,
        ));

    let app = Router::new()
        .merge(public_api)
        .merge(protected_api)
        .fallback(get(assets::serve_static))
        .with_state(Arc::clone(&state));

    let listener = match tokio::net::TcpListener::bind(&bind_addr).await {
        Ok(l) => l,
        Err(e) => {
            eprintln!("Konnte nicht an {} binden: {}", bind_addr, e);
            std::process::exit(1);
        }
    };

    info!("Gameserver Web-GUI läuft auf http://{}", bind_addr);

    let shutdown_state = Arc::clone(&state);
    axum::serve(listener, app)
        .with_graceful_shutdown(shutdown_signal())
        .await
        .expect("HTTP-Server-Fehler");

    let servers = {
        let cfg = shutdown_state.config.read().await;
        cfg.servers.clone()
    };
    shutdown_state.processes.shutdown_all(&servers).await;
    info!("Gameserver Web-GUI sauber beendet.");
}

async fn shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };

    #[cfg(unix)]
    let terminate = async {
        use tokio::signal::unix::{signal, SignalKind};
        if let Ok(mut sigterm) = signal(SignalKind::terminate()) {
            sigterm.recv().await;
        }
    };

    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    tokio::select! {
        _ = ctrl_c => {},
        _ = terminate => {},
    }
}
