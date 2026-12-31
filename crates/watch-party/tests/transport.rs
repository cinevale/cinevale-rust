//! One test suite written against the `Transport` trait, run on the in-memory network (paused time) and on the
//! peeroxide transport over a DHT on 127.0.0.1 (no public network): proof that the room engine, written against the
//! trait, runs unchanged on both. Then what only the in-memory network can make happen: delays, drops, partitions.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, reason = "tests")]

use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use cv_room_protocol::keys::{ProofKind, Secret32, check_link_proof, link_proof};
use cv_watch_party::transport::memory::{MemoryNetwork, MemoryTransport};
use cv_watch_party::transport::peeroxide::{Dht, PeeroxideTransport};
use cv_watch_party::transport::{KeyFirewall, Link, LinkError, LinkReceiver, LinkSender, MAX_MESSAGE, Transport};
use ed25519_dalek::SigningKey;
use tokio::time::{Instant, timeout};

/// Long enough for a local DHT lookup on a loaded machine; on the in-memory network (paused time) it costs nothing.
const WAIT: Duration = Duration::from_secs(30);
/// How long a link that must not happen is waited for on the local DHT, after the links that must happen did.
const NEVER: Duration = Duration::from_secs(3);
const TOPIC: [u8; 32] = [0x5a; 32];

fn key(n: u8) -> SigningKey {
    SigningKey::from_bytes(&[n; 32])
}

fn public(n: u8) -> [u8; 32] {
    key(n).verifying_key().to_bytes()
}

/// Makes the nodes of one test's network.
trait Net {
    type T: Transport;
    async fn node(&mut self, n: u8, firewall: Option<KeyFirewall>) -> Self::T;
}

struct Memory(MemoryNetwork);

impl Net for Memory {
    type T = MemoryTransport;
    fn node(&mut self, n: u8, firewall: Option<KeyFirewall>) -> impl Future<Output = MemoryTransport> {
        std::future::ready(self.0.add(&key(n), SocketAddr::from(([10, 0, 0, n], 49_737)), firewall))
    }
}

/// A DHT of one bootstrap node on 127.0.0.1, kept running while the test's swarms use it.
struct Local {
    bootstrap: SocketAddr,
    _node: peeroxide_dht::hyperdht::HyperDhtHandle,
    _runtime: libudx::UdxRuntime,
}

impl Local {
    async fn new() -> Self {
        let runtime = libudx::UdxRuntime::new().unwrap();
        let mut config = peeroxide_dht::hyperdht::HyperDhtConfig::default();
        config.dht.bootstrap = vec![];
        config.dht.port = 0;
        "127.0.0.1".clone_into(&mut config.dht.host);
        config.dht.firewalled = false;
        config.dht.ephemeral = Some(false);
        let (_, node, _) = peeroxide_dht::hyperdht::spawn(&runtime, config).await.unwrap();
        let bootstrap = SocketAddr::from(([127, 0, 0, 1], node.local_port().await.unwrap()));
        Self {
            bootstrap,
            _node: node,
            _runtime: runtime,
        }
    }
}

impl Net for Local {
    type T = PeeroxideTransport;
    async fn node(&mut self, n: u8, firewall: Option<KeyFirewall>) -> PeeroxideTransport {
        PeeroxideTransport::spawn(&key(n), Dht::Loopback(vec![self.bootstrap]), firewall)
            .await
            .unwrap()
    }
}

/// What each end of one link delivered so far.
type Ends<T> = (Option<Link<T>>, Option<Link<T>>);

/// The working link between `a` and `b`. Both ends of a link show the same handshake hash, which pairs them up; on
/// the real network both may dial at once, and the duplicate is destroyed, so a pair counts once a message got through
/// both ways.
async fn link<T: Transport>(a: &mut T, b: &mut T) -> (Link<T>, Link<T>) {
    let (key_a, key_b) = (a.public_key(), b.public_key());
    let mut seen: HashMap<[u8; 64], Ends<T>> = HashMap::new();
    let deadline = Instant::now() + WAIT;
    loop {
        let (l, from_a) = tokio::select! {
            l = a.accept() => (l.expect("a stopped"), true),
            l = b.accept() => (l.expect("b stopped"), false),
            () = tokio::time::sleep_until(deadline) => panic!("no link between a and b within {WAIT:?}"),
        };
        let hash = l.info.handshake_hash;
        let want = if from_a { key_b } else { key_a };
        if l.info.remote_key != want {
            continue;
        }
        let slot = seen.entry(hash).or_default();
        if from_a {
            slot.0 = Some(l);
        } else {
            slot.1 = Some(l);
        }
        if let (Some(_), Some(_)) = slot
            && let Some((Some(mut la), Some(mut lb))) = seen.remove(&hash)
            && works(&mut la, &mut lb).await
            && works(&mut lb, &mut la).await
        {
            return (la, lb);
        }
    }
}

/// Whether a message from `from` arrives at `to`.
async fn works<T: Transport>(from: &mut Link<T>, to: &mut Link<T>) -> bool {
    from.sender.send(b"ping").await.is_ok()
        && matches!(timeout(Duration::from_secs(5), to.receiver.recv()).await, Ok(Ok(Some(m))) if m == b"ping")
}

async fn recv<T: Transport>(l: &mut Link<T>) -> Result<Option<Vec<u8>>, LinkError> {
    timeout(WAIT, l.receiver.recv()).await.expect("nothing arrived")
}

// ── The shared suite ─────────────────────────────────────────────────────────────────────────────────────────────

/// Two nodes on one topic connect; each end knows the other's key and address, the handshake hash is the same on
/// both ends, exactly one end is the initiator, and link proofs computed on both ends check on the other (and an
/// echoed proof doesn't). A third node's link has a different handshake hash.
async fn connect_by_topic(mut net: impl Net) {
    let (mut a, mut b, mut c) = (
        net.node(1, None).await,
        net.node(2, None).await,
        net.node(3, None).await,
    );
    a.join(TOPIC).await.unwrap();
    b.join(TOPIC).await.unwrap();
    let (mut la, mut lb) = link(&mut a, &mut b).await;
    assert_eq!(la.info.remote_key, public(2));
    assert_eq!(lb.info.remote_key, public(1));
    assert!(
        la.info.remote_addr.is_some() && lb.info.remote_addr.is_some(),
        "{:?} {:?}",
        la.info,
        lb.info
    );
    assert_eq!(la.info.handshake_hash, lb.info.handshake_hash);
    assert_ne!(la.info.initiator, lb.info.initiator);

    proof_checks(&mut la, &mut lb).await;
    proof_checks(&mut lb, &mut la).await;

    c.join(TOPIC).await.unwrap();
    let (lc, _) = link(&mut c, &mut a).await;
    assert_ne!(lc.info.handshake_hash, la.info.handshake_hash);
}

/// `from` sends its link proof; `to` checks it with the role it sees for `from`, and refuses its own proof echoed.
async fn proof_checks<T: Transport>(from: &mut Link<T>, to: &mut Link<T>) {
    let secret = Secret32::new([7; 32]);
    let proof = link_proof(&secret, ProofKind::Auth, &from.info.handshake_hash, from.info.initiator);
    from.sender.send(&proof).await.unwrap();
    let got: [u8; 32] = recv(to).await.unwrap().unwrap().try_into().unwrap();
    let hh = to.info.handshake_hash;
    assert!(
        check_link_proof(&secret, ProofKind::Auth, &hh, !to.info.initiator, &got),
        "proof refused"
    );
    let echo = link_proof(&secret, ProofKind::Auth, &hh, to.info.initiator);
    assert!(
        !check_link_proof(&secret, ProofKind::Auth, &hh, !to.info.initiator, &echo),
        "echo accepted"
    );
}

/// Node 1 dials node 2 by key; node 2 listens (on a topic of its own, which is when a node can be reached by key).
async fn dialled<N: Net>(net: &mut N) -> (N::T, N::T, Link<N::T>, Link<N::T>) {
    let (mut a, mut b) = (net.node(1, None).await, net.node(2, None).await);
    b.join([0xb0; 32]).await.unwrap();
    a.dial(public(2)).await.unwrap();
    let (la, lb) = link(&mut a, &mut b).await;
    (a, b, la, lb)
}

/// A node dialled by key connects without sharing a topic; the dialler is the initiator.
async fn connect_by_key(mut net: impl Net) {
    let (_a, _b, la, lb) = dialled(&mut net).await;
    assert!(la.info.initiator && !lb.info.initiator);
    assert_eq!(la.info.remote_key, public(2));
}

/// Messages arrive whole and in order, up to exactly `MAX_MESSAGE` bytes; an empty one isn't delivered (the real
/// network uses those as keep-alives).
async fn messages_round_trip(mut net: impl Net) {
    let (_a, _b, mut la, mut lb) = dialled(&mut net).await;
    let big: Vec<u8> = (0..MAX_MESSAGE).map(|i| u8::try_from(i % 251).unwrap()).collect();
    let messages = [vec![1u8], vec![2; 1000], vec![3; 64 * 1024], big];
    la.sender.send(&[]).await.unwrap();
    for m in &messages {
        la.sender.send(m).await.unwrap();
    }
    for i in 0..32u8 {
        lb.sender.send(&[i]).await.unwrap();
    }
    for m in &messages {
        assert_eq!(
            recv(&mut lb).await.unwrap().as_ref(),
            Some(m),
            "a message of {} bytes",
            m.len()
        );
    }
    for i in 0..32u8 {
        assert_eq!(recv(&mut la).await.unwrap(), Some(vec![i]));
    }
}

/// A message over the cap is refused before it's sent, and the link goes on working.
async fn over_cap_refused(mut net: impl Net) {
    let (_a, _b, mut la, mut lb) = dialled(&mut net).await;
    let err = la.sender.send(&vec![0; MAX_MESSAGE + 1]).await.unwrap_err();
    assert!(matches!(err, LinkError::TooLarge(n) if n == MAX_MESSAGE + 1), "{err:?}");
    la.sender.send(b"after").await.unwrap();
    assert_eq!(recv(&mut lb).await.unwrap().as_deref(), Some(&b"after"[..]));
}

/// A key `a` refuses never connects to it, from a topic or a dial, either way round, while others do.
async fn firewalled_key_never_connects(mut net: impl Net) {
    let refuse_3: KeyFirewall = Arc::new(|k: &[u8; 32]| *k == public(3));
    let mut a = net.node(1, Some(refuse_3)).await;
    let (mut b, mut c) = (net.node(2, None).await, net.node(3, None).await);
    a.join(TOPIC).await.unwrap();
    b.join(TOPIC).await.unwrap();
    link(&mut a, &mut b).await;
    // c finds a and b on the topic, and dials a by key; a dials c. Only b connects.
    c.join(TOPIC).await.unwrap();
    c.dial(public(1)).await.unwrap();
    a.dial(public(3)).await.unwrap();
    link(&mut c, &mut b).await;
    for (t, unwanted) in [(&mut a, public(3)), (&mut c, public(1))] {
        let deadline = Instant::now() + NEVER;
        while let Ok(l) = tokio::time::timeout_at(deadline, t.accept()).await {
            assert_ne!(l.expect("stopped").info.remote_key, unwanted, "a refused key connected");
        }
    }
}

/// A clean close delivers what was sent first, then the peer sees the end.
async fn close_is_seen(mut net: impl Net) {
    let (_a, _b, mut la, mut lb) = dialled(&mut net).await;
    la.sender.send(b"last").await.unwrap();
    la.sender.close().await;
    assert_eq!(recv(&mut lb).await.unwrap().as_deref(), Some(&b"last"[..]));
    assert_eq!(recv(&mut lb).await.unwrap(), None);
}

macro_rules! suite {
    ($($name:ident),*) => {
        mod memory {
            $(
                #[tokio::test(start_paused = true)]
                async fn $name() {
                    super::$name(super::Memory(super::MemoryNetwork::new())).await;
                }
            )*
        }
        mod local_dht {
            $(
                #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
                async fn $name() {
                    let net = super::Local::new().await;
                    tokio::time::timeout(std::time::Duration::from_secs(120), super::$name(net))
                        .await
                        .expect("timed out");
                }
            )*
        }
    };
}

suite!(
    connect_by_topic,
    connect_by_key,
    messages_round_trip,
    over_cap_refused,
    firewalled_key_never_connects,
    close_is_seen
);

// ── In-memory only ───────────────────────────────────────────────────────────────────────────────────────────────

async fn memory_pair() -> (
    MemoryNetwork,
    MemoryTransport,
    MemoryTransport,
    Link<MemoryTransport>,
    Link<MemoryTransport>,
) {
    let net = MemoryNetwork::new();
    let mut m = Memory(net.clone());
    let (mut a, mut b) = (m.node(1, None).await, m.node(2, None).await);
    a.join(TOPIC).await.unwrap();
    b.join(TOPIC).await.unwrap();
    let (la, lb) = link(&mut a, &mut b).await;
    assert_eq!(la.info.remote_addr, Some(SocketAddr::from(([10, 0, 0, 2], 49_737))));
    assert_eq!(lb.info.remote_addr, Some(SocketAddr::from(([10, 0, 0, 1], 49_737))));
    (net, a, b, la, lb)
}

#[tokio::test(start_paused = true)]
async fn memory_delays_every_message() {
    let (net, _a, _b, mut la, mut lb) = memory_pair().await;
    net.set_delay(Duration::from_millis(250));
    let start = Instant::now();
    la.sender.send(b"1").await.unwrap();
    la.sender.send(b"2").await.unwrap();
    assert_eq!(recv(&mut lb).await.unwrap().as_deref(), Some(&b"1"[..]));
    assert_eq!(start.elapsed(), Duration::from_millis(250));
    assert_eq!(recv(&mut lb).await.unwrap().as_deref(), Some(&b"2"[..]));
    assert_eq!(start.elapsed(), Duration::from_millis(250));
}

#[tokio::test(start_paused = true)]
async fn memory_drop_loses_the_link_and_peers_reconnect() {
    let (net, mut a, mut b, mut la, mut lb) = memory_pair().await;
    net.drop_links(&public(1), &public(2));
    assert!(matches!(recv(&mut lb).await, Err(LinkError::Lost(_))));
    assert!(matches!(la.sender.send(b"x").await, Err(LinkError::Lost(_))));
    // Still on one topic: a new link at once, with a new handshake.
    let (la2, _) = link(&mut a, &mut b).await;
    assert_ne!(la2.info.handshake_hash, la.info.handshake_hash);
}

#[tokio::test(start_paused = true)]
async fn memory_partition_loses_messages_in_flight_and_blocks_links_until_healed() {
    let (net, mut a, mut b, mut la, mut lb) = memory_pair().await;
    net.set_delay(Duration::from_secs(1));
    la.sender.send(b"in flight").await.unwrap();
    // b is already waiting for the message when the partition comes, halfway through its flight (virtual time).
    let cut = async {
        tokio::time::sleep(Duration::from_millis(500)).await;
        net.partition(&public(2), &public(1));
    };
    let (got, ()) = tokio::join!(recv(&mut lb), cut);
    assert!(
        matches!(got, Err(LinkError::Lost(_))),
        "a message in flight arrived: {got:?}"
    );
    b.dial(public(1)).await.unwrap();
    assert!(
        timeout(Duration::from_secs(600), a.accept()).await.is_err(),
        "a link crossed the partition"
    );
    net.heal(&public(1), &public(2));
    let (mut la2, mut lb2) = link(&mut a, &mut b).await;
    la2.sender.send(b"healed").await.unwrap();
    assert_eq!(recv(&mut lb2).await.unwrap().as_deref(), Some(&b"healed"[..]));
}

#[tokio::test(start_paused = true)]
async fn memory_destroy_loses_links_and_stops_accepting() {
    let (_net, mut a, _b, _la, mut lb) = memory_pair().await;
    a.destroy().await;
    assert!(matches!(recv(&mut lb).await, Err(LinkError::Lost(_))));
    assert!(a.accept().await.is_none());
    assert!(matches!(
        a.join(TOPIC).await,
        Err(cv_watch_party::transport::TransportError::Stopped)
    ));
}

// ── Local DHT only ───────────────────────────────────────────────────────────────────────────────────────────────

/// A peer that skips our own send check (a modified app on a raw swarm) still can't get a message over the cap to
/// us: the receiving end refuses it from its length, before holding it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn local_dht_over_cap_refused_on_arrival() {
    let mut net = Local::new().await;
    let mut b = net.node(2, None).await;
    b.join(TOPIC).await.unwrap();
    let mut config = peeroxide::SwarmConfig::default();
    config.dht.dht.bootstrap = vec![net.bootstrap.to_string()];
    "127.0.0.1".clone_into(&mut config.dht.dht.host);
    config.dht.dht.firewalled = false;
    config.dht.dht.ephemeral = Some(false);
    let (_task, hostile, mut conns) = peeroxide::spawn(config).await.unwrap();
    hostile.join_peer(public(2)).await.unwrap();
    let mut conn = timeout(WAIT, conns.recv()).await.unwrap().unwrap();
    let mut lb = timeout(WAIT, b.accept()).await.unwrap().unwrap();
    assert_eq!(lb.info.remote_key, hostile.key_pair().public_key);
    conn.peer.stream.write(&vec![0; MAX_MESSAGE + 1]).await.unwrap();
    let err = recv(&mut lb).await.unwrap_err();
    assert!(matches!(err, LinkError::TooLarge(n) if n == MAX_MESSAGE + 1), "{err:?}");
    hostile.destroy().await.unwrap();
}
