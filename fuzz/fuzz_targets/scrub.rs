//! Any text, with a key put in at any place: the scrubbed text never contains the key, and scrubbing again changes
//! nothing. (A key containing the hidden mark itself is left out: replacing it can't remove it.)
//!
//! Input: one byte (where the key goes, as a fraction of the text), the key, a newline, then the text.

#![no_main]

use cv_core::error::{HIDDEN, Secret, scrub};
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let Some((&at, rest)) = data.split_first() else { return };
    let Ok(rest) = std::str::from_utf8(rest) else { return };
    let Some((key, text)) = rest.split_once('\n') else {
        return;
    };
    if key.is_empty() || key.contains(HIDDEN) {
        return;
    }
    let mut cut = text.len() * usize::from(at) / 255;
    while !text.is_char_boundary(cut) {
        cut -= 1;
    }
    let text = format!("{}{key}{}", &text[..cut], &text[cut..]);
    let secret = Secret::new(key);

    let once = scrub(&text, &[&secret]);
    assert!(!once.contains(key), "the key survived: {once:?}");
    assert_eq!(scrub(&once, &[&secret]), once, "scrubbing again changed it");
});
