//! Ping / HTTP / ICMP probe task management and per-node assignment handlers.

use std::collections::HashSet;
use std::net::IpAddr;

use axum::extract::rejection::JsonRejection;
use axum::extract::{Path, State};
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde::Deserialize;
use serde_json::json;

use super::guard::{bad, fail, no_such_node, Admin, ViewerUser};
use super::live_ws::MAX_FRAME;
use super::nodes::{Order, MAX_NAME_CHARS};
use super::views::invalidate_snapshot;
use crate::agent_ws;
use crate::db::{Db, PingTask};
use crate::Shared;

pub(crate) const MAX_TARGET_BYTES: usize = 260;
const _: () = assert!(Db::MAX_PROBES_PER_NODE as usize * (2 * MAX_TARGET_BYTES + 64) <= MAX_FRAME);

pub(crate) fn is_tcp_target(target: &str) -> bool {
    let pair = if let Some(rest) = target.strip_prefix('[') {
        rest.split_once("]:")
    } else {
        target.rsplit_once(':').filter(|(h, _)| !h.contains(':'))
    };
    let Some((host, port)) = pair else {
        return false;
    };
    !host.is_empty() && port.parse::<u16>().is_ok_and(|p| p > 0)
}

fn is_http_target(target: &str) -> bool {
    let Ok(parsed) = reqwest::Url::parse(target) else {
        return false;
    };
    matches!(parsed.scheme(), "http" | "https")
        && parsed.host_str().is_some_and(|h| !h.is_empty())
        && parsed.username().is_empty()
        && parsed.password().is_none()
}

fn clean_icmp_host(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    let host = if let Some(rest) = trimmed.strip_prefix('[') {
        if let Some((v6, port)) = rest.split_once("]:") {
            if !port.parse::<u16>().is_ok_and(|p| p > 0) {
                return None;
            }
            v6
        } else {
            rest.strip_suffix(']')?
        }
    } else if let Some((h, port)) = trimmed.rsplit_once(':') {
        if !h.contains(':') {
            if !port.parse::<u16>().is_ok_and(|p| p > 0) {
                return None;
            }
            h
        } else {
            trimmed
        }
    } else {
        trimmed
    };

    if let Ok(ip) = host.parse::<IpAddr>() {
        let canon = ip.to_canonical();
        return if agent_ws::public(canon) { Some(canon.to_string()) } else { None };
    }

    let domain = host.strip_suffix('.').unwrap_or(host).to_ascii_lowercase();
    let disallowed = domain.is_empty()
        || domain.len() > 253
        || !domain.contains('.')
        || domain == "localhost"
        || domain.ends_with(".localhost")
        || domain.ends_with(".local")
        || domain.ends_with(".internal");
    if disallowed {
        return None;
    }
    let labels: Vec<&str> = domain.split('.').collect();
    if labels.iter().any(|lbl| {
        lbl.is_empty()
            || lbl.len() > 63
            || lbl.starts_with('-')
            || lbl.ends_with('-')
            || !lbl.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
    }) {
        return None;
    }
    if labels.last().is_some_and(|tld| tld.bytes().all(|b| b.is_ascii_digit())) {
        return None;
    }
    Some(domain)
}

pub(crate) fn valid_probe_target(kind: &str, target: &str) -> bool {
    if target.is_empty() || target.len() > MAX_TARGET_BYTES || target.chars().any(char::is_control) {
        return false;
    }
    match kind {
        "http" => is_http_target(target),
        "icmp" => clean_icmp_host(target).is_some(),
        "tcp" => is_tcp_target(target),
        _ => false,
    }
}

pub async fn ping_tasks_view(viewer: ViewerUser, State(app): State<Shared>) -> Response {
    let mut tasks = match app.db.ping_tasks() {
        Ok(rows) => rows,
        Err(err) => return fail(err),
    };
    if viewer.0.role != "admin" {
        let nodes = match app.db.nodes() {
            Ok(list) => list,
            Err(err) => return fail(err),
        };
        let permitted: HashSet<i64> = nodes
            .iter()
            .filter(|n| viewer.0.allows_group(&n.group))
            .map(|n| n.id)
            .collect();
        tasks.retain_mut(|task| {
            let before = task.nodes.len();
            task.nodes.retain(|nid| permitted.contains(nid));
            if task.nodes.len() != before {
                task.last_status = None;
                task.last_cert_days = None;
                task.last_jitter = None;
            }
            !task.nodes.is_empty()
        });
    }
    Json(json!({ "tasks": tasks })).into_response()
}

pub async fn reorder_ping_tasks(Admin(app): Admin, Json(order): Json<Order>) -> Response {
    match app.db.reorder_ping_tasks(&order.ids) {
        Ok(()) => Json(json!({ "ok": true })).into_response(),
        Err(err) => fail(err),
    }
}

pub async fn save_ping_task(Admin(app): Admin, Json(mut task): Json<PingTask>) -> Response {
    task.name = task.name.trim().to_owned();
    task.target = task.target.trim().to_owned();
    task.chain = task.chain.trim().to_owned();
    task.kind = task.kind.trim().to_ascii_lowercase();
    if task.kind.is_empty() {
        task.kind = "tcp".to_owned();
    }
    if !matches!(task.kind.as_str(), "tcp" | "http" | "icmp") {
        return bad("探测类型只能是 tcp、http 或 icmp");
    }
    if task.name.is_empty() || task.target.is_empty() {
        return bad("请填写名称和目标");
    }
    if task.name.chars().count() > MAX_NAME_CHARS {
        return bad("名称最多 64 个字");
    }
    if task.chain.chars().count() > 200 || task.chain.chars().any(char::is_control) {
        return bad("链路说明最多 200 个字，不能含控制字符");
    }
    if task.target.len() > MAX_TARGET_BYTES {
        return bad(&format!("目标太长，最多 {MAX_TARGET_BYTES} 字节（一个汉字占 3 字节）"));
    }
    if task.target.chars().any(char::is_control) {
        return bad("目标里有不可见的字符，删掉重新输入");
    }

    match task.kind.as_str() {
        "http" => {
            if !is_http_target(&task.target) {
                return bad("HTTP 探测目标要写成完整的 http:// 或 https:// 地址");
            }
            if task.expect_code != 0 && !(100..=599).contains(&task.expect_code) {
                return bad("期望状态码要填 0（默认 2xx/3xx）或 100 到 599 之间的整数");
            }
            if task.expect_keyword.chars().count() > 128 || task.expect_keyword.chars().any(char::is_control) {
                return bad("响应关键字最多 128 个字，不能含控制字符");
            }
        }
        "icmp" => {
            let Some(host) = clean_icmp_host(&task.target) else {
                return bad("ICMP 探测目标必须是合法的公网 IP 或域名（若带端口会自动剥离）");
            };
            task.target = host;
            task.expect_code = 0;
            task.expect_keyword.clear();
        }
        _ => {
            if !is_tcp_target(&task.target) {
                return bad("目标要写成「主机:端口」，例如 1.1.1.1:443 或 [2606:4700:4700::1111]:443");
            }
            task.expect_code = 0;
            task.expect_keyword.clear();
        }
    }

    if !(Db::MIN_PROBE_INTERVAL..=3_600).contains(&task.interval) {
        return bad(&format!("间隔要在 {} 到 3600 秒之间", Db::MIN_PROBE_INTERVAL));
    }

    match app.db.save_ping_task(&task) {
        Ok(id) => {
            agent_ws::push_ping_tasks(&app, None);
            Json(json!({ "id": id })).into_response()
        }
        Err(err) => fail(err),
    }
}

pub async fn update_ping_task(
    admin: Admin,
    Path(id): Path<i64>,
    Json(mut task): Json<PingTask>,
) -> Response {
    task.id = id;
    save_ping_task(admin, Json(task)).await
}

#[derive(Deserialize)]
pub struct NodeProbes {
    tasks: Vec<i64>,
    base: Vec<i64>,
}

pub async fn reprobe_node(Admin(app): Admin, Path(id): Path<i64>) -> Response {
    match app.db.node(id) {
        Ok(Some(_)) => {}
        Ok(None) => return no_such_node(),
        Err(err) => return fail(err),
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
    body: Result<Json<NodeProbes>, JsonRejection>,
) -> Response {
    let Ok(Json(probes)) = body else {
        return bad("监控列表格式不对");
    };
    match app.db.set_node_ping_tasks(id, &probes.tasks, &probes.base) {
        Ok(true) => {
            agent_ws::push_ping_tasks(&app, Some(id));
            Json(json!({ "ok": true })).into_response()
        }
        Ok(false) => no_such_node(),
        Err(err) => fail(err),
    }
}

pub async fn delete_ping_task(Admin(app): Admin, Path(id): Path<i64>) -> Response {
    let hub = app.clone();
    let res = tokio::task::spawn_blocking(move || hub.db.delete_ping_task(id)).await;
    match res.map_err(anyhow::Error::from).and_then(|r| r) {
        Ok(()) => {
            agent_ws::push_ping_tasks(&app, None);
            Json(json!({ "ok": true })).into_response()
        }
        Err(err) => fail(err),
    }
}
