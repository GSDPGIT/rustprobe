//! Periodic alert sweeps: offline/flap detection, traffic allowances,
//! hysteresis metric thresholds, hardware/service/homelab checks, SSL certs,
//! push watchdogs, expiry reminders, and fleet digests.

use std::{
    collections::{BTreeMap, HashMap, HashSet},
    sync::Arc,
    time::Duration,
};

use anyhow::Result;
use chrono::{DateTime, Datelike, NaiveDate, TimeZone, Timelike, Utc};

use super::{
    channels::{has_any_channel, read_int, read_toggle, FLAP_GRACE_SECS},
    dispatch::{emit, format_clock, send, Note},
};
use crate::{agent_ws::{ContainerInfo, Report, SmartInfo}, db::Node, failure_log::Recurring, calendar_zone::Zone, App, Shared};

pub(crate) const TRAFFIC_ALERTED: &str = "traffic_alerted";
pub(crate) const DIGEST_SENT: &str = "notify_digest_sent";

const MAX_LISTED_ITEMS: usize = 20;
const SWEEP_PERIOD: Duration = Duration::from_secs(30);
const FLAP_WINDOW_SECS: i64 = 3_600;
const ITEM_COOLDOWN_SECS: i64 = 300;
const BASE_HYSTERESIS: u8 = 3;
const DEADBAND_PCT: i64 = 5;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum Gauge { Cpu, Mem, Disk, Loss }

const GAUGES: [Gauge; 4] = [Gauge::Cpu, Gauge::Mem, Gauge::Disk, Gauge::Loss];

#[derive(Debug, Default, Clone, Copy)]
struct Latch { streak: u8, active: bool }

impl Latch {
    fn feed(&mut self, value: f64, limit: i64, required: u8) -> Option<bool> {
        let req = required.max(1);
        if self.active {
            let floor = if limit > DEADBAND_PCT { (limit - DEADBAND_PCT) as f64 } else { limit as f64 };
            if value < floor { (self.active, self.streak) = (false, 0); return Some(false); }
            return None;
        }
        if value >= limit as f64 {
            self.streak = self.streak.saturating_add(1);
            if self.streak >= req { self.active = true; return Some(true); }
        } else {
            self.streak = 0;
        }
        None
    }
}

struct SweepClock { ticks: i64 }

impl SweepClock {
    fn new() -> Self { Self { ticks: 0 } }
    async fn tick(&mut self) -> i64 {
        if self.ticks > 0 { tokio::time::sleep(SWEEP_PERIOD).await; }
        let steady = self.ticks * SWEEP_PERIOD.as_secs() as i64;
        self.ticks += 1;
        steady
    }
}

#[derive(Default)]
struct Presence {
    absent: Option<i64>,
    returned: Option<i64>,
}

enum Reachability {
    Unchanged,
    Down(i64),
    Recovered,
}

// The steady clock measures grace and flap windows. Only persisted timestamps
// and display durations use wall time, which can jump between sweeps.
impl Presence {
    fn observe(&mut self, sample: &Sample<'_>, steady: i64, grace: i64, armed: bool) -> Reachability {
        let node = sample.node;
        if sample.online {
            if self.absent.take().is_some_and(|start| steady - start >= grace) {
                self.returned = Some(steady);
            }
            return if node.down_since > 0 { Reachability::Recovered } else { Reachability::Unchanged };
        }
        if !sample.visible() {
            self.absent = None;
        } else if node.last_seen != 0 {
            let start = *self.absent.get_or_insert(steady);
            let flapping = self.returned.is_some_and(|back| start - back < FLAP_WINDOW_SECS);
            let delay = if flapping { FLAP_GRACE_SECS } else { grace };
            if armed && node.notify && node.down_since == 0 && steady - start >= delay {
                return Reachability::Down(node.last_seen);
            }
        }
        Reachability::Unchanged
    }
}

#[derive(Default)]
struct Health {
    gauges: [Latch; GAUGES.len()],
    containers: HashSet<String>,
    disks: HashSet<String>,
    services: HashSet<String>,
    homelab: HashSet<String>,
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
            _ => {
                self.oom = Some((boot.to_owned(), count));
                None
            }
        }
    }
}

#[derive(Default)]
struct NodeWatch {
    presence: Presence,
    health: Option<Box<Health>>,
}

struct WatchState {
    nodes: HashMap<i64, NodeWatch>,
    cert_days_sent: HashMap<i64, (NaiveDate, bool)>,
    cooldowns: HashMap<(i64, String), i64>,
    traffic_err: Recurring,
}

impl Default for WatchState {
    fn default() -> Self {
        Self {
            nodes: HashMap::new(),
            cert_days_sent: HashMap::new(),
            cooldowns: HashMap::new(),
            traffic_err: Recurring::new("recording the traffic steps announced"),
        }
    }
}

struct Sample<'a> {
    node: &'a Node,
    in_group: bool,
    muted: bool,
    online: bool,
    report: Option<Arc<Report>>,
}

impl Sample<'_> {
    fn visible(&self) -> bool {
        self.in_group && !self.muted
    }
}

fn load_allowed_groups(app: &App) -> Vec<String> {
    app.db
        .get("notify_groups")
        .unwrap_or_default()
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .collect()
}

fn matches_group_filter(allowed: &[String], group: &str) -> bool {
    if allowed.is_empty() {
        return true;
    }
    let g = group.trim();
    !g.is_empty() && allowed.iter().any(|ok| ok.eq_ignore_ascii_case(g))
}

pub(crate) fn group_allowed(app: &App, group: &str) -> bool {
    matches_group_filter(&load_allowed_groups(app), group)
}

fn required_sweeps(mins: i64) -> u8 {
    if mins <= 0 {
        BASE_HYSTERESIS
    } else {
        let step = SWEEP_PERIOD.as_secs().max(1) as i64;
        (((mins * 60) / step).max(i64::from(BASE_HYSTERESIS))).clamp(1, 60) as u8
    }
}

type Rows<'a> = Vec<(&'a str, &'a str, String)>;

fn pack_note(
    event: &'static str,
    icon: &str,
    suffix: &str,
    entries: Rows<'_>,
) -> Option<Note> {
    let (title, message) = match entries.as_slice() {
        [] => return None,
        [(name, _, detail)] => (format!("{icon} {name} {suffix}"), detail.clone()),
        _ => {
            let mut lines: Vec<String> = entries
                .iter()
                .take(MAX_LISTED_ITEMS)
                .map(|(n, _, d)| format!("{n} · {d}"))
                .collect();
            if entries.len() > MAX_LISTED_ITEMS {
                lines.push(format!("……另外 {} 台", entries.len() - MAX_LISTED_ITEMS));
            }
            (format!("{icon} {} 台节点{suffix}", entries.len()), lines.join("\n"))
        }
    };
    let node = entries
        .iter()
        .map(|(n, _, _)| *n)
        .collect::<Vec<_>>()
        .join(", ");
    let mut groups = Vec::new();
    for (_, g, _) in &entries {
        if !g.is_empty() && !groups.iter().any(|existing: &String| existing == g) {
            groups.push((*g).to_owned());
        }
    }
    Some(Note {
        event,
        node,
        groups,
        title,
        message,
        ..Default::default()
    })
}

fn pack_simple(
    event: &'static str,
    icon: &str,
    suffix: &str,
    entries: Vec<(&str, String)>,
) -> Option<Note> {
    pack_note(
        event,
        icon,
        suffix,
        entries.into_iter().map(|(n, d)| (n, "", d)).collect(),
    )
}

pub fn renewed(app: &App, rolled: Vec<(&str, String)>) {
    if read_int(app, "notify_expiry") > 0 {
        if let Some(note) = pack_simple("renew", "🔁", "已自动续期", rolled) {
            send(app, note);
        }
    }
}

pub fn expiry_digest(app: &App, now: DateTime<impl TimeZone>) -> Result<Option<Note>> {
    let utc = now.with_timezone(&Utc);
    let window = read_int(app, "notify_expiry");
    let hub_tz = app.db.hub_zone();
    let local = hub_tz.local(utc);
    let today = local.date_naive();
    if window == 0
        || local.hour() < 9
        || app.db.get("notify_expiry_sent") == Some(today.to_string())
        || !has_any_channel(app)
    {
        return Ok(None);
    }
    let allowed = load_allowed_groups(app);
    let mut upcoming: Vec<(NaiveDate, i64, String, String)> = app
        .db
        .nodes()?
        .into_iter()
        .filter(|n| matches_group_filter(&allowed, &n.group))
        .filter_map(|n| {
            let exp = n.expires_at.as_deref()?.parse::<NaiveDate>().ok()?;
            let left = (exp - Zone::billing(&n.billing_timezone, &hub_tz).date(utc)).num_days();
            (0..=window).contains(&left).then_some((exp, left, n.name, n.group))
        })
        .collect();
    upcoming.sort();
    app.db.set("notify_expiry_sent", &today.to_string())?;
    let rows = upcoming
        .iter()
        .map(|(exp, left, name, group)| {
            let tag = if *left == 0 {
                "今天到期".to_owned()
            } else {
                format!("还剩 {left} 天")
            };
            (name.as_str(), group.as_str(), format!("{exp} {tag}"))
        })
        .collect();
    Ok(pack_note("expiry", "⏳", "即将到期", rows))
}

fn monthly_equivalent(price: f64, cycle: &str) -> f64 {
    match cycle.trim().to_ascii_lowercase().as_str() {
        "quarterly" => price / 3.0,
        "semiannually" | "semi-annual" | "half-yearly" => price / 6.0,
        "annually" | "yearly" => price / 12.0,
        "biennially" => price / 24.0,
        "triennially" => price / 36.0,
        _ => price,
    }
}

pub(super) fn build_fleet_digest(app: &App, utc: DateTime<Utc>) -> Result<Note> {
    let nodes = app.db.nodes()?;
    let traffic = app.db.all_traffic();
    let hub_tz = app.db.hub_zone();
    let sla = app.db.sla_summary(utc, &hub_tz).unwrap_or_default();
    let online_set: HashSet<i64> = app
        .agents()
        .keys()
        .copied()
        .collect();

    let total = nodes.len();
    let online = nodes.iter().filter(|n| online_set.contains(&n.id)).count();
    let offline = total.saturating_sub(online);

    let sla_nums: Vec<f64> = nodes
        .iter()
        .filter_map(|n| sla.get(&n.id).and_then(|(p, _)| *p))
        .collect();
    let sla_row = if sla_nums.is_empty() {
        "近 30 天可用率：暂无足够历史数据".to_owned()
    } else {
        format!("近 30 天平均 SLA：{:.2}%", sla_nums.iter().sum::<f64>() / sla_nums.len() as f64)
    };

    let bytes: i128 = traffic
        .values()
        .map(|t| i128::from(t.month_rx.max(0)) + i128::from(t.month_tx.max(0)))
        .sum();
    let gib = bytes as f64 / (1024.0 * 1024.0 * 1024.0);
    let flow = if gib >= 1024.0 {
        format!("{:.2} TiB", gib / 1024.0)
    } else {
        format!("{gib:.2} GiB")
    };

    let mut by_currency: BTreeMap<String, f64> = BTreeMap::new();
    for n in &nodes {
        if n.price > 0.0 && n.price.is_finite() {
            let code = if n.currency.trim().is_empty() {
                "USD".to_owned()
            } else {
                n.currency.trim().to_ascii_uppercase()
            };
            *by_currency.entry(code).or_insert(0.0) += monthly_equivalent(n.price, &n.billing_cycle);
        }
    }
    let cost_row = if by_currency.is_empty() {
        "折算月度成本：未配置账单".to_owned()
    } else {
        let parts: Vec<String> = by_currency
            .into_iter()
            .map(|(c, v)| format!("{c} {v:.2}"))
            .collect();
        format!("折算月度成本：{}", parts.join(" / "))
    };

    let soon = nodes
        .iter()
        .filter(|n| {
            n.expires_at
                .as_deref()
                .and_then(|s| s.parse::<NaiveDate>().ok())
                .is_some_and(|exp| {
                    let left = (exp - Zone::billing(&n.billing_timezone, &hub_tz).date(utc)).num_days();
                    (0..=14).contains(&left)
                })
        })
        .count();

    Ok(Note {
        event: "digest",
        title: "📊 舰队运行与成本简报".into(),
        message: format!(
            "节点概览：共 {total} 台（在线 {online} · 离线 {offline}）\n{sla_row}\n本期累计流量：{flow}\n{cost_row}\n14 天内到期：{soon} 台"
        ),
        time: utc.timestamp(),
        ..Default::default()
    })
}

pub fn fleet_digest(app: &App, now: DateTime<impl TimeZone>) -> Result<Option<Note>> {
    let utc = now.with_timezone(&Utc);
    let sched = app.db.get("digest_schedule").unwrap_or_default();
    if !matches!(sched.as_str(), "daily" | "weekly") {
        return Ok(None);
    }
    let target_hr = read_int(app, "digest_hour") as u32;
    let local = app.db.hub_zone().local(utc);
    let today = local.date_naive();
    if local.hour() < target_hr || (sched == "weekly" && today.weekday() != chrono::Weekday::Mon) {
        return Ok(None);
    }
    let day_key = today.to_string();
    if app.db.get(DIGEST_SENT).as_deref() == Some(day_key.as_str()) || !has_any_channel(app) {
        return Ok(None);
    }
    let note = build_fleet_digest(app, utc)?;
    app.db.set(DIGEST_SENT, &day_key)?;
    Ok(Some(note))
}

fn check_push_watchdogs(app: &App, now: i64) {
    let Ok(list) = app.db.push_checks(false) else {
        return;
    };
    let push_on = read_toggle(app, "notify_push", true);
    for m in list {
        let limit = m.interval_secs.max(15).saturating_add(m.grace_secs.max(5));
        let anchor = if m.last_push_at > 0 { m.last_push_at } else { m.created_at };
        if anchor <= 0 || m.down_since > 0 || now.saturating_sub(anchor) <= limit {
            continue;
        }
        let flipped = app
            .db
            .set_push_check_down(m.id, m.last_push_at, now, "down")
            .unwrap_or(false);
        if flipped && m.notify && push_on {
            emit(
                app,
                "push",
                &m.name,
                &m.group_name,
                format!("🔴 被动心跳超时：{}", m.name),
                format!(
                    "监控项「{}」已超过 {} 秒未上报心跳（期望周期 {}s + 宽限 {}s）",
                    m.name,
                    now.saturating_sub(anchor),
                    m.interval_secs,
                    m.grace_secs
                ),
            );
        }
    }
}

pub async fn watch(app: Shared) {
    let mut state = WatchState::default();
    let err_log = Recurring::new("the notification sweep");
    let mut clock = SweepClock::new();
    loop {
        let steady = clock.tick().await;
        let now = Utc::now().timestamp();
        let outcome = tokio::task::block_in_place(|| {
            check_push_watchdogs(&app, now);
            run_sweep(&app, &mut state, now, steady)
        });
        match outcome {
            Ok(notes) => {
                err_log.succeeded();
                for n in notes {
                    send(&app, n);
                }
            }
            Err(err) => {
                err_log.failed(crate::db::error_code(&err), &err);
            }
        }
    }
}

fn format_span(secs: i64) -> String {
    let mins = secs.max(0) / 60;
    match (mins / 1_440, (mins / 60) % 24, mins % 60) {
        (0, 0, m) => format!("{m} 分钟"),
        (0, h, m) => format!("{h} 小时 {m} 分钟"),
        (d, h, _) => format!("{d} 天 {h} 小时"),
    }
}

fn format_gb(bytes: i64, base: u32) -> String {
    format!("{:.2} GB", bytes as f64 / f64::from(base).powi(3))
}

fn container_unhealthy(c: &ContainerInfo) -> bool {
    let st = c.state.trim().to_ascii_lowercase();
    if st == "dead" || c.status.to_ascii_lowercase().contains("unhealthy") {
        return true;
    }
    st == "exited" && !c.status.starts_with("Exited (0)") && !c.status.contains("(0)")
}

fn diagnose_smart(s: &SmartInfo) -> Option<String> {
    let tag = if s.model.is_empty() {
        s.device.clone()
    } else {
        format!("{} ({})", s.device, s.model)
    };
    if matches!(s.health.trim().to_ascii_lowercase().as_str(), "crit" | "bad" | "failed") {
        return Some(format!("硬盘 {tag} 健康状态危急（{}）", s.health));
    }
    s.wear_pct
        .filter(|&w| w >= 90)
        .map(|w| format!("硬盘 {tag} 寿命已磨损 {w}%"))
}

fn run_sweep(app: &App, st: &mut WatchState, now: i64, steady: i64) -> Result<Vec<Note>> {
    let nodes = app.db.nodes()?;
    let active_ids: HashSet<i64> = nodes.iter().map(|n| n.id).collect();
    st.nodes.retain(|id, _| active_ids.contains(id));
    st.cooldowns.retain(|(id, _), ts| {
        active_ids.contains(id) && (0..ITEM_COOLDOWN_SECS).contains(&now.saturating_sub(*ts))
    });

    let grace = read_int(app, "notify_grace") * 60;
    let armed = has_any_channel(app);
    let allowed = load_allowed_groups(app);
    let samples: Vec<_> = {
        let agents = app.agents();
        nodes.iter().map(|node| {
            let agent = agents.get(&node.id);
            let muted = node.mute_until > now;
            let in_group = matches_group_filter(&allowed, &node.group);
            let report = agent
                .filter(|_| armed && in_group && !muted && node.notify)
                .and_then(|live| live.metrics.clone());
            Sample { node, in_group, muted, online: agent.is_some(), report }
        }).collect()
    };

    let mut changes = Changes::default();
    for sample in &samples {
        let node = sample.node;
        let presence = &mut st.nodes.entry(node.id).or_default().presence;
        match presence.observe(sample, steady, grace, armed) {
            Reachability::Unchanged => {}
            Reachability::Recovered => {
                app.db.set_down_since(node.id, 0)?;
                if sample.visible() {
                    changes.record(node, false, format!("离线 {}", format_span(now - node.down_since)));
                }
            }
            Reachability::Down(seen) => {
                let since = seen.min(now);
                app.db.set_down_since(node.id, since)?;
                changes.record(node, true, format!("最后上报 {}", format_clock(since, app.db.hub_zone())));
            }
        }
    }
    let mut notes = Vec::new();
    changes.append_to(&mut notes, ("offline", "🔴", "离线"), ("online", "恢复在线"));
    sweep_traffic(app, st, &samples, &active_ids, armed, &mut notes)?;
    sweep_metrics_and_health(app, st, &samples, armed, now, &mut notes);
    Ok(notes)
}

fn sweep_traffic(
    app: &App,
    st: &mut WatchState,
    samples: &[Sample<'_>],
    active_ids: &HashSet<i64>,
    armed: bool,
    notes: &mut Vec<Note>,
) -> Result<()> {
    let pct_limit = read_int(app, "notify_traffic");
    let traffic_map = if pct_limit > 0 && armed {
        app.db.all_traffic()
    } else {
        HashMap::new()
    };
    let raw_state = match app.db.lookup(TRAFFIC_ALERTED) {
        Ok(s) => s,
        Err(err) => {
            st.traffic_err
                .failed(("read", crate::db::error_code(&err)), err.context("reading them"));
            return Ok(());
        }
    };

    let parsed: Option<BTreeMap<i64, (String, i64)>> = raw_state
        .as_deref()
        .and_then(|s| serde_json::from_str(s).ok());
    let initialized = parsed.is_some();
    let mut tracker = parsed.unwrap_or_default();
    tracker.retain(|id, _| active_ids.contains(id));

    let mut alerts = Vec::new();
    for sample in samples {
        let node = sample.node;
        if !sample.visible() || node.traffic_limit <= 0 {
            continue;
        }
        let Some(t) = traffic_map.get(&node.id) else {
            continue;
        };
        let used = t.month_used(&node.traffic_mode);
        let hit = |p: i64| i128::from(used) * 100 >= i128::from(node.traffic_limit) * i128::from(p);
        let tier = if hit(100) {
            100
        } else if hit(pct_limit) {
            pct_limit
        } else {
            0
        };
        let prev = tracker.insert(node.id, (t.month_start.clone(), tier));
        let already = prev.is_some_and(|(period, prev_tier)| period == t.month_start && prev_tier >= tier);
        if tier == 0 || already || !initialized {
            continue;
        }
        let mode_lbl = match node.traffic_mode.as_str() {
            "up" => "仅上行",
            "down" => "仅下行",
            "max" => "取较大值",
            _ => "上下行相加",
        };
        let share = i128::from(used) * 100 / i128::from(node.traffic_limit);
        alerts.push((
            node.name.as_str(),
            node.group.as_str(),
            format!(
                "已用 {share}%，{} / {}（{mode_lbl}），本期自 {} 起",
                format_gb(used, node.traffic_base),
                format_gb(node.traffic_limit, node.traffic_base),
                t.month_start
            ),
        ));
    }

    let serialized = serde_json::to_string(&tracker)?;
    let persisted = if raw_state.as_ref() != Some(&serialized) {
        match app.db.set(TRAFFIC_ALERTED, &serialized) {
            Ok(()) => true,
            Err(err) => {
                st.traffic_err
                    .failed(("save", crate::db::error_code(&err)), err.context("saving them"));
                false
            }
        }
    } else {
        true
    };
    if persisted {
        st.traffic_err.succeeded();
        notes.extend(pack_note("traffic", "⚠️", "流量提醒", alerts));
    }
    Ok(())
}

#[derive(Default)]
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
        notes: &mut Vec<Note>,
        (event, icon, title): (&'static str, &str, &str),
        (recovery, restored): (&'static str, &str),
    ) {
        notes.extend(pack_note(event, icon, title, self.alerts));
        notes.extend(pack_note(recovery, "🟢", restored, self.recoveries));
    }
}

struct Threshold<'a> {
    gauge: Gauge,
    limit: i64,
    required: u8,
    changes: Changes<'a>,
}

impl<'a> Threshold<'a> {
    fn new(gauge: Gauge, limit: i64, required: u8) -> Self {
        Self { gauge, limit, required, changes: Changes::default() }
    }

    fn sample(&mut self, health: &mut Health, node: &'a Node, pct: f64, source: Option<&str>) {
        let latch = &mut health.gauges[self.gauge as usize];
        let Some(high) = latch.feed(pct, self.limit, self.required) else {
            return;
        };
        let detail = match (self.gauge, source, high) {
            (Gauge::Disk, Some(mount), true) => format!("分区 {mount} 已用 {pct:.1}%"),
            (Gauge::Loss, Some(probe), _) => format!("{probe} 丢包 {pct:.1}%"),
            _ => format!("当前 {pct:.1}%"),
        };
        let message = if high { format!("{detail}（阈值 {}%）", self.limit) } else { detail };
        self.changes.record(node, high, message);
    }
}

fn used_pct(rep: &Report, used: &str, total: &str, fallback: i64) -> Option<f64> {
    let used = rep.figure(used)?.as_f64()?;
    let total = rep.figure(total).and_then(serde_json::Number::as_f64).unwrap_or(fallback as f64);
    (total > 0.0).then(|| used * 100.0 / total)
}

fn disk_usage(rep: &Report, fallback: i64, limit: i64) -> Option<(f64, Option<&str>)> {
    let mut worst = used_pct(rep, "disk_used", "disk_total", fallback).map(|pct| (pct, None));
    for mount in rep.disks().into_iter().flatten().filter(|m| m.total > 0) {
        let pct = mount.used as f64 * 100.0 / mount.total as f64;
        // On a threshold breach prefer a named mount over a tied aggregate.
        if worst.is_none_or(|(cur, name)| {
            pct > cur || (name.is_none() && pct >= limit as f64 && (pct - cur).abs() < 1e-6)
        }) {
            worst = Some((pct, Some(mount.mount.as_str())));
        }
    }
    worst
}

struct ItemSweep<'a> {
    node_id: i64,
    now: i64,
    cooldowns: &'a mut HashMap<(i64, String), i64>,
}

impl ItemSweep<'_> {
    // Record even a suppressed failure. Recovery is independent of cooldown,
    // and a continuing failure must not re-fire when the cooldown expires.
    fn transition(&mut self, active: &mut HashSet<String>, kind: &str, key: &str, failed: bool) -> Option<bool> {
        if !failed {
            return active.remove(key).then_some(false);
        }
        if active.contains(key) {
            return None;
        }
        active.insert(key.to_owned());
        let item = (self.node_id, format!("{kind}:{key}"));
        // run_sweep prunes expired and future timestamps before checking items.
        match self.cooldowns.entry(item) {
            std::collections::hash_map::Entry::Occupied(_) => None,
            std::collections::hash_map::Entry::Vacant(slot) => {
                slot.insert(self.now);
                Some(true)
            }
        }
    }
}

fn sweep_metrics_and_health(
    app: &App,
    st: &mut WatchState,
    samples: &[Sample<'_>],
    armed: bool,
    now: i64,
    notes: &mut Vec<Note>,
) {
    let cpu_lim = read_int(app, "notify_cpu");
    let mem_lim = read_int(app, "notify_mem");
    let disk_lim = read_int(app, "notify_disk");
    let loss_lim = read_int(app, "notify_loss");
    let cert_lim = read_int(app, "notify_cert");
    let loss_req = required_sweeps(read_int(app, "notify_loss_mins"));
    let metric_req = required_sweeps(read_int(app, "notify_metric_mins"));
    let on_container = read_toggle(app, "notify_container", false);
    let on_smart = read_toggle(app, "notify_smart", true);
    let on_service = read_toggle(app, "notify_service", true);
    let on_oom = read_toggle(app, "notify_oom", true);
    let on_homelab = read_toggle(app, "notify_homelab", true);

    if cert_lim <= 0 {
        st.cert_days_sent.clear();
    }

    let mut cpu = Threshold::new(Gauge::Cpu, cpu_lim, metric_req);
    let mut mem = Threshold::new(Gauge::Mem, mem_lim, metric_req);
    let mut disk = Threshold::new(Gauge::Disk, disk_lim, metric_req);
    let mut loss = Threshold::new(Gauge::Loss, loss_lim, loss_req);
    let mut loss_nodes = Vec::new();
    let mut containers = Vec::new();
    let mut smart = Vec::new();
    let mut services = Changes::default();
    let mut oom = Vec::new();
    let mut homelab = Changes::default();

    for sample in samples {
        let node = sample.node;
        let slot = &mut st.nodes.entry(node.id).or_default().health;
        if armed && (!node.notify || !sample.in_group) {
            *slot = None;
            continue;
        }
        // With no previous health state there is nothing to pause or reset.
        if slot.is_none() && (!armed || !sample.online || sample.muted) {
            continue;
        }
        let health = slot.get_or_insert_with(Box::default);
        for threshold in [&cpu, &mem, &disk, &loss] {
            if threshold.limit <= 0 {
                health.gauges[threshold.gauge as usize] = Latch::default();
            }
        }
        for (enabled, active) in [
            (on_container, &mut health.containers),
            (on_smart, &mut health.disks),
            (on_service, &mut health.services),
            (on_homelab, &mut health.homelab),
        ] {
            if !enabled {
                active.clear();
            }
        }
        if !on_oom {
            health.oom = None;
        }
        if !armed {
            continue;
        }
        if !sample.online || sample.muted {
            for latch in &mut health.gauges {
                latch.streak = 0;
            }
            continue;
        }
        // Ping results can arrive before a connected agent's first metrics report.
        if loss_lim > 0 {
            loss_nodes.push(node);
        }
        let Some(rep) = sample.report.as_deref() else { continue };
        let name = node.name.as_str();
        let group = node.group.as_str();

        if cpu_lim > 0 {
            if let Some(pct) = rep.figure("cpu").and_then(serde_json::Number::as_f64) {
                cpu.sample(health, node, pct, None);
            }
        }
        if mem_lim > 0 {
            if let Some(pct) = used_pct(rep, "mem_used", "mem_total", node.mem_total) {
                mem.sample(health, node, pct, None);
            }
        }
        if disk_lim > 0 {
            if let Some((pct, mount)) = disk_usage(rep, node.disk_total, disk_lim) {
                disk.sample(health, node, pct, mount);
            }
        }

        let mut items = ItemSweep { node_id: node.id, now, cooldowns: &mut st.cooldowns };
        if let Some(list) = rep.containers().filter(|_| on_container) {
            let seen = &mut health.containers;
            let mut current = HashSet::new();
            for c in list.iter().filter(|c| !c.name.is_empty() && container_unhealthy(c)) {
                current.insert(c.name.as_str());
                if items.transition(seen, "c", &c.name, true).is_some() {
                    let msg = if c.status.is_empty() {
                        format!("容器 {} 异常（{}）", c.name, c.state)
                    } else {
                        format!("容器 {} 异常（{} · {}）", c.name, c.state, c.status)
                    };
                    containers.push((name, group, msg));
                }
            }
            seen.retain(|key| current.contains(key.as_str()));
        }

        if let Some(list) = rep.smart().filter(|_| on_smart) {
            let seen = &mut health.disks;
            let mut current = HashSet::new();
            for d in list.iter().filter(|d| !d.device.is_empty()) {
                if let Some(msg) = diagnose_smart(d) {
                    current.insert(d.device.as_str());
                    if seen.insert(d.device.clone()) {
                        smart.push((name, group, msg));
                    }
                }
            }
            seen.retain(|key| current.contains(key.as_str()));
        }

        if let Some(list) = rep.services().filter(|_| on_service) {
            let down = &mut health.services;
            let mut current = HashSet::new();
            for svc in list {
                let key = if svc.target.is_empty() { &svc.name } else { &svc.target };
                if key.is_empty() {
                    continue;
                }
                if !svc.ok {
                    current.insert(key.as_str());
                }
                let Some(failed) = items.transition(down, "s", key, !svc.ok) else { continue };
                let label = if svc.name.is_empty() {
                    key.clone()
                } else if svc.kind.is_empty() {
                    svc.name.clone()
                } else {
                    format!("{} ({})", svc.name, svc.kind)
                };
                let msg = if !failed {
                    format!("服务 {label} 已恢复正常")
                } else if svc.detail.is_empty() {
                    format!("服务 {label} 异常停止")
                } else {
                    format!("服务 {label} 异常（{}）", svc.detail)
                };
                services.record(node, failed, msg);
            }
            down.retain(|key| current.contains(key.as_str()));
        }

        if on_oom {
            if let Some((delta, kills)) = health.new_kills(rep) {
                let msg = format!("新增 {delta} 次内核 OOM 进程击杀（启动以来累计 {kills} 次）");
                oom.push((name, group, msg));
            }
        }

        if on_homelab {
            let seen = &mut health.homelab;
            if let Some(ups) = rep.ups() {
                let on_batt = ups.status.split_whitespace()
                    .any(|t| t.eq_ignore_ascii_case("OB") || t.eq_ignore_ascii_case("LB"));
                if let Some(failed) = items.transition(seen, "h", "ups", on_batt) {
                    let action = if failed { "切换电池供电/低电量" } else { "市电已恢复" };
                    let msg = format!("UPS {action}（状态 {} · 电量 {:.0}%）", ups.status, ups.charge_pct);
                    homelab.record(node, failed, msg);
                }
            }
            for pool in rep.zfs().into_iter().flatten().filter(|p| !p.name.is_empty()) {
                let key = format!("zfs:{}", pool.name);
                let bad = !pool.health.eq_ignore_ascii_case("ONLINE") || pool.errors > 0;
                if let Some(failed) = items.transition(seen, "h", &key, bad) {
                    let msg = if failed {
                        format!("ZFS 存储池 {} 异常（状态 {} · 错误 {}）", pool.name, pool.health, pool.errors)
                    } else {
                        format!("ZFS 存储池 {} 已恢复 ONLINE", pool.name)
                    };
                    homelab.record(node, failed, msg);
                }
            }
        }
    }

    if !armed {
        return;
    }
    if !loss_nodes.is_empty() {
        let ids: Vec<i64> = loss_nodes.iter().map(|n| n.id).collect();
        if let Ok(losses) = app.db.recent_ping_loss(&ids, now) {
            for node in loss_nodes {
                let health = st.nodes.get_mut(&node.id).and_then(|state| state.health.as_deref_mut());
                if let (Some(latches), Some((probe, pct))) = (health, losses.get(&node.id)) {
                    loss.sample(latches, node, *pct, Some(probe));
                }
            }
        }
    }

    cpu.changes.append_to(notes, ("cpu", "🔥", "CPU 持续过高"), ("cpu_ok", "CPU 已恢复"));
    mem.changes.append_to(notes, ("mem", "⚠️", "内存占用过高"), ("mem_ok", "内存已恢复"));
    disk.changes.append_to(notes, ("disk", "💾", "磁盘空间告警"), ("disk_ok", "磁盘空间已恢复"));
    loss.changes.append_to(notes, ("loss", "📉", "探测丢包告警"), ("loss_ok", "探测丢包已恢复"));
    notes.extend(pack_note("container", "🐳", "容器异常退出", containers));
    notes.extend(pack_note("smart", "🚨", "硬盘 S.M.A.R.T. 预警", smart));
    services.append_to(notes, ("service", "🚨", "守护服务异常"), ("service", "守护服务已恢复"));
    notes.extend(pack_note("oom", "💥", "内核 OOM 击杀告警", oom));
    homelab.append_to(notes, ("homelab", "🏠", "Homelab 宿主机告警"), ("homelab_ok", "Homelab 宿主机已恢复"));
    if cert_lim > 0 {
        notes.extend(certificate_alert(app, st, now, cert_lim));
    }
}

fn certificate_alert(app: &App, st: &mut WatchState, now: i64, cert_lim: i64) -> Option<Note> {
    let tasks = app.db.certificate_checks().ok()?;
    let today = Utc
        .timestamp_opt(now, 0)
        .single()
        .map_or_else(|| Utc::now().date_naive(), |dt| app.db.hub_zone().date(dt));
    let ids: HashSet<_> = tasks.iter().map(|task| task.id).collect();
    st.cert_days_sent.retain(|id, _| ids.contains(id));
    let mut certs = Vec::new();
    for task in &tasks {
        let Some(days) = task.last_cert_days else { continue };
        if days > cert_lim {
            st.cert_days_sent.remove(&task.id);
            continue;
        }
        let expired = days <= 0;
        if st.cert_days_sent.get(&task.id).is_some_and(|&(d, prev_exp)| d == today && (prev_exp || !expired)) {
            continue;
        }
        st.cert_days_sent.insert(task.id, (today, expired));
        let detail = if days < 0 {
            format!("证书已过期 {} 天", -days)
        } else if days == 0 {
            "证书今天到期".to_owned()
        } else {
            format!("证书还剩 {days} 天到期（阈值 {cert_lim} 天）")
        };
        certs.push((task.name.as_str(), detail));
    }
    pack_simple("cert", "🔒", "SSL 证书即将到期", certs)
}

#[cfg(test)]
mod tests {
    #[test]
    fn muted_samples_interrupt_streaks_but_group_removal_forgets_active_alerts() {
        let app = test_app();
        arm(&app);
        let now = 1_850_000_000;
        let id = mk_node(&app, "east", true, now);
        online(&app, id);
        app.db.set("notify_cpu", "80").unwrap();
        let mut watch = WatchState::default();
        let mut tick = |step: i64, cpu: i64| {
            let report = serde_json::from_value(json!({ "cpu": cpu })).unwrap();
            app.agents_mut().get_mut(&id).unwrap().publish_report(report);
            run_sweep(&app, &mut watch, now + step * 30, step * 30).unwrap()
                .into_iter().map(|note| note.event).collect::<Vec<_>>()
        };
        assert!(tick(0, 90).is_empty());
        assert!(tick(1, 90).is_empty());
        app.db.update_node(id, &NodePatch { mute_until: Some(now + 90), ..Default::default() }).unwrap();
        for step in 2..5 {
            assert!(tick(step, 90).is_empty());
        }
        assert_eq!(tick(5, 90), ["cpu"]);
        app.db.set("notify_groups", "other").unwrap();
        assert!(tick(6, 90).is_empty());
        app.db.set("notify_groups", "").unwrap();
        assert!(tick(7, 10).is_empty());
    }

    #[test]
    fn regression_oom_baseline_tracks_boot_not_interface_membership() {
        for (second, expected_count) in [
            ("bootA/1111111111111111", 1),
            ("bootA/2222222222222222", 1),
            ("bootB/1111111111111111", 0),
        ] {
            let app = test_app();
            arm(&app);
            let now = 1_850_000_000;
            let id = mk_node(&app, "fixture", true, now);
            online(&app, id);
            let mut watch = WatchState::default();
            for (dt, kills) in [(0, 3), (30, 5)] {
                let boot = if dt > 0 { second } else { "bootA/1111111111111111" };
                let rep: crate::agent_ws::Report = serde_json::from_value(json!({
                    "boot_id": boot, "cpu": 5.0, "oom_kills": kills
                })).unwrap();
                app.agents_mut().get_mut(&id).unwrap().publish_report(rep);
                let notices = run_sweep(&app, &mut watch, now + dt, dt).unwrap();
                if dt > 0 {
                    let count = notices.iter().filter(|n| n.event == "oom").count();
                    assert_eq!(count, expected_count);
                }
            }
        }
    }

    use chrono::Local;
    use serde_json::json;
    use tokio::sync::mpsc;

    use super::*;
    use crate::agent_ws::Agent;
    use crate::db::{Db, NodePatch, NotifyChannelInput, PingTask, TrafficPatch};
    use crate::notify::channels::{
        channel_matches, render_template, setting_error, sign_dingtalk_url, sign_feishu,
        unpin_default_text, DEFAULT_BODY, DEFAULT_TEXT,
    };

    fn test_app() -> App {
        App::for_test(Db::open(":memory:").unwrap())
    }

    fn mk_node(app: &App, name: &str, notify: bool, seen: i64) -> i64 {
        let id = app
            .db
            .create_node(&Node { name: name.into(), traffic_reset_day: 1, ..Default::default() }, name)
            .unwrap();
        app.db.update_node(id, &NodePatch { notify: Some(notify), ..Default::default() }).unwrap();
        app.db.touch_seen(id, seen, [None; 3]).unwrap();
        id
    }

    fn online(app: &App, id: i64) {
        let (tx, _) = mpsc::channel(1);
        app.agents_mut().insert(id, Agent::new(1, tx));
    }

    fn arm(app: &App) {
        app.db.set("notify_webhook_url", "http://127.0.0.1:9/").unwrap();
    }

    #[test]
    fn template_rendering_validation_and_signing() {
        let sample = Note {
            event: "test",
            node: r#"a"b\c"#.into(),
            title: "{{message}}".into(),
            message: "l1\nl2".into(),
            ..Default::default()
        };
        let rendered = render_template(
            r#"{"t":"{{title}}","m":"{{message}}","n":"{{node}}","s":"{{site}}","x":"{{other}}"}"#,
            &sample,
            r#"hub "1""#,
            Zone::System,
            true,
        );
        let parsed: serde_json::Value = serde_json::from_str(&rendered).unwrap();
        assert_eq!(parsed["t"], "{{message}}");
        assert_eq!(parsed["m"], "l1\nl2");
        assert_eq!(parsed["n"], r#"a"b\c"#);
        assert_eq!(parsed["x"], "{{other}}");

        assert_eq!(setting_error("notify_webhook_body", DEFAULT_BODY), None);
        assert!(setting_error("notify_webhook_body", r#"{"x": {{title}}}"#).is_some());
        assert!(setting_error("notify_telegram_token", "123:a/../b").is_some());
        assert_eq!(setting_error("notify_telegram_token", "12345:AA-b_c"), None);
        assert_eq!(setting_error("notify_grace", "30"), None);
        assert!(setting_error("notify_grace", "31").is_some());
        assert!(setting_error("notify_expiry_sent", "2026-01-01").is_some());

        let app = test_app();
        app.db.set("notify_telegram_text", DEFAULT_TEXT).unwrap();
        unpin_default_text(&app).unwrap();
        assert_eq!(app.db.get("notify_telegram_text").as_deref(), Some(""));

        let s1 = sign_feishu(1_700_000_000, "sec");
        assert!(!s1.is_empty() && s1 == sign_feishu(1_700_000_000, "sec"));
        assert!(sign_dingtalk_url("https://oapi.dingtalk.com/robot/send?a=1", 1000, "sec")
            .contains("&timestamp=1000&sign="));

        let names: Vec<String> = (0..30).map(|i| format!("n{i}")).collect();
        let note = pack_simple("offline", "🔴", "离线", names.iter().map(|n| (n.as_str(), "d".into())).collect()).unwrap();
        assert_eq!(note.message.lines().count(), MAX_LISTED_ITEMS + 1);
    }

    #[test]
    fn offline_flap_traffic_and_expiry_lifecycle() {
        let app = test_app();
        let now = 1_000_000;
        let a = mk_node(&app, "a", true, now - 600);
        mk_node(&app, "b", true, now - 600);
        let mut st = WatchState::default();

        assert!(run_sweep(&app, &mut st, now, now).unwrap().is_empty());
        assert!(run_sweep(&app, &mut st, now + 180, now + 180).unwrap().is_empty());
        arm(&app);
        let down = run_sweep(&app, &mut st, now + 210, now + 210).unwrap();
        assert_eq!(down.len(), 1);
        assert_eq!(down[0].event, "offline");
        assert!(run_sweep(&app, &mut st, now + 240, now + 240).unwrap().is_empty());

        online(&app, a);
        let back = run_sweep(&app, &mut st, now + 900, now + 900).unwrap();
        assert_eq!(back[0].event, "online");

        // Flapping requires FLAP_GRACE_SECS
        app.agents_mut().remove(&a);
        assert!(run_sweep(&app, &mut st, now + 1_200, now + 1_200).unwrap().is_empty());
        assert!(run_sweep(&app, &mut st, now + 1_800, now + 1_800).unwrap().is_empty());
        assert_eq!(
            run_sweep(&app, &mut st, now + 1_200 + FLAP_GRACE_SECS, now + 1_200 + FLAP_GRACE_SECS)
                .unwrap()[0]
                .event,
            "offline"
        );

        // Traffic step alerting
        let gb = 1i64 << 30;
        app.db.update_node(a, &NodePatch { traffic_limit: Some(100 * gb), ..Default::default() }).unwrap();
        app.db.set_traffic(a, &TrafficPatch { month_rx: Some(85 * gb), month_tx: Some(0), ..Default::default() }).unwrap();
        app.db.set(TRAFFIC_ALERTED, "{}").unwrap();
        let t_notes = run_sweep(&app, &mut st, now + 5_000, now + 5_000).unwrap();
        assert!(t_notes.iter().any(|n| n.event == "traffic"));

        // Expiry digest
        let at9 = Local.with_ymd_and_hms(2026, 9, 15, 9, 0, 0).unwrap();
        app.db.set_expiry(a, "2026-09-18").unwrap();
        let exp = expiry_digest(&app, at9).unwrap().unwrap();
        assert_eq!(exp.event, "expiry");
        assert!(expiry_digest(&app, at9).unwrap().is_none());
    }

    #[test]
    fn hysteresis_hardware_service_oom_routing_and_digest() {
        let app = test_app();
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
            })
            .unwrap();
        app.db.set("notify_cpu", "80").unwrap();
        app.db.set("notify_container", "on").unwrap();
        app.db.set("notify_cert", "14").unwrap();

        let now = 1_800_000_000;
        let id = mk_node(&app, "sg-1", true, now);
        app.db
            .update_node(id, &NodePatch { group: Some("APAC".into()), price: Some(12.0), ..Default::default() })
            .unwrap();
        online(&app, id);

        let task = app
            .db
            .save_ping_task(&PingTask {
                name: "https".into(),
                target: "https://example.com".into(),
                interval: 60,
                kind: "http".into(),
                nodes: vec![id],
                ..Default::default()
            })
            .unwrap();
        app.db.update_ping_task_meta(id, task, Some(200), Some(5), None).unwrap();

        let put_rep = |cpu: f64, oom: u64, ok: bool| {
            let rep: Report = serde_json::from_value(json!({
                "boot_id": "b1",
                "cpu": cpu,
                "oom_kills": oom,
                "containers": [{"name": "app", "image": "x", "state": "dead", "status": "Dead"}],
                "services": [{"name": "nginx", "kind": "systemd", "target": "systemd:nginx", "ok": ok, "detail": ""}]
            }))
            .unwrap();
            app.agents_mut().get_mut(&id).unwrap().publish_report(rep);
        };

        let mut st = WatchState::default();
        put_rep(85.0, 1, false);
        let n1 = run_sweep(&app, &mut st, now, 0).unwrap();
        assert!(n1.iter().any(|n| n.event == "container"));
        assert!(n1.iter().any(|n| n.event == "service"));
        assert!(n1.iter().any(|n| n.event == "cert"));
        let ch = app.db.notify_channel(ch_id).unwrap().unwrap();
        assert!(channel_matches(&ch, n1.iter().find(|n| n.event == "container").unwrap()));

        put_rep(86.0, 3, false);
        let n2 = run_sweep(&app, &mut st, now + 30, 30).unwrap();
        assert_eq!(n2.iter().map(|n| n.event).collect::<Vec<_>>(), ["oom"]);

        put_rep(87.0, 3, true);
        let n3 = run_sweep(&app, &mut st, now + 60, 60).unwrap();
        assert!(n3.iter().any(|n| n.event == "cpu"));
        assert!(n3.iter().any(|n| n.event == "service" && n.title.contains("已恢复")));

        // Inside deadband (77 >= 75) stays alerting; below deadband (74 < 75) recovers
        put_rep(77.0, 3, true);
        assert!(run_sweep(&app, &mut st, now + 90, 90).unwrap().is_empty());
        put_rep(74.0, 3, true);
        let n4 = run_sweep(&app, &mut st, now + 120, 120).unwrap();
        assert_eq!(n4.iter().map(|n| n.event).collect::<Vec<_>>(), ["cpu_ok"]);

        // Fleet digest
        app.db.set("digest_schedule", "daily").unwrap();
        app.db.set("digest_hour", "8").unwrap();
        let d = fleet_digest(&app, Local.with_ymd_and_hms(2026, 12, 1, 8, 0, 0).unwrap()).unwrap().unwrap();
        assert!(d.message.contains("USD 12.00"));
    }

    #[test]
    fn gauge_order_and_service_recovery_survive_suppressed_realerts() {
        let app = test_app();
        arm(&app);
        let now = 1_850_000_000;
        let id = mk_node(&app, "fixture", true, now);
        online(&app, id);
        app.db.set("notify_mem", "80").unwrap();
        app.db.set("notify_disk", "80").unwrap();
        let mut watch = WatchState::default();
        let mut sweep = |dt: i64, used: u64, ok: bool| {
            let report = serde_json::from_value(json!({
                "mem_used": used, "mem_total": 100, "disk_used": used, "disk_total": 100,
                "disks": [{"fs": "ext4", "mount": "/data", "used": used, "total": 100}],
                "services": [{"name": "db", "ok": ok}]
            })).unwrap();
            app.agents_mut().get_mut(&id).unwrap().publish_report(report);
            run_sweep(&app, &mut watch, now + dt, dt).unwrap()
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

    #[tokio::test(start_paused = true)]
    async fn sweep_clock_counts_stalls_as_single_tick() {
        let mut clk = SweepClock::new();
        assert_eq!(clk.tick().await, 0);
        assert_eq!(clk.tick().await, 30);
        tokio::time::advance(Duration::from_secs(200)).await;
        let resumed = tokio::time::Instant::now();
        assert_eq!(clk.tick().await, 60);
        assert_eq!(resumed.elapsed(), SWEEP_PERIOD);
    }
}
