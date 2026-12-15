//! RBAC panel sub-account CRUD handlers (`/api/users`).

use super::PanelUserBody;
use crate::api::endpoint::*;
use super::session::hash_password;
use crate::api::{reply, bad, fail, Admin, BodyResult};
use crate::db::PanelUserInput;

impl PanelUserBody {
    fn validate(mut self) -> ApiResult<Self> {
        self.username = self.username.trim().to_ascii_lowercase();
        let uname = &self.username;
        let valid = |b: u8| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'-' | b'_' | b'.');
        if !(2..=32).contains(&uname.len()) || uname == "admin" || !uname.bytes().all(valid) {
            return Err(bad("子账号用户名需为 2-32 位字母/数字/下划线/短横线，且不能为 admin"));
        }
        self.role = self.role.trim().to_ascii_lowercase();
        if !matches!(self.role.as_str(), "admin" | "operator" | "viewer") {
            return Err(bad("角色必须为 admin、operator 或 viewer"));
        }
        let groups = &self.allowed_groups;
        if groups.len() > 512 || groups.chars().any(char::is_control) {
            return Err(bad("授权分组列表长度不合法"));
        }
        // The all-groups marker is already a single trimmed item.
        let items = groups.split(',').map(str::trim).filter(|group| !group.is_empty());
        self.allowed_groups = items.collect::<Vec<_>>().join(",");
        Ok(self)
    }

    async fn into_patch(self, editing: bool) -> ApiResult<PanelUserInput> {
        let Self { username, role, allowed_groups, password } = self;
        let password_hash = match password.as_str() {
            "" if editing => None,
            raw if raw.chars().count() < 10 || raw.len() > 256 => {
                return Err(bad("子账号密码长度需在 10 到 256 位之间"));
            }
            _ => Some(tokio::task::spawn_blocking(move || hash_password(&password)).await.map_err(fail)?.map_err(fail)?),
        };
        Ok(PanelUserInput { username, password_hash, role, allowed_groups })
    }
}

pub async fn list_users(Admin(app): Admin) -> Response {
    reply::json(app.db.panel_users())
}

pub async fn save_user(
    Admin(app): Admin,
    target: Option<Path<i64>>,
    body: BodyResult<PanelUserBody>,
) -> ApiResult {
    let user = reply::validated(body, PanelUserBody::validate)?;
    let patch = user.into_patch(target.is_some()).await?;
    if let Some(Path(id)) = target {
        return Ok(crate::api::changed(app.db.update_panel_user(id, &patch), None));
    }
    let hashed = patch.password_hash.as_deref().ok_or_else(|| bad("请填写密码"))?;
    app.db.create_panel_user(&patch.username, hashed, &patch.role, &patch.allowed_groups)
        .map(crate::api::saved)
        .map_err(fail)
}

pub async fn delete_user(Admin(app): Admin, Path(id): Path<i64>) -> Response {
    crate::api::changed(app.db.delete_panel_user(id), None)
}

#[cfg(test)]
#[tokio::test]
async fn rbac_user_creation_and_scoped_login() {
    use crate::auth::{fixture, session::{authed, session_user, GATE_LOCK}};
    let body: PanelUserBody = serde_json::from_str(r#"{"username":"  Ops_Alice  "}"#).unwrap();
    let user = body.validate().unwrap();
    assert_eq!(user.username, "ops_alice");
    assert_eq!(user.role, "viewer");
    assert!(user.password.is_empty() && user.allowed_groups.is_empty());
    assert!(user.into_patch(true).await.unwrap().password_hash.is_none());
    let _guard = GATE_LOCK.lock().await;
    let app = std::sync::Arc::new(crate::App::for_test(crate::db::Db::memory()));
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
    .await.into_response();
    assert_eq!(res.status(), StatusCode::OK);

    let ok = fixture::password(&app, Some("ops_alice"), "operator-password-123").await;
    let h = fixture::session(&ok);
    let meta = session_user(&app, &h).unwrap();
    assert_eq!((meta.role.as_str(), meta.username.as_str(), meta.allowed_groups.as_str()), ("operator", "ops_alice", "APAC,Homelab"));
    assert!(!authed(&app, &h));
}
