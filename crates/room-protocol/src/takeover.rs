//! The takeover and election rules that depend on who we can see right now (`p2p/index.js:684-756`, `:864-926`), as
//! pure predicates over what the room engine knows: our chain, our open member links and how long we've been without
//! the host or without anyone. The ledger already proved each takeover valid; these decide whether to believe it now.

use std::collections::BTreeMap;
use std::time::Duration;

use crate::ledger::{Chain, Entry, MemberKey, Op, RoomState, TakeoverProof};
use crate::limits::{ELECTION_TIMEOUT, HOSTLESS, HOSTLESS_ACCEPT, SUCCESSION_STEP, VOTE_AFTER};
use crate::roster::Roster;
use crate::wire::Elect;

/// What the engine knows about the room around it at this moment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PresenceView {
    /// Our key.
    pub me: MemberKey,
    /// Our open member links by peer, each with whether it has synced (we sent our chain on it at admission, or took
    /// one on it): anything that peer signs since was signed while it could see us.
    pub links: BTreeMap<MemberKey, bool>,
    /// How long since we last had a link to our chain's host.
    pub host_seen_ago: Duration,
    /// How long we've had no link to any member, while that lasts (no link has synced since).
    pub alone_for: Option<Duration>,
    /// The newest roster our chain's host signed that we hold, by its `seq`.
    pub newest_roster_seq: Option<u64>,
}

impl PresenceView {
    fn synced(&self, k: &MemberKey) -> bool {
        self.links.get(k).copied().unwrap_or(false)
    }

    /// We lost every link moments ago: too soon for a real election.
    fn soon(&self) -> bool {
        self.alone_for.is_some_and(|t| t < VOTE_AFTER)
    }
}

/// What to do with a chain that carries a takeover.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TakeoverVerdict {
    /// Believe it (check the next takeover, if any).
    Accept,
    /// We, the host, lost every link long ago and the claim came on a link that hasn't synced: step down, taking the
    /// chain without checking later takeovers in it (the C++ loop's `break`).
    StepDown,
    /// Keep ours and send it back to the sender.
    SendOurs,
    /// The claimant (the takeover's author) claimed the host role while it could see the host: drop it (the host
    /// removes it).
    Misbehaved,
    /// We're the host and still here for others: answer with a `Here` entry (at most one per `HERE_INTERVAL`, which
    /// is the engine's to keep).
    AnswerHere,
    /// The old host is linked to us: send it the chain and let it answer.
    AskOldHost,
    /// Not without the host long enough to believe a fallback yet: ignore it.
    WaitHostless,
}

/// The verdict on `entry` (taken with `chain`'s states), where `prev` is the state before it, `ours` our current
/// state and `sender` the peer that sent the chain (`index.js:700-748`). Entries other than takeovers are accepted.
#[must_use]
pub fn judge_takeover(
    ours: &RoomState,
    prev: &RoomState,
    entry: &Entry,
    sender: Option<&MemberKey>,
    view: &PresenceView,
) -> TakeoverVerdict {
    use TakeoverVerdict::{Accept, AnswerHere, AskOldHost, Misbehaved, SendOurs, StepDown, WaitHostless};
    let Op::Succeed(proof) = &entry.op else { return Accept };
    let old = prev.host;
    let claimant = entry.by;
    // Only a question while our own chain says we're host.
    let of_us = old == view.me && ours.host == view.me;
    let from_synced = sender.is_some_and(|k| view.synced(k));
    if let TakeoverProof::Elected { roster, .. } = proof {
        // A majority of the host's roster lost it: believed unless its roster is older than one that host signed
        // since, its author could see us, or it came moments after we lost every link (audit SEC-1).
        if old == ours.host && view.newest_roster_seq.is_some_and(|newest| roster.seq < newest) {
            return SendOurs;
        }
        if of_us && view.synced(&claimant) {
            return Misbehaved;
        }
        if of_us && view.soon() {
            return SendOurs;
        }
        return Accept;
    }
    if of_us {
        // Lost every link a while ago and the claim came on a link that hasn't synced: fair, step down.
        if view.alone_for.is_some_and(|t| t >= VOTE_AFTER) && !from_synced {
            return StepDown;
        }
        if sender == Some(&claimant) && from_synced {
            return Misbehaved;
        }
        return AnswerHere;
    }
    let from_old = sender == Some(&old);
    // Another host we can still see: not our call. If the host itself sent the chain, it stepped down.
    if old != view.me && view.links.contains_key(&old) && !from_old {
        return AskOldHost;
    }
    // One member's word that the host is gone: believed once we've been without it about as long ourselves.
    if old != view.me && !from_old && view.host_seen_ago < HOSTLESS_ACCEPT {
        return WaitHostless;
    }
    Accept
}

/// The verdict on `theirs`, a chain that wins over ours from entry `from` on ([`crate::ledger::Choice::Theirs`]):
/// the first takeover in it that isn't [`TakeoverVerdict::Accept`] decides; a [`TakeoverVerdict::StepDown`] takes the
/// whole chain, so it comes back as `Accept`.
#[must_use]
pub fn judge_chain(
    ours: &Chain,
    theirs: &Chain,
    from: usize,
    sender: Option<&MemberKey>,
    view: &PresenceView,
) -> TakeoverVerdict {
    for (i, entry) in theirs.entries().iter().enumerate().skip(from.max(1)) {
        let Some(prev) = theirs.state_at(i - 1) else { break };
        match judge_takeover(ours.state(), prev, entry, sender, view) {
            TakeoverVerdict::Accept => {}
            TakeoverVerdict::StepDown => break,
            v => return v,
        }
    }
    TakeoverVerdict::Accept
}

/// Whether to take `roster` as the newest one from our chain's host (`index.js:885-889`): we aren't the host, the host
/// signed it for our state, and it's newer than ours.
#[must_use]
pub fn takes_roster(ours: &RoomState, view: &PresenceView, roster: &Roster) -> bool {
    ours.host != view.me && roster.valid_for(ours) && view.newest_roster_seq.is_none_or(|newest| roster.seq > newest)
}

/// Whether to give `candidate` our vote for `ask` (`index.js:916-927`): we aren't the host and lost it too (no link,
/// for [`VOTE_AFTER`]), the vote is for the next entry of our chain, the roster is our host's for our state, lists us
/// and the candidate and isn't older than ours, and we haven't voted for someone else in this attempt
/// (`voted_for`; the same candidate again gets the same vote).
#[must_use]
pub fn may_vote(
    ours: &Chain,
    view: &PresenceView,
    voted_for: Option<&MemberKey>,
    candidate: &MemberKey,
    ask: &Elect,
) -> bool {
    let s = ours.state();
    let r = &ask.roster;
    s.host != view.me
        && usize::from(ask.d) == ours.entries().len()
        && !view.links.contains_key(&s.host)
        && view.host_seen_ago >= VOTE_AFTER
        && r.valid_for(s)
        && r.members.contains(&view.me)
        && r.members.contains(candidate)
        && view.newest_roster_seq.is_none_or(|newest| r.seq >= newest)
        && voted_for.is_none_or(|v| v == candidate)
}

/// What the election clock says this tick.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Due {
    /// Ask for votes (a new attempt).
    pub elect: bool,
    /// Take over on our own word ([`TakeoverProof::Fallback`]).
    pub fallback: bool,
}

/// The election tick (`index.js:893-911`), once a second: without the host, the n-th member of `roster` (in join
/// order) asks for votes after [`VOTE_AFTER`] + n × [`SUCCESSION_STEP`], again every [`ELECTION_TIMEOUT`]
/// (`last_ask`: how long since we asked for this same entry, `None` if we haven't); with no majority, the n-th listed
/// member other than the host falls back after [`HOSTLESS`] + n × [`SUCCESSION_STEP`].
#[must_use]
pub fn election_due(ours: &Chain, roster: Option<&Roster>, view: &PresenceView, last_ask: Option<Duration>) -> Due {
    let s = ours.state();
    if s.closed || s.host == view.me || view.links.contains_key(&s.host) {
        return Due::default();
    }
    let lost = view.host_seen_ago;
    let after = |base: Duration, rank: usize| {
        u32::try_from(rank).is_ok_and(|n| lost >= base.saturating_add(SUCCESSION_STEP.saturating_mul(n)))
    };
    let in_line = roster.and_then(|r| {
        s.members
            .iter()
            .filter(|k| r.members.contains(k))
            .position(|k| *k == view.me)
    });
    let fallback_rank = s.members.iter().filter(|k| **k != s.host).position(|k| *k == view.me);
    Due {
        elect: in_line.is_some_and(|n| after(VOTE_AFTER, n)) && last_ask.is_none_or(|t| t >= ELECTION_TIMEOUT),
        fallback: fallback_rank.is_some_and(|n| after(HOSTLESS, n)),
    }
}

#[cfg(test)]
#[allow(clippy::indexing_slicing, reason = "tests read the last entry of known chains")]
mod tests {
    use ed25519_dalek::SigningKey;

    use super::*;
    use crate::ledger::{InvitePolicy, MediaPolicy, RoomId, RoomOptions};
    use crate::roster::{Ballot, Vote};

    const H: u8 = 1;
    const A: u8 = 2;
    const B: u8 = 3;
    const ROOM: RoomId = RoomId([7; 32]);

    fn key(n: u8) -> SigningKey {
        SigningKey::from_bytes(&[n; 32])
    }

    fn pk(n: u8) -> MemberKey {
        MemberKey::of(&key(n))
    }

    fn secs(s: u64) -> Duration {
        Duration::from_secs(s)
    }

    /// H's room with A and B.
    fn base() -> Chain {
        let opts = RoomOptions {
            invite: InvitePolicy::HostOnly,
            media: MediaPolicy::HostOnly,
        };
        [A, B].iter().fold(Chain::create(&key(H), ROOM, opts), |c, &n| {
            c.append(&key(H), Op::Add { key: pk(n), via: None }).unwrap()
        })
    }

    fn roster(seq: u64) -> Roster {
        Roster::sign(&key(H), &ROOM, seq, vec![pk(A), pk(B)])
    }

    /// `c` with `candidate` elected by A and B against the roster of `seq`.
    fn elected(c: &Chain, candidate: u8, seq: u64) -> Chain {
        let ballot = Ballot {
            room: ROOM,
            host: c.state().host,
            i: u16::try_from(c.entries().len()).unwrap(),
            attempt: 0,
            roster_seq: seq,
            candidate: pk(candidate),
        };
        let votes = [A, B].iter().map(|&v| Vote::sign(&key(v), &ballot)).collect();
        c.append(
            &key(candidate),
            Op::Succeed(TakeoverProof::Elected {
                attempt: 0,
                roster: roster(seq),
                votes,
            }),
        )
        .unwrap()
    }

    fn fallback(c: &Chain, n: u8) -> Chain {
        c.append(&key(n), Op::Succeed(TakeoverProof::Fallback)).unwrap()
    }

    /// `me` with links to `linked` (key, synced), without the host for `host_seen_ago`.
    fn view(me: u8, linked: &[(u8, bool)], host_seen_ago: u64) -> PresenceView {
        PresenceView {
            me: pk(me),
            links: linked.iter().map(|&(n, synced)| (pk(n), synced)).collect(),
            host_seen_ago: secs(host_seen_ago),
            alone_for: None,
            newest_roster_seq: None,
        }
    }

    /// The verdict on the last entry of `theirs`, which extends `ours`' common part.
    fn judge(ours: &Chain, theirs: &Chain, sender: Option<u8>, v: &PresenceView) -> TakeoverVerdict {
        let n = theirs.entries().len();
        judge_takeover(
            ours.state(),
            theirs.state_at(n - 2).unwrap(),
            &theirs.entries()[n - 1],
            sender.map(pk).as_ref(),
            v,
        )
    }

    use TakeoverVerdict::{Accept, AnswerHere, AskOldHost, Misbehaved, SendOurs, StepDown, WaitHostless};

    #[test]
    fn other_entries_are_accepted() {
        let c = base();
        assert_eq!(judge(&c, &c, Some(A), &view(H, &[(A, true)], 0)), Accept);
    }

    #[test]
    fn an_election_against_an_older_roster_than_ours_is_sent_back() {
        let c = base();
        let theirs = elected(&c, A, 5);
        let mut v = view(B, &[(A, true)], 60);
        v.newest_roster_seq = Some(6);
        assert_eq!(
            judge(&c, &theirs, Some(A), &v),
            SendOurs,
            "a stale roster doesn't elect"
        );
        v.newest_roster_seq = Some(5);
        assert_eq!(judge(&c, &theirs, Some(A), &v), Accept);
        v.newest_roster_seq = None;
        assert_eq!(judge(&c, &theirs, Some(A), &v), Accept);
    }

    #[test]
    fn an_election_of_the_host_by_a_member_it_can_see_is_misbehaviour() {
        let c = base();
        let theirs = elected(&c, A, 5);
        // On a synced link, however it reached us.
        assert_eq!(
            judge(&c, &theirs, Some(B), &view(H, &[(A, true), (B, true)], 0)),
            Misbehaved
        );
        assert_eq!(judge(&c, &theirs, Some(A), &view(H, &[(A, true)], 0)), Misbehaved);
        // A link that hasn't synced, or none: believed.
        assert_eq!(judge(&c, &theirs, Some(A), &view(H, &[(A, false)], 0)), Accept);
        assert_eq!(judge(&c, &theirs, Some(B), &view(H, &[(B, true)], 0)), Accept);
        // Not ours to judge once we're not the host.
        assert_eq!(judge(&c, &theirs, Some(A), &view(B, &[(A, true)], 60)), Accept);
    }

    #[test]
    fn a_takeover_moments_after_the_host_lost_every_link_is_refused() {
        let c = base();
        let mut v = view(H, &[(A, false)], 0);
        v.alone_for = Some(Duration::from_millis(9_999));
        assert_eq!(judge(&c, &elected(&c, A, 5), Some(A), &v), SendOurs, "a bounced link");
        v.alone_for = Some(VOTE_AFTER);
        assert_eq!(judge(&c, &elected(&c, A, 5), Some(A), &v), Accept);
        // A fallback that soon is answered, not taken.
        v.alone_for = Some(Duration::from_millis(9_999));
        assert_eq!(judge(&c, &fallback(&c, A), Some(A), &v), AnswerHere);
    }

    #[test]
    fn a_fallback_of_us() {
        let c = base();
        let theirs = fallback(&c, A);
        let mut v = view(H, &[(A, false), (B, true)], 0);
        // Present for others: answer with `here`.
        assert_eq!(judge(&c, &theirs, Some(A), &v), AnswerHere);
        assert_eq!(judge(&c, &theirs, Some(B), &v), AnswerHere);
        // Its author signed it while linked to us.
        v.links.insert(pk(A), true);
        assert_eq!(judge(&c, &theirs, Some(A), &v), Misbehaved);
        // We've been alone a while and it came on a fresh link: step down.
        let mut v = view(H, &[(A, false)], 0);
        v.alone_for = Some(VOTE_AFTER);
        assert_eq!(judge(&c, &theirs, Some(A), &v), StepDown);
        v.links.insert(pk(A), true);
        assert_eq!(
            judge(&c, &theirs, Some(A), &v),
            Misbehaved,
            "a synced link could see us"
        );
    }

    #[test]
    fn a_fallback_of_another_host() {
        let c = base();
        let theirs = fallback(&c, A);
        // We still see the host: let it answer, unless it sent the chain itself.
        assert_eq!(
            judge(&c, &theirs, Some(A), &view(B, &[(A, true), (H, true)], 0)),
            AskOldHost
        );
        assert_eq!(
            judge(&c, &theirs, Some(H), &view(B, &[(A, true), (H, true)], 0)),
            Accept
        );
        // Believed only after HOSTLESS_ACCEPT without the host on our own clock.
        assert_eq!(judge(&c, &theirs, Some(A), &view(B, &[(A, true)], 89)), WaitHostless);
        assert_eq!(judge(&c, &theirs, Some(A), &view(B, &[(A, true)], 90)), Accept);
        assert_eq!(judge(&c, &theirs, None, &view(B, &[], 89)), WaitHostless);
    }

    #[test]
    fn stepping_down_takes_the_rest_of_the_chain_unchecked() {
        // H, alone a while, gets A's fallback and B's fallback of A after it.
        let c = base();
        let theirs = fallback(&fallback(&c, A), B);
        let mut v = view(H, &[(B, false)], 0);
        v.alone_for = Some(VOTE_AFTER);
        assert_eq!(judge_chain(&c, &theirs, 1, Some(&pk(B)), &v), Accept);
        // B's fallback alone would wait: the step-down is what lets it through, as the C++ loop's `break` did.
        assert_eq!(judge(&c, &theirs, Some(B), &v), WaitHostless);
    }

    #[test]
    fn the_first_takeover_that_isnt_accepted_decides() {
        let c = base();
        let theirs = fallback(&c, A).append(&key(A), Op::Here).unwrap();
        assert_eq!(
            judge_chain(&c, &theirs, 3, Some(&pk(A)), &view(B, &[], 10)),
            WaitHostless
        );
        assert_eq!(judge_chain(&c, &theirs, 3, Some(&pk(A)), &view(B, &[], 100)), Accept);
        assert_eq!(
            judge_chain(&c, &theirs, 4, Some(&pk(A)), &view(B, &[], 10)),
            Accept,
            "only from the first difference"
        );
        assert_eq!(judge_chain(&c, &c, 0, None, &view(A, &[], 0)), Accept);
    }

    fn ask(d: u16, seq: u64) -> Elect {
        Elect {
            d,
            attempt: 0,
            roster: roster(seq),
        }
    }

    #[test]
    fn may_vote_only_without_the_host_for_the_next_entry_once_per_attempt() {
        let c = base();
        let d = u16::try_from(c.entries().len()).unwrap();
        let v = view(B, &[(A, true)], 10);
        assert!(may_vote(&c, &v, None, &pk(A), &ask(d, 5)));
        assert!(
            may_vote(&c, &v, Some(&pk(A)), &pk(A), &ask(d, 5)),
            "the same candidate again"
        );
        assert!(
            !may_vote(&c, &v, Some(&pk(B)), &pk(A), &ask(d, 5)),
            "voted for someone else"
        );
        assert!(!may_vote(&c, &v, None, &pk(A), &ask(d + 1, 5)), "another entry");
        assert!(!may_vote(&c, &v, None, &pk(A), &ask(d - 1, 5)), "another entry");
        assert!(
            !may_vote(&c, &view(B, &[(A, true)], 9), None, &pk(A), &ask(d, 5)),
            "not long enough"
        );
        assert!(
            !may_vote(&c, &view(B, &[(A, true), (H, false)], 60), None, &pk(A), &ask(d, 5)),
            "linked to the host"
        );
        assert!(
            !may_vote(&c, &view(H, &[(A, true)], 60), None, &pk(A), &ask(d, 5)),
            "the host never votes"
        );
        assert!(
            !may_vote(&c, &v, None, &pk(H), &ask(d, 5)),
            "candidate not on the roster"
        );
        assert!(
            !may_vote(&c, &view(9, &[], 60), None, &pk(A), &ask(d, 5)),
            "we're not on the roster"
        );
        let mut newer = v.clone();
        newer.newest_roster_seq = Some(6);
        assert!(
            !may_vote(&c, &newer, None, &pk(A), &ask(d, 5)),
            "an older roster than ours"
        );
        newer.newest_roster_seq = Some(5);
        assert!(may_vote(&c, &newer, None, &pk(A), &ask(d, 5)));
        let forged = Elect {
            roster: Roster::sign(&key(A), &ROOM, 5, vec![pk(A), pk(B)]),
            ..ask(d, 5)
        };
        assert!(
            !may_vote(&c, &v, None, &pk(A), &forged),
            "a roster the host didn't sign"
        );
    }

    #[test]
    fn rosters_are_taken_only_newer_and_from_the_host() {
        let s = base();
        let s = s.state();
        let mut v = view(B, &[], 0);
        assert!(takes_roster(s, &v, &roster(5)));
        v.newest_roster_seq = Some(5);
        assert!(!takes_roster(s, &v, &roster(5)), "replayed");
        assert!(!takes_roster(s, &v, &roster(4)), "older");
        assert!(takes_roster(s, &v, &roster(6)));
        assert!(!takes_roster(s, &view(H, &[], 0), &roster(6)), "the host keeps its own");
        assert!(
            !takes_roster(s, &v, &Roster::sign(&key(A), &ROOM, 9, vec![pk(B)])),
            "unsigned by the host"
        );
        assert!(
            !takes_roster(s, &v, &Roster::sign(&key(H), &ROOM, 9, vec![pk(H)])),
            "lists the host"
        );
        assert!(
            !takes_roster(s, &v, &Roster::sign(&key(H), &ROOM, 9, vec![pk(A), pk(A)])),
            "a key twice"
        );
    }

    #[test]
    fn elections_come_due_in_line_order() {
        let c = base();
        let r = roster(5);
        let due = |me, lost, last_ask| election_due(&c, Some(&r), &view(me, &[], lost), last_ask);
        assert_eq!(due(A, 9, None), Due::default());
        assert_eq!(
            due(A, 10, None),
            Due {
                elect: true,
                fallback: false
            },
            "first in line at VOTE_AFTER"
        );
        assert_eq!(due(B, 14, None), Due::default(), "second waits a step");
        assert!(due(B, 15, None).elect);
        assert!(!due(A, 30, Some(secs(3))).elect, "asked moments ago");
        assert!(due(A, 30, Some(secs(4))).elect, "asks again after ELECTION_TIMEOUT");
        assert_eq!(
            due(A, 120, Some(secs(0))),
            Due {
                elect: false,
                fallback: true
            }
        );
        assert!(!due(B, 124, None).fallback);
        assert!(due(B, 125, None).fallback);
        // Without a roster, or not on it: no votes to ask for, the fallback still comes.
        assert_eq!(
            election_due(&c, None, &view(A, &[], 120), None),
            Due {
                elect: false,
                fallback: true
            }
        );
        let only_b = Roster::sign(&key(H), &ROOM, 5, vec![pk(B)]);
        assert!(
            election_due(&c, Some(&only_b), &view(B, &[], 10), None).elect,
            "first among those on the roster"
        );
        assert!(!election_due(&c, Some(&only_b), &view(A, &[], 60), None).elect);
        // Linked to the host, the host itself, or an ended room: nothing.
        assert_eq!(
            election_due(&c, Some(&r), &view(A, &[(H, false)], 200), None),
            Due::default()
        );
        assert_eq!(election_due(&c, Some(&r), &view(H, &[], 200), None), Due::default());
        let closed = c.append(&key(H), Op::Close).unwrap();
        assert_eq!(
            election_due(&closed, Some(&r), &view(A, &[], 200), None),
            Due::default()
        );
    }
}
