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
