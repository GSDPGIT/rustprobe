use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

// Each entry is (second-hextet network, full IANA prefix length) for 2001:: allocations.
const IPV6_2001_GLOBAL_UNICAST_ALLOCATIONS: &[(u16, u32)] = &[
    (0x0200, 23),
    (0x0400, 23),
    (0x0600, 23),
    (0x0800, 22),
    (0x0c00, 23),
    (0x0e00, 23),
    (0x1200, 23),
    (0x1400, 22),
    (0x1800, 23),
    (0x1a00, 23),
    (0x1c00, 22),
    (0x2000, 19),
    (0x4000, 23),
    (0x4200, 23),
    (0x4400, 23),
    (0x4600, 23),
    (0x4800, 23),
    (0x4a00, 23),
    (0x4c00, 23),
    (0x5000, 20),
    (0x8000, 19),
    (0xa000, 20),
    (0xb000, 20),
];

pub fn is_public(ip: IpAddr) -> bool {
    match ip.to_canonical() {
        IpAddr::V4(ip) => is_public_v4(ip),
        IpAddr::V6(ip) => is_public_v6(ip),
    }
}

fn is_public_v4(ip: Ipv4Addr) -> bool {
    let [a, b, c, d] = ip.octets();
    !(ip.is_private()
        || ip.is_loopback()
        || ip.is_link_local()
        || ip.is_broadcast()
        || ip.is_documentation()
        || ip.is_unspecified()
        || a == 0
        || a >= 224
        || (a == 100 && b & 0xc0 == 64)
        || (a == 192 && b == 0 && c == 0 && !matches!(d, 9 | 10))
        || (a == 192 && b == 88 && c == 99)
        || (a == 198 && b & 0xfe == 18))
}

fn is_public_v6(ip: Ipv6Addr) -> bool {
    let [a, b, c, d, e, f, g, h] = ip.segments();
    // Track only IANA-assigned global-unicast aggregates. The partially
    // allocated 2001::/23 range is limited to its globally reachable entries.
    let assigned_2001 = a == 0x2001
        && b != 0x0db8
        && IPV6_2001_GLOBAL_UNICAST_ALLOCATIONS.iter().any(|&(prefix, prefix_len)| {
            let mask = u16::MAX << (32 - prefix_len);
            b & mask == prefix
        });

    let assigned_2001_special = a == 0x2001
        && ((b == 1 && c == 0 && d == 0 && e == 0 && f == 0 && g == 0 && matches!(h, 1..=3))
            || b == 3
            || (b == 4 && c == 0x0112));

    assigned_2001
        || assigned_2001_special
        || (a == 0x2003 && b & 0xc000 == 0)
        || (a & 0xfff0 == 0x2400)
        || (a & 0xfff0 == 0x2410)
        || (a & 0xfff0 == 0x2600)
        || (a == 0x2610 && b & 0xfe00 == 0)
        || (a == 0x2620 && b & 0xfe00 == 0)
        || (a & 0xfff0 == 0x2630)
        || (a & 0xfff0 == 0x2800)
        || (a & 0xfff0 == 0x2a00)
        || (a & 0xfff0 == 0x2a10)
        || (a & 0xfff0 == 0x2c00)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::*;

    fn ip(value: &str) -> IpAddr {
        value.parse().expect("valid test IP address")
    }

    #[test]
    fn excludes_non_global_ipv4_ranges_and_keeps_global_exceptions() {
        for address in [
            "192.0.0.4",
            "192.0.0.170",
            "192.0.2.1",
            "192.88.99.1",
            "198.18.0.1",
            "198.51.100.1",
            "203.0.113.1",
        ] {
            assert!(!is_public(ip(address)), "{address}");
        }
        for address in ["192.0.0.9", "192.0.0.10", "192.31.196.1", "192.52.193.1", "192.175.48.1"] {
            assert!(is_public(ip(address)), "{address}");
        }
    }

    #[test]
    fn only_allocated_global_ipv6_and_global_special_exceptions_are_public() {
        for address in [
            "2001:0::1",
            "2001:2::1",
            "2001:10::1",
            "2001:20::1",
            "2001:30::1",
            "2001:db8::1",
            "2002::1",
            "2d00::1",
            "2e00::1",
            "3000::1",
            "3fff::1",
            "3fff:1000::1",
            "4000::1",
            "::ffff:127.0.0.1",
            "::ffff:10.0.0.1",
            "::ffff:192.0.0.4",
        ] {
            assert!(!is_public(ip(address)), "{address}");
        }
        for address in [
            "2001:1::1",
            "2001:1::2",
            "2001:1::3",
            "2001:3::1",
            "2001:4:112::1",
            "2001:0bff::1",
            "2001:17ff::1",
            "2001:1fff::1",
            "2001:3fff::1",
            "2001:5fff::1",
            "2001:9fff::1",
            "2001:afff::1",
            "2001:bfff::1",
            "2001:4dff::1",
            "2401:b60:1c::5",
            "2606:4700::1",
            "2620:4f:8000::1",
            "::ffff:1.1.1.1",
        ] {
            assert!(is_public(ip(address)), "{address}");
        }
    }
}
