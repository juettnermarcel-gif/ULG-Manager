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

struct ManagedServiceDef {
    id: &'static str,
    unit: &'static str,
    name: &'static str,
    description: &'static str,
    recommendation: &'static str,
    gaming_stop: bool,
    caution: bool,
    /// Binary path candidates to check if installed
    bin_paths: &'static [&'static str],
    /// Process `comm` prefixes used to sum live VmRSS from /proc
    proc_comms: &'static [&'static str],
}

const MANAGED_SERVICES: &[ManagedServiceDef] = &[
    ManagedServiceDef {
        id: "tailscaled",
        unit: "tailscaled",
        name: "Tailscale VPN",
        description: "WireGuard Mesh-VPN für sicheren Fernzugriff ohne Router-Portfreigaben.",
        recommendation: "Nur nötig, wenn du oder Freunde über Tailscale zugreifen.",
        gaming_stop: true,
        caution: false,
        bin_paths: &["/usr/sbin/tailscaled", "/usr/bin/tailscaled"],
        proc_comms: &["tailscaled"],
    },
    ManagedServiceDef {
        id: "smbd",
        unit: "smbd",
        name: "File-Server (Samba)",
        description: "Windows-Netzlaufwerk (\\\\IP\\servers) für direkten Explorer-Zugriff.",
        recommendation: "Zum RAM-Sparen abschalten, wenn du gerade keine Dateien über Windows kopierst.",
        gaming_stop: true,
        caution: false,
        bin_paths: &["/usr/sbin/smbd", "/usr/bin/smbd"],
        proc_comms: &["smbd"],
    },
    ManagedServiceDef {
        id: "winbind",
        unit: "winbind",
        name: "Samba Winbind",
        description: "Active-Directory-Domänen-Dienst (wird bei Debian automatisch mit Samba installiert).",
        recommendation: "Für ein privates Heimnetz-Netzlaufwerk nicht nötig – empfohlen: deaktivieren (spart ~45 MB).",
        gaming_stop: true,
        caution: false,
        bin_paths: &["/usr/sbin/winbindd", "/usr/bin/winbindd"],
        proc_comms: &["winbindd", "wb[" , "wb-"],
    },
    ManagedServiceDef {
        id: "nmbd",
        unit: "nmbd",
        name: "Samba NetBIOS (nmbd)",
        description: "Veraltetes NetBIOS-Netzwerk-Browsing (SMB1/WINS).",
        recommendation: "Für Windows 10/11 nicht nötig – empfohlen: deaktiviert lassen.",
        gaming_stop: true,
        caution: false,
        bin_paths: &["/usr/sbin/nmbd", "/usr/bin/nmbd"],
        proc_comms: &["nmbd"],
    },
    ManagedServiceDef {
        id: "ssh",
        unit: "ssh",
        name: "SSH-Server (OpenSSH)",
        description: "Fernzugriff per SSH-Terminal und SCP-Dateiübertragung (Port 22).",
        recommendation: "Empfohlen aktiv lassen als Notfall-Zugang (nur ~8 MB RAM).",
        gaming_stop: false,
        caution: true,
        bin_paths: &["/usr/sbin/sshd", "/usr/bin/sshd"],
        proc_comms: &["sshd"],
    },
];

fn find_service_def(id: &str) -> Option<&'static ManagedServiceDef> {
    MANAGED_SERVICES.iter().find(|s| s.id == id)
}

fn is_service_installed(def: &ManagedServiceDef) -> bool {
    def.bin_paths.iter().any(|p| Path::new(p).is_file())
}

fn current_linux_user() -> String {
    std::env::var("USER")
        .or_else(|_| std::env::var("LOGNAME"))
        .unwrap_or_else(|_| "gamer".to_string())
}

#[derive(Debug, Clone, Serialize)]
pub struct ServiceStatusItem {
    pub id: String,
    pub unit: String,
    pub name: String,
    pub description: String,
    pub recommendation: String,
    pub installed: bool,
    pub active: bool,
    pub enabled: bool,
    pub ram_bytes: u64,
    pub process_count: usize,
    pub gaming_stop: bool,
    pub caution: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct ServicesOverviewResponse {
    pub current_user: String,
    pub can_control: bool,
    pub can_vacuum: bool,
    pub total_optional_ram_bytes: u64,
    pub journald_ram_bytes: u64,
    pub active_count: usize,
    pub installed_count: usize,
    pub services: Vec<ServiceStatusItem>,
}

#[cfg(target_os = "linux")]
fn scan_process_rss_by_comm() -> Vec<(String, u64)> {
    let Ok(rd) = std::fs::read_dir("/proc") else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for entry in rd.flatten() {
        let name = entry.file_name();
        let Some(s) = name.to_str() else { continue };
        if !s.chars().all(|c| c.is_ascii_digit()) {
            continue;
        }
        let Ok(comm) = std::fs::read_to_string(entry.path().join("comm")) else {
            continue;
        };
        let comm_trimmed = comm.trim().to_string();
        let Ok(st) = std::fs::read_to_string(entry.path().join("status")) else {
            continue;
        };
        let mut rss_kb: u64 = 0;
        for line in st.lines() {
            if let Some(rest) = line.strip_prefix("VmRSS:") {
                if let Some(kb) = rest
                    .split_whitespace()
                    .next()
                    .and_then(|v| v.parse::<u64>().ok())
                {
                    rss_kb = kb;
                }
                break;
            }
        }
        out.push((comm_trimmed, rss_kb.saturating_mul(1024)));
    }
    out
}

#[cfg(not(target_os = "linux"))]
fn scan_process_rss_by_comm() -> Vec<(String, u64)> {
    Vec::new()
}

fn match_comm(comm: &str, patterns: &[&str]) -> bool {
    patterns.iter().any(|&p| {
        if p.ends_with('[') || p.ends_with('-') {
            comm.starts_with(p)
        } else {
            comm == p
        }
    })
}

async fn check_sudo_cmd(args: &[&str]) -> bool {
    let mut full = vec!["-n", "-l"];
    full.extend_from_slice(args);
    let res = tokio::time::timeout(
        Duration::from_secs(3),
        Command::new("/usr/bin/sudo").args(&full).output(),
    )
    .await;
    matches!(res, Ok(Ok(out)) if out.status.success())
}

pub async fn get_services_overview(
    State(_state): State<Arc<AppState>>,
) -> Json<ServicesOverviewResponse> {
    let current_user = current_linux_user();
    let procs = tokio::task::spawn_blocking(scan_process_rss_by_comm)
        .await
        .unwrap_or_default();

    let journald_ram_bytes: u64 = procs
        .iter()
        .filter(|(c, _)| c == "systemd-journal")
        .map(|(_, r)| *r)
        .sum();

    let mut items = Vec::with_capacity(MANAGED_SERVICES.len());
    let mut total_optional_ram_bytes: u64 = 0;
    let mut active_count: usize = 0;
    let mut installed_count: usize = 0;

    for def in MANAGED_SERVICES {
        let installed = is_service_installed(def);
        if !installed {
            items.push(ServiceStatusItem {
                id: def.id.to_string(),
                unit: def.unit.to_string(),
                name: def.name.to_string(),
                description: def.description.to_string(),
                recommendation: def.recommendation.to_string(),
                installed: false,
                active: false,
                enabled: false,
                ram_bytes: 0,
                process_count: 0,
                gaming_stop: def.gaming_stop,
                caution: def.caution,
            });
            continue;
        }
        installed_count += 1;

        let active = Command::new("/usr/bin/systemctl")
            .args(["is-active", "--quiet", def.unit])
            .status()
            .await
            .map(|s| s.success())
            .unwrap_or(false);

        let enabled = Command::new("/usr/bin/systemctl")
            .args(["is-enabled", "--quiet", def.unit])
            .status()
            .await
            .map(|s| s.success())
            .unwrap_or(false);

        let (ram_bytes, process_count) = if active {
            active_count += 1;
            let mut sum = 0u64;
            let mut cnt = 0usize;
            for (c, r) in &procs {
                if match_comm(c, def.proc_comms) {
                    sum = sum.saturating_add(*r);
                    cnt += 1;
                }
            }
            total_optional_ram_bytes = total_optional_ram_bytes.saturating_add(sum);
            (sum, cnt)
        } else {
            (0, 0)
        };

        items.push(ServiceStatusItem {
            id: def.id.to_string(),
            unit: def.unit.to_string(),
            name: def.name.to_string(),
            description: def.description.to_string(),
            recommendation: def.recommendation.to_string(),
            installed: true,
            active,
            enabled,
            ram_bytes,
            process_count,
            gaming_stop: def.gaming_stop,
            caution: def.caution,
        });
    }

    let can_control = check_sudo_cmd(&["/usr/bin/systemctl", "stop", "tailscaled"]).await
        && check_sudo_cmd(&["/usr/bin/systemctl", "stop", "winbind"]).await;
    let can_vacuum = check_sudo_cmd(&["/usr/bin/journalctl", "--vacuum-size=16M"]).await;

    Json(ServicesOverviewResponse {
        current_user,
        can_control,
        can_vacuum,
        total_optional_ram_bytes,
        journald_ram_bytes,
        active_count,
        installed_count,
        services: items,
    })
}

#[derive(Deserialize)]
pub struct ServiceActionRequest {
    pub service: String,
    pub action: String, // "start" | "stop" | "enable" | "disable"
}

pub async fn control_service(
    State(_state): State<Arc<AppState>>,
    Json(payload): Json<ServiceActionRequest>,
) -> Response {
    let Some(def) = find_service_def(payload.service.trim()) else {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": "Unbekannter oder nicht freigegebener Dienst." })),
        )
            .into_response();
    };

    if !is_service_installed(def) {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({
                "error": format!("Dienst '{}' ist auf diesem Server nicht installiert.", def.name)
            })),
        )
            .into_response();
    }

    let action = match payload.action.trim() {
        "start" => "start",
        "stop" => "stop",
        "enable" => "enable",
        "disable" => "disable",
        _ => {
            return (
                StatusCode::BAD_REQUEST,
                Json(serde_json::json!({ "error": "Ungültige Aktion (erlaubt: start, stop, enable, disable)." })),
            )
                .into_response();
        }
    };

    if !check_sudo_cmd(&["/usr/bin/systemctl", action, def.unit]).await {
        return (
            StatusCode::FORBIDDEN,
            Json(serde_json::json!({
                "error": format!("Keine sudo-Berechtigung für 'systemctl {} {}'.", action, def.unit),
                "needs_sudoers": true
            })),
        )
            .into_response();
    }

    let res = tokio::time::timeout(
        Duration::from_secs(15),
        Command::new("/usr/bin/sudo")
            .args(["-n", "/usr/bin/systemctl", action, def.unit])
            .output(),
    )
    .await;

    match res {
        Ok(Ok(out)) if out.status.success() => {
            let msg = match action {
                "start" => format!("{} wurde gestartet.", def.name),
                "stop" => format!("{} wurde gestoppt (RAM freigegeben).", def.name),
                "enable" => format!("Autostart für {} aktiviert.", def.name),
                _ => format!("Autostart für {} deaktiviert.", def.name),
            };
            Json(serde_json::json!({ "ok": true, "message": msg })).into_response()
        }
        Ok(Ok(out)) => {
            let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({
                    "error": if err.is_empty() {
                        format!("Aktion '{}' für {} fehlgeschlagen.", action, def.name)
                    } else {
                        err
                    }
                })),
            )
                .into_response()
        }
        _ => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({
                "error": format!("Zeitüberschreitung bei '{}' für {}.", action, def.name)
            })),
        )
            .into_response(),
    }
}

pub async fn gaming_ram_saver(State(_state): State<Arc<AppState>>) -> Response {
    let mut stopped = Vec::new();
    let mut missing_sudo = false;

    for def in MANAGED_SERVICES.iter().filter(|d| d.gaming_stop) {
        if !is_service_installed(def) {
            continue;
        }
        let active = Command::new("/usr/bin/systemctl")
            .args(["is-active", "--quiet", def.unit])
            .status()
            .await
            .map(|s| s.success())
            .unwrap_or(false);
        if !active {
            continue;
        }
        if !check_sudo_cmd(&["/usr/bin/systemctl", "stop", def.unit]).await {
            missing_sudo = true;
            continue;
        }
        let ok = tokio::time::timeout(
            Duration::from_secs(12),
            Command::new("/usr/bin/sudo")
                .args(["-n", "/usr/bin/systemctl", "stop", def.unit])
                .status(),
        )
        .await
        .ok()
        .and_then(|r| r.ok())
        .map(|s| s.success())
        .unwrap_or(false);
        if ok {
            stopped.push(def.name);
        }
    }

    if missing_sudo && stopped.is_empty() {
        return (
            StatusCode::FORBIDDEN,
            Json(serde_json::json!({
                "error": "Keine sudo-Berechtigung für die Dienst-Steuerung eingerichtet.",
                "needs_sudoers": true
            })),
        )
            .into_response();
    }

    let message = if stopped.is_empty() {
        "Alle optionalen Dienste sind bereits gestoppt – RAM ist bereits optimal frei.".to_string()
    } else {
        format!("RAM-Sparmodus aktiv – gestoppt: {}", stopped.join(", "))
    };
    Json(serde_json::json!({ "ok": true, "stopped": stopped, "message": message })).into_response()
}

pub async fn vacuum_journal(State(_state): State<Arc<AppState>>) -> Response {
    if !check_sudo_cmd(&["/usr/bin/journalctl", "--vacuum-size=16M"]).await {
        return (
            StatusCode::FORBIDDEN,
            Json(serde_json::json!({
                "error": "Keine sudo-Berechtigung für 'journalctl --vacuum-size=16M'.",
                "needs_sudoers": true
            })),
        )
            .into_response();
    }

    let res = tokio::time::timeout(
        Duration::from_secs(15),
        Command::new("/usr/bin/sudo")
            .args(["-n", "/usr/bin/journalctl", "--vacuum-size=16M"])
            .output(),
    )
    .await;

    match res {
        Ok(Ok(out)) if out.status.success() => {
            Json(serde_json::json!({
                "ok": true,
                "message": "System-Logs (journald) auf maximal 16 MB bereinigt."
            }))
            .into_response()
        }
        _ => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": "Journal-Bereinigung fehlgeschlagen." })),
        )
            .into_response(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_service_whitelist_and_comm_matching() {
        assert!(find_service_def("tailscaled").is_some());
        assert!(find_service_def("winbind").is_some());
        assert!(find_service_def("smbd").is_some());
        assert!(find_service_def("gameserver-gui").is_none());
        assert!(find_service_def("systemd-journald").is_none());

        assert!(match_comm("winbindd", &["winbindd", "wb[", "wb-"]));
        assert!(match_comm("wb[GAMESERVER]", &["winbindd", "wb[", "wb-"]));
        assert!(match_comm("wb-idmap", &["winbindd", "wb[", "wb-"]));
        assert!(!match_comm("gameserver-gui", &["winbindd", "wb[", "wb-"]));
    }
}
