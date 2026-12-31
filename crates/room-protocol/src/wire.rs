//! Every message room members and guests send each other, one per transport message (watch-party PLAN.md section 3.5),
//! each field checked as it's decoded: lists and texts within their caps, IDs and numbers valid ([`crate::media`]),
//! member keys canonical, invite codes in their normal form. Signatures, proofs and whether a message is allowed from
//! that link at that moment are the receiver's to check.
//!
//! The first byte is the message kind; a first message ([`Wire::Hello`], [`Wire::Invite`]) has the protocol version
//! right after it, so those three bytes stay readable by every later version and a v2 peer is told apart from garbage.

use crate::code::InviteCode;
use crate::codec::{Decode, DecodeError, Encode, Reader, Writer};
use crate::keys::Secret32;
use crate::ledger::Entry;
use crate::limits::{MAX_CHAT, MAX_NAME, MAX_OPS};
use crate::media::{Control, MediaState, ReadyState, Share};
use crate::roster::{Rekey, Roster, Ticket};
use crate::text;

/// The protocol version this build speaks.
pub const PROTOCOL_VERSION: u16 = 1;

/// One message.
#[derive(Debug)]
pub enum Wire {
    /// A member's first message on a link.
    Hello(Hello),
    /// A guest's first message: the knock proves the invite code.
    Invite {
        /// The guest's proof of the code key (`ProofKind::Knock`).
        knock: [u8; 32],
        /// The name the guest typed, at most [`MAX_NAME`] UTF-16 units.
        name: String,
    },
    /// Member to an approved guest: the room secret and chain, and a ticket from a member that isn't the host.
    Admit {
        /// The room secret.
        secret: Secret32,
        /// The room's chain.
        chain: Vec<Entry>,
        /// The admitting member's ticket for the guest.
        ticket: Option<Ticket>,
    },
    /// A member declined the guest.
    Denied,
    /// A chat message, at most [`MAX_CHAT`] UTF-16 units.
    Chat(String),
    /// The sender's chain.
    Chain(Vec<Entry>),
    /// A kick's new room secret.
    Rekey(Rekey),
    /// The current invite code (checked against the topic the chain names).
    Code(InviteCode),
    /// The host's newest roster.
    Roster(Roster),
    /// A candidate asking for votes.
    Elect(Elect),
    /// A vote for the receiver's candidacy.
    Vote {
        /// The takeover entry's index the vote is for.
        d: u16,
        /// The election attempt.
        attempt: u32,
        /// The voter's signature over the ballot.
        sig: [u8; 64],
    },
    /// The host's playback state at `at` (Unix ms, the host's clock); host only, on the host's own link.
    Media {
        /// The state.
        state: MediaState,
        /// When.
        at: i64,
    },
    /// A member's request to the host of a media-Anyone room.
    Control(Control),
    /// Whether the sender can play, and whether it plays on a TV.
    Ready {
        /// Ready, buffering or no file.
        state: ReadyState,
        /// Playing on a TV.
        casting: bool,
    },
    /// A title offered to the room.
    Share(Share),
    /// A clock ping at `t` (Unix ms, the sender's clock).
    Ping {
        /// When it was sent.
        t: i64,
    },
    /// The answer to a ping.
    Pong {
        /// The ping's `t`.
        ping: i64,
        /// When it was answered (the answerer's clock).
        t: i64,
    },
    /// To a listed member that proved an old secret: our chain and the newest kick's re-key (`index.js:483-496`).
    CatchUp {
        /// Our chain.
        chain: Vec<Entry>,
        /// The newest kick's re-key.
        rekey: Option<Rekey>,
    },
    /// Leaving on purpose.
    Bye,
}

/// A member's first message: proof of the room secret, and of the code to a guest.
#[derive(Debug)]
pub struct Hello {
    /// Proof of the room secret (`ProofKind::Auth`).
    pub auth: [u8; 32],
    /// Proof of the code key, to a guest that knocked.
    pub knock: Option<[u8; 32]>,
    /// The sender's name, at most [`MAX_NAME`] UTF-16 units.
    pub name: String,
    /// The sender's chain, when the receiver may not have it.
    pub chain: Option<Vec<Entry>>,
    /// A just-admitted guest's ticket.
    pub ticket: Option<Ticket>,
}

/// A candidate's request for votes: for takeover entry `d`, in election `attempt`, counted against `roster`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Elect {
    /// The takeover entry's index (the candidate's chain length).
    pub d: u16,
    /// The attempt.
    pub attempt: u32,
    /// The host's roster the votes are counted against.
    pub roster: Roster,
}

/// An invite code's normal form.
const CODE_BYTES: u16 = 36;

fn write_chain(w: &mut Writer, chain: &[Entry]) {
    w.list(chain, MAX_OPS);
}

fn read_version(r: &mut Reader<'_>) -> Result<(), DecodeError> {
    match u16::decode(r)? {
        PROTOCOL_VERSION => Ok(()),
        v => Err(DecodeError::Version(v)),
    }
}

impl Encode for Wire {
    #[allow(clippy::too_many_lines, reason = "one arm per message kind")]
    fn encode(&self, w: &mut Writer) {
        match self {
            Wire::Hello(h) => {
                0u8.encode(w);
                PROTOCOL_VERSION.encode(w);
                h.auth.encode(w);
                h.knock.encode(w);
                text::write(w, &h.name, MAX_NAME);
                match &h.chain {
                    None => 0u8.encode(w),
                    Some(chain) => {
                        1u8.encode(w);
                        write_chain(w, chain);
                    }
                }
                h.ticket.encode(w);
            }
            Wire::Invite { knock, name } => {
                1u8.encode(w);
                PROTOCOL_VERSION.encode(w);
                knock.encode(w);
                text::write(w, name, MAX_NAME);
            }
            Wire::Admit { secret, chain, ticket } => {
                2u8.encode(w);
                secret.encode(w);
                write_chain(w, chain);
                ticket.encode(w);
            }
            Wire::Denied => 3u8.encode(w),
            Wire::Chat(text) => {
                4u8.encode(w);
                text::write(w, text, MAX_CHAT);
            }
            Wire::Chain(chain) => {
                5u8.encode(w);
                write_chain(w, chain);
            }
            Wire::Rekey(rekey) => {
                6u8.encode(w);
                rekey.encode(w);
            }
            Wire::Code(code) => {
                7u8.encode(w);
                w.str(code.as_str(), CODE_BYTES);
            }
            Wire::Roster(roster) => {
                8u8.encode(w);
                roster.encode(w);
            }
            Wire::Elect(Elect { d, attempt, roster }) => {
                9u8.encode(w);
                d.encode(w);
                attempt.encode(w);
                roster.encode(w);
            }
            Wire::Vote { d, attempt, sig } => {
                10u8.encode(w);
                d.encode(w);
                attempt.encode(w);
                sig.encode(w);
            }
            Wire::Media { state, at } => {
                11u8.encode(w);
                state.encode(w);
                at.encode(w);
            }
            Wire::Control(control) => {
                12u8.encode(w);
                control.encode(w);
            }
            Wire::Ready { state, casting } => {
                13u8.encode(w);
                state.encode(w);
                casting.encode(w);
            }
            Wire::Share(share) => {
                14u8.encode(w);
                share.encode(w);
            }
            Wire::Ping { t } => {
                15u8.encode(w);
                t.encode(w);
            }
            Wire::Pong { ping, t } => {
                16u8.encode(w);
                ping.encode(w);
                t.encode(w);
            }
            Wire::CatchUp { chain, rekey } => {
                17u8.encode(w);
                write_chain(w, chain);
                rekey.encode(w);
            }
            Wire::Bye => 18u8.encode(w),
        }
    }
}

impl Decode for Wire {
    fn decode(r: &mut Reader<'_>) -> Result<Self, DecodeError> {
        Ok(match u8::decode(r)? {
            0 => {
                read_version(r)?;
                Wire::Hello(Hello {
                    auth: Decode::decode(r)?,
                    knock: Decode::decode(r)?,
                    name: text::read(r, MAX_NAME)?,
                    chain: Decode::decode(r)?,
                    ticket: Decode::decode(r)?,
                })
            }
            1 => {
                read_version(r)?;
                Wire::Invite {
                    knock: Decode::decode(r)?,
                    name: text::read(r, MAX_NAME)?,
                }
            }
            2 => Wire::Admit {
                secret: Decode::decode(r)?,
                chain: Decode::decode(r)?,
                ticket: Decode::decode(r)?,
            },
            3 => Wire::Denied,
            4 => Wire::Chat(text::read(r, MAX_CHAT)?),
            5 => Wire::Chain(Decode::decode(r)?),
            6 => Wire::Rekey(Decode::decode(r)?),
            7 => {
                let text = r.str(CODE_BYTES)?;
                // Only the normal form, so the encoding stays canonical.
                let code = InviteCode::normalize(&text)
                    .filter(|c| c.as_str() == text)
                    .ok_or(DecodeError::Value)?;
                Wire::Code(code)
            }
            8 => Wire::Roster(Decode::decode(r)?),
            9 => Wire::Elect(Elect {
                d: Decode::decode(r)?,
                attempt: Decode::decode(r)?,
                roster: Decode::decode(r)?,
            }),
            10 => Wire::Vote {
                d: Decode::decode(r)?,
                attempt: Decode::decode(r)?,
                sig: Decode::decode(r)?,
            },
            11 => Wire::Media {
                state: Decode::decode(r)?,
                at: Decode::decode(r)?,
            },
            12 => Wire::Control(Decode::decode(r)?),
            13 => Wire::Ready {
                state: Decode::decode(r)?,
                casting: Decode::decode(r)?,
            },
            14 => Wire::Share(Decode::decode(r)?),
            15 => Wire::Ping { t: Decode::decode(r)? },
            16 => Wire::Pong {
                ping: Decode::decode(r)?,
                t: Decode::decode(r)?,
            },
            17 => Wire::CatchUp {
                chain: Decode::decode(r)?,
                rekey: Decode::decode(r)?,
            },
            18 => Wire::Bye,
            tag => return Err(DecodeError::Tag(tag)),
        })
    }
}

#[cfg(test)]
#[allow(clippy::indexing_slicing, reason = "tests patch known encodings")]
mod tests {
    use ed25519_dalek::SigningKey;
    use proptest::prelude::*;

    use super::*;
    use crate::codec::{from_bytes, to_bytes};
    use crate::ledger::{Chain, InvitePolicy, MediaPolicy, MemberKey, RoomId, RoomOptions};
    use crate::limits::{MAX_MESSAGE, MAX_VOTES};
    use crate::media::tests::{share, state};
    use crate::roster::{Ballot, Vote};

    const CODE: &str = "1b4e28ba-2fa1-41d2-883f-0016d3cca427";

    fn key(n: u8) -> SigningKey {
        SigningKey::from_bytes(&[n; 32])
    }

    fn chain() -> Vec<Entry> {
        let opts = RoomOptions {
            invite: InvitePolicy::Anyone,
            media: MediaPolicy::Anyone,
        };
        let c = Chain::create(&key(1), RoomId([7; 32]), opts)
            .append(
                &key(1),
                crate::ledger::Op::Add {
                    key: MemberKey::of(&key(2)),
                    via: None,
                },
            )
            .unwrap()
            .append(&key(1), crate::ledger::Op::Kick(MemberKey::of(&key(2))))
            .unwrap();
        c.entries().to_vec()
    }

    fn roster() -> Roster {
        Roster::sign(&key(1), &RoomId([7; 32]), 42, vec![MemberKey::of(&key(2))])
    }

    /// One message of every kind.
    fn every_kind() -> Vec<Wire> {
        let ticket = Ticket::sign(&key(2), &RoomId([7; 32]), &MemberKey::of(&key(3)));
        let rekey = || Rekey::sign(&key(1), &RoomId([7; 32]), 2, Secret32::new([5; 32]));
        vec![
            Wire::Hello(Hello {
                auth: [1; 32],
                knock: Some([2; 32]),
                name: "Sam".to_owned(),
                chain: Some(chain()),
                ticket: Some(ticket.clone()),
            }),
            Wire::Hello(Hello {
                auth: [1; 32],
                knock: None,
                name: String::new(),
                chain: None,
                ticket: None,
            }),
            Wire::Invite {
                knock: [3; 32],
                name: "ദീപ".to_owned(),
            },
            Wire::Admit {
                secret: Secret32::new([4; 32]),
                chain: chain(),
                ticket: Some(ticket),
            },
            Wire::Denied,
            Wire::Chat("héllo ദ".to_owned()),
            Wire::Chain(chain()),
            Wire::Rekey(rekey()),
            Wire::Code(InviteCode::normalize(CODE).unwrap()),
            Wire::Roster(roster()),
            Wire::Elect(Elect {
                d: 3,
                attempt: 1,
                roster: roster(),
            }),
            Wire::Vote {
                d: 3,
                attempt: 1,
                sig: [6; 64],
            },
            Wire::Media { state: state(), at: -1 },
            Wire::Control(Control::Seek { position_us: 1 }),
            Wire::Ready {
                state: ReadyState::Buffering,
                casting: true,
            },
            Wire::Share(share()),
            Wire::Ping { t: 1_700_000_000_000 },
            Wire::Pong { ping: 1, t: 2 },
            Wire::CatchUp {
                chain: chain(),
                rekey: Some(rekey()),
            },
            Wire::CatchUp {
                chain: chain(),
                rekey: None,
            },
            Wire::Bye,
        ]
    }

    #[test]
    fn every_kind_round_trips() {
        for m in every_kind() {
            let bytes = to_bytes(&m);
            let back = from_bytes::<Wire>(&bytes).unwrap_or_else(|e| unreachable!("{m:?}: {e}"));
            assert_eq!(to_bytes(&back), bytes, "{m:?}");
            assert_eq!(format!("{back:?}"), format!("{m:?}"));
        }
    }

    #[test]
    fn a_first_message_from_another_version_says_which() {
        let all = every_kind();
        for m in [&all[0], &all[2]] {
            let mut bytes = to_bytes(m);
            bytes[1..3].copy_from_slice(&2u16.to_be_bytes());
            assert_eq!(from_bytes::<Wire>(&bytes).err(), Some(DecodeError::Version(2)));
            // Only the version is read: whatever a v2 message carries after it is never parsed.
            assert_eq!(from_bytes::<Wire>(&bytes[..3]).err(), Some(DecodeError::Version(2)));
            bytes[1..3].copy_from_slice(&0u16.to_be_bytes());
            assert_eq!(from_bytes::<Wire>(&bytes).err(), Some(DecodeError::Version(0)));
        }
        assert_eq!(
            &to_bytes(&every_kind()[0])[..3],
            [0, 0, 1],
            "kind then version, fixed for every version"
        );
    }

    #[test]
    fn unknown_kinds_and_trailing_bytes_are_refused() {
        assert_eq!(from_bytes::<Wire>(&[19]).err(), Some(DecodeError::Tag(19)));
        assert_eq!(from_bytes::<Wire>(&[0xff]).err(), Some(DecodeError::Tag(0xff)));
        assert_eq!(from_bytes::<Wire>(&[18, 0]).err(), Some(DecodeError::Trailing));
        assert_eq!(from_bytes::<Wire>(&[]).err(), Some(DecodeError::Truncated));
    }

    fn text_message(kind: u8, text: &str) -> Vec<u8> {
        let mut w = Writer::new();
        kind.encode(&mut w);
        if kind == 1 {
            PROTOCOL_VERSION.encode(&mut w);
            [3u8; 32].encode(&mut w);
        }
        w.str(text, u16::MAX);
        w.into_bytes()
    }

    #[test]
    fn names_and_chat_are_capped_in_units_and_bytes() {
        let ok = |kind, text: &str| from_bytes::<Wire>(&text_message(kind, text)).is_ok();
        assert!(ok(1, &"x".repeat(MAX_NAME)));
        assert!(!ok(1, &"x".repeat(MAX_NAME + 1)));
        assert!(ok(1, &"😀".repeat(MAX_NAME / 2)), "an emoji costs two units");
        assert!(!ok(1, &format!("x{}", "😀".repeat(MAX_NAME / 2))));
        assert!(ok(4, &"ദ".repeat(MAX_CHAT)));
        assert!(!ok(4, &"x".repeat(MAX_CHAT + 1)));
        assert!(!ok(4, &"x".repeat(4 * MAX_CHAT + 1)), "bytes over the cap");
        let mut bad_utf8 = text_message(4, "ab");
        bad_utf8[4] = 0xff;
        assert_eq!(from_bytes::<Wire>(&bad_utf8).err(), Some(DecodeError::Utf8));
    }

    #[test]
    fn only_a_code_in_its_normal_form_is_taken() {
        for text in [CODE.to_uppercase(), CODE.replace('-', ""), "not a code".to_owned()] {
            assert_eq!(
                from_bytes::<Wire>(&text_message(7, &text)).err(),
                Some(DecodeError::Value),
                "{text}"
            );
        }
        assert!(from_bytes::<Wire>(&text_message(7, CODE)).is_ok());
    }

    #[test]
    fn lists_over_their_caps_are_refused_before_reading_items() {
        // A chain of 257 entries, waiting lists of 65 keys: refused from the count alone.
        let mut chain = vec![5u8];
        chain.extend_from_slice(&(MAX_OPS + 1).to_be_bytes());
        assert_eq!(from_bytes::<Wire>(&chain).err(), Some(DecodeError::TooLong));
        let mut media = to_bytes(&Wire::Media { state: state(), at: 0 });
        // playing, position, rate, file: then the waiting count.
        let file = to_bytes(&state().file);
        let at = 1 + 1 + 8 + 2 + file.len();
        media[at..at + 2].copy_from_slice(&65u16.to_be_bytes());
        assert_eq!(from_bytes::<Wire>(&media[..at + 2]).err(), Some(DecodeError::TooLong));
    }

    #[test]
    fn weak_or_non_canonical_member_keys_are_refused() {
        // The identity point is a weak key; in the waiting list it must not decode.
        let mut identity = [0u8; 32];
        identity[0] = 1;
        let mut w = Writer::new();
        11u8.encode(&mut w);
        state().playing.encode(&mut w);
        0u64.encode(&mut w);
        1000u16.encode(&mut w);
        None::<u8>.encode(&mut w);
        1u16.encode(&mut w);
        identity.encode(&mut w);
        0u16.encode(&mut w);
        0i64.encode(&mut w);
        assert_eq!(from_bytes::<Wire>(&w.into_bytes()).err(), Some(DecodeError::Value));
    }

    /// The biggest message: a chain at the decoder's limits (256 elected takeovers with 64-key rosters and 33 votes)
    /// inside a `Hello` with a ticket, under the message cap.
    #[test]
    fn the_largest_message_fits_the_cap() {
        let signers: Vec<SigningKey> = (0..MAX_VOTES).map(|n| key(u8::try_from(n + 10).unwrap())).collect();
        let roster = Roster::sign(
            &key(1),
            &RoomId([7; 32]),
            u64::MAX,
            (0..64).map(|n| MemberKey::of(&key(100 + n))).collect(),
        );
        let ballot = Ballot {
            room: RoomId([7; 32]),
            host: MemberKey::of(&key(1)),
            i: 1,
            attempt: 0,
            roster_seq: 0,
            candidate: MemberKey::of(&key(2)),
        };
        let votes: Vec<Vote> = signers.iter().map(|v| Vote::sign(v, &ballot)).collect();
        let entry = Entry {
            room: RoomId([7; 32]),
            i: u16::MAX,
            prev: [0xff; 32],
            by: MemberKey::of(&key(2)),
            op: crate::ledger::Op::Succeed(crate::ledger::TakeoverProof::Elected {
                attempt: u32::MAX,
                roster,
                votes,
            }),
            sig: [0xff; 64],
        };
        let hello = Wire::Hello(Hello {
            auth: [0; 32],
            knock: Some([0; 32]),
            name: "😀".repeat(MAX_NAME / 2),
            chain: Some(vec![entry; usize::from(MAX_OPS)]),
            ticket: Some(Ticket {
                by: MemberKey::of(&key(2)),
                sig: [0; 64],
            }),
        });
        let bytes = to_bytes(&hello);
        assert!(bytes.len() <= MAX_MESSAGE, "{} bytes", bytes.len());
        assert!(from_bytes::<Wire>(&bytes).is_ok());
    }

    /// Every kind's bytes, made once: building them signs chains, too slow to repeat for each proptest case.
    static ENCODED: std::sync::LazyLock<Vec<Vec<u8>>> =
        std::sync::LazyLock::new(|| every_kind().iter().map(to_bytes).collect());

    proptest! {
        /// Accepted bytes re-encode to exactly themselves; inputs are real messages with one byte changed.
        #[test]
        fn every_accepted_message_is_canonical(
            n in any::<prop::sample::Index>(), at in any::<prop::sample::Index>(), byte in any::<u8>()
        ) {
            let all = &*ENCODED;
            let mut bytes = all[n.index(all.len())].clone();
            let i = at.index(bytes.len());
            bytes[i] = byte;
            if let Ok(m) = from_bytes::<Wire>(&bytes) {
                prop_assert_eq!(to_bytes(&m), bytes);
            }
        }

        #[test]
        fn chat_round_trips(text in "(?s).{0,200}") {
            let bytes = to_bytes(&Wire::Chat(text.clone()));
            let back = from_bytes::<Wire>(&bytes);
            prop_assert!(matches!(back, Ok(Wire::Chat(t)) if t == text));
        }
    }
}
