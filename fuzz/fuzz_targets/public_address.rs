//! Any IPv4 or IPv6 address against the IANA special-purpose address registries (written here independently, as
//! CIDR blocks): an address marked not globally reachable is never public, every IPv4 address not in a blocked
//! range is public, and an IPv4 address wrapped in IPv6 (mapped, NAT64, 6to4) is judged as the address itself.
//!
//! Input: 16 bytes, read as an IPv6 address and (its first 4) as an IPv4 address.

#![no_main]

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

use cv_net::public::is_public_ip;
use libfuzzer_sys::fuzz_target;

/// IPv4 blocks that aren't public: the registry's "not globally reachable" entries, plus multicast and the reserved
/// 240.0.0.0/4 (with broadcast). 192.0.0.0/24 is blocked whole (two anycast addresses in it are global; not needed).
const V4_BLOCKED: &[(u32, u8)] = &[
    (0x0000_0000, 8),  // 0.0.0.0/8 "this network"
    (0x0a00_0000, 8),  // 10.0.0.0/8 private
    (0x6440_0000, 10), // 100.64.0.0/10 shared (carrier-grade NAT)
    (0x7f00_0000, 8),  // 127.0.0.0/8 loopback
    (0xa9fe_0000, 16), // 169.254.0.0/16 link-local
    (0xac10_0000, 12), // 172.16.0.0/12 private
    (0xc000_0000, 24), // 192.0.0.0/24 IETF protocol assignments
    (0xc000_0200, 24), // 192.0.2.0/24 documentation
    (0xc0a8_0000, 16), // 192.168.0.0/16 private
    (0xc612_0000, 15), // 198.18.0.0/15 benchmarking
    (0xc633_6400, 24), // 198.51.100.0/24 documentation
    (0xcb00_7100, 24), // 203.0.113.0/24 documentation
    (0xe000_0000, 4),  // 224.0.0.0/4 multicast
    (0xf000_0000, 4),  // 240.0.0.0/4 reserved, and 255.255.255.255 broadcast
];

/// IPv6 blocks that are never public (not globally reachable, or not unicast). 2001::/23 is blocked whole (a few
/// global services sit in it: not needed). Global unicast is 2000::/3, so anything outside it isn't public either.
const V6_BLOCKED: &[(u128, u8)] = &[
    (0, 128),                     // ::/128 unspecified
    (1, 128),                     // ::1/128 loopback
    (0x0064_ff9b_0001 << 80, 48), // 64:ff9b:1::/48 local-use NAT64
    (0x0100 << 112, 64),          // 100::/64 discard
    (0x2001 << 112, 23),          // 2001::/23 IETF protocol assignments (Teredo, benchmarking...)
    (0x2001_0db8 << 96, 32),      // 2001:db8::/32 documentation
    (0x3fff << 112, 20),          // 3fff::/20 documentation
    (0x5f00 << 112, 16),          // 5f00::/16 segment routing
    (0xfc00 << 112, 7),           // fc00::/7 unique local
    (0xfe80 << 112, 10),          // fe80::/10 link-local
    (0xff00 << 112, 8),           // ff00::/8 multicast
];

fn in_v4(ip: u32, &(net, len): &(u32, u8)) -> bool {
    (ip ^ net) >> (32 - u32::from(len)) == 0
}

fn in_v6(ip: u128, &(net, len): &(u128, u8)) -> bool {
    len == 0 || (ip ^ net) >> (128 - u32::from(len)) == 0
}

fn v4_public(ip: Ipv4Addr) -> bool {
    !V4_BLOCKED.iter().any(|b| in_v4(u32::from(ip), b))
}

fuzz_target!(|data: &[u8]| {
    let Ok(bytes) = <[u8; 16]>::try_from(data) else { return };
    let v4 = Ipv4Addr::new(bytes[0], bytes[1], bytes[2], bytes[3]);
    let v6 = Ipv6Addr::from(bytes);

    assert_eq!(is_public_ip(IpAddr::V4(v4)), v4_public(v4), "{v4}");

    // IPv4 wrapped in IPv6 is judged as the IPv4 address.
    let o = v4.octets();
    let wrapped = [
        v4.to_ipv6_mapped(),
        Ipv6Addr::from((0x0064_ff9b_u128 << 96) | u128::from(u32::from(v4))), // NAT64, 64:ff9b::/96
        Ipv6Addr::new(
            0x2002,
            u16::from_be_bytes([o[0], o[1]]),
            u16::from_be_bytes([o[2], o[3]]),
            0,
            0,
            0,
            0,
            1,
        ), // 6to4
    ];
    for w in wrapped {
        assert_eq!(is_public_ip(IpAddr::V6(w)), v4_public(v4), "{w} wraps {v4}");
    }

    if is_public_ip(IpAddr::V6(v6)) {
        let bits = u128::from(v6);
        let wraps_public_v4 =
            v6.to_ipv4_mapped().is_some() || bits >> 32 == 0x0064_ff9b_u128 << 64 || bits >> 112 == 0x2002;
        if !wraps_public_v4 {
            assert!(
                in_v6(bits, &(0x2000 << 112, 3)),
                "{v6} is public but isn't global unicast"
            );
            for b in V6_BLOCKED {
                assert!(!in_v6(bits, b), "{v6} is public but is in a blocked range");
            }
        }
    }
});
