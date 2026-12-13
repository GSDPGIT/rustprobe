//! Dynamic SVG badges, scoped API keys, Prometheus export, fleet/widget APIs, and signed remote ops.

use std::time::Duration;

use axum::extract::rejection::JsonRejection;
use axum::extract::{Path, Query, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use base64::Engine;
use chrono::Utc;
use ring::signature::{UnparsedPublicKey, ED25519};
use serde::Deserialize;
use serde_json::{json, Value};

use super::guard::{
    answer, bad, decode_b64_flexible, decode_ed25519_pubkey, decode_ed25519_sig, fail, is_foreign_origin,
    json_answer, no_such_node, with_public_cors, Admin,
};
use super::status::deser_string_or_csv;
use super::views::{build_node_view, cached_sla, with_visible_nodes};
use crate::agent_ws;
use crate::auth::authed;
use crate::db::{self, Traffic};
use crate::{App, Shared};

// ---- SVG Status Badges ----

#[derive(Deserialize, Default)]
pub struct BadgeQuery {
    pub(crate) theme: Option<String>,
    pub(crate) label: Option<String>,
}

fn escape_svg(input: &str) -> String {
    let mut out = String::with_capacity(input.len() + 8);
    for ch in input.chars().filter(|c| !c.is_control()) {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            other => out.push(other),
        }
    }
    out
}

fn measure_svg_px(text: &str) -> u32 {
    let width: f64 = text
        .chars()
        .filter(|c| !c.is_control())
        .map(|c| if c.is_ascii() { 6.7 } else { 12.2 })
        .sum();
    width.ceil() as u32
}

fn compact_rate(bps: f64) -> String {
    let v = if bps.is_finite() && bps > 0.0 { bps } else { 0.0 };
    if v >= 1_073_741_824.0 {
        format!("{:.1}G/s", v / 1_073_741_824.0)
    } else if v >= 1_048_576.0 {
        format!("{:.1}M/s", v / 1_048_576.0)
    } else if v >= 1_024.0 {
        format!("{:.0}K/s", v / 1_024.0)
    } else {
        format!("{:.0}B/s", v)
    }
}

fn build_badge_svg(raw_label: &str, status_text: &str, dot_hex: &str, is_light: bool) -> String {
    let clipped: String = raw_label.trim().chars().take(36).collect();
    let label = if clipped.is_empty() { "RustProbe" } else { clipped.as_str() };
    let left_w = measure_svg_px(label).saturating_add(24).max(56);
    let right_w = measure_svg_px(status_text).saturating_add(34).max(80);
    let total_w = left_w + right_w;

    let (grad_a, grad_b, right_bg, stroke, fg_main, fg_sub) = if is_light {
        ("#ffffff", "#f8fafc", "#f1f5f9", "#cbd5e1", "#0f172a", "#334155")
    } else {
        ("#0f172a", "#1e293b", "#111827", "#334155", "#f8fafc", "#cbd5e1")
    };

    let lbl_esc = escape_svg(label);
    let st_esc = escape_svg(status_text);
    let dot_cx = left_w + 13;
    let st_x = left_w + 23;
    let rect_w = total_w - 1;

    format!(
        r##"<svg xmlns="http://www.w3.org/2000/svg" width="{total_w}" height="28" viewBox="0 0 {total_w} 28" role="img" aria-label="{lbl_esc}: {st_esc}"><defs><linearGradient id="bg" x1="0" y1="0" x2="1" y2="1"><stop offset="0%" stop-color="{grad_a}"/><stop offset="100%" stop-color="{grad_b}"/></linearGradient><clipPath id="r"><rect width="{total_w}" height="28" rx="7"/></clipPath></defs><g clip-path="url(#r)"><rect width="{left_w}" height="28" fill="url(#bg)"/><rect x="{left_w}" width="{right_w}" height="28" fill="{right_bg}"/><line x1="{left_w}" y1="0" x2="{left_w}" y2="28" stroke="{stroke}" stroke-width="1"/></g><rect x="0.5" y="0.5" width="{rect_w}" height="27" rx="6.5" fill="none" stroke="{stroke}"/><g font-family="-apple-system,BlinkMacSystemFont,'Segoe UI',Roboto,Helvetica,Arial,sans-serif" font-size="11.5" font-weight="600"><text x="12" y="18" fill="{fg_sub}">{lbl_esc}</text><circle cx="{dot_cx}" cy="14" r="4" fill="{dot_hex}"/><text x="{st_x}" y="18" fill="{fg_main}">{st_esc}</text></g></svg>"##
    )
}

fn wrap_svg(svg: String) -> Response {
    with_public_cors((
        [
            (header::CONTENT_TYPE, "image/svg+xml; charset=utf-8"),
            (header::CACHE_CONTROL, "public, max-age=15"),
            (
                header::CONTENT_SECURITY_POLICY,
                "default-src 'none'; style-src 'unsafe-inline'; sandbox",
            ),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
        ],
        svg,
    ))
}

pub async fn badge_summary(State(app): State<Shared>, Query(query): Query<BadgeQuery>) -> Response {
    if !app.public_page() {
        return with_public_cors(answer(StatusCode::NOT_FOUND, "请求的内容不存在"));
    }
    let is_light = query.theme.as_deref().is_some_and(|t| t.eq_ignore_ascii_case("light"));
    let fallback_name = app
        .db
        .get("site_name")
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| "RustProbe".to_owned());
    let label = query
        .label
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or(&fallback_name);

    let rendered = with_visible_nodes(&app, false, |views| {
        let total = views.len();
        let mut online = 0_usize;
        let mut sla_acc = 0.0_f64;
        let mut sla_n = 0_usize;
        let mut rx_bps = 0.0_f64;
        let mut tx_bps = 0.0_f64;

        for view in views {
            if view.online {
                online += 1;
            }
            if let Some(pct) = view.sla_30d {
                sla_acc += pct;
                sla_n += 1;
            }
            if let Some(mv) = &view.metrics {
                if let Some(rx) = mv.report.figure("net_rx").and_then(serde_json::Number::as_f64) {
                    rx_bps += rx;
                }
                if let Some(tx) = mv.report.figure("net_tx").and_then(serde_json::Number::as_f64) {
                    tx_bps += tx;
                }
            }
        }

        let sla_label = if sla_n > 0 {
            format!("SLA {:.2}%", sla_acc / sla_n as f64)
        } else {
            "SLA --".to_owned()
        };
        let status = format!(
            "在线 {online}/{total} · {sla_label} · ↓{} ↑{}",
            compact_rate(rx_bps),
            compact_rate(tx_bps),
        );
        let dot = if total == 0 {
            "#94a3b8"
        } else if online == total {
            "#10b981"
        } else if online > 0 {
            "#f59e0b"
        } else {
            "#ef4444"
        };
        build_badge_svg(label, &status, dot, is_light)
    });

    match rendered {
        Ok(svg) => wrap_svg(svg),
        Err(err) => with_public_cors(fail(err)),
    }
}

pub async fn badge_node(
    State(app): State<Shared>,
    Path(tail): Path<String>,
    Query(query): Query<BadgeQuery>,
) -> Response {
    if !app.public_page() {
        return with_public_cors(answer(StatusCode::NOT_FOUND, "请求的内容不存在"));
    }
    let Some(id) = tail.strip_suffix(".svg").and_then(|s| s.parse::<i64>().ok()) else {
        return with_public_cors(answer(StatusCode::NOT_FOUND, "请求的内容不存在"));
    };
    let node = match app.db.node(id) {
        Ok(Some(row)) if row.public => row,
        Ok(_) => return with_public_cors(answer(StatusCode::NOT_FOUND, "请求的内容不存在")),
        Err(err) => return with_public_cors(fail(err)),
    };

    let is_light = query.theme.as_deref().is_some_and(|t| t.eq_ignore_ascii_case("light"));
    let now = Utc::now();
    let hub_zone = app.db.hub_zone();
    let sla_val = cached_sla(&app, now, &hub_zone).get(&id).and_then(|s| s.0);
    let cc = if node.country_pin.is_empty() { &node.country } else { &node.country_pin };
    let default_lbl = if cc.is_empty() {
        node.name.clone()
    } else {
        format!("[{cc}] {}", node.name)
    };
    let label = query
        .label
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or(&default_lbl);

    let (online, cpu, mem) = {
        let agents = app.agents.read().unwrap_or_else(|e| e.into_inner());
        match agents.get(&id) {
            Some(agent) => {
                let cpu_pct = agent
                    .metrics
                    .as_ref()
                    .and_then(|r| r.figure("cpu"))
                    .and_then(serde_json::Number::as_f64);
                let mem_pct = agent.metrics.as_ref().and_then(|r| {
                    let used = r.figure("mem_used")?.as_f64()?;
                    let total = r
                        .figure("mem_total")
                        .and_then(serde_json::Number::as_f64)
                        .or(if node.mem_total > 0 { Some(node.mem_total as f64) } else { None })?;
                    if total > 0.0 { Some(used * 100.0 / total) } else { None }
                });
                (true, cpu_pct, mem_pct)
            }
            None => (false, None, None),
        }
    };

    let muted = node.mute_until > now.timestamp();
    let sla_tail = sla_val.map(|v| format!(" · SLA {v:.1}%")).unwrap_or_default();
    let (dot, status) = if muted {
        let mut txt = "维护中".to_owned();
        if online {
            if let Some(c) = cpu {
                txt.push_str(&format!(" · CPU {c:.0}%"));
            }
        }
        txt.push_str(&sla_tail);
        ("#06b6d4", txt)
    } else if online {
        let mut txt = "在线".to_owned();
        if let Some(c) = cpu {
            txt.push_str(&format!(" · CPU {c:.0}%"));
        }
        if let Some(m) = mem {
            txt.push_str(&format!(" · 内存 {m:.0}%"));
        }
        txt.push_str(&sla_tail);
        ("#10b981", txt)
    } else {
        ("#ef4444", format!("离线{sla_tail}"))
    };

    wrap_svg(build_badge_svg(label, &status, dot, is_light))
}

// ---- Scoped API Keys, Prometheus, Fleet & Widget APIs ----

fn has_scope_access(app: &App, headers: &HeaderMap, scope: &str) -> bool {
    if !is_foreign_origin(headers) && authed(app, headers) {
        return true;
    }
    let Some(token) = agent_ws::bearer(headers) else {
        return false;
    };
    app.db.verify_api_key(token, scope).unwrap_or(false)
}

#[derive(Deserialize)]
pub struct CreateApiKeyBody {
    name: String,
    #[serde(default, deserialize_with = "deser_string_or_csv")]
    scopes: String,
}

pub async fn list_api_keys(Admin(app): Admin) -> Response {
    match app.db.api_keys() {
        Ok(keys) => Json(json!({ "keys": keys })).into_response(),
        Err(err) => fail(err),
    }
}

pub async fn create_api_key(
    Admin(app): Admin,
    body: Result<Json<CreateApiKeyBody>, JsonRejection>,
) -> Response {
    let Ok(Json(raw)) = body else {
        return bad("API Key 参数格式不对");
    };
    let name = raw.name.trim();
    if name.is_empty() || name.chars().count() > 64 || name.chars().any(char::is_control) {
        return bad("API Key 名称不能为空，最多 64 个字，不能含控制字符");
    }
    let mut scopes = Vec::new();
    for item in raw.scopes.split(',').map(str::trim).filter(|s| !s.is_empty()) {
        let lower = item.to_ascii_lowercase();
        if !matches!(lower.as_str(), "metrics" | "read" | "widget") {
            return bad("API Key 权限范围只能包含 metrics、read 和 widget");
        }
        if !scopes.contains(&lower) {
            scopes.push(lower);
        }
    }
    if scopes.is_empty() {
        scopes.push("metrics".to_owned());
        scopes.push("read".to_owned());
    }
    match app.db.create_api_key(name, &scopes.join(",")) {
        Ok(created) => Json(created).into_response(),
        Err(err) => fail(err),
    }
}

pub async fn delete_api_key(Admin(app): Admin, Path(id): Path<i64>) -> Response {
    crate::api::changed(app.db.delete_api_key(id), Some("API Key 不存在"))
}

fn escape_prom_label(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len() + 4);
    for ch in raw.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            c if c.is_control() => {}
            other => out.push(other),
        }
    }
    out
}

const PROM_HEADERS: &[(&str, &str, &str)] = &[
    ("rustprobe_node_online", "Whether the node is currently connected (1 = online, 0 = offline).", "gauge"),
    ("rustprobe_node_cpu_percent", "Current CPU usage percent.", "gauge"),
    ("rustprobe_node_memory_used_bytes", "Current memory used in bytes.", "gauge"),
    ("rustprobe_node_memory_total_bytes", "Total memory capacity in bytes.", "gauge"),
    ("rustprobe_node_disk_used_bytes", "Current disk used in bytes.", "gauge"),
    ("rustprobe_node_disk_total_bytes", "Total disk capacity in bytes.", "gauge"),
    ("rustprobe_node_network_rx_bytes_per_sec", "Current inbound network rate in bytes/sec.", "gauge"),
    ("rustprobe_node_network_tx_bytes_per_sec", "Current outbound network rate in bytes/sec.", "gauge"),
    ("rustprobe_node_traffic_month_used_bytes", "Current billing period metered traffic in bytes.", "gauge"),
    ("rustprobe_node_traffic_limit_bytes", "Configured billing period traffic cap in bytes.", "gauge"),
    ("rustprobe_node_temperature_celsius", "Current hardware temperature in Celsius.", "gauge"),
    ("rustprobe_node_oom_kills_total", "Cumulative kernel/cgroup OOM kills since boot.", "counter"),
    ("rustprobe_node_sla_30d_percent", "Rolling 30-day availability percentage.", "gauge"),
    ("rustprobe_node_service_up", "Watched service/process/port status (1 = healthy, 0 = down).", "gauge"),
    ("rustprobe_domain_watch_up", "Watched HTTPS/TLS endpoint health (1 = healthy, 0 = degraded).", "gauge"),
    ("rustprobe_domain_cert_days_remaining", "Remaining TLS certificate validity in days.", "gauge"),
];

pub async fn prometheus_metrics(State(app): State<Shared>, headers: HeaderMap) -> Response {
    if !has_scope_access(&app, &headers, "metrics") {
        return answer(StatusCode::UNAUTHORIZED, "需要有效的 API Key (metrics) 或管理员登录");
    }
    let nodes = match app.db.nodes() {
        Ok(list) => list,
        Err(err) => return fail(err),
    };
    let traffic_map = app.db.all_traffic();
    let now = Utc::now();
    let hub_zone = app.db.hub_zone();
    let sla_map = cached_sla(&app, now, &hub_zone);

    let mut body = String::with_capacity(nodes.len() * 512 + 1024);
    body.push_str("# HELP rustprobe_hub_info Hub version info.\n# TYPE rustprobe_hub_info gauge\n");
    body.push_str(&format!(
        "rustprobe_hub_info{{version=\"{}\"}} 1\n",
        escape_prom_label(env!("CARGO_PKG_VERSION"))
    ));
    for (name, help, kind) in PROM_HEADERS {
        body.push_str(&format!("# HELP {name} {help}\n# TYPE {name} {kind}\n"));
    }

    {
        let agents = app.agents.read().unwrap_or_else(|e| e.into_inner());
        let zero = Traffic::default();
        for node in &nodes {
            let cc = if node.country_pin.is_empty() { &node.country } else { &node.country_pin };
            let lbl = format!(
                "id=\"{}\",name=\"{}\",group=\"{}\",country=\"{}\"",
                node.id,
                escape_prom_label(&node.name),
                escape_prom_label(&node.group),
                escape_prom_label(cc),
            );
            let agent = agents.get(&node.id);
            body.push_str(&format!("rustprobe_node_online{{{lbl}}} {}\n", usize::from(agent.is_some())));

            let tr = traffic_map.get(&node.id).unwrap_or(&zero);
            body.push_str(&format!(
                "rustprobe_node_traffic_month_used_bytes{{{lbl}}} {}\n",
                tr.month_used(&node.traffic_mode)
            ));
            body.push_str(&format!(
                "rustprobe_node_traffic_limit_bytes{{{lbl}}} {}\n",
                node.traffic_limit
            ));

            let mem_cap = agent
                .and_then(|a| a.metrics.as_ref()?.figure("mem_total")?.as_i64())
                .unwrap_or(node.mem_total);
            let disk_cap = agent
                .and_then(|a| a.metrics.as_ref()?.figure("disk_total")?.as_i64())
                .unwrap_or(node.disk_total);
            body.push_str(&format!("rustprobe_node_memory_total_bytes{{{lbl}}} {mem_cap}\n"));
            body.push_str(&format!("rustprobe_node_disk_total_bytes{{{lbl}}} {disk_cap}\n"));

            if let Some((Some(pct), _)) = sla_map.get(&node.id) {
                body.push_str(&format!("rustprobe_node_sla_30d_percent{{{lbl}}} {pct:.2}\n"));
            }

            if let Some(report) = agent.and_then(|a| a.metrics.as_ref()) {
                for (field, metric) in [
                    ("cpu", "rustprobe_node_cpu_percent"),
                    ("temp", "rustprobe_node_temperature_celsius"),
                ] {
                    if let Some(v) = report.figure(field).and_then(serde_json::Number::as_f64) {
                        if v.is_finite() {
                            body.push_str(&format!("{metric}{{{lbl}}} {v}\n"));
                        }
                    }
                }
                for (field, metric) in [
                    ("mem_used", "rustprobe_node_memory_used_bytes"),
                    ("disk_used", "rustprobe_node_disk_used_bytes"),
                    ("net_rx", "rustprobe_node_network_rx_bytes_per_sec"),
                    ("net_tx", "rustprobe_node_network_tx_bytes_per_sec"),
                ] {
                    if let Some(v) = report.figure(field).and_then(serde_json::Number::as_i64) {
                        body.push_str(&format!("{metric}{{{lbl}}} {v}\n"));
                    }
                }
                if let Some(v) = report.figure("oom_kills").and_then(serde_json::Number::as_u64) {
                    body.push_str(&format!("rustprobe_node_oom_kills_total{{{lbl}}} {v}\n"));
                }
                if let Some(svcs) = report.services() {
                    for svc in svcs {
                        body.push_str(&format!(
                            "rustprobe_node_service_up{{{lbl},service=\"{}\",kind=\"{}\"}} {}\n",
                            escape_prom_label(&svc.name),
                            escape_prom_label(&svc.kind),
                            usize::from(svc.ok),
                        ));
                    }
                }
            }
        }
    }

    if let Ok(watches) = app.db.domain_watches() {
        for w in watches {
            let lbl = format!(
                "name=\"{}\",domain=\"{}\",port=\"{}\"",
                escape_prom_label(&w.name),
                escape_prom_label(&w.domain),
                w.port,
            );
            let up = usize::from(
                w.chain_ok.unwrap_or(true)
                    && w.dns_ok.unwrap_or(true)
                    && w.last_error.is_empty()
                    && w.cert_days.is_none_or(|d| d > 0),
            );
            body.push_str(&format!("rustprobe_domain_watch_up{{{lbl}}} {up}\n"));
            if let Some(days) = w.cert_days {
                body.push_str(&format!("rustprobe_domain_cert_days_remaining{{{lbl}}} {days}\n"));
            }
        }
    }

    (
        [
            (header::CONTENT_TYPE, "text/plain; version=0.0.4; charset=utf-8"),
            (header::CACHE_CONTROL, "no-store"),
        ],
        body,
    )
        .into_response()
}

pub async fn fleet_overview(State(app): State<Shared>, headers: HeaderMap) -> Response {
    if !has_scope_access(&app, &headers, "read") {
        return with_public_cors(answer(
            StatusCode::UNAUTHORIZED,
            "需要有效的 API Key (read) 或管理员登录",
        ));
    }
    let nodes = match app.db.nodes() {
        Ok(list) => list,
        Err(err) => return with_public_cors(fail(err)),
    };
    let traffic_map = app.db.all_traffic();
    let now = Utc::now();
    let now_ts = now.timestamp();
    let hub_zone = app.db.hub_zone();
    let sla_map = cached_sla(&app, now, &hub_zone);
    let incidents = app.db.public_incidents(None, now_ts).unwrap_or_default();

    let (rendered, online_count, fleet_sla_30d) = {
        let agents = app.agents.read().unwrap_or_else(|e| e.into_inner());
        let zero = Traffic::default();
        let mut out = Vec::with_capacity(nodes.len());
        let mut online = 0_usize;
        let mut sla_sum = 0.0_f64;
        let mut sla_n = 0_usize;
        for node in &nodes {
            let live = agents.get(&node.id);
            if live.is_some() {
                online += 1;
            }
            let node_sla = sla_map.get(&node.id).copied().unwrap_or((None, None));
            if let Some(pct) = node_sla.0 {
                sla_sum += pct;
                sla_n += 1;
            }
            let view = build_node_view(
                node,
                live,
                traffic_map.get(&node.id).unwrap_or(&zero),
                node_sla,
                false,
                now,
                &hub_zone,
                None,
            );
            if let Ok(val) = serde_json::to_value(&view) {
                out.push(val);
            }
        }
        let fleet_sla = if sla_n > 0 {
            Some(((sla_sum * 100.0) / sla_n as f64).round() / 100.0)
        } else {
            None
        };
        (out, online, fleet_sla)
    };

    let total = nodes.len();
    with_public_cors((
        [(header::CACHE_CONTROL, "no-store")],
        Json(json!({
            "version": env!("CARGO_PKG_VERSION"),
            "generated_at": now_ts,
            "summary": {
                "total": total,
                "online": online_count,
                "offline": total.saturating_sub(online_count),
                "fleet_sla_30d": fleet_sla_30d,
            },
            "nodes": rendered,
            "incidents": incidents,
        })),
    ))
}

pub async fn widget_overview(State(app): State<Shared>, headers: HeaderMap) -> Response {
    if !has_scope_access(&app, &headers, "widget") {
        return answer(StatusCode::UNAUTHORIZED, "需要有效的 widget API Key 或管理员登录");
    }
    let nodes = match app.db.nodes() {
        Ok(list) => list,
        Err(err) => return fail(err),
    };
    let agents = app.agents.read().unwrap_or_else(|e| e.into_inner());
    let online = nodes.iter().filter(|n| agents.contains_key(&n.id)).count();
    let sample: Vec<Value> = nodes
        .iter()
        .take(4)
        .map(|n| {
            let live = agents.get(&n.id);
            let cpu = live.and_then(|a| a.metrics.as_ref()?.figure("cpu"));
            json!({ "name": n.name, "online": live.is_some(), "metrics": { "cpu": cpu } })
        })
        .collect();
    let site_name = app
        .db
        .get("site_name")
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "RustProbe".to_owned());
    (
        [(header::CACHE_CONTROL, "no-store")],
        Json(json!({
            "site_name": site_name,
            "summary": {
                "total": nodes.len(),
                "online": online,
                "offline": nodes.len().saturating_sub(online),
            },
            "nodes": sample,
        })),
    )
        .into_response()
}

// ---- Zero-Trust Ed25519 Signed Remote Ops ----

#[derive(Deserialize)]
pub struct OpsRequest {
    payload_b64: String,
    sig_b64: String,
    pubkey_b64: String,
}

#[derive(Deserialize, Clone)]
pub struct BatchOpsItem {
    node_id: i64,
    payload_b64: String,
    sig_b64: String,
    pubkey_b64: String,
}

#[derive(Deserialize, Default)]
#[serde(default)]
pub struct BatchOpsRequest {
    items: Vec<BatchOpsItem>,
    node_ids: Vec<i64>,
    payload_b64: String,
    sig_b64: String,
    pubkey_b64: String,
}

#[derive(Deserialize)]
struct OpsPayload {
    v: u8,
    req_id: String,
    node: String,
    deployment: String,
    action: String,
    #[serde(default)]
    target: String,
    exp: i64,
}

struct VerifiedOps {
    req_id: String,
    action: String,
    identity: agent_ws::OpsIdentity,
    payload_b64: String,
    sig_b64: String,
    pubkey_b64: String,
}

fn verify_signed_ops(app: &App, req: &OpsRequest) -> Result<VerifiedOps, (StatusCode, String)> {
    let Some(pubkey) = decode_ed25519_pubkey(&req.pubkey_b64) else {
        return Err((StatusCode::BAD_REQUEST, "管理员公钥格式不合法（需 32 字节 Ed25519 公钥）".to_owned()));
    };
    if let Some(pinned) = app.db.get("ops_pubkey").filter(|s| !s.trim().is_empty()) {
        let Some(pinned_bytes) = decode_ed25519_pubkey(&pinned) else {
            return Err((
                StatusCode::INTERNAL_SERVER_ERROR,
                "面板保存的运维公钥配置损坏，请重新保存".to_owned(),
            ));
        };
        if !crate::auth::constant_eq(&pubkey, &pinned_bytes) {
            return Err((StatusCode::FORBIDDEN, "签名公钥与面板绑定的管理员公钥不匹配".to_owned()));
        }
    }
    let payload_b64 = req.payload_b64.trim();
    if payload_b64.len() > 4096 {
        return Err((StatusCode::BAD_REQUEST, "签名指令负载过大".to_owned()));
    }
    let Some(payload_bytes) = decode_b64_flexible(payload_b64) else {
        return Err((StatusCode::BAD_REQUEST, "指令负载 Base64 编码不合法".to_owned()));
    };
    let Some(sig) = decode_ed25519_sig(&req.sig_b64) else {
        return Err((StatusCode::BAD_REQUEST, "Ed25519 签名格式不合法（需 64 字节）".to_owned()));
    };
    if UnparsedPublicKey::new(&ED25519, pubkey)
        .verify(&payload_bytes, &sig)
        .is_err()
    {
        return Err((StatusCode::BAD_REQUEST, "Ed25519 指令签名校验失败".to_owned()));
    }
    let Ok(parsed) = serde_json::from_slice::<OpsPayload>(&payload_bytes) else {
        return Err((StatusCode::BAD_REQUEST, "指令负载 JSON 字段不完整".to_owned()));
    };
    if parsed.v != 2 {
        return Err((StatusCode::BAD_REQUEST, "不支持的指令协议版本".to_owned()));
    }
    if parsed.req_id.is_empty()
        || parsed.req_id.len() > 64
        || !parsed
            .req_id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
    {
        return Err((StatusCode::BAD_REQUEST, "指令 req_id 不合法".to_owned()));
    }
    if !matches!(parsed.action.as_str(), "inspect_top" | "restart_unit" | "upgrade_agent") {
        return Err((StatusCode::BAD_REQUEST, "不支持的受控运维动作（仅允许白名单动作）".to_owned()));
    }
    if parsed.target.len() > 128 || parsed.target.chars().any(char::is_control) {
        return Err((StatusCode::BAD_REQUEST, "运维目标参数不合法".to_owned()));
    }
    let now_ts = Utc::now().timestamp();
    if parsed.exp < now_ts.saturating_sub(86_400) || parsed.exp > now_ts + 300 {
        return Err((
            StatusCode::BAD_REQUEST,
            "签名指令已过期或有效期超过上限（最长 300 秒）".to_owned(),
        ));
    }

    Ok(VerifiedOps {
        req_id: parsed.req_id,
        action: parsed.action,
        identity: agent_ws::OpsIdentity {
            node: parsed.node,
            deployment: parsed.deployment,
        },
        payload_b64: payload_b64.to_owned(),
        sig_b64: base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(sig),
        pubkey_b64: base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(pubkey),
    })
}

async fn send_ops_and_wait(app: Shared, node_id: i64, verified: VerifiedOps) -> agent_ws::OpsReply {
    let err_reply = |status: &str, msg: &str| agent_ws::OpsReply {
        req_id: verified.req_id.clone(),
        ok: false,
        error: msg.to_owned(),
        status: status.to_owned(),
        data: Value::Null,
    };
    let session = app
        .agents
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .get(&node_id)
        .and_then(|agent| {
            if agent.ops_identity.as_ref() == Some(&verified.identity) {
                Some(agent.session)
            } else {
                None
            }
        });
    let Some(session_id) = session else {
        return err_reply("not_dispatched", "节点离线、未启用签名运维或指令签给了其他节点");
    };

    let key = (node_id, session_id, verified.req_id.clone());
    let (tx, rx) = tokio::sync::oneshot::channel();
    {
        let mut waiters = db::lock(&app.ops_waiters);
        if waiters.contains_key(&key) {
            return err_reply("unknown", "相同指令正在等待响应。请稍后重查原请求");
        }
        if waiters.len() >= 512 {
            return err_reply("not_dispatched", "并发远程运维指令过多，请稍后再试");
        }
        waiters.insert(key.clone(), tx);
    }

    if !agent_ws::send_ops_exec(
        &app,
        node_id,
        session_id,
        &verified.payload_b64,
        &verified.sig_b64,
        &verified.pubkey_b64,
    ) {
        db::lock(&app.ops_waiters).remove(&key);
        return err_reply("not_dispatched", "节点通道繁忙或已断开");
    }

    let timeout_secs = if verified.action == "upgrade_agent" { 60 } else { 15 };
    match tokio::time::timeout(Duration::from_secs(timeout_secs), rx).await {
        Ok(Ok(reply)) => reply,
        Ok(Err(_)) => err_reply("unknown", "节点已断开。请保留原签名并重查执行结果"),
        Err(_) => {
            db::lock(&app.ops_waiters).remove(&key);
            err_reply("unknown", "等待结果超时。请保留原签名并重查执行结果")
        }
    }
}

pub async fn ops_identity(Admin(app): Admin, Path(id): Path<i64>) -> Response {
    let identity = app
        .agents
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .get(&id)
        .and_then(|a| a.ops_identity.clone());
    match identity {
        Some(ident) => Json(ident).into_response(),
        None => answer(StatusCode::CONFLICT, "节点离线或未启用签名运维"),
    }
}

pub async fn exec_node_ops(
    Admin(app): Admin,
    Path(id): Path<i64>,
    body: Result<Json<OpsRequest>, JsonRejection>,
) -> Response {
    let Ok(Json(req)) = body else {
        return bad("远程运维请求格式不对");
    };
    match app.db.node(id) {
        Ok(Some(_)) => {}
        Ok(None) => return no_such_node(),
        Err(err) => return fail(err),
    }
    let verified = match verify_signed_ops(&app, &req) {
        Ok(v) => v,
        Err((status, msg)) => {
            return json_answer(status, json!({ "ok": false, "error": msg, "data": Value::Null }));
        }
    };
    let Ok(reply) = tokio::spawn(send_ops_and_wait(app, id, verified)).await else {
        return fail(anyhow::anyhow!("remote operation task stopped"));
    };
    Json(json!({
        "req_id": reply.req_id,
        "ok": reply.ok,
        "error": reply.error,
        "status": reply.status,
        "data": reply.data,
    }))
    .into_response()
}

pub async fn exec_batch_ops(
    Admin(app): Admin,
    body: Result<Json<BatchOpsRequest>, JsonRejection>,
) -> Response {
    let Ok(Json(req)) = body else {
        return bad("批量远程运维请求格式不对");
    };
    let items: Vec<BatchOpsItem> = if !req.items.is_empty() {
        req.items
    } else {
        req.node_ids
            .into_iter()
            .map(|node_id| BatchOpsItem {
                node_id,
                payload_b64: req.payload_b64.clone(),
                sig_b64: req.sig_b64.clone(),
                pubkey_b64: req.pubkey_b64.clone(),
            })
            .collect()
    };
    if items.is_empty() || items.len() > 64 {
        return bad("批量运维单次请选择 1 到 64 个节点");
    }

    let mut handles = Vec::with_capacity(items.len());
    for item in items {
        let hub = app.clone();
        handles.push(tokio::spawn(async move {
            let single = OpsRequest {
                payload_b64: item.payload_b64,
                sig_b64: item.sig_b64,
                pubkey_b64: item.pubkey_b64,
            };
            match verify_signed_ops(&hub, &single) {
                Ok(verified) => {
                    let reply = send_ops_and_wait(hub, item.node_id, verified).await;
                    json!({
                        "node_id": item.node_id,
                        "req_id": reply.req_id,
                        "ok": reply.ok,
                        "error": reply.error,
                        "status": reply.status,
                        "data": reply.data,
                    })
                }
                Err((_, msg)) => json!({
                    "node_id": item.node_id,
                    "ok": false,
                    "error": msg,
                    "data": Value::Null,
                }),
            }
        }));
    }

    let mut results = Vec::with_capacity(handles.len());
    for handle in handles {
        match handle.await {
            Ok(val) => results.push(val),
            Err(_) => results.push(json!({
                "ok": false,
                "error": "任务执行异常终止",
                "data": Value::Null,
            })),
        }
    }
    Json(json!({ "results": results })).into_response()
}
