//! Public IP classification, geoip/WHOIS RIR country enrichment, and retry gating.

use std::{
    collections::HashMap,
    net::{IpAddr, Ipv4Addr, Ipv6Addr},
    sync::{LazyLock, Mutex},
    time::{Duration, Instant},
};

use tracing::{debug, warn};

use crate::{db::{lock, Db}, Shared};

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

async fn country(app: &Shared, addr: &str, rir: bool) -> reqwest::Result<Option<String>> {
    let url = if rir {
        format!("https://stat.ripe.net/data/whois/data.json?resource={addr}")
    } else {
        format!("https://ipinfo.io/{addr}/country")
    };
    let text = app.http.get(url).send().await?.error_for_status()?.text().await?;
    Ok(if rir { parse_ripestat_whois_country(&text) } else { iso2_country(&text) })
}

pub(super) fn schedule_locate(app: &Shared, node_id: i64, addr: &str) {
    {
        let mut recent = lock(&GEO_COOLDOWN);
        if recent.get(&node_id).is_some_and(|at| at.elapsed() < GEO_RETRY_GAP) {
            return;
        }
        recent.insert(node_id, Instant::now());
    }

    let app = app.clone();
    let addr = addr.to_owned();
    tokio::spawn(async move {
        let (geo, whois) = tokio::join!(country(&app, &addr, false), country(&app, &addr, true));
        let save = |result: reqwest::Result<Option<String>>, label: &str, write: fn(&Db, i64, &str, &str) -> anyhow::Result<()>| {
            match result {
                Ok(Some(cc)) => {
                    if let Err(err) = write(&app.db, node_id, &cc, &addr) {
                        warn!("node {node_id}: storing {label} {cc} failed: {err:#}");
                    }
                }
                Ok(None) => debug!("node {node_id}: {addr} resolved to no {label}"),
                Err(err) => debug!("node {node_id}: no {label} for {addr}: {err:#}"),
            }
        };
        save(geo, "country", Db::set_country);
        save(whois, "WHOIS country", Db::set_ip_rir_country);
    });
}

pub(crate) async fn backfill_rir_countries(app: Shared) {
    let pending = app.db_task(|db| {
        let work = db.nodes()?.into_iter()
            .filter(|node| node.ip_rir_country.is_empty() && !node.region().eq_ignore_ascii_case("CN"))
            .filter_map(|node| {
                let ip = pick_lookup_ip(&node.ip, &node.ipv4, &node.ipv6)?;
                Some((node.id, ip.to_string()))
            })
            .collect::<Vec<_>>();
        Ok(work)
    }).await;
    let Ok(nodes) = pending else { return };
    for (id, source) in nodes {
        if let Some(cc) = country(&app, &source, true).await.ok().flatten() {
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
    let cc = country(app, &source, true).await.ok()??;
    app.db_task(move |db| {
        let changed = db.force_set_ip_rir_country(node_id, &cc, &source)?;
        Ok(changed.then_some(cc))
    }).await.ok()?
}
