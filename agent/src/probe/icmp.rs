//! Unprivileged ICMP Echo probing (Linux `SOCK_DGRAM` ICMP + cross-OS `ping` CLI fallback).

use crate::transport::{Duration, IpAddr};
#[cfg(target_os = "linux")]
use std::net::SocketAddr;
use std::process::Stdio;
#[cfg(target_os = "linux")]
use std::sync::atomic::{AtomicU16, Ordering};
use super::Instant;

use tokio::process::Command;

use super::{elapsed_ms, endpoints, HANDSHAKE_DEADLINE, MAX_PROBE_ADDRS};

#[cfg(any(target_os = "linux", windows))]
const ICMP_SOCKET_TIMEOUT: Duration = Duration::from_millis(1000);

const PING_SUBPROCESS_TIMEOUT: Duration = Duration::from_millis(1200);

#[cfg(any(target_os = "linux", windows, test))]
pub(super) const ICMP_ECHO_MAGIC: [u8; 8] = *b"RSTPROBE";

#[cfg(any(windows, test))]
pub(super) const WINDOWS_ICMP_CONCURRENCY: usize = 2;

#[cfg(any(windows, test))]
pub(super) fn windows_icmp_slots() -> &'static std::sync::Arc<tokio::sync::Semaphore> {
    static SLOTS: std::sync::OnceLock<std::sync::Arc<tokio::sync::Semaphore>> = std::sync::OnceLock::new();
    SLOTS.get_or_init(|| std::sync::Arc::new(tokio::sync::Semaphore::new(WINDOWS_ICMP_CONCURRENCY)))
}

#[cfg(target_os = "linux")]
static NEXT_ICMP_SEQ: AtomicU16 = AtomicU16::new(1);

const RTT_LABEL_PREFIXES: &[&str] = &["time", "temps", "zeit", "时间", "時間", "시간", "время"];

pub fn extract_icmp_host(target: &str) -> Option<&str> {
    let s = target.trim();
    let invalid = |b: u8| b.is_ascii_control() || b.is_ascii_whitespace() || b == b'@';
    (!s.is_empty() && !s.bytes().any(invalid)).then_some(())?;
    let without_scheme = s.split_once("://").map_or(s, |(_, tail)| tail);
    let authority = without_scheme.split('/').next().unwrap_or(without_scheme);
    (!authority.is_empty()).then_some(())?;
    if authority.parse::<IpAddr>().is_ok() {
        return Some(authority);
    }
    if let Some(inner) = authority.strip_prefix('[') {
        let (addr, tail) = inner.split_once(']')?;
        (!addr.is_empty()).then_some(())?;
        if !tail.is_empty() {
            let port_txt = tail.strip_prefix(':')?;
            port_txt.parse::<u16>().ok().filter(|&p| p > 0)?;
        }
        return Some(addr);
    }
    match authority.split_once(':') {
        Some((host, port)) => (!host.is_empty() && port.parse::<u16>().is_ok()).then_some(host),
        None => Some(authority),
    }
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
    let body = match !v6 && packet.len() >= 20 && (packet[0] >> 4) == 4 && packet[0] != 0 {
        true => {
            let hdr_len = usize::from(packet[0] & 0x0f) * 4;
            if hdr_len < 20 || packet.len() < hdr_len + 16 {
                return bool::default();
            }
            &packet[hdr_len..]
        }
        false => packet,
    };
    let reply_type = if v6 { 129 } else { 0 };
    body.len() >= 16
        && body[0] == reply_type
        && body[1] == 0
        && u16::from_be_bytes([body[6], body[7]]) == want_seq
        && &body[8..16] == want_tag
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
    let val = trimmed[..digits].parse::<f64>().ok().filter(|n| n.is_finite() && *n >= 0.0)?;
    let has_unit = trimmed[digits..].trim_start().starts_with("ms");
    Some(((val.round() as i64).min(i64::from(i32::MAX)) as i32, has_unit))
}

pub async fn icmp_ping(target: &str, allow_private: bool) -> Option<i32> {
    let Some(host) = extract_icmp_host(target) else {
        return Option::Some(-1);
    };
    let mut targets = Vec::with_capacity(MAX_PROBE_ADDRS);
    'addrs: for addr in endpoints((host, 0), allow_private, HANDSHAKE_DEADLINE).await? {
        let ip = addr.ip();
        if !targets.contains(&ip) {
            targets.push(ip);
            if targets.len() == MAX_PROBE_ADDRS {
                break 'addrs;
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
    #[cfg(windows)]
    {
        if let Ok(rtt) = windows_native_echo(ip).await {
            return rtt;
        }
    }
    cli_ping_fallback(ip).await
}

#[cfg(any(windows, test))]
pub(super) async fn run_bounded_icmp<F>(work: F) -> Result<i32, ()>
where
    F: FnOnce() -> Result<i32, ()> + Send + 'static,
{
    let permit = windows_icmp_slots().clone().acquire_owned().await.map_err(|_| ())?;
    tokio::task::spawn_blocking(move || {
        let _permit = permit;
        work()
    })
    .await
    .map_err(|_| ())?
}

#[cfg(windows)]
async fn windows_native_echo(ip: IpAddr) -> Result<i32, ()> {
    run_bounded_icmp(move || windows_native_echo_blocking(ip)).await
}

#[cfg(windows)]
fn windows_native_echo_blocking(ip: IpAddr) -> Result<i32, ()> {
    use std::mem::{size_of, zeroed};
    use windows_sys::Win32::Foundation::{HANDLE, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::NetworkManagement::IpHelper::{
        Icmp6CreateFile, Icmp6SendEcho2, IcmpCloseHandle, IcmpCreateFile, IcmpSendEcho,
        ICMPV6_ECHO_REPLY_LH, IP_SUCCESS,
    };
    #[cfg(target_pointer_width = "64")]
    use windows_sys::Win32::NetworkManagement::IpHelper::ICMP_ECHO_REPLY32 as EchoReplyV4;
    #[cfg(not(target_pointer_width = "64"))]
    use windows_sys::Win32::NetworkManagement::IpHelper::ICMP_ECHO_REPLY as EchoReplyV4;
    use windows_sys::Win32::Networking::WinSock::{AF_INET6, SOCKADDR_IN6};

    struct IcmpHandle(HANDLE);
    impl Drop for IcmpHandle {
        fn drop(&mut self) {
            // SAFETY: Handle was validated non-null and not INVALID_HANDLE_VALUE on construction.
            unsafe {
                let _ = IcmpCloseHandle(self.0);
            }
        }
    }

    let timeout_ms = ICMP_SOCKET_TIMEOUT.as_millis().min(u32::MAX as u128) as u32;
    let payload = ICMP_ECHO_MAGIC;

    let target_ip = ip;
    match target_ip {
        IpAddr::V4(addr4) => {
            // SAFETY: IcmpCreateFile takes no arguments and returns an opaque handle or INVALID_HANDLE_VALUE.
            let raw = unsafe { IcmpCreateFile() };
            if raw.is_null() || raw == INVALID_HANDLE_VALUE {
                return Err(());
            }
            let guard = IcmpHandle(raw);
            let mut reply_buf = vec![0u8; size_of::<EchoReplyV4>() + payload.len() + 16];
            let dest = u32::from_ne_bytes(addr4.octets());
            // SAFETY: Buffers and lengths are valid for the duration of this synchronous call.
            let count = unsafe {
                IcmpSendEcho(
                    guard.0,
                    dest,
                    payload.as_ptr().cast(),
                    payload.len() as u16,
                    std::ptr::null(),
                    reply_buf.as_mut_ptr().cast(),
                    reply_buf.len() as u32,
                    timeout_ms,
                )
            };
            if count == 0 {
                return Ok(-1);
            }
            // SAFETY: reply_buf is sized larger than EchoReplyV4 and populated by IcmpSendEcho.
            let reply = unsafe { std::ptr::read_unaligned(reply_buf.as_ptr().cast::<EchoReplyV4>()) };
            let rtt = (reply.Status == IP_SUCCESS)
                .then(|| i32::try_from(reply.RoundTripTime).unwrap_or(i32::MAX).max(1))
                .unwrap_or(-1);
            Ok(rtt)
        }
        IpAddr::V6(addr6) => {
            // SAFETY: Icmp6CreateFile takes no arguments and returns an opaque handle or INVALID_HANDLE_VALUE.
            let raw = unsafe { Icmp6CreateFile() };
            if raw.is_null() || raw == INVALID_HANDLE_VALUE {
                return Err(());
            }
            let guard = IcmpHandle(raw);
            let mut src: SOCKADDR_IN6 = unsafe { zeroed() };
            src.sin6_family = AF_INET6;
            let mut dst: SOCKADDR_IN6 = unsafe { zeroed() };
            dst.sin6_family = AF_INET6;
            dst.sin6_addr.u.Byte = addr6.octets();
            let mut reply_buf = vec![0u8; size_of::<ICMPV6_ECHO_REPLY_LH>() + payload.len() + 32];
            // SAFETY: All pointers and buffer lengths are valid for this synchronous call.
            let count = unsafe {
                Icmp6SendEcho2(
                    guard.0,
                    std::ptr::null_mut(),
                    None,
                    std::ptr::null(),
                    &src,
                    &dst,
                    payload.as_ptr().cast(),
                    payload.len() as u16,
                    std::ptr::null(),
                    reply_buf.as_mut_ptr().cast(),
                    reply_buf.len() as u32,
                    timeout_ms,
                )
            };
            if count == 0 {
                return Ok(-1);
            }
            // SAFETY: reply_buf is larger than ICMPV6_ECHO_REPLY_LH and populated by Icmp6SendEcho2.
            let reply = unsafe { std::ptr::read_unaligned(reply_buf.as_ptr().cast::<ICMPV6_ECHO_REPLY_LH>()) };
            let rtt = (reply.Status == IP_SUCCESS)
                .then(|| i32::try_from(reply.RoundTripTime).unwrap_or(i32::MAX).max(1))
                .unwrap_or(-1);
            Ok(rtt)
        }
    }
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
    let sent_at = Instant::now();
    sock.send(&req).await.map_err(|_| ())?;

    let wait_reply = async {
        let mut rx = [0u8; 128];
        'recv: loop {
            let len = sock.recv(&mut rx).await.map_err(|_| ())?;
            if parse_icmp_echo_reply(is_v6, &rx[..len], seq, &ICMP_ECHO_MAGIC) {
                break 'recv Ok(elapsed_ms(sent_at));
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

    let sent_at = Instant::now();
    let Ok(Ok(output)) = tokio::time::timeout(PING_SUBPROCESS_TIMEOUT, cmd.output()).await else {
        return -1;
    };
    if !output.status.success() {
        return -1;
    }
    let text = String::from_utf8_lossy(&output.stdout);
    parse_ping_output(&text).unwrap_or_else(|| elapsed_ms(sent_at))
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
    let args: &[&str] = match ip.is_ipv4() {
        true => &["-n", "-c", "1", "-W", "1000", ip_text],
        false => &["-n", "-c", "1", ip_text],
    };
    cmd.args(args);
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
