//! Unprivileged ICMP Echo probing (Linux `SOCK_DGRAM` ICMP + cross-OS `ping` CLI fallback).

use std::net::IpAddr;
#[cfg(target_os = "linux")]
use std::net::SocketAddr;
use std::process::Stdio;
#[cfg(target_os = "linux")]
use std::sync::atomic::{AtomicU16, Ordering};
use std::time::{Duration, Instant};

use tokio::process::Command;

use crate::collect;

use super::{HANDSHAKE_DEADLINE, MAX_PING_ADDRS};

#[cfg(target_os = "linux")]
const ICMP_SOCKET_TIMEOUT: Duration = Duration::from_millis(1000);

const PING_SUBPROCESS_TIMEOUT: Duration = Duration::from_millis(1200);

#[cfg(any(target_os = "linux", test))]
pub(super) const ICMP_ECHO_MAGIC: [u8; 8] = *b"RSTPROBE";

#[cfg(target_os = "linux")]
static NEXT_ICMP_SEQ: AtomicU16 = AtomicU16::new(1);

const RTT_LABEL_PREFIXES: &[&str] = &["time", "temps", "zeit", "时间", "時間", "시간", "время"];

pub fn extract_icmp_host(target: &str) -> Option<&str> {
    let s = target.trim();
    if s.is_empty()
        || s.bytes().any(|b| b.is_ascii_control() || b.is_ascii_whitespace() || b == b'@')
    {
        return None;
    }
    let without_scheme = s.split_once("://").map_or(s, |(_, tail)| tail);
    let authority = without_scheme.split('/').next().unwrap_or(without_scheme);
    if authority.is_empty() {
        return None;
    }
    if authority.parse::<IpAddr>().is_ok() {
        return Some(authority);
    }
    if let Some(inner) = authority.strip_prefix('[') {
        let (addr, tail) = inner.split_once(']')?;
        if addr.is_empty() {
            return None;
        }
        if !tail.is_empty() {
            let port_txt = tail.strip_prefix(':')?;
            port_txt.parse::<u16>().ok().filter(|&p| p > 0)?;
        }
        return Some(addr);
    }
    if let Some((host, port_txt)) = authority.rsplit_once(':') {
        if !host.is_empty() && !host.contains(':') && port_txt.parse::<u16>().is_ok() {
            return Some(host);
        }
    }
    (!authority.contains(':')).then_some(authority)
}

#[cfg(any(target_os = "linux", test))]
pub fn icmp_checksum(payload: &[u8]) -> u16 {
    let mut acc = 0u32;
    let (words, tail) = payload.as_chunks::<2>();
    for &pair in words {
        acc += u32::from(u16::from_be_bytes(pair));
    }
    if let &[odd] = tail {
        acc += u32::from(u16::from_be_bytes([odd, 0]));
    }
    while acc > 0xffff {
        acc = (acc & 0xffff) + (acc >> 16);
    }
    !(acc as u16)
}

#[cfg(any(target_os = "linux", test))]
pub fn build_icmp_echo_request(v6: bool, id: u16, seq: u16, tag: &[u8; 8]) -> [u8; 16] {
    let mut frame = [0u8; 16];
    frame[0] = if v6 { 128 } else { 8 };
    frame[4..6].copy_from_slice(&id.to_be_bytes());
    frame[6..8].copy_from_slice(&seq.to_be_bytes());
    frame[8..16].copy_from_slice(tag);
    let cksum = icmp_checksum(&frame);
    frame[2..4].copy_from_slice(&cksum.to_be_bytes());
    frame
}

#[cfg(any(target_os = "linux", test))]
pub fn parse_icmp_echo_reply(v6: bool, packet: &[u8], want_seq: u16, want_tag: &[u8; 8]) -> bool {
    let body = if !v6 && packet.len() >= 20 && (packet[0] >> 4) == 4 && packet[0] != 0 {
        let hdr_len = usize::from(packet[0] & 0x0f) * 4;
        if hdr_len < 20 || packet.len() < hdr_len + 16 {
            return false;
        }
        &packet[hdr_len..]
    } else {
        packet
    };
    let reply_type = if v6 { 129 } else { 0 };
    if body.len() < 16 || body[0] != reply_type || body[1] != 0 {
        return false;
    }
    u16::from_be_bytes([body[6], body[7]]) == want_seq && &body[8..16] == want_tag
}

pub fn parse_ping_output(stdout: &str) -> Option<i32> {
    for row in stdout.lines() {
        let lc = row.to_ascii_lowercase();
        for label in RTT_LABEL_PREFIXES {
            if let Some(pos) = lc.find(label) {
                let tail = &lc[pos + label.len()..];
                if tail.starts_with('<') {
                    return Some(0);
                }
                if let Some(after_eq) = tail.strip_prefix('=') {
                    if let Some((ms, _)) = parse_leading_ms(after_eq) {
                        return Some(ms);
                    }
                }
            }
        }
        if lc.contains("ttl=") || lc.contains("hlim=") || lc.contains(": ") {
            for (idx, ch) in lc.bytes().enumerate() {
                if ch == b'<' && lc[idx + 1..].trim_start().starts_with("1ms") {
                    return Some(0);
                }
                if ch == b'=' {
                    if let Some((ms, true)) = parse_leading_ms(&lc[idx + 1..]) {
                        return Some(ms);
                    }
                }
            }
        }
    }
    None
}

fn parse_leading_ms(raw: &str) -> Option<(i32, bool)> {
    let trimmed = raw.trim_start();
    let digits = trimmed.bytes().take_while(|b| b.is_ascii_digit() || *b == b'.').count();
    if digits == 0 {
        return None;
    }
    let val = trimmed[..digits].parse::<f64>().ok()?;
    if !val.is_finite() || val < 0.0 {
        return None;
    }
    let has_unit = trimmed[digits..].trim_start().starts_with("ms");
    Some(((val.round() as i64).min(i64::from(i32::MAX)) as i32, has_unit))
}

pub async fn icmp_ping(target: &str, allow_private: bool) -> Option<i32> {
    let Some(host) = extract_icmp_host(target) else {
        return Some(-1);
    };
    let mut targets: Vec<IpAddr> = Vec::with_capacity(MAX_PING_ADDRS);
    if let Ok(ip) = host.parse::<IpAddr>() {
        if !allow_private && !collect::is_public(ip) {
            return Some(-1);
        }
        targets.push(ip);
    } else {
        let Ok(lookup) =
            tokio::time::timeout(HANDSHAKE_DEADLINE, tokio::net::lookup_host((host, 0))).await
        else {
            return None;
        };
        let Ok(iter) = lookup else {
            return Some(-1);
        };
        for sa in iter {
            let ip = sa.ip();
            if (allow_private || collect::is_public(ip)) && !targets.contains(&ip) {
                targets.push(ip);
                if targets.len() >= MAX_PING_ADDRS {
                    break;
                }
            }
        }
    }

    for ip in targets {
        let rtt = probe_single_ip(ip).await;
        if rtt >= 0 {
            return Some(rtt);
        }
    }
    Some(-1)
}

async fn probe_single_ip(ip: IpAddr) -> i32 {
    #[cfg(target_os = "linux")]
    {
        let seq = NEXT_ICMP_SEQ.fetch_add(1, Ordering::Relaxed);
        if let Ok(rtt) = linux_dgram_echo(ip, seq).await {
            return rtt;
        }
    }
    cli_ping_fallback(ip).await
}

#[cfg(target_os = "linux")]
async fn linux_dgram_echo(ip: IpAddr, seq: u16) -> Result<i32, ()> {
    use rustix::net::{ipproto, socket_with, AddressFamily, SocketFlags, SocketType};

    let (af, proto, is_v6) = match ip {
        IpAddr::V4(_) => (AddressFamily::INET, ipproto::ICMP, false),
        IpAddr::V6(_) => (AddressFamily::INET6, ipproto::ICMPV6, true),
    };
    let fd = socket_with(
        af,
        SocketType::DGRAM,
        SocketFlags::CLOEXEC | SocketFlags::NONBLOCK,
        Some(proto),
    )
    .map_err(|_| ())?;
    let sock = tokio::net::UdpSocket::from_std(std::net::UdpSocket::from(fd)).map_err(|_| ())?;
    sock.connect(SocketAddr::new(ip, 0)).await.map_err(|_| ())?;

    let req = build_icmp_echo_request(is_v6, 0, seq, &ICMP_ECHO_MAGIC);
    let t0 = Instant::now();
    sock.send(&req).await.map_err(|_| ())?;

    let wait_reply = async {
        let mut rx = [0u8; 128];
        loop {
            let len = sock.recv(&mut rx).await.map_err(|_| ())?;
            if parse_icmp_echo_reply(is_v6, &rx[..len], seq, &ICMP_ECHO_MAGIC) {
                return Ok(t0.elapsed().as_millis().min(i32::MAX as u128) as i32);
            }
        }
    };
    match tokio::time::timeout(ICMP_SOCKET_TIMEOUT, wait_reply).await {
        Ok(Ok(rtt)) => Ok(rtt),
        Ok(Err(())) | Err(_) => Ok(-1),
    }
}

async fn cli_ping_fallback(ip: IpAddr) -> i32 {
    let ip_text = ip.to_string();
    let mut cmd = os_ping_cmd(ip, &ip_text);
    cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null()).kill_on_drop(true);

    let t0 = Instant::now();
    let Ok(Ok(output)) = tokio::time::timeout(PING_SUBPROCESS_TIMEOUT, cmd.output()).await else {
        return -1;
    };
    if !output.status.success() {
        return -1;
    }
    let text = String::from_utf8_lossy(&output.stdout);
    parse_ping_output(&text).unwrap_or_else(|| t0.elapsed().as_millis().min(i32::MAX as u128) as i32)
}

#[cfg(target_os = "linux")]
fn os_ping_cmd(_ip: IpAddr, ip_text: &str) -> Command {
    let mut cmd = Command::new("ping");
    cmd.args(["-n", "-c", "1", "-W", "1", ip_text]);
    cmd
}

#[cfg(target_os = "macos")]
fn os_ping_cmd(ip: IpAddr, ip_text: &str) -> Command {
    let mut cmd = Command::new(if ip.is_ipv4() { "ping" } else { "ping6" });
    if ip.is_ipv4() {
        cmd.args(["-n", "-c", "1", "-W", "1000", ip_text]);
    } else {
        cmd.args(["-n", "-c", "1", ip_text]);
    }
    cmd
}

#[cfg(target_os = "freebsd")]
fn os_ping_cmd(ip: IpAddr, ip_text: &str) -> Command {
    let mut cmd = Command::new(if ip.is_ipv4() { "ping" } else { "ping6" });
    let timeout_flag = if ip.is_ipv4() { "-W" } else { "-x" };
    cmd.args(["-n", "-c", "1", timeout_flag, "1000", ip_text]);
    cmd
}

#[cfg(windows)]
fn os_ping_cmd(_ip: IpAddr, ip_text: &str) -> Command {
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let mut cmd = Command::new("ping");
    cmd.creation_flags(CREATE_NO_WINDOW);
    cmd.args(["-n", "1", "-w", "1000", ip_text]);
    cmd
}
