//! Agent CLI parsing, env-file loader, WebSocket URL policy, and TLS root setup.

use std::collections::HashMap;
use std::net::IpAddr;
use std::path::PathBuf;
use std::sync::{Arc, OnceLock};

use anyhow::{bail, Context, Result};
use rustls::pki_types::{pem::PemObject, CertificateDer};
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::handshake::client::Request;
use tokio_tungstenite::tungstenite::protocol::WebSocketConfig;
use tokio_tungstenite::Connector;

use crate::{collect, ops};

pub const MAX_MESSAGE: usize = 64 * 1024;

#[cfg(unix)]
const HOST_CA_PATHS: &[&str] = &[
    "/etc/ssl/certs/ca-certificates.crt",
    "/etc/pki/tls/certs/ca-bundle.crt",
    "/etc/ssl/ca-bundle.pem",
    "/etc/pki/ca-trust/extracted/pem/tls-ca-bundle.pem",
    "/etc/ssl/cert.pem",
    "/usr/local/share/certs/ca-root-nss.crt",
];

pub struct AgentConfig {
    pub server: String,
    pub token: String,
    pub interval: u64,
    pub ifaces: collect::Ifaces,
    pub insecure: bool,
    pub allow_private_ping: bool,
    pub use_cbor: bool,
    pub admin_pubkey: Option<[u8; 32]>,
    pub ops_state_dir: Option<PathBuf>,
    pub ops_restart_allowlist: Vec<String>,
    pub path_config: Option<PathBuf>,
    #[cfg(windows)]
    pub service: bool,
}

pub fn print_usage_and_exit() -> ! {
    eprintln!(
        "rustprobe-agent {}\n\n\
         Usage: rustprobe-agent (--server <url> --token <token> | --env-file <path>) [options]\n\n\
         Options:\n  \
           --server <url>        Hub base URL, e.g. https://hub.example.com\n  \
           --token <token>       Node token from the hub panel\n  \
           --env-file <path>     Load RUSTPROBE_* settings from restricted file\n  \
           --admin-pubkey <key>  Pin 32-byte Ed25519 admin public key (hex/base64url)\n  \
           --interval <secs>     Report interval (default 1)\n  \
           --iface <list>        Comma-separated interface allow/deny list (`-name` excludes)\n  \
           --insecure            Permit plaintext ws:// to a non-loopback hub\n  \
           --allow-private-ping  Permit probing private/loopback/link-local targets\n  \
           --no-cbor             Send JSON text frames instead of binary CBOR\n",
        env!("CARGO_PKG_VERSION")
    );
    std::process::exit(2)
}

pub fn parse_env_file(raw: &str) -> HashMap<String, String> {
    let mut vars = HashMap::new();
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let Some((lhs, rhs)) = trimmed.split_once('=') else { continue };
        let key = lhs.trim();
        if key.is_empty() {
            continue;
        }
        let mut val = rhs.trim();
        if val.len() >= 2
            && ((val.starts_with('"') && val.ends_with('"'))
                || (val.starts_with('\'') && val.ends_with('\'')))
        {
            val = &val[1..val.len() - 1];
        }
        vars.insert(key.to_string(), val.to_string());
    }
    vars
}

pub fn parse_truthy(raw: &str) -> bool {
    matches!(raw.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes" | "on")
}

pub fn cbor_flag_enabled(raw: Option<&str>) -> bool {
    !raw.is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "false" | "no" | "off"))
}

pub fn parse_cli(argv: Vec<String>) -> Result<AgentConfig> {
    let mut server: Option<String> = None;
    let mut token: Option<String> = None;
    let mut interval: Option<u64> = None;
    let mut iface: Option<String> = None;
    let mut env_path: Option<String> = None;
    let mut pubkey_raw: Option<String> = None;
    let mut insecure = false;
    let mut allow_private_ping = false;
    let mut no_cbor = false;
    #[cfg(windows)]
    let mut service = false;

    let mut args = argv.into_iter().peekable();
    if args.peek().is_some_and(|a| a == "ops-identity") {
        args.next();
    }
    while let Some(flag) = args.next() {
        let mut next_val = || args.next().unwrap_or_else(|| print_usage_and_exit());
        match flag.as_str() {
            "--server" => server = Some(next_val()),
            "--token" => token = Some(next_val()),
            "--env-file" => env_path = Some(next_val()),
            "--admin-pubkey" => pubkey_raw = Some(next_val()),
            "--interval" => interval = Some(next_val().parse().unwrap_or_else(|_| print_usage_and_exit())),
            "--iface" => iface = Some(next_val()),
            "--insecure" => insecure = true,
            "--allow-private-ping" => allow_private_ping = true,
            "--no-cbor" => no_cbor = true,
            #[cfg(windows)]
            "--service" => service = true,
            "-h" | "--help" => print_usage_and_exit(),
            unknown => bail!("unknown argument: {unknown}"),
        }
    }

    let env_map = match env_path {
        Some(path) => {
            let text = std::fs::read_to_string(&path)
                .with_context(|| format!("failed to read --env-file {path}"))?;
            parse_env_file(&text)
        }
        None => HashMap::new(),
    };
    let get_var = |key: &str| -> Option<String> {
        env_map.get(key).cloned().or_else(|| std::env::var(key).ok()).filter(|v| !v.is_empty())
    };

    insecure |= get_var("RUSTPROBE_INSECURE").is_some_and(|v| parse_truthy(&v));
    allow_private_ping |= get_var("RUSTPROBE_ALLOW_PRIVATE_PING").is_some_and(|v| parse_truthy(&v));
    let interval = interval
        .or_else(|| get_var("RUSTPROBE_INTERVAL").and_then(|v| v.trim().parse::<u64>().ok()))
        .unwrap_or(1)
        .clamp(1, 3600);
    let server = server.or_else(|| get_var("RUSTPROBE_SERVER")).unwrap_or_else(|| print_usage_and_exit());
    let token = token.or_else(|| get_var("RUSTPROBE_TOKEN")).unwrap_or_else(|| print_usage_and_exit());
    let iface_raw = iface.or_else(|| get_var("RUSTPROBE_IFACE")).unwrap_or_default();
    let ifaces = collect::Ifaces::parse(&iface_raw).map_err(anyhow::Error::msg)?;
    let use_cbor = !no_cbor && cbor_flag_enabled(get_var("RUSTPROBE_CBOR").as_deref());

    let admin_pubkey = match pubkey_raw.or_else(|| get_var("RUSTPROBE_ADMIN_PUBKEY")) {
        Some(raw) if !raw.trim().is_empty() => {
            Some(ops::parse_admin_pubkey(&raw).map_err(anyhow::Error::msg)?)
        }
        _ => None,
    };
    let ops_restart_allowlist = get_var("RUSTPROBE_OPS_RESTART_ALLOWLIST")
        .map(|s| s.split(',').map(str::trim).filter(|x| !x.is_empty()).map(str::to_string).collect())
        .unwrap_or_default();

    Ok(AgentConfig {
        server,
        token,
        interval,
        ifaces,
        insecure,
        allow_private_ping,
        use_cbor,
        admin_pubkey,
        ops_state_dir: get_var("RUSTPROBE_OPS_STATE_DIR").map(PathBuf::from),
        ops_restart_allowlist,
        path_config: get_var("RUSTPROBE_PATH_CONFIG").map(PathBuf::from),
        #[cfg(windows)]
        service,
    })
}

pub fn shared_tls_config() -> Arc<rustls::ClientConfig> {
    static TLS: OnceLock<Arc<rustls::ClientConfig>> = OnceLock::new();
    Arc::clone(TLS.get_or_init(|| {
        let _ = rustls::crypto::ring::default_provider().install_default();
        let mut store = rustls::RootCertStore::empty();
        if let Some(pem) = std::env::var("SSL_CERT_FILE")
            .ok()
            .filter(|p| !p.is_empty())
            .and_then(|p| std::fs::read(p).ok())
        {
            append_pem_roots(&mut store, &pem);
        }
        #[cfg(unix)]
        for bundle in HOST_CA_PATHS {
            if std::fs::read(bundle).is_ok_and(|pem| append_pem_roots(&mut store, &pem) > 0) {
                break;
            }
        }
        append_webpki_roots(&mut store);
        Arc::new(rustls::ClientConfig::builder().with_root_certificates(store).with_no_client_auth())
    }))
}

pub fn append_pem_roots(store: &mut rustls::RootCertStore, pem: &[u8]) -> usize {
    let mut added = 0usize;
    for cert in CertificateDer::pem_slice_iter(pem).flatten() {
        if store.add(cert).is_ok() {
            added += 1;
        }
    }
    added
}

pub fn append_webpki_roots(store: &mut rustls::RootCertStore) {
    for root in webpki_roots::TLS_SERVER_ROOTS {
        let exists = store.roots.iter().any(|r| {
            r.subject == root.subject && r.subject_public_key_info == root.subject_public_key_info
        });
        if !exists {
            store.roots.push(root.clone());
        }
    }
}

pub fn ws_buffer_config() -> WebSocketConfig {
    WebSocketConfig::default()
        .read_buffer_size(4096)
        .write_buffer_size(4096)
        .max_write_buffer_size(16384)
        .max_message_size(Some(MAX_MESSAGE))
        .max_frame_size(Some(MAX_MESSAGE))
}

pub fn ws_tls_connector(use_tls: bool) -> Option<Connector> {
    Some(if use_tls { Connector::Rustls(shared_tls_config()) } else { Connector::Plain })
}

pub fn build_ws_url(server: &str, allow_insecure: bool) -> Result<String> {
    let trimmed = server.trim_end_matches('/');
    let default_scheme = if allow_insecure { "ws" } else { "wss" };
    let normalized = match trimmed.split_once("://") {
        Some((scheme, rest)) => match scheme.to_ascii_lowercase().as_str() {
            "https" => format!("wss://{rest}"),
            "http" => format!("ws://{rest}"),
            ws @ ("wss" | "ws") => format!("{ws}://{rest}"),
            _ => format!("{default_scheme}://{trimmed}"),
        },
        None => format!("{default_scheme}://{trimmed}"),
    };
    let authority = normalized.split("://").nth(1).unwrap_or("").split('/').next().unwrap_or("");
    if authority.contains('@') {
        bail!("server URL must not contain '@': the host is whatever follows it, not what precedes it");
    }
    if normalized.starts_with("ws://") && !allow_insecure && !is_loopback_url(&normalized) {
        bail!(
            "refusing plaintext ws:// to a remote hub; pass --insecure if that hub has no TLS"
        );
    }
    Ok(format!("{normalized}/api/agent/ws"))
}

fn is_loopback_url(url: &str) -> bool {
    let authority = url.split("://").nth(1).unwrap_or("").split('/').next().unwrap_or("");
    let host = match authority.strip_prefix('[') {
        Some(v6) => v6.split(']').next().unwrap_or(""),
        None => authority.split(':').next().unwrap_or(""),
    };
    host.parse::<IpAddr>().map_or(host == "localhost", |ip| ip.is_loopback())
}

pub fn build_auth_request(url: &str, token: &str) -> Result<Request> {
    let mut req = url.into_client_request()?;
    let header_val = format!("Bearer {token}").parse().context("token is not header-safe")?;
    req.headers_mut().insert("authorization", header_val);
    Ok(req)
}
