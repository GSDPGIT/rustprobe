//! Fleet inventory CRUD, anonymous registration window, host facts/GeoIP updates, and traffic billing counters.

use super::sql::*;

use chrono::{DateTime, Datelike, Months, NaiveDate, NaiveTime};

use super::models::{counter_columns, Node, NodePatch, Traffic, TrafficPatch, Transfer};
use super::schema::{next_id, put_setting, setting, sha256_hex};
use super::{reported_text, Registration, SessionMeta};
use crate::calendar_zone::Zone;

// A reorder may only target a complete node list or a complete probe
// list. The same rule checks both the inventory and the affected rows.
#[derive(Clone, Copy)]
pub(crate) enum Sequence {
    Nodes,
    Probes,
}

impl Sequence {
    fn table(self) -> &'static str {
        match self {
            Sequence::Nodes => "node",
            Sequence::Probes => "ping_task",
        }
    }

    fn store(self, tx: &Transaction<'_>, ids: &[i64]) -> Result<()> {
        let table = self.table();
        let sql = format!(
            "UPDATE {table} SET sort = chosen.key FROM json_each(?1) AS chosen
             WHERE {table}.id = chosen.value"
        );
        let count = apply_count(tx, &sql, [serde_json::to_string(ids)?])?;
        Self::check_len(ids, count)
    }

    fn check_len(ids: &[i64], count: usize) -> Result<()> {
        validate!(count == ids.len(), "列表已在别处改动，刷新后再排序")
    }
}

impl Node {
    pub(crate) fn region(&self) -> &str {
        match self.country_pin.as_str() {
            "" => &self.country,
            pinned => pinned,
        }
    }

    // Renewal, alerts and both API projections use the same billing day.
    pub(crate) fn expiry_dates(&self, at: DateTime<Utc>, hub: &Zone) -> Option<(NaiveDate, NaiveDate)> {
        let end = self.expires_at.as_deref()?.parse().ok()?;
        Some((end, Zone::billing(&self.billing_timezone, hub).date(at)))
    }
}

fn reset_clock(seconds: u32) -> NaiveTime {
    NaiveTime::from_num_seconds_from_midnight_opt(seconds, 0).unwrap_or(NaiveTime::MIN)
}

fn billing_date(at: DateTime<Utc>, reset_time: u32, zone: &Zone) -> NaiveDate {
    let day = zone.date(at);
    let boundary = zone.instant(day.and_time(reset_clock(reset_time)));
    if at >= boundary { return day }
    day.pred_opt().unwrap_or(day)
}

// Always start from the first of the month. Advancing a clamped February
// date directly would lose the requested reset day in March.
fn month_anchor(first: NaiveDate, reset_day: u32) -> NaiveDate {
    first.with_day(reset_day.clamp(1, 31))
        .or_else(|| first.checked_add_months(Months::new(1))?.pred_opt())
        .unwrap_or(first)
}

fn month_start(date: NaiveDate) -> NaiveDate {
    NaiveDate::from_ymd_opt(date.year(), date.month(), 1).unwrap_or(NaiveDate::MIN)
}

fn period_start(today: NaiveDate, reset_day: u32) -> NaiveDate {
    let first = month_start(today);
    let anchor = month_anchor(first, reset_day);
    if today >= anchor {
        return anchor;
    }
    let previous = first.pred_opt().map(month_start).unwrap_or(NaiveDate::MIN);
    month_anchor(previous, reset_day)
}

fn next_reset(day: NaiveDate, reset_day: u32, reset_time: u32, zone: &Zone) -> i64 {
    let period = period_start(day, reset_day);
    let next = month_start(period).checked_add_months(Months::new(1)).unwrap_or(NaiveDate::MIN);
    zone.instant(month_anchor(next, reset_day).and_time(reset_clock(reset_time))).timestamp()
}

#[derive(PartialEq)]
struct Schedule {
    day: u32,
    clock: u32,
    zone: String,
}

impl Schedule {
    fn load(row: &Row<'_>, start: usize) -> rusqlite::Result<Self> {
        Ok(Self { day: row.get(start)?, clock: row.get(start + 1)?, zone: row.get(start + 2)? })
    }

    fn period(&self, now: DateTime<Utc>, hub: &Zone) -> String {
        let date = billing_date(now, self.clock, &Zone::billing(&self.zone, hub));
        period_start(date, self.day).to_string()
    }
}

// Borrow the zone for comparison: a fleet on one schedule needs only one
// owned zone and one calendar calculation, regardless of the row count.
fn meter(zone_cfg: &Zone, instant: DateTime<Utc>, start: usize) -> impl FnMut(&Row<'_>) -> rusqlite::Result<Traffic> + '_ {
    let index = start + Traffic::WIDTH + 1;
    let mut cached = None::<(Schedule, String)>;
    move |row| {
        let day = row.get(index)?;
        let clock = row.get(index + 1)?;
        let zone = row.get_ref(index + 2)?.as_str()?;
        let matches = |(s, _): &(Schedule, String)| (s.day, s.clock, s.zone.as_str()) == (day, clock, zone);
        let (_, period) = match cached.as_ref().filter(|last| matches(last)) {
            Some(hit) => hit,
            Option::None => {
                let schedule = Schedule { day, clock, zone: zone.to_owned() };
                let current = schedule.period(instant, zone_cfg);
                cached.insert((schedule, current))
            }
        };
        Traffic::read(row, start, Some(period))
    }
}

struct TrafficRowState {
    prev_boot: String,
    baseline: (i64, i64),
    counters: Traffic,
    day_start: String,
    schedule: Schedule,
    seen_at: i64,
    hub_tz: Option<String>,
}

type LedgerEntry<'a> = Transfer<&'a str, DateTime<Utc>>;

impl TrafficRowState {
    fn delta(&self, node: i64, sample: &LedgerEntry<'_>, since: Option<i64>) -> (i64, i64) {
        let boot = sample.epoch;
        match self.prev_boot.as_str() {
            "" => (0_i64, 0_i64),
            prev if prev == boot => sample.growth(self.baseline),
            prev if prev.split('/').next() != boot.split('/').next()
                && since.is_some_and(|t| self.seen_at > 0 && t > self.seen_at) =>
            {
                info!("node {node} restarted while offline; booking counters since boot");
                sample.counters
            }
            _other => {
                info!("node {node} boot_id changed; resetting baseline");
                (0_i64, 0_i64)
            }
        }
    }
}

fn load_or_heal_traffic_state(conn: &Connection, nid: i64) -> Result<TrafficRowState> {
    let mut statement = conn.prepare_cached(concat!(
        "SELECT t.boot_id, t.last_rx, t.last_tx, ", counter_columns!("t.day_start"),
        ", n.last_seen,
         (SELECT value FROM setting WHERE key = 'timezone')
         FROM traffic t JOIN node n ON n.id = t.node_id WHERE t.node_id = ?1"
    ))?;
    let decode = |row: &Row<'_>| {
        const DAY: usize = 3 + Traffic::WIDTH;
        Ok(TrafficRowState {
            prev_boot: row.get(0)?,
            baseline: (row.get(1)?, row.get(2)?),
            counters: Traffic::read(row, 3, None)?,
            day_start: row.get(DAY)?,
            schedule: Schedule::load(row, DAY + 1)?,
            seen_at: row.get(DAY + 4)?,
            hub_tz: row.get(DAY + 5)?,
        })
    };
    if let Some(state) = statement.query_row([nid], decode).optional()? {
        return Ok(state);
    }
    // Repair only an existing node, then read the real database defaults.
    if apply_changed(conn, "INSERT OR IGNORE INTO traffic (node_id) SELECT id FROM node WHERE id = ?1", [nid])? {
        warn!("node {nid}: healed missing traffic row");
    }
    Ok(statement.query_row([nid], decode)?)
}

fn check_registration_gate(conn: &Connection, token_hash: &str) -> Result<Option<Registration>> {
    let until = setting(conn, "register_until")?.and_then(|v| v.parse().ok()).unwrap_or(0);
    if crate::api::left_of(until, crate::unix_now()) == 0 {
        return Ok(Some(Registration::Closed));
    }
    let stored = setting(conn, "register_key_hash")?;
    Ok(match stored.as_deref() {
        None | Some("") => Some(Registration::Closed),
        Some(hash) if crate::auth::constant_eq(hash.as_bytes(), token_hash.as_bytes()) => None,
        Some(_) => Some(Registration::WrongKey),
    })
}

pub(crate) enum MuteResult {
    Updated,
    NotFound,
    OutsideScope,
    MissingTime,
    NegativeTime,
}

// Single-row updates share the same binding order. The SQL, optional
// compare-and-set condition and parameter types stay together.
macro_rules! node_writes {
    ($($op:ident ($($arg:ident: $ty:ty),*) => $set:literal $(if $guard:literal)?;)+) => {
        $(pub fn $op(&self, id: i64, $($arg: $ty),*) -> Result<bool> {
            let sql = concat!("UPDATE node SET ", $set, " WHERE id = ?1", $(" AND ", $guard)?);
            self.change_one(sql, (id, $($arg,)*))
        })+
    };
}

impl super::Db {
    node_writes! {
        set_node_rbl(rbl_hits: &str, checked_at: i64) => "rbl_hits = ?2, rbl_checked_at = ?3";
        force_set_ip_rir_country(cc: &str, source: &str) => "ip_rir_country = ?2, country_ip = ?3";
        set_expiry_if(date: &str, expected_expiry: &str, expected_cycle: &str) => "expires_at = ?2" if "expires_at = ?3 AND billing_cycle = ?4";
        set_ip_other(ip: &str) => "ip_other = ?2" if "ip_other <> ?2";
        set_country(cc: &str, source: &str) => "country = ?2" if "country_ip = ?3";
        set_ip_rir_country(cc: &str, source: &str) => "ip_rir_country = ?2" if "(country_ip = ?3 OR country_ip = '')";
        clear_ip_rir_country() => "ip_rir_country = ''";
    }

    // Recheck the routing decision and the incident under the writer lock.
    // A new heartbeat invalidates a pending outage, never a recovery.
    pub(crate) fn set_down_since_if(&self, node: &Node, since: i64, epoch: u64) -> Result<bool> {
        let conn = self.conn();
        if self.restore_epoch() != epoch { return Ok(false); }
        apply_changed(&conn,
            "UPDATE node SET down_since = ?2 WHERE id = ?1 AND down_since = ?3
             AND notify = ?4 AND mute_until = ?5 AND group_name = ?6 AND name = ?7
             AND (?2 = 0 OR last_seen = ?8)",
            (node.id, since, node.down_since, node.notify, node.mute_until, &node.group, &node.name, node.last_seen),
        )
    }

    #[cfg(test)]
    pub fn set_expiry(&self, id: i64, date: &str) -> Result<bool> {
        self.change_one("UPDATE node SET expires_at = ?2 WHERE id = ?1", (id, date))
    }

    /// Resolve the current group under the same writer lock as the mutation.
    /// Operators can only change mute_until; no general NodePatch enters this path.
    pub(crate) fn mute_as_operator(&self, actor: &SessionMeta, ids: &[i64], until: Option<i64>) -> Result<MuteResult> {
        self.commit_if(TransactionBehavior::Immediate, |result| matches!(result, MuteResult::Updated), |tx| {
            let selection = serde_json::to_string(ids)?;
            // A LEFT JOIN preserves missing IDs. Examine them in caller order
            // so an out-of-scope node and a missing node retain precedence.
            let scope = "SELECT n.group_name FROM json_each(?1) AS chosen
                         LEFT JOIN node AS n ON n.id = chosen.value ORDER BY chosen.key";
            let denial = first_match(tx, scope, [&selection], |row| {
                let group = row.get_ref(0)?.as_str_or_null()?;
                Ok(match group {
                    Some(name) => (!actor.allows_group(name)).then_some(MuteResult::OutsideScope),
                    None => Some(MuteResult::NotFound),
                })
            })?;
            if let Some(reason) = denial {
                return Ok(reason);
            }
            let Some(until) = until else { return Ok(MuteResult::MissingTime) };
            if until < 0 {
                return Ok(MuteResult::NegativeTime);
            }
            let sql = "UPDATE node SET mute_until = ?2 WHERE id IN (SELECT value FROM json_each(?1))";
            let affected = apply_count(tx, sql, (&selection, until))?;
            let complete = super::covers_selection(ids, affected);
            Ok(if complete { MuteResult::Updated } else { MuteResult::NotFound })
        })
    }

    pub(crate) fn present_nodes(&self, ids: &[i64]) -> Result<Vec<i64>> {
        read_rows(
            &self.reader(),
            "SELECT n.id FROM json_each(?1) AS chosen JOIN node AS n ON n.id = chosen.value
             ORDER BY chosen.key",
            [serde_json::to_string(ids)?],
            |row| row.get(0),
        )
    }

    // Matrix and focus queries need group membership only, not host details.
    pub(crate) fn visible_node_ids(&self, viewer: &SessionMeta) -> Result<HashSet<i64>> {
        select_rows(&self.conn(), "SELECT id, group_name FROM node", [], |row| {
            let allowed = viewer.allows_group(row.get_ref(1)?.as_str()?);
            Ok(allowed.then(|| row.get(0)).transpose()?)
        })
    }

    // History permissions use just the visibility columns, never the sealed token.
    pub(crate) fn visible_to(&self, id: i64, viewer: Option<&SessionMeta>) -> bool {
        let sql = "SELECT group_name, public FROM node WHERE id = ?1";
        read_optional(&self.conn(), sql, [id], |row| match viewer {
            Some(meta) => Ok(meta.allows_group(row.get_ref(0)?.as_str()?)),
            None => row.get(1),
        }).is_ok_and(|visible| visible == Some(true))
    }

    pub(crate) fn contains_node(&self, id: i64) -> Result<bool> {
        let sql = "SELECT EXISTS(SELECT 1 FROM node WHERE id = ?1)";
        scalar(&self.conn(), sql, [id])
    }

    projections_api! {
        conn Vec nodes() => Node::ORDERED using keyring;
        conn Vec watch_nodes() => Node::WATCH using keyring;
        conn Option node(id: i64) => Node::BY_ID using keyring;
    }

    pub(crate) fn widget_nodes(&self) -> Result<Vec<(i64, String)>> {
        read_rows(&self.conn(), "SELECT id, name FROM node ORDER BY sort, id", [], |row| {
            Ok((row.get(0)?, row.get(1).unwrap_or_default()))
        })
    }

    pub(crate) fn billing_zones(&self) -> Result<Vec<(String, Option<String>)>> {
        let sql = "SELECT billing_timezone, name FROM node ORDER BY sort, id";
        read_rows(&self.conn(), sql, [], |row| Ok((row.get(0)?, Some(row.get(1)?))))
    }

    // Keep the inventory and traffic on the same SQLite snapshot. An
    // absent or unreadable meter has always meant zero, not a missing node.
    fn metered(&self, sql: &str, filter: Option<(bool, String, String)>) -> Result<Vec<(Node, Traffic)>> {
        self.with_calendar(|conn, hub, now| {
            let today = hub.date(now).to_string();
            let mut read = meter(hub, now, Node::WIDTH);
            let decode = |row: &Row<'_>| Ok((Node::decode(row, &self.keyring)?, read(row).unwrap_or_default()));
            match filter {
                Some((all, ids, groups)) => read_rows(conn, sql, (today, all, ids, groups), decode),
                None => read_rows(conn, sql, [today], decode),
            }
        })
    }

    pub(crate) fn fleet_usage(&self, admin: bool) -> Result<Vec<(Node, Traffic)>> {
        self.metered(if admin { Node::ADMIN } else { Node::SUMMARY }, None)
    }

    // Union of IDs and ASCII-folded names. No selectors means all public nodes.
    pub(crate) fn page_nodes(&self, ids: &[i64], groups: &str) -> Result<Vec<(Node, Traffic)>> {
        let names: Vec<_> = crate::csv_items(groups).map(str::to_ascii_lowercase).collect();
        let scope = (ids.is_empty() && names.is_empty(), serde_json::to_string(ids)?, serde_json::to_string(&names)?);
        self.metered(Node::PAGE, Some(scope))
    }

    /// The heartbeat only needs probe options, not the node token or host facts.
    pub(crate) fn probe_config(&self, id: i64) -> Result<Option<(String, i64)>> {
        let sql = "SELECT watch_targets, probe_extra FROM node WHERE id = ?1";
        read_optional(&self.conn(), sql, [id], |row| {
            Ok((row.get(0).unwrap_or_default(), row.get(1).unwrap_or_default()))
        })
    }

    pub(crate) fn create_node(&self, node: &Node, token: &str) -> Result<i64> {
        self.create_record("node", |tx| self.insert_node(tx, node, token))
    }

    fn check_unique(conn: &Connection, digest: &str, owner: Option<i64>) -> Result<()> {
        const DUPLICATE: &str = "SELECT 1 FROM node WHERE token_hash = ?1 AND (?2 IS NULL OR id <> ?2)";
        let duplicate = !digest.is_empty() && conn.prepare_cached(DUPLICATE)?.exists((digest, owner))?;
        anyhow::ensure!(!duplicate, "duplicate node token");
        anyhow::Ok(())
    }

    fn sealed_pair(&self, raw: &str) -> Result<(String, String)> {
        let hash = if raw.is_empty() { String::new() } else { sha256_hex(raw) };
        Ok((self.keyring.seal(raw)?, hash))
    }

    pub(crate) fn insert_node(&self, tx: &Transaction<'_>, node: &Node, token: &str) -> Result<i64> {
        let (sealed, digest) = self.sealed_pair(token)?;
        Self::check_unique(tx, &digest, None)?;
        let id = next_id(tx, "node")?;
        let generated = node.name.is_empty().then(|| format!("节点 {id}"));
        let name = generated.as_ref().unwrap_or(&node.name);
        let insert_args = params![
            id, name, sealed, node.public, node.price, node.currency, node.billing_cycle,
            node.expires_at, node.remark, node.traffic_limit, node.traffic_mode, node.traffic_reset_day,
            crate::unix_now(), node.traffic_reset_time, node.billing_timezone, node.traffic_base,
            node.mute_until, digest, node.watch_targets, node.probe_extra,
        ];
        apply_sql(
            tx,
            "INSERT INTO node (id, name, token, sort, public, price, currency, billing_cycle, \
             expires_at, remark, traffic_limit, traffic_mode, traffic_reset_day, created_at, group_name, \
             traffic_reset_time, billing_timezone, traffic_base, mute_until, token_hash, watch_targets, probe_extra) \
             VALUES (?1, ?2, ?3, (SELECT COALESCE(MIN(sort), 1) - 1 FROM node), ?4, ?5, ?6, ?7, \
             ?8, ?9, ?10, ?11, ?12, ?13, '', ?14, ?15, ?16, ?17, ?18, ?19, ?20)",
            insert_args,
        )?;
        if !node.group.is_empty() {
            Self::cluster_into_group(tx, &[id], &node.group)?;
            apply_sql(tx, "UPDATE node SET group_name = ?1 WHERE id = ?2", params![node.group, id])?;
        }
        apply_sql(tx, "INSERT INTO traffic (node_id) VALUES (?1)", [id])?;
        let auto_join_sql = "INSERT INTO ping_node (task_id, node_id) SELECT id, ?1 FROM ping_task WHERE auto_join";
        apply_sql(tx, auto_join_sql, [id]).map(|()| id)
    }

    pub(crate) fn set_registration_window(&self, key: &str, until: i64) -> Result<()> {
        let (sealed, digest) = self.sealed_pair(key)?;
        self.publish_settings(|tx, updates| {
            let deadline = until.to_string();
            put_setting(tx, "register_key", &sealed)?;
            put_setting(tx, "register_key_hash", &digest)?;
            put_setting(tx, "register_until", &deadline)?;
            put_setting(tx, "register_used", "0")?;
            updates.push(("register_key".into(), key.to_owned()));
            updates.push(("register_until".into(), deadline));
            anyhow::Ok(())
        })
    }

    pub(crate) fn register_node(&self, key: &str, node: &Node, token: &str) -> Result<Registration> {
        let digest = sha256_hex(key);
        if let Some(early) = check_registration_gate(&self.auth_reader(), &digest)? {
            return Ok(early);
        }
        self.with_tx(TransactionBehavior::Immediate, |tx| {
            if let Some(outcome) = check_registration_gate(&tx, &digest)? {
                return Ok(outcome);
            }
            let used: i64 = setting(&tx, "register_used")?.and_then(|v| v.parse().ok()).unwrap_or(0);
            if used >= crate::api::REGISTER_LIMIT {
                return Ok(Registration::Full);
            }
            let id = self.insert_node(&tx, node, token)?;
            put_setting(&tx, "register_used", &(used + 1).to_string())?;
            self.commit_issued(tx, "node", id).map(|_| Registration::Created)
        })
    }

    // A minute sample and its heartbeat share the writer. Release it
    // before returning control to the notification path.
    pub(crate) fn record_report(&self, id: i64, update: super::ReportWrite) -> Result<()> {
        let super::ReportWrite { seen: ts, capacities: [memory, swap, disk], minute } = update;
        let batch = self.reports.begin()?;
        if let Some(sample) = minute.as_ref() {
            batch.insert_metric(id, sample)?;
        }
        let sql = "UPDATE node SET last_seen = MAX(last_seen, ?2),
                   mem_total = CASE WHEN ?2 >= last_seen THEN COALESCE(?3, mem_total) ELSE mem_total END,
                   swap_total = CASE WHEN ?2 >= last_seen THEN COALESCE(?4, swap_total) ELSE swap_total END,
                   disk_total = CASE WHEN ?2 >= last_seen THEN COALESCE(?5, disk_total) ELSE disk_total END
                   WHERE id = ?1";
        apply_sql(&batch.writer, sql, (id, ts, memory, swap, disk))
    }

    pub(crate) fn update_nodes(&self, ids: &[i64], patch: &NodePatch) -> Result<bool> {
        self.commit_if(TransactionBehavior::Deferred, |&changed| changed, |tx| {
            Self::update_nodes_in(tx, ids, patch)
        })
    }

    pub(crate) fn update_nodes_in(tx: &Transaction<'_>, ids: &[i64], patch: &NodePatch) -> Result<bool> {
        if let Some(group) = patch.group.as_deref().filter(|g| !g.is_empty()) {
            Self::cluster_into_group(tx, ids, group)?;
        }
        patch.apply(tx, ids)
    }

    fn cluster_into_group(tx: &Transaction<'_>, ids: &[i64], target_group: &str) -> Result<()> {
        let selected: HashSet<_> = ids.iter().copied().collect();
        let ordered = "SELECT id, group_name FROM node ORDER BY sort, id";
        let mut kept = Vec::new();
        let mut moving = Vec::with_capacity(selected.len());
        let mut target_end = None;
        let mut origin = None::<String>;
        visit_rows(tx, ordered, [], |row| {
            let id = row.get(0)?;
            let group = row.get_ref(1)?.as_str()?;
            match selected.contains(&id) && group != target_group {
                true => {
                    let common = origin.get_or_insert_with(|| group.to_owned());
                    if common != group {
                        common.clear();
                    }
                    moving.push(id);
                }
                false => {
                    kept.push(id);
                    if group == target_group {
                        target_end = Some(kept.len());
                    }
                }
            }
            anyhow::Ok(())
        })?;
        let Some(origin) = origin else { return anyhow::Ok(()) };
        // Only the potential whole-group rename needs a second lookup.
        // The ordinary move keeps two ID lists and one shared name.
        if target_end.is_none() && !origin.is_empty() {
            let count: i64 = scalar(tx, "SELECT count(*) FROM node WHERE group_name = ?1", [origin])?;
            if count == moving.len() as i64 {
                return anyhow::Ok(());
            }
        }
        let at = target_end.unwrap_or(kept.len());
        kept.splice(at..at, moving);
        Sequence::Nodes.store(tx, &kept)
    }

    pub(crate) fn reorder(&self, list: Sequence, ids: &[i64]) -> Result<()> {
        let mut seen = HashSet::with_capacity(ids.len());
        require!(ids.iter().all(|id| seen.insert(id)), "排序里有重复的条目");
        self.edit(|tx| {
            Sequence::check_len(ids, super::table_size(tx, list.table())? as usize)?;
            list.store(tx, ids)
        })
    }

    pub(crate) fn delete_node(&self, id: i64) -> Result<bool> {
        Ok(self.delete_nodes(&[id])? != 0)
    }

    pub(crate) fn delete_nodes(&self, ids: &[i64]) -> Result<usize> {
        self.edit(|tx| {
            let selection = serde_json::to_string(ids)?;
            let execute = |sql| apply_count(tx, sql, [&selection]);
            execute("DELETE FROM ping_record WHERE node_id IN (SELECT value FROM json_each(?1))")?;
            execute("UPDATE push_check SET node_id = NULL WHERE node_id IN (SELECT value FROM json_each(?1))")?;
            execute("DELETE FROM node WHERE id IN (SELECT value FROM json_each(?1))")
        })
    }

    pub(crate) fn reset_token(&self, id: i64, token: &str) -> Result<bool> {
        let (sealed, digest) = self.sealed_pair(token)?;
        let writer = self.conn();
        Self::check_unique(&writer, &digest, Some(id))?;
        let sql = "UPDATE node SET token = ?2, token_hash = ?3 WHERE id = ?1";
        apply_changed(&writer, sql, (id, sealed, digest))
    }

    pub(crate) fn node_by_token(&self, token: &str) -> Result<Option<i64>> {
        let statement = "SELECT id, token_hash FROM node WHERE token_hash = ?1";
        match token {
            "" => Ok(None),
            raw => verified_lookup(&self.conn(), statement, "token_hash", &sha256_hex(raw), |row| row.get(0)),
        }
    }

    pub(crate) fn save_facts(
        &self, nid: i64, facts: &Value, addr: &str, resolve: impl FnOnce(&str, &str) -> String,
    ) -> anyhow::Result<Option<String>> {
        let text = |k: &str| reported_text(facts.get(k).and_then(Value::as_str).unwrap_or(""), 128);
        let num = |k: &str| facts.get(k).and_then(Value::as_i64).unwrap_or(0);
        let v4 = text("ipv4");
        let v6 = text("ipv6");
        let source = resolve(&v4, &v6);
        let values = params![
            nid, text("hostname"), text("os"), text("kernel"), text("arch"), text("virt"),
            text("cpu_name"), num("cpu_cores"), text("agent_version"), addr, v4, v6, source,
        ];
        let empty: bool = scalar(
            &self.conn(),
            "UPDATE node SET hostname = ?2, os = ?3, kernel = ?4, arch = ?5, virt = ?6, \
             cpu_name = ?7, cpu_cores = ?8, agent_version = ?9, ip = ?10, ipv4 = ?11, ipv6 = ?12, country_ip = ?13, \
             country = CASE WHEN country_ip = ?13 THEN country WHEN country_prev_ip = ?13 THEN country_prev ELSE '' END, \
             ip_rir_country = CASE WHEN country_ip = ?13 THEN ip_rir_country ELSE '' END, \
             country_prev_ip = CASE WHEN country_ip = ?13 OR country = '' THEN country_prev_ip ELSE country_ip END, \
             country_prev = CASE WHEN country_ip = ?13 OR country = '' THEN country_prev ELSE country END WHERE id = ?1 RETURNING country = ''",
            values,
        )?;
        Ok((empty && !source.is_empty()).then_some(source))
    }

    pub(crate) fn country_owed(&self, id: i64, source: &str) -> Result<bool> {
        let sql = "SELECT country = '' FROM node WHERE id = ?1 AND country_ip = ?2";
        Ok(read_optional(&self.current(), sql, (id, source), |row| row.get(0))?.unwrap_or(false))
    }

    // Always obtain the zone before the writer lock, but anchor the period
    // only after buffered reports have been flushed.
    fn with_calendar<T>(&self, read: impl FnOnce(&Connection, &Zone, DateTime<Utc>) -> T) -> T {
        let zone = self.hub_zone();
        read(&self.conn(), &zone, Utc::now())
    }

    pub(crate) fn all_traffic(&self) -> HashMap<i64, Traffic> {
        self.traffic_projection(|map: &mut HashMap<_, _>, id, meter| { map.insert(id, meter); })
    }

    pub(crate) fn month_bytes(&self) -> i128 {
        self.traffic_projection(|sum: &mut i128, _, meter| {
            *sum += i128::from(meter.month_rx.max(0)) + i128::from(meter.month_tx.max(0));
        })
    }

    fn traffic_projection<T: Default>(&self, mut include: impl FnMut(&mut T, i64, Traffic)) -> T {
        const LIST: &str = concat!(
            "SELECT t.node_id, ", counter_columns!("t.day_start = ?1"),
            " FROM traffic t JOIN node n ON n.id = t.node_id"
        );
        self.with_calendar(|conn, hub, now| -> Result<T> {
            let today = hub.date(now).to_string();
            let mut read = meter(hub, now, 1);
            let mut query = conn.prepare_cached(LIST)?;
            let rows = query.query_map([today], |row| Ok((row.get(0)?, read(row)?)))?;
            let mut result = T::default();
            for entry in rows {
                match entry {
                    Ok((id, counters)) => include(&mut result, id, counters),
                    Err(err) => warn!("skipping unreadable traffic row: {err:#}"),
                }
            }
            Ok(result)
        }).unwrap_or_else(|err| {
            warn!("traffic projection failed: {err:#}");
            T::default()
        })
    }

    pub(crate) fn accumulate(&self, nid: i64, sample: LedgerEntry<'_>, boot_at: Option<i64>) -> Result<(Traffic, i64)> {
        let at_utc = sample.arrival;
        let batch = self.reports.begin()?;
        let st = load_or_heal_traffic_state(&batch.writer, nid)?;
        let hub = Zone::hub(st.hub_tz.as_deref());
        let schedule = &st.schedule;
        let billing_zone = Zone::billing(&schedule.zone, &hub);

        let delta = st.delta(nid, &sample, boot_at);
        let mut totals = st.counters;
        let clock = Utc::now();
        // Delayed reports may advance a bucket, never move it back unless
        // the stored boundary itself is in the future.
        let clamp = |stored: &str, sample: NaiveDate, today| match stored.parse::<NaiveDate>() {
            Ok(date) if date <= today => date.max(sample),
            _ => sample,
        };
        let bill_on = |instant| billing_date(instant, schedule.clock, &billing_zone);
        let sample_day = bill_on(at_utc);
        let billed = clamp(&totals.month_start, sample_day, bill_on(clock));
        let day = clamp(&st.day_start, hub.date(at_utc), hub.date(clock)).to_string();
        totals.book(delta, period_start(billed, schedule.day).to_string(), st.day_start == day);

        let sql = "UPDATE traffic SET boot_id = ?2, last_rx = ?3, last_tx = ?4,
                   total_rx = ?5, total_tx = ?6, month_rx = ?7, month_tx = ?8, month_start = ?9,
                   day_rx = ?10, day_tx = ?11, day_start = ?12 WHERE node_id = ?1";
        apply_sql(&batch.writer, sql, (
            nid, sample.epoch, sample.counters.0, sample.counters.1, totals.total_rx, totals.total_tx,
            totals.month_rx, totals.month_tx, &totals.month_start, totals.day_rx, totals.day_tx, day,
        ))?;
        let deadline = next_reset(sample_day, schedule.day, schedule.clock, &billing_zone);
        Ok((totals, deadline))
    }

    pub(crate) fn set_traffic(&self, node_id: i64, patch: &TrafficPatch) -> Result<bool> {
        self.with_calendar(|conn, hub, now| {
            let sql = "SELECT traffic_reset_day, traffic_reset_time, billing_timezone FROM node WHERE id = ?1";
            let schedule = read_optional(conn, sql, [node_id], |row| Ok(Schedule::load(row, 0)?.period(now, hub)))?;
            let Some(period) = schedule else { return Ok(false) };
            apply_sql(conn, "INSERT OR IGNORE INTO traffic (node_id) VALUES (?1)", [node_id])?;
            patch.apply(conn, node_id, &period).map(|()| true)
        })
    }
}

scenarios! {
    shared {
        use chrono::{Local, TimeZone as _};
    }

    @check {
        billing_period_clamps_short_months_and_respects_reset_time {
            let day = |s: &str| s.parse::<NaiveDate>().unwrap();
            assert_eq!(period_start(day("2026-02-28"), 31), day("2026-02-28"));
            assert_eq!(period_start(day("2026-02-27"), 31), day("2026-01-31"));
            assert_eq!(period_start(day("2026-01-14"), 15), day("2025-12-15"));

            let utc = Zone::hub(Some("UTC"));
            let ts_before = Utc.with_ymd_and_hms(2026, 3, 10, 7, 59, 0).unwrap();
            let ts_at = Utc.with_ymd_and_hms(2026, 3, 10, 8, 0, 0).unwrap();
            assert_eq!(billing_date(ts_before, 8 * 3_600, &utc), day("2026-03-09"));
            assert_eq!(billing_date(ts_at, 8 * 3_600, &utc), day("2026-03-10"));
            let march = Utc.with_ymd_and_hms(2028, 3, 31, 8, 0, 0).unwrap();
            assert_eq!(next_reset(day("2028-02-29"), 31, 8 * 3600, &utc), march.timestamp());
        }
    }

    @check(db = crate::db::Db::open(":memory:")?) {
        page_scope_unions_names_and_ids_without_exposing_private_rows {
            let add = |group: &str, public| db.create_node(&Node {
                group: group.into(), public, name: group.into(), ..Node::default()
            }, &format!("key-{group}"));
            let east = add("East", true)?;
            let west = add("West", true)?;
            let hidden = add("east", false)?;
            let north = add("Ä", true)?;
            db.reorder(Sequence::Nodes, &[north, west, hidden, east])?;
            let select = |ids: &[i64], groups| -> Result<Vec<i64>> {
                let rows = db.page_nodes(ids, groups)?;
                assert!(rows.iter().all(|(node, _)| node.public && node.token.is_empty()));
                Ok(rows.into_iter().map(|(node, _)| node.id).collect())
            };
            assert_eq!(select(&[hidden, west, east, west], " EAST , east, ä ")?, [west, east]);
            assert_eq!(select(&[west], "eAst")?, [west, east]);
            assert_eq!(select(&[], " , ")?, [north, west, east]);
            assert!(select(&[hidden], "none")?.is_empty());
        }

        missing_batch_member_rolls_back_earlier_edits {
            let id = db.seed_node("original", false, "batch-rollback");
            let patch = NodePatch { name: Some("renamed".into()), ..NodePatch::default() };
            assert!(!db.update_nodes(&[id, id + 1], &patch)?);
            assert_eq!(db.node(id)?.unwrap().name, "original");
            assert!(db.update_nodes(&[id], &patch)?);
            assert_eq!(db.node(id)?.unwrap().name, "renamed");
        }

        editable_node_columns_round_trip_without_overwriting_host_facts {
            let id = db.create_node(&Node::default(), "persisted")?;
            let data = serde_json::json!({
                "name": "east", "public": true, "price": 22.5, "currency": "EUR",
                "billing_cycle": "yearly", "expires_at": "2029-03-04", "remark": "internal",
                "public_remark": "external", "traffic_limit": 420, "traffic_base": 1000,
                "traffic_mode": "max", "traffic_reset_day": 23, "traffic_reset_time": 3600,
                "billing_timezone": "Asia/Hong_Kong", "notify": true, "group": "pool",
                "country_pin": "DE", "ipv4_pin": "192.0.2.4", "ipv6_pin": "2001:db8::1",
                "mute_until": 1750000000, "watch_targets": "web", "probe_extra": 7
            });
            assert!(db.update_node(id, &serde_json::from_value(data.clone())?)?);
            let stored = serde_json::to_value(db.nodes()?.remove(0))?;
            assert_eq!(stored["token"], "");
            let (listed, usage) = db.fleet_usage(true)?.remove(0);
            assert_eq!(serde_json::to_value(listed)?, stored);
            assert_eq!(&usage, &db.all_traffic()[&id]);
            for (field, expected) in data.as_object().unwrap() {
                assert_eq!(&stored[field], expected, "{field}");
            }
            let clear = serde_json::json!({"expires_at": null, "token": "ignored", "mem_total": 9});
            assert!(db.update_node(id, &serde_json::from_value(clear)?)?);
            let actual = db.node(id)?.unwrap();
            assert_eq!(actual.expires_at, None);
            assert_eq!(actual.token, "persisted");
            assert_eq!(actual.mem_total, 0);
            assert_eq!(actual.name, "east");
        }

        unsuccessful_insert_does_not_publish_an_allocation {
            let first = db.create_node(&Node::default(), "first").unwrap();
            db.execute_for_test(
                "CREATE TEMP TRIGGER cancel_traffic BEFORE INSERT ON traffic
             BEGIN SELECT RAISE(ABORT, 'allocation interrupted'); END;",
            );
            assert!(db.create_node(&Node::default(), "second").is_err());
            assert_eq!(db.get("node_id_issued"), Some(first.to_string()));
            assert_eq!(db.auth_setting("node_id_issued").unwrap(), Some(first.to_string()));
            assert_eq!(db.nodes().unwrap().len(), 1);
            db.execute_for_test("DROP TRIGGER cancel_traffic");
            let next = db.create_node(&Node::default(), "second").unwrap();
            assert_eq!(next, first + 1);
            assert_eq!(db.get("node_id_issued"), Some(next.to_string()));
        }

        failed_batch_deletion_keeps_nodes_and_ping_history {
            let a = db.seed_node("first", false, "one");
            let b = db.seed_node("last", false, "two");
            db.execute_for_test(&format!(
                "INSERT INTO ping_record VALUES ({a}, 7, 180, 5);
             CREATE TEMP TRIGGER interrupt BEFORE DELETE ON node
             WHEN OLD.id = {b} BEGIN SELECT RAISE(ABORT, 'cancel delete'); END;"
            ));
            assert!(db.delete_nodes(&[a, b]).is_err());
            assert_eq!(db.present_nodes(&[b, 999, a]).unwrap(), [b, a]);
            let history = || {
                let conn = db.conn();
                conn.query_row("SELECT COUNT(*) FROM ping_record", [], |row| row.get::<_, i64>(0)).unwrap()
            };
            assert_eq!(history(), 1);
            db.execute_for_test("DROP TRIGGER interrupt");
            assert_eq!(db.delete_nodes(&[a, b, 999]).unwrap(), 2);
            assert!(db.present_nodes(&[a, b]).unwrap().is_empty());
            assert_eq!(history(), 0);
        }

        traffic_accumulates_handles_reboots_and_billing_rollover {
            let id = db.seed_node("vps", false, "tok-1");
            let t0 = Utc.with_ymd_and_hms(2026, 4, 10, 10, 0, 0).unwrap();
            let point = |epoch, counters, seconds| Transfer {
                epoch, counters, arrival: t0 + chrono::Duration::seconds(seconds),
            };
            let (first, deadline) = db.accumulate(id, point("bootA", (1_000, 500), 0), None).unwrap();
            assert!(deadline > t0.timestamp());
            assert_eq!((first.total_rx, first.total_tx), (0, 0));

            let (second, _) = db.accumulate(id, point("bootA", (1_400, 900), 60), None).unwrap();
            assert_eq!((second.total_rx, second.total_tx, second.month_rx), (400, 400, 400));

            let joined = db.fleet_usage(false)?;
            assert_eq!(joined[0].0.id, id);
            assert_eq!(&joined[0].1, &db.all_traffic()[&id]);
            // Counter rollback under same boot_id adds 0 rather than decreasing.
            let (rolled, _) = db.accumulate(id, point("bootA", (200, 100), 120), None).unwrap();
            assert_eq!((rolled.total_rx, rolled.total_tx), (400, 400));

            // Unseen reboot after last_seen books counters since boot.
            db.record_report(id, crate::db::ReportWrite { seen: t0.timestamp() + 120, ..Default::default() }).unwrap();
            let (rebooted, _) = db
                .accumulate(id, point("bootB", (300, 150), 240), Some(t0.timestamp() + 180))?;
            assert_eq!((rebooted.total_rx, rebooted.total_tx), (700, 550));
        }

        node_facts_cache_previous_country_and_token_lookup_is_constant_time {
            let id = db.seed_node("hk", false, "secret-token");
            assert_eq!(db.node_by_token("secret-token").unwrap(), Some(id));
            assert_eq!(db.node_by_token("wrong").unwrap(), None);

            let save = |ip: &str, facts| db.save_facts(id, &facts, ip, |_, _| ip.to_owned());
            assert_eq!(save("1.2.3.4", json!({"os": "Debian <12>"}))?.as_deref(), Some("1.2.3.4"));
            assert_eq!(db.node(id).unwrap().unwrap().os, "Debian 12");
            db.set_country(id, "HK", "1.2.3.4").unwrap();
            assert!(!db.country_owed(id, "1.2.3.4").unwrap());

            // Switching to a second IP clears country, switching back restores HK from country_prev without lookup.
            assert_eq!(save("5.6.7.8", json!({}))?.as_deref(), Some("5.6.7.8"));
            assert_eq!(save("1.2.3.4", json!({}))?, None);
            assert_eq!(db.node(id).unwrap().unwrap().country, "HK");

            assert!(db.reset_token(id, "rotated-token").unwrap());
            assert_eq!(db.node_by_token("secret-token").unwrap(), None);
            assert_eq!(db.node_by_token("rotated-token").unwrap(), Some(id));

            let _ = Local::now();
        }
    }
}
