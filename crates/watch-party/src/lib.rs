//! The watch-party feature. So far: the room's transports ([`transport`]: the trait the room engine runs on, the real
//! one over our peeroxide fork and an in-memory test network), the install identity ([`identity`]), each link's
//! state machine ([`link`]) and the room engine ([`engine`]: create, join, approve, chat, leave).

#![forbid(unsafe_code)]

pub mod engine;
pub mod identity;
pub mod link;
pub mod transport;
