//! Public IP classification, geoip/WHOIS RIR country enrichment, and retry gating.

use std::{
    collections::HashMap,
    net::{IpAddr, Ipv4Addr, Ipv6Addr},
    sync::{LazyLock, Mutex},
    time::{Duration, Instant},
};

use crate::{api::endpoint::{debug, warn}, db::{lock, Db}, Shared};

static GEO_COOLDOWN: LazyLock<Mutex<HashMap<i64, Instant>>> = LazyLock::new(Default::default);
const GEO_RETRY_GAP: Duration = Duration::from_secs(3_600);

pub(crate) fn public(addr: IpAddr) -> bool {
    match addr {
        IpAddr::V4(ip) => {
            let reserved = matches!(
                ip.octets(),
                [0 | 224..=255, ..] | [100, 64..=127, ..] | [192, 0, 0, _] | [198, 18..=19, ..]
            );
            !(reserved || ip.is_private() || ip.is_loopback() || ip.is_link_local())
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
    let code = raw.trim();
    (code.len() == 2 && code.bytes().all(|b| b.is_ascii_alphabetic())).then(|| code.to_ascii_uppercase())
}

pub(super) fn parse_ripestat_whois_country(payload: &str) -> Option<String> {
    use serde_json::Value;
    let response: Value = serde_json::from_str(payload).ok()?;
    response["data"]["records"].as_array()?.iter().filter_map(Value::as_array).flatten()
        .filter(|field| field["key"].as_str().is_some_and(|key| key.eq_ignore_ascii_case("country")))
        .find_map(|field| iso2_country(field["value"].as_str()?))
}

pub(crate) fn forget_locate(node_id: i64) {
    lock(&GEO_COOLDOWN).remove(&node_id);
}

// Keep each provider's response parser and destination together.
struct Lookup {
    endpoint: fn(&str) -> String,
    parse: fn(&str) -> Option<String>,
    label: &'static str,
    store: fn(&Db, i64, &str, &str) -> anyhow::Result<bool>,
}

const GEO: Lookup = Lookup {
    endpoint: |addr| format!("https://ipinfo.io/{addr}/country"),
    parse: iso2_country,
    label: "country",
    store: Db::set_country,
};
const RIR: Lookup = Lookup {
    endpoint: |addr| format!("https://stat.ripe.net/data/whois/data.json?resource={addr}"),
    parse: parse_ripestat_whois_country,
    label: "WHOIS country",
    store: Db::set_ip_rir_country,
};

impl Lookup {
    async fn country(&self, app: &Shared, addr: &str) -> reqwest::Result<Option<String>> {
        let response = app.http.get((self.endpoint)(addr)).send().await?.error_for_status()?;
        response.text().await.map(|text| (self.parse)(&text))
    }

    fn save(&self, db: &Db, node: i64, addr: &str, response: reqwest::Result<Option<String>>) {
        let label = self.label;
        match response {
            Ok(Some(cc)) => {
                if let Err(err) = (self.store)(db, node, &cc, addr) {
                    warn!("node {node}: storing {label} {cc} failed: {err:#}");
                }
            }
            Ok(None) => debug!("node {node}: {addr} resolved to no {label}"),
            Err(err) => debug!("node {node}: no {label} for {addr}: {err:#}"),
        }
    }
}

async fn locate(app: Shared, node: i64, addr: String) {
    let (geo, whois) = tokio::join!(GEO.country(&app, &addr), RIR.country(&app, &addr));
    GEO.save(&app.db, node, &addr, geo);
    RIR.save(&app.db, node, &addr, whois);
}

pub(super) fn schedule_locate(app: &Shared, node_id: i64, addr: &str) {
    let mut recent = lock(&GEO_COOLDOWN);
    if recent.get(&node_id).is_none_or(|at| at.elapsed() >= GEO_RETRY_GAP) {
        recent.insert(node_id, Instant::now());
        drop(recent);
        tokio::spawn(locate(app.clone(), node_id, addr.to_owned()));
    }
}

pub(crate) async fn backfill_rir_countries(app: Shared) {
    let candidates = |db: &Db| {
        let inventory = db.nodes()?;
        let nodes = inventory.into_iter().filter_map(|node| {
            (node.ip_rir_country.is_empty() && !node.region().eq_ignore_ascii_case("CN")).then_some(())?;
            let addr = pick_lookup_ip(&node.ip, &node.ipv4, &node.ipv6)?;
            Some((node.id, addr.to_string()))
        });
        Ok(nodes.collect::<Vec<_>>())
    };
    let Ok(nodes) = app.db_task(candidates).await else { return };
    for (id, source) in nodes {
        if let Some(cc) = RIR.country(&app, &source).await.ok().flatten() {
            let _ = app.db_task(move |db| db.set_ip_rir_country(id, &cc, &source)).await;
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
}

pub async fn refresh_node_rir_country(app: &Shared, node_id: i64) -> Option<String> {
    let node = app.db_task(move |db| db.node(node_id)).await.ok()??;
    if node.region().eq_ignore_ascii_case("CN") {
        let _ = app.db_task(move |db| db.clear_ip_rir_country(node_id)).await;
        return Some("CN".to_owned());
    }
    let source = pick_lookup_ip(&node.ip, &node.ipv4, &node.ipv6)?.to_string();
    let cc = RIR.country(app, &source).await.ok()??;
    let update = move |db: &Db| {
        db.force_set_ip_rir_country(node_id, &cc, &source).map(|changed| changed.then_some(cc))
    };
    app.db_task(update).await.ok().flatten()
}
