//! The watch-party feature. So far: the room's transports ([`transport`]: the trait the room engine runs on, the real
//! one over our peeroxide fork and an in-memory test network) and the install identity ([`identity`]).

#![forbid(unsafe_code)]

pub mod identity;
pub mod transport;
