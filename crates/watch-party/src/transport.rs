//! What the room engine needs from a network, so the same engine runs on the real one ([`peeroxide`]) and in tests on
//! [`memory`]: meet peers on a topic or by key, links that say who is at the other end and give whole messages up to
//! [`MAX_MESSAGE`], and a firewall that refuses keys before they connect.
//!
//! Owner: the room actor owns its transport and every link's sender; each link's [`LinkReceiver`] is owned by that
//! link's reader task. `send` and `recv` aren't cancel-safe (a message may be half written or half read): call them
//! from the owning task, never as a losing `select!` branch.

use std::future::Future;
use std::net::SocketAddr;
use std::sync::Arc;

pub use cv_room_protocol::limits::MAX_MESSAGE;

pub mod memory;
pub mod peeroxide;

/// Keys to refuse: called with a remote's public key, `true` refuses it. Asked before answering a handshake and
/// before dialling, so a refused key never connects; links already made stay (the engine closes those itself).
pub type KeyFirewall = Arc<dyn Fn(&[u8; 32]) -> bool + Send + Sync>;

/// Why the transport couldn't do something.
#[derive(Debug, thiserror::Error)]
pub enum TransportError {
    /// The transport was destroyed.
    #[error("the network was stopped")]
    Stopped,
    /// The network layer failed (starting, joining a topic).
    #[error("network error: {0}")]
    Network(String),
}

/// Why a link couldn't send or receive.
#[derive(Debug, thiserror::Error)]
pub enum LinkError {
    /// A message over [`MAX_MESSAGE`] bytes: refused before sending, and refused on arrival before it's held.
    #[error("message too large: {0} bytes")]
    TooLarge(usize),
    /// The link was lost without a clean close (the network dropped, the peer vanished, a broken frame).
    #[error("link lost: {0}")]
    Lost(String),
}

/// What a link knows about its other end. Everything here comes from the encrypted handshake, not from the peer's
/// messages.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LinkInfo {
    /// The remote's static public key (proven by the handshake).
    pub remote_key: [u8; 32],
    /// Where the remote's packets come from, for per-address limits. `None` only for a link through a relay.
    pub remote_addr: Option<SocketAddr>,
    /// The handshake's transcript hash, the same on both ends and different for every link: link proofs bind to it.
    pub handshake_hash: [u8; 64],
    /// Whether we dialled. Exactly one end of a link is the initiator; link proofs bind to the role.
    pub initiator: bool,
}

/// A new link, from a topic or a dial, in either direction.
pub struct Link<T: Transport + ?Sized> {
    /// Who is at the other end.
    pub info: LinkInfo,
    /// Our sending half (the actor's).
    pub sender: T::Sender,
    /// Our receiving half (the link's reader task's).
    pub receiver: T::Receiver,
}

/// A network the room engine can run on.
pub trait Transport: Send + Sync + 'static {
    /// A link's sending half.
    type Sender: LinkSender;
    /// A link's receiving half.
    type Receiver: LinkReceiver;

    /// Our public key: what peers see as [`LinkInfo::remote_key`].
    fn public_key(&self) -> [u8; 32];

    /// Announce on `topic` and connect to the peers found there, now and as they appear, until [`Self::leave`].
    fn join(&self, topic: [u8; 32]) -> impl Future<Output = Result<(), TransportError>> + Send;

    /// Stop announcing and looking on `topic`. Links already made stay.
    fn leave(&self, topic: [u8; 32]) -> impl Future<Output = Result<(), TransportError>> + Send;

    /// Connect to the peer with `key` without a topic, and reconnect when that link drops. The peer is reached once it
    /// listens, which a node does once it has joined a topic.
    fn dial(&self, key: [u8; 32]) -> impl Future<Output = Result<(), TransportError>> + Send;

    /// The next new link, or `None` once the transport is destroyed. Cancel-safe.
    fn accept(&mut self) -> impl Future<Output = Option<Link<Self>>> + Send;

    /// Stops everything: no new links, every link closed. Idempotent.
    fn destroy(&mut self) -> impl Future<Output = ()> + Send;
}

/// Sends whole messages on one link.
pub trait LinkSender: Send + 'static {
    /// Sends `message` whole; over [`MAX_MESSAGE`] bytes is refused with [`LinkError::TooLarge`] and nothing is sent.
    /// An empty message is never delivered (the real network's keep-alives are empty).
    fn send(&mut self, message: &[u8]) -> impl Future<Output = Result<(), LinkError>> + Send;

    /// Ends our side cleanly: what was sent is still delivered, then the peer's `recv` gives `Ok(None)`.
    fn close(&mut self) -> impl Future<Output = ()> + Send;
}

/// Receives whole messages on one link.
pub trait LinkReceiver: Send + 'static {
    /// The next message; `Ok(None)` when the peer closed cleanly.
    fn recv(&mut self) -> impl Future<Output = Result<Option<Vec<u8>>, LinkError>> + Send;
}
