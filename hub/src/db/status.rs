//! Public status pages, incidents, visitor webhook subscribers, and VAPID Web Push subscriptions.

use super::sql::*;
use std::net::{IpAddr, Ipv6Addr};

use ring::hmac;

use super::models::{
    format_id_csv, mask_subscriber_target, IncidentInput,
    IncidentRow, StatusPageInput, StatusPageRow, StatusSubscriberRow, WebPushSubRow,
};
use super::schema::next_id;

fn subscription_limit(
    conn: &Connection,
    count: &str,
    filter: &str,
    cap: i64,
    message: &str,
) -> Result<()> {
    let total: i64 = conn.prepare_cached(count)?.query_row([filter], |row| row.get(0))?;
    if total >= cap {
        refuse!("{message}");
    }
    Ok(())
}

impl Db {
    pub const MAX_STATUS_PAGES: i64 = 32;
    pub const MAX_INCIDENTS: i64 = 200;
    pub const MAX_STATUS_SUBSCRIBERS_PER_PAGE: i64 = 100;
    pub const MAX_STATUS_SUBSCRIBERS_GLOBAL: i64 = 1000;
    pub const MAX_STATUS_SUBSCRIBERS_PER_SOURCE: i64 = 5;
    pub const MAX_WEBPUSH_SUBS: i64 = 500;
    pub const MAX_WEBPUSH_SUBS_PER_SOURCE: i64 = 10;

    pub fn status_pages(&self) -> Result<Vec<StatusPageRow>> {
        read_rows(&self.reader(), StatusPageRow::ORDERED, [], StatusPageRow::decode)
    }

    pub fn status_page_by_slug(&self, slug: &str) -> Result<Option<StatusPageRow>> {
        read_optional(&self.reader(), StatusPageRow::BY_SLUG, [slug], StatusPageRow::decode)
    }

    pub fn status_page_by_domain(&self, domain: &str) -> Result<Option<StatusPageRow>> {
        let domain = domain.trim().to_ascii_lowercase();
        if domain.is_empty() {
            return Ok(None);
        }
        read_optional(&self.reader(), StatusPageRow::BY_DOMAIN, [domain], StatusPageRow::decode)
    }

    pub fn create_status_page(&self, input: &StatusPageInput) -> Result<i64> {
        self.create_record("status_page", |tx| Self::create_status_page_in(tx, input))
    }

    pub(crate) fn create_status_page_in(tx: &Transaction<'_>, input: &StatusPageInput) -> Result<i64> {
        let node_csv = format_id_csv(input.node_ids.as_deref().unwrap_or_default());
        let domain = input.custom_domain.trim().to_ascii_lowercase();
        super::check_capacity(tx, "status_page", Self::MAX_STATUS_PAGES, |cap| format!("状态页最多创建 {cap} 个"))?;
        Self::ensure_domain_available(tx, &domain, None)?;
        let id = next_id(tx, "status_page")?;
        tx.execute(
            "INSERT INTO status_page (id, slug, title, subtitle, logo_url, groups, node_ids, show_hardware, show_matrix, custom_domain, created_at) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
            params![id, input.slug, input.title, input.subtitle, input.logo_url, input.groups.as_deref().unwrap_or_default(), node_csv, i64::from(input.show_hardware), i64::from(input.show_matrix), domain, Utc::now().timestamp()],
        )
        .map_err(super::constraint("该状态页路径 slug 已被占用"))?;
        Ok(id)
    }

    pub fn update_status_page(&self, id: i64, input: &StatusPageInput) -> Result<bool> {
        self.write(TransactionBehavior::Immediate, |tx| Self::update_status_page_in(tx, id, input))
    }

    fn ensure_domain_available(conn: &Connection, domain: &str, owner: Option<i64>) -> Result<()> {
        if !domain.is_empty() {
            let sql = "SELECT 1 FROM status_page WHERE custom_domain = ?1 AND (?2 IS NULL OR id <> ?2)";
            if conn.prepare_cached(sql)?.exists(params![domain, owner])? {
                refuse!("该自定义域名已被其他状态页绑定");
            }
        }
        Ok(())
    }

    pub(crate) fn update_status_page_in(tx: &Connection, id: i64, input: &StatusPageInput) -> Result<bool> {
        let node_csv = input.node_ids.as_deref().map(format_id_csv);
        let domain = input.custom_domain.trim().to_ascii_lowercase();
        let Some(prev_slug) = Self::page_slug(tx, id)? else { return Ok(false) };
        Self::ensure_domain_available(tx, &domain, Some(id))?;
        let changed = tx
            .execute(
                "UPDATE status_page SET slug = ?2, title = ?3, subtitle = ?4, logo_url = ?5, groups = COALESCE(?6, groups), \
                 node_ids = COALESCE(?7, node_ids), show_hardware = ?8, show_matrix = ?9, custom_domain = ?10 WHERE id = ?1",
                params![id, input.slug, input.title, input.subtitle, input.logo_url, input.groups, node_csv, i64::from(input.show_hardware), i64::from(input.show_matrix), domain],
            )
            .map_err(super::constraint("该状态页路径 slug 已被占用"))?;
        if prev_slug != input.slug {
            Self::purge_status_subscriptions(tx, &prev_slug)?;
        }
        Ok(changed > 0)
    }

    fn page_slug(conn: &Connection, id: i64) -> Result<Option<String>> {
        read_optional(conn, "SELECT slug FROM status_page WHERE id = ?1", [id], |r| r.get(0))
    }

    pub fn delete_status_page(&self, id: i64) -> Result<bool> {
        self.write(TransactionBehavior::Immediate, |tx| {
            let Some(slug) = Self::page_slug(tx, id)? else { return Ok(false) };
            Self::purge_status_subscriptions(tx, &slug)?;
            Ok(tx.execute("DELETE FROM status_page WHERE id = ?1", [id])? > 0)
        })
    }

    fn purge_status_subscriptions(conn: &Connection, slug: &str) -> Result<()> {
        apply_sql(conn, "DELETE FROM status_subscriber WHERE page_slug = ?1", [slug])?;
        apply_sql(conn, "DELETE FROM webpush_subscription WHERE scope = 'status:' || ?1", [slug])?;
        apply_sql(conn, "DELETE FROM webpush_sub WHERE scope = ?1 AND scope <> 'admin'", [slug])
    }

    pub fn incidents(&self) -> Result<Vec<IncidentRow>> {
        read_rows(&self.reader(), IncidentRow::RECENT, [], IncidentRow::decode)
    }

    pub fn public_incidents(&self, slug: Option<&str>, now: i64) -> Result<Vec<IncidentRow>> {
        let snapshot = self.reader();
        match slug {
            Some(page) => read_rows(&snapshot, IncidentRow::PAGE, [page], IncidentRow::decode),
            None => read_rows(&snapshot, IncidentRow::PUBLIC, [now.saturating_sub(86_400)], IncidentRow::decode),
        }
    }

    pub fn create_incident(&self, input: &IncidentInput) -> Result<i64> {
        let now = Utc::now().timestamp();
        let resolved_at = if input.status == "resolved" { now } else { 0 };
        let node_csv = format_id_csv(input.node_ids.as_deref().unwrap_or_default());
        self.create_record("incident", |tx| {
            let count: i64 = tx.query_row("SELECT COUNT(*) FROM incident", [], |r| r.get(0))?;
            if count >= Self::MAX_INCIDENTS {
                apply_sql(
                    tx,
                    "DELETE FROM incident WHERE id NOT IN (SELECT id FROM incident ORDER BY id DESC LIMIT ?1)",
                    [Self::MAX_INCIDENTS - 1],
                )?;
            }
            let id = next_id(tx, "incident")?;
            apply_sql(
                tx,
                "INSERT INTO incident (id, title, body, severity, status, page_slug, node_ids, created_at, updated_at, resolved_at) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
                params![id, input.title, input.body, input.severity, input.status, input.page_slug, node_csv, now, now, resolved_at],
            )?;
            Ok(id)
        })
    }

    pub fn update_incident(&self, id: i64, input: &IncidentInput) -> Result<bool> {
        let now = Utc::now().timestamp();
        let node_csv = input.node_ids.as_deref().map(format_id_csv);
        let resolved = input.status == "resolved";
        let changed = self.conn().execute(
            "UPDATE incident
             SET title = ?2, body = ?3, severity = ?4, status = ?5, page_slug = ?6,
                 node_ids = COALESCE(?7, node_ids), updated_at = ?8,
                 resolved_at = CASE WHEN ?9 AND resolved_at = 0 THEN ?8 WHEN NOT ?9 THEN 0 ELSE resolved_at END
             WHERE id = ?1",
            params![id, input.title, input.body, input.severity, input.status, input.page_slug, node_csv, now, resolved],
        )?;
        Ok(changed > 0)
    }

    pub fn delete_incident(&self, id: i64) -> Result<bool> {
        Ok(self.conn().execute("DELETE FROM incident WHERE id = ?1", [id])? > 0)
    }

    pub fn status_subscribers(&self, page_slug: Option<&str>) -> Result<Vec<StatusSubscriberRow>> {
        let conn = self.reader();
        let decode = |r: &rusqlite::Row<'_>| -> rusqlite::Result<StatusSubscriberRow> {
            let sealed: String = r.get(3)?;
            Ok(StatusSubscriberRow {
                id: r.get(0)?,
                page_slug: r.get(1)?,
                kind: r.get(2)?,
                target: self.keyring.open(&sealed),
                target_mask: r.get(4)?,
                created_at: r.get(5)?,
            })
        };
        let sql = "SELECT id, page_slug, kind, target_enc, target_mask, created_at FROM status_subscriber";
        if let Some(slug) = page_slug {
            let filtered = format!("{sql} WHERE page_slug = ?1 OR page_slug = '' ORDER BY id DESC");
            return read_rows(&conn, &filtered, [slug], decode);
        }
        read_rows(&conn, &format!("{sql} ORDER BY id DESC"), [], decode)
    }

    fn hmac_source_bucket(&self, purpose: &str, ip: IpAddr) -> String {
        let normalized = match ip.to_canonical() {
            IpAddr::V4(v4) => v4.to_string(),
            IpAddr::V6(v6) => Ipv6Addr::from(u128::from(v6) & (!0u128 << 64)).to_string(),
        };
        let key = hmac::Key::new(hmac::HMAC_SHA256, self.keyring.raw_bytes());
        hex::encode(hmac::sign(&key, format!("{purpose}:{normalized}").as_bytes()).as_ref())
    }

    #[cfg(test)]
    pub fn create_status_subscriber(&self, page_slug: &str, kind: &str, target: &str) -> Result<i64> {
        self.insert_status_subscriber(page_slug, kind, target, "")
    }

    pub(crate) fn create_status_subscriber_from_client(
        &self,
        page_slug: &str,
        kind: &str,
        target: &str,
        source: IpAddr,
    ) -> Result<i64> {
        let digest = self.hmac_source_bucket("status-subscriber-source-v1", source);
        self.insert_status_subscriber(page_slug, kind, target, &digest)
    }

    fn insert_status_subscriber(
        &self,
        page_slug: &str,
        kind: &str,
        target: &str,
        source_hash: &str,
    ) -> Result<i64> {
        let sealed = self.keyring.seal(target)?;
        let mask = mask_subscriber_target(target);
        let mut conn = self.conn();
        let tx = conn.transaction()?;

        let duplicate = {
            let mut stmt = tx.prepare_cached(
                "SELECT id, target_enc, source_hash FROM status_subscriber WHERE page_slug = ?1 AND kind = ?2"
            )?;
            let mut rows = stmt.query((page_slug, kind))?;
            let mut found = None;
            while let Some(row) = rows.next()? {
                if self.keyring.open(row.get_ref(1)?.as_str()?) == target {
                    let id = row.get(0)?;
                    if row.get_ref(2)?.as_str()? == source_hash {
                        return Ok(id);
                    }
                    found = Some(id);
                    break;
                }
            }
            found
        };
        if !source_hash.is_empty() {
            subscription_limit(&tx, "SELECT COUNT(*) FROM status_subscriber WHERE source_hash = ?1",
                source_hash, Self::MAX_STATUS_SUBSCRIBERS_PER_SOURCE, "该来源的状态页订阅数量已达上限")?;
        }
        if let Some(id) = duplicate {
            return Ok(id);
        }
        subscription_limit(&tx, "SELECT COUNT(*) FROM status_subscriber WHERE page_slug = ?1",
            page_slug, Self::MAX_STATUS_SUBSCRIBERS_PER_PAGE, "单个状态页订阅数量已达上限")?;
        super::check_capacity(&tx, "status_subscriber", Self::MAX_STATUS_SUBSCRIBERS_GLOBAL,
            |_| "全局状态页订阅数量已达上限".to_owned())?;

        let id = next_id(&tx, "status_subscriber")?;
        apply_sql(
            &tx,
            "INSERT INTO status_subscriber (id, page_slug, kind, target_enc, target_mask, source_hash, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![id, page_slug, kind, sealed, mask, source_hash, Utc::now().timestamp()],
        )?;
        self.commit_issued(tx, "status_subscriber", id)
    }

    pub fn delete_status_subscriber(&self, id: i64) -> Result<bool> {
        Ok(self.conn().execute("DELETE FROM status_subscriber WHERE id = ?1", [id])? > 0)
    }

    pub fn webpush_subs(&self, scope: &str) -> Result<Vec<WebPushSubRow>> {
        let sql = "SELECT id, scope, endpoint, p256dh, auth, created_at
             FROM webpush_subscription w WHERE scope = ?1
               AND (?1 <> 'admin' OR EXISTS (
                   SELECT 1 FROM session s WHERE s.token_hash = w.admin_session
                     AND s.role = 'admin' AND s.expires_at > ?2 AND s.source <> ''
               )) ORDER BY id";
        read_rows(&self.reader(), sql, params![scope, Utc::now().timestamp()], |r| {
            let p256dh_enc: String = r.get(3)?;
            let auth_enc: String = r.get(4)?;
            Ok(WebPushSubRow {
                id: r.get(0)?,
                scope: r.get(1)?,
                endpoint: r.get(2)?,
                p256dh: self.keyring.open(&p256dh_enc),
                auth: self.keyring.open(&auth_enc),
                created_at: r.get(5)?,
            })
        })
    }

    pub fn upsert_webpush_sub(
        &self,
        scope: &str,
        endpoint: &str,
        p256dh: &str,
        auth: &str,
        session: Option<&str>,
    ) -> Result<i64> {
        self.save_webpush_sub(scope, endpoint, p256dh, auth, session, "")
    }

    pub(crate) fn upsert_webpush_sub_from_client(
        &self,
        scope: &str,
        endpoint: &str,
        p256dh: &str,
        auth: &str,
        source: IpAddr,
    ) -> Result<i64> {
        let digest = self.hmac_source_bucket("webpush-subscription-source-v1", source);
        self.save_webpush_sub(scope, endpoint, p256dh, auth, None, &digest)
    }

    fn save_webpush_sub(
        &self,
        scope: &str,
        endpoint: &str,
        p256dh: &str,
        auth: &str,
        session: Option<&str>,
        source_hash: &str,
    ) -> Result<i64> {
        let p256dh_enc = self.keyring.seal(p256dh)?;
        let auth_enc = self.keyring.seal(auth)?;
        self.write(TransactionBehavior::Immediate, |tx| {
            let now = Utc::now().timestamp();
            let is_admin = scope == "admin";

            if !is_admin {
                let Some(slug) = scope.strip_prefix("status:") else {
                    refuse!("状态页不存在");
                };
                let exists: bool =
                    tx.query_row("SELECT EXISTS(SELECT 1 FROM status_page WHERE slug = ?1)", [slug], |r| r.get(0))?;
                if !exists {
                    refuse!("状态页不存在");
                }
            }

            let owner_sess = session.filter(|_| is_admin).unwrap_or_default();
            if is_admin {
                let valid_admin: bool = tx.query_row(
                    "SELECT EXISTS(SELECT 1 FROM session WHERE token_hash = ?1 AND expires_at > ?2
                        AND role = 'admin' AND source <> '')",
                    params![owner_sess, now],
                    |r| r.get(0),
                )?;
                if !valid_admin {
                    refuse!("订阅管理端告警需要管理员会话");
                }
            }

            apply_sql(
                tx,
                "DELETE FROM webpush_subscription WHERE scope = 'admin' AND NOT EXISTS (
                     SELECT 1 FROM session s WHERE s.token_hash = admin_session
                       AND s.role = 'admin' AND s.expires_at > ?1 AND s.source <> ''
                 )",
                [now],
            )?;

            let existing: Option<(i64, String)> = read_optional(
                tx,
                "SELECT id, auth FROM webpush_subscription WHERE scope = ?1 AND endpoint = ?2",
                (scope, endpoint),
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?;
            if let Some((id, stored_auth)) = existing {
                if !crate::auth::constant_eq(self.keyring.open(&stored_auth).as_bytes(), auth.as_bytes()) {
                    refuse!("订阅密钥与现有端点不符");
                }
                apply_sql(
                    tx,
                    "UPDATE webpush_subscription SET p256dh = ?2, auth = ?3, admin_session = ?4 WHERE id = ?1",
                    params![id, p256dh_enc, auth_enc, owner_sess],
                )?;
                return Ok(id);
            }

            if !is_admin && !source_hash.is_empty() {
                subscription_limit(tx,
                    "SELECT COUNT(*) FROM webpush_subscription WHERE scope <> 'admin' AND source_hash = ?1",
                    source_hash, Self::MAX_WEBPUSH_SUBS_PER_SOURCE, "该来源的 Web Push 订阅数量已达上限")?;
            }

            let (total, per_scope): (i64, i64) = tx.query_row(
                "SELECT COUNT(*), COUNT(*) FILTER (WHERE scope = ?2)
                 FROM webpush_subscription WHERE (scope = 'admin') = ?1",
                (is_admin, scope),
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?;
            let (total_cap, scope_cap) = if is_admin { (32, 32) } else { (Self::MAX_WEBPUSH_SUBS, 100) };
            if total >= total_cap || per_scope >= scope_cap {
                refuse!("该范围的 Web Push 订阅数量已达上限");
            }

            let id = next_id(tx, "webpush_subscription")?;
            let stored_src = if is_admin { "" } else { source_hash };
            apply_sql(
                tx,
                "INSERT INTO webpush_subscription (id, scope, endpoint, p256dh, auth, admin_session, source_hash, created_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                params![id, scope, endpoint, p256dh_enc, auth_enc, owner_sess, stored_src, now],
            )?;
            Ok(id)
        })
    }

    pub fn webpush_delivery_allowed(&self, id: i64) -> Result<bool> {
        Ok(self.reader().query_row(
            "SELECT EXISTS(
               SELECT 1 FROM webpush_subscription w WHERE w.id = ?1 AND (
                   (w.scope LIKE 'status:%' AND EXISTS (SELECT 1 FROM status_page WHERE slug = substr(w.scope, 8)))
                   OR (w.scope = 'admin' AND EXISTS (
                       SELECT 1 FROM session s WHERE s.token_hash = w.admin_session
                         AND s.role = 'admin' AND s.expires_at > ?2 AND s.source <> ''
                   ))
               )
             )",
            params![id, Utc::now().timestamp()],
            |r| r.get(0),
        )?)
    }

    pub fn webpush_subscription_active(
        &self,
        scope: &str,
        endpoint: &str,
        session: Option<&str>,
        current_auth: &str,
    ) -> Result<bool> {
        Ok(self.owned_subscription(&self.reader(), scope, endpoint, session, current_auth)?.is_some())
    }

    fn owned_subscription(
        &self, conn: &Connection, scope: &str, endpoint: &str, session: Option<&str>, current_auth: &str,
    ) -> Result<Option<i64>> {
        let row: Option<(i64, String)> = read_optional(
            conn,
            "SELECT id, auth FROM webpush_subscription
             WHERE scope = ?1 AND endpoint = ?2 AND (?1 <> 'admin' OR admin_session = ?3)",
            (scope, endpoint, session.unwrap_or_default()),
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        Ok(row.and_then(|(id, encrypted)| {
            crate::auth::constant_eq(self.keyring.open(&encrypted).as_bytes(), current_auth.as_bytes()).then_some(id)
        }))
    }

    pub fn unsubscribe_webpush(
        &self,
        scope: &str,
        endpoint: &str,
        session: Option<&str>,
        current_auth: &str,
    ) -> Result<()> {
        self.write(TransactionBehavior::Immediate, |tx| {
            if let Some(id) = self.owned_subscription(tx, scope, endpoint, session, current_auth)? {
                apply_sql(tx, "DELETE FROM webpush_subscription WHERE id = ?1", [id])?;
            }
            Ok(())
        })
    }

    pub fn delete_webpush_sub(&self, id: i64) -> Result<bool> {
        Ok(self.conn().execute("DELETE FROM webpush_subscription WHERE id = ?1", [id])? > 0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_page_rename_and_delete_purge_scoped_subscriptions() {
        let db = Db::memory();
        let sp_id = db
            .create_status_page(&StatusPageInput {
                slug: "vip".into(),
                title: "VIP".into(),
                ..Default::default()
            })
            .unwrap();
        db.create_status_subscriber("vip", "webhook", "https://hooks.example.com/a").unwrap();
        let wp_id = db
            .upsert_webpush_sub("status:vip", "https://push.example.com/1", "p256", "auth-secret", None)
            .unwrap();
        assert!(db.webpush_delivery_allowed(wp_id).unwrap());

        db.update_status_page(
            sp_id,
            &StatusPageInput { slug: "vip2".into(), title: "VIP2".into(), ..Default::default() },
        )
        .unwrap();
        assert!(db.status_subscribers(Some("vip")).unwrap().is_empty());
        assert!(!db.webpush_delivery_allowed(wp_id).unwrap());
    }
}
