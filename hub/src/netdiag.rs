//! Network diagnosis, RFC 1035 raw UDP DNS/DNSBL client, and RDAP/TLS/DNS
//! domain watch engine (v5.0 B5 & B6).
//!
//! Zero external DNS or X.509 crates: builds and parses RFC 1035 UDP packets
//! directly, verifies TLS 1.2/1.3 and reads X.509 DER
//! validity timestamps, and queries `https://rdap.org/domain/<domain>` for
//! registrar expiration dates.

use std::collections::HashSet;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::time::Duration;

use anyhow::{anyhow, bail, Result};
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;
use chrono::{DateTime, NaiveDateTime, TimeZone, Utc};
use serde::Deserialize;
use tokio::net::{TcpStream, UdpSocket};

use crate::api::{answer, err, BodyResult, Shared};
use crate::auth::Admin;
use crate::db::{DomainWatchCheckResult, DomainWatchInput, DomainWatchRow, Node, ProbeDiagSummary};

pub const DNS_TYPE_A: u16 = 1;
pub const DNS_TYPE_AAAA: u16 = 28;

const DNS_RESOLVERS: [&str; 2] = ["1.1.1.1:53", "8.8.8.8:53"];
const DNS_TIMEOUT: Duration = Duration::from_millis(2500);

const RBL_PROVIDERS: [(&str, &str); 3] = [
    ("zen.spamhaus.org", "Spamhaus"),
    ("bl.spamcop.net", "SpamCop"),
    ("b.barracudacentral.org", "Barracuda"),
];

/// Computes the 3-state network blockage diagnosis for `NodeView`:
/// - `""`: healthy, unconfigured, or muted
/// - `"port_blocked"`: agent online & ICMP probes answer, while all TCP/HTTP probes fail (100% loss)
/// - `"ip_blocked"`: agent online to Hub, while all assigned probes (>= 2) experience 100% loss
/// - `"true_down"`: agent confirmed offline past grace window (`down_since > 0`)
pub fn diagnose_node(
    online: bool,
    last_seen: i64,
    down_since: i64,
    mute_until: i64,
    now: i64,
    probes: Option<ProbeDiagSummary>,
) -> &'static str {
    if last_seen <= 0 || mute_until > now {
        return "";
    }
    if online {
        let Some(p) = probes else {
            return "";
        };
        if p.icmp_ok > 0 && p.tcp_http_total > 0 && p.tcp_http_dead == p.tcp_http_total {
            return "port_blocked";
        }
        if p.total >= 2 && p.dead == p.total {
            return "ip_blocked";
        }
        ""
    } else if down_since > 0 {
        "true_down"
    } else {
        ""
    }
}

pub fn parse_rbl_hits(csv: &str) -> Vec<String> {
    if csv.is_empty() {
        return Vec::new();
    }
    csv.split(',').map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned).collect()
}

pub fn is_public_ipv4(ip: Ipv4Addr) -> bool {
    net_policy::is_public(IpAddr::V4(ip))
}

pub fn is_public_ip(ip: IpAddr) -> bool {
    crate::egress::public_address(ip)
}

pub fn node_public_ipv4(node: &Node) -> Option<Ipv4Addr> {
    for cand in [&node.ipv4_pin, &node.ipv4, &node.ip, &node.ip_other] {
        let trimmed = cand.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Ok(v4) = trimmed.parse::<Ipv4Addr>() {
            if is_public_ipv4(v4) {
                return Some(v4);
            }
        }
    }
    None
}

// ---- Raw UDP RFC 1035 DNS Codec & Client ----

pub fn build_dns_query(tx_id: u16, qname: &str, qtype: u16) -> Result<Vec<u8>> {
    let name = qname.trim().trim_end_matches('.');
    if name.is_empty() || name.len() > 253 {
        bail!("invalid DNS query name length");
    }
    let mut pkt = Vec::with_capacity(64);
    pkt.extend_from_slice(&tx_id.to_be_bytes());
    pkt.extend_from_slice(&[0x01, 0x00]); // RD = 1
    pkt.extend_from_slice(&1u16.to_be_bytes()); // QDCOUNT = 1
    pkt.extend_from_slice(&0u16.to_be_bytes()); // ANCOUNT = 0
    pkt.extend_from_slice(&0u16.to_be_bytes()); // NSCOUNT = 0
    pkt.extend_from_slice(&0u16.to_be_bytes()); // ARCOUNT = 0

    for label in name.split('.') {
        if label.is_empty() || label.len() > 63 {
            bail!("invalid DNS label length");
        }
        if !label.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_') {
            bail!("invalid character in DNS label");
        }
        pkt.push(label.len() as u8);
        for b in label.bytes() {
            pkt.push(b.to_ascii_lowercase());
        }
    }
    pkt.push(0x00);
    pkt.extend_from_slice(&qtype.to_be_bytes());
    pkt.extend_from_slice(&1u16.to_be_bytes()); // QCLASS = IN
    Ok(pkt)
}

fn skip_dns_name(pkt: &[u8], mut pos: usize) -> Result<usize> {
    let mut steps = 0usize;
    loop {
        if pos >= pkt.len() || steps > 128 {
            bail!("truncated or cyclic DNS name");
        }
        let len = pkt[pos];
        if len == 0 {
            return Ok(pos + 1);
        }
        if (len & 0xc0) == 0xc0 {
            if pos + 1 >= pkt.len() {
                bail!("truncated DNS compression pointer");
            }
            let target = (((len & 0x3f) as usize) << 8) | (pkt[pos + 1] as usize);
            if target >= pkt.len() {
                bail!("out-of-bounds DNS compression pointer");
            }
            return Ok(pos + 2);
        }
        if (len & 0xc0) != 0 {
            bail!("unsupported DNS label header");
        }
        let next = pos + 1 + (len as usize);
        if next > pkt.len() {
            bail!("DNS label exceeds packet");
        }
        pos = next;
        steps += 1;
    }
}

pub fn parse_dns_response(pkt: &[u8], expected_tx_id: u16, want_qtype: u16) -> Result<Vec<IpAddr>> {
    if pkt.len() < 12 {
        bail!("DNS packet shorter than 12-byte header");
    }
    let tx_id = u16::from_be_bytes([pkt[0], pkt[1]]);
    if tx_id != expected_tx_id {
        bail!("DNS transaction ID mismatch");
    }
    if (pkt[2] & 0x80) == 0 {
        bail!("DNS packet is not a response");
    }
    let rcode = pkt[3] & 0x0f;
    if rcode == 3 {
        // NXDOMAIN -> domain or RBL entry does not exist.
        return Ok(Vec::new());
    }
    if rcode != 0 {
        bail!("DNS error rcode={rcode}");
    }
    let qdcount = u16::from_be_bytes([pkt[4], pkt[5]]) as usize;
    let ancount = u16::from_be_bytes([pkt[6], pkt[7]]) as usize;
    if qdcount > 16 || ancount > 64 {
        bail!("excessive DNS record counts");
    }
    let mut pos = 12usize;
    for _ in 0..qdcount {
        pos = skip_dns_name(pkt, pos)?;
        if pos + 4 > pkt.len() {
            bail!("truncated DNS question");
        }
        pos += 4;
    }
    let mut out = Vec::new();
    for _ in 0..ancount {
        pos = skip_dns_name(pkt, pos)?;
        if pos + 10 > pkt.len() {
            bail!("truncated DNS resource record header");
        }
        let rtype = u16::from_be_bytes([pkt[pos], pkt[pos + 1]]);
        let rclass = u16::from_be_bytes([pkt[pos + 2], pkt[pos + 3]]);
        let rdlen = u16::from_be_bytes([pkt[pos + 8], pkt[pos + 9]]) as usize;
        pos += 10;
        if pos + rdlen > pkt.len() {
            bail!("truncated DNS RDATA");
        }
        if rclass == 1 && rtype == want_qtype {
            if want_qtype == DNS_TYPE_A && rdlen == 4 {
                out.push(IpAddr::V4(Ipv4Addr::new(pkt[pos], pkt[pos + 1], pkt[pos + 2], pkt[pos + 3])));
            } else if want_qtype == DNS_TYPE_AAAA && rdlen == 16 {
                let mut raw = [0u8; 16];
                raw.copy_from_slice(&pkt[pos..pos + 16]);
                out.push(IpAddr::V6(Ipv6Addr::from(raw)));
            }
        }
        pos += rdlen;
    }
    Ok(out)
}

pub async fn udp_dns_query(qname: &str, qtype: u16) -> Result<Vec<IpAddr>> {
    let tx_id: u16 = rand::random();
    let query = build_dns_query(tx_id, qname, qtype)?;
    let mut last_err = anyhow!("no DNS resolvers configured");

    for resolver in DNS_RESOLVERS {
        let target: SocketAddr = match resolver.parse() {
            Ok(a) => a,
            Err(e) => {
                last_err = e.into();
                continue;
            }
        };
        let attempt = tokio::time::timeout(DNS_TIMEOUT, async {
            let sock = UdpSocket::bind("0.0.0.0:0").await?;
            sock.connect(target).await?;
            sock.send(&query).await?;
            let mut buf = [0u8; 1500];
            let n = sock.recv(&mut buf).await?;
            parse_dns_response(&buf[..n], tx_id, qtype)
        })
        .await;
        match attempt {
            Ok(Ok(ips)) => return Ok(ips),
            Ok(Err(e)) => last_err = e,
            Err(_) => last_err = anyhow!("DNS query timeout to {resolver}"),
        }
    }
    Err(last_err)
}

/// Checks `ip` against major DNSBL zones (`127.0.0.x` listing codes, filtering
/// out open-resolver refusal codes such as `127.255.255.*`).
pub async fn check_ipv4_rbl(ip: Ipv4Addr) -> Vec<String> {
    if !is_public_ipv4(ip) {
        return Vec::new();
    }
    let o = ip.octets();
    let rev = format!("{}.{}.{}.{}", o[3], o[2], o[1], o[0]);
    let mut hits = Vec::new();
    for (zone, label) in RBL_PROVIDERS {
        let qname = format!("{rev}.{zone}");
        if let Ok(ips) = udp_dns_query(&qname, DNS_TYPE_A).await {
            let listed = ips.iter().any(|ans| match ans {
                IpAddr::V4(v4) => {
                    let a = v4.octets();
                    a[0] == 127 && a[1] == 0 && a[3] >= 2
                }
                IpAddr::V6(_) => false,
            });
            if listed {
                hits.push(label.to_owned());
            }
        }
    }
    hits
}

pub async fn run_node_rbl_check(app: &Shared, node: &Node) -> Result<(Option<Ipv4Addr>, Vec<String>, i64)> {
    let now = Utc::now().timestamp();
    let Some(ip) = node_public_ipv4(node) else {
        app.db.set_node_rbl(node.id, "", now)?;
        app.bust_snapshot();
        return Ok((None, Vec::new(), now));
    };
    let prev_hits: HashSet<String> = parse_rbl_hits(&node.rbl_hits).into_iter().collect();
    let hits = check_ipv4_rbl(ip).await;
    let csv = hits.join(",");
    app.db.set_node_rbl(node.id, &csv, now)?;
    if csv != node.rbl_hits {
        app.bust_snapshot();
    }
    let new_hits: Vec<&str> = hits.iter().map(String::as_str).filter(|h| !prev_hits.contains(*h)).collect();
    if !new_hits.is_empty()
        && node.mute_until <= now
        && app.db.get("notify_rbl").as_deref() != Some("off")
        && crate::notify::group_allowed(app, &node.group)
    {
        crate::notify::emit(
            app,
            "rbl",
            &node.name,
            &node.group,
            format!("🚨 IP 黑名单告警：{} 命中 RBL", node.name),
            format!("节点公网 IP {ip} 被列入黑名单：{}", hits.join("、")),
        );
    }
    Ok((Some(ip), hits, now))
}

pub async fn sweep_rbl(app: &Shared) {
    if app.db.get("rbl_enable").as_deref() != Some("on") {
        return;
    }
    let Ok(nodes) = app.db.nodes() else { return };
    let now = Utc::now().timestamp();
    for node in nodes {
        if now.saturating_sub(node.rbl_checked_at) < 6 * 3_600 {
            continue;
        }
        if node_public_ipv4(&node).is_none() {
            continue;
        }
        let _ = run_node_rbl_check(app, &node).await;
    }
}

// ---- TLS 1.2 Handshake Certificate + X.509 DER Validity Inspector & RDAP ----

fn read_der_tlv(input: &[u8]) -> Result<(u8, &[u8], &[u8])> {
    if input.len() < 2 {
        bail!("truncated DER TLV");
    }
    let tag = input[0];
    let b1 = input[1];
    let (len, hdr_len) = if (b1 & 0x80) == 0 {
        (b1 as usize, 2usize)
    } else {
        let num_octets = (b1 & 0x7f) as usize;
        if num_octets == 0 || num_octets > 4 || input.len() < 2 + num_octets {
            bail!("invalid DER length");
        }
        let mut l = 0usize;
        for &b in &input[2..2 + num_octets] {
            l = (l << 8) | (b as usize);
        }
        (l, 2 + num_octets)
    };
    let Some(end) = hdr_len.checked_add(len) else {
        bail!("DER length overflow");
    };
    if input.len() < end {
        bail!("DER value exceeds outer container");
    }
    Ok((tag, &input[hdr_len..end], &input[end..]))
}

fn parse_asn1_time(tag: u8, bytes: &[u8]) -> Result<i64> {
    let s = std::str::from_utf8(bytes).map_err(|_| anyhow!("non-ASCII ASN.1 time"))?;
    let trimmed = s.strip_suffix('Z').ok_or_else(|| anyhow!("ASN.1 time missing Z"))?;
    let dt = match tag {
        0x17 => {
            // UTCTime: YYMMDDHHMMSSZ
            if trimmed.len() != 12 || !trimmed.bytes().all(|b| b.is_ascii_digit()) {
                bail!("malformed UTCTime");
            }
            let yy: i32 = trimmed[0..2].parse()?;
            let year = if yy >= 50 { 1900 + yy } else { 2000 + yy };
            let full = format!("{year:04}{}", &trimmed[2..]);
            NaiveDateTime::parse_from_str(&full, "%Y%m%d%H%M%S")?
        }
        0x18 => {
            // GeneralizedTime: YYYYMMDDHHMMSSZ
            if trimmed.len() < 14 || !trimmed[..14].bytes().all(|b| b.is_ascii_digit()) {
                bail!("malformed GeneralizedTime");
            }
            NaiveDateTime::parse_from_str(&trimmed[..14], "%Y%m%d%H%M%S")?
        }
        _ => bail!("unexpected ASN.1 time tag 0x{tag:02x}"),
    };
    Ok(Utc.from_utc_datetime(&dt).timestamp())
}

/// Extracts `notAfter` Unix timestamp from an X.509 DER-encoded certificate.
pub fn parse_x509_not_after(cert_der: &[u8]) -> Result<i64> {
    let (tag, cert_seq, _) = read_der_tlv(cert_der)?;
    if tag != 0x30 {
        bail!("X.509 certificate outer tag is not SEQUENCE");
    }
    let (tbs_tag, mut tbs, _) = read_der_tlv(cert_seq)?;
    if tbs_tag != 0x30 {
        bail!("TBSCertificate is not SEQUENCE");
    }
    // Optional explicit [0] version
    let (first_tag, _, rest_after_first) = read_der_tlv(tbs)?;
    if first_tag == 0xa0 {
        tbs = rest_after_first;
        // serialNumber
        let (_, _, r) = read_der_tlv(tbs)?;
        tbs = r;
    } else {
        // first element was serialNumber
        tbs = rest_after_first;
    }
    // signature AlgorithmIdentifier
    let (_, _, r) = read_der_tlv(tbs)?;
    tbs = r;
    // issuer Name
    let (_, _, r) = read_der_tlv(tbs)?;
    tbs = r;
    // validity Validity ::= SEQUENCE { notBefore, notAfter }
    let (val_tag, validity_seq, _) = read_der_tlv(tbs)?;
    if val_tag != 0x30 {
        bail!("X.509 Validity is not SEQUENCE");
    }
    let (_, _not_before, after_nb) = read_der_tlv(validity_seq)?;
    let (na_tag, not_after_bytes, _) = read_der_tlv(after_nb)?;
    parse_asn1_time(na_tag, not_after_bytes)
}

async fn inspect_verified_certificate(addr: SocketAddr, domain: &str) -> Result<i64> {
    use std::sync::{Arc, OnceLock};
    use tokio_rustls::rustls::{self, pki_types::ServerName, ClientConfig, RootCertStore};

    static TLS_CONFIG: OnceLock<Arc<ClientConfig>> = OnceLock::new();
    let config = TLS_CONFIG.get_or_init(|| {
        let roots = RootCertStore::from_iter(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
        Arc::new(
            ClientConfig::builder_with_protocol_versions(&[&rustls::version::TLS13, &rustls::version::TLS12])
                .with_root_certificates(roots)
                .with_no_client_auth(),
        )
    });
    let server_name = ServerName::try_from(domain.to_owned())?;
    tokio::time::timeout(Duration::from_secs(8), async {
        let stream = TcpStream::connect(addr).await?;
        let verified = tokio_rustls::TlsConnector::from(config.clone()).connect(server_name, stream).await?;
        let leaf = verified
            .get_ref()
            .1
            .peer_certificates()
            .and_then(|chain| chain.first())
            .ok_or_else(|| anyhow!("TLS server did not present a certificate"))?;
        parse_x509_not_after(leaf.as_ref())
    })
    .await
    .map_err(|_| anyhow!("TLS handshake timed out"))?
}

pub fn parse_rdap_expiration_ts(json: &serde_json::Value) -> Option<i64> {
    let events = json.get("events")?.as_array()?;
    for ev in events {
        let action = ev.get("eventAction").and_then(|v| v.as_str()).unwrap_or("");
        if action.eq_ignore_ascii_case("expiration") {
            if let Some(date_str) = ev.get("eventDate").and_then(|v| v.as_str()) {
                if let Ok(dt) = DateTime::parse_from_rfc3339(date_str.trim()) {
                    return Some(dt.timestamp());
                }
            }
        }
    }
    None
}

async fn fetch_rdap_days(domain: &str, now: i64) -> Option<i64> {
    let http = crate::egress::public_client().ok()?;
    let labels: Vec<&str> = domain.split('.').collect();
    let mut candidates = vec![domain.to_owned()];
    if labels.len() > 2 {
        let root2 = format!("{}.{}", labels[labels.len() - 2], labels[labels.len() - 1]);
        candidates.push(root2);
        if labels.len() > 3 && labels[labels.len() - 2].len() <= 3 {
            let root3 = format!(
                "{}.{}.{}",
                labels[labels.len() - 3],
                labels[labels.len() - 2],
                labels[labels.len() - 1]
            );
            candidates.insert(1, root3);
        }
    }
    for cand in candidates {
        let url = reqwest::Url::parse(&format!("https://rdap.org/domain/{cand}")).ok()?;
        let response = async {
            let mut url = url;
            for _ in 0..6 {
                let resp = http.get(url.clone()).send().await.ok()?;
                if !resp.status().is_redirection() {
                    return Some(resp);
                }
                let next = resp.headers().get(reqwest::header::LOCATION)?.to_str().ok()?;
                let next = url.join(next).ok()?;
                url = crate::egress::public_https_url(next.as_str())?;
            }
            None
        };
        const RDAP_MAX_BYTES: usize = 256 * 1024;
        let Ok(Some(mut resp)) = tokio::time::timeout(Duration::from_secs(7), response).await else {
            continue;
        };
        if !resp.status().is_success() {
            continue;
        }
        let body_bytes = tokio::time::timeout(Duration::from_secs(7), async {
            let mut buf = Vec::new();
            while let Some(chunk) = resp.chunk().await.ok()? {
                if chunk.len() > RDAP_MAX_BYTES - buf.len() {
                    return None;
                }
                buf.extend_from_slice(&chunk);
            }
            Some(buf)
        })
        .await;
        let Ok(Some(raw)) = body_bytes else { continue };
        let Ok(body) = serde_json::from_slice::<serde_json::Value>(&raw) else { continue };
        if let Some(exp_ts) = parse_rdap_expiration_ts(&body) {
            return Some((exp_ts - now).div_euclid(86_400));
        }
    }
    None
}

pub fn validate_watch_domain(raw: &str) -> Result<String> {
    let trimmed = raw.trim().trim_end_matches('.').to_ascii_lowercase();
    if trimmed.is_empty() || trimmed.len() > 253 || !trimmed.contains('.') {
        bail!("请输入合法的公网域名（例如 example.com）");
    }
    if trimmed.parse::<IpAddr>().is_ok() {
        bail!("域名监控仅支持域名，不支持直接填写 IP");
    }
    if trimmed == "localhost"
        || trimmed.ends_with(".localhost")
        || trimmed.ends_with(".local")
        || trimmed.ends_with(".internal")
        || trimmed.ends_with(".arpa")
    {
        bail!("不支持内网或保留后缀域名");
    }
    for label in trimmed.split('.') {
        if label.is_empty()
            || label.len() > 63
            || label.starts_with('-')
            || label.ends_with('-')
            || !label.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
        {
            bail!("域名格式不合法");
        }
    }
    Ok(trimmed)
}

pub async fn execute_domain_check(w: &DomainWatchRow) -> DomainWatchCheckResult {
    let now = Utc::now().timestamp();
    let mut errors: Vec<String> = Vec::new();

    // 1. Raw UDP DNS A + AAAA resolution & anti-hijack assertion
    let mut resolved: Vec<IpAddr> = Vec::new();
    if let Ok(v4s) = udp_dns_query(&w.domain, DNS_TYPE_A).await {
        resolved.extend(v4s);
    }
    if let Ok(v6s) = udp_dns_query(&w.domain, DNS_TYPE_AAAA).await {
        resolved.extend(v6s);
    }
    let mut resolved_strs: Vec<String> = resolved.iter().map(IpAddr::to_string).collect();
    resolved_strs.sort();
    resolved_strs.dedup();
    let resolved_ips = resolved_strs.join(",");

    let expected_set: HashSet<String> = w
        .expect_dns
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .filter_map(|s| s.parse::<IpAddr>().ok().map(|ip| ip.to_string()))
        .collect();

    let dns_ok = if resolved.is_empty() {
        errors.push("DNS 未解析到任何记录".into());
        false
    } else if !expected_set.is_empty() {
        let all_match = resolved_strs.iter().all(|ip| expected_set.contains(ip));
        if !all_match {
            errors.push(format!("DNS 解析结果 ({resolved_ips}) 与预期白名单不符"));
        }
        all_match
    } else {
        true
    };

    // 2. RDAP domain expiration check
    let domain_days = fetch_rdap_days(&w.domain, now).await;

    // Verify the same public address selected by the DNS check. The domain is
    // used for SNI and certificate validation without another DNS lookup.
    let cert_days = if resolved.iter().any(|&ip| !is_public_ip(ip)) {
        errors.push("DNS 解析包含非公网地址，已拦截连接".into());
        None
    } else if let Some(target_ip) = resolved.first().copied() {
        match inspect_verified_certificate(SocketAddr::new(target_ip, w.port), &w.domain).await {
            Ok(not_after) => Some((not_after - now).div_euclid(86_400)),
            Err(error) => {
                errors.push(format!("TLS 证书校验失败：{error}"));
                None
            }
        }
    } else {
        None
    };
    let chain_ok = cert_days.is_some();

    DomainWatchCheckResult {
        domain_days,
        cert_days,
        chain_ok,
        dns_ok,
        resolved_ips,
        last_error: errors.join("；"),
        checked_at: now,
    }
}

pub async fn check_and_record_watch(app: &Shared, w: &DomainWatchRow) -> Result<DomainWatchRow> {
    let res = execute_domain_check(w).await;
    app.db.save_domain_watch_result(w.id, &res)?;

    let notify_enabled = w.alert_days > 0 && app.db.get("notify_domain").as_deref() != Some("off");
    if notify_enabled {
        let warn_days = w.alert_days.clamp(1, 365);
        let mut issues = Vec::new();
        if !res.dns_ok {
            issues.push(format!("DNS 异常/疑似劫持（当前解析：{}）", res.resolved_ips));
        }
        if !res.chain_ok {
            issues.push("TLS 证书链校验失败或缺少中间证书".to_owned());
        }
        if let Some(cd) = res.cert_days.filter(|&d| d <= warn_days) {
            issues.push(format!("TLS 证书仅剩 {cd} 天到期"));
        }
        if let Some(dd) = res.domain_days.filter(|&d| d <= warn_days) {
            issues.push(format!("域名注册仅剩 {dd} 天到期"));
        }
        let prev_bad = w.dns_ok == Some(false)
            || w.chain_ok == Some(false)
            || w.cert_days.is_some_and(|d| d <= warn_days)
            || w.domain_days.is_some_and(|d| d <= warn_days);
        if !issues.is_empty() && !prev_bad {
            crate::notify::emit(
                app,
                "domain",
                &w.domain,
                "",
                format!("🚨 域名监控告警：{}", w.name),
                format!("{} ({}:{})：{}", w.name, w.domain, w.port, issues.join("；")),
            );
        } else if issues.is_empty() && prev_bad && w.last_check_at > 0 {
            crate::notify::emit(
                app,
                "domain_ok",
                &w.domain,
                "",
                format!("🟢 域名监控恢复：{}", w.name),
                format!("{} ({}:{}) 所有 DNS 与证书链指标已恢复正常", w.name, w.domain, w.port),
            );
        }
    }

    app.db.domain_watch(w.id)?.ok_or_else(|| anyhow!("domain_watch {} disappeared", w.id))
}

fn watch_due(last: i64, interval: i64, now: i64) -> bool {
    last <= 0 || now.saturating_sub(last) >= interval.clamp(60, 86_400)
}

// Watches can run every minute. Keep them independent of hourly DB maintenance,
// without overlapping sweeps or replaying missed ticks after a slow lookup.
pub(crate) async fn watch_domains(app: Shared) {
    let mut tick = tokio::time::interval(Duration::from_secs(15));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        tick.tick().await;
        let Ok(watches) = app.db.domain_watches() else {
            continue;
        };
        for watch in watches {
            if watch_due(watch.last_check_at, watch.interval_secs, Utc::now().timestamp()) {
                let _ = check_and_record_watch(&app, &watch).await;
            }
        }
    }
}

// ---- HTTP Handlers ----

fn default_https_port() -> u16 {
    443
}
fn default_watch_interval() -> i64 {
    3600
}
fn default_alert_days() -> i64 {
    14
}

#[derive(Deserialize)]
pub struct DomainWatchBody {
    pub name: String,
    pub domain: String,
    #[serde(default = "default_https_port")]
    pub port: u16,
    #[serde(default)]
    pub expect_dns: String,
    #[serde(default = "default_watch_interval", alias = "check_interval")]
    pub interval_secs: i64,
    #[serde(default = "default_alert_days")]
    pub alert_days: i64,
}

pub(crate) fn validate_domain_watch(b: DomainWatchBody) -> Result<DomainWatchInput, String> {
    let name = b.name.trim().to_owned();
    if name.is_empty() || name.chars().count() > 64 || name.chars().any(char::is_control) {
        return Err("监控名称不能为空且不超过 64 个字符".into());
    }
    let domain = validate_watch_domain(&b.domain).map_err(|e| e.to_string())?;
    if b.port == 0 {
        return Err("端口必须在 1-65535 之间".into());
    }
    if !(60..=86_400).contains(&b.interval_secs) {
        return Err("检测间隔需在 60-86400 秒之间".into());
    }
    if !(0..=365).contains(&b.alert_days) {
        return Err("提前告警天数需在 0-365 天之间".into());
    }
    let mut expect_ips = Vec::new();
    for item in b.expect_dns.split(',').map(str::trim).filter(|s| !s.is_empty()) {
        match item.parse::<IpAddr>() {
            Ok(ip) if is_public_ip(ip) => expect_ips.push(ip.to_string()),
            Ok(_) => return Err("预期 DNS 白名单仅支持公网 IP".into()),
            Err(_) => return Err("预期 DNS 格式不合法，请填写逗号分隔的 IP".into()),
        }
    }
    Ok(DomainWatchInput {
        name,
        domain,
        port: b.port,
        expect_dns: expect_ips.join(","),
        interval_secs: b.interval_secs,
        alert_days: b.alert_days,
    })
}

fn validate_domain_watch_body(b: DomainWatchBody) -> Result<DomainWatchInput, Response> {
    validate_domain_watch(b).map_err(|msg| answer(StatusCode::BAD_REQUEST, msg))
}

pub async fn list_domain_watches(_: Admin, State(app): State<Shared>) -> Response {
    match app.db.domain_watches() {
        Ok(rows) => Json(rows).into_response(),
        Err(e) => err(e),
    }
}

pub async fn create_domain_watch(
    _: Admin,
    State(app): State<Shared>,
    body: BodyResult<DomainWatchBody>,
) -> Response {
    let Json(b) = match body {
        Ok(v) => v,
        Err(e) => return answer(StatusCode::BAD_REQUEST, e.body_text()),
    };
    let input = match validate_domain_watch_body(b) {
        Ok(v) => v,
        Err(r) => return r,
    };
    let id = match app.db.create_domain_watch(&input) {
        Ok(id) => id,
        Err(e) => return err(e),
    };
    let row = app.db.domain_watch(id).ok().flatten();
    let hub = app.clone();
    tokio::spawn(async move {
        if let Ok(Some(w)) = hub.db.domain_watch(id) {
            let _ = check_and_record_watch(&hub, &w).await;
        }
    });
    match row {
        Some(r) => Json(r).into_response(),
        None => Json(serde_json::json!({ "id": id, "ok": true })).into_response(),
    }
}

pub async fn update_domain_watch(
    _: Admin,
    State(app): State<Shared>,
    Path(id): Path<i64>,
    body: BodyResult<DomainWatchBody>,
) -> Response {
    let Json(b) = match body {
        Ok(v) => v,
        Err(e) => return answer(StatusCode::BAD_REQUEST, e.body_text()),
    };
    let input = match validate_domain_watch_body(b) {
        Ok(v) => v,
        Err(r) => return r,
    };
    match app.db.update_domain_watch(id, &input) {
        Ok(true) => Json(serde_json::json!({ "ok": true })).into_response(),
        Ok(false) => StatusCode::NOT_FOUND.into_response(),
        Err(e) => err(e),
    }
}

pub async fn delete_domain_watch(_: Admin, State(app): State<Shared>, Path(id): Path<i64>) -> Response {
    match app.db.delete_domain_watch(id) {
        Ok(true) => Json(serde_json::json!({ "ok": true })).into_response(),
        Ok(false) => StatusCode::NOT_FOUND.into_response(),
        Err(e) => err(e),
    }
}

pub async fn check_domain_watch_now(_: Admin, State(app): State<Shared>, Path(id): Path<i64>) -> Response {
    let w = match app.db.domain_watch(id) {
        Ok(Some(w)) => w,
        Ok(None) => return StatusCode::NOT_FOUND.into_response(),
        Err(e) => return err(e),
    };
    match check_and_record_watch(&app, &w).await {
        Ok(updated) => Json(updated).into_response(),
        Err(e) => err(e),
    }
}

pub async fn check_node_rbl_now(_: Admin, State(app): State<Shared>, Path(id): Path<i64>) -> Response {
    let node = match app.db.node(id) {
        Ok(Some(n)) => n,
        Ok(None) => return StatusCode::NOT_FOUND.into_response(),
        Err(e) => return err(e),
    };
    match run_node_rbl_check(&app, &node).await {
        Ok((ip, hits, checked_at)) => Json(serde_json::json!({
            "ok": true,
            "ip": ip.map(|v| v.to_string()),
            "rbl_hits": hits,
            "checked_at": checked_at,
        }))
        .into_response(),
        Err(e) => err(e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn domain_watches_follow_individual_intervals() {
        assert!(watch_due(0, 3600, 100));
        assert!(!watch_due(100, 60, 159));
        assert!(watch_due(100, 60, 160));
        assert!(!watch_due(100, 3600, 160));
        assert!(!watch_due(100, 60, 99));
        assert!(!watch_due(100, 1, 110));
        assert!(watch_due(100, i64::MAX, 86_500));
    }

    #[test]
    fn three_state_diagnosis_distinguishes_port_block_ip_block_and_true_down() {
        let now = 1_700_000_000;
        assert_eq!(diagnose_node(true, now - 5, 0, 0, now, None), "");

        let port_blocked =
            ProbeDiagSummary { icmp_ok: 1, tcp_http_total: 2, tcp_http_dead: 2, total: 3, dead: 2 };
        assert_eq!(diagnose_node(true, now - 5, 0, 0, now, Some(port_blocked)), "port_blocked");

        let ip_blocked =
            ProbeDiagSummary { icmp_ok: 0, tcp_http_total: 2, tcp_http_dead: 2, total: 3, dead: 3 };
        assert_eq!(diagnose_node(true, now - 5, 0, 0, now, Some(ip_blocked)), "ip_blocked");

        // Offline within grace window (down_since == 0) stays empty to avoid false flicker.
        assert_eq!(diagnose_node(false, now - 30, 0, 0, now, None), "");
        // Confirmed down past grace window -> true_down.
        assert_eq!(diagnose_node(false, now - 300, now - 300, 0, now, None), "true_down");
        // Muted node suppresses diagnosis badge.
        assert_eq!(diagnose_node(false, now - 300, now - 300, now + 600, now, None), "");
    }

    #[test]
    fn rfc1035_dns_packet_builder_and_compressed_response_parser_work() {
        let q = build_dns_query(0x42a1, "Example.COM.", DNS_TYPE_A).unwrap();
        assert_eq!(&q[0..2], &[0x42, 0xa1]);
        assert_eq!(&q[12..], b"\x07example\x03com\x00\x00\x01\x00\x01");

        // Build synthetic DNS response with 0xc00c compression pointer + A record 93.184.216.34
        let mut resp = Vec::new();
        resp.extend_from_slice(&[0x42, 0xa1, 0x81, 0x80]); // QR=1, RD=1, RA=1, NOERROR
        resp.extend_from_slice(&[0x00, 0x01, 0x00, 0x01, 0x00, 0x00, 0x00, 0x00]);
        resp.extend_from_slice(b"\x07example\x03com\x00\x00\x01\x00\x01");
        resp.extend_from_slice(&[0xc0, 0x0c]); // pointer to offset 12
        resp.extend_from_slice(&[0x00, 0x01, 0x00, 0x01, 0x00, 0x00, 0x00, 0x3c, 0x00, 0x04]);
        resp.extend_from_slice(&[93, 184, 216, 34]);

        let ips = parse_dns_response(&resp, 0x42a1, DNS_TYPE_A).unwrap();
        assert_eq!(ips, vec![IpAddr::V4(Ipv4Addr::new(93, 184, 216, 34))]);

        // NXDOMAIN (rcode = 3) returns empty Vec cleanly.
        let mut nx = resp.clone();
        nx[3] = 0x83;
        assert!(parse_dns_response(&nx, 0x42a1, DNS_TYPE_A).unwrap().is_empty());
    }

    #[test]
    fn rdap_and_x509_der_validity_parsers_extract_exact_timestamps() {
        let rdap = serde_json::json!({
            "events": [
                { "eventAction": "registration", "eventDate": "2020-01-01T00:00:00Z" },
                { "eventAction": "expiration", "eventDate": "2027-06-15T12:00:00Z" }
            ]
        });
        let exp = parse_rdap_expiration_ts(&rdap).unwrap();
        assert_eq!(exp, 1_813_060_800);

        // Minimal synthetic X.509 v3 DER certificate structure up to Validity.notAfter
        let validity = b"\x30\x1e\x17\x0d260101000000Z\x17\x0d271231235959Z";
        let mut tbs = Vec::new();
        tbs.extend_from_slice(b"\xa0\x03\x02\x01\x02"); // [0] v3
        tbs.extend_from_slice(b"\x02\x01\x01"); // serial
        tbs.extend_from_slice(b"\x30\x00"); // sigAlg
        tbs.extend_from_slice(b"\x30\x00"); // issuer
        tbs.extend_from_slice(validity);
        let mut tbs_tlv = vec![0x30, tbs.len() as u8];
        tbs_tlv.extend_from_slice(&tbs);
        let mut cert_tlv = vec![0x30, tbs_tlv.len() as u8];
        cert_tlv.extend_from_slice(&tbs_tlv);

        let not_after = parse_x509_not_after(&cert_tlv).unwrap();
        assert_eq!(not_after, Utc.with_ymd_and_hms(2027, 12, 31, 23, 59, 59).unwrap().timestamp());
    }
}
