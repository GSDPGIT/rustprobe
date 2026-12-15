//! Stateless, read-only MCP HTTP endpoint.

use crate::api::endpoint::*;
use std::{
    sync::{Mutex, OnceLock},
    time::{Duration, Instant},
};

use axum::body::Bytes;
use sha2::{Digest, Sha256};

use crate::{
    agent_ws::{self, Agent, Report},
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
            .map(|token| Sha256::digest(token.as_bytes()).into());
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
            let result = tokio::task::spawn_blocking(move || (tool.run)(&app, &args))
                .await
                .unwrap_or_else(|_| Err("Hub query failed".into()));
            match result {
                Ok(value) => json!({
                    "content": [{"type": "text", "text": value.to_string()}],
                    "structuredContent": value,
                    "isError": false,
                }),
                Err(message) => json!({"content": [{"type": "text", "text": message}], "isError": true}),
            }
        }
        _ => return rpc_error(id, -32601, "Method not found"),
    };

    Json(json!({"jsonrpc": "2.0", "id": id, "result": result})).into_response()
}

impl Config {
    fn check(&self, headers: &HeaderMap) -> Result<(), StatusCode> {
        if !self.enabled {
            return Err(StatusCode::NOT_FOUND);
        }
        let (expected, token) =
            self.token_hash.as_ref().zip(agent_ws::bearer(headers)).ok_or(StatusCode::UNAUTHORIZED)?;
        let actual = Sha256::digest(token.as_bytes());
        if !constant_time_eq(expected, &actual) {
            return Err(StatusCode::UNAUTHORIZED);
        }
        if !valid_origin(headers) {
            return Err(StatusCode::FORBIDDEN);
        }
        if !valid_protocol_header(headers) {
            return Err(StatusCode::BAD_REQUEST);
        }
        headers
            .get(header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.split(';').next())
            .filter(|kind| kind.trim().eq_ignore_ascii_case("application/json"))
            .map(|_| ())
            .ok_or(StatusCode::UNSUPPORTED_MEDIA_TYPE)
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
    let Some(origin) = headers.get(axum::http::header::ORIGIN) else { return true };
    let Some(host) = headers.get(axum::http::header::HOST).and_then(|value| value.to_str().ok()) else {
        return false;
    };
    let Ok(origin) = origin.to_str() else { return false };
    let Ok(origin) = reqwest::Url::parse(origin) else { return false };
    if !matches!(origin.scheme(), "http" | "https")
        || !origin.username().is_empty()
        || origin.password().is_some()
        || origin.path() != "/"
        || origin.query().is_some()
        || origin.fragment().is_some()
    {
        return false;
    }
    let Ok(request_origin) = reqwest::Url::parse(&format!("{}://{}", origin.scheme(), host)) else {
        return false;
    };
    origin.host_str().is_some_and(|origin_host| {
        request_origin.username().is_empty()
            && request_origin.password().is_none()
            && origin_host.eq_ignore_ascii_case(request_origin.host_str().unwrap_or_default())
            && origin.port_or_known_default() == request_origin.port_or_known_default()
    })
}

fn constant_time_eq(expected: &[u8; 32], actual: &[u8]) -> bool {
    if actual.len() != expected.len() {
        return false;
    }
    expected.iter().zip(actual).fold(0u8, |diff, (a, b)| diff | (a ^ b)) == 0
}

fn rpc_error(id: Value, code: i32, message: &str) -> Response {
    Json(json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": message}})).into_response()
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
                .latency_matrix(24, true, Utc::now().timestamp())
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
            hub.db.alert_logs(count).map(|logs| json!(logs)).map_err(|_| "Recent alert query failed".into())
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

fn project_fleet(app: &App, project: fn(&Node, Option<&Agent>) -> Value) -> Result<Value, String> {
    let nodes = app.db.nodes().map_err(|_| "Node query failed".to_owned())?;
    let agents = app.agents();
    let projected = nodes.iter().map(|node| project(node, agents.get(&node.id)));
    Ok(Value::Array(projected.collect()))
}

fn node_status(node: &Node, online: bool) -> Value {
    json!({"id": node.id, "name": node.name, "region": node.region(), "online": online})
}

fn usage(report: Option<&Report>, used: &str, total: &str, fallback: i64) -> Value {
    let size = report.and_then(|r| r.figure(total)).and_then(serde_json::Number::as_i64);
    json!({"used": figure(report, used), "total": size.unwrap_or(fallback)})
}

fn summary(node: &Node, agent: Option<&Agent>) -> Value {
    let mut status = node_status(node, agent.is_some());
    let report = agent.and_then(|live| live.metrics.as_deref());
    status["cpu"] = figure(report, "cpu");
    status["mem"] = usage(report, "mem_used", "mem_total", node.mem_total);
    status["disk"] = usage(report, "disk_used", "disk_total", node.disk_total);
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
    let agents = app.agents();
    let agent = agents.get(&id);
    let report = agent.and_then(|agent| agent.metrics.as_deref());
    let mut output = node_status(&node, agent.is_some());
    let mut memory = usage(report, "mem_used", "mem_total", node.mem_total);
    memory["swap_used"] = figure(report, "swap_used");
    memory["swap_total"] = json!(figure(report, "swap_total").as_i64().unwrap_or(node.swap_total));
    let mut disk = usage(report, "disk_used", "disk_total", node.disk_total);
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

fn unlocks(node: &Node, live: Option<&Agent>) -> Value {
    let report = live.and_then(|agent| agent.metrics.as_deref());
    let entries = report.and_then(Report::unlocks).unwrap_or_default();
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

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{
        body::{to_bytes, Body},
        http::{header, Request},
        Router,
    };
    use tower::ServiceExt;

    const TOKEN: &str = "mcp-test-token";

    fn app(enabled: bool) -> Shared {
        let mut app = crate::App::for_test(crate::db::Db::memory());
        app.mcp = Config { enabled, token_hash: Some(Sha256::digest(TOKEN.as_bytes()).into()) };
        std::sync::Arc::new(app)
    }

    fn router(app: Shared) -> Router {
        Router::new().route("/mcp", axum::routing::post(handle)).with_state(app)
    }

    fn post(mime: &str, token: Option<&str>) -> axum::http::request::Builder {
        let builder = Request::builder().method("POST").uri("/mcp").header(header::CONTENT_TYPE, mime);
        match token {
            Some(value) => builder.header(header::AUTHORIZATION, format!("Bearer {value}")),
            None => builder,
        }
    }

    async fn send(app: Shared, value: Value, token: Option<&str>) -> Response {
        let body = Body::from(value.to_string());
        let request = post("application/json", token).body(body).unwrap();
        router(app).oneshot(request).await.unwrap()
    }

    async fn json_body(response: axum::response::Response) -> Value {
        serde_json::from_slice(&to_bytes(response.into_body(), 64 * 1024).await.unwrap()).unwrap()
    }

    #[tokio::test]
    async fn disabled_endpoint_is_not_found() {
        let response = send(app(false), json!({"jsonrpc":"2.0", "id":1, "method":"initialize"}), None).await;
        assert_eq!(response.status(), StatusCode::NOT_FOUND);

        let malformed = post("text/plain", None).body(Body::from("not JSON")).expect("valid test request");
        assert_eq!(router(app(false)).oneshot(malformed).await.unwrap().status(), StatusCode::NOT_FOUND);
    }

    #[test]
    fn tool_rate_limit_bounds_a_minute_and_resets() {
        let start = Instant::now();
        let mut window = WindowBudget::default();
        for _ in 0..MCP_REQUESTS_PER_MINUTE {
            assert!(admit_request(&mut window, start));
        }
        assert!(!admit_request(&mut window, start));
        assert!(admit_request(&mut window, start + Duration::from_secs(60)));
    }

    #[tokio::test]
    async fn missing_or_invalid_bearer_token_is_unauthorized() {
        let request = json!({"jsonrpc":"2.0", "id":1, "method":"initialize"});
        assert_eq!(send(app(true), request.clone(), None).await.status(), StatusCode::UNAUTHORIZED);
        assert_eq!(send(app(true), request, Some("wrong-token")).await.status(), StatusCode::UNAUTHORIZED);

        let mut missing_config = app(true);
        std::sync::Arc::get_mut(&mut missing_config).unwrap().mcp.token_hash = None;
        assert_eq!(
            send(missing_config, json!({"jsonrpc":"2.0", "id":1, "method":"initialize"}), None)
                .await
                .status(),
            StatusCode::UNAUTHORIZED
        );
    }

    #[tokio::test]
    async fn invalid_origin_and_protocol_headers_are_rejected() {
        let mut same_origin = HeaderMap::new();
        same_origin.insert(header::HOST, "rustprobe.example".parse().unwrap());
        same_origin.insert(header::ORIGIN, "https://rustprobe.example".parse().unwrap());
        assert!(valid_origin(&same_origin));

        let request = json!({"jsonrpc":"2.0", "id":1, "method":"initialize"});
        let router = router(app(true));
        let origin = post("application/json", Some(TOKEN))
            .header(header::HOST, "rustprobe.example")
            .header(header::ORIGIN, "https://attacker.example")
            .body(Body::from(request.to_string()))
            .expect("valid test request");
        assert_eq!(router.clone().oneshot(origin).await.unwrap().status(), StatusCode::FORBIDDEN);

        let missing_token_origin = post("application/json", None)
            .header(header::HOST, "rustprobe.example")
            .header(header::ORIGIN, "https://attacker.example")
            .body(Body::from(request.to_string()))
            .expect("valid test request");
        assert_eq!(
            router.clone().oneshot(missing_token_origin).await.unwrap().status(),
            StatusCode::UNAUTHORIZED
        );

        let version = post("application/json", Some(TOKEN))
            .header("mcp-protocol-version", "2099-01-01")
            .body(Body::from(request.to_string()))
            .expect("valid test request");
        assert_eq!(router.oneshot(version).await.unwrap().status(), StatusCode::BAD_REQUEST);
    }

    #[tokio::test]
    async fn initialize_negotiates_a_supported_protocol_version() {
        let response = send(
            app(true),
            json!({"jsonrpc":"2.0", "id":1, "method":"initialize", "params":{"protocolVersion":"2025-06-18"}}),
            Some(TOKEN),
        )
        .await;
        assert_eq!(response.status(), StatusCode::OK);
        let body = json_body(response).await;
        assert_eq!(body["result"]["protocolVersion"], "2025-06-18");
        assert_eq!(body["result"]["capabilities"]["tools"], json!({}));
        assert_eq!(body["result"]["serverInfo"]["name"], "rustprobe-hub");
    }

    #[tokio::test]
    async fn initialized_notification_has_no_json_rpc_response() {
        let response =
            send(app(true), json!({"jsonrpc":"2.0", "method":"notifications/initialized"}), Some(TOKEN))
                .await;
        assert_eq!(response.status(), StatusCode::ACCEPTED);
        assert!(to_bytes(response.into_body(), 1024).await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn request_without_id_is_rejected() {
        let response = send(app(true), json!({"jsonrpc":"2.0", "method":"tools/list"}), Some(TOKEN)).await;
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    }

    #[tokio::test]
    async fn enabled_endpoint_rejects_non_json_and_malformed_payloads() {
        let router = router(app(true));
        let non_json =
            post("text/plain", Some(TOKEN)).body(Body::from("not JSON")).expect("valid test request");
        assert_eq!(
            router.clone().oneshot(non_json).await.unwrap().status(),
            StatusCode::UNSUPPORTED_MEDIA_TYPE
        );

        let malformed =
            post("application/json", Some(TOKEN)).body(Body::from("not JSON")).expect("valid test request");
        assert_eq!(router.oneshot(malformed).await.unwrap().status(), StatusCode::BAD_REQUEST);
    }

    #[tokio::test]
    async fn tools_list_contains_only_the_five_read_only_tools() {
        let response =
            send(app(true), json!({"jsonrpc":"2.0", "id":2, "method":"tools/list"}), Some(TOKEN)).await;
        let body = json_body(response).await;
        let tools = body["result"]["tools"].as_array().unwrap();
        let names: Vec<_> = tools.iter().filter_map(|tool| tool["name"].as_str()).collect();
        assert_eq!(
            names,
            ["list_nodes", "get_node_detail", "get_ping_matrix", "get_unlock_status", "get_recent_alerts"]
        );
    }

    #[tokio::test]
    async fn tools_call_returns_node_data_without_credentials_or_addresses() {
        let app = app(true);
        let id = app.db.seed_node("fixture-node", false, "private-node-token");
        app.db
            .update_node(id, &crate::db::NodePatch { country_pin: Some("JP".into()), ..Default::default() })
            .unwrap();
        let response = send(
            app.clone(),
            json!({"jsonrpc":"2.0", "id":3, "method":"tools/call", "params":{"name":"get_node_detail", "arguments":{"node_id":id}}}),
            Some(TOKEN),
        )
        .await;
        let body = json_body(response).await;
        assert_eq!(body["result"]["isError"], false);
        assert_eq!(body["result"]["structuredContent"]["name"], "fixture-node");
        assert_eq!(body["result"]["structuredContent"]["region"], "JP");
        assert_eq!(body["result"]["structuredContent"].get("token"), None);
        assert_eq!(body["result"]["structuredContent"].get("ip"), None);
    }

    #[tokio::test]
    async fn tools_call_supports_fleet_ping_unlock_and_bounded_alert_queries() {
        let app = app(true);
        let id = app.db.seed_node("fixture-node", false, "private-node-token");
        app.db
            .update_node(id, &crate::db::NodePatch { country_pin: Some("JP".into()), ..Default::default() })
            .unwrap();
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
                })
                .unwrap();
        }

        for (name, arguments) in [
            ("list_nodes", json!({})),
            ("get_ping_matrix", json!({})),
            ("get_unlock_status", json!({})),
            ("get_recent_alerts", json!({"limit": 1})),
        ] {
            let response = send(
                app.clone(),
                json!({"jsonrpc":"2.0", "id":7, "method":"tools/call", "params":{"name":name, "arguments":arguments}}),
                Some(TOKEN),
            )
            .await;
            let body = json_body(response).await;
            assert_eq!(body["result"]["isError"], false, "{name}");
            match name {
                "list_nodes" => assert_eq!(body["result"]["structuredContent"][0]["id"], 1),
                "get_ping_matrix" => {
                    assert_eq!(body["result"]["structuredContent"]["nodes"][0]["node_id"], 1)
                }
                "get_unlock_status" => {
                    assert_eq!(body["result"]["structuredContent"][0]["name"], "fixture-node")
                }
                "get_recent_alerts" => {
                    assert_eq!(body["result"]["structuredContent"].as_array().unwrap().len(), 1)
                }
                _ => unreachable!(),
            }
        }
    }

    #[tokio::test]
    async fn unknown_tool_returns_a_tool_error() {
        let response = send(
            app(true),
            json!({"jsonrpc":"2.0", "id":4, "method":"tools/call", "params":{"name":"run_command", "arguments":{}}}),
            Some(TOKEN),
        )
        .await;
        let body = json_body(response).await;
        assert_eq!(body["error"]["code"], -32602);
        assert!(body["error"]["message"].as_str().unwrap().contains("Unknown tool"));
    }
}
