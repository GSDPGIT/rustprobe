//! Outbound HTTPS to destinations selected outside the Hub's trust boundary.

use std::{
    io,
    net::IpAddr,
    sync::{Arc, OnceLock},
    time::Duration,
};

use reqwest::dns::{Addrs, Name, Resolve, Resolving};
use reqwest::{redirect::Policy, Client, Url};

/// RFC 3986 component encoding for query values, signatures and cookie data.
/// Escape bytes rather than Unicode scalars; hexadecimal digits must be uppercase.
pub(crate) fn percent_encode(raw: &str) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut out = String::with_capacity(raw.len());
    for byte in raw.bytes() {
        match byte {
            b'-' | b'_' | b'.' | b'~' => out.push(char::from(byte)),
            b if b.is_ascii_alphanumeric() => out.push(char::from(b)),
            _ => {
                out.push('%');
                out.push(char::from(HEX[usize::from(byte >> 4)]));
                out.push(char::from(HEX[usize::from(byte & 15)]));
            }
        }
    }
    out
}

/// Outgoing integrations may embed account data in their URLs. Keep the
/// request timeout separate from the provider's body/confirmation deadline.
pub(crate) async fn send_private(
    request: reqwest::RequestBuilder, timeout: Duration, timeout_message: impl FnOnce() -> String,
) -> anyhow::Result<reqwest::Response> {
    tokio::time::timeout(timeout, request.send())
        .await
        .map_err(|_| anyhow::Error::msg(timeout_message()))?
        .map_err(|error| error.without_url().into())
}

pub(crate) fn require_success(status: reqwest::StatusCode, context: &str) -> anyhow::Result<()> {
    status.is_success().then_some(()).ok_or_else(|| anyhow::anyhow!("{context} HTTP {}", status.as_u16()))
}

/// Bound decoded bytes as they arrive, including chunked responses.
/// HTTP status, redirects and timeouts remain endpoint policy.
pub(crate) async fn bounded_json<T: serde::de::DeserializeOwned>(
    mut response: reqwest::Response,
    limit: usize,
    overflow: &'static str,
) -> anyhow::Result<T> {
    let mut data = Vec::new();
    while let Some(chunk) = response.chunk().await? {
        if chunk.len() > limit - data.len() {
            refuse!("{overflow}");
        }
        data.extend_from_slice(&chunk);
    }
    Ok(serde_json::from_slice(&data)?)
}

pub(crate) struct PublicDns;

impl Resolve for PublicDns {
    fn resolve(&self, name: Name) -> Resolving {
        Box::pin(async move {
            let resolved = tokio::net::lookup_host((name.as_str(), 0)).await?;
            let addresses: Vec<_> = resolved.filter(|addr| public_address(addr.ip())).collect();
            if addresses.is_empty() {
                return Err(io::Error::other("destination has no public address").into());
            }
            // These are the actual connector addresses, so validation cannot
            // be invalidated by a second DNS lookup. TLS still checks the URL host.
            Ok(Box::new(addresses.into_iter()) as Addrs)
        })
    }
}

pub(crate) fn public_address(ip: IpAddr) -> bool {
    net_policy::is_public(ip.to_canonical())
}

fn normalized_host(host: &str) -> &str {
    host.trim_start_matches('[').trim_end_matches(']').trim_end_matches('.')
}

fn local_name(lower: &str) -> bool {
    matches!(lower, "" | "localhost")
        || [".localhost", ".local", ".internal"].iter().any(|suffix| lower.ends_with(suffix))
}

pub(crate) fn public_host(host: &str) -> bool {
    let host = normalized_host(host);
    if let Ok(ip) = host.parse::<IpAddr>() {
        return public_address(ip);
    }
    let lower = host.to_ascii_lowercase();
    lower.contains('.') && !local_name(&lower) && !lower.ends_with(".arpa")
}

// The relay has its own literal IP policy. Only DNS suffix handling is
// shared with user-configured destinations.
pub(crate) fn allow_redirect(from: &Url, to: &Url, hops: usize) -> Result<(), &'static str> {
    match (hops, from.scheme(), to.scheme()) {
        (10.., _, _) => Err("too many redirects"),
        (_, "https", "http") => Err("refusing https to http redirect downgrade"),
        (_, _, "http" | "https") => {
            let host = normalized_host(to.host_str().ok_or("redirect target has no host")?);
            match host.parse::<IpAddr>() {
                Ok(ip) if !crate::agent_ws::public(ip.to_canonical()) => {
                    Err("refusing redirect to non-public IP")
                }
                Err(_) if local_name(&host.to_ascii_lowercase()) => Err("refusing redirect to local host"),
                _ => Ok(()),
            }
        }
        _ => Err("unsupported redirect scheme"),
    }
}

pub(crate) fn relay_client() -> Client {
    let policy = Policy::custom(|request| {
        let chain = request.previous();
        let next = request.url();
        match allow_redirect(chain.last().unwrap_or(next), next, chain.len()) {
            Ok(()) => request.follow(),
            Err(reason) => request.error(reason),
        }
    });
    https_builder(Duration::from_secs(15)).redirect(policy).build().unwrap_or_default()
}

pub(crate) fn without_credentials(url: &Url) -> bool {
    url.username().is_empty() && url.password().is_none()
}

// Check components only. Each caller still enforces its own host and
// scheme rules (in particular the passkey loopback exception).
pub(crate) fn bare_authority(url: &Url) -> bool {
    without_credentials(url) && url.path() == "/" && url.query().is_none() && url.fragment().is_none()
}

pub(crate) fn public_https_url(raw: &str) -> Option<Url> {
    Url::parse(raw).ok().filter(|url| {
        url.scheme() == "https" && without_credentials(url) && url.host_str().is_some_and(public_host)
    })
}

pub(crate) fn https_builder(timeout: Duration) -> reqwest::ClientBuilder {
    Client::builder().timeout(timeout).https_only(true).dns_resolver(Arc::new(PublicDns))
}

fn client(
    cell: &'static OnceLock<Result<Client, reqwest::Error>>,
    timeout: Duration,
) -> anyhow::Result<&'static Client> {
    cell.get_or_init(|| {
        https_builder(timeout)
            .connect_timeout(Duration::from_secs(10))
            .no_proxy()
            .redirect(Policy::none())
            .build()
    })
    .as_ref()
    .map_err(|error| anyhow::anyhow!("outbound HTTPS client: {error}"))
}

// Callers also validate the URL with public_https_url before building a request,
// because the connector skips DNS for literal addresses.
pub(crate) fn public_client() -> anyhow::Result<&'static Client> {
    static CLIENT: OnceLock<Result<Client, reqwest::Error>> = OnceLock::new();
    client(&CLIENT, Duration::from_secs(15))
}

pub(crate) fn backup_client() -> anyhow::Result<&'static Client> {
    static CLIENT: OnceLock<Result<Client, reqwest::Error>> = OnceLock::new();
    client(&CLIENT, Duration::from_secs(600))
}

scenarios!(@group check {
    only_https_and_public_destinations_are_eligible {
        assert!(public_https_url("https://api.example.com/delivery").is_some());
        assert!(public_https_url("https://[2606:4700::1]/delivery").is_some());
        assert!(public_https_url("https://[2001:3::1]/delivery").is_some());
        assert!(public_https_url("https://192.0.0.9/delivery").is_some());
        for url in [
            "http://api.example.com/delivery",
            "https://name:password@api.example.com/delivery",
            "https://api.localhost./delivery",
            "https://127.0.0.1/delivery",
            "https://[::ffff:10.0.0.1]/delivery",
            "https://[fec0::1]/delivery",
            "https://[2d00::1]/delivery",
            "https://[3000::1]/delivery",
            "https://[3fff:1000::1]/delivery",
            "https://192.0.0.4/delivery",
        ] {
            assert!(public_https_url(url).is_none(), "{url}");
        }
    }
});
