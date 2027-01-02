//! Services rooms use from other features, and the one they give (watch-party PLAN.md sections 3.11 and 8.1.5):
//! linked titles (`local-files`), downloads (`torrents`), live channels (`live-tv`) and web videos (`video-links`).
//! A room asks only by ID, never by URL or path from a peer; each provider opens what it owns in the player itself.
//! Each is optional: without its provider, the room's part that needs it doesn't show (a share card says "This build
//! can't download it"; a host's channel isn't followed).
//!
//! Main thread only, as every service.

use std::path::{Path, PathBuf};

use cv_core::error::UserMessage;
use cv_core::ids::{ChannelId, Fingerprint, InfoHash, MediaKind, SeasonEpisode, TmdbId, VideoId};
use gpui::App;

/// A title's file: which title (and, for a series, which episode) and the file's fingerprint.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct TitleFile {
    /// Movie or series.
    pub kind: MediaKind,
    /// The title's TMDB id.
    pub tmdb: TmdbId,
    /// A series' episode; `None` for a movie.
    pub episode: Option<SeasonEpisode>,
    /// The file's fingerprint (BLAKE3 of its size and first and last 64 KiB).
    pub fingerprint: Fingerprint,
}

/// Files on this computer linked to titles (`local-files`).
pub trait TitleLinks {
    /// The linked file for `title` that is `size` bytes long, if there is one.
    fn find(&self, title: &TitleFile, size: u64, cx: &App) -> Option<PathBuf>;
    /// The title a file on this computer is linked to (the host names it in the room's state).
    fn title_of(&self, path: &Path, cx: &App) -> Option<TitleFile>;
    /// Links a downloaded file to its title (an offer taken in a room, now complete).
    ///
    /// # Errors
    /// What to show when it can't be linked (the file moved, the library can't be written).
    fn link(&self, title: &TitleFile, path: &Path, cx: &mut App) -> Result<(), UserMessage>;
}

/// Why a download can't be opened.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OpenDownloadError {
    /// Not yet (no metadata, or no peers): asked again later.
    NotYet,
    /// It can't, and why.
    Failed(UserMessage),
}

/// Downloads by torrent (`torrents`).
pub trait DownloadClient {
    /// Starts downloading the torrent `hash` (named `name` until its metadata arrives), for a title offered in a room.
    ///
    /// # Errors
    /// What to show (the client isn't set up, the disk is full).
    fn add_by_info_hash(&self, hash: InfoHash, name: &str, cx: &mut App) -> Result<(), UserMessage>;
    /// The downloaded file of `size` bytes in torrent `hash`, once it's complete.
    fn completed(&self, hash: InfoHash, size: u64, cx: &App) -> Option<PathBuf>;
    /// Opens the file of `size` bytes in torrent `hash` in the player while it downloads, titled `title`.
    ///
    /// # Errors
    /// [`OpenDownloadError::NotYet`] to be asked again; [`OpenDownloadError::Failed`] with what to show.
    fn open_streaming(&self, hash: InfoHash, size: u64, title: &str, cx: &mut App) -> Result<(), OpenDownloadError>;
}

/// Live channels from the user's own lists (`live-tv`).
pub trait LiveChannels {
    /// Opens `id`'s stream number `stream` from the user's own list in the player.
    ///
    /// # Errors
    /// What to show (the channel isn't in their list, or has no such stream).
    fn open(&self, id: &ChannelId, stream: u16, cx: &mut App) -> Result<(), UserMessage>;
}

/// Web videos by their ID (`video-links`).
pub trait WebVideos {
    /// Opens the web video `id` in the player.
    ///
    /// # Errors
    /// What to show (the lookup failed).
    fn open(&self, id: &VideoId, cx: &mut App) -> Result<(), UserMessage>;
}

/// A title offered to a room: from a title page's Share button.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShareOffer {
    /// The title and file.
    pub title: TitleFile,
    /// The torrent the file came from.
    pub info_hash: InfoHash,
    /// The file's size.
    pub size: u64,
    /// The file's name.
    pub name: String,
    /// The title's name, shown on the card.
    pub title_text: String,
    /// The title's year.
    pub year: Option<u16>,
}

/// The room, for a title page (`watch-party` provides it).
pub trait RoomShare {
    /// Whether Share shows: in a room, and allowed to (the host, or anyone where anyone controls playback).
    fn can_share(&self, cx: &App) -> bool;
    /// Offers `offer` to every member.
    ///
    /// # Errors
    /// What to show (not in a room, not allowed, the offer doesn't check out).
    fn share(&self, offer: ShareOffer, cx: &mut App) -> Result<(), UserMessage>;
}
