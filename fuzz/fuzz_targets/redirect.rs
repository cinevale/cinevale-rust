//! A redirect from any start address to any `Location`, for a request with or without a key, public-only or not.
//! An accepted hop must be a web address with a host, stay on the key's server, pass the public-host rule, and parse
//! back to the same host (the host checked is the host contacted).
//!
//! Input: one byte of options, then the start address, a newline, and the `Location` bytes.

#![no_main]

use std::time::Duration;

use cv_core::error::Secret;
use cv_net::public::{is_public_ip, is_public_name};
use cv_net::{Reach, Request, check_target, next_hop_for_fuzzing};
use libfuzzer_sys::fuzz_target;
use url::{Host, Url};

fuzz_target!(|data: &[u8]| {
    let Some((&options, rest)) = data.split_first() else {
        return;
    };
    let Some(newline) = rest.iter().position(|&b| b == b'\n') else {
        return;
    };
    let (start, location) = (&rest[..newline], &rest[newline + 1..]);
    let Ok(start) = std::str::from_utf8(start) else { return };
    let reach = if options & 1 == 0 {
        Reach::PublicOnly
    } else {
        Reach::UserConfigured
    };
    let with_key = options & 2 != 0;
    let Ok(mut request) = Request::get(start, 1, Duration::from_secs(1), reach) else {
        return;
    };
    if with_key {
        request = request.secret(Secret::new("key"));
    }
    let Ok(next) = next_hop_for_fuzzing(location, &request) else {
        return;
    };

    assert!(matches!(next.scheme(), "http" | "https"), "{next}");
    let host = next.host().expect("an accepted hop has a host");
    if with_key {
        let first = Url::parse(start).expect("parsed by Request::get");
        assert_eq!(
            next.origin(),
            first.origin(),
            "a key left its server: {first} -> {next}"
        );
    }
    if reach == Reach::PublicOnly {
        assert!(check_target(&next, reach).is_ok(), "{next}");
        match host.clone() {
            Host::Ipv4(ip) => assert!(is_public_ip(ip.into()), "{next}"),
            Host::Ipv6(ip) => assert!(is_public_ip(ip.into()), "{next}"),
            Host::Domain(name) => assert!(is_public_name(name), "{next}"),
        }
    }
    // What's sent is the address written out: it must mean the same host.
    let again = Url::parse(next.as_str()).expect("an accepted hop parses back");
    assert_eq!(again.host(), Some(host), "{next}");
    assert_eq!(again.port_or_known_default(), next.port_or_known_default(), "{next}");
});
