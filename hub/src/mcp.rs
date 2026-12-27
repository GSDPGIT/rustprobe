//! Stateless, read-only MCP HTTP endpoint.

use crate::api::endpoint::*;
use std::{
    sync::{Mutex, OnceLock},
    time::{Duration, Instant},
};

use crate::{
    agent_ws::{self, Captured, Report},
    crypto::sha256_bytes,
    db::Node,
};

const PROTOCOL_VERSION: &str = "2025-11-25";
const SUPPORTED_PROTOCOLS: [&str; 4] = ["2024-11-05", "2025-03-26", "2025-06-18", PROTOCOL_VERSION];
const MCP_REQUESTS_PER_MINUTE: u32 = 120;
static MCP_RATE: OnceLock<Mutex<WindowBudget>> = OnceLock::new();

#[derive(Clone, Default)]
pub struct Config {
    pub enabled: bool,
    token_hash: Option<[u8; 32]>,
}

impl Config {
    pub fn from_env() -> Self {
        let enabled = std::env::var("RUSTPROBE_ENABLE_MCP").is_ok_and(|v| v == "1");
        let token_hash = std::env::var("RUSTPROBE_MCP_TOKEN")
            .ok()
            .filter(|v| !v.is_empty())
            .map(sha256_bytes);
        Self { enabled, token_hash }
    }
}

pub async fn handle((State(app), headers): SiteRequest, body: Bytes) -> Response {
    if let Err(status) = app.mcp.check(&headers) {
        return status.into_response();
    }
    let Ok(mut request) = serde_json::from_slice::<Value>(&body) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let id = request.get_mut("id").map(Value::take);
    let method = request
        .get("method")
        .and_then(Value::as_str)
        .filter(|_| request.get("jsonrpc").and_then(Value::as_str) == Some("2.0"));
    let Some(method) = method else {
        return id.map_or_else(
            || StatusCode::BAD_REQUEST.into_response(),
            |id| rpc_error(id, -32600, "Invalid Request"),
        );
    };
    if method.starts_with("notifications/") {
        return match id {
            None => StatusCode::ACCEPTED.into_response(),
            Some(id) => rpc_error(id, -32600, "Notifications must not include an id"),
        };
    }
    let Some(id) = id else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let params = request.get("params").unwrap_or(&Value::Null);

    let result = match method {
        "initialize" => {
            let requested = params.get("protocolVersion").and_then(Value::as_str).unwrap_or_default();
            let version = if SUPPORTED_PROTOCOLS.contains(&requested) { requested } else { PROTOCOL_VERSION };
            json!({
                "protocolVersion": version,
                "capabilities": {"tools": {}},
                "serverInfo": {"name": "rustprobe-hub", "version": env!("CARGO_PKG_VERSION")},
                "instructions": "Read-only telemetry data. All tools only query the Hub.",
            })
        }
        "tools/list" => json!({"tools": tools()}),
        "tools/call" => {
            let name = params.get("name").and_then(Value::as_str).unwrap_or_default();
            let Some(tool) = CATALOG.iter().find(|tool| tool.name == name) else {
                return rpc_error(id, -32602, &format!("Unknown tool: {name}"));
            };
            if !rate_limited() {
                return StatusCode::TOO_MANY_REQUESTS.into_response();
            }
            let args = request
                .get_mut("params")
                .and_then(|p| p.get_mut("arguments"))
                .map(Value::take)
                .unwrap_or_else(|| json!({}));
            tokio::task::spawn_blocking(move || tool.reply(&app, &args)).await
                .unwrap_or_else(|_| tool_error("Hub query failed"))
        }
        _ => return rpc_error(id, -32601, "Method not found"),
    };

    let mut reply = json!({"jsonrpc": "2.0", "id": id});
    reply["result"] = result;
    Json(reply).into_response()
}

impl Config {
    fn check(&self, headers: &HeaderMap) -> Result<(), StatusCode> {
        if !self.enabled {
            return Err(StatusCode::NOT_FOUND);
        }
        let (expected, token) =
            self.token_hash.as_ref().zip(agent_ws::bearer(headers)).ok_or(StatusCode::UNAUTHORIZED)?;
        if !crate::crypto::equal_digest(expected, &sha256_bytes(token)) {
            return Err(StatusCode::UNAUTHORIZED);
        }
        if !valid_origin(headers) {
            return Err(StatusCode::FORBIDDEN);
        }
        if !valid_protocol_header(headers) {
            return Err(StatusCode::BAD_REQUEST);
        }
        let mime = headers.get(header::CONTENT_TYPE).and_then(|v| v.to_str().ok());
        let media = mime.and_then(|value| value.split(';').next()).unwrap_or_default().trim();
        media.eq_ignore_ascii_case("application/json").then_some(()).ok_or(StatusCode::UNSUPPORTED_MEDIA_TYPE)
    }
}

fn valid_protocol_header(headers: &HeaderMap) -> bool {
    headers
        .get("mcp-protocol-version")
        .is_none_or(|value| value.to_str().is_ok_and(|version| SUPPORTED_PROTOCOLS.contains(&version)))
}

fn rate_limited() -> bool {
    let now = Instant::now();
    let requests = MCP_RATE.get_or_init(Mutex::default);
    admit_request(&mut crate::db::lock(requests), now)
}

fn admit_request(window: &mut WindowBudget, now: Instant) -> bool {
    window.admit(now, Duration::from_secs(60), MCP_REQUESTS_PER_MINUTE)
}

fn valid_origin(headers: &HeaderMap) -> bool {
    let Some(origin) = headers.get(header::ORIGIN) else { return true };
    let site = origin.to_str().ok().and_then(crate::api::site_origin);
    let host = headers.get(header::HOST).and_then(|value| value.to_str().ok());
    site.zip(host).is_some_and(|(site, host)| {
        let base = format!("{}://{host}", site.scheme());
        reqwest::Url::parse(&base).is_ok_and(|request| {
            crate::egress::without_credentials(&request)
                && site.host_str().zip(request.host_str()).is_some_and(|(a, b)| a.eq_ignore_ascii_case(b))
                && site.port_or_known_default() == request.port_or_known_default()
        })
    })
}

fn rpc_error(id: Value, code: i32, message: &str) -> Response {
    Json(json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": message}})).into_response()
}

fn tool_error(message: &str) -> Value {
    json!({"content": [{"type": "text", "text": message}], "isError": true})
}

impl Tool {
    // Rendering the text can be as expensive as the query. Keep it on
    // the blocking lane and move the structured response into the envelope.
    fn reply(&self, app: &App, args: &Value) -> Value {
        let value = match (self.run)(app, args) {
            Ok(data) => data,
            Err(error) => return tool_error(&error),
        };
        let mut reply = json!({"content": [{"type": "text", "text": value.to_string()}], "isError": false});
        reply["structuredContent"] = value;
        reply
    }
}

struct Tool {
    name: &'static str,
    description: &'static str,
    input: Input,
    run: fn(&App, &Value) -> Result<Value, String>,
}

enum Input {
    Empty,
    Node,
    Recent,
}

// Listing and dispatch share a single allowlist. Ordinary calls look up
// the handler without materializing five JSON schemas.
const CATALOG: &[Tool] = &[
    Tool {
        name: "list_nodes",
        description: "List node status, region, CPU, memory, disk, network rates, and uptime.",
        input: Input::Empty,
        run: |hub, _| project_fleet(hub, summary),
    },
    Tool {
        name: "get_node_detail",
        description: "Read one node's metrics, hardware, and billing/expiry details.",
        input: Input::Node,
        run: get_node_detail,
    },
    Tool {
        name: "get_ping_matrix",
        description: "Read the last 24 hours of node and carrier/link latency and packet-loss summaries.",
        input: Input::Empty,
        run: |hub, _| {
            hub.db
                .latency_matrix(24, crate::db::ProbeScope::All, crate::unix_now())
                .map_err(|_| "Ping matrix query failed".into())
        },
    },
    Tool {
        name: "get_unlock_status",
        description: "Read streaming/AI unlock results and native/non-native IP-origin summaries.",
        input: Input::Empty,
        run: |hub, _| project_fleet(hub, unlocks),
    },
    Tool {
        name: "get_recent_alerts",
        description: "Read recent alert delivery records. Limit defaults to 20 and is capped at 100.",
        input: Input::Recent,
        run: |hub, args| {
            let count = args
                .get("limit")
                .and_then(Value::as_u64)
                .and_then(|n| usize::try_from(n).ok())
                .unwrap_or(20)
                .clamp(1, 100);
            let mut logs = hub.db.alert_logs(count).map_err(|_| "Recent alert query failed".to_owned())?;
            // These alerts interpolate the observed address into free text. Keep
            // delivery metadata and the original audit log, even for older formats.
            for log in &mut logs {
                if matches!(log.event.as_str(), "login" | "ssh" | "rbl") {
                    log.message.clear();
                }
            }
            Ok(json!(logs))
        },
    },
];

fn tools() -> Vec<Value> {
    CATALOG
        .iter()
        .map(|tool| {
            let mut schema = json!({"type":"object", "properties":{}, "additionalProperties":false});
            match tool.input {
                Input::Empty => {}
                Input::Node => {
                    schema["properties"]["node_id"] = json!({"type":"integer","minimum":1});
                    schema["required"] = json!(["node_id"]);
                }
                Input::Recent => {
                    schema["properties"]["limit"] = json!({"type":"integer","minimum":1,"maximum":100})
                }
            }
            json!({"name":tool.name, "description":tool.description, "inputSchema":schema})
        })
        .collect()
}

fn project_fleet(app: &App, project: fn(Captured<'_>) -> Value) -> Result<Value, String> {
    let nodes = app.db.nodes().map_err(|_| "Node query failed".to_owned())?;
    Ok(Value::Array(Captured::fleet(app, &nodes).into_iter().map(project).collect()))
}

fn node_status(sample: &Captured<'_>) -> Value {
    let node = sample.node;
    json!({"id": node.id, "name": node.name, "region": node.region(), "online": sample.online})
}

fn usage(report: Option<&Report>, used: &str, total: i64) -> Value {
    json!({"used": figure(report, used), "total": total})
}

fn summary(sample: Captured<'_>) -> Value {
    let mut status = node_status(&sample);
    let [mem, _, disk] = sample.capacities();
    let report = sample.report.as_deref();
    status["cpu"] = figure(report, "cpu");
    status["mem"] = usage(report, "mem_used", mem);
    status["disk"] = usage(report, "disk_used", disk);
    status["net"] =
        json!({"rx_bytes_per_sec": figure(report, "net_rx"), "tx_bytes_per_sec": figure(report, "net_tx")});
    status["uptime"] = figure(report, "uptime");
    status
}

fn get_node_detail(app: &App, arguments: &Value) -> Result<Value, String> {
    let id = arguments
        .get("node_id")
        .and_then(Value::as_i64)
        .filter(|id| *id > 0)
        .ok_or_else(|| "node_id must be a positive integer".to_owned())?;
    let node = app
        .db
        .node(id)
        .map_err(|_| "Node query failed".to_owned())?
        .ok_or_else(|| format!("Node {id} not found"))?;
    let sample = Captured::one(app, &node);
    let [mem, swap, disk] = sample.capacities();
    let report = sample.report.as_deref();
    let mut output = node_status(&sample);
    let mut memory = usage(report, "mem_used", mem);
    memory["swap_used"] = figure(report, "swap_used");
    memory["swap_total"] = json!(swap);
    let mut disk = usage(report, "disk_used", disk);
    disk["read_bytes_per_sec"] = figure(report, "disk_read");
    disk["write_bytes_per_sec"] = figure(report, "disk_write");
    output["hardware"] = json!({
            "os": &node.os, "kernel": &node.kernel,
            "architecture": node.arch, "virtualization": node.virt,
            "cpu": {"model": node.cpu_name, "cores": node.cpu_cores, "usage_pct": figure(report, "cpu")},
            "memory": memory, "disk": disk,
            "filesystems": report.and_then(Report::disks),
            "gpus": report.and_then(Report::gpus),
            "smart": report.and_then(Report::smart),
            "pve": report.and_then(Report::pve),
            "zfs": report.and_then(Report::zfs),
            "ups": report.and_then(Report::ups),
    });
    output["metrics"] = json!({
            "load": report.and_then(Report::load),
            "uptime": figure(report, "uptime"),
            "net_rx_bytes_per_sec": figure(report, "net_rx"),
            "net_tx_bytes_per_sec": figure(report, "net_tx"),
            "tcp": figure(report, "tcp"),
            "udp": figure(report, "udp"),
            "processes": figure(report, "procs"),
            "temperature_c": figure(report, "temp"),
    });
    output["billing"] = billing(&node);
    Ok(output)
}

fn billing(node: &Node) -> Value {
    let Node { price, currency, billing_cycle, expires_at, traffic_limit, traffic_reset_day, .. } = node;
    json!({
        "price": price,
        "currency": currency,
        "cycle": billing_cycle,
        "expires_at": expires_at,
        "traffic_limit_bytes": traffic_limit,
        "traffic_reset_day": traffic_reset_day,
    })
}

fn unlocks(sample: Captured<'_>) -> Value {
    let node = sample.node;
    let entries = sample.report.as_deref().and_then(Report::unlocks).unwrap_or_default();
    json!({
        "node_id": node.id,
        "name": &node.name,
        "region": node.region(),
        "ip_origin": ip_origin(node),
        "unlocks": entries,
    })
}

fn ip_origin(node: &Node) -> Value {
    let country = node.region().to_ascii_uppercase();
    let rir_country = node.ip_rir_country.trim().to_ascii_uppercase();
    let kind = match (country.as_str(), rir_country.as_str()) {
        ("CN", _) => "domestic",
        (home, origin) if home.len() != 2 || origin.len() != 2 => "unknown",
        (home, origin) if home == origin => "native",
        _ => "non_native",
    };
    json!({"kind": kind, "region": country, "registration_country": rir_country})
}

fn figure(report: Option<&Report>, name: &str) -> Value {
    report.and_then(|report| report.figure(name)).cloned().map(Value::Number).unwrap_or(Value::Null)
}

scenarios! {
    shared {
        use axum::{
            body::{to_bytes, Body},
            http::{header, Request},
            Router,
        };
        use tower::ServiceExt;

        const TOKEN: &str = "mcp-test-token";

        fn app(enabled: bool) -> Shared {
            let mut app = crate::App::isolated();
            use sha2::{Digest, Sha256};
            app.mcp = Config { enabled, token_hash: Some(Sha256::digest(TOKEN.as_bytes()).into()) };
            std::sync::Arc::new(app)
        }

        fn router(state: Shared) -> Router {
            Router::new().route("/mcp", axum::routing::post(handle)).with_state(state)
        }

        async fn exchange(service: Router, request: axum::http::request::Builder, data: String, status: StatusCode) -> Response {
            let response = service.oneshot(request.body(Body::from(data)).expect("valid request")).await.unwrap();
            assert_eq!(response.status(), status, "MCP transport");
            response
        }

        fn post(mime: &str, token: Option<&str>) -> axum::http::request::Builder {
            let builder = Request::builder().method("POST").uri("/mcp").header(header::CONTENT_TYPE, mime);
            match token {
                Some(value) => builder.header(header::AUTHORIZATION, format!("Bearer {value}")),
                None => builder,
            }
        }

        async fn send(state: Shared, value: Value, token: Option<&str>, status: StatusCode) -> Response {
            exchange(router(state), post("application/json", token), value.to_string(), status).await
        }

        fn init() -> Value {
            json!({"jsonrpc":"2.0", "id":1, "method":"initialize"})
        }

        async fn rpc(state: Shared, payload: Value) -> Value {
            let response = send(state, payload, Some(TOKEN), StatusCode::OK).await;
            let bytes = to_bytes(response.into_body(), 64 * 1024).await.unwrap();
            serde_json::from_slice(&bytes).expect("JSON reply")
        }

        async fn call(state: Shared, id: u32, name: &str, arguments: Value) -> Value {
            let params = json!({"name": name, "arguments": arguments});
            rpc(state, json!({"jsonrpc":"2.0", "id":id, "method":"tools/call", "params":params})).await
        }

        fn fleet() -> (Shared, i64) {
            let state = app(true);
            let id = state.db.seed_node("fixture-node", false, "private-node-token");
            let patch = crate::db::NodePatch { country_pin: Some("JP".into()), ..Default::default() };
            assert!(state.db.update_node(id, &patch).expect("fixture region"));
            (state, id)
        }
    }

    @task {
        disabled_endpoint_is_not_found {
            send(app(false), init(), None, StatusCode::NOT_FOUND).await;
            exchange(router(app(false)), post("text/plain", None), "not JSON".into(), StatusCode::NOT_FOUND).await;
        }

        missing_or_invalid_bearer_token_is_unauthorized {
            for token in [None, Some("wrong-token")] {
                send(app(true), init(), token, StatusCode::UNAUTHORIZED).await;
            }
            let mut missing = app(true);
            std::sync::Arc::get_mut(&mut missing).unwrap().mcp.token_hash = None;
            send(missing, init(), None, StatusCode::UNAUTHORIZED).await;
        }

        invalid_origin_and_protocol_headers_are_rejected {
            let mut same_origin = HeaderMap::new();
            same_origin.insert(header::HOST, "rustprobe.example".parse().unwrap());
            same_origin.insert(header::ORIGIN, "https://rustprobe.example".parse().unwrap());
            assert!(valid_origin(&same_origin));

            let service = router(app(true));
            for (token, expected) in [(Some(TOKEN), StatusCode::FORBIDDEN), (None, StatusCode::UNAUTHORIZED)] {
                let request = post("application/json", token)
                    .header(header::HOST, "rustprobe.example")
                    .header(header::ORIGIN, "https://attacker.example");
                exchange(service.clone(), request, init().to_string(), expected).await;
            }
            let version = post("application/json", Some(TOKEN)).header("mcp-protocol-version", "2099-01-01");
            exchange(service, version, init().to_string(), StatusCode::BAD_REQUEST).await;
        }

        initialize_negotiates_a_supported_protocol_version {
            let mut request = init();
            request["params"] = json!({"protocolVersion":"2025-06-18"});
            let body = rpc(app(true), request).await;
            assert_eq!(body["result"]["protocolVersion"], "2025-06-18");
            assert_eq!(body["result"]["capabilities"]["tools"], json!({}));
            assert_eq!(body["result"]["serverInfo"]["name"], "rustprobe-hub");
        }

        initialized_notification_has_no_json_rpc_response {
            let notify = json!({"jsonrpc":"2.0", "method":"notifications/initialized"});
            let accepted = send(app(true), notify, Some(TOKEN), StatusCode::ACCEPTED).await;
            assert!(to_bytes(accepted.into_body(), 1024).await.unwrap().is_empty());
        }

        request_without_id_is_rejected {
            let missing = json!({"jsonrpc":"2.0", "method":"tools/list"});
            send(app(true), missing, Some(TOKEN), StatusCode::BAD_REQUEST).await;
        }

        enabled_endpoint_rejects_non_json_and_malformed_payloads {
            let service = router(app(true));
            for (mime, expected) in [
                ("text/plain", StatusCode::UNSUPPORTED_MEDIA_TYPE),
                ("application/json", StatusCode::BAD_REQUEST),
            ] {
                exchange(service.clone(), post(mime, Some(TOKEN)), "not JSON".into(), expected).await;
            }
        }

        tools_list_contains_only_the_five_read_only_tools {
            let body = rpc(app(true), json!({"jsonrpc":"2.0", "id":2, "method":"tools/list"})).await;
            let tools = body["result"]["tools"].as_array().unwrap();
            let names: Vec<_> = tools.iter().filter_map(|tool| tool["name"].as_str()).collect();
            assert_eq!(
                names,
                ["list_nodes", "get_node_detail", "get_ping_matrix", "get_unlock_status", "get_recent_alerts"]
            );
        }

        tools_call_returns_node_data_without_credentials_or_addresses {
            let (state, id) = fleet();
            let body = call(state, 3, "get_node_detail", json!({"node_id":id})).await;
            assert_eq!(body["result"]["isError"], false);
            assert_eq!(body["result"]["structuredContent"]["name"], "fixture-node");
            assert_eq!(body["result"]["structuredContent"]["region"], "JP");
            assert_eq!(body["result"]["structuredContent"].get("token"), None);
            assert_eq!(body["result"]["structuredContent"].get("ip"), None);
        }

        tools_call_supports_fleet_ping_unlock_and_bounded_alert_queries {
            let (app, _) = fleet();
            // A sparse restored history must be trimmed by row count, not ID range.
            app.db.execute_for_test("
                WITH RECURSIVE seed(n) AS (VALUES(1) UNION ALL SELECT n+1 FROM seed WHERE n < 499)
                INSERT INTO alert_log(id, created_at, event) SELECT 2*n, n, 'old' FROM seed;
            ");
            for title in ["mcp-first", "mcp-second"] {
                app.db
                    .insert_alert_log(&crate::db::AlertLogInput {
                        event: "offline",
                        node_name: "fixture-node",
                        channel_id: 1,
                        channel_name: "test",
                        channel_kind: "webhook",
                        title,
                        message: "test alert",
                        status: "sent",
                        http_code: 200,
                        error_msg: "",
                        route_tag: "",
                    })?;
            }

            assert!(app.db.alert_log(2)?.is_none());
            assert!(app.db.alert_log(4)?.is_some());
            assert_eq!(app.db.alert_logs(500)?.len(), 500);
            for (name, path, expected) in [
                ("list_nodes", "/0/id", json!(1)),
                ("get_ping_matrix", "/nodes/0/node_id", json!(1)),
                ("get_unlock_status", "/0/name", json!("fixture-node")),
            ] {
                let body = call(app.clone(), 7, name, json!({})).await;
                let reply = &body["result"];
                assert_eq!(reply["isError"], false, "{name}");
                assert_eq!(reply["structuredContent"].pointer(path), Some(&expected), "{name}");
                assert_eq!(reply["content"][0]["text"], reply["structuredContent"].to_string(), "{name}");
            }
            let recent = call(app, 7, "get_recent_alerts", json!({"limit": 1})).await;
            assert_eq!(recent["result"]["isError"], false, "get_recent_alerts");
            assert_eq!(recent["result"]["structuredContent"].as_array().unwrap().len(), 1);
            assert_eq!(recent["result"]["structuredContent"][0]["title"], "mcp-second");
        }

        recent_alerts_hide_observed_addresses_without_changing_the_audit_log {
            let (state, _) = fleet();
            for (event, message) in [
                ("rbl", "节点公网 IP 203.0.113.7 被列入黑名单：fixture"),
                ("login", "passkey · 来自 192.0.2.14"),
                ("ssh", "节点「fixture-node」观察到 root 账号成功通过 SSH 登录，来源 IP 2001:db8::10"),
                ("offline", "最后上报 12:00"),
            ] {
                state.db.insert_alert_log(&crate::db::AlertLogInput {
                    event, node_name: "fixture-node", channel_id: 1, channel_name: "test",
                    channel_kind: "webhook", title: event, message, status: "sent",
                    http_code: 200, error_msg: "", route_tag: "",
                })?;
            }
            let before = serde_json::to_value(state.db.alert_logs(4)?)?;
            let body = call(state.clone(), 8, "get_recent_alerts", json!({})).await;
            let result = &body["result"];
            let logs = &result["structuredContent"];
            assert_eq!(logs[0], before[0]);
            assert_eq!(logs[1]["event"], "ssh");
            assert_eq!(logs[2]["event"], "login");
            assert_eq!(logs[3]["event"], "rbl");
            assert_eq!(result["content"][0]["text"], logs.to_string());
            for address in ["192.0.2.14", "2001:db8::10", "203.0.113.7"] {
                assert!(!body.to_string().contains(address));
            }
            assert_eq!(serde_json::to_value(state.db.alert_logs(4)?)?, before);
        }

        unknown_tool_returns_a_tool_error {
            let body = call(app(true), 4, "run_command", json!({})).await;
            assert_eq!(body["error"]["code"], -32602);
            assert!(body["error"]["message"].as_str().unwrap().contains("Unknown tool"));
        }
    }

    @check {
        tool_rate_limit_bounds_a_minute_and_resets {
            let start = Instant::now();
            let mut window = WindowBudget::default();
            for _ in 0..MCP_REQUESTS_PER_MINUTE {
                assert!(admit_request(&mut window, start));
            }
            assert!(!admit_request(&mut window, start));
            assert!(admit_request(&mut window, start + Duration::from_secs(60)));
        }
    }
}
