//! Any pasted text as a stream link: an accepted link is http(s) with a host, has no line break, NUL or user info,
//! fits the limit, parses back to itself, prints no query value, and gets a title with no control characters.

#![no_main]

use cv_player_rules::limits::URL_MAX;
use cv_player_rules::{StreamUrl, classify_link};
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let Ok(text) = std::str::from_utf8(data) else { return };
    let Ok(url) = StreamUrl::parse(text) else { return };
    let u = url.url();
    assert!(matches!(u.scheme(), "http" | "https"), "{url}");
    assert!(u.host_str().is_some_and(|h| !h.is_empty()), "{url}");
    assert!(u.username().is_empty() && u.password().is_none(), "{url}");
    assert!(url.as_str().len() <= URL_MAX);
    assert!(!url.as_str().contains(['\r', '\n', '\0']), "{url}");
    assert_eq!(
        StreamUrl::parse(url.as_str()).as_ref(),
        Ok(&url),
        "doesn't parse back to itself"
    );
    if let Some(query) = u.query() {
        for pair in query.split('&') {
            if let Some((_, value)) = pair.split_once('=')
                && !value.is_empty()
                && value != cv_core::error::HIDDEN
            {
                let shown = url.to_string();
                let shown_query = shown.split_once('?').map_or("", |(_, q)| q);
                assert!(
                    !shown_query.contains(&format!("={value}")),
                    "a query value shows: {shown}"
                );
            }
        }
    }
    let link = classify_link(&url);
    assert!(!link.title.chars().any(char::is_control), "{:?}", link.title);
});
