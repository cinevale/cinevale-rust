//! The room engine end to end on the in-memory network with paused time (watch-party PLAN.md sections 7.1 to 7.4:
//! main flow, limits, the host's controls, catch-up, attacks), with hostile peers written against the protocol crate
//! directly, then a main flow and a kick on the real transport over a DHT on 127.0.0.1, proving the same engine runs
//! there.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::result_large_err,
    reason = "tests"
)]

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::time::Duration;

use cv_room_protocol::code::InviteCode;
use cv_room_protocol::codec::{from_bytes, to_bytes};
use cv_room_protocol::keys::{ProofKind, Secret32, link_proof, room_signing_key, room_topic};
use cv_room_protocol::ledger::{
    Chain, Entry, InvitePolicy, MediaPolicy, MemberKey, Op, RoomId, RoomOptions, TakeoverProof,
};
use cv_room_protocol::limits::MAX_BROUGHT;
use cv_room_protocol::limits::{HOSTLESS, HOSTLESS_ACCEPT, VOTE_AFTER};
use cv_room_protocol::media::{Control, MediaState, ReadyState, Share, TitleLink};
use cv_room_protocol::roster::{Ballot, Rekey, Ticket, Vote};
use cv_room_protocol::wire::{Hello, Wire};
use cv_watch_party::engine::{
    CLAIMED_HOST, DECLINED, ENDED, GETTING_CODE, HERE_INTERVAL, HOST_AWAY, KEPT_CLAIMING, KICKED, NO_ROOM,
    NOBODY_ANSWERED, NOT_A_CODE, NOT_A_MEMBER, NOT_HOST, ONE_DECLINED, ONLY_HOST, ONLY_HOST_CODE, ONLY_HOST_INVITES,
    ONLY_HOST_MEDIA, ONLY_HOST_PLAYBACK, ONLY_HOST_SHARE, Room, RoomCommand, RoomError, RoomEvent, TWO_ROOMS,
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

/// On the real network the host is found some seconds after the guest starts looking, so the host's request (60 s from
/// the knock) ends after the guest's search (60 s from the start) while its asking link (70 s) is still open, and the
/// network redials at once. Nobody answered: the guest must never get in (seen on the public DHT, 2027-01-02).
#[tokio::test(start_paused = true)]
async fn a_request_nobody_answers_never_lets_the_guest_in_even_when_found_late() {
    for late in 1..60 {
        found_late(late).await;
    }
}

async fn found_late(late: u64) {
    let net = MemoryNetwork::new();
    let (mut host, code, _) = create(&net, 1, "Hana", ANYONE).await;
    let (hk, gk) = (key(1, &code), key(2, &code));
    net.partition(hk.as_bytes(), gk.as_bytes());
    let mut g = join(&net, 2, "G", code.as_str());
    sleep(Duration::from_secs(late)).await;
    net.heal(hk.as_bytes(), gk.as_bytes());
    let (asked, _) = host.request().await;
    assert_eq!(asked, gk);
    let deadline = Instant::now() + Duration::from_secs(120);
    loop {
        tokio::select! {
            e = host.room.next_event() => match e {
                Some(RoomEvent::Peer { key, .. }) => panic!("found {late} s late: {} got in with nobody allowing it", short(&key)),
                Some(_) => {}
                None => panic!("the host's room ended"),
            },
            e = g.room.next_event() => match e {
                Some(RoomEvent::Joined { .. }) => panic!("found {late} s late: the guest joined with nobody allowing it"),
                Some(RoomEvent::Failed(_)) | None => break,
                Some(_) => {}
            },
            () = tokio::time::sleep_until(deadline) => break,
        }
    }
}

/// The network can hold two links between the host and the guest; each knock opens a request with its own timer. With
/// the second link opened around the first request's end, in either direction, nobody answering still lets nobody in.
#[tokio::test(start_paused = true)]
async fn a_second_link_never_lets_an_unanswered_guest_in() {
    for at in [0, 1, 30, 58, 59, 60, 61] {
        for guest_dials in [true, false] {
            second_link(at, guest_dials).await;
        }
    }
}

async fn second_link(at: u64, guest_dials: bool) {
    let net = MemoryNetwork::new();
    let (mut host, code, _) = create(&net, 1, "Hana", ANYONE).await;
    let (hk, gk) = (key(1, &code), key(2, &code));
    let mut g = join(&net, 2, "G", code.as_str());
    host.request().await;
    let start = Instant::now();
    let extra = start + Duration::from_secs(at);
    let deadline = start + Duration::from_secs(130);
    let mut opened = false;
    loop {
        tokio::select! {
            e = host.room.next_event() => match e {
                Some(RoomEvent::Peer { key, .. }) => {
                    panic!("second link at {at} s (guest dials: {guest_dials}): {} got in unasked", short(&key))
                }
                Some(_) => {}
                None => panic!("the host's room ended"),
            },
            e = g.room.next_event() => match e {
                Some(RoomEvent::Joined { .. }) => {
                    panic!("second link at {at} s (guest dials: {guest_dials}): the guest joined unasked")
                }
                Some(RoomEvent::Failed(_)) | None => break,
                Some(_) => {}
            },
            () = tokio::time::sleep_until(extra), if !opened => {
                opened = true;
                if guest_dials {
                    net.extra_link(gk.as_bytes(), hk.as_bytes());
                } else {
                    net.extra_link(hk.as_bytes(), gk.as_bytes());
                }
            }
            () = tokio::time::sleep_until(deadline) => break,
        }
    }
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

// ── Kicks, re-keys, codes (PLAN.md 3.8; 7.1 "host control", "limits", "catch-up"; 7.3; 7.4) ────────────────────

impl Member {
    async fn closed(&mut self) -> String {
        self.next(|e| match e {
            RoomEvent::Closed(why) => Ok(why),
            e => Err(e),
        })
        .await
    }

    async fn code(&mut self) -> Option<InviteCode> {
        self.next(|e| match e {
            RoomEvent::Code(c) => Ok(c),
            e => Err(e),
        })
        .await
    }

    async fn error(&mut self) -> String {
        self.next(|e| match e {
            RoomEvent::Error(why) => Ok(why),
            e => Err(e),
        })
        .await
    }

    /// The next state that lists `want` (or doesn't, with `listed` false).
    async fn listing(&mut self, want: MemberKey, listed: bool) -> RoomEvent {
        self.next(|e| match e {
            RoomEvent::Room { ref members, .. } if members.contains(&want) == listed => Ok(e),
            e => Err(e),
        })
        .await
    }

    async fn left(&mut self) -> MemberKey {
        self.next(|e| match e {
            RoomEvent::PeerLeft { key, .. } => Ok(key),
            e => Err(e),
        })
        .await
    }
}

/// A raw member the host (node 1) lets in, then linked to each of `others` once they list it. Returns it, its links
/// (the host's first, then the others' in order), and the secret and chain it was let in with. It leaves the invite
/// topic, so guests don't wait on it.
async fn raw_member(
    net: &MemoryNetwork,
    seed: u8,
    code: &InviteCode,
    host: &mut Member,
    others: &mut [(&mut Member, MemberKey)],
) -> (Raw, Vec<Link<MemoryTransport>>, Secret32, Vec<Entry>) {
    let (mut r, mut to_host) = raw_guest(net, seed, &addr(seed), code, &key(1, code)).await;
    assert_eq!(host.request().await.0, r.public());
    host.send(RoomCommand::Approve {
        guest: r.public(),
        allow: true,
    });
    let (secret, chain) = loop {
        if let Some(Wire::Admit { secret, chain, .. }) = recv(&mut to_host).await {
            break (secret, chain);
        }
    };
    let mut links = vec![to_host];
    for (o, k) in others.iter_mut() {
        o.listing(r.public(), true).await;
        // Its link from the invite topic: still within the 2 s a first message has.
        let mut l = r.link_to(k).await;
        let w = hello(&secret, &l, "R", None, None);
        send(&mut l, &w).await;
        assert_eq!(o.peer().await.0, r.public());
        links.push(l);
    }
    r.t.leave(code.topic()).await.unwrap();
    (r, links, secret, chain)
}

/// The next message `want` takes on `l`, skipping the rest.
async fn until<R>(l: &mut Link<MemoryTransport>, mut want: impl FnMut(Wire) -> Option<R>) -> R {
    loop {
        let w = recv(l).await.expect("the link ended");
        if let Some(r) = want(w) {
            return r;
        }
    }
}

/// Reads `l` until nothing came for a second.
async fn drain(l: &mut Link<MemoryTransport>) {
    while let Ok(Ok(Some(_))) = timeout(Duration::from_secs(1), l.receiver.recv()).await {}
}

fn short(k: &MemberKey) -> String {
    k.as_bytes()[..6]
        .iter()
        .fold(String::new(), |s, b| s + &format!("{b:02x}"))
}

/// Kick (`test.js:203-212`): the kicked member is told and closed, the others drop it, the room moves to a fresh
/// secret signed for that kick (a raw member sees the chain, then the re-key), and chat goes on. The kicked can't get
/// back: not with the code, not with the old secret.
#[tokio::test(start_paused = true)]
async fn a_kick_moves_the_room_to_a_new_secret_and_it_goes_on() {
    let net = MemoryNetwork::new();
    let (mut host, code, topic) = create(&net, 1, "Hana", HOST_ONLY).await;
    let hk = key(1, &code);
    let mut a = join(&net, 2, "A", code.as_str());
    admit(&mut host, &mut a).await;
    sleep(Duration::from_secs(1)).await;
    let mut b = join(&net, 3, "B", code.as_str());
    admit(&mut host, &mut b).await;
    let (ak, bk) = (key(2, &code), key(3, &code));
    sleep(Duration::from_secs(1)).await;
    let (_r, mut links, old, _) = raw_member(&net, 100, &code, &mut host, &mut [(&mut b, bk)]).await;
    sleep(Duration::from_secs(1)).await;
    let (mut k, mut k_links, _, _) = raw_member(&net, 101, &code, &mut host, &mut []).await;

    host.send(RoomCommand::Kick(ak));
    assert_eq!(a.closed().await, KICKED);
    assert_eq!(b.left().await, ak);
    let to_host = &mut links[0];
    let chain = until(to_host, |w| match w {
        Wire::Chain(c) if Chain::replay(c.clone()).unwrap().state().banned.contains(&ak) => Some(c),
        _ => None,
    })
    .await;
    let rekey = until(to_host, |w| match w {
        Wire::Rekey(r) => Some(r),
        _ => None,
    })
    .await;
    let chain = Chain::replay(chain).unwrap();
    assert!(rekey.verify(&chain), "signed by the kick's author for that kick");
    assert_eq!(usize::from(rekey.at), chain.entries().len() - 1);
    assert_ne!(rekey.secret.expose(), old.expose(), "a fresh secret");
    assert_ne!(room_topic(&rekey.secret), topic);
    host.send(RoomCommand::Chat("still here".to_owned()));
    assert_eq!(b.chat().await.1, "still here");

    // The raw member K is kicked too: it gets the chain saying so, its link closes within a second, and it never
    // hears the new secret.
    let kk = k.public();
    drain(&mut k_links[0]).await;
    host.send(RoomCommand::Kick(kk));
    let start = Instant::now();
    let mut saw_rekey = false;
    while let Some(w) = recv(&mut k_links[0]).await {
        saw_rekey |= matches!(w, Wire::Rekey(_));
    }
    assert!(!saw_rekey, "the kicked member heard the new secret");
    assert!(start.elapsed() <= Duration::from_secs(1), "{:?}", start.elapsed());
    // Back with the old secret, by topic and by key: nobody links to it (its old links let go first).
    drop(k_links);
    k.stash.clear();
    while timeout(Duration::ZERO, k.t.accept()).await.is_ok() {}
    k.t.join(topic).await.unwrap();
    for m in [hk, bk] {
        k.t.dial(*m.as_bytes()).await.unwrap();
    }
    assert!(
        timeout(Duration::from_secs(30), k.t.accept()).await.is_err(),
        "a kicked key got a link"
    );
    // Back with the code: the same key, refused by everyone, so no room is found.
    let mut again = join(&net, 2, "A", code.as_str());
    assert_eq!(again.failed().await, NO_ROOM);
}

/// A kick takes the member and everyone they brought in, in one entry (`test.js:380-388`).
#[tokio::test(start_paused = true)]
async fn a_kick_takes_everyone_they_brought_in() {
    let net = MemoryNetwork::new();
    let (mut host, code, _) = create(&net, 1, "Hana", ANYONE).await;
    let hk = key(1, &code);
    let mut m = join(&net, 2, "M", code.as_str());
    admit(&mut host, &mut m).await;
    sleep(Duration::from_secs(1)).await;
    let mut g = join(&net, 3, "G", code.as_str());
    let (mk, gk) = (key(2, &code), key(3, &code));
    assert_eq!(m.request().await.0, gk);
    m.send(RoomCommand::Approve { guest: gk, allow: true });
    g.joined().await;
    host.listing(gk, true).await;
    host.send(RoomCommand::Kick(mk));
    assert_eq!(m.closed().await, KICKED);
    assert_eq!(g.closed().await, KICKED);
    let RoomEvent::Room { members, .. } = host.listing(gk, false).await else {
        unreachable!()
    };
    assert_eq!(members, vec![hk]);
}

/// A member whose links were down through a kick comes back proving the old secret: both sides send their chain and
/// the newest re-key, it takes the kick and the new secret and proves it on the same link (`test.js:497-517`; PLAN.md
/// 7.4 "a member offline through a kick then back"). A guest let in afterwards reaches it on the new secret.
#[tokio::test(start_paused = true)]
async fn a_member_offline_through_a_kick_is_caught_up() {
    let net = MemoryNetwork::new();
    let (mut host, code, _) = create(&net, 1, "Hana", HOST_ONLY).await;
    let mut a = join(&net, 2, "A", code.as_str());
    admit(&mut host, &mut a).await;
    sleep(Duration::from_secs(1)).await;
    let mut b = join(&net, 3, "B", code.as_str());
    admit(&mut host, &mut b).await;
    let (hk, ak, bk) = (key(1, &code), key(2, &code), key(3, &code));
    b.peer().await;
    b.peer().await;
    for m in [hk, ak] {
        net.partition(m.as_bytes(), bk.as_bytes());
    }
    assert_eq!(host.left().await, bk);
    host.send(RoomCommand::Kick(ak));
    assert_eq!(a.closed().await, KICKED);
    net.heal(hk.as_bytes(), bk.as_bytes());
    let RoomEvent::Room { members, .. } = b.listing(ak, false).await else {
        unreachable!()
    };
    assert_eq!(members, vec![hk, bk]);
    // Its link to the host carried on as a member link once both proved the host's secret.
    let peer = b
        .next(|e| match e {
            RoomEvent::Peer { key, .. } if key == hk => Ok(key),
            e => Err(e),
        })
        .await;
    assert_eq!(peer, hk);
    host.send(RoomCommand::Chat("welcome back".to_owned()));
    assert_eq!(b.chat().await.1, "welcome back");
    sleep(Duration::from_secs(1)).await;
    let mut c = join(&net, 4, "C", code.as_str());
    admit(&mut host, &mut c).await;
    let ck = key(4, &code);
    let peer = b
        .next(|e| match e {
            RoomEvent::Peer { key, .. } if key == ck => Ok(key),
            e => Err(e),
        })
        .await;
    assert_eq!(peer, ck, "the newcomer proved the new secret to B");
}

/// Replayed and forged signed data (PLAN.md 7.3): an older kick's re-key and a re-key signed by someone other than the
/// kick's author are dropped (a member passes on only what it takes); a valid one is passed on; an old chain doesn't
/// rewind the room and is answered with ours.
#[tokio::test(start_paused = true)]
#[allow(clippy::too_many_lines, reason = "one scenario")]
async fn old_and_forged_rekeys_and_old_chains_change_nothing() {
    let net = MemoryNetwork::new();
    let (mut host, code, _) = create(&net, 1, "Hana", HOST_ONLY).await;
    let mut b = join(&net, 2, "B", code.as_str());
    admit(&mut host, &mut b).await;
    let bk = key(2, &code);
    sleep(Duration::from_secs(1)).await;
    let (r, mut r_links, _, old_chain) = raw_member(&net, 100, &code, &mut host, &mut [(&mut b, bk)]).await;
    sleep(Duration::from_secs(1)).await;
    let (_w, mut w_links, _, _) = raw_member(&net, 101, &code, &mut host, &mut [(&mut b, bk)]).await;
    sleep(Duration::from_secs(1)).await;
    let (k1, _, _, _) = raw_member(&net, 102, &code, &mut host, &mut []).await;
    sleep(Duration::from_secs(1)).await;
    let (k2, _, _, _) = raw_member(&net, 103, &code, &mut host, &mut []).await;
    host.send(RoomCommand::Kick(k1.public()));
    host.send(RoomCommand::Kick(k2.public()));
    // From the host, R learns both kicks and their re-keys; B passes each re-key on to W.
    let (mut rekeys, mut chain) = (Vec::new(), None);
    while rekeys.len() < 2 {
        match recv(&mut r_links[0]).await.unwrap() {
            Wire::Rekey(r) => rekeys.push(r),
            Wire::Chain(c) => chain = Some(Chain::replay(c).unwrap()),
            _ => {}
        }
    }
    let (chain, second, first) = (chain.unwrap(), rekeys.pop().unwrap(), rekeys.pop().unwrap());
    assert!(first.at < second.at && second.verify(&chain) && !first.verify(&chain));
    until(&mut w_links[1], |w| match w {
        Wire::Rekey(r) if r.at == second.at => Some(()),
        _ => None,
    })
    .await;

    // R sends B the older kick's re-key, then one for the newest kick signed by itself, then the old chain.
    let to_b = &mut r_links[1];
    drain(to_b).await;
    send(to_b, &Wire::Rekey(first)).await;
    let forged = Rekey::sign(&r.key, &chain.state().room, second.at, Secret32::new([66; 32]));
    send(to_b, &Wire::Rekey(forged)).await;
    send(to_b, &Wire::Chain(old_chain)).await;
    let answer = until(to_b, |w| match w {
        Wire::Chain(c) => Some(c),
        _ => None,
    })
    .await;
    assert_eq!(
        answer.len(),
        chain.entries().len(),
        "B answered the old chain with its own"
    );
    // A valid re-key for the newest kick (signed with the host's room key) is taken and passed on: the first re-key W
    // hears from B after the attacks.
    let host_key = room_signing_key(&identity(1), &code);
    let good = Rekey::sign(&host_key, &chain.state().room, second.at, Secret32::new([77; 32]));
    send(to_b, &Wire::Rekey(good)).await;
    let passed = until(&mut w_links[1], |w| match w {
        Wire::Rekey(r) => Some(r),
        _ => None,
    })
    .await;
    assert_eq!(
        passed.secret.expose(),
        &[77; 32],
        "B passed on a re-key it shouldn't have taken"
    );
    b.drain().await;
    let now = b.log.iter().rev().find(|e| e.starts_with("Room")).unwrap();
    for k in [&k1, &k2] {
        assert!(
            !now.contains(&format!("{:?}", k.public())),
            "the old chain rewound B: {now}"
        );
    }
}

/// The host signs two versions of one entry (`index.js:687-692`): the member who sees both names the host's key, and
/// the member who relayed it isn't blamed: its link stays and its chat arrives.
#[tokio::test(start_paused = true)]
async fn an_equivocating_host_is_named_and_the_relayer_isnt() {
    let net = MemoryNetwork::new();
    let (mut host, code, _) = create(&net, 1, "Hana", HOST_ONLY).await;
    let mut b = join(&net, 2, "B", code.as_str());
    admit(&mut host, &mut b).await;
    let (hk, bk) = (key(1, &code), key(2, &code));
    sleep(Duration::from_secs(1)).await;
    let (r, mut links, _, chain) = raw_member(&net, 100, &code, &mut host, &mut [(&mut b, bk)]).await;
    // B's chain: create, add B, add R. The host's key signs another third entry.
    let host_key = room_signing_key(&identity(1), &code);
    let other = Chain::replay(chain[..2].to_vec())
        .unwrap()
        .append(&host_key, Op::Invite(None))
        .unwrap();
    send(&mut links[1], &Wire::Chain(other.entries().to_vec())).await;
    let why = b.error().await;
    assert!(
        why.contains(&short(&hk)) && why.contains("two different versions"),
        "{why}"
    );
    assert!(!why.contains(&short(&r.public())), "{why}");
    let seen = b.log.len();
    send(&mut links[1], &Wire::Chat("still linked".to_owned())).await;
    assert_eq!(b.chat().await.1, "still linked");
    b.drain().await;
    let after = &b.log[seen..];
    assert!(
        !after
            .iter()
            .any(|e| e.starts_with("Room") || e.starts_with("PeerLeft") || e.starts_with("Error")),
        "{after:#?}"
    );
}

/// A member sending a forged state is removed by the host with the reason and its key (`test.js:237-262`): kicked,
/// not just dropped.
#[tokio::test(start_paused = true)]
async fn a_member_sending_a_forged_state_is_removed() {
    let net = MemoryNetwork::new();
    let (mut host, code, _) = create(&net, 1, "Hana", ANYONE).await;
    let (r, mut links, _, chain) = raw_member(&net, 100, &code, &mut host, &mut []).await;
    host.peer().await;
    let mut forged = chain;
    forged.last_mut().unwrap().sig[0] ^= 1;
    send(&mut links[0], &Wire::Chain(forged)).await;
    let why = host.error().await;
    assert!(
        why.contains("forged room state") && why.contains(&short(&r.public())),
        "{why}"
    );
    let RoomEvent::Room { members, .. } = host.listing(r.public(), false).await else {
        unreachable!()
    };
    assert_eq!(members, vec![key(1, &code)]);
    // It gets the state saying so, then its link closes.
    let banned = until(&mut links[0], |w| match w {
        Wire::Chain(c) => Some(Chain::replay(c).unwrap().state().banned.clone()),
        _ => None,
    })
    .await;
    assert_eq!(banned, vec![r.public()]);
    closed(&mut links[0]).await;
}

/// New code (`test.js:404-428`): the host shows it at once, a member shows "getting the code" until the code reaches
/// it, then the code; requests on the old code close; a guest gets in with the new code (one member declining doesn't
/// keep it out); the old code finds nobody; a member can't change the code; a code whose topic isn't the signed one is
/// neither taken nor passed on.
#[tokio::test(start_paused = true)]
#[allow(clippy::too_many_lines, reason = "one scenario, as test.js runs it")]
async fn a_new_code_replaces_the_old_one() {
    let net = MemoryNetwork::new();
    let (mut host, code, _) = create(&net, 1, "Hana", ANYONE).await;
    let mut m = join(&net, 2, "M", code.as_str());
    admit(&mut host, &mut m).await;
    let mk = key(2, &code);
    sleep(Duration::from_secs(1)).await;
    let (_r, mut r_links, _, _) = raw_member(&net, 100, &code, &mut host, &mut [(&mut m, mk)]).await;
    sleep(Duration::from_secs(1)).await;
    let (_w, mut w_links, _, _) = raw_member(&net, 101, &code, &mut host, &mut [(&mut m, mk)]).await;
    sleep(Duration::from_secs(1)).await;
    let mut early = join(&net, 3, "Early", code.as_str());
    let ek = key(3, &code);
    assert_eq!(host.request().await.0, ek);
    assert_eq!(m.request().await.0, ek);

    host.send(RoomCommand::NewCode);
    let new = host.code().await.unwrap();
    assert_ne!(new.as_str(), code.as_str());
    assert_eq!(host.count("Code(None)"), 0, "the host's code never went blank");
    assert!(m.code().await.is_none(), "a member waits for the code after the state");
    assert_eq!(GETTING_CODE, "Getting the invite code…");
    assert_eq!(m.code().await.unwrap().as_str(), new.as_str());
    // M sent W the first code when it let it in.
    let first = until(&mut w_links[1], |w| match w {
        Wire::Code(c) if c.as_str() != code.as_str() => Some(c),
        _ => None,
    })
    .await;
    assert_eq!(first.as_str(), new.as_str());
    early.failed().await;
    for x in [&mut host, &mut m] {
        x.drain().await;
        let closed = format!("JoinClosed {{ guest: {ek:?} }}");
        assert_eq!(x.log.iter().filter(|e| **e == closed).count(), 1, "{:#?}", x.log);
    }

    sleep(Duration::from_secs(1)).await;
    let mut g = join(&net, 4, "G", new.as_str());
    let gk = key(4, &new);
    assert_eq!(host.request().await.0, gk);
    assert_eq!(m.request().await.0, gk);
    m.send(RoomCommand::Approve {
        guest: gk,
        allow: false,
    });
    let notice = g
        .next(|e| match e {
            RoomEvent::Notice(n) => Ok(n),
            e => Err(e),
        })
        .await;
    assert_eq!(notice, ONE_DECLINED);
    host.send(RoomCommand::Approve { guest: gk, allow: true });
    assert_eq!(g.joined().await.as_str(), new.as_str());

    let mut late = join(&net, 5, "Late", code.as_str());
    assert_eq!(late.failed().await, NO_ROOM);
    m.send(RoomCommand::NewCode);
    assert_eq!(m.error().await, ONLY_HOST_CODE);

    // With no code known (invitations closed, or a new code's state ahead of the code), a code whose topic isn't
    // the signed one is neither taken nor passed on: the next code W hears from M is the host's next one.
    host.send(RoomCommand::CloseInvites);
    m.next(|e| match e {
        RoomEvent::Room { open: false, .. } => Ok(()),
        e => Err(e),
    })
    .await;
    send(&mut r_links[1], &Wire::Code(InviteCode::generate([5; 16]))).await;
    host.send(RoomCommand::NewCode);
    let newer = loop {
        if let Some(c) = host.code().await {
            break c;
        }
    };
    let heard = until(&mut w_links[1], |w| match w {
        Wire::Code(c) if c.as_str() != code.as_str() && c.as_str() != new.as_str() => Some(c),
        _ => None,
    })
    .await;
    assert_eq!(heard.as_str(), newer.as_str(), "M passed on a code of another topic");
}

/// Close invitations (`test.js:423-426`): the code goes everywhere and nobody new finds the room; only the host can;
/// a new code opens them again.
#[tokio::test(start_paused = true)]
async fn closing_invitations_clears_the_code_everywhere() {
    let net = MemoryNetwork::new();
    let (mut host, code, _) = create(&net, 1, "Hana", ANYONE).await;
    let mut m = join(&net, 2, "M", code.as_str());
    admit(&mut host, &mut m).await;
    m.send(RoomCommand::CloseInvites);
    assert_eq!(m.error().await, ONLY_HOST_INVITES);
    host.send(RoomCommand::CloseInvites);
    let closed = |e| match e {
        RoomEvent::Room { open: false, .. } => Ok(()),
        e => Err(e),
    };
    for x in [&mut host, &mut m] {
        x.next(closed).await;
        assert!(x.code().await.is_none());
    }
    let mut g = join(&net, 3, "G", code.as_str());
    assert_eq!(g.failed().await, NO_ROOM);
    host.send(RoomCommand::NewCode);
    let new = host.code().await.unwrap();
    assert_eq!(m.code().await.unwrap().as_str(), new.as_str());
}

/// End room (`test.js:309-312`): everyone, the host too, is told and the room ends; only the host can end it or
/// remove people, and never itself.
#[tokio::test(start_paused = true)]
async fn ending_the_room_closes_it_for_everyone() {
    let net = MemoryNetwork::new();
    let (mut host, code, _) = create(&net, 1, "Hana", HOST_ONLY).await;
    let mut m = join(&net, 2, "M", code.as_str());
    admit(&mut host, &mut m).await;
    let hk = key(1, &code);
    m.send(RoomCommand::End);
    assert_eq!(m.error().await, NOT_HOST);
    m.send(RoomCommand::Kick(hk));
    assert_eq!(m.error().await, NOT_HOST);
    host.send(RoomCommand::Kick(hk));
    assert_eq!(host.error().await, NOT_A_MEMBER);
    host.send(RoomCommand::End);
    assert_eq!(host.closed().await, ENDED);
    assert_eq!(m.closed().await, ENDED);
    for x in [&mut host, &mut m] {
        while let Some(e) = timeout(WAIT, x.room.next_event()).await.unwrap() {
            x.log.push(format!("{e:?}"));
        }
    }
}

// ── The same engine on the real transport ────────────────────────────────────────────────────────────────────

mod local_dht {
    use std::net::SocketAddr;

    use cv_watch_party::engine::{KICKED, Room, RoomCommand, RoomEvent};
    use cv_watch_party::transport::peeroxide::{Dht, PeeroxideTransport};

    use super::{ANYONE, HOST_ONLY, Member, identity};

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

    /// A kick and its re-key over a DHT on 127.0.0.1: the kicked member is told, the other moves to the new secret with
    /// the host and the room goes on.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_kick_on_a_local_dht() {
        let (at, _node, _runtime) = bootstrap().await;
        tokio::time::timeout(std::time::Duration::from_secs(120), async {
            let mut host = Member {
                room: Room::create(spawn(at), &identity(1), "Hana", HOST_ONLY).unwrap(),
                log: vec![],
            };
            let code = host
                .next(|e| match e {
                    RoomEvent::Created { code, .. } => Ok(code),
                    e => Err(e),
                })
                .await;
            let mut guests = Vec::new();
            for (n, name) in [(2, "Gus"), (3, "Ida")] {
                // Members take one new request per second.
                tokio::time::sleep(std::time::Duration::from_secs(1)).await;
                let mut g = Member {
                    room: Room::join(spawn(at), &identity(n), name, code.as_str()).unwrap(),
                    log: vec![],
                };
                let (k, _) = host.request().await;
                host.send(RoomCommand::Approve { guest: k, allow: true });
                g.joined().await;
                guests.push((g, k));
            }
            let (mut ida, _) = guests.pop().unwrap();
            let (mut gus, gk) = guests.pop().unwrap();
            ida.peer().await;
            host.send(RoomCommand::Kick(gk));
            assert_eq!(gus.closed().await, KICKED);
            ida.listing(gk, false).await;
            host.send(RoomCommand::Chat("after".to_owned()));
            assert_eq!(ida.chat().await, ("Hana".to_owned(), "after".to_owned()));
            ida.room.leave().await;
            host.room.leave().await;
        })
        .await
        .expect("timed out");
    }
}

// ── Succession and elections (PLAN.md 3.9, 7.1 "takeover, election", 7.3 takeover attacks; test.js:497-690) ────────

impl Member {
    /// Waits until the room's host is `want`; returns when.
    async fn hosted_by(&mut self, want: MemberKey) -> Instant {
        self.next(|e| match e {
            RoomEvent::Room { host, .. } if host == want => Ok(Instant::now()),
            e => Err(e),
        })
        .await
    }

    fn saw_host(&self, want: &MemberKey) -> bool {
        let want = format!("host: {want:?}");
        self.log.iter().any(|e| e.starts_with("Room") && e.contains(&want))
    }
}

/// H's room with A then B let in, everyone linked to everyone.
async fn three(net: &MemoryNetwork, options: RoomOptions) -> (Member, Member, Member, InviteCode) {
    let (mut h, code, _) = create(net, 1, "Hana", options).await;
    let mut a = join(net, 2, "A", code.as_str());
    admit(&mut h, &mut a).await;
    sleep(Duration::from_secs(1)).await;
    let mut b = join(net, 3, "B", code.as_str());
    admit(&mut h, &mut b).await;
    b.peer().await;
    b.peer().await;
    (h, a, b, code)
}

/// The newest roster the host sent on `l`.
async fn roster_on(l: &mut Link<MemoryTransport>) -> cv_room_protocol::roster::Roster {
    until(l, |w| match w {
        Wire::Roster(r) => Some(r),
        _ => None,
    })
    .await
}

/// A fallback takeover by `by` on top of `chain`.
fn fallback(chain: &[Entry], by: &SigningKey) -> Vec<Entry> {
    Chain::replay(chain.to_vec())
        .unwrap()
        .append(by, Op::Succeed(TakeoverProof::Fallback))
        .unwrap()
        .entries()
        .to_vec()
}

/// An elected takeover by `by` on top of `chain`, with its own vote on `roster` (a majority only where it's alone
/// on it).
fn self_elected(chain: &[Entry], by: &SigningKey, roster: cv_room_protocol::roster::Roster) -> Vec<Entry> {
    let c = Chain::replay(chain.to_vec()).unwrap();
    let s = c.state();
    let ballot = Ballot {
        room: s.room,
        host: s.host,
        i: u16::try_from(c.entries().len()).unwrap(),
        attempt: 0,
        roster_seq: roster.seq,
        candidate: MemberKey::of(by),
    };
    let votes = vec![Vote::sign(by, &ballot)];
    c.append(
        by,
        Op::Succeed(TakeoverProof::Elected {
            attempt: 0,
            roster,
            votes,
        }),
    )
    .unwrap()
    .entries()
    .to_vec()
}

/// The host leaving: after `VOTE_AFTER` the first in line asks, the other votes, and it takes over with their votes
/// (not the fallback, two minutes on); the new host can let people in (`test.js:319-335`).
#[tokio::test(start_paused = true)]
async fn the_host_leaving_hands_the_room_to_the_first_in_line() {
    let net = MemoryNetwork::new();
    let (h, mut a, mut b, code) = three(&net, HOST_ONLY).await;
    let ak = key(2, &code);
    let gone = Instant::now();
    h.room.leave().await;
    let elected = a.hosted_by(ak).await;
    b.hosted_by(ak).await;
    let took = elected - gone;
    assert!(
        took >= VOTE_AFTER && took < VOTE_AFTER + Duration::from_secs(5),
        "elected after {took:?}"
    );
    sleep(Duration::from_secs(1)).await;
    let mut c = join(&net, 4, "C", code.as_str());
    admit(&mut a, &mut c).await;
    host_still(&mut c, ak);
}

/// A member that claims the host role while linked to the host (a synced link) is removed by the host; the room
/// goes on with the same host (`test.js:519-533`; 7.3 "takeover while the host is present, on a synced link").
#[tokio::test(start_paused = true)]
async fn a_claim_on_a_synced_link_gets_the_claimant_removed() {
    let net = MemoryNetwork::new();
    let (mut h, code, _) = create(&net, 1, "Hana", HOST_ONLY).await;
    let hk = key(1, &code);
    let mut b = join(&net, 3, "B", code.as_str());
    admit(&mut h, &mut b).await;
    let bk = key(3, &code);
    sleep(Duration::from_secs(1)).await;
    // Let in with the chain that lists it.
    let (r, mut links, _, chain) = raw_member(&net, 100, &code, &mut h, &mut [(&mut b, bk)]).await;
    send(&mut links[0], &Wire::Chain(fallback(&chain, &r.key))).await;
    assert!(h.error().await.contains(CLAIMED_HOST));
    h.listing(r.public(), false).await;
    b.listing(r.public(), false).await;
    assert!(!b.saw_host(&r.public()), "B followed the claim");
    host_still(&mut b, hk);
}

fn host_still(m: &mut Member, want: MemberKey) {
    let last = m.log.iter().rev().find(|e| e.starts_with("Room")).unwrap();
    assert!(last.contains(&format!("host: {want:?}")), "{last}");
}

/// The only guest, alone with the host, elects itself with its own vote on the host's roster (a majority of one) and
/// sends it on its synced link: removed, not host (`test.js:535-548`).
#[tokio::test(start_paused = true)]
async fn the_only_guest_cant_elect_itself_while_the_host_is_there() {
    let net = MemoryNetwork::new();
    let (mut h, code, _) = create(&net, 1, "Hana", HOST_ONLY).await;
    let (r, mut links, _, chain) = raw_member(&net, 100, &code, &mut h, &mut []).await;
    let roster = roster_on(&mut links[0]).await;
    assert_eq!(roster.members, vec![r.public()]);
    send(&mut links[0], &Wire::Chain(self_elected(&chain, &r.key, roster))).await;
    assert!(h.error().await.contains(CLAIMED_HOST));
    h.listing(r.public(), false).await;
}

/// A stale roster: the first guest, elected on the roster from when it was alone with the host, shows it to a member
/// who holds a newer roster listing both: refused and answered with the member's chain (`test.js:550-566`; 7.3
/// "with a stale roster").
#[tokio::test(start_paused = true)]
async fn an_election_on_a_stale_roster_is_refused() {
    let net = MemoryNetwork::new();
    let (mut h, code, _) = create(&net, 1, "Hana", HOST_ONLY).await;
    let hk = key(1, &code);
    let (mut rogue, mut links, secret, _) = raw_member(&net, 100, &code, &mut h, &mut []).await;
    let alone = roster_on(&mut links[0]).await;
    assert_eq!(alone.members, vec![rogue.public()]);
    sleep(Duration::from_secs(1)).await;
    let mut b = join(&net, 3, "B", code.as_str());
    admit(&mut h, &mut b).await;
    let bk = key(3, &code);
    let chain = until(&mut links[0], |first| match first {
        Wire::Chain(c) if Chain::replay(c.clone()).unwrap().state().members.contains(&bk) => Some(c),
        _ => None,
    })
    .await;
    // B has had the host's newer roster (it lists R and B) for a while.
    sleep(Duration::from_secs(4)).await;
    rogue.t.dial(*bk.as_bytes()).await.unwrap();
    let mut to_b = rogue.link_to(&bk).await;
    let first = hello(&secret, &to_b, "R", None, None);
    send(&mut to_b, &first).await;
    let rk = rogue.public();
    b.next(|e| match e {
        RoomEvent::Peer { key, .. } if key == rk => Ok(()),
        e => Err(e),
    })
    .await;
    drain(&mut to_b).await;
    send(&mut to_b, &Wire::Chain(self_elected(&chain, &rogue.key, alone))).await;
    let back = until(&mut to_b, |first| match first {
        Wire::Chain(c) => Some(c),
        _ => None,
    })
    .await;
    assert_eq!(
        Chain::replay(back).unwrap().state().host,
        hk,
        "answered with B's own chain"
    );
    sleep(Duration::from_secs(2)).await;
    b.drain().await;
    assert!(!b.saw_host(&rogue.public()), "B took the stale election");
}

/// A queue-jumper (last in the roster) asks for votes moments after the host went, before anyone has been without it
/// for `VOTE_AFTER`: nobody votes for it, and the first in line is elected in its turn (`test.js:568-590`).
#[tokio::test(start_paused = true)]
async fn a_queue_jumper_gets_no_votes_and_the_first_in_line_is_elected() {
    let net = MemoryNetwork::new();
    let (mut h, mut a, mut b, code) = three(&net, HOST_ONLY).await;
    let (hk, ak, bk) = (key(1, &code), key(2, &code), key(3, &code));
    sleep(Duration::from_secs(1)).await;
    let (jumper, mut links, _, chain) = raw_member(&net, 100, &code, &mut h, &mut [(&mut a, ak), (&mut b, bk)]).await;
    let roster = until(&mut links[0], |w| match w {
        Wire::Roster(roster) if roster.members.len() == 3 => Some(roster),
        _ => None,
    })
    .await;
    for k in [ak, bk, jumper.public()] {
        net.partition(hk.as_bytes(), k.as_bytes());
    }
    drop(h);
    sleep(Duration::from_secs(3)).await;
    let ask = Wire::Elect(cv_room_protocol::wire::Elect {
        d: u16::try_from(chain.len()).unwrap(),
        attempt: 0,
        roster,
    });
    for link in &mut links[1..] {
        send(link, &ask).await;
    }
    a.hosted_by(ak).await;
    b.hosted_by(ak).await;
    for link in &mut links[1..] {
        while let Ok(Ok(Some(msg))) = timeout(Duration::ZERO, link.receiver.recv()).await {
            assert!(
                !matches!(from_bytes::<Wire>(&msg).unwrap(), Wire::Vote { .. }),
                "the queue-jumper got a vote"
            );
        }
    }
}

/// Handing over, then the new host leaving: the old host, first in the new host's roster, takes over again
/// (`test.js:232-245`).
#[tokio::test(start_paused = true)]
async fn after_a_handover_the_old_host_takes_over_when_the_new_one_leaves() {
    let net = MemoryNetwork::new();
    let (mut h, mut a, mut b, code) = three(&net, HOST_ONLY).await;
    let (hk, ak) = (key(1, &code), key(2, &code));
    h.send(RoomCommand::Handover(ak));
    for m in [&mut h, &mut a, &mut b] {
        m.hosted_by(ak).await;
    }
    // A member can't hand it on.
    b.send(RoomCommand::Handover(key(3, &code)));
    assert_eq!(b.error().await, NOT_HOST);
    sleep(Duration::from_secs(4)).await;
    drop(a);
    h.hosted_by(hk).await;
    b.hosted_by(hk).await;
}

/// Too few left for a majority: without the host and cut off from B, A can't be elected (one vote of two), so after
/// `HOSTLESS` it takes over on its own word; B, alone, does the same a step later. When they meet again the earlier in
/// line wins on both sides (`test.js:592-610`; the ledger's "two fallbacks at once").
#[tokio::test(start_paused = true)]
async fn with_no_majority_the_first_in_line_falls_back_and_wins_the_fork() {
    let net = MemoryNetwork::new();
    let (h, mut a, mut b, code) = three(&net, HOST_ONLY).await;
    let (ak, bk) = (key(2, &code), key(3, &code));
    sleep(Duration::from_secs(4)).await;
    net.partition(ak.as_bytes(), bk.as_bytes());
    let gone = Instant::now();
    drop(h);
    let took = a.hosted_by(ak).await - gone;
    assert!(
        took >= HOSTLESS && took < HOSTLESS + Duration::from_secs(3),
        "fell back after {took:?}"
    );
    b.hosted_by(bk).await;
    net.heal(ak.as_bytes(), bk.as_bytes());
    b.hosted_by(ak).await;
    sleep(Duration::from_secs(5)).await;
    a.drain().await;
    host_still(&mut a, ak);
}

/// Three claims relayed by another member (so each is answered with a `Here` entry, not the claimant dropped) get the
/// claimant removed (`index.js:775-785`; 7.3 "three claims → removal").
#[tokio::test(start_paused = true)]
async fn three_claims_get_the_claimant_removed() {
    let net = MemoryNetwork::new();
    let (mut h, code, _) = create(&net, 1, "Hana", HOST_ONLY).await;
    let hk = key(1, &code);
    let (c, _c_links, _, _) = raw_member(&net, 100, &code, &mut h, &mut []).await;
    sleep(Duration::from_secs(1)).await;
    let (_s, mut s_links, _, mut chain) = raw_member(&net, 101, &code, &mut h, &mut []).await;
    let to_host = &mut s_links[0];
    for round in 0..3 {
        send(to_host, &Wire::Chain(fallback(&chain, &c.key))).await;
        if round == 2 {
            break;
        }
        // Answered with `Here` (one per `HERE_INTERVAL`); the next claim is made on top of it.
        chain = until(to_host, |w| match w {
            Wire::Chain(ch) if ch.len() > chain.len() && matches!(ch.last().map(|e| &e.op), Some(Op::Here)) => Some(ch),
            _ => None,
        })
        .await;
        assert_eq!(Chain::replay(chain.clone()).unwrap().state().host, hk);
        sleep(HERE_INTERVAL).await;
    }
    assert!(h.error().await.contains(KEPT_CLAIMING));
    h.listing(c.public(), false).await;
}

/// Rollback (`test.js:634-690`): cut off from the host with a rogue, A takes the rogue's fallback once it has been
/// without the host for `HOSTLESS_ACCEPT`, then its kick of C and re-key, and moves to the rogue's secret. When the
/// host comes back (still with C, so not alone), it answers the takeover with `Here`, which beats the fallback: A
/// takes the host's chain and moves back to the room's secret.
#[tokio::test(start_paused = true)]
async fn a_member_that_followed_a_losing_takeover_moves_back() {
    let net = MemoryNetwork::new();
    let (mut h, code, _) = create(&net, 1, "Hana", HOST_ONLY).await;
    let mut a = join(&net, 2, "A", code.as_str());
    admit(&mut h, &mut a).await;
    sleep(Duration::from_secs(1)).await;
    let mut c = join(&net, 4, "C", code.as_str());
    admit(&mut h, &mut c).await;
    let (hk, ak, ck) = (key(1, &code), key(2, &code), key(4, &code));
    sleep(Duration::from_secs(1)).await;
    let (r, mut links, _, chain) = raw_member(&net, 100, &code, &mut h, &mut [(&mut a, ak)]).await;
    let rk = r.public();
    sleep(Duration::from_secs(4)).await;
    for x in [hk, ck] {
        for y in [ak, rk] {
            net.partition(x.as_bytes(), y.as_bytes());
        }
    }
    sleep(HOSTLESS_ACCEPT + Duration::from_secs(1)).await;
    let taken = Chain::replay(fallback(&chain, &r.key)).unwrap();
    let kicked = taken.append(&r.key, Op::Kick(ck)).unwrap();
    let at = u16::try_from(kicked.entries().len() - 1).unwrap();
    let rekey = Rekey::sign(&r.key, &kicked.state().room, at, Secret32::new([9; 32]));
    let to_a = &mut links[1];
    drain(to_a).await;
    send(to_a, &Wire::Chain(kicked.entries().to_vec())).await;
    send(to_a, &Wire::Rekey(rekey)).await;
    a.hosted_by(rk).await;
    for x in [hk, ck] {
        for y in [ak, rk] {
            net.heal(x.as_bytes(), y.as_bytes());
        }
    }
    a.hosted_by(hk).await;
    let last = a.log.iter().rev().find(|e| e.starts_with("Room")).unwrap();
    assert!(last.contains(&format!("{ck:?}")), "C's kick wasn't rolled back: {last}");
    h.send(RoomCommand::Chat("back on the room's secret".to_owned()));
    let (_, text) = a.chat().await;
    assert_eq!(text, "back on the room's secret");
}

// ── Playback, network side (PLAN.md 3.10, 7.1 "playback", test.js:692-795) ────────────────────────────────────────

const ANYONE_MEDIA: RoomOptions = RoomOptions {
    invite: InvitePolicy::HostOnly,
    media: MediaPolicy::Anyone,
};

fn state(playing: bool, position_s: u64) -> MediaState {
    MediaState {
        playing,
        position_us: position_s * 1_000_000,
        rate_permille: 1000,
        file: None,
        waiting: vec![],
        casting: vec![],
    }
}

fn unix_now() -> i64 {
    i64::try_from(
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_millis(),
    )
    .unwrap()
}

impl Member {
    async fn media(&mut self) -> (MediaState, i64) {
        self.next(|e| match e {
            RoomEvent::Media { state, at_ms } => Ok((state, at_ms)),
            e => Err(e),
        })
        .await
    }

    fn saw_media(&self) -> bool {
        self.log.iter().any(|e| e.starts_with("Media"))
    }
}

/// The host's state reaches a member placed on the member's clock (within the link's round trip here); a late joiner
/// gets the host's last state on its first ready, not at the next state; ready states reach the host
/// (`test.js:703-740`).
#[tokio::test(start_paused = true)]
async fn the_hosts_state_reaches_members_and_a_late_joiner_at_once() {
    let net = MemoryNetwork::new();
    let (mut h, code, _) = create(&net, 1, "Hana", HOST_ONLY).await;
    let mut a = join(&net, 2, "A", code.as_str());
    admit(&mut h, &mut a).await;
    let ak = key(2, &code);
    // A clock sample first (a ping goes out on admission).
    sleep(Duration::from_secs(3)).await;
    h.send(RoomCommand::Media(state(true, 42)));
    let (got, at) = a.media().await;
    assert_eq!(got, state(true, 42));
    assert!((at - unix_now()).abs() < 1_000, "placed {} ms off", at - unix_now());
    a.send(RoomCommand::Ready {
        state: ReadyState::Buffering,
        casting: false,
    });
    // Its "no file" from admission first, then this.
    h.next(|e| match e {
        RoomEvent::Ready {
            key,
            state: ReadyState::Buffering,
            ..
        } if key == ak => Ok(()),
        e => Err(e),
    })
    .await;
    sleep(Duration::from_secs(1)).await;
    let mut b = join(&net, 3, "B", code.as_str());
    admit(&mut h, &mut b).await;
    sleep(Duration::from_millis(500)).await;
    b.send(RoomCommand::Ready {
        state: ReadyState::Ready,
        casting: false,
    });
    let (late, _) = b.media().await;
    assert_eq!(late, state(true, 42), "the host's last state, on B's first ready");
}

/// In a host-only room a member can't send a state or ask the host to change playback; a state from anyone but the
/// host is dropped, and so is a control request to the host of a host-only room (`test.js:692-702`).
#[tokio::test(start_paused = true)]
async fn only_the_host_sends_the_state() {
    let net = MemoryNetwork::new();
    let (mut h, code, _) = create(&net, 1, "Hana", HOST_ONLY).await;
    let mut a = join(&net, 2, "A", code.as_str());
    admit(&mut h, &mut a).await;
    let ak = key(2, &code);
    a.send(RoomCommand::Media(state(true, 1)));
    assert_eq!(a.error().await, ONLY_HOST_MEDIA);
    a.send(RoomCommand::Control(Control::Pause));
    assert_eq!(a.error().await, ONLY_HOST_PLAYBACK);
    sleep(Duration::from_secs(1)).await;
    let (_r, mut links, _, _) = raw_member(&net, 100, &code, &mut h, &mut [(&mut a, ak)]).await;
    sleep(Duration::from_secs(3)).await;
    let now = unix_now();
    // From a member that isn't the host: dropped.
    send(
        &mut links[1],
        &Wire::Media {
            state: state(true, 7),
            at: now,
        },
    )
    .await;
    // A control request in a host-only room: dropped by the host.
    send(&mut links[0], &Wire::Control(Control::Play)).await;
    sleep(Duration::from_secs(2)).await;
    a.drain().await;
    h.drain().await;
    assert!(!a.saw_media(), "a member took a state from another member");
    assert!(
        !h.log.iter().any(|e| e.starts_with("Control")),
        "the host took a control in a host-only room"
    );
    // The host's own state still arrives.
    h.send(RoomCommand::Media(state(false, 3)));
    let (got, _) = a.media().await;
    assert_eq!(got, state(false, 3));
}

/// A media-Anyone room: a member's requests reach the host; with the host gone they're refused with a message
/// (`test.js:752-795`).
#[tokio::test(start_paused = true)]
async fn members_of_a_media_anyone_room_ask_the_host() {
    let net = MemoryNetwork::new();
    let (mut h, code, _) = create(&net, 1, "Hana", ANYONE_MEDIA).await;
    let mut a = join(&net, 2, "A", code.as_str());
    admit(&mut h, &mut a).await;
    let (hk, ak) = (key(1, &code), key(2, &code));
    a.send(RoomCommand::Control(Control::Seek {
        position_us: 90_000_000,
    }));
    let (from, control) = h
        .next(|e| match e {
            RoomEvent::Control { from, control } => Ok((from, control)),
            e => Err(e),
        })
        .await;
    assert_eq!(
        (from, control),
        (
            ak,
            Control::Seek {
                position_us: 90_000_000
            }
        )
    );
    net.partition(hk.as_bytes(), ak.as_bytes());
    assert_eq!(a.left().await, hk);
    a.send(RoomCommand::Control(Control::Play));
    assert_eq!(a.error().await, HOST_AWAY);
}

// ── Sharing titles (PLAN.md 3.11) ───────────────────────────────────────────────────────────────────────────

fn offer(n: u8) -> Share {
    use cv_core::ids::{Fingerprint, InfoHash, MediaKind, TmdbId};
    Share {
        title: TitleLink {
            kind: MediaKind::Movie,
            tmdb: TmdbId::new(603).unwrap(),
            episode: None,
            fingerprint: Fingerprint([n; 32]),
        },
        info_hash: InfoHash([n; 20]),
        size: 1000,
        name: format!("Film {n}.mkv"),
        title_text: "Film".to_owned(),
        year: Some(1999),
    }
}

/// The host's offer reaches a member; in a host-only room a member may not offer (`index.js:1172`), and an offer
/// a modified app sends anyway is dropped (`index.js:397`).
#[tokio::test(start_paused = true)]
async fn the_hosts_offer_reaches_members_and_a_members_is_refused_in_a_host_only_room() {
    let net = MemoryNetwork::new();
    let (mut h, code, _) = create(&net, 1, "Hana", HOST_ONLY).await;
    let mut a = join(&net, 2, "A", code.as_str());
    admit(&mut h, &mut a).await;
    let (hk, ak) = (key(1, &code), key(2, &code));
    h.send(RoomCommand::Share(offer(1)));
    let (from, got) = a
        .next(|e| match e {
            RoomEvent::Share { from, share, .. } => Ok((from, share)),
            e => Err(e),
        })
        .await;
    assert_eq!((from, got), (hk, offer(1)));
    a.send(RoomCommand::Share(offer(2)));
    assert_eq!(a.error().await, ONLY_HOST_SHARE);
    sleep(Duration::from_secs(1)).await;
    let (_r, mut links, _, _) = raw_member(&net, 100, &code, &mut h, &mut [(&mut a, ak)]).await;
    sleep(Duration::from_secs(3)).await;
    send(&mut links[0], &Wire::Share(offer(3))).await;
    sleep(Duration::from_secs(2)).await;
    h.drain().await;
    assert_eq!(
        h.count("Share"),
        0,
        "the host took a member's offer in a host-only room: {:#?}",
        h.log
    );
}

/// Where anyone controls playback, anyone may offer, at most five per five seconds (`index.js:83`).
#[tokio::test(start_paused = true)]
async fn anyone_may_offer_where_anyone_controls_playback_five_per_window() {
    let net = MemoryNetwork::new();
    let (mut h, code, _) = create(&net, 1, "Hana", ANYONE_MEDIA).await;
    let mut a = join(&net, 2, "A", code.as_str());
    admit(&mut h, &mut a).await;
    h.drain().await;
    for i in 0..7 {
        a.send(RoomCommand::Share(offer(i)));
    }
    sleep(Duration::from_secs(1)).await;
    h.drain().await;
    assert_eq!(h.count("Share"), 5, "{:#?}", h.log);
}
