//! Successful mutation and collection responses. Keep legacy unwrapped
//! arrays distinct from the named envelopes consumed by the admin panel.
use axum::{
    response::{IntoResponse, Response},
    Json,
};
use serde::Serialize;
use serde_json::json;

use super::endpoint::ApiResult;
use super::guard::{answer, bad, fail, BodyResult};

// Some editors promise a localized parse error; others expose Axum's
// detailed input error. Neither path runs validation after a parse failure.
pub(crate) fn input<T>(body: BodyResult<T>, message: &'static str) -> ApiResult<T> {
    body.map(|Json(value)| value).map_err(|_| bad(message))
}

pub(crate) fn validated<T>(
    body: BodyResult<T>, validate: impl FnOnce(T) -> ApiResult<T>,
) -> ApiResult<T> {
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
