//! Any text as a picture shape: an accepted one is finite and in range; "" alone is the video's own shape.

#![no_main]

use cv_player_rules::Shape;
use cv_player_rules::shape::RANGE;
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let Ok(text) = std::str::from_utf8(data) else { return };
    match Shape::parse(text) {
        Ok(None) => assert!(text.is_empty()),
        Ok(Some(shape)) => {
            assert!(shape.ratio().is_finite());
            assert!(
                (RANGE.0..=RANGE.1).contains(&shape.ratio()),
                "{text:?} -> {}",
                shape.ratio()
            );
        }
        Err(_) => assert!(!text.is_empty()),
    }
});
