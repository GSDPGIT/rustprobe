//! Authentication subsystem: sessions, Argon2 login & throttling, GitHub/OIDC SSO,
//! TOTP 2FA, WebAuthn Passkeys, and RBAC sub-account management.

fn viewer_default() -> String {
    "viewer".to_owned()
}

input_models! {
    pub(crate) LoginBody {
        username: Option<String>,
        password: String,
        totp_code: Option<String>,
    }
    pub(crate) PasskeyRegisterFinishBody {
        name: String => (default),
        credential_id: String,
        client_data_json: String,
        attestation_object: Option<String>,
        public_key: Option<String> => (default, alias = "public_key_spki"),
        public_key_alg: Option<i64> => (default, alias = "alg"),
        authenticator_data: Option<String>,
    }
    pub(crate) PasskeyLoginFinishBody {
        credential_id: String,
        authenticator_data: String,
        client_data_json: String,
        signature: String,
    }
    pub(crate) PanelUserBody {
        username: String,
        password: String => (default),
        role: String => (default = "viewer_default"),
        allowed_groups: String => (default),
    }
    pub(crate) TotpEnableBody {
        secret: String,
        code: String,
    }
}

mod oauth;
mod passkey;
mod session;
mod totp;
mod users;

pub(crate) use crate::api::Admin;
pub(crate) use oauth::{
    allowed_logins, bound_id, github_callback, github_enabled, github_id, github_start, keep_listed,
    oidc_callback, oidc_enabled, oidc_issuer_url, oidc_name, oidc_start, GITHUB_IDS,
};
pub(crate) use passkey::{
    delete_passkey, list_passkeys, passkey_login_finish, passkey_login_start, passkey_register_finish,
    passkey_register_start,
};
pub(crate) use session::{
    authed, client_ip, constant_eq, current_session, has_conflicting_ip_headers, hash_password, issued_at,
    login, logout, node_ip, proxy_ip_secret_from_env, random_token, save_panel_settings, secure_request,
    session_user, sha256, with_cookies, Throttle, CLIENT_IP,
};
pub(crate) use totp::{totp_disable, totp_enable, totp_enabled, totp_setup};
pub(crate) use users::{delete_user, list_users, save_user};

#[cfg(test)]
pub(crate) use session::COOKIE;

// Password and passkey attempts share the same failure budget; the replay
// lock and outstanding challenges belong to that particular Hub, too.
#[derive(Default)]
pub(crate) struct LoginState {
    throttle: Throttle,
    challenges: passkey::Challenges,
    totp_step_lock: std::sync::Mutex<()>,
}

mod flow {
    pub(super) use super::session::{client_ip, configured_site, constant_eq, is_loopback, Throttle};
    pub(super) use crate::{api::endpoint::*, Shown};
    pub(super) use anyhow::{anyhow, Context, Result};
    pub(super) use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
    pub(super) use sha2::{Digest, Sha256};
    pub(super) use tokio::sync::Semaphore;
    pub(super) use std::{
        collections::HashMap,
        sync::{Mutex, OnceLock},
        time::{Duration, Instant},
    };

    // Independent start budgets per flow, separate from failed logins.
    pub(super) fn admit_start(
        limiter: &'static OnceLock<Throttle>,
        app: &App,
        headers: &HeaderMap,
        remote: std::net::IpAddr,
    ) -> bool {
        let ip = client_ip(app, headers, remote);
        limiter.get_or_init(Throttle::default).allow_burst(ip, 20, Duration::from_secs(60))
    }
}

#[cfg(test)]
mod fixture {
    use crate::api::endpoint::*;
    use super::{session::login, LoginBody};

    pub fn peer(app: &Shared, headers: HeaderMap) -> PeerRequest {
        (State(app.clone()), ConnectInfo("198.51.100.7:40000".parse().unwrap()), headers)
    }

    pub async fn password(app: &Shared, user: Option<&str>, secret: &str) -> Response {
        let body = LoginBody { username: user.map(str::to_owned), password: secret.into(), totp_code: None };
        login(peer(app, HeaderMap::new()), Json(body)).await.into_response()
    }

    pub fn cookies(response: &Response) -> impl Iterator<Item = &str> {
        response.headers().get_all(header::SET_COOKIE).iter().map(|v| v.to_str().unwrap())
    }

    pub fn session(response: &Response) -> HeaderMap {
        assert_eq!(response.status(), StatusCode::OK);
        let first = cookies(response).next().expect("missing session").split(';').next().unwrap();
        HeaderMap::from_iter([(header::COOKIE, first.parse().unwrap())])
    }
}
