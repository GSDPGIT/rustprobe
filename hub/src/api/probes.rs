//! Ping / HTTP / ICMP probe task management and per-node assignment handlers.

use crate::api::endpoint::*;
use std::net::IpAddr;

use super::reply;
use super::guard::{bad, no_such_node, Admin, ViewerUser};
use super::live_ws::MAX_FRAME;
use super::nodes::{node_change, trim, Order, MAX_NAME_CHARS};
use super::views::invalidate_snapshot;
use crate::agent_ws;
use crate::db::{Db, PingTask};

pub(crate) const MAX_TARGET_BYTES: usize = 260;
const _: () = assert!(Db::MAX_PROBES_PER_NODE as usize * (2 * MAX_TARGET_BYTES + 64) <= MAX_FRAME);

// Split the optional port once. A bare IPv6 literal belongs to the host;
// brackets are required to attach a port to it. Both validation paths use
// the same nonzero port rule, but only TCP requires a port.
fn endpoint(raw: &str) -> Option<(&str, Option<u16>)> {
    let split = match raw.strip_prefix('[') {
        Some(inner) => match inner.split_once("]:") {
            Some(pair) => Some(pair),
            None => return Some((inner.strip_suffix(']')?, None)),
        },
        None => raw.rsplit_once(':').filter(|(host, _)| !host.contains(':')),
    };
    match split {
        Some((host, port)) => Some((host, Some(port.parse().ok().filter(|&n| n != 0)?))),
        None => Some((raw, None)),
    }
}

pub(crate) fn is_tcp_target(target: &str) -> bool {
    endpoint(target).is_some_and(|(host, port)| !host.is_empty() && port.is_some())
}

fn is_http_target(target: &str) -> bool {
    reqwest::Url::parse(target).is_ok_and(|url| {
        matches!(url.scheme(), "http" | "https")
            && url.host_str().is_some_and(|host| !host.is_empty())
            && url.username().is_empty()
            && url.password().is_none()
    })
}

fn clean_icmp_host(raw: &str) -> Option<String> {
    let (host, _) = endpoint(raw.trim())?;
    if let Ok(ip) = host.parse::<IpAddr>() {
        let address = ip.to_canonical();
        return agent_ws::public(address).then(|| address.to_string());
    }
    let domain = host.strip_suffix('.').unwrap_or(host).to_ascii_lowercase();
    let (_, suffix) = domain.rsplit_once('.')?;
    let valid_label = |word: &str| {
        (1..=63).contains(&word.len())
            && !word.starts_with('-')
            && !word.ends_with('-')
            && word.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
    };
    let valid = domain.len() <= 253
        && !matches!(suffix, "localhost" | "local" | "internal")
        && !suffix.bytes().all(|b| b.is_ascii_digit())
        && domain.split('.').all(valid_label);
    valid.then_some(domain)
}

// GitOps validates without rewriting the submitted address. Only the editor
// stores the canonical ICMP host and clears non-HTTP response assertions.
fn checked_target(kind: &str, raw: &str) -> Result<Option<String>, &'static str> {
    match kind {
        "icmp" => clean_icmp_host(raw).map(Some)
            .ok_or("ICMP 探测目标必须是合法的公网 IP 或域名（若带端口会自动剥离）"),
        "http" if !is_http_target(raw) => Err("HTTP 探测目标要写成完整的 http:// 或 https:// 地址"),
        "tcp" if !is_tcp_target(raw) => Err("目标要写成「主机:端口」，例如 1.1.1.1:443 或 [2606:4700:4700::1111]:443"),
        "http" | "tcp" => Ok(None),
        _ => Err("探测类型只能是 tcp、http 或 icmp"),
    }
}

pub(crate) fn valid_probe_target(kind: &str, target: &str) -> bool {
    (1..=MAX_TARGET_BYTES).contains(&target.len())
        && !target.chars().any(char::is_control)
        && checked_target(kind, target).is_ok()
}

pub async fn ping_tasks_view(viewer: ViewerUser, State(app): State<Shared>) -> Response {
    let visible = app.db.ping_tasks().and_then(|mut tasks| {
        if viewer.0.role != "admin" {
            let permitted = app.db.visible_node_ids(&viewer.0)?;
            tasks.retain_mut(|task| {
                let before = task.nodes.len();
                task.nodes.retain(|id| permitted.contains(id));
                if task.nodes.len() != before {
                    task.last_status = None;
                    task.last_cert_days = None;
                    task.last_jitter = None;
                }
                !task.nodes.is_empty()
            });
        }
        Ok(tasks)
    });
    reply::field("tasks", visible)
}

pub async fn reorder_ping_tasks(Admin(app): Admin, Json(order): Json<Order>) -> Response {
    reply::acknowledge(app.db.reorder_ping_tasks(&order.ids))
}

impl PingTask {
    fn prepare_editor(&mut self) -> Result<(), String> {
        for value in [&mut self.name, &mut self.target, &mut self.kind, &mut self.chain] {
            trim(value);
        }
        self.kind.make_ascii_lowercase();
        if self.kind.is_empty() {
            self.kind.push_str("tcp");
        }
        let invalid = |s: &str, limit| s.chars().nth(limit).is_some() || s.chars().any(char::is_control);
        let target = self.target.as_str();
        let kind = self.kind.as_str();
        if !matches!(kind, "tcp" | "http" | "icmp") {
            return Err("探测类型只能是 tcp、http 或 icmp".into());
        }
        if self.name.is_empty() || target.is_empty() {
            return Err("请填写名称和目标".into());
        }
        if self.name.chars().nth(MAX_NAME_CHARS).is_some() {
            return Err("名称最多 64 个字".into());
        }
        if invalid(&self.chain, 200) {
            return Err("链路说明最多 200 个字，不能含控制字符".into());
        }
        if target.len() > MAX_TARGET_BYTES {
            return Err(format!("目标太长，最多 {MAX_TARGET_BYTES} 字节（一个汉字占 3 字节）"));
        }
        if target.chars().any(char::is_control) {
            return Err("目标里有不可见的字符，删掉重新输入".into());
        }
        if let Some(canonical) = checked_target(kind, target)? {
            self.target = canonical;
        }
        match kind {
            "http" if !matches!(self.expect_code, 0 | 100..=599) => {
                return Err("期望状态码要填 0（默认 2xx/3xx）或 100 到 599 之间的整数".into());
            }
            "http" if invalid(&self.expect_keyword, 128) => {
                return Err("响应关键字最多 128 个字，不能含控制字符".into());
            }
            "http" => {}
            _ => {
                self.expect_code = 0;
                self.expect_keyword.clear();
            }
        }
        (Db::MIN_PROBE_INTERVAL..=3_600).contains(&self.interval)
            .then_some(())
            .ok_or_else(|| format!("间隔要在 {} 到 3600 秒之间", Db::MIN_PROBE_INTERVAL))
    }
}

fn persist_task(app: &Shared, mut task: PingTask) -> Response {
    if let Err(reason) = task.prepare_editor() {
        return bad(&reason);
    }
    let saved = app.db.save_ping_task(&task);
    reply::field("id", saved.inspect(|_| agent_ws::push_ping_tasks(app, None)))
}

pub async fn save_ping_task(Admin(app): Admin, Json(task): Json<PingTask>) -> Response {
    persist_task(&app, task)
}

pub async fn update_ping_task(
    Admin(app): Admin,
    Path(id): Path<i64>,
    Json(mut task): Json<PingTask>,
) -> Response {
    task.id = id;
    persist_task(&app, task)
}

#[derive(Deserialize)]
pub struct NodeProbes {
    tasks: Vec<i64>,
    base: Vec<i64>,
}

pub async fn reprobe_node(Admin(app): Admin, Path(id): Path<i64>) -> Response {
    if let Some(error) = super::nodes::node_lookup_error(&app, id, no_such_node) {
        return error;
    }
    let agent_notified = agent_ws::push_reprobe(&app, &[id]) > 0;
    let rir = agent_ws::refresh_node_rir_country(&app, id).await;
    invalidate_snapshot(&app);
    Json(json!({
        "ok": true,
        "ip_rir_country": rir.unwrap_or_default(),
        "agent_notified": agent_notified,
    }))
    .into_response()
}

pub async fn set_node_ping_tasks(
    Admin(app): Admin,
    Path(id): Path<i64>,
    body: super::BodyResult<NodeProbes>,
) -> Response {
    let Ok(Json(probes)) = body else {
        return bad("监控列表格式不对");
    };
    node_change(app.db.set_node_ping_tasks(id, &probes.tasks, &probes.base), || {
        agent_ws::push_ping_tasks(&app, Some(id));
        reply::ok()
    })
}

pub async fn delete_ping_task(Admin(app): Admin, Path(id): Path<i64>) -> Response {
    let result = app.db_task(move |db| db.delete_ping_task(id)).await;
    reply::acknowledge(result.inspect(|_| {
        agent_ws::push_ping_tasks(&app, None);
    }))
}
