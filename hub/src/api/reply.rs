//! Successful mutation and collection responses. Keep legacy unwrapped
//! arrays distinct from the named envelopes consumed by the admin panel.
use axum::{
    response::{IntoResponse, Response},
    Json,
};
use serde::Serialize;
use serde_json::json;

use super::guard::fail;

pub(crate) fn ok() -> Response {
    Json(json!({ "ok": true })).into_response()
}

pub(crate) fn record(id: i64) -> Response {
    Json(json!({ "ok": true, "id": id })).into_response()
}

pub(crate) fn empty(result: anyhow::Result<()>) -> Response {
    result.map_or_else(fail, |()| axum::http::StatusCode::NO_CONTENT.into_response())
}

pub(crate) fn acknowledge(result: anyhow::Result<()>) -> Response {
    result.map_or_else(fail, |()| ok())
}

pub(crate) fn json<T: Serialize>(result: anyhow::Result<T>) -> Response {
    result.map_or_else(fail, |data| Json(data).into_response())
}

pub(crate) fn field<T: Serialize, E: Into<anyhow::Error>>(
    name: &'static str,
    result: Result<T, E>,
) -> Response {
    result.map_or_else(fail, |value| Json(std::collections::BTreeMap::from([(name, value)])).into_response())
}
