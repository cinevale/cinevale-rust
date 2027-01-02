//! The room actor (watch-party PLAN.md sections 3.7 and 3.13): one task per room that owns the transport, every link
//! and all room state, so nothing is shared and nothing is locked. The app talks to it through a [`Room`]: commands
//! in ([`RoomCommand`]), events out ([`RoomEvent`]).
//!
//! What it does so far: create a room, join one by its invite code (the knock both ways, shared approval, tickets,
//! the two-rooms check), the limits on strangers and requests, chat, leaving, and the host's controls (section 3.8):
//! kicks with their re-keys, catching up a member that missed one, moving back when a followed kick loses, new invite
//! codes, closing invitations and ending the room; and succession (section 3.9): the host's rosters, elections when
//! the host is gone, the fallback when too few are left, handing over, and takeovers judged against who is linked
//! right now; and playback's network side (section 3.10): clock pings and each link's offset, the host's playback
//! states (placed on our clock), members' control requests and ready states. The sync controller ([`crate::sync`])
//! acts on them.
//!
//! Owner: [`Room`] owns the actor's task and aborts it when dropped; the actor owns the transport and, in two
//! [`JoinSet`]s, every link's reader and writer task, so dropping the actor stops all of them. Time is tokio's
//! monotonic clock (tests pause it). A crash leaves nothing behind: rooms live in memory only.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::fmt::Write as _;
use std::future::Future;
use std::net::IpAddr;
use std::sync::{Arc, PoisonError, RwLock};
use std::time::Duration;

use cv_room_protocol::code::InviteCode;
use cv_room_protocol::codec::{from_bytes, to_bytes};
use cv_room_protocol::keys::{ProofKind, Secret32, check_link_proof, link_proof, room_signing_key, room_topic};
use cv_room_protocol::ledger::{
    Chain, Choice, Entry, InvitePolicy, Invites, LedgerError, MediaPolicy, MemberKey, Op, RoomId, RoomOptions,
    RoomState, TakeoverProof, choose,
};
use cv_room_protocol::limits::{MAX_BROUGHT, MAX_CHAT, MAX_MEMBERS, MAX_NAME, MAX_NAME_SHOWN};
use cv_room_protocol::media::{Control, MediaState, ReadyState, Share};
use cv_room_protocol::roster::{Ballot, Rekey, Roster, Ticket, Vote};
use cv_room_protocol::takeover::{PresenceView, TakeoverVerdict, election_due, judge_takeover, may_vote, takes_roster};
use cv_room_protocol::text;
use cv_room_protocol::wire::{Elect, Hello, Wire};
use ed25519_dalek::SigningKey;
use tokio::sync::{mpsc, watch};
use tokio::task::{AbortHandle, JoinHandle, JoinSet};
use tokio::time::{Instant, sleep_until, timeout};
use zeroize::Zeroize;

use crate::link::{
    CHAT_BURST, CODE_BURST, CONTROL_BURST, ELECT_BURST, LinkState, MEDIA_BURST, PING_BURST, REKEY_BURST, ROSTER_BURST,
    Rated, SHARE_BURST, State, VOTE_BURST,
};
use crate::transport::{KeyFirewall, Link, LinkInfo, LinkReceiver, LinkSender, Transport, TransportError};

/// A guest waits this long to find anyone in the room (`index.js:60`); it ends only once no link is asking.
pub const FIND_HOST_TIMEOUT: Duration = Duration::from_secs(60);
/// After the first secret, a guest waits this long for every member's proof (`index.js:78`).
pub const SECRET_SETTLE: Duration = Duration::from_millis(1500);
/// For the network to take our topics (`index.js:69`).
pub const ENTER_TIMEOUT: Duration = Duration::from_secs(30);
/// Leaving: for our last messages to reach peers (`index.js:62`).
pub const FLUSH_TIMEOUT: Duration = Duration::from_secs(1);
/// Leaving, in all (`index.js:61`).
pub const SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(3);
/// Open join requests at once (`index.js:63`).
pub const MAX_PENDING: usize = 8;
/// Open join requests from one address (`index.js:64`).
pub const MAX_PENDING_PER_ADDRESS: usize = 2;
/// At most one new join request this often (`index.js:65`).
pub const REQUEST_INTERVAL: Duration = Duration::from_secs(1);
/// Links that haven't proved anything (`index.js:88`).
pub const MAX_UNPROVEN: usize = 32;
/// Of those, from one address (`index.js:89`).
pub const MAX_UNPROVEN_PER_ADDRESS: usize = 4;
/// Events waiting for the app; past this, new chat is dropped (state never is).
const EVENTS: usize = 256;
/// Commands waiting for the actor (PLAN.md section 3.13).
const COMMANDS: usize = 64;
/// Messages from all links waiting for the actor: bounds what readers hold (each message up to `MAX_MESSAGE`).
const INBOX: usize = 32;
/// Messages waiting to go out on one link; a peer that falls this far behind is dropped rather than stall the room.
const OUTBOX: usize = 64;

/// The code typed isn't an invite code (`index.js:1096`).
pub const NOT_A_CODE: &str = "That isn't an invite code: paste the whole code from someone in the room";
/// Nobody was found with the code within [`FIND_HOST_TIMEOUT`].
pub const NO_ROOM: &str = "no room found for that code";
/// Everyone asked declined (`index.js:470`).
pub const DECLINED: &str = "your request to join was declined";
/// The members found closed the request without an answer.
pub const NOBODY_ANSWERED: &str = "nobody in the room answered";
/// Members proving different secrets answered (`index.js:286`).
pub const TWO_ROOMS: &str = "two different rooms answered this code, so one may be fake; ask for a new code";
/// The secret came with a chain that doesn't check out.
pub const INVALID_STATE: &str = "the room sent an invalid room state";
/// The network couldn't be reached.
pub const NETWORK: &str = "Couldn't reach the network to open the room; check your connection and try again";
/// One member declined; others may still answer (`index.js:472`).
pub const ONE_DECLINED: &str = "Someone in the room declined. Others can still let you in.";
/// Chat was dropped because the app fell behind.
pub const SKIPPED: &str = "Some messages were skipped";
/// Approving: the room has [`MAX_MEMBERS`].
pub const FULL: &str = "the room is full";
/// Approving, in a room where only the host lets people in.
pub const ONLY_HOST: &str = "only the host can let people in";
/// Approving before the host has listed us.
pub const NOT_LISTED: &str = "you're not on the member list yet; try again in a moment";
/// Approving past our share ([`MAX_BROUGHT`]).
pub const AS_MANY: &str = "you've let in as many people as you can; ask the host to let them in";
/// Answering a request that closed meanwhile.
pub const GONE: &str = "that join request is gone";
/// A member asked for a new invite code (`index.js:844`).
pub const ONLY_HOST_CODE: &str = "only the host can change the invite code";
/// A member asked to close invitations (`index.js:1144`).
pub const ONLY_HOST_INVITES: &str = "only the host can close invitations";
/// A member asked to remove someone or end the room.
pub const NOT_HOST: &str = "only the host can do that";
/// The OS gave no random bytes for a new secret or code.
pub const NO_RANDOM: &str = "the system gave no random numbers; try again";
/// Removing the host itself, or a key that isn't listed.
pub const NOT_A_MEMBER: &str = "they aren't a member of this room";
/// What the app shows while invitations are open and the code isn't known yet ([`RoomEvent::Code`]`(None)`,
/// `RoomPanel.qml:142`).
pub const GETTING_CODE: &str = "Getting the invite code…";
/// Why the room ended for us: removed by the host (`P2PBridge.cpp:347`).
pub const KICKED: &str = "You were removed from the room";
/// Why the room ended for us: the host ended it (`P2PBridge.cpp:348`).
pub const ENDED: &str = "The host ended the room";
/// Invite codes remembered by topic (`index.js:242`): only the current one matters.
const CODES_KEPT: usize = 16;
/// The host signs who is linked to it this often, and on every join and leave (`index.js:75`).
pub const ROSTER_INTERVAL: Duration = Duration::from_secs(3);
/// How often the election clock looks (`index.js:912`).
pub const ELECTION_TICK: Duration = Duration::from_secs(1);
/// The host answers a wrong takeover with a `Here` entry at most this often (`index.js:76`).
pub const HERE_INTERVAL: Duration = Duration::from_secs(30);
/// Wrong takeovers by one member before the host removes it (`index.js:77`).
pub const CLAIMS_REPORTED: usize = 3;
/// Why a member was dropped: it claimed the host role while it could see the host (`index.js:717`).
pub const CLAIMED_HOST: &str = "claimed to be host while the host was there";
/// Why the host removed a member (`index.js:783`).
pub const KEPT_CLAIMING: &str = "kept claiming to be host while the host was there";
/// Votes remembered; a flood of requests for votes can't grow the record past this.
const VOTES_KEPT: usize = 64;
/// Clock pings to every member link this often (`index.js:84`).
pub const PING_INTERVAL: Duration = Duration::from_secs(2);
/// The offset comes from the lowest round trip of the last few pings (`index.js:85`).
const PING_SAMPLES: usize = 8;
/// A round trip longer than this isn't a clock sample.
const MAX_RTT_MS: i64 = 10_000;
/// A playback state whose time is further off than this is nonsense: dropped (`index.js:67`).
const CLOCK_SKEW_MS: i64 = 24 * 60 * 60 * 1000;
/// A new link holds the host's first state this long for a clock sample (`index.js:68`).
pub const FIRST_SAMPLE_WAIT: Duration = Duration::from_secs(3);
/// Sending a playback state while not the host (`index.js:1153`).
pub const ONLY_HOST_MEDIA: &str = "only the host sends the playback state";
/// Asking the host to change playback in a room where only the host does (`index.js:1164`).
pub const ONLY_HOST_PLAYBACK: &str = "only the host controls playback in this room";
/// Sharing a title without a say over playback (`index.js:1172`).
pub const ONLY_HOST_SHARE: &str = "only the host can share in this room";
/// Asking the host while it isn't linked (`index.js:1167`).
pub const HOST_AWAY: &str = "The host isn't connected right now";

/// What the app asks of a room.
#[derive(Debug)]
pub enum RoomCommand {
    /// Answer `guest`'s join request: the first Allow lets them in; a decline is one member's answer.
    Approve {
        /// The guest's key, from [`RoomEvent::JoinRequest`].
        guest: MemberKey,
        /// Let them in.
        allow: bool,
    },
    /// Send a chat message to everyone linked to us.
    Chat(String),
    /// Host: remove this member, and everyone they brought in, for good; the room moves to a new secret.
    Kick(MemberKey),
    /// Host: a new invite code; the old one stops working and its open requests close.
    NewCode,
    /// Host: nobody new can ask to join until the next [`RoomCommand::NewCode`].
    CloseInvites,
    /// Host: end the room for everyone.
    End,
    /// Host: hand the host role to this member.
    Handover(MemberKey),
    /// Host: our playback state, to every member linked to us; kept for members who arrive between states.
    Media(MediaState),
    /// A member of a media-Anyone room: ask the host to change playback; its next state brings it back.
    Control(Control),
    /// Whether our player can play, and whether it plays on a TV; sent to every member.
    Ready {
        /// Ready, buffering or no file.
        state: ReadyState,
        /// On a TV.
        casting: bool,
    },
    /// Offer a title to every member linked to us: whoever may control playback (`index.js:124`, `:1170-1176`).
    Share(Share),
    /// Leave: say goodbye, flush, close. [`Room::leave`] sends it and waits.
    Leave,
}

/// What a room tells the app. Names and chat are cleaned ([`text::clean`]) before they get here.
#[derive(Debug)]
pub enum RoomEvent {
    /// The room is open; share `code`. `topic` is the room topic (DHT nodes see it; not a secret).
    Created {
        /// The invite code.
        code: InviteCode,
        /// The room topic.
        topic: [u8; 32],
    },
    /// We're in: `code` is the normalised form of what was typed.
    Joined {
        /// The invite code.
        code: InviteCode,
        /// The room topic.
        topic: [u8; 32],
    },
    /// The room's signed state changed (and once at the start).
    Room {
        /// Our key in this room.
        me: MemberKey,
        /// The host's.
        host: MemberKey,
        /// The room's options.
        options: RoomOptions,
        /// Members in join order.
        members: Vec<MemberKey>,
        /// Whether invitations are open.
        open: bool,
    },
    /// Someone asks to be let in; answer with [`RoomCommand::Approve`]. Not shown to members of a host-only room.
    JoinRequest {
        /// Their key.
        guest: MemberKey,
        /// The name they typed.
        name: String,
    },
    /// That request closed: answered here or elsewhere, or the guest gave up.
    JoinClosed {
        /// Their key.
        guest: MemberKey,
    },
    /// A member linked to us.
    Peer {
        /// Their key.
        key: MemberKey,
        /// Their name, from their first message.
        name: String,
    },
    /// A member's link to us ended.
    PeerLeft {
        /// Their key.
        key: MemberKey,
        /// Their name.
        name: String,
    },
    /// A chat message. The name comes from the sender's link, never the message.
    Chat {
        /// The sender.
        from: MemberKey,
        /// The sender's name.
        name: String,
        /// The text.
        text: String,
    },
    /// The invite code to show from now on. `None`: none yet while invitations are open (show [`GETTING_CODE`]; a
    /// member hears a new code after the state that names it), or invitations are closed (`Room { open: false }`).
    Code(Option<InviteCode>),
    /// The room ended for us ([`KICKED`] or [`ENDED`]); the room is gone.
    Closed(String),
    /// Something to show while we go on (a guest: one member declined).
    Notice(String),
    /// The host's playback state, at `at_ms`: Unix ms on our own clock (the host's time, moved by the link's offset).
    Media {
        /// The state.
        state: MediaState,
        /// When it was the host's state, on our clock.
        at_ms: i64,
    },
    /// Host of a media-Anyone room: a member asks to change playback.
    Control {
        /// Who asks.
        from: MemberKey,
        /// What.
        control: Control,
    },
    /// A member's player is ready, buffering or has no file.
    Ready {
        /// Whose.
        key: MemberKey,
        /// Its state.
        state: ReadyState,
        /// On a TV.
        casting: bool,
    },
    /// A member offered a title (checked: decoded, whoever may control playback, at most [`SHARE_BURST`] per window).
    Share {
        /// Who offered it.
        from: MemberKey,
        /// Their name.
        name: String,
        /// The title and file.
        share: Share,
    },
    /// A command was refused, or a peer misbehaved; the room goes on.
    Error(String),
    /// Creating or joining failed and the room is gone; show the reason.
    Failed(String),
}

/// Why a room couldn't be asked something.
#[derive(Debug, thiserror::Error)]
pub enum RoomError {
    /// Joining with text that isn't an invite code; nothing touched the network.
    #[error("{NOT_A_CODE}")]
    NotACode,
    /// The OS gave no random bytes.
    #[error("no random numbers: {0}")]
    Random(String),
    /// The actor is behind on commands.
    #[error("The room is busy; try again")]
    Busy,
    /// The room is gone.
    #[error("not in a room")]
    Gone,
}

/// One room: the actor's task, its command queue and its events. Dropping it stops the room at once; [`Room::leave`]
/// says goodbye first.
pub struct Room {
    commands: mpsc::Sender<RoomCommand>,
    events: mpsc::Receiver<RoomEvent>,
    task: JoinHandle<()>,
    /// Set once the room's task has ended on its own (after a leave: its goodbye sent and flushed).
    finished: watch::Receiver<bool>,
}

impl Drop for Room {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl Room {
    /// Creates a room with `options`: a new invite code, our key in the room from `identity` and that code, and a
    /// transport from `spawn` with that key and our key firewall. The first events are [`RoomEvent::Room`] and
    /// [`RoomEvent::Created`], or [`RoomEvent::Failed`]. Call inside a tokio runtime.
    ///
    /// # Errors
    /// [`RoomError::Random`] without random bytes.
    pub fn create<T, S, F>(spawn: S, identity: &Secret32, name: &str, options: RoomOptions) -> Result<Self, RoomError>
    where
        T: Transport,
        S: FnOnce(SigningKey, KeyFirewall) -> F + Send + 'static,
        F: Future<Output = Result<T, TransportError>> + Send,
    {
        let random = |buf: &mut [u8]| getrandom::fill(buf).map_err(|e| RoomError::Random(e.to_string()));
        let (mut code, mut room, mut secret) = ([0; 16], [0; 32], [0; 32]);
        random(&mut code)?;
        random(&mut room)?;
        random(&mut secret)?;
        let start = Start::Create {
            room: RoomId(room),
            options,
            secret: Secret32::new(secret),
        };
        secret.zeroize();
        Ok(Self::start(spawn, identity, name, InviteCode::generate(code), start))
    }

    /// Joins the room behind `code` (typed loosely: any case, dashes or not, spaces). Events follow:
    /// [`RoomEvent::Notice`] while waiting, then [`RoomEvent::Joined`] or [`RoomEvent::Failed`].
    ///
    /// # Errors
    /// [`RoomError::NotACode`] before touching the network.
    pub fn join<T, S, F>(spawn: S, identity: &Secret32, name: &str, code: &str) -> Result<Self, RoomError>
    where
        T: Transport,
        S: FnOnce(SigningKey, KeyFirewall) -> F + Send + 'static,
        F: Future<Output = Result<T, TransportError>> + Send,
    {
        let code = InviteCode::normalize(code).ok_or(RoomError::NotACode)?;
        Ok(Self::start(spawn, identity, name, code, Start::Join))
    }

    fn start<T, S, F>(spawn: S, identity: &Secret32, name: &str, code: InviteCode, start: Start) -> Self
    where
        T: Transport,
        S: FnOnce(SigningKey, KeyFirewall) -> F + Send + 'static,
        F: Future<Output = Result<T, TransportError>> + Send,
    {
        let key = room_signing_key(identity, &code);
        let (commands, command_rx) = mpsc::channel(COMMANDS);
        let (event_tx, events) = mpsc::channel(EVENTS);
        let name = text::clean(name, MAX_NAME);
        let (done, finished) = watch::channel(false);
        let task = tokio::spawn(async move {
            let banned: Arc<RwLock<HashSet<[u8; 32]>>> = Arc::default();
            let refused = Arc::clone(&banned);
            let firewall: KeyFirewall =
                Arc::new(move |k| refused.read().unwrap_or_else(PoisonError::into_inner).contains(k));
            let mut out = Outbox {
                events: event_tx,
                backlog: VecDeque::new(),
                skipped: false,
            };
            if let Ok(transport) = spawn(key.clone(), firewall).await {
                Actor::new(transport, key, name, code, command_rx, out, banned)
                    .run(start)
                    .await;
            } else {
                out.emit(RoomEvent::Failed(NETWORK.to_owned()));
                out.flush_all().await;
            }
            // Nobody may be waiting for it (the app only waits at quit).
            let _ = done.send(true);
        });
        Self {
            commands,
            events,
            task,
            finished,
        }
    }

    /// Becomes `true` once the room's task has ended on its own: after [`RoomCommand::Leave`], its goodbye went out
    /// (within [`SHUTDOWN_TIMEOUT`]). A room dropped before that is stopped at once and never says goodbye.
    #[must_use]
    pub fn finished(&self) -> watch::Receiver<bool> {
        self.finished.clone()
    }

    /// Queues `command`.
    ///
    /// # Errors
    /// [`RoomError::Busy`] when 64 commands are waiting, [`RoomError::Gone`] once the room has ended.
    pub fn send(&self, command: RoomCommand) -> Result<(), RoomError> {
        self.commands.try_send(command).map_err(|e| match e {
            mpsc::error::TrySendError::Full(_) => RoomError::Busy,
            mpsc::error::TrySendError::Closed(_) => RoomError::Gone,
        })
    }

    /// A handle that queues commands for this room from elsewhere (the app keeps it while a task reads the events).
    #[must_use]
    pub fn handle(&self) -> RoomHandle {
        RoomHandle(self.commands.clone())
    }

    /// The next event; `None` once the room has ended and every event was read.
    pub async fn next_event(&mut self) -> Option<RoomEvent> {
        self.events.recv().await
    }

    /// Leaves: a goodbye on every link, up to [`FLUSH_TIMEOUT`] for it to go out, then the network stops; within
    /// [`SHUTDOWN_TIMEOUT`] in all, after which the room is stopped anyway.
    pub async fn leave(mut self) {
        let bound = Instant::now() + SHUTDOWN_TIMEOUT + Duration::from_millis(500);
        // A full or closed queue: the actor is gone or stuck; the bound below stops it either way.
        let _ = tokio::time::timeout_at(bound, self.commands.send(RoomCommand::Leave)).await;
        if tokio::time::timeout_at(bound, &mut self.task).await.is_err() {
            self.task.abort();
        }
    }
}

/// Queues commands for a [`Room`] that something else owns.
#[derive(Clone)]
pub struct RoomHandle(mpsc::Sender<RoomCommand>);

impl RoomHandle {
    /// Queues `command`.
    ///
    /// # Errors
    /// As [`Room::send`].
    pub fn send(&self, command: RoomCommand) -> Result<(), RoomError> {
        self.0.try_send(command).map_err(|e| match e {
            mpsc::error::TrySendError::Full(_) => RoomError::Busy,
            mpsc::error::TrySendError::Closed(_) => RoomError::Gone,
        })
    }
}

enum Start {
    Create {
        room: RoomId,
        options: RoomOptions,
        secret: Secret32,
    },
    Join,
}

/// Events on their way to the app: a bounded channel, and behind it a queue that holds state changes whatever
/// happens and drops chat once [`EVENTS`] are waiting there too.
struct Outbox {
    events: mpsc::Sender<RoomEvent>,
    backlog: VecDeque<RoomEvent>,
    skipped: bool,
}

impl Outbox {
    fn emit(&mut self, e: RoomEvent) {
        let chat = matches!(e, RoomEvent::Chat { .. });
        if chat && self.backlog.len() >= EVENTS {
            // shortcut: drops the newest chat, not the oldest as PLAN.md 3.13 says; revisit with the dock (slice 11).
            self.skipped = true;
            return;
        }
        if chat && std::mem::take(&mut self.skipped) {
            self.backlog.push_back(RoomEvent::Notice(SKIPPED.to_owned()));
        }
        self.backlog.push_back(e);
        self.flush();
    }

    fn flush(&mut self) {
        while !self.backlog.is_empty() {
            match self.events.try_reserve() {
                Ok(permit) => {
                    if let Some(e) = self.backlog.pop_front() {
                        permit.send(e);
                    }
                }
                Err(mpsc::error::TrySendError::Full(())) => return,
                Err(mpsc::error::TrySendError::Closed(())) => {
                    self.backlog.clear();
                    return;
                }
            }
        }
    }

    async fn flush_all(&mut self) {
        while let Some(e) = self.backlog.pop_front() {
            if self.events.send(e).await.is_err() {
                return;
            }
        }
    }
}

/// From a link's tasks to the actor.
enum Inbound {
    Message(Vec<u8>),
    Closed,
}

/// The room we're in.
struct InRoom {
    secret: Secret32,
    chain: Chain,
    /// The secret we entered with, where we go back to once no kick we followed is in the chain (`index.js:151`).
    base: Secret32,
    /// The secret each kick we followed moved us to, by the kick entry's digest.
    kicks: HashMap<[u8; 32], Secret32>,
    /// The newest kick's re-key, for a member who missed it.
    rekey: Option<Rekey>,
}

impl InRoom {
    fn new(secret: Secret32, chain: Chain) -> Self {
        Self {
            base: dup(&secret),
            secret,
            chain,
            kicks: HashMap::new(),
            rekey: None,
        }
    }
}

/// Guest side, before we're in.
struct Looking {
    /// Once no link is asking, give up at this time.
    deadline: Instant,
    /// When to pick a secret ([`SECRET_SETTLE`] after the first).
    settle: Option<Instant>,
    /// Some member declined.
    declined: bool,
    /// We reached someone in the room.
    asked: bool,
}

/// A member's proof that arrived while we were still asking; checked once we hold a secret.
struct Their {
    auth: [u8; 32],
    chain: Option<Vec<Entry>>,
    ticket: Option<Ticket>,
}

/// An `Admit` a guest holds until [`SECRET_SETTLE`].
struct Offer {
    secret: Secret32,
    chain: Vec<Entry>,
    ticket: Option<Ticket>,
}

/// One link, as the actor sees it.
#[allow(clippy::struct_excessive_bools, reason = "independent flags")]
struct Peer {
    key: MemberKey,
    info: LinkInfo,
    ip: Option<IpAddr>,
    link: LinkState,
    /// From its first message that names one; never changed after.
    name: Option<String>,
    /// Dropping it lets the writer send what's queued, close the link and end.
    out: mpsc::Sender<Arc<[u8]>>,
    reader: AbortHandle,
    writer: AbortHandle,
    /// Guest side: it proved the code.
    knew: bool,
    their: Option<Their>,
    offer: Option<Offer>,
    /// Member side: the member whose ticket let it in, until the host lists it.
    via: Option<MemberKey>,
    /// A request members of a host-only room hold without showing it.
    silent: bool,
    /// The order requests came in.
    requested: u64,
    /// A listed member on another secret: how far the exchange of chains went.
    catch_up: CatchUp,
    /// It has our chain (sent at admission, or taken on it): what its key signs from now on, it signed while it
    /// could see us (`index.js:349`, `:430`).
    synced: bool,
    /// Clock: our pings not answered yet (Unix ms), the last samples as (round trip, offset), and the offset from the
    /// lowest round trip: its clock minus ours, in ms.
    pings: VecDeque<i64>,
    samples: VecDeque<(i64, i64)>,
    offset: Option<i64>,
    /// The host's state that came before the first clock sample, with the host's time (`index.js:408`).
    held: Option<(MediaState, i64)>,
    /// When it became a member's link.
    admitted_at: Option<Instant>,
    /// Host: it has had our last state (sent on its first ready, `index.js:417-426`).
    sent_media: bool,
}

/// Our own candidacy: asking for votes to take over from a host that is gone (`index.js:870`).
struct Candidacy {
    d: u16,
    attempt: u32,
    roster: Roster,
    votes: BTreeMap<MemberKey, [u8; 64]>,
    at: Instant,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CatchUp {
    None,
    /// We sent ours; its proof waits in `their`.
    Sent,
    /// It sent its own (after ours, as an honest member's comes after its Hello).
    Done,
}

impl Peer {
    fn name(&self) -> String {
        self.name.clone().unwrap_or_default()
    }

    fn proves(&self, key: &Secret32, kind: ProofKind, proof: &[u8; 32]) -> bool {
        check_link_proof(key, kind, &self.info.handshake_hash, !self.info.initiator, proof)
    }

    fn proof(&self, key: &Secret32, kind: ProofKind) -> [u8; 32] {
        link_proof(key, kind, &self.info.handshake_hash, self.info.initiator)
    }
}

struct Actor<T: Transport> {
    transport: T,
    key: SigningKey,
    me: MemberKey,
    name: String,
    code_key: Secret32,
    code_topic: [u8; 32],
    /// Ours until it goes to the app in `Created`/`Joined`.
    code: Option<InviteCode>,
    /// The invite codes we know, by topic, oldest first: members that missed one know only its topic.
    codes: Vec<([u8; 32], InviteCode)>,
    /// The invite topic we listen on.
    announced: Option<[u8; 32]>,
    /// The topic of the code the app shows.
    shown: Option<[u8; 32]>,
    room: Option<InRoom>,
    looking: Option<Looking>,
    links: HashMap<u64, Peer>,
    /// The member link we send on, per key; a key may have more (the network's duplicates).
    peers: HashMap<MemberKey, u64>,
    next_id: u64,
    requests: u64,
    last_request: Option<Instant>,
    my_ticket: Option<Ticket>,
    inbox_tx: mpsc::Sender<(u64, Inbound)>,
    inbox: mpsc::Receiver<(u64, Inbound)>,
    readers: JoinSet<()>,
    writers: JoinSet<()>,
    commands: mpsc::Receiver<RoomCommand>,
    out: Outbox,
    banned: Arc<RwLock<HashSet<[u8; 32]>>>,
    /// Topics to join (`true`) or leave, in order, once the handler that wants them returns.
    topics: Vec<([u8; 32], bool)>,
    /// Set when the room has ended (failed or left): the loop stops.
    ended: bool,
    /// Succession: the newest roster our chain's host signed (ours while we're host).
    roster: Option<Roster>,
    /// Host: the last roster sequence number we signed.
    roster_seq: u64,
    /// When we last had a link to our chain's host.
    last_saw_host: Instant,
    /// Every member link dropped and none has synced since, from when (`index.js:144`).
    alone_since: Option<Instant>,
    candidacy: Option<Candidacy>,
    /// The highest election attempt seen for the current state, ours or another candidate's.
    last_attempt: Option<u32>,
    /// Who we voted for, by (entry, attempt).
    voted_for: HashMap<(u16, u32), MemberKey>,
    /// Host: when we last answered a wrong takeover, and when the next answer is due.
    last_here: Option<Instant>,
    here_due: Option<Instant>,
    /// Host: the takeover entries each member signed while we were host, by signature (`index.js:777`).
    claims: HashMap<MemberKey, HashSet<[u8; 64]>>,
    /// The host at the last change, to see a new one.
    host_before: Option<MemberKey>,
    next_tick: Instant,
    next_roster: Instant,
    next_ping: Instant,
    /// Host: the last playback state we sent and when (Unix ms), for members who arrive between states.
    last_media: Option<(MediaState, i64)>,
    /// What we last told members about our player.
    my_ready: (ReadyState, bool),
}

impl<T: Transport> Actor<T> {
    fn new(
        transport: T,
        key: SigningKey,
        name: String,
        code: InviteCode,
        commands: mpsc::Receiver<RoomCommand>,
        out: Outbox,
        banned: Arc<RwLock<HashSet<[u8; 32]>>>,
    ) -> Self {
        let (inbox_tx, inbox) = mpsc::channel(INBOX);
        Self {
            transport,
            me: MemberKey::of(&key),
            key,
            name,
            code_key: code.key(),
            code_topic: code.topic(),
            codes: vec![(code.topic(), dup_code(&code))],
            announced: Some(code.topic()),
            shown: Some(code.topic()),
            code: Some(code),
            room: None,
            looking: None,
            links: HashMap::new(),
            peers: HashMap::new(),
            next_id: 0,
            requests: 0,
            last_request: None,
            my_ticket: None,
            inbox_tx,
            inbox,
            readers: JoinSet::new(),
            writers: JoinSet::new(),
            commands,
            out,
            banned,
            topics: Vec::new(),
            ended: false,
            roster: None,
            roster_seq: 0,
            last_saw_host: Instant::now(),
            alone_since: None,
            candidacy: None,
            last_attempt: None,
            voted_for: HashMap::new(),
            last_here: None,
            here_due: None,
            claims: HashMap::new(),
            host_before: None,
            next_tick: Instant::now() + ELECTION_TICK,
            next_roster: Instant::now() + ROSTER_INTERVAL,
            next_ping: Instant::now() + PING_INTERVAL,
            last_media: None,
            my_ready: (ReadyState::NoFile, false),
        }
    }

    async fn run(mut self, start: Start) {
        match start {
            Start::Create { room, options, secret } => {
                self.topics = vec![(room_topic(&secret), true), (self.code_topic, true)];
                self.room = Some(InRoom::new(secret, Chain::create(&self.key, room, options)));
                if self.join_topics().await {
                    self.emit_room();
                    let topic = room_topic(&self.in_room().secret);
                    if let Some(code) = self.code.take() {
                        self.out.emit(RoomEvent::Created { code, topic });
                    }
                }
            }
            Start::Join => {
                self.looking = Some(Looking {
                    deadline: Instant::now() + FIND_HOST_TIMEOUT,
                    settle: None,
                    declined: false,
                    asked: false,
                });
                self.topics = vec![(self.code_topic, true)];
                self.join_topics().await;
            }
        }
        let mut leaving = false;
        while !self.ended {
            let deadline = self.next_deadline();
            tokio::select! {
                command = self.commands.recv() => match command {
                    Some(RoomCommand::Leave) | None => { leaving = true; self.ended = true; }
                    Some(c) => self.command(c),
                },
                link = self.transport.accept() => match link {
                    Some(link) => self.on_link(link),
                    None => self.ended = true,
                },
                Some((id, inbound)) = self.inbox.recv() => match inbound {
                    Inbound::Message(m) => self.on_message(id, &m),
                    Inbound::Closed => self.close(id, false),
                },
                permit = self.out.events.clone().reserve_owned(), if !self.out.backlog.is_empty() => match permit {
                    Ok(permit) => if let Some(e) = self.out.backlog.pop_front() { permit.send(e); },
                    Err(_) => self.out.backlog.clear(),
                },
                () = sleep_until(deadline.unwrap_or_else(Instant::now)), if deadline.is_some() => self.on_timers(),
                // Finished link tasks are joined as they end, so a long room doesn't collect them.
                Some(_) = self.readers.join_next() => {}
                Some(_) = self.writers.join_next() => {}
            }
            if self.topics.is_empty() || self.join_topics().await {
                self.show_code();
            }
            self.out.flush();
        }
        self.teardown(leaving).await;
    }

    /// Joins and leaves the queued topics; `false` (and the room ends) if the network can't join one.
    async fn join_topics(&mut self) -> bool {
        for (topic, join) in std::mem::take(&mut self.topics) {
            if !join {
                // Not leaving costs only lookups on a topic nobody we want is on.
                let _ = timeout(ENTER_TIMEOUT, self.transport.leave(topic)).await;
                continue;
            }
            if !matches!(timeout(ENTER_TIMEOUT, self.transport.join(topic)).await, Ok(Ok(()))) {
                self.fail(NETWORK);
                return false;
            }
        }
        true
    }

    /// Leaving: `Bye` to everyone when we chose to leave, then up to [`FLUSH_TIMEOUT`] for every link to close at
    /// both ends (what we sent has arrived once the peer closes too), then the transport goes, within
    /// [`SHUTDOWN_TIMEOUT`].
    async fn teardown(mut self, bye: bool) {
        let start = Instant::now();
        if bye {
            let message: Arc<[u8]> = to_bytes(&Wire::Bye).into();
            for p in self.links.values() {
                // A full queue: that peer is too far behind to hear it anyway.
                let _ = p.out.try_send(Arc::clone(&message));
            }
        }
        // Dropping each link's queue lets its writer send what's left, close the link and end.
        self.links.clear();
        let flushed = async {
            while !(self.readers.is_empty() && self.writers.is_empty()) {
                tokio::select! {
                    // Readers end once the peer has closed its side; what they still read is dropped.
                    Some(_) = self.inbox.recv() => {}
                    Some(_) = self.readers.join_next() => {}
                    Some(_) = self.writers.join_next() => {}
                }
            }
        };
        // Links still open at the bound are cut below.
        let _ = timeout(FLUSH_TIMEOUT, flushed).await;
        self.readers.abort_all();
        self.writers.abort_all();
        // A transport that doesn't stop in time is dropped, which stops it.
        let _ = tokio::time::timeout_at(start + SHUTDOWN_TIMEOUT, self.transport.destroy()).await;
        self.out.flush_all().await;
    }

    fn fail(&mut self, why: &str) {
        self.out.emit(RoomEvent::Failed(why.to_owned()));
        self.looking = None;
        self.ended = true;
    }

    fn in_room(&self) -> &InRoom {
        self.room
            .as_ref()
            .unwrap_or_else(|| unreachable!("called only in a room"))
    }

    fn state(&self) -> Option<&RoomState> {
        self.room.as_ref().map(|r| r.chain.state())
    }

    fn next_deadline(&self) -> Option<Instant> {
        let looking = self.looking.as_ref().and_then(|l| {
            let find = (!self.any_in(State::Asking)).then_some(l.deadline);
            [l.settle, find].into_iter().flatten().min()
        });
        let clocks = self.room.as_ref().map(|_| {
            [
                Some(self.next_tick),
                Some(self.next_roster),
                Some(self.next_ping),
                self.here_due,
            ]
        });
        self.links
            .values()
            .filter_map(|p| p.link.deadline())
            .chain(looking)
            .chain(clocks.into_iter().flatten().flatten())
            .min()
    }

    fn any_in(&self, state: State) -> bool {
        self.links.values().any(|p| p.link.state() == state)
    }

    // ── Links ────────────────────────────────────────────────────────────────────────────────────────────────

    fn on_link(&mut self, link: Link<T>) {
        let Link { info, sender, receiver } = link;
        let Some(key) = MemberKey::new(info.remote_key) else {
            return;
        };
        let now = Instant::now();
        let ip = info.remote_addr.map(|a| a.ip());
        let state = if let Some(s) = self.state() {
            if s.banned.contains(&key) {
                return;
            }
            let unproven = self.links.values().filter(|p| p.link.state() == State::Unproven);
            let (all, here) = unproven.fold((0, 0), |(a, h), p| (a + 1, h + usize::from(p.ip == ip)));
            // Refused rather than queued: the network retries, and an honest peer proves itself at once.
            if all >= MAX_UNPROVEN || here >= MAX_UNPROVEN_PER_ADDRESS {
                return;
            }
            LinkState::unproven(now)
        } else if let Some(l) = &mut self.looking {
            l.asked = true;
            LinkState::asking(now)
        } else {
            return;
        };
        let id = self.next_id;
        self.next_id += 1;
        let (out, out_rx) = mpsc::channel(OUTBOX);
        let reader = self.readers.spawn(read(receiver, id, self.inbox_tx.clone()));
        let writer = self.writers.spawn(write(sender, out_rx));
        let peer = Peer {
            key,
            info,
            ip,
            link: state,
            name: None,
            out,
            reader,
            writer,
            knew: false,
            their: None,
            offer: None,
            via: None,
            silent: false,
            requested: 0,
            catch_up: CatchUp::None,
            synced: false,
            pings: VecDeque::new(),
            samples: VecDeque::new(),
            offset: None,
            held: None,
            admitted_at: None,
            sent_media: false,
        };
        let first = if self.room.is_some() {
            self.hello(&peer, false)
        } else {
            Wire::Invite {
                knock: peer.proof(&self.code_key, ProofKind::Knock),
                name: self.name.clone(),
            }
        };
        self.links.insert(id, peer);
        self.send(id, &first);
    }

    /// A member's first message: proof of the secret and of the code, our name; the chain only for a guest just let
    /// in (members show it to others only once they've proved the secret).
    fn hello(&self, p: &Peer, with_chain: bool) -> Wire {
        let room = self.in_room();
        Wire::Hello(Hello {
            auth: p.proof(&room.secret, ProofKind::Auth),
            knock: self.known_code().map(|c| p.proof(&c.key(), ProofKind::Knock)),
            name: self.name.clone(),
            chain: with_chain.then(|| room.chain.entries().to_vec()),
            ticket: self.my_ticket.clone(),
        })
    }

    fn send(&mut self, id: u64, msg: &Wire) {
        self.send_bytes(id, to_bytes(msg).into());
    }

    fn send_bytes(&mut self, id: u64, bytes: Arc<[u8]>) {
        if let Some(p) = self.links.get(&id)
            && p.out.try_send(bytes).is_err()
        {
            self.close(id, false);
        }
    }

    /// Ends link `id`: at once, or after what's queued for it went out (`flush`). What its going means for the
    /// room (a request closed, a member gone, nobody left to ask) happens here.
    fn close(&mut self, id: u64, flush: bool) {
        let Some(p) = self.links.remove(&id) else { return };
        p.reader.abort();
        if flush {
            // A peer that doesn't read can't hold the writer open (`index.js:796`).
            let writer = p.writer.clone();
            self.writers.spawn(async move {
                tokio::time::sleep(FLUSH_TIMEOUT).await;
                writer.abort();
            });
        } else {
            p.writer.abort();
        }
        match p.link.state() {
            State::Requesting => {
                if !p.silent && self.requesting(&p.key).is_none() {
                    self.out.emit(RoomEvent::JoinClosed { guest: p.key });
                }
            }
            State::Asking => self.check_looking(),
            State::Member if self.peers.get(&p.key) == Some(&id) => {
                // The network may hold a second link to the same peer: it carries on, unseen by the app.
                let other = self
                    .links
                    .iter()
                    .find(|(_, o)| o.key == p.key && o.link.state() == State::Member)
                    .map(|(i, _)| *i);
                if let Some(other) = other {
                    self.peers.insert(p.key, other);
                } else {
                    self.peers.remove(&p.key);
                    self.out.emit(RoomEvent::PeerLeft {
                        key: p.key,
                        name: p.name(),
                    });
                    let now = Instant::now();
                    // Nobody can reach us: a takeover from now on is fair, once it could be real (`index.js:550`).
                    if self.peers.is_empty() {
                        self.alone_since = Some(now);
                    }
                    // The election counts from here (`index.js:554`).
                    if self.state().is_some_and(|s| s.host == p.key) {
                        self.last_saw_host = now;
                    }
                    self.send_roster();
                }
            }
            State::Member | State::Unproven => {}
        }
    }

    fn on_timers(&mut self) {
        let now = Instant::now();
        let due: Vec<u64> = self
            .links
            .iter()
            .filter(|(_, p)| p.link.deadline().is_some_and(|d| d <= now))
            .map(|(id, _)| *id)
            .collect();
        for id in due {
            self.close(id, false);
        }
        if self.looking.as_ref().and_then(|l| l.settle).is_some_and(|s| s <= now) {
            self.decide_join();
        }
        self.check_looking();
        if self.room.is_none() {
            return;
        }
        if self.next_tick <= now {
            self.next_tick = now + ELECTION_TICK;
            self.election_tick();
        }
        if self.next_roster <= now {
            self.next_roster = now + ROSTER_INTERVAL;
            self.send_roster();
        }
        if self.next_ping <= now {
            self.next_ping = now + PING_INTERVAL;
            let ids: Vec<u64> = self.peers.values().copied().collect();
            for id in ids {
                self.ping(id);
            }
        }
        if self.here_due.is_some_and(|d| d <= now) {
            self.here_due = None;
            self.last_here = None;
            self.say_here();
        }
    }

    fn on_message(&mut self, id: u64, bytes: &[u8]) {
        let Some(p) = self.links.get_mut(&id) else { return };
        if !p.link.charge(bytes.len()) {
            return self.close(id, false);
        }
        let member = p.link.state() == State::Member;
        let msg = match from_bytes::<Wire>(bytes) {
            Ok(m) => m,
            // A member's message we can't read (a later version's kind) is skipped; anyone else is cut off.
            Err(_) if member => return,
            Err(_) => return self.close(id, false),
        };
        if !p.link.accepts(&msg) {
            return self.close(id, false);
        }
        if let Wire::Hello(Hello { name, .. }) | Wire::Invite { name, .. } = &msg
            && p.name.is_none()
        {
            p.name = Some(text::clean(name, MAX_NAME_SHOWN));
        }
        match p.link.state() {
            State::Member => self.on_member(id, msg),
            State::Asking => self.on_asking(id, msg),
            State::Requesting | State::Unproven => self.on_proving(id, msg),
        }
    }

    // ── Member side: strangers and guests proving themselves ───────────────────────────────────────────────

    fn on_proving(&mut self, id: u64, msg: Wire) {
        let Some(room) = &self.room else {
            return self.close(id, false);
        };
        let Some(p) = self.links.get(&id) else { return };
        match msg {
            Wire::Hello(h) => {
                if !p.proves(&room.secret, ProofKind::Auth, &h.auth) {
                    return self.catch_up(id, h.auth);
                }
                let (key, requesting) = (p.key, p.link.state() == State::Requesting);
                if requesting {
                    // Let in elsewhere: our request closes by itself.
                    let silent = p.silent;
                    if let Some(p) = self.links.get_mut(&id) {
                        p.link.admit();
                    }
                    if !silent && self.requesting(&key).is_none() {
                        self.out.emit(RoomEvent::JoinClosed { guest: key });
                    }
                }
                if self.welcome(id, h.chain, h.ticket) {
                    self.admit(id, false);
                } else {
                    self.close(id, false);
                }
            }
            Wire::Invite { knock, .. } => self.on_invite(id, &knock),
            Wire::CatchUp { chain, rekey } => self.on_catch_up(id, chain, rekey),
            // A second member answering our own request too late: harmless.
            _ => {}
        }
    }

    /// A Hello that doesn't prove our secret: from a listed member, one of us missed a kick while its link was down,
    /// so both send their chain and newest re-key, and whoever is behind moves to the right secret and proves it on
    /// this link (`index.js:482-496`). Anyone else is cut off.
    fn catch_up(&mut self, id: u64, auth: [u8; 32]) {
        let (Some(s), Some(p)) = (self.state(), self.links.get(&id)) else {
            return;
        };
        let listed = s.members.contains(&p.key) && !s.banned.contains(&p.key);
        if !listed || p.catch_up != CatchUp::None || p.link.state() != State::Unproven {
            return self.close(id, false);
        }
        let room = self.in_room();
        let msg = Wire::CatchUp {
            chain: room.chain.entries().to_vec(),
            rekey: room.rekey.as_ref().map(dup_rekey),
        };
        let Some(p) = self.links.get_mut(&id) else { return };
        p.catch_up = CatchUp::Sent;
        p.their = Some(Their {
            auth,
            chain: None,
            ticket: None,
        });
        // Time for both sides' chains and the new proof.
        p.link.upgrade(Instant::now());
        self.send(id, &msg);
    }

    fn on_catch_up(&mut self, id: u64, chain: Vec<Entry>, rekey: Option<Rekey>) {
        let (Some(s), Some(p)) = (self.state(), self.links.get(&id)) else {
            return;
        };
        let listed = s.members.contains(&p.key) && !s.banned.contains(&p.key);
        let Some(p) = self.links.get_mut(&id) else { return };
        // A second one comes when its chain changed during the exchange (it answered a takeover in ours); each costs
        // up to 256 signature checks.
        let ours_first = p.catch_up != CatchUp::None;
        if !listed || !ours_first || !p.link.allow(Rated::Chain, CHAT_BURST, Instant::now()) {
            return self.close(id, false);
        }
        p.catch_up = CatchUp::Done;
        // Nothing goes back on this link until it proves the secret: a chain behind ours is answered by our CatchUp.
        if !self.adopt(chain, None) {
            return self.close(id, false);
        }
        if let Some(r) = rekey {
            self.on_rekey(None, r);
        }
    }

    fn on_invite(&mut self, id: u64, knock: &[u8; 32]) {
        let (Some(s), Some(p)) = (self.state(), self.links.get(&id)) else {
            return;
        };
        // The knock proves the guest has the current code: not just its topic, nor an old code. A member that hasn't
        // got the current code yet can't check it, so refuses.
        let knew = self
            .known_code()
            .is_some_and(|c| p.proves(&c.key(), ProofKind::Knock, knock));
        if !knew || s.banned.contains(&p.key) {
            return self.close(id, false);
        }
        let key = p.key;
        if s.members.contains(&key) {
            // A member coming back: nobody needs to click Allow.
            return self.let_in(id);
        }
        let silent = s.opts.invite == InvitePolicy::HostOnly && s.host != self.me;
        let now = Instant::now();
        let mut pending: Vec<(u64, Option<IpAddr>, u64)> = self
            .links
            .iter()
            .filter(|(_, o)| o.link.state() == State::Requesting)
            .map(|(i, o)| (o.requested, o.ip, *i))
            .collect();
        pending.sort_unstable();
        match request_verdict(&pending, p.ip, self.last_request, now) {
            Verdict::Refuse => return self.close(id, false),
            Verdict::Evict(old) => self.close(old, false),
            Verdict::Accept => {}
        }
        let shown = !silent && self.requesting(&key).is_none();
        self.last_request = Some(now);
        self.requests += 1;
        let Some(p) = self.links.get_mut(&id) else { return };
        p.link.request(now);
        p.requested = self.requests;
        p.silent = silent;
        if shown {
            let name = p.name();
            self.out.emit(RoomEvent::JoinRequest { guest: key, name });
        }
    }

    /// The newest open request from `key`.
    fn requesting(&self, key: &MemberKey) -> Option<u64> {
        self.links
            .iter()
            .filter(|(_, p)| p.key == *key && p.link.state() == State::Requesting)
            .max_by_key(|(_, p)| p.requested)
            .map(|(id, _)| *id)
    }

    /// A link that proved the secret: take its chain if it wins, then whether its key may be here.
    fn welcome(&mut self, id: u64, chain: Option<Vec<Entry>>, ticket: Option<Ticket>) -> bool {
        if let Some(chain) = chain
            && !self.adopt(chain, Some(id))
        {
            // It proved the secret, so it's a member, not a stranger.
            self.misbehaved(id, "sent a forged room state");
            return false;
        }
        let (Some(s), Some(p)) = (self.state(), self.links.get(&id)) else {
            return false;
        };
        if s.banned.contains(&p.key) {
            return false;
        }
        if s.members.contains(&p.key) {
            return true;
        }
        // Not listed: the secret alone isn't enough, or one member could hand it to keys of its own without end.
        let Some(t) = ticket.filter(|t| s.opts.invite == InvitePolicy::Anyone && t.verify(&s.room, &p.key)) else {
            return false;
        };
        if !s.members.contains(&t.by) || s.banned.contains(&t.by) {
            return false;
        }
        let root = s.root(&t.by);
        if !can_bring(
            s,
            self.unlisted(&p.key, Some(&root)),
            self.unlisted(&p.key, None),
            &root,
        ) {
            return false;
        }
        if let Some(p) = self.links.get_mut(&id) {
            p.via = Some(t.by);
        }
        true
    }

    /// Member links whose keys the host hasn't listed yet, other than `except`, brought in under `root` (or all).
    fn unlisted(&self, except: &MemberKey, root: Option<&MemberKey>) -> usize {
        let Some(s) = self.state() else { return 0 };
        self.peers
            .iter()
            .filter(|(k, _)| *k != except && !s.members.contains(k))
            .filter_map(|(_, id)| self.links.get(id))
            .filter(|p| root.is_none_or(|r| p.via.is_some_and(|v| s.root(&v) == *r)))
            .count()
    }

    /// Lets in the guest on `id` (approved, or listed already): the secret and chain, and our ticket when we aren't
    /// the host and the host hasn't listed it.
    #[track_caller]
    fn let_in(&mut self, id: u64) {
        // Who lets a guest in, and from where: the trail to check when someone gets in unexpectedly.
        log::debug!("room: letting in link {id} ({})", std::panic::Location::caller());
        let (Some(s), Some(p)) = (self.state(), self.links.get(&id)) else {
            return;
        };
        let ticket =
            (!s.members.contains(&p.key) && s.host != self.me).then(|| Ticket::sign(&self.key, &s.room, &p.key));
        let room = self.in_room();
        let admit = Wire::Admit {
            secret: Secret32::new(*room.secret.expose()),
            chain: room.chain.entries().to_vec(),
            ticket: ticket.clone(),
        };
        if let Some(t) = ticket
            && let Some(p) = self.links.get_mut(&id)
        {
            p.via = Some(t.by);
        }
        self.send(id, &admit);
        self.admit(id, true);
    }

    /// Link `id` is a member's from now on.
    #[track_caller]
    fn admit(&mut self, id: u64, chain_sent: bool) {
        log::debug!("room: link {id} is a member now ({})", std::panic::Location::caller());
        let Some(p) = self.links.get_mut(&id) else { return };
        p.link.admit();
        let (key, name) = (p.key, p.name());
        // One link per peer is what we send on; a newer one takes over without a second `Peer`.
        if self.peers.insert(key, id).is_none() {
            self.out.emit(RoomEvent::Peer { key, name });
        }
        if !chain_sent {
            let chain = Wire::Chain(self.in_room().chain.entries().to_vec());
            self.send(id, &chain);
            // A guest we let in knows the code: it typed it. A member may have missed a new one (`index.js:350`).
            if let Some(code) = self.known_code().map(dup_code) {
                self.send(id, &Wire::Code(code));
            }
        }
        if let Some(p) = self.links.get_mut(&id) {
            p.synced = true;
            p.admitted_at = Some(Instant::now());
        }
        // A clock sample at once, so the host's first state is placed right; every member keeps our ready state, so a
        // new host already knows who is ready (`index.js:347`, `:351`).
        self.ping(id);
        let (state, casting) = self.my_ready;
        self.send(id, &Wire::Ready { state, casting });
        // A member who joined after the host left needs the host's last roster (`index.js:352`).
        if self.state().is_some_and(|s| s.host != self.me)
            && let Some(r) = self.roster.clone()
        {
            self.send(id, &Wire::Roster(r));
        }
        self.reconcile();
        self.send_roster();
    }

    /// A peer's chain: take it if it wins ([`choose`]), send ours back if theirs is behind. `false`: not a valid
    /// chain of this room.
    fn adopt(&mut self, entries: Vec<Entry>, from: Option<u64>) -> bool {
        let Ok(theirs) = Chain::replay(entries) else {
            return false;
        };
        let room = self
            .room
            .as_ref()
            .unwrap_or_else(|| unreachable!("adopt runs in a room"));
        match choose(&room.chain, &theirs) {
            Choice::OtherRoom => false,
            Choice::Equivocation { by } => {
                // The key is the signer's; whoever relayed it may be innocent (`index.js:687-692`).
                self.out.emit(RoomEvent::Error(format!(
                    "member {} signed two different versions of the room",
                    short(&by)
                )));
                let current = self.state().map(|s| s.host);
                if current != Some(by)
                    && let Some(&signer) = self.peers.get(&by)
                {
                    self.misbehaved(signer, "signed two different versions of the room");
                }
                true
            }
            Choice::Ours { send_back } => {
                let ours = send_back.then(|| Wire::Chain(room.chain.entries().to_vec()));
                self.note_lost_claim(&theirs);
                if let (Some(ours), Some(from)) = (ours, from) {
                    self.send(from, &ours);
                }
                true
            }
            Choice::Theirs { from: d } => {
                if self.believe(&theirs, d, from) {
                    self.take_chain(theirs, from);
                    self.changed();
                }
                true
            }
        }
    }

    /// Keeps `next` and passes it on to every member link but `from` (not everyone links to everyone). Someone banned
    /// before it gets nothing later: it would show them the new invite topic (`index.js:676`).
    fn take_chain(&mut self, next: Chain, from: Option<u64>) {
        let Some(room) = &mut self.room else { return };
        let banned = room.chain.state().banned.clone();
        room.chain = next;
        let bytes: Arc<[u8]> = to_bytes(&Wire::Chain(room.chain.entries().to_vec())).into();
        let to: Vec<u64> = self
            .peers
            .iter()
            .filter(|(k, id)| !banned.contains(k) && Some(**id) != from)
            .map(|(_, id)| *id)
            .collect();
        for id in to {
            self.send_bytes(id, Arc::clone(&bytes));
        }
        // A listed member still proving another secret hears it too: the exchange settles on the chain that wins
        // now, not the one each side started with (our transports don't reconnect a link the engine closed, so a
        // stalled catch-up wouldn't be retried as the C++ swarm did).
        let catching: Vec<u64> = self
            .links
            .iter()
            .filter(|(_, p)| p.catch_up != CatchUp::None && p.link.state() == State::Unproven)
            .filter(|(_, p)| !banned.contains(&p.key))
            .map(|(id, _)| *id)
            .collect();
        if !catching.is_empty() {
            let room = self.in_room();
            let msg = Wire::CatchUp {
                chain: room.chain.entries().to_vec(),
                rekey: room.rekey.as_ref().map(dup_rekey),
            };
            let bytes: Arc<[u8]> = to_bytes(&msg).into();
            for id in catching {
                self.send_bytes(id, Arc::clone(&bytes));
            }
        }
    }

    /// After the room's state changed: tell the app, end the room if it ended for us, refuse banned keys, drop links
    /// that can never be listed, follow the secret and the invite topic, and (host) list who members let in.
    fn changed(&mut self) {
        self.emit_room();
        let Some(host) = self.state().map(|s| s.host) else {
            return;
        };
        // A new host: a new election state, and its own rosters from now (`index.js:798-805`).
        let new_host = self.host_before.is_some_and(|h| h != host);
        self.host_before = Some(host);
        if host != self.me {
            // Not ours to send any more; a later term as host starts with its own (`index.js:788`).
            self.last_media = None;
        }
        if new_host {
            self.roster = None;
            self.candidacy = None;
            self.last_attempt = None;
            self.voted_for.clear();
            self.last_saw_host = Instant::now();
        }
        let Some(s) = self.state() else { return };
        if s.banned.contains(&self.me) || s.closed {
            let why = if s.closed { ENDED } else { KICKED };
            self.out.emit(RoomEvent::Closed(why.to_owned()));
            self.ended = true;
            return;
        }
        let banned: HashSet<[u8; 32]> = s.banned.iter().map(|k| *k.as_bytes()).collect();
        let gone: Vec<(u64, bool)> = self
            .links
            .iter()
            .filter_map(|(id, p)| {
                if s.banned.contains(&p.key) {
                    // They got the state saying so; let it arrive, then go.
                    return Some((*id, true));
                }
                // Let in under a share the host has since filled: they can never be listed.
                let full = p.link.state() == State::Member
                    && !s.members.contains(&p.key)
                    && p.via
                        .is_some_and(|v| s.brought(&s.root(&v)) >= usize::from(MAX_BROUGHT));
                full.then_some((*id, false))
            })
            .collect();
        *self.banned.write().unwrap_or_else(PoisonError::into_inner) = banned;
        for (id, flush) in gone {
            self.close(id, flush);
        }
        if let Some(room) = &self.room
            && let Some(back) = followed(&room.chain, &room.base, &room.kicks, &room.secret)
        {
            let back = dup(back);
            self.move_room(back);
        }
        self.listen();
        self.reconcile();
        if new_host {
            self.send_roster();
        }
    }

    /// Moves to the room topic of `secret`; links waiting on a catch-up prove it, and are let in if their proof
    /// matches it.
    fn move_room(&mut self, secret: Secret32) {
        let Some(room) = &mut self.room else { return };
        if room.secret.expose() == secret.expose() {
            return;
        }
        self.topics.push((room_topic(&room.secret), false));
        self.topics.push((room_topic(&secret), true));
        room.secret = secret;
        let waiting: Vec<u64> = self
            .links
            .iter()
            .filter(|(_, p)| p.catch_up != CatchUp::None && p.link.state() == State::Unproven)
            .map(|(id, _)| *id)
            .collect();
        for id in waiting {
            let Some(p) = self.links.get(&id) else { continue };
            let proved = p
                .their
                .as_ref()
                .is_some_and(|t| p.proves(&self.in_room().secret, ProofKind::Auth, &t.auth));
            let hello = self.hello(p, false);
            self.send(id, &hello);
            if proved && self.welcome(id, None, None) {
                self.admit(id, false);
            }
        }
    }

    /// A kick's new secret: taken if its kick is our chain's newest and its author signed it, then passed on to every
    /// member but `from` and the banned (`index.js:987-999`).
    fn on_rekey(&mut self, from: Option<u64>, rekey: Rekey) {
        let Some(room) = &mut self.room else { return };
        if !rekey.verify(&room.chain) || rekey.secret.expose() == room.secret.expose() {
            return;
        }
        let Some(kick) = room.chain.entries().get(usize::from(rekey.at)) else {
            return;
        };
        room.kicks.insert(kick.digest(), dup(&rekey.secret));
        let secret = dup(&rekey.secret);
        room.rekey = Some(rekey);
        self.move_room(secret);
        self.pass_on(from, |r| r.rekey.as_ref().map(|k| Wire::Rekey(dup_rekey(k))));
    }

    /// Sends what `msg` makes of the room to every member link but `from`, never to the banned.
    fn pass_on(&mut self, from: Option<u64>, msg: impl FnOnce(&InRoom) -> Option<Wire>) {
        let Some(room) = &self.room else { return };
        let Some(msg) = msg(room) else { return };
        let bytes: Arc<[u8]> = to_bytes(&msg).into();
        let banned = &room.chain.state().banned;
        let to: Vec<u64> = self
            .peers
            .iter()
            .filter(|(k, id)| !banned.contains(k) && Some(**id) != from)
            .map(|(_, id)| *id)
            .collect();
        for id in to {
            self.send_bytes(id, Arc::clone(&bytes));
        }
    }

    /// The invite topic the room names: the code we came with until the host makes another, none once closed.
    fn invite_topic(&self) -> Option<[u8; 32]> {
        match self.state()?.invites {
            Invites::First => Some(self.code_topic),
            Invites::Topic(t) => Some(t),
            Invites::Closed => None,
        }
    }

    /// The current invite code, if we know it (a member hears it after the state that names its topic).
    fn known_code(&self) -> Option<&InviteCode> {
        let topic = self.invite_topic()?;
        self.codes.iter().find(|(t, _)| *t == topic).map(|(_, c)| c)
    }

    fn remember(&mut self, code: InviteCode) {
        self.codes.push((code.topic(), code));
        if self.codes.len() > CODES_KEPT {
            self.codes.remove(0);
        }
    }

    /// Listens on the invite topic the room names; a new one closes the requests that came with the old code
    /// (`index.js:814-830`).
    fn listen(&mut self) {
        let topic = self.invite_topic();
        if topic == self.announced {
            return;
        }
        if let Some(old) = self.announced {
            self.topics.push((old, false));
        }
        if let Some(t) = topic {
            self.topics.push((t, true));
        }
        self.announced = topic;
        let open: Vec<u64> = self
            .links
            .iter()
            .filter(|(_, p)| p.link.state() == State::Requesting)
            .map(|(id, _)| *id)
            .collect();
        for id in open {
            self.close(id, false);
        }
    }

    /// Tells the app the code to show once its topic is joined (or that there's none).
    fn show_code(&mut self) {
        if self.room.is_none() {
            return;
        }
        let code = self.known_code().map(dup_code);
        let topic = code.as_ref().map(InviteCode::topic);
        if topic != self.shown {
            self.shown = topic;
            self.out.emit(RoomEvent::Code(code));
        }
    }

    /// A member passes on the new code: believed only if it's the code of the topic the host signed (`index.js:833`).
    fn on_code(&mut self, from: u64, code: InviteCode) {
        let topic = code.topic();
        if self.invite_topic() != Some(topic) || self.known_code().is_some() {
            return;
        }
        let msg = Wire::Code(dup_code(&code));
        self.remember(code);
        self.pass_on(Some(from), |_| Some(msg));
    }

    /// Host: members let in by someone else join the signed list, so the room knows them when they come back; links
    /// without a ticket, or past a share or the cap, go. Never fails: a full room drops the link instead.
    fn reconcile(&mut self) {
        let Some(s) = self.state() else { return };
        if s.host != self.me || s.closed {
            return;
        }
        let todo: Vec<(u64, MemberKey, Option<MemberKey>)> = self
            .peers
            .iter()
            .filter(|(k, _)| !s.members.contains(k) && !s.banned.contains(k))
            .filter_map(|(k, id)| self.links.get(id).map(|p| (*id, *k, p.via)))
            .collect();
        let mut added = false;
        for (id, key, via) in todo {
            let next = via.and_then(|via| {
                let room = self.room.as_ref()?;
                room.chain.append(&self.key, Op::Add { key, via: Some(via) }).ok()
            });
            match next {
                Some(next) => {
                    self.take_chain(next, None);
                    added = true;
                }
                None => self.close(id, false),
            }
        }
        if added {
            self.emit_room();
        }
    }

    /// A peer sent what an honest member can't have sent.
    fn misbehaved(&mut self, id: u64, why: &str) {
        let Some(p) = self.links.get(&id) else { return };
        let key = p.key;
        self.out
            .emit(RoomEvent::Error(format!("disconnected {}: {why}", short(&key))));
        // The host removes them for good (`index.js:954-961`); a kick that can't be made still drops the link.
        let listed = self
            .state()
            .is_some_and(|s| s.host == self.me && s.members.contains(&key));
        if !(listed && self.kick(key).is_ok()) {
            self.close(id, false);
        }
    }

    fn emit_room(&mut self) {
        let Some(s) = self.state() else { return };
        let e = RoomEvent::Room {
            me: self.me,
            host: s.host,
            options: s.opts,
            members: s.members.clone(),
            open: s.invites != Invites::Closed,
        };
        self.out.emit(e);
    }

    // ── Members ──────────────────────────────────────────────────────────────────────────────────────────────

    fn on_member(&mut self, id: u64, msg: Wire) {
        let now = Instant::now();
        let Some(p) = self.links.get_mut(&id) else { return };
        match msg {
            Wire::Chat(t) => {
                if p.link.allow(Rated::Chat, CHAT_BURST, now) {
                    let text = text::clean(&t, MAX_CHAT);
                    if !text.is_empty() {
                        let (from, name) = (p.key, p.name());
                        self.out.emit(RoomEvent::Chat { from, name, text });
                    }
                }
            }
            Wire::Chain(entries) => {
                // Each costs up to 256 signature checks.
                if p.link.allow(Rated::Chain, CHAT_BURST, now) {
                    let ok = self.adopt(entries, Some(id));
                    // From now on, anything this member signs was signed while linked to us (`index.js:430`).
                    if let Some(p) = self.links.get_mut(&id) {
                        p.synced = true;
                    }
                    if ok {
                        // Linked and in step with a member again (`index.js:432`).
                        self.alone_since = None;
                    } else {
                        self.misbehaved(id, "sent a forged room state");
                    }
                }
            }
            Wire::Roster(r) => {
                // Each costs a signature check.
                if p.link.allow(Rated::Roster, ROSTER_BURST, now) {
                    self.on_roster(id, r);
                }
            }
            Wire::Elect(ask) => {
                if p.link.allow(Rated::Elect, ELECT_BURST, now) {
                    self.on_elect(id, &ask);
                }
            }
            Wire::Vote { d, attempt, sig } => {
                if p.link.allow(Rated::Vote, VOTE_BURST, now) {
                    self.on_vote(id, d, attempt, sig);
                }
            }
            Wire::Ping { t } => {
                if p.link.allow(Rated::Ping, PING_BURST, now) {
                    self.send(id, &Wire::Pong { ping: t, t: unix_ms() });
                }
            }
            Wire::Pong { ping, t } => self.on_pong(id, ping, t),
            Wire::Media { state, at } => {
                if p.link.allow(Rated::Media, MEDIA_BURST, now) {
                    self.on_media(id, state, at);
                }
            }
            Wire::Control(control) => {
                if p.link.allow(Rated::Control, CONTROL_BURST, now) {
                    self.on_control(id, control);
                }
            }
            Wire::Ready { state, casting } => {
                if p.link.allow(Rated::Ready, CONTROL_BURST, now) {
                    self.on_ready(id, state, casting);
                }
            }
            Wire::Rekey(r) => {
                if p.link.allow(Rated::Rekey, REKEY_BURST, now) {
                    self.on_rekey(Some(id), r);
                }
            }
            Wire::Code(c) => {
                if p.link.allow(Rated::Code, CODE_BURST, now) {
                    self.on_code(id, c);
                }
            }
            Wire::Share(share) => {
                let key = p.key;
                let may = self.state().is_some_and(|s| may_share(s, &key));
                let Some(p) = self.links.get_mut(&id) else { return };
                if may && p.link.allow(Rated::Share, SHARE_BURST, now) {
                    let name = p.name();
                    self.out.emit(RoomEvent::Share { from: key, name, share });
                }
            }
            Wire::Bye => self.close(id, false),
            // Late first messages (an answer or a proof that lost a race) are ignored; slices 8-10 handle the rest.
            _ => {}
        }
    }

    // ── Playback, network side (PLAN.md section 3.10, `index.js:401-426`, `:609-635`, `:1152-1185`) ────────────

    /// A clock ping on link `id`; only answers to pings we sent count, each once, so a made-up pong can't pick its own
    /// round trip (`index.js:627-634`).
    fn ping(&mut self, id: u64) {
        let t = unix_ms();
        let Some(p) = self.links.get_mut(&id) else { return };
        // Two in the same millisecond: one answer would count for both.
        if p.pings.contains(&t) {
            return;
        }
        p.pings.push_back(t);
        // Unanswered ones expire.
        if p.pings.len() > PING_SAMPLES {
            p.pings.pop_front();
        }
        self.send(id, &Wire::Ping { t });
    }

    /// The answer to one of our pings: a sample of its clock; the offset is the one with the lowest round trip
    /// (`index.js:611-625`). A held state from the host is placed now.
    fn on_pong(&mut self, id: u64, ping: i64, t: i64) {
        let now = unix_ms();
        let Some(p) = self.links.get_mut(&id) else { return };
        let Some(i) = p.pings.iter().position(|&x| x == ping) else {
            return;
        };
        p.pings.remove(i);
        let rtt = now.saturating_sub(ping);
        if !(0..=MAX_RTT_MS).contains(&rtt) {
            return;
        }
        p.samples
            .push_back((rtt, t.saturating_sub(ping.saturating_add(rtt / 2))));
        if p.samples.len() > PING_SAMPLES {
            p.samples.pop_front();
        }
        p.offset = p.samples.iter().min_by_key(|(rtt, _)| *rtt).map(|(_, o)| *o);
        if let (Some((state, at)), Some(offset)) = (p.held.take(), p.offset) {
            self.out.emit(RoomEvent::Media {
                state,
                at_ms: at.saturating_sub(offset),
            });
        }
    }

    /// The host's playback state: counted only from the host's own link (nobody else can speak on it), its time placed
    /// on our clock; before the link's first clock sample it's held briefly for one (`index.js:403-411`).
    fn on_media(&mut self, id: u64, state: MediaState, at: i64) {
        let Some(s) = self.state() else { return };
        let host = s.host;
        let Some(p) = self.links.get_mut(&id) else { return };
        if p.key != host || host == self.me {
            return;
        }
        let here = at.saturating_sub(p.offset.unwrap_or(0));
        if here.saturating_sub(unix_ms()).abs() >= CLOCK_SKEW_MS {
            return;
        }
        let fresh = p.admitted_at.is_some_and(|a| a.elapsed() < FIRST_SAMPLE_WAIT);
        if p.offset.is_none() && fresh {
            p.held = Some((state, at));
            return;
        }
        self.out.emit(RoomEvent::Media { state, at_ms: here });
    }

    /// Host of a media-Anyone room: a member's request (`index.js:413-416`).
    fn on_control(&mut self, id: u64, control: Control) {
        let Some(s) = self.state() else { return };
        if s.host != self.me || s.opts.media != MediaPolicy::Anyone {
            return;
        }
        let Some(p) = self.links.get(&id) else { return };
        let from = p.key;
        self.out.emit(RoomEvent::Control { from, control });
    }

    /// A member's ready state; its first one means it has taken this link as a member, so the host sends its last
    /// state at once: a late joiner starts following now, not at the next state up to 2 s later (`index.js:417-426`).
    fn on_ready(&mut self, id: u64, state: ReadyState, casting: bool) {
        let Some(p) = self.links.get_mut(&id) else { return };
        let key = p.key;
        let first = !std::mem::replace(&mut p.sent_media, true);
        self.out.emit(RoomEvent::Ready { key, state, casting });
        if first
            && self.state().is_some_and(|s| s.host == self.me)
            && let Some((m, at)) = self.last_media.clone()
        {
            self.send(id, &Wire::Media { state: m, at });
        }
    }

    /// Host: our state, to every member linked to us, stamped with our clock and kept (`index.js:1152-1160`).
    fn send_media(&mut self, state: MediaState) -> Result<(), &'static str> {
        if self.state().is_none_or(|s| s.host != self.me) {
            return Err(ONLY_HOST_MEDIA);
        }
        // shortcut: reaches only members linked to the host (mesh, no relay); sign and relay it if that proves too few.
        let at = unix_ms();
        self.last_media = Some((state.clone(), at));
        self.pass_on(None, |_| Some(Wire::Media { state, at }));
        Ok(())
    }

    /// A member of a media-Anyone room asks the host (`index.js:1162-1169`).
    fn ask_host(&mut self, control: Control) -> Result<(), &'static str> {
        let s = self.state().ok_or(ONLY_HOST_PLAYBACK)?;
        if s.opts.media != MediaPolicy::Anyone {
            return Err(ONLY_HOST_PLAYBACK);
        }
        let id = *self.peers.get(&s.host).ok_or(HOST_AWAY)?;
        self.send(id, &Wire::Control(control));
        Ok(())
    }

    // ── Succession (PLAN.md section 3.9, `index.js:864-949`) ─────────────────────────────────────────────────

    /// What the takeover rules need to know about who we can see right now.
    fn view(&self) -> PresenceView {
        let now = Instant::now();
        let host = self.state().map(|s| s.host);
        let links = self
            .peers
            .iter()
            .filter_map(|(k, id)| self.links.get(id).map(|p| (*k, p.synced)))
            .collect();
        let linked = host.is_some_and(|h| self.peers.contains_key(&h));
        PresenceView {
            me: self.me,
            links,
            host_seen_ago: if linked {
                Duration::ZERO
            } else {
                now.saturating_duration_since(self.last_saw_host)
            },
            alone_for: self.alone_since.map(|t| now.saturating_duration_since(t)),
            newest_roster_seq: self.roster.as_ref().map(|r| r.seq),
        }
    }

    /// Whether to take `theirs`, a chain that wins over ours from entry `d` on: each takeover in it judged against
    /// who is linked right now (`index.js:700-748`); what to do instead happens here.
    fn believe(&mut self, theirs: &Chain, d: usize, from: Option<u64>) -> bool {
        let sender = from.and_then(|id| self.links.get(&id)).map(|p| p.key);
        let view = self.view();
        for i in d.max(1)..theirs.entries().len() {
            let (Some(entry), Some(prev)) = (theirs.entries().get(i), theirs.state_at(i - 1)) else {
                break;
            };
            let verdict = judge_takeover(self.in_room().chain.state(), prev, entry, sender.as_ref(), &view);
            match verdict {
                TakeoverVerdict::Accept => {}
                TakeoverVerdict::StepDown => break,
                TakeoverVerdict::SendOurs => {
                    if let Some(from) = from {
                        let ours = Wire::Chain(self.in_room().chain.entries().to_vec());
                        self.send(from, &ours);
                    }
                    return false;
                }
                TakeoverVerdict::Misbehaved => {
                    // On this link or another one still open (`index.js:715`).
                    if let Some(link) = self.peers.get(&entry.by).copied().or(from) {
                        self.misbehaved(link, CLAIMED_HOST);
                    }
                    return false;
                }
                TakeoverVerdict::AnswerHere => {
                    let entry = entry.clone();
                    self.answer_takeover(&entry);
                    return false;
                }
                TakeoverVerdict::AskOldHost => {
                    // Not our call to replace a host we can still see: it answers (`index.js:742`).
                    if let Some(&old) = self.peers.get(&prev.host) {
                        self.send(old, &Wire::Chain(theirs.entries().to_vec()));
                    }
                    return false;
                }
                TakeoverVerdict::WaitHostless => return false,
            }
        }
        true
    }

    /// A takeover of us that lost to our own later entries still counts against its author (`index.js:694-698`).
    fn note_lost_claim(&mut self, theirs: &Chain) {
        let Some(room) = &self.room else { return };
        let ours = &room.chain;
        let d = ours
            .entries()
            .iter()
            .zip(theirs.entries())
            .take_while(|(a, b)| a == b)
            .count();
        let Some(entry) = theirs.entries().get(d) else { return };
        let of_us = d > 0
            && matches!(entry.op, Op::Succeed(_))
            && theirs.state_at(d - 1).is_some_and(|s| s.host == self.me)
            && ours.state().host == self.me;
        if of_us {
            let entry = entry.clone();
            self.note_claim(&entry);
        }
    }

    /// Someone claimed our host role while we were still here for others: a `Here` entry beats it
    /// ([`choose`]), at most one per [`HERE_INTERVAL`], the next one when it's due (`index.js:758-773`).
    fn answer_takeover(&mut self, entry: &Entry) {
        self.note_claim(entry);
        let Some(s) = self.state() else { return };
        // A kick already answers it.
        if s.host != self.me || s.banned.contains(&entry.by) {
            return;
        }
        if let Some(last) = self.last_here
            && Instant::now() < last + HERE_INTERVAL
        {
            self.here_due.get_or_insert(last + HERE_INTERVAL);
            return;
        }
        self.say_here();
    }

    /// Host: appends a `Here` entry and sends it to everyone.
    fn say_here(&mut self) {
        if self.state().is_none_or(|s| s.host != self.me || s.closed) {
            return;
        }
        self.last_here = Some(Instant::now());
        // A full chain can't take it; a later claim is answered by its author's removal instead.
        if let Ok(next) = self.in_room().chain.append(&self.key, Op::Here) {
            self.take_chain(next, None);
            self.changed();
        }
    }

    /// A member that claims our role [`CLAIMS_REPORTED`] times while we're here is removed: an honest member cut off
    /// from us claims once per time it loses us. Counted by entry, since one claim reaches us on many links
    /// (`index.js:775-785`).
    fn note_claim(&mut self, entry: &Entry) {
        let seen = self.claims.entry(entry.by).or_default();
        if seen.len() < CLAIMS_REPORTED {
            seen.insert(entry.sig);
        }
        let reported = seen.len() == CLAIMS_REPORTED;
        let listed = self
            .state()
            .is_some_and(|s| s.host == self.me && s.members.contains(&entry.by));
        if !(reported && listed) {
            return;
        }
        self.out.emit(RoomEvent::Error(format!(
            "removed {}: {KEPT_CLAIMING}",
            short(&entry.by)
        )));
        // A full chain can't take the kick; the claims still lose to our entries.
        let _ = self.kick(entry.by);
    }

    /// Host: signs who is linked to us now and sends it to every member (`index.js:875-881`).
    fn send_roster(&mut self) {
        let Some(s) = self.state() else { return };
        if s.host != self.me || s.closed {
            return;
        }
        let members: Vec<MemberKey> = s
            .members
            .iter()
            .filter(|k| **k != self.me && self.peers.contains_key(k))
            .copied()
            .collect();
        let room = s.room;
        let now_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX));
        self.roster_seq = now_ms.max(self.roster_seq.saturating_add(1));
        let roster = Roster::sign(&self.key, &room, self.roster_seq, members);
        self.roster = Some(roster.clone());
        self.next_roster = Instant::now() + ROSTER_INTERVAL;
        self.pass_on(None, |_| Some(Wire::Roster(roster)));
    }

    /// The host's roster, passed on by a member: kept if it's newer and signed for our state, and passed on to the
    /// members not linked to the host (`index.js:885-889`).
    fn on_roster(&mut self, from: u64, roster: Roster) {
        let Some(s) = self.state() else { return };
        if !takes_roster(s, &self.view(), &roster) {
            return;
        }
        self.roster = Some(roster.clone());
        self.pass_on(Some(from), |_| Some(Wire::Roster(roster)));
    }

    /// Once a second (`index.js:893-911`): while the host is linked, nothing; without it, the n-th member of the
    /// host's roster asks for votes in its turn and again every `ELECTION_TIMEOUT`, and with no majority for
    /// `HOSTLESS` the first in line takes over on its own word.
    fn election_tick(&mut self) {
        let now = Instant::now();
        let Some(s) = self.state() else { return };
        if s.closed || s.host == self.me {
            return;
        }
        if self.peers.contains_key(&s.host) {
            self.last_saw_host = now;
            self.candidacy = None;
            return;
        }
        let view = self.view();
        let chain = &self.in_room().chain;
        let d = u16::try_from(chain.entries().len()).unwrap_or(u16::MAX);
        let last_ask = self
            .candidacy
            .as_ref()
            .filter(|c| c.d == d)
            .map(|c| now.saturating_duration_since(c.at));
        let due = election_due(chain, self.roster.as_ref(), &view, last_ask);
        if due.elect
            && let Some(roster) = self.roster.clone()
        {
            let attempt = self.last_attempt.map_or(0, |a| a.saturating_add(1));
            self.last_attempt = Some(attempt);
            let ask = Elect { d, attempt, roster };
            let mut votes = BTreeMap::new();
            let me = self.me;
            if let Some(sig) = self.vote(&me, &ask) {
                votes.insert(me, sig);
            }
            self.candidacy = Some(Candidacy {
                d,
                attempt,
                roster: ask.roster.clone(),
                votes,
                at: now,
            });
            self.pass_on(None, |_| Some(Wire::Elect(ask)));
            self.tally();
        }
        if due.fallback
            && let Ok(next) = self
                .in_room()
                .chain
                .append(&self.key, Op::Succeed(TakeoverProof::Fallback))
        {
            self.take_chain(next, None);
            self.changed();
        }
    }

    /// Our vote for `candidate`'s `ask`, if we may give it (`may_vote`, `index.js:913-927`).
    fn vote(&mut self, candidate: &MemberKey, ask: &Elect) -> Option<[u8; 64]> {
        let room = self.room.as_ref()?;
        let voted = self.voted_for.get(&(ask.d, ask.attempt));
        if !may_vote(&room.chain, &self.view(), voted, candidate, ask) {
            return None;
        }
        let s = room.chain.state();
        let ballot = Ballot {
            room: s.room,
            host: s.host,
            i: ask.d,
            attempt: ask.attempt,
            roster_seq: ask.roster.seq,
            candidate: *candidate,
        };
        let sig = Vote::sign(&self.key, &ballot).sig;
        if self.voted_for.len() >= VOTES_KEPT {
            // Only votes for the entry we're on can matter.
            self.voted_for.retain(|(d, _), _| *d == ask.d);
        }
        self.voted_for.insert((ask.d, ask.attempt), *candidate);
        self.last_attempt = Some(self.last_attempt.map_or(ask.attempt, |a| a.max(ask.attempt)));
        Some(sig)
    }

    /// A candidate asks for our vote.
    fn on_elect(&mut self, from: u64, ask: &Elect) {
        let Some(candidate) = self.links.get(&from).map(|p| p.key) else {
            return;
        };
        if let Some(sig) = self.vote(&candidate, ask) {
            let vote = Wire::Vote {
                d: ask.d,
                attempt: ask.attempt,
                sig,
            };
            self.send(from, &vote);
        }
    }

    /// A vote for our candidacy: counted if it's for this entry and attempt, from the roster, and signed
    /// (`index.js:933-939`).
    fn on_vote(&mut self, from: u64, d: u16, attempt: u32, sig: [u8; 64]) {
        let (Some(by), Some(s)) = (self.links.get(&from).map(|p| p.key), self.state()) else {
            return;
        };
        let len = self.in_room().chain.entries().len();
        let Some(c) = &self.candidacy else { return };
        if d != c.d || attempt != c.attempt || usize::from(c.d) != len || !c.roster.members.contains(&by) {
            return;
        }
        let ballot = Ballot {
            room: s.room,
            host: s.host,
            i: c.d,
            attempt: c.attempt,
            roster_seq: c.roster.seq,
            candidate: self.me,
        };
        if !(Vote { by, sig }).verify(&ballot) {
            return;
        }
        if let Some(c) = &mut self.candidacy {
            c.votes.insert(by, sig);
        }
        self.tally();
    }

    /// Enough votes, one per group of the roster: take over, with exactly those as the proof (`index.js:943-949`).
    fn tally(&mut self) {
        let (Some(c), Some(s)) = (&self.candidacy, self.state()) else {
            return;
        };
        if usize::from(c.d) != self.in_room().chain.entries().len() {
            return;
        }
        let needed = s.needed(&c.roster.members);
        let mut roots = BTreeSet::new();
        let mut votes = Vec::new();
        for (by, sig) in &c.votes {
            if roots.len() < needed && roots.insert(s.root(by)) {
                votes.push(Vote { by: *by, sig: *sig });
            }
        }
        if roots.len() < needed {
            return;
        }
        let proof = TakeoverProof::Elected {
            attempt: c.attempt,
            roster: c.roster.clone(),
            votes,
        };
        self.candidacy = None;
        if let Ok(next) = self.in_room().chain.append(&self.key, Op::Succeed(proof)) {
            self.take_chain(next, None);
            self.changed();
        }
    }

    // ── Guest side ───────────────────────────────────────────────────────────────────────────────────────────

    fn on_asking(&mut self, id: u64, msg: Wire) {
        let Some(p) = self.links.get_mut(&id) else { return };
        if !p.knew {
            // Its first message must prove the code: someone who only saw the topic could otherwise answer with a
            // fake room or a decline.
            let proved = matches!(&msg, Wire::Hello(h) if h.knock.is_some_and(|k| p.proves(&self.code_key, ProofKind::Knock, &k)));
            if !proved {
                return self.close(id, false);
            }
            p.knew = true;
        }
        match msg {
            Wire::Hello(h) => {
                p.their = Some(Their {
                    auth: h.auth,
                    chain: h.chain,
                    ticket: h.ticket,
                });
            }
            Wire::Admit { secret, chain, ticket } => {
                let Some(l) = &mut self.looking else {
                    return self.close(id, false);
                };
                p.offer = Some(Offer { secret, chain, ticket });
                // A moment for the other members' proofs, so a fake room can't win just by answering first.
                l.settle.get_or_insert(Instant::now() + SECRET_SETTLE);
            }
            // Sent as soon as we were let in, before our join settles: dropped, the next ones come once we're in.
            Wire::Roster(_) | Wire::Ping { .. } | Wire::Ready { .. } | Wire::Media { .. } => {}
            Wire::Denied => {
                // One member's answer, not the room's: others can still let us in.
                let first = self
                    .looking
                    .as_mut()
                    .is_some_and(|l| !std::mem::replace(&mut l.declined, true));
                self.close(id, false);
                if first && self.looking.is_some() {
                    self.out.emit(RoomEvent::Notice(ONE_DECLINED.to_owned()));
                }
            }
            _ => self.close(id, false),
        }
    }

    /// Gives up once nobody is asked any more and the find window is over (or everyone asked declined).
    fn check_looking(&mut self) {
        let Some(l) = &self.looking else { return };
        if self.any_in(State::Asking) || !(l.declined || Instant::now() >= l.deadline) {
            return;
        }
        let why = if l.declined {
            DECLINED
        } else if l.asked {
            NOBODY_ANSWERED
        } else {
            NO_ROOM
        };
        self.fail(why);
    }

    /// [`SECRET_SETTLE`] after the first secret: take one only if every member that proved anything proved that same
    /// secret; two rooms that know the code mean it reached someone it shouldn't have.
    fn decide_join(&mut self) {
        if let Some(l) = &mut self.looking {
            l.settle = None;
        }
        let asking = |p: &&Peer| p.link.state() == State::Asking;
        let agreed = |s: &Secret32| {
            self.links
                .values()
                .filter(asking)
                .filter_map(|p| p.their.as_ref().map(|t| (p, t)))
                .all(|(p, t)| p.proves(s, ProofKind::Auth, &t.auth))
        };
        let pick = self.links.iter().filter(|(_, p)| asking(p)).find_map(|(id, p)| {
            let offer = p.offer.as_ref()?;
            (p.their.is_some() && agreed(&offer.secret)).then_some(*id)
        });
        let offers = self.links.values().any(|p| asking(&p) && p.offer.is_some());
        let Some(pick) = pick else {
            if offers {
                self.fail(TWO_ROOMS);
            }
            return;
        };
        let Some(offer) = self.links.get_mut(&pick).and_then(|p| p.offer.take()) else {
            return;
        };
        let Ok(chain) = Chain::replay(offer.chain) else {
            return self.fail(INVALID_STATE);
        };
        self.my_ticket = offer.ticket.filter(|t| t.verify(&chain.state().room, &self.me));
        let topic = room_topic(&offer.secret);
        self.room = Some(InRoom::new(offer.secret, chain));
        self.looking = None;
        self.topics.push((topic, true));
        self.emit_room();
        if let Some(code) = self.code.take() {
            self.out.emit(RoomEvent::Joined { code, topic });
        }
        self.admit(pick, false);
        // The others we asked: prove the secret there too, and check what they proved to us.
        let others: Vec<u64> = self
            .links
            .iter()
            .filter(|(_, p)| asking(p))
            .map(|(id, _)| *id)
            .collect();
        let now = Instant::now();
        for id in others {
            let Some(p) = self.links.get_mut(&id) else { continue };
            p.link.upgrade(now);
            let their = p.their.take();
            let Some(p) = self.links.get(&id) else { continue };
            let hello = self.hello(p, true);
            self.send(id, &hello);
            let Some(t) = their else { continue };
            let proved = self
                .links
                .get(&id)
                .is_some_and(|p| p.proves(&self.in_room().secret, ProofKind::Auth, &t.auth));
            if proved && self.welcome(id, t.chain, t.ticket) {
                self.admit(id, false);
            } else {
                self.close(id, false);
            }
        }
    }

    // ── Commands ─────────────────────────────────────────────────────────────────────────────────────────────

    fn command(&mut self, command: RoomCommand) {
        match command {
            RoomCommand::Approve { guest, allow } => {
                log::debug!("room: the app answers a request (allow: {allow})");
                if let Err(why) = self.approve(guest, allow) {
                    self.out.emit(RoomEvent::Error(why.to_owned()));
                }
            }
            RoomCommand::Chat(t) => {
                let t = text::clean(&t, MAX_CHAT);
                if t.is_empty() || self.room.is_none() {
                    return;
                }
                let bytes: Arc<[u8]> = to_bytes(&Wire::Chat(t)).into();
                let to: Vec<u64> = self.peers.values().copied().collect();
                for id in to {
                    self.send_bytes(id, Arc::clone(&bytes));
                }
            }
            RoomCommand::Share(share) => {
                if !self.state().is_some_and(|s| may_share(s, &self.me)) {
                    self.out.emit(RoomEvent::Error(ONLY_HOST_SHARE.to_owned()));
                    return;
                }
                let bytes: Arc<[u8]> = to_bytes(&Wire::Share(share)).into();
                let to: Vec<u64> = self.peers.values().copied().collect();
                for id in to {
                    self.send_bytes(id, Arc::clone(&bytes));
                }
            }
            RoomCommand::Kick(key) => {
                if let Err(why) = self.kick(key) {
                    self.out.emit(RoomEvent::Error(why.to_owned()));
                }
            }
            RoomCommand::NewCode => {
                if let Err(why) = self.new_code() {
                    self.out.emit(RoomEvent::Error(why.to_owned()));
                }
            }
            RoomCommand::CloseInvites => {
                if let Err(why) = self.act(Op::Invite(None), ONLY_HOST_INVITES) {
                    self.out.emit(RoomEvent::Error(why.to_owned()));
                }
            }
            RoomCommand::End => {
                if let Err(why) = self.act(Op::Close, NOT_HOST) {
                    self.out.emit(RoomEvent::Error(why.to_owned()));
                }
            }
            RoomCommand::Handover(key) => {
                if let Err(why) = self.act(Op::Handover(key), NOT_HOST) {
                    self.out.emit(RoomEvent::Error(why.to_owned()));
                }
            }
            RoomCommand::Media(state) => {
                if let Err(why) = self.send_media(state) {
                    self.out.emit(RoomEvent::Error(why.to_owned()));
                }
            }
            RoomCommand::Control(control) => {
                if let Err(why) = self.ask_host(control) {
                    self.out.emit(RoomEvent::Error(why.to_owned()));
                }
            }
            RoomCommand::Ready { state, casting } => {
                self.my_ready = (state, casting);
                if self.room.is_some() {
                    self.pass_on(None, |_| Some(Wire::Ready { state, casting }));
                }
            }
            RoomCommand::Leave => self.ended = true,
        }
    }

    /// Host: signs `op`, keeps the chain, sends it on and acts on it; `not_host` when we aren't the host. Returns
    /// the new entry's index.
    fn act(&mut self, op: Op, not_host: &'static str) -> Result<u16, &'static str> {
        let s = self.state().ok_or(not_host)?;
        if s.host != self.me {
            return Err(not_host);
        }
        let next = self.in_room().chain.append(&self.key, op).map_err(|e| match e {
            LedgerError::Full => FULL,
            _ => NOT_A_MEMBER,
        })?;
        // Under MAX_OPS, so it fits.
        let at = u16::try_from(next.entries().len() - 1).unwrap_or(u16::MAX);
        self.take_chain(next, None);
        self.changed();
        Ok(at)
    }

    /// Host: removes `key` and everyone it brought in, then moves the room to a fresh secret signed for that kick and
    /// sends it to every member left (`index.js:966-977`). The kicked get the chain, then their links close.
    fn kick(&mut self, key: MemberKey) -> Result<(), &'static str> {
        let mut fresh = [0; 32];
        getrandom::fill(&mut fresh).map_err(|_| NO_RANDOM)?;
        let secret = Secret32::new(fresh);
        fresh.zeroize();
        let at = self.act(Op::Kick(key), NOT_HOST)?;
        let Some(room) = &mut self.room else { return Ok(()) };
        // `at`, not the last entry: the host's reconcile may have listed someone after the kick.
        if let Some(kick) = room.chain.entries().get(usize::from(at)) {
            room.kicks.insert(kick.digest(), dup(&secret));
        }
        room.rekey = Some(Rekey::sign(&self.key, &room.chain.state().room, at, dup(&secret)));
        self.move_room(secret);
        self.pass_on(None, |r| r.rekey.as_ref().map(|k| Wire::Rekey(dup_rekey(k))));
        Ok(())
    }

    /// Host: a new invite code, remembered before the state names it so the app never sees the code go blank, then
    /// sent to every member (`index.js:842-850`).
    fn new_code(&mut self) -> Result<(), &'static str> {
        if self.state().is_none_or(|s| s.host != self.me) {
            return Err(ONLY_HOST_CODE);
        }
        let mut random = [0; 16];
        getrandom::fill(&mut random).map_err(|_| NO_RANDOM)?;
        let code = InviteCode::generate(random);
        random.zeroize();
        let topic = code.topic();
        self.remember(dup_code(&code));
        if let Err(why) = self.act(Op::Invite(Some(topic)), ONLY_HOST_CODE) {
            self.codes.retain(|(t, _)| *t != topic);
            return Err(why);
        }
        self.pass_on(None, |_| Some(Wire::Code(code)));
        Ok(())
    }

    fn approve(&mut self, guest: MemberKey, allow: bool) -> Result<(), &'static str> {
        let (Some(id), Some(s)) = (self.requesting(&guest), self.state()) else {
            return Err(GONE);
        };
        if allow {
            let root = s.root(&self.me);
            may_let_in(
                s,
                &self.me,
                &guest,
                self.unlisted(&guest, Some(&root)),
                self.unlisted(&guest, None),
            )?;
            if s.host == self.me && !s.members.contains(&guest) {
                let next = self
                    .in_room()
                    .chain
                    .append(&self.key, Op::Add { key: guest, via: None })
                    .map_err(|_| FULL)?;
                self.take_chain(next, None);
                self.changed();
            }
        }
        // Answered: the app drops it from the list (refused above: it stays).
        if let Some(p) = self.links.get_mut(&id) {
            p.link.admit();
        }
        self.out.emit(RoomEvent::JoinClosed { guest });
        if allow {
            self.let_in(id);
        } else {
            self.send(id, &Wire::Denied);
            self.close(id, true);
        }
        Ok(())
    }
}

/// A link's reader: hands each message to the actor until the link ends, then says so. Aborted when the actor
/// closes the link.
async fn read<R: LinkReceiver>(mut receiver: R, id: u64, inbox: mpsc::Sender<(u64, Inbound)>) {
    loop {
        let inbound = match receiver.recv().await {
            Ok(Some(m)) => Inbound::Message(m),
            Ok(None) | Err(_) => Inbound::Closed,
        };
        let closed = matches!(inbound, Inbound::Closed);
        if inbox.send((id, inbound)).await.is_err() || closed {
            return;
        }
    }
}

/// A link's writer: sends what the actor queues, and once the actor drops the queue, closes the link cleanly.
async fn write<S: LinkSender>(mut sender: S, mut queue: mpsc::Receiver<Arc<[u8]>>) {
    while let Some(m) = queue.recv().await {
        if sender.send(&m).await.is_err() {
            // The link is gone; its reader tells the actor.
            return;
        }
    }
    sender.close().await;
}

/// Now, in Unix ms (the clock playback states and pings carry).
fn unix_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
}

fn dup(s: &Secret32) -> Secret32 {
    Secret32::new(*s.expose())
}

fn dup_rekey(r: &Rekey) -> Rekey {
    Rekey {
        at: r.at,
        secret: dup(&r.secret),
        sig: r.sig,
    }
}

fn dup_code(c: &InviteCode) -> InviteCode {
    InviteCode::normalize(c.as_str()).unwrap_or_else(|| unreachable!("a code is normal"))
}

/// The secret to move back to after the chain changed, if the kick whose secret we hold is no longer in it (it was on
/// a branch that lost): the newest kick's in the chain we followed, else the one we entered with (`index.js:1001-1011`).
fn followed<'a>(
    chain: &Chain,
    base: &'a Secret32,
    kicks: &'a HashMap<[u8; 32], Secret32>,
    current: &Secret32,
) -> Option<&'a Secret32> {
    let ours: Vec<&Secret32> = chain
        .entries()
        .iter()
        .filter(|e| matches!(e.op, Op::Kick(_)))
        .filter_map(|e| kicks.get(&e.digest()))
        .collect();
    let same = |s: &Secret32| s.expose() == current.expose();
    if same(base) || ours.iter().any(|s| same(s)) {
        return None;
    }
    Some(ours.last().copied().unwrap_or(base))
}

/// A key's first 12 hex characters, as the app shows it.
fn short(k: &MemberKey) -> String {
    k.as_bytes().iter().take(6).fold(String::new(), |mut s, b| {
        // Writing to a String can't fail.
        let _ = write!(s, "{b:02x}");
        s
    })
}

/// Whether `root` may bring in one more: its listed members plus those still waiting to be listed, under
/// [`MAX_BROUGHT`], and the room under [`MAX_MEMBERS`] counting everyone waiting (`index.js:252-258`).
fn can_bring(s: &RoomState, unlisted_under_root: usize, unlisted: usize, root: &MemberKey) -> bool {
    s.brought(root) + unlisted_under_root < usize::from(MAX_BROUGHT)
        && s.members.len() + unlisted < usize::from(MAX_MEMBERS)
}

/// Whether `me` may let `guest` in now (`index.js:1131-1141`), else the message to show.
/// Who may offer a title: whoever may control playback, the host or anyone in a media-Anyone room (`index.js:124`).
fn may_share(s: &RoomState, who: &MemberKey) -> bool {
    s.host == *who || s.opts.media == MediaPolicy::Anyone
}

fn may_let_in(
    s: &RoomState,
    me: &MemberKey,
    guest: &MemberKey,
    unlisted_under_me: usize,
    unlisted: usize,
) -> Result<(), &'static str> {
    if s.members.contains(guest) {
        return Ok(());
    }
    if s.members.len() >= usize::from(MAX_MEMBERS) {
        return Err(FULL);
    }
    if s.host == *me {
        return Ok(());
    }
    if s.opts.invite == InvitePolicy::HostOnly {
        return Err(ONLY_HOST);
    }
    if !s.members.contains(me) {
        return Err(NOT_LISTED);
    }
    if !can_bring(s, unlisted_under_me, unlisted, &s.root(me)) {
        return Err(AS_MANY);
    }
    Ok(())
}

#[derive(Debug, PartialEq, Eq)]
enum Verdict {
    Accept,
    Refuse,
    /// Accept, closing this older request first.
    Evict(u64),
}

/// What to do with a new join request from `ip`, given the open ones as (order, address, link) sorted by order
/// (`index.js:503-516`): refuse rather than evict, except that a full list makes room by dropping the newer of two
/// requests from one address.
fn request_verdict(
    pending: &[(u64, Option<IpAddr>, u64)],
    ip: Option<IpAddr>,
    last: Option<Instant>,
    now: Instant,
) -> Verdict {
    if last.is_some_and(|l| now.duration_since(l) < REQUEST_INTERVAL) {
        return Verdict::Refuse;
    }
    let from = |ip: Option<IpAddr>| pending.iter().filter(move |(_, i, _)| *i == ip);
    if from(ip).count() >= MAX_PENDING_PER_ADDRESS {
        return Verdict::Refuse;
    }
    if pending.len() < MAX_PENDING {
        return Verdict::Accept;
    }
    pending
        .iter()
        .find(|(_, i, _)| from(*i).count() >= MAX_PENDING_PER_ADDRESS)
        .and_then(|(_, i, _)| from(*i).next_back())
        .map_or(Verdict::Refuse, |(_, _, id)| Verdict::Evict(*id))
}

#[cfg(test)]
#[allow(clippy::unwrap_used, reason = "tests")]
mod tests {
    use std::net::Ipv4Addr;

    use cv_room_protocol::ledger::{MediaPolicy, TakeoverProof};

    use super::*;

    fn signer(n: u16) -> SigningKey {
        let mut seed = [7u8; 32];
        seed[..2].copy_from_slice(&n.to_be_bytes());
        SigningKey::from_bytes(&seed)
    }

    fn room(invite: InvitePolicy, members: u16) -> Chain {
        let host = signer(0);
        let mut chain = Chain::create(
            &host,
            RoomId([1; 32]),
            RoomOptions {
                invite,
                media: MediaPolicy::HostOnly,
            },
        );
        for n in 1..members {
            let key = MemberKey::of(&signer(n));
            chain = chain.append(&host, Op::Add { key, via: None }).unwrap();
        }
        chain
    }

    #[test]
    fn who_may_let_in() {
        let (host, m1, guest) = (
            MemberKey::of(&signer(0)),
            MemberKey::of(&signer(1)),
            MemberKey::of(&signer(500)),
        );
        let stranger = MemberKey::of(&signer(501));
        let anyone = room(InvitePolicy::Anyone, 2);
        let s = anyone.state();
        assert_eq!(may_let_in(s, &host, &guest, 0, 0), Ok(()));
        assert_eq!(may_let_in(s, &m1, &guest, 0, 0), Ok(()));
        assert_eq!(may_let_in(s, &stranger, &guest, 0, 0), Err(NOT_LISTED));
        assert_eq!(
            may_let_in(s, &m1, &guest, 8, 8),
            Err(AS_MANY),
            "share counts the unlisted"
        );
        assert_eq!(may_let_in(s, &m1, &guest, 7, 7), Ok(()));
        assert_eq!(
            may_let_in(s, &m1, &guest, 0, 62),
            Err(AS_MANY),
            "the room cap counts the unlisted"
        );
        assert_eq!(may_let_in(s, &m1, &m1, 8, 8), Ok(()), "a listed key comes back");
        let host_only = room(InvitePolicy::HostOnly, 2);
        assert_eq!(may_let_in(host_only.state(), &m1, &guest, 0, 0), Err(ONLY_HOST));
        assert_eq!(may_let_in(host_only.state(), &host, &guest, 0, 0), Ok(()));
        let full = room(InvitePolicy::Anyone, MAX_MEMBERS);
        assert_eq!(may_let_in(full.state(), &host, &guest, 0, 0), Err(FULL));
        assert_eq!(may_let_in(full.state(), &host, &m1, 0, 0), Ok(()));
    }

    #[test]
    fn a_members_share_counts_listed_and_waiting() {
        let host = signer(0);
        let mut chain = room(InvitePolicy::Anyone, 2);
        let m1 = MemberKey::of(&signer(1));
        for n in 10..17 {
            chain = chain
                .append(
                    &host,
                    Op::Add {
                        key: MemberKey::of(&signer(n)),
                        via: Some(m1),
                    },
                )
                .unwrap();
        }
        assert!(can_bring(chain.state(), 0, 0, &m1), "7 brought: one more");
        assert!(!can_bring(chain.state(), 1, 1, &m1), "7 brought and one waiting: full");
    }

    #[allow(clippy::unnecessary_wraps, reason = "links' addresses are optional")]
    fn ip(n: u8) -> Option<IpAddr> {
        Some(IpAddr::V4(Ipv4Addr::new(10, 0, 0, n)))
    }

    #[test]
    fn requests_refused_rather_than_evicted() {
        let t = Instant::now();
        let later = t + REQUEST_INTERVAL;
        assert_eq!(request_verdict(&[], ip(1), None, t), Verdict::Accept);
        assert_eq!(
            request_verdict(&[], ip(1), Some(t), t + Duration::from_millis(999)),
            Verdict::Refuse
        );
        assert_eq!(request_verdict(&[], ip(1), Some(t), later), Verdict::Accept);
        let two = [(1, ip(1), 11), (2, ip(1), 12)];
        assert_eq!(
            request_verdict(&two, ip(1), None, t),
            Verdict::Refuse,
            "two per address"
        );
        assert_eq!(request_verdict(&two, ip(2), None, t), Verdict::Accept);
        let spread: Vec<_> = (0..8u8).map(|n| (u64::from(n), ip(n), u64::from(n) + 100)).collect();
        assert_eq!(
            request_verdict(&spread, ip(9), None, t),
            Verdict::Refuse,
            "full, nobody doubled"
        );
        let mut doubled = spread.clone();
        doubled[5] = (5, ip(2), 105);
        doubled[7] = (7, ip(3), 107);
        doubled[6] = (6, ip(3), 106);
        // ip(2) holds orders 2 and 5, ip(3) holds 3, 6 and 7: the first doubled address seen gives up its newest.
        assert_eq!(request_verdict(&doubled, ip(9), None, t), Verdict::Evict(105));
    }

    /// A member that followed a kick on a branch that lost moves back: to the newest kick's secret the winning chain
    /// still has, else to the secret it entered with (`test.js:634-690` in miniature; end to end with takeovers in
    /// slice 9).
    #[test]
    fn the_secret_follows_the_winning_chain() {
        let (host, m1) = (signer(0), signer(1));
        let k2 = MemberKey::of(&signer(2));
        let fork = room(InvitePolicy::HostOnly, 4);
        let s = |n: u8| Secret32::new([n; 32]);
        let base = s(1);
        // The host kicked 2 (we followed: secret 2), then 3; a takeover by 1 kicked 2 on another branch (secret 9).
        let hosts = fork.append(&host, Op::Kick(k2)).unwrap();
        let hosts = hosts.append(&host, Op::Kick(MemberKey::of(&signer(3)))).unwrap();
        let theirs = fork.append(&m1, Op::Succeed(TakeoverProof::Fallback)).unwrap();
        let theirs = theirs.append(&m1, Op::Kick(k2)).unwrap();
        let digest = |c: &Chain| c.entries().last().unwrap().digest();
        let kicks: HashMap<[u8; 32], Secret32> = [(hosts.entries()[4].digest(), s(2)), (digest(&theirs), s(9))].into();
        let to = |chain: &Chain, now: u8| followed(chain, &base, &kicks, &s(now)).map(|x| x.expose()[0]);
        assert_eq!(to(&theirs, 9), None, "on the kick we followed");
        assert_eq!(
            to(&hosts, 9),
            Some(2),
            "the rogue's kick lost: the host's kick we followed"
        );
        assert_eq!(to(&fork, 9), Some(1), "no kick we followed: the secret we entered with");
        assert_eq!(to(&fork, 1), None, "already there");
        assert_eq!(
            to(&hosts, 2),
            None,
            "a later kick we haven't followed yet moves nothing"
        );
        assert_eq!(
            to(&hosts.append(&host, Op::Here).unwrap(), 2),
            None,
            "an entry after it changes nothing"
        );
    }

    #[test]
    fn short_key_is_12_hex() {
        assert_eq!(short(&MemberKey::of(&signer(0))).len(), 12);
    }
}
