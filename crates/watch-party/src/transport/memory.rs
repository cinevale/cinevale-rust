//! An in-memory network for tests: nodes with fake addresses meet on topics or by key and get links with distinct
//! handshake hashes (the same on both ends), as on the real network, plus what tests need to make happen: a delay on
//! every message, links dropped, and pairs of nodes cut off from each other until healed. Nothing here spawns a task
//! or reads the clock except through tokio, so it runs under `tokio::time::pause`.
//!
//! Like the real network, a link is a reliable stream: a message is delivered whole and in order, or the link is lost.
//! A drop or a partition loses the links between two nodes (messages in flight with them); nodes that still share a
//! topic, or dialled each other, reconnect at once unless partitioned.

use std::collections::{HashMap, HashSet};
use std::future::{Future, ready};
use std::net::SocketAddr;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};
use std::time::Duration;

use blake2::{Blake2b512, Digest};
use ed25519_dalek::SigningKey;
use tokio::sync::{mpsc, watch};
use tokio::time::Instant;

use super::{KeyFirewall, Link, LinkError, LinkInfo, LinkReceiver, LinkSender, MAX_MESSAGE, Transport, TransportError};

/// Links waiting to be accepted per node; more are refused, as a busy swarm would.
const INCOMING: usize = 64;
/// Messages in flight per link direction before `send` waits (backpressure, like a stream's window).
const IN_FLIGHT: usize = 64;

type Key = [u8; 32];

/// The network itself: cheap to clone, every clone the same network. Its lock is never held across an `.await`; the
/// firewalls are called under it, so a firewall must not call back into the network.
#[derive(Clone, Default)]
pub struct MemoryNetwork(Arc<Mutex<Net>>);

#[derive(Default)]
struct Net {
    delay: Duration,
    nodes: HashMap<Key, Node>,
    wires: Vec<Wire>,
    dialled: HashSet<(Key, Key)>,
    partitions: HashSet<(Key, Key)>,
    links_made: u64,
}

struct Node {
    addr: SocketAddr,
    topics: HashSet<Key>,
    firewall: Option<KeyFirewall>,
    incoming: mpsc::Sender<Link<MemoryTransport>>,
}

/// One link between two nodes; `cut` set to `true` loses it.
struct Wire {
    ends: (Key, Key),
    cut: watch::Sender<bool>,
}

impl Wire {
    fn joins(&self, a: &Key, b: &Key) -> bool {
        self.ends == (*a, *b) || self.ends == (*b, *a)
    }

    /// Whether either end still holds a half of the link and it wasn't cut.
    fn live(&self) -> bool {
        self.cut.receiver_count() > 0 && !*self.cut.borrow()
    }
}

fn pair(a: &Key, b: &Key) -> (Key, Key) {
    if a <= b { (*a, *b) } else { (*b, *a) }
}

impl MemoryNetwork {
    /// An empty network with no delay.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    fn net(&self) -> MutexGuard<'_, Net> {
        // A test that panicked while holding the lock left the network as it was; the state is still consistent.
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Adds a node as `key` at `addr` (several nodes may share an address, as behind one router), refusing the keys
    /// `firewall` refuses. A node already there with that key is replaced and loses its links.
    #[must_use]
    pub fn add(&self, key: &SigningKey, addr: SocketAddr, firewall: Option<KeyFirewall>) -> MemoryTransport {
        let key = key.verifying_key().to_bytes();
        let (incoming, accept) = mpsc::channel(INCOMING);
        let mut net = self.net();
        net.remove(&key);
        net.nodes.insert(
            key,
            Node {
                addr,
                topics: HashSet::new(),
                firewall,
                incoming,
            },
        );
        MemoryTransport {
            net: self.clone(),
            key,
            accept,
        }
    }

    /// Delays every message sent from now on by `delay` (links in either direction alike).
    pub fn set_delay(&self, delay: Duration) {
        self.net().delay = delay;
    }

    /// Opens one more link from `a` to `b` beside any they have: the real network can hold two between one pair for a
    /// while (both dialled at once).
    pub fn extra_link(&self, a: &Key, b: &Key) {
        let downgraded = self.downgrade();
        self.net().connect(*a, *b, &downgraded);
    }

    /// Loses every link between `a` and `b` now; they reconnect at once if they still share a topic or dialled.
    pub fn drop_links(&self, a: &Key, b: &Key) {
        let mut net = self.net();
        net.cut(a, b);
        net.discover(Some(a), &self.downgrade());
    }

    /// Cuts `a` and `b` off from each other: their links are lost and none is made until [`Self::heal`].
    pub fn partition(&self, a: &Key, b: &Key) {
        let mut net = self.net();
        net.partitions.insert(pair(a, b));
        net.cut(a, b);
    }

    /// Ends a [`Self::partition`]; peers that want each other reconnect at once.
    pub fn heal(&self, a: &Key, b: &Key) {
        let mut net = self.net();
        net.partitions.remove(&pair(a, b));
        net.discover(Some(a), &self.downgrade());
    }

    fn downgrade(&self) -> Weak<Mutex<Net>> {
        Arc::downgrade(&self.0)
    }
}

impl Net {
    fn cut(&mut self, a: &Key, b: &Key) {
        for wire in self.wires.iter().filter(|w| w.joins(a, b)) {
            wire.cut.send_replace(true);
        }
        self.wires.retain(Wire::live);
    }

    fn remove(&mut self, key: &Key) {
        if self.nodes.remove(key).is_none() {
            return;
        }
        for wire in self.wires.iter().filter(|w| w.ends.0 == *key || w.ends.1 == *key) {
            wire.cut.send_replace(true);
        }
        self.wires.retain(Wire::live);
        self.dialled.retain(|(from, to)| from != key && to != key);
    }

    fn allowed(&self, from: &Key, to: &Key) -> bool {
        self.nodes
            .get(from)
            .is_some_and(|n| !n.firewall.as_ref().is_some_and(|refuse| refuse(to)))
    }

    /// Links every pair of nodes that want each other (a shared topic, or a dial) and have none, unless partitioned
    /// or either refuses the other. `first` dials when it's one of the pair; otherwise the dialler, else the lower key.
    fn discover(&mut self, first: Option<&Key>, net: &Weak<Mutex<Net>>) {
        self.wires.retain(Wire::live);
        let keys: Vec<Key> = self.nodes.keys().copied().collect();
        for (i, a) in keys.iter().enumerate() {
            for b in keys.iter().skip(i + 1) {
                let (Some(na), Some(nb)) = (self.nodes.get(a), self.nodes.get(b)) else {
                    continue;
                };
                let dial_ab = self.dialled.contains(&(*a, *b));
                let dial_ba = self.dialled.contains(&(*b, *a));
                // A node is reached by key once it listens, which it does once it joins a topic.
                let want = (dial_ab && !nb.topics.is_empty())
                    || (dial_ba && !na.topics.is_empty())
                    || !na.topics.is_disjoint(&nb.topics);
                if !want
                    || self.partitions.contains(&pair(a, b))
                    || self.wires.iter().any(|w| w.joins(a, b))
                    || !self.allowed(a, b)
                    || !self.allowed(b, a)
                {
                    continue;
                }
                let a_dials = match first {
                    Some(f) if f == a => true,
                    Some(f) if f == b => false,
                    _ if dial_ab != dial_ba => dial_ab,
                    _ => a < b,
                };
                let (from, to) = if a_dials { (*a, *b) } else { (*b, *a) };
                self.connect(from, to, net);
            }
        }
    }

    fn connect(&mut self, from: Key, to: Key, net: &Weak<Mutex<Net>>) {
        let (Some(addr_from), Some(addr_to)) = (
            self.nodes.get(&from).map(|n| n.addr),
            self.nodes.get(&to).map(|n| n.addr),
        ) else {
            return;
        };
        self.links_made += 1;
        // Distinct per link, the same on both ends, 64 bytes: what a Noise handshake hash is to link proofs.
        let handshake_hash: [u8; 64] = Blake2b512::new()
            .chain_update(self.links_made.to_le_bytes())
            .chain_update(from)
            .chain_update(to)
            .finalize()
            .into();
        let (cut, cut_rx) = watch::channel(false);
        let (tx_out, rx_out) = mpsc::channel(IN_FLIGHT);
        let (tx_back, rx_back) = mpsc::channel(IN_FLIGHT);
        let half = |remote_key, remote_addr, initiator, tx, rx| Link {
            info: LinkInfo {
                remote_key,
                remote_addr: Some(remote_addr),
                handshake_hash,
                initiator,
            },
            sender: MemorySender {
                tx: Some(tx),
                cut: cut_rx.clone(),
                net: net.clone(),
            },
            receiver: MemoryReceiver {
                rx,
                cut: cut_rx.clone(),
            },
        };
        let ours = half(to, addr_to, true, tx_out, rx_back);
        let theirs = half(from, addr_from, false, tx_back, rx_out);
        let delivered = [(from, ours), (to, theirs)]
            .into_iter()
            .all(|(node, link)| self.nodes.get(&node).is_some_and(|n| n.incoming.try_send(link).is_ok()));
        if delivered {
            self.wires.push(Wire { ends: (from, to), cut });
        } else {
            // One end was too busy to take it: neither keeps it.
            cut.send_replace(true);
        }
    }
}

/// One node on a [`MemoryNetwork`]. Dropping it (or [`Transport::destroy`]) takes it off the network and loses its
/// links.
pub struct MemoryTransport {
    net: MemoryNetwork,
    key: Key,
    accept: mpsc::Receiver<Link<MemoryTransport>>,
}

impl Drop for MemoryTransport {
    fn drop(&mut self) {
        self.net.net().remove(&self.key);
    }
}

impl MemoryTransport {
    fn update(&self, change: impl FnOnce(&mut Net)) -> Result<(), TransportError> {
        let mut net = self.net.net();
        if !net.nodes.contains_key(&self.key) {
            return Err(TransportError::Stopped);
        }
        change(&mut net);
        net.discover(Some(&self.key), &self.net.downgrade());
        Ok(())
    }
}

impl Transport for MemoryTransport {
    type Sender = MemorySender;
    type Receiver = MemoryReceiver;

    fn public_key(&self) -> [u8; 32] {
        self.key
    }

    fn join(&self, topic: [u8; 32]) -> impl Future<Output = Result<(), TransportError>> + Send {
        ready(self.update(|net| {
            if let Some(node) = net.nodes.get_mut(&self.key) {
                node.topics.insert(topic);
            }
        }))
    }

    fn leave(&self, topic: [u8; 32]) -> impl Future<Output = Result<(), TransportError>> + Send {
        ready(self.update(|net| {
            if let Some(node) = net.nodes.get_mut(&self.key) {
                node.topics.remove(&topic);
            }
        }))
    }

    fn dial(&self, key: [u8; 32]) -> impl Future<Output = Result<(), TransportError>> + Send {
        ready(self.update(|net| {
            net.dialled.insert((self.key, key));
        }))
    }

    async fn accept(&mut self) -> Option<Link<Self>> {
        self.accept.recv().await
    }

    async fn destroy(&mut self) {
        self.net.net().remove(&self.key);
        self.accept.close();
    }
}

struct Frame {
    at: Instant,
    message: Vec<u8>,
}

fn lost() -> LinkError {
    LinkError::Lost("the network dropped the link".to_owned())
}

/// Waits until the link is cut; never, if the network is gone.
async fn until_cut(cut: &mut watch::Receiver<bool>) {
    if cut.wait_for(|c| *c).await.is_err() {
        std::future::pending::<()>().await;
    }
}

/// A memory link's sending half.
pub struct MemorySender {
    tx: Option<mpsc::Sender<Frame>>,
    cut: watch::Receiver<bool>,
    net: Weak<Mutex<Net>>,
}

impl LinkSender for MemorySender {
    async fn send(&mut self, message: &[u8]) -> Result<(), LinkError> {
        if message.len() > MAX_MESSAGE {
            return Err(LinkError::TooLarge(message.len()));
        }
        if *self.cut.borrow() {
            return Err(lost());
        }
        if message.is_empty() {
            // As on the real network, where empty messages are keep-alives that never reach the reader.
            return Ok(());
        }
        let delay = self.net.upgrade().map_or(Duration::ZERO, |net| {
            net.lock().unwrap_or_else(PoisonError::into_inner).delay
        });
        let tx = self.tx.as_ref().ok_or_else(|| LinkError::Lost("closed".to_owned()))?;
        let frame = Frame {
            at: Instant::now() + delay,
            message: message.to_vec(),
        };
        tokio::select! {
            biased;
            () = until_cut(&mut self.cut) => Err(lost()),
            sent = tx.send(frame) => sent.map_err(|_| LinkError::Lost("the peer let go of the link".to_owned())),
        }
    }

    async fn close(&mut self) {
        self.tx = None;
    }
}

/// A memory link's receiving half.
pub struct MemoryReceiver {
    rx: mpsc::Receiver<Frame>,
    cut: watch::Receiver<bool>,
}

impl LinkReceiver for MemoryReceiver {
    async fn recv(&mut self) -> Result<Option<Vec<u8>>, LinkError> {
        let frame = tokio::select! {
            biased;
            () = until_cut(&mut self.cut) => return Err(lost()),
            frame = self.rx.recv() => frame,
        };
        let Some(frame) = frame else { return Ok(None) };
        // Still in flight until its time comes: a cut meanwhile loses it.
        tokio::select! {
            biased;
            () = until_cut(&mut self.cut) => Err(lost()),
            () = tokio::time::sleep_until(frame.at) => Ok(Some(frame.message)),
        }
    }
}
