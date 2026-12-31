//! Playback state, control requests, readiness and shared titles as room members send them, each checked as it's
//! decoded: IDs only (never a link or a path), every number in range (`index.js:96-122`, `:572-611`;
//! `src/room/ShareData.h`). A value that fails any check is refused whole.

use std::str::FromStr;

use cv_core::ids::{ChannelId, Fingerprint, InfoHash, MediaKind, SeasonEpisode, TmdbId, VideoId};

use crate::codec::{Decode, DecodeError, Encode, Reader, Writer};
use crate::ledger::{MediaPolicy, MemberKey, RoomState};
use crate::limits::{
    MAX_FILE_NAME, MAX_FILE_SIZE, MAX_MEMBERS, MAX_SHARE_SIZE, MAX_SHARE_TEXT, MAX_STREAM, RATE_PERMILLE, YEAR,
};
use crate::text;

/// The host's playback: the room's clock.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MediaState {
    /// Playing (else paused).
    pub playing: bool,
    /// Where the host is, in microseconds.
    pub position_us: u64,
    /// The room's speed in permille, within [`RATE_PERMILLE`].
    pub rate_permille: u16,
    /// What the host plays.
    pub file: Option<MediaFile>,
    /// Who the room waits for, at most [`MAX_MEMBERS`].
    pub waiting: Vec<MemberKey>,
    /// Who plays on a TV, at most [`MAX_MEMBERS`].
    pub casting: Vec<MemberKey>,
}

/// The host's file, for members to find their own copy.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MediaFile {
    /// Its name, at most [`MAX_FILE_NAME`] UTF-16 units; only shown.
    pub name: String,
    /// Its size in bytes, at most [`MAX_FILE_SIZE`].
    pub size: u64,
    /// Where members open it from, if not their own files.
    pub source: Option<MediaSource>,
}

/// One source per state (the C++ state could name a web video, a channel and a title at once).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MediaSource {
    /// A web video by its ID.
    WebVideo(VideoId),
    /// A live channel by its ID and stream index.
    Channel(Channel),
    /// A file linked to a title.
    Title(TitleLink),
}

/// A live channel and its stream index (at most [`MAX_STREAM`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Channel {
    /// The channel.
    pub id: ChannelId,
    /// Which of its streams.
    pub stream: u16,
}

/// A file linked to a title: IDs and the file's fingerprint, never a path.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TitleLink {
    /// Movie or series.
    pub kind: MediaKind,
    /// The title.
    pub tmdb: TmdbId,
    /// The episode, for a series' file.
    pub episode: Option<SeasonEpisode>,
    /// The file.
    pub fingerprint: Fingerprint,
}

/// A member's request to the host of a [`MediaPolicy::Anyone`] room.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Control {
    /// Play.
    Play,
    /// Pause.
    Pause,
    /// Seek to a position in microseconds.
    Seek {
        /// Where.
        position_us: u64,
    },
    /// Change the room's speed (permille, within [`RATE_PERMILLE`]).
    Rate {
        /// The speed.
        permille: u16,
    },
    /// Open a web video.
    WebVideo(VideoId),
    /// Open a channel.
    Channel(Channel),
}

/// Whether a member is ready to play.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReadyState {
    /// No file open: doesn't hold the room.
    NoFile,
    /// Ready.
    Ready,
    /// Buffering: the room waits.
    Buffering,
}

/// A title offered to the room, so others can add the same file to their collection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Share {
    /// The title and file; a movie has no episode, a series' file has one.
    pub title: TitleLink,
    /// The torrent the file came from.
    pub info_hash: InfoHash,
    /// The file's size, 1 to [`MAX_SHARE_SIZE`].
    pub size: u64,
    /// The file's name, at most [`MAX_SHARE_TEXT`] UTF-16 units, with something visible once cleaned.
    pub name: String,
    /// The title's name, at most [`MAX_SHARE_TEXT`] UTF-16 units; only shown.
    pub title_text: String,
    /// The title's year, within [`YEAR`].
    pub year: Option<u16>,
}

/// Whether `key` may control playback and offer titles in the room `s`: the host, or anyone in a
/// [`MediaPolicy::Anyone`] room (`index.js:124`).
#[must_use]
pub fn may_control(s: &RoomState, key: &MemberKey) -> bool {
    *key == s.host || s.opts.media == MediaPolicy::Anyone
}

fn check(ok: bool) -> Result<(), DecodeError> {
    if ok { Ok(()) } else { Err(DecodeError::Value) }
}

fn read_rate(r: &mut Reader<'_>) -> Result<u16, DecodeError> {
    let permille = u16::decode(r)?;
    check(RATE_PERMILLE.contains(&permille))?;
    Ok(permille)
}

/// An ID's text, parsed by its own type (which checks it).
fn read_id<T: FromStr>(r: &mut Reader<'_>, max_bytes: u16) -> Result<T, DecodeError> {
    r.str(max_bytes)?.parse().map_err(|_| DecodeError::Value)
}

impl Encode for MediaState {
    fn encode(&self, w: &mut Writer) {
        self.playing.encode(w);
        self.position_us.encode(w);
        self.rate_permille.encode(w);
        self.file.encode(w);
        w.list(&self.waiting, MAX_MEMBERS);
        w.list(&self.casting, MAX_MEMBERS);
    }
}

impl Decode for MediaState {
    fn decode(r: &mut Reader<'_>) -> Result<Self, DecodeError> {
        Ok(Self {
            playing: Decode::decode(r)?,
            position_us: Decode::decode(r)?,
            rate_permille: read_rate(r)?,
            file: Decode::decode(r)?,
            waiting: r.list(MAX_MEMBERS)?,
            casting: r.list(MAX_MEMBERS)?,
        })
    }
}

impl Encode for MediaFile {
    fn encode(&self, w: &mut Writer) {
        text::write(w, &self.name, MAX_FILE_NAME);
        self.size.encode(w);
        self.source.encode(w);
    }
}

impl Decode for MediaFile {
    fn decode(r: &mut Reader<'_>) -> Result<Self, DecodeError> {
        let name = text::read(r, MAX_FILE_NAME)?;
        let size = u64::decode(r)?;
        check(size <= MAX_FILE_SIZE)?;
        Ok(Self {
            name,
            size,
            source: Decode::decode(r)?,
        })
    }
}

impl Encode for MediaSource {
    fn encode(&self, w: &mut Writer) {
        match self {
            MediaSource::WebVideo(id) => {
                0u8.encode(w);
                id.encode(w);
            }
            MediaSource::Channel(c) => {
                1u8.encode(w);
                c.encode(w);
            }
            MediaSource::Title(t) => {
                2u8.encode(w);
                t.encode(w);
            }
        }
    }
}

impl Decode for MediaSource {
    fn decode(r: &mut Reader<'_>) -> Result<Self, DecodeError> {
        Ok(match u8::decode(r)? {
            0 => MediaSource::WebVideo(Decode::decode(r)?),
            1 => MediaSource::Channel(Decode::decode(r)?),
            2 => MediaSource::Title(Decode::decode(r)?),
            tag => return Err(DecodeError::Tag(tag)),
        })
    }
}

impl Encode for VideoId {
    fn encode(&self, w: &mut Writer) {
        w.str(self.as_str(), 11);
    }
}

impl Decode for VideoId {
    fn decode(r: &mut Reader<'_>) -> Result<Self, DecodeError> {
        read_id(r, 11)
    }
}

impl Encode for Channel {
    fn encode(&self, w: &mut Writer) {
        w.str(self.id.as_str(), 100);
        self.stream.encode(w);
    }
}

impl Decode for Channel {
    fn decode(r: &mut Reader<'_>) -> Result<Self, DecodeError> {
        let id = read_id(r, 100)?;
        let stream = u16::decode(r)?;
        check(stream <= MAX_STREAM)?;
        Ok(Self { id, stream })
    }
}

impl Encode for TitleLink {
    fn encode(&self, w: &mut Writer) {
        u8::from(self.kind == MediaKind::Series).encode(w);
        self.tmdb.get().encode(w);
        self.episode.map(|e| (e.season(), e.episode())).encode(w);
        self.fingerprint.0.encode(w);
    }
}

impl Decode for TitleLink {
    fn decode(r: &mut Reader<'_>) -> Result<Self, DecodeError> {
        let kind = match u8::decode(r)? {
            0 => MediaKind::Movie,
            1 => MediaKind::Series,
            tag => return Err(DecodeError::Tag(tag)),
        };
        let tmdb = TmdbId::new(u64::decode(r)?).map_err(|_| DecodeError::Value)?;
        let episode = Option::<(u16, u16)>::decode(r)?
            .map(|(s, e)| SeasonEpisode::new(s, e).map_err(|_| DecodeError::Value))
            .transpose()?;
        Ok(Self {
            kind,
            tmdb,
            episode,
            fingerprint: Fingerprint(Decode::decode(r)?),
        })
    }
}

impl Encode for (u16, u16) {
    fn encode(&self, w: &mut Writer) {
        self.0.encode(w);
        self.1.encode(w);
    }
}

impl Decode for (u16, u16) {
    fn decode(r: &mut Reader<'_>) -> Result<Self, DecodeError> {
        Ok((Decode::decode(r)?, Decode::decode(r)?))
    }
}

impl Encode for Control {
    fn encode(&self, w: &mut Writer) {
        match self {
            Control::Play => 0u8.encode(w),
            Control::Pause => 1u8.encode(w),
            Control::Seek { position_us } => {
                2u8.encode(w);
                position_us.encode(w);
            }
            Control::Rate { permille } => {
                3u8.encode(w);
                permille.encode(w);
            }
            Control::WebVideo(id) => {
                4u8.encode(w);
                id.encode(w);
            }
            Control::Channel(c) => {
                5u8.encode(w);
                c.encode(w);
            }
        }
    }
}

impl Decode for Control {
    fn decode(r: &mut Reader<'_>) -> Result<Self, DecodeError> {
        Ok(match u8::decode(r)? {
            0 => Control::Play,
            1 => Control::Pause,
            2 => Control::Seek {
                position_us: Decode::decode(r)?,
            },
            3 => Control::Rate {
                permille: read_rate(r)?,
            },
            4 => Control::WebVideo(Decode::decode(r)?),
            5 => Control::Channel(Decode::decode(r)?),
            tag => return Err(DecodeError::Tag(tag)),
        })
    }
}

impl Encode for ReadyState {
    fn encode(&self, w: &mut Writer) {
        let tag: u8 = match self {
            ReadyState::NoFile => 0,
            ReadyState::Ready => 1,
            ReadyState::Buffering => 2,
        };
        tag.encode(w);
    }
}

impl Decode for ReadyState {
    fn decode(r: &mut Reader<'_>) -> Result<Self, DecodeError> {
        Ok(match u8::decode(r)? {
            0 => ReadyState::NoFile,
            1 => ReadyState::Ready,
            2 => ReadyState::Buffering,
            tag => return Err(DecodeError::Tag(tag)),
        })
    }
}

impl Encode for Share {
    fn encode(&self, w: &mut Writer) {
        self.title.encode(w);
        self.info_hash.0.encode(w);
        self.size.encode(w);
        text::write(w, &self.name, MAX_SHARE_TEXT);
        text::write(w, &self.title_text, MAX_SHARE_TEXT);
        self.year.encode(w);
    }
}

impl Decode for Share {
    fn decode(r: &mut Reader<'_>) -> Result<Self, DecodeError> {
        let title = TitleLink::decode(r)?;
        // A movie has no episode; a series' file is one episode (`index.js:116`).
        check((title.kind == MediaKind::Series) == title.episode.is_some())?;
        let info_hash = InfoHash(Decode::decode(r)?);
        let size = u64::decode(r)?;
        check((1..=MAX_SHARE_SIZE).contains(&size))?;
        let name = text::read(r, MAX_SHARE_TEXT)?;
        // Something to show once cleaned (`ShareData.h:54-56`).
        check(!text::clean(&name, MAX_SHARE_TEXT).is_empty())?;
        let title_text = text::read(r, MAX_SHARE_TEXT)?;
        let year = Option::<u16>::decode(r)?;
        check(year.is_none_or(|y| YEAR.contains(&y)))?;
        Ok(Self {
            title,
            info_hash,
            size,
            name,
            title_text,
            year,
        })
    }
}

#[cfg(test)]
#[allow(clippy::indexing_slicing, reason = "tests patch known encodings")]
pub(crate) mod tests {
    use super::*;
    use crate::codec::{from_bytes, to_bytes};
    use crate::ledger::{InvitePolicy, RoomId, RoomOptions};

    pub(crate) fn movie() -> TitleLink {
        TitleLink {
            kind: MediaKind::Movie,
            tmdb: TmdbId::new(10378).unwrap(),
            episode: None,
            fingerprint: Fingerprint([0xaa; 32]),
        }
    }

    /// `share_test.cpp`'s movie.
    pub(crate) fn share() -> Share {
        Share {
            title: movie(),
            info_hash: InfoHash([0xbb; 20]),
            size: 276_134_947,
            name: "Big Buck Bunny.mkv".to_owned(),
            title_text: "Big Buck Bunny".to_owned(),
            year: None,
        }
    }

    pub(crate) fn state() -> MediaState {
        MediaState {
            playing: true,
            position_us: 12_345_678,
            rate_permille: 1000,
            file: Some(MediaFile {
                name: "Sintel.mkv".to_owned(),
                size: 1 << 30,
                source: Some(MediaSource::Channel(Channel {
                    id: "CGTN.cn".parse().unwrap(),
                    stream: 2,
                })),
            }),
            waiting: vec![MemberKey::of(&ed25519_dalek::SigningKey::from_bytes(&[1; 32]))],
            casting: Vec::new(),
        }
    }

    fn round_trips<T: Encode + Decode + PartialEq + std::fmt::Debug>(v: &T) -> bool {
        from_bytes::<T>(&to_bytes(v)).as_ref() == Ok(v)
    }

    fn refused<T: Encode + Decode + std::fmt::Debug>(v: &T) -> bool {
        from_bytes::<T>(&to_bytes(v)).is_err()
    }

    /// Encodes `v` as is: values the type can hold but the decoder must refuse (built in memory, never sent).
    fn raw<T: Encode>(v: &T) -> Vec<u8> {
        to_bytes(v)
    }

    #[test]
    fn share_cases_from_the_cpp_test() {
        // share_test.cpp:31-60, case by case (the cases JSON could express and our types can't are noted).
        assert!(round_trips(&share()), "a movie comes through");
        let ep = Share {
            title: TitleLink {
                kind: MediaKind::Series,
                episode: Some(SeasonEpisode::new(1, 2).unwrap()),
                ..movie()
            },
            ..share()
        };
        assert!(round_trips(&ep), "an episode comes through");
        // Only movies and series: a third kind tag is refused.
        let mut b = to_bytes(&share());
        b[0] = 2;
        assert_eq!(from_bytes::<Share>(&b), Err(DecodeError::Tag(2)));
        // A TMDB ID is a positive whole number below 10^12 (1.5 and "10378" have no encoding here).
        let mut b = to_bytes(&share());
        b[1..9].copy_from_slice(&0u64.to_be_bytes());
        assert_eq!(from_bytes::<Share>(&b), Err(DecodeError::Value));
        b[1..9].copy_from_slice(&1_000_000_000_000u64.to_be_bytes());
        assert_eq!(from_bytes::<Share>(&b), Err(DecodeError::Value));
        let with_episode = |kind, episode| Share {
            title: TitleLink {
                kind,
                episode,
                ..movie()
            },
            ..share()
        };
        assert!(
            refused(&with_episode(MediaKind::Movie, Some(SeasonEpisode::new(1, 1).unwrap()))),
            "a movie has no season"
        );
        assert!(refused(&with_episode(MediaKind::Series, None)), "an episode has one");
        // A season or episode over 9999 (SeasonEpisode can't hold one, so patch the bytes).
        let mut b = raw(&ep);
        b[10..12].copy_from_slice(&10_000u16.to_be_bytes());
        assert_eq!(from_bytes::<Share>(&b), Err(DecodeError::Value));
        // A magnet or a path in place of an ID has no encoding: the info hash and fingerprint are raw bytes. A size
        // that's no file's:
        for size in [0, MAX_SHARE_SIZE + 1, u64::MAX] {
            assert!(refused(&Share { size, ..share() }), "size {size}");
        }
        assert!(round_trips(&Share {
            size: MAX_SHARE_SIZE,
            ..share()
        }));
        for name in ["", "\u{202e}\u{200b}"] {
            assert!(
                refused(&Share {
                    name: name.to_owned(),
                    ..share()
                }),
                "a name with nothing to show: {name:?}"
            );
        }
        // Over the cap is refused (the C++ app cut it; an honest sender here never sends more).
        assert!(refused(&Share {
            name: "x".repeat(MAX_SHARE_TEXT + 1),
            ..share()
        }));
        assert!(refused(&Share {
            title_text: "x".repeat(MAX_SHARE_TEXT + 1),
            ..share()
        }));
        assert!(round_trips(&Share {
            name: "x".repeat(MAX_SHARE_TEXT),
            ..share()
        }));
        // A year if it's one.
        assert!(round_trips(&Share {
            year: Some(2008),
            ..share()
        }));
        for year in [1799, 10_000] {
            assert!(refused(&Share {
                year: Some(year),
                ..share()
            }));
        }
    }

    #[test]
    fn media_state_comes_through_and_bad_values_are_refused() {
        assert!(round_trips(&state()));
        for rate in [249, 4001, 0] {
            assert!(refused(&MediaState {
                rate_permille: rate,
                ..state()
            }));
        }
        for rate in [250, 4000] {
            assert!(round_trips(&MediaState {
                rate_permille: rate,
                ..state()
            }));
        }
        let with_file = |name: &str, size, source| MediaState {
            file: Some(MediaFile {
                name: name.to_owned(),
                size,
                source,
            }),
            ..state()
        };
        assert!(
            refused(&with_file(&"x".repeat(MAX_FILE_NAME + 1), 1, None)),
            "file name cap"
        );
        assert!(round_trips(&with_file(&"é".repeat(MAX_FILE_NAME), 1, None)));
        assert!(round_trips(&with_file("a", MAX_FILE_SIZE, None)));
        assert!(refused(&with_file("a", MAX_FILE_SIZE + 1, None)));
        assert!(round_trips(&with_file("a", 0, Some(MediaSource::Title(movie())))));
        let channel = |stream| {
            with_file(
                "a",
                0,
                Some(MediaSource::Channel(Channel {
                    id: "CGTN.cn".parse().unwrap(),
                    stream,
                })),
            )
        };
        assert!(round_trips(&channel(MAX_STREAM)));
        assert!(refused(&channel(MAX_STREAM + 1)));
    }

    #[test]
    fn a_link_in_place_of_an_id_is_refused() {
        // The ID's bytes swapped for a link of the same length, and of another length.
        let video = |id: &str| {
            let mut w = Writer::new();
            4u8.encode(&mut w);
            w.str(id, 64);
            from_bytes::<Control>(&w.into_bytes())
        };
        assert!(video("Xy3_k9-Qm2P").is_ok());
        assert_eq!(video("https://a.b"), Err(DecodeError::Value));
        assert_eq!(
            video("https://example.com/watch?v=Xy3_k9-Qm2P"),
            Err(DecodeError::TooLong)
        );
        let channel = |id: &str| {
            let mut w = Writer::new();
            5u8.encode(&mut w);
            w.str(id, 200);
            0u16.encode(&mut w);
            from_bytes::<Control>(&w.into_bytes())
        };
        assert!(channel("CGTN.cn").is_ok());
        assert_eq!(channel("../etc/passwd"), Err(DecodeError::Value));
        assert_eq!(channel(&"a".repeat(101)), Err(DecodeError::TooLong));
    }

    #[test]
    fn controls_come_through_and_out_of_range_speed_is_refused() {
        for c in [
            Control::Play,
            Control::Pause,
            Control::Seek {
                position_us: 120_000_000,
            },
            Control::Rate { permille: 1500 },
            Control::WebVideo("Xy3_k9-Qm2P".parse().unwrap()),
        ] {
            assert!(round_trips(&c), "{c:?}");
        }
        assert!(refused(&Control::Rate { permille: 4001 }));
        assert!(refused(&Control::Rate { permille: 249 }));
        assert_eq!(from_bytes::<Control>(&[6]), Err(DecodeError::Tag(6)));
        for r in [ReadyState::NoFile, ReadyState::Ready, ReadyState::Buffering] {
            assert!(round_trips(&r));
        }
        assert_eq!(from_bytes::<ReadyState>(&[3]), Err(DecodeError::Tag(3)));
    }

    #[test]
    fn only_whoever_controls_playback_may_share() {
        let host = MemberKey::of(&ed25519_dalek::SigningKey::from_bytes(&[1; 32]));
        let member = MemberKey::of(&ed25519_dalek::SigningKey::from_bytes(&[2; 32]));
        let room = |media| RoomState {
            room: RoomId([0; 32]),
            opts: RoomOptions {
                invite: InvitePolicy::Anyone,
                media,
            },
            host,
            members: vec![host, member],
            banned: Vec::new(),
            via: std::collections::BTreeMap::new(),
            invites: crate::ledger::Invites::First,
            closed: false,
        };
        for media in [MediaPolicy::HostOnly, MediaPolicy::FreePlay] {
            assert!(may_control(&room(media), &host));
            assert!(!may_control(&room(media), &member), "{media:?}");
        }
        assert!(may_control(&room(MediaPolicy::Anyone), &member));
    }
}
