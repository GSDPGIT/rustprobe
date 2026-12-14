//! Shared wire types for Hub handlers. Keep the extractor order identical:
//! request context first, route parameters next, and the body last.
//! Neither tuple grants a role. Privileged routes still require their guard.
pub(crate) use axum::{
    extract::{ConnectInfo, Path, Query, State},
    http::{header, HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    Json,
};
pub(crate) use chrono::Utc;
pub(crate) use serde::{Deserialize, Serialize};
pub(crate) use serde_json::{json, Value};

pub(crate) use crate::{App, Shared};

pub(crate) type SiteRequest = (State<Shared>, HeaderMap);
pub(crate) type PeerRequest = (State<Shared>, ConnectInfo<std::net::SocketAddr>, HeaderMap);
