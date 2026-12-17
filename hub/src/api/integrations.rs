//! Dynamic SVG badges, scoped API keys, Prometheus export, fleet/widget APIs, and signed remote ops.

use crate::api::endpoint::*;

use base64::Engine;
use ring::signature::{UnparsedPublicKey, ED25519};

use super::reply;
use super::guard::{
    answer, bad, decode_b64_flexible, decode_ed25519_pubkey, decode_ed25519_sig, fail, is_foreign_origin,
    json_answer, no_such_node, with_public_cors, Admin,
};
use crate::db::deser_string_or_csv;
use super::views::{cached_sla, export_fleet};
use crate::agent_ws::{self, Captured};
use crate::auth::authed;
use crate::db;

// ---- SVG Status Badges ----

input_models! { @query
    pub(crate) BadgeQuery {
        theme: String,
        label: String,
    }
}

fn badge_text(text: &str) -> (String, u32) {
    let mut width = 0.0_f64;
    let escaped = reply::markup(text, "&#39;", |c| {
        let printable = !c.is_control();
        if printable {
            width += if c.is_ascii() { 6.7 } else { 12.2 };
        }
        printable
    });
    (escaped, width.ceil() as u32)
}

fn compact_rate(bps: f64) -> String {
    let rate = if bps.is_finite() && bps > 0.0 { bps } else { 0.0 };
    for (scale, unit, digits) in [(1_073_741_824.0, "G", 1), (1_048_576.0, "M", 1), (1_024.0, "K", 0)] {
        if rate >= scale {
            let scaled = rate / scale;
            return format!("{scaled:.digits$}{unit}/s");
        }
    }
    format!("{rate:.0}B/s")
}

fn build_badge_svg(raw_label: &str, status_text: &str, dot_hex: &str, is_light: bool) -> String {
    let clipped: String = raw_label.trim().chars().take(36).collect();
    let label = if clipped.is_empty() { "RustProbe" } else { clipped.as_str() };
    let (lbl_esc, label_width) = badge_text(label);
    let (st_esc, status_width) = badge_text(status_text);
    let left_w = label_width.saturating_add(24).max(56);
    let right_w = status_width.saturating_add(34).max(80);
    let total_w = left_w + right_w;

    let (grad_a, grad_b, right_bg, stroke, fg_main, fg_sub) = if is_light {
        ("#ffffff", "#f8fafc", "#f1f5f9", "#cbd5e1", "#0f172a", "#334155")
    } else {
        ("#0f172a", "#1e293b", "#111827", "#334155", "#f8fafc", "#cbd5e1")
    };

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

impl BadgeQuery {
    fn render(&self, fallback: &str, status: &str, color: &str) -> Response {
        let light = self.theme.as_deref().is_some_and(|t| t.eq_ignore_ascii_case("light"));
        let label = self.label.as_deref().filter(|s| !s.trim().is_empty()).unwrap_or(fallback);
        wrap_svg(build_badge_svg(label, status, color, light))
    }
}

fn missing_badge() -> Response {
    with_public_cors(answer(StatusCode::NOT_FOUND, "请求的内容不存在"))
}

pub async fn badge_summary(State(app): State<Shared>, Query(query): Query<BadgeQuery>) -> Response {
    if !app.public_page() {
        return missing_badge();
    }
    let site = app.db.get("site_name").filter(|s| !s.trim().is_empty());
    let summary = super::live_ws::SnapshotKey::Global(false).visit(&app, |views| {
        let mut counts = db::FleetTotals::default();
        let (mut rx, mut tx) = (0.0, 0.0);
        for view in views.iter() {
            counts.include(view.presence.online, view.sla_30d);
            if let Some(metrics) = view.metrics {
                rx += metrics.report.net_rx().and_then(|n| n.as_f64()).unwrap_or_default();
                tx += metrics.report.net_tx().and_then(|n| n.as_f64()).unwrap_or_default();
            }
        }
        (counts, rx, tx)
    });
    let (counts, rx, tx) = match summary {
        Ok(stats) => stats,
        Err(err) => return with_public_cors(fail(err)),
    };
    let sla = counts.mean().map_or_else(|| "SLA --".into(), |v| format!("SLA {v:.2}%"));
    let status = format!("在线 {}/{} · {sla} · ↓{} ↑{}", counts.online, counts.total, compact_rate(rx), compact_rate(tx));
    let color = match (counts.total, counts.online) {
        (0, _) => "#94a3b8",
        (_, 0) => "#ef4444",
        (n, up) if n == up => "#10b981",
        _ => "#f59e0b",
    };
    query.render(site.as_deref().unwrap_or("RustProbe"), &status, color)
}

type NodeBadge = (Path<String>, Query<BadgeQuery>);

pub async fn badge_node(State(app): State<Shared>, (Path(tail), Query(query)): NodeBadge) -> Response {
    let id = tail.strip_suffix(".svg").and_then(|s| s.parse::<i64>().ok());
    let Some(id) = id.filter(|_| app.public_page()) else { return missing_badge() };
    let node = match app.db.node(id) {
        Ok(Some(row)) if row.public => row,
        Ok(_) => return missing_badge(),
        Err(err) => return with_public_cors(fail(err)),
    };
    let now = Utc::now();
    let sla = cached_sla(&app, now, &app.db.hub_zone()).get(&id).and_then(|s| s.0);
    let Captured { online, report, .. } = Captured::one(&app, &node);
    let cc = node.region();
    let fallback = match cc.is_empty() {
        true => node.name,
        false => format!("[{cc}] {}", node.name),
    };
    let muted = node.mute_until > now.timestamp();
    let (color, title) = match (muted, online) {
        (true, _) => ("#06b6d4", "维护中"),
        (_, true) => ("#10b981", "在线"),
        _ => ("#ef4444", "离线"),
    };
    let mut status = title.to_owned();
    if let Some(reading) = report {
        if let Some(cpu) = reading.cpu().and_then(|n| n.as_f64()) {
            status.push_str(&format!(" · CPU {cpu:.0}%"));
        }
        if !muted {
            let capacity = reading.mem_total().and_then(|n| n.as_f64()).unwrap_or(node.mem_total as f64);
            if let Some(used) = reading.mem_used().and_then(|n| n.as_f64()).filter(|_| capacity > 0.0) {
                status.push_str(&format!(" · 内存 {:.0}%", used * 100.0 / capacity));
            }
        }
    }
    if let Some(value) = sla {
        status.push_str(&format!(" · SLA {value:.1}%"));
    }
    query.render(&fallback, &status, color)
}

// ---- Scoped API Keys, Prometheus, Fleet & Widget APIs ----

fn has_scope_access(app: &App, headers: &HeaderMap, scope: &str) -> bool {
    (!is_foreign_origin(headers) && authed(app, headers))
        || agent_ws::bearer(headers).is_some_and(|token| app.db.verify_api_key(token, scope).unwrap_or(false))
}

input_models! {
    pub(crate) CreateApiKeyBody {
        name: String,
        scopes: String => (default, deserialize_with = "deser_string_or_csv"),
    }
}

pub async fn list_api_keys(Admin(app): Admin) -> Response {
    reply::field("keys", app.db.api_keys())
}

pub async fn create_api_key(
    Admin(app): Admin,
    body: super::BodyResult<CreateApiKeyBody>,
) -> ApiResult {
    let raw = reply::input(body, "API Key 参数格式不对")?;
    let name = super::guard::caption(&raw.name, 64, true, "API Key 名称不能为空，最多 64 个字，不能含控制字符").map_err(bad)?;
    let mut scopes = Vec::new();
    for item in crate::csv_items(&raw.scopes) {
        let lower = item.to_ascii_lowercase();
        if !matches!(lower.as_str(), "metrics" | "read" | "widget") {
            return Err(bad("API Key 权限范围只能包含 metrics、read 和 widget"));
        }
        if !scopes.contains(&lower) {
            scopes.push(lower);
        }
    }
    if scopes.is_empty() {
        scopes.push("metrics".to_owned());
        scopes.push("read".to_owned());
    }
    Ok(reply::json(app.db.create_api_key(&name, &scopes.join(","))))
}

pub async fn delete_api_key((Admin(app), Path(id)): AdminPath) -> Response {
    crate::api::changed(app.db.delete_api_key(id), Some("API Key 不存在"))
}

fn escape_prom_label(raw: &str) -> std::borrow::Cow<'_, str> {
    if !raw.chars().any(|c| c.is_control() || matches!(c, '\\' | '"')) {
        return raw.into();
    }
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
    out.into()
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

use std::sync::atomic::{AtomicU64, Ordering};

static REPORT_COMMIT_FAILURES: AtomicU64 = AtomicU64::new(0);
static NOTIFY_DROPPED_QUEUE: AtomicU64 = AtomicU64::new(0);
static NOTIFY_DROPPED_CONCURRENCY: AtomicU64 = AtomicU64::new(0);
static NOTIFY_DROPPED_WEBPUSH: AtomicU64 = AtomicU64::new(0);
static PING_SAMPLES_DROPPED: AtomicU64 = AtomicU64::new(0);

pub(crate) fn record_report_commit_failure() {
    REPORT_COMMIT_FAILURES.fetch_add(1, Ordering::Relaxed);
}

pub(crate) fn record_notify_dropped(reason: &str) {
    let target = match reason {
        "queue_full" => &NOTIFY_DROPPED_QUEUE,
        "concurrency_limit" => &NOTIFY_DROPPED_CONCURRENCY,
        _ => &NOTIFY_DROPPED_WEBPUSH,
    };
    target.fetch_add(1, Ordering::Relaxed);
}

pub(crate) fn record_ping_samples_dropped(count: usize) {
    PING_SAMPLES_DROPPED.fetch_add(count as u64, Ordering::Relaxed);
}

pub async fn prometheus_metrics((State(app), headers): SiteRequest) -> Response {
    if !has_scope_access(&app, &headers, "metrics") {
        return answer(StatusCode::UNAUTHORIZED, "需要有效的 API Key (metrics) 或管理员登录");
    }
    let nodes = match app.db.fleet_usage(false) {
        Ok(list) => list,
        Err(err) => return fail(err),
    };
    let now = Utc::now();
    let hub_zone = app.db.hub_zone();
    let sla_map = cached_sla(&app, now, &hub_zone);

    use std::fmt::Write;
    let mut body = String::with_capacity(nodes.len() * 512 + 1024);
    body.push_str("# HELP rustprobe_hub_info Hub version info.\n# TYPE rustprobe_hub_info gauge\n");
    let version = escape_prom_label(env!("CARGO_PKG_VERSION"));
    let _ = writeln!(body, "rustprobe_hub_info{{version=\"{version}\"}} 1");
    let wal_bytes = crate::db::file_bytes(&format!("{}-wal", app.db.file()));
    let queue_depth = app.notes.max_capacity().saturating_sub(app.notes.capacity());
    let _ = writeln!(
        body,
        "# HELP rustprobe_hub_report_commit_failures_total Failed batched telemetry SQLite commits.\n\
         # TYPE rustprobe_hub_report_commit_failures_total counter\n\
         rustprobe_hub_report_commit_failures_total {}\n\
         # HELP rustprobe_hub_notify_dropped_total Dropped notifications by reason.\n\
         # TYPE rustprobe_hub_notify_dropped_total counter\n\
         rustprobe_hub_notify_dropped_total{{reason=\"queue_full\"}} {}\n\
         rustprobe_hub_notify_dropped_total{{reason=\"concurrency_limit\"}} {}\n\
         rustprobe_hub_notify_dropped_total{{reason=\"webpush_full\"}} {}\n\
         # HELP rustprobe_hub_ping_samples_dropped_total Probe samples evicted from retry buffers.\n\
         # TYPE rustprobe_hub_ping_samples_dropped_total counter\n\
         rustprobe_hub_ping_samples_dropped_total {}\n\
         # HELP rustprobe_hub_wal_bytes Current SQLite WAL file size in bytes.\n\
         # TYPE rustprobe_hub_wal_bytes gauge\n\
         rustprobe_hub_wal_bytes {}\n\
         # HELP rustprobe_hub_notify_queue_depth Pending notifications queued for delivery.\n\
         # TYPE rustprobe_hub_notify_queue_depth gauge\n\
         rustprobe_hub_notify_queue_depth {}",
        REPORT_COMMIT_FAILURES.load(Ordering::Relaxed),
        NOTIFY_DROPPED_QUEUE.load(Ordering::Relaxed),
        NOTIFY_DROPPED_CONCURRENCY.load(Ordering::Relaxed),
        NOTIFY_DROPPED_WEBPUSH.load(Ordering::Relaxed),
        PING_SAMPLES_DROPPED.load(Ordering::Relaxed),
        wal_bytes,
        queue_depth,
    );
    for (name, help, kind) in PROM_HEADERS {
        let _ = writeln!(body, "# HELP {name} {help}\n# TYPE {name} {kind}");
    }

    for (sample, traffic) in Captured::metered(&app, &nodes) {
        let node = sample.node;
        let labels = format!(
            "id=\"{}\",name=\"{}\",group=\"{}\",country=\"{}\"",
            node.id, escape_prom_label(&node.name), escape_prom_label(&node.group), escape_prom_label(node.region()),
        );
        let mut emit = |key: &str, value: &dyn std::fmt::Display| {
            let _ = writeln!(body, "rustprobe_node_{key}{{{labels}}} {value}");
        };
        emit("online", &usize::from(sample.online));
        emit("traffic_month_used_bytes", &traffic.monthly_meter(&node.traffic_mode).0);
        emit("traffic_limit_bytes", &node.traffic_limit);

        let [memory, _, disk] = sample.capacities();
        emit("memory_total_bytes", &memory);
        emit("disk_total_bytes", &disk);
        if let Some((Some(pct), _)) = sla_map.get(&node.id) {
            emit("sla_30d_percent", &format_args!("{pct:.2}"));
        }
        let Some(data) = sample.report else { continue };
        for (field, key) in [("cpu", "cpu_percent"), ("temp", "temperature_celsius")] {
            if let Some(value) = data.figure(field).and_then(|n| n.as_f64()).filter(|v| v.is_finite()) {
                emit(key, &value);
            }
        }
        for (field, key) in [
            ("mem_used", "memory_used_bytes"), ("disk_used", "disk_used_bytes"),
            ("net_rx", "network_rx_bytes_per_sec"), ("net_tx", "network_tx_bytes_per_sec"),
        ] {
            if let Some(value) = data.figure(field).and_then(|n| n.as_i64()) {
                emit(key, &value);
            }
        }
        if let Some(kills) = data.figure("oom_kills").and_then(|n| n.as_u64()) {
            emit("oom_kills_total", &kills);
        }
        for svc in data.services().into_iter().flatten() {
            let _ = writeln!(
                body, "rustprobe_node_service_up{{{labels},service=\"{}\",kind=\"{}\"}} {}",
                escape_prom_label(&svc.name), escape_prom_label(&svc.kind), usize::from(svc.ok),
            );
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
            let up = usize::from(w.healthy());
            let _ = writeln!(body, "rustprobe_domain_watch_up{{{lbl}}} {up}");
            if let Some(days) = w.cert_days {
                let _ = writeln!(body, "rustprobe_domain_cert_days_remaining{{{lbl}}} {days}");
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

fn counts(total: usize, online: usize) -> Value {
    json!({"total": total, "online": online, "offline": total.saturating_sub(online)})
}

pub async fn fleet_overview((State(app), headers): SiteRequest) -> Response {
    if !has_scope_access(&app, &headers, "read") {
        return with_public_cors(answer(
            StatusCode::UNAUTHORIZED,
            "需要有效的 API Key (read) 或管理员登录",
        ));
    }
    let nodes = match app.db.fleet_usage(false) {
        Ok(list) => list,
        Err(err) => return with_public_cors(fail(err)),
    };
    #[derive(Serialize)]
    struct Overview {
        generated_at: i64,
        incidents: Vec<db::IncidentRow>,
        nodes: Vec<Box<serde_json::value::RawValue>>,
        summary: Value,
        version: &'static str,
    }

    let now = Utc::now();
    let generated_at = now.timestamp();
    let incidents = app.db.public_incidents(None, generated_at).unwrap_or_default();
    let fleet = export_fleet(&app, now, &nodes, true);
    let mut summary = counts(fleet.totals.total, fleet.totals.online);
    summary["fleet_sla_30d"] = json!(fleet.totals.rounded_sla());
    with_public_cors((
        [(header::CACHE_CONTROL, "no-store")],
        Json(Overview {
            generated_at,
            incidents,
            nodes: fleet.nodes,
            summary,
            version: env!("CARGO_PKG_VERSION"),
        }),
    ))
}

pub async fn widget_overview((State(app), headers): SiteRequest) -> Response {
    if !has_scope_access(&app, &headers, "widget") {
        return answer(StatusCode::UNAUTHORIZED, "需要有效的 widget API Key 或管理员登录");
    }
    let nodes = match app.db.widget_nodes() {
        Ok(list) => list,
        Err(err) => return fail(err),
    };
    // Capture at most four numeric readings. JSON construction and site
    // settings access never hold the registry lock.
    let mut preview = [const { ("", false, None) }; 4];
    let mut online = 0;
    {
        let agents = app.agents();
        for (index, (id, name)) in nodes.iter().enumerate() {
            let live = agents.get(id);
            online += usize::from(live.is_some());
            if let Some(slot) = preview.get_mut(index) {
                let cpu = live.and_then(|a| a.metrics.as_ref()?.cpu()).cloned();
                *slot = (name.as_str(), live.is_some(), cpu);
            }
        }
    }
    let sample: Vec<_> = preview.into_iter().take(nodes.len()).map(|(name, online, cpu)| {
        json!({"name": name, "online": online, "metrics": {"cpu": cpu}})
    }).collect();
    let site = app.db.get("site_name").filter(|s| !s.is_empty());
    let data = json!({
        "site_name": site.as_deref().unwrap_or("RustProbe"),
        "summary": counts(nodes.len(), online),
        "nodes": sample,
    });
    ([(header::CACHE_CONTROL, "no-store")], Json(data)).into_response()
}

// ---- Zero-Trust Ed25519 Signed Remote Ops ----

input_models! { @local
    pub OpsRequest {
        payload_b64: String,
        sig_b64: String,
        pubkey_b64: String,
    }
    pub BatchOpsItem {
        node_id: i64,
        payload_b64: String,
        sig_b64: String,
        pubkey_b64: String,
    }
    pub BatchOpsRequest + Default => (default) {
        items: Vec<BatchOpsItem>,
        node_ids: Vec<i64>,
        payload_b64: String,
        sig_b64: String,
        pubkey_b64: String,
    }
    OpsPayload {
        v: u8,
        req_id: String,
        node: String,
        deployment: String,
        action: String,
        #[serde(default)]
        target: String,
        exp: i64,
    }
}

struct VerifiedOps {
    req_id: String,
    action: String,
    identity: agent_ws::OpsIdentity,
    command: agent_ws::SignedCommand,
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
    let now_ts = crate::unix_now();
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
        command: agent_ws::SignedCommand {
            payload_b64: payload_b64.to_owned(),
            sig_b64: base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(sig),
            pubkey_b64: base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(pubkey),
        },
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
    let session = app.agents().get(&node_id)
        .filter(|a| a.ops_identity.as_ref() == Some(&verified.identity))
        .map(|a| a.session);
    let Some(session_id) = session else {
        return err_reply("not_dispatched", "节点离线、未启用签名运维或指令签给了其他节点");
    };

    let key = (node_id, session_id, verified.req_id.clone());
    let (tx, rx) = tokio::sync::oneshot::channel();
    {
        let mut waiters = db::lock(&app.fleet.replies);
        if waiters.contains_key(&key) {
            return err_reply("unknown", "相同指令正在等待响应。请稍后重查原请求");
        }
        if waiters.len() >= 512 {
            return err_reply("not_dispatched", "并发远程运维指令过多，请稍后再试");
        }
        waiters.insert(key.clone(), tx);
    }

    if !agent_ws::send_ops_exec(&app, (node_id, session_id), &verified.command) {
        db::lock(&app.fleet.replies).remove(&key);
        return err_reply("not_dispatched", "节点通道繁忙或已断开");
    }

    let timeout_secs = if verified.action == "upgrade_agent" { 60 } else { 15 };
    match tokio::time::timeout(Duration::from_secs(timeout_secs), rx).await {
        Ok(Ok(reply)) => reply,
        Ok(Err(_)) => err_reply("unknown", "节点已断开。请保留原签名并重查执行结果"),
        Err(_) => {
            db::lock(&app.fleet.replies).remove(&key);
            err_reply("unknown", "等待结果超时。请保留原签名并重查执行结果")
        }
    }
}

pub async fn ops_identity((Admin(app), Path(id)): AdminPath) -> Response {
    let identity = app.agents()
        .get(&id)
        .and_then(|a| a.ops_identity.clone());
    match identity {
        Some(ident) => Json(ident).into_response(),
        None => answer(StatusCode::CONFLICT, "节点离线或未启用签名运维"),
    }
}

pub async fn exec_node_ops(
    (Admin(app), Path(id)): AdminPath,
    body: super::BodyResult<OpsRequest>,
) -> ApiResult<Json<Value>> {
    let req = reply::input(body, "远程运维请求格式不对")?;
    super::nodes::require_node(&app, id, no_such_node)?;
    let verified = verify_signed_ops(&app, &req)
        .map_err(|(status, message)| json_answer(status, operation_error(message)))?;
    let result = tokio::spawn(send_ops_and_wait(app, id, verified)).await
        .map_err(|_| fail(anyhow::anyhow!("remote operation task stopped")))?;
    Ok(Json(json!(result)))
}

fn operation_error(message: impl AsRef<str>) -> Value {
    json!({ "ok": false, "error": message.as_ref(), "data": null })
}

pub async fn exec_batch_ops(
    Admin(app): Admin,
    body: super::BodyResult<BatchOpsRequest>,
) -> ApiResult<Json<Value>> {
    use std::sync::Arc;
    let BatchOpsRequest { items, node_ids, payload_b64, sig_b64, pubkey_b64 } =
        reply::input(body, "批量远程运维请求格式不对")?;
    let count = if items.is_empty() { node_ids.len() } else { items.len() };
    if !(1..=64).contains(&count) {
        return Err(bad("批量运维单次请选择 1 到 64 个节点"));
    }

    // Share the immutable envelope, not the verification result. Each target
    // still goes through the same checks and keeps its position in the reply.
    let mut handles = Vec::with_capacity(count);
    let mut submit = |id: i64, request: Arc<OpsRequest>| {
        let hub = app.clone();
        handles.push(tokio::spawn(async move {
            let mut response = match verify_signed_ops(&hub, &request) {
                Ok(verified) => json!(send_ops_and_wait(hub, id, verified).await),
                Err((_, message)) => operation_error(message),
            };
            response["node_id"] = id.into();
            response
        }));
    };
    if items.is_empty() {
        let shared = Arc::new(OpsRequest { payload_b64, sig_b64, pubkey_b64 });
        for id in node_ids {
            submit(id, Arc::clone(&shared));
        }
    } else {
        for BatchOpsItem { node_id, payload_b64, sig_b64, pubkey_b64 } in items {
            submit(node_id, Arc::new(OpsRequest { payload_b64, sig_b64, pubkey_b64 }));
        }
    }

    let mut results = Vec::with_capacity(handles.len());
    for handle in handles {
        let result = handle.await.unwrap_or_else(|_| operation_error("任务执行异常终止"));
        results.push(result);
    }
    Ok(Json(json!({ "results": results })))
}

scenarios! {
    @check {
        badge_width_precedes_escaping_and_rate_units_obey_binary_thresholds {
            let (text, width) = badge_text("中\n<&'\"\t>");
            assert_eq!(text, "中&lt;&amp;&#39;&quot;&gt;");
            assert_eq!(width, 46);
            for (input, label) in [(f64::NAN, "0B/s"), (1023.0, "1023B/s"), (1024.0, "1K/s"),
                                   (1_048_576.0, "1.0M/s"), (1_073_741_824.0, "1.0G/s")] {
                assert_eq!(compact_rate(input), label);
            }
        }
    }
}
