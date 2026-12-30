use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use tracing::{info, warn};

use crate::config::RestartSchedule;
use crate::process::ServerStatus;
use crate::AppState;

#[derive(Debug, Clone, Copy)]
pub struct LocalNow {
    pub year: i32,
    pub month: u8,
    pub day: u8,
    /// ISO weekday: 1=Mon .. 7=Sun
    pub weekday: u8,
    pub hour: u8,
    pub minute: u8,
}

impl LocalNow {
    pub fn date_key(&self) -> String {
        format!(
            "{:04}-{:02}-{:02} {:02}:{:02}",
            self.year, self.month, self.day, self.hour, self.minute
        )
    }

    pub fn hm_string(&self) -> String {
        format!("{:02}:{:02}", self.hour, self.minute)
    }

    pub fn minutes_of_day(&self) -> u16 {
        (self.hour as u16) * 60 + (self.minute as u16)
    }
}

pub fn local_now() -> LocalNow {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    unix_to_local(secs)
}

#[cfg(unix)]
fn unix_to_local(unix_secs: i64) -> LocalNow {
    let t = unix_secs as libc::time_t;
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    unsafe {
        libc::localtime_r(&t, &mut tm);
    }
    // tm_wday: 0=Sunday .. 6=Saturday -> ISO: 1=Monday .. 7=Sunday
    let weekday = if tm.tm_wday == 0 { 7 } else { tm.tm_wday as u8 };
    LocalNow {
        year: tm.tm_year + 1900,
        month: (tm.tm_mon + 1) as u8,
        day: tm.tm_mday as u8,
        weekday,
        hour: tm.tm_hour as u8,
        minute: tm.tm_min as u8,
    }
}

#[cfg(not(unix))]
fn unix_to_local(unix_secs: i64) -> LocalNow {
    // Simple UTC breakdown for non-Unix dev/test builds
    let days = unix_secs.div_euclid(86_400);
    let rem = unix_secs.rem_euclid(86_400);
    let hour = (rem / 3600) as u8;
    let minute = ((rem % 3600) / 60) as u8;
    // 1970-01-01 was Thursday (ISO 4)
    let weekday = (((days + 3).rem_euclid(7)) + 1) as u8;
    LocalNow {
        year: 1970,
        month: 1,
        day: 1,
        weekday,
        hour,
        minute,
    }
}

fn parse_hm(s: &str) -> Option<u16> {
    let (h, m) = s.split_once(':')?;
    let hh: u16 = h.parse().ok()?;
    let mm: u16 = m.parse().ok()?;
    if hh <= 23 && mm <= 59 {
        Some(hh * 60 + mm)
    } else {
        None
    }
}

fn weekday_short_de(iso_day: u8) -> &'static str {
    match iso_day {
        1 => "Mo",
        2 => "Di",
        3 => "Mi",
        4 => "Do",
        5 => "Fr",
        6 => "Sa",
        7 => "So",
        _ => "?",
    }
}

/// Computes a human-readable label for the next scheduled restart (e.g., "Heute, 04:00", "Morgen, 04:00", "Fr, 04:00").
pub fn next_restart_display(schedule: &RestartSchedule, now: LocalNow) -> Option<String> {
    if !schedule.enabled || schedule.times.is_empty() || schedule.days.is_empty() {
        return None;
    }

    let mut parsed_times: Vec<(u16, &str)> = schedule
        .times
        .iter()
        .filter_map(|t| parse_hm(t).map(|mins| (mins, t.as_str())))
        .collect();
    if parsed_times.is_empty() {
        return None;
    }
    parsed_times.sort_by_key(|(m, _)| *m);

    let now_mins = now.minutes_of_day();
    for offset in 0..=7u8 {
        let candidate_day = ((now.weekday - 1 + offset) % 7) + 1;
        if !schedule.days.contains(&candidate_day) {
            continue;
        }
        for &(t_mins, t_str) in &parsed_times {
            if offset == 0 && t_mins <= now_mins {
                continue;
            }
            let day_label = match offset {
                0 => "Heute",
                1 => "Morgen",
                _ => weekday_short_de(candidate_day),
            };
            return Some(format!("{}, {} Uhr", day_label, t_str));
        }
    }
    None
}

/// Computes (target_weekday, target_hm) for `now + add_minutes`.
fn add_minutes(now: LocalNow, add: u16) -> (u8, String) {
    let total = now.minutes_of_day() + add;
    let day_shift = (total / 1440) as u8;
    let rem = total % 1440;
    let wd = ((now.weekday - 1 + day_shift) % 7) + 1;
    let hm = format!("{:02}:{:02}", rem / 60, rem % 60);
    (wd, hm)
}

/// Spawns the lightweight background restart scheduler (checks every 15s using host local time).
pub fn spawn_restart_scheduler(state: Arc<AppState>) {
    tokio::spawn(async move {
        // (server_id, event_tag) -> last triggered LocalNow::date_key()
        let mut fired: HashMap<(String, String), String> = HashMap::new();
        let mut interval = tokio::time::interval(Duration::from_secs(15));

        loop {
            interval.tick().await;
            let now = local_now();
            let now_key = now.date_key();
            let now_hm = now.hm_string();

            // Prune stale deduplication entries from previous minutes
            fired.retain(|_, v| v == &now_key);

            let servers = {
                let cfg = state.config.read().await;
                cfg.servers.clone()
            };

            for srv in servers {
                let sched = &srv.restart_schedule;
                if !sched.enabled || sched.times.is_empty() || sched.days.is_empty() {
                    continue;
                }

                // 1. Check optional pre-restart warning messages
                if let Some(ref warn_tpl) = sched.warn_command {
                    if !warn_tpl.trim().is_empty() {
                        for &warn_min in &sched.warn_minutes {
                            let (target_wd, target_hm) = add_minutes(now, warn_min);
                            if sched.days.contains(&target_wd)
                                && sched.times.iter().any(|t| t == &target_hm)
                            {
                                let key = (srv.id.clone(), format!("warn:{}", warn_min));
                                if fired.get(&key).map(|s| s == &now_key).unwrap_or(false) {
                                    continue;
                                }
                                let snap = state.processes.snapshot(&srv.id).await;
                                if snap.status == ServerStatus::Running {
                                    fired.insert(key, now_key.clone());
                                    let cmd = warn_tpl.replace("{min}", &warn_min.to_string());
                                    let _ = state.processes.send_command(&srv.id, &cmd).await;
                                }
                            }
                        }
                    }
                }

                // 2. Check scheduled restart right now
                if sched.days.contains(&now.weekday) && sched.times.iter().any(|t| t == &now_hm) {
                    let key = (srv.id.clone(), "restart".to_string());
                    if fired.get(&key).map(|s| s == &now_key).unwrap_or(false) {
                        continue;
                    }
                    fired.insert(key, now_key.clone());

                    let snap = state.processes.snapshot(&srv.id).await;
                    if sched.only_if_running && snap.status != ServerStatus::Running {
                        continue;
                    }

                    let st = Arc::clone(&state);
                    let srv_clone = srv.clone();
                    let hm_clone = now_hm.clone();
                    let do_steam_update = sched.update_on_restart
                        && srv_clone
                            .steam_app_id
                            .as_deref()
                            .map(|s| !s.is_empty())
                            .unwrap_or(false);
                    tokio::spawn(async move {
                        info!(
                            server = %srv_clone.name,
                            time = %hm_clone,
                            steam_update = do_steam_update,
                            "Geplanter Auto-Restart wird ausgeführt"
                        );
                        let res = if do_steam_update {
                            st.processes.restart_with_steam_update(&srv_clone).await
                        } else {
                            st.processes.restart(&srv_clone).await
                        };
                        if let Err(e) = res {
                            warn!(server = %srv_clone.name, error = %e, "Geplanter Auto-Restart fehlgeschlagen");
                        }
                    });
                }
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_next_restart_display() {
        let sched = RestartSchedule {
            enabled: true,
            times: vec!["04:00".into(), "16:30".into()],
            days: vec![1, 3, 5],
            only_if_running: true,
            warn_minutes: vec![],
            warn_command: None,
            update_on_restart: false,
        };
        let mon_morning = LocalNow {
            year: 2026,
            month: 12,
            day: 21,
            weekday: 1,
            hour: 10,
            minute: 0,
        };
        assert_eq!(
            next_restart_display(&sched, mon_morning).as_deref(),
            Some("Heute, 16:30 Uhr")
        );

        let mon_evening = LocalNow {
            hour: 18,
            minute: 0,
            ..mon_morning
        };
        assert_eq!(
            next_restart_display(&sched, mon_evening).as_deref(),
            Some("Mi, 04:00 Uhr")
        );
    }

    #[test]
    fn test_add_minutes_midnight_rollover() {
        let late = LocalNow {
            year: 2026,
            month: 12,
            day: 22,
            weekday: 2, // Tue
            hour: 23,
            minute: 55,
        };
        let (wd, hm) = add_minutes(late, 10);
        assert_eq!(wd, 3); // Wed
        assert_eq!(hm, "00:05");
    }
}
