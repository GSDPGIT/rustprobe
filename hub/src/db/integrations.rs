//! External domain watches, passive push checks with history downsampling, and native DDNS bindings.

use super::sql::*;

use super::models::{
    PushStats,
    DdnsRuleInput, DdnsRuleRow, DomainWatchCheckResult, DomainWatchInput, DomainWatchRow,
    PushCheckInput, PushCheckRow, SessionMeta,
};
use super::schema::{next_id, sha256_hex};
use super::reported_text;

#[derive(serde::Serialize)]
pub(crate) struct Heartbeat {
    ts: i64,
    ok: bool,
    ping_ms: Option<i64>,
    msg: String,
}

enum Window {
    Card(i64),
    History(i64),
}

impl Window {
    // A card always displays the latest 60 samples, even across a quiet hour.
    // Only fetch the message for points that will actually reach the client.
    fn read(self, conn: &Connection, id: i64) -> Result<(Vec<Heartbeat>, PushStats)> {
        let (floor, since, limit, keep) = match self {
            Self::Card(now) => (i64::MIN, now.saturating_sub(3600), 3600, 60),
            Self::History(start) => (start, start, 15_000, 15_000),
        };
        let mut query = conn.prepare_cached(
            "SELECT ts, ok, ping_ms, msg FROM push_sample
             WHERE check_id = ?1 AND ts >= ?2 ORDER BY ts DESC LIMIT ?3",
        )?;
        let mut rows = query.query([id, floor, limit])?;
        let (mut points, mut timings) = (Vec::new(), Vec::new());
        let (mut count, mut failures) = (0, 0);
        while let Some(row) = rows.next()? {
            let ts = row.get(0)?;
            if ts < since && points.len() == keep {
                break;
            }
            let ok: bool = row.get(1)?;
            let ping_ms: Option<i64> = row.get(2)?;
            if ts >= since {
                count += 1;
                if !ok {
                    failures += 1;
                } else if let Some(ms) = ping_ms.filter(|&ms| ms >= 0) {
                    timings.push(ms);
                }
            }
            if points.len() < keep {
                points.push(Heartbeat { ts, ok, ping_ms, msg: row.get(3)? });
            }
        }
        points.reverse();
        Ok((points, PushStats::from_window(count, failures, &mut timings)))
    }
}

impl Heartbeat {
    pub(crate) fn new(ts: i64, ok: bool, ping_ms: Option<i64>, msg: &str) -> Self {
        Self { ts, ok, ping_ms, msg: reported_text(msg, 240) }
    }

    pub(super) fn persist(self, tx: &Connection, mut row: PushCheckRow) -> Result<PushChange> {
        let previous_down = row.down_since;
        let status = if self.ok { "ok" } else { "fail" };
        row.fail_streak = if self.ok { 0 } else { row.fail_streak.saturating_add(1) };
        row.down_since = match previous_down {
            _ if self.ok => 0,
            active if active > 0 => active,
            _ if row.fail_streak >= row.alert_after.max(1) => self.ts,
            _ => 0,
        };
        row.last_push_at = self.ts;
        status.clone_into(&mut row.last_status);
        row.last_ping_ms = self.ping_ms;
        row.last_msg = self.msg;
        apply_sql(
            tx,
            "UPDATE push_check SET last_push_at = ?2, last_status = ?3, last_ping_ms = ?4,
             last_msg = ?5, down_since = ?6, fail_streak = ?7, node_id = ?8, name = ?9 WHERE id = ?1",
            (row.id, self.ts, status, self.ping_ms, &row.last_msg, row.down_since, row.fail_streak, row.node_id, &row.name),
        )?;
        apply_sql(
            tx,
            "INSERT OR REPLACE INTO push_sample (check_id, ts, ok, ping_ms, msg) VALUES (?1, ?2, ?3, ?4, ?5)",
            (row.id, self.ts, self.ok, self.ping_ms, &row.last_msg),
        )?;
        apply_sql(tx, "DELETE FROM push_sample WHERE check_id = ?1 AND ts < ?2",
            [row.id, self.ts.saturating_sub(7 * 86_400)])?;
        Ok(PushChange { row, previous_down })
    }

    // Retain the first failure, otherwise use the last timestamp and
    // message with the mean of valid timings. No timing means JSON null.
    fn chart(rows: &[Self]) -> Value {
        const MAX_POINTS: usize = 720;
        if rows.len() <= MAX_POINTS {
            return json!(rows);
        }
        let points = rows.chunks(rows.len().div_ceil(MAX_POINTS)).map(|bucket| {
            if let Some(failure) = bucket.iter().find(|point| !point.ok) {
                return json!(failure);
            }
            let (sum, count) = bucket.iter()
                .filter_map(|point| point.ping_ms.filter(|&ms| ms >= 0))
                .fold((0i64, 0i64), |(sum, n), ms| (sum.saturating_add(ms), n + 1));
            let mut point = json!(bucket.last());
            point["ping_ms"] = json!(sum.checked_div(count));
            point
        });
        Value::Array(points.collect())
    }
}

impl PushCheckRow {
    // The watchdog also covers never-reported targets. Public cards, in
    // contrast, only mark a check stale after its first actual report.
    pub(crate) fn overdue_for(&self, now: i64) -> Option<i64> {
        let baseline = match self.last_push_at {
            last if last > 0 => last,
            _ => self.created_at,
        };
        let elapsed = now.saturating_sub(baseline);
        let window = self.interval_secs.max(15).saturating_add(self.grace_secs.max(5));
        (baseline > 0 && elapsed > window).then_some(elapsed)
    }

    // Explicit public projection: do not serialize credentials or routing options.
    fn card(&self, now: i64, node_id: Option<i64>) -> Value {
        let stale = self.last_push_at > 0
            && now.saturating_sub(self.last_push_at) > self.interval_secs.saturating_add(self.grace_secs);
        json!({
            "id": self.id, "name": self.name, "group_name": self.group_name,
            "node_id": node_id, "chain": self.chain, "interval_secs": self.interval_secs,
            "grace_secs": self.grace_secs, "last_push_at": self.last_push_at,
            "last_status": self.last_status, "last_ping_ms": self.last_ping_ms,
            "last_msg": self.last_msg, "down_since": self.down_since,
            "fail_streak": self.fail_streak, "alert_after": self.alert_after, "stale": stale,
        })
    }
}

// Both ingestion paths announce only committed down/recovery edges.
pub(crate) struct PushChange {
    row: PushCheckRow,
    previous_down: i64,
}

impl PushChange {
    pub(crate) fn transition(self) -> Option<PushCheckRow> {
        ((self.row.down_since > 0) != (self.previous_down > 0)).then_some(self.row)
    }
}

impl Db {
    pub const MAX_DOMAIN_WATCHES: i64 = 128;
    pub const MAX_PUSH_CHECKS: i64 = 128;
    pub const MAX_DDNS_RULES: i64 = 128;

    pub fn domain_watches(&self) -> Result<Vec<DomainWatchRow>> {
        read_rows(&self.reader(), DomainWatchRow::ORDERED, [], DomainWatchRow::decode)
    }

    pub fn domain_watch(&self, id: i64) -> Result<Option<DomainWatchRow>> {
        read_optional(&self.reader(), DomainWatchRow::BY_ID, [id], DomainWatchRow::decode)
    }

    pub fn create_domain_watch(&self, input: &DomainWatchInput) -> Result<i64> {
        self.create_record("domain_watch", |tx| Self::create_domain_watch_in(tx, input))
    }

    pub(crate) fn create_domain_watch_in(tx: &Transaction<'_>, input: &DomainWatchInput) -> Result<i64> {
        super::check_capacity(tx, "domain_watch", Self::MAX_DOMAIN_WATCHES, |cap| format!("域名监控最多创建 {cap} 个"))?;
        let id = next_id(tx, "domain_watch")?;
        apply_sql(
            tx,
            "INSERT INTO domain_watch (id, name, domain, port, expect_dns, interval_secs, alert_days, created_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            params![id, input.name, input.domain, i64::from(input.port), input.expect_dns, input.interval_secs, input.alert_days, Utc::now().timestamp()],
        )?;
        Ok(id)
    }

    pub fn update_domain_watch(&self, id: i64, input: &DomainWatchInput) -> Result<bool> {
        Self::update_domain_watch_in(&self.conn(), id, input)
    }

    pub(crate) fn update_domain_watch_in(tx: &Connection, id: i64, input: &DomainWatchInput) -> Result<bool> {
        let changed = tx.execute(
            "UPDATE domain_watch SET domain_days = CASE WHEN domain = ?3 THEN domain_days ELSE NULL END, \
             cert_days = CASE WHEN domain = ?3 AND port = ?4 THEN cert_days ELSE NULL END, \
             last_check_at = CASE WHEN domain = ?3 AND port = ?4 AND expect_dns = ?5 THEN last_check_at ELSE 0 END, \
             name = ?2, domain = ?3, port = ?4, expect_dns = ?5, interval_secs = ?6, alert_days = ?7 WHERE id = ?1",
            params![id, input.name, input.domain, i64::from(input.port), input.expect_dns, input.interval_secs, input.alert_days],
        )?;
        Ok(changed > 0)
    }

    pub fn save_domain_watch_result(&self, id: i64, res: &DomainWatchCheckResult) -> Result<bool> {
        let changed = self.conn().execute(
            "UPDATE domain_watch SET domain_days = COALESCE(?2, domain_days), cert_days = ?3, chain_ok = ?4, \
             dns_ok = ?5, resolved_ips = ?6, last_error = ?7, last_check_at = ?8 WHERE id = ?1",
            params![id, res.domain_days, res.cert_days, i64::from(res.chain_ok), i64::from(res.dns_ok), res.resolved_ips, res.last_error, res.checked_at],
        )?;
        Ok(changed > 0)
    }

    pub fn delete_domain_watch(&self, id: i64) -> Result<bool> {
        Ok(self.conn().execute("DELETE FROM domain_watch WHERE id = ?1", [id])? > 0)
    }

    pub fn push_checks(&self, reveal_token: bool) -> Result<Vec<PushCheckRow>> {
        read_rows(&self.reader(), PushCheckRow::ORDERED, [], |row| {
            PushCheckRow::decode(row, &self.keyring, reveal_token)
        })
    }

    #[cfg(test)]
    pub fn push_check(&self, id: i64, reveal_token: bool) -> Result<Option<PushCheckRow>> {
        self.push_check_in(&self.reader(), id, reveal_token)
    }

    pub(super) fn push_check_in(
        &self,
        conn: &Connection,
        id: i64,
        reveal_token: bool,
    ) -> Result<Option<PushCheckRow>> {
        read_optional(conn, PushCheckRow::BY_ID, [id], |row| {
            PushCheckRow::decode(row, &self.keyring, reveal_token)
        })
    }

    pub fn create_push_check(&self, input: &PushCheckInput) -> Result<(i64, String)> {
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        let (id, token) = self.create_push_check_in(&tx, input)?;
        self.commit_issued(tx, "push_check", id)?;
        Ok((id, token))
    }

    pub(crate) fn create_push_check_in(
        &self,
        tx: &Transaction<'_>,
        input: &PushCheckInput,
    ) -> Result<(i64, String)> {
        let token = format!("pm_{}", hex::encode(rand::random::<[u8; 20]>()));
        let digest = sha256_hex(&token);
        let sealed = self.keyring.seal(&token)?;
        super::check_capacity(tx, "push_check", Self::MAX_PUSH_CHECKS, |cap| format!("被动心跳监控最多创建 {cap} 个"))?;
        let id = next_id(tx, "push_check")?;
        apply_sql(
            tx,
            "INSERT INTO push_check (id, name, token_hash, token_enc, group_name, interval_secs, grace_secs, notify, created_at, public, node_id, chain, alert_after) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)",
            params![id, input.name, digest, sealed, input.group_name, input.interval_secs, input.grace_secs, i64::from(input.notify), Utc::now().timestamp(), i64::from(input.public), input.node_id, input.chain, input.alert_after.clamp(1, 20)],
        )?;
        Ok((id, token))
    }

    pub fn update_push_check(&self, id: i64, input: &PushCheckInput) -> Result<bool> {
        Self::update_push_check_in(&self.conn(), id, input)
    }

    pub(crate) fn update_push_check_in(tx: &Connection, id: i64, input: &PushCheckInput) -> Result<bool> {
        let changed = tx.execute(
            "UPDATE push_check SET name = ?2, group_name = ?3, interval_secs = ?4, grace_secs = ?5, notify = ?6, public = ?7, node_id = ?8, chain = ?9, alert_after = ?10 WHERE id = ?1",
            params![id, input.name, input.group_name, input.interval_secs, input.grace_secs, i64::from(input.notify), i64::from(input.public), input.node_id, input.chain, input.alert_after.clamp(1, 20)],
        )?;
        Ok(changed > 0)
    }

    pub(crate) fn record_push_ping(
        &self,
        token: &str,
        sample: Heartbeat,
        node_name: Option<&str>,
        title: Option<&str>,
    ) -> Result<Option<PushChange>> {
        if token.is_empty() || token.len() > 128 {
            return Ok(None);
        }
        let want = sha256_hex(token);
        self.commit_if(TransactionBehavior::Deferred, Option::is_some, |tx| {
            let found: Option<(PushCheckRow, String)> = read_optional(tx, PushCheckRow::BY_HASH, [&want], |r| {
                Ok((PushCheckRow::decode(r, &self.keyring, false)?, r.get("token_hash")?))
            })?;
            let Some((mut row, stored_hash)) = found else {
                return Ok(None);
            };
            if !crate::auth::constant_eq(stored_hash.as_bytes(), want.as_bytes()) {
                return Ok(None);
            }

            row.node_id = match node_name.map(str::trim).filter(|s| !s.is_empty()) {
                Some(n) if n.eq_ignore_ascii_case("none") || n == "-" => None,
                Some(n) => read_optional(tx, "SELECT id FROM node WHERE lower(name) = lower(?1) ORDER BY id LIMIT 1",
                    [n], |r| r.get(0))?.or(row.node_id),
                None => row.node_id,
            };
            if let Some(t) = title.map(str::trim).filter(|s| !s.is_empty()) {
                row.name = reported_text(t, 80);
            }
            sample.persist(tx, row).map(Some)
        })
    }

    pub fn public_push_checks(
        &self,
        now: i64,
        full: bool,
        allowed_groups: Option<&SessionMeta>,
    ) -> Result<Vec<Value>> {
        self.snapshot(|conn| {
            let mut cards = Vec::new();
            visit_rows(conn, PushCheckRow::PUBLIC, [full], |row| {
                let check = PushCheckRow::decode(row, &self.keyring, false)?;
                if allowed_groups.is_some_and(|meta| !meta.allows_group(&check.group_name)) {
                    return Ok(());
                }
                let visible = if row.get("linked")? { check.node_id } else { None };
                let mut card = check.card(now, visible);
                let (recent, stats) = Window::Card(now).read(conn, check.id)?;
                card["samples"] = json!(recent);
                card["fail_rate_1h"] = json!(stats.fail_rate);
                card["avg_ms_1h"] = json!(stats.avg_ms);
                card["p99_ms_1h"] = json!(stats.p99_ms);
                cards.push(card);
                Ok(())
            })?;
            Ok(cards)
        })
    }

    pub fn push_check_history(
        &self,
        id: i64,
        hours: i64,
        now: i64,
        viewer: Option<&SessionMeta>,
    ) -> Result<Option<Value>> {
        let hours = hours.clamp(1, 168);
        self.snapshot(|conn| {
            // Check membership against the exact row used to build the chart.
            let check = self.push_check_in(conn, id, false)?.filter(|c| {
                viewer.map_or(c.public, |meta| meta.allows_group(&c.group_name))
            });
            let Some(check) = check else { return Ok(None) };
            let visible = check.node_id.filter(|&node| {
                viewer.is_some() || read_optional(conn, "SELECT public FROM node WHERE id = ?1", [node], |r| r.get(0))
                    .ok().flatten().unwrap_or(false)
            });
            let mut card = check.card(now, visible);
            card["public"] = json!(check.public);
            let (samples, stats) = Window::History(now.saturating_sub(hours * 3600)).read(conn, id)?;
            Ok(Some(json!({
                "check": card,
                "hours": hours,
                "stats": stats,
                "samples": Heartbeat::chart(&samples),
            })))
        })
    }

    pub fn set_push_check_down(
        &self,
        id: i64,
        expected_last_push_at: i64,
        down_since: i64,
        status: &str,
    ) -> Result<bool> {
        let changed = self.conn().execute(
            "UPDATE push_check SET down_since = ?3, last_status = ?4
             WHERE id = ?1 AND last_push_at = ?2 AND down_since = 0",
            params![id, expected_last_push_at, down_since, status],
        )?;
        Ok(changed > 0)
    }

    pub fn delete_push_check(&self, id: i64) -> Result<bool> {
        Ok(self.conn().execute("DELETE FROM push_check WHERE id = ?1", [id])? > 0)
    }

    pub fn ddns_rules(&self) -> Result<Vec<DdnsRuleRow>> {
        read_rows(&self.reader(), DdnsRuleRow::ORDERED, [], |row| DdnsRuleRow::decode(row, &self.keyring))
    }

    pub fn ddns_rules_for_node(&self, node_id: i64) -> Result<Vec<DdnsRuleRow>> {
        read_rows(&self.reader(), DdnsRuleRow::ACTIVE, [node_id], |row| DdnsRuleRow::decode(row, &self.keyring))
    }

    pub fn ddns_rule(&self, id: i64) -> Result<Option<DdnsRuleRow>> {
        read_optional(&self.reader(), DdnsRuleRow::BY_ID, [id], |row| DdnsRuleRow::decode(row, &self.keyring))
    }

    sealed_resource! {
        ddns_rule (self, input: DdnsRuleInput),
        create create_ddns_rule, update update_ddns_rule,
        limit MAX_DDNS_RULES, "DDNS 规则最多创建 {} 条",
        secret token_enc = &input.token, replace !input.token.is_empty(),
        error super::constraint("绑定的节点不存在"),
        {
            node_id: input.node_id,
            provider: input.provider,
            zone_id: input.zone_id,
            record_name: input.record_name,
            ip_mode: input.ip_mode,
            enabled: input.enabled,
        }
    }

    pub fn save_ddns_sync_result(&self, id: i64, ip: &str, synced_at: i64, error: &str) -> Result<()> {
        apply_sql(
            &self.conn(),
            "UPDATE ddns_rule
             SET last_ip = CASE WHEN ?2 <> '' THEN ?2 ELSE last_ip END,
                 last_sync_at = ?3, last_error = ?4
             WHERE id = ?1",
            params![id, ip, synced_at, error],
        )
    }

    pub fn delete_ddns_rule(&self, id: i64) -> Result<bool> {
        Ok(self.conn().execute("DELETE FROM ddns_rule WHERE id = ?1", [id])? > 0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn untimed_heartbeats_survive_the_chart_boundary() {
        let rows: Vec<_> = (0..721).map(|ts| Heartbeat {
            ts, ok: ts != 2, ping_ms: (ts == 0).then_some(-1), msg: ts.to_string(),
        }).collect();
        let chart = Heartbeat::chart(&rows);
        assert_eq!(chart[0], json!({ "ts": 1, "ok": true, "ping_ms": null, "msg": "1" }));
        assert_eq!(chart[1], json!(rows[2]));
        assert_eq!(chart[360], json!(rows[720]));
    }

    #[test]
    fn push_check_rebinds_nodes_tracks_streak_and_computes_history_stats() {
        let db = Db::memory();
        let a = db.seed_node("PO0-HK", true, "t-a");
        let b = db.seed_node("PO0-JP", true, "t-b");
        let (pm_id, tok) = db
            .create_push_check(&PushCheckInput {
                name: "Home->Exit".into(),
                group_name: "Home".into(),
                interval_secs: 60,
                grace_secs: 60,
                notify: true,
                public: true,
                node_id: Some(a),
                chain: "Home -> Exit".into(),
                alert_after: 2,
            })
            .unwrap();
        let t0 = 1_770_000_000i64;

        let failure = |at| db.record_push_ping(&tok, Heartbeat::new(at, false, None, "timeout"), None, None)
            .unwrap().unwrap();
        let first = failure(t0);
        assert_eq!((first.row.fail_streak, first.row.down_since), (1, 0));
        assert!(first.transition().is_none());
        let second = failure(t0 + 60).transition().expect("new outage");
        assert_eq!((second.fail_streak, second.down_since), (2, t0 + 60));

        let sample = Heartbeat::new(t0 + 120, true, Some(50), "ok");
        let restored = db.record_push_ping(&tok, sample, Some("po0-jp"), Some("Home→JP")).unwrap().unwrap();
        assert_eq!(restored.previous_down, t0 + 60);
        let r3 = restored.transition().expect("recovery");
        assert_eq!(r3.node_id, Some(b));
        assert_eq!(r3.name, "Home→JP");

        let hist = db.push_check_history(pm_id, 24, t0 + 180, None).unwrap().unwrap();
        assert_eq!(hist["stats"]["count"], 3);
        assert_eq!(hist["stats"]["latest_ms"], 50);
        assert!(!hist.to_string().contains(&tok));
        let mut viewer = SessionMeta {
            role: "viewer".into(), allowed_groups: "unrelated".into(),
            username: "reader".into(), expires_at: 0, user_id: 1,
        };
        let scoped = |user: &SessionMeta| db.push_check_history(pm_id, 24, t0 + 180, Some(user)).unwrap();
        assert!(scoped(&viewer).is_none());
        viewer.allowed_groups = "*".into();
        assert_eq!(scoped(&viewer).unwrap()["stats"], hist["stats"]);

        let cards = db.public_push_checks(t0 + 3660, false, None).unwrap();
        assert_eq!(cards[0]["samples"].as_array().unwrap().len(), 3);
        assert_eq!(cards[0]["fail_rate_1h"], 50.0);
        assert_eq!(cards[0]["avg_ms_1h"], 50.0);
        db.execute_for_test("UPDATE node SET public = 0");
        let quiet = db.public_push_checks(t0 + 4000, false, None).unwrap();
        assert_eq!(quiet[0]["samples"], cards[0]["samples"]);
        assert!(quiet[0]["avg_ms_1h"].is_null());
        assert!(quiet[0]["node_id"].is_null());
        assert_eq!(db.public_push_checks(t0 + 4000, true, None).unwrap()[0]["node_id"], b);
    }
}
