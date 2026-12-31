//! What members sign besides ledger entries (watch-party PLAN.md section 3.3): the host's rosters and members'
//! election votes, as a takeover's proof carries them (an election counts votes against the newest roster the old host
//! signed); tickets, a member's word that it let a guest in; and re-keys, a kick's new room secret signed by the kick's
//! author.

use std::collections::BTreeSet;

use ed25519_dalek::SigningKey;

use crate::codec::{Decode, DecodeError, Encode, Reader, Writer};
use crate::keys::Secret32;
use crate::ledger::{Chain, MemberKey, Op, RoomId, RoomState, sign, signed_message, verify};
use crate::limits::MAX_MEMBERS;
use crate::names::{REKEY, ROSTER, TICKET, VOTE};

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

    /// Whether this is a roster the host of `s` signed, listing only `s`'s members, never the host, each once
    /// (`roomstate.js:65-70`).
    #[must_use]
    pub fn valid_for(&self, s: &RoomState) -> bool {
        let listed = self.members.iter().all(|k| *k != s.host && s.members.contains(k));
        let unique = self.members.iter().collect::<BTreeSet<_>>().len() == self.members.len();
        listed && unique && self.verify(&s.room, &s.host)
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

/// A member's signature letting a guest's key into an [`crate::ledger::InvitePolicy::Anyone`] room, so the host and
/// other members count that key against the member's share before the host lists it (`index.js:245-250`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ticket {
    /// The member who let the guest in.
    pub by: MemberKey,
    /// Its signature over `D("ticket")` ‖ room ‖ guest key.
    pub sig: [u8; 64],
}

impl Ticket {
    /// `member`'s ticket for `guest` in `room`.
    #[must_use]
    pub fn sign(member: &SigningKey, room: &RoomId, guest: &MemberKey) -> Self {
        Self {
            by: MemberKey::of(member),
            sig: sign(member, &ticket_message(room, guest)),
        }
    }

    /// Whether `by` signed this ticket for `guest` in `room`: a ticket for another key or room fails. Whether `by` may
    /// still bring someone in is the room's question, not the ticket's.
    #[must_use]
    pub fn verify(&self, room: &RoomId, guest: &MemberKey) -> bool {
        verify(&self.by, &ticket_message(room, guest), &self.sig)
    }
}

fn ticket_message(room: &RoomId, guest: &MemberKey) -> Vec<u8> {
    signed_message(TICKET, |w| {
        room.encode(w);
        guest.encode(w);
    })
}

impl Encode for Ticket {
    fn encode(&self, w: &mut Writer) {
        self.by.encode(w);
        self.sig.encode(w);
    }
}

impl Decode for Ticket {
    fn decode(r: &mut Reader<'_>) -> Result<Self, DecodeError> {
        Ok(Self {
            by: Decode::decode(r)?,
            sig: Decode::decode(r)?,
        })
    }
}

/// A kick's new room secret, signed by the kick's author and tied to the kick entry, so members can pass it on to
/// members not linked to the host and nobody else can make one up (`index.js:966-999`).
#[derive(Debug)]
pub struct Rekey {
    /// The index of the kick entry.
    pub at: u16,
    /// The new room secret.
    pub secret: Secret32,
    /// The kick's author's signature over `D("rekey")` ‖ room ‖ at ‖ secret.
    pub sig: [u8; 64],
}

impl Rekey {
    /// `author`'s re-key to `secret` after its kick at entry `at` of `room`.
    #[must_use]
    pub fn sign(author: &SigningKey, room: &RoomId, at: u16, secret: Secret32) -> Self {
        let sig = sign(author, &rekey_message(room, at, &secret));
        Self { at, secret, sig }
    }

    /// Whether to take this secret with `chain` as ours (`index.js:987-999`): entry `at` is a kick (never the first
    /// entry), no later kick follows it (an older kick's secret would move us back to a topic the kicked member knows),
    /// and the kick's author signed it. Whether we already hold this secret is the caller's to check.
    #[must_use]
    pub fn verify(&self, chain: &Chain) -> bool {
        let at = usize::from(self.at);
        let entries = chain.entries();
        let (Some(kick), Some(later)) = (entries.get(at), entries.get(at + 1..)) else {
            return false;
        };
        let is_kick = |op: &Op| matches!(op, Op::Kick(_));
        at >= 1
            && is_kick(&kick.op)
            && !later.iter().any(|e| is_kick(&e.op))
            && verify(&kick.by, &rekey_message(&kick.room, self.at, &self.secret), &self.sig)
    }
}

fn rekey_message(room: &RoomId, at: u16, secret: &Secret32) -> Vec<u8> {
    signed_message(REKEY, |w| {
        room.encode(w);
        at.encode(w);
        secret.encode(w);
    })
}

impl Encode for Rekey {
    fn encode(&self, w: &mut Writer) {
        self.at.encode(w);
        self.secret.encode(w);
        self.sig.encode(w);
    }
}

impl Decode for Rekey {
    fn decode(r: &mut Reader<'_>) -> Result<Self, DecodeError> {
        Ok(Self {
            at: Decode::decode(r)?,
            secret: Decode::decode(r)?,
            sig: Decode::decode(r)?,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::codec::{from_bytes, to_bytes};
    use crate::ledger::{InvitePolicy, MediaPolicy, RoomOptions};

    const ROOM: RoomId = RoomId([7; 32]);

    fn key(n: u8) -> SigningKey {
        SigningKey::from_bytes(&[n; 32])
    }

    fn pk(n: u8) -> MemberKey {
        MemberKey::of(&key(n))
    }

    #[test]
    fn a_ticket_is_bound_to_its_room_guest_and_signer() {
        let t = Ticket::sign(&key(2), &ROOM, &pk(5));
        assert!(t.verify(&ROOM, &pk(5)));
        assert!(!t.verify(&RoomId([8; 32]), &pk(5)), "a ticket from another room");
        assert!(!t.verify(&ROOM, &pk(6)), "for another key");
        assert!(
            !Ticket { by: pk(3), ..t.clone() }.verify(&ROOM, &pk(5)),
            "claimed by another member"
        );
        let mut bad = t.clone();
        bad.sig[0] ^= 1;
        assert!(!bad.verify(&ROOM, &pk(5)));
        assert_eq!(from_bytes::<Ticket>(&to_bytes(&t)), Ok(t));
    }

    /// H's room with A, B and C; A kicked at entry 4, B at entry 5.
    fn kicked() -> Chain {
        let opts = RoomOptions {
            invite: InvitePolicy::Anyone,
            media: MediaPolicy::HostOnly,
        };
        let mut c = Chain::create(&key(1), ROOM, opts);
        for n in [2, 3, 4] {
            c = c.append(&key(1), Op::Add { key: pk(n), via: None }).unwrap();
        }
        for n in [2, 3] {
            c = c.append(&key(1), Op::Kick(pk(n))).unwrap();
        }
        c
    }

    fn rekey(signer: u8, at: u16, secret: u8) -> Rekey {
        Rekey::sign(&key(signer), &ROOM, at, Secret32::new([secret; 32]))
    }

    #[test]
    fn only_the_newest_kicks_rekey_by_its_author_is_taken() {
        let c = kicked();
        assert!(rekey(1, 5, 9).verify(&c));
        assert!(!rekey(1, 4, 9).verify(&c), "an older kick's secret");
        assert!(!rekey(1, 3, 9).verify(&c), "not a kick");
        assert!(!rekey(1, 0, 9).verify(&c), "the first entry");
        assert!(!rekey(1, 6, 9).verify(&c), "past the chain");
        assert!(!rekey(1, u16::MAX, 9).verify(&c));
        assert!(!rekey(4, 5, 9).verify(&c), "signed by someone else");
        let mut moved = rekey(1, 5, 9);
        moved.secret = Secret32::new([8; 32]);
        assert!(!moved.verify(&c), "another secret");
        let other_room = Rekey::sign(&key(1), &RoomId([8; 32]), 5, Secret32::new([9; 32]));
        assert!(!other_room.verify(&c), "another room's");
        let back = from_bytes::<Rekey>(&to_bytes(&rekey(1, 5, 9))).unwrap();
        assert!(back.verify(&c));
        assert_eq!(back.secret.expose(), &[9; 32]);
    }

    #[test]
    fn a_roster_is_valid_only_from_the_host_over_listed_members() {
        let c = kicked();
        let s = c.state();
        assert!(Roster::sign(&key(1), &ROOM, 1, vec![pk(4)]).valid_for(s));
        assert!(Roster::sign(&key(1), &ROOM, 1, vec![]).valid_for(s));
        assert!(
            !Roster::sign(&key(1), &ROOM, 1, vec![pk(2)]).valid_for(s),
            "a kicked key"
        );
        assert!(!Roster::sign(&key(1), &ROOM, 1, vec![pk(1)]).valid_for(s), "the host");
        assert!(
            !Roster::sign(&key(1), &ROOM, 1, vec![pk(4), pk(4)]).valid_for(s),
            "twice"
        );
        assert!(
            !Roster::sign(&key(4), &ROOM, 1, vec![pk(4)]).valid_for(s),
            "not the host's"
        );
    }
}
