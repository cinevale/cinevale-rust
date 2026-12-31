//! Any bytes, decoded as a room message: decoding never panics, and whatever is accepted re-encodes to exactly the
//! input (one encoding per message).
//!
//! Input: one message as a peer sends it.

#![no_main]

use cv_room_protocol::codec::{from_bytes, to_bytes};
use cv_room_protocol::wire::Wire;
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    if let Ok(message) = from_bytes::<Wire>(data) {
        assert_eq!(to_bytes(&message), data, "accepted a non-canonical encoding");
    }
});
