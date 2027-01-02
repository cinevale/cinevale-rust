//! One link's place in the room protocol (watch-party PLAN.md section 3.6): which state it is in, what it may send
//! there, when it times out and how many bytes it may send before proving anything. Pure: the room actor
//! ([`crate::engine`]) owns one [`LinkState`] per link, passes the time in and acts on the answers.
//!
//! ```text
//! Unproven ── 2 s without a first message (10 s for a link a join upgraded) ──► closed
//!    ├─ Hello proving the secret ──► Member
//!    ├─ Hello from a listed member proving another secret ──► CatchUp both ways, 10 s to prove the secret they end on
//!    ├─ Invite proving the code: listed ──► Member, else Requesting ── 60 s / answered ──► Member | closed
//!    └─ anything else ──► closed
//! Asking (guest) ── 70 s ──► closed; first message must be a Hello proving the code; Admit, Denied
//! Member ── Bye, link lost, misbehaviour ──► closed
//! ```

use std::time::Duration;

use cv_room_protocol::limits::MAX_MESSAGE;
use cv_room_protocol::wire::Wire;
use tokio::time::Instant;

/// How long a new link may stay silent before its first message (`index.js:58`).
pub const FIRST_MESSAGE_TIMEOUT: Duration = Duration::from_secs(2);
/// How long a link a join upgraded has to prove the secret (`index.js:57`).
pub const AUTH_TIMEOUT: Duration = Duration::from_secs(10);
/// How long a join request waits for someone to answer (`index.js:59`).
pub const APPROVAL_TIMEOUT: Duration = Duration::from_secs(60);
/// How long a guest keeps one link asking (`index.js:356`: approval plus auth).
pub const ASKING_TIMEOUT: Duration = Duration::from_secs(70);
/// What a link may send in all before it's a member (`index.js:66`, raised so a full chain fits).
pub const UNPROVEN_BYTES: usize = MAX_MESSAGE + 64 * 1024;
/// The window every per-kind rate counts in (`index.js:80`).
pub const RATE_WINDOW: Duration = Duration::from_secs(5);
/// Chat messages one member may send per window (`index.js:79`); also chains, each costing signature checks
/// (`index.js:428`).
pub const CHAT_BURST: u32 = 20;
/// Re-keys one member may send per window (`index.js:434`).
pub const REKEY_BURST: u32 = 5;
/// Invite codes one member may send per window (`index.js:435`).
pub const CODE_BURST: u32 = 5;
/// Rosters one member may send per window, each a signature check (`index.js:436`).
pub const ROSTER_BURST: u32 = 10;
/// Requests for votes one member may send per window (`index.js:437`).
pub const ELECT_BURST: u32 = 5;
/// Votes one member may send per window (`index.js:438`).
pub const VOTE_BURST: u32 = 5;
/// Playback states the host may send per window: one per change, plus one every ~2 s (`index.js:81`).
pub const MEDIA_BURST: u32 = 20;
/// Control requests, and ready changes, one member may send per window (`index.js:82`).
pub const CONTROL_BURST: u32 = 10;
/// Clock pings one member may send per window: one per `PING_INTERVAL`, with room for jitter (`index.js:401`).
pub const PING_BURST: u32 = 7;
/// Titles one member may offer per window (`index.js:83`).
pub const SHARE_BURST: u32 = 5;

/// Where a link stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum State {
    /// Member side: hasn't proved anything yet.
    Unproven,
    /// Member side: a guest that proved the code, waiting for someone to answer its request.
    Requesting,
    /// Guest side: a member we asked to let us in.
    Asking,
    /// Proved the room secret: a room member.
    Member,
}

/// Message kinds with their own rate.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Rated {
    /// Chat.
    Chat,
    /// A chain.
    Chain,
    /// A re-key.
    Rekey,
    /// An invite code.
    Code,
    /// A roster.
    Roster,
    /// A request for votes.
    Elect,
    /// A vote.
    Vote,
    /// The host's playback state.
    Media,
    /// A control request.
    Control,
    /// A ready state.
    Ready,
    /// A clock ping.
    Ping,
    /// A title offered.
    Share,
}

#[derive(Debug, Clone, Copy)]
struct Rate {
    since: Option<Instant>,
    count: u32,
}

/// One link's state, timer and byte budget.
#[derive(Debug, Clone)]
pub struct LinkState {
    state: State,
    deadline: Option<Instant>,
    bytes: usize,
    rates: [Rate; 12],
}

impl LinkState {
    fn new(state: State, deadline: Option<Instant>) -> Self {
        Self {
            state,
            deadline,
            bytes: 0,
            rates: [Rate { since: None, count: 0 }; 12],
        }
    }

    /// A new link on the member side: [`FIRST_MESSAGE_TIMEOUT`] to say something valid.
    #[must_use]
    pub fn unproven(now: Instant) -> Self {
        Self::new(State::Unproven, Some(now + FIRST_MESSAGE_TIMEOUT))
    }

    /// A link the guest asked on, now waiting for the member's proof of the secret: [`AUTH_TIMEOUT`].
    pub fn upgrade(&mut self, now: Instant) {
        self.state = State::Unproven;
        self.deadline = Some(now + AUTH_TIMEOUT);
    }

    /// A new link on the guest side.
    #[must_use]
    pub fn asking(now: Instant) -> Self {
        Self::new(State::Asking, Some(now + ASKING_TIMEOUT))
    }

    /// The guest's request is shown: [`APPROVAL_TIMEOUT`] for an answer.
    pub fn request(&mut self, now: Instant) {
        self.state = State::Requesting;
        self.deadline = Some(now + APPROVAL_TIMEOUT);
    }

    /// The link proved the secret: no timer, no byte budget.
    pub fn admit(&mut self) {
        self.state = State::Member;
        self.deadline = None;
    }

    /// The state.
    #[must_use]
    pub fn state(&self) -> State {
        self.state
    }

    /// When the link is closed unless it moves on.
    #[must_use]
    pub fn deadline(&self) -> Option<Instant> {
        self.deadline
    }

    /// Counts a message of `len` bytes against the budget; `false` once a link that isn't a member went over it.
    pub fn charge(&mut self, len: usize) -> bool {
        if self.state == State::Member {
            return true;
        }
        self.bytes = self.bytes.saturating_add(len);
        self.bytes <= UNPROVEN_BYTES
    }

    /// Whether `msg` may arrive in this state; anything else closes the link. A member's first messages arriving
    /// late (an answer that lost a race, a proof on a link that was already let in) are let through to be ignored.
    #[must_use]
    pub fn accepts(&self, msg: &Wire) -> bool {
        let first = matches!(
            msg,
            Wire::Hello(_) | Wire::Invite { .. } | Wire::Admit { .. } | Wire::Denied
        );
        match self.state {
            // A listed member on another secret answers our proof with its chain (`index.js:483-496`).
            State::Unproven => first || matches!(msg, Wire::CatchUp { .. }),
            State::Requesting => matches!(msg, Wire::Hello(_)),
            // The member that let us in sends the host's roster, a clock ping, its ready state and (the host) its
            // playback state at once; they're dropped until our join settles, as the C++ guest did (`index.js:418`).
            State::Asking => matches!(
                msg,
                Wire::Hello(_)
                    | Wire::Admit { .. }
                    | Wire::Denied
                    | Wire::Roster(_)
                    | Wire::Ping { .. }
                    | Wire::Ready { .. }
                    | Wire::Media { .. }
            ),
            State::Member => true,
        }
    }

    /// Whether one more message of `kind` fits in its window: at most `burst` per [`RATE_WINDOW`]. The rest are
    /// dropped, so a flood can't swamp the room.
    pub fn allow(&mut self, kind: Rated, burst: u32, now: Instant) -> bool {
        let r = &mut self.rates[kind as usize];
        if r.since.is_none_or(|s| now.duration_since(s) > RATE_WINDOW) {
            *r = Rate {
                since: Some(now),
                count: 0,
            };
        }
        r.count += 1;
        r.count <= burst
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, reason = "tests")]
mod tests {
    use cv_room_protocol::keys::Secret32;

    use super::*;

    fn hello() -> Wire {
        Wire::Hello(cv_room_protocol::wire::Hello {
            auth: [0; 32],
            knock: None,
            name: String::new(),
            chain: None,
            ticket: None,
        })
    }

    fn admit() -> Wire {
        Wire::Admit {
            secret: Secret32::new([0; 32]),
            chain: vec![],
            ticket: None,
        }
    }

    #[test]
    fn timers_per_state() {
        let t = Instant::now();
        let mut l = LinkState::unproven(t);
        assert_eq!(l.deadline(), Some(t + Duration::from_secs(2)));
        l.request(t + Duration::from_secs(1));
        assert_eq!(l.state(), State::Requesting);
        assert_eq!(l.deadline(), Some(t + Duration::from_secs(61)));
        l.admit();
        assert_eq!(l.deadline(), None);
        let mut a = LinkState::asking(t);
        assert_eq!(a.deadline(), Some(t + Duration::from_secs(70)));
        a.upgrade(t + Duration::from_secs(5));
        assert_eq!(
            (a.state(), a.deadline()),
            (State::Unproven, Some(t + Duration::from_secs(15)))
        );
    }

    #[test]
    fn what_each_state_accepts() {
        let t = Instant::now();
        let invite = Wire::Invite {
            knock: [0; 32],
            name: String::new(),
        };
        let chat = Wire::Chat("hi".to_owned());
        // The host's playback state reaches a guest it just let in, before the guest's join settles.
        let media = Wire::Media {
            state: cv_room_protocol::media::MediaState {
                playing: true,
                position_us: 0,
                rate_permille: 1000,
                file: None,
                waiting: vec![],
                casting: vec![],
            },
            at: 0,
        };
        let catch_up = Wire::CatchUp {
            chain: vec![],
            rekey: None,
        };
        let unproven = LinkState::unproven(t);
        for (m, ok) in [
            (&hello(), true),
            (&invite, true),
            (&admit(), true),
            (&Wire::Denied, true),
            (&catch_up, true),
            (&chat, false),
        ] {
            assert_eq!(unproven.accepts(m), ok, "unproven {m:?}");
        }
        let mut requesting = LinkState::unproven(t);
        requesting.request(t);
        for (m, ok) in [
            (&hello(), true),
            (&invite, false),
            (&admit(), false),
            (&Wire::Denied, false),
            (&catch_up, false),
            (&chat, false),
        ] {
            assert_eq!(requesting.accepts(m), ok, "requesting {m:?}");
        }
        let asking = LinkState::asking(t);
        for (m, ok) in [
            (&hello(), true),
            (&invite, false),
            (&admit(), true),
            (&Wire::Denied, true),
            (&media, true),
            (&chat, false),
        ] {
            assert_eq!(asking.accepts(m), ok, "asking {m:?}");
        }
        let mut member = LinkState::unproven(t);
        member.admit();
        for m in [&hello(), &invite, &chat, &Wire::Bye] {
            assert!(member.accepts(m), "member {m:?}");
        }
    }

    #[test]
    fn byte_budget_until_member() {
        let mut l = LinkState::unproven(Instant::now());
        assert!(l.charge(UNPROVEN_BYTES - 1));
        assert!(l.charge(1));
        assert!(!l.charge(1));
        let mut m = LinkState::unproven(Instant::now());
        m.admit();
        assert!(m.charge(UNPROVEN_BYTES) && m.charge(UNPROVEN_BYTES));
    }

    #[test]
    fn rates_per_kind_and_window() {
        let t = Instant::now();
        let mut l = LinkState::unproven(t);
        assert!((0..CHAT_BURST).all(|_| l.allow(Rated::Chat, CHAT_BURST, t)));
        assert!(!l.allow(Rated::Chat, CHAT_BURST, t + RATE_WINDOW));
        assert!(l.allow(Rated::Chain, CHAT_BURST, t), "kinds count apart");
        assert!(l.allow(Rated::Chat, CHAT_BURST, t + RATE_WINDOW + Duration::from_millis(1)));
    }
}
