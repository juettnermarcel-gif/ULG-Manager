use std::collections::VecDeque;
use std::fs::{self, File};
use std::io;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use axum::extract::{Multipart, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;
use flate2::read::GzDecoder;
use serde::Serialize;
use tar::Archive;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::Command;
use tokio::sync::Mutex;
use tracing::{error, info};
use uuid::Uuid;
use zip::ZipArchive;

use crate::fs_safe::parse_archive_entry_segments;
use crate::process::ServerStatus;
use crate::AppState;

const MAX_UPDATE_LOG_LINES: usize = 400;
const MAX_UPLOAD_BYTES: u64 = 150 * 1024 * 1024; // 150 MiB

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum UpdatePhase {
    Idle,
    Extracting,
    Testing,
    Building,
    Installing,
    Restarting,
    Error,
}

impl UpdatePhase {
    fn is_busy(self) -> bool {
        matches!(
            self,
            UpdatePhase::Extracting
                | UpdatePhase::Testing
                | UpdatePhase::Building
                | UpdatePhase::Installing
                | UpdatePhase::Restarting
        )
    }
}

struct UpdateProgress {
    phase: UpdatePhase,
    step: u8,
    message: String,
    error: Option<String>,
    filename: Option<String>,
    started_at: Option<u64>,
    logs: VecDeque<String>,
}

impl UpdateProgress {
    fn new() -> Self {
        Self {
            phase: UpdatePhase::Idle,
            step: 0,
            message: "Bereit für Update-Paket.".into(),
            error: None,
            filename: None,
            started_at: None,
            logs: VecDeque::with_capacity(MAX_UPDATE_LOG_LINES),
        }
    }

    fn push_log(&mut self, line: impl Into<String>) {
        let s = line.into();
        if self.logs.len() >= MAX_UPDATE_LOG_LINES {
            self.logs.pop_front();
        }
        self.logs.push_back(s);
    }
}

pub struct UpdateManager {
    progress: Mutex<UpdateProgress>,
}

impl UpdateManager {
    pub fn new() -> Self {
        Self {
            progress: Mutex::new(UpdateProgress::new()),
        }
    }

    async fn push_log(&self, line: impl Into<String>) {
        let mut p = self.progress.lock().await;
        p.push_log(line);
    }

    async fn set_stage(&self, phase: UpdatePhase, step: u8, message: impl Into<String>) {
        let msg = message.into();
        let mut p = self.progress.lock().await;
        p.phase = phase;
        p.step = step;
        p.message = msg.clone();
        p.push_log(format!("[ULG Manager] {}", msg));
    }

    async fn set_error(&self, err: impl Into<String>) {
        let msg = err.into();
        let mut p = self.progress.lock().await;
        p.phase = UpdatePhase::Error;
        p.error = Some(msg.clone());
        p.message = "Update fehlgeschlagen.".into();
        p.push_log(format!("[FEHLER] {}", msg));
    }
}

#[derive(Serialize)]
pub struct UpdateStatusResponse {
    pub version: String,
    pub binary_path: String,
    pub binary_mtime: u64,
    pub src_dir: String,
    pub cargo_available: bool,
    pub backup_available: bool,
    pub running_servers: Vec<String>,
    pub phase: UpdatePhase,
    pub step: u8,
    pub message: String,
    pub error: Option<String>,
    pub filename: Option<String>,
    pub started_at: Option<u64>,
    pub logs: Vec<String>,
}

fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn current_binary_path() -> PathBuf {
    std::env::current_exe().unwrap_or_else(|_| PathBuf::from("/usr/local/bin/gameserver-gui"))
}

fn backup_binary_path(exe: &Path) -> PathBuf {
    let mut os = exe.as_os_str().to_os_string();
    os.push(".bak");
    PathBuf::from(os)
}

fn binary_mtime_secs(exe: &Path) -> u64 {
    fs::metadata(exe)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn resolve_src_dir(exe: &Path) -> PathBuf {
    if let Ok(env_dir) = std::env::var("ULG_SRC_DIR").or_else(|_| std::env::var("COREPANEL_SRC_DIR")) {
        let trimmed = env_dir.trim();
        if !trimmed.is_empty() {
            return PathBuf::from(trimmed);
        }
    }
    if let Some(home) = std::env::var_os("HOME") {
        let home_src = PathBuf::from(home).join("gameserver-gui-src");
        if home_src.exists() {
            return home_src;
        }
    }
    if let Some(parent) = exe.parent().and_then(|p| p.parent()) {
        let sibling = parent.join("gameserver-gui-src");
        if sibling.exists() {
            return sibling;
        }
    }
    if let Some(home) = std::env::var_os("HOME") {
        return PathBuf::from(home).join("gameserver-gui-src");
    }
    PathBuf::from("/tmp/gameserver-gui-src")
}

fn find_cargo_binary() -> Option<PathBuf> {
    if let Some(home) = std::env::var_os("HOME") {
        let rustup_cargo = PathBuf::from(home).join(".cargo/bin/cargo");
        if rustup_cargo.is_file() {
            return Some(rustup_cargo);
        }
    }
    for candidate in ["/usr/local/bin/cargo", "/usr/bin/cargo"] {
        let p = Path::new(candidate);
        if p.is_file() {
            return Some(p.to_path_buf());
        }
    }
    None
}

fn cargo_path_env(cargo_bin: &Path) -> String {
    let mut parts = Vec::new();
    if let Some(dir) = cargo_bin.parent().and_then(|p| p.to_str()) {
        parts.push(dir.to_string());
    }
    if let Ok(existing) = std::env::var("PATH") {
        parts.push(existing);
    } else {
        parts.push("/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin".into());
    }
    parts.join(":")
}

async fn collect_running_servers(state: &AppState) -> Vec<String> {
    let configs = {
        let cfg = state.config.read().await;
        cfg.servers.clone()
    };
    let mut running = Vec::new();
    for srv in configs {
        let snap = state.processes.snapshot(&srv.id).await;
        if snap.status != ServerStatus::Stopped {
            running.push(srv.name);
        }
    }
    running
}

fn json_error(status: StatusCode, msg: impl Into<String>) -> Response {
    (status, Json(serde_json::json!({ "error": msg.into() }))).into_response()
}

pub async fn get_status(State(state): State<Arc<AppState>>) -> Json<UpdateStatusResponse> {
    let exe = current_binary_path();
    let src_dir = resolve_src_dir(&exe);
    let backup_available = backup_binary_path(&exe).is_file();
    let cargo_available = find_cargo_binary().is_some();
    let running_servers = collect_running_servers(&state).await;

    let p = state.updater.progress.lock().await;
    Json(UpdateStatusResponse {
        version: env!("CARGO_PKG_VERSION").to_string(),
        binary_path: exe.display().to_string(),
        binary_mtime: binary_mtime_secs(&exe),
        src_dir: src_dir.display().to_string(),
        cargo_available,
        backup_available,
        running_servers,
        phase: p.phase,
        step: p.step,
        message: p.message.clone(),
        error: p.error.clone(),
        filename: p.filename.clone(),
        started_at: p.started_at,
        logs: p.logs.iter().cloned().collect(),
    })
}

pub async fn upload_update(
    State(state): State<Arc<AppState>>,
    mut multipart: Multipart,
) -> Response {
    let running = collect_running_servers(&state).await;
    if !running.is_empty() {
        return json_error(
            StatusCode::CONFLICT,
            format!(
                "Bitte stoppe zuerst alle laufenden Gameserver ({}), bevor du ULG Manager aktualisierst.",
                running.join(", ")
            ),
        );
    }

    let cargo_bin = match find_cargo_binary() {
        Some(c) => c,
        None => {
            return json_error(
                StatusCode::BAD_REQUEST,
                "Rust/Cargo wurde auf dem Server nicht gefunden. Bitte installiere Rust oder führe das Update manuell über install.sh aus.",
            );
        }
    };

    // Reserve update lock
    {
        let p = state.updater.progress.lock().await;
        if p.phase.is_busy() {
            return json_error(
                StatusCode::CONFLICT,
                "Es läuft bereits ein ULG Manager-Update. Bitte warte, bis es abgeschlossen ist.",
            );
        }
    }

    let staging_dir = std::env::temp_dir().join(format!("ulg-update-{}", Uuid::new_v4()));
    if let Err(e) = fs::create_dir_all(&staging_dir) {
        return json_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("Temporärer Update-Ordner konnte nicht erstellt werden: {}", e),
        );
    }

    let mut uploaded_path: Option<PathBuf> = None;
    let mut uploaded_name: Option<String> = None;

    while let Ok(Some(mut field)) = multipart.next_field().await {
        let orig_name = field
            .file_name()
            .map(|s| s.to_string())
            .unwrap_or_else(|| "update.tar.gz".into());
        let lower = orig_name.to_ascii_lowercase();
        let ext = if lower.ends_with(".tar.gz") {
            "tar.gz"
        } else if lower.ends_with(".tgz") {
            "tgz"
        } else if lower.ends_with(".zip") {
            "zip"
        } else {
            let _ = fs::remove_dir_all(&staging_dir);
            return json_error(
                StatusCode::BAD_REQUEST,
                "Ungültiges Dateiformat. Bitte lade ein .tar.gz-, .tgz- oder .zip-Paket hoch (z. B. gameserver-gui.tar.gz oder Gameserver_WebGUI.zip).",
            );
        };

        let target = staging_dir.join(format!("package.{}", ext));
        let mut out_file = match tokio::fs::File::create(&target).await {
            Ok(f) => f,
            Err(e) => {
                let _ = fs::remove_dir_all(&staging_dir);
                return json_error(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    format!("Konnte Upload-Datei nicht schreiben: {}", e),
                );
            }
        };

        let mut total_bytes: u64 = 0;
        while let Ok(Some(chunk)) = field.chunk().await {
            total_bytes += chunk.len() as u64;
            if total_bytes > MAX_UPLOAD_BYTES {
                drop(out_file);
                let _ = fs::remove_dir_all(&staging_dir);
                return json_error(
                    StatusCode::PAYLOAD_TOO_LARGE,
                    "Update-Paket überschreitet das Limit von 150 MB.",
                );
            }
            if let Err(e) = out_file.write_all(&chunk).await {
                drop(out_file);
                let _ = fs::remove_dir_all(&staging_dir);
                return json_error(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    format!("Fehler beim Speichern des Uploads: {}", e),
                );
            }
        }
        let _ = out_file.flush().await;
        uploaded_path = Some(target);
        uploaded_name = Some(orig_name);
        break;
    }

    let (pkg_path, pkg_name) = match (uploaded_path, uploaded_name) {
        (Some(p), Some(n)) => (p, n),
        _ => {
            let _ = fs::remove_dir_all(&staging_dir);
            return json_error(StatusCode::BAD_REQUEST, "Keine Update-Datei im Upload gefunden.");
        }
    };

    {
        let mut p = state.updater.progress.lock().await;
        if p.phase.is_busy() {
            let _ = fs::remove_dir_all(&staging_dir);
            return json_error(
                StatusCode::CONFLICT,
                "Es läuft bereits ein ULG Manager-Update.",
            );
        }
        p.phase = UpdatePhase::Extracting;
        p.step = 1;
        p.message = format!("Paket '{}' empfangen – wird entpackt und geprüft…", pkg_name);
        p.error = None;
        p.filename = Some(pkg_name.clone());
        p.started_at = Some(unix_now());
        p.logs.clear();
        p.push_log(format!("[ULG Manager] Update-Paket empfangen: {}", pkg_name));
    }

    let state_clone = Arc::clone(&state);
    tokio::spawn(async move {
        run_update_pipeline(state_clone, staging_dir, pkg_path, cargo_bin).await;
    });

    (
        StatusCode::ACCEPTED,
        Json(serde_json::json!({
            "ok": true,
            "message": "Update gestartet."
        })),
    )
        .into_response()
}

pub async fn rollback_update(State(state): State<Arc<AppState>>) -> Response {
    let running = collect_running_servers(&state).await;
    if !running.is_empty() {
        return json_error(
            StatusCode::CONFLICT,
            format!(
                "Bitte stoppe zuerst alle laufenden Gameserver ({}), bevor du ein Rollback startest.",
                running.join(", ")
            ),
        );
    }

    let exe = current_binary_path();
    let bak = backup_binary_path(&exe);
    if !bak.is_file() {
        return json_error(
            StatusCode::NOT_FOUND,
            "Keine Sicherungskopie (.bak) der vorherigen Version gefunden.",
        );
    }

    {
        let mut p = state.updater.progress.lock().await;
        if p.phase.is_busy() {
            return json_error(
                StatusCode::CONFLICT,
                "Es läuft bereits ein Update-Vorgang.",
            );
        }
        p.phase = UpdatePhase::Restarting;
        p.step = 5;
        p.message = "Vorherige Version wird wiederhergestellt – ULG Manager startet neu…".into();
        p.error = None;
        p.started_at = Some(unix_now());
        p.logs.clear();
        p.push_log("[ULG Manager] Rollback auf Sicherungskopie gestartet…");
    }

    let staged = exe.with_file_name("gameserver-gui.rollback");
    if let Err(e) = fs::copy(&bak, &staged) {
        state
            .updater
            .set_error(format!("Backup konnte nicht kopiert werden: {}", e))
            .await;
        return json_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("Backup konnte nicht kopiert werden: {}", e),
        );
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(&staged, fs::Permissions::from_mode(0o755));
    }
    if let Err(e) = fs::rename(&staged, &exe) {
        let _ = fs::remove_file(&staged);
        state
            .updater
            .set_error(format!("Rollback fehlgeschlagen: {}", e))
            .await;
        return json_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("Rollback fehlgeschlagen: {}", e),
        );
    }

    tokio::spawn(async move {
        trigger_self_restart().await;
    });

    (
        StatusCode::ACCEPTED,
        Json(serde_json::json!({
            "ok": true,
            "message": "Rollback abgeschlossen – ULG Manager startet neu…"
        })),
    )
        .into_response()
}

async fn run_update_pipeline(
    state: Arc<AppState>,
    staging_dir: PathBuf,
    pkg_path: PathBuf,
    cargo_bin: PathBuf,
) {
    let exe = current_binary_path();
    let src_dir = resolve_src_dir(&exe);

    // Step 1: Extract & locate source root
    let extract_dir = staging_dir.join("extracted");
    let pkg_clone = pkg_path.clone();
    let extract_clone = extract_dir.clone();
    let extracted_root = match tokio::task::spawn_blocking(move || {
        extract_and_locate_project_root(&pkg_clone, &extract_clone)
    })
    .await
    {
        Ok(Ok(root)) => root,
        Ok(Err(e)) => {
            let _ = fs::remove_dir_all(&staging_dir);
            state.updater.set_error(e).await;
            return;
        }
        Err(e) => {
            let _ = fs::remove_dir_all(&staging_dir);
            state
                .updater
                .set_error(format!("Entpack-Task abgebrochen: {}", e))
                .await;
            return;
        }
    };

    state
        .updater
        .push_log(format!(
            "[ULG Manager] Projektverzeichnis erkannt: {}",
            extracted_root.display()
        ))
        .await;

    // Sync extracted source files into src_dir (keeping existing Cargo target/ cache!)
    let sync_src = extracted_root.clone();
    let sync_dst = src_dir.clone();
    match tokio::task::spawn_blocking(move || sync_source_tree(&sync_src, &sync_dst)).await {
        Ok(Ok(())) => {}
        Ok(Err(e)) => {
            let _ = fs::remove_dir_all(&staging_dir);
            state.updater.set_error(e).await;
            return;
        }
        Err(e) => {
            let _ = fs::remove_dir_all(&staging_dir);
            state
                .updater
                .set_error(format!("Sync-Task abgebrochen: {}", e))
                .await;
            return;
        }
    }

    // Remove staging dir early so /tmp stays clean
    let _ = fs::remove_dir_all(&staging_dir);

    let path_env = cargo_path_env(&cargo_bin);

    // Step 2: Run cargo test
    state
        .updater
        .set_stage(
            UpdatePhase::Testing,
            2,
            "Führe automatische Sicherheitstests (cargo test) aus…",
        )
        .await;

    if let Err(e) = run_cargo_step(&state, &cargo_bin, &path_env, &src_dir, &["test"]).await {
        state
            .updater
            .set_error(format!("Tests fehlgeschlagen – Update abgebrochen: {}", e))
            .await;
        return;
    }

    // Step 3: Build release binary
    state
        .updater
        .set_stage(
            UpdatePhase::Building,
            3,
            "Kompiliere neue ULG Manager-Version (cargo build --release)…",
        )
        .await;

    if let Err(e) = run_cargo_step(
        &state,
        &cargo_bin,
        &path_env,
        &src_dir,
        &["build", "--release"],
    )
    .await
    {
        state
            .updater
            .set_error(format!("Kompilierung fehlgeschlagen: {}", e))
            .await;
        return;
    }

    // Step 4: Verify no gameserver was started while compiling, then atomically swap binary
    let running_now = collect_running_servers(&state).await;
    if !running_now.is_empty() {
        state
            .updater
            .set_error(format!(
                "Während der Kompilierung wurde ein Gameserver gestartet ({}). Bitte stoppe ihn und starte das Update erneut.",
                running_now.join(", ")
            ))
            .await;
        return;
    }

    state
        .updater
        .set_stage(
            UpdatePhase::Installing,
            4,
            "Sichere alte Version und installiere neue Binary…",
        )
        .await;

    let built_bin = src_dir.join("target/release/gameserver-gui");
    if !built_bin.is_file() {
        state
            .updater
            .set_error(format!(
                "Kompilierte Binary wurde nicht gefunden: {}",
                built_bin.display()
            ))
            .await;
        return;
    }

    let install_res = tokio::task::spawn_blocking(move || -> Result<(), String> {
        let bak = backup_binary_path(&exe);
        if exe.is_file() {
            fs::copy(&exe, &bak).map_err(|e| format!("Backup fehlgeschlagen: {}", e))?;
        }
        let staged_new = exe.with_file_name("gameserver-gui.new");
        fs::copy(&built_bin, &staged_new)
            .map_err(|e| format!("Neue Binary konnte nicht kopiert werden: {}", e))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&staged_new, fs::Permissions::from_mode(0o755))
                .map_err(|e| format!("chmod 755 fehlgeschlagen: {}", e))?;
        }
        fs::rename(&staged_new, &exe).map_err(|e| {
            let _ = fs::remove_file(&staged_new);
            format!("Atomarer Binary-Tausch fehlgeschlagen: {}", e)
        })?;
        Ok(())
    })
    .await;

    match install_res {
        Ok(Ok(())) => {}
        Ok(Err(e)) => {
            state.updater.set_error(e).await;
            return;
        }
        Err(e) => {
            state
                .updater
                .set_error(format!("Installations-Task abgebrochen: {}", e))
                .await;
            return;
        }
    }

    // Step 5: Announce restart, allow browser poll to see status, then restart service
    state
        .updater
        .set_stage(
            UpdatePhase::Restarting,
            5,
            "Installation abgeschlossen – ULG Manager startet automatisch neu…",
        )
        .await;

    info!("ULG Manager Update installiert – starte Dienst neu.");
    trigger_self_restart().await;
}

async fn run_cargo_step(
    state: &Arc<AppState>,
    cargo_bin: &Path,
    path_env: &str,
    src_dir: &Path,
    args: &[&str],
) -> Result<(), String> {
    let mut cmd = Command::new(cargo_bin);
    cmd.args(args)
        .current_dir(src_dir)
        .env("PATH", path_env)
        .env("CARGO_TERM_COLOR", "never")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    let mut child = cmd
        .spawn()
        .map_err(|e| format!("Konnte cargo nicht starten: {}", e))?;

    let stdout = child.stdout.take();
    let stderr = child.stderr.take();

    let s1 = Arc::clone(state);
    let t_out = tokio::spawn(async move {
        if let Some(out) = stdout {
            let mut lines = BufReader::new(out).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                if !line.trim().is_empty() {
                    s1.updater.push_log(line).await;
                }
            }
        }
    });

    let s2 = Arc::clone(state);
    let t_err = tokio::spawn(async move {
        if let Some(err) = stderr {
            let mut lines = BufReader::new(err).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                if !line.trim().is_empty() {
                    s2.updater.push_log(line).await;
                }
            }
        }
    });

    let status = child
        .wait()
        .await
        .map_err(|e| format!("Warten auf cargo fehlgeschlagen: {}", e))?;
    let _ = t_out.await;
    let _ = t_err.await;

    if status.success() {
        Ok(())
    } else {
        Err(format!(
            "cargo {} beendet mit Code {:?}",
            args.join(" "),
            status.code()
        ))
    }
}

async fn trigger_self_restart() {
    // Give the frontend 1.5s to poll the "restarting" status before exiting.
    tokio::time::sleep(Duration::from_millis(1500)).await;

    // 1. Try instant restart via systemd (if sudoers allows it)
    let sudo_res = Command::new("sudo")
        .args(["-n", "/usr/bin/systemctl", "restart", "gameserver-gui"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .await;

    if let Ok(st) = sudo_res {
        if st.success() {
            return;
        }
    }

    // 2. Fallback: exit non-zero so systemd's Restart=on-failure relaunches the new binary cleanly.
    error!("sudo systemctl restart nicht verfügbar – beende Prozess für systemd-Autoneustart.");
    std::process::exit(1);
}

/// Safely extracts `.tar.gz`/`.tgz`/`.zip` (including nested `Gameserver_WebGUI.zip` containing
/// a `.tar.gz`) and returns the validated project root directory containing Cargo.toml + src + frontend.
fn extract_and_locate_project_root(archive_path: &Path, extract_dir: &Path) -> Result<PathBuf, String> {
    fs::create_dir_all(extract_dir)
        .map_err(|e| format!("Entpack-Ordner konnte nicht erstellt werden: {}", e))?;

    let lower = archive_path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();

    if lower.ends_with(".zip") {
        extract_zip_safe(archive_path, extract_dir)?;
    } else if lower.ends_with(".tar.gz") || lower.ends_with(".tgz") {
        extract_tar_gz_safe(archive_path, extract_dir)?;
    } else {
        return Err("Nicht unterstütztes Archivformat.".into());
    }

    if let Some(root) = find_project_root(extract_dir) {
        return Ok(root);
    }

    // Support uploading the combined bundle (e.g. Gameserver_WebGUI.zip containing gameserver-gui.tar.gz)
    if let Some(nested_tar) = find_nested_tar_gz(extract_dir) {
        let inner_dir = extract_dir.join("_inner");
        fs::create_dir_all(&inner_dir)
            .map_err(|e| format!("Innerer Entpack-Ordner fehlgeschlagen: {}", e))?;
        extract_tar_gz_safe(&nested_tar, &inner_dir)?;
        if let Some(root) = find_project_root(&inner_dir) {
            return Ok(root);
        }
    }

    Err("Ungültiges Update-Paket: Cargo.toml, src/main.rs und frontend/index.html wurden im Archiv nicht gefunden.".into())
}

fn is_valid_project_root(dir: &Path) -> bool {
    dir.join("Cargo.toml").is_file()
        && dir.join("src/main.rs").is_file()
        && dir.join("frontend/index.html").is_file()
}

fn find_project_root(dir: &Path) -> Option<PathBuf> {
    if is_valid_project_root(dir) {
        return Some(dir.to_path_buf());
    }
    if let Ok(entries) = fs::read_dir(dir) {
        for entry in entries.flatten() {
            let p = entry.path();
            if p.is_dir() && is_valid_project_root(&p) {
                return Some(p);
            }
        }
    }
    None
}

fn find_nested_tar_gz(dir: &Path) -> Option<PathBuf> {
    if let Ok(entries) = fs::read_dir(dir) {
        for entry in entries.flatten() {
            let p = entry.path();
            if p.is_file() {
                let name = p
                    .file_name()
                    .and_then(|s| s.to_str())
                    .unwrap_or("")
                    .to_ascii_lowercase();
                if name.ends_with(".tar.gz") || name.ends_with(".tgz") {
                    return Some(p);
                }
            }
        }
    }
    None
}

fn extract_tar_gz_safe(archive_path: &Path, dest: &Path) -> Result<(), String> {
    let file = File::open(archive_path)
        .map_err(|e| format!("Archiv konnte nicht geöffnet werden: {}", e))?;
    let gz = GzDecoder::new(file);
    let mut tar = Archive::new(gz);

    let entries = tar
        .entries()
        .map_err(|e| format!("Ungültiges tar.gz-Archiv: {}", e))?;

    for entry_res in entries {
        let mut entry = entry_res.map_err(|e| format!("Archiv-Eintrag defekt: {}", e))?;
        let entry_type = entry.header().entry_type();
        if entry_type.is_symlink() || entry_type.is_hard_link() {
            continue;
        }
        let raw_path = entry
            .path()
            .map_err(|e| format!("Ungültiger Archivpfad: {}", e))?
            .into_owned();
        let segments = parse_archive_entry_segments(&raw_path)
            .map_err(|e| e.message().to_string())?;
        if segments.is_empty() {
            continue;
        }

        let mut out_path = dest.to_path_buf();
        for seg in &segments {
            out_path.push(seg);
        }

        if entry_type.is_dir() {
            fs::create_dir_all(&out_path)
                .map_err(|e| format!("Ordner konnte nicht erstellt werden: {}", e))?;
        } else if entry_type.is_file() {
            if let Some(parent) = out_path.parent() {
                fs::create_dir_all(parent)
                    .map_err(|e| format!("Elternordner konnte nicht erstellt werden: {}", e))?;
            }
            let mut out = File::create(&out_path)
                .map_err(|e| format!("Datei konnte nicht entpackt werden: {}", e))?;
            io::copy(&mut entry, &mut out)
                .map_err(|e| format!("Fehler beim Entpacken: {}", e))?;
        }
    }

    Ok(())
}

fn extract_zip_safe(archive_path: &Path, dest: &Path) -> Result<(), String> {
    let file = File::open(archive_path)
        .map_err(|e| format!("ZIP-Archiv konnte nicht geöffnet werden: {}", e))?;
    let mut zip = ZipArchive::new(file)
        .map_err(|e| format!("Ungültiges ZIP-Archiv: {}", e))?;

    for i in 0..zip.len() {
        let mut entry = zip
            .by_index(i)
            .map_err(|e| format!("ZIP-Eintrag defekt: {}", e))?;
        let raw_name = entry.name().replace('\\', "/");
        let segments = parse_archive_entry_segments(Path::new(&raw_name))
            .map_err(|e| e.message().to_string())?;
        if segments.is_empty() {
            continue;
        }

        let mut out_path = dest.to_path_buf();
        for seg in &segments {
            out_path.push(seg);
        }

        if entry.is_dir() {
            fs::create_dir_all(&out_path)
                .map_err(|e| format!("Ordner konnte nicht erstellt werden: {}", e))?;
        } else {
            if let Some(parent) = out_path.parent() {
                fs::create_dir_all(parent)
                    .map_err(|e| format!("Elternordner konnte nicht erstellt werden: {}", e))?;
            }
            let mut out = File::create(&out_path)
                .map_err(|e| format!("ZIP-Datei konnte nicht entpackt werden: {}", e))?;
            io::copy(&mut entry, &mut out)
                .map_err(|e| format!("Fehler beim Entpacken aus ZIP: {}", e))?;
        }
    }

    Ok(())
}

fn copy_dir_recursive(src: &Path, dst: &Path) -> Result<(), String> {
    fs::create_dir_all(dst)
        .map_err(|e| format!("Ordner '{}' konnte nicht erstellt werden: {}", dst.display(), e))?;
    for entry in fs::read_dir(src)
        .map_err(|e| format!("Ordner '{}' nicht lesbar: {}", src.display(), e))?
    {
        let entry = entry.map_err(|e| format!("Verzeichnisfehler: {}", e))?;
        let src_path = entry.path();
        let dst_path = dst.join(entry.file_name());
        let ftype = entry
            .file_type()
            .map_err(|e| format!("Dateityp-Fehler: {}", e))?;
        if ftype.is_symlink() {
            continue;
        }
        if ftype.is_dir() {
            copy_dir_recursive(&src_path, &dst_path)?;
        } else if ftype.is_file() {
            fs::copy(&src_path, &dst_path)
                .map_err(|e| format!("Kopieren von '{}' fehlgeschlagen: {}", src_path.display(), e))?;
        }
    }
    Ok(())
}

fn sync_source_tree(extracted_root: &Path, src_dir: &Path) -> Result<(), String> {
    fs::create_dir_all(src_dir)
        .map_err(|e| format!("Quellordner '{}' konnte nicht erstellt werden: {}", src_dir.display(), e))?;

    // Replace src/ and frontend/ cleanly while preserving Cargo's target/ cache
    for folder in ["src", "frontend"] {
        let dst_sub = src_dir.join(folder);
        if dst_sub.exists() {
            fs::remove_dir_all(&dst_sub)
                .map_err(|e| format!("Alter Ordner '{}' konnte nicht entfernt werden: {}", folder, e))?;
        }
        copy_dir_recursive(&extracted_root.join(folder), &dst_sub)?;
    }

    for file in ["Cargo.toml", "Cargo.lock", "install.sh", "README.md", "INSTALLATION.md"] {
        let src_file = extracted_root.join(file);
        if src_file.is_file() {
            fs::copy(&src_file, src_dir.join(file))
                .map_err(|e| format!("Kopieren von '{}' fehlgeschlagen: {}", file, e))?;
        }
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::write::GzEncoder;
    use flate2::Compression;
    use zip::write::SimpleFileOptions;

    fn make_sample_tar_gz(path: &Path) {
        let f = File::create(path).unwrap();
        let enc = GzEncoder::new(f, Compression::default());
        let mut builder = tar::Builder::new(enc);

        for (rel, body) in [
            ("Cargo.toml", "[package]\nname = \"gameserver-gui\"\n"),
            ("src/main.rs", "fn main() {}\n"),
            ("frontend/index.html", "<html><title>ULG Manager</title></html>"),
        ] {
            let mut header = tar::Header::new_gnu();
            header.set_size(body.len() as u64);
            header.set_mode(0o644);
            header.set_cksum();
            builder.append_data(&mut header, rel, body.as_bytes()).unwrap();
        }
        builder.into_inner().unwrap().finish().unwrap();
    }

    #[test]
    fn test_extract_direct_tar_gz_and_sync() {
        let tmp = std::env::temp_dir().join(format!("cp-upd-test-{}", Uuid::new_v4()));
        fs::create_dir_all(&tmp).unwrap();
        let tar_path = tmp.join("gameserver-gui.tar.gz");
        make_sample_tar_gz(&tar_path);

        let extracted = tmp.join("ext");
        let root = extract_and_locate_project_root(&tar_path, &extracted).unwrap();
        assert!(is_valid_project_root(&root));

        let target_src = tmp.join("src_dst");
        fs::create_dir_all(target_src.join("target")).unwrap();
        fs::write(target_src.join("target/keep.txt"), "cache").unwrap();
        sync_source_tree(&root, &target_src).unwrap();

        assert!(target_src.join("Cargo.toml").is_file());
        assert!(target_src.join("src/main.rs").is_file());
        assert!(target_src.join("frontend/index.html").is_file());
        assert_eq!(
            fs::read_to_string(target_src.join("target/keep.txt")).unwrap(),
            "cache"
        );

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn test_extract_nested_zip_bundle() {
        let tmp = std::env::temp_dir().join(format!("cp-upd-zip-{}", Uuid::new_v4()));
        fs::create_dir_all(&tmp).unwrap();
        let tar_path = tmp.join("gameserver-gui.tar.gz");
        make_sample_tar_gz(&tar_path);

        let zip_path = tmp.join("Gameserver_WebGUI.zip");
        {
            let zf = File::create(&zip_path).unwrap();
            let mut zw = zip::ZipWriter::new(zf);
            zw.start_file("gameserver-gui.tar.gz", SimpleFileOptions::default())
                .unwrap();
            let bytes = fs::read(&tar_path).unwrap();
            io::Write::write_all(&mut zw, &bytes).unwrap();
            zw.finish().unwrap();
        }

        let extracted = tmp.join("ext");
        let root = extract_and_locate_project_root(&zip_path, &extracted).unwrap();
        assert!(is_valid_project_root(&root));

        let _ = fs::remove_dir_all(&tmp);
    }
}
