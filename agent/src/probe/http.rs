//! HTTP/HTTPS endpoint probe with status code, chunked-aware keyword matching,
//! and TLS leaf expiry + certificate chain completeness reporting.

use crate::transport::*;
use std::{borrow::Cow, time::Instant};
use tokio::io::{AsyncRead, AsyncWrite};

use super::x509::{cert_remaining_days, peer_chain_complete};
use super::{elapsed_ms, endpoints, PingResult, PingTask, MAX_PROBE_ADDRS};

const DNS_TIMEOUT: Duration = Duration::from_secs(3);
const ATTEMPT_TIMEOUT: Duration = Duration::from_secs(5);
const HEADER_LIMIT: usize = 8 * 1024;
const BODY_LIMIT: usize = 16 * 1024;

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(default, rename_all = "snake_case")]
pub struct Expectations {
    pub expect_code: i32,
    pub expect_keyword: String,
}

pub(super) struct TargetUrl<'a> {
    pub tls: bool,
    pub host: &'a str,
    pub host_header: Cow<'a, str>,
    pub port: u16,
    pub path: Cow<'a, str>,
}

pub(super) fn parse_target_url(raw: &str) -> Option<TargetUrl<'_>> {
    let input = raw.trim();
    let (scheme, suffix) = input.split_once("://")?;
    let schemes = [("http", false), ("https", true)];
    let tls = schemes.into_iter().find_map(|(name, secure)| scheme.eq_ignore_ascii_case(name).then_some(secure))?;
    let clean = suffix.split('#').next()?;
    let (authority, tail) = clean.split_at(clean.find(['/', '?']).unwrap_or(clean.len()));
    let rejected = authority.contains('@') || suffix.bytes().any(|b| b.is_ascii_control() || b.is_ascii_whitespace());
    (!rejected).then_some(())?;

    let (host, literal, port_text) = match authority.strip_prefix('[') {
        Some(bracket) => {
            let (ip, rest) = bracket.split_once(']')?;
            let addr = authority.strip_suffix(rest)?;
            let port = match rest {
                "" => None,
                text => Some(text.strip_prefix(':')?),
            };
            (ip, addr, port)
        }
        None => match authority.rsplit_once(':') {
            Some((name, port)) => (name, name, Some(port)),
            None => (authority, authority, None),
        },
    };
    let default = if tls { 443 } else { 80 };
    let port = port_text.map(str::parse::<u16>).transpose().ok()?.unwrap_or(default);
    let path = match tail.as_bytes().first() {
        Some(b'?') => Cow::Owned(format!("/{tail}")),
        Some(_) => Cow::Borrowed(tail),
        None => Cow::Borrowed("/"),
    };
    let host_header = match port == default {
        true => Cow::Borrowed(literal),
        false => Cow::Owned(format!("{literal}:{port}")),
    };
    (!host.is_empty() && port != 0).then_some(TargetUrl { tls, host, host_header, port, path })
}

pub(super) struct Request<'a> {
    remote: (&'a str, u16),
    secure: bool,
    bytes: String,
}

impl<'a> Request<'a> {
    pub(super) fn compile(target: &'a str) -> Option<Self> {
        let url = parse_target_url(target)?;
        let bytes = format!(
            "GET {} HTTP/1.1\r\nHost: {}\r\nUser-Agent: RustProbe/5.9\r\nAccept: */*\r\nConnection: close\r\n\r\n",
            url.path, url.host_header
        );
        Some(Self { remote: (url.host, url.port), secure: url.tls, bytes })
    }

    pub(super) async fn run(&self, job: &PingTask, private: bool, tls: &ClientTls) -> Option<PingResult> {
        let resolved = endpoints(self.remote, private, DNS_TIMEOUT).await?;
        let mut fallback = job.result(-1);
        for addr in resolved.take(MAX_PROBE_ADDRS) {
            let attempt = self.attempt(addr, job, tls);
            if let Ok(Some(sample)) = tokio::time::timeout(ATTEMPT_TIMEOUT, attempt).await {
                if sample.status_code.is_some() || sample.cert_days.is_some() || sample.latency_ms >= 0 {
                    return Some(sample);
                }
                if sample.chain_ok.is_some() || fallback.chain_ok.is_none() {
                    fallback = sample;
                }
            }
        }
        Some(fallback)
    }

    async fn attempt(&self, endpoint: SocketAddr, job: &PingTask, config: &ClientTls) -> Option<PingResult> {
        let start = Instant::now();
        let socket = TcpStream::connect(endpoint).await.ok()?;
        let mut result = job.result(-1);
        let check = &job.http;
        let request = self.bytes.as_bytes();
        let measured = match self.secure {
            true => {
                let name = ServerName::try_from(self.remote.0.to_owned()).ok()?;
                let connector = TlsConnector::from(config.clone());
                match connector.connect(name, socket).await {
                    Ok(session) => {
                        let peers = session.get_ref().1.peer_certificates();
                        let leaf = peers.and_then(|list| list.first());
                        result.cert_days = leaf.and_then(|cert| cert_remaining_days(cert.as_ref()));
                        result.chain_ok = Some(peers.is_some_and(peer_chain_complete));
                        check.exchange(session, request, start, &mut result.status_code).await
                    }
                    Err(err) => {
                        result.chain_ok = is_cert_validation_failure(&err).then_some(false);
                        None
                    }
                }
            }
            false => check.exchange(socket, request, start, &mut result.status_code).await,
        };
        result.latency_ms = measured.unwrap_or(-1);
        Some(result)
    }
}

fn is_cert_validation_failure(err: &std::io::Error) -> bool {
    err.get_ref().and_then(|inner| inner.downcast_ref::<rustls::Error>()).is_some_and(|tls| {
        matches!(tls, rustls::Error::InvalidCertificate(_) | rustls::Error::NoCertificatesPresented)
    })
}

impl Expectations {
    // Preserve the TLS diagnostics and parsed status even if the body is
    // missing, truncated or does not contain the requested keyword.
    async fn exchange<S>(&self, mut io: S, req: &[u8], start: Instant, obs: &mut Option<u16>) -> Option<i32>
    where
        S: AsyncRead + AsyncWrite + Unpin,
    {
        io.write_all(req).await.ok()?;
        io.flush().await.ok()?;
        let mut raw = Vec::with_capacity(2048);
        let mut block = [0; 2048];
        let split = loop {
            let size = io.read(&mut block).await.ok()?;
            if size == 0 {
                break raw.len();
            }
            let offset = raw.len().saturating_sub(3);
            raw.extend_from_slice(&block[..size]);
            if let Some(end) = locate_header_boundary(&raw[offset..]) {
                break offset + end;
            }
            (raw.len() < HEADER_LIMIT).then_some(())?;
        };

        let latency = elapsed_ms(start);
        let status = parse_http_status(&raw[..split])?;
        *obs = Some(status);
        let valid = match self.expect_code {
            1.. => self.expect_code == i32::from(status),
            _ => (200..400).contains(&status),
        };
        let keyword = self.expect_keyword.as_bytes();
        if !keyword.is_empty() {
            let chunked = has_chunked_transfer(&raw[..split]);
            // The first body bytes may already be in the header buffer.
            while !body_contains_keyword(&raw[split..], keyword, chunked) {
                let remaining = BODY_LIMIT.saturating_sub(raw.len() - split);
                let limit = block.len().min(remaining);
                (limit > 0).then_some(())?;
                let size = io.read(&mut block[..limit]).await.ok()?;
                (size > 0).then_some(())?;
                raw.extend_from_slice(&block[..size]);
            }
        }
        valid.then_some(latency)
    }
}

fn locate_header_boundary(buf: &[u8]) -> Option<usize> {
    buf.windows(4)
        .position(|w| w == b"\r\n\r\n")
        .map(|i| i + 4)
        .or_else(|| buf.windows(2).position(|w| w == b"\n\n").map(|i| i + 2))
}

pub fn parse_http_status(header_bytes: &[u8]) -> Option<u16> {
    let line = header_bytes.split(|c| matches!(c, b'\r' | b'\n')).next()?;
    let text = std::str::from_utf8(line).ok()?;
    let mut words = text.starts_with("HTTP/").then(|| text.split_ascii_whitespace())?;
    let token = words.nth(1)?;
    let digits = token.len() == 3 && token.bytes().all(|c| c.is_ascii_digit());
    token.parse().ok().filter(|code| digits && (100..=599).contains(code))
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
    needle.is_empty() || has_subslice(body, needle) || (chunked && has_subslice(&unchunk_prefix(body), needle))
}

fn has_subslice(hay: &[u8], needle: &[u8]) -> bool {
    !needle.is_empty() && hay.len() >= needle.len() && hay.windows(needle.len()).any(|w| w == needle)
}

fn unchunk_prefix(mut rem: &[u8]) -> Vec<u8> {
    let mut decoded = Vec::with_capacity(rem.len());
    'chunks: while !rem.is_empty() {
        let Some(crlf) = rem.windows(2).position(|w| w == b"\r\n") else { break 'chunks };
        let hex_len = std::str::from_utf8(&rem[..crlf]).unwrap_or("").split(';').next().unwrap_or("").trim();
        let Ok(size) = usize::from_str_radix(hex_len, 16) else { break 'chunks };
        if size == 0 {
            break 'chunks;
        }
        let body_off = crlf + 2;
        let avail = rem.len().saturating_sub(body_off);
        let take = size.min(avail);
        if let Some(chunk) = rem.get(body_off..body_off + take) {
            decoded.extend_from_slice(chunk);
        }
        if avail < size + 2 {
            break 'chunks;
        }
        rem = &rem[body_off + size + 2..];
    }
    decoded
}
