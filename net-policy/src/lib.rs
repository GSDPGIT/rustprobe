use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

pub fn is_public(ip: IpAddr) -> bool {
    match ip.to_canonical() {
        IpAddr::V4(ip) => is_public_v4(ip),
        IpAddr::V6(ip) => is_public_v6(ip),
    }
}

fn is_public_v4(ip: Ipv4Addr) -> bool {
    // Handle special-purpose blocks together, including the two public
    // anycast exceptions inside 192.0.0.0/24.
    match ip.octets() {
        [192, 0, 0, last] => matches!(last, 9 | 10),
        [0 | 224..=255, ..] | [100, 64..=127, ..] | [192, 88, 99, _] | [198, 18..=19, ..] => false,
        _ => !(ip.is_private() || ip.is_loopback() || ip.is_link_local() || ip.is_documentation()),
    }
}

fn is_public_v6(ip: Ipv6Addr) -> bool {
    // Adjacent allocations are coalesced. Match the first two hextets
    // directly, except for the individual special-purpose assignments.
    match ip.segments() {
        [0x2001, 1, 0, 0, 0, 0, 0, 1..=3] | [0x2001, 3, ..] | [0x2001, 4, 0x0112, ..] => true,
        [0x2001, 0x0db8, ..] => false, // documentation
        [0x2001, second, ..] => matches!(
            second,
            0x0200..=0x0fff | 0x1200..=0x4dff | 0x5000..=0x5fff | 0x8000..=0xbfff
        ),
        [0x2003, 0..=0x3fff, ..] | [0x2610 | 0x2620, 0..=0x01ff, ..] => true,
        [first, ..] => matches!(
            first,
            0x2400..=0x241f | 0x2600..=0x260f | 0x2630..=0x263f |
            0x2800..=0x280f | 0x2a00..=0x2a1f | 0x2c00..=0x2c0f
        ),
    }
}

#[macro_use]
#[path = "../../test-support/scenarios.rs"]
mod scenarios;

scenarios! {
    shared {
        fn classify<const N: usize>(expected: bool, inputs: [&str; N]) {
            for text in inputs {
                let addr = text.parse().unwrap_or_else(|_| panic!("invalid fixture: {text}"));
                assert_eq!(is_public(addr), expected, "{text}");
            }
        }
    }
    @unit {
        excludes_non_global_ipv4_ranges_and_keeps_global_exceptions {
            classify(false, [
                "192.0.0.4",
                "192.0.0.170",
                "192.0.2.1",
                "192.88.99.1",
                "198.18.0.1",
                "198.51.100.1",
                "203.0.113.1",
            ]);
            classify(true, ["192.0.0.9", "192.0.0.10", "192.31.196.1", "192.52.193.1", "192.175.48.1"]);
        }
        only_allocated_global_ipv6_and_global_special_exceptions_are_public {
            classify(false, [
                "2001:0::1",
                "2001:2::1",
                "2001:10::1",
                "2001:20::1",
                "2001:30::1",
                "2001:db8::1",
                "2001:1000::1",
                "2001:11ff::1",
                "2001:4e00::1",
                "2001:4fff::1",
                "2610:200::1",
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
            ]);
            classify(true, [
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
                "2001:fff::1",
                "2001:1200::1",
                "2001:5000::1",
                "2610:1ff::1",
                "2401:b60:1c::5",
                "2606:4700::1",
                "2620:4f:8000::1",
                "::ffff:1.1.1.1",
            ]);
        }
    }
}
