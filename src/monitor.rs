use std::collections::{BTreeMap, HashMap, HashSet};
use std::net::{Ipv4Addr, Ipv6Addr};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde::Serialize;
use tokio::sync::Mutex;

const DISK_CACHE_TTL: Duration = Duration::from_secs(60);

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct PortInfo {
    pub port: u16,
    pub protocol: String,
    pub live: bool,
    pub loopback: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct HostStats {
    pub cpu_percent: f32,
    pub cpu_cores: usize,
    pub ram_used_bytes: u64,
    pub ram_total_bytes: u64,
    pub gui_ram_bytes: u64,
    pub net_rx_bytes_per_sec: u64,
    pub net_tx_bytes_per_sec: u64,
    pub net_link_mbps: u64,
    pub net_percent: f32,
}

#[derive(Debug, Clone, Serialize)]
pub struct ServerResourceStats {
    pub cpu_percent: f32,
    pub ram_bytes: u64,
    pub dir_size_bytes: u64,
    pub disk_total_bytes: u64,
    pub disk_free_bytes: u64,
    pub ports: Vec<PortInfo>,
}

struct DiskCacheEntry {
    dir_size_bytes: u64,
    disk_total_bytes: u64,
    disk_free_bytes: u64,
    config_ports: Vec<PortInfo>,
    updated_at: Instant,
}

#[derive(Default)]
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
struct CpuSampleState {
    prev_host_active: u64,
    prev_host_total: u64,
    last_host_cpu_percent: f32,
    prev_net_rx: u64,
    prev_net_tx: u64,
    prev_net_at: Option<Instant>,
    last_net_rx_bps: u64,
    last_net_tx_bps: u64,
    /// server_id -> (prev_proc_ticks, prev_total_cpu_ticks, last_cpu_percent)
    per_server: HashMap<String, (u64, u64, f32)>,
}

pub struct ResourceMonitor {
    cpu_state: Mutex<CpuSampleState>,
    disk_cache: Mutex<HashMap<String, DiskCacheEntry>>,
}

impl ResourceMonitor {
    pub fn new() -> Self {
        Self {
            cpu_state: Mutex::new(CpuSampleState::default()),
            disk_cache: Mutex::new(HashMap::new()),
        }
    }

    pub async fn sample_all(
        &self,
        servers: &[(String, String, Option<u32>)], // (server_id, work_dir, pid)
        refresh_disk: bool,
    ) -> (HostStats, HashMap<String, ServerResourceStats>) {
        let mut cpu_guard = self.cpu_state.lock().await;
        let (host_stats, proc_metrics) = sample_cpu_and_ram(&mut cpu_guard, servers);
        drop(cpu_guard);

        let mut results = HashMap::with_capacity(servers.len());
        for (server_id, work_dir, _pid) in servers {
            let (cpu_percent, ram_bytes, live_ports) = proc_metrics
                .get(server_id)
                .cloned()
                .unwrap_or((0.0, 0, Vec::new()));
            let (dir_size_bytes, disk_total_bytes, disk_free_bytes, config_ports) =
                self.get_disk_stats(work_dir, refresh_disk).await;

            let ports = if !live_ports.is_empty() {
                live_ports
            } else {
                config_ports
            };

            results.insert(
                server_id.clone(),
                ServerResourceStats {
                    cpu_percent,
                    ram_bytes,
                    dir_size_bytes,
                    disk_total_bytes,
                    disk_free_bytes,
                    ports,
                },
            );
        }

        (host_stats, results)
    }

    async fn get_disk_stats(
        &self,
        work_dir: &str,
        force_refresh: bool,
    ) -> (u64, u64, u64, Vec<PortInfo>) {
        if !force_refresh {
            let cache = self.disk_cache.lock().await;
            if let Some(entry) = cache.get(work_dir) {
                if entry.updated_at.elapsed() < DISK_CACHE_TTL {
                    return (
                        entry.dir_size_bytes,
                        entry.disk_total_bytes,
                        entry.disk_free_bytes,
                        entry.config_ports.clone(),
                    );
                }
            }
        }

        let wd = PathBuf::from(work_dir);
        let (dir_size, fs_total, fs_free, config_ports) = tokio::task::spawn_blocking(move || {
            let dir_size = compute_dir_size(&wd);
            let (total, free) = get_fs_space(&wd);
            let cfg_ports = detect_config_ports(&wd);
            (dir_size, total, free, cfg_ports)
        })
        .await
        .unwrap_or((0, 0, 0, Vec::new()));

        let mut cache = self.disk_cache.lock().await;
        cache.insert(
            work_dir.to_string(),
            DiskCacheEntry {
                dir_size_bytes: dir_size,
                disk_total_bytes: fs_total,
                disk_free_bytes: fs_free,
                config_ports: config_ports.clone(),
                updated_at: Instant::now(),
            },
        );

        (dir_size, fs_total, fs_free, config_ports)
    }
}

/// Computes directory size recursively without following symlinks.
fn compute_dir_size(root: &Path) -> u64 {
    if !root.is_dir() {
        return 0;
    }
    let mut total: u64 = 0;
    let mut stack = vec![root.to_path_buf()];
    let mut visited_entries: usize = 0;
    const MAX_ENTRIES: usize = 250_000;

    while let Some(dir) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in rd.flatten() {
            visited_entries += 1;
            if visited_entries > MAX_ENTRIES {
                return total;
            }
            let Ok(meta) = entry.metadata() else {
                continue;
            };
            let ft = meta.file_type();
            if ft.is_symlink() {
                continue;
            }
            if ft.is_dir() {
                stack.push(entry.path());
            } else if ft.is_file() {
                total = total.saturating_add(meta.len());
            }
        }
    }
    total
}

#[cfg(unix)]
fn get_fs_space(path: &Path) -> (u64, u64) {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;

    let target = if path.exists() {
        path
    } else {
        Path::new("/")
    };
    let Ok(cpath) = CString::new(target.as_os_str().as_bytes()) else {
        return (0, 0);
    };
    let mut stat: libc::statvfs = unsafe { std::mem::zeroed() };
    let rc = unsafe { libc::statvfs(cpath.as_ptr(), &mut stat) };
    if rc == 0 {
        let frag = stat.f_frsize as u64;
        let total = (stat.f_blocks as u64).saturating_mul(frag);
        let free = (stat.f_bavail as u64).saturating_mul(frag);
        (total, free)
    } else {
        (0, 0)
    }
}

#[cfg(not(unix))]
fn get_fs_space(_path: &Path) -> (u64, u64) {
    (0, 0)
}

#[cfg(target_os = "linux")]
fn sample_cpu_and_ram(
    state: &mut CpuSampleState,
    servers: &[(String, String, Option<u32>)],
) -> (HostStats, HashMap<String, (f32, u64, Vec<PortInfo>)>) {
    let cpu_cores = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(1);
    let page_size = unsafe { libc::sysconf(libc::_SC_PAGESIZE) }.max(4096) as u64;

    // 1. Host CPU ticks from /proc/stat
    let (host_active, host_total) = read_host_cpu_ticks();
    if state.prev_host_total > 0 && host_total > state.prev_host_total {
        let delta_total = host_total.saturating_sub(state.prev_host_total);
        let delta_active = host_active.saturating_sub(state.prev_host_active);
        if delta_total > 0 {
            state.last_host_cpu_percent =
                ((delta_active as f64 / delta_total as f64) * 100.0).clamp(0.0, 100.0) as f32;
        }
    }
    state.prev_host_active = host_active;
    state.prev_host_total = host_total;

    // 2. Host RAM from /proc/meminfo
    let (ram_total_bytes, ram_used_bytes) = read_host_meminfo();
    let gui_ram_bytes = read_self_rss(page_size);

    // 2b. Host Network throughput from /proc/net/dev + NIC speed from /sys/class/net
    let (rx_total, tx_total) = read_host_net_bytes();
    let now_inst = Instant::now();
    if let Some(prev_at) = state.prev_net_at {
        let dt = now_inst.duration_since(prev_at).as_secs_f64();
        if dt >= 0.25 {
            let drx = rx_total.saturating_sub(state.prev_net_rx);
            let dtx = tx_total.saturating_sub(state.prev_net_tx);
            state.last_net_rx_bps = (drx as f64 / dt) as u64;
            state.last_net_tx_bps = (dtx as f64 / dt) as u64;
            state.prev_net_rx = rx_total;
            state.prev_net_tx = tx_total;
            state.prev_net_at = Some(now_inst);
        }
    } else {
        state.prev_net_rx = rx_total;
        state.prev_net_tx = tx_total;
        state.prev_net_at = Some(now_inst);
    }
    let net_link_mbps = read_host_net_link_mbps();
    let total_bits_per_sec =
        (state.last_net_rx_bps.saturating_add(state.last_net_tx_bps) as f64) * 8.0;
    let max_bits_per_sec = (net_link_mbps.max(10) as f64) * 1_000_000.0;
    let net_percent = ((total_bits_per_sec / max_bits_per_sec) * 100.0).clamp(0.0, 100.0) as f32;

    // 3. Scan /proc once only if at least one server has an active PID
    let any_running = servers.iter().any(|(_, _, pid)| pid.is_some());
    let mut per_server_out = HashMap::with_capacity(servers.len());

    if any_running {
        let proc_table = scan_proc_table(page_size);
        let socket_table = scan_listening_sockets();

        for (server_id, work_dir, pid_opt) in servers {
            let Some(root_pid) = *pid_opt else {
                state.per_server.remove(server_id);
                per_server_out.insert(server_id.clone(), (0.0, 0, Vec::new()));
                continue;
            };

            let (proc_ticks, rss_bytes, tree_pids) =
                sum_process_tree(root_pid, work_dir, &proc_table);
            let live_ports = collect_ports_for_pids(&tree_pids, &socket_table);
            let cpu_pct = if let Some((prev_pt, prev_ht, last_pct)) =
                state.per_server.get(server_id).copied()
            {
                let delta_ht = host_total.saturating_sub(prev_ht);
                let delta_pt = proc_ticks.saturating_sub(prev_pt);
                if delta_ht > 0 {
                    ((delta_pt as f64 / delta_ht as f64) * 100.0).clamp(0.0, 100.0) as f32
                } else {
                    last_pct
                }
            } else {
                0.0
            };

            state
                .per_server
                .insert(server_id.clone(), (proc_ticks, host_total, cpu_pct));
            per_server_out.insert(server_id.clone(), (cpu_pct, rss_bytes, live_ports));
        }
    } else {
        state.per_server.clear();
        for (server_id, _, _) in servers {
            per_server_out.insert(server_id.clone(), (0.0, 0, Vec::new()));
        }
    }

    (
        HostStats {
            cpu_percent: state.last_host_cpu_percent,
            cpu_cores,
            ram_used_bytes,
            ram_total_bytes,
            gui_ram_bytes,
            net_rx_bytes_per_sec: state.last_net_rx_bps,
            net_tx_bytes_per_sec: state.last_net_tx_bps,
            net_link_mbps,
            net_percent,
        },
        per_server_out,
    )
}

#[cfg(target_os = "linux")]
struct ProcEntry {
    ppid: u32,
    pgid: u32,
    comm: String,
    cpu_ticks: u64,
    rss_bytes: u64,
}

#[cfg(target_os = "linux")]
fn scan_proc_table(page_size: u64) -> HashMap<u32, ProcEntry> {
    let mut table = HashMap::new();
    let Ok(rd) = std::fs::read_dir("/proc") else {
        return table;
    };
    for entry in rd.flatten() {
        let name = entry.file_name();
        let Some(s) = name.to_str() else { continue };
        let Ok(pid) = s.parse::<u32>() else { continue };
        let stat_path = format!("/proc/{}/stat", pid);
        let Ok(content) = std::fs::read_to_string(stat_path) else {
            continue;
        };
        // Format: pid (comm) state ppid pgrp ... utime(14) stime(15) ... rss(24)
        // Find '(' and last ')' because comm may contain spaces or parentheses.
        let Some(lparen) = content.find('(') else {
            continue;
        };
        let Some(rparen) = content.rfind(')') else {
            continue;
        };
        if rparen <= lparen {
            continue;
        }
        let comm = content[lparen + 1..rparen].to_string();
        let rest = &content[rparen + 1..];
        let fields: Vec<&str> = rest.split_whitespace().collect();
        // After ')': fields[0]=state(3), fields[1]=ppid(4), fields[2]=pgrp(5), fields[11]=utime(14), fields[12]=stime(15), fields[21]=rss(24)
        if fields.len() <= 21 {
            continue;
        }
        let ppid = fields[1].parse::<u32>().unwrap_or(0);
        let pgid = fields[2].parse::<u32>().unwrap_or(0);
        let utime = fields[11].parse::<u64>().unwrap_or(0);
        let stime = fields[12].parse::<u64>().unwrap_or(0);
        let rss_pages = fields[21].parse::<i64>().unwrap_or(0).max(0) as u64;
        table.insert(
            pid,
            ProcEntry {
                ppid,
                pgid,
                comm,
                cpu_ticks: utime.saturating_add(stime),
                rss_bytes: rss_pages.saturating_mul(page_size),
            },
        );
    }
    table
}

#[cfg(target_os = "linux")]
fn sum_process_tree(
    root_pid: u32,
    work_dir: &str,
    table: &HashMap<u32, ProcEntry>,
) -> (u64, u64, Vec<u32>) {
    let self_pid = std::process::id();
    let mut children: HashMap<u32, Vec<u32>> = HashMap::new();
    for (&pid, entry) in table {
        children.entry(entry.ppid).or_default().push(pid);
    }

    let mut visited: HashSet<u32> = HashSet::new();
    let mut stack: Vec<u32> = vec![root_pid];

    // Include any process sharing the server's process group (e.g. Wine / daemonized children)
    for (&pid, entry) in table {
        if pid != self_pid && entry.pgid == root_pid {
            stack.push(pid);
        }
    }

    // Also include Wine/detached processes whose current working directory is inside `work_dir`
    if let Ok(canon_wd) = std::fs::canonicalize(work_dir) {
        for (&pid, entry) in table {
            if pid == self_pid || visited.contains(&pid) {
                continue;
            }
            // Skip interactive terminals / shells / sshd that happen to sit in the server folder
            let c = entry.comm.as_str();
            if matches!(c, "bash" | "sh" | "dash" | "zsh" | "sshd" | "sshd-session" | "gameserver-gui" | "smbd") {
                continue;
            }
            if let Ok(cwd) = std::fs::read_link(format!("/proc/{}/cwd", pid)) {
                if cwd == canon_wd || cwd.starts_with(&canon_wd) {
                    stack.push(pid);
                }
            }
        }
    }

    let mut total_ticks = 0u64;
    let mut total_rss = 0u64;
    let mut pids = Vec::new();
    while let Some(pid) = stack.pop() {
        if !visited.insert(pid) {
            continue;
        }
        pids.push(pid);
        if let Some(entry) = table.get(&pid) {
            total_ticks = total_ticks.saturating_add(entry.cpu_ticks);
            total_rss = total_rss.saturating_add(entry.rss_bytes);
        }
        if let Some(kids) = children.get(&pid) {
            stack.extend_from_slice(kids);
        }
    }
    (total_ticks, total_rss, pids)
}

#[cfg(target_os = "linux")]
fn read_ephemeral_port_range() -> (u16, u16) {
    if let Ok(raw) = std::fs::read_to_string("/proc/sys/net/ipv4/ip_local_port_range") {
        let mut parts = raw.split_whitespace();
        if let (Some(a), Some(b)) = (parts.next(), parts.next()) {
            if let (Ok(lo), Ok(hi)) = (a.parse::<u16>(), b.parse::<u16>()) {
                return (lo, hi);
            }
        }
    }
    (32768, 60999)
}

#[cfg(target_os = "linux")]
fn scan_listening_sockets() -> HashMap<u64, (u16, &'static str, bool)> {
    let mut map = HashMap::new();
    let (eph_lo, eph_hi) = read_ephemeral_port_range();

    if let Ok(raw) = std::fs::read_to_string("/proc/net/tcp") {
        parse_proc_net_table(&raw, "TCP", false, (eph_lo, eph_hi), &mut map);
    }
    if let Ok(raw) = std::fs::read_to_string("/proc/net/tcp6") {
        parse_proc_net_table(&raw, "TCP", true, (eph_lo, eph_hi), &mut map);
    }
    if let Ok(raw) = std::fs::read_to_string("/proc/net/udp") {
        parse_proc_net_table(&raw, "UDP", false, (eph_lo, eph_hi), &mut map);
    }
    if let Ok(raw) = std::fs::read_to_string("/proc/net/udp6") {
        parse_proc_net_table(&raw, "UDP", true, (eph_lo, eph_hi), &mut map);
    }
    map
}

#[cfg(target_os = "linux")]
fn collect_ports_for_pids(
    pids: &[u32],
    socket_table: &HashMap<u64, (u16, &'static str, bool)>,
) -> Vec<PortInfo> {
    if socket_table.is_empty() {
        return Vec::new();
    }
    let mut inodes = HashSet::new();
    for &pid in pids {
        let fd_dir = format!("/proc/{}/fd", pid);
        let Ok(rd) = std::fs::read_dir(fd_dir) else {
            continue;
        };
        for entry in rd.flatten() {
            let Ok(link) = std::fs::read_link(entry.path()) else {
                continue;
            };
            let Some(s) = link.to_str() else { continue };
            if let Some(rest) = s.strip_prefix("socket:[").and_then(|r| r.strip_suffix(']')) {
                if let Ok(inode) = rest.parse::<u64>() {
                    inodes.insert(inode);
                }
            }
        }
    }

    // Deduplicate by (port, protocol): if bound on both IPv4 & IPv6, prefer loopback=false
    let mut merged: BTreeMap<(u16, &'static str), bool> = BTreeMap::new();
    for inode in inodes {
        if let Some(&(port, proto, loopback)) = socket_table.get(&inode) {
            merged
                .entry((port, proto))
                .and_modify(|lb| {
                    if !loopback {
                        *lb = false;
                    }
                })
                .or_insert(loopback);
        }
    }

    merged
        .into_iter()
        .map(|((port, proto), loopback)| PortInfo {
            port,
            protocol: proto.to_string(),
            live: true,
            loopback,
        })
        .collect()
}

#[cfg(target_os = "linux")]
fn read_host_cpu_ticks() -> (u64, u64) {
    let Ok(content) = std::fs::read_to_string("/proc/stat") else {
        return (0, 0);
    };
    let Some(first_line) = content.lines().next() else {
        return (0, 0);
    };
    let nums: Vec<u64> = first_line
        .split_whitespace()
        .skip(1)
        .filter_map(|v| v.parse::<u64>().ok())
        .collect();
    if nums.len() < 4 {
        return (0, 0);
    }
    let idle = nums[3].saturating_add(*nums.get(4).unwrap_or(&0));
    let total: u64 = nums.iter().sum();
    let active = total.saturating_sub(idle);
    (active, total)
}

#[cfg(target_os = "linux")]
fn read_host_meminfo() -> (u64, u64) {
    let Ok(content) = std::fs::read_to_string("/proc/meminfo") else {
        return (0, 0);
    };
    let mut total_kb = 0u64;
    let mut avail_kb = 0u64;
    for line in content.lines() {
        if let Some(rest) = line.strip_prefix("MemTotal:") {
            total_kb = rest
                .split_whitespace()
                .next()
                .and_then(|s| s.parse::<u64>().ok())
                .unwrap_or(0);
        } else if let Some(rest) = line.strip_prefix("MemAvailable:") {
            avail_kb = rest
                .split_whitespace()
                .next()
                .and_then(|s| s.parse::<u64>().ok())
                .unwrap_or(0);
        }
    }
    let total = total_kb.saturating_mul(1024);
    let avail = avail_kb.saturating_mul(1024);
    (total, total.saturating_sub(avail))
}

#[cfg(target_os = "linux")]
fn read_self_rss(page_size: u64) -> u64 {
    let Ok(content) = std::fs::read_to_string("/proc/self/statm") else {
        return 0;
    };
    let rss_pages = content
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse::<u64>().ok())
        .unwrap_or(0);
    rss_pages.saturating_mul(page_size)
}

#[cfg(target_os = "linux")]
fn is_physical_net_iface(name: &str) -> bool {
    if name == "lo"
        || name.starts_with("veth")
        || name.starts_with("docker")
        || name.starts_with("br-")
        || name.starts_with("virbr")
    {
        return false;
    }
    true
}

#[cfg(target_os = "linux")]
fn read_host_net_bytes() -> (u64, u64) {
    let Ok(content) = std::fs::read_to_string("/proc/net/dev") else {
        return (0, 0);
    };
    let mut rx_sum: u64 = 0;
    let mut tx_sum: u64 = 0;
    for line in content.lines().skip(2) {
        let Some((iface_raw, rest)) = line.split_once(':') else {
            continue;
        };
        let iface = iface_raw.trim();
        if !is_physical_net_iface(iface) {
            continue;
        }
        let cols: Vec<&str> = rest.split_whitespace().collect();
        if cols.len() >= 9 {
            let rx = cols[0].parse::<u64>().unwrap_or(0);
            let tx = cols[8].parse::<u64>().unwrap_or(0);
            rx_sum = rx_sum.saturating_add(rx);
            tx_sum = tx_sum.saturating_add(tx);
        }
    }
    (rx_sum, tx_sum)
}

#[cfg(target_os = "linux")]
fn read_host_net_link_mbps() -> u64 {
    let Ok(rd) = std::fs::read_dir("/sys/class/net") else {
        return 1000;
    };
    let mut max_speed: u64 = 0;
    for entry in rd.flatten() {
        let name = entry.file_name();
        let Some(iface) = name.to_str() else { continue };
        if !is_physical_net_iface(iface) {
            continue;
        }
        let oper = std::fs::read_to_string(entry.path().join("operstate")).unwrap_or_default();
        if oper.trim() != "up" {
            continue;
        }
        if let Ok(raw) = std::fs::read_to_string(entry.path().join("speed")) {
            if let Ok(mbps) = raw.trim().parse::<i64>() {
                if mbps > 0 {
                    max_speed = max_speed.max(mbps as u64);
                }
            }
        }
    }
    if max_speed > 0 { max_speed } else { 1000 }
}

#[cfg(not(target_os = "linux"))]
fn sample_cpu_and_ram(
    _state: &mut CpuSampleState,
    servers: &[(String, String, Option<u32>)],
) -> (HostStats, HashMap<String, (f32, u64, Vec<PortInfo>)>) {
    let cpu_cores = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(1);
    let mut per_server_out = HashMap::with_capacity(servers.len());
    for (server_id, _, _) in servers {
        per_server_out.insert(server_id.clone(), (0.0, 0, Vec::new()));
    }
    (
        HostStats {
            cpu_percent: 0.0,
            cpu_cores,
            ram_used_bytes: 0,
            ram_total_bytes: 0,
            gui_ram_bytes: 0,
            net_rx_bytes_per_sec: 0,
            net_tx_bytes_per_sec: 0,
            net_link_mbps: 1000,
            net_percent: 0.0,
        },
        per_server_out,
    )
}

#[allow(dead_code)]
fn is_hex_addr_loopback(hex_ip: &str, is_v6: bool) -> bool {
    if !is_v6 {
        if hex_ip.len() != 8 {
            return false;
        }
        let Ok(raw) = u32::from_str_radix(hex_ip, 16) else {
            return false;
        };
        Ipv4Addr::from(raw.to_ne_bytes()).is_loopback()
    } else {
        if hex_ip.len() != 32 {
            return false;
        }
        let mut bytes = [0u8; 16];
        for i in 0..4 {
            let Ok(word) = u32::from_str_radix(&hex_ip[i * 8..(i + 1) * 8], 16) else {
                return false;
            };
            bytes[i * 4..(i + 1) * 4].copy_from_slice(&word.to_ne_bytes());
        }
        let addr = Ipv6Addr::from(bytes);
        if addr.is_loopback() {
            return true;
        }
        if let Some(v4) = addr.to_ipv4_mapped() {
            return v4.is_loopback();
        }
        false
    }
}

#[allow(dead_code)]
fn parse_proc_net_table(
    content: &str,
    proto: &'static str,
    is_v6: bool,
    ephemeral_range: (u16, u16),
    out: &mut HashMap<u64, (u16, &'static str, bool)>,
) {
    for line in content.lines().skip(1) {
        let cols: Vec<&str> = line.split_whitespace().collect();
        if cols.len() < 10 {
            continue;
        }
        let Some((local_ip, local_port_hex)) = cols[1].split_once(':') else {
            continue;
        };
        let Some((_, rem_port_hex)) = cols[2].split_once(':') else {
            continue;
        };
        let Ok(port) = u16::from_str_radix(local_port_hex, 16) else {
            continue;
        };
        if port == 0 {
            continue;
        }
        let state = cols[3];
        if proto == "TCP" {
            // 0A = TCP_LISTEN
            if !state.eq_ignore_ascii_case("0A") {
                continue;
            }
        } else {
            // UDP listening socket: unconnected (remote port 0000) and outside ephemeral client range
            if rem_port_hex != "0000" {
                continue;
            }
            if port >= ephemeral_range.0 && port <= ephemeral_range.1 {
                continue;
            }
        }
        let Ok(inode) = cols[9].parse::<u64>() else {
            continue;
        };
        if inode == 0 {
            continue;
        }
        let loopback = is_hex_addr_loopback(local_ip, is_v6);
        out.insert(inode, (port, proto, loopback));
    }
}

/// Fallback port detection for stopped servers from well-known config files.
fn detect_config_ports(work_dir: &Path) -> Vec<PortInfo> {
    if !work_dir.is_dir() {
        return Vec::new();
    }
    let mut found: BTreeMap<(u16, &'static str), bool> = BTreeMap::new();

    // 1. Minecraft server.properties
    let mc_props = work_dir.join("server.properties");
    if let Ok(raw) = std::fs::read_to_string(&mc_props) {
        parse_minecraft_props_ports(&raw, &mut found);
    }

    // 2. Palworld PalWorldSettings.ini
    let pal_ini = work_dir.join("Pal/Saved/Config/LinuxServer/PalWorldSettings.ini");
    if let Ok(raw) = std::fs::read_to_string(&pal_ini) {
        parse_palworld_ini_ports(&raw, &mut found);
    }

    // 3. Enshrouded enshrouded_server.json
    let enshrouded_json = work_dir.join("enshrouded_server.json");
    if let Ok(raw) = std::fs::read_to_string(&enshrouded_json) {
        parse_enshrouded_json_ports(&raw, &mut found);
    }

    found
        .into_iter()
        .map(|((port, proto), loopback)| PortInfo {
            port,
            protocol: proto.to_string(),
            live: false,
            loopback,
        })
        .collect()
}

fn parse_minecraft_props_ports(raw: &str, out: &mut BTreeMap<(u16, &'static str), bool>) {
    let mut server_port: Option<u16> = None;
    let mut query_enabled = false;
    let mut query_port: Option<u16> = None;
    let mut rcon_enabled = false;
    let mut rcon_port: Option<u16> = None;

    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let Some((k, v)) = trimmed.split_once('=') else {
            continue;
        };
        let key = k.trim();
        let val = v.trim();
        match key {
            "server-port" => server_port = val.parse::<u16>().ok(),
            "enable-query" => query_enabled = val.eq_ignore_ascii_case("true"),
            "query.port" => query_port = val.parse::<u16>().ok(),
            "enable-rcon" => rcon_enabled = val.eq_ignore_ascii_case("true"),
            "rcon.port" => rcon_port = val.parse::<u16>().ok(),
            _ => {}
        }
    }

    if let Some(p) = server_port.filter(|&p| p > 0) {
        out.insert((p, "TCP"), false);
    }
    if query_enabled {
        if let Some(p) = query_port.or(server_port).filter(|&p| p > 0) {
            out.insert((p, "UDP"), false);
        }
    }
    if rcon_enabled {
        if let Some(p) = rcon_port.filter(|&p| p > 0) {
            out.insert((p, "TCP"), false);
        }
    }
}

fn parse_palworld_ini_ports(raw: &str, out: &mut BTreeMap<(u16, &'static str), bool>) {
    let extract_val = |key: &str| -> Option<String> {
        let needle = format!("{}=", key);
        let idx = raw.find(&needle)?;
        let rest = &raw[idx + needle.len()..];
        let val: String = rest
            .chars()
            .take_while(|&c| c != ',' && c != ')' && c != '\r' && c != '\n')
            .collect();
        Some(val.trim().trim_matches('"').to_string())
    };

    if let Some(p) = extract_val("PublicPort").and_then(|v| v.parse::<u16>().ok()) {
        if p > 0 {
            out.insert((p, "UDP"), false);
        }
    }
    if extract_val("RCONEnabled")
        .map(|v| v.eq_ignore_ascii_case("true"))
        .unwrap_or(false)
    {
        if let Some(p) = extract_val("RCONPort").and_then(|v| v.parse::<u16>().ok()) {
            if p > 0 {
                out.insert((p, "TCP"), false);
            }
        }
    }
    if extract_val("RESTAPIEnabled")
        .map(|v| v.eq_ignore_ascii_case("true"))
        .unwrap_or(false)
    {
        if let Some(p) = extract_val("RESTAPIPort").and_then(|v| v.parse::<u16>().ok()) {
            if p > 0 {
                out.insert((p, "TCP"), false);
            }
        }
    }
}

fn parse_enshrouded_json_ports(raw: &str, out: &mut BTreeMap<(u16, &'static str), bool>) {
    let Ok(v) = serde_json::from_str::<serde_json::Value>(raw) else {
        return;
    };
    for key in ["gamePort", "queryPort"] {
        if let Some(p) = v.get(key).and_then(|n| n.as_u64()).and_then(|n| u16::try_from(n).ok()) {
            if p > 0 {
                out.insert((p, "UDP"), false);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_proc_net_tcp_and_udp() {
        let tcp = "\
  sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode
   0: 00000000:63DD 00000000:0000 0A 00000000:00000000 00:00000000 00000000  1000        0 11111 1 0000000000000000 100 0 0 10 0
   1: 0100007F:63E7 00000000:0000 0A 00000000:00000000 00:00000000 00000000  1000        0 22222 1 0000000000000000 100 0 0 10 0
   2: 4144A8C0:63DD 0100007F:C123 01 00000000:00000000 00:00000000 00000000  1000        0 33333 1 0000000000000000 100 0 0 10 0
";
        let mut out = HashMap::new();
        parse_proc_net_table(tcp, "TCP", false, (32768, 60999), &mut out);
        assert_eq!(out.get(&11111), Some(&(25565, "TCP", false)));
        assert_eq!(out.get(&22222), Some(&(25575, "TCP", true)));
        assert!(!out.contains_key(&33333)); // ESTABLISHED ignored

        let udp = "\
  sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode
   0: 00000000:2013 00000000:0000 07 00000000:00000000 00:00000000 00000000  1000        0 44444 2 0000000000000000 0
   1: 00000000:B000 00000000:0000 07 00000000:00000000 00:00000000 00000000  1000        0 55555 2 0000000000000000 0
   2: 00000000:2014 4144A8C0:1234 01 00000000:00000000 00:00000000 00000000  1000        0 66666 2 0000000000000000 0
";
        parse_proc_net_table(udp, "UDP", false, (32768, 60999), &mut out);
        assert_eq!(out.get(&44444), Some(&(8211, "UDP", false)));
        assert!(!out.contains_key(&55555)); // Ephemeral 45056 skipped
        assert!(!out.contains_key(&66666)); // Connected remote skipped
    }

    #[test]
    fn test_config_port_parsers() {
        let mut mc = BTreeMap::new();
        parse_minecraft_props_ports(
            "server-port=25566\nenable-query=false\nenable-rcon=false\n",
            &mut mc,
        );
        assert_eq!(mc.len(), 1);
        assert_eq!(mc.get(&(25566, "TCP")), Some(&false));

        let mut pal = BTreeMap::new();
        parse_palworld_ini_ports(
            "[/Script/Pal.PalGameWorldSettings]\nOptionSettings=(PublicPort=8211,RCONEnabled=False,RCONPort=25575,RESTAPIEnabled=False)\n",
            &mut pal,
        );
        assert_eq!(pal.len(), 1);
        assert_eq!(pal.get(&(8211, "UDP")), Some(&false));

        let mut ens = BTreeMap::new();
        parse_enshrouded_json_ports(r#"{"name":"Enshrouded","queryPort":15637}"#, &mut ens);
        assert_eq!(ens.len(), 1);
        assert_eq!(ens.get(&(15637, "UDP")), Some(&false));
    }
}
