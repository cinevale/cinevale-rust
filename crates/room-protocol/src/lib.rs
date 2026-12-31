//! The watch-party protocol's rules, with no I/O, async, clocks or randomness (callers pass random bytes and times),
//! because everything here parses what room peers send: the canonical binary codec every signed message uses, the
//! signature domains, invite codes, the room keys, topics and link proofs derived from codes and secrets, and the
//! signed room ledger with the rosters and votes its takeovers carry, tickets and re-keys, the takeover and election
//! rules over what a member can see, every wire message with its field checks, and how to clean peers' text and follow
//! the host's playback.

#![forbid(unsafe_code)]
#![deny(clippy::indexing_slicing)]

pub mod code;
pub mod codec;
pub mod drift;
pub mod keys;
pub mod ledger;
pub mod limits;
pub mod media;
pub mod names;
pub mod roster;
pub mod takeover;
pub mod text;
pub mod wire;
