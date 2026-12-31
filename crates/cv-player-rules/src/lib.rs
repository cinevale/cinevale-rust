//! The player's rules as pure functions (`communications/plans/app/player/PLAN.md` §3.1): no I/O, no clock, no
//! randomness. Callers pass the time in. Each rule names the C++ line it comes from (`cinevale/cinevale` at
//! `ce27c57`).
//!
//! Text from outside (pasted links, shape names from hooks or settings) is checked here before the player sees it;
//! `StreamUrl::parse`, `classify_link` and `Shape::parse` are fuzzed (`fuzz/`).

#![forbid(unsafe_code)]
#![deny(clippy::indexing_slicing)]

pub mod controls;
pub mod format;
pub mod limits;
pub mod link;
pub mod live;
pub mod recording;
pub mod shape;
pub mod url;

pub use controls::{MiniFrame, PauseScreen, controls_hide, mini_frame};
pub use format::{format_time, track_label};
pub use link::{Link, classify_link};
pub use live::{GoLive, LiveClock};
pub use recording::{LocalStamp, recording_file_name, recording_title};
pub use shape::{BadShape, Shape};
pub use url::{HeaderText, SourceError, StreamUrl};
