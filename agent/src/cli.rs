//! Agent CLI parsing, env-file loader, WebSocket URL policy, and TLS root setup.

use crate::{collect, ops, transport::*};
use std::{collections::HashMap, path::PathBuf, sync::OnceLock};

use anyhow::{bail, ensure, Context, Result};
use rustls::{
    pki_types::{pem::PemObject, CertificateDer},
    RootCertStore,
};
use tokio_tungstenite::{
    client_async_tls_with_config,
    tungstenite::{client::IntoClientRequest, handshake::client::Request, protocol::WebSocketConfig},
    Connector, MaybeTlsStream, WebSocketStream,
};

pub const MAX_MESSAGE: usize = 64 * 1024;

pub(crate) struct AgentConfig {
    pub hub: Hub,
    pub report_period: Duration,
    pub ifaces: collect::Ifaces,
    pub admin_pubkey: Option<[u8; 32]>,
    pub ops_state_dir: Option<PathBuf>,
    pub ops_restart_allowlist: Vec<String>,
    pub path_config: Option<PathBuf>,
    #[cfg(windows)]
    pub service: bool,
}

#[derive(Debug, Clone)]
pub(crate) struct Hub {
    pub(crate) url: String,
    pub(crate) token: String,
    pub(crate) allow_private_ping: bool,
    pub(crate) use_cbor: bool,
}

// A non-empty placeholder means the next argument is required.
const OPTIONS: &[(&str, &str, &str)] = &[
    ("--server", "<url>", "Hub base URL, e.g. https://hub.example.com"),
    ("--token", "<token>", "Node token from the hub panel"),
    ("--env-file", "<path>", "Load RUSTPROBE_* settings from restricted file"),
    ("--admin-pubkey", "<key>", "Pin 32-byte Ed25519 admin public key (hex/base64url)"),
    ("--interval", "<secs>", "Report interval (default 1)"),
    ("--iface", "<list>", "Comma-separated interface allow/deny list (`-name` excludes)"),
    ("--insecure", "", "Permit plaintext ws:// to a non-loopback hub"),
    ("--allow-private-ping", "", "Permit probing private/loopback/link-local targets"),
    ("--no-cbor", "", "Send JSON text frames instead of binary CBOR"),
    #[cfg(windows)]
    ("--service", "", ""),
];

fn print_usage_and_exit() -> ! {
    use std::fmt::Write;
    let version = env!("CARGO_PKG_VERSION");
    let mut text = format!("rustprobe-agent {version}\n\n");
    text.push_str("Usage: rustprobe-agent (--server <url> --token <token> | --env-file <path>) [options]\n\nOptions:\n");
    for (flag, value, help) in OPTIONS.iter().filter(|(_, _, desc)| !desc.is_empty()) {
        let label = format!("{flag} {value}");
        let _ = writeln!(text, "  {label:<22}{help}");
    }
    eprintln!("{text}");
    let exit_code = 2i32;
    std::process::exit(exit_code)
}

pub fn parse_env_file(raw: &str) -> HashMap<String, String> {
    fn pair(row: &str) -> Option<(String, String)> {
        let (name, raw) = row.split_once('=')?;
        let key = name.trim();
        (!key.is_empty() && !key.starts_with('#')).then_some(())?;
        let value = raw.trim();
        let unquoted = ['"', '\''].into_iter().find_map(|q| value.strip_prefix(q)?.strip_suffix(q));
        Some((key.to_owned(), unquoted.unwrap_or(value).to_owned()))
    }
    raw.lines().filter_map(pair).collect()
}

pub fn parse_truthy(raw: &str) -> bool {
    matches!(raw.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes" | "on")
}

pub fn cbor_flag_enabled(raw: Option<&str>) -> bool {
    !raw.is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "false" | "no" | "off"))
}

pub fn parse_cli(mut args: impl Iterator<Item = String>) -> Result<AgentConfig> {
    let mut flags = HashMap::new();
    while let Some(arg) = args.next() {
        if matches!(arg.as_str(), "-h" | "--help") {
            print_usage_and_exit();
        }
        let Some(&(flag, placeholder, _)) = OPTIONS.iter().find(|entry| entry.0 == arg) else {
            bail!("unknown argument: {arg}");
        };
        let value = if placeholder.is_empty() {
            String::new()
        } else {
            args.next().unwrap_or_else(|| print_usage_and_exit())
        };
        if flag == "--interval" && value.parse::<u64>().is_err() {
            print_usage_and_exit();
        }
        flags.insert(flag, value);
    }
    let vars = match flags.remove("--env-file") {
        Some(path) => {
            let text = std::fs::read_to_string(&path)
                .with_context(|| format!("failed to read --env-file {path}"))?;
            parse_env_file(&text)
        }
        None => HashMap::new(),
    };
    let env =
        |key: &str| vars.get(key).cloned().or_else(|| std::env::var(key).ok()).filter(|s| !s.is_empty());
    let enabled =
        |flag: &str, key: &str| flags.contains_key(flag) || env(key).is_some_and(|v| parse_truthy(&v));
    let insecure = enabled("--insecure", "RUSTPROBE_INSECURE");
    let allow_private_ping = enabled("--allow-private-ping", "RUSTPROBE_ALLOW_PRIVATE_PING");
    let use_cbor = !flags.contains_key("--no-cbor") && cbor_flag_enabled(env("RUSTPROBE_CBOR").as_deref());
    #[cfg(windows)]
    let service = flags.contains_key("--service");

    let mut setting = |flag: &str, key: &str| flags.remove(flag).or_else(|| env(key));
    let seconds = setting("--interval", "RUSTPROBE_INTERVAL")
        .and_then(|v| v.trim().parse::<u64>().ok())
        .unwrap_or(1)
        .clamp(1, 3600);
    let server = setting("--server", "RUSTPROBE_SERVER").unwrap_or_else(|| print_usage_and_exit());
    let token = setting("--token", "RUSTPROBE_TOKEN").unwrap_or_else(|| print_usage_and_exit());
    let names = setting("--iface", "RUSTPROBE_IFACE").unwrap_or_default();
    let iface_filter = collect::Ifaces::parse(&names).map_err(anyhow::Error::msg)?;
    let admin_pubkey = setting("--admin-pubkey", "RUSTPROBE_ADMIN_PUBKEY")
        .filter(|raw| !raw.trim().is_empty())
        .map(|raw| ops::parse_admin_pubkey(&raw).map_err(anyhow::Error::msg))
        .transpose()?;
    let list = env("RUSTPROBE_OPS_RESTART_ALLOWLIST").unwrap_or_default();
    let ops_restart_allowlist =
        list.split(',').map(str::trim).filter(|v| !v.is_empty()).map(str::to_owned).collect();

    Ok(AgentConfig {
        hub: Hub { url: build_ws_url(&server, insecure)?, token, allow_private_ping, use_cbor },
        report_period: Duration::from_secs(seconds),
        ifaces: iface_filter,
        admin_pubkey,
        ops_state_dir: env("RUSTPROBE_OPS_STATE_DIR").map(PathBuf::from),
        ops_restart_allowlist,
        path_config: env("RUSTPROBE_PATH_CONFIG").map(PathBuf::from),
        #[cfg(windows)]
        service,
    })
}

pub fn init_crypto() {
    let provider = rustls::crypto::ring::default_provider();
    let _ = provider.install_default();
}

pub fn shared_tls_config() -> ClientTls {
    static TLS: OnceLock<ClientTls> = OnceLock::new();
    Arc::clone(TLS.get_or_init(|| {
        init_crypto();
        let mut store = RootCertStore::empty();
        // SSL_CERT_FILE augments, rather than replaces, the host store.
        let mut import = |path: &str| {
            std::fs::read(path).is_ok_and(|bytes| append_pem_roots(&mut store, &bytes) > 0)
        };
        if let Some(extra) = std::env::var("SSL_CERT_FILE").ok().filter(|p| !p.is_empty()) {
            import(&extra);
        }
        #[cfg(target_family = "unix")]
        {
            // Keep the system priority explicit. Only a successfully parsed
            // bundle stops the search; no paths are allocated at startup.
            let etc_bundles = [
                ("ssl/certs", "ca-certificates.crt"),
                ("pki/tls/certs", "ca-bundle.crt"),
                ("ssl", "ca-bundle.pem"),
                ("pki/ca-trust/extracted/pem", "tls-ca-bundle.pem"),
                ("ssl", "cert.pem"),
            ];
            let loaded = etc_bundles.into_iter().any(|(dir, file)| import(&format!("/etc/{dir}/{file}")));
            if !loaded {
                let _ = import("/usr/local/share/certs/ca-root-nss.crt");
            }
        }
        append_webpki_roots(&mut store);
        Arc::new(rustls::ClientConfig::builder().with_root_certificates(store).with_no_client_auth())
    }))
}

pub fn append_pem_roots(store: &mut RootCertStore, pem: &[u8]) -> usize {
    CertificateDer::pem_slice_iter(pem).flatten().filter_map(|cert| store.add(cert).ok()).count()
}

pub fn append_webpki_roots(store: &mut RootCertStore) {
    for root in webpki_roots::TLS_SERVER_ROOTS {
        let same = |r: &rustls::pki_types::TrustAnchor<'_>| {
            r.subject == root.subject && r.subject_public_key_info == root.subject_public_key_info
        };
        if !store.roots.iter().any(same) {
            store.roots.push(root.clone());
        }
    }
}

pub fn ws_buffer_config() -> WebSocketConfig {
    const BUFFER: usize = 4 * 1024;
    let limit = Some(MAX_MESSAGE);
    let base = WebSocketConfig::default();
    base.read_buffer_size(BUFFER)
        .write_buffer_size(BUFFER)
        .max_write_buffer_size(4 * BUFFER)
        .max_message_size(limit)
        .max_frame_size(limit)
}

pub async fn upgrade(
    req: Request,
    socket: TcpStream,
) -> Result<WebSocketStream<MaybeTlsStream<TcpStream>>, WsError> {
    let connector = match req.uri().scheme_str() {
        Some("wss") => Connector::Rustls(shared_tls_config()),
        _ => Connector::Plain,
    };
    let handshake = client_async_tls_with_config(req, socket, Some(ws_buffer_config()), Some(connector));
    handshake.await.map(|(ws, _)| ws)
}

pub fn build_ws_url(server: &str, allow_insecure: bool) -> Result<String> {
    let trimmed = server.trim_end_matches('/');
    let (secure, rest) = trimmed
        .split_once("://")
        .and_then(|(scheme, tail)| match scheme.to_ascii_lowercase().as_str() {
            "https" | "wss" => Some((true, tail)),
            "http" | "ws" => Some((false, tail)),
            _ => Option::None,
        })
        .unwrap_or((!allow_insecure, trimmed));
    let root = rest.split_once("://").map_or(rest, |(head, _)| head);
    let authority = root.split_once('/').map_or(root, |(head, _)| head);
    ensure!(
        !authority.contains('@'),
        "server URL must not contain '@': the host is whatever follows it, not what precedes it"
    );
    if !secure && !allow_insecure {
        let (name, delimiter) = authority.strip_prefix('[').map_or((authority, ':'), |ip| (ip, ']'));
        let host = name.split(delimiter).next().unwrap_or_default();
        let local = host == "localhost" || host.parse::<IpAddr>().is_ok_and(|addr| addr.is_loopback());
        ensure!(local, "refusing plaintext ws:// to a remote hub; pass --insecure if that hub has no TLS");
    }
    let protocol = if secure { "wss" } else { "ws" };
    Ok(format!("{protocol}://{rest}/api/agent/ws"))
}

pub fn build_auth_request(url: &str, token: &str) -> Result<Request> {
    let mut req = url.into_client_request()?;
    let header_val = format!("Bearer {token}").parse().context("token is not header-safe")?;
    req.headers_mut().insert("authorization", header_val);
    Ok(req)
}
