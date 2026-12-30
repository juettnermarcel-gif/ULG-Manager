use std::collections::HashMap;
use std::path::{Component, Path};
use std::sync::Arc;

use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Path as AxumPath, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;
use futures_util::{SinkExt, StreamExt};
use serde::{Deserialize, Serialize};
use tokio::sync::broadcast::error::RecvError;
use uuid::Uuid;

use crate::config::{parse_command_line, save_config, RestartSchedule, ServerConfig};
use crate::monitor::{HostStats, PortInfo, ServerResourceStats};
use crate::process::{RuntimeSnapshot, ServerStatus};
use crate::query::PlayerQueryInfo;
use crate::scheduler::{local_now, next_restart_display};
use crate::AppState;

#[derive(Serialize)]
pub struct ServerOverview {
    #[serde(flatten)]
    pub config: ServerConfig,
    pub command_display: String,
    pub next_restart: Option<String>,
    pub runtime: RuntimeSnapshot,
    pub resources: ServerResourceStats,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub players: Option<PlayerQueryInfo>,
}

#[derive(Serialize)]
pub struct ServersListResponse {
    pub server_time: String,
    pub servers_root: String,
    pub wine_installed: bool,
    pub host: HostStats,
    pub servers: Vec<ServerOverview>,
}

#[derive(Deserialize)]
pub struct StatsQuery {
    #[serde(default)]
    pub refresh_disk: bool,
}

fn format_command_display(executable: &str, args: &[String]) -> String {
    if executable.trim().is_empty() {
        return String::new();
    }
    let mut parts = Vec::with_capacity(1 + args.len());
    parts.push(quote_if_needed(executable));
    for a in args {
        parts.push(quote_if_needed(a));
    }
    parts.join(" ")
}

fn quote_if_needed(s: &str) -> String {
    if s.is_empty() || s.contains(' ') || s.contains('"') || s.contains('\'') {
        format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\""))
    } else {
        s.to_string()
    }
}

pub async fn list_servers(
    State(state): State<Arc<AppState>>,
    Query(query): Query<StatsQuery>,
) -> Json<ServersListResponse> {
    let (configs, servers_root) = {
        let cfg = state.config.read().await;
        (cfg.servers.clone(), cfg.servers_root.clone())
    };

    let mut snaps = Vec::with_capacity(configs.len());
    let mut sample_input = Vec::with_capacity(configs.len());
    for srv in &configs {
        let snap = state.processes.snapshot(&srv.id).await;
        sample_input.push((srv.id.clone(), srv.work_dir.clone(), snap.pid));
        snaps.push(snap);
    }

    let (host, mut res_map) = state
        .monitor
        .sample_all(&sample_input, query.refresh_disk)
        .await;

    let running_for_query: Vec<(ServerConfig, Vec<PortInfo>)> = configs
        .iter()
        .zip(snaps.iter())
        .filter(|(_, snap)| snap.status == ServerStatus::Running)
        .map(|(srv, _)| {
            let ports = res_map
                .get(&srv.id)
                .map(|r| r.ports.clone())
                .unwrap_or_default();
            (srv.clone(), ports)
        })
        .collect();
    let mut players_map = state.queries.query_servers(running_for_query).await;

    let now = local_now();
    let mut servers = Vec::with_capacity(configs.len());
    for (srv, runtime) in configs.into_iter().zip(snaps.into_iter()) {
        let resources = res_map.remove(&srv.id).unwrap_or(ServerResourceStats {
            cpu_percent: 0.0,
            ram_bytes: 0,
            dir_size_bytes: 0,
            disk_total_bytes: 0,
            disk_free_bytes: 0,
            ports: Vec::new(),
        });
        let players = players_map.remove(&srv.id);
        let command_display = format_command_display(&srv.executable, &srv.args);
        let next_restart = next_restart_display(&srv.restart_schedule, now);
        servers.push(ServerOverview {
            config: srv,
            command_display,
            next_restart,
            runtime,
            resources,
            players,
        });
    }

    let wine_installed = Path::new("/usr/bin/wine").is_file()
        || Path::new("/usr/bin/wine64").is_file()
        || Path::new("/usr/local/bin/wine").is_file();

    Json(ServersListResponse {
        server_time: now.hm_string(),
        servers_root,
        wine_installed,
        host,
        servers,
    })
}

#[derive(Deserialize)]
pub struct UpsertServerRequest {
    pub name: String,
    #[serde(default)]
    pub server_type: Option<String>,
    #[serde(default)]
    pub steam_app_id: Option<String>,
    #[serde(default)]
    pub steam_login: Option<String>,
    #[serde(default)]
    pub steam_beta: Option<String>,
    #[serde(default)]
    pub steam_beta_password: Option<String>,
    #[serde(default = "default_true_val")]
    pub steam_validate: bool,
    #[serde(default)]
    pub steam_platform: Option<String>,
    pub work_dir: String,
    /// Preferred: single command line parsed safely via shlex (no shell!).
    #[serde(default)]
    pub command_line: Option<String>,
    /// Alternative explicit executable + args.
    #[serde(default)]
    pub executable: Option<String>,
    #[serde(default)]
    pub args: Option<Vec<String>>,
    #[serde(default)]
    pub env: HashMap<String, String>,
    #[serde(default)]
    pub stop_command: Option<String>,
    #[serde(default = "default_timeout")]
    pub stop_timeout_secs: u64,
    #[serde(default)]
    pub create_dir: bool,
}

fn default_timeout() -> u64 {
    15
}

fn default_true_val() -> bool {
    true
}

fn build_server_config(
    id: String,
    req: UpsertServerRequest,
    existing_schedule: RestartSchedule,
    servers_root: &str,
) -> Result<ServerConfig, String> {
    let server_type = req
        .server_type
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());

    let steam_app_id = req
        .steam_app_id
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());

    let steam_login = req
        .steam_login
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());

    let steam_beta = req
        .steam_beta
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());

    let steam_beta_password = req
        .steam_beta_password
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());

    let steam_platform = req
        .steam_platform
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty());

    let allow_empty_cmd = server_type.as_deref() == Some("steamcmd") && steam_app_id.is_some();

    let (executable, args) = if let Some(ref cmd_line) = req.command_line {
        if !cmd_line.trim().is_empty() {
            parse_command_line(cmd_line)?
        } else if let Some(exe) = req.executable.filter(|e| !e.trim().is_empty()) {
            (exe.trim().to_string(), req.args.unwrap_or_default())
        } else if allow_empty_cmd {
            (String::new(), Vec::new())
        } else {
            return Err("Startbefehl darf nicht leer sein.".into());
        }
    } else if let Some(exe) = req.executable.filter(|e| !e.trim().is_empty()) {
        (exe.trim().to_string(), req.args.unwrap_or_default())
    } else if allow_empty_cmd {
        (String::new(), Vec::new())
    } else {
        return Err("Startbefehl darf nicht leer sein.".into());
    };

    let stop_command = req
        .stop_command
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());

    let raw_wd = req.work_dir.trim();
    if raw_wd.is_empty() {
        return Err("Ordnername / Arbeitsverzeichnis darf nicht leer sein.".into());
    }
    let resolved_work_dir = if raw_wd.starts_with('/') {
        raw_wd.to_string()
    } else {
        let rel = Path::new(raw_wd);
        if rel
            .components()
            .any(|c| matches!(c, Component::ParentDir | Component::RootDir | Component::Prefix(_)))
        {
            return Err("Ordnername darf kein '..' enthalten.".into());
        }
        Path::new(servers_root)
            .join(rel)
            .to_string_lossy()
            .to_string()
    };

    let cfg = ServerConfig {
        id,
        name: req.name.trim().to_string(),
        server_type,
        steam_app_id,
        steam_login,
        steam_beta,
        steam_beta_password,
        steam_validate: req.steam_validate,
        steam_platform,
        work_dir: resolved_work_dir,
        executable,
        args,
        env: req.env,
        stop_command,
        stop_timeout_secs: req.stop_timeout_secs,
        restart_schedule: existing_schedule,
    };

    cfg.validate()?;

    let wd = Path::new(&cfg.work_dir);
    if !wd.exists() {
        if req.create_dir {
            std::fs::create_dir_all(wd).map_err(|e| {
                format!(
                    "Arbeitsverzeichnis '{}' konnte nicht erstellt werden: {}",
                    cfg.work_dir, e
                )
            })?;
        } else {
            return Err(format!(
                "Arbeitsverzeichnis '{}' existiert nicht (aktiviere 'Ordner erstellen' oder lege ihn vorher an).",
                cfg.work_dir
            ));
        }
    } else if !wd.is_dir() {
        return Err(format!(
            "Arbeitsverzeichnis '{}' ist kein Ordner.",
            cfg.work_dir
        ));
    }

    Ok(cfg)
}

pub async fn create_server(
    State(state): State<Arc<AppState>>,
    Json(payload): Json<UpsertServerRequest>,
) -> Response {
    let servers_root = state.config.read().await.servers_root.clone();
    let id = Uuid::new_v4().to_string();
    let srv = match build_server_config(id, payload, RestartSchedule::default(), &servers_root) {
        Ok(s) => s,
        Err(e) => {
            return (StatusCode::BAD_REQUEST, Json(serde_json::json!({ "error": e })))
                .into_response();
        }
    };

    let mut cfg = state.config.write().await;
    cfg.servers.push(srv.clone());
    if let Err(e) = save_config(&state.config_path, &cfg) {
        cfg.servers.pop();
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": e })),
        )
            .into_response();
    }

    (StatusCode::CREATED, Json(srv)).into_response()
}

pub async fn update_server(
    State(state): State<Arc<AppState>>,
    AxumPath(server_id): AxumPath<String>,
    Json(payload): Json<UpsertServerRequest>,
) -> Response {
    let (existing_schedule, servers_root) = {
        let cfg = state.config.read().await;
        match cfg.servers.iter().find(|s| s.id == server_id) {
            Some(s) => (s.restart_schedule.clone(), cfg.servers_root.clone()),
            None => {
                return (
                    StatusCode::NOT_FOUND,
                    Json(serde_json::json!({ "error": "Gameserver nicht gefunden." })),
                )
                    .into_response();
            }
        }
    };

    let updated = match build_server_config(server_id.clone(), payload, existing_schedule, &servers_root) {
        Ok(s) => s,
        Err(e) => {
            return (StatusCode::BAD_REQUEST, Json(serde_json::json!({ "error": e })))
                .into_response();
        }
    };

    let mut cfg = state.config.write().await;
    let Some(pos) = cfg.servers.iter().position(|s| s.id == server_id) else {
        return (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({ "error": "Gameserver nicht gefunden." })),
        )
            .into_response();
    };

    let backup = cfg.servers[pos].clone();
    cfg.servers[pos] = updated.clone();
    if let Err(e) = save_config(&state.config_path, &cfg) {
        cfg.servers[pos] = backup;
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": e })),
        )
            .into_response();
    }

    Json(updated).into_response()
}

pub async fn update_server_schedule(
    State(state): State<Arc<AppState>>,
    AxumPath(server_id): AxumPath<String>,
    Json(mut schedule): Json<RestartSchedule>,
) -> Response {
    if let Err(e) = schedule.normalize_and_validate() {
        return (StatusCode::BAD_REQUEST, Json(serde_json::json!({ "error": e }))).into_response();
    }

    let mut cfg = state.config.write().await;
    let Some(srv) = cfg.servers.iter_mut().find(|s| s.id == server_id) else {
        return (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({ "error": "Gameserver nicht gefunden." })),
        )
            .into_response();
    };

    let backup = srv.restart_schedule.clone();
    srv.restart_schedule = schedule.clone();
    if let Err(e) = save_config(&state.config_path, &cfg) {
        if let Some(s) = cfg.servers.iter_mut().find(|s| s.id == server_id) {
            s.restart_schedule = backup;
        }
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": e })),
        )
            .into_response();
    }

    let next_restart = next_restart_display(&schedule, local_now());
    Json(serde_json::json!({
        "ok": true,
        "restart_schedule": schedule,
        "next_restart": next_restart
    }))
    .into_response()
}

#[derive(Deserialize)]
pub struct ReorderServersRequest {
    pub ids: Vec<String>,
}

pub async fn reorder_servers(
    State(state): State<Arc<AppState>>,
    Json(payload): Json<ReorderServersRequest>,
) -> Response {
    let mut cfg = state.config.write().await;
    if payload.ids.len() != cfg.servers.len() {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": "Ungültige Serverliste für Reihenfolge." })),
        )
            .into_response();
    }

    let mut by_id: HashMap<String, ServerConfig> = cfg
        .servers
        .iter()
        .cloned()
        .map(|s| (s.id.clone(), s))
        .collect();

    let mut reordered = Vec::with_capacity(cfg.servers.len());
    for id in &payload.ids {
        let Some(srv) = by_id.remove(id) else {
            return (
                StatusCode::BAD_REQUEST,
                Json(serde_json::json!({ "error": "Unbekannte oder doppelte Server-ID." })),
            )
                .into_response();
        };
        reordered.push(srv);
    }

    let backup = std::mem::replace(&mut cfg.servers, reordered);
    if let Err(e) = save_config(&state.config_path, &cfg) {
        cfg.servers = backup;
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": e })),
        )
            .into_response();
    }

    Json(serde_json::json!({ "ok": true })).into_response()
}

#[derive(Deserialize)]
pub struct DeleteServerQuery {
    #[serde(default)]
    pub delete_files: bool,
}

pub async fn delete_server(
    State(state): State<Arc<AppState>>,
    AxumPath(server_id): AxumPath<String>,
    Query(query): Query<DeleteServerQuery>,
) -> Response {
    let snap = state.processes.snapshot(&server_id).await;
    if snap.status != ServerStatus::Stopped {
        return (
            StatusCode::CONFLICT,
            Json(serde_json::json!({
                "error": "Bitte stoppe den Server, bevor er entfernt wird."
            })),
        )
            .into_response();
    }

    let (work_dir_to_delete, servers_root_str) = {
        let cfg = state.config.read().await;
        let Some(srv) = cfg.servers.iter().find(|s| s.id == server_id) else {
            return (
                StatusCode::NOT_FOUND,
                Json(serde_json::json!({ "error": "Gameserver nicht gefunden." })),
            )
                .into_response();
        };

        if query.delete_files {
            // Refuse deleting a folder if another configured server points to the same path
            let shared = cfg
                .servers
                .iter()
                .any(|other| other.id != server_id && other.work_dir == srv.work_dir);
            if shared {
                return (
                    StatusCode::CONFLICT,
                    Json(serde_json::json!({
                        "error": "Ordner wird noch von einem anderen Gameserver verwendet und kann nicht mitgelöscht werden."
                    })),
                )
                    .into_response();
            }
            (Some(srv.work_dir.clone()), cfg.servers_root.clone())
        } else {
            (None, cfg.servers_root.clone())
        }
    };

    // Validate & delete directory strictly inside servers_root BEFORE removing config entry
    let mut files_deleted = false;
    if let Some(wd_str) = work_dir_to_delete {
        let del_res = tokio::task::spawn_blocking(move || -> Result<bool, String> {
            let wd_path = Path::new(&wd_str);
            if !wd_path.exists() {
                return Ok(false);
            }
            let canon_root = std::fs::canonicalize(&servers_root_str).map_err(|e| {
                format!("Server-Wurzelordner konnte nicht geprüft werden: {}", e)
            })?;
            let canon_wd = std::fs::canonicalize(wd_path).map_err(|e| {
                format!("Arbeitsverzeichnis konnte nicht geprüft werden: {}", e)
            })?;
            if canon_wd == canon_root || !canon_wd.starts_with(&canon_root) {
                return Err(format!(
                    "Sicherheitsblock: Es dürfen nur Unterordner innerhalb von '{}' automatisch gelöscht werden.",
                    canon_root.display()
                ));
            }
            std::fs::remove_dir_all(&canon_wd)
                .map_err(|e| format!("Server-Ordner konnte nicht gelöscht werden: {}", e))?;
            Ok(true)
        })
        .await;

        match del_res {
            Ok(Ok(deleted)) => files_deleted = deleted,
            Ok(Err(e)) => {
                return (
                    StatusCode::FORBIDDEN,
                    Json(serde_json::json!({ "error": e })),
                )
                    .into_response();
            }
            Err(e) => {
                return (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(serde_json::json!({ "error": format!("Interner Fehler: {}", e) })),
                )
                    .into_response();
            }
        }
    }

    let mut cfg = state.config.write().await;
    let Some(pos) = cfg.servers.iter().position(|s| s.id == server_id) else {
        return (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({ "error": "Gameserver nicht gefunden." })),
        )
            .into_response();
    };

    let removed = cfg.servers.remove(pos);
    if let Err(e) = save_config(&state.config_path, &cfg) {
        cfg.servers.insert(pos, removed);
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": e })),
        )
            .into_response();
    }
    drop(cfg);

    state.processes.remove_runtime(&server_id).await;
    Json(serde_json::json!({ "ok": true, "files_deleted": files_deleted })).into_response()
}

async fn find_server(state: &AppState, server_id: &str) -> Result<ServerConfig, Response> {
    let cfg = state.config.read().await;
    cfg.servers
        .iter()
        .find(|s| s.id == server_id)
        .cloned()
        .ok_or_else(|| {
            (
                StatusCode::NOT_FOUND,
                Json(serde_json::json!({ "error": "Gameserver nicht gefunden." })),
            )
                .into_response()
        })
}

pub async fn start_server(
    State(state): State<Arc<AppState>>,
    AxumPath(server_id): AxumPath<String>,
) -> Response {
    let srv = match find_server(&state, &server_id).await {
        Ok(s) => s,
        Err(r) => return r,
    };
    match state.processes.start(&srv).await {
        Ok(snap) => Json(snap).into_response(),
        Err(e) => (StatusCode::BAD_REQUEST, Json(serde_json::json!({ "error": e }))).into_response(),
    }
}

pub async fn stop_server(
    State(state): State<Arc<AppState>>,
    AxumPath(server_id): AxumPath<String>,
) -> Response {
    let srv = match find_server(&state, &server_id).await {
        Ok(s) => s,
        Err(r) => return r,
    };
    match state.processes.stop(&srv).await {
        Ok(()) => Json(serde_json::json!({ "ok": true })).into_response(),
        Err(e) => (StatusCode::BAD_REQUEST, Json(serde_json::json!({ "error": e }))).into_response(),
    }
}

#[derive(Deserialize, Default)]
pub struct RestartRequest {
    #[serde(default)]
    pub update: bool,
}

pub async fn restart_server(
    State(state): State<Arc<AppState>>,
    AxumPath(server_id): AxumPath<String>,
    payload: Option<Json<RestartRequest>>,
) -> Response {
    let srv = match find_server(&state, &server_id).await {
        Ok(s) => s,
        Err(r) => return r,
    };
    let do_update = payload.map(|Json(p)| p.update).unwrap_or(false);
    if do_update {
        if srv.steam_app_id.as_deref().map(|s| s.is_empty()).unwrap_or(true) {
            return (
                StatusCode::BAD_REQUEST,
                Json(serde_json::json!({
                    "error": "Für diesen Server ist keine Steam App-ID konfiguriert."
                })),
            )
                .into_response();
        }
        let st = Arc::clone(&state);
        tokio::spawn(async move {
            let _ = st.processes.restart_with_steam_update(&srv).await;
        });
        return Json(serde_json::json!({ "ok": true, "updating": true })).into_response();
    }

    match state.processes.restart(&srv).await {
        Ok(snap) => Json(snap).into_response(),
        Err(e) => (StatusCode::BAD_REQUEST, Json(serde_json::json!({ "error": e }))).into_response(),
    }
}

#[derive(Deserialize)]
pub struct CommandRequest {
    pub command: String,
}

pub async fn send_server_command(
    State(state): State<Arc<AppState>>,
    AxumPath(server_id): AxumPath<String>,
    Json(payload): Json<CommandRequest>,
) -> Response {
    if let Err(r) = find_server(&state, &server_id).await {
        return r;
    }
    match state
        .processes
        .send_command(&server_id, &payload.command)
        .await
    {
        Ok(()) => Json(serde_json::json!({ "ok": true })).into_response(),
        Err(e) => (StatusCode::BAD_REQUEST, Json(serde_json::json!({ "error": e }))).into_response(),
    }
}

pub async fn console_ws(
    State(state): State<Arc<AppState>>,
    AxumPath(server_id): AxumPath<String>,
    ws: WebSocketUpgrade,
) -> Response {
    if let Err(r) = find_server(&state, &server_id).await {
        return r;
    }
    ws.on_upgrade(move |socket| handle_console_socket(state, server_id, socket))
}

#[derive(Deserialize)]
struct WsClientMsg {
    #[serde(rename = "type")]
    msg_type: String,
    #[serde(default)]
    command: String,
}

async fn handle_console_socket(state: Arc<AppState>, server_id: String, socket: WebSocket) {
    let (history, snap, mut rx) = state.processes.subscribe_console(&server_id).await;
    let (mut ws_tx, mut ws_rx) = socket.split();

    let init_payload = serde_json::json!({
        "type": "init",
        "lines": history,
        "status": snap
    })
    .to_string();

    if ws_tx.send(Message::Text(init_payload.into())).await.is_err() {
        return;
    }

    let send_task = tokio::spawn(async move {
        loop {
            match rx.recv().await {
                Ok(ev) => {
                    if let Ok(json) = serde_json::to_string(&ev) {
                        if ws_tx.send(Message::Text(json.into())).await.is_err() {
                            break;
                        }
                    }
                }
                Err(RecvError::Lagged(skipped)) => {
                    let warn_msg = serde_json::json!({
                        "type": "log",
                        "line": format!("[GUI] ({} Zeilen wegen hoher Ausgabe übersprungen)", skipped)
                    })
                    .to_string();
                    if ws_tx.send(Message::Text(warn_msg.into())).await.is_err() {
                        break;
                    }
                }
                Err(RecvError::Closed) => break,
            }
        }
    });

    let recv_state = Arc::clone(&state);
    let recv_id = server_id.clone();
    let recv_task = tokio::spawn(async move {
        while let Some(Ok(msg)) = ws_rx.next().await {
            match msg {
                Message::Text(text) => {
                    if let Ok(parsed) = serde_json::from_str::<WsClientMsg>(text.as_str()) {
                        if parsed.msg_type == "command" && !parsed.command.is_empty() {
                            let _ = recv_state
                                .processes
                                .send_command(&recv_id, &parsed.command)
                                .await;
                        }
                    }
                }
                Message::Close(_) => break,
                _ => {}
            }
        }
    });

    tokio::select! {
        _ = send_task => {},
        _ = recv_task => {},
    }
}

#[derive(Clone, Copy)]
enum HostPowerAction {
    Reboot,
    Shutdown,
}

pub async fn host_reboot(State(state): State<Arc<AppState>>) -> Response {
    trigger_host_power(state, HostPowerAction::Reboot).await
}

pub async fn host_shutdown(State(state): State<Arc<AppState>>) -> Response {
    trigger_host_power(state, HostPowerAction::Shutdown).await
}

async fn trigger_host_power(state: Arc<AppState>, action: HostPowerAction) -> Response {
    #[cfg(not(target_os = "linux"))]
    {
        let _ = (state, action);
        return (
            StatusCode::NOT_IMPLEMENTED,
            Json(serde_json::json!({
                "error": "Host-Neustart/Herunterfahren wird nur unter Linux unterstützt."
            })),
        )
            .into_response();
    }

    #[cfg(target_os = "linux")]
    {
        let sys_arg = match action {
            HostPowerAction::Reboot => "reboot",
            HostPowerAction::Shutdown => "poweroff",
        };
        let label = match action {
            HostPowerAction::Reboot => "Neustart",
            HostPowerAction::Shutdown => "Herunterfahren",
        };

        // Pre-flight check that sudoers permits this exact command before acknowledging.
        let check = tokio::process::Command::new("/usr/bin/sudo")
            .args(["-n", "-l", "/usr/bin/systemctl", sys_arg])
            .output()
            .await;

        let allowed = matches!(check, Ok(out) if out.status.success());
        if !allowed {
            return (
                StatusCode::FORBIDDEN,
                Json(serde_json::json!({
                    "error": format!(
                        "Keine sudo-Berechtigung für '/usr/bin/systemctl {}' konfiguriert.",
                        sys_arg
                    )
                })),
            )
                .into_response();
        }

        tokio::spawn(async move {
            let servers = {
                let cfg = state.config.read().await;
                cfg.servers.clone()
            };
            state.processes.shutdown_all(&servers).await;
            tokio::time::sleep(std::time::Duration::from_millis(500)).await;
            let _ = tokio::process::Command::new("/usr/bin/sudo")
                .args(["-n", "/usr/bin/systemctl", sys_arg])
                .status()
                .await;
        });

        Json(serde_json::json!({
            "ok": true,
            "message": format!("Server-{} wird ausgeführt (laufende Gameserver werden sauber gestoppt).", label)
        }))
        .into_response()
    }
}

