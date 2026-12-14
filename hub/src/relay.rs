//! Signed installer delivery, GitHub proxy routing, SSRF redirect guard, and metered agent binary relay.

use std::net::IpAddr;
use std::pin::Pin;
use std::task::{Context, Poll};
use std::time::Duration;

use axum::body::{Body, Bytes};
use axum::extract::{Path, State};
use axum::http::{header, HeaderName, StatusCode};
use axum::response::{IntoResponse, Response};
use base64::Engine;
use futures_core::Stream;
use ring::signature::{UnparsedPublicKey, ED25519};
use sha2::{Digest, Sha256};
use tracing::warn;

use crate::{agent_ws, api, egress, App, Shared};

pub const AGENT_REPO: &str = "GSDPGIT/rustprobe";
pub const HUB_REPO: &str = "GSDPGIT/rustprobe";

const RELAY_CONCURRENCY: usize = 4;
const RELAY_QUEUE_WAIT: Duration = Duration::from_secs(30);
const RELAY_FETCH_BUDGET: Duration = Duration::from_secs(55);
const RELAY_TRANSFER_CAP: Duration = Duration::from_secs(180);
const MAX_AGENT_BYTES: usize = 16 << 20;

static RELAY_SEMAPHORE: tokio::sync::Semaphore =
    tokio::sync::Semaphore::const_new(RELAY_CONCURRENCY);

const AGENT_PUBKEY: [u8; 32] = [
    0x5c, 0x09, 0x70, 0x7d, 0x14, 0x8f, 0x3c, 0xe0, 0x9a, 0x90, 0xf7, 0xbb, 0x05, 0xfd, 0x2d, 0xcb,
    0xf5, 0x2c, 0x77, 0x84, 0x70, 0x55, 0xfe, 0x2f, 0x79, 0x2c, 0xfe, 0x14, 0x57, 0xeb, 0x1b, 0xa5,
];

fn env_override(keys: &[&str], default: &str) -> String {
    keys.iter()
        .find_map(|key| std::env::var(key).ok())
        .map(|val| val.trim().to_owned())
        .filter(|val| !val.is_empty())
        .unwrap_or_else(|| default.to_owned())
}

pub fn agent_repo() -> String {
    env_override(
        &[
            "RUSTPROBE_AGENT_REPO",
            "RUSTPROBE_REPO",
            "LEE_PROBE_AGENT_REPO",
            "LEE_PROBE_REPO",
        ],
        AGENT_REPO,
    )
}

pub fn hub_repo() -> String {
    env_override(
        &[
            "RUSTPROBE_HUB_REPO",
            "RUSTPROBE_REPO",
            "LEE_PROBE_HUB_REPO",
            "LEE_PROBE_REPO",
        ],
        HUB_REPO,
    )
}

pub fn proxied(app: &App, url: String) -> String {
    let valid_proxy = app
        .db
        .get("github_proxy")
        .map(|raw| raw.trim().to_owned())
        .filter(|raw| !raw.is_empty() && egress::public_https_url(raw).is_some());
    match valid_proxy {
        Some(prefix) => format!("{}/{url}", prefix.trim_end_matches('/')),
        None => url,
    }
}

pub(crate) fn allow_redirect(
    previous: &reqwest::Url,
    target: &reqwest::Url,
    hop_count: usize,
) -> Result<(), &'static str> {
    if hop_count >= 10 {
        return Err("too many redirects");
    }
    if !matches!(target.scheme(), "http" | "https") {
        return Err("unsupported redirect scheme");
    }
    if previous.scheme() == "https" && target.scheme() != "https" {
        return Err("refusing https to http redirect downgrade");
    }
    let Some(host) = target.host_str() else {
        return Err("redirect target has no host");
    };
    let clean = host
        .trim_start_matches('[')
        .trim_end_matches(']')
        .trim_end_matches('.');
    let lower = clean.to_ascii_lowercase();
    if lower.is_empty()
        || lower == "localhost"
        || lower.ends_with(".localhost")
        || lower.ends_with(".local")
        || lower.ends_with(".internal")
    {
        return Err("refusing redirect to local host");
    }
    if let Ok(ip) = clean.parse::<IpAddr>() {
        if !agent_ws::public(ip.to_canonical()) {
            return Err("refusing redirect to non-public IP");
        }
    }
    Ok(())
}

pub(crate) async fn install_script() -> Response {
    (
        [(header::CONTENT_TYPE, "text/x-shellscript")],
        include_str!("../../install.sh"),
    )
        .into_response()
}

pub(crate) async fn install_ps1() -> Response {
    (
        [(header::CONTENT_TYPE, "text/plain; charset=utf-8")],
        include_str!("../../install.ps1"),
    )
        .into_response()
}

pub(crate) async fn install_shell_signature(State(app): State<Shared>) -> Response {
    serve_installer_sig(&app, "install.sh", include_bytes!("../../install.sh")).await
}

pub(crate) async fn install_powershell_signature(State(app): State<Shared>) -> Response {
    serve_installer_sig(&app, "install.ps1", include_bytes!("../../install.ps1")).await
}

async fn serve_installer_sig(app: &Shared, asset_name: &str, payload: &[u8]) -> Response {
    let Ok(Ok(_permit)) = tokio::time::timeout(RELAY_QUEUE_WAIT, RELAY_SEMAPHORE.acquire()).await
    else {
        return api::answer(
            StatusCode::SERVICE_UNAVAILABLE,
            "too many downloads in flight, try again",
        );
    };
    let repo = agent_repo();
    let url = proxied(
        app,
        format!(
            "https://github.com/{repo}/releases/download/v{}/{asset_name}.sig",
            env!("CARGO_PKG_VERSION")
        ),
    );
    match download_bounded(app, &url, "installer signature", 64).await {
        Ok(sig) if verify_ed25519(&AGENT_PUBKEY, payload, &sig) => {
            ([(header::CONTENT_TYPE, "application/octet-stream")], sig).into_response()
        }
        Ok(_) => api::answer(
            StatusCode::BAD_GATEWAY,
            "the installer does not match its release signature",
        ),
        Err(reason) => api::answer(StatusCode::BAD_GATEWAY, reason),
    }
}

fn asset_for_arch(arch: &str) -> Option<&'static str> {
    Some(match arch {
        "x86_64" => "rustprobe-agent-x86_64-unknown-linux-musl",
        "aarch64" => "rustprobe-agent-aarch64-unknown-linux-musl",
        "armv7" => "rustprobe-agent-armv7-unknown-linux-musleabihf",
        "darwin-x86_64" => "rustprobe-agent-x86_64-apple-darwin",
        "darwin-aarch64" => "rustprobe-agent-aarch64-apple-darwin",
        "windows-x86_64" => "rustprobe-agent-x86_64-pc-windows-msvc.exe",
        "windows-aarch64" => "rustprobe-agent-aarch64-pc-windows-msvc.exe",
        _ => return None,
    })
}

fn latest_asset_url(app: &App, asset: &str) -> String {
    let repo = agent_repo();
    proxied(app, format!("https://github.com/{repo}/releases/latest/download/{asset}"))
}

fn verify_ed25519(key: &[u8], payload: &[u8], sig: &[u8]) -> bool {
    UnparsedPublicKey::new(&ED25519, key).verify(payload, sig).is_ok()
}

fn matches_arch_header(binary: &[u8], arch: &str) -> bool {
    let le_u32 = |off: usize| -> Option<u32> {
        let slice = binary.get(off..off.checked_add(4)?)?;
        Some(u32::from_le_bytes(slice.try_into().ok()?))
    };
    match arch {
        "x86_64" | "aarch64" | "armv7" => {
            let (class, machine) = match arch {
                "x86_64" => (2_u8, 62_u16),
                "aarch64" => (2_u8, 183_u16),
                _ => (1_u8, 40_u16),
            };
            binary.starts_with(b"\x7fELF")
                && binary.get(4..6) == Some(&[class, 1])
                && binary.get(18..20) == Some(&machine.to_le_bytes())
        }
        "darwin-x86_64" | "darwin-aarch64" => {
            let cpu = if arch == "darwin-x86_64" { 0x0100_0007 } else { 0x0100_000c };
            le_u32(0) == Some(0xfeed_facf) && le_u32(4) == Some(cpu)
        }
        "windows-x86_64" | "windows-aarch64" => {
            let machine = if arch == "windows-x86_64" { 0x8664_u16 } else { 0xaa64_u16 };
            binary.starts_with(b"MZ")
                && le_u32(0x3c).is_some_and(|off| {
                    let pos = off as usize;
                    le_u32(pos) == Some(0x0000_4550)
                        && pos
                            .checked_add(6)
                            .is_some_and(|end| binary.get(pos + 4..end) == Some(&machine.to_le_bytes()))
                })
        }
        _ => false,
    }
}

fn verify_manifest(key: &[u8], binary: &[u8], manifest: &[u8], sig: &[u8], asset: &str) -> bool {
    if !verify_ed25519(key, manifest, sig) {
        return false;
    }
    let Ok(text) = std::str::from_utf8(manifest) else {
        return false;
    };
    let mut lines = text.lines();
    let Some(ver) = lines.next().and_then(|l| l.strip_prefix('v')) else {
        return false;
    };
    let mut segs = ver.splitn(3, '.');
    let semver_ok = (0..3).all(|_| {
        segs.next()
            .is_some_and(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()) && s.parse::<u32>().is_ok())
    });
    if !semver_ok {
        return false;
    }
    let expected = format!("{}  {asset}", hex::encode(Sha256::digest(binary)));
    lines.next() == Some(expected.as_str()) && lines.next().is_none()
}

async fn download_bounded(app: &App, url: &str, label: &str, max_bytes: usize) -> Result<Vec<u8>, String> {
    let origin = if url.starts_with("https://github.com/") {
        "GitHub"
    } else {
        "the GitHub proxy"
    };
    let mut resp = app
        .http
        .get(url)
        .timeout(RELAY_FETCH_BUDGET)
        .send()
        .await
        .map_err(|err| {
            warn!("fetching {url} failed: {err:#}");
            "the hub could not reach GitHub or its GitHub proxy; its log has the details".to_owned()
        })?;
    if !resp.status().is_success() {
        return Err(format!("{origin} answered {} for the {label}", resp.status()));
    }
    let oversize = || format!("{origin} sent more than {max_bytes} bytes for the {label}");
    let hinted = resp.content_length().unwrap_or(0);
    if hinted > max_bytes as u64 {
        return Err(oversize());
    }
    let mut buf = Vec::with_capacity(hinted as usize);
    loop {
        match resp.chunk().await {
            Ok(Some(chunk)) if buf.len() + chunk.len() <= max_bytes => buf.extend_from_slice(&chunk),
            Ok(Some(_)) => return Err(oversize()),
            Ok(None) => return Ok(buf),
            Err(err) => {
                warn!("reading {url} failed: {err:#}");
                return Err("the agent download was cut off; try again".to_owned());
            }
        }
    }
}

struct PermitStream<S> {
    inner: S,
    _release: tokio::sync::oneshot::Sender<()>,
}

impl<S: Stream + Unpin> Stream for PermitStream<S> {
    type Item = S::Item;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        Pin::new(&mut self.inner).poll_next(cx)
    }
}

fn attach_permit<S>(stream: S, permit: tokio::sync::SemaphorePermit<'static>) -> PermitStream<S> {
    let (_release, dropped) = tokio::sync::oneshot::channel();
    tokio::spawn(async move {
        let _hold = permit;
        let _ = tokio::time::timeout(RELAY_TRANSFER_CAP, dropped).await;
    });
    PermitStream { inner: stream, _release }
}

struct SingleChunk(Option<Bytes>);

impl Stream for SingleChunk {
    type Item = Result<Bytes, std::convert::Infallible>;

    fn poll_next(mut self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        Poll::Ready(self.0.take().map(Ok))
    }
}

pub(crate) async fn agent_binary(State(app): State<Shared>, Path(arch): Path<String>) -> Response {
    let Some(asset) = asset_for_arch(&arch) else {
        return api::answer(StatusCode::NOT_FOUND, "unknown architecture");
    };
    let started = tokio::time::Instant::now();
    let Ok(Ok(permit)) = tokio::time::timeout(RELAY_QUEUE_WAIT, RELAY_SEMAPHORE.acquire()).await
    else {
        return api::answer(
            StatusCode::SERVICE_UNAVAILABLE,
            "too many downloads in flight, try again",
        );
    };

    let bin_url = latest_asset_url(&app, asset);
    let sig_url = format!("{bin_url}.sig");
    let rel_url = format!("{bin_url}.release");
    let rel_sig_url = format!("{rel_url}.sig");

    let fetch_all = async {
        let (binary, sig, manifest, manifest_sig) = tokio::try_join!(
            download_bounded(&app, &bin_url, "agent binary", MAX_AGENT_BYTES),
            download_bounded(&app, &sig_url, "agent signature", 64),
            download_bounded(&app, &rel_url, "agent release manifest", 256),
            download_bounded(&app, &rel_sig_url, "agent release manifest signature", 64),
        )?;
        let valid = verify_ed25519(&AGENT_PUBKEY, &binary, &sig)
            && matches_arch_header(&binary, &arch)
            && verify_manifest(&AGENT_PUBKEY, &binary, &manifest, &manifest_sig, asset);
        if !valid {
            warn!("{bin_url} failed signature or arch verification; refusing relay");
            return Err(
                "the agent binary failed its signature check, so the hub refused to relay it".to_owned(),
            );
        }
        Ok((binary, sig, manifest, manifest_sig))
    };

    let remaining = RELAY_FETCH_BUDGET.saturating_sub(started.elapsed());
    let Ok(outcome) = tokio::time::timeout(remaining, fetch_all).await else {
        warn!("fetching {bin_url} exceeded {}s; refusing relay", RELAY_FETCH_BUDGET.as_secs());
        return api::answer(
            StatusCode::BAD_GATEWAY,
            "GitHub or the GitHub proxy was too slow to deliver the agent before the response deadline",
        );
    };

    match outcome {
        Ok((binary, sig, manifest, manifest_sig)) => (
            [
                (header::CONTENT_TYPE, "application/octet-stream".to_owned()),
                (
                    HeaderName::from_static("x-lee-probe-signature"),
                    base64::engine::general_purpose::STANDARD.encode(sig),
                ),
                (
                    HeaderName::from_static("x-lee-probe-release"),
                    base64::engine::general_purpose::STANDARD.encode(manifest),
                ),
                (
                    HeaderName::from_static("x-lee-probe-release-signature"),
                    base64::engine::general_purpose::STANDARD.encode(manifest_sig),
                ),
            ],
            Body::from_stream(attach_permit(SingleChunk(Some(binary.into())), permit)),
        )
            .into_response(),
        Err(reason) => api::answer(StatusCode::BAD_GATEWAY, reason),
    }
}

#[cfg(test)]
mod tests {
    use ring::signature::{Ed25519KeyPair, KeyPair};

    use super::*;
    use crate::db::Db;

    struct EmptyStream;
    impl Stream for EmptyStream {
        type Item = ();
        fn poll_next(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<Option<Self::Item>> {
            Poll::Ready(None)
        }
    }

    #[test]
    fn ed25519_arch_and_manifest_verification_reject_tampering() {
        let pkcs8 = Ed25519KeyPair::generate_pkcs8(&ring::rand::SystemRandom::new()).unwrap();
        let kp = Ed25519KeyPair::from_pkcs8(pkcs8.as_ref()).unwrap();
        let pubk = kp.public_key().as_ref();

        let mut elf = vec![0_u8; 64];
        elf[..6].copy_from_slice(b"\x7fELF\x02\x01");
        elf[18] = 62;
        let sig = kp.sign(&elf);

        assert!(verify_ed25519(pubk, &elf, sig.as_ref()));
        assert!(matches_arch_header(&elf, "x86_64"));
        assert!(!matches_arch_header(&elf, "aarch64"));

        let asset = asset_for_arch("x86_64").unwrap();
        let digest = hex::encode(Sha256::digest(&elf));
        let manifest = format!("v5.9.0\n{digest}  {asset}\n");
        let msig = kp.sign(manifest.as_bytes());
        assert!(verify_manifest(pubk, &elf, manifest.as_bytes(), msig.as_ref(), asset));
        assert!(!verify_manifest(pubk, &elf, manifest.as_bytes(), msig.as_ref(), "other-bin"));
    }

    #[test]
    fn proxy_and_redirect_policy_enforce_public_https() {
        let app = App::for_test(Db::open(":memory:").unwrap());
        let asset = asset_for_arch("x86_64").unwrap();
        let direct = latest_asset_url(&app, asset);
        assert!(direct.starts_with("https://github.com/GSDPGIT/rustprobe/releases/"));

        app.db.set("github_proxy", "https://ghfast.top/").unwrap();
        assert_eq!(latest_asset_url(&app, asset), format!("https://ghfast.top/{direct}"));

        app.db.set("github_proxy", "https://127.0.0.1/").unwrap();
        assert_eq!(latest_asset_url(&app, asset), direct);

        let check = |a: &str, b: &str, hops: usize| {
            allow_redirect(&reqwest::Url::parse(a).unwrap(), &reqwest::Url::parse(b).unwrap(), hops)
        };
        assert!(check("https://github.com/a/b", "https://1.1.1.1/x", 1).is_ok());
        assert!(check("https://github.com/a/b", "http://1.1.1.1/x", 1).is_err());
        assert!(check("https://github.com/a/b", "https://127.0.0.1/x", 1).is_err());
        assert!(check("https://github.com/a/b", "https://169.254.169.254/x", 1).is_err());
        assert!(check("https://github.com/a/b", "https://1.1.1.1/x", 10).is_err());
    }

    #[tokio::test(start_paused = true)]
    async fn metered_permit_releases_on_drop_and_deadline() {
        let held: Vec<_> = (1..RELAY_CONCURRENCY)
            .map(|_| RELAY_SEMAPHORE.try_acquire().unwrap())
            .collect();
        let stream = attach_permit(EmptyStream, RELAY_SEMAPHORE.try_acquire().unwrap());
        tokio::task::yield_now().await;
        assert!(RELAY_SEMAPHORE.try_acquire().is_err());

        drop(stream);
        tokio::task::yield_now().await;
        let freed = RELAY_SEMAPHORE.try_acquire().unwrap();
        drop(freed);

        let stalled = attach_permit(EmptyStream, RELAY_SEMAPHORE.try_acquire().unwrap());
        tokio::task::yield_now().await;
        tokio::time::advance(RELAY_TRANSFER_CAP + Duration::from_secs(1)).await;
        tokio::task::yield_now().await;
        assert!(RELAY_SEMAPHORE.try_acquire().is_ok());
        drop((stalled, held));
    }
}
