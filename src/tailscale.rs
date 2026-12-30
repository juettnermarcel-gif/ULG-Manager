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
pub struct TailscalePeerSummary {
    pub hostname: String,
    pub ip: String,
    pub os: String,
    pub online: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct TailscaleStatusResponse {
    pub installed: bool,
    pub service_active: bool,
    pub backend_state: String,
    pub logged_in: bool,
    pub tailscale_ips: Vec<String>,
    pub hostname: Option<String>,
    pub dns_name: Option<String>,
    pub auth_url: Option<String>,
    pub current_user: String,
    pub gui_port: u16,
    pub samba_installed: bool,
    pub samba_allows_tailscale: bool,
    pub peers_total: usize,
    pub peers_online: usize,
    pub peers: Vec<TailscalePeerSummary>,
    pub version: Option<String>,
    pub error: Option<String>,
}

fn find_tailscale_bin() -> Option<String> {
    for candidate in ["/usr/bin/tailscale", "/usr/local/bin/tailscale"] {
        if Path::new(candidate).is_file() {
            return Some(candidate.to_string());
        }
    }
    None
}

fn current_linux_user() -> String {
    std::env::var("USER")
        .or_else(|_| std::env::var("LOGNAME"))
        .unwrap_or_else(|_| "gamer".to_string())
}

fn extract_gui_port(bind_addr: &str) -> u16 {
    bind_addr
        .rsplit_once(':')
        .and_then(|(_, p)| p.parse::<u16>().ok())
        .unwrap_or(8080)
}

fn check_samba_tailscale_status() -> (bool, bool) {
    let smb_conf = Path::new("/etc/samba/smb.conf");
    if !smb_conf.is_file() {
        return (false, false);
    }
    let Ok(raw) = std::fs::read_to_string(smb_conf) else {
        return (true, false);
    };
    (true, smb_conf_allows_tailscale(&raw))
}

fn smb_conf_allows_tailscale(raw: &str) -> bool {
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with('#') || trimmed.starts_with(';') {
            continue;
        }
        let lower = trimmed.to_ascii_lowercase();
        if lower.starts_with("hosts allow") {
            if let Some((_, rhs)) = trimmed.split_once('=') {
                for tok in rhs.split(|c: char| c.is_whitespace() || c == ',') {
                    let t = tok.trim();
                    if t == "100."
                        || t.starts_with("100.64.")
                        || t == "100.64.0.0/10"
                        || t == "100.64.0.0/255.192.0.0"
                    {
                        return true;
                    }
                }
            }
            return false;
        }
    }
    // No hosts allow restriction present => allowed by default
    true
}

fn parse_tailscale_status_json(raw: &str) -> Result<ParsedTsStatus, String> {
    let v: serde_json::Value =
        serde_json::from_str(raw).map_err(|e| format!("Ungültige Tailscale-JSON-Antwort: {}", e))?;

    let backend_state = v
        .get("BackendState")
        .and_then(|s| s.as_str())
        .unwrap_or("Unknown")
        .to_string();

    let auth_url = v
        .get("AuthURL")
        .and_then(|s| s.as_str())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());

    let version = v
        .get("Version")
        .and_then(|s| s.as_str())
        .map(|s| s.to_string());

    let mut ips: Vec<String> = v
        .get("TailscaleIPs")
        .and_then(|a| a.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|x| x.as_str().map(|s| s.to_string()))
                .collect()
        })
        .unwrap_or_default();

    let self_node = v.get("Self");
    if ips.is_empty() {
        if let Some(arr) = self_node
            .and_then(|s| s.get("TailscaleIPs"))
            .and_then(|a| a.as_array())
        {
            ips = arr
                .iter()
                .filter_map(|x| x.as_str().map(|s| s.to_string()))
                .collect();
        }
    }

    // Prefer IPv4 (100.x.y.z) first for user-friendly display
    ips.sort_by_key(|ip| if ip.contains(':') { 1 } else { 0 });

    let hostname = self_node
        .and_then(|s| s.get("HostName"))
        .and_then(|s| s.as_str())
        .map(|s| s.to_string())
        .filter(|s| !s.is_empty());

    let dns_name = self_node
        .and_then(|s| s.get("DNSName"))
        .and_then(|s| s.as_str())
        .map(|s| s.trim_end_matches('.').to_string())
        .filter(|s| !s.is_empty());

    let mut peers = Vec::new();
    let mut peers_online = 0usize;
    if let Some(peer_map) = v.get("Peer").and_then(|p| p.as_object()) {
        for (_k, p) in peer_map {
            let p_host = p
                .get("HostName")
                .and_then(|s| s.as_str())
                .unwrap_or("Gerät")
                .to_string();
            let p_os = p
                .get("OS")
                .and_then(|s| s.as_str())
                .unwrap_or("")
                .to_string();
            let online = p.get("Online").and_then(|b| b.as_bool()).unwrap_or(false);
            if online {
                peers_online += 1;
            }
            let p_ip = p
                .get("TailscaleIPs")
                .and_then(|a| a.as_array())
                .and_then(|arr| {
                    arr.iter()
                        .filter_map(|x| x.as_str())
                        .find(|s| !s.contains(':'))
                        .or_else(|| arr.first().and_then(|x| x.as_str()))
                })
                .unwrap_or("")
                .to_string();
            peers.push(TailscalePeerSummary {
                hostname: p_host,
                ip: p_ip,
                os: p_os,
                online,
            });
        }
    }
    peers.sort_by(|a, b| {
        b.online
            .cmp(&a.online)
            .then_with(|| a.hostname.to_ascii_lowercase().cmp(&b.hostname.to_ascii_lowercase()))
    });
    let peers_total = peers.len();
    peers.truncate(20);

    let logged_in = backend_state == "Running" && !ips.is_empty();

    Ok(ParsedTsStatus {
        backend_state,
        logged_in,
        tailscale_ips: ips,
        hostname,
        dns_name,
        auth_url,
        peers_total,
        peers_online,
        peers,
        version,
    })
}

struct ParsedTsStatus {
    backend_state: String,
    logged_in: bool,
    tailscale_ips: Vec<String>,
    hostname: Option<String>,
    dns_name: Option<String>,
    auth_url: Option<String>,
    peers_total: usize,
    peers_online: usize,
    peers: Vec<TailscalePeerSummary>,
    version: Option<String>,
}

fn extract_login_url(text: &str) -> Option<String> {
    for token in text.split_whitespace() {
        let trimmed = token.trim_matches(|c| matches!(c, '"' | '\'' | '(' | ')' | ',' | '.'));
        if trimmed.starts_with("https://login.tailscale.com/") {
            return Some(trimmed.to_string());
        }
    }
    None
}

fn validate_hostname(h: &str) -> Result<(), String> {
    if h.len() > 63
        || h.starts_with('-')
        || h.ends_with('-')
        || !h
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-')
    {
        return Err(
            "Ungültiger Gerätename (erlaubt: Buchstaben, Ziffern und Bindestrich, max. 63 Zeichen)."
                .into(),
        );
    }
    Ok(())
}

fn validate_auth_key(key: &str) -> Result<(), String> {
    if key.len() < 12
        || key.len() > 256
        || !key
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
    {
        return Err("Ungültiger Tailscale Auth-Key.".into());
    }
    Ok(())
}

pub async fn get_status(State(state): State<Arc<AppState>>) -> Json<TailscaleStatusResponse> {
    let bind_addr = state.config.read().await.bind_addr.clone();
    let gui_port = extract_gui_port(&bind_addr);
    let current_user = current_linux_user();
    let (samba_installed, samba_allows_tailscale) = check_samba_tailscale_status();

    let Some(ts_bin) = find_tailscale_bin() else {
        return Json(TailscaleStatusResponse {
            installed: false,
            service_active: false,
            backend_state: "NotInstalled".into(),
            logged_in: false,
            tailscale_ips: Vec::new(),
            hostname: None,
            dns_name: None,
            auth_url: None,
            current_user,
            gui_port,
            samba_installed,
            samba_allows_tailscale,
            peers_total: 0,
            peers_online: 0,
            peers: Vec::new(),
            version: None,
            error: None,
        });
    };

    let service_active = Command::new("/usr/bin/systemctl")
        .args(["is-active", "--quiet", "tailscaled"])
        .status()
        .await
        .map(|s| s.success())
        .unwrap_or(false);

    let out = tokio::time::timeout(
        Duration::from_secs(4),
        Command::new(&ts_bin).args(["status", "--json"]).output(),
    )
    .await;

    match out {
        Ok(Ok(o)) => {
            let stdout = String::from_utf8_lossy(&o.stdout).to_string();
            let stderr = String::from_utf8_lossy(&o.stderr).trim().to_string();
            if let Ok(parsed) = parse_tailscale_status_json(&stdout) {
                Json(TailscaleStatusResponse {
                    installed: true,
                    service_active,
                    backend_state: parsed.backend_state,
                    logged_in: parsed.logged_in,
                    tailscale_ips: parsed.tailscale_ips,
                    hostname: parsed.hostname,
                    dns_name: parsed.dns_name,
                    auth_url: parsed.auth_url,
                    current_user,
                    gui_port,
                    samba_installed,
                    samba_allows_tailscale,
                    peers_total: parsed.peers_total,
                    peers_online: parsed.peers_online,
                    peers: parsed.peers,
                    version: parsed.version,
                    error: if o.status.success() || stderr.is_empty() {
                        None
                    } else {
                        Some(stderr)
                    },
                })
            } else {
                Json(TailscaleStatusResponse {
                    installed: true,
                    service_active,
                    backend_state: if service_active {
                        "Unknown".into()
                    } else {
                        "Stopped".into()
                    },
                    logged_in: false,
                    tailscale_ips: Vec::new(),
                    hostname: None,
                    dns_name: None,
                    auth_url: None,
                    current_user,
                    gui_port,
                    samba_installed,
                    samba_allows_tailscale,
                    peers_total: 0,
                    peers_online: 0,
                    peers: Vec::new(),
                    version: None,
                    error: if !stderr.is_empty() {
                        Some(stderr)
                    } else {
                        Some("Tailscale-Status konnte nicht gelesen werden.".into())
                    },
                })
            }
        }
        _ => Json(TailscaleStatusResponse {
            installed: true,
            service_active,
            backend_state: "Error".into(),
            logged_in: false,
            tailscale_ips: Vec::new(),
            hostname: None,
            dns_name: None,
            auth_url: None,
            current_user,
            gui_port,
            samba_installed,
            samba_allows_tailscale,
            peers_total: 0,
            peers_online: 0,
            peers: Vec::new(),
            version: None,
            error: Some("Zeitüberschreitung beim Abfragen von Tailscale.".into()),
        }),
    }
}

#[derive(Deserialize, Default)]
pub struct TailscaleUpRequest {
    #[serde(default)]
    pub hostname: String,
    #[serde(default)]
    pub auth_key: String,
    #[serde(default)]
    pub enable_ssh: bool,
}

fn is_permission_denied_msg(msg: &str) -> bool {
    let lower = msg.to_ascii_lowercase();
    lower.contains("access denied")
        || lower.contains("permission denied")
        || lower.contains("must be run as root")
        || lower.contains("operator")
}

pub async fn tailscale_up(
    State(_state): State<Arc<AppState>>,
    Json(payload): Json<TailscaleUpRequest>,
) -> Response {
    let Some(ts_bin) = find_tailscale_bin() else {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({
                "error": "Tailscale ist auf diesem Server noch nicht installiert."
            })),
        )
            .into_response();
    };

    let host = payload.hostname.trim().to_string();
    if !host.is_empty() {
        if let Err(e) = validate_hostname(&host) {
            return (StatusCode::BAD_REQUEST, Json(serde_json::json!({ "error": e })))
                .into_response();
        }
    }

    let auth_key = payload.auth_key.trim().to_string();
    if !auth_key.is_empty() {
        if let Err(e) = validate_auth_key(&auth_key) {
            return (StatusCode::BAD_REQUEST, Json(serde_json::json!({ "error": e })))
                .into_response();
        }
    }

    let mut args: Vec<String> = vec!["up".into(), "--timeout=5s".into()];
    if !host.is_empty() {
        args.push(format!("--hostname={}", host));
    }
    if !auth_key.is_empty() {
        args.push(format!("--auth-key={}", auth_key));
    }
    if payload.enable_ssh {
        args.push("--ssh".into());
    }

    let res = tokio::time::timeout(
        Duration::from_secs(10),
        Command::new(&ts_bin).args(&args).output(),
    )
    .await;

    match res {
        Ok(Ok(out)) => {
            let combined = format!(
                "{}\n{}",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            );
            let auth_url = extract_login_url(&combined);
            if out.status.success() {
                return Json(serde_json::json!({
                    "ok": true,
                    "auth_url": auth_url,
                    "message": "Tailscale erfolgreich verbunden."
                }))
                .into_response();
            }
            if let Some(url) = auth_url {
                return Json(serde_json::json!({
                    "ok": true,
                    "needs_login": true,
                    "auth_url": url,
                    "message": "Bitte öffne den Anmeldelink im Browser, um diesen Server mit deinem Tailscale-Konto zu verknüpfen."
                }))
                .into_response();
            }
            let trimmed = combined.trim().to_string();
            let needs_operator = is_permission_denied_msg(&trimmed);
            (
                if needs_operator {
                    StatusCode::FORBIDDEN
                } else {
                    StatusCode::BAD_REQUEST
                },
                Json(serde_json::json!({
                    "error": if trimmed.is_empty() {
                        "Tailscale konnte nicht gestartet werden.".to_string()
                    } else {
                        trimmed
                    },
                    "needs_operator": needs_operator
                })),
            )
                .into_response()
        }
        Ok(Err(e)) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": format!("Fehler beim Ausführen von tailscale: {}", e) })),
        )
            .into_response(),
        Err(_) => {
            // Even on timeout, check if status --json now exposes an AuthURL
            if let Ok(Ok(st_out)) = tokio::time::timeout(
                Duration::from_secs(3),
                Command::new(&ts_bin).args(["status", "--json"]).output(),
            )
            .await
            {
                let raw = String::from_utf8_lossy(&st_out.stdout);
                if let Ok(parsed) = parse_tailscale_status_json(&raw) {
                    if let Some(url) = parsed.auth_url {
                        return Json(serde_json::json!({
                            "ok": true,
                            "needs_login": true,
                            "auth_url": url,
                            "message": "Bitte öffne den Anmeldelink im Browser."
                        }))
                        .into_response();
                    }
                }
            }
            (
                StatusCode::GATEWAY_TIMEOUT,
                Json(serde_json::json!({
                    "error": "Zeitüberschreitung – bitte im Web-Terminal prüfen oder Status aktualisieren."
                })),
            )
                .into_response()
        }
    }
}

pub async fn tailscale_down(State(_state): State<Arc<AppState>>) -> Response {
    run_simple_ts_subcmd("down", "Tailscale-Verbindung wurde getrennt.").await
}

pub async fn tailscale_logout(State(_state): State<Arc<AppState>>) -> Response {
    run_simple_ts_subcmd("logout", "Server wurde von Tailscale abgemeldet.").await
}

async fn run_simple_ts_subcmd(subcmd: &str, ok_msg: &str) -> Response {
    let Some(ts_bin) = find_tailscale_bin() else {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": "Tailscale ist nicht installiert." })),
        )
            .into_response();
    };

    let res = tokio::time::timeout(
        Duration::from_secs(10),
        Command::new(&ts_bin).arg(subcmd).output(),
    )
    .await;

    match res {
        Ok(Ok(out)) if out.status.success() => {
            Json(serde_json::json!({ "ok": true, "message": ok_msg })).into_response()
        }
        Ok(Ok(out)) => {
            let combined = format!(
                "{}\n{}",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            )
            .trim()
            .to_string();
            let needs_operator = is_permission_denied_msg(&combined);
            (
                if needs_operator {
                    StatusCode::FORBIDDEN
                } else {
                    StatusCode::BAD_REQUEST
                },
                Json(serde_json::json!({
                    "error": if combined.is_empty() {
                        format!("'tailscale {}' fehlgeschlagen.", subcmd)
                    } else {
                        combined
                    },
                    "needs_operator": needs_operator
                })),
            )
                .into_response()
        }
        _ => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": format!("Fehler bei 'tailscale {}'.", subcmd) })),
        )
            .into_response(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_tailscale_status_json() {
        let sample = r#"{
            "Version": "1.80.0",
            "BackendState": "Running",
            "TailscaleIPs": ["fd7a:115c:a1e0::1", "100.84.12.5"],
            "Self": {
                "HostName": "gameserver",
                "DNSName": "gameserver.tail1234.ts.net."
            },
            "Peer": {
                "node1": { "HostName": "gaming-pc", "OS": "windows", "Online": true, "TailscaleIPs": ["100.84.12.10"] },
                "node2": { "HostName": "handy", "OS": "android", "Online": false, "TailscaleIPs": ["100.84.12.11"] }
            }
        }"#;
        let p = parse_tailscale_status_json(sample).unwrap();
        assert!(p.logged_in);
        assert_eq!(p.tailscale_ips[0], "100.84.12.5");
        assert_eq!(p.dns_name.as_deref(), Some("gameserver.tail1234.ts.net"));
        assert_eq!(p.peers_total, 2);
        assert_eq!(p.peers_online, 1);
    }

    #[test]
    fn test_extract_login_url_and_smb_check() {
        let txt = "To authenticate, visit:\n\n\thttps://login.tailscale.com/a/1234567890ab\n";
        assert_eq!(
            extract_login_url(txt).as_deref(),
            Some("https://login.tailscale.com/a/1234567890ab")
        );

        assert!(!smb_conf_allows_tailscale("   hosts allow = 192.168.68. 127.\n"));
        assert!(smb_conf_allows_tailscale("   hosts allow = 192.168.68. 100. 127.\n"));
        assert!(smb_conf_allows_tailscale("[global]\nworkgroup = WORKGROUP\n"));
    }

    #[test]
    fn test_tailscale_input_validation() {
        assert!(validate_hostname("gameserver-1").is_ok());
        assert!(validate_hostname("bad;rm -rf /").is_err());
        assert!(validate_auth_key("tskey-auth-k1234567890abcdef").is_ok());
        assert!(validate_auth_key("short").is_err());
        assert!(validate_auth_key("tskey-auth-bad$char").is_err());
    }
}
