//! Native Dynamic DNS (DDNS) engine (v5.0 C11).
//!
//! Automatically synchronizes node public IPv4 / IPv6 addresses to Cloudflare,
//! DNSPod, Aliyun DNS (RFC 3986 + HMAC-SHA1 RPC signature), or custom HTTPS
//! Webhooks whenever an agent connects or changes exit/interface IP.

use crate::api::endpoint::*;
use reqwest::{RequestBuilder, Response as ProviderResponse};
use std::{
    collections::BTreeMap,
    net::{IpAddr, Ipv4Addr, Ipv6Addr},
    time::{Duration, Instant},
};

use anyhow::{anyhow, bail, Result};
use base64::engine::general_purpose::STANDARD as BASE64_STD;
use base64::Engine as _;
use ring::hmac;

use crate::api::{answer, err, reply, App, BodyResult, Shared};
use crate::auth::Admin;
use crate::db::{DdnsRuleInput, DdnsRuleRow, Node};
use crate::netdiag::{is_public_ip, is_public_ipv4};

const DDNS_TIMEOUT: Duration = Duration::from_secs(10);

const RECONCILE_SECS: i64 = 300;
const PEER_TTL: Duration = Duration::from_secs(86_400);
static DNS_UPDATE: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(1);

pub struct ObservedPeer {
    v4: Option<(Ipv4Addr, std::time::Instant)>,
    v6: Option<(Ipv6Addr, std::time::Instant)>,
}

pub fn trusted_observed_address(peer: IpAddr, headers: &axum::http::HeaderMap) -> Option<IpAddr> {
    use std::sync::OnceLock;

    static TRUSTED: OnceLock<Vec<IpAddr>> = OnceLock::new();
    let trusted = TRUSTED.get_or_init(|| {
        std::env::var("RUSTPROBE_DDNS_PROXY_IPS")
            .unwrap_or_default()
            .split(',')
            .filter_map(|address| address.trim().parse::<IpAddr>().ok())
            .map(|address| address.to_canonical())
            .collect()
    });
    let peer = peer.to_canonical();
    if crate::auth::has_conflicting_ip_headers(headers) {
        return None;
    }
    if !trusted.contains(&peer) {
        // Fail closed when forwarding headers indicate an untrusted reverse proxy/CDN hop
        // so the proxy's own public IP never overwrites a node's DDNS record.
        let proxied =
            [crate::auth::CLIENT_IP, "x-forwarded-for", "cf-connecting-ip", "x-real-ip", "forwarded"]
                .iter()
                .any(|name| headers.contains_key(*name));
        if proxied {
            static WARNED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
            if !WARNED.swap(true, std::sync::atomic::Ordering::Relaxed) {
                tracing::warn!(
                    peer = %peer,
                    "DDNS ignored peer IP behind untrusted proxy headers; configure RUSTPROBE_DDNS_PROXY_IPS to trust your reverse proxy"
                );
            }
            return None;
        }
        return is_public_ip(peer).then_some(peer);
    }
    // The explicitly trusted proxy must replace this header, not append to it.
    let mut values = headers.get_all(crate::auth::CLIENT_IP).iter();
    let observed = values.next()?.to_str().ok()?.trim().parse::<IpAddr>().ok()?.to_canonical();
    (values.next().is_none() && is_public_ip(observed)).then_some(observed)
}

pub fn observe_peer(app: &App, id: i64, ip: IpAddr) -> bool {
    let ip = ip.to_canonical();
    if !is_public_ip(ip) {
        return false;
    }
    let mut peers = crate::db::lock(&app.fleet.peers);
    let peer = peers.entry(id).or_insert(ObservedPeer { v4: None, v6: None });
    let now = std::time::Instant::now();
    match ip {
        IpAddr::V4(ip) => remember_peer(&mut peer.v4, ip, now),
        IpAddr::V6(ip) => remember_peer(&mut peer.v6, ip, now),
    }
}

fn remember_peer<T: Copy + Eq>(
    slot: &mut Option<(T, std::time::Instant)>,
    ip: T,
    now: std::time::Instant,
) -> bool {
    let changed = slot.is_none_or(|(last, at)| last != ip || now.duration_since(at) >= PEER_TTL);
    *slot = Some((ip, now));
    changed
}

fn dns_addresses(app: &App, node: &Node) -> (Option<Ipv4Addr>, Option<Ipv6Addr>) {
    let peers = crate::db::lock(&app.fleet.peers);
    let peer = peers.get(&node.id);
    let ipv4 = if node.ipv4_pin.trim().is_empty() {
        peer.and_then(|p| p.v4).filter(|(_, at)| at.elapsed() < PEER_TTL).map(|(ip, _)| ip)
    } else {
        node.ipv4_pin.trim().parse().ok().filter(|ip| is_public_ipv4(*ip))
    };
    let ipv6 = if node.ipv6_pin.trim().is_empty() {
        peer.and_then(|p| p.v6).filter(|(_, at)| at.elapsed() < PEER_TTL).map(|(ip, _)| ip)
    } else {
        node.ipv6_pin.trim().parse().ok().filter(|ip| is_public_ip(IpAddr::V6(*ip)))
    };
    (ipv4, ipv6)
}

/// RFC 3986 percent-encoding required by Aliyun OpenAPI RPC signatures.
pub fn rfc3986_encode(input: &str) -> String {
    let mut out = String::with_capacity(input.len() + 8);
    for &b in input.as_bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// Builds a signed Aliyun Alidns OpenAPI query string using `HMAC-SHA1`.
pub fn build_aliyun_signed_query(
    access_key_id: &str,
    access_key_secret: &str,
    extra_params: &[(&str, &str)],
    timestamp: &str,
    nonce: &str,
) -> String {
    let mut params: BTreeMap<&str, &str> = BTreeMap::new();
    params.insert("Format", "JSON");
    params.insert("Version", "2015-01-09");
    params.insert("AccessKeyId", access_key_id);
    params.insert("SignatureMethod", "HMAC-SHA1");
    params.insert("Timestamp", timestamp);
    params.insert("SignatureVersion", "1.0");
    params.insert("SignatureNonce", nonce);
    for &(k, v) in extra_params {
        params.insert(k, v);
    }

    let canonical: String = params
        .iter()
        .map(|(k, v)| format!("{}={}", rfc3986_encode(k), rfc3986_encode(v)))
        .collect::<Vec<_>>()
        .join("&");

    let string_to_sign = format!("GET&%2F&{}", rfc3986_encode(&canonical));
    let signing_key = format!("{access_key_secret}&");
    let key = hmac::Key::new(hmac::HMAC_SHA1_FOR_LEGACY_USE_ONLY, signing_key.as_bytes());
    let sig = BASE64_STD.encode(hmac::sign(&key, string_to_sign.as_bytes()).as_ref());
    format!("{canonical}&Signature={}", rfc3986_encode(&sig))
}

fn split_sub_and_root<'a>(fqdn: &'a str, explicit_root: &'a str) -> Result<(&'a str, &'a str)> {
    let fqdn = fqdn.trim().trim_end_matches('.');
    let root = explicit_root.trim().trim_end_matches('.');
    if !root.is_empty() {
        if fqdn.eq_ignore_ascii_case(root) {
            return Ok(("@", root));
        }
        let suffix = format!(".{root}");
        if let Some(split) = fqdn.len().checked_sub(suffix.len()).filter(|&split| split > 0) {
            if fqdn.get(split..).is_some_and(|tail| tail.eq_ignore_ascii_case(&suffix)) {
                return Ok((&fqdn[..split], root));
            }
        }
        return Ok((fqdn, root));
    }
    let parts: Vec<&str> = fqdn.split('.').collect();
    if parts.len() < 2 {
        bail!("invalid record_name: {fqdn}");
    }
    if parts.len() == 2 {
        return Ok(("@", fqdn));
    }
    let root_start = fqdn.rmatch_indices('.').nth(1).map(|(idx, _)| idx + 1).unwrap_or(0);
    let sub = fqdn[..root_start.saturating_sub(1)].trim();
    Ok((if sub.is_empty() { "@" } else { sub }, &fqdn[root_start..]))
}

// All providers share the send deadline and URL redaction. The outer
// per-record timeout continues to bound the body and multi-request work.
async fn dispatch(request: RequestBuilder, label: &str) -> Result<ProviderResponse> {
    tokio::time::timeout(DDNS_TIMEOUT, request.send())
        .await
        .map_err(|_| anyhow!("{label} timeout"))?
        .map_err(|err| err.without_url().into())
}

async fn provider_json(request: RequestBuilder, label: &str) -> Result<Value> {
    let response = dispatch(request, label).await?;
    response.json().await.map_err(|err| err.without_url().into())
}

struct Update<'a> {
    rule: &'a DdnsRuleRow,
    rtype: &'static str,
    ip: &'a str,
}

impl Update<'_> {
    async fn cloudflare(&self, http: &reqwest::Client) -> Result<()> {
        let zone = self.rule.zone_id.trim();
        if zone.is_empty() {
            bail!("Cloudflare DDNS 需要填写 Zone ID");
        }
        let name = self.rule.record_name.trim();
        let token = self.rule.token.trim();
        let base = format!("https://api.cloudflare.com/client/v4/zones/{}/dns_records", rfc3986_encode(zone));
        let url = format!("{base}?type={}&name={}", rfc3986_encode(self.rtype), rfc3986_encode(name));
        let list = provider_json(http.get(url).bearer_auth(token), "Cloudflare API").await?;
        if list["success"].as_bool() != Some(true) {
            bail!("Cloudflare 查询记录失败");
        }
        let existing = list["result"].as_array().and_then(|rows| rows.first());
        let (write, label, failure) = match existing {
            Some(record) => {
                let id = record["id"].as_str().ok_or_else(|| anyhow!("Cloudflare record missing id"))?;
                if record["content"].as_str() == Some(self.ip) {
                    return Ok(());
                }
                let update = http.put(format!("{base}/{}", rfc3986_encode(id)));
                (update, "Cloudflare update", "Cloudflare 更新记录失败")
            }
            None => (http.post(base), "Cloudflare create", "Cloudflare 创建记录失败"),
        };
        let payload = json!({
            "type": self.rtype,
            "name": name,
            "content": self.ip,
            "ttl": existing.and_then(|row| row["ttl"].as_u64()).unwrap_or(60),
            "proxied": existing.and_then(|row| row["proxied"].as_bool()).unwrap_or(false),
        });
        let receipt = provider_json(write.bearer_auth(token).json(&payload), label).await?;
        anyhow::ensure!(receipt["success"].as_bool() == Some(true), "{failure}");
        Ok(())
    }

    async fn dnspod(&self, http: &reqwest::Client) -> Result<()> {
        let (sub, domain) = split_sub_and_root(&self.rule.record_name, &self.rule.zone_id)?;
        let mut form = vec![
            ("login_token", self.rule.token.trim()),
            ("format", "json"),
            ("domain", domain),
            ("sub_domain", sub),
            ("record_type", self.rtype),
        ];
        let post = |action| http.post(format!("https://dnsapi.cn/Record.{action}"));
        let list = provider_json(post("List").form(&form), "DNSPod").await?;
        let (action, label, failure) = match list["records"].as_array().and_then(|rows| rows.first()) {
            Some(record) => {
                if record["value"].as_str() == Some(self.ip) {
                    return Ok(());
                }
                form.insert(3, ("record_id", record["id"].as_str().unwrap_or("")));
                form.push(("record_line_id", record["line_id"].as_str().unwrap_or("0")));
                ("Modify", "DNSPod modify", "DNSPod 修改记录失败")
            }
            None => {
                form.push(("record_line", "默认"));
                ("Create", "DNSPod create", "DNSPod 创建记录失败")
            }
        };
        form.push(("value", self.ip));
        let result = provider_json(post(action).form(&form), label).await?;
        anyhow::ensure!(result.pointer("/status/code").and_then(Value::as_str) == Some("1"), "{failure}");
        Ok(())
    }

    async fn aliyun(&self, http: &reqwest::Client) -> Result<()> {
        let token = self.rule.token.trim();
        let (id, secret) = token.split_once(':').unwrap_or((&self.rule.zone_id, token));
        let (id, secret) = (id.trim(), secret.trim());
        if id.is_empty() || secret.is_empty() {
            bail!("阿里云 DDNS 需要 AccessKeyId（填在 Zone ID 或以 id:secret 形式填在 Token）");
        }
        let time = Utc::now().format("%Y-%m-%dT%H:%M:%SZ").to_string();
        let signed = |args: &[(&str, &str)]| {
            let nonce = hex::encode(rand::random::<[u8; 8]>());
            let query = build_aliyun_signed_query(id, secret, args, &time, &nonce);
            http.get(format!("https://alidns.aliyuncs.com/?{query}"))
        };
        let lookup = signed(&[
            ("Action", "DescribeSubDomainRecords"),
            ("SubDomain", self.rule.record_name.trim()),
            ("Type", self.rtype),
        ]);
        let description = provider_json(lookup, "Aliyun DNS").await?;
        if let Some(code) = description["Code"].as_str() {
            bail!("阿里云查询失败: {code}");
        }
        let first = description
            .pointer("/DomainRecords/Record")
            .and_then(Value::as_array)
            .and_then(|rows| rows.first());
        let (action, target, rr) = match first {
            Some(row) => {
                if row["Value"].as_str() == Some(self.ip) {
                    return Ok(());
                }
                let record = row["RecordId"].as_str().ok_or_else(|| anyhow!("Aliyun RecordId missing"))?;
                ("UpdateDomainRecord", ("RecordId", record), row["RR"].as_str().unwrap_or("@"))
            }
            None => {
                let (rr, root) = split_sub_and_root(&self.rule.record_name, "")?;
                ("AddDomainRecord", ("DomainName", root), rr)
            }
        };
        let write =
            signed(&[("Action", action), target, ("RR", rr), ("Type", self.rtype), ("Value", self.ip)]);
        let receipt = provider_json(write, "Aliyun DNS update").await?;
        match receipt["Code"].as_str() {
            Some(code) => bail!("阿里云更新失败: {code}"),
            None => Ok(()),
        }
    }

    async fn webhook(&self, ipv4: &str, ipv6: &str) -> Result<()> {
        let template = match self.rule.token.trim() {
            "" => self.rule.zone_id.trim(),
            url => url,
        };
        let name = self.rule.record_name.trim();
        let rendered = template
            .replace("{{ip}}", &rfc3986_encode(self.ip))
            .replace("{{ipv4}}", &rfc3986_encode(ipv4))
            .replace("{{ipv6}}", &rfc3986_encode(ipv6))
            .replace("{{domain}}", &rfc3986_encode(name))
            .replace("{{type}}", self.rtype);
        let endpoint = crate::egress::public_https_url(&rendered)
            .ok_or_else(|| anyhow!("Webhook DDNS 仅允许公网 HTTPS 地址"))?;
        let http = crate::egress::public_client()?;
        let request = if ["{{ip}}", "{{ipv4}}", "{{ipv6}}"].iter().any(|tag| template.contains(tag)) {
            http.get(endpoint)
        } else {
            http.post(endpoint).json(&json!({
                "domain": name, "type": self.rtype, "ip": self.ip,
                "ipv4": ipv4, "ipv6": ipv6,
            }))
        };
        let status = dispatch(request, "Webhook DDNS").await?.status();
        anyhow::ensure!(status.is_success(), "Webhook DDNS 返回 HTTP {}", status.as_u16());
        Ok(())
    }
}

async fn execute_rule_sync(app: &App, rule: &DdnsRuleRow) -> Result<(String, String)> {
    let node = app.db.node(rule.node_id)?.ok_or_else(|| anyhow!("关联节点不存在"))?;
    let (observed_v4, observed_v6) = dns_addresses(app, &node);
    let v4 = observed_v4.map(|ip| ip.to_string()).unwrap_or_default();
    let v6 = observed_v6.map(|ip| ip.to_string()).unwrap_or_default();
    let mode = rule.ip_mode.as_str();
    let dual = matches!(mode, "both" | "dual");
    let targets = [("A", v4.as_str(), mode != "ipv6"), ("AAAA", v6.as_str(), dual || mode == "ipv6")];
    let mut synced = Vec::new();
    let mut errors = Vec::new();
    for (rtype, ip, enabled) in targets {
        if !enabled || ip.is_empty() {
            continue;
        }
        let change = Update { rule, rtype, ip };
        let operation = async {
            match rule.provider.as_str() {
                "cloudflare" => change.cloudflare(&app.http).await,
                "dnspod" => change.dnspod(&app.http).await,
                "aliyun" => change.aliyun(&app.http).await,
                "webhook" => change.webhook(&v4, &v6).await,
                _ => Err(anyhow!("不支持的 DDNS 服务商")),
            }
        };
        match tokio::time::timeout(DDNS_TIMEOUT * 3, operation).await {
            Ok(Ok(())) => synced.push(ip.to_owned()),
            Ok(Err(error)) => errors.push(format!("{rtype}: {error}")),
            Err(_) => errors.push(format!("{rtype}: 同步超时")),
        }
    }
    if synced.is_empty() && errors.is_empty() {
        let family = match mode {
            "ipv6" => "IPv6",
            "dual" | "both" => "IPv4/IPv6",
            _ => "IPv4",
        };
        bail!("节点当前无可用公网 {family}");
    }
    Ok((synced.join(","), errors.join("；")))
}

// Every caller holds DNS_UPDATE, and reloads the rule after taking the permit.
async fn sync_rule_and_record(app: &App, id: i64) -> Result<String> {
    let rule = app.db.ddns_rule(id)?.ok_or_else(|| anyhow!("DDNS 规则不存在"))?;
    if !rule.enabled {
        bail!("DDNS 规则已停用");
    }
    let (ips, error) = match execute_rule_sync(app, &rule).await {
        Ok(state) => state,
        Err(error) => (String::new(), error.to_string()),
    };
    app.db.save_ddns_sync_result(rule.id, &ips, Utc::now().timestamp(), &error)?;
    if !error.is_empty() {
        bail!("{error}");
    }
    Ok(ips)
}

pub fn trigger_for_node(app: Shared, node_id: i64) {
    let Ok(permit) = DNS_UPDATE.try_acquire() else { return };
    let Ok(rules) = app.db.ddns_rules_for_node(node_id) else { return };
    if rules.is_empty() {
        return;
    }
    tokio::spawn(async move {
        let _permit = permit;
        for rule in rules {
            let _ = sync_rule_and_record(&app, rule.id).await;
        }
    });
}

pub async fn reconcile(app: Shared) {
    let mut tick = crate::runtime::polling_clock(Duration::from_secs(30));
    loop {
        tick.tick().await;
        {
            let now = Instant::now();
            crate::db::lock(&app.fleet.peers).retain(|_, peer| {
                peer.v4.is_some_and(|(_, at)| now.duration_since(at) < PEER_TTL)
                    || peer.v6.is_some_and(|(_, at)| now.duration_since(at) < PEER_TTL)
            });
        }
        let Ok(rules) = app.db.ddns_rules() else { continue };
        let now = Utc::now().timestamp();
        for rule in rules {
            let interval = if rule.last_error.is_empty() { RECONCILE_SECS } else { 60 };
            if !rule.enabled || now.saturating_sub(rule.last_sync_at) < interval {
                continue;
            }
            let Ok(_permit) = DNS_UPDATE.acquire().await else { return };
            let _ = sync_rule_and_record(&app, rule.id).await;
        }
    }
}

fn default_provider() -> String {
    "cloudflare".into()
}
fn default_ip_mode() -> String {
    "ipv4".into()
}
fn default_enabled() -> bool {
    true
}

#[derive(Deserialize)]
pub struct DdnsRuleBody {
    pub node_id: i64,
    #[serde(default = "default_provider")]
    pub provider: String,
    #[serde(default)]
    pub zone_id: String,
    pub record_name: String,
    #[serde(default)]
    pub token: String,
    #[serde(default = "default_ip_mode")]
    pub ip_mode: String,
    #[serde(default = "default_enabled")]
    pub enabled: bool,
}

fn validate_ddns_body(b: DdnsRuleBody, is_create: bool) -> Result<DdnsRuleInput, Response> {
    if b.node_id <= 0 {
        return Err(answer(StatusCode::BAD_REQUEST, "请选择要绑定的节点"));
    }
    let provider = b.provider.trim().to_ascii_lowercase();
    if !matches!(provider.as_str(), "cloudflare" | "dnspod" | "aliyun" | "webhook") {
        return Err(answer(StatusCode::BAD_REQUEST, "不支持的 DDNS 服务商"));
    }
    let ip_mode = match b.ip_mode.trim().to_ascii_lowercase().as_str() {
        "ipv4" => "ipv4".to_owned(),
        "ipv6" => "ipv6".to_owned(),
        "both" | "dual" => "both".to_owned(),
        _ => return Err(answer(StatusCode::BAD_REQUEST, "ip_mode 必须为 ipv4、ipv6 或 both")),
    };
    let record_name = match crate::netdiag::validate_watch_domain(&b.record_name) {
        Ok(d) => d,
        Err(e) => return Err(answer(StatusCode::BAD_REQUEST, e.to_string())),
    };
    let zone_id = b.zone_id.trim().to_owned();
    let token = b.token.trim().to_owned();
    if zone_id.len() > 256 || token.len() > 1024 {
        return Err(answer(StatusCode::BAD_REQUEST, "Zone ID 或凭据长度超出限制"));
    }
    if is_create && token.is_empty() && !(provider == "webhook" && !zone_id.is_empty()) {
        return Err(answer(StatusCode::BAD_REQUEST, "请填写 DDNS API Token / 密钥"));
    }
    if provider == "webhook" {
        let candidate = if !token.is_empty() { &token } else { &zone_id };
        if !candidate.is_empty() {
            let probe = candidate
                .replace("{{ip}}", "1.1.1.1")
                .replace("{{ipv4}}", "1.1.1.1")
                .replace("{{ipv6}}", "2606:4700::1")
                .replace("{{domain}}", &record_name)
                .replace("{{type}}", "A");
            if crate::egress::public_https_url(probe.trim()).is_none() {
                return Err(answer(StatusCode::BAD_REQUEST, "Webhook DDNS 仅支持公网 HTTPS 地址"));
            }
        }
    }
    Ok(DdnsRuleInput {
        node_id: b.node_id,
        provider,
        zone_id,
        record_name,
        token,
        ip_mode,
        enabled: b.enabled,
    })
}

pub async fn list_ddns_rules(Admin(app): Admin) -> Response {
    reply::json(app.db.ddns_rules())
}

pub async fn save_ddns_rule(
    Admin(app): Admin,
    target: Option<Path<i64>>,
    body: BodyResult<DdnsRuleBody>,
) -> Response {
    let Json(b) = match body {
        Ok(v) => v,
        Err(e) => return answer(StatusCode::BAD_REQUEST, e.body_text()),
    };
    let input = match validate_ddns_body(b, target.is_none()) {
        Ok(v) => v,
        Err(r) => return r,
    };
    if let Some(Path(id)) = target {
        let Ok(Ok(permit)) = tokio::time::timeout(DDNS_TIMEOUT, DNS_UPDATE.acquire()).await else {
            return answer(StatusCode::SERVICE_UNAVAILABLE, "DDNS 同步进行中，请稍后重试");
        };
        let changed = app.db.update_ddns_rule(id, &input);
        drop(permit);
        if input.enabled && matches!(changed, Ok(true)) {
            trigger_for_node(app, input.node_id);
        }
        return crate::api::changed(changed, None);
    }
    let id = match app.db.create_ddns_rule(&input) {
        Ok(id) => id,
        Err(e) => return err(e),
    };
    let row = app.db.ddns_rule(id).ok().flatten();
    if input.enabled {
        trigger_for_node(app.clone(), input.node_id);
    }
    match row {
        Some(r) => Json(r).into_response(),
        None => reply::record(id),
    }
}

pub async fn delete_ddns_rule(Admin(app): Admin, Path(id): Path<i64>) -> Response {
    let Ok(Ok(_permit)) = tokio::time::timeout(DDNS_TIMEOUT, DNS_UPDATE.acquire()).await else {
        return answer(StatusCode::SERVICE_UNAVAILABLE, "DDNS 同步进行中，请稍后重试");
    };
    crate::api::changed(app.db.delete_ddns_rule(id), None)
}

pub async fn sync_ddns_rule_now(Admin(app): Admin, Path(id): Path<i64>) -> Response {
    let Ok(Ok(_permit)) = tokio::time::timeout(DDNS_TIMEOUT, DNS_UPDATE.acquire()).await else {
        return answer(StatusCode::SERVICE_UNAVAILABLE, "DDNS 同步进行中，请稍后重试");
    };
    match sync_rule_and_record(&app, id).await {
        Ok(ip) => Json(serde_json::json!({ "ok": true, "ip": ip })).into_response(),
        Err(e) => answer(StatusCode::BAD_GATEWAY, e.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn aliyun_rpc_signature_and_fqdn_split_are_deterministic() {
        let q = build_aliyun_signed_query(
            "testid",
            "testsecret",
            &[("Action", "DescribeSubDomainRecords"), ("SubDomain", "hk1.example.com")],
            "2026-12-02T00:00:00Z",
            "nonce123",
        );
        assert!(q.contains("AccessKeyId=testid"));
        assert!(q.contains("Signature="));

        assert_eq!(split_sub_and_root("hk1.example.com", "").unwrap(), ("hk1", "example.com"));
        assert_eq!(split_sub_and_root("a.b.example.com", "example.com").unwrap(), ("a.b", "example.com"));
        assert_eq!(split_sub_and_root("example.com", "example.com").unwrap(), ("@", "example.com"));
    }

    #[test]
    fn untrusted_proxy_headers_fail_closed_while_direct_public_peer_passes() {
        let public_peer: IpAddr = "93.184.216.34".parse().unwrap();
        let empty = axum::http::HeaderMap::new();
        assert_eq!(trusted_observed_address(public_peer, &empty), Some(public_peer));

        let mut proxied = axum::http::HeaderMap::new();
        proxied.insert("x-forwarded-for", "1.1.1.1".parse().unwrap());
        assert_eq!(trusted_observed_address(public_peer, &proxied), None);
    }
}
