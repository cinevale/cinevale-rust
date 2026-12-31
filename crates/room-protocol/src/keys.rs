//! Secrets the protocol derives and holds.

use zeroize::Zeroize;

/// A 32-byte secret (a code key, later room secrets and identity seeds): wiped from memory when dropped, never printed.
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn debug_never_shows_the_bytes() {
        assert_eq!(format!("{:?}", Secret32::new([0xab; 32])), "Secret32(32 bytes)");
    }
}
