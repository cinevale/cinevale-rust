//! The room's size limits (watch-party PLAN.md section 2.2), each carried over from the C++ app unless it says so.
//! Counts are `u16`, the codec's list counts.

/// Entries in one room's chain (`roomstate.js:23`).
pub const MAX_OPS: u16 = 256;
/// Entries at the end of the chain only kicks, hand-overs, takeovers and closing may use, so a room that filled up with
/// joins and answered takeovers can still remove someone, change host and end (`roomstate.js:192-193`).
pub const KEPT: u16 = 16;
/// Members, the host included: well below [`MAX_OPS`], so adds alone can't use up the entries removal needs
/// (`roomstate.js:26`).
pub const MAX_MEMBERS: u16 = 64;
/// Members one member the host let in may bring in, counting everyone those bring in (`roomstate.js:28`).
pub const MAX_BROUGHT: u16 = 8;
/// Votes one takeover may carry: the most any election needs, a majority of [`MAX_MEMBERS`] (the ledger also refuses
/// more votes than the roster needs). New: bounds the worst-case chain.
pub const MAX_VOTES: u16 = MAX_MEMBERS / 2 + 1;
/// One wire message. Replaces the C++ 256 KiB line: the binary worst-case chain must fit.
pub const MAX_MESSAGE: usize = 2 * 1024 * 1024;
