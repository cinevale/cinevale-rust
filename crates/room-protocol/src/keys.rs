//! Secrets the protocol derives and holds, and what comes from them: room key pairs, room topics and link proofs.
//! Every derivation is keyed BLAKE2b-256 over a domain prefix ([`crate::names`]), as the C++ app's libsodium
//! `crypto_generichash` was.

use blake2::Blake2bMac;
use blake2::digest::Mac;
use blake2::digest::consts::U32;
use ed25519_dalek::SigningKey;
use zeroize::Zeroize;

use crate::code::InviteCode;
use crate::codec::{Decode, DecodeError, Encode, Reader, Writer};
use crate::names::{AUTH, KNOCK, ROOM_KEY, ROOM_TOPIC, prefix};

/// A 32-byte secret (a code key, a room secret, an identity seed): wiped from memory when dropped, never printed, never
/// copied by accident (no `Clone`). A new room secret is `Secret32::new` of 32 random bytes from the caller.
pub struct Secret32([u8; 32]);

impl Secret32 {
    /// Wraps `bytes`.
    #[must_use]
    pub fn new(bytes: [u8; 32]) -> Self {
        Self(bytes)
    }

    /// The secret's bytes, for hashing and MACs.
    #[must_use]
    pub fn expose(&self) -> &[u8; 32] {
        &self.0
    }
}

impl Drop for Secret32 {
    fn drop(&mut self) {
        self.0.zeroize();
    }
}

impl std::fmt::Debug for Secret32 {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Secret32(32 bytes)")
    }
}

/// Sent raw, only to links that proved the room secret (a new member's `Admit`, a kick's re-key).
impl Encode for Secret32 {
    fn encode(&self, w: &mut Writer) {
        w.bytes(&self.0);
    }
}

impl Decode for Secret32 {
    fn decode(r: &mut Reader<'_>) -> Result<Self, DecodeError> {
        r.array().map(Self)
    }
}

/// Our key pair in one room: Ed25519 from seed = BLAKE2b-256(key = identity seed, `D("room-key")` ‖ code). The same
/// identity and code always give the same key, so the room knows a returning member; another room (or a new code)
/// sees an unrelated key.
#[must_use]
pub fn room_signing_key(identity: &Secret32, code: &InviteCode) -> SigningKey {
    let seed = Secret32::new(
        keyed(identity, &[&prefix(ROOM_KEY), code.as_str().as_bytes()])
            .finalize()
            .into_bytes()
            .into(),
    );
    SigningKey::from_bytes(seed.expose())
}

/// The topic room members meet on, which DHT nodes see (so it's hashed, never the secret itself): BLAKE2b-256(key =
/// room secret, `D("room-topic")`).
#[must_use]
pub fn room_topic(secret: &Secret32) -> [u8; 32] {
    keyed(secret, &[&prefix(ROOM_TOPIC)]).finalize().into_bytes().into()
}

/// What a link proof proves.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProofKind {
    /// The room secret (members).
    Auth,
    /// The code key (a guest and the members it knocks on).
    Knock,
}

/// Proof that we know `key`, bound to this encrypted session and to our role in it: BLAKE2b-256(key, `D(kind)` ‖
/// handshake hash ‖ `[initiator]`).
#[must_use]
pub fn link_proof(key: &Secret32, kind: ProofKind, handshake_hash: &[u8; 64], initiator: bool) -> [u8; 32] {
    proof_mac(key, kind, handshake_hash, initiator)
        .finalize()
        .into_bytes()
        .into()
}

/// Whether `proof` is the other side's [`link_proof`] (`their_initiator` = the other side's role), compared in
/// constant time. Our own proof echoed back has our role in it, so it fails.
#[must_use]
pub fn check_link_proof(
    key: &Secret32,
    kind: ProofKind,
    handshake_hash: &[u8; 64],
    their_initiator: bool,
    proof: &[u8; 32],
) -> bool {
    proof_mac(key, kind, handshake_hash, their_initiator)
        .verify_slice(proof)
        .is_ok()
}

fn proof_mac(key: &Secret32, kind: ProofKind, handshake_hash: &[u8; 64], initiator: bool) -> Blake2bMac<U32> {
    let domain = match kind {
        ProofKind::Auth => AUTH,
        ProofKind::Knock => KNOCK,
    };
    keyed(key, &[&prefix(domain), handshake_hash, &[u8::from(initiator)]])
}

/// Keyed BLAKE2b-256 fed with `parts` in order.
fn keyed(key: &Secret32, parts: &[&[u8]]) -> Blake2bMac<U32> {
    // A 32-byte key is always within BLAKE2b's 64-byte limit, the only error.
    let mut mac = Blake2bMac::<U32>::new_from_slice(key.expose()).unwrap_or_else(|_| unreachable!("32-byte key"));
    for part in parts {
        mac.update(part);
    }
    mac
}

#[cfg(test)]
#[allow(clippy::indexing_slicing, reason = "tests flip bytes of known-length samples")]
mod tests {
    use std::fmt::Write;

    use super::*;

    const CODE: &str = "1b4e28ba-2fa1-41d2-883f-0016d3cca427";

    fn code() -> InviteCode {
        InviteCode::normalize(CODE).unwrap()
    }

    /// Bytes `start`, `start + 1`... so each input is easy to rebuild elsewhere.
    fn counting<const N: usize>(start: u8) -> [u8; N] {
        std::array::from_fn(|i| start.wrapping_add(u8::try_from(i).unwrap()))
    }

    fn hex(bytes: &[u8]) -> String {
        bytes.iter().fold(String::new(), |mut s, b| {
            write!(s, "{b:02x}").unwrap();
            s
        })
    }

    #[test]
    fn debug_never_shows_the_bytes() {
        assert_eq!(format!("{:?}", Secret32::new([0xab; 32])), "Secret32(32 bytes)");
    }

    #[test]
    fn signing_key_debug_never_shows_the_seed() {
        let key = room_signing_key(&Secret32::new(counting(0)), &code());
        let shown = format!("{key:?}");
        assert!(!shown.contains(&format!("{:?}", key.to_bytes())), "{shown}");
        assert!(!shown.contains(&hex(&key.to_bytes())), "{shown}");
    }

    /// v1's outputs, pinned. Computed independently with Python's `hashlib.blake2b(data, key=..., digest_size=32)`
    /// and the `cryptography` package's `Ed25519PrivateKey.from_private_bytes(seed).public_key()`, from identity seed
    /// = bytes 0x00..=0x1f, room secret = 0x40..=0x5f, handshake hash = 0x80..=0xbf and the code above.
    #[test]
    fn golden_vectors() {
        let secret = Secret32::new(counting(0x40));
        let hh = counting::<64>(0x80);
        let key = room_signing_key(&Secret32::new(counting(0)), &code());
        assert_eq!(
            hex(&key.to_bytes()),
            "de1e8d072d728eddfde95423cb8c2c8e9d231a334500f1525f6cc6e0cebe2032"
        );
        assert_eq!(
            hex(key.verifying_key().as_bytes()),
            "ae017140da0ba96aab01989f5865867e4719e7d27e52c178d332a2d941fe2f7f"
        );
        assert_eq!(
            hex(&room_topic(&secret)),
            "2b61a6ce75d23d859b8c402410d3112b3e357fa5942869db072141a547a82b59"
        );
        assert_eq!(
            hex(&link_proof(&secret, ProofKind::Auth, &hh, true)),
            "1e4f3d6825cf456cd1dfcd440362e0a74a3978f2f75b1bd435cf1131aa7eefe7"
        );
        assert_eq!(
            hex(&link_proof(&secret, ProofKind::Auth, &hh, false)),
            "cff962af6c3b2a8a152cf9a8ae27daed0403f56727068172453e1dbfd9549e66"
        );
        assert_eq!(
            hex(&link_proof(&code().key(), ProofKind::Knock, &hh, true)),
            "443bf89851691c95eec31576f822e6a7f5d382b2ee61ffc759c2f0cb68dcd543"
        );
    }

    #[test]
    fn room_key_depends_on_identity_and_code() {
        let a = Secret32::new([1; 32]);
        let key = room_signing_key(&a, &code()).to_bytes();
        assert_eq!(key, room_signing_key(&a, &code()).to_bytes());
        assert_ne!(key, room_signing_key(&Secret32::new([2; 32]), &code()).to_bytes());
        assert_ne!(key, room_signing_key(&a, &InviteCode::generate([7; 16])).to_bytes());
    }

    #[test]
    fn a_proof_checks_against_the_role_that_made_it() {
        let secret = Secret32::new([9; 32]);
        for kind in [ProofKind::Auth, ProofKind::Knock] {
            for initiator in [true, false] {
                let proof = link_proof(&secret, kind, &[3; 64], initiator);
                assert!(check_link_proof(&secret, kind, &[3; 64], initiator, &proof));
            }
        }
    }

    #[test]
    fn an_echoed_proof_fails() {
        let secret = Secret32::new([9; 32]);
        for kind in [ProofKind::Auth, ProofKind::Knock] {
            for ours in [true, false] {
                // Our proof sent back to us is checked against the other side's role.
                let mine = link_proof(&secret, kind, &[3; 64], ours);
                assert!(!check_link_proof(&secret, kind, &[3; 64], !ours, &mine));
            }
        }
    }

    #[test]
    fn role_matters() {
        let secret = Secret32::new([9; 32]);
        assert_ne!(
            link_proof(&secret, ProofKind::Auth, &[3; 64], true),
            link_proof(&secret, ProofKind::Auth, &[3; 64], false)
        );
    }

    #[test]
    fn wrong_key_kind_session_or_byte_fails() {
        let secret = Secret32::new([9; 32]);
        let hh = [3; 64];
        let proof = link_proof(&secret, ProofKind::Auth, &hh, true);
        assert!(!check_link_proof(
            &Secret32::new([8; 32]),
            ProofKind::Auth,
            &hh,
            true,
            &proof
        ));
        assert!(!check_link_proof(&secret, ProofKind::Knock, &hh, true, &proof));
        let mut other_hh = hh;
        other_hh[63] ^= 1;
        assert!(!check_link_proof(&secret, ProofKind::Auth, &other_hh, true, &proof));
        for i in 0..32 {
            let mut bad = proof;
            bad[i] ^= 0x80;
            assert!(!check_link_proof(&secret, ProofKind::Auth, &hh, true, &bad), "byte {i}");
        }
    }

    #[test]
    fn room_topic_is_keyed_and_not_the_secret() {
        let secret = Secret32::new([9; 32]);
        assert_ne!(room_topic(&secret), *secret.expose());
        assert_ne!(room_topic(&secret), room_topic(&Secret32::new([8; 32])));
    }

    /// Timing can't be measured reliably in a unit test, so this pins the structure: the check compares through
    /// `Mac::verify_slice` (constant time, through `subtle`), never with `==` on the bytes.
    #[test]
    fn the_check_compares_in_constant_time() {
        let body = include_str!("keys.rs")
            .split("pub fn check_link_proof(")
            .nth(1)
            .and_then(|rest| rest.split("\n}\n").next())
            .unwrap();
        assert!(body.contains(".verify_slice(proof)"), "{body}");
        assert!(!body.contains("=="), "{body}");
    }
}
