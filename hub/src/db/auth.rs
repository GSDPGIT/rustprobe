//! Session management, password rotation, WebAuthn passkeys, scoped API keys, and RBAC sub-accounts.

use std::sync::atomic::Ordering;

use anyhow::Result;
use chrono::Utc;
use rusqlite::{params, OptionalExtension, Row, TransactionBehavior};

use super::models::{
    ApiKeyInfo, CreatedApiKey, PanelUserInput, PanelUserRecord, PanelUserRow, PasskeyInfo,
    PasskeyRecord, SessionMeta,
};
use super::schema::{is_encrypted_setting, next_id, setting, sha256_hex};
use super::Db;

fn decode_session_meta(row: &Row<'_>) -> rusqlite::Result<SessionMeta> {
    Ok(SessionMeta { expires_at: row.get(0)?, user_id: row.get(1)?, username: row.get(2)?, role: row.get(3)?, allowed_groups: row.get(4)? })
}

impl Db {
    pub const MAX_PASSKEYS: i64 = 32;
    pub const MAX_API_KEYS: i64 = 64;
    pub const MAX_PANEL_USERS: i64 = 64;

    #[cfg(test)]
    pub fn create_session(&self, token_hash: &str, expires_at: i64) -> Result<()> {
        self.create_user_session(token_hash, expires_at, 0, "admin", "admin", "")
    }

    #[cfg(test)]
    pub fn create_user_session(
        &self,
        token_hash: &str,
        expires_at: i64,
        user_id: i64,
        username: &str,
        role: &str,
        allowed_groups: &str,
    ) -> Result<()> {
        self.conn().execute(
            "INSERT INTO session (token_hash, expires_at, user_id, username, role, allowed_groups, source)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, 'test')",
            params![token_hash, expires_at, user_id, username, role, allowed_groups],
        )?;
        Ok(())
    }

    pub fn auth_setting(&self, key: &str) -> Result<Option<String>> {
        Ok(setting(&self.auth_reader(), key)?
            .map(|val| if is_encrypted_setting(key) { self.keyring.open(&val) } else { val }))
    }

    pub fn create_password_session(&self, token_hash: &str, expires_at: i64, expected_hash: &str) -> Result<bool> {
        Self::insert_password_session(&self.conn(), token_hash, expires_at, expected_hash)
    }

    pub(super) fn insert_password_session(
        conn: &rusqlite::Connection,
        token_hash: &str,
        expires_at: i64,
        expected_hash: &str,
    ) -> Result<bool> {
        let inserted = conn.execute(
            "INSERT INTO session (token_hash, expires_at, user_id, username, role, source)
             SELECT ?1, ?2, 0, 'admin', 'admin', 'password'
             WHERE EXISTS (SELECT 1 FROM setting WHERE key = 'admin_password_hash' AND value = ?3)",
            params![token_hash, expires_at, expected_hash],
        )?;
        Ok(inserted > 0)
    }

    pub fn create_verified_user_session(
        &self,
        token_hash: &str,
        expires_at: i64,
        user_id: i64,
        expected_name: &str,
        expected_hash: &str,
    ) -> Result<Option<SessionMeta>> {
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let inserted = tx.execute(
            "INSERT INTO session (token_hash, expires_at, user_id, username, role, allowed_groups, source)
             SELECT ?1, ?2, id, username, role, allowed_groups, 'password'
             FROM panel_user WHERE id = ?3 AND username = ?4 AND password_hash = ?5",
            params![token_hash, expires_at, user_id, expected_name, expected_hash],
        )?;
        let meta = if inserted > 0 {
            Some(tx.query_row(
                "SELECT expires_at, user_id, username, role, allowed_groups FROM session WHERE token_hash = ?1",
                [token_hash],
                decode_session_meta,
            )?)
        } else {
            None
        };
        tx.commit()?;
        Ok(meta)
    }

    pub fn create_sso_session(
        &self,
        token_hash: &str,
        expires_at: i64,
        provider: &str,
        subject: &str,
        expected_epoch: &str,
    ) -> Result<bool> {
        let inserted = self.conn().execute(
            "INSERT INTO session (token_hash, expires_at, user_id, username, role, source, source_id)
             SELECT ?1, ?2, 0, 'admin', 'admin', ?3, ?4
             WHERE COALESCE((SELECT value FROM setting WHERE key = ?3 || '_session_epoch'), '') = ?5",
            params![token_hash, expires_at, provider, subject, expected_epoch],
        )?;
        Ok(inserted > 0)
    }

    pub fn create_passkey_session(
        &self,
        token_hash: &str,
        expires_at: i64,
        id: i64,
        public_key: &[u8],
        sign_count: i64,
    ) -> Result<bool> {
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let matched = tx.execute(
            "UPDATE passkey SET sign_count = ?2, last_used = ?3
             WHERE id = ?1 AND public_key = ?4 AND ((sign_count = 0 AND ?2 = 0) OR sign_count < ?2)",
            params![id, sign_count, Utc::now().timestamp(), public_key],
        )?;
        if matched == 0 {
            return Ok(false);
        }
        tx.execute(
            "INSERT INTO session (token_hash, expires_at, user_id, username, role, source, source_id)
             VALUES (?1, ?2, 0, 'admin', 'admin', 'passkey', ?3)",
            params![token_hash, expires_at, id.to_string()],
        )?;
        tx.commit()?;
        Ok(true)
    }

    pub fn session_meta(&self, token_hash: &str) -> Option<SessionMeta> {
        self.auth_reader()
            .prepare_cached(
                "SELECT expires_at, user_id, username, role, allowed_groups
                 FROM session WHERE token_hash = ?1 AND expires_at > ?2 AND source <> ''",
            )
            .ok()?
            .query_row(params![token_hash, Utc::now().timestamp()], decode_session_meta)
            .optional()
            .ok()
            .flatten()
    }

    pub fn session_valid(&self, token_hash: &str) -> bool {
        self.session_meta(token_hash).is_some()
    }

    pub fn sessions(&self) -> Result<Vec<(String, i64)>> {
        let conn = self.auth_reader();
        let mut stmt = conn.prepare_cached(
            "SELECT token_hash, expires_at FROM session WHERE expires_at > ?1 AND source <> ''
             ORDER BY expires_at DESC, token_hash",
        )?;
        let rows = stmt.query_map([Utc::now().timestamp()], |r| Ok((r.get(0)?, r.get(1)?)))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn drop_session(&self, token_hash: &str) -> Result<()> {
        self.conn().execute("DELETE FROM session WHERE token_hash = ?1", [token_hash])?;
        Ok(())
    }

    pub fn replace_password(&self, hash: &str) -> Result<()> {
        self.apply_settings(&[], Some(super::PasswordChange { digest: hash, replacement: None }))
    }

    pub fn expire_sessions(&self) -> Result<()> {
        self.conn()
            .execute("DELETE FROM session WHERE expires_at <= ?1", [Utc::now().timestamp()])?;
        Ok(())
    }

    pub fn has_passkeys(&self) -> bool {
        self.has_passkeys.load(Ordering::Relaxed)
    }

    pub fn passkeys(&self) -> Result<Vec<PasskeyInfo>> {
        let conn = self.conn();
        let mut stmt = conn.prepare_cached("SELECT id, name, created_at, last_used FROM passkey ORDER BY id")?;
        let rows = stmt.query_map([], |r| {
            Ok(PasskeyInfo { id: r.get(0)?, name: r.get(1)?, created_at: r.get(2)?, last_used: r.get(3)? })
        })?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    pub fn passkey_cred_ids(&self) -> Result<Vec<String>> {
        let conn = self.conn();
        let mut stmt = conn.prepare_cached("SELECT cred_id FROM passkey ORDER BY id")?;
        let rows = stmt.query_map([], |r| r.get(0))?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    pub fn passkey_by_cred_id(&self, cred_id: &str) -> Result<Option<PasskeyRecord>> {
        Ok(self.conn().prepare_cached("SELECT id, name, alg, public_key, sign_count FROM passkey WHERE cred_id = ?1")?
            .query_row([cred_id], |r| Ok(PasskeyRecord { id: r.get(0)?, name: r.get(1)?, alg: r.get(2)?, public_key: r.get(3)?, sign_count: r.get(4)? }))
            .optional()?)
    }

    pub fn insert_passkey(&self, name: &str, cred_id: &str, alg: i64, public_key: &[u8], sign_count: i64) -> Result<i64> {
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        if tx.query_row("SELECT COUNT(*) FROM passkey", [], |r| r.get::<_, i64>(0))? >= Self::MAX_PASSKEYS {
            refuse!("Passkey 最多绑定 {} 把", Self::MAX_PASSKEYS);
        }
        let id = next_id(&tx, "passkey")?;
        tx.execute(
            "INSERT INTO passkey (id, name, cred_id, alg, public_key, sign_count, created_at, last_used) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 0)",
            params![id, name, cred_id, alg, public_key, sign_count, Utc::now().timestamp()],
        )
        .map_err(|err| match err.sqlite_error_code() {
            Some(rusqlite::ErrorCode::ConstraintViolation) => anyhow::Error::from(err).context(crate::Shown("这把安全密钥已经绑定过了".to_owned())),
            _ => err.into(),
        })?;
        tx.commit()?;
        self.settings.write().unwrap_or_else(|e| e.into_inner()).insert("passkey_id_issued".to_owned(), id.to_string());
        self.has_passkeys.store(true, Ordering::Relaxed);
        Ok(id)
    }

    pub fn delete_passkey(&self, id: i64) -> Result<bool> {
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let removed = tx.execute("DELETE FROM passkey WHERE id = ?1", [id])?;
        tx.execute("DELETE FROM session WHERE source = 'passkey' AND source_id = ?1", [id.to_string()])?;
        let remaining: bool = tx.query_row("SELECT EXISTS(SELECT 1 FROM passkey)", [], |r| r.get(0))?;
        tx.commit()?;
        self.has_passkeys.store(remaining, Ordering::Relaxed);
        Ok(removed > 0)
    }

    pub fn api_keys(&self) -> Result<Vec<ApiKeyInfo>> {
        let conn = self.reader();
        let mut stmt = conn.prepare_cached("SELECT id, name, prefix, scopes, created_at, last_used_at FROM api_key ORDER BY id DESC")?;
        let rows = stmt.query_map([], |r| Ok(ApiKeyInfo { id: r.get(0)?, name: r.get(1)?, prefix: r.get(2)?, scopes: r.get(3)?, created_at: r.get(4)?, last_used_at: r.get(5)? }))?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    pub fn create_api_key(&self, name: &str, scopes: &str) -> Result<CreatedApiKey> {
        let key_plain = format!("lp_{}", hex::encode(rand::random::<[u8; 24]>()));
        let prefix: String = key_plain.chars().take(11).collect();
        let digest = sha256_hex(&key_plain);
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        if tx.query_row("SELECT COUNT(*) FROM api_key", [], |r| r.get::<_, i64>(0))? >= Self::MAX_API_KEYS {
            refuse!("API Key 最多创建 {} 个", Self::MAX_API_KEYS);
        }
        let id = next_id(&tx, "api_key")?;
        tx.execute(
            "INSERT INTO api_key (id, name, prefix, key_hash, scopes, created_at, last_used_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, 0)",
            params![id, name, &prefix, &digest, scopes, Utc::now().timestamp()],
        )?;
        tx.commit()?;
        self.settings.write().unwrap_or_else(|e| e.into_inner()).insert("api_key_id_issued".to_owned(), id.to_string());
        Ok(CreatedApiKey { id, name: name.to_owned(), prefix, scopes: scopes.to_owned(), key: key_plain })
    }

    pub fn delete_api_key(&self, id: i64) -> Result<bool> {
        Ok(self.conn().execute("DELETE FROM api_key WHERE id = ?1", [id])? > 0)
    }

    pub fn verify_api_key(&self, raw_key: &str, required_scope: &str) -> Result<bool> {
        if !raw_key.starts_with("lp_") || raw_key.len() < 16 {
            return Ok(false);
        }
        let want = sha256_hex(raw_key);
        let found: Option<(i64, String, String, i64)> = {
            let reader = self.reader();
            let mut stmt = reader.prepare_cached(
                "SELECT id, key_hash, scopes, last_used_at FROM api_key WHERE key_hash = ?1",
            )?;
            stmt.query_row([&want], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))
                .optional()?
        };
        let Some((id, stored_hash, scopes, last_used)) = found else {
            return Ok(false);
        };
        if !crate::auth::constant_eq(stored_hash.as_bytes(), want.as_bytes()) {
            return Ok(false);
        }
        let granted = scopes
            .split(',')
            .map(str::trim)
            .any(|s| s == required_scope || s == "admin" || s == "*");
        if !granted {
            return Ok(false);
        }
        let now = Utc::now().timestamp();
        if now.saturating_sub(last_used) >= 60 {
            let _ = self
                .conn()
                .execute("UPDATE api_key SET last_used_at = ?2 WHERE id = ?1", params![id, now]);
        }
        Ok(true)
    }

    pub fn panel_users(&self) -> Result<Vec<PanelUserRow>> {
        let conn = self.reader();
        let mut stmt = conn.prepare_cached("SELECT id, username, role, allowed_groups, created_at, last_login_at FROM panel_user ORDER BY id")?;
        let rows = stmt.query_map([], |r| Ok(PanelUserRow { id: r.get(0)?, username: r.get(1)?, role: r.get(2)?, allowed_groups: r.get(3)?, created_at: r.get(4)?, last_login_at: r.get(5)? }))?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    pub fn panel_user_by_username(&self, username: &str) -> Result<Option<PanelUserRecord>> {
        let norm = username.trim().to_ascii_lowercase();
        if norm.is_empty() { return Ok(None); }
        Ok(self.reader().prepare_cached("SELECT id, username, password_hash, role, allowed_groups FROM panel_user WHERE username = ?1")?
            .query_row([norm], |r| Ok(PanelUserRecord { id: r.get(0)?, username: r.get(1)?, password_hash: r.get(2)?, role: r.get(3)?, allowed_groups: r.get(4)? }))
            .optional()?)
    }

    pub fn create_panel_user(
        &self,
        username: &str,
        password_hash: &str,
        role: &str,
        allowed_groups: &str,
    ) -> Result<i64> {
        let norm = username.trim().to_ascii_lowercase();
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        let count: i64 = tx.query_row("SELECT COUNT(*) FROM panel_user", [], |r| r.get(0))?;
        if count >= Self::MAX_PANEL_USERS {
            refuse!("子账号最多创建 {} 个", Self::MAX_PANEL_USERS);
        }
        let id = next_id(&tx, "panel_user")?;
        tx.execute(
            "INSERT INTO panel_user (id, username, password_hash, role, allowed_groups, created_at, last_login_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, 0)",
            params![id, norm, password_hash, role, allowed_groups, Utc::now().timestamp()],
        )
        .map_err(|err| match err.sqlite_error_code() {
            Some(rusqlite::ErrorCode::ConstraintViolation) => {
                anyhow::Error::from(err).context(crate::Shown("该用户名已存在".to_owned()))
            }
            _ => err.into(),
        })?;
        tx.commit()?;
        self.settings
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .insert("panel_user_id_issued".to_owned(), id.to_string());
        Ok(id)
    }

    pub fn update_panel_user(&self, id: i64, input: &PanelUserInput) -> Result<bool> {
        let norm = input.username.trim().to_ascii_lowercase();
        let rotating_pw = input.password_hash.is_some();
        let pw_hash = input.password_hash.as_deref().unwrap_or("");
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        let changed = tx
            .execute(
                "UPDATE panel_user
                 SET username = ?2,
                     password_hash = CASE WHEN ?3 THEN ?4 ELSE password_hash END,
                     role = ?5, allowed_groups = ?6
                 WHERE id = ?1",
                params![id, norm, rotating_pw, pw_hash, input.role, input.allowed_groups],
            )
            .map_err(|err| match err.sqlite_error_code() {
                Some(rusqlite::ErrorCode::ConstraintViolation) => {
                    anyhow::Error::from(err).context(crate::Shown("该用户名已存在".to_owned()))
                }
                _ => err.into(),
            })?;
        if changed == 0 {
            return Ok(false);
        }
        if rotating_pw {
            tx.execute("DELETE FROM session WHERE user_id = ?1", [id])?;
        } else {
            tx.execute(
                "UPDATE session SET username = ?2, role = ?3, allowed_groups = ?4 WHERE user_id = ?1",
                params![id, norm, input.role, input.allowed_groups],
            )?;
        }
        tx.commit()?;
        Ok(true)
    }

    pub fn touch_panel_user_login(&self, id: i64, now: i64) -> Result<()> {
        self.conn()
            .execute("UPDATE panel_user SET last_login_at = ?2 WHERE id = ?1", params![id, now])?;
        Ok(())
    }

    pub fn delete_panel_user(&self, id: i64) -> Result<bool> {
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        tx.execute("DELETE FROM session WHERE user_id = ?1", [id])?;
        let removed = tx.execute("DELETE FROM panel_user WHERE id = ?1", [id])?;
        tx.commit()?;
        Ok(removed > 0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn external_password_reset_invalidates_sessions_across_instances() {
        let dir = crate::TempDir::new("auth-reset");
        let file = dir.0.join("hub.db");
        let path = file.to_str().unwrap();
        let running = Db::open(path).unwrap();
        running.replace_password("old-hash").unwrap();
        let exp = Utc::now().timestamp() + 3_600;
        assert!(running.create_password_session("sess-1", exp, "old-hash").unwrap());
        assert!(running.session_valid("sess-1"));

        let cli = Db::open(path).unwrap();
        cli.replace_password("new-hash").unwrap();
        assert!(!running.session_valid("sess-1"));
        assert!(!running.create_password_session("sess-2", exp, "old-hash").unwrap());
        assert!(running.create_password_session("sess-3", exp, "new-hash").unwrap());
    }

    #[test]
    fn scoped_api_key_and_passkey_lifecycle() {
        let db = Db::open(":memory:").unwrap();
        let created = db.create_api_key("grafana", "metrics,read").unwrap();
        assert!(db.verify_api_key(&created.key, "metrics").unwrap());
        assert!(!db.verify_api_key(&created.key, "admin").unwrap());
        assert!(db.delete_api_key(created.id).unwrap());
        assert!(!db.verify_api_key(&created.key, "metrics").unwrap());

        assert!(!db.has_passkeys());
        let pid = db.insert_passkey("YubiKey", "cred-1", -7, b"pk-bytes", 1).unwrap();
        assert!(db.has_passkeys());
        assert!(db.create_passkey_session("pk-sess", Utc::now().timestamp() + 3_600, pid, b"pk-bytes", 2).unwrap());
        assert!(db.session_valid("pk-sess"));
        assert!(db.delete_passkey(pid).unwrap());
        assert!(!db.has_passkeys());
        assert!(!db.session_valid("pk-sess"));
    }
}
