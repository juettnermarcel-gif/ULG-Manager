use std::collections::HashMap;
use std::path::{Path, PathBuf};

use hmac::Hmac;
use pbkdf2::pbkdf2;
use rand::RngCore;
use serde::{Deserialize, Serialize};
use sha2::Sha256;
use subtle::ConstantTimeEq;

const PBKDF2_ITERATIONS: u32 = 200_000;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AppConfig {
    #[serde(default = "default_bind_addr")]
    pub bind_addr: String,
    pub password_hash: String,
    #[serde(default = "default_session_ttl_hours")]
    pub session_ttl_hours: u64,
    #[serde(default = "default_servers_root")]
    pub servers_root: String,
    #[serde(default)]
    pub servers: Vec<ServerConfig>,
}

fn default_bind_addr() -> String {
    "0.0.0.0:8080".to_string()
}

fn default_session_ttl_hours() -> u64 {
    24
}

pub fn default_servers_root() -> String {
    if let Ok(env_dir) = std::env::var("GAMESERVER_GUI_SERVERS_DIR") {
        if !env_dir.trim().is_empty() {
            return env_dir;
        }
    }
    #[cfg(unix)]
    {
        if let Ok(home) = std::env::var("HOME") {
            if !home.trim().is_empty() {
                return format!("{}/servers", home.trim_end_matches('/'));
            }
        }
    }
    std::env::current_dir()
        .map(|d| d.join("servers").to_string_lossy().to_string())
        .unwrap_or_else(|_| "servers".to_string())
}

fn default_stop_timeout_secs() -> u64 {
    15
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RestartSchedule {
    #[serde(default)]
    pub enabled: bool,
    /// Scheduled times in 24h "HH:MM" format (local server time)
    #[serde(default = "default_restart_times")]
    pub times: Vec<String>,
    /// ISO weekdays: 1=Mo .. 7=So
    #[serde(default = "default_restart_days")]
    pub days: Vec<u8>,
    #[serde(default = "default_true")]
    pub only_if_running: bool,
    /// Optional warning minutes before restart (e.g. [10, 5, 1])
    #[serde(default)]
    pub warn_minutes: Vec<u16>,
    /// Optional console command template using `{min}` placeholder
    #[serde(default)]
    pub warn_command: Option<String>,
    /// For SteamCMD servers: run steamcmd app_update before restarting
    #[serde(default)]
    pub update_on_restart: bool,
}

fn default_restart_times() -> Vec<String> {
    vec!["04:00".to_string()]
}

fn default_restart_days() -> Vec<u8> {
    vec![1, 2, 3, 4, 5, 6, 7]
}

fn default_true() -> bool {
    true
}

impl Default for RestartSchedule {
    fn default() -> Self {
        Self {
            enabled: false,
            times: default_restart_times(),
            days: default_restart_days(),
            only_if_running: true,
            warn_minutes: Vec::new(),
            warn_command: None,
            update_on_restart: false,
        }
    }
}

impl RestartSchedule {
    pub fn normalize_and_validate(&mut self) -> Result<(), String> {
        let mut norm_times: Vec<String> = Vec::new();
        for raw in &self.times {
            let s = raw.trim();
            let (hh_str, mm_str) = s
                .split_once(':')
                .ok_or_else(|| format!("Ungültige Uhrzeit '{}' (erwartet HH:MM).", s))?;
            if hh_str.len() > 2 || mm_str.len() != 2 {
                return Err(format!("Ungültige Uhrzeit '{}' (erwartet HH:MM).", s));
            }
            let hh: u8 = hh_str
                .parse()
                .map_err(|_| format!("Ungültige Stunde in '{}'.", s))?;
            let mm: u8 = mm_str
                .parse()
                .map_err(|_| format!("Ungültige Minute in '{}'.", s))?;
            if hh > 23 || mm > 59 {
                return Err(format!("Uhrzeit '{}' liegt außerhalb von 00:00–23:59.", s));
            }
            norm_times.push(format!("{:02}:{:02}", hh, mm));
        }
        norm_times.sort();
        norm_times.dedup();
        if norm_times.len() > 24 {
            return Err("Maximal 24 Restart-Uhrzeiten pro Server erlaubt.".into());
        }
        if self.enabled && norm_times.is_empty() {
            return Err("Bitte mindestens eine Uhrzeit für den Restart-Plan angeben.".into());
        }
        self.times = norm_times;

        for &d in &self.days {
            if !(1..=7).contains(&d) {
                return Err("Ungültiger Wochentag (erlaubt: 1=Mo bis 7=So).".into());
            }
        }
        self.days.sort_unstable();
        self.days.dedup();
        if self.enabled && self.days.is_empty() {
            return Err("Bitte mindestens einen Wochentag auswählen.".into());
        }

        for &m in &self.warn_minutes {
            if m == 0 || m > 60 {
                return Err("Vorwarnzeiten müssen zwischen 1 und 60 Minuten liegen.".into());
            }
        }
        self.warn_minutes.sort_unstable_by(|a, b| b.cmp(a));
        self.warn_minutes.dedup();
        if self.warn_minutes.len() > 6 {
            return Err("Maximal 6 Vorwarnzeiten erlaubt.".into());
        }

        if let Some(ref cmd) = self.warn_command {
            let trimmed = cmd.trim();
            if trimmed.is_empty() {
                self.warn_command = None;
            } else {
                if trimmed.contains('\0') || trimmed.contains('\n') || trimmed.contains('\r') {
                    return Err(
                        "Vorwarn-Befehl darf keine Zeilenumbrüche oder Null-Bytes enthalten."
                            .into(),
                    );
                }
                if trimmed.len() > 300 {
                    return Err("Vorwarn-Befehl ist zu lang (max. 300 Zeichen).".into());
                }
                self.warn_command = Some(trimmed.to_string());
            }
        }

        Ok(())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ServerConfig {
    pub id: String,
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
    #[serde(default = "default_true")]
    pub steam_validate: bool,
    #[serde(default)]
    pub steam_platform: Option<String>,
    pub work_dir: String,
    #[serde(default)]
    pub executable: String,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub env: HashMap<String, String>,
    #[serde(default)]
    pub stop_command: Option<String>,
    #[serde(default = "default_stop_timeout_secs")]
    pub stop_timeout_secs: u64,
    #[serde(default)]
    pub restart_schedule: RestartSchedule,
}

impl ServerConfig {
    pub fn validate(&self) -> Result<(), String> {
        let name = self.name.trim();
        if name.is_empty() || name.len() > 100 {
            return Err("Servername muss zwischen 1 und 100 Zeichen lang sein.".into());
        }

        let work_dir = self.work_dir.trim();
        if work_dir.is_empty() || work_dir.contains('\0') {
            return Err("Ungültiges Arbeitsverzeichnis.".into());
        }
        let wd_path = Path::new(work_dir);
        if !wd_path.is_absolute() {
            return Err("Das Arbeitsverzeichnis muss ein absoluter Pfad sein.".into());
        }

        let exec = self.executable.trim();
        let allow_empty_exec = self.server_type.as_deref() == Some("steamcmd")
            && self.steam_app_id.as_deref().map(|s| !s.is_empty()).unwrap_or(false);
        if (exec.is_empty() && !allow_empty_exec)
            || exec.contains('\0')
            || exec.contains('\n')
            || exec.contains('\r')
        {
            return Err("Ungültige ausführbare Datei (Startbefehl).".into());
        }

        for arg in &self.args {
            if arg.contains('\0') {
                return Err("Argumente dürfen keine Null-Bytes enthalten.".into());
            }
        }

        for (k, v) in &self.env {
            if k.is_empty() || k.contains('=') || k.contains('\0') || v.contains('\0') {
                return Err(format!("Ungültige Umgebungsvariable: {}", k));
            }
        }

        if let Some(ref cmd) = self.stop_command {
            if cmd.contains('\0') || cmd.contains('\n') || cmd.contains('\r') {
                return Err("Stop-Befehl darf keine Zeilenumbrüche oder Null-Bytes enthalten.".into());
            }
        }

        if let Some(ref app_id) = self.steam_app_id {
            if app_id.is_empty()
                || app_id.len() > 12
                || !app_id.chars().all(|c| c.is_ascii_digit())
            {
                return Err("Steam App-ID darf nur aus Ziffern bestehen.".into());
            }
        }

        if let Some(ref login) = self.steam_login {
            if login.len() > 64
                || !login
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.' | '@'))
            {
                return Err("Ungültiger Steam-Login-Name.".into());
            }
        }

        if let Some(ref beta) = self.steam_beta {
            if beta.len() > 64
                || !beta
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'))
            {
                return Err("Ungültiger Beta-Branch-Name.".into());
            }
        }

        if let Some(ref bp) = self.steam_beta_password {
            if bp.len() > 128
                || bp.contains('\0')
                || bp.contains('\n')
                || bp.contains('\r')
                || bp.contains('"')
                || bp.contains('\'')
            {
                return Err("Ungültiges Beta-Passwort.".into());
            }
        }

        if let Some(ref plat) = self.steam_platform {
            if plat != "linux" && plat != "windows" {
                return Err("Ungültige Steam-Plattform (erlaubt: linux oder windows).".into());
            }
        }

        if self.stop_timeout_secs == 0 || self.stop_timeout_secs > 300 {
            return Err("Stop-Timeout muss zwischen 1 und 300 Sekunden liegen.".into());
        }

        Ok(())
    }
}

/// Safely splits a command line string into (executable, args) without invoking a shell.
pub fn parse_command_line(command_line: &str) -> Result<(String, Vec<String>), String> {
    let trimmed = command_line.trim();
    if trimmed.is_empty() {
        return Err("Startbefehl darf nicht leer sein.".into());
    }
    if trimmed.contains('\0') || trimmed.contains('\n') || trimmed.contains('\r') {
        return Err("Startbefehl darf keine Zeilenumbrüche oder Null-Bytes enthalten.".into());
    }
    let parts = shlex::split(trimmed)
        .ok_or_else(|| "Ungültige Anführungszeichen im Startbefehl.".to_string())?;
    let mut iter = parts.into_iter();
    let executable = iter
        .next()
        .ok_or_else(|| "Startbefehl darf nicht leer sein.".to_string())?;
    let args: Vec<String> = iter.collect();
    Ok((executable, args))
}

pub fn hash_password(password: &str) -> String {
    let mut salt = [0u8; 16];
    rand::thread_rng().fill_bytes(&mut salt);
    let mut dk = [0u8; 32];
    pbkdf2::<Hmac<Sha256>>(password.as_bytes(), &salt, PBKDF2_ITERATIONS, &mut dk)
        .expect("HMAC-SHA256 supports any key length");
    format!(
        "pbkdf2-sha256${}${}${}",
        PBKDF2_ITERATIONS,
        hex::encode(salt),
        hex::encode(dk)
    )
}

pub fn verify_password(password: &str, stored: &str) -> bool {
    let parts: Vec<&str> = stored.split('$').collect();
    if parts.len() != 4 || parts[0] != "pbkdf2-sha256" {
        return false;
    }
    let iterations: u32 = match parts[1].parse() {
        Ok(n) if n >= 10_000 && n <= 2_000_000 => n,
        _ => return false,
    };
    let salt = match hex::decode(parts[2]) {
        Ok(s) if !s.is_empty() => s,
        _ => return false,
    };
    let expected = match hex::decode(parts[3]) {
        Ok(h) if h.len() == 32 => h,
        _ => return false,
    };

    let mut dk = [0u8; 32];
    if pbkdf2::<Hmac<Sha256>>(password.as_bytes(), &salt, iterations, &mut dk).is_err() {
        return false;
    }
    dk.ct_eq(&expected).into()
}

pub fn generate_random_password() -> String {
    const CHARSET: &[u8] = b"ABCDEFGHJKLMNPQRSTUVWXYZabcdefghijkmnopqrstuvwxyz23456789";
    let mut rng = rand::thread_rng();
    let mut bytes = [0u8; 16];
    rng.fill_bytes(&mut bytes);
    bytes
        .iter()
        .map(|b| CHARSET[(*b as usize) % CHARSET.len()] as char)
        .collect()
}

pub fn load_or_init_config(
    path: &Path,
    bind_override: Option<&str>,
    password_override: Option<&str>,
) -> Result<(AppConfig, Option<String>), String> {
    if path.exists() {
        let raw = std::fs::read_to_string(path)
            .map_err(|e| format!("Konfiguration konnte nicht gelesen werden: {}", e))?;
        let mut cfg: AppConfig = serde_json::from_str(&raw)
            .map_err(|e| format!("Konfiguration ist ungültiges JSON: {}", e))?;

        let mut modified = false;
        if let Some(addr) = bind_override {
            cfg.bind_addr = addr.to_string();
        }
        if let Some(pw) = password_override {
            cfg.password_hash = hash_password(pw);
            modified = true;
        }
        if modified {
            save_config(path, &cfg)?;
        }
        Ok((cfg, None))
    } else {
        let (initial_pw, generated) = match password_override {
            Some(pw) => (pw.to_string(), None),
            None => {
                let gen = generate_random_password();
                (gen.clone(), Some(gen))
            }
        };
        let cfg = AppConfig {
            bind_addr: bind_override
                .map(|s| s.to_string())
                .unwrap_or_else(default_bind_addr),
            password_hash: hash_password(&initial_pw),
            session_ttl_hours: default_session_ttl_hours(),
            servers_root: default_servers_root(),
            servers: Vec::new(),
        };
        save_config(path, &cfg)?;
        Ok((cfg, generated))
    }
}

pub fn save_config(path: &Path, config: &AppConfig) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent)
                .map_err(|e| format!("Konfigurationsordner konnte nicht erstellt werden: {}", e))?;
        }
    }

    let json = serde_json::to_string_pretty(config)
        .map_err(|e| format!("Konfiguration konnte nicht serialisiert werden: {}", e))?;

    let tmp_path: PathBuf = {
        let mut os = path.as_os_str().to_os_string();
        os.push(".tmp");
        PathBuf::from(os)
    };

    std::fs::write(&tmp_path, json.as_bytes())
        .map_err(|e| format!("Temporäre Konfiguration konnte nicht geschrieben werden: {}", e))?;

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&tmp_path, std::fs::Permissions::from_mode(0o600));
    }

    std::fs::rename(&tmp_path, path)
        .map_err(|e| format!("Konfiguration konnte nicht gespeichert werden: {}", e))?;

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_password_hash_and_verify() {
        let h = hash_password("s3cret-LAN-pw!");
        assert!(verify_password("s3cret-LAN-pw!", &h));
        assert!(!verify_password("wrong", &h));
        assert!(!verify_password("", &h));
    }

    #[test]
    fn test_parse_command_line() {
        let (exe, args) = parse_command_line(r#"java -Xmx4G -jar "paper server.jar" nogui"#).unwrap();
        assert_eq!(exe, "java");
        assert_eq!(args, vec!["-Xmx4G", "-jar", "paper server.jar", "nogui"]);

        assert!(parse_command_line("").is_err());
        assert!(parse_command_line("java\nrm -rf /").is_err());
        assert!(parse_command_line("java \"unclosed").is_err());
    }

    #[test]
    fn test_restart_schedule_validation() {
        let mut sched = RestartSchedule {
            enabled: true,
            times: vec!["16:00".into(), "4:05".into(), "04:05".into()],
            days: vec![7, 1, 1],
            only_if_running: true,
            warn_minutes: vec![1, 10, 5, 5],
            warn_command: Some("say Restart in {min}m".into()),
            update_on_restart: true,
        };
        sched.normalize_and_validate().unwrap();
        assert_eq!(sched.times, vec!["04:05", "16:00"]);
        assert_eq!(sched.days, vec![1, 7]);
        assert_eq!(sched.warn_minutes, vec![10, 5, 1]);

        let mut bad = RestartSchedule {
            enabled: true,
            times: vec!["25:00".into()],
            ..Default::default()
        };
        assert!(bad.normalize_and_validate().is_err());
    }
}
