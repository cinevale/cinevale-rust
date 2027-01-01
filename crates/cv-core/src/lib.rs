//! Cinevale's shared basics, used by every other crate: the names the app goes by, its home folder, files written
//! whole, errors safe to show, owned background work, generations for results that can be overtaken, validated ids
//! and time; and the settings and secrets files.
//!
//! No GPUI and no async runtime here, so the pure crates (parsers, rules) can use these types too.

pub mod error;
pub mod fs;
pub mod generation;
pub mod home;
pub mod ids;
pub mod names;
pub mod recent_log;
pub mod settings;
pub mod task;
pub mod time;
