//! The room ledger: a hash chain of entries signed with Ed25519 room keys. Replaying it from the first entry gives the
//! room's state: host, options, members in join order, banned keys, invitations, closed. Only the host signs entries,
//! except a takeover ([`Op::Succeed`]), where a listed member replaces a host that is gone, with an election's votes or
//! after a long time without a host. Pure: no network, no clocks, no randomness. The rules are the C++ app's
//! (`p2p/roomstate.js`) one for one, with the changes watch-party PLAN.md section 2.4 lists.

use std::collections::{BTreeMap, BTreeSet};

use blake2::Blake2b;
use blake2::digest::Digest;
use blake2::digest::consts::U32;
use ed25519_dalek::{Signature, Signer, SigningKey, VerifyingKey};
use thiserror::Error;

use crate::codec::{Decode, DecodeError, Encode, Reader, Writer, to_bytes};
use crate::limits::{KEPT, MAX_BROUGHT, MAX_MEMBERS, MAX_OPS, MAX_VOTES};
use crate::names::{ENTRY, prefix};
use crate::roster::{Ballot, Roster, Vote};

/// A room's random id, fixed by its first entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct RoomId(pub [u8; 32]);

/// A member's Ed25519 public key in one room. Only canonical encodings of points that aren't of small order exist, so
/// one key has one value and a weak key (whose signatures say little) is refused when decoded.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct MemberKey([u8; 32]);

impl MemberKey {
    /// The key `bytes` encode, or `None` unless they're a canonical, non-weak Ed25519 public key.
    #[must_use]
    pub fn new(bytes: [u8; 32]) -> Option<Self> {
        let key = VerifyingKey::from_bytes(&bytes).ok()?;
        (!key.is_weak() && key.to_edwards().compress().to_bytes() == bytes).then_some(Self(bytes))
    }

    /// `signer`'s public key.
    #[must_use]
    pub fn of(signer: &SigningKey) -> Self {
        Self(signer.verifying_key().to_bytes())
    }

    /// The key's bytes.
    #[must_use]
    pub fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }
}

/// Who may let people in (C++ `invite`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InvitePolicy {
    /// Any member, within their share (`'all'`).
    Anyone,
    /// Only the host (`'host'`).
    HostOnly,
}

/// Who controls playback (C++ `media`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MediaPolicy {
    /// The host (`'host'`).
    HostOnly,
    /// Anyone, through the host (`'all'`).
    Anyone,
    /// Everyone at their own pace (`'free'`).
    FreePlay,
}

/// A room's options, fixed when it's created.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RoomOptions {
    /// Who may let people in.
    pub invite: InvitePolicy,
    /// Who controls playback.
    pub media: MediaPolicy,
}

/// What an entry does.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Op {
    /// Starts the room; only the first entry.
    Create(RoomOptions),
    /// Lists `key`, let in by `via` (a member, in an [`InvitePolicy::Anyone`] room) or by the host (`None`).
    Add {
        /// The new member.
        key: MemberKey,
        /// The member who let it in.
        via: Option<MemberKey>,
    },
    /// Removes and bans a member and everyone it brought in.
    Kick(MemberKey),
    /// Makes a member the host.
    Handover(MemberKey),
    /// The author, a listed member, takes over from a host that is gone.
    Succeed(TakeoverProof),
    /// The host is still here (answers a takeover).
    Here,
    /// The current invite code's topic, or `None`: invitations closed.
    Invite(Option<[u8; 32]>),
    /// Ends the room: no entry after it.
    Close,
}

/// Why a member may take over.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TakeoverProof {
    /// Votes from a majority of the old host's roster, counted per member the host let in.
    Elected {
        /// The election attempt the votes are for.
        attempt: u32,
        /// The old host's roster.
        roster: Roster,
        /// Exactly the votes the majority needs, at most [`MAX_VOTES`].
        votes: Vec<Vote>,
    },
    /// No host and no majority for a long time; members accept it only on their own clock.
    Fallback,
}

/// One signed entry of the chain.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    /// The room.
    pub room: RoomId,
    /// Its index in the chain.
    pub i: u16,
    /// The previous entry's [`Entry::digest`], zeros for the first.
    pub prev: [u8; 32],
    /// The author.
    pub by: MemberKey,
    /// What it does.
    pub op: Op,
    /// `by`'s signature over `D("entry")` ‖ room ‖ i ‖ prev ‖ by ‖ op.
    pub sig: [u8; 64],
}

impl Entry {
    /// BLAKE2b-256 of the whole encoded entry, signature included: what the next entry's `prev` names, and what
    /// entries are compared by (never the signature alone, which an attacker could re-encode).
    #[must_use]
    pub fn digest(&self) -> [u8; 32] {
        Blake2b::<U32>::digest(to_bytes(self)).into()
    }

    fn signed(&self) -> Vec<u8> {
        signed_message(ENTRY, |w| self.body(w))
    }

    fn body(&self, w: &mut Writer) {
        self.room.encode(w);
        self.i.encode(w);
        self.prev.encode(w);
        self.by.encode(w);
        self.op.encode(w);
    }

    /// Whether every list is within the maximum its field encodes (fields are public, so an entry made in memory may
    /// not be).
    fn fits(&self) -> bool {
        match &self.op {
            Op::Succeed(TakeoverProof::Elected { roster, votes, .. }) => {
                roster.members.len() <= usize::from(MAX_MEMBERS) && votes.len() <= usize::from(MAX_VOTES)
            }
            _ => true,
        }
    }
}

/// Where invitations stand.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Invites {
    /// The code the room was created with.
    First,
    /// The code with this topic.
    Topic([u8; 32]),
    /// Closed.
    Closed,
}

/// The room after an entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RoomState {
    /// The room.
    pub room: RoomId,
    /// Its options.
    pub opts: RoomOptions,
    /// The host.
    pub host: MemberKey,
    /// Members in join order, the host among them: the auto-admit list and the succession order.
    pub members: Vec<MemberKey>,
    /// Kicked keys, never listed again.
    pub banned: Vec<MemberKey>,
    /// Who let each member in, for members a member let in.
    pub via: BTreeMap<MemberKey, MemberKey>,
    /// Invitations.
    pub invites: Invites,
    /// Ended.
    pub closed: bool,
}

impl RoomState {
    /// The member the host let in that `k` descends from (`k` itself if the host let it in).
    #[must_use]
    pub fn root(&self, k: &MemberKey) -> MemberKey {
        // Acyclic: a key's `via` was listed before it.
        let mut k = k;
        while let Some(v) = self.via.get(k) {
            k = v;
        }
        *k
    }

    /// How many members `root` has brought in, directly or through those it brought in.
    #[must_use]
    pub fn brought(&self, root: &MemberKey) -> usize {
        self.members
            .iter()
            .filter(|k| *k != root && self.root(k) == *root)
            .count()
    }

    fn descends(&self, k: &MemberKey, from: &MemberKey) -> bool {
        let mut k = k;
        while let Some(v) = self.via.get(k) {
            if v == from {
                return true;
            }
            k = v;
        }
        false
    }

    /// The roots `keys` descend from: votes count once per root.
    #[must_use]
    pub fn groups<'a>(&self, keys: impl IntoIterator<Item = &'a MemberKey>) -> usize {
        keys.into_iter().map(|k| self.root(k)).collect::<BTreeSet<_>>().len()
    }

    /// The votes an election on a roster listing `members` needs: a majority of its groups (`roomstate.js:72-74`).
    #[must_use]
    pub fn needed(&self, members: &[MemberKey]) -> usize {
        self.groups(members) / 2 + 1
    }
}

/// Why a chain or an op was refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
pub enum LedgerError {
    /// A chain with no entries.
    #[error("the chain is empty")]
    Empty,
    /// More than [`MAX_OPS`] entries, or no room left for this op ([`KEPT`] are reserved).
    #[error("the room is full")]
    Full,
    /// An entry's index or `prev` doesn't follow the entry before it.
    #[error("entry {0} is out of place")]
    Order(u16),
    /// An entry whose signature doesn't verify (strictly) for its author.
    #[error("entry {0} has a bad signature")]
    Signature(u16),
    /// An entry the rules don't allow there (not the host, a bad proof, after close, another room...).
    #[error("entry {0} is not allowed")]
    NotAllowed(u16),
}

/// A valid chain and the state after each entry: only made by [`Chain::create`], [`Chain::replay`] and
/// [`Chain::append`], so never empty and never invalid.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Chain {
    entries: Vec<Entry>,
    states: Vec<RoomState>,
}

impl Chain {
    /// A new room `room` (random bytes from the caller) with `signer` as host.
    #[must_use]
    pub fn create(signer: &SigningKey, room: RoomId, opts: RoomOptions) -> Self {
        let entry = sign_entry(signer, room, 0, [0; 32], Op::Create(opts));
        let state = apply(None, &entry, 0).unwrap_or_else(|_| unreachable!("a create entry is always valid"));
        Self {
            entries: vec![entry],
            states: vec![state],
        }
    }

    /// The chain `entries` make, every entry checked.
    ///
    /// # Errors
    /// [`LedgerError::Empty`], [`LedgerError::Full`] over [`MAX_OPS`], or the first invalid entry's error.
    pub fn replay(entries: Vec<Entry>) -> Result<Self, LedgerError> {
        if entries.is_empty() {
            return Err(LedgerError::Empty);
        }
        if entries.len() > usize::from(MAX_OPS) {
            return Err(LedgerError::Full);
        }
        let mut states: Vec<RoomState> = Vec::with_capacity(entries.len());
        for (n, e) in entries.iter().enumerate() {
            // n < MAX_OPS, which fits.
            let i = u16::try_from(n).map_err(|_| LedgerError::Full)?;
            let before = states.last().zip(n.checked_sub(1).and_then(|p| entries.get(p)));
            states.push(apply(before, e, i)?);
        }
        Ok(Self { entries, states })
    }

    /// This chain with `op` signed by `signer` appended. The last [`KEPT`] entries are only for kicks, closing,
    /// hand-overs and takeovers.
    ///
    /// # Errors
    /// [`LedgerError::Full`], or [`LedgerError::NotAllowed`] if the rules refuse `op` from `signer` here.
    pub fn append(&self, signer: &SigningKey, op: Op) -> Result<Self, LedgerError> {
        let kept = matches!(op, Op::Kick(_) | Op::Close | Op::Handover(_) | Op::Succeed(_));
        let room = usize::from(MAX_OPS) - if kept { 0 } else { usize::from(KEPT) };
        if self.entries.len() >= room {
            return Err(LedgerError::Full);
        }
        let i = u16::try_from(self.entries.len()).map_err(|_| LedgerError::Full)?;
        let last = self.last();
        let entry = sign_entry(signer, last.room, i, last.digest(), op);
        let state = apply(Some((self.state(), last)), &entry, i)?;
        let mut next = self.clone();
        next.entries.push(entry);
        next.states.push(state);
        Ok(next)
    }

    /// The entries.
    #[must_use]
    pub fn entries(&self) -> &[Entry] {
        &self.entries
    }

    /// The state after the last entry.
    #[must_use]
    pub fn state(&self) -> &RoomState {
        self.states
            .last()
            .unwrap_or_else(|| unreachable!("a chain is never empty"))
    }

    /// The state after entry `i`.
    #[must_use]
    pub fn state_at(&self, i: usize) -> Option<&RoomState> {
        self.states.get(i)
    }

    /// The member the host let in that `k` descends from.
    #[must_use]
    pub fn root(&self, k: &MemberKey) -> MemberKey {
        self.state().root(k)
    }

    /// How many members `root` has brought in.
    #[must_use]
    pub fn brought(&self, root: &MemberKey) -> usize {
        self.state().brought(root)
    }

    fn last(&self) -> &Entry {
        self.entries
            .last()
            .unwrap_or_else(|| unreachable!("a chain is never empty"))
    }
}

impl Encode for Chain {
    fn encode(&self, w: &mut Writer) {
        w.list(&self.entries, MAX_OPS);
    }
}

/// A chain as sent: decode it, then [`Chain::replay`] it.
impl Decode for Vec<Entry> {
    fn decode(r: &mut Reader<'_>) -> Result<Self, DecodeError> {
        r.list(MAX_OPS)
    }
}

/// Which of two chains of one room to keep.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Choice {
    /// Ours; `send_back` when theirs lacks entries we have.
    Ours {
        /// Send ours to whoever sent theirs.
        send_back: bool,
    },
    /// Theirs, which first differs from ours at entry `from`.
    Theirs {
        /// The first entry that differs.
        from: usize,
    },
    /// The host of that moment signed two different entries at one index: keep ours (seen first). The key is the
    /// host's, not the relaying member's.
    Equivocation {
        /// The host that signed both.
        by: MemberKey,
    },
    /// Theirs is another room's.
    OtherRoom,
}

/// The fork rule (`roomstate.js:209-240`), the same from both sides. At the first entry that differs: an extension
/// wins; two entries by the host of that moment are an equivocation (ours stays); else an elected takeover beats the
/// host's entry, which beats a fallback, whatever is built on the weaker one; two elected takeovers: the later
/// attempt; then the member earlier in the list, then the lower digest.
#[must_use]
pub fn choose(mine: &Chain, theirs: &Chain) -> Choice {
    let d = mine
        .entries
        .iter()
        .zip(&theirs.entries)
        .take_while(|(a, b)| a.digest() == b.digest())
        .count();
    if d == 0 {
        return Choice::OtherRoom;
    }
    if d == theirs.entries.len() {
        return Choice::Ours {
            send_back: d < mine.entries.len(),
        };
    }
    if d == mine.entries.len() {
        return Choice::Theirs { from: d };
    }
    let (Some(before), Some(a), Some(b)) = (theirs.states.get(d - 1), mine.entries.get(d), theirs.entries.get(d))
    else {
        unreachable!("d is within both chains")
    };
    let theirs_win = |wins: bool| {
        if wins {
            Choice::Theirs { from: d }
        } else {
            Choice::Ours { send_back: true }
        }
    };
    let (sa, sb) = (strength(before, a), strength(before, b));
    if sa == Strength::Host && sb == Strength::Host {
        return Choice::Equivocation { by: a.by };
    }
    if sa != sb {
        return theirs_win(sb > sa);
    }
    if let (Some(x), Some(y)) = (attempt(a), attempt(b))
        && x != y
    {
        return theirs_win(y > x);
    }
    let index = |e: &Entry| before.members.iter().position(|k| *k == e.by);
    let (ia, ib) = (index(a), index(b));
    theirs_win(ib < ia || (ib == ia && b.digest() < a.digest()))
}

/// How strongly an entry holds at a fork, weakest first.
#[derive(Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Strength {
    Fallback,
    Host,
    Elected,
}

fn strength(before: &RoomState, e: &Entry) -> Strength {
    match e.op {
        _ if e.by == before.host => Strength::Host,
        Op::Succeed(TakeoverProof::Fallback) => Strength::Fallback,
        _ => Strength::Elected,
    }
}

fn attempt(e: &Entry) -> Option<u32> {
    match &e.op {
        Op::Succeed(TakeoverProof::Elected { attempt, .. }) => Some(*attempt),
        _ => None,
    }
}

fn sign_entry(signer: &SigningKey, room: RoomId, i: u16, prev: [u8; 32], op: Op) -> Entry {
    let mut e = Entry {
        room,
        i,
        prev,
        by: MemberKey::of(signer),
        op,
        sig: [0; 64],
    };
    if e.fits() {
        e.sig = sign(signer, &e.signed());
    }
    e
}

/// The state after entry `e` at index `i`, given the state and entry before it (`None` for the first entry)
/// (`roomstate.js:98-146`).
fn apply(before: Option<(&RoomState, &Entry)>, e: &Entry, i: u16) -> Result<RoomState, LedgerError> {
    let refused = Err(LedgerError::NotAllowed(i));
    if !e.fits() {
        return refused;
    }
    if e.i != i || e.prev != before.map_or([0; 32], |(_, prev)| prev.digest()) {
        return Err(LedgerError::Order(i));
    }
    if !verify(&e.by, &e.signed(), &e.sig) {
        return Err(LedgerError::Signature(i));
    }
    let Some((s, _)) = before else {
        let Op::Create(opts) = e.op else { return refused };
        return Ok(RoomState {
            room: e.room,
            opts,
            host: e.by,
            members: vec![e.by],
            banned: Vec::new(),
            via: BTreeMap::new(),
            invites: Invites::First,
            closed: false,
        });
    };
    if s.closed || e.room != s.room {
        return refused;
    }
    let by_host = e.by == s.host;
    let member = |k: &MemberKey| *k != s.host && s.members.contains(k);
    let mut next = s.clone();
    match &e.op {
        Op::Create(_) => return refused,
        Op::Add { key, via } => {
            if !by_host || s.members.contains(key) || s.banned.contains(key) {
                return refused;
            }
            if s.members.len() >= usize::from(MAX_MEMBERS) {
                return refused;
            }
            if let Some(via) = via {
                if s.opts.invite != InvitePolicy::Anyone
                    || !s.members.contains(via)
                    || s.brought(&s.root(via)) >= usize::from(MAX_BROUGHT)
                {
                    return refused;
                }
                next.via.insert(*key, *via);
            }
            next.members.push(*key);
        }
        // With everyone they brought in, so a kick can't be undone by keys they made (never the host).
        Op::Kick(key) => {
            if !by_host || !member(key) {
                return refused;
            }
            let (out, kept): (Vec<_>, Vec<_>) = s
                .members
                .iter()
                .partition(|k| **k != s.host && (*k == key || s.descends(k, key)));
            next.members = kept;
            next.banned.extend(out);
        }
        Op::Invite(topic) => {
            if !by_host {
                return refused;
            }
            next.invites = topic.map_or(Invites::Closed, Invites::Topic);
        }
        Op::Handover(key) => {
            if !by_host || !member(key) {
                return refused;
            }
            next.host = *key;
        }
        // The old host moves to the end of the list: back as an ordinary member if it returns.
        Op::Succeed(proof) => {
            let proven = match proof {
                TakeoverProof::Fallback => true,
                TakeoverProof::Elected { attempt, roster, votes } => elected(s, e, i, *attempt, roster, votes),
            };
            if by_host || !s.members.contains(&e.by) || !proven {
                return refused;
            }
            next.members.retain(|k| *k != s.host);
            next.members.push(s.host);
            next.host = e.by;
        }
        Op::Here => {
            if !by_host {
                return refused;
            }
        }
        Op::Close => {
            if !by_host {
                return refused;
            }
            next.closed = true;
        }
    }
    Ok(next)
}

/// Whether takeover `e` at `i` carries votes from a majority of the old host's roster, each for `e`'s author, this
/// attempt and this roster (`roomstate.js:150-162`, plus the roster's `seq` and no more votes than needed).
fn elected(s: &RoomState, e: &Entry, i: u16, attempt: u32, roster: &Roster, votes: &[Vote]) -> bool {
    if !roster.valid_for(s) || !roster.members.contains(&e.by) {
        return false;
    }
    let ballot = Ballot {
        room: s.room,
        host: s.host,
        i,
        attempt,
        roster_seq: roster.seq,
        candidate: e.by,
    };
    let mut counted = BTreeSet::new();
    for v in votes {
        if !roster.members.contains(&v.by) || !counted.insert(v.by) || !v.verify(&ballot) {
            return false;
        }
    }
    let needed = s.needed(&roster.members);
    // New: no more votes than needed, so a proof (and the worst-case chain) stays small.
    votes.len() <= needed && s.groups(&counted) >= needed
}

/// The bytes signed in `domain`: its prefix, then what `body` writes.
pub(crate) fn signed_message(domain: &str, body: impl FnOnce(&mut Writer)) -> Vec<u8> {
    let mut w = Writer::new();
    w.bytes(&prefix(domain));
    body(&mut w);
    w.into_bytes()
}

pub(crate) fn sign(signer: &SigningKey, message: &[u8]) -> [u8; 64] {
    signer.sign(message).to_bytes()
}

/// Whether `sig` is `key`'s signature on `message`, refusing non-canonical signatures and weak keys.
pub(crate) fn verify(key: &MemberKey, message: &[u8], sig: &[u8; 64]) -> bool {
    VerifyingKey::from_bytes(&key.0).is_ok_and(|k| k.verify_strict(message, &Signature::from_bytes(sig)).is_ok())
}

impl Encode for RoomId {
    fn encode(&self, w: &mut Writer) {
        self.0.encode(w);
    }
}

impl Decode for RoomId {
    fn decode(r: &mut Reader<'_>) -> Result<Self, DecodeError> {
        r.array().map(Self)
    }
}

impl Encode for MemberKey {
    fn encode(&self, w: &mut Writer) {
        self.0.encode(w);
    }
}

impl Decode for MemberKey {
    fn decode(r: &mut Reader<'_>) -> Result<Self, DecodeError> {
        Self::new(r.array()?).ok_or(DecodeError::Value)
    }
}

impl Encode for RoomOptions {
    fn encode(&self, w: &mut Writer) {
        let invite: u8 = match self.invite {
            InvitePolicy::Anyone => 0,
            InvitePolicy::HostOnly => 1,
        };
        let media: u8 = match self.media {
            MediaPolicy::HostOnly => 0,
            MediaPolicy::Anyone => 1,
            MediaPolicy::FreePlay => 2,
        };
        invite.encode(w);
        media.encode(w);
    }
}

impl Decode for RoomOptions {
    fn decode(r: &mut Reader<'_>) -> Result<Self, DecodeError> {
        let invite = match u8::decode(r)? {
            0 => InvitePolicy::Anyone,
            1 => InvitePolicy::HostOnly,
            tag => return Err(DecodeError::Tag(tag)),
        };
        let media = match u8::decode(r)? {
            0 => MediaPolicy::HostOnly,
            1 => MediaPolicy::Anyone,
            2 => MediaPolicy::FreePlay,
            tag => return Err(DecodeError::Tag(tag)),
        };
        Ok(Self { invite, media })
    }
}

impl Encode for Op {
    fn encode(&self, w: &mut Writer) {
        match self {
            Op::Create(opts) => {
                0u8.encode(w);
                opts.encode(w);
            }
            Op::Add { key, via } => {
                1u8.encode(w);
                key.encode(w);
                via.encode(w);
            }
            Op::Kick(key) => {
                2u8.encode(w);
                key.encode(w);
            }
            Op::Handover(key) => {
                3u8.encode(w);
                key.encode(w);
            }
            Op::Succeed(TakeoverProof::Elected { attempt, roster, votes }) => {
                4u8.encode(w);
                0u8.encode(w);
                attempt.encode(w);
                roster.encode(w);
                w.list(votes, MAX_VOTES);
            }
            Op::Succeed(TakeoverProof::Fallback) => {
                4u8.encode(w);
                1u8.encode(w);
            }
            Op::Here => 5u8.encode(w),
            Op::Invite(topic) => {
                6u8.encode(w);
                topic.encode(w);
            }
            Op::Close => 7u8.encode(w),
        }
    }
}

impl Decode for Op {
    fn decode(r: &mut Reader<'_>) -> Result<Self, DecodeError> {
        Ok(match u8::decode(r)? {
            0 => Op::Create(Decode::decode(r)?),
            1 => Op::Add {
                key: Decode::decode(r)?,
                via: Decode::decode(r)?,
            },
            2 => Op::Kick(Decode::decode(r)?),
            3 => Op::Handover(Decode::decode(r)?),
            4 => Op::Succeed(match u8::decode(r)? {
                0 => TakeoverProof::Elected {
                    attempt: Decode::decode(r)?,
                    roster: Decode::decode(r)?,
                    votes: r.list(MAX_VOTES)?,
                },
                1 => TakeoverProof::Fallback,
                tag => return Err(DecodeError::Tag(tag)),
            }),
            5 => Op::Here,
            6 => Op::Invite(Decode::decode(r)?),
            7 => Op::Close,
            tag => return Err(DecodeError::Tag(tag)),
        })
    }
}

impl Encode for Entry {
    fn encode(&self, w: &mut Writer) {
        self.body(w);
        self.sig.encode(w);
    }
}

impl Decode for Entry {
    fn decode(r: &mut Reader<'_>) -> Result<Self, DecodeError> {
        Ok(Self {
            room: Decode::decode(r)?,
            i: Decode::decode(r)?,
            prev: Decode::decode(r)?,
            by: Decode::decode(r)?,
            op: Decode::decode(r)?,
            sig: Decode::decode(r)?,
        })
    }
}

#[cfg(test)]
#[allow(clippy::indexing_slicing, reason = "tests patch known entries of known chains")]
mod tests {
    use proptest::prelude::*;

    use super::*;
    use crate::codec::from_bytes;
    use crate::limits::MAX_MESSAGE;

    // test.js's kH, kA, kB.
    const H: u8 = 1;
    const A: u8 = 2;
    const B: u8 = 3;
    const ROOM: RoomId = RoomId([7; 32]);

    /// Fixed keys: seed `n` repeated.
    fn key(n: u8) -> SigningKey {
        SigningKey::from_bytes(&[n; 32])
    }

    fn pk(n: u8) -> MemberKey {
        MemberKey::of(&key(n))
    }

    fn opts(invite: InvitePolicy) -> RoomOptions {
        RoomOptions {
            invite,
            media: MediaPolicy::HostOnly,
        }
    }

    fn add(n: u8) -> Op {
        Op::Add { key: pk(n), via: None }
    }

    fn add_via(n: u8, via: u8) -> Op {
        Op::Add {
            key: pk(n),
            via: Some(pk(via)),
        }
    }

    fn room(invite: InvitePolicy, members: &[u8]) -> Chain {
        members
            .iter()
            .fold(Chain::create(&key(H), ROOM, opts(invite)), |c, &n| {
                c.append(&key(H), add(n)).unwrap()
            })
    }

    /// test.js's `c`: H's host-only room with A and B.
    fn base() -> Chain {
        room(InvitePolicy::HostOnly, &[A, B])
    }

    fn by(c: &Chain, n: u8, op: Op) -> Chain {
        c.append(&key(n), op).unwrap()
    }

    #[allow(clippy::needless_pass_by_value, reason = "takes what append returns, as is")]
    fn refused(r: Result<Chain, LedgerError>) -> bool {
        matches!(r, Err(LedgerError::NotAllowed(_)))
    }

    /// A roster of `members` signed by `signer` (the host, unless testing forgeries).
    fn roster(signer: u8, seq: u64, members: &[u8]) -> Roster {
        Roster::sign(&key(signer), &ROOM, seq, members.iter().map(|&n| pk(n)).collect())
    }

    /// `voter`'s vote for a takeover by `candidate` as the next entry of `c`.
    fn vote(c: &Chain, voter: u8, candidate: u8, attempt: u32, roster_seq: u64) -> Vote {
        Vote::sign(
            &key(voter),
            &Ballot {
                room: ROOM,
                host: c.state().host,
                i: u16::try_from(c.entries().len()).unwrap(),
                attempt,
                roster_seq,
                candidate: pk(candidate),
            },
        )
    }

    fn elect(c: &Chain, candidate: u8, attempt: u32, roster: Roster, votes: Vec<Vote>) -> Result<Chain, LedgerError> {
        c.append(
            &key(candidate),
            Op::Succeed(TakeoverProof::Elected { attempt, roster, votes }),
        )
    }

    fn fallback(c: &Chain, n: u8) -> Chain {
        by(c, n, Op::Succeed(TakeoverProof::Fallback))
    }

    fn wins(mine: &Chain, theirs: &Chain) -> bool {
        matches!(choose(mine, theirs), Choice::Theirs { .. })
    }

    fn replay_bytes(bytes: &[u8]) -> Result<Chain, LedgerError> {
        Chain::replay(from_bytes::<Vec<Entry>>(bytes).map_err(|_| LedgerError::Empty)?)
    }

    /// Found by the op-sequence proptest: a host that was brought in by the member it kicks stays the host.
    #[test]
    fn a_kick_never_removes_the_host_even_one_the_kicked_member_brought_in() {
        let c = room(InvitePolicy::Anyone, &[]);
        let c = by(&c, H, add_via(A, H));
        let c = by(&c, H, Op::Handover(pk(A)));
        let c = by(&c, A, Op::Kick(pk(H)));
        assert_eq!(c.state().host, pk(A));
        assert_eq!(c.state().members, vec![pk(A)]);
        assert_eq!(c.state().banned, vec![pk(H)]);
    }

    #[test]
    fn only_the_host_adds_and_kicks_and_never_itself() {
        let c = base();
        assert!(refused(c.append(&key(A), add(9))), "a member signed an add");
        assert!(refused(c.append(&key(H), Op::Kick(pk(H)))), "the host kicked itself");
        assert!(refused(c.append(&key(A), Op::Kick(pk(B)))), "a member kicked someone");
        assert!(refused(c.append(&key(H), Op::Kick(pk(9)))), "kicked a non-member");
        let kicked = by(&c, H, Op::Kick(pk(A)));
        assert_eq!(kicked.state().members, [pk(H), pk(B)]);
        assert_eq!(kicked.state().banned, [pk(A)]);
        assert!(refused(kicked.append(&key(H), add(A))), "a banned key added again");
        assert!(refused(c.append(&key(H), add(A))), "a listed key added twice");
    }

    #[test]
    fn the_first_entry_creates_and_only_it() {
        let c = base();
        assert_eq!(c.state().members, [pk(H), pk(A), pk(B)]);
        assert_eq!(
            (c.state().host, c.state().room, c.state().invites),
            (pk(H), ROOM, Invites::First)
        );
        assert!(
            refused(c.append(&key(H), Op::Create(opts(InvitePolicy::Anyone)))),
            "a second create"
        );
        let not_create = sign_entry(&key(H), ROOM, 0, [0; 32], Op::Here);
        assert_eq!(Chain::replay(vec![not_create]), Err(LedgerError::NotAllowed(0)));
        assert_eq!(Chain::replay(Vec::new()), Err(LedgerError::Empty));
    }

    #[test]
    fn changed_entries_and_options_fail() {
        let c = base();
        let mut forged = c.entries().to_vec();
        forged[1].op = add(9);
        assert_eq!(
            Chain::replay(forged),
            Err(LedgerError::Signature(1)),
            "a changed entry still verified"
        );
        let mut reopened = c.entries().to_vec();
        reopened[0].op = Op::Create(opts(InvitePolicy::Anyone));
        assert_eq!(
            Chain::replay(reopened),
            Err(LedgerError::Signature(0)),
            "options changed after signing"
        );
        // Signed by the host, but not where they claim to be.
        let mut moved = c.entries().to_vec();
        moved.swap(1, 2);
        assert_eq!(Chain::replay(moved), Err(LedgerError::Order(1)));
        let mut entries = c.entries().to_vec();
        entries.push(sign_entry(&key(H), ROOM, 3, [1; 32], Op::Here));
        assert_eq!(Chain::replay(entries), Err(LedgerError::Order(3)), "prev mismatch");
        // Another room's entry, signed by the same host, linked into this chain.
        let mut entries = c.entries().to_vec();
        entries.push(sign_entry(
            &key(H),
            RoomId([8; 32]),
            3,
            c.entries()[2].digest(),
            Op::Here,
        ));
        assert_eq!(
            Chain::replay(entries),
            Err(LedgerError::NotAllowed(3)),
            "another room's entry"
        );
    }

    /// S + L: the same signature encoded a second way (the malleability `verify_strict` refuses).
    #[test]
    fn a_malleated_signature_is_refused() {
        const L: [u8; 32] = [
            0xed, 0xd3, 0xf5, 0x5c, 0x1a, 0x63, 0x12, 0x58, 0xd6, 0x9c, 0xf7, 0xa2, 0xde, 0xf9, 0xde, 0x14, 0, 0, 0, 0,
            0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0x10,
        ];
        let mut entries = base().entries().to_vec();
        let mut carry = 0u16;
        for (s, l) in entries[2].sig[32..].iter_mut().zip(L) {
            let sum = u16::from(*s) + u16::from(l) + carry;
            *s = sum.to_le_bytes()[0];
            carry = sum >> 8;
        }
        assert_eq!(carry, 0, "S + L fits in 32 bytes");
        assert_eq!(Chain::replay(entries), Err(LedgerError::Signature(2)));
    }

    #[test]
    fn a_takeover_needs_proof() {
        let c = base();
        assert!(
            refused(elect(&c, A, 0, roster(H, 1, &[A, B]), Vec::new())),
            "a takeover without votes"
        );
        assert!(
            refused(c.append(&key(9), Op::Succeed(TakeoverProof::Fallback))),
            "a stranger took over"
        );
        assert!(
            refused(c.append(&key(H), Op::Succeed(TakeoverProof::Fallback))),
            "the host took over from itself"
        );
    }

    #[test]
    fn two_fallbacks_the_earlier_member_wins_from_both_sides() {
        let c = base();
        let (by_a, by_b) = (fallback(&c, A), fallback(&c, B));
        assert!(wins(&by_b, &by_a) && !wins(&by_a, &by_b), "succession fork");
        assert_eq!(choose(&by_a, &by_b), Choice::Ours { send_back: true });
    }

    #[test]
    fn the_host_beats_a_fallback_and_a_takeover_moves_it_to_the_end() {
        let c = base();
        let (by_a, here) = (fallback(&c, A), by(&c, H, Op::Here));
        assert!(wins(&by_a, &here) && !wins(&here, &by_a), "host loses to a takeover");
        assert_eq!(by_a.state().host, pk(A));
        assert_eq!(
            by_a.state().members,
            [pk(A), pk(B), pk(H)],
            "old host not moved to the end"
        );
    }

    #[test]
    fn nothing_after_close() {
        let closed = by(&base(), H, Op::Close);
        assert!(closed.state().closed);
        assert!(refused(closed.append(&key(H), add(9))), "an op after close");
        assert!(refused(closed.append(&key(H), Op::Close)));
        assert!(refused(closed.append(&key(A), Op::Succeed(TakeoverProof::Fallback))));
    }

    #[test]
    fn another_rooms_chain_is_not_mixed_in() {
        let other = Chain::create(&key(H), ROOM, opts(InvitePolicy::Anyone));
        assert_eq!(choose(&base(), &other), Choice::OtherRoom);
        assert_eq!(choose(&other, &base()), Choice::OtherRoom);
    }

    #[test]
    fn choose_takes_an_extension_and_sends_ours_to_a_shorter_one() {
        let (c, longer) = (base(), by(&base(), H, Op::Here));
        assert_eq!(choose(&c, &longer), Choice::Theirs { from: 3 });
        assert_eq!(choose(&longer, &c), Choice::Ours { send_back: true });
        assert_eq!(choose(&c, &c), Choice::Ours { send_back: false });
    }

    #[test]
    fn wrong_bytes_are_refused() {
        let bytes = to_bytes(&base());
        for len in 0..bytes.len() {
            assert!(from_bytes::<Vec<Entry>>(&bytes[..len]).is_err(), "cut at {len}");
        }
        let entry = to_bytes(&base().entries()[1]);
        // room 32, i 2, prev 32, by 32, then the op's tag; an add's key, then its `via` tag.
        let op = 98;
        assert_eq!(entry[op], 1, "the add tag");
        let mut bad = entry.clone();
        bad[op] = 8;
        assert_eq!(from_bytes::<Entry>(&bad), Err(DecodeError::Tag(8)));
        let mut bad = entry.clone();
        bad[op + 33] = 2;
        assert_eq!(from_bytes::<Entry>(&bad), Err(DecodeError::Tag(2)));
        // The identity point (a weak key) as the author.
        let mut weak = entry.clone();
        weak[66..98].copy_from_slice(&identity());
        assert_eq!(from_bytes::<Entry>(&weak), Err(DecodeError::Value));
        let mut bad = to_bytes(&fallback(&base(), A).entries()[3]);
        bad[op + 1] = 2;
        assert_eq!(from_bytes::<Entry>(&bad), Err(DecodeError::Tag(2)), "proof tag");
    }

    fn identity() -> [u8; 32] {
        let mut bytes = [0; 32];
        bytes[0] = 1;
        bytes
    }

    #[test]
    fn member_keys_are_canonical_and_never_weak() {
        assert_eq!(MemberKey::new(*pk(A).as_bytes()), Some(pk(A)));
        // Small order: the identity (y = 1) and the point of order 2 (y = -1).
        let mut minus_one = [0xff; 32];
        minus_one[0] = 0xec;
        minus_one[31] = 0x7f;
        for weak in [identity(), minus_one] {
            assert!(VerifyingKey::from_bytes(&weak).is_ok_and(|k| k.is_weak()));
            assert_eq!(MemberKey::new(weak), None);
        }
        // y + p for small y: the decoder reduces it, a second encoding of a valid key.
        let mut found = 0;
        for y in 2u8..19 {
            for sign in [0, 0x80] {
                let mut bytes = [0xff; 32];
                bytes[0] = 0xed + y;
                bytes[31] = 0x7f | sign;
                if VerifyingKey::from_bytes(&bytes).is_ok_and(|k| !k.is_weak()) {
                    found += 1;
                    assert_eq!(MemberKey::new(bytes), None, "non-canonical encoding of y = {y}");
                }
            }
        }
        assert!(found > 0, "no non-canonical encoding to test");
        assert_eq!(from_bytes::<MemberKey>(&minus_one), Err(DecodeError::Value));
    }

    #[test]
    fn host_equivocation_keeps_the_first_and_names_the_host() {
        let c = base();
        let handed = by(&c, H, Op::Handover(pk(A)));
        let undone = by(&c, H, add(9));
        assert_eq!(handed.state().host, pk(A));
        assert_eq!(choose(&handed, &undone), Choice::Equivocation { by: pk(H) });
        assert_eq!(choose(&undone, &handed), Choice::Equivocation { by: pk(H) });
    }

    #[test]
    fn a_built_on_takeover_loses_to_the_present_host_and_its_kick() {
        let c = base();
        let built_on = by(&fallback(&c, A), A, Op::Here);
        let here = by(&c, H, Op::Here);
        assert!(
            wins(&built_on, &here) && !wins(&here, &built_on),
            "a built-on takeover beat the host"
        );
        let kick = by(&c, H, Op::Kick(pk(A)));
        assert!(wins(&built_on, &kick), "a built-on takeover beat the host's kick");
    }

    #[test]
    fn a_majority_elects_and_one_vote_of_two_doesnt() {
        let c = base();
        let r = roster(H, 1, &[A, B]);
        assert!(
            refused(elect(&c, A, 0, r.clone(), vec![vote(&c, A, A, 0, 1)])),
            "one vote of two elected"
        );
        let elected = elect(&c, A, 0, r, vec![vote(&c, A, A, 0, 1), vote(&c, B, A, 0, 1)]).unwrap();
        assert_eq!(elected.state().host, pk(A), "a majority did not elect");
        assert_eq!(elected.state().members, [pk(A), pk(B), pk(H)]);
    }

    #[test]
    fn votes_for_another_candidate_attempt_entry_or_roster_dont_count() {
        let c = base();
        let r = roster(H, 5, &[A, B]);
        let with = |second: Vote| elect(&c, A, 0, r.clone(), vec![vote(&c, A, A, 0, 5), second]);
        assert!(with(vote(&c, B, A, 0, 5)).is_ok());
        assert!(refused(with(vote(&c, B, B, 0, 5))), "a vote for someone else counted");
        assert!(
            refused(with(vote(&c, B, A, 1, 5))),
            "a vote from another attempt counted"
        );
        assert!(
            refused(with(vote(&c, B, A, 0, 4))),
            "a vote for an older roster seq counted"
        );
        let next = by(&c, H, Op::Here);
        assert!(
            refused(with(vote(&next, B, A, 0, 5))),
            "a vote for another entry counted"
        );
        assert!(refused(with(vote(&c, A, A, 0, 5))), "one voter counted twice");
        assert!(
            refused(with(vote(&c, 9, A, 0, 5))),
            "a vote from off the roster counted"
        );
    }

    #[test]
    fn a_roster_the_host_didnt_sign_or_that_lists_non_members_is_refused() {
        let c = base();
        let votes = vec![vote(&c, A, A, 0, 1), vote(&c, B, A, 0, 1)];
        let with = |r: Roster| elect(&c, A, 0, r, votes.clone());
        assert!(with(roster(H, 1, &[A, B])).is_ok());
        assert!(refused(with(roster(A, 1, &[A, B]))), "a roster the host never signed");
        assert!(refused(with(roster(H, 1, &[A, B, H]))), "a roster listing the host");
        assert!(refused(with(roster(H, 1, &[A, B, 9]))), "a roster listing a non-member");
        assert!(
            refused(with(roster(H, 1, &[A, B, B]))),
            "a roster listing a member twice"
        );
        assert!(refused(with(roster(H, 1, &[B]))), "the candidate isn't on the roster");
        let mut changed = roster(H, 1, &[A, B]);
        changed.members.pop();
        assert!(refused(with(changed)), "a roster changed after signing");
    }

    #[test]
    fn extra_votes_beyond_the_majority_are_refused() {
        let c = room(InvitePolicy::HostOnly, &[A, B, 4]);
        let r = roster(H, 1, &[A, B, 4]);
        let votes = |vs: &[u8]| vs.iter().map(|&v| vote(&c, v, A, 0, 1)).collect();
        assert!(
            elect(&c, A, 0, r.clone(), votes(&[A, B])).is_ok(),
            "two of three groups"
        );
        assert!(
            refused(elect(&c, A, 0, r, votes(&[A, B, 4]))),
            "three votes where two were needed"
        );
    }

    #[test]
    fn an_election_beats_the_host_and_any_fallback() {
        let c = base();
        let elected = elect(
            &c,
            A,
            0,
            roster(H, 1, &[A, B]),
            vec![vote(&c, A, A, 0, 1), vote(&c, B, A, 0, 1)],
        )
        .unwrap();
        let here = by(&c, H, Op::Here);
        assert!(
            wins(&here, &elected) && !wins(&elected, &here),
            "the host beat an election"
        );
        assert!(
            wins(&fallback(&c, A), &elected) && wins(&fallback(&c, B), &elected),
            "a fallback beat an election"
        );
        assert!(!wins(&elected, &fallback(&c, B)));
    }

    #[test]
    fn two_elections_the_later_attempt_then_the_earlier_member_then_the_lower_digest_wins() {
        let c = room(InvitePolicy::HostOnly, &[A, B, 4]);
        let r = roster(H, 1, &[A, B, 4]);
        let run = |candidate: u8, attempt: u32, voters: [u8; 2]| {
            let votes = voters.iter().map(|&v| vote(&c, v, candidate, attempt, 1)).collect();
            elect(&c, candidate, attempt, r.clone(), votes).unwrap()
        };
        let (a0, b1) = (run(A, 0, [A, 4]), run(B, 1, [B, 4]));
        assert!(wins(&a0, &b1) && !wins(&b1, &a0), "the earlier attempt won");
        let b0 = run(B, 0, [B, 4]);
        assert!(wins(&b0, &a0) && !wins(&a0, &b0), "the later member won");
        // One member, two proofs: the lower digest, from both sides.
        let a0b = run(A, 0, [A, B]);
        assert_ne!(wins(&a0, &a0b), wins(&a0b, &a0));
        assert_eq!(wins(&a0, &a0b), a0b.entries()[4].digest() < a0.entries()[4].digest());
    }

    #[test]
    fn a_members_own_keys_add_no_votes() {
        let a2 = 4;
        let c = by(&room(InvitePolicy::Anyone, &[A, B]), H, add_via(a2, A));
        assert_eq!((c.root(&pk(a2)), c.brought(&pk(A))), (pk(A), 1));
        let r = roster(H, 1, &[A, a2, B]);
        let v = |n: u8| vote(&c, n, A, 0, 1);
        assert!(
            refused(elect(&c, A, 0, r.clone(), vec![v(A), v(a2)])),
            "a member's own keys made a majority"
        );
        assert!(
            elect(&c, A, 0, r, vec![v(A), v(B)]).is_ok(),
            "two of two groups did not elect"
        );
    }

    #[test]
    fn the_member_cap_holds_and_a_full_list_can_still_close() {
        let keys: Vec<u8> = (10..10 + 63).collect();
        let full = room(InvitePolicy::Anyone, &keys);
        assert_eq!(full.state().members.len(), usize::from(MAX_MEMBERS));
        assert!(refused(full.append(&key(H), add(200))), "member cap not enforced");
        assert!(
            full.append(&key(H), Op::Close).is_ok(),
            "a full member list blocked closing"
        );
    }

    #[test]
    fn via_limits() {
        let mut all = room(InvitePolicy::Anyone, &[A]);
        let mut last = A;
        // A chain of invitees: every other one is brought in by the one before.
        for n in 0..MAX_BROUGHT {
            let k = u8::try_from(10 + n).unwrap();
            all = by(&all, H, add_via(k, if n % 2 == 1 { last } else { A }));
            last = k;
        }
        assert_eq!(all.brought(&pk(A)), usize::from(MAX_BROUGHT));
        assert_eq!(all.root(&pk(last)), pk(A));
        assert!(
            refused(all.append(&key(H), add_via(99, last))),
            "share not counted through invitees"
        );
        assert!(
            all.append(&key(H), add(B)).is_ok(),
            "the host could not add someone itself"
        );
        assert!(
            refused(all.append(&key(H), add_via(B, 98))),
            "brought in by a non-member"
        );
        assert!(
            refused(base().append(&key(H), add_via(9, A))),
            "brought in by a member of a host-only room"
        );
        let out = by(&all, H, Op::Kick(pk(A)));
        assert_eq!(out.state().members, [pk(H)], "kick left invitees behind");
        assert_eq!(out.state().banned.len(), usize::from(MAX_BROUGHT) + 1);
    }

    #[test]
    fn only_the_host_moves_or_closes_invitations() {
        let c = base();
        let moved = by(&c, H, Op::Invite(Some([5; 32])));
        assert_eq!(moved.state().invites, Invites::Topic([5; 32]));
        assert_eq!(c.state().invites, Invites::First);
        assert_eq!(by(&c, H, Op::Invite(None)).state().invites, Invites::Closed);
        assert!(
            refused(c.append(&key(A), Op::Invite(None))),
            "a member closed invitations"
        );
    }

    #[test]
    fn handover_here_and_close_are_the_hosts() {
        let c = base();
        assert!(refused(c.append(&key(A), Op::Handover(pk(B)))), "a member handed over");
        assert!(
            refused(c.append(&key(H), Op::Handover(pk(9)))),
            "handed over to a non-member"
        );
        assert!(refused(c.append(&key(H), Op::Handover(pk(H)))), "handed over to itself");
        assert!(refused(c.append(&key(A), Op::Here)), "a member said here");
        assert!(refused(c.append(&key(A), Op::Close)), "a member closed the room");
        let handed = by(&c, H, Op::Handover(pk(B)));
        assert_eq!(handed.state().host, pk(B));
        assert_eq!(handed.state().members, c.state().members);
        assert!(handed.append(&key(B), Op::Here).is_ok());
        assert!(refused(handed.append(&key(H), Op::Here)), "the old host still signs");
    }

    #[test]
    fn a_full_chain_can_still_kick_and_close() {
        let mut filled = base();
        while let Ok(next) = filled.append(&key(H), Op::Here) {
            filled = next;
        }
        assert_eq!(filled.append(&key(H), Op::Here), Err(LedgerError::Full));
        assert_eq!(filled.entries().len(), usize::from(MAX_OPS - KEPT));
        assert!(
            filled.append(&key(H), Op::Kick(pk(A))).is_ok(),
            "a full room could not kick"
        );
        assert!(filled.append(&key(H), Op::Close).is_ok(), "a full room could not end");
        assert!(filled.append(&key(A), Op::Succeed(TakeoverProof::Fallback)).is_ok());
        // The kept entries run out too: hand the room back and forth.
        let mut last = filled;
        for n in 0..KEPT {
            let (from, to) = if n % 2 == 0 { (H, A) } else { (A, H) };
            last = by(&last, from, Op::Handover(pk(to)));
        }
        assert_eq!(last.entries().len(), usize::from(MAX_OPS));
        assert_eq!(last.append(&key(H), Op::Close), Err(LedgerError::Full));
        assert_eq!(Chain::replay(last.entries().to_vec()).as_ref(), Ok(&last));
        let mut over = last.entries().to_vec();
        over.push(over[0].clone());
        assert_eq!(Chain::replay(over), Err(LedgerError::Full));
    }

    /// The biggest chain the decoder accepts: 256 takeovers, each with a full roster and the most votes. Every chain
    /// a member can send is at most this, so it fits one message.
    #[test]
    fn the_worst_case_chain_fits_max_message() {
        let members: Vec<MemberKey> = (1..=MAX_MEMBERS).map(|n| pk(u8::try_from(n).unwrap())).collect();
        let votes: Vec<Vote> = members[..usize::from(MAX_VOTES)]
            .iter()
            .map(|&by| Vote { by, sig: [0xff; 64] })
            .collect();
        let entry = |i: u16| Entry {
            room: ROOM,
            i,
            prev: [0xff; 32],
            by: pk(1),
            op: Op::Succeed(TakeoverProof::Elected {
                attempt: u32::MAX,
                roster: Roster {
                    seq: u64::MAX,
                    members: members.clone(),
                    sig: [0xff; 64],
                },
                votes: votes.clone(),
            }),
            sig: [0xff; 64],
        };
        let entries: Vec<Entry> = (0..MAX_OPS).map(entry).collect();
        let mut w = Writer::new();
        w.list(&entries, MAX_OPS);
        let bytes = w.into_bytes();
        println!("worst-case chain: {} bytes of {MAX_MESSAGE}", bytes.len());
        assert!(bytes.len() <= MAX_MESSAGE, "{} bytes", bytes.len());
        assert_eq!(
            from_bytes::<Vec<Entry>>(&bytes),
            Ok(entries),
            "the decoder's limits allow it"
        );
        // One more entry, roster member or vote is refused by the decoder.
        let mut more = bytes.clone();
        more[1] += 1;
        assert_eq!(from_bytes::<Vec<Entry>>(&more), Err(DecodeError::TooLong));
        let one = to_bytes(&entry(0));
        // The roster's count follows room, i, prev, by, the two tags, the attempt and the seq.
        let roster_count = 32 + 2 + 32 + 32 + 2 + 4 + 8;
        let votes_count = roster_count + 2 + 32 * usize::from(MAX_MEMBERS) + 64;
        assert_eq!(one[roster_count + 1], 64);
        assert_eq!(one[votes_count + 1], 33);
        for at in [roster_count + 1, votes_count + 1] {
            let mut more = one.clone();
            more[at] += 1;
            assert_eq!(from_bytes::<Entry>(&more), Err(DecodeError::TooLong), "count at {at}");
        }
    }

    /// One generated op.
    #[derive(Debug, Clone)]
    enum Step {
        Add(u8, Option<u8>),
        Kick(u8),
        Handover(u8),
        Fallback,
        Here,
        Invite(Option<u8>),
        Close,
    }

    /// Generated rooms use keys 1..=POOL.
    const POOL: u8 = 14;

    /// Who signs (0: the current host) and what.
    fn step() -> impl Strategy<Value = (u8, Step)> {
        let k = 1..=POOL;
        let op = prop_oneof![
            6 => (k.clone(), prop::option::of(k.clone())).prop_map(|(a, v)| Step::Add(a, v)),
            2 => k.clone().prop_map(Step::Kick),
            1 => k.clone().prop_map(Step::Handover),
            1 => Just(Step::Fallback),
            1 => Just(Step::Here),
            1 => prop::option::of(any::<u8>()).prop_map(Step::Invite),
            1 => Just(Step::Close),
        ];
        (prop_oneof![3 => Just(0), 1 => k], op)
    }

    fn to_op(step: &Step) -> Op {
        match *step {
            Step::Add(k, via) => Op::Add {
                key: pk(k),
                via: via.map(pk),
            },
            Step::Kick(k) => Op::Kick(pk(k)),
            Step::Handover(k) => Op::Handover(pk(k)),
            Step::Fallback => Op::Succeed(TakeoverProof::Fallback),
            Step::Here => Op::Here,
            Step::Invite(t) => Op::Invite(t.map(|t| [t; 32])),
            Step::Close => Op::Close,
        }
    }

    fn signer(c: &Chain, who: u8) -> SigningKey {
        if who == 0 {
            (1..=POOL)
                .map(key)
                .find(|k| MemberKey::of(k) == c.state().host)
                .unwrap()
        } else {
            key(who)
        }
    }

    /// The chain `steps` build in a new room, refused ones skipped, checking the invariants after each.
    fn build(invite: InvitePolicy, steps: &[(u8, Step)]) -> Chain {
        let mut c = Chain::create(&key(H), ROOM, opts(invite));
        for (who, step) in steps {
            let Ok(next) = c.append(&signer(&c, *who), to_op(step)) else {
                continue;
            };
            assert_eq!(
                &next.states[..c.states.len()],
                &c.states[..],
                "appending changed earlier states"
            );
            let s = next.state();
            assert!(s.members.len() <= usize::from(MAX_MEMBERS) && s.members.contains(&s.host));
            assert!(
                s.members
                    .iter()
                    .all(|k| s.brought(&s.root(k)) <= usize::from(MAX_BROUGHT))
            );
            if let Some(Op::Kick(gone)) = next.entries().last().map(|e| &e.op) {
                assert!(!s.members.contains(gone), "a kicked key still listed");
                assert!(
                    // The host stays even if it descends from the kicked key (`roomstate.js`: never the host).
                    s.members.iter().all(|k| *k == s.host || !s.descends(k, gone)),
                    "a kick left a descendant"
                );
            }
            c = next;
        }
        c
    }

    fn policy() -> impl Strategy<Value = InvitePolicy> {
        prop_oneof![Just(InvitePolicy::Anyone), Just(InvitePolicy::HostOnly)]
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(32))]

        #[test]
        fn replaying_an_encoded_chain_gives_it_back(invite in policy(), steps in prop::collection::vec(step(), 0..40)) {
            let c = build(invite, &steps);
            prop_assert_eq!(replay_bytes(&to_bytes(&c)), Ok(c));
        }

        // Every byte is signed or is a signature, so no change gets through replay.
        #[test]
        fn any_changed_byte_is_refused(
            steps in prop::collection::vec(step(), 0..12),
            at in any::<prop::sample::Index>(),
            xor in 1..=255u8,
        ) {
            let c = build(InvitePolicy::Anyone, &steps);
            let mut bytes = to_bytes(&c);
            let i = at.index(bytes.len());
            bytes[i] ^= xor;
            prop_assert!(replay_bytes(&bytes).is_err(), "byte {} ^ {:#x} accepted", i, xor);
        }

        // Two different valid forks of one chain: exactly one wins, from both sides, or both see the host equivocate.
        #[test]
        fn choose_is_antisymmetric(
            steps in prop::collection::vec(step(), 0..16),
            a in (any::<bool>(), any::<prop::sample::Index>()),
            b in (any::<bool>(), any::<prop::sample::Index>()),
        ) {
            let c = build(InvitePolicy::Anyone, &steps);
            // A fallback by a listed member, or a host entry.
            let fork = |(fallback, at): (bool, prop::sample::Index)| {
                let s = c.state();
                if fallback {
                    let by = s.members[at.index(s.members.len())];
                    let signer = (1..=POOL).map(key).find(|k| MemberKey::of(k) == by).unwrap();
                    c.append(&signer, Op::Succeed(TakeoverProof::Fallback)).ok()
                } else {
                    let topic = [u8::try_from(at.index(256)).unwrap(); 32];
                    c.append(&signer(&c, 0), Op::Invite(Some(topic))).ok()
                }
            };
            let (Some(x), Some(y)) = (fork(a), fork(b)) else {
                return Ok(());
            };
            prop_assume!(x != y);
            match (choose(&x, &y), choose(&y, &x)) {
                (Choice::Equivocation { by: p }, Choice::Equivocation { by: q }) => {
                    prop_assert!(p == c.state().host && q == p);
                }
                (Choice::Theirs { from: d }, Choice::Ours { send_back: true })
                | (Choice::Ours { send_back: true }, Choice::Theirs { from: d }) => {
                    prop_assert_eq!(d, c.entries().len());
                }
                other => prop_assert!(false, "{:?}", other),
            }
        }
    }
}
