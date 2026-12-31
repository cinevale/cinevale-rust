//! The room engine end to end on the in-memory network with paused time (watch-party PLAN.md sections 7.1 and 7.2:
//! main flow and limits), with hostile peers written against the protocol crate directly, then one main flow on the
//! real transport over a DHT on 127.0.0.1, proving the same engine runs there.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, reason = "tests")]

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::time::Duration;

use cv_room_protocol::code::InviteCode;
use cv_room_protocol::codec::{from_bytes, to_bytes};
use cv_room_protocol::keys::{ProofKind, Secret32, link_proof, room_signing_key, room_topic};
use cv_room_protocol::ledger::{Chain, Entry, InvitePolicy, MediaPolicy, MemberKey, RoomId, RoomOptions};
use cv_room_protocol::limits::MAX_BROUGHT;
use cv_room_protocol::roster::Ticket;
use cv_room_protocol::wire::{Hello, Wire};
use cv_watch_party::engine::{
    DECLINED, NO_ROOM, NOBODY_ANSWERED, NOT_A_CODE, ONE_DECLINED, ONLY_HOST, Room, RoomCommand, RoomError, RoomEvent,
    TWO_ROOMS,
};
use cv_watch_party::transport::memory::{MemoryNetwork, MemoryTransport};
use cv_watch_party::transport::{KeyFirewall, Link, LinkReceiver, LinkSender, Transport, TransportError};
use ed25519_dalek::SigningKey;
use tokio::time::{Instant, sleep, timeout};

/// Longer than anything a test waits for (virtual time on the in-memory network).
const WAIT: Duration = Duration::from_secs(300);

const ANYONE: RoomOptions = RoomOptions {
    invite: InvitePolicy::Anyone,
    media: MediaPolicy::HostOnly,
};
const HOST_ONLY: RoomOptions = RoomOptions {
    invite: InvitePolicy::HostOnly,
    media: MediaPolicy::HostOnly,
};

fn identity(n: u8) -> Secret32 {
    Secret32::new([n; 32])
}

fn addr(n: u8) -> SocketAddr {
    SocketAddr::from(([10, 0, 0, n], 49_737))
}

fn spawner(
    net: &MemoryNetwork,
    at: SocketAddr,
) -> impl FnOnce(SigningKey, KeyFirewall) -> std::future::Ready<Result<MemoryTransport, TransportError>> + Send + 'static
{
    let net = net.clone();
    move |key, firewall| std::future::ready(Ok(net.add(&key, at, Some(firewall))))
}

/// A room and every event it gave so far.
struct Member {
    room: Room,
    log: Vec<String>,
}

impl Member {
    /// The first event `want` takes (every event before it is logged).
    async fn next<R>(&mut self, mut want: impl FnMut(RoomEvent) -> Result<R, RoomEvent>) -> R {
        let deadline = Instant::now() + WAIT;
        loop {
            let e = tokio::time::timeout_at(deadline, self.room.next_event())
                .await
                .unwrap_or_else(|_| panic!("nothing wanted came; saw {:#?}", self.log))
                .unwrap_or_else(|| panic!("the room ended; saw {:#?}", self.log));
            self.log.push(format!("{e:?}"));
            if let Ok(r) = want(e) {
                return r;
            }
        }
    }

    /// Reads events until none came for a second.
    async fn drain(&mut self) {
        while let Ok(Some(e)) = timeout(Duration::from_secs(1), self.room.next_event()).await {
            self.log.push(format!("{e:?}"));
        }
    }

    fn count(&self, kind: &str) -> usize {
        self.log.iter().filter(|e| e.starts_with(kind)).count()
    }

    fn send(&self, c: RoomCommand) {
        self.room.send(c).unwrap();
    }

    async fn request(&mut self) -> (MemberKey, String) {
        self.next(|e| match e {
            RoomEvent::JoinRequest { guest, name } => Ok((guest, name)),
            e => Err(e),
        })
        .await
    }

    async fn peer(&mut self) -> (MemberKey, String) {
        self.next(|e| match e {
            RoomEvent::Peer { key, name } => Ok((key, name)),
            e => Err(e),
        })
        .await
    }

    async fn failed(&mut self) -> String {
        self.next(|e| match e {
            RoomEvent::Failed(why) => Ok(why),
            e => Err(e),
        })
        .await
    }

    async fn joined(&mut self) -> InviteCode {
        self.next(|e| match e {
            RoomEvent::Joined { code, .. } => Ok(code),
            RoomEvent::Failed(why) => panic!("join failed: {why}"),
            e => Err(e),
        })
        .await
    }

    async fn chat(&mut self) -> (String, String) {
        self.next(|e| match e {
            RoomEvent::Chat { name, text, .. } => Ok((name, text)),
            e => Err(e),
        })
        .await
    }
}

/// Node `n` creates a room; returns it with its code and topic.
async fn create(net: &MemoryNetwork, n: u8, name: &str, options: RoomOptions) -> (Member, InviteCode, [u8; 32]) {
    let room = Room::create(spawner(net, addr(n)), &identity(n), name, options).unwrap();
    let mut m = Member { room, log: vec![] };
    let (code, topic) = m
        .next(|e| match e {
            RoomEvent::Created { code, topic } => Ok((code, topic)),
            e => Err(e),
        })
        .await;
    (m, code, topic)
}

fn join(net: &MemoryNetwork, n: u8, name: &str, code: &str) -> Member {
    Member {
        room: Room::join(spawner(net, addr(n)), &identity(n), name, code).unwrap(),
        log: vec![],
    }
}

fn key(n: u8, code: &InviteCode) -> MemberKey {
    MemberKey::of(&room_signing_key(&identity(n), code))
}

/// `guest` asks; `host` lets it in.
async fn admit(host: &mut Member, guest: &mut Member) {
    let (g, _) = host.request().await;
    host.send(RoomCommand::Approve { guest: g, allow: true });
    guest.joined().await;
}

// ── Hand-made peers, written against the protocol crate ──────────────────────────────────────────────────────

struct Raw {
    t: MemoryTransport,
    key: SigningKey,
    /// Links to others, kept open until asked for.
    stash: Vec<Link<MemoryTransport>>,
}

impl Raw {
    fn new(net: &MemoryNetwork, seed: u8, at: SocketAddr) -> Self {
        let key = SigningKey::from_bytes(&[seed; 32]);
        Self {
            t: net.add(&key, at, None),
            key,
            stash: Vec::new(),
        }
    }

    fn public(&self) -> MemberKey {
        MemberKey::of(&self.key)
    }

    /// Its link to `to`.
    async fn link_to(&mut self, to: &MemberKey) -> Link<MemoryTransport> {
        if let Some(i) = self.stash.iter().position(|l| l.info.remote_key == *to.as_bytes()) {
            return self.stash.swap_remove(i);
        }
        loop {
            let l = timeout(WAIT, self.t.accept()).await.unwrap().unwrap();
            if l.info.remote_key == *to.as_bytes() {
                return l;
            }
            self.stash.push(l);
        }
    }
}

async fn send(l: &mut Link<MemoryTransport>, w: &Wire) {
    l.sender.send(&to_bytes(w)).await.unwrap();
}

/// The next message, or `None` once the link ends.
async fn recv(l: &mut Link<MemoryTransport>) -> Option<Wire> {
    match timeout(WAIT, l.receiver.recv()).await.unwrap() {
        Ok(Some(m)) => Some(from_bytes(&m).unwrap()),
        Ok(None) | Err(_) => None,
    }
}

/// Waits for the link to end, skipping what arrives; returns when.
async fn closed(l: &mut Link<MemoryTransport>) -> Instant {
    while matches!(timeout(WAIT, l.receiver.recv()).await.unwrap(), Ok(Some(_))) {}
    Instant::now()
}

fn proof(key: &Secret32, kind: ProofKind, l: &Link<MemoryTransport>) -> [u8; 32] {
    link_proof(key, kind, &l.info.handshake_hash, l.info.initiator)
}

fn invite(code: &InviteCode, l: &Link<MemoryTransport>, name: &str) -> Wire {
    Wire::Invite {
        knock: proof(&code.key(), ProofKind::Knock, l),
        name: name.to_owned(),
    }
}

fn hello(
    secret: &Secret32,
    l: &Link<MemoryTransport>,
    name: &str,
    chain: Option<Vec<Entry>>,
    ticket: Option<Ticket>,
) -> Wire {
    Wire::Hello(Hello {
        auth: proof(secret, ProofKind::Auth, l),
        knock: None,
        name: name.to_owned(),
        chain,
        ticket,
    })
}

/// A raw guest at `at` asks `host` on the invite topic; returns its link to the host.
async fn raw_guest(
    net: &MemoryNetwork,
    seed: u8,
    at: &SocketAddr,
    code: &InviteCode,
    host: &MemberKey,
) -> (Raw, Link<MemoryTransport>) {
    let mut g = Raw::new(net, seed, *at);
    g.t.join(code.topic()).await.unwrap();
    let mut l = g.link_to(host).await;
    let w = invite(code, &l, "Guest");
    send(&mut l, &w).await;
    (g, l)
}

// ── Main flow (PLAN.md 7.1 "main flow", test.js:850-940) ──────────────────────────────────────────────────────

#[tokio::test]
async fn a_bad_code_is_refused_before_the_network() {
    let net = MemoryNetwork::new();
    let err = Room::join(spawner(&net, addr(1)), &identity(1), "A", "not-a-code")
        .err()
        .unwrap();
    assert!(matches!(err, RoomError::NotACode));
    assert!(err.to_string().contains("isn't an invite code"), "{err}");
    assert_eq!(err.to_string(), NOT_A_CODE);
}

#[tokio::test(start_paused = true)]
#[allow(clippy::too_many_lines, reason = "one scenario, step by step, as test.js runs it")]
async fn main_flow() {
    let net = MemoryNetwork::new();
    let (mut host, code, topic) = create(&net, 1, "Hana", ANYONE).await;
    let host_key = key(1, &code);

    // Alice types the code loosely; the host takes a while (past every first-message timer) and lets her in.
    let mut alice = join(&net, 2, "Alice", &code.as_str().to_uppercase().replace('-', " "));
    let (ak, name) = host.request().await;
    assert_eq!((ak, name.as_str()), (key(2, &code), "Alice"));
    sleep(Duration::from_secs(12)).await;
    host.send(RoomCommand::Approve { guest: ak, allow: true });
    assert_eq!(
        alice.joined().await.as_str(),
        code.as_str(),
        "the guest learns the normalised code"
    );
    assert_eq!(alice.peer().await, (host_key, "Hana".to_owned()));
    assert_eq!(host.peer().await, (ak, "Alice".to_owned()));

    // Sam asks; everyone gets the request. Alice lets him in; the host's request closes by itself and the host lists
    // him under Alice.
    let mut sam = join(&net, 3, "Sam", code.as_str());
    let sk = key(3, &code);
    assert_eq!(host.request().await, (sk, "Sam".to_owned()));
    assert_eq!(alice.request().await, (sk, "Sam".to_owned()));
    alice.send(RoomCommand::Approve { guest: sk, allow: true });
    sam.joined().await;
    let closed_at = |want: MemberKey| {
        move |e| match e {
            RoomEvent::JoinClosed { guest } if guest == want => Ok(()),
            e => Err(e),
        }
    };
    alice.next(closed_at(sk)).await;
    host.next(closed_at(sk)).await;
    assert_eq!(host.peer().await, (sk, "Sam".to_owned()));
    let listed = |want: usize| {
        move |e| match e {
            RoomEvent::Room { members, .. } if members.len() == want => Ok(members),
            e => Err(e),
        }
    };
    assert_eq!(host.next(listed(3)).await, vec![host_key, ak, sk]);
    assert_eq!(
        alice.next(listed(3)).await,
        vec![host_key, ak, sk],
        "the host's add reached Alice"
    );

    // Tom asks (a second after the last request: members take one new request per second); the host declines: he's
    // told and keeps waiting. Only once all three declined is he out.
    sleep(Duration::from_secs(1)).await;
    let mut tom = join(&net, 4, "Tom", code.as_str());
    let tk = key(4, &code);
    for m in [&mut host, &mut alice, &mut sam] {
        assert_eq!(m.request().await.0, tk);
    }
    host.send(RoomCommand::Approve {
        guest: tk,
        allow: false,
    });
    let notice = tom
        .next(|e| match e {
            RoomEvent::Notice(n) => Ok(n),
            RoomEvent::Failed(why) => panic!("one decline ended it: {why}"),
            e => Err(e),
        })
        .await;
    assert_eq!(notice, ONE_DECLINED);
    alice.send(RoomCommand::Approve {
        guest: tk,
        allow: false,
    });
    sam.send(RoomCommand::Approve {
        guest: tk,
        allow: false,
    });
    assert_eq!(tom.failed().await, DECLINED);

    // An intruder who saw the room topic echoes each member's first message back: dropped by all three, and it never
    // sees the chain.
    let mut intruder = Raw::new(&net, 200, addr(200));
    intruder.t.join(topic).await.unwrap();
    for m in [host_key, ak, sk] {
        let mut l = intruder.link_to(&m).await;
        let first = timeout(WAIT, l.receiver.recv()).await.unwrap().unwrap().unwrap();
        assert!(
            matches!(from_bytes(&first).unwrap(), Wire::Hello(Hello { chain: None, .. })),
            "a member showed more than its proof"
        );
        l.sender.send(&first).await.unwrap();
        closed(&mut l).await;
    }
    for m in [&mut host, &mut alice, &mut sam] {
        m.drain().await;
    }
    let peers: usize = [&host, &alice, &sam].iter().map(|m| m.count("Peer {")).sum();
    assert_eq!(peers, 6, "{:#?}", [&host.log, &alice.log, &sam.log]);

    // Chat both ways, intact; the name comes from the link.
    host.send(RoomCommand::Chat("héllo ദ".to_owned()));
    for m in [&mut alice, &mut sam] {
        assert_eq!(m.chat().await, ("Hana".to_owned(), "héllo ദ".to_owned()));
    }
    sam.send(RoomCommand::Chat("hi".to_owned()));
    for m in [&mut host, &mut alice] {
        assert_eq!(m.chat().await, ("Sam".to_owned(), "hi".to_owned()));
    }
    // Cut at the cap (4000 UTF-16 units) without splitting the emoji.
    host.send(RoomCommand::Chat(format!("{}😀", "a".repeat(3999))));
    for m in [&mut alice, &mut sam] {
        assert_eq!(m.chat().await.1, "a".repeat(3999));
    }

    // The host's last words arrive, then everyone sees it leave, by name.
    host.send(RoomCommand::Chat("bye".to_owned()));
    host.room.leave().await;
    for m in [&mut alice, &mut sam] {
        assert_eq!(m.chat().await.1, "bye");
        let left = m
            .next(|e| match e {
                RoomEvent::PeerLeft { key, name } => Ok((key, name)),
                e => Err(e),
            })
            .await;
        assert_eq!(left, (host_key, "Hana".to_owned()));
    }

    // Una asks Alice and Sam: Alice declines, then Sam allows: one decline doesn't keep her out.
    sleep(Duration::from_secs(1)).await;
    let mut una = join(&net, 5, "Una", code.as_str());
    let uk = key(5, &code);
    assert_eq!(alice.request().await.0, uk);
    assert_eq!(sam.request().await.0, uk);
    alice.send(RoomCommand::Approve {
        guest: uk,
        allow: false,
    });
    una.next(|e| match e {
        RoomEvent::Notice(_) => Ok(()),
        e => Err(e),
    })
    .await;
    sam.send(RoomCommand::Approve { guest: uk, allow: true });
    una.joined().await;

    // Vic asks; Alice declines and Sam allows at the same moment: either way Vic's engine carries on.
    sleep(Duration::from_secs(1)).await;
    let mut vic = join(&net, 6, "Vic", code.as_str());
    let vk = key(6, &code);
    for m in [&mut alice, &mut sam, &mut una] {
        assert_eq!(m.request().await.0, vk);
    }
    alice.send(RoomCommand::Approve {
        guest: vk,
        allow: false,
    });
    sam.send(RoomCommand::Approve { guest: vk, allow: true });
    vic.joined().await;
    vic.send(RoomCommand::Chat("made it".to_owned()));
    assert_eq!(sam.chat().await, ("Vic".to_owned(), "made it".to_owned()));
}

#[tokio::test(start_paused = true)]
async fn a_host_only_room_asks_only_the_host() {
    let net = MemoryNetwork::new();
    let (mut host, code, _) = create(&net, 1, "Hana", HOST_ONLY).await;
    let mut a = join(&net, 2, "A", code.as_str());
    admit(&mut host, &mut a).await;
    sleep(Duration::from_secs(1)).await;
    let mut b = join(&net, 3, "B", code.as_str());
    let (bk, _) = host.request().await;
    // A holds B's request without showing it, and can't answer it.
    a.send(RoomCommand::Approve { guest: bk, allow: true });
    let err = a
        .next(|e| match e {
            RoomEvent::Error(e) => Ok(e),
            e => Err(e),
        })
        .await;
    assert_eq!(err, ONLY_HOST);
    host.send(RoomCommand::Approve { guest: bk, allow: true });
    b.joined().await;
    // B's chain shows A that the host let it in.
    assert_eq!(a.peer().await.0, bk);
    assert_eq!(a.count("JoinRequest"), 0, "{:#?}", a.log);
}

#[tokio::test(start_paused = true)]
async fn a_member_who_comes_back_gets_straight_in() {
    let net = MemoryNetwork::new();
    let (mut host, code, _) = create(&net, 1, "Hana", ANYONE).await;
    let mut a = join(&net, 2, "A", code.as_str());
    admit(&mut host, &mut a).await;
    host.peer().await;
    a.room.leave().await;
    host.next(|e| match e {
        RoomEvent::PeerLeft { .. } => Ok(()),
        e => Err(e),
    })
    .await;
    // Same install, same code: the same key, and nobody clicks Allow.
    let mut back = join(&net, 2, "A", code.as_str());
    back.joined().await;
    assert_eq!(host.peer().await.0, key(2, &code));
    assert_eq!(host.count("JoinRequest"), 1, "{:#?}", host.log);
}

// ── Timers (PLAN.md 3.6) ─────────────────────────────────────────────────────────────────────────────────────

#[tokio::test(start_paused = true)]
async fn an_unanswered_request_closes_after_60_s_and_the_guest_gives_up() {
    let net = MemoryNetwork::new();
    let (mut host, code, _) = create(&net, 1, "Hana", ANYONE).await;
    let start = Instant::now();
    let mut g = join(&net, 2, "G", code.as_str());
    let (gk, _) = host.request().await;
    host.next(|e| match e {
        RoomEvent::JoinClosed { guest } if guest == gk => Ok(()),
        e => Err(e),
    })
    .await;
    assert_eq!(start.elapsed(), Duration::from_secs(60));
    assert_eq!(g.failed().await, NOBODY_ANSWERED);
    assert_eq!(start.elapsed(), Duration::from_secs(60));
}

#[tokio::test(start_paused = true)]
async fn nobody_found_ends_after_60_s() {
    let net = MemoryNetwork::new();
    let start = Instant::now();
    let mut g = join(&net, 2, "G", InviteCode::generate([3; 16]).as_str());
    assert_eq!(g.failed().await, NO_ROOM);
    assert_eq!(start.elapsed(), Duration::from_secs(60));
}

/// A member that proves the code and then never answers holds the guest's link for 70 s, no longer.
#[tokio::test(start_paused = true)]
async fn an_asking_link_closes_after_70_s() {
    let net = MemoryNetwork::new();
    let code = InviteCode::generate([4; 16]);
    let mut silent = Raw::new(&net, 100, addr(100));
    silent.t.join(code.topic()).await.unwrap();
    let start = Instant::now();
    let mut g = join(&net, 2, "G", code.as_str());
    let mut l = silent.link_to(&key(2, &code)).await;
    let w = Wire::Hello(Hello {
        auth: [0; 32],
        knock: Some(proof(&code.key(), ProofKind::Knock, &l)),
        name: "Mute".to_owned(),
        chain: None,
        ticket: None,
    });
    send(&mut l, &w).await;
    assert_eq!(closed(&mut l).await - start, Duration::from_secs(70));
    assert_eq!(g.failed().await, NOBODY_ANSWERED);
}

#[tokio::test(start_paused = true)]
async fn a_silent_stranger_is_closed_after_2_s() {
    let net = MemoryNetwork::new();
    let (host, code, _) = create(&net, 1, "Hana", ANYONE).await;
    let mut s = Raw::new(&net, 100, addr(100));
    let start = Instant::now();
    s.t.join(code.topic()).await.unwrap();
    let mut l = s.link_to(&key(1, &code)).await;
    assert_eq!(closed(&mut l).await - start, Duration::from_secs(2));
    drop(host);
}

/// A guest let in by one member upgrades its other links; a member there that never proves the secret is closed 10 s
/// later.
#[tokio::test(start_paused = true)]
async fn an_upgraded_link_has_10_s_to_prove_the_secret() {
    let net = MemoryNetwork::new();
    let (mut host, code, _) = create(&net, 1, "Hana", ANYONE).await;
    let mut mute = Raw::new(&net, 100, addr(100));
    mute.t.join(code.topic()).await.unwrap();
    let mut g = join(&net, 2, "G", code.as_str());
    let mut l = mute.link_to(&key(2, &code)).await;
    assert!(matches!(recv(&mut l).await, Some(Wire::Invite { .. })));
    admit(&mut host, &mut g).await;
    let upgraded = match recv(&mut l).await {
        Some(Wire::Hello(h)) => {
            assert!(h.chain.is_some(), "a just-admitted guest shows its chain");
            Instant::now()
        }
        other => panic!("{other:?}"),
    };
    assert_eq!(closed(&mut l).await - upgraded, Duration::from_secs(10));
}

// ── Joining against fakes (PLAN.md 2.3, 7.1 "host control") ─────────────────────────────────────────────────

/// A second room that knows the code answers too: the guest takes neither.
#[tokio::test(start_paused = true)]
async fn two_rooms_answering_one_code_are_refused() {
    let net = MemoryNetwork::new();
    let (mut host, code, _) = create(&net, 1, "Hana", ANYONE).await;
    let mut fake = Raw::new(&net, 100, addr(100));
    fake.t.join(code.topic()).await.unwrap();
    let mut g = join(&net, 2, "G", code.as_str());
    let mut l = fake.link_to(&key(2, &code)).await;
    let secret = Secret32::new([9; 32]);
    let chain = Chain::create(&fake.key, RoomId([9; 32]), ANYONE);
    let w = Wire::Hello(Hello {
        auth: proof(&secret, ProofKind::Auth, &l),
        knock: Some(proof(&code.key(), ProofKind::Knock, &l)),
        name: "Fake".to_owned(),
        chain: None,
        ticket: None,
    });
    send(&mut l, &w).await;
    let admit = Wire::Admit {
        secret: Secret32::new([9; 32]),
        chain: chain.entries().to_vec(),
        ticket: None,
    };
    send(&mut l, &admit).await;
    let (gk, _) = host.request().await;
    host.send(RoomCommand::Approve { guest: gk, allow: true });
    assert_eq!(g.failed().await, TWO_ROOMS);
}

/// Someone who saw only the invite topic can't answer as the room or decline: the guest drops it and gets in.
#[tokio::test(start_paused = true)]
async fn a_fake_room_without_the_code_is_ignored() {
    let net = MemoryNetwork::new();
    let (mut host, code, _) = create(&net, 1, "Hana", ANYONE).await;
    let mut fake = Raw::new(&net, 100, addr(100));
    fake.t.join(code.topic()).await.unwrap();
    let mut g = join(&net, 2, "G", code.as_str());
    let mut l = fake.link_to(&key(2, &code)).await;
    send(&mut l, &Wire::Denied).await;
    let start = Instant::now();
    assert_eq!(closed(&mut l).await, start, "dropped at once");
    admit(&mut host, &mut g).await;
    assert_eq!(g.count("Notice"), 0, "{:#?}", g.log);
}

/// The name comes from the first message: a guest that asked as "First" can't become "Second" when it proves the
/// secret, and its chat carries the first name. Chat past 20 per 5 s is dropped.
#[tokio::test(start_paused = true)]
async fn the_name_is_fixed_by_the_first_message() {
    let net = MemoryNetwork::new();
    let (mut host, code, _) = create(&net, 1, "Hana", ANYONE).await;
    let mut m = join(&net, 2, "M", code.as_str());
    admit(&mut host, &mut m).await;
    host.peer().await;

    sleep(Duration::from_secs(1)).await;
    let mut x = Raw::new(&net, 100, addr(100));
    x.t.join(code.topic()).await.unwrap();
    let (hk, mk) = (key(1, &code), key(2, &code));
    let mut to_host = x.link_to(&hk).await;
    let w = invite(&code, &to_host, "First");
    send(&mut to_host, &w).await;
    let mut to_m = x.link_to(&mk).await;
    let w = invite(&code, &to_m, "First");
    send(&mut to_m, &w).await;
    host.request().await;
    m.send(RoomCommand::Approve {
        guest: x.public(),
        allow: true,
    });
    let (secret, chain, ticket) = loop {
        if let Some(Wire::Admit { secret, chain, ticket }) = recv(&mut to_m).await {
            break (secret, chain, ticket);
        }
    };
    assert!(ticket.is_some(), "a member's admit carries its ticket");
    let w = hello(&secret, &to_host, "Second", Some(chain), ticket);
    send(&mut to_host, &w).await;
    assert_eq!(host.peer().await, (x.public(), "First".to_owned()));
    for i in 0..25 {
        send(&mut to_host, &Wire::Chat(format!("{i}"))).await;
    }
    assert_eq!(host.chat().await, ("First".to_owned(), "0".to_owned()));
    host.drain().await;
    assert_eq!(host.count("Chat"), 20, "{:#?}", host.log);
}

// ── Limits (PLAN.md 7.1 "limits", 7.2 "limits") ──────────────────────────────────────────────────────────────

/// Links that never say anything: at most 4 from one address and 32 in all; more are refused at once.
#[tokio::test(start_paused = true)]
async fn unproven_links_are_capped_per_address_and_in_all() {
    for (nodes, per_address, early) in [(6u8, 6u8, 2usize), (36, 4, 4)] {
        let net = MemoryNetwork::new();
        let (host, code, _) = create(&net, 1, "Hana", ANYONE).await;
        let hk = key(1, &code);
        let mut links = Vec::new();
        let mut kept = Vec::new();
        for i in 0..nodes {
            let at = SocketAddr::new(
                IpAddr::V4(Ipv4Addr::new(10, 9, i / per_address, 1)),
                1000 + u16::from(i),
            );
            let mut r = Raw::new(&net, 100 + i, at);
            r.t.join(code.topic()).await.unwrap();
            let l = r.link_to(&hk).await;
            links.push(l);
            kept.push(r);
        }
        let start = Instant::now();
        let mut ends = tokio::task::JoinSet::new();
        for mut l in links {
            ends.spawn(async move { closed(&mut l).await - start });
        }
        let mut at_once = 0;
        while let Some(t) = ends.join_next().await {
            let t = t.unwrap();
            assert!(t == Duration::ZERO || t == Duration::from_secs(2), "{t:?}");
            at_once += usize::from(t == Duration::ZERO);
        }
        assert_eq!(at_once, early, "{nodes} links, {per_address} per address");
        drop(host);
    }
}

/// One address holds at most two requests; one new request per second; a full list makes room only by dropping the
/// newer of two requests from one address. Requests from 9 addresses.
#[tokio::test(start_paused = true)]
async fn join_requests_are_capped() {
    let net = MemoryNetwork::new();
    let (mut host, code, _) = create(&net, 1, "Hana", ANYONE).await;
    let hk = key(1, &code);
    let shared = SocketAddr::from(([10, 8, 0, 1], 1));
    let mut guests = Vec::new();
    // Each accepted request is the next one the host shows; a refused one never shows, so the order proves it.
    let ask = async |seed: u8, at: SocketAddr, shown: bool, host: &mut Member| {
        let (g, l) = raw_guest(&net, seed, &at, &code, &hk).await;
        if shown {
            assert_eq!(host.request().await.0, g.public(), "guest {seed}");
        }
        (g, l)
    };
    guests.push(ask(100, shared, true, &mut host).await);
    sleep(Duration::from_secs(1)).await;
    guests.push(ask(101, shared, true, &mut host).await);
    sleep(Duration::from_secs(1)).await;
    // A third from that address is refused.
    let _third = ask(102, shared, false, &mut host).await;
    sleep(Duration::from_secs(1)).await;
    guests.push(ask(103, addr(103), true, &mut host).await);
    // Another within a second of that one is refused.
    let _fast = ask(104, addr(104), false, &mut host).await;
    // Five more from five addresses fill the list to 8.
    for seed in 105..110u8 {
        sleep(Duration::from_secs(1)).await;
        guests.push(ask(seed, addr(seed), true, &mut host).await);
    }
    // Full: a new address pushes out the newer request from the shared address, and only that one.
    sleep(Duration::from_secs(1)).await;
    let _late = ask(110, addr(110), false, &mut host).await;
    let pushed = host
        .next(|e| match e {
            RoomEvent::JoinClosed { guest } => Ok(guest),
            e => Err(e),
        })
        .await;
    assert_eq!(pushed, guests[1].0.public());
    assert_eq!(
        host.request().await.0,
        MemberKey::of(&SigningKey::from_bytes(&[110; 32]))
    );
    host.drain().await;
    assert_eq!(host.count("JoinRequest"), 9, "{:#?}", host.log);
    assert_eq!(host.count("JoinClosed"), 1, "{:#?}", host.log);
}

/// In a room where anyone may let people in, the secret alone lets nobody in; with a member's ticket, that member
/// brings in at most 8.
#[tokio::test(start_paused = true)]
async fn the_secret_alone_lets_nobody_in_and_tickets_bring_at_most_8() {
    let net = MemoryNetwork::new();
    let (mut host, code, _) = create(&net, 1, "Hana", ANYONE).await;
    let hk = key(1, &code);
    let (rogue, mut to_host) = raw_guest(&net, 100, &addr(100), &code, &hk).await;
    let (rk, _) = host.request().await;
    host.send(RoomCommand::Approve { guest: rk, allow: true });
    let (secret, chain) = loop {
        if let Some(Wire::Admit { secret, chain, .. }) = recv(&mut to_host).await {
            break (secret, chain);
        }
    };
    assert_eq!(host.peer().await.0, rogue.public());
    let room = chain[0].room;
    let mut sybils = Vec::new();
    for i in 0..=MAX_BROUGHT {
        let seed = 120 + u8::try_from(i).unwrap();
        let mut s = Raw::new(&net, seed, addr(seed));
        let ticket = (i > 0).then(|| Ticket::sign(&rogue.key, &room, &s.public()));
        s.t.join(room_topic(&secret)).await.unwrap();
        let mut l = s.link_to(&hk).await;
        let w = hello(&secret, &l, "S", None, ticket);
        send(&mut l, &w).await;
        sybils.push((s, l));
    }
    host.drain().await;
    let let_in: Vec<bool> = sybils
        .iter()
        .map(|(s, _)| {
            host.log
                .iter()
                .any(|e| e.starts_with("Peer") && e.contains(&format!("{:?}", s.public())))
        })
        .collect();
    assert!(!let_in[0], "the secret alone let a key in");
    assert_eq!(
        let_in.iter().filter(|x| **x).count(),
        usize::from(MAX_BROUGHT),
        "{let_in:?}"
    );
}

/// A stranger's message after one that closed its link is ignored.
#[tokio::test(start_paused = true)]
async fn messages_after_the_one_that_closed_a_link_are_ignored() {
    let net = MemoryNetwork::new();
    let (mut host, code, _) = create(&net, 1, "Hana", ANYONE).await;
    let mut s = Raw::new(&net, 100, addr(100));
    s.t.join(code.topic()).await.unwrap();
    let mut l = s.link_to(&key(1, &code)).await;
    l.sender.send(&[0xff]).await.unwrap();
    let w = invite(&code, &l, "Late");
    send(&mut l, &w).await;
    closed(&mut l).await;
    host.drain().await;
    assert_eq!(host.count("JoinRequest"), 0, "{:#?}", host.log);
}

// ── The same engine on the real transport ────────────────────────────────────────────────────────────────────

mod local_dht {
    use std::net::SocketAddr;

    use cv_watch_party::engine::{Room, RoomCommand, RoomEvent};
    use cv_watch_party::transport::peeroxide::{Dht, PeeroxideTransport};

    use super::{ANYONE, Member, identity};

    async fn bootstrap() -> (SocketAddr, peeroxide_dht::hyperdht::HyperDhtHandle, libudx::UdxRuntime) {
        let runtime = libudx::UdxRuntime::new().unwrap();
        let mut config = peeroxide_dht::hyperdht::HyperDhtConfig::default();
        config.dht.bootstrap = vec![];
        config.dht.port = 0;
        "127.0.0.1".clone_into(&mut config.dht.host);
        config.dht.firewalled = false;
        config.dht.ephemeral = Some(false);
        let (_, node, _) = peeroxide_dht::hyperdht::spawn(&runtime, config).await.unwrap();
        let at = SocketAddr::from(([127, 0, 0, 1], node.local_port().await.unwrap()));
        (at, node, runtime)
    }

    fn spawn(
        at: SocketAddr,
    ) -> impl FnOnce(
        ed25519_dalek::SigningKey,
        cv_watch_party::transport::KeyFirewall,
    ) -> std::pin::Pin<
        Box<dyn Future<Output = Result<PeeroxideTransport, cv_watch_party::transport::TransportError>> + Send>,
    > + Send
    + 'static {
        move |key, firewall| {
            Box::pin(async move { PeeroxideTransport::spawn(&key, Dht::Loopback(vec![at]), Some(firewall)).await })
        }
    }

    /// Create, join by code, approve, chat both ways and leave, over a DHT on 127.0.0.1.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn main_flow_on_a_local_dht() {
        let (at, _node, _runtime) = bootstrap().await;
        tokio::time::timeout(std::time::Duration::from_secs(120), async {
            let mut host = Member {
                room: Room::create(spawn(at), &identity(1), "Hana", ANYONE).unwrap(),
                log: vec![],
            };
            let code = host
                .next(|e| match e {
                    RoomEvent::Created { code, .. } => Ok(code),
                    e => Err(e),
                })
                .await;
            let mut guest = Member {
                room: Room::join(spawn(at), &identity(2), "Gus", code.as_str()).unwrap(),
                log: vec![],
            };
            let (g, name) = host.request().await;
            assert_eq!(name, "Gus");
            host.send(RoomCommand::Approve { guest: g, allow: true });
            guest.joined().await;
            assert_eq!(guest.peer().await.1, "Hana");
            assert_eq!(host.peer().await.1, "Gus");
            host.send(RoomCommand::Chat("hello".to_owned()));
            assert_eq!(guest.chat().await, ("Hana".to_owned(), "hello".to_owned()));
            guest.send(RoomCommand::Chat("hi".to_owned()));
            assert_eq!(host.chat().await, ("Gus".to_owned(), "hi".to_owned()));
            guest.room.leave().await;
            let left = host
                .next(|e| match e {
                    RoomEvent::PeerLeft { name, .. } => Ok(name),
                    e => Err(e),
                })
                .await;
            assert_eq!(left, "Gus");
            host.room.leave().await;
        })
        .await
        .expect("timed out");
    }
}
