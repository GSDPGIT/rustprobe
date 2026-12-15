//! Transport vocabulary used by both the long-lived Hub link and jobs.
//! Only the client configuration is shared; timeouts and policy remain local.
pub(crate) use std::{
    net::{IpAddr, SocketAddr},
    sync::Arc,
    time::Duration,
};

pub(crate) use rustls::pki_types::ServerName;
pub(crate) use serde::{Deserialize, Serialize};
pub(crate) use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
};
pub(crate) use tokio_rustls::TlsConnector;
pub(crate) use tokio_tungstenite::tungstenite::{Error as WsError, Message};

pub(crate) type ClientTls = Arc<rustls::ClientConfig>;

// Both the release client and the measurement client use HTTP Host syntax.
pub(crate) fn authority(host: &str, port: u16, tls: bool) -> String {
    let default = if tls { 443 } else { 80 };
    match (host.contains(':'), port == default) {
        (false, true) => host.to_owned(),
        (false, false) => format!("{host}:{port}"),
        (true, true) => format!("[{host}]"),
        (true, false) => format!("[{host}]:{port}"),
    }
}
