//! Network interface filtering, host IP ranking, epoch fingerprinting,
//! and per-interface throughput rate tracking.

use super::{accumulate, CounterWindow};
use std::net::{IpAddr, Ipv6Addr};
use std::time::Instant;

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
    let invalid_shape = candidate.is_empty()
        || candidate.starts_with('-')
        || candidate.chars().any(char::is_control);
    if invalid_shape {
        return false;
    }
    allow_spaces || !candidate.contains(char::is_whitespace)
}

impl Ifaces {
    pub fn parse(raw_spec: &str) -> Result<Self, String> {
        let tokens: Vec<&str> =
            raw_spec.split(',').map(str::trim).filter(|item| !item.is_empty()).collect();
        let mut parsed = Self { spec: tokens.join(","), only: Vec::new(), skip: Vec::new() };
        for token in tokens {
            let (bucket, iface) = if let Some(excluded) = token.strip_prefix('-') {
                (&mut parsed.skip, excluded)
            } else {
                (&mut parsed.only, token)
            };
            if !valid_iface_name(iface, cfg!(windows)) {
                return Err(format!(
                    "--iface: {token:?} is not an interface name; give full names separated by commas"
                ));
            }
            bucket.push(iface.to_string());
        }
        Ok(parsed)
    }

    pub(in crate::collect) fn matches_explicit(&self, iface: &str) -> Option<bool> {
        if self.skip.iter().any(|item| item == iface) {
            return Some(false);
        }
        if !self.only.is_empty() {
            return Some(self.only.iter().any(|item| item == iface));
        }
        None
    }
}

#[inline]
pub fn is_public(addr: IpAddr) -> bool {
    net_policy::is_public(addr)
}

pub(in crate::collect) fn skip_iface(iface: &str) -> bool {
    if iface.eq_ignore_ascii_case("meta") {
        return true;
    }
    // Only compare virtual-interface prefixes sharing the first byte. This
    // keeps a short path for common physical eth/en/wlan device names.
    match iface.as_bytes().first() {
        Some(b'b') => iface.starts_with("br-"),
        Some(b'c') => iface.starts_with("clash") || iface.starts_with("cni") || iface.starts_with("cali") || iface.starts_with("cilium"),
        Some(b'd') => iface.starts_with("docker"),
        Some(b'e') => iface.starts_with("erspan"),
        Some(b'f') => iface.starts_with("flannel") || iface.starts_with("fwbr") || iface.starts_with("fwpr") || iface.starts_with("fwln"),
        Some(b'g') => iface.starts_with("gretap"),
        Some(b'i') => iface.starts_with("ifb"),
        Some(b'k') => iface.starts_with("kube"),
        Some(b'l') => iface.starts_with("lo") || iface.starts_with("lxc"),
        Some(b'm') => iface.starts_with("mihomo"),
        Some(b'n') => iface.starts_with("nerdctl"),
        Some(b'p') => iface.starts_with("podman"),
        Some(b't') => iface.starts_with("tap") || iface.starts_with("tun") || iface.starts_with("tailscale"),
        Some(b'u') => iface.starts_with("utun"),
        Some(b'v') => iface.starts_with("veth") || iface.starts_with("virbr"),
        Some(b'w') => iface.starts_with("wg"),
        Some(b'z') => iface.starts_with("zt"),
        _ => false,
    }
}

pub(in crate::collect) fn lends_address(iface: &str, addr: IpAddr) -> bool {
    if let IpAddr::V6(v6) = addr {
        if v6.segments()[..2] == WARP_V6_PREFIX {
            return false;
        }
    }
    if !skip_iface(iface) {
        return true;
    }
    iface.starts_with("wg") && addr.is_ipv6() && is_public(addr)
}

pub(super) fn link_local(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => v4.is_link_local(),
        IpAddr::V6(v6) => v6.is_unicast_link_local(),
    }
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
            if item.is_oper_up() && !link_local(ip) && accept(&item.name, ip, item.is_loopback()) {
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
        if self.best == [None, None] { fallback } else { self }
    }
}

pub(in crate::collect) fn epoch<'a>(
    boot_id: &str,
    iface_names: impl Iterator<Item = &'a str>,
) -> String {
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
        let id = if rows.len() == count {
            self.epoch(boot)
        } else {
            epoch(boot, rows.iter().map(|entry| entry.0.as_ref()))
        };
        (id, total[0], total[1], rx, tx)
    }

    fn epoch(&mut self, boot: &str) -> String {
        let hash = self.membership.get_or_insert_with(|| {
            fingerprint(self.window.devices.keys().map(String::as_str))
        });
        format!("{boot}/{hash:016x}")
    }

    #[cfg(test)]
    pub(in crate::collect) fn tracked_len(&self) -> usize {
        self.window.devices.len()
    }
}
