//! The player's API (`communications/plans/app/player/PLAN.md` §3.2): what features call to open and control the
//! one player in the window, and the services the player itself consults.
//!
//! UI thread only: the player owns a gpui-video player, driven by polling on repaint. Features hold an
//! `Rc<dyn PlayerApi>` and call it from their GPUI entities; their tokio tasks reach it by messaging their own
//! `cx.spawn` loop. Every open gets an [`OpenId`], every event carries it, and a call with an overtaken one returns
//! [`OpenError::Overtaken`], so a late answer from an earlier open can't act on the next.
//!
//! Torrent sources (`Source::Torrent`, `MediaIdentity::Torrent`) arrive with the `torrents` feature: they name a
//! gpui-video type.

use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::Duration;

use cv_core::error::UserMessage;
use cv_core::ids::{ChannelId, VideoId};
use cv_core::time::UnixMillis;
pub use cv_player_rules::{HeaderText, Shape, SourceError, StreamUrl};
use gpui::{AnyView, App, ImageSource, Subscription, Task};

/// What to play. Built only from checked parts.
#[derive(Debug, Clone, PartialEq)]
pub enum Source {
    /// A file on this computer.
    File(PathBuf),
    /// A stream or file on the web.
    Url(StreamUrl),
    /// Picture and sound fetched separately (a video link's HLS variant and its audio rendition).
    Split {
        /// The picture.
        video: StreamUrl,
        /// The sound.
        audio: StreamUrl,
    },
}

/// What's open, as the room and the recordings note see it. Never a URL.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MediaIdentity {
    /// A file on this computer.
    File {
        /// Where it is.
        path: PathBuf,
        /// Its size in bytes, which the room compares.
        size: u64,
    },
    /// A pasted stream link: plays just here, never shared.
    Link,
    /// A live TV channel.
    Channel {
        /// The channel.
        id: ChannelId,
        /// Which of its streams.
        stream: u16,
    },
    /// A web video, by its ID.
    VideoLink {
        /// The video.
        id: VideoId,
    },
}

/// How a recording of this media is noted (the note's `source`); a web video records as [`RecordKind::Stream`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecordKind {
    /// From a file.
    File,
    /// From live TV.
    Live,
    /// From a stream.
    Stream,
}

/// How much to read ahead.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CachePolicy {
    /// No read-ahead beyond the decoder's.
    Default,
    /// A 60 s back buffer (seekable, even on plain TS) and, with Settings' cushion on, 10 s read before playing.
    Live,
    /// Read 30 s ahead before playing and again after running dry (`MpvPlayer.cpp:384-387`).
    Torrent,
    /// A muted backdrop trailer: read only 30 s ahead (`MpvPlayer.cpp:493`).
    Backdrop,
}

/// How to open.
#[derive(Debug, Clone, PartialEq)]
pub struct OpenOptions {
    /// What it is.
    pub identity: MediaIdentity,
    /// What the player shows, and the recording's name; plain text.
    pub title: String,
    /// Where to start; `None` is the beginning.
    pub start: Option<Duration>,
    /// Play once open (else it opens paused, `MpvPlayer.h:149`).
    pub play_when_open: bool,
    /// A live stream: the LIVE mark, a minute of rewind, no speed.
    pub live: bool,
    /// The `Referer` header to send.
    pub referrer: Option<HeaderText>,
    /// The `User-Agent` header to send.
    pub user_agent: Option<HeaderText>,
    /// How much to read ahead.
    pub cache: CachePolicy,
    /// How a recording of it is noted.
    pub record_as: RecordKind,
}

impl OpenOptions {
    /// Options for `identity` with `title`: from the start, paused, not live, no headers, the default cache, recorded
    /// as a file. Change the fields that differ.
    #[must_use]
    pub fn new(identity: MediaIdentity, title: impl Into<String>) -> Self {
        Self {
            identity,
            title: title.into(),
            start: None,
            play_when_open: false,
            live: false,
            referrer: None,
            user_agent: None,
            cache: CachePolicy::Default,
            record_as: RecordKind::File,
        }
    }
}

/// One open of the player. Each new open (or reservation) gets a newer one; events carry it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct OpenId(u64);

impl OpenId {
    /// The id numbered `n`; the player counts them up.
    #[must_use]
    pub const fn new(n: u64) -> Self {
        Self(n)
    }

    /// Its number.
    #[must_use]
    pub const fn get(self) -> u64 {
        self.0
    }

    /// The next one.
    #[must_use]
    pub const fn next(self) -> Self {
        Self(self.0.saturating_add(1))
    }
}

/// How exactly to seek.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SeekMode {
    /// To the frame, decoding from the keyframe before it.
    Exact,
    /// To the nearest keyframe: quicker, on streams especially.
    Keyframe,
}

/// Where the player is shown.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PlayerMode {
    /// Over the whole stage.
    Full,
    /// The small player over the library.
    Mini,
    /// Not shown.
    #[default]
    Hidden,
}

/// What's open and playable.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MediaInfo {
    /// What it is.
    pub identity: MediaIdentity,
    /// Its title.
    pub title: String,
    /// How a recording of it is noted.
    pub record_as: RecordKind,
}

/// A live stream's position against its edge.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LiveState {
    /// How far behind live.
    pub behind: Duration,
    /// How much is cached behind the playhead (at most a minute).
    pub back: Duration,
    /// How much is cached ahead.
    pub ahead: Duration,
    /// Whether it counts as live.
    pub at_live: bool,
}

/// One quality of an adaptive stream (an HLS variant).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Quality {
    /// The player's id for it.
    pub id: u32,
    /// Its picture's height, if the stream says.
    pub height: Option<u32>,
    /// Its bitrate, in bits per second.
    pub bitrate: u64,
    /// Whether it's the one playing.
    pub playing: bool,
}

/// An audio or subtitle track.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Track {
    /// The player's id for it.
    pub id: u32,
    /// "language · title", or "Track N" ([`cv_player_rules::track_label`]).
    pub label: String,
    /// Whether it's the one playing.
    pub selected: bool,
    /// Its codec.
    pub codec: String,
    /// Its stream index in the file (for casting).
    pub stream_index: Option<u32>,
    /// The subtitle file it came from, if loaded from one.
    pub file: Option<PathBuf>,
}

/// A recording under way.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RecordingState {
    /// When it started.
    pub since: UnixMillis,
}

/// Why something couldn't play.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FailureKind {
    /// It couldn't be opened or stopped playing.
    Open,
    /// The server's certificate didn't check out: "Open anyway" is offered.
    Certificate,
    /// The source went away under the player (a torrent removed).
    SourceGone,
    /// A lookup before opening failed (a web video's).
    Lookup,
}

/// What the "Couldn't play this" dialog shows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlayerFailure {
    /// "Couldn't play {title}: {why}".
    pub message: UserMessage,
    /// Why.
    pub kind: FailureKind,
    /// An https page to open instead (web videos), shown as "Open on the site".
    pub page: Option<String>,
    /// Whether it failed while opening (else while playing).
    pub while_opening: bool,
}

/// The player as features and the bar read it.
#[allow(
    clippy::struct_excessive_bools,
    reason = "independent flags the bar shows, as the C++ player's properties"
)]
#[derive(Debug, Clone, PartialEq)]
pub struct PlayerState {
    /// The current open, if any.
    pub open: Option<OpenId>,
    /// What's open and playable.
    pub media: Option<MediaInfo>,
    /// What's being looked up or opened (or the last that failed).
    pub pending: Option<MediaIdentity>,
    /// An open is under way.
    pub opening: bool,
    /// Paused.
    pub paused: bool,
    /// Waiting for data.
    pub buffering: bool,
    /// Where it is.
    pub position: Duration,
    /// How long it is; `None` for live streams.
    pub duration: Option<Duration>,
    /// The speed the bar shows (a sync nudge isn't in it).
    pub speed: f64,
    /// 0 to `VOLUME_MAX` (125): 100 is the source's own level, above it amplified.
    pub volume: u8,
    /// Muted.
    pub muted: bool,
    /// Where a live stream is against its edge.
    pub live: Option<LiveState>,
    /// The audio tracks.
    pub audio_tracks: Vec<Track>,
    /// The subtitle tracks.
    pub subtitle_tracks: Vec<Track>,
    /// A second subtitle track shown with the selected one, by [`Track::id`] (never the selected track).
    pub secondary_subtitle: Option<u32>,
    /// The aspect ratio forced, if any.
    pub aspect: Option<Shape>,
    /// The crop, if any.
    pub crop: Option<Shape>,
    /// Filling the frame, cutting bars (backdrop trailers).
    pub fill: bool,
    /// A recording under way.
    pub recording: Option<RecordingState>,
    /// What couldn't play.
    pub error: Option<PlayerFailure>,
    /// Where it's shown.
    pub mode: PlayerMode,
    /// The picture's size in pixels.
    pub video_size: Option<(u32, u32)>,
    /// How it's decoded (`hardware: VideoToolbox`), for the hooks' state and the log.
    pub decode_path: Option<String>,
    /// An adaptive stream's qualities, best first (empty for anything else).
    pub qualities: Vec<Quality>,
    /// The quality chosen by hand, by [`Quality::id`]; `None` while it's chosen from the connection (Auto).
    pub quality: Option<u32>,
}

impl Default for PlayerState {
    fn default() -> Self {
        Self {
            open: None,
            media: None,
            pending: None,
            opening: false,
            paused: true,
            buffering: false,
            position: Duration::ZERO,
            duration: None,
            speed: 1.0,
            volume: cv_player_rules::limits::VOLUME_FULL,
            muted: false,
            live: None,
            audio_tracks: Vec::new(),
            subtitle_tracks: Vec::new(),
            secondary_subtitle: None,
            aspect: None,
            crop: None,
            fill: false,
            recording: None,
            error: None,
            mode: PlayerMode::Hidden,
            video_size: None,
            decode_path: None,
            qualities: Vec::new(),
            quality: None,
        }
    }
}

/// What the player tells its subscribers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PlayerEvent {
    /// An open started.
    Opening {
        /// It.
        id: OpenId,
        /// What it is.
        identity: MediaIdentity,
    },
    /// It's open and playable.
    Opened {
        /// It.
        id: OpenId,
    },
    /// It couldn't open, or stopped playing.
    Failed {
        /// It.
        id: OpenId,
        /// Why.
        kind: FailureKind,
        /// While opening (else while playing).
        while_opening: bool,
    },
    /// It played to its end.
    Ended {
        /// It.
        id: OpenId,
    },
    /// Stopped or replaced: nothing of it is open now.
    Closed {
        /// It.
        id: OpenId,
    },
    /// Paused, buffering, tracks, volume, speed; the position at most 10 times a second of video.
    Changed,
    /// A recording finished; `None` when nothing was caught.
    RecordingSaved {
        /// The file.
        file: Option<PathBuf>,
    },
    /// The user closed "Couldn't play this" (live TV goes back to its channels).
    ErrorDismissed {
        /// The open it was about.
        id: OpenId,
    },
}

/// What [`PlayerApi::subscribe`] calls with each event.
pub type PlayerListener = Box<dyn FnMut(&PlayerEvent, &mut App)>;

/// Why a player call couldn't be done.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum PlayerError {
    /// Nothing is open.
    #[error("Nothing is playing.")]
    NothingOpen,
    /// No track has that id.
    #[error("That track isn't in this video.")]
    NoSuchTrack(u32),
    /// That subtitle track is already shown as the other one (primary or secondary).
    #[error("That track is already showing.")]
    SameTrack(u32),
    /// A value outside what the player takes (a speed outside 0.25–4).
    #[error("That value is outside what the player takes.")]
    OutOfRange,
    /// A subtitle file couldn't be loaded.
    #[error("{}", .0.what)]
    File(UserMessage),
    /// Something this version of the player can't do yet (picture and sound from separate sources).
    #[error("This kind of video can't be played yet.")]
    NotSupported,
}

/// Why an open couldn't go ahead.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum OpenError {
    /// A newer open has started since this id was given: nothing was done.
    #[error("Another video was opened in the meantime.")]
    Overtaken,
    /// The source isn't one the player takes.
    #[error(transparent)]
    Source(#[from] SourceError),
    /// The player refused.
    #[error(transparent)]
    Player(#[from] PlayerError),
}

/// Where an open stream comes from, for casting.
#[derive(Debug, Clone, PartialEq)]
pub struct StreamSource {
    /// The picture (and sound, unless [`StreamSource::audio`]).
    pub video: StreamUrl,
    /// The sound, when fetched separately.
    pub audio: Option<StreamUrl>,
    /// The `Referer` header it needs.
    pub referrer: Option<HeaderText>,
    /// The `User-Agent` header it needs.
    pub user_agent: Option<HeaderText>,
    /// Whether it's live.
    pub live: bool,
}

/// A player that is never the app's: no room, no events to [`PlaybackSync`], its own volume (backdrop trailers).
pub trait SidePlayer {
    /// Opens `source`.
    ///
    /// # Errors
    /// As [`PlayerApi::open`].
    fn open(&self, source: Source, options: OpenOptions, cx: &mut App) -> Result<OpenId, OpenError>;
    /// Plays.
    fn play(&self, cx: &mut App);
    /// Pauses.
    fn pause(&self, cx: &mut App);
    /// Seeks.
    fn seek(&self, to: Duration, mode: SeekMode, cx: &mut App);
    /// Sets its volume, 0 to `VOLUME_MAX` (125).
    fn set_volume(&self, volume: u8, cx: &mut App);
    /// Mutes it or not.
    fn set_muted(&self, muted: bool, cx: &mut App);
    /// Fills its frame, cutting bars, or not.
    fn set_fill(&self, fill: bool, cx: &mut App);
    /// Its state.
    fn state(&self, cx: &App) -> PlayerState;
    /// The view that shows it.
    fn view(&self) -> AnyView;
}

/// The app's one player. Main thread only.
pub trait PlayerApi {
    /// Opens `source`: ends what was open (and a recording), then opens paused unless `options.play_when_open`.
    ///
    /// # Errors
    /// [`OpenError::Source`] when the source isn't one the player takes.
    fn open(&self, source: Source, options: OpenOptions, cx: &mut App) -> Result<OpenId, OpenError>;
    /// Starts an open whose source isn't known yet (a lookup): stops what plays, shows "Opening…", gives a new id.
    /// Finish with [`PlayerApi::open_reserved`] or [`PlayerApi::fail_reserved`].
    fn reserve(&self, identity: MediaIdentity, title: &str, cx: &mut App) -> OpenId;
    /// Opens `source` for a reservation.
    ///
    /// # Errors
    /// [`OpenError::Overtaken`] when `id` isn't the latest open.
    fn open_reserved(&self, id: OpenId, source: Source, options: OpenOptions, cx: &mut App) -> Result<(), OpenError>;
    /// Ends a reservation with a failure the user sees.
    ///
    /// # Errors
    /// [`OpenError::Overtaken`] when `id` isn't the latest open.
    fn fail_reserved(&self, id: OpenId, failure: PlayerFailure, cx: &mut App) -> Result<(), OpenError>;
    /// The same media from another source (another quality), where it was and as it was, with no opening events (the
    /// room never sees it). Ends a recording first.
    ///
    /// # Errors
    /// [`OpenError::Overtaken`] when `id` isn't the latest open.
    fn replace_source(&self, id: OpenId, source: Source, cx: &mut App) -> Result<(), OpenError>;
    /// Stops: nothing open.
    fn stop(&self, cx: &mut App);
    /// The source went away under the player: stops, and shows `message`. Ignored for an overtaken `id`.
    fn source_gone(&self, id: OpenId, message: UserMessage, cx: &mut App);

    /// Plays.
    fn play(&self, cx: &mut App);
    /// Pauses.
    fn pause(&self, cx: &mut App);
    /// Seeks, clamped to the media.
    fn seek(&self, to: Duration, mode: SeekMode, cx: &mut App);
    /// Sets the speed.
    ///
    /// # Errors
    /// [`PlayerError::OutOfRange`] outside [`cv_player_rules::limits::SPEED_RANGE`].
    fn set_speed(&self, speed: f64, cx: &mut App) -> Result<(), PlayerError>;
    /// For sync: plays at speed × `factor` (0.9 to 1.1, clamped) without changing the speed shown; 1.0 ends it.
    fn set_rate_nudge(&self, factor: f64, cx: &mut App);
    /// Sets the volume, 0 to `VOLUME_MAX` (125; clamped).
    fn set_volume(&self, volume: u8, cx: &mut App);
    /// Mutes or not.
    fn set_muted(&self, muted: bool, cx: &mut App);
    /// Plays the audio track `id`.
    ///
    /// # Errors
    /// [`PlayerError::NoSuchTrack`].
    fn select_audio(&self, id: u32, cx: &mut App) -> Result<(), PlayerError>;
    /// Shows the subtitle track `id`, or none.
    ///
    /// # Errors
    /// [`PlayerError::NoSuchTrack`].
    fn select_subtitle(&self, id: Option<u32>, cx: &mut App) -> Result<(), PlayerError>;
    /// Shows the subtitle track `id` as a second track with the selected one, or none. Selecting the secondary's
    /// track with [`PlayerApi::select_subtitle`] later turns the secondary off.
    ///
    /// # Errors
    /// [`PlayerError::NothingOpen`], [`PlayerError::NoSuchTrack`], or [`PlayerError::SameTrack`] for the selected
    /// track.
    fn select_secondary_subtitle(&self, id: Option<u32>, cx: &mut App) -> Result<(), PlayerError>;
    /// Loads subtitles from a file and shows them; returns the new track's id.
    ///
    /// # Errors
    /// [`PlayerError::NothingOpen`], or [`PlayerError::File`] when it can't be read.
    fn add_subtitle(&self, path: &Path, cx: &mut App) -> Result<u32, PlayerError>;
    /// Forces an aspect ratio, or the video's own.
    fn set_aspect(&self, shape: Option<Shape>, cx: &mut App);
    /// Crops to a shape, or not.
    fn set_crop(&self, shape: Option<Shape>, cx: &mut App);
    /// Fills the frame, cutting bars, or not.
    fn set_fill(&self, fill: bool, cx: &mut App);

    /// Skips by `seconds`: within the cached minute on live, else a clamped seek.
    fn skip(&self, seconds: f64, cx: &mut App);
    /// Jumps to live.
    fn go_live(&self, cx: &mut App);

    /// Starts recording what plays.
    ///
    /// # Errors
    /// What stopped it, for the user ("Nothing is playing.").
    fn start_recording(&self, cx: &mut App) -> Result<(), UserMessage>;
    /// Stops recording; [`PlayerEvent::RecordingSaved`] follows.
    fn stop_recording(&self, cx: &mut App);

    /// The state now.
    fn state(&self, cx: &App) -> PlayerState;
    /// Calls `f` with every event until the subscription is dropped.
    fn subscribe(&self, cx: &mut App, f: PlayerListener) -> Subscription;
    /// Where an open stream comes from, for casting; `None` for a file or nothing open.
    fn stream_source(&self, cx: &App) -> Option<StreamSource>;

    /// Shows or hides the player.
    fn set_shown(&self, shown: bool, cx: &mut App);
    /// Whether the controls show (the header shows over the video only with them).
    fn chrome_visible(&self, cx: &App) -> bool;
    /// A separate player for backdrop trailers.
    fn side_player(&self, cx: &mut App) -> Rc<dyn SidePlayer>;
}

/// What the bar shows in a room.
#[allow(clippy::struct_excessive_bools, reason = "independent facts about the room")]
#[derive(Debug, Clone, PartialEq)]
pub struct SyncView {
    /// Whether we're in a room; outside one the player acts on its own, as it does without rooms.
    pub in_room: bool,
    /// Whether the room is playing.
    pub playing: bool,
    /// The room's speed.
    pub rate: f64,
    /// Whether this viewer may control playback.
    pub can_control: bool,
    /// Whether "Sync to host" is offered (free play).
    pub can_sync_to_host: bool,
    /// The bar's status line ("Waiting for Ana").
    pub notice: Option<String>,
    /// The Open dialog's first line in a room.
    pub open_hint: Option<String>,
}

/// Rooms (`watch-party`): when provided, the bar's play, pause, seek and speed go here instead of to the player.
pub trait PlaybackSync {
    /// Play, for the room.
    fn play(&self, cx: &mut App);
    /// Pause, for the room.
    fn pause(&self, cx: &mut App);
    /// Seek, for the room.
    fn seek(&self, to: Duration, cx: &mut App);
    /// Set the speed, for the room.
    fn set_rate(&self, rate: f64, cx: &mut App);
    /// Jump to where the host is (free play).
    fn sync_to_host(&self, cx: &mut App);
    /// What the bar shows.
    fn view(&self, cx: &App) -> SyncView;
}

/// The pause screen's card for what's playing.
#[derive(Clone)]
pub struct PauseCard {
    /// The title's logo.
    pub logo: Option<ImageSource>,
    /// The title.
    pub title: String,
    /// "S1 · E4 · The episode", for a series.
    pub episode: Option<String>,
    /// Year, length, rating...
    pub facts: Vec<String>,
    /// The overview.
    pub description: Option<String>,
}

/// `media-library`: the pause screen's card (may fetch; dropped if what plays changed meanwhile).
pub trait PauseScreenSource {
    /// The card for `media`.
    fn card(&self, media: &MediaInfo, cx: &mut App) -> Task<Option<PauseCard>>;
}

/// A pasted link the player doesn't play as a stream itself (web videos). A multi service: every provider is asked.
pub trait LinkHandler {
    /// Whether this handler takes `text`.
    fn claims(&self, text: &str) -> bool;
    /// Opens it (reserving the player first).
    ///
    /// # Errors
    /// What to show in the error dialog, without touching what plays ("Web videos are off").
    fn open(&self, text: &str, cx: &mut App) -> Result<(), UserMessage>;
}

#[cfg(any(test, feature = "fake-player"))]
pub mod fake;
