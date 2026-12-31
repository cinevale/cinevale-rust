//! The host's signed rosters and members' election votes (watch-party PLAN.md section 3.3), as a takeover's proof
//! carries them. An election counts votes against the newest roster the old host signed.

use ed25519_dalek::SigningKey;

use crate::codec::{Decode, DecodeError, Encode, Reader, Writer};
use crate::ledger::{MemberKey, RoomId, sign, signed_message, verify};
use crate::limits::MAX_MEMBERS;
use crate::names::{ROSTER, VOTE};

/// The host's signed list of the members linked to it at `seq` (its clock; newer is larger), never itself.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Roster {
    /// When the host signed it.
    pub seq: u64,
    /// The members linked to the host, at most [`MAX_MEMBERS`].
    pub members: Vec<MemberKey>,
    /// The host's signature over `D("roster")` ‖ room ‖ host ‖ seq ‖ members.
    pub sig: [u8; 64],
}

impl Roster {
    /// `host`'s roster of `members` in `room`.
    #[must_use]
    pub fn sign(host: &SigningKey, room: &RoomId, seq: u64, members: Vec<MemberKey>) -> Self {
        let sig = sign(host, &roster_message(room, &MemberKey::of(host), seq, &members));
        Self { seq, members, sig }
    }

    /// Whether `host` signed this roster for `room`.
    #[must_use]
    pub fn verify(&self, room: &RoomId, host: &MemberKey) -> bool {
        self.members.len() <= usize::from(MAX_MEMBERS)
            && verify(host, &roster_message(room, host, self.seq, &self.members), &self.sig)
    }
}

fn roster_message(room: &RoomId, host: &MemberKey, seq: u64, members: &[MemberKey]) -> Vec<u8> {
    signed_message(ROSTER, |w| {
        room.encode(w);
        host.encode(w);
        seq.encode(w);
        w.list(members, MAX_MEMBERS);
    })
}

impl Encode for Roster {
    fn encode(&self, w: &mut Writer) {
        self.seq.encode(w);
        w.list(&self.members, MAX_MEMBERS);
        self.sig.encode(w);
    }
}

impl Decode for Roster {
    fn decode(r: &mut Reader<'_>) -> Result<Self, DecodeError> {
        Ok(Self {
            seq: Decode::decode(r)?,
            members: r.list(MAX_MEMBERS)?,
            sig: Decode::decode(r)?,
        })
    }
}

/// What a vote says: in `room`, `candidate` takes over from `host` at entry `i`, in election `attempt`, counted
/// against the roster of `roster_seq` (new in v1: the C++ vote didn't name the roster, so an old one could be reused).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ballot {
    /// The room.
    pub room: RoomId,
    /// The host that was lost.
    pub host: MemberKey,
    /// The index of the takeover entry.
    pub i: u16,
    /// The election attempt.
    pub attempt: u32,
    /// The roster the votes are counted against.
    pub roster_seq: u64,
    /// Who takes over.
    pub candidate: MemberKey,
}

impl Encode for Ballot {
    fn encode(&self, w: &mut Writer) {
        self.room.encode(w);
        self.host.encode(w);
        self.i.encode(w);
        self.attempt.encode(w);
        self.roster_seq.encode(w);
        self.candidate.encode(w);
    }
}

/// One member's signed [`Ballot`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Vote {
    /// The voter.
    pub by: MemberKey,
    /// The voter's signature over `D("vote")` ‖ the ballot.
    pub sig: [u8; 64],
}

impl Vote {
    /// `voter`'s vote for `ballot`.
    #[must_use]
    pub fn sign(voter: &SigningKey, ballot: &Ballot) -> Self {
        Self {
            by: MemberKey::of(voter),
            sig: sign(voter, &signed_message(VOTE, |w| ballot.encode(w))),
        }
    }

    /// Whether this is a vote for `ballot`.
    #[must_use]
    pub fn verify(&self, ballot: &Ballot) -> bool {
        verify(&self.by, &signed_message(VOTE, |w| ballot.encode(w)), &self.sig)
    }
}

impl Encode for Vote {
    fn encode(&self, w: &mut Writer) {
        self.by.encode(w);
        self.sig.encode(w);
    }
}

impl Decode for Vote {
    fn decode(r: &mut Reader<'_>) -> Result<Self, DecodeError> {
        Ok(Self {
            by: Decode::decode(r)?,
            sig: Decode::decode(r)?,
        })
    }
}
