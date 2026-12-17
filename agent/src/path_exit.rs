//! Terminal-only ICMP and download measurements for explicitly configured targets.

use crate::{
    path_probe::{valid_id, Reply, TargetCapability, MAX_DOWNLOAD_BYTES},
    transport::*,
};
use std::{collections::BTreeMap, net::Ipv6Addr};

use anyhow::{ensure, Result};
use serde::de::{Deserializer, MapAccess, Visitor};
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncRead, BufReader};

const MAX_TARGETS: usize = 12;
const MAX_URL_BYTES: usize = 2 * 1024;
const READ_BUFFER_BYTES: usize = 8 * 1024;
const MIN_DOWNLOAD_BYTES: u32 = 64 * 1024;
const MAX_RESPONSE_HEADER: usize = 16 * 1024;
const MAX_CHUNK_LINE: usize = 256;
const MAX_CHUNK_FRAMING: usize = 128 * 1024;
const LOCATE_TIMEOUT: Duration = Duration::from_secs(2);
const CONNECT_TIMEOUT: Duration = Duration::from_millis(900);
const LATENCY_TIMEOUT: Duration = Duration::from_secs(3);
const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(12);
const CLOUDFLARE_DOWNLOAD: &str = "https://speed.cloudflare.com/__down?bytes=2097152";

#[derive(Debug, Default)]
pub(crate) struct ExitTargets(BTreeMap<String, LocalTarget>);

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "snake_case")]
struct LocalTarget {
    #[serde(rename = "host", deserialize_with = "parse_host")]
    addr: String,
    #[serde(default, rename = "download_url", deserialize_with = "parse_download")]
    download: Option<DownloadUrl>,
}

fn parse_host<'de, D: Deserializer<'de>>(input: D) -> Result<String, D::Error> {
    let host = String::deserialize(input)?;
    checked_host(&host).ok_or_else(|| serde::de::Error::custom("invalid path target host"))
}

fn parse_download<'de, D: Deserializer<'de>>(input: D) -> Result<Option<DownloadUrl>, D::Error> {
    Option::<String>::deserialize(input)?
        .map(|url| DownloadUrl::parse(&url))
        .transpose()
        .map_err(|_| serde::de::Error::custom("invalid path target download URL"))
}

impl<'de> Deserialize<'de> for ExitTargets {
    fn deserialize<D>(input: D) -> std::result::Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        struct Targets;
        impl<'de> Visitor<'de> for Targets {
            type Value = ExitTargets;

            fn expecting(&self, format: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                format.write_str("an object containing named path targets")
            }

            fn visit_map<M>(self, mut map: M) -> std::result::Result<Self::Value, M::Error>
            where
                M: MapAccess<'de>,
            {
                use serde::de::Error as _;
                let mut targets = BTreeMap::new();
                while let Some(id) = map.next_key::<String>()? {
                    if targets.len() >= MAX_TARGETS {
                        return Err(M::Error::custom("too many path targets"));
                    }
                    if !valid_id(&id) || matches!(id.as_str(), "google" | "cloudflare") {
                        return Err(M::Error::custom("invalid or reserved path target alias"));
                    }
                    if targets.contains_key(&id) {
                        return Err(M::Error::custom("duplicate path target alias"));
                    }
                    targets.insert(id, map.next_value()?);
                }
                Ok(ExitTargets(targets))
            }
        }
        input.deserialize_map(Targets)
    }
}

impl ExitTargets {
    pub(crate) fn capabilities(&self) -> Vec<TargetCapability> {
        let mut available = vec![
            TargetCapability { id: "google".into(), download: false },
            TargetCapability { id: "cloudflare".into(), download: true },
        ];
        for (id, target) in &self.0 {
            available.push(TargetCapability { id: id.clone(), download: target.download.is_some() });
        }
        available
    }

    pub(crate) async fn run(&self, target: &str, mode: &str, output: &mut Reply<'_>) -> Result<()> {
        match mode {
            "latency" => {
                let host = match target {
                    "google" => "8.8.8.8",
                    "cloudflare" => "1.1.1.1",
                    alias => self.0.get(alias).map(|target| target.addr.as_str()).ok_or(ExitError::Target)?,
                };
                let timed = tokio::time::timeout(LATENCY_TIMEOUT, latency(host)).await;
                let rtt_us = timed.map_err(|_| ExitError::Timeout)??;
                output.latency(rtt_us).await?;
            }
            "download" => {
                let preset;
                let url = match target {
                    "cloudflare" => {
                        preset = DownloadUrl::parse(CLOUDFLARE_DOWNLOAD)?;
                        &preset
                    }
                    alias => self
                        .0
                        .get(alias)
                        .and_then(|target| target.download.as_ref())
                        .ok_or(ExitError::Target)?,
                };
                let timed = tokio::time::timeout(DOWNLOAD_TIMEOUT, sample_download(url, output)).await;
                timed.map_err(|_| ExitError::Timeout)??;
            }
            _ => return Err(ExitError::Target.into()),
        }
        anyhow::Ok(())
    }
}

#[derive(Debug, Clone, Copy)]
enum ExitError {
    Target,
    Resolution,
    Connect,
    Tls,
    Response,
    Incomplete,
    Timeout,
}

impl std::fmt::Display for ExitError {
    fn fmt(&self, display: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        display.write_str(match self {
            Self::Target => "unavailable exit target or measurement mode",
            Self::Resolution => "exit target has no usable public address",
            Self::Connect => "exit target connection failed",
            Self::Tls => "exit target TLS verification failed",
            Self::Response => "exit target response is invalid",
            Self::Incomplete => "exit target measurement is incomplete",
            Self::Timeout => "exit target measurement timed out",
        })
    }
}

impl std::error::Error for ExitError {}

// Validate and render the request once per configured target. Numeric
// addresses are intentionally resolved and checked again on each sample.
#[derive(Debug, Clone)]
struct DownloadUrl {
    endpoint: (String, u16),
    request: String,
}

impl DownloadUrl {
    fn parse(raw: &str) -> Result<Self, ExitError> {
        if raw.len() > MAX_URL_BYTES
            || !raw.bytes().all(|byte| byte.is_ascii_graphic() && !matches!(byte, b'#' | b'\\'))
        {
            return Err(ExitError::Target);
        }
        let origin = raw.strip_prefix("https://").ok_or(ExitError::Target)?;
        let i = origin.find(['/', '?']).unwrap_or(origin.len());
        let (authority, path) = origin.split_at(i);
        let (address, suffix) = match authority.strip_prefix('[') {
            Some(inner) => {
                let (address, suffix) = inner.split_once(']').ok_or(ExitError::Target)?;
                address.parse::<Ipv6Addr>().map_err(|_| ExitError::Target)?;
                (address, suffix)
            }
            None => authority.split_at(authority.find(':').unwrap_or(authority.len())),
        };
        let host = checked_host(address).ok_or(ExitError::Target)?;
        let port = match suffix {
            "" => 443,
            text => text
                .strip_prefix(':')
                .filter(|value| value.bytes().all(|c| c.is_ascii_digit()))
                .and_then(|value| value.parse::<u16>().ok())
                .filter(|&n| n > 0)
                .ok_or(ExitError::Target)?,
        };
        let host_header = crate::transport::authority(&host, port, true);
        let path = if path.starts_with('/') { path.to_owned() } else { format!("/{path}") };
        let last_byte = MAX_DOWNLOAD_BYTES - 1;
        let request = format!(
            "GET {path} HTTP/1.1\r\nHost: {host_header}\r\n\
             User-Agent: RustProbe path measurement\r\nAccept-Encoding: identity\r\n\
             Cache-Control: no-cache\r\nRange: bytes=0-{last_byte}\r\nConnection: close\r\n\r\n"
        );
        Ok(Self { endpoint: (host, port), request })
    }
}

fn checked_host(raw: &str) -> Option<String> {
    if let Ok(ip) = raw.parse::<IpAddr>() {
        return public_ip(ip).then(|| ip.to_string());
    }
    let name = raw.strip_suffix('.').unwrap_or(raw);
    let valid_label = |label: &str| {
        (1..=63).contains(&label.len())
            && !label.starts_with('-')
            && !label.ends_with('-')
            && label.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
    };
    let valid = name.len() <= 253
        && name.contains('.')
        && name.bytes().any(|byte| byte.is_ascii_alphabetic())
        && name.split('.').all(valid_label);
    let suffix = name.rsplit('.').next()?;
    let local = suffix.eq_ignore_ascii_case("localhost") || suffix.eq_ignore_ascii_case("local");
    (valid && !local).then(|| name.to_ascii_lowercase())
}

pub(crate) fn public_ip(ip: IpAddr) -> bool {
    net_policy::is_public(ip.to_canonical())
}

async fn public_addresses(host: &str, port: u16) -> Result<Vec<SocketAddr>, ExitError> {
    if let Ok(ip) = host.parse::<IpAddr>() {
        return public_ip(ip).then(|| vec![SocketAddr::new(ip, port)]).ok_or(ExitError::Resolution);
    }
    // Resolve the absolute name, then give the connector a numeric address so
    // there is no second DNS query after the address checks.
    let name = format!("{host}.");
    let lookup = tokio::time::timeout(LOCATE_TIMEOUT, tokio::net::lookup_host((name.as_str(), port))).await;
    let resolved = lookup.map_err(|_| ExitError::Timeout)?.map_err(|_| ExitError::Resolution)?;
    let mut addresses = Vec::with_capacity(4);
    for address in resolved.filter(|address| public_ip(address.ip()) && address.port() == port) {
        if !addresses.contains(&address) {
            addresses.push(address);
            if addresses.len() == 4 {
                return Ok(addresses);
            }
        }
    }
    if addresses.is_empty() {
        return Err(ExitError::Resolution);
    }
    Ok(addresses)
}

async fn latency(host: &str) -> Result<u64, ExitError> {
    for address in public_addresses(host, 0).await? {
        if let Some(rtt) = crate::probe::icmp_ping(&address.ip().to_string(), false).await {
            if let Ok(ms) = u64::try_from(rtt) {
                return Ok(ms * 1000);
            }
        }
    }
    Err(ExitError::Incomplete)
}

async fn connect_target(addresses: Vec<SocketAddr>) -> Result<TcpStream, ExitError> {
    for address in addresses {
        if let Ok(Ok(stream)) = tokio::time::timeout(CONNECT_TIMEOUT, TcpStream::connect(address)).await {
            return Ok(stream);
        }
    }
    Err(ExitError::Connect)
}

async fn sample_download(url: &DownloadUrl, output: &mut Reply<'_>) -> Result<()> {
    let (host, port) = &url.endpoint;
    let addresses = public_addresses(host, *port).await?;
    let server_name = ServerName::try_from(host.clone()).map_err(|_| ExitError::Target)?;
    let connector = TlsConnector::from(crate::cli::shared_tls_config());
    let stream = connect_target(addresses).await?;
    let mut stream = connector.connect(server_name, stream).await.map_err(|_| ExitError::Tls)?;
    stream.write_all(url.request.as_bytes()).await.map_err(|_| ExitError::Connect)?;
    let mut body = Body::read_headers(stream).await?;
    ensure!(body.remaining >= MIN_DOWNLOAD_BYTES, ExitError::Incomplete);
    output.download(body.remaining).await?;
    while body.remaining != 0 {
        let count = body.next().await?;
        output.sample(count).await?;
    }
    anyhow::Ok(())
}

struct Body<S> {
    input: BufReader<S>,
    remaining: u32,
    chunked: bool,
    chunk_remaining: u64,
    chunk_crlf_pending: bool,
    chunk_framing_left: usize,
    chunk_line: Vec<u8>,
    discard: [u8; READ_BUFFER_BYTES],
}

async fn read_line(
    input: &mut (impl AsyncBufRead + Unpin),
    limit: usize,
    line: &mut Vec<u8>,
) -> Result<(), ExitError> {
    line.clear();
    let bytes = input.take(limit as u64).read_until(b'\n', line).await.map_err(|_| ExitError::Response)?;
    if bytes < 2 || !line.ends_with(b"\r\n") {
        return Err(ExitError::Response);
    }
    line.truncate(bytes - 2);
    Result::Ok(())
}

impl<S: AsyncRead + Unpin> Body<S> {
    async fn read_headers(stream: S) -> Result<Self, ExitError> {
        let mut input = BufReader::with_capacity(READ_BUFFER_BYTES, stream);
        let mut line = Vec::new();
        read_line(&mut input, MAX_RESPONSE_HEADER, &mut line).await?;
        if !(line.starts_with(b"HTTP/1.0 ") || line.starts_with(b"HTTP/1.1 "))
            || !matches!(crate::probe::parse_http_status(&line), Some(200 | 206))
        {
            return Err(ExitError::Response);
        }
        let mut room = MAX_RESPONSE_HEADER - line.len() - 2;
        let mut length = None;
        let mut chunked = false;
        'headers: loop {
            read_line(&mut input, room, &mut line).await?;
            if line.is_empty() {
                break 'headers;
            }
            room -= line.len() + 2;
            let text = std::str::from_utf8(&line).map_err(|_| ExitError::Response)?;
            let (name, value) = text.split_once(':').ok_or(ExitError::Response)?;
            let valid_name = !name.is_empty()
                && name.bytes().all(|b| b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_\x60|~".contains(&b));
            if !valid_name {
                return Err(ExitError::Response);
            }
            let value = value.trim_matches([' ', '\t']);
            if name.eq_ignore_ascii_case("content-length") {
                if length.is_some() || value.is_empty() || !value.bytes().all(|byte| byte.is_ascii_digit()) {
                    return Err(ExitError::Response);
                }
                length = Some(value.parse::<u64>().map_err(|_| ExitError::Response)?);
            } else if name.eq_ignore_ascii_case("transfer-encoding") {
                if chunked || !value.eq_ignore_ascii_case("chunked") {
                    return Err(ExitError::Response);
                }
                chunked = true;
            } else if name.eq_ignore_ascii_case("content-encoding") && !value.eq_ignore_ascii_case("identity")
            {
                return Err(ExitError::Response);
            }
        }
        if chunked && length.is_some() || length == Some(0) {
            return Err(ExitError::Response);
        }
        let limit = u64::from(MAX_DOWNLOAD_BYTES);
        let remaining = length.unwrap_or(limit).min(limit) as u32;
        let body = Body {
            input,
            remaining,
            chunked,
            chunk_remaining: 0,
            chunk_crlf_pending: false,
            chunk_framing_left: MAX_CHUNK_FRAMING,
            chunk_line: Vec::new(),
            discard: [0; READ_BUFFER_BYTES],
        };
        Ok(body)
    }

    async fn next(&mut self) -> Result<usize, ExitError> {
        if self.chunked && self.chunk_remaining == 0 {
            if self.chunk_crlf_pending {
                self.chunk_framing_left =
                    self.chunk_framing_left.checked_sub(2).ok_or(ExitError::Response)?;
                let mut crlf = [0; 2];
                self.input.read_exact(&mut crlf).await.map_err(|_| ExitError::Incomplete)?;
                if &crlf != b"\r\n" {
                    return Err(ExitError::Response);
                }
            }
            let limit = self.chunk_framing_left.min(MAX_CHUNK_LINE);
            read_line(&mut self.input, limit, &mut self.chunk_line).await?;
            self.chunk_framing_left -= self.chunk_line.len() + 2;
            let size = self.chunk_line.split(|byte| *byte == b';').next().ok_or(ExitError::Response)?;
            if size.is_empty() || size.len() > 16 || !size.iter().all(u8::is_ascii_hexdigit) {
                return Err(ExitError::Response);
            }
            let size = std::str::from_utf8(size).map_err(|_| ExitError::Response)?;
            self.chunk_remaining = u64::from_str_radix(size, 16).map_err(|_| ExitError::Response)?;
            if self.chunk_remaining == 0 {
                return Err(ExitError::Incomplete);
            }
            self.chunk_crlf_pending = true;
        }
        let mut count = (self.remaining as usize).min(self.discard.len());
        if self.chunked {
            count = (count as u64).min(self.chunk_remaining) as usize;
        }
        let read = self.input.read(&mut self.discard[..count]).await.map_err(|_| ExitError::Incomplete)?;
        if read == 0 {
            return Err(ExitError::Incomplete);
        }
        self.remaining -= read as u32;
        if self.chunked {
            self.chunk_remaining -= read as u64;
        }
        Ok(read)
    }
}

scenarios! {
    shared {
        async fn chunked(data: &str) -> Body<std::io::Cursor<Vec<u8>>> {
            let bytes = format!("HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n{data}");
            Body::read_headers(std::io::Cursor::new(bytes.into_bytes())).await.expect("valid fixture headers")
        }
    }
    @check {
        configuration_accepts_only_named_local_targets_and_advertises_modes {
            let local: ExitTargets = serde_json::from_str(
                r#"{
            "first_site": {"host":"WWW.Example.com.", "download_url":"https://cdn.example.com/file?a=b"},
            "second-1": {"host":"2001:4860:4860::8888"}
        }"#,
            )?;
            let capabilities: Vec<_> =
                local.capabilities().into_iter().map(|cap| (cap.id, cap.download)).collect();
            let expected = [
                ("google".to_owned(), false),
                ("cloudflare".to_owned(), true),
                ("first_site".to_owned(), true),
                ("second-1".to_owned(), false),
            ];
            assert_eq!(capabilities, expected);
            assert_eq!(local.0["first_site"].addr, "www.example.com");
            assert!(serde_json::from_str::<ExitTargets>("{}").is_ok());
            let null_doc = "null";
            for malformed in [
                null_doc,
                "{} []",
                r#"{"Custom":{"host":"example.com"}}"#,
                r#"{"google":{"host":"example.com"}}"#,
                r#"{"one":{"host":"example.com"},"one":{"host":"example.com"}}"#,
                r#"{"one":{"host":"example.com","extra":"secret-configuration"}}"#,
                r#"{"one":{"host":"127.0.0.1"}}"#,
            ] {
                assert!(serde_json::from_str::<ExitTargets>(malformed).is_err());
            }
            let mut too_many = serde_json::Map::new();
            for index in 0..13 {
                too_many.insert(format!("custom_{index}"), serde_json::json!({"host":"example.com"}));
            }
            assert!(serde_json::from_value::<ExitTargets>(serde_json::Value::Object(too_many)).is_err());
        }

        strict_https_target_rejects_unusable_or_ambiguous_addresses {
            let url = DownloadUrl::parse("https://[2606:4700:4700::1111]:8443?bytes=2048").unwrap();
            assert_eq!(url.endpoint.0, "2606:4700:4700::1111");
            let mut lines = url.request.split("\r\n");
            assert_eq!(lines.next(), Some("GET /?bytes=2048 HTTP/1.1"));
            assert_eq!(lines.next(), Some("Host: [2606:4700:4700::1111]:8443"));
            assert_eq!(url.endpoint.1, 8443);
            assert!(lines.any(|row| row == "Range: bytes=0-2097151"));
            assert!(url.request.ends_with("\r\n\r\n"));
            for url in [
                "http://example.com/",
                "https://internal/",
                "https://example.com@localhost/",
                "https://a.local/",
                "https://a.localhost/",
                "https://example.com/file#secret",
                "https://10.0.0.1/file",
                "https://100.64.0.1/",
                "https://[fd00::1]/",
                "https://[::ffff:127.0.0.1]/",
                "https://[2002:7f00:1::]/",
                "https://[2001:db8::1]/",
                "https://[2606:4700::1111%eth0]/",
                "https://0177.0000.0000.0001/",
                "https://example.com:0/",
                "https://example.com:65537/",
                "https://example.com\\ignored/",
                "https://example.com/\r\n",
            ] {
                assert!(DownloadUrl::parse(url).is_err(), "{url:?}");
            }
        }
    }

    @task {
        direct_address_resolution_returns_only_vetted_numeric_addresses {
            for ip in ["127.0.0.1", "169.254.169.254", "::1", "192.168.17.8", "192.0.2.42", "2001:20::1"] {
                assert!(public_addresses(ip, 443).await.is_err());
            }
            assert_eq!(public_addresses("8.8.8.8", 443).await.unwrap(), ["8.8.8.8:443".parse().unwrap()]);
            assert_eq!(public_addresses("192.0.192.1", 443).await.unwrap(), ["192.0.192.1:443".parse().unwrap()]);
        }

        download_requires_http_success_and_unambiguous_bounded_framing {
            let response = b"HTTP/1.1 200 OK\r\nContent-Length: 7\r\n\r\nfixture extra";
            let mut body = Body::read_headers(&response[..]).await.unwrap();
            assert_eq!(body.remaining, 7);
            assert_eq!(body.next().await.unwrap(), 7);
            assert_eq!(body.remaining, 0);

            let response = b"HTTP/1.1 206 Partial Content\r\nContent-Length: 2097153\r\n\r\n";
            let body = Body::read_headers(&response[..]).await.unwrap();
            assert_eq!(body.remaining, MAX_DOWNLOAD_BYTES);

            for response in [
                b"HTTP/1.1 302 Found\r\nLocation: https://example.com/\r\n\r\n".as_slice(),
                b"HTTP/1.1 200 OK\r\nContent-Length: 1\r\nContent-Length: 1\r\n\r\n",
                b"HTTP/1.1 200 OK\r\nContent-Length: 1\r\nTransfer-Encoding: chunked\r\n\r\n",
                b"HTTP/1.1 200 OK\r\nContent-Encoding: gzip\r\n\r\n",
                b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n",
            ] {
                assert!(Body::read_headers(response).await.is_err());
            }

            let oversized = format!("HTTP/1.1 200 OK\r\nX-Large: {}\r\n\r\n", "a".repeat(MAX_RESPONSE_HEADER));
            assert!(Body::read_headers(oversized.as_bytes()).await.is_err());
        }

        chunked_body_counts_payload_and_reports_short_and_malformed_samples {
            let mut body = chunked("3;foo=bar\r\none\r\n4\r\ntwo!\r\n0\r\n\r\n").await;
            assert_eq!(body.remaining, MAX_DOWNLOAD_BYTES);
            assert_eq!(body.next().await.unwrap(), 3);
            assert_eq!(body.next().await.unwrap(), 4);
            assert!(matches!(body.next().await, Err(ExitError::Incomplete)));
            assert_eq!(body.remaining, MAX_DOWNLOAD_BYTES - 7);

            let mut body = chunked("3\r\none\r\n").await;
            body.chunk_framing_left = 2;
            assert!(matches!(body.next().await, Err(ExitError::Response)));

            let mut body = chunked("3\r\noneXX4\r\ntwo!").await;
            assert_eq!(body.next().await.unwrap(), 3);
            assert!(matches!(body.next().await, Err(ExitError::Response)));

            let response = b"HTTP/1.1 200 OK\r\nContent-Length: 8\r\n\r\nshort";
            let mut body = Body::read_headers(&response[..]).await.unwrap();
            assert_eq!(body.next().await.unwrap(), 5);
            assert!(matches!(body.next().await, Err(ExitError::Incomplete)));
        }
    }
}
