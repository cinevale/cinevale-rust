//! Stand-ins for the features rooms use to share and follow (web videos, live channels, linked titles, downloads),
//! so rooms can be tested end to end before those features exist. Test builds only (`demo` + `test-hooks`), and only
//! when `CINEVALE_DEMO_MEDIA` names a clip: every web video, channel, linked title and finished download is that clip.
//!
//! Owner: the demo feature, for the app's life; main thread only (as every service).

use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};
use std::rc::Rc;

use cv_app_api::media::{DownloadClient, LiveChannels, OpenDownloadError, TitleFile, TitleLinks, WebVideos};
use cv_app_api::player::{CachePolicy, MediaIdentity, OpenOptions, PlayerApi, RecordKind, Source};
use cv_core::error::UserMessage;
use cv_core::ids::{ChannelId, Fingerprint, InfoHash, MediaKind, TmdbId, VideoId};
use gpui::App;

/// The TMDB id the clip is "linked" to (a movie).
pub const DEMO_TMDB: u64 = 603;

/// The stand-in state every service shares.
pub struct DemoMedia {
    clip: PathBuf,
    size: u64,
    title: TitleFile,
    player: RefCell<Option<Rc<dyn PlayerApi>>>,
    /// What was opened through a stand-in, in order: `video:<id>`, `channel:<id>:<stream>`, `title`, `stream:<hash>`.
    pub opened: RefCell<Vec<String>>,
    /// Torrents added (hex).
    pub added: RefCell<Vec<String>>,
    /// Downloads count as finished (`demo.finish`, or `CINEVALE_DEMO_FINISHED=1` at start).
    pub finished: Cell<bool>,
    /// Files linked to the title by a room's offer.
    pub linked: RefCell<Vec<PathBuf>>,
}

impl DemoMedia {
    /// The stand-ins, if `CINEVALE_DEMO_MEDIA` names a readable clip.
    pub fn from_env() -> Option<Rc<Self>> {
        let clip = PathBuf::from(std::env::var_os("CINEVALE_DEMO_MEDIA")?);
        let size = std::fs::metadata(&clip).ok()?.len();
        let title = TitleFile {
            kind: MediaKind::Movie,
            tmdb: TmdbId::new(DEMO_TMDB).ok()?,
            episode: None,
            fingerprint: Fingerprint([7; 32]),
        };
        Some(Rc::new(Self {
            clip,
            size,
            title,
            player: RefCell::new(None),
            opened: RefCell::new(Vec::new()),
            added: RefCell::new(Vec::new()),
            finished: Cell::new(std::env::var_os("CINEVALE_DEMO_FINISHED").is_some()),
            linked: RefCell::new(Vec::new()),
        }))
    }

    pub fn set_player(&self, player: Option<Rc<dyn PlayerApi>>) {
        *self.player.borrow_mut() = player;
    }

    /// The title the clip is linked to.
    #[must_use]
    pub fn title(&self) -> TitleFile {
        self.title
    }

    #[must_use]
    pub fn clip_size(&self) -> u64 {
        self.size
    }

    fn open(&self, identity: MediaIdentity, title: &str, note: String, cx: &mut App) -> Result<(), UserMessage> {
        let Some(player) = self.player.borrow().clone() else {
            return Err(UserMessage::new("The player isn't ready.", "Try again."));
        };
        let options = OpenOptions {
            identity,
            title: title.to_owned(),
            start: None,
            play_when_open: false,
            live: false,
            referrer: None,
            user_agent: None,
            cache: CachePolicy::Default,
            record_as: RecordKind::File,
        };
        player
            .open(Source::File(self.clip.clone()), options, cx)
            .map_err(|e| UserMessage::new(format!("Couldn't open it: {e}."), "Check the clip."))?;
        self.opened.borrow_mut().push(note);
        Ok(())
    }

    /// Opens the clip as the linked title's file (the host playing its own copy).
    pub fn open_title(&self, cx: &mut App) -> Result<(), UserMessage> {
        let identity = MediaIdentity::File {
            path: self.clip.clone(),
            size: self.size,
        };
        self.open(identity, "Film", "title".to_owned(), cx)
    }
}

/// `TitleLinks` over [`DemoMedia`].
pub struct DemoTitles(pub Rc<DemoMedia>);
impl TitleLinks for DemoTitles {
    fn find(&self, title: &TitleFile, size: u64, _cx: &App) -> Option<PathBuf> {
        // `CINEVALE_DEMO_NO_TITLE`: this copy doesn't have the title (so a room's offer shows Add, not "You have it").
        if std::env::var_os("CINEVALE_DEMO_NO_TITLE").is_some() {
            return None;
        }
        let t = self.0.title();
        (title.kind == t.kind && title.tmdb == t.tmdb && size == self.0.size).then(|| self.0.clip.clone())
    }
    fn title_of(&self, path: &Path, _cx: &App) -> Option<TitleFile> {
        (path == self.0.clip).then(|| self.0.title())
    }
    fn link(&self, _title: &TitleFile, path: &Path, _cx: &mut App) -> Result<(), UserMessage> {
        self.0.linked.borrow_mut().push(path.to_owned());
        Ok(())
    }
}

/// `DownloadClient` over [`DemoMedia`].
pub struct DemoDownloads(pub Rc<DemoMedia>);
impl DownloadClient for DemoDownloads {
    fn add_by_info_hash(&self, hash: InfoHash, _name: &str, _cx: &mut App) -> Result<(), UserMessage> {
        self.0.added.borrow_mut().push(hash.to_string());
        Ok(())
    }
    fn completed(&self, _hash: InfoHash, size: u64, _cx: &App) -> Option<PathBuf> {
        (self.0.finished.get() && size == self.0.size).then(|| self.0.clip.clone())
    }
    fn open_streaming(&self, hash: InfoHash, size: u64, title: &str, cx: &mut App) -> Result<(), OpenDownloadError> {
        let identity = MediaIdentity::File {
            path: self.0.clip.clone(),
            size,
        };
        self.0
            .open(identity, title, format!("stream:{hash}"), cx)
            .map_err(OpenDownloadError::Failed)
    }
}

/// `LiveChannels` over [`DemoMedia`].
pub struct DemoChannels(pub Rc<DemoMedia>);
impl LiveChannels for DemoChannels {
    fn open(&self, id: &ChannelId, stream: u16, cx: &mut App) -> Result<(), UserMessage> {
        let identity = MediaIdentity::Channel { id: id.clone(), stream };
        self.0
            .open(identity, id.as_str(), format!("channel:{}:{stream}", id.as_str()), cx)
    }
}

/// `WebVideos` over [`DemoMedia`].
pub struct DemoVideos(pub Rc<DemoMedia>);
impl WebVideos for DemoVideos {
    fn open(&self, id: &VideoId, cx: &mut App) -> Result<(), UserMessage> {
        let identity = MediaIdentity::VideoLink { id: id.clone() };
        self.0.open(identity, id.as_str(), format!("video:{}", id.as_str()), cx)
    }
}
