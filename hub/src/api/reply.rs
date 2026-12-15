//! Successful mutation and collection responses. Keep legacy unwrapped
//! arrays distinct from the named envelopes consumed by the admin panel.
use axum::{
    response::{IntoResponse, Response},
    Json,
};
use serde::Serialize;
use serde_json::json;

use super::guard::{answer, fail, BodyResult};

pub(crate) fn validated<T>(
    body: BodyResult<T>, validate: impl FnOnce(T) -> Result<T, Response>,
) -> Result<T, Response> {
    let Json(input) = body.map_err(|error| answer(axum::http::StatusCode::BAD_REQUEST, error.body_text()))?;
    validate(input)
}

// A successful insert stays successful if the subsequent optional read
// fails. Schedule the first refresh after taking the response snapshot.
pub(crate) fn inserted<T: Serialize>(
    result: anyhow::Result<i64>,
    read: impl FnOnce(i64) -> anyhow::Result<Option<T>>,
    schedule: impl FnOnce(i64),
) -> Response {
    result.map_or_else(fail, |id| {
        let data = read(id).ok().flatten();
        schedule(id);
        data.map_or_else(|| record(id), |row| Json(row).into_response())
    })
}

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
