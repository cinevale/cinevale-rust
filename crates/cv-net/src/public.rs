//! The public-host rule (AGENTS.md section 5): requests nobody clicked on (logos, stream checks) go only to public
//! hosts, so a hostile list or reply can't make the app reach into the user's network (a router's admin page, a
//! NAS, `localhost`).
//!
//! A host passes when its name looks public and **every** address it resolves to is global unicast. The resolver
//! below applies the rule while resolving, so the connection is made to the very addresses that were checked: no
//! second lookup an attacker could answer differently.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};

use reqwest::dns::{Addrs, Name, Resolve, Resolving};

/// Whether `ip` is a global unicast address: not private, loopback, link-local, carrier-grade NAT, multicast,
/// broadcast, documentation, benchmarking or reserved. An IPv6 address wrapping an IPv4 one is judged by the IPv4.
#[must_use]
pub fn is_public_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => is_public_v4(v4),
        IpAddr::V6(v6) => is_public_v6(v6),
    }
}

fn is_public_v4(ip: Ipv4Addr) -> bool {
    let [a, b, c, _] = ip.octets();
    !(ip.is_unspecified()
        || ip.is_loopback()
        || ip.is_private()
        || ip.is_link_local()
        || ip.is_broadcast()
        || ip.is_multicast()
        || ip.is_documentation()
        || a == 0 // "this network"
        || (a == 100 && (64..128).contains(&b)) // carrier-grade NAT, 100.64.0.0/10
        || (a == 192 && b == 0 && c == 0) // IETF protocol assignments, 192.0.0.0/24
        || (a == 198 && (b == 18 || b == 19)) // benchmarking, 198.18.0.0/15
        || a >= 240) // reserved, 240.0.0.0/4
}

fn is_public_v6(ip: Ipv6Addr) -> bool {
    if let Some(v4) = ip.to_ipv4_mapped() {
        return is_public_v4(v4);
    }
    let seg = ip.segments();
    // NAT64 (64:ff9b::/96) and 6to4 (2002::/16) carry an IPv4 address: judge that one.
    if seg[0] == 0x64 && seg[1] == 0xff9b && seg[2..6] == [0, 0, 0, 0] {
        return is_public_v4(embedded_v4(seg[6], seg[7]));
    }
    if seg[0] == 0x2002 {
        return is_public_v4(embedded_v4(seg[1], seg[2]));
    }
    // Global unicast is 2000::/3; within it, IETF protocol assignments (2001::/23: Teredo, benchmarking...) and
    // documentation (2001:db8::/32, 3fff::/20) aren't public.
    (seg[0] & 0xe000) == 0x2000
        && !(seg[0] == 0x2001 && (seg[1] < 0x0200 || seg[1] == 0x0db8))
        && !(seg[0] == 0x3fff && seg[1] < 0x1000)
}

/// The IPv4 address carried in two IPv6 segments.
fn embedded_v4(high: u16, low: u16) -> Ipv4Addr {
    Ipv4Addr::from((u32::from(high) << 16) | u32::from(low))
}

/// Names that are never public, whatever they resolve to.
const LOCAL_SUFFIXES: &[&str] = &[
    ".local",
    ".localhost",
    ".internal",
    ".lan",
    ".home.arpa",
    ".localdomain",
];

/// Whether a host name may be public: it has a dot and no local suffix. (Its addresses are checked when resolved.)
#[must_use]
pub fn is_public_name(host: &str) -> bool {
    let host = host.trim_end_matches('.').to_ascii_lowercase();
    host.contains('.') && host != "localhost" && !LOCAL_SUFFIXES.iter().any(|s| host.ends_with(s))
}

/// Why a host isn't public.
#[derive(Debug, thiserror::Error)]
#[error("{0} isn't a public host")]
pub struct NotPublic(pub String);

/// A host's resolved addresses, if every one is public (one private address is enough to refuse: the connection
/// could go to any of them).
///
/// # Errors
/// [`NotPublic`] when there are none or any isn't public.
pub fn only_public(host: &str, addrs: Vec<SocketAddr>) -> Result<Vec<SocketAddr>, NotPublic> {
    if addrs.is_empty() || !addrs.iter().all(|a| is_public_ip(a.ip())) {
        return Err(NotPublic(host.to_owned()));
    }
    Ok(addrs)
}

/// The resolver for public-only requests: resolves with the system, then passes the addresses on only if every one
/// is public.
#[derive(Debug, Default)]
pub struct PublicResolver;

impl Resolve for PublicResolver {
    fn resolve(&self, name: Name) -> Resolving {
        let host = name.as_str().to_owned();
        Box::pin(async move {
            if !is_public_name(&host) {
                return Err(Box::new(NotPublic(host)) as Box<dyn std::error::Error + Send + Sync>);
            }
            let addrs: Vec<SocketAddr> = tokio::net::lookup_host((host.as_str(), 0)).await?.collect();
            let addrs =
                only_public(&host, addrs).map_err(|e| Box::new(e) as Box<dyn std::error::Error + Send + Sync>)?;
            Ok(Box::new(addrs.into_iter()) as Addrs)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_name_that_resolves_to_a_private_address_is_refused_by_the_resolver() {
        // Passes the name check (it has a dot), resolves (offline) to loopback: the resolver refuses it.
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let name: Name = "127.0.0.1".parse().unwrap();
        assert!(is_public_name(name.as_str()));
        let err = rt.block_on(PublicResolver.resolve(name)).err().unwrap();
        assert!(err.downcast_ref::<NotPublic>().is_some(), "{err}");
    }

    fn ip(s: &str) -> IpAddr {
        s.parse().unwrap()
    }

    #[test]
    fn public_addresses() {
        for p in [
            "1.1.1.1",
            "93.184.216.34",
            "8.8.8.8",
            "2606:4700:4700::1111",
            "2a00:1450:4001:80b::200e",
            // Just outside the blocked 2001::/23 and 3fff::/20.
            "2001:200::1",
            "3fff:1000::1",
        ] {
            assert!(is_public_ip(ip(p)), "{p}");
        }
    }

    #[test]
    fn addresses_that_reach_into_a_network_are_not_public() {
        for p in [
            "127.0.0.1",
            "10.0.0.1",
            "172.16.5.4",
            "192.168.1.1",
            "169.254.169.254",
            "100.64.0.1",
            "100.127.255.255",
            "0.0.0.0",
            "0.1.2.3",
            "255.255.255.255",
            "224.0.0.1",
            "240.0.0.1",
            "192.0.0.8",
            "192.0.2.1",
            "198.18.0.1",
            "198.51.100.7",
            "203.0.113.9",
            "::",
            "::1",
            "fe80::1",
            "fc00::1",
            "fd12:3456::1",
            "ff02::1",
            "2001:db8::1",
            "2001:0::1",
            // The rest of 2001::/23 (IETF protocol assignments: benchmarking 2001:2::/48 and others), and the
            // documentation block 3fff::/20. Found by the public_address fuzz target.
            "2001:1:db8::1:0:1",
            "2001:2::1",
            "2001:1ff:ffff::1",
            "3fff::1",
            "3fff:fff:ffff::1",
            "::ffff:127.0.0.1",
            "::ffff:192.168.0.1",
            "64:ff9b::a00:1",
            "2002:c0a8:101::1",
        ] {
            assert!(!is_public_ip(ip(p)), "{p}");
        }
        // Wrapped public IPv4 stays public.
        assert!(is_public_ip(ip("::ffff:1.1.1.1")));
        assert!(is_public_ip(ip("64:ff9b::101:101")));
    }

    #[test]
    fn local_names_are_never_public() {
        for n in ["example.com", "image.tmdb.org", "iptv-org.github.io", "EXAMPLE.COM."] {
            assert!(is_public_name(n), "{n}");
        }
        for n in [
            "localhost",
            "LOCALHOST",
            "router",
            "nas.local",
            "x.localhost",
            "printer.lan",
            "a.home.arpa",
            "box.internal",
            "h.localdomain",
        ] {
            assert!(!is_public_name(n), "{n}");
        }
    }

    #[test]
    fn one_private_address_among_public_ones_is_enough_to_refuse() {
        let sa = |s: &str| SocketAddr::new(ip(s), 443);
        assert!(only_public("ok.example", vec![sa("1.1.1.1"), sa("2606:4700::1")]).is_ok());
        // A name that answers both a public and a private address (DNS rebinding) is refused.
        assert!(only_public("rebind.example", vec![sa("1.1.1.1"), sa("192.168.1.1")]).is_err());
        assert!(only_public("empty.example", vec![]).is_err());
    }

    #[test]
    fn the_resolver_refuses_names_that_resolve_to_private_addresses() {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        // Refused by name, before any lookup.
        for host in ["localhost", "localhost.", "router"] {
            let name: Name = host.parse().unwrap();
            assert!(rt.block_on(PublicResolver.resolve(name)).is_err(), "{host}");
        }
    }
}
