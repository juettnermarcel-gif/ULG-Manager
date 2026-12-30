use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde::{Deserialize, Serialize};
use tokio::process::Command;

use crate::AppState;

#[derive(Debug, Clone, Serialize)]
pub struct SambaStatusResponse {
    pub installed: bool,
    pub service_active: bool,
    pub service_enabled: bool,
    pub ram_bytes: u64,
    pub process_count: usize,
    pub share_name: String,
    pub share_path: String,
    pub current_user: String,
    pub hosts_allow: Option<String>,
    pub tailscale_allowed: bool,
    pub can_control: bool,
}

fn find_smbd_bin() -> bool {
    Path::new("/usr/sbin/smbd").is_file() || Path::new("/usr/bin/smbd").is_file()
}

fn current_linux_user() -> String {
    std::env::var("USER")
        .or_else(|_| std::env::var("LOGNAME"))
        .unwrap_or_else(|_| "gamer".to_string())
}

fn parse_smb_conf_info(raw: &str) -> (Option<String>, bool, Option<String>) {
    let mut hosts_allow: Option<String> = None;
    let mut tailscale_allowed = true;
    let mut servers_path: Option<String> = None;
    let mut in_servers_section = false;

    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') || trimmed.starts_with(';') {
            continue;
        }
        if trimmed.starts_with('[') && trimmed.ends_with(']') {
            let sec = &trimmed[1..trimmed.len() - 1].trim();
            in_servers_section = sec.eq_ignore_ascii_case("servers");
            continue;
        }
        if let Some((k, v)) = trimmed.split_once('=') {
            let key = k.trim().to_ascii_lowercase();
            let val = v.trim();
            if key == "hosts allow" {
                hosts_allow = Some(val.to_string());
                tailscale_allowed = val
                    .split(|c: char| c.is_whitespace() || c == ',')
                    .any(|t| {
                        let t = t.trim();
                        t == "100."
                            || t.starts_with("100.64.")
                            || t == "100.64.0.0/10"
                            || t == "100.64.0.0/255.192.0.0"
                    });
            } else if in_servers_section && key == "path" && !val.is_empty() {
                servers_path = Some(val.to_string());
            }
        }
    }

    (hosts_allow, tailscale_allowed, servers_path)
}

#[cfg(target_os = "linux")]
fn sample_smbd_ram() -> (u64, usize) {
    let Ok(rd) = std::fs::read_dir("/proc") else {
        return (0, 0);
    };
    let mut total_kb: u64 = 0;
    let mut count: usize = 0;
    for entry in rd.flatten() {
        let name = entry.file_name();
        let Some(s) = name.to_str() else { continue };
        if !s.chars().all(|c| c.is_ascii_digit()) {
            continue;
        }
        let comm_path = entry.path().join("comm");
        let Ok(comm) = std::fs::read_to_string(&comm_path) else {
            continue;
        };
        if comm.trim() != "smbd" {
            continue;
        }
        count += 1;
        let status_path = entry.path().join("status");
        if let Ok(st) = std::fs::read_to_string(&status_path) {
            for line in st.lines() {
                if let Some(rest) = line.strip_prefix("VmRSS:") {
                    if let Some(kb) = rest
                        .split_whitespace()
                        .next()
                        .and_then(|v| v.parse::<u64>().ok())
                    {
                        total_kb = total_kb.saturating_add(kb);
                    }
                    break;
                }
            }
        }
    }
    (total_kb.saturating_mul(1024), count)
}

#[cfg(not(target_os = "linux"))]
fn sample_smbd_ram() -> (u64, usize) {
    (0, 0)
}

async fn check_sudo_smbd_allowed(action: &str) -> bool {
    let res = tokio::time::timeout(
        Duration::from_secs(3),
        Command::new("/usr/bin/sudo")
            .args(["-n", "-l", "/usr/bin/systemctl", action, "smbd"])
            .output(),
    )
    .await;
    matches!(res, Ok(Ok(out)) if out.status.success())
}

pub async fn get_status(State(state): State<Arc<AppState>>) -> Json<SambaStatusResponse> {
    let servers_root = state.config.read().await.servers_root.clone();
    let current_user = current_linux_user();
    let installed = find_smbd_bin();

    let (hosts_allow, tailscale_allowed, conf_path) =
        if let Ok(raw) = std::fs::read_to_string("/etc/samba/smb.conf") {
            parse_smb_conf_info(&raw)
        } else {
            (None, false, None)
        };

    let share_path = conf_path.unwrap_or(servers_root);

    if !installed {
        return Json(SambaStatusResponse {
            installed: false,
            service_active: false,
            service_enabled: false,
            ram_bytes: 0,
            process_count: 0,
            share_name: "servers".into(),
            share_path,
            current_user,
            hosts_allow,
            tailscale_allowed,
            can_control: false,
        });
    }

    let service_active = Command::new("/usr/bin/systemctl")
        .args(["is-active", "--quiet", "smbd"])
        .status()
        .await
        .map(|s| s.success())
        .unwrap_or(false);

    let service_enabled = Command::new("/usr/bin/systemctl")
        .args(["is-enabled", "--quiet", "smbd"])
        .status()
        .await
        .map(|s| s.success())
        .unwrap_or(false);

    let (ram_bytes, process_count) = if service_active {
        tokio::task::spawn_blocking(sample_smbd_ram)
            .await
            .unwrap_or((0, 0))
    } else {
        (0, 0)
    };

    let can_control =
        check_sudo_smbd_allowed("start").await && check_sudo_smbd_allowed("stop").await;

    Json(SambaStatusResponse {
        installed: true,
        service_active,
        service_enabled,
        ram_bytes,
        process_count,
        share_name: "servers".into(),
        share_path,
        current_user,
        hosts_allow,
        tailscale_allowed,
        can_control,
    })
}

async fn run_smbd_systemctl(action: &str, ok_msg: &str) -> Response {
    if !find_smbd_bin() {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": "Samba ist auf diesem Server nicht installiert." })),
        )
            .into_response();
    }

    if !check_sudo_smbd_allowed(action).await {
        return (
            StatusCode::FORBIDDEN,
            Json(serde_json::json!({
                "error": format!(
                    "Keine sudo-Berechtigung für 'systemctl {} smbd' eingerichtet.",
                    action
                ),
                "needs_sudoers": true
            })),
        )
            .into_response();
    }

    let res = tokio::time::timeout(
        Duration::from_secs(12),
        Command::new("/usr/bin/sudo")
            .args(["-n", "/usr/bin/systemctl", action, "smbd"])
            .output(),
    )
    .await;

    match res {
        Ok(Ok(out)) if out.status.success() => {
            Json(serde_json::json!({ "ok": true, "message": ok_msg })).into_response()
        }
        Ok(Ok(out)) => {
            let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({
                    "error": if err.is_empty() {
                        format!("'systemctl {} smbd' fehlgeschlagen.", action)
                    } else {
                        err
                    }
                })),
            )
                .into_response()
        }
        _ => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": format!("Fehler bei 'systemctl {} smbd'.", action) })),
        )
            .into_response(),
    }
}

pub async fn start_samba(State(_state): State<Arc<AppState>>) -> Response {
    run_smbd_systemctl("start", "Samba-Dienst (smbd) wurde gestartet.").await
}

pub async fn stop_samba(State(_state): State<Arc<AppState>>) -> Response {
    run_smbd_systemctl("stop", "Samba-Dienst (smbd) wurde gestoppt (RAM freigegeben).").await
}

#[derive(Deserialize)]
pub struct AutostartRequest {
    pub enabled: bool,
}

pub async fn set_autostart(
    State(_state): State<Arc<AppState>>,
    Json(payload): Json<AutostartRequest>,
) -> Response {
    if payload.enabled {
        run_smbd_systemctl(
            "enable",
            "Samba-Autostart beim Booten wurde aktiviert.",
        )
        .await
    } else {
        run_smbd_systemctl(
            "disable",
            "Samba-Autostart beim Booten wurde deaktiviert (spart RAM nach Neustart).",
        )
        .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_smb_conf_info() {
        let sample = r#"
[global]
   workgroup = WORKGROUP
   hosts allow = 192.168.68. 127.
   hosts deny = 0.0.0.0/0

[servers]
   path = /home/marcel/servers
   read only = no
"#;
        let (allow, ts, path) = parse_smb_conf_info(sample);
        assert_eq!(allow.as_deref(), Some("192.168.68. 127."));
        assert!(!ts);
        assert_eq!(path.as_deref(), Some("/home/marcel/servers"));

        let sample_ts = "hosts allow = 192.168.68. 100. 127.\n";
        let (_, ts2, _) = parse_smb_conf_info(sample_ts);
        assert!(ts2);
    }
}
