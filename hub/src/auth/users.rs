//! RBAC panel sub-account CRUD handlers (`/api/users`).

use axum::extract::Path;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde::Deserialize;

use super::session::hash_password;
use crate::api::{answer, fail, Admin, BodyResult};
use crate::db::PanelUserInput;

fn viewer_default() -> String {
    "viewer".to_owned()
}

#[derive(Deserialize)]
pub struct PanelUserBody {
    pub username: String,
    #[serde(default)]
    pub password: String,
    #[serde(default = "viewer_default")]
    pub role: String,
    #[serde(default)]
    pub allowed_groups: String,
}

fn check_user_fields(
    raw_name: &str,
    raw_role: &str,
    raw_groups: &str,
) -> Result<(String, String, String), Response> {
    let uname = raw_name.trim().to_ascii_lowercase();
    let valid_chars = uname
        .bytes()
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'-' | b'_' | b'.'));
    if !(2..=32).contains(&uname.len()) || uname == "admin" || !valid_chars {
        return Err(answer(
            StatusCode::BAD_REQUEST,
            "子账号用户名需为 2-32 位字母/数字/下划线/短横线，且不能为 admin",
        ));
    }
    let role = raw_role.trim().to_ascii_lowercase();
    if !matches!(role.as_str(), "admin" | "operator" | "viewer") {
        return Err(answer(StatusCode::BAD_REQUEST, "角色必须为 admin、operator 或 viewer"));
    }
    if raw_groups.len() > 512 || raw_groups.chars().any(char::is_control) {
        return Err(answer(StatusCode::BAD_REQUEST, "授权分组列表长度不合法"));
    }
    let groups = if raw_groups.trim() == "*" {
        "*".to_owned()
    } else {
        raw_groups
            .split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join(",")
    };
    Ok((uname, role, groups))
}

fn check_password_len(pw: &str) -> Result<(), Response> {
    if pw.chars().count() < 10 || pw.len() > 256 {
        return Err(answer(StatusCode::BAD_REQUEST, "子账号密码长度需在 10 到 256 位之间"));
    }
    Ok(())
}

pub async fn list_users(Admin(app): Admin) -> Response {
    match app.db.panel_users() {
        Ok(list) => Json(list).into_response(),
        Err(err) => fail(err),
    }
}

pub async fn save_user(
    Admin(app): Admin,
    target: Option<Path<i64>>,
    body: BodyResult<PanelUserBody>,
) -> Response {
    let Json(input) = match body {
        Ok(v) => v,
        Err(err) => return answer(StatusCode::BAD_REQUEST, err.body_text()),
    };
    let (uname, role, groups) = match check_user_fields(&input.username, &input.role, &input.allowed_groups) {
        Ok(v) => v,
        Err(res) => return res,
    };
    let pw_hash = if target.is_some() && input.password.is_empty() {
        None
    } else {
        if let Err(res) = check_password_len(&input.password) {
            return res;
        }
        let pw = input.password;
        match tokio::task::spawn_blocking(move || hash_password(&pw)).await {
            Ok(Ok(h)) => Some(h),
            Ok(Err(err)) => return fail(err),
            Err(err) => return fail(err),
        }
    };
    if let Some(Path(id)) = target {
        let patch = PanelUserInput {
            username: uname,
            password_hash: pw_hash,
            role,
            allowed_groups: groups,
        };
        return crate::api::changed(app.db.update_panel_user(id, &patch), None);
    }
    let Some(hashed) = pw_hash else {
        return answer(StatusCode::BAD_REQUEST, "请填写密码");
    };
    match app.db.create_panel_user(&uname, &hashed, &role, &groups) {
        Ok(id) => crate::api::saved(id),
        Err(err) => fail(err),
    }
}

pub async fn delete_user(Admin(app): Admin, Path(id): Path<i64>) -> Response {
    crate::api::changed(app.db.delete_panel_user(id), None)
}

#[cfg(test)]
mod tests {
    use axum::extract::{ConnectInfo, State};
    use axum::http::{header, HeaderMap};

    use super::*;
    use crate::auth::session::{authed, login, session_user, LoginBody, GATE_LOCK};

    #[tokio::test]
    async fn rbac_user_creation_and_scoped_login() {
        let _guard = GATE_LOCK.lock().await;
        let app = std::sync::Arc::new(crate::App::for_test(crate::db::Db::open(":memory:").unwrap()));
        let res = save_user(
            Admin(app.clone()),
            None,
            Ok(Json(PanelUserBody {
                username: "Ops_Alice".into(),
                password: "operator-password-123".into(),
                role: "operator".into(),
                allowed_groups: "APAC, Homelab".into(),
            })),
        )
        .await;
        assert_eq!(res.status(), StatusCode::OK);

        let peer = ConnectInfo("198.51.100.7:40000".parse().unwrap());
        let ok = login(
            State(app.clone()),
            peer,
            HeaderMap::new(),
            Json(LoginBody {
                username: Some("ops_alice".into()),
                password: "operator-password-123".into(),
                totp_code: None,
            }),
        )
        .await;
        assert_eq!(ok.status(), StatusCode::OK);
        let raw_cookie = ok.headers()[header::SET_COOKIE].to_str().unwrap().to_owned();
        let mut h = HeaderMap::new();
        h.insert(header::COOKIE, raw_cookie.split(';').next().unwrap().parse().unwrap());
        let meta = session_user(&app, &h).unwrap();
        assert_eq!((meta.role.as_str(), meta.username.as_str(), meta.allowed_groups.as_str()), ("operator", "ops_alice", "APAC,Homelab"));
        assert!(!authed(&app, &h));
    }
}
