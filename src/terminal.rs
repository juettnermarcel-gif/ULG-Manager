use std::path::PathBuf;
use std::sync::Arc;

use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Query, State};
use axum::response::Response;
use serde::Deserialize;

use crate::files::EXPLORER_ROOT_ID;
use crate::fs_safe::resolve_existing;
use crate::AppState;

#[derive(Deserialize)]
pub struct TerminalQuery {
    /// Optional explorer target ("_root" or server UUID)
    #[serde(default)]
    pub target: String,
    /// Optional relative subpath inside target
    #[serde(default)]
    pub path: String,
}

pub async fn terminal_ws(
    State(state): State<Arc<AppState>>,
    Query(query): Query<TerminalQuery>,
    ws: WebSocketUpgrade,
) -> Response {
    let cwd = resolve_initial_cwd(&state, &query.target, &query.path).await;
    ws.on_upgrade(move |socket| handle_terminal_socket(socket, cwd))
}

async fn resolve_initial_cwd(state: &AppState, target: &str, rel_path: &str) -> PathBuf {
    let cfg = state.config.read().await;
    let base = if target.is_empty() || target == EXPLORER_ROOT_ID {
        PathBuf::from(&cfg.servers_root)
    } else if let Some(srv) = cfg.servers.iter().find(|s| s.id == target) {
        PathBuf::from(&srv.work_dir)
    } else {
        PathBuf::from(&cfg.servers_root)
    };
    drop(cfg);

    if !base.exists() {
        let _ = std::fs::create_dir_all(&base);
    }

    if !rel_path.is_empty() {
        if let Ok((_, resolved, _)) = resolve_existing(&base, rel_path) {
            if resolved.is_dir() {
                return resolved;
            }
            if let Some(parent) = resolved.parent() {
                if parent.is_dir() {
                    return parent.to_path_buf();
                }
            }
        }
    }

    if base.is_dir() {
        base
    } else {
        std::env::current_dir().unwrap_or_else(|_| PathBuf::from("/"))
    }
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum TermClientMsg {
    Input { data: String },
    Resize { cols: u16, rows: u16 },
}

#[cfg(target_os = "linux")]
async fn handle_terminal_socket(socket: WebSocket, cwd: PathBuf) {
    use std::fs::File;
    use std::io::{Read, Write};
    use std::os::unix::io::{FromRawFd, RawFd};
    use std::os::unix::process::CommandExt;
    use std::process::{Command, Stdio};

    use futures_util::{SinkExt, StreamExt};
    use tokio::sync::mpsc;

    let (mut ws_tx, mut ws_rx) = socket.split();

    let spawn_result = (|| -> Result<(RawFd, std::process::Child), String> {
        let mut master_fd: RawFd = -1;
        let mut slave_fd: RawFd = -1;
        let mut ws = libc::winsize {
            ws_row: 28,
            ws_col: 100,
            ws_xpixel: 0,
            ws_ypixel: 0,
        };

        let rc = unsafe {
            libc::openpty(
                &mut master_fd,
                &mut slave_fd,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                &mut ws,
            )
        };
        if rc != 0 {
            return Err("PTY konnte nicht geöffnet werden.".into());
        }

        // Set CLOEXEC on master_fd so the child shell does not inherit it.
        unsafe {
            let flags = libc::fcntl(master_fd, libc::F_GETFD);
            if flags >= 0 {
                libc::fcntl(master_fd, libc::F_SETFD, flags | libc::FD_CLOEXEC);
            }
        }

        let slave_in = unsafe { libc::dup(slave_fd) };
        let slave_out = unsafe { libc::dup(slave_fd) };
        let slave_err = unsafe { libc::dup(slave_fd) };
        if slave_in < 0 || slave_out < 0 || slave_err < 0 {
            unsafe {
                libc::close(master_fd);
                libc::close(slave_fd);
                if slave_in >= 0 { libc::close(slave_in); }
                if slave_out >= 0 { libc::close(slave_out); }
                if slave_err >= 0 { libc::close(slave_err); }
            }
            return Err("PTY-Deskriptoren konnten nicht dupliziert werden.".into());
        }

        let shell = if std::path::Path::new("/bin/bash").exists() {
            "/bin/bash"
        } else {
            "/bin/sh"
        };

        let mut cmd = Command::new(shell);
        if shell.ends_with("bash") {
            cmd.arg("-i");
        }
        cmd.current_dir(&cwd)
            .env("TERM", "xterm-256color")
            .env("COLORTERM", "truecolor")
            .stdin(unsafe { Stdio::from_raw_fd(slave_in) })
            .stdout(unsafe { Stdio::from_raw_fd(slave_out) })
            .stderr(unsafe { Stdio::from_raw_fd(slave_err) });

        unsafe {
            cmd.pre_exec(|| {
                if libc::setsid() == -1 {
                    return Err(std::io::Error::last_os_error());
                }
                libc::ioctl(0, libc::TIOCSCTTY as _, 0);
                Ok(())
            });
        }

        let child = cmd.spawn();
        unsafe {
            libc::close(slave_fd);
        }

        match child {
            Ok(c) => Ok((master_fd, c)),
            Err(e) => {
                unsafe {
                    libc::close(master_fd);
                }
                Err(format!("Shell konnte nicht gestartet werden: {}", e))
            }
        }
    })();

    let (master_fd, mut child) = match spawn_result {
        Ok(v) => v,
        Err(msg) => {
            let err_json = serde_json::json!({ "type": "error", "message": msg }).to_string();
            let _ = ws_tx.send(Message::Text(err_json.into())).await;
            return;
        }
    };

    let child_pid = child.id() as libc::pid_t;
    let master_read_fd = master_fd;
    let master_write_fd = unsafe { libc::dup(master_fd) };
    if master_write_fd < 0 {
        unsafe { libc::close(master_read_fd); }
        let _ = child.kill();
        let _ = child.wait();
        return;
    }

    let init_msg = serde_json::json!({
        "type": "ready",
        "cwd": cwd.to_string_lossy()
    })
    .to_string();
    if ws_tx.send(Message::Text(init_msg.into())).await.is_err() {
        unsafe {
            libc::close(master_read_fd);
            libc::close(master_write_fd);
        }
        let _ = child.kill();
        let _ = child.wait();
        return;
    }

    // Blocking PTY reader thread -> bounded mpsc channel -> WebSocket sender
    let (out_tx, mut out_rx) = mpsc::channel::<String>(64);
    let reader_handle = tokio::task::spawn_blocking(move || {
        let mut file = unsafe { File::from_raw_fd(master_read_fd) };
        let mut buf = [0u8; 4096];
        let mut pending_utf8 = Vec::new();
        loop {
            match file.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    pending_utf8.extend_from_slice(&buf[..n]);
                    let text = match std::str::from_utf8(&pending_utf8) {
                        Ok(s) => {
                            let out = s.to_string();
                            pending_utf8.clear();
                            out
                        }
                        Err(e) => {
                            let valid_up_to = e.valid_up_to();
                            if valid_up_to > 0 {
                                let out = String::from_utf8_lossy(&pending_utf8[..valid_up_to]).to_string();
                                pending_utf8.drain(..valid_up_to);
                                out
                            } else if e.error_len().is_some() {
                                let out = String::from_utf8_lossy(&pending_utf8).to_string();
                                pending_utf8.clear();
                                out
                            } else {
                                // Incomplete trailing multi-byte UTF-8 sequence: wait for next read
                                continue;
                            }
                        }
                    };
                    if !text.is_empty() && out_tx.blocking_send(text).is_err() {
                        break;
                    }
                }
                Err(_) => break, // EIO is expected on Linux when slave PTY closes
            }
        }
    });

    // Bounded writer channel -> blocking PTY writer thread
    let (in_tx, mut in_rx) = mpsc::channel::<TermClientMsg>(64);
    let writer_handle = tokio::task::spawn_blocking(move || {
        let mut file = unsafe { File::from_raw_fd(master_write_fd) };
        while let Some(msg) = in_rx.blocking_recv() {
            match msg {
                TermClientMsg::Input { data } => {
                    if data.len() <= 16384 && file.write_all(data.as_bytes()).is_err() {
                        break;
                    }
                    let _ = file.flush();
                }
                TermClientMsg::Resize { cols, rows } => {
                    let ws = libc::winsize {
                        ws_row: rows.clamp(5, 200),
                        ws_col: cols.clamp(20, 400),
                        ws_xpixel: 0,
                        ws_ypixel: 0,
                    };
                    unsafe {
                        libc::ioctl(master_write_fd, libc::TIOCSWINSZ, &ws);
                    }
                }
            }
        }
    });

    let send_task = tokio::spawn(async move {
        while let Some(chunk) = out_rx.recv().await {
            let payload = serde_json::json!({ "type": "output", "data": chunk }).to_string();
            if ws_tx.send(Message::Text(payload.into())).await.is_err() {
                break;
            }
        }
        let exit_msg = serde_json::json!({ "type": "exit" }).to_string();
        let _ = ws_tx.send(Message::Text(exit_msg.into())).await;
    });

    let recv_task = tokio::spawn(async move {
        while let Some(Ok(msg)) = ws_rx.next().await {
            match msg {
                Message::Text(text) => {
                    if let Ok(parsed) = serde_json::from_str::<TermClientMsg>(text.as_str()) {
                        if in_tx.send(parsed).await.is_err() {
                            break;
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

    // Cleanly terminate PTY session and reap child process
    let _ = tokio::task::spawn_blocking(move || {
        unsafe {
            let _ = libc::kill(-child_pid, libc::SIGHUP);
        }
        for _ in 0..10 {
            if let Ok(Some(_)) = child.try_wait() {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        unsafe {
            let _ = libc::kill(-child_pid, libc::SIGKILL);
        }
        let _ = child.kill();
        let _ = child.wait();
    })
    .await;

    reader_handle.abort();
    writer_handle.abort();
}

#[cfg(not(target_os = "linux"))]
async fn handle_terminal_socket(mut socket: WebSocket, _cwd: PathBuf) {
    let msg = serde_json::json!({
        "type": "error",
        "message": "Interaktives Web-Terminal (PTY) wird nur unter Linux unterstützt."
    })
    .to_string();
    let _ = socket.send(Message::Text(msg.into())).await;
}
