//! Any bytes, decoded as a room's chain and replayed: neither panics, decoding is canonical (what decodes re-encodes
//! to exactly the input), and a chain that replays is chosen as itself against itself.
//!
//! Input: the bytes of a chain as members send it.

#![no_main]

use cv_room_protocol::codec::{Writer, from_bytes, to_bytes};
use cv_room_protocol::ledger::{Chain, Choice, Entry, choose};
use cv_room_protocol::limits::MAX_OPS;
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let Ok(entries) = from_bytes::<Vec<Entry>>(data) else {
        return;
    };
    let mut w = Writer::new();
    w.list(&entries, MAX_OPS);
    assert_eq!(w.into_bytes(), data, "accepted a non-canonical encoding");
    let Ok(chain) = Chain::replay(entries) else {
        return;
    };
    assert_eq!(to_bytes(&chain), data);
    assert_eq!(choose(&chain, &chain), Choice::Ours { send_back: false });
});
