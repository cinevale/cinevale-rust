//! Signature and MAC domains: every signed or MAC'd byte string starts with `cinevale/room/v1/<domain>` and a 0x00, so
//! a signature made for one purpose can never be replayed as another. Domains contain no 0x00, so no prefix is the
//! start of another.

use cv_core::names::PROTOCOL_NS;

/// A ledger entry's signature.
pub const ENTRY: &str = "entry";
/// The host's roster signature.
pub const ROSTER: &str = "roster";
/// An election vote's signature.
pub const VOTE: &str = "vote";
/// A guest ticket's signature.
pub const TICKET: &str = "ticket";
/// A re-key's signature.
pub const REKEY: &str = "rekey";
/// A member's link proof.
pub const AUTH: &str = "auth";
/// A guest's link proof with the code key.
pub const KNOCK: &str = "knock";
/// The invite topic, from the code.
pub const INVITE_TOPIC: &str = "invite-topic";
/// The code key, from the code.
pub const INVITE_KEY: &str = "invite-key";
/// The room key pair's seed.
pub const ROOM_KEY: &str = "room-key";
/// The room topic, from the room secret.
pub const ROOM_TOPIC: &str = "room-topic";

/// The bytes that start everything signed or MAC'd in `domain`: `cinevale/room/v1/` ‖ domain ‖ 0x00.
#[must_use]
pub fn prefix(domain: &str) -> Vec<u8> {
    let mut bytes = format!("{PROTOCOL_NS}/room/v1/{domain}").into_bytes();
    bytes.push(0);
    bytes
}

#[cfg(test)]
mod tests {
    use super::*;

    const ALL: [&str; 11] = [
        ENTRY,
        ROSTER,
        VOTE,
        TICKET,
        REKEY,
        AUTH,
        KNOCK,
        INVITE_TOPIC,
        INVITE_KEY,
        ROOM_KEY,
        ROOM_TOPIC,
    ];

    #[test]
    fn prefix_is_namespace_version_domain_and_a_zero() {
        // As the plan writes it (watch-party PLAN.md section 3.2).
        assert_eq!(prefix(ENTRY), b"cinevale/room/v1/entry\0");
        assert_eq!(prefix(INVITE_TOPIC), b"cinevale/room/v1/invite-topic\0");
    }

    #[test]
    fn domains_are_distinct_and_have_no_zero() {
        for (i, a) in ALL.iter().enumerate() {
            assert!(!a.is_empty() && !a.contains('\0'), "{a:?}");
            for b in ALL.iter().skip(i + 1) {
                assert_ne!(a, b);
            }
        }
    }
}
