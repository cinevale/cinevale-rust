//! The watch-party protocol's rules, with no I/O, async, clocks or randomness (callers pass random bytes and times),
//! because everything here parses what room peers send: the canonical binary codec every signed message uses, the
//! signature domains, invite codes, the room keys, topics and link proofs derived from codes and secrets, and the
//! signed room ledger with the rosters and votes its takeovers carry.

#![forbid(unsafe_code)]
#![deny(clippy::indexing_slicing)]

pub mod code;
pub mod codec;
pub mod keys;
pub mod ledger;
pub mod limits;
pub mod names;
pub mod roster;
