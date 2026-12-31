//! Invite codes: a random UUID v4 (122 random bits), e.g. `1b4e28ba-2fa1-41d2-883f-0016d3cca427`. DHT nodes see only
//! the topic hashed from it, so the code stays a secret members and guests prove to each other with the code key.

use blake2::Blake2b;
use blake2::digest::Digest;
use blake2::digest::consts::U32;

use crate::keys::Secret32;
use crate::names::{INVITE_KEY, INVITE_TOPIC, prefix};

/// Longer input is refused before looking at it (a paste of a whole document isn't a code).
const MAX_INPUT: usize = 256;

/// A room's invite code, normalised: a lower-case dashed UUID v4. A secret: `Debug` never shows it.
pub struct InviteCode(String);

impl InviteCode {
    /// The code made from 16 random bytes, with the version (4) and RFC 4122 variant bits set.
    #[must_use]
    pub fn generate(random: [u8; 16]) -> Self {
        let v = u128::from_be_bytes(random) & !(0xf << 76 | 0b11 << 62) | (0x4 << 76 | 0b10 << 62);
        Self(dashed(v))
    }

    /// The code in `input`, typed or pasted loosely: any case, with or without its dashes, with spaces or line
    /// breaks anywhere. `None` unless it's a UUID v4.
    #[must_use]
    pub fn normalize(input: &str) -> Option<Self> {
        if input.len() > MAX_INPUT {
            return None;
        }
        // The C++ app removed JavaScript's `\s` and dashes; `\s` also covers the byte order mark.
        let hex: String = input
            .chars()
            .filter(|&c| !(c.is_whitespace() || c == '-' || c == '\u{feff}'))
            .collect();
        if hex.len() != 32 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        let v = u128::from_str_radix(&hex, 16).ok()?;
        (v >> 76 & 0xf == 4 && v >> 62 & 0b11 == 0b10).then(|| Self(dashed(v)))
    }

    /// The code, to show the user and share.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// The topic members listen on, which DHT nodes see: BLAKE2b-256(`D("invite-topic")` ‖ code).
    #[must_use]
    pub fn topic(&self) -> [u8; 32] {
        self.hash(INVITE_TOPIC)
    }

    /// The key both sides prove the code with; never leaves the device: BLAKE2b-256(`D("invite-key")` ‖ code).
    #[must_use]
    pub fn key(&self) -> Secret32 {
        Secret32::new(self.hash(INVITE_KEY))
    }

    fn hash(&self, domain: &str) -> [u8; 32] {
        Blake2b::<U32>::new()
            .chain_update(prefix(domain))
            .chain_update(&self.0)
            .finalize()
            .into()
    }
}

impl std::fmt::Debug for InviteCode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("InviteCode(..)")
    }
}

/// `v` as 32 lower-case hex digits in the 8-4-4-4-12 layout.
fn dashed(v: u128) -> String {
    format!(
        "{:08x}-{:04x}-{:04x}-{:04x}-{:012x}",
        v >> 96,
        v >> 80 & 0xffff,
        v >> 64 & 0xffff,
        v >> 48 & 0xffff,
        v & 0xffff_ffff_ffff
    )
}

#[cfg(test)]
#[allow(clippy::indexing_slicing, reason = "tests cut a known ASCII code")]
mod tests {
    use super::*;

    const CODE: &str = "1b4e28ba-2fa1-41d2-883f-0016d3cca427";

    fn is_v4(code: &str) -> bool {
        // The C++ app's pattern, checked character by character.
        let c: Vec<char> = code.chars().collect();
        c.len() == 36
            && c.iter().enumerate().all(|(i, &ch)| match i {
                8 | 13 | 18 | 23 => ch == '-',
                14 => ch == '4',
                19 => "89ab".contains(ch),
                _ => ch.is_ascii_digit() || ('a'..='f').contains(&ch),
            })
    }

    #[test]
    fn generated_codes_are_v4_and_follow_the_random_bytes() {
        for random in [[0; 16], [0xff; 16], *b"0123456789abcdef"] {
            let code = InviteCode::generate(random);
            assert!(is_v4(code.as_str()), "{}", code.as_str());
        }
        assert_eq!(
            InviteCode::generate([0; 16]).as_str(),
            "00000000-0000-4000-8000-000000000000"
        );
        assert_eq!(
            InviteCode::generate([0xff; 16]).as_str(),
            "ffffffff-ffff-4fff-bfff-ffffffffffff"
        );
        assert_ne!(
            InviteCode::generate([1; 16]).as_str(),
            InviteCode::generate([2; 16]).as_str()
        );
    }

    #[test]
    fn loosely_typed_codes_normalise() {
        let ok = |input: &str| InviteCode::normalize(input).map(|c| c.as_str().to_owned());
        assert_eq!(
            ok(&format!("  {} ", CODE.to_uppercase().replace('-', ""))).as_deref(),
            Some(CODE)
        );
        assert_eq!(
            ok(&format!("{}\n{}", &CODE[..19], &CODE[19..])).as_deref(),
            Some(CODE),
            "a wrapped paste"
        );
        assert_eq!(ok(&format!("\u{feff}{CODE}\r\n")).as_deref(), Some(CODE));
        assert_eq!(ok(CODE).as_deref(), Some(CODE));
    }

    #[test]
    fn anything_else_is_refused() {
        for bad in [
            "purple-falcon-river",
            &CODE[..CODE.len() - 1],
            &format!("{}1{}", &CODE[..14], &CODE[15..]), // version 1
            &format!("{}c{}", &CODE[..19], &CODE[20..]), // not the RFC 4122 variant
            &format!("{CODE}0"),
            &format!("+{}", &CODE[1..]),
            "",
        ] {
            assert!(InviteCode::normalize(bad).is_none(), "{bad:?}");
        }
        // Over the limit even though it's the code with padding.
        assert!(InviteCode::normalize(&format!("{CODE}{}", " ".repeat(MAX_INPUT - CODE.len()))).is_some());
        assert!(InviteCode::normalize(&format!("{CODE}{}", " ".repeat(MAX_INPUT - CODE.len() + 1))).is_none());
    }

    #[test]
    fn topic_and_key_are_domain_separated_hashes() {
        // Python's hashlib.blake2b(b"cinevale/room/v1/<domain>\0" + code, digest_size=32).
        let code = InviteCode::normalize(CODE).unwrap();
        let hex = |b: &[u8]| b.iter().fold(String::new(), |s, x| s + &format!("{x:02x}"));
        assert_eq!(
            hex(&code.topic()),
            "859b79161132ebbcadc39f8237c04fa84287d78869e10f9c6634416c043f8c70"
        );
        assert_eq!(
            hex(code.key().expose()),
            "2d6a57fdf6082f6a7a7831d9bb14979f4a6e4d375032721f80f192661baae021"
        );
        assert_ne!(&code.topic(), code.key().expose(), "the code key is the topic");
    }

    #[test]
    fn debug_never_shows_the_code() {
        let code = InviteCode::normalize(CODE).unwrap();
        assert_eq!(format!("{code:?}"), "InviteCode(..)");
        assert_eq!(format!("{:?}", code.key()), "Secret32(32 bytes)");
    }
}
