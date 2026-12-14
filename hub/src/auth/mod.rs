//! Authentication subsystem: sessions, Argon2 login & throttling, GitHub/OIDC SSO,
//! TOTP 2FA, WebAuthn Passkeys, and RBAC sub-account management.

mod oauth;
mod passkey;
mod session;
mod totp;
mod users;

pub(crate) use crate::api::Admin;
pub(crate) use oauth::{
    allowed_logins, bound_id, github_callback, github_enabled, github_id, github_start,
    keep_listed, oidc_callback, oidc_enabled, oidc_issuer_url, oidc_name, oidc_start, GITHUB_IDS,
};
pub(crate) use passkey::{
    delete_passkey, list_passkeys, passkey_login_finish, passkey_login_start,
    passkey_register_finish, passkey_register_start, Challenges,
};
pub(crate) use session::{
    authed, client_ip, has_conflicting_ip_headers, CLIENT_IP, constant_eq, current_session, hash_password, save_panel_settings,
    issued_at, login, logout, node_ip, proxy_ip_secret_from_env, random_token, session_user,
    sha256, with_cookies, Throttle,
};
pub(crate) use totp::{totp_disable, totp_enable, totp_enabled, totp_setup};
pub(crate) use users::{delete_user, list_users, save_user};

#[cfg(test)]
pub(crate) use session::COOKIE;
