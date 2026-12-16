//! Successful mutation and collection responses. Keep legacy unwrapped
//! arrays distinct from the named envelopes consumed by the admin panel.
use super::endpoint::*;
use super::guard::{answer, bad, fail, BodyResult};

// Some editors promise a localized parse error; others expose Axum's
// detailed input error. Neither path runs validation after a parse failure.
pub(crate) fn input<T>(body: BodyResult<T>, message: &'static str) -> ApiResult<T> {
    body.map(|Json(value)| value).map_err(|_| bad(message))
}

pub(crate) fn validated<T>(
    body: BodyResult<T>, validate: impl FnOnce(T) -> ApiResult<T>,
) -> ApiResult<T> {
    let Json(input) = body.map_err(|error| answer(StatusCode::BAD_REQUEST, error.body_text()))?;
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

pub(crate) fn required<T>(
    lookup: anyhow::Result<Option<T>>, status: StatusCode, missing: &'static str,
) -> ApiResult<T> {
    lookup.map_err(fail)?.ok_or_else(|| answer(status, missing))
}

pub(crate) fn ok() -> Response {
    Json(json!({ "ok": true })).into_response()
}

pub(crate) fn record(id: i64) -> Response {
    Json(json!({ "ok": true, "id": id })).into_response()
}

pub(crate) fn empty(result: anyhow::Result<()>) -> Response {
    result.map_or_else(fail, |()| StatusCode::NO_CONTENT.into_response())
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

// RSS permits tabs and line breaks. Badges need one printable line;
// their width is measured on the original characters, never on entities.
pub(super) fn markup(input: &str, apostrophe: &str, mut include: impl FnMut(char) -> bool) -> String {
    let mut out = String::with_capacity(input.len() + 16);
    for ch in input.chars().filter(|&c| include(c)) {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str(apostrophe),
            other => out.push(other),
        }
    }
    out
}
