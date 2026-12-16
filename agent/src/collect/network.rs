//! Network interface filtering, host IP ranking, epoch fingerprinting,
//! and per-interface throughput rate tracking.

use super::{accumulate, CounterWindow};
use std::{
    net::{IpAddr, Ipv6Addr},
    time::Instant,
};

/// Cloudflare WARP `/32` IPv6 prefix excluded from host identity addresses.
const WARP_V6_PREFIX: [u16; 2] = [0x2606, 0x4700];

/// FNV-1a 64-bit parameters for interface-set epoch hashing.
const FNV_OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
const FNV_PRIME: u64 = 0x0100_0000_01b3;

/// Parsed `--iface` traffic filter specification.
#[derive(Default)]
pub struct Ifaces {
    pub(in crate::collect) spec: String,
    pub(in crate::collect) only: Vec<String>,
    pub(in crate::collect) skip: Vec<String>,
}

pub(in crate::collect) fn valid_iface_name(candidate: &str, allow_spaces: bool) -> bool {
    !candidate.is_empty()
        && !candidate.starts_with('-')
        && !candidate.chars().any(|ch| ch.is_control() || (!allow_spaces && ch.is_whitespace()))
}

impl Ifaces {
    pub fn parse(raw_spec: &str) -> Result<Self, String> {
        let mut result = Self::default();
        for token in raw_spec.split(',').map(str::trim).filter(|part| !part.is_empty()) {
            let (bucket, name) = match token.strip_prefix('-') {
                Some(name) => (&mut result.skip, name),
                None => (&mut result.only, token),
            };
            if !valid_iface_name(name, cfg!(windows)) {
                let hint = "give full names separated by commas";
                return Err(format!("--iface: {token:?} is not an interface name; {hint}"));
            }
            bucket.push(name.to_owned());
            if !result.spec.is_empty() {
                result.spec.push(',');
            }
            result.spec.push_str(token);
        }
        Ok(result)
    }

    pub(in crate::collect) fn matches_explicit(&self, iface: &str) -> Option<bool> {
        let includes = |items: &[String]| items.iter().any(|name| name == iface);
        match (includes(&self.skip), self.only.is_empty()) {
            (true, _) => Some(false),
            (false, true) => None,
            (false, false) => Some(includes(&self.only)),
        }
    }
}

pub use net_policy::is_public;

// BSD excludes these from accounting too. Other skip_iface rules
// govern address selection, not BSD traffic counters.
pub(super) fn virtual_link(iface: &str) -> bool {
    match iface.as_bytes().first() {
        Some(b'd') => iface.starts_with("docker"),
        Some(b'l') => iface.starts_with("lo"),
        Some(b't') => iface.starts_with("tap") || iface.starts_with("tun") || iface.starts_with("tailscale"),
        Some(b'u') => iface.starts_with("utun"),
        Some(b'w') => iface.starts_with("wg"),
        _ => false,
    }
}

pub(in crate::collect) fn skip_iface(iface: &str) -> bool {
    // Only compare virtual-interface prefixes sharing the first byte. This
    // keeps a short path for common physical eth/en/wlan device names.
    match iface.as_bytes().first() {
        Some(b'b') => iface.starts_with("br-"),
        Some(b'c') => {
            iface.starts_with("clash")
                || iface.starts_with("cni")
                || iface.starts_with("cali")
                || iface.starts_with("cilium")
        }
        Some(b'e') => iface.starts_with("erspan"),
        Some(b'f') => {
            iface.starts_with("flannel")
                || iface.starts_with("fwbr")
                || iface.starts_with("fwpr")
                || iface.starts_with("fwln")
        }
        Some(b'g') => iface.starts_with("gretap"),
        Some(b'i') => iface.starts_with("ifb"),
        Some(b'k') => iface.starts_with("kube"),
        Some(b'l') if iface.starts_with("lxc") => true,
        Some(b'm' | b'M') => iface.eq_ignore_ascii_case("meta") || iface.starts_with("mihomo"),
        Some(b'n') => iface.starts_with("nerdctl"),
        Some(b'p') => iface.starts_with("podman"),
        Some(b'v') => iface.starts_with("veth") || iface.starts_with("virbr"),
        Some(b'z') => iface.starts_with("zt"),
        _ => virtual_link(iface),
    }
}

pub(in crate::collect) fn lends_address(iface: &str, addr: IpAddr) -> bool {
    let warp = matches!(addr, IpAddr::V6(v6) if v6.segments()[..2] == WARP_V6_PREFIX);
    !warp && (!skip_iface(iface) || (iface.starts_with("wg") && addr.is_ipv6() && is_public(addr)))
}

type RankedAddress = ((bool, bool), IpAddr);

// First address wins ties. Each platform feeds its own eligible candidates;
// temporary v6 is a secondary sort key, not a reason to prefer private v4.
#[derive(Default)]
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
        let [v4, v6] = self.best.map(|entry| entry.map_or_else(String::new, |(_, ip)| ip.to_string()));
        (v4, v6)
    }

    #[cfg(windows)]
    pub(super) fn or_else(self, fallback: Self) -> Self {
        match self.best {
            [None, None] => fallback,
            _ => self,
        }
    }
}

pub(in crate::collect) fn epoch<'a>(boot_id: &str, iface_names: impl Iterator<Item = &'a str>) -> String {
    format!("{boot_id}/{:016x}", fingerprint(iface_names))
}

fn fingerprint<'a>(iface_names: impl Iterator<Item = &'a str>) -> u64 {
    let mut sorted: Vec<&str> = iface_names.collect();
    sorted.sort_unstable();
    let mut hash = FNV_OFFSET;
    let mut feed = |byte: u8| {
        hash = (hash ^ u64::from(byte)).wrapping_mul(FNV_PRIME);
    };
    for (idx, iface) in sorted.iter().enumerate() {
        if idx != 0 {
            feed(b'\n');
        }
        iface.bytes().for_each(&mut feed);
    }
    hash
}

#[derive(Default)]
pub(super) struct NetRateTracker {
    window: CounterWindow,
    membership: Option<u64>,
}

impl NetRateTracker {
    /// A failed OS read isn't an empty NIC set. Keep the last cumulative
    /// counters and epoch, and measure the next rate over the entire gap.
    pub(in crate::collect) fn report<N: AsRef<str>>(
        &mut self,
        boot: &str,
        sample: Option<&[(N, u64, u64)]>,
        now: Instant,
    ) -> (String, u64, u64, u64, u64) {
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

    fn epoch(&mut self, boot: &str) -> String {
        let hash = self
            .membership
            .get_or_insert_with(|| fingerprint(self.window.devices.keys().map(String::as_str)));
        format!("{boot}/{hash:016x}")
    }

    #[cfg(test)]
    pub(in crate::collect) fn tracked_len(&self) -> usize {
        self.window.devices.len()
    }
}
