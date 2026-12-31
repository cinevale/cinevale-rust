//! Ids shared by several features, each checked when it's made (AGENTS.md section 5: IDs are validated before they
//! reach a path, a query or a peer). A value of these types is always valid.
//!
//! Ids used by one feature only live in that feature's crate.

use std::fmt;
use std::str::FromStr;

/// Why a text isn't a valid id.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("not a valid {kind}")]
pub struct InvalidId {
    kind: &'static str,
}

const fn invalid(kind: &'static str) -> InvalidId {
    InvalidId { kind }
}

/// A TMDB id: a positive number of at most 12 digits.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct TmdbId(u64);

impl TmdbId {
    /// The largest id accepted (12 digits, as the C++ app's `^[0-9]{1,12}$`).
    pub const MAX: u64 = 999_999_999_999;

    /// Checks a number.
    ///
    /// # Errors
    /// [`InvalidId`] for 0 or more than 12 digits.
    pub fn new(value: u64) -> Result<Self, InvalidId> {
        if (1..=Self::MAX).contains(&value) {
            Ok(Self(value))
        } else {
            Err(invalid("TMDB id"))
        }
    }

    /// The number.
    #[must_use]
    pub fn get(self) -> u64 {
        self.0
    }
}

impl FromStr for TmdbId {
    type Err = InvalidId;
    fn from_str(s: &str) -> Result<Self, InvalidId> {
        if s.is_empty() || s.len() > 12 || !s.bytes().all(|b| b.is_ascii_digit()) {
            return Err(invalid("TMDB id"));
        }
        Self::new(s.parse().map_err(|_| invalid("TMDB id"))?)
    }
}

impl fmt::Display for TmdbId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

/// A movie or a series.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum MediaKind {
    /// A movie (TMDB's `movie`).
    Movie,
    /// A series (TMDB's `tv`).
    Series,
}

impl MediaKind {
    /// TMDB's name for it: `movie` or `tv`.
    #[must_use]
    pub fn tmdb_name(self) -> &'static str {
        match self {
            Self::Movie => "movie",
            Self::Series => "tv",
        }
    }
}

impl FromStr for MediaKind {
    type Err = InvalidId;
    fn from_str(s: &str) -> Result<Self, InvalidId> {
        match s {
            "movie" => Ok(Self::Movie),
            "tv" => Ok(Self::Series),
            _ => Err(invalid("media kind")),
        }
    }
}

/// One title: a movie or a series, by its TMDB id.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct TitleKey {
    /// Movie or series.
    pub kind: MediaKind,
    /// Its TMDB id.
    pub tmdb: TmdbId,
}

/// A season and an episode number, each 0–9999 (season 0 holds a series' specials).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct SeasonEpisode {
    season: u16,
    episode: u16,
}

impl SeasonEpisode {
    /// The largest season or episode number accepted.
    pub const MAX: u16 = 9999;

    /// Checks both numbers.
    ///
    /// # Errors
    /// [`InvalidId`] when either is above [`Self::MAX`].
    pub fn new(season: u16, episode: u16) -> Result<Self, InvalidId> {
        if season <= Self::MAX && episode <= Self::MAX {
            Ok(Self { season, episode })
        } else {
            Err(invalid("season and episode"))
        }
    }

    /// The season.
    #[must_use]
    pub fn season(self) -> u16 {
        self.season
    }

    /// The episode.
    #[must_use]
    pub fn episode(self) -> u16 {
        self.episode
    }
}

impl fmt::Display for SeasonEpisode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "S{:02}E{:02}", self.season, self.episode)
    }
}

/// A live TV channel's id: a letter or digit, then up to 99 letters, digits, `_`, `.` or `-` (the C++ app's rule).
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ChannelId(String);

impl FromStr for ChannelId {
    type Err = InvalidId;
    fn from_str(s: &str) -> Result<Self, InvalidId> {
        let mut bytes = s.bytes();
        let first_ok = bytes.next().is_some_and(|b| b.is_ascii_alphanumeric());
        let rest_ok = bytes.all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-'));
        if first_ok && rest_ok && s.len() <= 100 {
            Ok(Self(s.to_owned()))
        } else {
            Err(invalid("channel id"))
        }
    }
}

impl ChannelId {
    /// The id.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for ChannelId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// A web video's id: exactly 11 letters, digits, `_` or `-`. Rooms share this id, never a link.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct VideoId(String);

impl FromStr for VideoId {
    type Err = InvalidId;
    fn from_str(s: &str) -> Result<Self, InvalidId> {
        if s.len() == 11 && s.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-')) {
            Ok(Self(s.to_owned()))
        } else {
            Err(invalid("video id"))
        }
    }
}

impl VideoId {
    /// The id.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for VideoId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

fn parse_hex<const N: usize>(s: &str, kind: &'static str) -> Result<[u8; N], InvalidId> {
    if s.len() != N * 2 {
        return Err(invalid(kind));
    }
    let mut out = [0u8; N];
    let (pairs, _) = s.as_bytes().as_chunks::<2>();
    for (byte, pair) in out.iter_mut().zip(pairs) {
        let text = std::str::from_utf8(pair).map_err(|_| invalid(kind))?;
        // Strict: only hex digits (from_str_radix alone would accept a leading '+').
        if !text.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(invalid(kind));
        }
        *byte = u8::from_str_radix(text, 16).map_err(|_| invalid(kind))?;
    }
    Ok(out)
}

fn write_hex(f: &mut fmt::Formatter<'_>, bytes: &[u8]) -> fmt::Result {
    bytes.iter().try_for_each(|b| write!(f, "{b:02x}"))
}

/// A torrent's v1 info hash (or a v2 hash cut to 20 bytes): our stable torrent id. Text form: 40 hex digits.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct InfoHash(pub [u8; 20]);

impl FromStr for InfoHash {
    type Err = InvalidId;
    fn from_str(s: &str) -> Result<Self, InvalidId> {
        parse_hex(s, "info hash").map(Self)
    }
}

impl fmt::Display for InfoHash {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write_hex(f, &self.0)
    }
}

/// A file's fingerprint (BLAKE3 of its size and its first and last 64 KiB): how two copies of a file are recognised
/// without sending a path. Text form: 64 hex digits.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Fingerprint(pub [u8; 32]);

impl FromStr for Fingerprint {
    type Err = InvalidId;
    fn from_str(s: &str) -> Result<Self, InvalidId> {
        parse_hex(s, "fingerprint").map(Self)
    }
}

impl fmt::Display for Fingerprint {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write_hex(f, &self.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    #[test]
    fn tmdb_ids() {
        assert_eq!("550".parse::<TmdbId>().map(TmdbId::get), Ok(550));
        for bad in ["", "0", "-1", "+5", "1234567890123", "12a", " 5", "５"] {
            assert!(bad.parse::<TmdbId>().is_err(), "{bad:?}");
        }
        assert!(TmdbId::new(TmdbId::MAX).is_ok());
        assert!(TmdbId::new(TmdbId::MAX + 1).is_err());
    }

    #[test]
    fn media_kinds_use_tmdb_names() {
        assert_eq!("tv".parse(), Ok(MediaKind::Series));
        assert_eq!(MediaKind::Movie.tmdb_name(), "movie");
        assert!("show".parse::<MediaKind>().is_err());
    }

    #[test]
    fn season_episode_bounds_and_display() {
        assert_eq!(SeasonEpisode::new(1, 2).unwrap().to_string(), "S01E02");
        assert!(SeasonEpisode::new(10_000, 1).is_err());
        assert!(SeasonEpisode::new(0, 0).is_ok());
    }

    #[test]
    fn channel_ids() {
        for ok in ["BBCOne.uk", "a", "x-y_z.1"] {
            assert!(ok.parse::<ChannelId>().is_ok(), "{ok}");
        }
        for bad in ["", ".hidden", "-x", "a/b", "a b", "../x", &"a".repeat(101)] {
            assert!(bad.parse::<ChannelId>().is_err(), "{bad:?}");
        }
    }

    #[test]
    fn video_ids_are_exactly_eleven_safe_characters() {
        assert!("abcDEF123_-".parse::<VideoId>().is_ok());
        for bad in ["", "abcDEF123_", "abcDEF123_-x", "abc/EF123_-", "abc EF123_-"] {
            assert!(bad.parse::<VideoId>().is_err(), "{bad:?}");
        }
    }

    #[test]
    fn hashes_are_strict_hex() {
        let hex = "0123456789abcdef0123456789abcdef01234567";
        assert_eq!(hex.parse::<InfoHash>().unwrap().to_string(), hex);
        assert_eq!(hex.to_uppercase().parse::<InfoHash>().unwrap().to_string(), hex);
        for bad in [
            "",
            &hex[1..],
            "+123456789abcdef0123456789abcdef01234567",
            "g123456789abcdef0123456789abcdef01234567",
        ] {
            assert!(bad.parse::<InfoHash>().is_err(), "{bad:?}");
        }
        assert!("ab".repeat(32).parse::<Fingerprint>().is_ok());
    }

    proptest! {
        // Hex ids round-trip through text, and anything that parses prints back the same (lower case).
        #[test]
        fn info_hash_round_trips(bytes in proptest::array::uniform20(any::<u8>())) {
            let id = InfoHash(bytes);
            prop_assert_eq!(id.to_string().parse::<InfoHash>(), Ok(id));
        }

        // No text that a channel id accepts can name a path outside a folder.
        #[test]
        fn channel_ids_are_safe_file_names(s in "\\PC{0,120}") {
            if let Ok(id) = s.parse::<ChannelId>() {
                prop_assert!(!id.as_str().contains(['/', '\\']) && !id.as_str().starts_with('.'));
            }
        }

        // Parsing never panics, whatever the input.
        #[test]
        fn parsing_never_panics(s in "(?s).{0,80}") {
            let _ = s.parse::<TmdbId>();
            let _ = s.parse::<ChannelId>();
            let _ = s.parse::<VideoId>();
            let _ = s.parse::<InfoHash>();
            let _ = s.parse::<Fingerprint>();
        }
    }
}
