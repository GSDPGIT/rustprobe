//! Periodic alert sweeps: offline/flap detection, traffic allowances,
//! hysteresis metric thresholds, hardware/service/homelab checks, SSL certs,
//! push watchdogs, expiry reminders, and fleet digests.

use std::{
    collections::{BTreeMap, HashMap, HashSet},
    sync::Arc,
    time::{Duration, Instant},
};

use anyhow::Result as AnyResult;
use chrono::{DateTime, Datelike, NaiveDate, Timelike, Utc};
#[cfg(test)]
use chrono::TimeZone as _;

use super::{
    channels::{has_any_channel, AlertPolicy, FLAP_GRACE_SECS},
    dispatch::{format_clock, Note},
};
use crate::{agent_ws::{ContainerInfo, Report, SmartInfo}, db::Node, failure_log::Recurring, calendar_zone::Zone, App, Shared};

const TRAFFIC_ALERT_KEY: &str = "traffic_alerted";
pub(crate) const DIGEST_SENT: &str = "notify_digest_sent";

const MAX_LISTED_ITEMS: usize = 20;
const SWEEP_PERIOD: Duration = Duration::from_secs(30);
const FLAP_WINDOW_SECS: i64 = 3_600;
const ITEM_COOLDOWN_SECS: i64 = 300;
const BASE_HYSTERESIS: u8 = 3;
const DEADBAND_PCT: i64 = 5;

#[derive(Clone, Copy)]
enum Gauge { Cpu, Mem, Disk, Loss }

const GAUGES: [Gauge; 4] = [Gauge::Cpu, Gauge::Mem, Gauge::Disk, Gauge::Loss];

#[derive(Debug, Clone, Copy)]
struct MetricTime {
    sweep: i64,
    arrival: Option<Instant>,
}

impl MetricTime {
    fn covers(self, start: Self, span: Duration) -> bool {
        // Sweeps don't catch up after a stalled database. Reports can also
        // arrive on opposite sides of a sweep, much closer than 30s apart.
        self.sweep.saturating_sub(start.sweep) >= span.as_secs() as i64
            && self.arrival.zip(start.arrival).is_none_or(|(end, begin)| {
                end.saturating_duration_since(begin) >= span
            })
    }
}

#[derive(Debug, Default, Clone, Copy)]
struct Latch { streak: u8, since: Option<MetricTime>, pending_limit: i64, active: bool }

impl Latch {
    fn recovery_floor(limit: i64) -> f64 {
        if limit > DEADBAND_PCT { (limit - DEADBAND_PCT) as f64 } else { limit as f64 }
    }

    // Unknown is neither another high sample nor evidence of recovery.
    fn interrupt(&mut self) {
        self.streak = 0;
        self.since = None;
    }

    fn feed(&mut self, value: f64, limit: i64, required: u8, metric: Option<MetricTime>) -> Option<bool> {
        let was_active = self.active;
        match was_active {
            true if value < Self::recovery_floor(limit) => *self = Self::default(),
            false if value >= limit as f64 => {
                // Earlier readings are only known to exceed the old limit.
                if limit > self.pending_limit {
                    self.interrupt();
                }
                self.pending_limit = limit;
                self.streak = self.streak.saturating_add(1);
                let needed = required.max(1);
                self.active = match metric {
                    Some(now) => {
                        let start = *self.since.get_or_insert(now);
                        let span = SWEEP_PERIOD * u32::from(needed - 1);
                        self.streak >= 2 && now.covers(start, span)
                    }
                    None => self.streak >= needed, // rolling loss windows
                };
            }
            false => self.interrupt(),
            true => {}
        }
        (self.active != was_active).then_some(self.active)
    }
}

#[derive(Default, Debug)]
struct SweepClock { ticks: i64 }

impl SweepClock {
    async fn tick(&mut self) -> i64 {
        if self.ticks > 0 { tokio::time::sleep(SWEEP_PERIOD).await; }
        let steady = self.ticks * SWEEP_PERIOD.as_secs() as i64;
        self.ticks += 1;
        steady
    }
}

enum Reachability {
    Unchanged,
    Down(i64),
    Recovered,
}

// The steady clock measures grace and flap windows. Only persisted timestamps
// and display durations use wall time, which can jump between sweeps.
impl NodeWatch {
    fn observe(&mut self, sample: &Sample<'_>, steady: i64, cycle: &Cycle<'_>) -> Reachability {
        let grace = cycle.policy.notify_grace * 60;
        self.present = true;
        let node = sample.host;
        // Removing a host from the policy retires its in-memory incidents,
        // even while all delivery channels are temporarily unavailable.
        if !sample.monitored() {
            self.absent = None;
            self.returned = None;
            self.health = None;
        }
        if sample.connected {
            if self.absent.take().is_some_and(|gap| steady - gap.start >= grace) {
                self.returned = Some(steady);
            }
            return if node.down_since > 0 { Reachability::Recovered } else { Reachability::Unchanged };
        }
        if !node.notify || !sample.visible() || node.last_seen == 0 {
            self.absent = None;
        } else {
            // A complete connection may fit between two polls. A changed
            // heartbeat breaks continuity, but its wall time is not a timer.
            let gap = self.absent.get_or_insert(Absence { start: steady, last_seen: node.last_seen });
            if gap.last_seen != node.last_seen && node.down_since == 0 {
                *gap = Absence { start: steady, last_seen: node.last_seen };
            }
            let start = gap.start;
            let flapping = self.returned.is_some_and(|back| start - back < FLAP_WINDOW_SECS);
            let delay = if flapping { FLAP_GRACE_SECS } else { grace };
            if cycle.is_armed && node.notify && node.down_since == 0 && steady - start >= delay {
                return Reachability::Down(node.last_seen);
            }
        }
        Reachability::Unchanged
    }
}

// A complete inventory marks continuing failures in place. Only a
// reported, complete list retires missing items; absent reports pause it.
#[derive(Default, Debug)]
struct Failures(HashMap<String, bool>);

impl Failures {
    fn mark(&mut self, key: &str) -> bool {
        match self.0.get_mut(key) {
            Some(seen) => {
                *seen = true;
                false
            }
            None => self.0.insert(key.to_owned(), true).is_none(),
        }
    }

    fn inventory<'a, T: 'a>(&mut self, items: impl IntoIterator<Item = &'a T>, mut check: impl FnMut(&mut Self, &'a T)) {
        for item in items {
            check(self, item);
        }
        self.finish();
    }

    fn finish(&mut self) {
        self.0.retain(|_, seen| std::mem::take(seen));
    }
}

#[derive(Default, Debug)]
struct Health {
    gauges: [Latch; GAUGES.len()],
    space: DiskSources,
    last_gauge_stamp: Option<(u64, u64)>,
    containers: Failures,
    disks: HashMap<String, DiskIncident>,
    services: Failures,
    homelab: Failures,
    oom: Option<(String, u64)>,
}

impl Health {
    fn new_kills(&mut self, report: &Report) -> Option<(u64, u64)> {
        let count = report.figure("oom_kills")?.as_u64()?;
        // A changed interface digest after '/' is not a new kernel boot.
        let epoch = report.boot_id_str().unwrap_or_default();
        let boot = epoch.split_once('/').map_or(epoch, |(id, _)| id);
        match &mut self.oom {
            Some((id, last)) if id == boot => {
                let previous = std::mem::replace(last, count);
                (count > previous).then(|| (count - previous, count))
            }
            _other => {
                self.oom = Some((boot.to_owned(), count));
                Option::None
            }
        }
    }
}

#[derive(Debug)]
struct Absence {
    start: i64,
    last_seen: i64,
}

#[derive(Default, Debug)]
struct NodeWatch {
    present: bool,
    absent: Option<Absence>,
    returned: Option<i64>,
    health: Option<Box<Health>>,
}

#[derive(Clone, Copy, Eq, Hash, PartialEq)]
enum ItemKind { Service, Container, Homelab }

type Cooldowns = HashMap<(i64, ItemKind, String), i64>;

struct WatchState {
    epoch: u64,
    nodes: HashMap<i64, NodeWatch>,
    cert_days_sent: HashMap<i64, CertNotice>,
    cooldowns: Cooldowns,
    reachability_err: Recurring,
    traffic_err: Recurring,
}

impl Default for WatchState {
    fn default() -> Self {
        WatchState {
            epoch: 0,
            nodes: HashMap::new(),
            cert_days_sent: HashMap::new(),
            cooldowns: HashMap::new(),
            reachability_err: Recurring::new("recording node reachability"),
            traffic_err: Recurring::new("recording the traffic steps announced"),
        }
    }
}

// Outside and paused both suppress delivery, but only leaving a
// watched group discards health history.
#[derive(Clone, Copy, PartialEq)]
enum Scope { Outside, Paused, Visible }

struct Sample<'a> {
    host: &'a Node,
    scope: Scope,
    connected: bool,
    report: Option<Arc<Report>>,
    report_stamp: Option<(u64, u64)>,
    arrival: Option<Instant>,
}

impl Sample<'_> {
    fn monitored(&self) -> bool { self.host.notify && self.scope != Scope::Outside }
    fn visible(&self) -> bool { self.scope == Scope::Visible }
    fn eligible(&self) -> bool { self.host.notify && self.visible() && self.connected }
}

fn group_filter(app: &App) -> impl Fn(&str) -> bool {
    app.db.read_settings(groups_from)
}

fn groups_from(values: &HashMap<String, String>) -> impl Fn(&str) -> bool + use<> {
    let raw = values.get("notify_groups").map_or("", String::as_str);
    let groups: Vec<_> = crate::csv_items(raw).map(str::to_owned).collect();
    move |name| groups.is_empty() || groups.iter().any(|g| g.eq_ignore_ascii_case(name.trim()))
}

pub(crate) fn group_allowed(app: &App, group: &str) -> bool {
    group_filter(app)(group)
}

fn required_sweeps(mins: i64) -> u8 {
    let step = SWEEP_PERIOD.as_secs().max(1) as i64;
    let sweeps = mins.saturating_mul(60) / step;
    // The first reading starts the interval. Thirty minutes span 61 observations.
    sweeps.saturating_add(1).clamp(i64::from(BASE_HYSTERESIS), 61) as u8
}

type Rows<'a> = Vec<(&'a str, &'a str, String)>;

// Names and details may contain commas or line breaks. Preserve row boundaries
// until routing, including rows beyond the first page of the admin summary.
#[derive(Debug)]
pub(super) struct MixedBatch {
    icon: &'static str,
    suffix: &'static str,
    rows: Vec<(String, String, String)>,
}

impl MixedBatch {
    pub(super) fn scoped(&self, event: &'static str, groups: &[String]) -> Option<Note> {
        let entries = self.rows.iter().filter(|(_, group, _)| {
            groups.iter().any(|allowed| allowed.eq_ignore_ascii_case(group))
        }).map(|(name, group, detail)| (name.as_str(), group.as_str(), detail.as_str()));
        format_note(event, self.icon, self.suffix, entries)
    }
}

fn pack_note<'a>(
    event: &'static str,
    icon: &'static str,
    suffix: &'static str,
    entries: impl IntoIterator<Item = (&'a str, &'a str, String)>,
) -> Option<Note> {
    // Use the same group labels as the global filter and single-node emit.
    // Normalize before building both the summary and the per-channel rows.
    let rows: Rows<'_> = entries.into_iter()
        .map(|(name, group, detail)| (name, group.trim(), detail))
        .collect();
    let first = rows.first()?.1;
    let mut note = format_note(event, icon, suffix, rows.iter().map(|(n, g, d)| (*n, *g, d.as_str())))?;
    if rows.iter().any(|(_, g, _)| !g.eq_ignore_ascii_case(first)) {
        // The node field and omitted count use all rows. No group selector
        // can display a detail beyond that group's own first page.
        let mut listed = HashMap::new();
        let rows = rows.into_iter().map(|(name, group, detail)| {
            let count = listed.entry(group).or_insert(0usize);
            *count += 1;
            let shown = if *count <= MAX_LISTED_ITEMS { detail } else { String::new() };
            (name.to_owned(), group.to_owned(), shown)
        }).collect();
        note.batch = Some(Arc::new(MixedBatch { icon, suffix, rows }));
    }
    Some(note)
}

fn format_note<'a>(
    event: &'static str,
    icon: &str,
    suffix: &str,
    entries: impl IntoIterator<Item = (&'a str, &'a str, &'a str)>,
) -> Option<Note> {
    use std::fmt::Write;
    let mut rows = entries.into_iter().peekable();
    let (name, group, message) = rows.next()?;
    let mut note = Note::compose(event, String::new(), message.to_owned()).for_node(name, group);
    if rows.peek().is_none() {
        note.title = format!("{icon} {name} {suffix}");
        return Some(note);
    }
    let mut seen = HashSet::from([group]);
    // A host can contribute multiple service, drive or homelab incidents.
    // Keep each detail while listing a host only once in the template field.
    let multi = matches!(event, "service" | "smart" | "container" | "homelab" | "homelab_ok");
    let mut hosts = multi.then(|| HashSet::from([(name, group)]));
    note.message.insert_str(0, &format!("{name} · "));
    let mut total = 1usize;
    for (name, group, detail) in rows {
        total += 1;
        if hosts.as_mut().is_none_or(|set| set.insert((name, group))) {
            note.node.push_str(", ");
            note.node.push_str(name);
        }
        if !group.is_empty() && seen.insert(group) {
            note.groups.push(group.to_owned());
        }
        if total <= MAX_LISTED_ITEMS {
            write!(note.message, "\n{name} · {detail}").ok()?;
        }
    }
    let items = matches!(event, "cert" | "push") || hosts.is_some_and(|set| set.len() < total);
    if total > MAX_LISTED_ITEMS {
        let unit = if items { "项" } else { "台" };
        write!(note.message, "\n……另外 {} {unit}", total - MAX_LISTED_ITEMS).ok()?;
    }
    let unit = if items { "项" } else { "台节点" };
    note.title = format!("{icon} {total} {unit}{suffix}");
    Some(note)
}

pub fn renewed(app: &App, rolled: Rows<'_>) {
    if !rolled.is_empty() && app.db.read_settings(AlertPolicy::notify_expiry) > 0 {
        let allowed = group_filter(app);
        let rows = rolled.into_iter().filter(|(_, group, _)| allowed(group));
        if let Some(note) = pack_note("renew", "🔁", "已自动续期", rows) {
            super::dispatch::send(app, note);
        }
    }
}

fn due_within(node: &Node, hub: &Zone, utc: DateTime<Utc>, days: i64) -> Option<(NaiveDate, i64)> {
    let (end, today) = node.expiry_dates(utc, hub)?;
    let left = (end - today).num_days();
    (0..=days).contains(&left).then_some((end, left))
}

enum Digest {
    Expiry(i64),
    Fleet { hour: u32, weekly: bool },
}

impl Digest {
    fn collect_with(
        self, hub: &App, epoch: u64, utc: DateTime<Utc>, enqueue: Option<fn(&App, Note) -> bool>,
    ) -> AnyResult<Option<Note>> {
        let (key, hour, weekly) = match self {
            Self::Expiry(0) => return anyhow::Ok(Option::None),
            Self::Expiry(_) => ("notify_expiry_sent", 9, false),
            Self::Fleet { hour, weekly } => (DIGEST_SENT, hour, weekly),
        };
        let zone = hub.db.hub_zone();
        let local = zone.local(utc);
        let due = local.hour() >= hour && (!weekly || local.weekday() == chrono::Weekday::Mon);
        let day = local.date_naive().to_string();
        if !due || hub.db.get(key).as_ref() == Some(&day) || !has_any_channel(hub) {
            return anyhow::Ok(Option::None);
        }
        let summary = match self {
            Self::Expiry(days) => upcoming_note(hub, utc, &zone, days)?,
            Self::Fleet { .. } => Some(build_fleet_digest(hub, utc)?),
        };
        if hub.db.restore_epoch() != epoch { return Ok(None); }
        match (summary, enqueue) {
            (Some(note), Some(deliver)) => {
                if deliver(hub, note.in_epoch(epoch)) {
                    hub.db.set_alert_checkpoint(key, &day, epoch)?;
                }
                anyhow::Ok(Option::None)
            }
            (other, _) => {
                // Empty reminder lists count as completed runs, failed reads do not.
                hub.db.set_alert_checkpoint(key, &day, epoch)?;
                Ok(other)
            }
        }
    }

    #[cfg(test)]
    fn collect(self, hub: &App, utc: DateTime<Utc>) -> AnyResult<Option<Note>> {
        self.collect_with(hub, hub.db.restore_epoch(), utc, None)
    }
}

pub(crate) fn dispatch_expiry_digest(hub: &App, timestamp: DateTime<Utc>) -> AnyResult<()> {
    let epoch = hub.db.restore_epoch();
    let days = hub.db.read_settings(AlertPolicy::notify_expiry);
    Digest::Expiry(days).collect_with(hub, epoch, timestamp, Some(super::dispatch::send_bound)).map(|_| ())
}

pub(crate) fn dispatch_fleet_digest(hub: &App, timestamp: DateTime<Utc>) -> AnyResult<()> {
    let epoch = hub.db.restore_epoch();
    let schedule = hub.db.read_settings(|settings| {
        let weekly = match settings.get("digest_schedule")?.as_str() {
            "weekly" => true,
            "daily" => false,
            _other => return Option::None,
        };
        Some(Digest::Fleet { weekly, hour: AlertPolicy::digest_hour(settings) as u32 })
    });
    schedule.map_or(anyhow::Ok(()), |digest| digest.collect_with(hub, epoch, timestamp, Some(super::dispatch::send_bound)).map(|_| ()))
}

#[cfg(test)]
pub fn expiry_digest(hub: &App, timestamp: DateTime<impl chrono::TimeZone>) -> AnyResult<Option<Note>> {
    let days = hub.db.read_settings(AlertPolicy::notify_expiry);
    Digest::Expiry(days).collect(hub, timestamp.with_timezone(&Utc))
}

fn upcoming_note(app: &App, utc: DateTime<Utc>, zone: &Zone, window: i64) -> AnyResult<Option<Note>> {
    let allowed = group_filter(app);
    let nodes = app.db.watch_nodes()?;
    let mut upcoming = Vec::new();
    for node in nodes.iter().filter(|n| allowed(&n.group)) {
        if let Some((end, left)) = due_within(node, zone, utc, window) {
            upcoming.push((end, left, node.name.as_str(), node.group.as_str()));
        }
    }
    upcoming.sort_unstable();
    let rows = upcoming.into_iter().map(|(exp, left, name, group)| {
        let detail = match left {
            0 => format!("{exp} 今天到期"),
            _ => format!("{exp} 还剩 {left} 天"),
        };
        (name, group, detail)
    });
    Ok(pack_note("expiry", "⏳", "即将到期", rows))
}

pub(super) fn build_fleet_digest(app: &App, utc: DateTime<Utc>) -> AnyResult<Note> {
    let nodes = app.db.watch_nodes()?;
    let hub_tz = app.db.hub_zone();
    let sla = app.db.sla_summary(utc, &hub_tz).unwrap_or_default();
    let mut totals = crate::db::FleetTotals::default();
    {
        let connected = app.agents();
        for host in &nodes {
            totals.include(connected.contains_key(&host.id), sla.get(&host.id).and_then(|row| row.0));
        }
    }
    let (total, online) = (totals.total, totals.online);
    let offline = total - online;
    let mut costs = BTreeMap::<String, f64>::new();
    let mut soon = 0usize;
    for host in &nodes {
        soon += usize::from(due_within(host, &hub_tz, utc, 14).is_some());
        if host.price > 0.0 && host.price.is_finite() {
            let code = match host.currency.trim() {
                "" => "USD".to_owned(),
                currency => currency.to_ascii_uppercase(),
            };
            *costs.entry(code).or_default() += crate::runtime::monthly_equivalent(host.price, &host.billing_cycle);
        }
    }
    let sla_row = totals.mean().map_or_else(
        || "近 30 天可用率：暂无足够历史数据".to_owned(),
        |value| format!("近 30 天平均 SLA：{value:.2}%"),
    );
    let mut cost_row = String::from("折算月度成本：");
    if costs.is_empty() {
        cost_row.push_str("未配置账单");
    }
    for (index, (code, value)) in costs.into_iter().enumerate() {
        use std::fmt::Write;
        if index != 0 {
            cost_row.push_str(" / ");
        }
        write!(cost_row, "{code} {value:.2}")?;
    }
    let gib = app.db.month_bytes() as f64 / (1u64 << 30) as f64;
    let flow = match gib >= 1024.0 {
        true => format!("{:.2} TiB", gib / 1024.0),
        false => format!("{gib:.2} GiB"),
    };

    let message = format!(
        "节点概览：共 {total} 台（在线 {online} · 离线 {offline}）\n{sla_row}\n本期累计流量：{flow}\n{cost_row}\n14 天内到期：{soon} 台"
    );
    Ok(Note::compose("digest", "📊 舰队运行与成本简报", message).at(utc.timestamp()))
}

#[cfg(test)]
pub fn fleet_digest(hub: &App, timestamp: DateTime<impl chrono::TimeZone>) -> AnyResult<Option<Note>> {
    let schedule = hub.db.read_settings(|settings| {
        let weekly = match settings.get("digest_schedule")?.as_str() {
            "weekly" => true,
            "daily" => false,
            _other => return Option::None,
        };
        Some(Digest::Fleet { weekly, hour: AlertPolicy::digest_hour(settings) as u32 })
    });
    schedule.map_or(anyhow::Ok(Option::None), |digest| digest.collect(hub, timestamp.with_timezone(&Utc)))
}

fn check_push_watchdogs(app: &App, now: i64) -> AnyResult<Option<Note>> {
    let expired = app.db.expire_checks(now)?;
    if expired.is_empty() || !app.db.read_settings(AlertPolicy::notify_push) {
        return Ok(None);
    }
    // A single scan can expire more checks than the entire delivery queue.
    // Keep rows until channel grouping, just like node outage batches.
    let rows = expired.iter().filter(|item| item.notify).map(|alert| {
        let baseline = if alert.last_push_at > 0 { alert.last_push_at } else { alert.created_at };
        let elapsed = now.saturating_sub(baseline);
        let body = format!(
            "监控项「{}」已超过 {elapsed} 秒未上报心跳（期望周期 {}s + 宽限 {}s）",
            alert.name, alert.interval_secs, alert.grace_secs
        );
        (alert.name.as_str(), alert.group_name.trim(), body)
    });
    Ok(pack_note("push", "🔴", "被动心跳超时", rows))
}

// The sweep owns this bounded batch and holds no database/agent locks.
// Its transitions have already committed, so wait for inbox capacity.
async fn queue_sweep(app: &App, epoch: u64, now: i64, events: Vec<Note>) -> bool {
    for event in events {
        let Ok(slot) = app.notes.reserve().await else { return false };
        if app.db.restore_epoch() != epoch { break; }
        slot.send(event.at(now).in_epoch(epoch));
    }
    true
}

pub(crate) async fn watch(app: Shared) {
    let mut state = WatchState::default();
    let errors = Recurring::new("the notification sweep");
    let push_errors = Recurring::new("the push timeout sweep");
    // A slow database must not cause catch-up polls or advance debounce
    // timers by more than one observation. The first poll is immediate.
    let mut clock = SweepClock::default();
    loop {
        let steady = clock.tick().await;
        let epoch = app.db.restore_epoch();
        let timestamp = crate::unix_now();
        let events = tokio::task::block_in_place(|| {
            let mut events = Vec::new();
            match check_push_watchdogs(&app, timestamp) {
                Ok(watchdogs) => {
                    push_errors.succeeded();
                    events.extend(watchdogs);
                }
                Err(err) => { push_errors.failed(crate::db::error_code(&err), &err); }
            }
            match run_sweep(&app, &mut state, timestamp, steady) {
                Ok(batch) => {
                    errors.succeeded();
                    events.extend(batch);
                }
                Err(err) => { errors.failed(crate::db::error_code(&err), &err); }
            }
            events
        });
        if epoch != app.db.restore_epoch() { continue; }
        if !queue_sweep(&app, epoch, timestamp, events).await {
            tracing::warn!("notification inbox closed; stopping periodic alert sweeps");
            break;
        }
    }
}

fn format_span(secs: i64) -> String {
    let minutes = secs.max(0) / 60;
    let hours = minutes / 60;
    let days = hours / 24;
    match (days, hours) {
        (0, 0) => format!("{minutes} 分钟"),
        (0, _) => format!("{hours} 小时 {} 分钟", minutes % 60),
        _ => format!("{days} 天 {} 小时", hours % 24),
    }
}

fn format_gb(bytes: i64, base: u32) -> String {
    let units = bytes as f64 / f64::from(base).powi(3);
    format!("{units:.2} GB")
}

fn container_unhealthy(c: &ContainerInfo) -> bool {
    let state = c.state.trim();
    state.eq_ignore_ascii_case("dead")
        || c.status.to_ascii_lowercase().contains("unhealthy")
        || (state.eq_ignore_ascii_case("exited") && !c.status.starts_with("Exited (0)") && !c.status.contains("(0)"))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum DiskLevel { Warning, Critical }

#[derive(Debug, Clone, Copy)]
struct DiskIncident {
    peak: DiskLevel,
    saw_wear: bool,
}

fn disk_alarm(failures: &mut HashMap<String, DiskIncident>, disk: &SmartInfo) -> Option<String> {
    let is = |states: &[&str]| states.iter().any(|v| disk.health.trim().eq_ignore_ascii_case(v));
    let wear = disk.wear_pct.filter(|&w| w >= 90);
    let prior = failures.get(&disk.device).copied();
    let saw_wear = wear.is_some() || prior.is_some_and(|alert| alert.saw_wear);
    let level = if is(&["crit", "critical", "bad", "failed"]) || wear == Some(100) {
        DiskLevel::Critical
    } else if is(&["warn", "warning"]) || wear.is_some() {
        DiskLevel::Warning
    } else {
        // A passing self-test without endurance data cannot resolve known wear.
        if is(&["ok", "healthy", "passed"]) && (!saw_wear || disk.wear_pct.is_some()) {
            failures.remove(&disk.device);
        }
        return None;
    };
    if let Some(alert) = failures.get_mut(&disk.device).filter(|alert| alert.peak >= level) {
        alert.saw_wear = saw_wear;
        return None;
    }
    failures.insert(disk.device.clone(), DiskIncident { peak: level, saw_wear });
    let tag = match disk.model.as_str() {
        "" => disk.device.clone(),
        model => format!("{} ({model})", disk.device),
    };
    match (level, wear) {
        (DiskLevel::Warning, Some(w)) => Some(format!("硬盘 {tag} 寿命已磨损 {w}%")),
        (DiskLevel::Warning, None) => Some(format!("硬盘 {tag} 健康状态预警（{}）", disk.health)),
        (DiskLevel::Critical, Some(100)) => Some(format!("硬盘 {tag} 健康状态危急（已磨损 100%）")),
        _ => Some(format!("硬盘 {tag} 健康状态危急（{}）", disk.health)),
    }
}

// The agent relays NUT and apcupsd status tokens verbatim. Only a positive
// report of line power can close an incident, even after a reporting gap.
fn ups_alarm(status: &str) -> Option<bool> {
    let has = |states: &[&str]| status.split_whitespace()
        .any(|s| states.iter().any(|v| v.eq_ignore_ascii_case(s)));
    if has(&["OB", "LB", "ONBATT", "LOWBATT"]) {
        Some(true)
    } else if has(&["OL", "ONLINE"]) && !has(&["COMMLOST", "NOCOMM", "UNKNOWN", "OFF", "SHUTTING"]) {
        Some(false)
    } else {
        None
    }
}

fn run_sweep(app: &App, st: &mut WatchState, now: i64, steady: i64) -> AnyResult<Vec<Note>> {
    let epoch = app.db.restore_epoch();
    if st.epoch != epoch {
        *st = WatchState { epoch, ..Default::default() };
    }
    let nodes = app.db.watch_nodes()?;
    let (policy, allowed) = app.db.read_settings(|values| (AlertPolicy::from(values), groups_from(values)));
    let cycle = Cycle { app, clock: now, steady, policy, is_armed: has_any_channel(app) };
    let samples: Vec<_> = {
        let agents = app.agents();
        let mut collected = Vec::with_capacity(nodes.len());
        for host in &nodes {
            let agent = agents.get(&host.id);
            let scope = match allowed(&host.group) {
                false => Scope::Outside,
                true if host.mute_until > now => Scope::Paused,
                true => Scope::Visible,
            };
            let eligible = agent.filter(|_| cycle.is_armed && scope == Scope::Visible && host.notify);
            let report = eligible.and_then(|live| live.metrics.clone());
            let report_stamp = report.as_ref().and_then(|_| eligible.map(|live| (live.session, live.report_seq)));
            let arrival = eligible.and_then(|live| live.report_arrival());
            collected.push(Sample { host, scope, connected: agent.is_some(), report, report_stamp, arrival });
        }
        collected
    };

    let mut changes = Changes::default();
    let mut failure = None;
    let mut busy = false;
    for sample in &samples {
        let node = sample.host;
        let watch = st.nodes.entry(node.id).or_default();
        let (since, down) = match watch.observe(sample, steady, &cycle) {
            Reachability::Unchanged => continue,
            Reachability::Recovered => (0, false),
            Reachability::Down(seen) => (seen.min(now), true),
        };
        // Earlier transitions have already committed. Never discard their
        // notifications or acknowledge a transition that did not commit.
        if busy { continue; }
        match app.db.set_down_since_if(node, since, epoch) {
            Ok(true) => {}
            Ok(false) => continue,
            Err(err) => {
                use rusqlite::ErrorCode::{DatabaseBusy, DatabaseLocked};
                // Avoid one busy timeout per node on a locked database.
                busy = matches!(crate::db::error_code(&err), Some(DatabaseBusy | DatabaseLocked));
                failure.get_or_insert_with(|| err.context(format!("updating node {}", node.id)));
                continue;
            }
        }
        if sample.visible() && node.notify {
            let detail = match down {
                true => format!("最后上报 {}", format_clock(since, app.db.hub_zone())),
                false => format!("离线 {}", format_span(now - node.down_since)),
            };
            changes.record(node, down, detail);
        }
    }
    if let Some(err) = failure {
        st.reachability_err.failed(crate::db::error_code(&err), &err);
    } else {
        st.reachability_err.succeeded();
    }
    // Use the persistent watch index as this sweep's membership set.
    st.nodes.retain(|_, watch| std::mem::take(&mut watch.present));
    st.cooldowns.retain(|(id, kind, _), ts| {
        let enabled = match kind {
            ItemKind::Service => cycle.policy.notify_service,
            ItemKind::Container => cycle.policy.notify_container,
            ItemKind::Homelab => cycle.policy.notify_homelab,
        };
        enabled && st.nodes.get(id).is_some_and(|watch| watch.health.is_some())
            && (0..ITEM_COOLDOWN_SECS).contains(&steady.saturating_sub(*ts))
    });
    let mut emitted = Vec::new();
    changes.append_to(&mut emitted, ("offline", "🔴", "离线"), ("online", "恢复在线"));
    emitted.extend(cycle.traffic(st, &samples)?);
    cycle.health(st, &samples, &mut emitted);
    Ok(emitted)
}

struct Cycle<'a> {
    app: &'a App,
    is_armed: bool,
    clock: i64,
    steady: i64,
    policy: AlertPolicy,
}

impl Cycle<'_> {
    fn traffic(&self, st: &mut WatchState, samples: &[Sample<'_>]) -> AnyResult<Option<Note>> {
        let app = self.app;
        let pct_limit = self.policy.notify_traffic;
        let raw_state = app.db.get(TRAFFIC_ALERT_KEY);
        let parsed: Option<BTreeMap<i64, (String, i64)>> =
            raw_state.as_deref().and_then(|s| serde_json::from_str(s).ok());
        let initialized = parsed.is_some();
        let mut tracker = parsed.unwrap_or_default();
        tracker.retain(|id, _| st.nodes.contains_key(id));

        let eligible = if self.is_armed && pct_limit > 0 { samples } else { &[] };
        let mut candidates = eligible.iter().filter(|s| s.visible() && s.host.traffic_limit > 0).peekable();
        // No quota to check: still prune and persist the tracker, but skip the fleet query.
        let traffic = candidates.peek().map(|_| app.db.all_traffic());
        let alerts = candidates.filter_map(|sample| {
            let node = sample.host;
            let t = traffic.as_ref()?.get(&node.id)?;
            let (used, mode_lbl) = t.monthly_meter(&node.traffic_mode);
            let share = i128::from(used) * 100 / i128::from(node.traffic_limit);
            let tier = [100, pct_limit].into_iter().find(|&p| share >= i128::from(p)).unwrap_or(0);
            let prior = tracker.get(&node.id).filter(|(month, _)| *month == t.month_start).map(|v| v.1);
            // A correction can lower usage, but cannot rearm an already reported
            // tier. A different billing period has no prior tier.
            if prior.is_some_and(|old| tier <= old) {
                return None;
            }
            tracker.insert(node.id, (t.month_start.clone(), tier));
            (initialized && tier > 0).then(|| {
                let used = format_gb(used, node.traffic_base);
                let limit = format_gb(node.traffic_limit, node.traffic_base);
                let start = &t.month_start;
                let detail = format!("已用 {share}%，{used} / {limit}（{mode_lbl}），本期自 {start} 起");
                (node.name.as_str(), node.group.as_str(), detail)
            })
        });
        let note = pack_note("traffic", "⚠️", "流量提醒", alerts);

        let serialized = serde_json::to_string(&tracker)?;
        let changed = raw_state.as_ref() != Some(&serialized);
        let published = changed.then(|| app.db.set_alert_checkpoint(TRAFFIC_ALERT_KEY, &serialized, st.epoch)).transpose();
        Ok(match published {
            Ok(_saved) => {
                st.traffic_err.succeeded();
                note
            }
            Err(err) => {
                st.traffic_err.failed(("save", crate::db::error_code(&err)), err.context("saving them"));
                Option::None
            }
        })
    }
}

#[derive(Default, Debug)]
struct Changes<'a> {
    alerts: Rows<'a>,
    recoveries: Rows<'a>,
}

impl<'a> Changes<'a> {
    fn record(&mut self, node: &'a Node, failed: bool, message: String) {
        let rows = if failed { &mut self.alerts } else { &mut self.recoveries };
        rows.push((&node.name, &node.group, message));
    }

    fn append_to(
        self,
        out_notes: &mut Vec<Note>,
        (event, icon, title): (&'static str, &'static str, &'static str),
        (recovery, restored): (&'static str, &'static str),
    ) {
        out_notes.extend(pack_note(event, icon, title, self.alerts));
        out_notes.extend(pack_note(recovery, "🟢", restored, self.recoveries));
    }
}

struct Threshold<'a> {
    gauge: Gauge,
    limit: i64,
    required: u8,
    changes: Changes<'a>,
}

impl<'a> Threshold<'a> {
    fn read(&mut self, health: &mut Health, node: &'a Node, rep: &Report, time: MetricTime) {
        let reading = match self.gauge {
            Gauge::Cpu => rep.figure("cpu").and_then(serde_json::Number::as_f64).map(|pct| (pct, None)),
            Gauge::Mem => used_pct(rep, "mem_used", "mem_total", node.mem_total).map(|pct| (pct, None)),
            Gauge::Disk => health.space.read(rep, node.disk_total, self.limit, &mut health.gauges[Gauge::Disk as usize]),
            Gauge::Loss => return, // queried once per fleet below
        };
        if let Some((pct, source)) = reading {
            self.sample(health, node, pct, source, Some(time));
        } else {
            health.gauges[self.gauge as usize].interrupt();
        }
    }

    fn sample(&mut self, health: &mut Health, host: &'a Node, pct: f64, source: Option<&str>, time: Option<MetricTime>) {
        let latch = &mut health.gauges[self.gauge as usize];
        if let Some(high) = latch.feed(pct, self.limit, self.required, time) {
            let mut detail = match (self.gauge, source, high) {
                (Gauge::Disk, Some(mount), true) => format!("分区 {mount} 已用 {pct:.1}%"),
                (Gauge::Loss, Some(probe), _) => format!("{probe} 丢包 {pct:.1}%"),
                _ => format!("当前 {pct:.1}%"),
            };
            if high {
                use std::fmt::Write;
                let _ = write!(detail, "（阈值 {}%）", self.limit);
            }
            self.changes.record(host, high, detail);
        }
    }
}

fn used_pct(rep: &Report, used: &str, total: &str, fallback: i64) -> Option<f64> {
    let used = rep.figure(used)?.as_f64()?;
    let total = rep.figure(total).and_then(serde_json::Number::as_f64).unwrap_or(fallback as f64);
    (total > 0.0).then(|| used * 100.0 / total)
}

// The aggregate includes filesystems outside the visible mount list. Neither
// a low aggregate nor a partial mount report proves the other has recovered.
#[derive(Default, Debug)]
struct DiskSources {
    aggregate: bool,
    mounts: HashSet<String>,
    overflow: bool,
}

impl DiskSources {
    fn read<'a>(&mut self, rep: &'a Report, fallback: i64, limit: i64, latch: &mut Latch) -> Option<(f64, Option<&'a str>)> {
        const MAX: usize = wire_codec::telemetry::MAX_DISKS;
        let floor = Latch::recovery_floor(limit);
        if !latch.active {
            self.aggregate = false;
            self.mounts.clear();
            self.overflow = false;
        } else if let Some(list) = rep.disks() {
            // Only agents that reserve a slot for the fullest omitted
            // partition send the count. A low maximum then covers hidden
            // mounts too. Legacy or inconclusive frames cannot prove that.
            let count = rep.disk_mount_count().and_then(serde_json::Number::as_u64);
            let valid = list.len() == MAX && list.iter().all(|m| !m.mount.is_empty() && m.total > 0 && m.used <= m.total)
                && list.windows(2).all(|pair| pair[0].mount < pair[1].mount);
            let peak_cleared = valid && count.is_some_and(|n| n > MAX as u64 && n <= u64::from(u32::MAX))
                && list.iter().all(|m| m.used as f64 * 100.0 / (m.total as f64) < floor);
            let complete = valid && count == Some(MAX as u64);
            let capped = list.len() == MAX && !complete && !peak_cleared;
            self.overflow &= capped;
            let mut observed = self.aggregate || self.overflow || peak_cleared;
            self.mounts.retain(|name| {
                let mut seen = false;
                let unresolved = list.iter().any(|m| {
                    if m.mount != *name { return false; }
                    seen = true;
                    m.total == 0 || m.used as f64 * 100.0 / m.total as f64 >= floor
                });
                observed |= seen || capped;
                unresolved || (!seen && capped)
            });
            if !observed {
                *latch = Latch::default();
            }
        }
        let mut worst = used_pct(rep, "disk_used", "disk_total", fallback).map(|pct| (pct, None));
        if let Some((pct, _)) = worst {
            self.aggregate = pct >= limit as f64 || (self.aggregate && pct >= floor);
        }
        for mount in rep.disks().into_iter().flatten().filter(|m| m.total > 0) {
            let pct = mount.used as f64 * 100.0 / mount.total as f64;
            if pct >= limit as f64 && !self.mounts.contains(&mount.mount) {
                // Bound memory even when every frame has different names.
                if self.mounts.len() < MAX {
                    self.mounts.insert(mount.mount.clone());
                } else {
                    self.overflow = true;
                }
            }
            // On a threshold breach prefer a named mount over a tied aggregate.
            if worst.is_none_or(|(cur, name)| {
                pct > cur || (name.is_none() && pct >= limit as f64 && (pct - cur).abs() < 1e-6)
            }) {
                worst = Some((pct, Some(mount.mount.as_str())));
            }
        }
        worst.filter(|(pct, _)| !latch.active || *pct >= floor ||
            (!self.aggregate && !self.overflow && self.mounts.is_empty()))
    }
}

struct ItemSweep<'a, 'state> {
    host: &'a Node,
    sampled_at: i64,
    cooldowns: &'state mut Cooldowns,
}

impl<'a> ItemSweep<'a, '_> {
    fn home(
        &mut self, seen: &mut Failures, changes: &mut Changes<'a>,
        key: &str, fault: bool, describe: impl FnOnce(bool) -> String,
    ) {
        if let Some(failed) = self.transition(seen, ItemKind::Homelab, key, fault) {
            changes.record(self.host, failed, describe(failed));
        }
    }

    // Record even a suppressed failure. Recovery is independent of cooldown,
    // and a continuing failure must not re-fire when the cooldown expires.
    fn transition(&mut self, active: &mut Failures, kind: ItemKind, key: &str, failed: bool) -> Option<bool> {
        if !failed {
            return active.0.remove(key).map(|_| false);
        }
        active.mark(key).then_some(())?;
        let item = (self.host.id, kind, key.to_owned());
        // run_sweep prunes expired and future timestamps before checking items.
        match self.cooldowns.entry(item) {
            std::collections::hash_map::Entry::Occupied(_) => Option::None,
            std::collections::hash_map::Entry::Vacant(slot) => {
                slot.insert(self.sampled_at);
                Some(true)
            }
        }
    }
}

impl NodeWatch {
    // Pausing delivery preserves active incidents, not unobserved streaks.
    // Removing a node from the policy forgets its health history.
    fn active_health(&mut self, cycle: &Cycle<'_>, sample: &Sample<'_>, gauges: &[Threshold<'_>]) -> Option<&mut Health> {
        let policy = &cycle.policy;
        let active = cycle.is_armed && sample.eligible();
        let state = match active {
            true => self.health.get_or_insert_with(Box::default),
            false => self.health.as_mut()?,
        };
        for gauge in gauges {
            let latch = &mut state.gauges[gauge.gauge as usize];
            if gauge.limit <= 0 {
                *latch = Latch::default();
            } else if !active {
                latch.interrupt();
            }
        }
        for (enabled, tracked) in [
            (policy.notify_container, &mut state.containers),
            (policy.notify_service, &mut state.services),
            (policy.notify_homelab, &mut state.homelab),
        ] {
            if !enabled {
                tracked.0.clear();
            }
        }
        if !policy.notify_smart {
            state.disks.clear();
        }
        if !policy.notify_oom {
            state.oom = Option::None;
        }
        active.then_some(state.as_mut())
    }
}

impl Cycle<'_> {
    // A ping can precede the first metrics report.
    fn losses(&self, samples: &[Sample<'_>]) -> Option<HashMap<i64, (String, f64)>> {
        (self.is_armed && self.policy.notify_loss > 0).then_some(())?;
        let ids: Vec<_> = samples.iter().filter(|s| s.eligible()).map(|s| s.host.id).collect();
        ids.first()?;
        self.app.db.recent_ping_loss(&ids, self.clock).ok()
    }

    fn health(&self, st: &mut WatchState, samples: &[Sample<'_>], out_notes: &mut Vec<Note>) {
        let Self { app, is_armed, clock: now, steady, ref policy } = *self;
        let cert_lim = policy.notify_cert;
        let metric_req = required_sweeps(policy.notify_metric_mins);
        let mut thresholds = GAUGES.map(|gauge| {
            let (limit, required) = match gauge {
                Gauge::Cpu => (policy.notify_cpu, metric_req),
                Gauge::Mem => (policy.notify_mem, metric_req),
                Gauge::Disk => (policy.notify_disk, metric_req),
                Gauge::Loss => (policy.notify_loss, required_sweeps(policy.notify_loss_mins)),
            };
            Threshold { gauge, limit, required, changes: Changes::default() }
        });

        if cert_lim <= 0 {
            st.cert_days_sent.clear();
        }

        let losses = self.losses(samples);
        let mut containers = Vec::new();
        let mut smart = Vec::new();
        let mut services = Changes::default();
        let mut oom = Vec::new();
        let mut homelab = Changes::default();

        for sample in samples {
            let node = sample.host;
            let watch = st.nodes.entry(node.id).or_default();
            let Some(health) = watch.active_health(self, sample, &thresholds) else { continue };
            if let Some((probe, pct)) = losses.as_ref().and_then(|map| map.get(&node.id)) {
                thresholds[Gauge::Loss as usize].sample(health, node, *pct, Some(probe), None);
            } else {
                health.gauges[Gauge::Loss as usize].interrupt();
            }
            let Some(rep) = sample.report.as_deref() else { continue };
            let name = node.name.as_str();
            let group = node.group.as_str();

            if sample.report_stamp != health.last_gauge_stamp {
                // A replacement connection can take over between sweeps.
                // Its first report cannot complete the old agent's streak.
                let changed = health.last_gauge_stamp.zip(sample.report_stamp)
                    .is_some_and(|((old, _), (new, _))| old != new);
                health.last_gauge_stamp = sample.report_stamp;
                for threshold in thresholds.iter_mut().filter(|t| t.limit > 0) {
                    if changed && !matches!(threshold.gauge, Gauge::Loss) {
                        health.gauges[threshold.gauge as usize].interrupt();
                    }
                    threshold.read(health, node, rep, MetricTime { sweep: steady, arrival: sample.arrival });
                }
            }

            let mut items = ItemSweep { host: node, sampled_at: steady, cooldowns: &mut st.cooldowns };
            if let Some(list) = rep.containers().filter(|_| policy.notify_container) {
                health.containers.inventory(list, |seen, c| {
                    if !c.name.is_empty() && container_unhealthy(c) && items.transition(seen, ItemKind::Container, &c.name, true).is_some() {
                        let msg = match c.status.as_str() {
                            "" => format!("容器 {} 异常（{}）", c.name, c.state),
                            status => format!("容器 {} 异常（{} · {status}）", c.name, c.state),
                        };
                        containers.push((name, group, msg));
                    }
                });
            }
            if let Some(list) = rep.smart().filter(|_| policy.notify_smart) {
                // Only a complete inventory can retire a missing device.
                health.disks.retain(|key, _| list.iter().any(|disk| disk.device == *key));
                for disk in list.iter().filter(|disk| !disk.device.is_empty()) {
                    smart.extend(disk_alarm(&mut health.disks, disk).map(|msg| (name, group, msg)));
                }
            }

            if let Some(list) = rep.services().filter(|_| policy.notify_service) {
                health.services.inventory(list, |down, svc| {
                    let key = if svc.target.is_empty() { &svc.name } else { &svc.target };
                    if !key.is_empty() {
                        if let Some(failed) = items.transition(down, ItemKind::Service, key, !svc.ok) {
                            let label = match (svc.name.is_empty(), svc.kind.is_empty()) {
                                (true, _) => std::borrow::Cow::Borrowed(key.as_str()),
                                (_, true) => std::borrow::Cow::Borrowed(svc.name.as_str()),
                                _ => std::borrow::Cow::Owned(format!("{} ({})", svc.name, svc.kind)),
                            };
                            let msg = match (failed, svc.detail.is_empty()) {
                                (false, _) => format!("服务 {label} 已恢复正常"),
                                (_, true) => format!("服务 {label} 异常停止"),
                                _ => format!("服务 {label} 异常（{}）", svc.detail),
                            };
                            services.record(node, failed, msg);
                        }
                    }
                });
            }

            if policy.notify_oom {
                if let Some((delta, kills)) = health.new_kills(rep) {
                    let msg = format!("新增 {delta} 次内核 OOM 进程击杀（启动以来累计 {kills} 次）");
                    oom.push((name, group, msg));
                }
            }

            if policy.notify_homelab {
                let seen = &mut health.homelab;
                if let Some((ups, on_batt)) = rep.ups().and_then(|ups| Some((ups, ups_alarm(&ups.status)?))) {
                    items.home(seen, &mut homelab, "ups", on_batt, |failed| {
                        let action = if failed { "切换电池供电/低电量" } else { "市电已恢复" };
                        let charge = ups.charge_pct.map(|v| format!(" · 电量 {v:.0}%")).unwrap_or_default();
                        format!("UPS {action}（状态 {}{charge}）", ups.status)
                    });
                }
                let Some(pools) = rep.zfs() else { continue };
                // An omitted inventory is inconclusive. When a new inventory
                // arrives retire absent pools without manufacturing recovery.
                seen.0.retain(|key, _| key.strip_prefix("zfs:").is_none_or(|name| {
                    pools.iter().any(|p| p.name == name)
                }));
                for pool in pools.iter().filter(|p| !p.name.is_empty()) {
                    let status = pool.health.trim();
                    if pool.errors == 0 && (status.is_empty() || status.eq_ignore_ascii_case("unknown")) {
                        continue;
                    }
                    let key = format!("zfs:{}", pool.name);
                    let bad = !status.eq_ignore_ascii_case("ONLINE") || pool.errors > 0;
                    items.home(seen, &mut homelab, &key, bad, |failed| match failed {
                        true => format!("ZFS 存储池 {} 异常（状态 {} · 错误 {}）", pool.name, pool.health, pool.errors),
                        false => format!("ZFS 存储池 {} 已恢复 ONLINE", pool.name),
                    });
                }
            }
        }

        let [cpu, mem, disk, loss] = thresholds;
        cpu.changes.append_to(out_notes, ("cpu", "🔥", "CPU 持续过高"), ("cpu_ok", "CPU 已恢复"));
        mem.changes.append_to(out_notes, ("mem", "⚠️", "内存占用过高"), ("mem_ok", "内存已恢复"));
        disk.changes.append_to(out_notes, ("disk", "💾", "磁盘空间告警"), ("disk_ok", "磁盘空间已恢复"));
        loss.changes.append_to(out_notes, ("loss", "📉", "探测丢包告警"), ("loss_ok", "探测丢包已恢复"));
        out_notes.extend(pack_note("container", "🐳", "容器异常退出", containers));
        out_notes.extend(pack_note("smart", "🚨", "硬盘 S.M.A.R.T. 预警", smart));
        services.append_to(out_notes, ("service", "🚨", "守护服务异常"), ("service", "守护服务已恢复"));
        out_notes.extend(pack_note("oom", "💥", "内核 OOM 击杀告警", oom));
        homelab.append_to(out_notes, ("homelab", "🏠", "Homelab 宿主机告警"), ("homelab_ok", "Homelab 宿主机已恢复"));
        if is_armed && cert_lim > 0 {
            out_notes.extend(certificate_alert(app, st, now, cert_lim));
        }
    }
}

struct CertNotice {
    day: NaiveDate,
    expired: bool,
    present: bool,
}

fn certificate_alert(app: &App, st: &mut WatchState, now: i64, cert_lim: i64) -> Option<Note> {
    let tasks = app.db.certificate_checks().ok()?;
    let zone = app.db.hub_zone();
    let day = DateTime::from_timestamp(now, 0).map_or_else(|| Utc::now().date_naive(), |dt| zone.date(dt));
    let sent = &mut st.cert_days_sent;
    let due = tasks.iter().filter_map(|task| {
        // Missing telemetry pauses the task without resetting the daily notice.
        let prior = sent.get_mut(&task.id).map(|old| {
            old.present = true;
            (old.day, old.expired)
        });
        let days = task.last_cert_days?;
        if days > cert_lim {
            sent.remove(&task.id);
            return Option::None;
        }
        prior.is_none_or(|(date, expired)| date != day || (!expired && days <= 0)).then_some(())?;
        sent.insert(task.id, CertNotice { day, expired: days <= 0, present: true });
        let detail = match days {
            ..0 => format!("证书已过期 {} 天", -days),
            0 => "证书今天到期".to_owned(),
            _ => format!("证书还剩 {days} 天到期（阈值 {cert_lim} 天）"),
        };
        Some((task.name.as_str(), "", detail))
    });
    let note = pack_note("cert", "🔒", "SSL 证书即将到期", due);
    sent.retain(|_, item| std::mem::take(&mut item.present));
    note
}

scenarios! {
    shared {
        use crate::{agent_ws::Agent, api::endpoint::json};
        use crate::db::{NodePatch, NotifyChannelInput, PingTask, TrafficPatch};
        use crate::notify::channels::{
            channel_matches, render_template, setting_error, sign_dingtalk_url, sign_feishu,
            unpin_default_text, DEFAULT_BODY, DEFAULT_TEXT,
        };

        const START: i64 = 1_850_000_000;

        fn mk_node(app: &App, name: &str, notify: bool, seen: i64) -> i64 {
            let seed = Node { name: name.into(), traffic_reset_day: 1, ..Node::default() };
            let id = app.db.create_node(&seed, name).unwrap();
            let flags = NodePatch { notify: Some(notify), ..NodePatch::default() };
            app.db.update_node(id, &flags).unwrap();
            app.db.record_report(id, crate::db::ReportWrite { seen, ..Default::default() }).unwrap();
            id
        }

        fn online(app: &App, id: i64) {
            drop(Agent::attach(app, id, 1, 1, None));
        }

        fn arm(app: &App) {
            let url = "http://127.0.0.1:9/";
            app.db.set("notify_webhook_url", url).unwrap();
        }

        fn fixture(name: &str, thresholds: &[&str]) -> (App, i64) {
            let app = App::isolated();
            arm(&app);
            let id = mk_node(&app, name, true, START);
            online(&app, id);
            for key in thresholds {
                app.db.set(key, "80").unwrap();
            }
            (app, id)
        }

        fn samples(app: &App, id: i64, start: i64) -> impl FnMut(i64, serde_json::Value) -> AnyResult<Vec<Note>> + '_ {
            let mut state = WatchState::default();
            move |elapsed, fields| {
                let reading = serde_json::from_value(fields)?;
                app.agents_mut().get_mut(&id).expect("connected node").publish_report(reading);
                run_sweep(app, &mut state, start + elapsed, elapsed)
            }
        }
    }

    @check {
        restore_resets_debounce_for_a_node_with_the_same_id_and_observation {
            let app = App::isolated();
            arm(&app);
            let id = mk_node(&app, "edge", true, START);
            let mut watch = WatchState::default();
            assert!(run_sweep(&app, &mut watch, START, 0)?.is_empty());
            app.db.bump_restore_epoch();
            assert!(run_sweep(&app, &mut watch, START + 180, 180)?.is_empty());
            assert_eq!(app.db.node(id)?.unwrap().down_since, 0);
            let alerts = run_sweep(&app, &mut watch, START + 360, 360)?;
            assert_eq!(alerts.len(), 1);
            assert_eq!(alerts[0].event, "offline");
        }

        stale_sweep_can_neither_mark_a_new_outage_nor_publish_usage {
            let app = App::isolated();
            let node = app.db.node(mk_node(&app, "edge", true, START))?.unwrap();
            let epoch = app.db.restore_epoch();
            app.db.bump_restore_epoch();
            assert!(!app.db.set_down_since_if(&node, START, epoch)?);
            assert_eq!(app.db.node(node.id)?.unwrap().down_since, 0);
            app.db.set_alert_checkpoint(TRAFFIC_ALERT_KEY, "{}", epoch)?;
            assert!(app.db.get(TRAFFIC_ALERT_KEY).is_none());
            let current = app.db.restore_epoch();
            assert!(app.db.set_down_since_if(&node, START, current)?);
            app.db.set_alert_checkpoint(TRAFFIC_ALERT_KEY, "{}", current)?;
            assert_eq!(app.db.get(TRAFFIC_ALERT_KEY).as_deref(), Some("{}"));
        }

        restore_during_digest_enqueue_does_not_mark_new_history_sent {
            fn switch_db(hub: &App, _: Note) -> bool {
                hub.db.bump_restore_epoch();
                true
            }
            let app = App::isolated();
            arm(&app);
            mk_node(&app, "edge", true, START);
            let when = chrono::Utc::now();
            Digest::Fleet { hour: 0, weekly: false }.collect_with(&app, app.db.restore_epoch(), when, Some(switch_db))?;
            assert!(app.db.get(DIGEST_SENT).is_none());
            assert!(Digest::Fleet { hour: 0, weekly: false }.collect(&app, when)?.is_some());
        }

        rolling_expiry_keeps_group_scope_without_filtering_billing_updates {
            let mut app = App::isolated();
            let (tx, mut inbox) = tokio::sync::mpsc::channel(4);
            app.notes = tx;
            app.db.set("notify_groups", "aPAc")?;
            let expired = (Utc::now().date_naive() - chrono::Duration::days(7)).to_string();
            let mut ids = Vec::new();
            for (name, group) in [("east", "APAC"), ("west", "EU")] {
                let node = Node {
                    name: name.into(), group: group.into(), billing_cycle: "monthly".into(),
                    ..Node::default()
                };
                let id = app.db.create_node(&node, name)?;
                app.db.set_expiry(id, &expired)?;
                online(&app, id);
                ids.push(id);
            }
            crate::runtime::renew_online_nodes(&app)?;
            for id in ids {
                assert_ne!(app.db.node(id)?.unwrap().expires_at.as_deref(), Some(expired.as_str()));
            }
            let note = inbox.try_recv()?;
            assert_eq!(note.node, "east");
            assert_eq!(note.groups, ["APAC"]);
            assert_eq!(note.event, "renew");
            assert!(inbox.try_recv().is_err());
        }

        smart_warning_and_critical_are_distinct_incidents_until_healthy {
            let (app, id) = fixture("rack", &[]);
            app.db.set("notify_smart", "on")?;
            app.db.update_node(id, &NodePatch { group: Some("east".into()), ..Default::default() })?;
            let mut read = samples(&app, id, START);
            let mut smart = |dt, health: &str, wear: u8| read(dt, json!({
                "smart": [{"device": "sda", "model": "drive", "health": health, "wear_pct": wear}]
            }));
            // A bad-sector warning need not have high wear.
            let warnings = smart(0, "warn", 5)?;
            assert_eq!(warnings.len(), 1);
            assert_eq!(warnings[0].groups, ["east"]);
            assert!(warnings[0].message.contains("预警"));
            assert!(smart(30, "WARN", 5)?.is_empty());
            let critical = smart(60, "crit", 5)?;
            assert_eq!(critical.len(), 1);
            assert!(critical[0].message.contains("危急"));
            assert!(smart(90, "unknown", 5)?.is_empty());
            assert!(smart(120, "crit", 5)?.is_empty());
            assert!(smart(150, "ok", 5)?.is_empty());
            assert_eq!(smart(180, "warn", 5)?.len(), 1);
        }

        smart_partial_health_does_not_rearm_a_wear_alert {
            let (app, id) = fixture("flash", &[]);
            app.db.set("notify_smart", "on")?;
            let mut read = samples(&app, id, START);
            let sample = |health: &str, wear: Option<u8>| json!({
                "smart": [{"device": "nvme0", "health": health, "wear_pct": wear}]
            });
            assert_eq!(read(0, sample("warn", Some(93)))?.len(), 1);
            assert!(read(30, sample("passed", None))?.is_empty());
            assert!(read(60, sample("warn", Some(93)))?.is_empty(), "missing wear rearmed the alert");
            assert_eq!(read(90, sample("failed", None))?.len(), 1);
            assert!(read(120, sample("ok", None))?.is_empty());
            assert!(read(150, sample("warn", Some(93)))?.is_empty());
            assert!(read(180, sample("ok", Some(5)))?.is_empty());
            assert_eq!(read(210, sample("warn", None))?.len(), 1);
            assert!(read(240, sample("healthy", None))?.is_empty());
            assert_eq!(read(270, sample("warn", None))?.len(), 1);
        }

        smart_wear_does_not_suppress_a_new_drive_failure {
            let (app, id) = fixture("wear", &[]);
            let mut read = samples(&app, id, START);
            let worn = json!({"smart":[{"device":"nvme0","health":"warn","wear_pct":93}]});
            let failed = json!({"smart":[{"device":"nvme0","health":"failed","wear_pct":93}]});
            assert!(read(0, worn.clone())?[0].message.contains("93%"));
            assert!(read(30, worn.clone())?.is_empty());
            let critical = read(60, failed.clone())?;
            assert_eq!(critical.len(), 1);
            assert!(critical[0].message.contains("危急"));
            assert!(read(90, worn)?.is_empty());
            assert!(read(120, failed.clone())?.is_empty());
            assert!(read(150, json!({"smart": []}))?.is_empty());
            assert_eq!(read(180, failed)?.len(), 1);
        }

        missing_ups_readings_do_not_turn_into_zero_or_full_charge {
            let (app, id) = fixture("ups", &[]);
            let mut read = samples(&app, id, START);
            let sample = json!({"ups":{"status":"OB","load_pct":null}});
            let alert = read(0, sample.clone())?;
            assert!(!alert[0].message.contains("· 电量"));
            let report: Report = serde_json::from_value(sample)?;
            let data = serde_json::to_value(report.ups().unwrap())?;
            assert!(data.get("charge_pct").is_none());
            assert!(data.get("load_pct").is_none());
            let restored = read(30, json!({"ups":{"status":"OL","charge_pct":0}}))?;
            assert!(restored[0].message.contains("电量 0%"));
        }

        ups_unknown_status_is_not_evidence_of_restored_power {
            for (down, restored) in [("OB DISCHRG", "OL CHRG"), ("ONBATT", "ONLINE"), ("LOWBATT", "online")] {
                let (app, id) = fixture("ups", &[]);
                app.db.update_node(id, &NodePatch { group: Some("lab".into()), ..Default::default() })?;
                let mut read = samples(&app, id, START);
                let mut observe = |dt, status: &str| read(dt, json!({"ups":{"status":status,"charge_pct":58}}));
                let alerts = observe(0, down)?;
                assert_eq!(alerts.len(), 1, "status={down}");
                assert_eq!(alerts[0].event, "homelab");
                for (dt, status) in [(30, "COMMLOST"), (60, ""), (90, "UNKNOWN"), (120, "OB LB")] {
                    assert!(observe(dt, status)?.is_empty(), "false transition on {status}");
                }
                let recovery = observe(150, restored)?;
                assert_eq!(recovery.len(), 1);
                assert_eq!(recovery[0].event, "homelab_ok");
                assert_eq!(recovery[0].groups, alerts[0].groups);
                assert_eq!(recovery[0].groups, ["lab"]);
                assert!(observe(180, restored)?.is_empty());
            }
        }

        zfs_unknown_is_not_a_failure_and_removed_pools_cannot_recover {
            let (app, id) = fixture("lab", &[]);
            let mut read = samples(&app, id, START);
            let pool = |name: &str, health: &str, errors: i64| json!({"zfs":[{"name":name,"health":health,"errors":errors}]});
            assert!(read(0, pool("tank", "", 0))?.is_empty());
            assert!(read(30, pool("tank", "UNKNOWN", 0))?.is_empty());
            assert_eq!(read(60, pool("tank", "ONLINE", 2))?[0].event, "homelab");
            assert!(read(90, pool("tank", "UNKNOWN", 0))?.is_empty());
            assert!(read(120, json!({}))?.is_empty());
            assert_eq!(read(150, pool("tank", "ONLINE", 0))?[0].event, "homelab_ok");
            assert_eq!(read(420, pool("tank", "FAULTED", 0))?[0].event, "homelab");
            assert!(read(450, pool("other", "ONLINE", 0))?.is_empty());
            assert!(read(480, pool("tank", "ONLINE", 0))?.is_empty());
        }

        missing_service_samples_preserve_incidents_but_an_empty_watch_list_retires_them {
            let (app, id) = fixture("worker", &[]);
            let mut read = samples(&app, id, START);
            let report = |ok: bool| json!({"services":[{"target":"proc:db","name":"db","ok":ok}]});
            assert_eq!(read(0, report(false))?[0].event, "service");
            assert!(read(30, json!({}))?.is_empty());
            assert!(read(60, report(true))?[0].title.contains("已恢复"));
            assert_eq!(read(420, report(false))?[0].event, "service");
            assert!(read(450, json!({"services":[]}))?.is_empty());
            assert!(read(480, report(true))?.is_empty(), "re-added service inherited a retired failure");
        }

        zfs_empty_inventory_retires_only_pools_and_null_is_inconclusive {
            let (app, id) = fixture("nas", &[]);
            let mut read = samples(&app, id, START);
            let pool = |health: &str| json!({"zfs":[{"name":"tank","health":health}]});
            assert_eq!(read(0, pool("FAULTED"))?[0].event, "homelab");
            assert!(read(30, json!({"zfs":null}))?.is_empty());
            assert_eq!(read(60, pool("ONLINE"))?[0].event, "homelab_ok");
            let mut down = pool("FAULTED");
            down["ups"] = json!({"status":"OB"});
            assert_eq!(read(420, down)?[0].event, "homelab");
            assert!(read(450, json!({"zfs":[]}))?.is_empty());
            let mut online = pool("ONLINE");
            online["ups"] = json!({"status":"OL"});
            let notes = read(480, online)?;
            assert_eq!(notes.len(), 1);
            assert!(notes[0].message.contains("UPS"));
            assert!(!notes[0].message.contains("tank"), "retired pool reported a recovery");
        }

        multiple_services_on_one_host_count_items_and_keep_recovery_scope {
            let (app, id) = fixture("rack", &[]);
            app.db.update_node(id, &NodePatch { group: Some("east".into()), ..Default::default() })?;
            let mut read = samples(&app, id, START);
            for (dt, ok) in [(0, false), (30, true)] {
                let services = (0..22).map(|i| json!({"name":format!("worker-{i}"),"ok":ok})).collect::<Vec<_>>();
                let notes = read(dt, json!({"services":services}))?;
                assert_eq!(notes.len(), 1);
                let note = &notes[0];
                assert_eq!(note.groups, ["east"]);
                assert_eq!(note.node, "rack");
                assert!(note.title.contains("22 项"));
                assert!(note.message.ends_with("另外 2 项"));
                assert_eq!(note.title.contains("已恢复"), ok);
            }
        }

        service_cooldown_ignores_wall_clock_adjustments {
            for jump in [-3600, 3600] {
                let (app, id) = fixture("clock", &[]);
                let mut state = WatchState::default();
                let mut observe = |dt, wall, ok| -> AnyResult<Vec<Note>> {
                    let report = serde_json::from_value(json!({"services":[{"name":"db","ok":ok}]}))?;
                    app.agents_mut().get_mut(&id).unwrap().publish_report(report);
                    run_sweep(&app, &mut state, START + wall, dt)
                };
                assert_eq!(observe(0, 0, false)?[0].event, "service");
                assert_eq!(observe(30, 30, true)?[0].event, "service");
                assert!(observe(60, 60 + jump, false)?.is_empty(), "wall clock jump {jump}");
                assert_eq!(observe(270, 270 + jump, true)?[0].event, "service");
                assert_eq!(observe(300, 300 + jump, false)?[0].event, "service");
            }
        }

        raising_a_metric_limit_discards_only_the_old_pending_breach {
            let (app, id) = fixture("changed-limit", &["notify_cpu", "notify_mem"]);
            let mut observe = samples(&app, id, START);
            let elevated = json!({"cpu": 85, "mem_used": 85, "mem_total": 100});
            let spike = json!({"cpu": 95, "mem_used": 85, "mem_total": 100});
            assert!(observe(0, elevated.clone())?.is_empty());
            assert!(observe(30, elevated)?.is_empty());
            app.db.set("notify_cpu", "90")?;
            let events = observe(60, spike.clone())?;
            assert_eq!(events.iter().map(|n| n.event).collect::<Vec<_>>(), ["mem"]);
            assert!(observe(90, spike.clone())?.is_empty());
            assert_eq!(observe(120, spike)?[0].event, "cpu");
        }

        unobserved_time_with_no_channels_does_not_count_as_load {
            let (app, id) = fixture("paused-delivery", &["notify_cpu"]);
            let mut observe = samples(&app, id, START);
            let high = json!({"cpu": 95});
            assert!(observe(0, high.clone())?.is_empty());
            app.db.set("notify_webhook_url", "")?;
            assert!(observe(30, json!({"cpu": 5}))?.is_empty());
            arm(&app);
            assert!(observe(60, high.clone())?.is_empty(), "streak crossed pause");
            assert!(observe(90, high.clone())?.is_empty());
            assert_eq!(observe(120, high.clone())?[0].event, "cpu");
            app.db.set("notify_webhook_url", "")?;
            assert!(observe(150, high.clone())?.is_empty());
            arm(&app);
            assert!(observe(180, high)?.is_empty());
            assert_eq!(observe(210, json!({"cpu": 5}))?[0].event, "cpu_ok");
        }

        retiring_health_during_a_channel_outage_cannot_generate_stale_recoveries {
            for by_group in [false, true] {
                let (app, id) = fixture("retired", &["notify_cpu"]);
                let mut observe = samples(&app, id, START);
                let high = json!({"cpu":95, "services":[{"name":"queue","ok":false}]});
                assert_eq!(observe(0, high.clone())?[0].event, "service");
                assert!(observe(30, high.clone())?.is_empty());
                assert_eq!(observe(60, high.clone())?[0].event, "cpu");
                app.db.set("notify_webhook_url", "")?;
                let select = |enabled| -> AnyResult<()> {
                    if by_group {
                        app.db.set("notify_groups", if enabled { "" } else { "other" })?;
                    } else {
                        app.db.update_node(id, &NodePatch { notify: Some(enabled), ..Default::default() })?;
                    }
                    Ok(())
                };
                select(false)?;
                assert!(observe(90, high)?.is_empty());
                select(true)?;
                arm(&app);
                let back = observe(120, json!({"cpu":5,"services":[{"name":"queue","ok":true}]}))?;
                assert!(back.is_empty(), "retired incidents recovered: {:?}", back.iter().map(|n| n.event).collect::<Vec<_>>());
            }
        }

        reenabled_policy_does_not_suppress_the_first_new_incident {
            for rule in ["node", "group", "services"] {
                let (app, id) = fixture("toggle", &[]);
                let mut observe = samples(&app, id, START);
                let failed = json!({"services":[{"name":"queue","ok":false}]});
                let enable = |on| -> AnyResult<()> {
                    match rule {
                        "node" => { app.db.update_node(id, &NodePatch {notify:Some(on), ..Default::default()})?; }
                        "group" => app.db.set("notify_groups", if on { "" } else { "other" })?,
                        _ => app.db.set("notify_service", if on { "on" } else { "off" })?,
                    }
                    Ok(())
                };
                assert_eq!(observe(0, failed.clone())?[0].event, "service");
                enable(false)?;
                assert!(observe(30, failed.clone())?.is_empty());
                enable(true)?;
                let notes = observe(60, failed.clone())?;
                assert_eq!(notes.len(), 1, "first failure lost after enabling {rule}");
                assert_eq!(notes[0].event, "service");
                assert!(observe(390, failed)?.is_empty());
            }
        }

        loss_debounce_requires_consecutive_checks_across_empty_windows {
            let (app, id) = fixture("loss-gap", &["notify_loss"]);
            let probe = PingTask::fixture(id, "sample", "https://example.com", "http", 30);
            let task = app.db.save_ping_task(&probe)?;
            let report = |dt, latency| -> AnyResult<()> {
                app.db.insert_pings(id, &[(task, START + dt, latency)])?;
                app.db.commit_batch()?;
                Ok(())
            };
            let mut state = WatchState::default();
            let mut check = |dt| run_sweep(&app, &mut state, START + dt, dt);
            report(-150, -1)?;
            assert!(check(0)?.is_empty());
            assert!(check(30)?.is_empty());
            assert!(check(60)?.is_empty()); // No probes in the last 180 seconds.
            report(90, -1)?;
            assert!(check(90)?.is_empty(), "loss streak crossed an empty window");
            assert!(check(120)?.is_empty());
            assert_eq!(check(150)?[0].event, "loss");
            assert!(check(300)?.is_empty()); // Missing samples cannot indicate recovery.
            report(330, 7)?;
            assert_eq!(check(330)?[0].event, "loss_ok");
        }

        disk_recovery_requires_a_reading_for_the_original_source {
            let (app, id) = fixture("volume", &["notify_disk"]);
            let mut read = samples(&app, id, START);
            let mount = |used: u64, total: u64| json!({"mount":"/data","fs":"ext4","used":used,"total":total});
            let high = json!({"disk_total":1000, "disk_used":200, "disks":[mount(95, 100)]});
            assert!(read(0, high.clone())?.is_empty());
            assert!(read(30, high.clone())?.is_empty());
            assert_eq!(read(60, high)?[0].event, "disk");
            let aggregate = json!({"disk_total":1000, "disk_used":100});
            assert!(read(90, aggregate.clone())?.is_empty(), "aggregate alone cleared a full mount");
            assert!(read(120, json!({"disk_total":1000, "disk_used":100, "disks":[mount(0, 0)]}))?.is_empty());
            assert_eq!(read(150, json!({"disks":[mount(50, 100)]}))?[0].event, "disk_ok");
            let high = json!({"disk_total":1000, "disk_used":990, "disks":[mount(10, 100)]});
            assert!(read(180, high.clone())?.is_empty());
            assert!(read(210, high.clone())?.is_empty());
            assert_eq!(read(240, high)?[0].event, "disk");
            assert!(read(270, json!({"disks":[mount(10, 100)]}))?.is_empty(), "mount alone cleared high aggregate");
            assert_eq!(read(300, aggregate)?[0].event, "disk_ok");
        }

        disk_uses_worst_reading_for_duplicate_labels_and_retires_removed_mounts {
            let (app, id) = fixture("same-name", &["notify_disk"]);
            let mut read = samples(&app, id, START);
            let row = |used: u64| json!({"mount":"/data","fs":"ext4","used":used,"total":100});
            let high = json!({"disks":[row(98), row(50)]});
            for start in [0, 120] {
                assert!(read(start, high.clone())?.is_empty());
                assert!(read(start + 30, high.clone())?.is_empty());
                assert_eq!(read(start + 60, high.clone())?[0].event, "disk");
                if start == 0 {
                    let recovered = read(90, json!({"disks":[row(50), row(50)]}))?;
                    assert_eq!(recovered.len(), 1, "duplicate labels lost a genuine recovery");
                    assert_eq!(recovered[0].event, "disk_ok");
                }
            }
            assert!(read(210, json!({"disks":[], "disk_total":1000, "disk_used":10}))?.is_empty());
            assert!(read(240, json!({"disks":[row(10)]}))?.is_empty());
        }

        disk_visible_prefix_cannot_close_or_rearm_a_hidden_mount {
            let (app, id) = fixture("many-partitions", &["notify_disk"]);
            let mut read = samples(&app, id, START);
            let volume = |name: String, used: u64| json!({"mount":name,"fs":"ext4","used":used,"total":100});
            let alert = json!({"disks":[volume("/z".into(), 99)]});
            let prefix: Vec<_> = (0..wire_codec::telemetry::MAX_DISKS)
                .map(|i| volume(format!("/disk{i:02}"), 1)).collect();
            assert!(read(0, alert.clone())?.is_empty());
            assert!(read(30, alert.clone())?.is_empty());
            assert_eq!(read(60, alert.clone())?[0].event, "disk");
            assert!(read(90, json!({"disk_total":2000, "disk_used":115, "disks":prefix}))?.is_empty());
            for time in [120, 150, 180] {
                assert!(read(time, alert.clone())?.is_empty(), "a hidden partition fired twice");
            }
            assert_eq!(read(210, json!({"disks":[volume("/z".into(), 50)]}))?[0].event, "disk_ok");
        }

        disk_peak_coverage_can_confirm_recovery_when_a_mount_rotates_out {
            let (app, id) = fixture("large-file-host", &["notify_disk"]);
            let mut read = samples(&app, id, START);
            let list = |last: &str, used: u64, total: u64| {
                let mut rows = (0..15).map(|i| json!({
                    "mount":format!("/d{i:02}"),"fs":"ext4","used":20,"total":100
                })).collect::<Vec<_>>();
                rows.push(json!({"mount":last,"fs":"ext4","used":used,"total":total}));
                rows
            };
            let high = json!({"disk_mount_count":500,"disks":list("/z", 95, 100)});
            for tick in [0, 30] { assert!(read(tick, high.clone())?.is_empty()); }
            assert_eq!(read(60, high)?[0].event, "disk");
            assert!(read(90, json!({"disks":list("/p", 30, 100)}))?.is_empty());
            assert!(read(120, json!({"disk_mount_count":10,"disks":list("/p", 30, 100)}))?.is_empty());
            assert!(read(150, json!({"disk_mount_count":500,"disks":list("/p", 0, 0)}))?.is_empty());
            assert!(read(180, json!({"disk_mount_count":500,"disks":list("/p", 75, 100)}))?.is_empty());
            let low = json!({"disk_mount_count":500,"disks":list("/p", 74, 100)});
            let recovered = read(210, low.clone())?;
            assert_eq!(recovered.len(), 1, "a proven low maximum should release a hidden mount");
            assert_eq!(recovered[0].event, "disk_ok");
            assert!(read(240, low)?.is_empty());
        }

        disk_changing_prefix_has_bounded_memory_and_no_spurious_recovery {
            const MAX: usize = wire_codec::telemetry::MAX_DISKS;
            let mut space = DiskSources::default();
            let mut latch = Latch::default();
            for frame in 0..1_000 {
                let rows: Vec<_> = (0..MAX).map(|i| json!({
                    "mount": format!("/{frame}/{i}"), "fs":"xfs", "used":95, "total":100
                })).collect();
                let report: Report = serde_json::from_value(json!({"disks":rows}))?;
                assert_eq!(space.read(&report, 0, 80, &mut latch).unwrap().0, 95.0);
                if frame == 0 { latch.active = true; }
                assert!(latch.active && space.mounts.len() <= MAX);
            }
            assert!(space.overflow);
            let omitted: Report = serde_json::from_value(json!({"disk_total":1000,"disk_used":20}))?;
            assert!(space.read(&omitted, 0, 80, &mut latch).is_none());
            let retired: Report = serde_json::from_value(json!({"disks":[]}))?;
            assert!(space.read(&retired, 0, 80, &mut latch).is_none());
            assert!(!latch.active && space.mounts.is_empty() && !space.overflow);
        }

        disk_all_affected_sources_must_cross_the_recovery_floor {
            let (app, id) = fixture("many", &["notify_disk"]);
            let mut read = samples(&app, id, START);
            let row = |name: &str, used: u64| json!({"mount":name,"fs":"ext4","used":used,"total":100});
            let high = json!({"disk_total":200, "disk_used":185, "disks":[row("/a", 95), row("/b", 90)]});
            assert!(read(0, high.clone())?.is_empty());
            assert!(read(30, high.clone())?.is_empty());
            assert_eq!(read(60, high)?[0].event, "disk");
            assert!(read(90, json!({"disks":[row("/a", 40), row("/b", 75)]}))?.is_empty());
            assert!(read(120, json!({"disk_total":200, "disk_used":100}))?.is_empty());
            let clear = json!({"disks":[row("/a", 40), row("/b", 74)]});
            assert_eq!(read(150, clear.clone())?[0].event, "disk_ok");
            assert!(read(180, clear)?.is_empty());
        }

        missing_metric_interrupts_only_its_own_debounce {
            let (app, id) = fixture("missing-cpu", &["notify_cpu", "notify_mem"]);
            let mut observe = samples(&app, id, START);
            let high = json!({"cpu": 95, "mem_used": 95, "mem_total": 100});
            let only_mem = json!({"mem_used": 95, "mem_total": 100});
            assert!(observe(0, high.clone())?.is_empty());
            assert!(observe(30, only_mem.clone())?.is_empty());
            let notes = observe(60, high.clone())?;
            assert_eq!(notes.iter().map(|n| n.event).collect::<Vec<_>>(), ["mem"]);
            assert!(observe(90, high.clone())?.is_empty());
            assert_eq!(observe(120, high)?[0].event, "cpu");
            assert!(observe(150, only_mem)?.is_empty());
            assert_eq!(observe(180, json!({"cpu": 10}))?[0].event, "cpu_ok");
        }

        replaced_agent_cannot_inherit_a_pending_metric_streak {
            let (app, id) = fixture("replacement", &["notify_cpu"]);
            let mut observe = samples(&app, id, START);
            let high = json!({"cpu": 95});
            assert!(observe(0, high.clone())?.is_empty());
            assert!(observe(30, high.clone())?.is_empty());
            drop(Agent::attach(&app, id, 2, 1, None));
            assert!(observe(60, high.clone())?.is_empty(), "spike carried into the new session");
            assert!(observe(90, high.clone())?.is_empty());
            assert_eq!(observe(120, high)?[0].event, "cpu");
            drop(Agent::attach(&app, id, 3, 1, None));
            assert_eq!(observe(150, json!({"cpu": 10}))?[0].event, "cpu_ok");
        }

        staggered_metric_reports_must_cover_the_interval_themselves {
            let (app, id) = fixture("staggered", &["notify_cpu", "notify_mem", "notify_disk"]);
            let base = std::time::Instant::now();
            let mut state = WatchState::default();
            let mut tick = |sweep: i64, arrival: u64, value: u8| -> AnyResult<Vec<Note>> {
                let report = serde_json::from_value(json!({
                    "cpu": value, "mem_total": 100, "mem_used": value,
                    "disk_total": 100, "disk_used": value
                }))?;
                let stamp = base + Duration::from_secs(arrival);
                app.agents_mut().get_mut(&id).unwrap().publish_at(id, stamp, report);
                run_sweep(&app, &mut state, START + sweep, sweep)
            };
            assert!(tick(30, 29, 95)?.is_empty());
            assert!(tick(60, 51, 95)?.is_empty());
            assert!(tick(90, 62, 95)?.is_empty(), "three sweeps covered only 33s of readings");
            let events = |notes: Vec<Note>| notes.iter().map(|n| n.event).collect::<Vec<_>>();
            assert_eq!(events(tick(120, 92, 95)?), ["cpu", "mem", "disk"]);
            assert_eq!(events(tick(150, 149, 10)?), ["cpu_ok", "mem_ok", "disk_ok"]);
        }

        cached_sweeps_do_not_round_up_a_sparse_report_span {
            let (app, id) = fixture("sparse", &["notify_cpu"]);
            app.db.set("notify_metric_mins", "2")?;
            let base = std::time::Instant::now();
            let mut state = WatchState::default();
            for (sweep, ms) in [(30, 29_000), (60, 0), (90, 0), (120, 0), (150, 148_999), (180, 152_000)] {
                if ms != 0 {
                    let report = serde_json::from_value(json!({"cpu": 95}))?;
                    app.agents_mut().get_mut(&id).unwrap().publish_at(id, base + Duration::from_millis(ms), report);
                }
                let notes = run_sweep(&app, &mut state, START - sweep, sweep)?;
                assert_eq!(notes.iter().any(|n| n.event == "cpu"), sweep == 180, "t={sweep}");
            }
        }

        explicit_debounce_waits_for_the_full_interval {
            for (mins, due) in [(0, 60), (1, 60), (2, 120), (5, 300), (30, 1800)] {
                let required = required_sweeps(mins);
                // Loss is checked every sweep. Metrics may arrive less frequently.
                for (metric, step) in [(false, 30), (true, 30), (true, 60)] {
                    let mut latch = Latch::default();
                    for elapsed in (0..=due + 60).step_by(step) {
                        let fired = latch.feed(90.0, 80, required, metric.then_some(MetricTime { sweep: elapsed, arrival: None }));
                        assert_eq!(fired, (elapsed == due).then_some(true),
                            "mins={mins} metric={metric} step={step} elapsed={elapsed}");
                    }
                }
            }
        }

        muted_samples_interrupt_streaks_but_group_removal_forgets_active_alerts {
            let (app, id) = fixture("east", &["notify_cpu"]);
            let mut observe = samples(&app, id, START);
            let mut tick = |step: i64, cpu: i64| {
                let events = observe(step * 30, json!({"cpu": cpu})).unwrap();
                events.iter().map(|note| note.event).collect::<Vec<_>>()
            };
            assert!(tick(0, 90).is_empty());
            assert!(tick(1, 90).is_empty());
            app.db.update_node(id, &NodePatch { mute_until: Some(START + 90), ..Default::default() }).unwrap();
            for step in 2..5 {
                assert!(tick(step, 90).is_empty());
            }
            assert_eq!(tick(5, 90), ["cpu"]);
            app.db.set("notify_groups", "other").unwrap();
            assert!(tick(6, 90).is_empty());
            app.db.set("notify_groups", "").unwrap();
            assert!(tick(7, 10).is_empty());
        }

        a_missing_inventory_pauses_but_an_empty_one_clears_failures {
            let mut active = Failures::default();
            assert!(active.mark("disk"));
            active.finish();
            assert!(!active.mark("disk"));
            assert!(!active.mark("disk"));
            active.finish();
            active.finish();
            assert!(active.mark("disk"));
        }

        regression_oom_baseline_tracks_boot_not_interface_membership {
            for (second, expected_count) in [
                ("bootA/1111111111111111", 1),
                ("bootA/2222222222222222", 1),
                ("bootB/1111111111111111", 0),
            ] {
                let (app, id) = fixture("fixture", &[]);
                let mut observe = samples(&app, id, START);
                for (dt, kills, boot) in [(0, 3, "bootA/1111111111111111"), (30, 5, second)] {
                    let fields = json!({"boot_id": boot, "cpu": 5.0, "oom_kills": kills});
                    let notices = observe(dt, fields).unwrap();
                    if dt > 0 {
                        let count = notices.iter().filter(|n| n.event == "oom").count();
                        assert_eq!(count, expected_count);
                    }
                }
            }
        }

        template_rendering_validation_and_signing {
            let sample = crate::notify::channels::template_probe("l1\nl2");
            let wire = serde_json::to_string(&json!({
                "t": "{{title}}", "m": "{{message}}", "n": "{{node}}",
                "s": "{{site}}", "x": "{{other}}"
            }))?;
            let rendered = render_template(&wire, &sample, r#"hub "1""#, Zone::default(), true);
            let parsed: serde_json::Value = serde_json::from_str(&rendered)?;
            for (key, value) in [("t", "{{message}}"), ("m", "l1\nl2"), ("n", r#"a"b\c"#), ("x", "{{other}}")] {
                assert_eq!(parsed[key], value, "{key}");
            }
            let mixed = render_template("{{other{{title}}{{event}} {{", &sample, "", Zone::default(), false);
            assert_eq!(mixed, "{{other{{message}}test {{");

            for (key, value, valid) in [
                ("notify_webhook_body", DEFAULT_BODY, true),
                ("notify_webhook_body", r#"{"x": {{title}}}"#, false),
                ("notify_telegram_token", "123:a/../b", false),
                ("notify_telegram_token", "12345:AA-b_c", true),
                ("notify_grace", "30", true),
                ("notify_grace", "31", false),
                ("notify_expiry_sent", "2026-01-01", false),
            ] {
                assert_eq!(setting_error(key, value).is_none(), valid, "{key}: {value}");
            }

            let app = App::isolated();
            let setting = "notify_telegram_text";
            app.db.set(setting, DEFAULT_TEXT)?;
            unpin_default_text(&app)?;
            assert_eq!(app.db.get(setting).as_deref(), Some(""));

            let s1 = sign_feishu(1_700_000_000, "sec");
            assert!(!s1.is_empty() && s1 == sign_feishu(1_700_000_000, "sec"));
            assert!(sign_dingtalk_url("https://oapi.dingtalk.com/robot/send?a=1", 1000, "sec")
                .contains("&timestamp=1000&sign="));

            let names: Vec<String> = (0..30).map(|i| format!("n{i}")).collect();
            let note = pack_note("offline", "🔴", "离线", names.iter().map(|n| (n.as_str(), "", "d".into()))).unwrap();
            assert_eq!(note.message.lines().count(), MAX_LISTED_ITEMS + 1);
        }

        gauge_order_and_service_recovery_survive_suppressed_realerts {
            let (app, id) = fixture("fixture", &["notify_mem", "notify_disk"]);
            let mut observe = samples(&app, id, START);
            let mut sweep = |dt: i64, used: u64, ok: bool| {
                observe(dt, json!({
                    "mem_used": used, "mem_total": 100, "disk_used": used, "disk_total": 100,
                    "disks": [{"fs": "ext4", "mount": "/data", "used": used, "total": 100}],
                    "services": [{"name": "db", "ok": ok}]
                })).unwrap()
            };
            assert!(sweep(0, 80, true).is_empty());
            assert!(sweep(30, 80, true).is_empty());
            let high = sweep(60, 80, false);
            assert_eq!(high.iter().map(|n| n.event).collect::<Vec<_>>(), ["mem", "disk", "service"]);
            assert_eq!(high[1].message, "分区 /data 已用 80.0%（阈值 80%）");
            let low = sweep(90, 70, true);
            assert_eq!(low.iter().map(|n| n.event).collect::<Vec<_>>(), ["mem_ok", "disk_ok", "service"]);
            assert_eq!(low[1].message, "当前 70.0%");
            assert!(sweep(120, 70, false).is_empty());
            assert!(sweep(390, 70, false).is_empty());
            assert_eq!(sweep(420, 70, true)[0].message, "服务 db 已恢复正常");
            assert_eq!(sweep(450, 70, false)[0].message, "服务 db 异常停止");
        }
    }

    @check {
        large_mixed_batches_keep_only_details_that_can_appear {
            let names = (0..1_000).map(|i| format!("node-{i:04}")).collect::<Vec<_>>();
            let rows = names.iter().enumerate().map(|(i, n)| {
                (n.as_str(), if i % 2 == 0 { "east" } else { "west" }, "d".repeat(512))
            });
            let note = pack_note("service", "🔴", "服务异常", rows).unwrap();
            let batch = note.batch.as_ref().unwrap();
            let retained = batch.rows.iter().map(|(_, _, detail)| detail.capacity()).sum::<usize>();
            assert_eq!(retained, 2 * MAX_LISTED_ITEMS * 512);
            for (group, first, last) in [("east", "node-0000", "node-0998"), ("west", "node-0001", "node-0999")] {
                let scoped = batch.scoped(note.event, &[group.into()]).unwrap();
                assert!(scoped.node.starts_with(first) && scoped.node.ends_with(last));
                assert_eq!(scoped.title, "🔴 500 台节点服务异常");
                assert_eq!(scoped.message.matches(&"d".repeat(512)).count(), MAX_LISTED_ITEMS);
                assert!(scoped.message.ends_with("另外 480 台"));
            }
        }
    }

    @check(app = App::isolated()) {
        a_removed_legacy_destination_cannot_fan_out_a_log_retry {
            let note = Note::compose("offline", "retry", "private detail".into()).for_node("node", "");
            for name in ["team", "backup"] {
                app.db.create_notify_channel(&NotifyChannelInput {
                    name: name.into(), kind: "webhook".into(), target: "https://example.invalid".into(),
                    enabled: true, ..Default::default()
                })?;
            }
            let select = || crate::notify::dispatch::retry_target(&app, 0, "webhook", &note);
            assert!(select().is_err(), "missing legacy webhook rerouted to both named channels");
            arm(&app);
            assert_eq!(select().unwrap().id, 0);
        }

        named_log_retries_respect_disabling_event_filters_and_provider_changes {
            let note = Note::compose("cpu_ok", "recovery", "old load".into()).for_node("node", "");
            let mut input = NotifyChannelInput {
                name: "ops".into(), kind: "webhook".into(), target: "https://example.invalid".into(),
                enabled: true, events: "load".into(), ..Default::default()
            };
            let id = app.db.create_notify_channel(&input)?;
            let select = || crate::notify::dispatch::retry_target(&app, id, "webhook", &note);
            assert_eq!(select().unwrap().id, id);
            for (enabled, kind, events) in [(false, "webhook", "load"), (true, "discord", "load"), (true, "webhook", "offline")] {
                input.enabled = enabled;
                input.kind = kind.into();
                input.events = events.into();
                app.db.update_notify_channel(id, &input)?;
                assert!(select().is_err(), "retried despite enabled={enabled}, kind={kind}, events={events}");
            }
            app.db.delete_notify_channel(id)?;
            assert!(select().is_err());
        }

        stored_group_whitespace_does_not_drop_a_committed_outage_or_recovery {
            let host = mk_node(&app, "edge", true, START);
            app.db.execute_for_test("UPDATE node SET group_name = ' East ' WHERE name = 'edge'");
            app.db.set("notify_groups", "east,west")?;
            app.db.create_notify_channel(&NotifyChannelInput {
                name: "east-only".into(), kind: "webhook".into(), target: "https://example.invalid".into(),
                enabled: true, groups: "EAST".into(), ..Default::default()
            })?;
            let mut state = WatchState::default();
            let mut sweep = |dt| run_sweep(&app, &mut state, START + dt, dt);
            assert!(sweep(0)?.is_empty());
            for (dt, event) in [(180, "offline"), (300, "online")] {
                if event == "online" { online(&app, host); }
                let notes = sweep(dt)?;
                assert_eq!(notes.len(), 1);
                let plan = crate::notify::channels::deliveries(&app, &Arc::new(notes.into_iter().next().unwrap()));
                assert_eq!(plan.len(), 1, "{event} passed the global filter but missed the matching channel");
                assert_eq!((plan[0].1.node.as_str(), plan[0].1.event), ("edge", event));
            }
        }

        equivalent_channel_groups_share_only_the_current_delivery {
            for i in 0..32 {
                let filter = if i % 2 == 0 { "east, west" } else { "WEST,East,east" };
                app.db.create_notify_channel(&NotifyChannelInput {
                    name: format!("alert-{i}"), kind: "webhook".into(), target: "http://127.0.0.1:9/".into(),
                    secret: String::new(), clear_secret: false, groups: filter.into(),
                    events: "offline".into(), enabled: true,
                })?;
            }
            for msg in ["first", "next"] {
                let rows = [("hidden", "south", "other".into()), ("n1", " west", msg.into()), ("n2", "east ", msg.into())];
                let note = Arc::new(pack_note("offline", "🔴", "离线", rows).unwrap());
                let plan = crate::notify::channels::deliveries(&app, &note);
                assert_eq!(plan.len(), 32);
                assert_eq!(plan[0].1.node, "n1, n2");
                assert_eq!(plan[0].1.message, format!("n1 · {msg}\nn2 · {msg}"));
                assert!(plan.iter().all(|(_, n)| Arc::ptr_eq(n, &plan[0].1)));
            }
        }

        each_channel_receives_its_own_node_rows_before_summary_truncation {
            arm(&app);
            for (name, groups, events) in [
                ("asia", " APAC ", "offline"),
                ("two", "apac, eu", "offline"),
                ("unrestricted", "", "offline"),
                ("unrelated", "east", "offline"),
                ("other-events", "apac", "expiry"),
            ] {
                app.db.create_notify_channel(&NotifyChannelInput {
                    name: name.into(), kind: "webhook".into(), target: "http://127.0.0.1:9/".into(),
                    secret: String::new(), clear_secret: false, groups: groups.into(),
                    events: events.into(), enabled: true,
                })?;
            }
            let names = (0..25).map(|n| format!("hidden-{n}")).collect::<Vec<_>>();
            let mut rows: Rows<'_> = names.iter().map(|n| (n.as_str(), "west", "foreign detail".into())).collect();
            rows.push(("untagged", "", "unassigned".into()));
            rows.push(("sg,1", "apac", "last seen 1\nextra line".into()));
            rows.push(("eu-2", "EU", "last seen 2".into()));
            let full = Arc::new(pack_note("offline", "🔴", "离线", rows).unwrap().at(START));
            let plan = crate::notify::channels::deliveries(&app, &full);
            let by_name: HashMap<_, _> = plan.iter().map(|(t, n)| (t.label.as_str(), n)).collect();
            assert_eq!(by_name.len(), 4);
            let one = by_name["asia"];
            assert_eq!(one.node, "sg,1");
            assert_eq!(one.title, "🔴 sg,1 离线");
            assert_eq!(one.message, "last seen 1\nextra line");
            assert_eq!(one.groups, ["apac"]);
            assert_eq!((one.time, one.event), (START, "offline"));
            let two = by_name["two"];
            assert_eq!(two.node, "sg,1, eu-2");
            assert_eq!(two.title, "🔴 2 台节点离线");
            assert_eq!(two.message, "sg,1 · last seen 1\nextra line\neu-2 · last seen 2");
            assert!(Arc::ptr_eq(&full, by_name["unrestricted"]));
            assert!(Arc::ptr_eq(&full, by_name["Webhook"]));
            assert_eq!(full.title, "🔴 28 台节点离线");
            assert!(full.message.ends_with("另外 8 台"));
        }

        one_rejected_reachability_write_does_not_lose_other_transitions {
            arm(&app);
            let [a, b, c] = ["first", "blocked", "last"].map(|name| mk_node(&app, name, true, START));
            let mut state = WatchState::default();
            let mut sweep = |dt| run_sweep(&app, &mut state, START + dt, dt);
            assert!(sweep(0)?.is_empty());
            for (dt, event) in [(180, "offline"), (300, "online")] {
                if event == "online" {
                    for id in [a, b, c] { online(&app, id); }
                }
                app.db.execute_for_test("CREATE TEMP TRIGGER stop_one BEFORE UPDATE OF down_since ON node
                    WHEN OLD.name = 'blocked' BEGIN SELECT RAISE(ABORT, 'fixture'); END;");
                let batch = sweep(dt)?;
                assert_eq!(batch.len(), 1);
                assert_eq!(batch[0].event, event);
                assert!(batch[0].node.contains("first") && batch[0].node.contains("last"));
                assert!(!batch[0].node.contains("blocked"));
                assert!(sweep(dt + 30)?.is_empty());
                app.db.execute_for_test("DROP TRIGGER stop_one");
                let retry = sweep(dt + 60)?;
                assert_eq!(retry.len(), 1);
                assert_eq!((retry[0].event, retry[0].node.as_str()), (event, "blocked"));
                assert!(sweep(dt + 90)?.is_empty());
            }
        }

        unmonitored_disconnection_does_not_delay_the_first_real_outage {
            arm(&app);
            let id = mk_node(&app, "opt-in", false, START);
            let mut state = WatchState::default();
            let mut sweep = |dt| run_sweep(&app, &mut state, START + dt, dt);
            assert!(sweep(0)?.is_empty());
            online(&app, id);
            assert!(sweep(240)?.is_empty());
            app.db.update_node(id, &NodePatch {notify:Some(true), ..Default::default()})?;
            app.agents_mut().remove(&id);
            assert!(sweep(270)?.is_empty());
            assert!(sweep(420)?.is_empty());
            assert_eq!(sweep(450)?.len(), 1, "first monitored outage inherited a 30-minute flap penalty");
        }

        brief_reconnect_between_sweeps_restarts_the_pending_offline_grace {
            arm(&app);
            let id = mk_node(&app, "brief", true, START);
            let mut state = WatchState::default();
            let mut sweep = |dt| run_sweep(&app, &mut state, START + dt, dt);
            assert!(sweep(0)?.is_empty());
            assert!(sweep(150)?.is_empty());
            app.db.record_report(id, crate::db::ReportWrite { seen: START + 179, ..Default::default() })?;
            assert_eq!(app.db.watch_nodes()?[0].last_seen, START + 179);
            assert!(sweep(180)?.is_empty(), "agent was seen one second ago");
            assert!(sweep(330)?.is_empty());
            assert_eq!(sweep(360)?[0].event, "offline");
            assert_eq!(app.db.watch_nodes()?[0].down_since, START + 179);
            assert!(sweep(390)?.is_empty());
        }

        zero_row_reachability_write_is_not_a_notification {
            arm(&app);
            mk_node(&app, "skipped", true, START);
            let mut state = WatchState::default();
            let mut sweep = |dt| run_sweep(&app, &mut state, START + dt, dt);
            assert!(sweep(0)?.is_empty());
            app.db.execute_for_test("CREATE TEMP TRIGGER skip_one BEFORE UPDATE OF down_since ON node
                BEGIN SELECT RAISE(IGNORE); END;");
            assert!(sweep(180)?.is_empty());
            app.db.execute_for_test("DROP TRIGGER skip_one");
            assert_eq!(sweep(210)?[0].event, "offline");
            assert!(sweep(240)?.is_empty());
        }

        offline_decisions_are_rechecked_if_operators_or_agents_change_the_node {
            arm(&app);
            for name in ["first", "disabled", "muted", "moved", "newer"] {
                mk_node(&app, name, true, START);
            }
            app.db.execute_for_test("UPDATE node SET sort = id");
            assert_eq!(app.db.watch_nodes()?[0].name, "first");
            let mut state = WatchState::default();
            let mut sweep = |dt| run_sweep(&app, &mut state, START + dt, dt);
            assert!(sweep(0)?.is_empty());
            app.db.execute_for_test("CREATE TEMP TRIGGER moved_after_snapshot AFTER UPDATE OF down_since ON node
                WHEN OLD.name = 'first' BEGIN
                    UPDATE node SET notify = 0 WHERE name = 'disabled';
                    UPDATE node SET mute_until = 2000000000 WHERE name = 'muted';
                    UPDATE node SET group_name = 'elsewhere' WHERE name = 'moved';
                    UPDATE node SET last_seen = last_seen + 120 WHERE name = 'newer';
                END;");
            let batch = sweep(180)?;
            assert_eq!(batch.len(), 1);
            assert_eq!(batch[0].node, "first");
            assert_eq!(app.db.watch_nodes()?.iter().filter(|n| n.down_since > 0).count(), 1);
        }

        disabling_node_alerts_while_down_suppresses_only_its_recovery {
            arm(&app);
            let [quiet, alerting] = ["quiet", "alerting"].map(|name| mk_node(&app, name, true, START));
            let mut state = WatchState::default();
            let mut sweep = |dt| run_sweep(&app, &mut state, START + dt, dt);
            assert!(sweep(0)?.is_empty());
            assert_eq!(sweep(180)?[0].event, "offline");

            app.db.update_node(quiet, &NodePatch { notify: Some(false), ..Default::default() })?;
            online(&app, quiet);
            online(&app, alerting);
            let back = sweep(210)?;
            assert_eq!(back.len(), 1);
            assert_eq!(back[0].event, "online");
            assert_eq!(back[0].node, "alerting");
            assert!(app.db.watch_nodes()?.iter().all(|node| node.down_since == 0));
            app.db.update_node(quiet, &NodePatch { notify: Some(true), ..Default::default() })?;
            assert!(sweep(240)?.is_empty());
        }

        correcting_usage_does_not_repeat_a_billing_period_alert {
            arm(&app);
            let id = mk_node(&app, "metered", true, START);
            online(&app, id);
            app.db.set("notify_traffic", "80")?;
            app.db.update_node(id, &NodePatch { traffic_limit: Some(100), ..Default::default() })?;
            let check = |used| -> AnyResult<bool> {
                app.db.set_traffic(id, &TrafficPatch { month_rx: Some(used), ..Default::default() })?;
                // A new watch state forces each sweep to rely on the persisted high-water mark.
                let notes = run_sweep(&app, &mut WatchState::default(), START, 0)?;
                Ok(notes.iter().any(|n| n.event == "traffic"))
            };
            // A missing tracker establishes a baseline without sending old alerts.
            assert!(app.db.get(TRAFFIC_ALERT_KEY).is_none());
            assert!(!check(85)?);
            assert!(check(100)?);
            app.db.set(TRAFFIC_ALERT_KEY, "{}")?;
            for (used, alert) in [(85, true), (75, false), (85, false), (100, true), (90, false), (100, false)] {
                assert_eq!(check(used)?, alert, "usage {used}%");
            }
            app.db.set(TRAFFIC_ALERT_KEY, &json!({id.to_string(): ["2000-01-01", 100]}).to_string())?;
            assert!(check(85)?);
            assert!(!check(85)?);
        }

        fleet_sweeps_across_rolling_reconnections_and_wall_clock_jumps {
            // The same schedule runs at fleet scale when explicitly requested.
            let (count, hours) = if std::env::var_os("RUSTPROBE_FLEET_STRESS").is_some() {
                (500usize, 24i64)
            } else {
                (10, 2)
            };
            arm(&app);
            app.db.set("notify_cpu", "80")?;
            let fleet: Vec<_> = (0..count).map(|index| {
                let name = format!("host-{index:03}");
                let id = mk_node(&app, &name, true, START);
                online(&app, id);
                (id, name)
            }).collect();
            let mut state = WatchState::default();
            let base = Instant::now();
            for dt in (0..hours * 3600).step_by(30) {
                let hour = dt / 3600;
                let offset = dt % 3600;
                let wall = START + dt - (hour % 2) * 3600;
                let cohort = hour as usize % 5;
                if offset <= 90 {
                    let value = if offset < 90 { 95 } else { 5 };
                    let mut agents = app.agents_mut();
                    for (id, _) in &fleet {
                        let report = serde_json::from_value(json!({"cpu":value}))?;
                        let stamp = base + Duration::from_secs(dt as u64);
                        agents.get_mut(id).unwrap().publish_at(*id, stamp, report);
                    }
                }
                if offset == 120 || offset == 330 {
                    for (id, _) in fleet.iter().skip(cohort).step_by(5) {
                        if offset == 120 {
                            app.db.record_report(*id, crate::db::ReportWrite { seen: wall - 30, ..Default::default() })?;
                            app.agents_mut().remove(id);
                        } else {
                            drop(Agent::attach(&app, *id, 2 + hour as u64, 1, None));
                        }
                    }
                }
                let notes = run_sweep(&app, &mut state, wall, dt)?;
                let (event, all) = match offset {
                    60 => ("cpu", true),
                    90 => ("cpu_ok", true),
                    300 => ("offline", false),
                    330 => ("online", false),
                    _ => {
                        assert!(notes.is_empty(), "unexpected event at {dt}");
                        continue;
                    }
                };
                assert_eq!(notes.len(), 1, "batch count at {dt}");
                assert_eq!(notes[0].event, event, "event at {dt}");
                let mut actual = notes[0].node.split(", ").collect::<Vec<_>>();
                actual.sort_unstable();
                let expected: Vec<_> = fleet.iter().enumerate().filter(|(i, _)| all || i % 5 == cohort)
                    .map(|(_, (_, name))| name.as_str()).collect();
                assert_eq!(actual, expected, "membership at {dt}");
            }
            assert_eq!(state.nodes.len(), count);
            assert!(app.db.watch_nodes()?.iter().all(|node| node.down_since == 0));
            assert!(state.cooldowns.is_empty());
        }

        offline_flap_traffic_and_expiry_lifecycle {
            const EPOCH: i64 = 1_000_000;
            let [a, _] = ["a", "b"].map(|name| mk_node(&app, name, true, EPOCH - 600));
            let mut st = WatchState::default();
            let mut advance = |offset| {
                let tick = EPOCH + offset;
                run_sweep(&app, &mut st, tick, tick)
            };

            assert!(advance(0)?.is_empty());
            assert!(advance(180)?.is_empty());
            arm(&app);
            let down = advance(210)?;
            assert_eq!(down.len(), 1);
            assert_eq!(down[0].event, "offline");
            assert!(advance(240)?.is_empty());

            online(&app, a);
            let back = advance(900)?;
            assert_eq!(back[0].event, "online");

            // Flapping requires FLAP_GRACE_SECS
            app.agents_mut().remove(&a);
            assert!(advance(1_200)?.is_empty());
            assert!(advance(1_800)?.is_empty());
            let flap_down = advance(1_200 + FLAP_GRACE_SECS)?;
            assert_eq!(flap_down[0].event, "offline");

            // Traffic step alerting
            const GIB: i64 = 1 << 30;
            let quota = NodePatch { traffic_limit: Some(100 * GIB), ..NodePatch::default() };
            let usage = TrafficPatch { month_rx: Some(85 * GIB), month_tx: Some(0), ..TrafficPatch::default() };
            assert!(app.db.update_node(a, &quota)?);
            assert!(app.db.set_traffic(a, &usage)?);
            app.db.set(TRAFFIC_ALERT_KEY, "{}")?;
            let t_notes = advance(5_000)?;
            assert!(t_notes.iter().any(|n| n.event == "traffic"));

            // Expiry digest
            let at9 = chrono::Local.with_ymd_and_hms(2026, 9, 15, 9, 0, 0).unwrap();
            app.db.set_expiry(a, "2026-09-18")?;
            let exp = expiry_digest(&app, at9)?.expect("expiry at 9");
            assert_eq!(exp.event, "expiry");
            assert!(expiry_digest(&app, at9)?.is_none());
        }

        hysteresis_hardware_service_oom_routing_and_digest {
            let ch_id = app
                .db
                .create_notify_channel(&NotifyChannelInput {
                    name: "APAC".into(),
                    kind: "feishu".into(),
                    target: "https://open.feishu.cn/open-apis/bot/v2/hook/x".into(),
                    secret: "sec".into(),
                    clear_secret: false,
                    groups: "APAC".into(),
                    events: "load,hardware,service,oom".into(),
                    enabled: true,
                })?;
            app.db.set("notify_cpu", "80")?;
            app.db.set("notify_container", "on")?;
            app.db.set("notify_cert", "14")?;

            let now = 1_800_000_000;
            let id = mk_node(&app, "sg-1", true, now);
            let node_patch = NodePatch { group: Some("APAC".into()), price: Some(12.0), ..NodePatch::default() };
            app.db.update_node(id, &node_patch)?;
            online(&app, id);

            let https = PingTask::fixture(id, "https", "https://example.com", "http", 60);
            let task = app.db.save_ping_task(&https)?;
            let origin = crate::db::ProbeOrigin { node: id, task };
            app.db.update_ping_task_meta(&origin, [Some(200), Some(5), None])?;

            let mut observe = samples(&app, id, now);
            let mut publish = |elapsed, cpu: f64, oom: u64, ok: bool| {
                observe(elapsed, json!({
                    "boot_id": "b1", "cpu": cpu, "oom_kills": oom,
                    "containers": [{"name": "app", "image": "x", "state": "dead", "status": "Dead"}],
                    "services": [{"name": "nginx", "kind": "systemd", "target": "systemd:nginx", "ok": ok, "detail": ""}]
                }))
            };
            let n1 = publish(0, 85.0, 1, false)?;
            assert!(n1.iter().any(|n| n.event == "container"));
            assert!(n1.iter().any(|n| n.event == "service"));
            assert!(n1.iter().any(|n| n.event == "cert"));
            let ch = app.db.notify_channel(ch_id)?.expect("saved channel");
            let public = serde_json::to_value(&ch)?;
            assert_eq!(public["secret_set"], true);
            assert!(public.get("secret").is_none());
            assert_eq!(public["groups"], "APAC");
            assert!(channel_matches(&ch, n1.iter().find(|n| n.event == "container").unwrap()));

            let n2 = publish(30, 86.0, 3, false)?;
            assert_eq!(n2.iter().map(|n| n.event).collect::<Vec<_>>(), ["oom"]);

            let n3 = publish(60, 87.0, 3, true)?;
            assert!(n3.iter().any(|n| n.event == "cpu"));
            assert!(n3.iter().any(|n| n.event == "service" && n.title.contains("已恢复")));

            // Inside deadband (77 >= 75) stays alerting; below deadband (74 < 75) recovers
            assert!(publish(90, 77.0, 3, true)?.is_empty());
            let n4 = publish(120, 74.0, 3, true)?;
            assert_eq!(n4.iter().map(|n| n.event).collect::<Vec<_>>(), ["cpu_ok"]);

            // G1: a single cached spike must not accumulate across repeated sweeps without a new report,
            // while a 60s low-frequency agent with a 5-min window still fires at 5 min (not 10 min).
            let mut slow_state = WatchState::default();
            app.db.set("notify_metric_mins", "5")?;
            app.agents_mut().get_mut(&id).unwrap().publish_report(
                serde_json::from_value(json!({"boot_id": "b1", "cpu": 95.0}))?,
            );
            for step in [0, 30, 60, 90, 120] {
                let res = run_sweep(&app, &mut slow_state, now + 500 + step, step)?;
                assert!(res.iter().all(|n| n.event != "cpu"), "stale report fired at {step}s");
            }
            // Now emit fresh 60s reports: at t=300s (5 min elapsed, 6 unique samples) it must fire
            let mut fired_at = Option::None;
            for step in [60, 120, 180, 240, 300] {
                if fired_at.is_none() {
                    app.agents_mut().get_mut(&id).unwrap().publish_report(
                        serde_json::from_value(json!({"boot_id": "b1", "cpu": 95.0}))?,
                    );
                    let res = run_sweep(&app, &mut slow_state, now + 500 + step, step)?;
                    if res.iter().any(|n| n.event == "cpu") {
                        fired_at = Some(step);
                    }
                }
            }
            assert_eq!(fired_at, Some(300));

            // Fleet digest
            app.db.set("digest_schedule", "daily")?;
            app.db.set("digest_hour", "8")?;
            let digest_at = chrono::Local.with_ymd_and_hms(2026, 12, 1, 8, 0, 0).unwrap().with_timezone(&chrono::Utc);
            static ENQUEUE_TRIED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
            ENQUEUE_TRIED.store(false, std::sync::atomic::Ordering::SeqCst);
            fn reject_enqueue(_: &App, _: Note) -> bool {
                ENQUEUE_TRIED.store(true, std::sync::atomic::Ordering::SeqCst);
                false
            }
            assert!(Digest::Fleet { hour: 8, weekly: false }.collect_with(&app, app.db.restore_epoch(), digest_at, Some(reject_enqueue))?.is_none());
            assert!(ENQUEUE_TRIED.load(std::sync::atomic::Ordering::SeqCst), "digest enqueue callback must run");
            assert!(app.db.get(DIGEST_SENT).is_none(), "failed enqueue must not mark digest sent");
            let d = fleet_digest(&app, chrono::Local.with_ymd_and_hms(2026, 12, 1, 8, 0, 0).unwrap())?.expect("scheduled digest");
            assert!(d.message.contains("USD 12.00"));
        }
    }

    @paused {
        sweep_waiting_for_capacity_discards_its_old_batch_on_restore {
            let mut app = App::isolated();
            let (tx, mut inbox) = tokio::sync::mpsc::channel(1);
            app.notes = tx;
            app.notes.try_send(Note::default())?;
            let producer = queue_sweep(&app, app.db.restore_epoch(), START, vec![Note::test("old".into())]);
            let release = async {
                tokio::time::sleep(Duration::from_millis(10)).await;
                app.db.bump_restore_epoch();
                inbox.try_recv().unwrap();
            };
            let (ok, ()) = tokio::join!(producer, release);
            assert!(ok);
            assert!(inbox.try_recv().is_err());
        }

        full_inbox_waits_for_capacity_without_losing_committed_alerts {
            let mut app = App::isolated();
            let (tx, mut inbox) = tokio::sync::mpsc::channel(1);
            app.notes = tx;
            app.notes.try_send(Note::compose("test", "queued", String::new()))?;
            let events = ["offline", "cpu", "service"].map(|event| Note::compose(event, event, String::new()));
            let producer = queue_sweep(&app, app.db.restore_epoch(), START, events.into());
            let consumer = async {
                tokio::time::sleep(Duration::from_millis(10)).await;
                assert_eq!(inbox.recv().await.unwrap().title, "queued");
                for event in ["offline", "cpu", "service"] {
                    let received = tokio::time::timeout(Duration::from_secs(1), inbox.recv()).await;
                    let note = received.expect("lost event behind full inbox").unwrap();
                    assert_eq!((note.event, note.time), (event, START));
                }
                assert!(inbox.try_recv().is_err());
            };
            let (ok, ()) = tokio::join!(producer, consumer);
            assert!(ok);
            drop(inbox);
            assert!(!queue_sweep(&app, app.db.restore_epoch(), START, vec![Note::default()]).await);
        }

        simultaneous_push_expiry_survives_queue_pressure_and_group_filtering {
            let mut app = App::isolated();
            arm(&app);
            let (tx, mut inbox) = tokio::sync::mpsc::channel(crate::notify::QUEUE);
            app.notes = tx;
            for i in 0..crate::db::Db::MAX_PUSH_CHECKS {
                let check = crate::db::PushCheckInput {
                    name: format!("job-{i:03}"), group_name: if i < 126 { "west" } else { "east" }.into(),
                    interval_secs: 60, grace_secs: 15, notify: i != 125, ..Default::default()
                };
                app.db.create_push_check(&check)?;
            }
            app.db.execute_for_test("UPDATE push_check SET created_at = 1000");
            let batch = check_push_watchdogs(&app, 1100)?;
            assert!(queue_sweep(&app, app.db.restore_epoch(), 1100, batch.into_iter().collect()).await);
            let mut notes = Vec::new();
            while let Ok(n) = inbox.try_recv() { notes.push(n); }
            let all = notes.iter().flat_map(|n| n.node.split(", ")).collect::<Vec<_>>();
            assert_eq!(all.len(), 127, "expired checks vanished after committing the timeout");
            assert!(!all.contains(&"job-125"));
            assert_eq!(notes.len(), 1);
            assert_eq!(notes[0].title, "🔴 127 项被动心跳超时");
            let east = notes[0].batch.as_ref().unwrap().scoped("push", &["east".into()]).unwrap();
            assert_eq!(east.node, "job-126, job-127");
            assert!(east.message.contains("100 秒") && !east.message.contains("job-000"));
            assert!(app.db.expire_checks(1130)?.is_empty());
        }

        sweep_clock_counts_stalls_as_single_tick {
            let mut clk = SweepClock::default();
            assert_eq!(clk.tick().await, 0);
            assert_eq!(clk.tick().await, 30);
            tokio::time::advance(Duration::from_secs(200)).await;
            let resumed = tokio::time::Instant::now();
            assert_eq!(clk.tick().await, 60);
            assert_eq!(resumed.elapsed(), SWEEP_PERIOD);
        }
    }
}
