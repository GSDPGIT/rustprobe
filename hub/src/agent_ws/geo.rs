//! Public IP classification, geoip/WHOIS RIR country enrichment, and retry gating.

use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use tracing::{debug, warn};

use crate::Shared;

static GEO_COOLDOWN: OnceLock<Mutex<HashMap<i64, Option<Instant>>>> = OnceLock::new();
const GEO_RETRY_GAP: Duration = Duration::from_secs(3_600);

pub(crate) fn public(addr: IpAddr) -> bool {
    match addr {
        IpAddr::V4(v4) => {
            let [a, b, c, _] = v4.octets();
            let private_or_special = v4.is_private()
                || v4.is_loopback()
                || v4.is_link_local()
                || a == 0
                || a >= 224
                || (a == 100 && (b & 0xc0) == 64)
                || (a == 192 && b == 0 && c == 0)
                || (a == 198 && (b & 0xfe) == 18);
            !private_or_special
        }
        IpAddr::V6(v6) => (v6.segments()[0] & 0xe000) == 0x2000,
    }
}

pub(super) fn pick_lookup_ip(conn_ip: &str, iface_v4: &str, iface_v6: &str) -> Option<IpAddr> {
    let candidates = [
        iface_v4.parse::<Ipv4Addr>().ok().map(IpAddr::V4),
        iface_v6.parse::<Ipv6Addr>().ok().map(IpAddr::V6),
        conn_ip.parse::<IpAddr>().ok(),
    ];
    candidates.into_iter().flatten().find(|addr| public(*addr))
}

pub(super) fn iso2_country(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    (trimmed.len() == 2 && trimmed.bytes().all(|b| b.is_ascii_alphabetic()))
        .then(|| trimmed.to_ascii_uppercase())
}

pub(super) fn parse_ripestat_whois_country(payload: &str) -> Option<String> {
    let root: serde_json::Value = serde_json::from_str(payload).ok()?;
    let records = root.get("data")?.get("records")?.as_array()?;
    for group in records {
        let Some(pairs) = group.as_array() else {
            continue;
        };
        for item in pairs {
            let key = item.get("key").and_then(|v| v.as_str()).unwrap_or("");
            if key.eq_ignore_ascii_case("country") {
                if let Some(code) = item
                    .get("value")
                    .and_then(|v| v.as_str())
                    .and_then(iso2_country)
                {
                    return Some(code);
                }
            }
        }
    }
    None
}

pub(crate) fn forget_locate(node_id: i64) {
    if let Some(map) = GEO_COOLDOWN.get() {
        map.lock().unwrap_or_else(|e| e.into_inner()).remove(&node_id);
    }
}

pub(super) fn schedule_locate(app: Shared, node_id: i64, addr: String) {
    let mut map = GEO_COOLDOWN
        .get_or_init(Default::default)
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let slot = map.entry(node_id).or_default();
    if slot.is_some_and(|prev| prev.elapsed() < GEO_RETRY_GAP) {
        return;
    }
    *slot = Some(Instant::now());
    drop(map);

    tokio::spawn(async move {
        let ipinfo_req = async {
            let url = format!("https://ipinfo.io/{addr}/country");
            anyhow::Ok(app.http.get(url).send().await?.error_for_status()?.text().await?)
        };
        let ripe_req = async {
            let url = format!("https://stat.ripe.net/data/whois/data.json?resource={addr}");
            anyhow::Ok(app.http.get(url).send().await?.error_for_status()?.text().await?)
        };
        let (geo_reply, ripe_reply) = tokio::join!(ipinfo_req, ripe_req);

        match geo_reply {
            Ok(text) => match iso2_country(&text) {
                Some(cc) => {
                    if let Err(err) = app.db.set_country(node_id, &cc, &addr) {
                        warn!("node {node_id}: storing country {cc} failed: {err:#}");
                    }
                }
                None => debug!("node {node_id}: {addr} resolved to no country"),
            },
            Err(err) => debug!("node {node_id}: no country for {addr}: {err:#}"),
        }

        match ripe_reply {
            Ok(text) => match parse_ripestat_whois_country(&text) {
                Some(cc) => {
                    if let Err(err) = app.db.set_ip_rir_country(node_id, &cc, &addr) {
                        warn!("node {node_id}: storing ip_rir_country {cc} failed: {err:#}");
                    }
                }
                None => debug!("node {node_id}: {addr} resolved to no WHOIS country"),
            },
            Err(err) => debug!("node {node_id}: no WHOIS country for {addr}: {err:#}"),
        }
    });
}

pub(crate) async fn backfill_rir_countries(app: Shared) {
    let pending: Vec<(i64, String)> = match tokio::task::spawn_blocking({
        let hub = app.clone();
        move || {
            let list = hub.db.nodes()?;
            let mut work = Vec::new();
            for node in list {
                if !node.ip_rir_country.is_empty() {
                    continue;
                }
                let eff = if node.country_pin.is_empty() {
                    &node.country
                } else {
                    &node.country_pin
                };
                if eff.eq_ignore_ascii_case("CN") {
                    continue;
                }
                if let Some(ip) = pick_lookup_ip(&node.ip, &node.ipv4, &node.ipv6) {
                    work.push((node.id, ip.to_string()));
                }
            }
            anyhow::Ok(work)
        }
    })
    .await
    {
        Ok(Ok(items)) => items,
        _ => return,
    };

    for (node_id, source) in pending {
        let url = format!("https://stat.ripe.net/data/whois/data.json?resource={source}");
        if let Ok(resp) = app.http.get(url).send().await {
            if let Ok(ok) = resp.error_for_status() {
                if let Ok(body) = ok.text().await {
                    if let Some(cc) = parse_ripestat_whois_country(&body) {
                        let _ = app.db.set_ip_rir_country(node_id, &cc, &source);
                    }
                }
            }
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
}

pub async fn refresh_node_rir_country(app: &Shared, node_id: i64) -> Option<String> {
    let hub = app.clone();
    let node = tokio::task::spawn_blocking(move || hub.db.node(node_id))
        .await
        .ok()?
        .ok()??;
    let eff = if node.country_pin.is_empty() {
        &node.country
    } else {
        &node.country_pin
    };
    if eff.eq_ignore_ascii_case("CN") {
        let hub = app.clone();
        let _ = tokio::task::spawn_blocking(move || hub.db.clear_ip_rir_country(node_id)).await;
        return Some("CN".to_owned());
    }
    let source = pick_lookup_ip(&node.ip, &node.ipv4, &node.ipv6)?.to_string();
    let url = format!("https://stat.ripe.net/data/whois/data.json?resource={source}");
    let body = app
        .http
        .get(url)
        .send()
        .await
        .ok()?
        .error_for_status()
        .ok()?
        .text()
        .await
        .ok()?;
    let cc = parse_ripestat_whois_country(&body)?;
    let hub = app.clone();
    let saved = cc.clone();
    let changed = tokio::task::spawn_blocking(move || {
        hub.db.force_set_ip_rir_country(node_id, &saved, &source)
    })
    .await
    .ok()?
    .ok()?;
    changed.then_some(cc)
}
