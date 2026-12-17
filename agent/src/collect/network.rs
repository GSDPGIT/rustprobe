//! Network interface filtering, host IP ranking, epoch fingerprinting,
//! and per-interface throughput rate tracking.

use super::{accumulate, CounterWindow};
use std::{
    net::{IpAddr, Ipv6Addr},
    sync::Arc,
    time::Instant,
};

/// Cloudflare WARP `/32` IPv6 prefix excluded from host identity addresses.
const WARP_V6_PREFIX: [u16; 2] = [0x2606, 0x4700];

/// FNV-1a 64-bit parameters for interface-set epoch hashing.
const FNV_OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
const FNV_PRIME: u64 = 0x0100_0000_01b3;

/// Normalized wire spelling and indices into the same buffer. Exclusions
/// take precedence even when the same name was previously included.
#[derive(Debug, Default)]
pub struct Ifaces {
    pub(super) spec: Arc<str>,
    only: Vec<std::ops::Range<usize>>,
    skip: Vec<std::ops::Range<usize>>,
}

pub(in crate::collect) fn valid_iface_name(candidate: &str, allow_spaces: bool) -> bool {
    !candidate.is_empty()
        && !candidate.starts_with('-')
        && !candidate.chars().any(|ch| ch.is_control() || (!allow_spaces && ch.is_whitespace()))
}

impl Ifaces {
    pub fn parse(raw_spec: &str) -> Result<Self, String> {
        let mut spec = String::with_capacity(raw_spec.len());
        let (mut only, mut skip) = (Vec::new(), Vec::new());
        for token in raw_spec.split(',').map(str::trim).filter(|part| !part.is_empty()) {
            let (bucket, name) = match token.strip_prefix('-') {
                Some(name) => (&mut skip, name),
                None => (&mut only, token),
            };
            if !valid_iface_name(name, cfg!(windows)) {
                let hint = "give full names separated by commas";
                return Err(format!("--iface: {token:?} is not an interface name; {hint}"));
            }
            if !spec.is_empty() {
                spec.push(',');
            }
            spec.push_str(token);
            let end = spec.len();
            bucket.push(end - name.len()..end);
        }
        Ok(Self { spec: spec.into(), only, skip })
    }

    pub(super) fn names(&self, excluded: bool) -> impl Iterator<Item = &str> {
        let ranges = if excluded { &self.skip } else { &self.only };
        ranges.iter().map(|range| &self.spec[range.clone()])
    }

    pub(super) fn matches_explicit(&self, iface: &str) -> Option<bool> {
        match self.names(true).any(|name| name == iface) {
            true => Some(false),
            false if self.only.is_empty() => None,
            false => Some(self.names(false).any(|name| name == iface)),
        }
    }
}

pub use net_policy::is_public;

// BSD excludes these from accounting too. Other skip_iface rules
// govern address selection, not BSD traffic counters.
fn prefixed(iface: &str, prefixes: &[&str]) -> bool {
    prefixes.iter().any(|prefix| iface.starts_with(prefix))
}

pub(super) fn virtual_link(iface: &str) -> bool {
    prefixed(iface, &["docker", "lo", "tap", "tun", "tailscale", "utun", "wg"])
}

pub(in crate::collect) fn skip_iface(iface: &str) -> bool {
    // Common physical paths only check prefixes with their own first letter.
    match iface.as_bytes().first() {
        Some(b'c') => prefixed(iface, &["clash", "cni", "cali", "cilium"]),
        Some(b'e') => iface.starts_with("erspan"),
        Some(b'f') => prefixed(iface, &["flannel", "fwbr", "fwpr", "fwln"]),
        Some(b'm' | b'M') => iface.eq_ignore_ascii_case("meta") || iface.starts_with("mihomo"),
        Some(b'v') => prefixed(iface, &["veth", "virbr"]),
        Some(b'b' | b'g' | b'i' | b'k' | b'n' | b'p' | b'z') =>
            prefixed(iface, &["br-", "gretap", "ifb", "kube", "nerdctl", "podman", "zt"]),
        Some(b'l') => iface.starts_with("lxc") || virtual_link(iface),
        Some(b'd' | b't' | b'u' | b'w') => virtual_link(iface),
        _ => bool::default(),
    }
}

pub(in crate::collect) fn lends_address(iface: &str, addr: IpAddr) -> bool {
    let warp = matches!(addr, IpAddr::V6(v6) if v6.segments()[..2] == WARP_V6_PREFIX);
    !warp && (!skip_iface(iface) || (iface.starts_with("wg") && addr.is_ipv6() && is_public(addr)))
}

type RankedAddress = ((bool, bool), IpAddr);

// First address wins ties. Each platform feeds its own eligible candidates;
// temporary v6 is a secondary sort key, not a reason to prefer private v4.
#[derive(Debug, Default)]
pub(super) struct Addresses {
    best: [Option<RankedAddress>; 2],
}

impl Addresses {
    // Keep the native enumeration order: equal ranks are first-wins. Windows
    // can also record a fallback while deciding whether an address is preferred.
    pub(super) fn discover(
        transient: &[Ipv6Addr],
        mut accept: impl FnMut(&str, IpAddr, bool) -> bool,
    ) -> Self {
        let mut chosen = Self::default();
        for item in if_addrs::get_if_addrs().unwrap_or_default() {
            let ip = item.ip();
            let local = match ip {
                IpAddr::V4(ip) => ip.is_link_local(),
                IpAddr::V6(ip) => ip.is_unicast_link_local(),
            };
            if item.is_oper_up() && !local && accept(&item.name, ip, item.is_loopback()) {
                chosen.consider(ip, transient);
            }
        }
        chosen
    }

    pub(super) fn consider(&mut self, ip: IpAddr, transient: &[Ipv6Addr]) {
        let temporary = matches!(ip, IpAddr::V6(v6) if transient.contains(&v6));
        let rank = (!is_public(ip), temporary);
        let slot = &mut self.best[usize::from(ip.is_ipv6())];
        if slot.is_none_or(|(score, _)| rank < score) {
            *slot = Some((rank, ip));
        }
    }

    pub(super) fn finish(self) -> (String, String) {
        let [ip4, ip6] = self.best.map(|entry| entry.map_or_else(String::new, |(_, ip)| ip.to_string()));
        (ip4, ip6)
    }

    #[cfg(windows)]
    pub(super) fn or_else(self, fallback: Self) -> Self {
        match self.best {
            [None, None] => fallback,
            _ => self,
        }
    }
}

pub(in crate::collect) fn epoch<'a>(boot_id: &str, iface_names: impl Iterator<Item = &'a str>) -> Arc<str> {
    let mut names: Vec<&str> = iface_names.collect();
    names.sort_unstable();
    let mut hash = FNV_OFFSET;
    let mut feed = |byte: u8| {
        hash = (hash ^ u64::from(byte)).wrapping_mul(FNV_PRIME);
    };
    for (idx, iface) in names.iter().enumerate() {
        if idx != 0 {
            feed(b'\n');
        }
        iface.bytes().for_each(&mut feed);
    }
    format!("{boot_id}/{hash:016x}").into()
}

#[derive(Debug, Default)]
pub(super) struct NetRateTracker {
    window: CounterWindow,
    membership: Option<Arc<str>>,
}

impl NetRateTracker {
    /// A failed OS read isn't an empty NIC set. Keep the last cumulative
    /// counters and epoch, and measure the next rate over the entire gap.
    pub(in crate::collect) fn report<N: AsRef<str>>(
        &mut self,
        boot: &str,
        sample: Option<&[(N, u64, u64)]>,
        now: Instant,
    ) -> (Arc<str>, u64, u64, u64, u64) {
        let window = &mut self.window;
        let mut total = [0, 0];
        let Some(rows) = sample else {
            for &(_, pair) in window.devices.values() {
                accumulate(&mut total, pair, [0, 0]);
            }
            return (self.epoch(boot), total[0], total[1], 0, 0);
        };

        // Read all baselines before replacing any: duplicate labels in one
        // snapshot each refer to the prior tick, not to one another.
        let mut delta = [0, 0];
        for (name, rx, tx) in rows {
            let pair = [*rx, *tx];
            accumulate(&mut total, pair, [0, 0]);
            if let Some(&(_, prior)) = window.devices.get(name.as_ref()) {
                accumulate(&mut delta, pair, prior);
            }
        }
        let previous_count = window.devices.len();
        for (name, rx, tx) in rows {
            if window.record(name.as_ref(), [*rx, *tx]).is_none() {
                self.membership = None;
            }
        }
        let [rx, tx] = window.rates(now, delta, 1);
        let count = window.devices.len();
        if count != previous_count {
            self.membership = None;
        }
        let id = match rows.len() == count {
            true => self.epoch(boot),
            false => epoch(boot, rows.iter().map(|entry| entry.0.as_ref())),
        };
        (id, total[0], total[1], rx, tx)
    }

    // Retain the complete label, not just the hash. No sorting, formatting
    // or per-frame string allocation while this set and boot stay current.
    fn epoch(&mut self, boot: &str) -> Arc<str> {
        if let Some(id) = &self.membership {
            if id.rsplit_once('/').is_some_and(|(prefix, _)| prefix == boot) {
                return Arc::clone(id);
            }
        }
        let id = epoch(boot, self.window.devices.keys().map(String::as_str));
        self.membership = Some(Arc::clone(&id));
        id
    }

    #[cfg(test)]
    pub(in crate::collect) fn tracked_len(&self) -> usize {
        self.window.devices.len()
    }
}
