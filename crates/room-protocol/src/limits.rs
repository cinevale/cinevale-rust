//! The room's size limits and election timings (watch-party PLAN.md section 2.2), each carried over from the C++ app unless it says so.
//! Counts are `u16`, the codec's list counts; times are durations the caller measures on its own clock.

use std::time::Duration;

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

/// Characters of a display name on the wire (`index.js:442`), counted in UTF-16 units as the C++ app's JavaScript and
/// Qt strings were, so an emoji costs two.
pub const MAX_NAME: usize = 64;
/// Characters of a chat message on the wire and shown (`index.js:395`, `P2PBridge.h:136`), in UTF-16 units.
pub const MAX_CHAT: usize = 4000;
/// Characters of a playing file's name (`index.js:578`), in UTF-16 units.
pub const MAX_FILE_NAME: usize = 255;
/// Characters of a shared title's name and title text (`ShareData.h:16`), in UTF-16 units.
pub const MAX_SHARE_TEXT: usize = 200;
/// Characters of a name as shown (`PeerName.h:8`), in UTF-16 units.
pub const MAX_NAME_SHOWN: usize = 24;
/// A channel's stream index (`index.js:98`).
pub const MAX_STREAM: u16 = 999;
/// A shared file's size: any real file is under a petabyte (`ShareData.h:17`).
pub const MAX_SHARE_SIZE: u64 = 1 << 50;
/// A playing file's size: JavaScript's largest safe integer, the C++ check (`index.js:577`).
pub const MAX_FILE_SIZE: u64 = (1 << 53) - 1;
/// The playback rate range in permille (0.25–4, `index.js:576`).
pub const RATE_PERMILLE: std::ops::RangeInclusive<u16> = 250..=4000;
/// A shared title's year range (`ShareData.h:59`).
pub const YEAR: std::ops::RangeInclusive<u16> = 1800..=9999;

/// Without the host this long, a member may ask for votes and give them (`index.js:71`).
pub const VOTE_AFTER: Duration = Duration::from_secs(10);
/// The n-th member in line waits n steps longer before asking for votes or falling back (`index.js:70`).
pub const SUCCESSION_STEP: Duration = Duration::from_secs(5);
/// A candidate without a majority by then asks again with a new attempt (`index.js:72`).
pub const ELECTION_TIMEOUT: Duration = Duration::from_secs(4);
/// No majority by then: the first member in line takes over on its own word (`index.js:73`).
pub const HOSTLESS: Duration = Duration::from_secs(120);
/// Others take that word once they've been without the host this long themselves (`index.js:74`).
pub const HOSTLESS_ACCEPT: Duration = Duration::from_secs(90);
