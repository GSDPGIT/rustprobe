//! Native Dynamic DNS (DDNS) engine (v5.0 C11).
//!
//! Automatically synchronizes node public IPv4 / IPv6 addresses to Cloudflare,
//! DNSPod, Aliyun DNS (RFC 3986 + HMAC-SHA1 RPC signature), or custom HTTPS
//! Webhooks whenever an agent connects or changes exit/interface IP.

use std::collections::BTreeMap;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::time::Duration;

use anyhow::{anyhow, bail, Result};
use axum::extract::Path;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;
use base64::engine::general_purpose::STANDARD as BASE64_STD;
use base64::Engine as _;
use chrono::Utc;
use ring::hmac;
use serde::Deserialize;

use crate::api::{answer, err, App, BodyResult, Shared};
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
        std::env::var("MONITOR_DDNS_PROXY_IPS")
            .unwrap_or_default()
            .split(',')
            .filter_map(|address| address.trim().parse::<IpAddr>().ok())
            .map(|address| address.to_canonical())
            .collect()
    });
    let peer = peer.to_canonical();
    if !trusted.contains(&peer) {
        // Fail closed when forwarding headers indicate an untrusted reverse proxy/CDN hop
        // so the proxy's own public IP never overwrites a node's DDNS record.
        let proxied = [
            "x-rustprobe-client-ip",
            "x-lee-probe-client-ip",
            "x-forwarded-for",
            "cf-connecting-ip",
            "x-real-ip",
            "forwarded",
        ]
        .iter()
        .any(|name| headers.contains_key(*name));
        if proxied {
            static WARNED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
            if !WARNED.swap(true, std::sync::atomic::Ordering::Relaxed) {
                tracing::warn!(
                    peer = %peer,
                    "DDNS ignored peer IP behind untrusted proxy headers; configure MONITOR_DDNS_PROXY_IPS to trust your reverse proxy"
                );
            }
            return None;
        }
        return is_public_ip(peer).then_some(peer);
    }
    // The explicitly trusted proxy must replace this header, not append to it.
    let has_new = headers.contains_key("x-rustprobe-client-ip");
    let has_legacy = headers.contains_key("x-lee-probe-client-ip");
    if has_new && has_legacy {
        return None;
    }
    let header_name = if has_new { "x-rustprobe-client-ip" } else { "x-lee-probe-client-ip" };
    let mut values = headers.get_all(header_name).iter();
    let observed = values.next()?.to_str().ok()?.trim().parse::<IpAddr>().ok()?.to_canonical();
    (values.next().is_none() && is_public_ip(observed)).then_some(observed)
}

pub fn observe_peer(app: &App, id: i64, ip: IpAddr) -> bool {
    let ip = ip.to_canonical();
    if !is_public_ip(ip) {
        return false;
    }
    let mut peers = app.ddns_peers.lock().unwrap_or_else(|e| e.into_inner());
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
    let peers = app.ddns_peers.lock().unwrap_or_else(|e| e.into_inner());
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

async fn sync_cloudflare(
    http: &reqwest::Client,
    zone_id: &str,
    record_name: &str,
    token: &str,
    rtype: &str,
    ip: &str,
) -> Result<()> {
    if zone_id.trim().is_empty() {
        bail!("Cloudflare DDNS 需要填写 Zone ID");
    }
    let list_url = format!(
        "https://api.cloudflare.com/client/v4/zones/{}/dns_records?type={}&name={}",
        rfc3986_encode(zone_id.trim()),
        rfc3986_encode(rtype),
        rfc3986_encode(record_name.trim())
    );
    let list_resp: serde_json::Value =
        tokio::time::timeout(DDNS_TIMEOUT, http.get(&list_url).bearer_auth(token.trim()).send())
            .await
            .map_err(|_| anyhow!("Cloudflare API timeout"))?
            .map_err(|e| e.without_url())?
            .json()
            .await
            .map_err(|e| e.without_url())?;

    if list_resp.get("success").and_then(|v| v.as_bool()) != Some(true) {
        bail!("Cloudflare 查询记录失败");
    }

    let existing = list_resp.get("result").and_then(|v| v.as_array()).and_then(|arr| arr.first());

    if let Some(rec) = existing {
        let rec_id =
            rec.get("id").and_then(|v| v.as_str()).ok_or_else(|| anyhow!("Cloudflare record missing id"))?;
        if rec.get("content").and_then(|v| v.as_str()) == Some(ip) {
            return Ok(());
        }
        let proxied = rec.get("proxied").and_then(|v| v.as_bool()).unwrap_or(false);
        let ttl = rec.get("ttl").and_then(|v| v.as_u64()).unwrap_or(60);
        let put_url = format!(
            "https://api.cloudflare.com/client/v4/zones/{}/dns_records/{}",
            rfc3986_encode(zone_id.trim()),
            rfc3986_encode(rec_id)
        );
        let body = serde_json::json!({
            "type": rtype,
            "name": record_name.trim(),
            "content": ip,
            "ttl": ttl,
            "proxied": proxied,
        });
        let upd: serde_json::Value = tokio::time::timeout(
            DDNS_TIMEOUT,
            http.put(&put_url).bearer_auth(token.trim()).json(&body).send(),
        )
        .await
        .map_err(|_| anyhow!("Cloudflare update timeout"))?
        .map_err(|e| e.without_url())?
        .json()
        .await
        .map_err(|e| e.without_url())?;
        if upd.get("success").and_then(|v| v.as_bool()) != Some(true) {
            bail!("Cloudflare 更新记录失败");
        }
    } else {
        let post_url = format!(
            "https://api.cloudflare.com/client/v4/zones/{}/dns_records",
            rfc3986_encode(zone_id.trim())
        );
        let body = serde_json::json!({
            "type": rtype,
            "name": record_name.trim(),
            "content": ip,
            "ttl": 60,
            "proxied": false,
        });
        let created: serde_json::Value = tokio::time::timeout(
            DDNS_TIMEOUT,
            http.post(&post_url).bearer_auth(token.trim()).json(&body).send(),
        )
        .await
        .map_err(|_| anyhow!("Cloudflare create timeout"))?
        .map_err(|e| e.without_url())?
        .json()
        .await
        .map_err(|e| e.without_url())?;
        if created.get("success").and_then(|v| v.as_bool()) != Some(true) {
            bail!("Cloudflare 创建记录失败");
        }
    }
    Ok(())
}

async fn sync_dnspod(
    http: &reqwest::Client,
    zone_id: &str,
    record_name: &str,
    token: &str,
    rtype: &str,
    ip: &str,
) -> Result<()> {
    let (sub, domain) = split_sub_and_root(record_name, zone_id)?;
    let list_form = [
        ("login_token", token.trim()),
        ("format", "json"),
        ("domain", domain),
        ("sub_domain", sub),
        ("record_type", rtype),
    ];
    let list_resp: serde_json::Value = tokio::time::timeout(
        DDNS_TIMEOUT,
        http.post("https://dnsapi.cn/Record.List").form(&list_form).send(),
    )
    .await
    .map_err(|_| anyhow!("DNSPod timeout"))?
    .map_err(|e| e.without_url())?
    .json()
    .await
    .map_err(|e| e.without_url())?;

    let existing = list_resp.get("records").and_then(|v| v.as_array()).and_then(|arr| arr.first());

    if let Some(rec) = existing {
        if rec.get("value").and_then(|v| v.as_str()) == Some(ip) {
            return Ok(());
        }
        let rec_id = rec.get("id").and_then(|v| v.as_str()).unwrap_or("");
        let line_id = rec.get("line_id").and_then(|v| v.as_str()).unwrap_or("0");
        let mod_form = [
            ("login_token", token.trim()),
            ("format", "json"),
            ("domain", domain),
            ("record_id", rec_id),
            ("sub_domain", sub),
            ("record_type", rtype),
            ("record_line_id", line_id),
            ("value", ip),
        ];
        let upd: serde_json::Value = tokio::time::timeout(
            DDNS_TIMEOUT,
            http.post("https://dnsapi.cn/Record.Modify").form(&mod_form).send(),
        )
        .await
        .map_err(|_| anyhow!("DNSPod modify timeout"))?
        .map_err(|e| e.without_url())?
        .json()
        .await
        .map_err(|e| e.without_url())?;
        if upd.pointer("/status/code").and_then(|v| v.as_str()) != Some("1") {
            bail!("DNSPod 修改记录失败");
        }
    } else {
        let create_form = [
            ("login_token", token.trim()),
            ("format", "json"),
            ("domain", domain),
            ("sub_domain", sub),
            ("record_type", rtype),
            ("record_line", "默认"),
            ("value", ip),
        ];
        let created: serde_json::Value = tokio::time::timeout(
            DDNS_TIMEOUT,
            http.post("https://dnsapi.cn/Record.Create").form(&create_form).send(),
        )
        .await
        .map_err(|_| anyhow!("DNSPod create timeout"))?
        .map_err(|e| e.without_url())?
        .json()
        .await
        .map_err(|e| e.without_url())?;
        if created.pointer("/status/code").and_then(|v| v.as_str()) != Some("1") {
            bail!("DNSPod 创建记录失败");
        }
    }
    Ok(())
}

async fn sync_aliyun(
    http: &reqwest::Client,
    zone_id: &str,
    record_name: &str,
    token: &str,
    rtype: &str,
    ip: &str,
) -> Result<()> {
    let (ak_id, ak_secret) = if let Some((id, sec)) = token.trim().split_once(':') {
        (id.trim(), sec.trim())
    } else {
        (zone_id.trim(), token.trim())
    };
    if ak_id.is_empty() || ak_secret.is_empty() {
        bail!("阿里云 DDNS 需要 AccessKeyId（填在 Zone ID 或以 id:secret 形式填在 Token）");
    }
    let ts = Utc::now().format("%Y-%m-%dT%H:%M:%SZ").to_string();
    let nonce1 = hex::encode(rand::random::<[u8; 8]>());
    let query1 = build_aliyun_signed_query(
        ak_id,
        ak_secret,
        &[("Action", "DescribeSubDomainRecords"), ("SubDomain", record_name.trim()), ("Type", rtype)],
        &ts,
        &nonce1,
    );
    let url1 = format!("https://alidns.aliyuncs.com/?{query1}");
    let desc: serde_json::Value = tokio::time::timeout(DDNS_TIMEOUT, http.get(&url1).send())
        .await
        .map_err(|_| anyhow!("Aliyun DNS timeout"))?
        .map_err(|e| e.without_url())?
        .json()
        .await
        .map_err(|e| e.without_url())?;

    if let Some(code) = desc.get("Code").and_then(|v| v.as_str()) {
        bail!("阿里云查询失败: {code}");
    }

    let existing =
        desc.pointer("/DomainRecords/Record").and_then(|v| v.as_array()).and_then(|arr| arr.first());

    let nonce2 = hex::encode(rand::random::<[u8; 8]>());
    let query2 = if let Some(rec) = existing {
        if rec.get("Value").and_then(|v| v.as_str()) == Some(ip) {
            return Ok(());
        }
        let rec_id =
            rec.get("RecordId").and_then(|v| v.as_str()).ok_or_else(|| anyhow!("Aliyun RecordId missing"))?;
        let rr = rec.get("RR").and_then(|v| v.as_str()).unwrap_or("@");
        build_aliyun_signed_query(
            ak_id,
            ak_secret,
            &[
                ("Action", "UpdateDomainRecord"),
                ("RecordId", rec_id),
                ("RR", rr),
                ("Type", rtype),
                ("Value", ip),
            ],
            &ts,
            &nonce2,
        )
    } else {
        let (rr, root) = split_sub_and_root(record_name, "")?;
        build_aliyun_signed_query(
            ak_id,
            ak_secret,
            &[
                ("Action", "AddDomainRecord"),
                ("DomainName", root),
                ("RR", rr),
                ("Type", rtype),
                ("Value", ip),
            ],
            &ts,
            &nonce2,
        )
    };
    let url2 = format!("https://alidns.aliyuncs.com/?{query2}");
    let upd: serde_json::Value = tokio::time::timeout(DDNS_TIMEOUT, http.get(&url2).send())
        .await
        .map_err(|_| anyhow!("Aliyun DNS update timeout"))?
        .map_err(|e| e.without_url())?
        .json()
        .await
        .map_err(|e| e.without_url())?;
    if let Some(code) = upd.get("Code").and_then(|v| v.as_str()) {
        bail!("阿里云更新失败: {code}");
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
async fn sync_webhook(
    zone_id: &str,
    record_name: &str,
    token: &str,
    rtype: &str,
    ip: &str,
    ipv4_str: &str,
    ipv6_str: &str,
) -> Result<()> {
    let raw_tpl = if !token.trim().is_empty() { token.trim() } else { zone_id.trim() };
    let rendered = raw_tpl
        .replace("{{ip}}", &rfc3986_encode(ip))
        .replace("{{ipv4}}", &rfc3986_encode(ipv4_str))
        .replace("{{ipv6}}", &rfc3986_encode(ipv6_str))
        .replace("{{domain}}", &rfc3986_encode(record_name.trim()))
        .replace("{{type}}", rtype);
    let endpoint = crate::egress::public_https_url(&rendered)
        .ok_or_else(|| anyhow!("Webhook DDNS 仅允许公网 HTTPS 地址"))?;
    let http = crate::egress::public_client()?;
    let resp = if raw_tpl.contains("{{ip}}") || raw_tpl.contains("{{ipv4}}") || raw_tpl.contains("{{ipv6}}") {
        tokio::time::timeout(DDNS_TIMEOUT, http.get(endpoint.clone()).send())
            .await
            .map_err(|_| anyhow!("Webhook DDNS timeout"))?
            .map_err(|e| e.without_url())?
    } else {
        let payload = serde_json::json!({
            "domain": record_name.trim(),
            "type": rtype,
            "ip": ip,
            "ipv4": ipv4_str,
            "ipv6": ipv6_str,
        });
        tokio::time::timeout(DDNS_TIMEOUT, http.post(endpoint).json(&payload).send())
            .await
            .map_err(|_| anyhow!("Webhook DDNS timeout"))?
            .map_err(|e| e.without_url())?
    };
    if !resp.status().is_success() {
        bail!("Webhook DDNS 返回 HTTP {}", resp.status().as_u16());
    }
    Ok(())
}

async fn execute_rule_sync(app: &App, rule: &DdnsRuleRow) -> Result<(String, String)> {
    let node = app.db.node(rule.node_id)?.ok_or_else(|| anyhow!("关联节点不存在"))?;
    let (observed_v4, observed_v6) = dns_addresses(app, &node);
    let v4 = observed_v4.map(|ip| ip.to_string()).unwrap_or_default();
    let v6 = observed_v6.map(|ip| ip.to_string()).unwrap_or_default();

    let mut targets: Vec<(&str, &str)> = Vec::new();
    match rule.ip_mode.as_str() {
        "ipv6" => {
            if v6.is_empty() {
                bail!("节点当前无可用公网 IPv6");
            }
            targets.push(("AAAA", &v6));
        }
        "both" | "dual" => {
            if !v4.is_empty() {
                targets.push(("A", &v4));
            }
            if !v6.is_empty() {
                targets.push(("AAAA", &v6));
            }
            if targets.is_empty() {
                bail!("节点当前无可用公网 IPv4/IPv6");
            }
        }
        _ => {
            if v4.is_empty() {
                bail!("节点当前无可用公网 IPv4");
            }
            targets.push(("A", &v4));
        }
    }

    let mut synced = Vec::new();
    let mut errors = Vec::new();
    for (rtype, ip) in targets {
        let operation = async {
            match rule.provider.as_str() {
                "cloudflare" => {
                    sync_cloudflare(&app.http, &rule.zone_id, &rule.record_name, &rule.token, rtype, ip).await
                }
                "dnspod" => {
                    sync_dnspod(&app.http, &rule.zone_id, &rule.record_name, &rule.token, rtype, ip).await
                }
                "aliyun" => {
                    sync_aliyun(&app.http, &rule.zone_id, &rule.record_name, &rule.token, rtype, ip).await
                }
                "webhook" => {
                    sync_webhook(&rule.zone_id, &rule.record_name, &rule.token, rtype, ip, &v4, &v6).await
                }
                _ => Err(anyhow!("不支持的 DDNS 服务商")),
            }
        };
        match tokio::time::timeout(DDNS_TIMEOUT * 3, operation).await {
            Ok(Ok(())) => synced.push(ip.to_owned()),
            Ok(Err(error)) => errors.push(format!("{rtype}: {error}")),
            Err(_) => errors.push(format!("{rtype}: 同步超时")),
        }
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
    use std::time::Instant;

    let mut tick = tokio::time::interval(Duration::from_secs(30));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        tick.tick().await;
        {
            let now = Instant::now();
            app.ddns_peers.lock().unwrap_or_else(|e| e.into_inner()).retain(|_, peer| {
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
    match app.db.ddns_rules() {
        Ok(rows) => Json(rows).into_response(),
        Err(e) => err(e),
    }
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
        None => Json(serde_json::json!({ "id": id, "ok": true })).into_response(),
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
