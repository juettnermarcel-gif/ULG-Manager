use std::collections::HashMap;
use std::path::Path;
use std::time::{Duration, Instant};

use serde::Serialize;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpStream, UdpSocket};
use tokio::sync::Mutex;

use crate::config::ServerConfig;
use crate::monitor::PortInfo;

const QUERY_CACHE_TTL: Duration = Duration::from_secs(5);
const QUERY_TIMEOUT: Duration = Duration::from_millis(450);

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct PlayerQueryInfo {
    pub online: u32,
    pub max: u32,
    pub names: Vec<String>,
    pub protocol: String,
}

struct CacheEntry {
    info: Option<PlayerQueryInfo>,
    updated_at: Instant,
}

pub struct PlayerQueryManager {
    cache: Mutex<HashMap<String, CacheEntry>>,
}

impl PlayerQueryManager {
    pub fn new() -> Self {
        Self {
            cache: Mutex::new(HashMap::new()),
        }
    }

    pub async fn query_servers(
        &self,
        running_servers: Vec<(ServerConfig, Vec<PortInfo>)>,
    ) -> HashMap<String, PlayerQueryInfo> {
        if running_servers.is_empty() {
            let mut c = self.cache.lock().await;
            c.clear();
            return HashMap::new();
        }

        let mut results = HashMap::new();
        let mut to_query = Vec::new();

        {
            let cache = self.cache.lock().await;
            for (srv, ports) in running_servers {
                if let Some(entry) = cache.get(&srv.id) {
                    if entry.updated_at.elapsed() < QUERY_CACHE_TTL {
                        if let Some(ref info) = entry.info {
                            results.insert(srv.id.clone(), info.clone());
                        }
                        continue;
                    }
                }
                to_query.push((srv, ports));
            }
        }

        if to_query.is_empty() {
            return results;
        }

        let futs = to_query.into_iter().map(|(srv, ports)| async move {
            let id = srv.id.clone();
            let info = query_single_server(&srv, &ports).await;
            (id, info)
        });
        let queried = futures_util::future::join_all(futs).await;

        let now = Instant::now();
        let mut cache = self.cache.lock().await;
        for (id, info) in queried {
            if let Some(ref found) = info {
                results.insert(id.clone(), found.clone());
            }
            cache.insert(
                id,
                CacheEntry {
                    info,
                    updated_at: now,
                },
            );
        }

        results
    }
}

async fn query_single_server(srv: &ServerConfig, ports: &[PortInfo]) -> Option<PlayerQueryInfo> {
    let srv_type = srv.server_type.as_deref().unwrap_or("");
    let is_mc = srv_type == "minecraft-jar" || srv_type == "minecraft-sh";
    let is_palworld = srv.steam_app_id.as_deref() == Some("2394010");

    // 1. Minecraft Server List Ping (TCP)
    if is_mc {
        let tcp_ports: Vec<u16> = ports
            .iter()
            .filter(|p| p.protocol == "TCP" && p.live && !p.loopback)
            .map(|p| p.port)
            .collect();
        for port in tcp_ports {
            if let Some(info) = query_minecraft_slp(port).await {
                return Some(info);
            }
        }
        return None;
    }

    // 2. Palworld: try local REST API first if enabled in PalWorldSettings.ini
    if is_palworld {
        if let Some(info) = query_palworld_rest(Path::new(&srv.work_dir)).await {
            return Some(info);
        }
    }

    // 3. Steam / Source A2S_INFO (+ A2S_PLAYER) on live UDP ports
    let mut udp_ports: Vec<u16> = ports
        .iter()
        .filter(|p| p.protocol == "UDP" && p.live && !p.loopback)
        .map(|p| p.port)
        .collect();
    // Prioritize common Steam query ports (27015, 27016, 15637, 2457, etc.)
    udp_ports.sort_by_key(|&p| match p {
        15637 | 27015 | 27016 | 2457 | 28016 => 0,
        _ => 1,
    });
    for port in udp_ports {
        if let Some(info) = query_a2s(port).await {
            return Some(info);
        }
    }

    // 4. Fallback for Custom servers that might actually be Minecraft on TCP
    for p in ports.iter().filter(|p| p.protocol == "TCP" && p.live && !p.loopback) {
        if let Some(info) = query_minecraft_slp(p.port).await {
            return Some(info);
        }
    }

    None
}

// ============================================================================
// 1. Minecraft Server List Ping (SLP, TCP)
// ============================================================================

fn write_varint(out: &mut Vec<u8>, mut val: u32) {
    loop {
        let mut byte = (val & 0x7F) as u8;
        val >>= 7;
        if val != 0 {
            byte |= 0x80;
        }
        out.push(byte);
        if val == 0 {
            break;
        }
    }
}

async fn read_varint<R: AsyncReadExt + Unpin>(reader: &mut R) -> Option<u32> {
    let mut num_read = 0u32;
    let mut result = 0u32;
    loop {
        let mut buf = [0u8; 1];
        if reader.read_exact(&mut buf).await.is_err() {
            return None;
        }
        let byte = buf[0];
        result |= ((byte & 0x7F) as u32) << (7 * num_read);
        num_read += 1;
        if num_read > 5 {
            return None;
        }
        if (byte & 0x80) == 0 {
            return Some(result);
        }
    }
}

async fn query_minecraft_slp(port: u16) -> Option<PlayerQueryInfo> {
    tokio::time::timeout(QUERY_TIMEOUT, async move {
        let mut stream = TcpStream::connect(("127.0.0.1", port)).await.ok()?;

        // Build Handshake packet (Packet ID 0x00, proto 767, host "127.0.0.1", port, next_state=1)
        let mut body = Vec::with_capacity(32);
        write_varint(&mut body, 0x00);
        write_varint(&mut body, 767);
        let host = b"127.0.0.1";
        write_varint(&mut body, host.len() as u32);
        body.extend_from_slice(host);
        body.extend_from_slice(&port.to_be_bytes());
        write_varint(&mut body, 1);

        let mut frame = Vec::with_capacity(body.len() + 6);
        write_varint(&mut frame, body.len() as u32);
        frame.extend_from_slice(&body);
        // Append Status Request packet: length=1, id=0x00
        frame.push(0x01);
        frame.push(0x00);

        stream.write_all(&frame).await.ok()?;

        // Read Status Response packet
        let _pkt_len = read_varint(&mut stream).await?;
        let pkt_id = read_varint(&mut stream).await?;
        if pkt_id != 0x00 {
            return None;
        }
        let json_len = read_varint(&mut stream).await? as usize;
        if json_len == 0 || json_len > 65_536 {
            return None;
        }
        let mut json_buf = vec![0u8; json_len];
        stream.read_exact(&mut json_buf).await.ok()?;
        let json_str = std::str::from_utf8(&json_buf).ok()?;
        parse_minecraft_status_json(json_str)
    })
    .await
    .ok()
    .flatten()
}

fn parse_minecraft_status_json(raw: &str) -> Option<PlayerQueryInfo> {
    let v: serde_json::Value = serde_json::from_str(raw).ok()?;
    let players = v.get("players")?;
    let online = players.get("online")?.as_u64()? as u32;
    let max = players.get("max")?.as_u64()? as u32;
    let mut names = Vec::new();
    if let Some(sample) = players.get("sample").and_then(|s| s.as_array()) {
        for item in sample {
            if let Some(n) = item.get("name").and_then(|s| s.as_str()) {
                let clean = n.trim();
                if !clean.is_empty() && clean != "Anonymous Player" {
                    names.push(clean.to_string());
                }
            }
        }
    }
    Some(PlayerQueryInfo {
        online,
        max,
        names,
        protocol: "minecraft".into(),
    })
}

// ============================================================================
// 2. Valve Source / Steam A2S_INFO + A2S_PLAYER (UDP)
// ============================================================================

const A2S_INFO_REQ: &[u8] = b"\xFF\xFF\xFF\xFFTSource Engine Query\0";

async fn query_a2s(port: u16) -> Option<PlayerQueryInfo> {
    tokio::time::timeout(QUERY_TIMEOUT, async move {
        let sock = UdpSocket::bind("127.0.0.1:0").await.ok()?;
        sock.connect(("127.0.0.1", port)).await.ok()?;
        sock.send(A2S_INFO_REQ).await.ok()?;

        let mut buf = [0u8; 1400];
        let mut n = sock.recv(&mut buf).await.ok()?;

        // Handle A2S challenge response (0x41 'A')
        if n >= 9 && buf[0..4] == [0xFF, 0xFF, 0xFF, 0xFF] && buf[4] == 0x41 {
            let mut req2 = Vec::with_capacity(A2S_INFO_REQ.len() + 4);
            req2.extend_from_slice(A2S_INFO_REQ);
            req2.extend_from_slice(&buf[5..9]);
            sock.send(&req2).await.ok()?;
            n = sock.recv(&mut buf).await.ok()?;
        }

        let (online, max) = parse_a2s_info(&buf[..n])?;

        // Best-effort A2S_PLAYER query when players are online
        let mut names = Vec::new();
        if online > 0 {
            if let Ok(Some(pnames)) = tokio::time::timeout(
                Duration::from_millis(200),
                query_a2s_players(&sock),
            )
            .await
            {
                names = pnames;
            }
        }

        Some(PlayerQueryInfo {
            online,
            max,
            names,
            protocol: "a2s".into(),
        })
    })
    .await
    .ok()
    .flatten()
}

async fn query_a2s_players(sock: &UdpSocket) -> Option<Vec<String>> {
    let init_req: [u8; 9] = [0xFF, 0xFF, 0xFF, 0xFF, 0x55, 0xFF, 0xFF, 0xFF, 0xFF];
    sock.send(&init_req).await.ok()?;

    let mut buf = [0u8; 1400];
    let mut n = sock.recv(&mut buf).await.ok()?;
    if n >= 9 && buf[0..4] == [0xFF, 0xFF, 0xFF, 0xFF] && buf[4] == 0x41 {
        let mut req2 = [0u8; 9];
        req2[0..5].copy_from_slice(&[0xFF, 0xFF, 0xFF, 0xFF, 0x55]);
        req2[5..9].copy_from_slice(&buf[5..9]);
        sock.send(&req2).await.ok()?;
        n = sock.recv(&mut buf).await.ok()?;
    }

    parse_a2s_players(&buf[..n])
}

fn read_cstring<'a>(data: &'a [u8], pos: &mut usize) -> Option<&'a str> {
    let start = *pos;
    let rel_end = data.get(start..)?.iter().position(|&b| b == 0)?;
    let end = start + rel_end;
    *pos = end + 1;
    std::str::from_utf8(&data[start..end]).ok()
}

fn parse_a2s_info(data: &[u8]) -> Option<(u32, u32)> {
    if data.len() < 12 || data[0..4] != [0xFF, 0xFF, 0xFF, 0xFF] || data[4] != 0x49 {
        return None;
    }
    let mut pos = 6; // skip header (4), 'I' (1), protocol (1)
    let _name = read_cstring(data, &mut pos)?;
    let _map = read_cstring(data, &mut pos)?;
    let _folder = read_cstring(data, &mut pos)?;
    let _game = read_cstring(data, &mut pos)?;
    // 2 bytes Steam App ID + 1 byte players + 1 byte max_players
    if pos + 4 > data.len() {
        return None;
    }
    let online = data[pos + 2] as u32;
    let max = data[pos + 3] as u32;
    Some((online, max))
}

fn parse_a2s_players(data: &[u8]) -> Option<Vec<String>> {
    if data.len() < 6 || data[0..4] != [0xFF, 0xFF, 0xFF, 0xFF] || data[4] != 0x44 {
        return None;
    }
    let count = data[5] as usize;
    let mut pos = 6;
    let mut names = Vec::with_capacity(count.min(64));
    for _ in 0..count.min(64) {
        if pos >= data.len() {
            break;
        }
        pos += 1; // index byte
        let name = read_cstring(data, &mut pos)?;
        if pos + 8 > data.len() {
            break;
        }
        pos += 8; // score (4) + duration (4)
        let clean = name.trim();
        if !clean.is_empty() {
            names.push(clean.to_string());
        }
    }
    Some(names)
}

// ============================================================================
// 3. Palworld Local REST API (127.0.0.1:<RESTAPIPort>)
// ============================================================================

struct PalRestConfig {
    port: u16,
    admin_password: String,
    max_players: u32,
}

fn read_palworld_rest_config(work_dir: &Path) -> Option<PalRestConfig> {
    let ini_path = work_dir.join("Pal/Saved/Config/LinuxServer/PalWorldSettings.ini");
    let raw = std::fs::read_to_string(ini_path).ok()?;
    parse_palworld_rest_config(&raw)
}

fn parse_palworld_rest_config(raw: &str) -> Option<PalRestConfig> {
    let extract = |key: &str| -> Option<String> {
        let needle = format!("{}=", key);
        let idx = raw.find(&needle)?;
        let rest = &raw[idx + needle.len()..];
        let val: String = rest
            .chars()
            .take_while(|&c| c != ',' && c != ')' && c != '\r' && c != '\n')
            .collect();
        Some(val.trim().trim_matches('"').to_string())
    };

    if !extract("RESTAPIEnabled")
        .map(|v| v.eq_ignore_ascii_case("true"))
        .unwrap_or(false)
    {
        return None;
    }
    let port = extract("RESTAPIPort")
        .and_then(|v| v.parse::<u16>().ok())
        .unwrap_or(8212);
    let admin_password = extract("AdminPassword").unwrap_or_default();
    if port == 0 || admin_password.is_empty() {
        return None;
    }
    let max_players = extract("ServerPlayerMaxNum")
        .and_then(|v| v.parse::<u32>().ok())
        .unwrap_or(32);

    Some(PalRestConfig {
        port,
        admin_password,
        max_players,
    })
}

fn base64_encode(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = *chunk.get(1).unwrap_or(&0) as u32;
        let b2 = *chunk.get(2).unwrap_or(&0) as u32;
        let triple = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((triple >> 18) & 0x3F) as usize] as char);
        out.push(TABLE[((triple >> 12) & 0x3F) as usize] as char);
        if chunk.len() > 1 {
            out.push(TABLE[((triple >> 6) & 0x3F) as usize] as char);
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(TABLE[(triple & 0x3F) as usize] as char);
        } else {
            out.push('=');
        }
    }
    out
}

async fn query_palworld_rest(work_dir: &Path) -> Option<PlayerQueryInfo> {
    let cfg = read_palworld_rest_config(work_dir)?;
    tokio::time::timeout(QUERY_TIMEOUT, async move {
        let mut stream = TcpStream::connect(("127.0.0.1", cfg.port)).await.ok()?;
        let auth = base64_encode(format!("admin:{}", cfg.admin_password).as_bytes());
        let req = format!(
            "GET /v1/api/players HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nAuthorization: Basic {}\r\nAccept: application/json\r\nConnection: close\r\n\r\n",
            cfg.port, auth
        );
        stream.write_all(req.as_bytes()).await.ok()?;

        let mut resp = Vec::with_capacity(4096);
        let mut tmp = [0u8; 2048];
        while resp.len() < 65_536 {
            match stream.read(&mut tmp).await {
                Ok(0) => break,
                Ok(n) => resp.extend_from_slice(&tmp[..n]),
                Err(_) => break,
            }
        }
        let text = std::str::from_utf8(&resp).ok()?;
        let (head, body) = text.split_once("\r\n\r\n")?;
        if !head.starts_with("HTTP/1.1 200") && !head.starts_with("HTTP/1.0 200") {
            return None;
        }
        let trimmed_body = body.trim();
        let json_slice = match (trimmed_body.find('{'), trimmed_body.rfind('}')) {
            (Some(s), Some(e)) if e >= s => &trimmed_body[s..=e],
            _ => trimmed_body,
        };
        let v: serde_json::Value = serde_json::from_str(json_slice).ok()?;
        let arr = v.get("players")?.as_array()?;
        let mut names = Vec::with_capacity(arr.len());
        for p in arr {
            if let Some(n) = p.get("name").and_then(|s| s.as_str()) {
                let clean = n.trim();
                if !clean.is_empty() {
                    names.push(clean.to_string());
                }
            }
        }
        Some(PlayerQueryInfo {
            online: arr.len() as u32,
            max: cfg.max_players,
            names,
            protocol: "palworld".into(),
        })
    })
    .await
    .ok()
    .flatten()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_minecraft_status_json() {
        let json = r#"{
            "version": {"name": "1.21.4", "protocol": 769},
            "players": {
                "max": 20,
                "online": 2,
                "sample": [
                    {"name": "Marcel", "id": "1"},
                    {"name": "Yukiko", "id": "2"}
                ]
            }
        }"#;
        let info = parse_minecraft_status_json(json).unwrap();
        assert_eq!(info.online, 2);
        assert_eq!(info.max, 20);
        assert_eq!(info.names, vec!["Marcel", "Yukiko"]);
    }

    #[test]
    fn test_parse_a2s_info_and_players() {
        let mut pkt = vec![0xFF, 0xFF, 0xFF, 0xFF, 0x49, 17];
        pkt.extend_from_slice(b"Enshrouded Server\0");
        pkt.extend_from_slice(b"Embervale\0");
        pkt.extend_from_slice(b"enshrouded\0");
        pkt.extend_from_slice(b"Enshrouded\0");
        pkt.extend_from_slice(&[0x00, 0x00]); // app id
        pkt.push(3); // online
        pkt.push(16); // max
        assert_eq!(parse_a2s_info(&pkt), Some((3, 16)));

        let mut ppkt = vec![0xFF, 0xFF, 0xFF, 0xFF, 0x44, 1, 0];
        ppkt.extend_from_slice(b"Marcel\0");
        ppkt.extend_from_slice(&[0u8; 8]);
        assert_eq!(parse_a2s_players(&ppkt), Some(vec!["Marcel".to_string()]));
    }

    #[test]
    fn test_palworld_rest_config_and_base64() {
        let ini = "OptionSettings=(ServerPlayerMaxNum=32,AdminPassword=\"geheim\",RESTAPIEnabled=True,RESTAPIPort=8212)";
        let cfg = parse_palworld_rest_config(ini).unwrap();
        assert_eq!(cfg.port, 8212);
        assert_eq!(cfg.admin_password, "geheim");
        assert_eq!(cfg.max_players, 32);
        assert_eq!(base64_encode(b"admin:geheim"), "YWRtaW46Z2VoZWlt");
    }
}
