use std::collections::{HashMap, VecDeque};
use std::path::Path;
use std::process::Stdio;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::Serialize;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::Command;
use tokio::sync::{broadcast, mpsc, Mutex, RwLock};
use tracing::{error, info, warn};

use crate::config::ServerConfig;

const MAX_LOG_LINES: usize = 500;
const MAX_LINE_LEN: usize = 4096;
const BROADCAST_CAPACITY: usize = 256;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum ServerStatus {
    Stopped,
    Starting,
    Running,
    Stopping,
}

#[derive(Debug, Clone, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ConsoleEvent {
    Log { line: String },
    Status {
        status: ServerStatus,
        pid: Option<u32>,
        started_at: Option<u64>,
        exit_code: Option<i32>,
    },
}

#[derive(Debug, Clone, Serialize)]
pub struct RuntimeSnapshot {
    pub status: ServerStatus,
    pub pid: Option<u32>,
    pub started_at: Option<u64>,
    pub exit_code: Option<i32>,
}

struct StopRequest {
    stop_command: Option<String>,
    timeout_secs: u64,
}

struct ServerRuntime {
    status: ServerStatus,
    pid: Option<u32>,
    started_at: Option<u64>,
    exit_code: Option<i32>,
    stdin_tx: Option<mpsc::Sender<String>>,
    stop_tx: Option<mpsc::Sender<StopRequest>>,
    logs: VecDeque<String>,
    tx: broadcast::Sender<ConsoleEvent>,
}

impl ServerRuntime {
    fn new() -> Self {
        let (tx, _) = broadcast::channel(BROADCAST_CAPACITY);
        Self {
            status: ServerStatus::Stopped,
            pid: None,
            started_at: None,
            exit_code: None,
            stdin_tx: None,
            stop_tx: None,
            logs: VecDeque::with_capacity(MAX_LOG_LINES),
            tx,
        }
    }

    fn snapshot(&self) -> RuntimeSnapshot {
        RuntimeSnapshot {
            status: self.status,
            pid: self.pid,
            started_at: self.started_at,
            exit_code: self.exit_code,
        }
    }

    fn push_log(&mut self, mut line: String) {
        if line.len() > MAX_LINE_LEN {
            let mut idx = MAX_LINE_LEN;
            while idx > 0 && !line.is_char_boundary(idx) {
                idx -= 1;
            }
            line.truncate(idx);
            line.push_str("…");
        }
        if self.logs.len() >= MAX_LOG_LINES {
            self.logs.pop_front();
        }
        self.logs.push_back(line.clone());
        let _ = self.tx.send(ConsoleEvent::Log { line });
    }

    fn set_status(&mut self, status: ServerStatus) {
        self.status = status;
        let _ = self.tx.send(ConsoleEvent::Status {
            status: self.status,
            pid: self.pid,
            started_at: self.started_at,
            exit_code: self.exit_code,
        });
    }
}

pub struct ProcessManager {
    runtimes: RwLock<HashMap<String, Arc<Mutex<ServerRuntime>>>>,
}

impl ProcessManager {
    pub fn new() -> Self {
        Self {
            runtimes: RwLock::new(HashMap::new()),
        }
    }

    async fn get_or_create_runtime(&self, server_id: &str) -> Arc<Mutex<ServerRuntime>> {
        {
            let map = self.runtimes.read().await;
            if let Some(rt) = map.get(server_id) {
                return Arc::clone(rt);
            }
        }
        let mut map = self.runtimes.write().await;
        Arc::clone(
            map.entry(server_id.to_string())
                .or_insert_with(|| Arc::new(Mutex::new(ServerRuntime::new()))),
        )
    }

    pub async fn snapshot(&self, server_id: &str) -> RuntimeSnapshot {
        let map = self.runtimes.read().await;
        if let Some(rt) = map.get(server_id) {
            let guard = rt.lock().await;
            guard.snapshot()
        } else {
            RuntimeSnapshot {
                status: ServerStatus::Stopped,
                pid: None,
                started_at: None,
                exit_code: None,
            }
        }
    }

    pub async fn subscribe_console(
        &self,
        server_id: &str,
    ) -> (Vec<String>, RuntimeSnapshot, broadcast::Receiver<ConsoleEvent>) {
        let rt = self.get_or_create_runtime(server_id).await;
        let guard = rt.lock().await;
        let history: Vec<String> = guard.logs.iter().cloned().collect();
        let snap = guard.snapshot();
        let rx = guard.tx.subscribe();
        (history, snap, rx)
    }

    pub async fn remove_runtime(&self, server_id: &str) {
        let mut map = self.runtimes.write().await;
        map.remove(server_id);
    }

    pub async fn start(&self, cfg: &ServerConfig) -> Result<RuntimeSnapshot, String> {
        cfg.validate()?;

        if cfg.executable.trim().is_empty() {
            return Err(
                "Noch kein Startbefehl hinterlegt – installiere den Server zuerst per SteamCMD und trage dann unter „Bearbeiten“ die Start-Datei ein."
                    .into(),
            );
        }

        let work_dir = Path::new(&cfg.work_dir);
        if !work_dir.exists() || !work_dir.is_dir() {
            return Err(format!(
                "Arbeitsverzeichnis existiert nicht oder ist kein Ordner: {}",
                cfg.work_dir
            ));
        }

        let rt = self.get_or_create_runtime(&cfg.id).await;
        {
            let mut guard = rt.lock().await;
            if guard.status != ServerStatus::Stopped {
                return Err("Server läuft bereits oder wechselt gerade den Zustand.".into());
            }
            guard.exit_code = None;
            guard.set_status(ServerStatus::Starting);
            guard.push_log(format!(
                "[GUI] Starte: {} {}",
                cfg.executable,
                cfg.args.join(" ")
            ));
        }

        let mut cmd = Command::new(&cfg.executable);
        cmd.args(&cfg.args)
            .current_dir(work_dir)
            .envs(&cfg.env)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());

        // Put child process in its own process group on Unix so Stop signals all child processes cleanly.
        #[cfg(unix)]
        {
            cmd.process_group(0);
        }

        let mut child = match cmd.spawn() {
            Ok(c) => c,
            Err(e) => {
                let mut guard = rt.lock().await;
                guard.push_log(format!("[GUI] Start fehlgeschlagen: {}", e));
                guard.set_status(ServerStatus::Stopped);
                return Err(format!("Prozess konnte nicht gestartet werden: {}", e));
            }
        };

        let pid = child.id();
        let started_at = unix_now();
        let stdout = child.stdout.take();
        let stderr = child.stderr.take();
        let stdin = child.stdin.take();

        let (stdin_tx, mut stdin_rx) = mpsc::channel::<String>(64);
        let (stop_tx, mut stop_rx) = mpsc::channel::<StopRequest>(4);

        let snap = {
            let mut guard = rt.lock().await;
            guard.pid = pid;
            guard.started_at = Some(started_at);
            guard.stdin_tx = Some(stdin_tx.clone());
            guard.stop_tx = Some(stop_tx);
            guard.set_status(ServerStatus::Running);
            guard.push_log(format!(
                "[GUI] Prozess gestartet (PID: {}).",
                pid.map(|p| p.to_string()).unwrap_or_else(|| "?".into())
            ));
            guard.snapshot()
        };

        // Dedicated lightweight stdin writer task
        if let Some(mut child_stdin) = stdin {
            let rt_stdin = Arc::clone(&rt);
            tokio::spawn(async move {
                while let Some(line) = stdin_rx.recv().await {
                    let mut bytes = line.into_bytes();
                    bytes.push(b'\n');
                    if let Err(e) = child_stdin.write_all(&bytes).await {
                        let mut guard = rt_stdin.lock().await;
                        guard.push_log(format!("[GUI] Fehler beim Schreiben an stdin: {}", e));
                        break;
                    }
                    let _ = child_stdin.flush().await;
                }
            });
        }

        // Stdout streaming reader
        if let Some(out) = stdout {
            let rt_out = Arc::clone(&rt);
            tokio::spawn(async move {
                let mut reader = BufReader::with_capacity(8192, out);
                let mut buf = Vec::with_capacity(256);
                loop {
                    buf.clear();
                    match reader.read_until(b'\n', &mut buf).await {
                        Ok(0) => break,
                        Ok(_) => {
                            let line = String::from_utf8_lossy(&buf)
                                .trim_end_matches(&['\r', '\n'][..])
                                .to_string();
                            let mut guard = rt_out.lock().await;
                            guard.push_log(line);
                        }
                        Err(_) => break,
                    }
                }
            });
        }

        // Stderr streaming reader
        if let Some(err) = stderr {
            let rt_err = Arc::clone(&rt);
            tokio::spawn(async move {
                let mut reader = BufReader::with_capacity(8192, err);
                let mut buf = Vec::with_capacity(256);
                loop {
                    buf.clear();
                    match reader.read_until(b'\n', &mut buf).await {
                        Ok(0) => break,
                        Ok(_) => {
                            let line = String::from_utf8_lossy(&buf)
                                .trim_end_matches(&['\r', '\n'][..])
                                .to_string();
                            let mut guard = rt_err.lock().await;
                            guard.push_log(line);
                        }
                        Err(_) => break,
                    }
                }
            });
        }

        // Supervisor task owning the Child handle
        let server_name = cfg.name.clone();
        let rt_sup = Arc::clone(&rt);
        let stdin_tx_sup = stdin_tx;
        tokio::spawn(async move {
            let exit_status = tokio::select! {
                res = child.wait() => res,
                Some(req) = stop_rx.recv() => {
                    {
                        let mut guard = rt_sup.lock().await;
                        guard.set_status(ServerStatus::Stopping);
                        guard.push_log("[GUI] Stop-Signal empfangen...".into());
                    }

                    // 1. Optional graceful console command via stdin
                    if let Some(ref stop_cmd) = req.stop_command {
                        let trimmed = stop_cmd.trim();
                        if !trimmed.is_empty() {
                            {
                                let mut guard = rt_sup.lock().await;
                                guard.push_log(format!("[GUI] Sende Stop-Befehl: {}", trimmed));
                            }
                            let _ = stdin_tx_sup.send(trimmed.to_string()).await;
                            if let Ok(res) = tokio::time::timeout(
                                Duration::from_secs(req.timeout_secs),
                                child.wait(),
                            )
                            .await
                            {
                                finish_process(&rt_sup, &server_name, res).await;
                                return;
                            }
                            let mut guard = rt_sup.lock().await;
                            guard.push_log("[GUI] Zeitüberschreitung beim Stop-Befehl – sende SIGTERM.".into());
                        }
                    }

                    // 2. SIGTERM to process group (Unix)
                    #[cfg(unix)]
                    {
                        if let Some(p) = pid {
                            send_unix_signal(p, libc::SIGTERM);
                            let wait_secs = req.timeout_secs.min(10).max(3);
                            if let Ok(res) = tokio::time::timeout(
                                Duration::from_secs(wait_secs),
                                child.wait(),
                            )
                            .await
                            {
                                finish_process(&rt_sup, &server_name, res).await;
                                return;
                            }
                            {
                                let mut guard = rt_sup.lock().await;
                                guard.push_log("[GUI] Prozess reagiert nicht auf SIGTERM – sende SIGKILL.".into());
                            }
                            send_unix_signal(p, libc::SIGKILL);
                        }
                    }

                    // 3. Force kill fallback (both Unix & Windows)
                    let _ = child.kill().await;
                    child.wait().await
                }
            };

            finish_process(&rt_sup, &server_name, exit_status).await;
        });

        info!(server = %cfg.name, pid = ?pid, "Gameserver gestartet");
        Ok(snap)
    }

    pub async fn stop(&self, cfg: &ServerConfig) -> Result<(), String> {
        let rt = self.get_or_create_runtime(&cfg.id).await;
        let stop_tx = {
            let guard = rt.lock().await;
            if guard.status == ServerStatus::Stopped {
                return Ok(());
            }
            guard.stop_tx.clone()
        };

        if let Some(tx) = stop_tx {
            let _ = tx
                .send(StopRequest {
                    stop_command: cfg.stop_command.clone(),
                    timeout_secs: cfg.stop_timeout_secs,
                })
                .await;
            Ok(())
        } else {
            Err("Server kann aktuell nicht gestoppt werden.".into())
        }
    }

    pub async fn restart(&self, cfg: &ServerConfig) -> Result<RuntimeSnapshot, String> {
        self.wait_until_stopped(cfg).await?;
        self.start(cfg).await
    }

    /// Stops the server (if running), runs SteamCMD app_update streaming live output to the
    /// server console, and starts the server again afterwards.
    pub async fn restart_with_steam_update(&self, cfg: &ServerConfig) -> Result<RuntimeSnapshot, String> {
        let app_id = cfg
            .steam_app_id
            .as_deref()
            .filter(|s| !s.is_empty())
            .ok_or_else(|| "Dieser Server hat keine Steam App-ID konfiguriert.".to_string())?
            .to_string();

        self.wait_until_stopped(cfg).await?;

        let rt = self.get_or_create_runtime(&cfg.id).await;
        {
            let mut guard = rt.lock().await;
            if guard.status != ServerStatus::Stopped {
                return Err("Server ist aktuell noch beschäftigt.".into());
            }
            guard.set_status(ServerStatus::Starting);
            guard.push_log(format!(
                "[GUI] Starte SteamCMD-Update (App-ID {}) vor dem Neustart...",
                app_id
            ));
        }

        let steam_bin = if Path::new("/usr/local/bin/steamcmd").exists() {
            "/usr/local/bin/steamcmd"
        } else {
            "steamcmd"
        };

        let login = cfg
            .steam_login
            .as_deref()
            .filter(|s| !s.is_empty())
            .unwrap_or("anonymous");

        let mut args: Vec<String> = Vec::new();
        if cfg.steam_platform.as_deref() == Some("windows") {
            args.push("+@sSteamCmdForcePlatformType".into());
            args.push("windows".into());
        }
        args.extend([
            "+force_install_dir".into(),
            cfg.work_dir.clone(),
            "+login".into(),
            login.into(),
            "+app_update".into(),
            app_id.clone(),
        ]);
        if let Some(ref beta) = cfg.steam_beta {
            if !beta.is_empty() {
                args.push("-beta".into());
                args.push(beta.clone());
            }
        }
        if let Some(ref bp) = cfg.steam_beta_password {
            if !bp.is_empty() {
                args.push("-betapassword".into());
                args.push(bp.clone());
            }
        }
        if cfg.steam_validate {
            args.push("validate".into());
        }
        args.push("+quit".into());

        let mut cmd = Command::new(steam_bin);
        cmd.args(&args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());

        let mut child = match cmd.spawn() {
            Ok(c) => c,
            Err(e) => {
                let mut guard = rt.lock().await;
                guard.push_log(format!("[GUI] SteamCMD konnte nicht gestartet werden: {}", e));
                guard.set_status(ServerStatus::Stopped);
                return Err(format!("SteamCMD konnte nicht gestartet werden: {}", e));
            }
        };

        let stdout = child.stdout.take();
        let stderr = child.stderr.take();

        let out_handle = stdout.map(|out| {
            let rt_out = Arc::clone(&rt);
            tokio::spawn(async move {
                let mut reader = BufReader::with_capacity(8192, out);
                let mut buf = Vec::with_capacity(256);
                loop {
                    buf.clear();
                    match reader.read_until(b'\n', &mut buf).await {
                        Ok(0) => break,
                        Ok(_) => {
                            let line = String::from_utf8_lossy(&buf)
                                .trim_end_matches(&['\r', '\n'][..])
                                .to_string();
                            if !line.is_empty() {
                                let mut guard = rt_out.lock().await;
                                guard.push_log(line);
                            }
                        }
                        Err(_) => break,
                    }
                }
            })
        });

        let err_handle = stderr.map(|err| {
            let rt_err = Arc::clone(&rt);
            tokio::spawn(async move {
                let mut reader = BufReader::with_capacity(8192, err);
                let mut buf = Vec::with_capacity(256);
                loop {
                    buf.clear();
                    match reader.read_until(b'\n', &mut buf).await {
                        Ok(0) => break,
                        Ok(_) => {
                            let line = String::from_utf8_lossy(&buf)
                                .trim_end_matches(&['\r', '\n'][..])
                                .to_string();
                            if !line.is_empty() {
                                let mut guard = rt_err.lock().await;
                                guard.push_log(line);
                            }
                        }
                        Err(_) => break,
                    }
                }
            })
        });

        let status = child.wait().await;
        if let Some(h) = out_handle {
            let _ = h.await;
        }
        if let Some(h) = err_handle {
            let _ = h.await;
        }

        {
            let mut guard = rt.lock().await;
            match status {
                Ok(st) if st.success() => {
                    guard.push_log("[GUI] SteamCMD-Update erfolgreich abgeschlossen.".into());
                }
                Ok(st) => {
                    guard.push_log(format!(
                        "[GUI] Warnung: SteamCMD endete mit Exit-Code {:?} – versuche Serverstart...",
                        st.code()
                    ));
                }
                Err(e) => {
                    guard.push_log(format!("[GUI] Fehler beim Warten auf SteamCMD: {}", e));
                }
            }
            guard.set_status(ServerStatus::Stopped);
        }

        self.start(cfg).await
    }

    async fn wait_until_stopped(&self, cfg: &ServerConfig) -> Result<(), String> {
        let current = self.snapshot(&cfg.id).await;
        if current.status != ServerStatus::Stopped {
            self.stop(cfg).await?;
            let max_wait = Duration::from_secs(cfg.stop_timeout_secs + 12);
            let deadline = tokio::time::Instant::now() + max_wait;
            loop {
                if self.snapshot(&cfg.id).await.status == ServerStatus::Stopped {
                    break;
                }
                if tokio::time::Instant::now() >= deadline {
                    return Err("Timeout beim Warten auf das Beenden des Servers.".into());
                }
                tokio::time::sleep(Duration::from_millis(200)).await;
            }
        }
        Ok(())
    }

    pub async fn send_command(&self, server_id: &str, command: &str) -> Result<(), String> {
        let cleaned = command.trim_end_matches(&['\r', '\n'][..]);
        if cleaned.contains('\0') || cleaned.contains('\n') || cleaned.contains('\r') {
            return Err("Ungültige Zeichen im Befehl.".into());
        }
        if cleaned.len() > 2048 {
            return Err("Befehl ist zu lang (max. 2048 Zeichen).".into());
        }

        let rt = self.get_or_create_runtime(server_id).await;
        let stdin_tx = {
            let mut guard = rt.lock().await;
            if guard.status != ServerStatus::Running {
                return Err("Server läuft nicht.".into());
            }
            guard.push_log(format!("> {}", cleaned));
            guard.stdin_tx.clone()
        };

        if let Some(tx) = stdin_tx {
            tx.send(cleaned.to_string())
                .await
                .map_err(|_| "Konsole nimmt aktuell keine Eingaben entgegen.".to_string())
        } else {
            Err("Server-stdin ist nicht verfügbar.".into())
        }
    }

    pub async fn shutdown_all(&self, configs: &[ServerConfig]) {
        for cfg in configs {
            let snap = self.snapshot(&cfg.id).await;
            if snap.status != ServerStatus::Stopped {
                info!(server = %cfg.name, "Stoppe laufenden Gameserver beim Beenden...");
                let _ = self.stop(cfg).await;
            }
        }
        // Wait briefly for graceful exits
        let deadline = tokio::time::Instant::now() + Duration::from_secs(12);
        loop {
            let mut any_running = false;
            for cfg in configs {
                if self.snapshot(&cfg.id).await.status != ServerStatus::Stopped {
                    any_running = true;
                    break;
                }
            }
            if !any_running || tokio::time::Instant::now() >= deadline {
                if any_running {
                    warn!("Einige Gameserver liefen beim Shutdown noch.");
                }
                break;
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
    }
}

async fn finish_process(
    rt: &Arc<Mutex<ServerRuntime>>,
    server_name: &str,
    res: std::io::Result<std::process::ExitStatus>,
) {
    let mut guard = rt.lock().await;
    let code = match res {
        Ok(status) => status.code(),
        Err(e) => {
            error!(server = %server_name, error = %e, "Fehler beim Warten auf Kindprozess");
            None
        }
    };
    guard.pid = None;
    guard.started_at = None;
    guard.stdin_tx = None;
    guard.stop_tx = None;
    guard.exit_code = code;
    guard.set_status(ServerStatus::Stopped);
    match code {
        Some(c) => guard.push_log(format!("[GUI] Prozess beendet (Exit-Code: {}).", c)),
        None => guard.push_log("[GUI] Prozess durch Signal beendet.".into()),
    }
}

#[cfg(unix)]
fn send_unix_signal(pid: u32, signal: libc::c_int) {
    unsafe {
        // Negative PID targets the entire process group
        if libc::kill(-(pid as libc::pid_t), signal) != 0 {
            let _ = libc::kill(pid as libc::pid_t, signal);
        }
    }
}

fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}
