//! Shared wire types for Hub handlers. Keep the extractor order identical:
//! request context first, route parameters next, and the body last.
//! No tuple here grants a role. Privileged routes still require their guard.
pub(crate) use axum::{
    body::{Body, Bytes},
    extract::{
        ws::{Message, Utf8Bytes, WebSocket, WebSocketUpgrade},
        ConnectInfo, Path, Query, State,
    },
    http::{header, HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    Json,
};
pub(crate) use chrono::Utc;
pub(crate) use serde::{ser::SerializeMap, Deserialize, Serialize};
pub(crate) use serde_json::{json, value::RawValue, Value};
pub(crate) use std::{net::IpAddr, time::Duration};
pub(crate) use tracing::{debug, info, warn};

pub(crate) use crate::{App, Shared};

// Only for routes with the mandatory administrator check, before path
// decoding. Optional and role-dependent extractors stay explicit.
pub(crate) type AdminPath<T = i64> = (super::Admin, Path<T>);
// A collection POST and an item PUT share the same required guard.
// Only path extraction is optional; it never changes authorization.
pub(crate) type AdminEdit = (super::Admin, Option<Path<i64>>);
pub(crate) type SiteRequest = (State<Shared>, HeaderMap);
pub(crate) type PeerRequest = (State<Shared>, ConnectInfo<std::net::SocketAddr>, HeaderMap);

// Both variants are already HTTP responses. Axum forwards status, headers
// and authored error extensions unchanged, including for extractor errors.
pub(crate) type ApiResult<T = Response> = std::result::Result<T, Response>;

pub const MAX_FRAME: usize = 64 * 1024;

pub(crate) fn bounded_socket(upgrade: WebSocketUpgrade) -> WebSocketUpgrade {
    upgrade.read_buffer_size(4 * 1024).max_message_size(MAX_FRAME)
}

// The worker, not the request, owns the permit. Dropping a JoinHandle
// detaches the task; capacity returns only on completion or cancellation.
pub(crate) fn spawn_reserved<T: Send + 'static>(
    permit: tokio::sync::SemaphorePermit<'static>,
    job: impl std::future::Future<Output = T> + Send + 'static,
) -> tokio::task::JoinHandle<T> {
    tokio::spawn(async move {
        let _lease = permit;
        job.await
    })
}

// Per-connection probe reports and process-wide tool requests both
// use non-sliding windows. Rejections never move the start time.
#[derive(Default, Debug)]
pub(crate) struct WindowBudget(Option<(std::time::Instant, u32)>);

impl WindowBudget {
    pub(crate) fn admit(&mut self, at: std::time::Instant, period: Duration, limit: u32) -> bool {
        let window = self.0.get_or_insert((at, 0));
        if at.saturating_duration_since(window.0) >= period {
            *window = (at, 0);
        }
        let allowed = window.1 < limit;
        if allowed {
            window.1 += 1;
        }
        allowed
    }
}
