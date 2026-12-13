//! HTTP/HTTPS endpoint probe with status code, chunked-aware keyword matching,
//! and TLS leaf expiry + certificate chain completeness reporting.

use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use std::time::{Duration, Instant};

use rustls::pki_types::ServerName;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio_rustls::TlsConnector;

use crate::collect;

use super::x509::{cert_remaining_days, peer_chain_complete};
use super::{PingResult, PingTask, MAX_PING_ADDRS};

const DNS_TIMEOUT: Duration = Duration::from_secs(3);
const ATTEMPT_TIMEOUT: Duration = Duration::from_secs(5);
const HEADER_LIMIT: usize = 8 * 1024;
const BODY_LIMIT: usize = 16 * 1024;

#[derive(Debug, PartialEq, Eq)]
pub(super) struct TargetUrl {
    pub tls: bool,
    pub host: String,
    pub host_header: String,
    pub port: u16,
    pub path: String,
}

pub(super) fn parse_target_url(raw: &str) -> Option<TargetUrl> {
    let s = raw.trim();
    if s.bytes().any(|b| b.is_ascii_control() || b.is_ascii_whitespace()) {
        return None;
    }
    let (scheme, after_scheme) = s.split_once("://")?;
    let tls = if scheme.eq_ignore_ascii_case("https") {
        true
    } else if scheme.eq_ignore_ascii_case("http") {
        false
    } else {
        return None;
    };
    let clean = after_scheme.split('#').next().unwrap_or(after_scheme);
    let (authority, path) = match clean.find(['/', '?']) {
        Some(pos) => {
            let rest = &clean[pos..];
            let req_path = if rest.starts_with('/') { rest.to_string() } else { format!("/{rest}") };
            (&clean[..pos], req_path)
        }
        None => (clean, "/".to_string()),
    };
    if authority.is_empty() || authority.contains('@') {
        return None;
    }

    let std_port = if tls { 443 } else { 80 };
    let (host, port, host_header) = if let Some(v6_tail) = authority.strip_prefix('[') {
        let (addr, tail) = v6_tail.split_once(']')?;
        if addr.is_empty() {
            return None;
        }
        let port = match tail.strip_prefix(':') {
            Some(p) => p.parse::<u16>().ok().filter(|&n| n > 0)?,
            None if tail.is_empty() => std_port,
            None => return None,
        };
        let hdr = if port == std_port { format!("[{addr}]") } else { format!("[{addr}]:{port}") };
        (addr.to_string(), port, hdr)
    } else if let Some((h, p)) = authority.rsplit_once(':') {
        if h.is_empty() {
            return None;
        }
        let port = p.parse::<u16>().ok().filter(|&n| n > 0)?;
        let hdr = if port == std_port { h.to_string() } else { format!("{h}:{port}") };
        (h.to_string(), port, hdr)
    } else {
        (authority.to_string(), std_port, authority.to_string())
    };

    Some(TargetUrl { tls, host, host_header, port, path })
}

pub(super) async fn run_http_probe(
    task: &PingTask,
    allow_private: bool,
    tls_cfg: &Arc<rustls::ClientConfig>,
) -> Option<PingResult> {
    let Some(url) = parse_target_url(&task.target) else {
        return Some(PingResult::failed(task.id));
    };
    let endpoints: Vec<SocketAddr> = if let Ok(ip) = url.host.parse::<IpAddr>() {
        if !allow_private && !collect::is_public(ip) {
            return Some(PingResult::failed(task.id));
        }
        vec![SocketAddr::new(ip, url.port)]
    } else {
        let Ok(resolved) =
            tokio::time::timeout(DNS_TIMEOUT, tokio::net::lookup_host((url.host.as_str(), url.port)))
                .await
        else {
            return None;
        };
        let Ok(iter) = resolved else {
            return Some(PingResult::failed(task.id));
        };
        iter.filter(|sa| allow_private || collect::is_public(sa.ip()))
            .take(MAX_PING_ADDRS)
            .collect()
    };
    if endpoints.is_empty() {
        return Some(PingResult::failed(task.id));
    }

    let request = format!(
        "GET {} HTTP/1.1\r\nHost: {}\r\nUser-Agent: RustProbe/5.9\r\nAccept: */*\r\nConnection: close\r\n\r\n",
        url.path, url.host_header
    )
    .into_bytes();

    let mut fallback = PingResult::failed(task.id);
    for endpoint in endpoints {
        let fut = probe_endpoint(task, &url, endpoint, &request, tls_cfg);
        if let Ok(Some(outcome)) = tokio::time::timeout(ATTEMPT_TIMEOUT, fut).await {
            if outcome.latency_ms >= 0 || outcome.status_code.is_some() || outcome.cert_days.is_some() {
                return Some(outcome);
            }
            if outcome.chain_ok.is_some() || fallback.chain_ok.is_none() {
                fallback = outcome;
            }
        }
    }
    Some(fallback)
}

fn is_cert_validation_failure(err: &std::io::Error) -> bool {
    err.get_ref()
        .and_then(|inner| inner.downcast_ref::<rustls::Error>())
        .is_some_and(|tls| {
            matches!(tls, rustls::Error::InvalidCertificate(_) | rustls::Error::NoCertificatesPresented)
        })
}

async fn probe_endpoint(
    task: &PingTask,
    url: &TargetUrl,
    addr: SocketAddr,
    request: &[u8],
    tls_cfg: &Arc<rustls::ClientConfig>,
) -> Option<PingResult> {
    let t0 = Instant::now();
    let mut tcp = TcpStream::connect(addr).await.ok()?;
    if !url.tls {
        return Some(send_and_inspect(&mut tcp, request, t0, task, None, None).await);
    }
    let Ok(sni) = ServerName::try_from(url.host.clone()) else {
        return Some(PingResult::failed(task.id));
    };
    let connector = TlsConnector::from(Arc::clone(tls_cfg));
    let mut tls = match connector.connect(sni, tcp).await {
        Ok(stream) => stream,
        Err(err) => {
            let mut failed = PingResult::failed(task.id);
            if is_cert_validation_failure(&err) {
                failed.chain_ok = Some(false);
            }
            return Some(failed);
        }
    };
    let certs = tls.get_ref().1.peer_certificates();
    let cert_days = certs.and_then(|list| list.first()).and_then(|leaf| cert_remaining_days(leaf.as_ref()));
    let chain_ok = Some(certs.is_some_and(peer_chain_complete));
    Some(send_and_inspect(&mut tls, request, t0, task, cert_days, chain_ok).await)
}

async fn send_and_inspect<S: AsyncRead + AsyncWrite + Unpin>(
    io: &mut S,
    request: &[u8],
    t0: Instant,
    task: &PingTask,
    cert_days: Option<i64>,
    chain_ok: Option<bool>,
) -> PingResult {
    let make_res = |latency_ms, status_code| PingResult {
        task_id: task.id,
        latency_ms,
        jitter_ms: None,
        status_code,
        cert_days,
        chain_ok,
    };

    if io.write_all(request).await.is_err() || io.flush().await.is_err() {
        return make_res(-1, None);
    }

    let mut raw = Vec::with_capacity(2048);
    let mut scratch = [0u8; 2048];
    let split_pos = loop {
        let Ok(n) = io.read(&mut scratch).await else { return make_res(-1, None) };
        if n == 0 {
            break raw.len();
        }
        raw.extend_from_slice(&scratch[..n]);
        if let Some(end) = locate_header_boundary(&raw) {
            break end;
        }
        if raw.len() >= HEADER_LIMIT {
            return make_res(-1, None);
        }
    };

    let elapsed_ms = t0.elapsed().as_millis().min(i32::MAX as u128) as i32;
    let headers = &raw[..split_pos];
    let Some(status) = parse_http_status(headers) else {
        return make_res(-1, None);
    };

    let status_ok = if task.expect_code > 0 {
        i32::from(status) == task.expect_code
    } else {
        (200..400).contains(&status)
    };

    let mut keyword_ok = true;
    if !task.expect_keyword.is_empty() {
        let needle = task.expect_keyword.as_bytes();
        let chunked = has_chunked_transfer(headers);
        let mut body = Vec::with_capacity(raw.len().saturating_sub(split_pos).min(BODY_LIMIT));
        if split_pos < raw.len() {
            let head_body = &raw[split_pos..];
            body.extend_from_slice(&head_body[..head_body.len().min(BODY_LIMIT)]);
        }
        keyword_ok = body_contains_keyword(&body, needle, chunked);
        while !keyword_ok && body.len() < BODY_LIMIT {
            let cap = (BODY_LIMIT - body.len()).min(scratch.len());
            let Ok(n) = io.read(&mut scratch[..cap]).await else { break };
            if n == 0 {
                break;
            }
            body.extend_from_slice(&scratch[..n]);
            keyword_ok = body_contains_keyword(&body, needle, chunked);
        }
    }

    make_res(if status_ok && keyword_ok { elapsed_ms } else { -1 }, Some(status))
}

fn locate_header_boundary(buf: &[u8]) -> Option<usize> {
    buf.windows(4)
        .position(|w| w == b"\r\n\r\n")
        .map(|i| i + 4)
        .or_else(|| buf.windows(2).position(|w| w == b"\n\n").map(|i| i + 2))
}

pub fn parse_http_status(header_bytes: &[u8]) -> Option<u16> {
    let eol = header_bytes.iter().position(|&b| b == b'\r' || b == b'\n').unwrap_or(header_bytes.len());
    let first_line = std::str::from_utf8(header_bytes.get(..eol)?).ok()?;
    if !first_line.starts_with("HTTP/") {
        return None;
    }
    let code_tok = first_line.split_ascii_whitespace().nth(1)?;
    if code_tok.len() != 3 || !code_tok.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let code = code_tok.parse::<u16>().ok()?;
    (100..=599).contains(&code).then_some(code)
}

fn has_chunked_transfer(header_bytes: &[u8]) -> bool {
    let Ok(text) = std::str::from_utf8(header_bytes) else { return false };
    text.lines().skip(1).any(|row| {
        let Some((name, val)) = row.split_once(':') else { return false };
        name.trim().eq_ignore_ascii_case("transfer-encoding")
            && val.split(',').any(|tok| tok.trim().eq_ignore_ascii_case("chunked"))
    })
}

pub(super) fn body_contains_keyword(body: &[u8], needle: &[u8], chunked: bool) -> bool {
    if needle.is_empty() || has_subslice(body, needle) {
        return true;
    }
    chunked && has_subslice(&unchunk_prefix(body), needle)
}

fn has_subslice(hay: &[u8], needle: &[u8]) -> bool {
    !needle.is_empty() && hay.len() >= needle.len() && hay.windows(needle.len()).any(|w| w == needle)
}

fn unchunk_prefix(mut rem: &[u8]) -> Vec<u8> {
    let mut decoded = Vec::with_capacity(rem.len());
    while !rem.is_empty() {
        let Some(crlf) = rem.windows(2).position(|w| w == b"\r\n") else { break };
        let hex_len = std::str::from_utf8(&rem[..crlf])
            .unwrap_or("")
            .split(';')
            .next()
            .unwrap_or("")
            .trim();
        let Ok(size) = usize::from_str_radix(hex_len, 16) else { break };
        if size == 0 {
            break;
        }
        let body_off = crlf + 2;
        let avail = rem.len().saturating_sub(body_off);
        let take = size.min(avail);
        if let Some(chunk) = rem.get(body_off..body_off + take) {
            decoded.extend_from_slice(chunk);
        }
        if avail < size + 2 {
            break;
        }
        rem = &rem[body_off + size + 2..];
    }
    decoded
}
