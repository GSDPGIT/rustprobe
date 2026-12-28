//! Public status pages, incidents, visitor webhook subscribers, and VAPID Web Push subscriptions.

use super::sql::*;
use std::net::{IpAddr, Ipv6Addr};
use std::sync::Arc;

use ring::hmac;

use super::models::{
    format_id_csv, mask_subscriber_target, IncidentInput,
    IncidentRow, StatusPageInput, StatusPageRow, StatusSubscriberRow, SubscriberReview, WebPushSubRow,
};
use super::schema::next_id;

/// The same endpoint, scope and proof of ownership are used for
/// registration, status reads and cancellation.
pub(crate) struct PushClaim<'a> {
    pub scope: &'a str,
    pub page_id: Option<i64>,
    pub endpoint: &'a str,
    pub auth: &'a str,
    pub session: Option<&'a str>,
}

fn check_page(conn: &Connection, slug: &str, expected: Option<i64>) -> Result<()> {
    let actual: Option<i64> = read_optional(conn, "SELECT id FROM status_page WHERE slug = ?1", [slug], |row| row.get(0))?;
    validate!(actual.is_some() && (expected.is_none() || actual == expected), "状态页已变化，请刷新后重试")
}

impl PushClaim<'_> {
    // Rotation may move an endpoint to a fresh admin session. Status and
    // cancellation must be bound to the original admin session as well.
    fn lookup(&self, db: &Db, conn: &Connection, rotating: bool) -> Result<Option<(i64, bool)>> {
        let sql = "SELECT id, auth FROM webpush_subscription WHERE scope = ?1 AND endpoint = ?2
                   AND (?3 OR ?1 <> 'admin' OR admin_session = ?4)";
        let args = (self.scope, self.endpoint, rotating, self.session.unwrap_or_default());
        read_optional(conn, sql, args, |row| {
            let secret = db.keyring.open(&row.get::<_, String>(1)?);
            Ok((row.get(0)?, crate::auth::constant_eq(secret.as_bytes(), self.auth.as_bytes())))
        })
    }
}

fn subscription_limit(
    conn: &Connection,
    count: &str,
    filter: &str,
    cap: i64,
    message: &str,
) -> Result<()> {
    let total = scalar::<i64>(conn, count, [filter])?;
    validate!(total < cap, "{message}")
}

// Bound both recipient lists at commit, before either asynchronous channel
// starts. IDs increase on registration and rotation even within one second.
pub(crate) struct PublishedIncident {
    pub id: i64,
    pub epoch: u64,
    page_slug: String,
    last_webhook: i64,
    last_push: i64,
}

impl StatusPageRow {
    pub(crate) fn revision(&self) -> Result<String> {
        Ok(super::schema::sha256_hex(&serde_json::to_string(self)?))
    }
}

impl IncidentRow {
    // updated_at alone cannot detect simultaneous edits within one second.
    pub(crate) fn revision(&self) -> Result<String> {
        Ok(super::schema::sha256_hex(&serde_json::to_string(self)?))
    }

    fn reviewed(conn: &Connection, id: i64, expected: Option<&str>) -> Result<Option<Self>> {
        let row = read_optional(conn, Self::BY_ID, [id], Self::decode)?;
        if let (Some(item), Some(revision)) = (&row, expected) {
            require!(item.revision()? == revision, "公告已被修改，请保留草稿并刷新后重新核对");
        }
        Ok(row)
    }
}

impl PublishedIncident {
    // A revision may be replaced and then reverted within a single second.
    // The in-flight publication identifies that particular commit. The row
    // check also catches deletion, retention pruning and page renames.
    pub(crate) fn current(&self, db: &Db) -> Result<bool> {
        if db.restore_epoch() != self.epoch { return Ok(false); }
        let exists: bool = scalar(&db.reader(),
            "SELECT EXISTS(SELECT 1 FROM incident WHERE id = ?1 AND page_slug = ?2)",
            (self.id, &self.page_slug))?;
        Ok(exists && super::lock(&db.pending_incidents).get(&self.id)
            .is_some_and(|entry| std::ptr::eq(entry.as_ptr(), self)) && db.restore_epoch() == self.epoch)
    }

    pub(crate) fn webhooks(&self, db: &Db, slug: &str) -> Result<Vec<StatusSubscriberRow>> {
        let mut rows = db.status_subscribers((!slug.is_empty()).then_some(slug))?;
        if slug != self.page_slug || !self.current(db)? { return Ok(Vec::new()); }
        rows.retain(|row| row.kind == "webhook" && row.id <= self.last_webhook);
        Ok(rows)
    }

    pub(crate) fn devices(&self, db: &Db, slug: &str) -> Result<Vec<WebPushSubRow>> {
        let mut rows = db.webpush_subs(&format!("status:{slug}"))?;
        if slug != self.page_slug || !self.current(db)? { return Ok(Vec::new()); }
        rows.retain(|row| row.id <= self.last_push);
        Ok(rows)
    }
}

impl IncidentInput {
    // Missing node IDs preserve associations on update; an explicit empty list clears them.
    fn persist(&self, db: &Connection, sql: &str, id: i64) -> Result<bool> {
        let links = self.node_ids.as_deref().map(format_id_csv);
        apply_changed(db, sql, (id, &self.title, &self.body, &self.severity, &self.status,
                                &self.page_slug, links, crate::unix_now(), self.status == "resolved"))
    }
}

impl Db {
    projections_api! {
        reader Vec status_pages() => StatusPageRow::ORDERED;
        reader Option status_page_by_slug(slug: &str) => StatusPageRow::BY_SLUG;
        reader Vec incidents() => IncidentRow::RECENT;
        reader Vec subscriber_reviews() => SubscriberReview::ORDERED;
    }

    pub(crate) const MAX_STATUS_PAGES: i64 = 32;
    pub(crate) const MAX_INCIDENTS: i64 = 200;
    pub(crate) const MAX_STATUS_SUBSCRIBERS_PER_PAGE: i64 = 100;
    pub(crate) const MAX_STATUS_SUBSCRIBERS_GLOBAL: i64 = 1000;
    pub(crate) const MAX_STATUS_SUBSCRIBERS_PER_SOURCE: i64 = 5;
    pub(crate) const MAX_WEBPUSH_SUBS: i64 = 500;
    pub(crate) const MAX_WEBPUSH_SUBS_PER_SOURCE: i64 = 10;

    pub(crate) fn status_page_by_domain(&self, domain: &str) -> Result<Option<StatusPageRow>> {
        let domain = domain.trim().to_ascii_lowercase();
        if domain.is_empty() {
            return Ok(None);
        }
        read_optional(&self.reader(), StatusPageRow::BY_DOMAIN, [domain], StatusPageRow::decode)
    }

    pub(crate) fn create_status_page(&self, input: &StatusPageInput) -> Result<i64> {
        self.create_record("status_page", |tx| Self::create_status_page_in(tx, input))
    }

    pub(crate) fn create_status_page_in(tx: &Transaction<'_>, input: &StatusPageInput) -> Result<i64> {
        let node_csv = format_id_csv(input.node_ids.as_deref().unwrap_or_default());
        let domain = input.custom_domain.trim().to_ascii_lowercase();
        super::check_capacity(tx, "status_page", Self::MAX_STATUS_PAGES, |cap| format!("状态页最多创建 {cap} 个"))?;
        Self::ensure_domain_available(tx, &domain, None)?;
        let id = next_id(tx, "status_page")?;
        unique_write(
            tx,
            "INSERT INTO status_page (id, slug, title, subtitle, logo_url, groups, node_ids, show_hardware, show_matrix, custom_domain, created_at) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
            params![id, input.slug, input.title, input.subtitle, input.logo_url, input.groups.as_deref().unwrap_or_default(), node_csv, i64::from(input.show_hardware), i64::from(input.show_matrix), domain, crate::unix_now()],
            "该状态页路径 slug 已被占用",
        )?;
        // Older versions left scoped incidents behind when their page was removed.
        Self::archive_incidents(tx, &input.slug)?;
        Ok(id)
    }

    pub(crate) fn update_status_page(&self, id: i64, input: &StatusPageInput) -> Result<bool> {
        self.immediate(|tx| Self::update_status_page_in(tx, id, input))
    }

    fn ensure_domain_available(conn: &Connection, domain: &str, owner: Option<i64>) -> Result<()> {
        let sql = "SELECT 1 FROM status_page WHERE custom_domain = ?1 AND (?2 IS NULL OR id <> ?2)";
        validate!(domain.is_empty() || !conn.prepare_cached(sql)?.exists((domain, owner))?,
            "该自定义域名已被其他状态页绑定")
    }

    pub(crate) fn update_status_page_in(tx: &Connection, id: i64, input: &StatusPageInput) -> Result<bool> {
        let node_csv = input.node_ids.as_deref().map(format_id_csv);
        let domain = input.custom_domain.trim().to_ascii_lowercase();
        let Some(prev_slug) = Self::reviewed_page_slug(tx, id, input.base_revision.as_deref())?
            else { return Ok(false) };
        Self::ensure_domain_available(tx, &domain, Some(id))?;
        let changed = unique_write(
            tx,
            "UPDATE status_page SET slug = ?2, title = ?3, subtitle = ?4, logo_url = ?5, groups = COALESCE(?6, groups), \
                 node_ids = COALESCE(?7, node_ids), show_hardware = ?8, show_matrix = ?9, custom_domain = ?10 WHERE id = ?1",
            params![id, input.slug, input.title, input.subtitle, input.logo_url, input.groups, node_csv, i64::from(input.show_hardware), i64::from(input.show_matrix), domain],
            "该状态页路径 slug 已被占用",
        )?;
        if prev_slug != input.slug {
            Self::archive_incidents(tx, &input.slug)?;
            apply_sql(tx, "UPDATE incident SET page_slug = ?2 WHERE page_slug = ?1 AND page_slug <> ''",
                (&prev_slug, &input.slug))?;
            Self::purge_status_subscriptions(tx, &prev_slug)?;
        }
        Ok(changed)
    }

    fn reviewed_page_slug(conn: &Connection, id: i64, expected: Option<&str>) -> Result<Option<String>> {
        let page = read_optional(conn, StatusPageRow::BY_ID, [id], StatusPageRow::decode)?;
        if let (Some(row), Some(revision)) = (&page, expected) {
            require!(row.revision()? == revision, "状态页设置已变化，请保留草稿并刷新后重新核对");
        }
        Ok(page.map(|row| row.slug))
    }

    pub(crate) fn delete_status_page(&self, id: i64, expected: Option<&str>) -> Result<bool> {
        self.immediate(|tx| {
            let Some(slug) = Self::reviewed_page_slug(tx, id, expected)? else { return Ok(false) };
            Self::archive_incidents(tx, &slug)?;
            Self::purge_status_subscriptions(tx, &slug)?;
            apply_changed(tx, "DELETE FROM status_page WHERE id = ?1", [id])
        })
    }

    // ':' cannot occur in a public slug. Keep the original path for the
    // operator without making these records global or assigning a new owner.
    fn archive_incidents(conn: &Connection, slug: &str) -> Result<()> {
        apply_sql(conn, "UPDATE incident SET page_slug = 'archived:' || page_slug WHERE page_slug = ?1 AND page_slug <> ''", [slug])
    }

    fn purge_status_subscriptions(conn: &Connection, slug: &str) -> Result<()> {
        apply_sql(conn, "DELETE FROM status_subscriber WHERE page_slug = ?1", [slug])?;
        apply_sql(conn, "DELETE FROM webpush_subscription WHERE scope = 'status:' || ?1", [slug])?;
        apply_sql(conn, "DELETE FROM webpush_sub WHERE scope = ?1 AND scope <> 'admin'", [slug])
    }

    pub(crate) fn public_incidents(&self, slug: Option<&str>, now: i64) -> Result<Vec<IncidentRow>> {
        let snapshot = self.reader();
        match slug {
            Some(page) => read_rows(&snapshot, IncidentRow::PAGE, [page], IncidentRow::decode),
            None => read_rows(&snapshot, IncidentRow::PUBLIC, [now.saturating_sub(86_400)], IncidentRow::decode),
        }
    }

    pub(crate) fn save_incident(&self, target: Option<i64>, input: &IncidentInput) -> Result<Option<Arc<PublishedIncident>>> {
        self.with_tx(TransactionBehavior::Immediate, |tx| {
            if input.page_slug.is_empty() {
                require!(input.page_id.is_none(), "全局公告不能指定状态页编号");
            } else {
                check_page(&tx, &input.page_slug, input.page_id)?;
            }
            let id = if let Some(id) = target {
                let Some(previous) = IncidentRow::reviewed(&tx, id, input.base_revision.as_deref())?
                    else { return Ok(None) };
                let matches = match &input.base_page_slug {
                    Some(base) => *base == previous.page_slug,
                    None => !previous.page_slug.starts_with("archived:"),
                };
                require!(matches, "公告展示范围已变化，请刷新后重新核对");
                let sql = "UPDATE incident SET title = ?2, body = ?3, severity = ?4, status = ?5, page_slug = ?6,
                           node_ids = COALESCE(?7, node_ids), updated_at = ?8,
                           resolved_at = CASE WHEN ?9 AND resolved_at = 0 THEN ?8 WHEN NOT ?9 THEN 0 ELSE resolved_at END
                           WHERE id = ?1";
                if !input.persist(&tx, sql, id)? { return Ok(None); }
                id
            } else {
                if super::table_size(&tx, "incident")? >= Self::MAX_INCIDENTS {
                    apply_sql(
                        &tx,
                        "DELETE FROM incident WHERE id NOT IN (SELECT id FROM incident ORDER BY id DESC LIMIT ?1)",
                        [Self::MAX_INCIDENTS - 1],
                    )?;
                }
                let id = next_id(&tx, "incident")?;
                let sql = "INSERT INTO incident (id, title, body, severity, status, page_slug, node_ids, created_at, updated_at, resolved_at)
                           VALUES (?1, ?2, ?3, ?4, ?5, ?6, COALESCE(?7, ''), ?8, ?8, CASE WHEN ?9 THEN ?8 ELSE 0 END)";
                input.persist(&tx, sql, id)?;
                id
            };
            let publication = Arc::new(PublishedIncident {
                id, epoch: self.restore_epoch(), page_slug: input.page_slug.clone(),
                last_webhook: super::schema::issued(&tx, "status_subscriber")?,
                last_push: super::schema::issued(&tx, "webpush_subscription")?,
            });
            // Keep the original publication eligible if this commit fails.
            let mut pending = super::lock(&self.pending_incidents);
            if target.is_some() { commit_value(tx, ())?; }
            else { self.commit_issued(tx, "incident", id)?; }
            pending.retain(|_, item| item.strong_count() != 0);
            pending.insert(id, Arc::downgrade(&publication));
            Ok(Some(publication))
        })
    }

    pub(crate) fn delete_incident(&self, id: i64, expected: Option<&str>) -> Result<bool> {
        self.immediate(|tx| {
            if IncidentRow::reviewed(tx, id, expected)?.is_none() { return Ok(false); }
            apply_changed(tx, "DELETE FROM incident WHERE id = ?1", [id])
        })
    }

    pub(crate) fn status_subscribers(&self, page_slug: Option<&str>) -> Result<Vec<StatusSubscriberRow>> {
        let reader = self.reader();
        let open = |row: &Row<'_>| StatusSubscriberRow::decode(row, &self.keyring);
        match page_slug {
            Some(slug) => read_rows(&reader, StatusSubscriberRow::FOR_PAGE, [slug], open),
            None => read_rows(&reader, StatusSubscriberRow::ORDERED, [], open),
        }
    }

    fn hmac_source_bucket(&self, purpose: &str, ip: IpAddr) -> String {
        let normalized = match ip.to_canonical() {
            IpAddr::V4(v4) => v4.to_string(),
            IpAddr::V6(v6) => Ipv6Addr::from(u128::from(v6) & (!0u128 << 64)).to_string(),
        };
        let key = hmac::Key::new(hmac::HMAC_SHA256, self.keyring.raw_bytes());
        hex::encode(hmac::sign(&key, format!("{purpose}:{normalized}").as_bytes()).as_ref())
    }

    pub(crate) fn create_status_subscriber_from_client(
        &self,
        page_slug: &str,
        page_id: Option<i64>,
        kind: &str,
        target: &str,
        source: IpAddr,
    ) -> Result<i64> {
        let digest = self.hmac_source_bucket("status-subscriber-source-v1", source);
        self.insert_status_subscriber(page_slug, page_id, kind, target, &digest)
    }

    fn insert_status_subscriber(
        &self,
        page_slug: &str,
        page_id: Option<i64>,
        kind: &str,
        target: &str,
        source_hash: &str,
    ) -> Result<i64> {
        let sealed = self.keyring.seal(target)?;
        let mask = mask_subscriber_target(target);
        self.with_tx(TransactionBehavior::Deferred, |tx| {
            if !page_slug.is_empty() { check_page(&tx, page_slug, page_id)?; }
            let sql = "SELECT id, target_enc, source_hash FROM status_subscriber WHERE page_slug = ?1 AND kind = ?2";
            let found = first_match(&tx, sql, (page_slug, kind), |row| {
                let plain = self.keyring.open(row.get_ref(1)?.as_str()?);
                (plain == target).then(|| Ok((row.get(0)?, row.get_ref(2)?.as_str()? == source_hash))).transpose()
            })?;
            if let Some((id, true)) = found {
                return Ok(id);
            }
            let duplicate = found.map(|(id, _)| id);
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
                params![id, page_slug, kind, sealed, mask, source_hash, crate::unix_now()],
            )?;
            self.commit_issued(tx, "status_subscriber", id)
        })
    }

    pub(crate) fn delete_status_subscriber(&self, id: i64, expected: Option<&str>) -> Result<bool> {
        self.immediate(|tx| {
            if let Some(revision) = expected {
                let Some(current) = read_optional(tx, SubscriberReview::BY_ID, [id], SubscriberReview::decode)?
                    else { return Ok(false) };
                require!(current.revision == revision, "访客订阅已变化，请刷新列表后重新核对");
            }
            apply_changed(tx, "DELETE FROM status_subscriber WHERE id = ?1", [id])
        })
    }

    // Subscription IDs are monotonic within a database. A page rename or
    // cancellation removes the old row even if the same URL subscribes again.
    pub(crate) fn incident_webhook_active(&self, id: i64, epoch: u64) -> Result<bool> {
        let conn = self.reader();
        if self.restore_epoch() != epoch { return Ok(false); }
        scalar(&conn, "SELECT EXISTS(SELECT 1 FROM status_subscriber WHERE id = ?1 AND kind = 'webhook')", [id])
    }

    pub(crate) fn webpush_subs(&self, scope: &str) -> Result<Vec<WebPushSubRow>> {
        let at = crate::unix_now();
        read_rows(&self.reader(), WebPushSubRow::ACTIVE, params![scope, at], |row| {
            WebPushSubRow::decode(row, &self.keyring)
        })
    }

    pub(crate) fn register_push(
        &self, claim: PushClaim<'_>, p256dh: &str, source: Option<IpAddr>,
    ) -> Result<i64> {
        let PushClaim { scope, endpoint, auth, session, page_id } = claim;
        let digest = source.map(|ip| self.hmac_source_bucket("webpush-subscription-source-v1", ip));
        let source_hash = digest.as_deref().unwrap_or_default();
        let p256dh_enc = self.keyring.seal(p256dh)?;
        let auth_enc = self.keyring.seal(auth)?;
        self.immediate(|tx| {
            let now = crate::unix_now();
            let is_admin = scope == "admin";
            let owner_sess = session.filter(|_| is_admin).unwrap_or_default();
            match scope {
                "admin" => {
                    let valid: bool = scalar(tx,
                        "SELECT EXISTS(SELECT 1 FROM session WHERE token_hash = ?1 AND expires_at > ?2
                            AND role = 'admin' AND source <> '')",
                        (owner_sess, now),
                    )?;
                    require!(valid, "订阅管理端告警需要管理员会话");
                }
                page => {
                    let Some(slug) = page.strip_prefix("status:") else { refuse!("状态页不存在") };
                    check_page(tx, slug, page_id)?;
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

            if let Some((id, verified)) = claim.lookup(self, tx, true)? {
                require!(verified, "订阅密钥与现有端点不符");
                // Keep identical registrations idempotent. A rotated key or
                // owner must retire queued sends and old 404/410 receipts.
                let unchanged = tx.query_row(
                    "SELECT p256dh, admin_session FROM webpush_subscription WHERE id = ?1",
                    [id],
                    |row| Ok(self.keyring.open(row.get_ref(0)?.as_str()?) == p256dh
                        && row.get_ref(1)?.as_str()? == owner_sess),
                )?;
                if unchanged { return Ok(id); }
                let renewed = next_id(tx, "webpush_subscription")?;
                apply_sql(
                    tx,
                    "UPDATE webpush_subscription SET p256dh = ?2, auth = ?3, admin_session = ?4, id = ?5 WHERE id = ?1",
                    params![id, p256dh_enc, auth_enc, owner_sess, renewed],
                )?;
                return Ok(renewed);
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
            require!(total < total_cap && per_scope < scope_cap, "该范围的 Web Push 订阅数量已达上限");

            let id = next_id(tx, "webpush_subscription")?;
            let stored_src = if is_admin { "" } else { source_hash };
            apply_sql(
                tx,
                "INSERT INTO webpush_subscription (id, scope, endpoint, p256dh, auth, admin_session, source_hash, created_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                params![id, scope, endpoint, p256dh_enc, auth_enc, owner_sess, stored_src, now],
            ).map(|()| id)
        })
    }

    pub(crate) fn webpush_delivery_allowed(&self, id: i64, epoch: u64) -> Result<bool> {
        let conn = self.reader();
        if self.restore_epoch() != epoch { return Ok(false); }
        scalar(&conn,
            "SELECT EXISTS(
               SELECT 1 FROM webpush_subscription w WHERE w.id = ?1 AND (
                   (w.scope LIKE 'status:%' AND EXISTS (SELECT 1 FROM status_page WHERE slug = substr(w.scope, 8)))
                   OR (w.scope = 'admin' AND EXISTS (
                       SELECT 1 FROM session s WHERE s.token_hash = w.admin_session
                         AND s.role = 'admin' AND s.expires_at > ?2 AND s.source <> ''
                   ))
               )
             )",
            params![id, crate::unix_now()],
        )
    }

    // On cancellation, the lookup and deletion must use the same writer.
    pub(crate) fn push_subscription(&self, claim: PushClaim<'_>, cancel: bool) -> Result<bool> {
        let owned = |conn: &Connection| {
            if let Some(slug) = claim.scope.strip_prefix("status:") { check_page(conn, slug, claim.page_id)?; }
            claim.lookup(self, conn, false).map(|entry| entry.and_then(|(id, matched)| matched.then_some(id)))
        };
        if !cancel {
            return owned(&self.reader()).map(|id| id.is_some());
        }
        self.immediate(|tx| {
            if let Some(id) = owned(tx)? {
                apply_sql(tx, "DELETE FROM webpush_subscription WHERE id = ?1", [id])?;
            }
            Ok(false)
        })
    }

    // The response may arrive after a restore has reused this numeric ID.
    pub(crate) fn expire_webpush_sub(&self, id: i64, epoch: u64) -> Result<bool> {
        let conn = self.conn();
        if self.restore_epoch() != epoch { return Ok(false); }
        apply_changed(&conn, "DELETE FROM webpush_subscription WHERE id = ?1", [id])
    }
}

#[cfg(test)]
storage_case!(admin_subscriber_list_hides_legacy_delivery_paths, |db| {
    let source = "192.0.2.15".parse()?;
    let id = db.create_status_subscriber_from_client("", None, "webhook",
        "https://hooks.example.test/mock-path?channel=demo", source)?;
    db.conn().execute("UPDATE status_subscriber SET target_mask = ?2 WHERE id = ?1",
        (id, "https://hooks.example.test/mock-path…••••"))?;
    let rows = db.status_subscribers(None)?;
    assert!(!rows[0].target_mask.contains("mock-path"));
    assert!(rows[0].target.contains("mock-path"));
    let listed = db.subscriber_reviews()?;
    assert_eq!(listed[0].target_mask, "https://hooks.example.test/••••");
    assert_eq!(mask_subscriber_target("invalid-path"), "••••");
    assert_eq!(mask_subscriber_target("https://demo@example.test:8443/short?q=x#other"), "https://example.test:8443/••••");
});

#[cfg(test)]
storage_case!(subscriber_review_does_not_cross_a_restore_with_the_same_id_and_mask, "review-restore", |dir| {
    let snap = dir.0.join("alternate.db");
    let db = Db::open(dir.0.join("live.db").to_str().unwrap())?;
    let other = Db::open(dir.0.join("source.db").to_str().unwrap())?;
    let source = "192.0.2.18".parse()?;
    let id = db.create_status_subscriber_from_client("", None, "webhook", "https://hooks.example.test/first", source)?;
    let alt = other.create_status_subscriber_from_client("", None, "webhook", "https://hooks.example.test/second", source)?;
    assert_eq!(id, alt);
    let old = db.subscriber_reviews()?.pop().unwrap();
    other.conn().execute("UPDATE status_subscriber SET created_at = ?1", [old.created_at])?;
    other.backup_into(snap.to_str().unwrap())?;
    db.restore_from(snap.to_str().unwrap())?;
    let new = db.subscriber_reviews()?.pop().unwrap();
    assert_eq!(old.target_mask, new.target_mask);
    assert_ne!(old.revision, new.revision);
    assert!(db.delete_status_subscriber(id, Some(&old.revision)).is_err());
    assert!(db.delete_status_subscriber(id, Some(&new.revision))?);
    assert!(!db.delete_status_subscriber(id, Some(&new.revision))?);
});

#[cfg(test)]
storage_case!(old_status_page_editor_cannot_republish_hidden_hardware, |db| {
    let mut page = StatusPageInput {
        slug: "team".into(), title: "Status".into(), show_hardware: true, ..Default::default()
    };
    let id = db.create_status_page(&page)?;
    let before = db.status_pages()?.pop().unwrap();
    let revision = before.revision()?;
    let stale: StatusPageInput = serde_json::from_value(json!({
        "slug":"moved", "title":"Edited", "show_hardware":true, "base_revision":revision
    }))?;
    page.show_hardware = false;
    db.update_status_page(id, &page)?;
    assert!(db.update_status_page(id, &stale).is_err());
    assert!(db.delete_status_page(id, Some(&revision)).is_err());
    assert!(!db.status_page_by_slug("team")?.unwrap().show_hardware);
    page.base_revision = Some(db.status_pages()?[0].revision()?);
    page.title = "New status".into();
    assert!(db.update_status_page(id, &page)?);
    let current = db.status_pages()?[0].revision()?;
    assert!(db.delete_status_page(id, Some(&current))?);
});

#[cfg(test)]
storage_case!(page_rename_moves_incidents_without_leaking_them_to_a_reused_slug, |db| {
    let page = |slug: &str| StatusPageInput { slug: slug.into(), title: "Status".into(), ..Default::default() };
    let id = db.create_status_page(&page("east"))?;
    let event = IncidentInput { title: "Maintenance".into(), page_slug: "east".into(), ..Default::default() };
    db.save_incident(None, &event)?;
    db.update_status_page(id, &page("west"))?;
    db.create_status_page(&page("east"))?;
    assert_eq!(db.public_incidents(Some("east"), 0)?.len(), 0);
    assert_eq!(db.public_incidents(Some("west"), 0)?.len(), 1);
    assert!(db.public_incidents(None, 0)?.is_empty());
});

#[cfg(test)]
storage_case!(deleting_a_page_retains_private_history_without_republishing_it, |db| {
    let page = StatusPageInput { slug: "east".into(), title: "Status".into(), ..Default::default() };
    let id = db.create_status_page(&page)?;
    db.save_incident(None, &IncidentInput { title: "Global".into(), ..Default::default() })?;
    db.save_incident(None, &IncidentInput { title: "Scoped".into(), page_slug: "east".into(), ..Default::default() })?;
    db.delete_status_page(id, None)?;
    db.create_status_page(&page)?;
    assert_eq!(db.incidents()?.len(), 2);
    let feed = db.public_incidents(Some("east"), 0)?;
    assert_eq!(feed.len(), 1);
    assert_eq!(feed[0].title, "Global");
    assert_eq!(db.public_incidents(None, 0)?.len(), 1);
    let old = db.incidents()?.into_iter().find(|event| event.title == "Scoped").unwrap();
    assert_eq!(old.page_slug, "archived:east");
    let mut draft = IncidentInput { title: "Reissued".into(), page_slug: "east".into(), ..Default::default() };
    assert!(db.save_incident(Some(old.id), &draft).is_err());
    draft.base_page_slug = Some("east".into());
    assert!(db.save_incident(Some(old.id), &draft).is_err());
    draft.base_page_slug = Some(old.page_slug);
    db.save_incident(Some(old.id), &draft)?.unwrap();
    assert_eq!(db.public_incidents(Some("east"), 0)?.len(), 2);
});

#[cfg(test)]
storage_case!(stale_page_choices_cannot_publish_incidents, |db| {
    let page = StatusPageInput { slug: "east".into(), title: "Status".into(), ..Default::default() };
    let id = db.create_status_page(&page)?;
    let event: IncidentInput = serde_json::from_value(json!({"title":"Draft", "page_slug":"east", "page_id":id}))?;
    db.delete_status_page(id, None)?;
    assert!(db.save_incident(None, &event).is_err());
    db.create_status_page(&page)?;
    assert!(db.save_incident(None, &event).is_err());
    assert!(db.incidents()?.is_empty());
});

#[cfg(test)]
storage_case!(registration_cannot_revive_a_removed_page, |db| {
    let page = StatusPageInput { slug: "edge".into(), title: "Edge".into(), ..Default::default() };
    let id = db.create_status_page(&page)?;
    db.delete_status_page(id, None)?;
    let saved = db.insert_status_subscriber("edge", Some(id), "webhook", "https://hooks.invalid/a", "");
    assert!(saved.is_err());
    assert!(db.status_subscribers(None)?.is_empty());
    let replacement = db.create_status_page(&page)?;
    assert!(db.insert_status_subscriber("edge", Some(id), "webhook", "https://hooks.invalid/a", "").is_err());
    db.insert_status_subscriber("edge", Some(replacement), "webhook", "https://hooks.invalid/a", "")?;
    let claim = |page_id| PushClaim {
        page_id: Some(page_id), scope: "status:edge", endpoint: "https://push.invalid/live", auth: "proof", session: None,
    };
    assert!(db.register_push(claim(id), "key", None).is_err());
    db.register_push(claim(replacement), "key", None)?;
    assert!(db.push_subscription(claim(id), false).is_err());
    assert!(db.push_subscription(claim(id), true).is_err());
    assert!(db.push_subscription(claim(replacement), false)?);
});

#[cfg(test)]
storage_case!(older_incident_editor_must_not_resolve_newer_content, |db| {
    let input = IncidentInput { title: "Outage".into(), ..Default::default() };
    let id = db.save_incident(None, &input)?.unwrap().id;
    let old = db.incidents()?.pop().unwrap();
    let revision = old.revision()?;
    let stale: IncidentInput = serde_json::from_value(json!({
        "title": "Outage", "status": "resolved", "base_revision": revision
    }))?;
    let update = IncidentInput { title: "Network isolated".into(), ..Default::default() };
    let published = db.save_incident(Some(id), &update)?.unwrap();
    db.conn().execute("UPDATE incident SET updated_at = ?1 WHERE id = ?2", (old.updated_at, id))?;
    assert!(db.save_incident(Some(id), &stale).is_err());
    assert!(db.delete_incident(id, Some(&revision)).is_err());
    assert_eq!(db.incidents()?[0].title, "Network isolated");
    assert!(published.current(&db)?);
    let mut review = stale;
    review.base_revision = Some(db.incidents()?[0].revision()?);
    assert!(db.save_incident(Some(id), &review)?.is_some());
    assert!(!published.current(&db)?);
    let latest = db.incidents()?[0].revision()?;
    assert!(db.delete_incident(id, Some(&latest))?);
    assert!(!db.delete_incident(id, Some(&latest))?);
});

#[cfg(test)]
storage_case!(failed_incident_edit_keeps_pending_notification_current, |db| {
    let input = IncidentInput { title: "Offline".into(), ..Default::default() };
    let published = db.save_incident(None, &input)?.unwrap();
    db.conn().execute_batch("CREATE TEMP TRIGGER deny_edit BEFORE UPDATE ON incident
        BEGIN SELECT RAISE(ABORT, 'full'); END;")?;
    assert!(db.save_incident(Some(published.id), &input).is_err());
    assert!(published.current(&db)?);
    db.conn().execute_batch("DROP TRIGGER deny_edit;")?;
    assert!(db.save_incident(Some(published.id + 1), &input)?.is_none());
    assert!(published.current(&db)?);
    db.bump_restore_epoch();
    assert!(!published.current(&db)?);
});

#[cfg(test)]
storage_case!(old_push_batch_cannot_outlive_a_same_second_update, |db| {
    let page = StatusPageInput { slug: "east".into(), title: "East".into(), ..Default::default() };
    db.create_status_page(&page)?;
    db.register_push(PushClaim {
        page_id: None, scope: "status:east", endpoint: "https://push.invalid/live", auth: "proof", session: None,
    }, "key", None)?;
    let mut event = IncidentInput { title: "Checking".into(), page_slug: "east".into(), ..Default::default() };
    let first = db.save_incident(None, &event)?.unwrap();
    let other = db.save_incident(None, &event)?.unwrap();
    event.title = "Resolved".into();
    let second = db.save_incident(Some(first.id), &event)?.unwrap();
    event.title = "Checking".into();
    let latest = db.save_incident(Some(first.id), &event)?.unwrap();
    assert!(first.devices(&db, "east")?.is_empty());
    assert!(second.devices(&db, "east")?.is_empty());
    assert_eq!(other.devices(&db, "east")?.len(), 1);
    assert_eq!(latest.devices(&db, "east")?.len(), 1);
    db.delete_incident(first.id, None)?;
    assert!(latest.devices(&db, "east")?.is_empty());
});

#[cfg(test)]
storage_case!(queued_incident_keeps_its_publication_audience, |db| {
    db.create_status_page(&StatusPageInput { slug: "east".into(), title: "East".into(), ..Default::default() })?;
    let hook = |path| db.insert_status_subscriber("east", None, "webhook", &format!("https://example.invalid/{path}"), "");
    let push = |path| db.register_push(PushClaim {
        page_id: None, scope: "status:east", endpoint: &format!("https://push.invalid/{path}"), auth: "proof", session: None,
    }, "key", None);
    let first = (hook("original")?, push("original")?);
    let event = IncidentInput { title: "Notice".into(), page_slug: "east".into(), ..Default::default() };
    let queued = db.save_incident(None, &event)?.unwrap();
    // Registrations can complete before the worker starts or during slow webhook delivery.
    hook("late")?;
    push("late")?;
    let hooks = queued.webhooks(&db, "east")?;
    let devices = queued.devices(&db, "east")?;
    assert_eq!((hooks.len(), devices.len()), (1, 1));
    assert_eq!((hooks[0].id, devices[0].id), first);
    let update = db.save_incident(Some(queued.id), &event)?.unwrap();
    assert_eq!(update.webhooks(&db, "east")?.len(), 2);
    assert_eq!(update.devices(&db, "east")?.len(), 2);
    db.bump_restore_epoch();
    assert!(update.webhooks(&db, "east")?.is_empty());
    assert!(update.devices(&db, "east")?.is_empty());
});

#[cfg(test)]
storage_case!(replacement_page_cannot_receive_a_pending_push, |db| {
    let page = StatusPageInput { slug: "east".into(), title: "East".into(), ..Default::default() };
    let original = db.create_status_page(&page)?;
    let watch = || db.register_push(PushClaim {
        page_id: None, scope: "status:east", endpoint: "https://push.invalid/demo", auth: "proof", session: None,
    }, "key", None);
    let initial = watch()?;
    let event = IncidentInput { title: "Notice".into(), page_slug: "east".into(), ..Default::default() };
    let queued = db.save_incident(None, &event)?.unwrap();
    db.delete_status_page(original, None)?;
    db.create_status_page(&page)?;
    assert_ne!(initial, watch()?);
    assert!(queued.devices(&db, "east")?.is_empty());
});

#[cfg(test)]
storage_case!(status_page_rename_and_delete_purge_scoped_subscriptions, |db| {
    let page = |slug: &str, title: &str| StatusPageInput {
        slug: slug.into(),
        title: title.into(),
        ..StatusPageInput::default()
    };
    let sp_id = db.create_status_page(&page("vip", "VIP"))?;
    db.insert_status_subscriber("vip", None, "webhook", "https://hooks.example.com/a", "").unwrap();
    let claim = |auth| PushClaim {
        page_id: None, scope: "status:vip", endpoint: "https://push.example.com/1", auth, session: None,
    };
    let wp_id = db.register_push(claim("auth-secret"), "p256", None).unwrap();
    assert!(!db.push_subscription(claim("wrong"), true).unwrap());
    assert!(db.push_subscription(claim("auth-secret"), false).unwrap());
    assert!(db.webpush_delivery_allowed(wp_id, db.restore_epoch()).unwrap());

    db.update_status_page(sp_id, &page("vip2", "VIP2"))?;
    assert!(db.status_subscribers(Some("vip")).unwrap().is_empty());
    assert!(!db.webpush_delivery_allowed(wp_id, db.restore_epoch()).unwrap());
});

#[cfg(test)]
storage_case!(push_rotation_retires_queued_delivery_and_late_expiration, |db| {
    db.create_status_page(&StatusPageInput {
        slug: "east".into(), title: "East".into(), ..Default::default()
    })?;
    let claim = || PushClaim {
        page_id: None, scope: "status:east", endpoint: "https://push.example.com/test", auth: "proof", session: None,
    };
    let first = db.register_push(claim(), "original", None)?;
    assert_eq!(first, db.register_push(claim(), "original", None)?);
    let second = db.register_push(claim(), "rotated", None)?;
    let epoch = db.restore_epoch();
    let allowed = db.webpush_delivery_allowed(first, epoch)?;
    assert!(!db.expire_webpush_sub(first, epoch)?);
    assert_eq!((allowed, db.webpush_subs("status:east")?.len()), (false, 1));
    assert!(db.webpush_delivery_allowed(second, epoch)?);
    assert_eq!(db.webpush_subs("status:east")?[0].p256dh, "rotated");
    assert!(db.expire_webpush_sub(second, epoch)?);
    assert!(db.webpush_subs("status:east")?.is_empty());
});

#[cfg(test)]
storage_case!(restored_push_target_is_not_the_previous_delivery_or_expiration, |db| {
    db.create_status_page(&StatusPageInput {
        slug: "west".into(), title: "West".into(), ..Default::default()
    })?;
    let id = db.register_push(PushClaim {
        page_id: None, scope: "status:west", endpoint: "https://push.example.com/west", auth: "proof", session: None,
    }, "initial", None)?;
    let queued = db.restore_epoch();
    let restored = db.bump_restore_epoch();
    assert_ne!(queued, restored);
    let allowed = db.webpush_delivery_allowed(id, queued)?;
    assert!(!db.expire_webpush_sub(id, queued)?);
    assert_eq!((allowed, db.webpush_subs("status:west")?.len()), (false, 1));
    assert!(db.webpush_delivery_allowed(id, restored)?);
    assert!(db.expire_webpush_sub(id, restored)?);
    assert!(db.webpush_subs("status:west")?.is_empty());
});
