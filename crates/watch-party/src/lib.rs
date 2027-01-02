//! The watch-party feature ([`app::WatchParty`]). So far: the room's transports ([`transport`]: the trait the room
//! engine runs on, the real one over our peeroxide fork and an in-memory test network), the install identity
//! ([`identity`]), each link's state machine ([`link`]), the room engine ([`engine`]: joining, approvals, the host's
//! controls, succession, playback's network side), the sync controller's rules ([`sync`]) and the feature in the app
//! ([`app`]: the room service, the player's `PlaybackSync`).

#![forbid(unsafe_code)]

pub mod app;
pub mod engine;
pub mod identity;
pub mod link;
pub mod panel;
pub mod profile;
pub mod share;
pub mod sync;
pub mod transport;
