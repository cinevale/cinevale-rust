//! The player itself: one [`PlayerCore`] view, drawn over the stage, which owns gpui-video's `VideoView` for what's
//! open and keeps [`PlayerState`] in step with it.
//!
//! Owner: the `player` feature, through [`crate::PlayerHandle`]; main thread only. The `VideoView` (and the decoder
//! threads its player starts) is dropped on close, on the next open and at quit. How to decode is asked of the window
//! once, the first time the view draws; an open that comes before the answer waits for it (never on the UI thread).
//!
//! Events are queued while the core is being updated and sent after the update ends ([`emit`]), so a listener that
//! calls the player back can't meet it mid-update.

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::{Duration, Instant};

use cv_app_api::player::{
    CachePolicy, FailureKind, LinkHandler, LiveState, MediaInfo, OpenError, OpenId, OpenOptions, PauseCard,
    PauseScreenSource, PlaybackSync, PlayerError, PlayerEvent, PlayerFailure, PlayerListener, PlayerMode, PlayerState,
    Quality, RecordKind, RecordingState, SeekMode, Shape, Source, StreamSource, StreamUrl, Track,
};
use cv_app_api::{StageCover, StagePage};
use cv_core::error::UserMessage;
use cv_core::time::{Clock as _, SystemClock, UnixMillis};
use cv_player_rules::limits::{
    CONTROLS_HIDE, LIVE_CUSHION, POSITION_STEPS, SKIP, SPEED_RANGE, TORRENT_READY, VOLUME_MAX, VOLUME_STEP,
};

use crate::settings::{HardwareDecoding, PlayerSettings};
use cv_player_rules::{GoLive, LiveClock, PauseScreen, classify_link, controls_hide, mini_frame, track_label};

use crate::bar::{self, Area};
use crate::dialogs::{self, Dialogs, OPEN_HINT};
use crate::extras::AbLoop;
use crate::lists::{self, BUTTONS, List, Pick};
use crate::menus::MenuView;
use crate::playlist::{AtEnd, Entry, Playlist, Repeat};
use crate::record;
use cv_ui::Theme;
use gpui::{
    AnyElement, App, AppContext as _, Context, Entity, FocusHandle, Focusable as _, InteractiveElement, IntoElement,
    KeyBinding, MouseButton, MouseDownEvent, MouseMoveEvent, ParentElement, Render, StatefulInteractiveElement as _,
    Styled, Task, Window, actions, anchored, canvas, deferred, div, linear_color_stop, linear_gradient, px,
};
use gpui_video::{Chapter, DecodePath, Decoding, State, VideoView};

actions!(
    player,
    [
        /// Play or pause.
        PlayPause,
        /// Back 10 s.
        SkipBack,
        /// Forward 10 s.
        SkipForward,
        /// Volume up 5.
        VolumeUp,
        /// Volume down 5.
        VolumeDown,
        /// Mute or unmute.
        ToggleMute,
        /// Full screen or not.
        ToggleFullscreen,
        /// Starts or stops recording.
        ToggleRecord,
        /// Shows the next frame, paused (VLC's E).
        StepFrame,
        /// Shows the previous frame, paused (VLC 4's Shift+E).
        StepBack,
        /// Subtitles 50 ms earlier (VLC's G).
        SubtitlesEarlier,
        /// Subtitles 50 ms later (VLC's H).
        SubtitlesLater,
        /// Esc: closes the player's dialog or the list open over the bar, or lets Esc go on to the window.
        CloseList
    ]
);

/// What Previous Frame says at the first frame.
const FIRST_FRAME: &str = "This is the first frame.";

/// The player's keys, the C++ app's (`PlayerView.qml:253-272`): they act while the player has the keyboard.
pub fn bind_keys(cx: &mut App) {
    // Not while a text field in the player has the keyboard (the Open dialog's link): typing "k" isn't play.
    let context = Some("Player && !TextField");
    cx.bind_keys([
        KeyBinding::new("space", PlayPause, context),
        KeyBinding::new("k", PlayPause, context),
        KeyBinding::new("left", SkipBack, context),
        KeyBinding::new("right", SkipForward, context),
        KeyBinding::new("up", VolumeUp, context),
        KeyBinding::new("down", VolumeDown, context),
        KeyBinding::new("m", ToggleMute, context),
        KeyBinding::new("f", ToggleFullscreen, context),
        KeyBinding::new("r", ToggleRecord, context),
        KeyBinding::new("e", StepFrame, context),
        KeyBinding::new("shift-e", StepBack, context),
        KeyBinding::new("g", SubtitlesEarlier, context),
        KeyBinding::new("h", SubtitlesLater, context),
        KeyBinding::new("escape", CloseList, Some("Player")),
    ]);
}

/// What a control or key does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Control {
    /// Play or pause.
    PlayPause,
    /// Back [`SKIP`].
    Back,
    /// Forward [`SKIP`].
    Forward,
    /// Volume up [`VOLUME_STEP`].
    VolumeUp,
    /// Volume down [`VOLUME_STEP`].
    VolumeDown,
    /// Mute or unmute.
    ToggleMute,
    /// Full screen or not.
    Fullscreen,
    /// Remaining time in place of elapsed, or back.
    ToggleRemaining,
    /// Start or stop recording.
    Record,
    /// The playlist's previous item.
    Previous,
    /// The playlist's next item.
    Next,
    /// Random on or off.
    Random,
    /// Repeat off → All → One → off.
    Repeat,
    /// The Playlist window shown or not.
    Playlist,
}

/// The controls' state, for the test hooks.
#[derive(Debug, Clone)]
#[allow(clippy::struct_excessive_bools, reason = "independent flags")]
pub struct Ui {
    /// The controls are showing.
    pub controls: bool,
    /// The window is full screen.
    pub fullscreen: bool,
    /// Remaining time shows in place of elapsed.
    pub remaining: bool,
    /// The list open over the bar.
    pub list: Option<List>,
    /// The caret's row of buttons shows above the bar.
    pub more: bool,
    /// The dialog showing: `open` or `error`.
    pub dialog: Option<&'static str>,
    /// Why the Open dialog's last try failed.
    pub dialog_error: Option<String>,
    /// The link field's text.
    pub link: String,
    /// Recordings still being finished.
    pub finishing: usize,
}

/// How often the track lists are read again.
const TRACKS_EVERY: Duration = Duration::from_millis(500);

/// The listeners of one player, shared by the core and its handle.
pub(crate) type Listeners = Rc<RefCell<Vec<(u64, Rc<RefCell<PlayerListener>>)>>>;

/// Sends `events` to every listener still subscribed. Called outside any update of the core.
pub(crate) fn emit(listeners: &Listeners, events: Vec<PlayerEvent>, cx: &mut App) {
    for event in events {
        let now: Vec<(u64, Rc<RefCell<PlayerListener>>)> = listeners.borrow().clone();
        for (key, listener) in now {
            // Dropped by an earlier listener of this event: not called.
            if !listeners.borrow().iter().any(|(k, _)| *k == key) {
                continue;
            }
            // A listener that makes the player send an event to itself doesn't hear it again.
            if let Ok(mut f) = listener.try_borrow_mut() {
                f(&event, cx);
            }
        }
    }
}

/// How the window's renderer wants frames decoded.
enum DecodingChoice {
    /// Not asked yet: asked the first time the view draws.
    Unknown,
    /// Being worked out (it may probe the decoder).
    Asking(#[allow(dead_code, reason = "owned so it's cancelled with the core")] Task<()>),
    /// Known.
    Known(Decoding),
}

/// An open waiting for the decoding choice.
struct Queued {
    id: OpenId,
    source: gpui_video::Source,
    options: OpenOptions,
}

/// The one player. See the module's notes.
#[allow(
    clippy::struct_excessive_bools,
    reason = "independent flags of the player and its controls"
)]
pub struct PlayerCore {
    state: PlayerState,
    video: Option<Entity<VideoView>>,
    /// How what's open was opened (its title and identity, for `Opened` and the failure message).
    options: Option<OpenOptions>,
    /// Where a stream comes from, for casting.
    url: Option<(StreamUrl, bool)>,
    /// What's open, as asked for (to open it again on another audio device).
    source: Option<Source>,
    /// The audio output devices (id, name), listed off the UI thread, and that listing.
    devices: Vec<(String, String)>,
    devices_task: Option<Task<()>>,
    /// A choice from the menus (audio device, subtitle size) being saved; a newer one replaces it.
    device_save: Option<Task<()>>,
    last: OpenId,
    decoding: DecodingChoice,
    prepared: Option<Task<()>>,
    queued: Option<Queued>,
    nudge: f64,
    /// `Ended` sent for this open.
    ended: bool,
    /// The position last reported with `Changed`.
    reported: Duration,
    /// When the track lists were last read: again every [`TRACKS_EVERY`] (they arrive from gpui-video's probe
    /// thread), not every frame. `None`: read them at the next look.
    tracks_read: Option<Instant>,
    pub(crate) events: Vec<PlayerEvent>,
    pub(crate) listeners: Listeners,
    // The controls. Owner: this view; the hide timer is dropped (cancelled) with each wake.
    focus: FocusHandle,
    /// The controls are showing.
    controls: bool,
    hide_timer: Option<Task<()>>,
    /// The pointer is over the bar or panel (they don't hide under it).
    over_bar: bool,
    /// Remaining time shown in place of elapsed.
    remaining: bool,
    /// The seek bar being dragged: where to, 0 to 1 (sought on release).
    seek_drag: Option<f32>,
    /// The last keyframe seek while dragging it (when, where): the picture follows the drag, at most every
    /// [`SCRUB_EVERY`].
    scrubbed: Option<(std::time::Instant, f32)>,
    /// The volume bar being dragged.
    volume_drag: bool,
    seek_area: Area,
    volume_area: Area,
    /// Full screen asked for without a window at hand (the test hooks): applied at the next draw.
    fullscreen_asked: bool,
    /// The window was full screen when last drawn.
    fullscreen: bool,
    /// Take the keyboard at the next draw (a new open in the full player).
    wants_focus: bool,
    /// The window the player draws in (the last draw's), for the menus' window sizes.
    window: Option<gpui::AnyWindowHandle>,
    /// Float on Top as last given to the window (`None`: not yet), so it's set once per change, not every draw.
    on_top_applied: Option<bool>,
    /// The pick list open over the bar.
    list: Option<List>,
    /// Each list button's bounds, by [`List::anchor`].
    list_areas: [Area; BUTTONS],
    /// The caret's second row (record, aspect ratio, crop, open) shows above the bar (`PlayerView.qml` moreOpen).
    more_open: bool,
    /// Waiting for the subtitle file dialog; dropped (cancelled) with the core or a new open.
    subtitle_prompt: Option<Task<()>>,
    /// The subtitle track that couldn't be read, already told to the user (told once per track).
    subtitle_failed: Option<u32>,
    /// The Open and error dialogs.
    dialogs: Dialogs,
    /// The recording running. Owner: this core; its writer is gpui-video's thread, finished off the UI thread.
    recording: Option<Recording>,
    /// A recording starting (its folder and name, worked out off the UI thread) for this open; replaced or dropped
    /// (cancelled) by a stop or a new open.
    record_start: Option<(OpenId, Task<()>)>,
    /// Recordings being finished off the UI thread, by key; each removes itself when done.
    finishing: HashMap<u64, Task<()>>,
    next_finish: u64,
    /// Redraws the REC badge's time every second while recording.
    record_tick: Option<Task<()>>,
    /// `<home>/recordings`, once the feature started.
    recordings: Option<PathBuf>,
    /// Removing the `.part` files a crash left (at start).
    cleanup: Option<Task<()>>,
    /// The open the user chose to open anyway (unchecked TLS): that one only, never remembered.
    unchecked: Option<OpenId>,
    /// Settings → Playback (`[player]`).
    settings: PlayerSettings,
    /// What the menu bar last showed of the player.
    menu_view: Option<crate::menus::MenuView>,
    /// The playlist, and the open that's its current item (only that one moves it on at its end).
    playlist: Playlist,
    queued_from: Option<OpenId>,
    /// Open Folder's dialog and listing, a playlist file's size being read, what's next after an end: owned, and
    /// dropped (cancelled) with the core.
    folder_prompt: Option<Task<()>>,
    entry_stat: Option<Task<()>>,
    after_end: Option<Task<()>>,
    /// The View menu's switches.
    view: ViewFlags,
    /// The open's chapters (read with its tracks) and its A→B loop.
    chapters: Vec<Chapter>,
    ab: AbLoop,
    /// Playback ▸ Bookmarks, for this open.
    bookmarks: crate::extras::Bookmarks,
    /// Video ▸ Video Track: the video stream this open plays (`None`: the best), kept when it opens again.
    video_stream: Option<usize>,
    /// The stream an open that's the same video opening again keeps, through its close (taken there).
    next_stream: Option<usize>,
    /// Video ▸ Adjust Image: for every open this session, as VLC's adjustments.
    adjust: gpui_video::PictureAdjust,
    /// The Equalizer or Adjust Image panel showing, its sliders' bounds, and the one being dragged.
    /// Which tuner panels show (by `TunerKind::index`), each in its window.
    tuners: [bool; 2],
    tuner_areas: [[bar::Area; 11]; 2],
    tuner_drag: Option<(crate::tuner::TunerKind, usize)>,
    /// Each tool's window while it's open (by `Tool::index`; the core owns them: each closes with its tool), and
    /// whether one is being opened (a second request then waits for it instead of opening another).
    tool_windows: [Option<gpui::WindowHandle<crate::tools::ToolWindow>>; 3],
    tool_opening: [bool; 3],
    /// Waits for those windows to open (cancelled with the core).
    tool_open: [Option<Task<()>>; 3],
    /// Saves the tool windows' places a moment after the last move (a drag moves them many times).
    place_save: Option<Task<()>>,
    /// Window ▸ Messages, while open; and the wait for it to open (cancelled with the core).
    messages_window: Option<gpui::WindowHandle<crate::messages::MessagesWindow>>,
    messages_open: Option<Task<()>>,
    /// How much later subtitles show, in ms (for this open only, as VLC's).
    subtitle_delay: i64,
    /// The secondary subtitle track's own delay, this open's as `subtitle_delay`.
    secondary_subtitle_delay: i64,
    /// After opening the same video again here (another device, video track, deinterlacing or mix): the audio track
    /// it was playing, chosen again once the tracks are listed (their ids are the file's stream indices).
    reselect_audio: Option<u32>,
    /// Audio ▸ Audio Delay, in ms (later when positive), for this open.
    audio_delay: i64,
    /// The pause screen (`PlayerView.qml:68-70`): the features' card sources, the card for what's open (fetched once
    /// it opens), its fetch, the timer to the delay after the last touch, and whether it shows.
    pause_sources: Vec<Rc<dyn PauseScreenSource>>,
    pause_card: Option<(OpenId, PauseCard)>,
    card_task: Option<Task<()>>,
    pause_timer: Option<Task<()>>,
    pause_showing: bool,
    /// A room (`PlaybackSync`): the user's play, pause, seek and speed go to it instead.
    sync: Option<Rc<dyn PlaybackSync>>,
    /// A snapshot being saved (owned: dropped with the core).
    snapshot_task: Option<Task<()>>,
    /// The live clock of a live stream (`PLAN.md` §3.4); `None` for anything else.
    live: Option<LiveClock>,
    /// The live clock's zero.
    epoch: Instant,
    /// Redraws LIVE's "behind" every second while a live stream is open.
    live_tick: Option<Task<()>>,
    /// Shown unless a feature hid it (`set_shown`; the library does).
    shown: bool,
    /// Where the mini player was dragged to (its top left in the window); `None`: the bottom right corner.
    mini_dragged: Option<(f32, f32)>,
    /// A press on the mini player: where, where the player was, and whether it moved past the drag distance.
    mini_press: Option<MiniPress>,
    /// Polls gpui-video while the player isn't drawn (it moves on, ends and fails only when polled).
    hidden_poll: Option<Task<()>>,
    /// Redraws when the shell's page changes (full player on the start page, mini elsewhere).
    _page: gpui::Subscription,
}

/// A press on the mini player, until released: a click if it didn't move past [`DRAG_DISTANCE`].
#[derive(Debug, Clone, Copy)]
struct MiniPress {
    at: gpui::Point<gpui::Pixels>,
    from: (f32, f32),
    moved: bool,
}

/// How often the picture follows a drag of the seek bar (a keyframe seek each time, mpv's scrubbing).
const SCRUB_EVERY: std::time::Duration = std::time::Duration::from_millis(100);

/// How far a press must move to be a drag rather than a click (Qt's default start drag distance).
const DRAG_DISTANCE: f32 = 10.0;
/// How often a player that isn't drawn is polled.
const HIDDEN_POLL: Duration = Duration::from_millis(100);

/// One press of G or H: 50 ms, as VLC's.
pub const SUBTITLE_DELAY_STEP: i64 = 50;

/// "Secondary subtitles 150 ms later", "… earlier", or "Secondary subtitles in time".
#[must_use]
pub fn secondary_subtitle_delay_text(delay_ms: i64) -> String {
    subtitle_delay_text(delay_ms).replacen("Subtitles", "Secondary subtitles", 1)
}

/// "Subtitles 150 ms later", "… earlier", or "Subtitles in time".
#[must_use]
pub fn subtitle_delay_text(delay_ms: i64) -> String {
    match delay_ms {
        0 => "Subtitles in time".to_owned(),
        d if d > 0 => format!("Subtitles {d} ms later"),
        d => format!("Subtitles {} ms earlier", d.unsigned_abs()),
    }
}

/// An equalizer as the panel's rows: the preamp, then the bands.
fn equalizer_row_values(eq: &gpui_video::Equalizer) -> Vec<f32> {
    std::iter::once(eq.preamp_db).chain(eq.bands_db).collect()
}

/// One step of Audio ▸ Audio Delay: 50 ms, as VLC's.
pub const AUDIO_DELAY_STEP: i64 = 50;

/// The furthest the audio delay goes either way, in ms (what lumina allows).
pub const MAX_AUDIO_DELAY_MS: i64 = 10_000;

/// "Sound 150 ms later", "… earlier", or "Sound in time".
#[must_use]
pub fn audio_delay_text(delay_ms: i64) -> String {
    match delay_ms {
        0 => "Sound in time".to_owned(),
        d if d > 0 => format!("Sound {d} ms later"),
        d => format!("Sound {} ms earlier", d.unsigned_abs()),
    }
}

/// Where a user's open goes in the playlist.
#[derive(Debug, Clone, Copy)]
pub(crate) enum Queue {
    /// At the end, as the current item.
    Add,
    /// It is this item.
    Entry(usize),
}

/// The View menu's switches (per session, as VLC's toolbars).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
#[allow(clippy::struct_excessive_bools, reason = "independent switches")]
pub struct ViewFlags {
    /// Previous and Next on the bar.
    pub previous_next: bool,
    /// Shuffle and Repeat on the bar.
    pub shuffle_repeat: bool,
    /// The Playlist window.
    pub playlist: bool,
}

/// A recording running.
struct Recording {
    since: UnixMillis,
    /// Where playback was when it started.
    from: Duration,
    title: String,
    source: RecordKind,
}

impl PlayerCore {
    /// A player with nothing open. Starts warming the hardware decoder at once.
    pub(crate) fn new(cx: &mut Context<Self>) -> Self {
        Self {
            // The base app's start page is the player (with nothing open, its Open dialog); the library, when
            // built, hides it (player slice 10).
            state: PlayerState {
                mode: PlayerMode::Full,
                ..PlayerState::default()
            },
            video: None,
            options: None,
            url: None,
            last: OpenId::new(0),
            decoding: DecodingChoice::Unknown,
            prepared: Some(gpui_video::element::prepare_hardware_decoding(cx)),
            queued: None,
            nudge: 1.0,
            ended: false,
            reported: Duration::ZERO,
            tracks_read: None,
            events: Vec::new(),
            listeners: Listeners::default(),
            focus: cx.focus_handle(),
            controls: true,
            hide_timer: None,
            over_bar: false,
            remaining: false,
            seek_drag: None,
            scrubbed: None,
            volume_drag: false,
            seek_area: Area::default(),
            volume_area: Area::default(),
            fullscreen_asked: false,
            fullscreen: false,
            wants_focus: false,
            window: None,
            on_top_applied: None,
            list: None,
            list_areas: Default::default(),
            more_open: false,
            subtitle_prompt: None,
            subtitle_failed: None,
            dialogs: Dialogs::new(cx),
            recording: None,
            record_start: None,
            finishing: HashMap::new(),
            next_finish: 0,
            record_tick: None,
            recordings: None,
            cleanup: None,
            unchecked: None,
            settings: PlayerSettings::default(),
            source: None,
            devices: Vec::new(),
            devices_task: None,
            device_save: None,
            menu_view: None,
            playlist: Playlist::new(u64::try_from(now().0).unwrap_or(1)),
            queued_from: None,
            folder_prompt: None,
            entry_stat: None,
            after_end: None,
            view: ViewFlags::default(),
            chapters: Vec::new(),
            ab: AbLoop::default(),
            bookmarks: crate::extras::Bookmarks::default(),
            video_stream: None,
            next_stream: None,
            adjust: gpui_video::PictureAdjust::NONE,
            tuners: [false; 2],
            tuner_areas: Default::default(),
            tuner_drag: None,
            tool_windows: Default::default(),
            tool_opening: [false; 3],
            tool_open: Default::default(),
            place_save: None,
            messages_window: None,
            messages_open: None,
            snapshot_task: None,
            subtitle_delay: 0,
            secondary_subtitle_delay: 0,
            reselect_audio: None,
            audio_delay: 0,
            pause_sources: Vec::new(),
            pause_card: None,
            card_task: None,
            pause_timer: None,
            pause_showing: false,
            sync: None,
            live: None,
            epoch: Instant::now(),
            live_tick: None,
            shown: true,
            mini_dragged: None,
            mini_press: None,
            hidden_poll: None,
            _page: cx.observe_global::<StagePage>(|_, cx| cx.notify()),
        }
    }

    /// How the player shows now (`Main.qml:46`): hidden when a feature hid it; full on the start page; mini over any
    /// other page while something plays; else not at all.
    fn mode(&self, cx: &App) -> PlayerMode {
        let home = cx.try_global::<StagePage>().is_none_or(|p| p.home);
        if !self.shown {
            PlayerMode::Hidden
        } else if home {
            PlayerMode::Full
        } else if self.showing() {
            PlayerMode::Mini
        } else {
            PlayerMode::Hidden
        }
    }

    /// Brings the mode up to date; when it's hidden or mini, what to draw instead of the full player.
    fn hidden_or_mini(&mut self, window: &Window, cx: &mut Context<Self>) -> Option<AnyElement> {
        let mode = self.mode(cx);
        if self.state.mode != mode {
            self.state.mode = mode;
            self.events.push(PlayerEvent::Changed);
        }
        match mode {
            PlayerMode::Hidden => {
                self.poll_while_hidden(cx);
                self.send_later(cx);
                // Nothing drawn, nothing to click: the stage shows through.
                Some(div().into_any_element())
            }
            PlayerMode::Mini => {
                self.hidden_poll = None;
                self.send_later(cx);
                Some(self.mini(window, cx))
            }
            PlayerMode::Full => {
                self.hidden_poll = None;
                None
            }
        }
    }

    /// The player isn't drawn: poll gpui-video on a timer so playback, its end and its errors still happen.
    fn poll_while_hidden(&mut self, cx: &mut Context<Self>) {
        if self.video.is_none() || self.hidden_poll.is_some() {
            return;
        }
        self.hidden_poll = Some(cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(HIDDEN_POLL).await;
                let polled = this.update(cx, |core, cx| {
                    if core.state.mode != PlayerMode::Hidden {
                        return false;
                    }
                    let Some(video) = core.video.clone() else {
                        return false;
                    };
                    video.update(cx, |view, _| {
                        // The frame isn't shown; what matters is that the player moved on.
                        if let Err(e) = view.player_mut().poll() {
                            log::debug!("player: polling while hidden: {e}");
                        }
                    });
                    // Brings the state up to date (the render syncs, and draws nothing).
                    cx.notify();
                    true
                });
                if !matches!(polled, Ok(true)) {
                    break;
                }
            }
        }));
    }

    /// The mini player was pressed at `at`, its top left at `from`.
    fn mini_pressed(&mut self, at: gpui::Point<gpui::Pixels>, from: (f32, f32)) {
        self.mini_press = Some(MiniPress { at, from, moved: false });
    }

    /// The pointer moved with the mini player pressed: past the drag distance, the player follows it.
    fn mini_moved(&mut self, to: gpui::Point<gpui::Pixels>, cx: &mut Context<Self>) {
        let Some(press) = self.mini_press.as_mut() else {
            return;
        };
        let (dx, dy) = (f32::from(to.x - press.at.x), f32::from(to.y - press.at.y));
        if !press.moved && dx.hypot(dy) < DRAG_DISTANCE {
            return;
        }
        press.moved = true;
        self.mini_dragged = Some((press.from.0 + dx, press.from.1 + dy));
        cx.notify();
    }

    /// The press ended: a click (it didn't move) opens the full player.
    fn mini_released(&mut self, cx: &mut Context<Self>) {
        if let Some(press) = self.mini_press.take()
            && !press.moved
        {
            cv_app_api::show_home(cx);
        }
    }

    /// The mini player (`Main.qml:384-461`): bottom right until dragged, kept on the window and below the header; a
    /// click opens the full player, × (on hover) stops playback.
    fn mini(&mut self, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let t = *Theme::get(cx);
        let size = window.viewport_size();
        let f = mini_frame(
            f32::from(size.width),
            f32::from(size.height),
            self.mini_dragged,
            f32::from(t.margin),
            f32::from(t.header_height),
        );
        let this = cx.entity().downgrade();
        let follow = canvas(
            |_, _, _| (),
            move |_, (), window, _| {
                let moved = this.clone();
                window.on_mouse_event(move |e: &MouseMoveEvent, phase, _, cx| {
                    if phase == gpui::DispatchPhase::Bubble && e.dragging() {
                        // The player may be gone (quit).
                        let _ = moved.update(cx, |core, cx| core.mini_moved(e.position, cx));
                    }
                });
                let released = this.clone();
                window.on_mouse_event(move |_: &gpui::MouseUpEvent, phase, _, cx| {
                    if phase == gpui::DispatchPhase::Bubble {
                        let _ = released.update(cx, Self::mini_released);
                    }
                });
            },
        )
        .absolute()
        .size_full();
        let close = cv_ui::bar_button("player-mini-close", cv_ui::Icon::X, px(14.), "Stop", cx)
            .absolute()
            .top(px(6.))
            .right(px(6.))
            .bg(cv_ui::faded(t.player_scrim_bottom, 0.8))
            .opacity(0.)
            .group_hover("player-mini", |s| s.opacity(1.))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(cx.listener(|core, _, _, cx| {
                core.close(cx);
                core.send_later(cx);
            }));
        let mini = cv_ui::tracked_div("player-mini")
            .group("player-mini")
            .relative()
            .w(px(f.width))
            .h(px(f.height))
            .rounded(t.radius_tile)
            .overflow_hidden()
            .bg(gpui::black())
            .shadow_lg()
            .cursor_pointer()
            .children(self.video.clone())
            .child(follow)
            .child(close)
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |core, e: &MouseDownEvent, _, cx| {
                    cx.stop_propagation();
                    core.mini_pressed(e.position, (f.x, f.y));
                }),
            );
        div()
            .size_full()
            .child(deferred(anchored().position(gpui::point(px(f.x), px(f.y))).child(mini)))
            .into_any_element()
    }

    /// File/Playback ▸ Record: starts or stops, saying why it can't start.
    pub(crate) fn toggle_recording(&mut self, cx: &mut Context<Self>) {
        if self.recording.is_some() {
            self.stop_recording(cx);
        } else if let Err(e) = self.start_recording(cx) {
            cv_app_api::notify_user(e.what, cx);
        }
        self.send_later(cx);
    }

    /// Playback ▸ Playback Speed ▸ Slower or Faster: the next preset down or up.
    pub(crate) fn step_speed(&mut self, direction: i8, cx: &mut Context<Self>) {
        use cv_player_rules::limits::SPEEDS;
        let now = self.state.speed;
        let next = if direction < 0 {
            SPEEDS.iter().rev().find(|&&s| s < now - 1e-9)
        } else {
            SPEEDS.iter().find(|&&s| s > now + 1e-9)
        };
        if let Some(&speed) = next {
            // A preset: in range.
            let _ = self.user_speed(speed, cx);
            self.send_later(cx);
        }
    }

    /// The item ended: its recording stops, and the playlist moves on if it's from there.
    fn on_ended(&mut self, id: OpenId, cx: &mut Context<Self>) {
        self.ended = true;
        self.events.push(PlayerEvent::Ended { id });
        // At the end of the file, the recording ends (`MpvPlayer.cpp:1335-1336`).
        self.stop_recording(cx);
        // From the playlist: what comes next, once this update is over.
        if self.queued_from == Some(id) {
            match self.playlist.at_end() {
                AtEnd::Play(index) => {
                    self.after_end = Some(cx.spawn(async move |this, cx| {
                        let _ = this.update(cx, |core, cx| core.play_entry(index, cx));
                    }));
                }
                AtEnd::Quit => {
                    self.after_end = Some(cx.spawn(async move |_, cx| {
                        cx.update(|cx| cx.quit());
                    }));
                }
                AtEnd::Stop => {}
            }
        }
    }

    /// What the menu bar shows of the player now: the one place it's built, for the check below and the menus.
    pub(crate) fn menu_view(&self, cx: &App) -> MenuView {
        MenuView::of(&self.state, &self.playlist, self.view)
            .with_devices(&self.devices, self.settings.audio_device.as_deref())
            .with_subtitle_size(self.settings.subtitle_size)
            .with_subtitle_style(self.settings.subtitle_style())
            .with_secondary_position(self.settings.secondary_subtitle_position)
            .with_subtitle_duration(&self.settings.subtitle_duration)
            .with_stereo_mode(self.settings.stereo_mode)
            .with_mix(self.settings.mix_mode, self.sound_channels(cx))
            .with_audio_effects(&self.settings.audio_effects)
            .with_equalizer(self.settings.equalizer.as_deref())
            .with_float_on_top(self.settings.float_on_top)
            .with_video(
                self.video
                    .as_ref()
                    .map_or_else(Vec::new, |v| v.read(cx).player().video_tracks().to_vec()),
                self.video.as_ref().and_then(|v| v.read(cx).player().video_track()),
                self.settings.deinterlace,
            )
            .with_transform(self.adjust.transform)
            .with_programs(self.video.as_ref().map_or(&[][..], |v| v.read(cx).player().programs()))
            .with_extras(&self.chapters, self.state.position, self.ab)
            .with_bookmarks(self.bookmarks.list())
    }

    /// The menu bar shows the player's state: rebuilt when what it shows changes, not at every tick.
    fn refresh_menus_if_changed(&mut self, cx: &mut Context<Self>) {
        let menus = self.menu_view(cx);
        if self.menu_view.as_ref() != Some(&menus) {
            self.menu_view = Some(menus);
            cv_app_api::refresh_menus(cx);
        }
    }

    /// Settings → Playback changed (or were read at start): they apply to the next open.
    pub(crate) fn set_settings(&mut self, settings: PlayerSettings) {
        gpui_video::set_preferred_output_device(settings.audio_device.clone());
        self.settings = settings;
    }

    /// The window the player draws in, once it has drawn.
    pub(crate) fn window(&self) -> Option<gpui::AnyWindowHandle> {
        self.window
    }

    /// The player's settings now.
    pub(crate) fn settings(&self) -> &PlayerSettings {
        &self.settings
    }

    /// The audio output devices (id, name) last listed, and the one chosen (`None`: the system's default).
    #[cfg_attr(
        not(feature = "test-hooks"),
        allow(dead_code, reason = "read by the test hooks' state")
    )]
    pub(crate) fn audio_devices(&self) -> (&[(String, String)], Option<&str>) {
        (&self.devices, self.settings.audio_device.as_deref())
    }

    /// Lists the audio output devices off the UI thread (listing can take a while on Linux), for the menu.
    pub(crate) fn refresh_devices(&mut self, cx: &mut Context<Self>) {
        let listing = cx.background_executor().spawn(async { gpui_video::output_devices() });
        self.devices_task = Some(cx.spawn(async move |this, cx| {
            let devices = listing.await;
            // The player may be gone (quit).
            let _ = this.update(cx, |core, cx| {
                if core.devices != devices {
                    core.devices = devices;
                    core.menu_view = None;
                    core.refresh_menus_if_changed(cx);
                }
            });
        }));
    }

    /// Audio ▸ Effects ▸ one (`index` into `AUDIO_EFFECTS`): on or off at once, and kept in the settings.
    pub(crate) fn toggle_audio_effect(&mut self, index: usize, cx: &mut Context<Self>) {
        let Some((name, _)) = crate::settings::AUDIO_EFFECTS.get(index) else {
            return;
        };
        let on = &mut self.settings.audio_effects;
        if on.iter().any(|e| e == name) {
            on.retain(|e| e != name);
        } else {
            on.push((*name).to_owned());
            // In the settings' order, as validation keeps them.
            on.sort_by_key(|e| crate::settings::AUDIO_EFFECTS.iter().position(|(n, _)| n == e));
        }
        let effects = self.settings.audio_effects_values();
        self.with_player(cx, move |p| p.set_audio_effects(effects));
        self.save_player_settings("the audio effects", cx);
        self.menu_view = None;
        self.refresh_menus_if_changed(cx);
    }

    /// Audio ▸ Mix Mode ▸ one: kept in the settings; what's playing opens again with it, where it was (the device and
    /// the decoder's channels are set when the sound starts).
    pub(crate) fn set_mix_mode(&mut self, mode: crate::settings::MixMode, cx: &mut Context<Self>) {
        if self.settings.mix_mode == mode {
            return;
        }
        self.settings.mix_mode = mode;
        self.save_player_settings("the mix mode", cx);
        self.reopen_here(cx);
        self.menu_view = None;
        self.refresh_menus_if_changed(cx);
    }

    /// The sound's channels: the mix modes the device can use, how many channels reach it, and how many are decoded
    /// (more with binaural); empty and `None` before the sound starts.
    pub(crate) fn sound_channels(&self, cx: &App) -> (Vec<gpui_video::MixMode>, Option<u32>, Option<u16>) {
        self.video.as_ref().map_or((Vec::new(), None, None), |v| {
            let player = v.read(cx).player();
            (
                player.available_mix_modes(),
                player.audio_channels_out(),
                player.audio_channels_decoded(),
            )
        })
    }

    /// Media Information's Sound row: "5.1 → Stereo (binaural)", "Stereo"…; `None` before the sound starts.
    fn sound_text(&self, cx: &App) -> Option<String> {
        let (_, out, decoded) = self.sound_channels(cx);
        crate::info::sound(decoded?, u16::try_from(out?).ok()?)
    }

    /// Audio ▸ Stereo Mode ▸ one: at once (no reopen), and kept in the settings.
    pub(crate) fn set_stereo_mode(&mut self, mode: crate::settings::StereoMode, cx: &mut Context<Self>) {
        if self.settings.stereo_mode == mode {
            return;
        }
        self.settings.stereo_mode = mode;
        self.with_player(cx, |p| p.set_stereo_mode(mode.for_player()));
        self.save_player_settings("the stereo mode", cx);
        self.menu_view = None;
        self.refresh_menus_if_changed(cx);
    }

    /// Subtitles ▸ Subtitle Duration ▸ one (an index into `SUBTITLE_DURATIONS`): at once, and kept in the settings.
    pub(crate) fn set_subtitle_duration(&mut self, index: usize, cx: &mut Context<Self>) {
        let Some((key, _, mode)) = crate::settings::SUBTITLE_DURATIONS.get(index) else {
            return;
        };
        if self.settings.subtitle_duration == *key {
            return;
        }
        (*key).clone_into(&mut self.settings.subtitle_duration);
        let mode = *mode;
        self.with_player(cx, |p| p.set_subtitle_duration(mode));
        self.save_player_settings("the subtitle duration", cx);
        self.menu_view = None;
        self.refresh_menus_if_changed(cx);
    }

    /// Subtitles ▸ Font, Colour, Background or Position ▸ one: at once, and kept in the settings.
    pub(crate) fn set_subtitle_look(&mut self, change: crate::menus::LookChange, cx: &mut Context<Self>) {
        use crate::menus::LookChange;
        use crate::settings::{SUBTITLE_COLOURS, SUBTITLE_FONTS, SUBTITLE_POSITIONS};
        let s = &mut self.settings;
        let changed = match change {
            LookChange::Font(i) => SUBTITLE_FONTS
                .get(i)
                .filter(|(font, _)| s.subtitle_font != *font)
                .map(|(font, _)| (*font).clone_into(&mut s.subtitle_font)),
            LookChange::Colour(i) => SUBTITLE_COLOURS
                .get(i)
                .filter(|(colour, _, _)| s.subtitle_colour != *colour)
                .map(|(colour, _, _)| (*colour).clone_into(&mut s.subtitle_colour)),
            LookChange::Background(background) => {
                (s.subtitle_background != background).then(|| s.subtitle_background = background)
            }
            LookChange::Position(raise) => (s.subtitle_position != raise
                && SUBTITLE_POSITIONS.iter().any(|(r, _)| *r == raise))
            .then(|| s.subtitle_position = raise),
        };
        if changed.is_none() {
            return;
        }
        let style = self.settings.subtitle_style();
        self.with_player(cx, move |p| {
            if let Err(e) = p.set_subtitle_style(style) {
                // The track can't be read again: it's off, with the reason where the subtitle errors show.
                log::warn!("player: subtitle style: {e}");
            }
        });
        self.save_player_settings("the subtitle style", cx);
        self.menu_view = None;
        self.refresh_menus_if_changed(cx);
    }

    /// Subtitles ▸ Text Size ▸ one (`percent`, one of `SUBTITLE_SIZES`): at once, and kept in the settings.
    pub(crate) fn set_subtitle_size(&mut self, percent: u16, cx: &mut Context<Self>) {
        if self.settings.subtitle_size == percent
            || !crate::settings::SUBTITLE_SIZES.iter().any(|(size, _)| *size == percent)
        {
            return;
        }
        self.settings.subtitle_size = percent;
        self.with_player(cx, |p| p.set_subtitle_scale(f64::from(percent) / 100.0));
        self.save_player_settings("the subtitle size", cx);
        self.menu_view = None;
        self.refresh_menus_if_changed(cx);
    }

    /// Window ▸ Messages…: the Messages window, brought forward if it's open.
    pub(crate) fn show_messages(&mut self, cx: &mut Context<Self>) {
        // Closed by hand since: it's opened again.
        if let Some(handle) = self.messages_window
            && handle.update(cx, |_, window, _| window.activate_window()).is_ok()
        {
            return;
        }
        if self.messages_open.is_some() {
            return;
        }
        let bounds = gpui::Bounds::centered(None, gpui::size(px(720.), px(480.)), cx);
        let options = gpui::WindowOptions {
            window_bounds: Some(gpui::WindowBounds::Windowed(bounds)),
            titlebar: Some(gpui::TitlebarOptions {
                title: Some(crate::messages::WINDOW_TITLE.into()),
                ..Default::default()
            }),
            window_min_size: Some(gpui::size(px(360.), px(240.))),
            ..gpui::WindowOptions::default()
        };
        let opening = cx.open_window(options, |window, cx| {
            cx.new(|cx| crate::messages::MessagesWindow::new(window, cx))
        });
        self.messages_open = Some(cx.spawn(async move |this, cx| {
            let handle = match opening.await {
                Ok(handle) => Some(handle),
                Err(e) => {
                    log::warn!("player: the Messages window didn't open: {e:#}");
                    None
                }
            };
            if let Some(handle) = handle {
                // Just opened: it's there to update.
                let _ = handle.update(cx, |_, window, cx| {
                    window.on_window_should_close(cx, |window, cx| {
                        crate::messages::forget(window, cx);
                        true
                    });
                });
            }
            // The core is alive: this task is its own, dropped with it.
            let _ = this.update(cx, |core, _| {
                core.messages_window = handle;
                core.messages_open = None;
            });
        }));
    }

    /// A tool window's content, while its tool shows.
    pub(crate) fn tool_panel(&self, tool: crate::tools::Tool, cx: &mut Context<Self>) -> Option<AnyElement> {
        if !self.tool_wanted(tool) {
            return None;
        }
        Some(match tool.tuner() {
            Some(kind) => {
                let values = self.tuner_values(kind);
                crate::tuner::render(kind, &values, &self.tuner_areas[kind.index()], cx)
            }
            None => crate::panel::render(&self.playlist, cx),
        })
    }

    /// Notes the window the player draws in, and gives it Float on Top when that changed.
    fn track_window(&mut self, window: &mut Window) {
        self.window = Some(window.window_handle());
        if self.on_top_applied != Some(self.settings.float_on_top) && window.can_be_always_on_top() {
            window.set_always_on_top(self.settings.float_on_top);
            self.on_top_applied = Some(self.settings.float_on_top);
        }
    }

    /// Video ▸ Float on Top: the window above other apps' windows or not, at the next draw, and kept.
    pub(crate) fn toggle_float_on_top(&mut self, cx: &mut Context<Self>) {
        self.settings.float_on_top = !self.settings.float_on_top;
        self.save_player_settings("Float on Top", cx);
        self.menu_view = None;
        self.refresh_menus_if_changed(cx);
        cx.notify();
    }

    /// Audio ▸ Equalizer ▸ a preset, Custom (the panel's values; Flat's the first time) or Off (`None`): at once,
    /// and kept in the settings.
    pub(crate) fn set_equalizer(&mut self, preset: Option<String>, cx: &mut Context<Self>) {
        if preset.as_deref() == Some(crate::settings::CUSTOM_EQUALIZER) && self.settings.equalizer_custom.is_none() {
            self.settings.equalizer_custom = Some(equalizer_row_values(&gpui_video::Equalizer::FLAT));
        }
        let mut next = self.settings.clone();
        next.equalizer.clone_from(&preset);
        if self.settings.equalizer == preset || (preset.is_some() && next.equalizer_values().is_none()) {
            return;
        }
        self.settings.equalizer = preset;
        self.apply_equalizer(true, cx);
    }

    /// Gives the player the equalizer's values now and updates the menus; `save` keeps them in the settings.
    fn apply_equalizer(&mut self, save: bool, cx: &mut Context<Self>) {
        let eq = self.settings.equalizer_values();
        self.with_player(cx, |p| p.set_equalizer(eq));
        if save {
            self.save_player_settings("the equalizer", cx);
        }
        self.menu_view = None;
        self.refresh_menus_if_changed(cx);
        cx.notify();
    }

    /// Video ▸ Video Track ▸ one (its stream index): what's playing opens again on it, where it was.
    pub(crate) fn set_video_track(&mut self, index: usize, cx: &mut Context<Self>) {
        let playing = self.with_player(cx, |p| p.video_track()).flatten();
        if playing == Some(index) {
            return;
        }
        self.video_stream = Some(index);
        self.reopen_here(cx);
        self.menu_view = None;
        self.refresh_menus_if_changed(cx);
    }

    /// Video ▸ Deinterlace ▸ one: kept in the settings; what's playing opens again with it, where it was.
    pub(crate) fn set_deinterlace(&mut self, mode: crate::settings::DeinterlaceMode, cx: &mut Context<Self>) {
        if self.settings.deinterlace == mode {
            return;
        }
        self.settings.deinterlace = mode;
        self.save_player_settings("the deinterlacing", cx);
        self.reopen_here(cx);
        self.menu_view = None;
        self.refresh_menus_if_changed(cx);
    }

    /// Audio ▸ Equalizer… or Video ▸ Adjust Image…: its window, or closed when it's open.
    pub(crate) fn toggle_tuner(&mut self, kind: crate::tuner::TunerKind, cx: &mut Context<Self>) {
        let tool = crate::tools::Tool::of_tuner(kind);
        self.set_tool_wanted(tool, !self.tool_wanted(tool), cx);
    }

    /// A tool window's Close, or Esc in it.
    pub(crate) fn close_tool(&mut self, tool: crate::tools::Tool, cx: &mut Context<Self>) {
        self.set_tool_wanted(tool, false, cx);
    }

    /// Whether `tool` shows: a tuner's panel, or the View menu's Show Playlist.
    fn tool_wanted(&self, tool: crate::tools::Tool) -> bool {
        match tool.tuner() {
            Some(kind) => self.tuners[kind.index()],
            None => self.view.playlist,
        }
    }

    /// Shows or hides `tool`, its window following.
    fn set_tool_wanted(&mut self, tool: crate::tools::Tool, on: bool, cx: &mut Context<Self>) {
        match tool.tuner() {
            Some(kind) => {
                self.tuners[kind.index()] = on;
                if self.tuner_drag.is_some_and(|(k, _)| k == kind) {
                    self.tuner_drag = None;
                }
                self.sync_tool_window(tool, cx);
                cx.notify();
            }
            // Through the View switch, which the menus and the bar show.
            None if self.view.playlist != on => self.edit_view(|v| v.playlist = on, cx),
            None => {}
        }
    }

    /// Opens, brings forward or closes `tool`'s window to match whether it shows. Deferred: a window can't open or
    /// close in the middle of another's update.
    fn sync_tool_window(&mut self, tool: crate::tools::Tool, cx: &mut Context<Self>) {
        let i = tool.index();
        match (self.tool_wanted(tool), self.tool_windows[i]) {
            (true, None) if !self.tool_opening[i] => {
                self.tool_opening[i] = true;
                let core = cx.weak_entity();
                let kept = *self.kept_place(tool);
                cx.defer(move |cx| crate::tools::open(&core, tool, kept, cx));
            }
            (true, Some(handle)) => cx.defer(move |cx| {
                // Gone already (closed by hand this moment): the close callback has cleared it.
                let _ = handle.update(cx, |_, window, _| window.activate_window());
            }),
            (false, Some(handle)) => {
                self.tool_windows[i] = None;
                cx.defer(move |cx| close_window(handle.into(), cx));
            }
            _ => {}
        }
    }

    /// Keeps the task waiting for `tool`'s window to open.
    pub(crate) fn keep_tool_opening(&mut self, tool: crate::tools::Tool, task: Task<()>) {
        self.tool_open[tool.index()] = Some(task);
    }

    /// `tool`'s window opened (`Some`) or couldn't (`None`): kept, or the tool hides, said to the user.
    pub(crate) fn tool_window_opened(
        &mut self,
        tool: crate::tools::Tool,
        handle: Option<gpui::WindowHandle<crate::tools::ToolWindow>>,
        cx: &mut Context<Self>,
    ) {
        let i = tool.index();
        self.tool_opening[i] = false;
        match handle {
            // Closed again while it opened: it goes.
            Some(handle) if !self.tool_wanted(tool) => cx.defer(move |cx| close_window(handle.into(), cx)),
            Some(handle) => self.tool_windows[i] = Some(handle),
            None => {
                self.set_tool_wanted(tool, false, cx);
                cv_app_api::notify_user(
                    format!("Couldn't open the {} window. Try again from the menu.", tool.title()),
                    cx,
                );
            }
        }
        cx.notify();
    }

    /// The user closed `tool`'s window (its title bar's button).
    pub(crate) fn tool_window_closed(&mut self, tool: crate::tools::Tool, cx: &mut Context<Self>) {
        self.tool_windows[tool.index()] = None;
        self.set_tool_wanted(tool, false, cx);
    }

    /// Where `tool`'s window was last, in the settings.
    fn kept_place(&mut self, tool: crate::tools::Tool) -> &mut Option<[f32; 4]> {
        match tool {
            crate::tools::Tool::Equalizer => &mut self.settings.equalizer_window,
            crate::tools::Tool::Picture => &mut self.settings.adjust_image_window,
            crate::tools::Tool::Playlist => &mut self.settings.playlist_window,
        }
    }

    /// `tool`'s window moved or changed size: its place is kept, and saved a moment after the last change.
    pub(crate) fn tool_moved(
        &mut self,
        tool: crate::tools::Tool,
        bounds: gpui::Bounds<gpui::Pixels>,
        cx: &mut Context<Self>,
    ) {
        let place = crate::tools::place_of(bounds);
        if !crate::settings::place_is_sane(&place) || *self.kept_place(tool) == Some(place) {
            return;
        }
        *self.kept_place(tool) = Some(place);
        // Replaces the one waiting: only the last place is written.
        self.place_save = Some(cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(std::time::Duration::from_millis(500))
                .await;
            // The core is alive: this task is its own, dropped with it.
            let _ = this.update(cx, |core, cx| core.save_player_settings("the window's place", cx));
        }));
    }

    /// The panel's values now: the equalizer's (Flat when off) or the picture's.
    fn tuner_values(&self, kind: crate::tuner::TunerKind) -> Vec<f32> {
        match kind {
            crate::tuner::TunerKind::Equalizer => {
                equalizer_row_values(&self.settings.equalizer_values().unwrap_or(gpui_video::Equalizer::FLAT))
            }
            crate::tuner::TunerKind::Picture => {
                let a = self.adjust;
                vec![a.brightness, a.contrast, a.saturation, a.hue, a.gamma, a.sharpen]
            }
        }
    }

    /// Sets row `n` of the panel showing to `value`: the equalizer becomes Custom (saved when the drag ends); the
    /// picture changes for this session.
    fn set_tuner_value(
        &mut self,
        kind: crate::tuner::TunerKind,
        n: usize,
        value: f32,
        save: bool,
        cx: &mut Context<Self>,
    ) {
        let mut values = self.tuner_values(kind);
        let Some(slot) = values.get_mut(n) else { return };
        *slot = value;
        match kind {
            crate::tuner::TunerKind::Equalizer => {
                self.settings.equalizer = Some(crate::settings::CUSTOM_EQUALIZER.to_owned());
                self.settings.equalizer_custom = Some(values);
                self.apply_equalizer(save, cx);
            }
            crate::tuner::TunerKind::Picture => {
                if let [brightness, contrast, saturation, hue, gamma, sharpen] = values[..] {
                    self.set_adjust(
                        gpui_video::PictureAdjust {
                            brightness,
                            contrast,
                            saturation,
                            hue,
                            gamma,
                            sharpen,
                            transform: self.adjust.transform,
                        },
                        cx,
                    );
                }
            }
        }
    }

    /// The picture's adjustment, for this open and every one after this session.
    fn set_adjust(&mut self, adjust: gpui_video::PictureAdjust, cx: &mut Context<Self>) {
        self.adjust = adjust.clamped();
        let adjust = self.adjust;
        if let Some(video) = &self.video {
            video.update(cx, |view, cx| {
                view.set_picture_adjust(adjust);
                cx.notify();
            });
        }
        cx.notify();
    }

    /// Video ▸ Transform ▸ one: the picture turned or flipped, for this open and every one after this session.
    pub(crate) fn set_transform(&mut self, transform: gpui_video::PictureTransform, cx: &mut Context<Self>) {
        self.set_adjust(
            gpui_video::PictureAdjust {
                transform,
                ..self.adjust
            },
            cx,
        );
        self.refresh_menus_if_changed(cx);
    }

    /// The panel's − or +.
    pub(crate) fn step_tuner(&mut self, kind: crate::tuner::TunerKind, n: usize, up: bool, cx: &mut Context<Self>) {
        let (Some(row), Some(&value)) = (crate::tuner::rows(kind).get(n), self.tuner_values(kind).get(n)) else {
            return;
        };
        self.set_tuner_value(kind, n, crate::tuner::stepped(row, value, up), true, cx);
    }

    /// A press on the panel's slider `n`, at `at` along it: the value goes there, and follows the pointer.
    pub(crate) fn drag_tuner(&mut self, kind: crate::tuner::TunerKind, n: usize, at: f32, cx: &mut Context<Self>) {
        let Some(row) = crate::tuner::rows(kind).get(n) else {
            return;
        };
        self.tuner_drag = Some((kind, n));
        self.set_tuner_value(kind, n, crate::tuner::value_at(row, at), false, cx);
    }

    /// The panel's Reset: Flat for the equalizer (kept as Custom), nothing changed for the picture (its turn or flip,
    /// set from the menu, stays).
    pub(crate) fn reset_tuner(&mut self, kind: crate::tuner::TunerKind, cx: &mut Context<Self>) {
        match kind {
            crate::tuner::TunerKind::Equalizer => {
                self.settings.equalizer = Some(crate::settings::CUSTOM_EQUALIZER.to_owned());
                self.settings.equalizer_custom = Some(equalizer_row_values(&gpui_video::Equalizer::FLAT));
                self.apply_equalizer(true, cx);
            }
            crate::tuner::TunerKind::Picture => self.set_adjust(
                gpui_video::PictureAdjust {
                    transform: self.adjust.transform,
                    ..gpui_video::PictureAdjust::NONE
                },
                cx,
            ),
        }
    }

    /// The tuner panels showing, and the equalizer's values, for the test hooks.
    #[cfg(feature = "test-hooks")]
    pub(crate) fn tuner_state(&self) -> (Vec<crate::tuner::TunerKind>, Vec<f32>) {
        let open = [crate::tuner::TunerKind::Equalizer, crate::tuner::TunerKind::Picture]
            .into_iter()
            .filter(|k| self.tuners[k.index()])
            .collect();
        (open, self.tuner_values(crate::tuner::TunerKind::Equalizer))
    }

    /// The video streams (indexes), the one playing and whether it decodes in software, for the test hooks.
    #[cfg(feature = "test-hooks")]
    pub(crate) fn video_player_info(&self, cx: &App) -> (Vec<usize>, Option<usize>, bool) {
        self.video.as_ref().map_or((Vec::new(), None, false), |v| {
            let player = v.read(cx).player();
            (
                player.video_tracks().iter().map(|t| t.index).collect(),
                player.video_track(),
                player.decode_path().is_some_and(|d| d.path == DecodePath::Software),
            )
        })
    }

    /// The picture's adjustment, for the test hooks.
    #[cfg(feature = "test-hooks")]
    pub(crate) fn adjust(&self) -> gpui_video::PictureAdjust {
        self.adjust
    }

    /// Saves `[player]` in the background; a failure says `what` wasn't saved.
    fn save_player_settings(&mut self, what: &'static str, cx: &mut Context<Self>) {
        let save = cv_app_api::save_settings(self.settings.clone(), cx);
        self.device_save = Some(cx.spawn(async move |_, cx| {
            if let Err(e) = save.await {
                log::warn!("player: {what} not saved: {e}");
                cx.update(|cx| {
                    cv_app_api::notify_user(
                        format!("Couldn't save {what}. Check the home folder can be written."),
                        cx,
                    );
                });
            }
        }));
    }

    /// Audio ▸ Audio Device ▸ one (`None`: the system's default): kept in the settings, and what's playing opens
    /// again on it where it was.
    pub(crate) fn set_audio_device(&mut self, id: Option<String>, cx: &mut Context<Self>) {
        if self.settings.audio_device == id {
            return;
        }
        self.settings.audio_device = id;
        gpui_video::set_preferred_output_device(self.settings.audio_device.clone());
        self.save_player_settings("the audio device", cx);
        self.reopen_here(cx);
        self.menu_view = None;
        self.refresh_menus_if_changed(cx);
    }

    /// Opens what's playing again, where it was and as it was (playing or paused): for a new audio device. Live
    /// opens again at its edge. Nothing while opening or after a failure.
    fn reopen_here(&mut self, cx: &mut Context<Self>) {
        let (Some(id), Some(source), Some(mut options)) = (self.state.open, self.source.clone(), self.options.clone())
        else {
            return;
        };
        if self.state.opening || self.state.error.is_some() {
            return;
        }
        if self.live.is_none() {
            options.start = Some(self.state.position);
        }
        options.play_when_open = !self.state.paused;
        let queued = self.queued_from == Some(id);
        // The delays, the loop and the bookmarks are this open's, and a new open clears them; the same video
        // opening again keeps them.
        let delays = (self.subtitle_delay, self.audio_delay, self.secondary_subtitle_delay);
        let audio = self.state.audio_tracks.iter().find(|t| t.selected).map(|t| t.id);
        let (ab, bookmarks) = (self.ab, self.bookmarks.clone());
        // Through the close inside the open, to the start that reads it.
        self.next_stream = self.video_stream;
        match self.open(&source, options, cx) {
            Ok(new) => {
                if queued {
                    self.queued_from = Some(new);
                }
                (self.subtitle_delay, self.audio_delay, self.secondary_subtitle_delay) = delays;
                (self.ab, self.bookmarks) = (ab, bookmarks);
                self.with_player(cx, |p| {
                    p.set_subtitle_delay(delays.0);
                    p.set_audio_delay(delays.1);
                    p.set_secondary_subtitle_delay(delays.2);
                });
                self.reselect_audio = audio;
            }
            Err(e) => {
                // Not carried to some later, different open.
                self.next_stream = None;
                cv_app_api::notify_user(e.to_string(), cx);
            }
        }
    }

    /// Now, on the live clock.
    fn clock(&self) -> Duration {
        self.epoch.elapsed()
    }

    /// LIVE was clicked (`PlayerView.qml:134-143`): back to the edge by a seek when the stream has a window, else by
    /// opening the same stream again. Nothing when already live.
    pub(crate) fn go_live(&mut self, cx: &mut Context<Self>) {
        let now = self.clock();
        let has_duration = self.state.duration.is_some();
        let ahead = self.cached(cx).1;
        let Some(choice) = self.live.as_mut().map(|clock| clock.go_live(ahead, has_duration, now)) else {
            return;
        };
        match choice {
            GoLive::Nothing => {}
            GoLive::Seek(seconds) => {
                let to = self.state.position.as_secs_f64() + seconds;
                self.seek(Duration::try_from_secs_f64(to).unwrap_or_default(), SeekMode::Exact, cx);
                self.play(cx);
            }
            GoLive::Reopen => {
                let (Some((url, _)), Some(mut options)) = (self.url.clone(), self.options.clone()) else {
                    return;
                };
                options.start = None;
                options.play_when_open = true;
                if let Err(e) = self.open(&Source::Url(url), options, cx) {
                    log::warn!("player: reopening the stream at live failed: {e}");
                }
            }
        }
        self.send_later(cx);
    }

    /// Where recordings go; removes the `.part` files a crash left there, off the UI thread.
    pub(crate) fn set_recordings_folder(&mut self, dir: PathBuf, cx: &mut Context<Self>) {
        let parts = dir.clone();
        self.recordings = Some(dir);
        let removing = cx
            .background_executor()
            .spawn(async move { record::remove_parts(&parts) });
        self.cleanup = Some(cx.spawn(async move |_, _| {
            for part in removing.await {
                log::info!("player: removed an unfinished recording: {}", part.display());
            }
        }));
    }

    /// Starts recording what plays (`PLAN.md` §3.5): the folder and a free name are worked out off the UI thread,
    /// then gpui-video records into it. Refused with nothing playing (`MpvPlayer.cpp:904-905`).
    pub(crate) fn start_recording(&mut self, cx: &mut Context<Self>) -> Result<(), UserMessage> {
        let (Some(id), true) = (self.state.open, self.showing() && !self.state.opening) else {
            return Err(UserMessage::just("Nothing is playing."));
        };
        if self.recording.is_some() || self.record_start.is_some() {
            return Ok(());
        }
        let Some(dir) = self.recordings.clone() else {
            return Err(UserMessage::just("Recording isn't ready yet. Try again in a moment."));
        };
        let title = self.state.media.as_ref().map_or_else(String::new, |m| m.title.clone());
        let source = self.options.as_ref().map_or(RecordKind::File, |o| o.record_as);
        let stamp = record::local_stamp();
        let name_for = title.clone();
        let task = cx.spawn(async move |this, cx| {
            let path = cx
                .background_executor()
                .spawn(async move {
                    record::make_dir(&dir)?;
                    record::free_path(&dir, &name_for, &stamp)
                })
                .await;
            // The player may be gone (quit).
            let _ = this.update(cx, |core, cx| core.recording_ready(id, path, title, source, cx));
        });
        self.record_start = Some((id, task));
        Ok(())
    }

    /// The recording's file name is ready: recording starts, if what it was asked for still plays.
    fn recording_ready(
        &mut self,
        id: OpenId,
        path: std::io::Result<PathBuf>,
        title: String,
        source: RecordKind,
        cx: &mut Context<Self>,
    ) {
        if self.record_start.as_ref().is_none_or(|(asked, _)| *asked != id) || self.state.open != Some(id) {
            return;
        }
        self.record_start = None;
        let started = path.map_err(|e| e.to_string()).and_then(|path| {
            self.with_player(cx, |p| p.start_recording(&path))
                .ok_or_else(|| "nothing open".to_owned())?
                .map_err(|e| e.to_string())
        });
        if let Err(e) = started {
            log::warn!("player: recording didn't start: {e}");
            cv_app_api::notify_user("Couldn't start recording. Check that there's space on the disk.", cx);
            return;
        }
        let since = now();
        self.recording = Some(Recording {
            since,
            from: self.state.position,
            title,
            source,
        });
        self.state.recording = Some(RecordingState { since });
        self.record_tick = Some(cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_secs(1)).await;
                if this.update(cx, |_, cx| cx.notify()).is_err() {
                    break;
                }
            }
        }));
        self.changed(cx);
        self.send_later(cx);
    }

    /// Stops recording: the writer stops now; the file is finished, checked and noted off the UI thread, then
    /// `RecordingSaved` and a toast say how it went. Does nothing when not recording.
    pub(crate) fn stop_recording(&mut self, cx: &mut Context<Self>) {
        self.record_start = None;
        let Some(recording) = self.recording.take() else {
            return;
        };
        self.state.recording = None;
        self.record_tick = None;
        let finish = self.with_player(cx, gpui_video::Player::take_recording).flatten();
        let note = record::Note {
            duration: self.state.position.saturating_sub(recording.from).as_secs_f64(),
            title: recording.title,
            source: recording.source,
            started: recording.since,
        };
        let key = self.next_finish;
        self.next_finish += 1;
        let task = cx.spawn(async move |this, cx| {
            let settled = cx
                .background_executor()
                .spawn(async move {
                    let finished = finish
                        .ok_or_else(|| "the recording was gone".to_owned())
                        .and_then(|f| f.wait().map_err(|e| e.to_string()));
                    record::settle(finished, &note)
                })
                .await;
            let _ = this.update(cx, |core, cx| core.recording_settled(key, settled, cx));
        });
        self.finishing.insert(key, task);
        self.changed(cx);
    }

    /// A recording was finished: says how it went.
    fn recording_settled(&mut self, key: u64, settled: record::Settled, cx: &mut Context<Self>) {
        self.finishing.remove(&key);
        let file = match settled {
            record::Settled::Saved(path) => {
                // "Recording saved. Click to open the folder." (`PlayerView.qml:34-41`): the button shows the file.
                let shown = path.clone();
                cv_app_api::notify_user_with(
                    "Recording saved.",
                    "Show in folder",
                    move |cx| cx.reveal_path(&shown),
                    cx,
                );
                Some(path)
            }
            record::Settled::Nothing => {
                cv_app_api::notify_user("Nothing could be recorded from this stream.", cx);
                None
            }
            record::Settled::Failed(why) => {
                log::warn!("player: the recording couldn't be saved: {why}");
                cv_app_api::notify_user("Couldn't save the recording. Check that there's space on the disk.", cx);
                None
            }
        };
        self.events.push(PlayerEvent::RecordingSaved { file });
        self.send_later(cx);
    }

    /// At quit: a recording running is finished here and now (written and noted), not left to a task the quit
    /// would drop.
    pub(crate) fn finish_recording_now(&mut self, cx: &mut Context<Self>) {
        self.record_start = None;
        let Some(recording) = self.recording.take() else {
            return;
        };
        self.state.recording = None;
        let finish = self.with_player(cx, gpui_video::Player::take_recording).flatten();
        let note = record::Note {
            duration: self.state.position.saturating_sub(recording.from).as_secs_f64(),
            title: recording.title,
            source: recording.source,
            started: recording.since,
        };
        let finished = finish
            .ok_or_else(|| "the recording was gone".to_owned())
            .and_then(|f| f.wait().map_err(|e| e.to_string()));
        match record::settle(finished, &note) {
            record::Settled::Saved(path) => log::info!("player: recording saved at quit: {}", path.display()),
            record::Settled::Nothing => log::info!("player: nothing was recorded"),
            record::Settled::Failed(why) => log::warn!("player: the recording couldn't be saved at quit: {why}"),
        }
    }

    /// The REC badge's time: how long it's been recording.
    fn recording_for(&self) -> Option<Duration> {
        self.recording.as_ref().map(|r| now().since(r.since))
    }

    /// The state now.
    pub(crate) fn state(&self) -> PlayerState {
        self.state.clone()
    }

    fn fresh_id(&mut self) -> OpenId {
        self.last = self.last.next();
        self.last
    }

    fn is_latest(&self, id: OpenId) -> Result<(), OpenError> {
        if id == self.last {
            Ok(())
        } else {
            Err(OpenError::Overtaken)
        }
    }

    /// Ends what's open: its recording, its decoder (the view is dropped), and says so.
    pub(crate) fn close(&mut self, cx: &mut Context<Self>) {
        // Before the view goes: dropped with it, the recording would be finished on the UI thread.
        self.stop_recording(cx);
        self.live = None;
        self.live_tick = None;
        self.queued = None;
        self.list = None;
        self.subtitle_prompt = None;
        self.subtitle_failed = None;
        self.video = None;
        self.options = None;
        self.url = None;
        self.source = None;
        self.ended = false;
        self.chapters.clear();
        self.ab = AbLoop::default();
        self.bookmarks.clear();
        self.video_stream = self.next_stream.take();
        self.subtitle_delay = 0;
        self.secondary_subtitle_delay = 0;
        self.reselect_audio = None;
        self.audio_delay = 0;
        self.pause_card = None;
        self.card_task = None;
        self.pause_showing = false;
        if let Some(id) = self.state.open.take() {
            self.events.push(PlayerEvent::Closed { id });
        }
        let kept = PlayerState {
            volume: self.state.volume,
            muted: self.state.muted,
            speed: self.state.speed,
            mode: self.state.mode,
            ..PlayerState::default()
        };
        self.state = kept;
        cx.notify();
    }

    /// Checks a source and turns it into gpui-video's, before anything is stopped for it.
    fn convert(source: &Source) -> Result<(gpui_video::Source, Option<StreamUrl>), OpenError> {
        match source {
            Source::File(path) => Ok((gpui_video::Source::Path(path.clone()), None)),
            Source::Url(url) => Ok((gpui_video::Source::Url(url.as_str().to_owned()), Some(url.clone()))),
            Source::Split { .. } => Err(OpenError::Player(PlayerError::NotSupported)),
        }
    }

    /// Starts an open: ends what was open, takes a new id, shows the player.
    fn begin(&mut self, identity: cv_app_api::player::MediaIdentity, cx: &mut Context<Self>) -> OpenId {
        self.close(cx);
        // A new open clears the last failure and its dialog (not the user's dismissal: no `ErrorDismissed`), and
        // the Open dialog's job is done; when this one ends the dialog offers itself again.
        self.dialogs.error.owner_hidden();
        self.dialogs.error_for = None;
        self.dialogs.open.owner_hidden();
        self.dialogs.offered = false;
        self.dialogs.file_prompt = None;
        let id = self.fresh_id();
        self.state.opening = true;
        self.state.pending = Some(identity.clone());
        // A new open shows the full player again (`Main.qml:415`).
        self.shown = true;
        cv_app_api::show_home(cx);
        self.events.push(PlayerEvent::Opening { id, identity });
        self.wants_focus = true;
        self.wake(cx);
        id
    }

    /// Opens `source`.
    pub(crate) fn open(
        &mut self,
        source: &Source,
        options: OpenOptions,
        cx: &mut Context<Self>,
    ) -> Result<OpenId, OpenError> {
        let asked = source.clone();
        let (source, url) = Self::convert(source)?;
        let id = self.begin(options.identity.clone(), cx);
        // A device plugged in since shows in the menu.
        self.refresh_devices(cx);
        self.source = Some(asked);
        self.url = url.map(|u| (u, options.live));
        self.start_or_queue(id, source, options, cx);
        Ok(id)
    }

    /// Reserves an open whose source comes later.
    pub(crate) fn reserve(&mut self, identity: cv_app_api::player::MediaIdentity, cx: &mut Context<Self>) -> OpenId {
        self.begin(identity, cx)
    }

    /// Opens `source` for the reservation `id`.
    pub(crate) fn open_reserved(
        &mut self,
        id: OpenId,
        source: &Source,
        options: OpenOptions,
        cx: &mut Context<Self>,
    ) -> Result<(), OpenError> {
        self.is_latest(id)?;
        let asked = source.clone();
        let (source, url) = Self::convert(source)?;
        self.source = Some(asked);
        self.url = url.map(|u| (u, options.live));
        self.start_or_queue(id, source, options, cx);
        Ok(())
    }

    /// Ends the reservation `id` with `failure`.
    pub(crate) fn fail_reserved(
        &mut self,
        id: OpenId,
        failure: PlayerFailure,
        cx: &mut Context<Self>,
    ) -> Result<(), OpenError> {
        self.is_latest(id)?;
        let (kind, while_opening) = (failure.kind, failure.while_opening);
        self.state.opening = false;
        self.state.error = Some(failure);
        self.show_error(id);
        self.events.push(PlayerEvent::Failed {
            id,
            kind,
            while_opening,
        });
        cx.notify();
        Ok(())
    }

    /// The same media from another source, where it was and as it was, with no opening events.
    pub(crate) fn replace_source(
        &mut self,
        id: OpenId,
        source: &Source,
        cx: &mut Context<Self>,
    ) -> Result<(), OpenError> {
        self.is_latest(id)?;
        let (source, url) = Self::convert(source)?;
        let Some(mut options) = self.options.clone() else {
            return Err(OpenError::Player(PlayerError::NothingOpen));
        };
        options.start = Some(self.state.position);
        options.play_when_open = !self.state.paused;
        self.url = url.map(|u| (u, options.live));
        let opening = self.state.opening;
        // A recording ends on a source swap (a quality switch, `MpvPlayer.cpp:791`).
        self.stop_recording(cx);
        self.video = None;
        // Not a new open: keep the id, and don't announce an opening.
        self.start_or_queue(id, source, options, cx);
        self.state.opening = opening;
        Ok(())
    }

    /// The source went away under the player.
    pub(crate) fn source_gone(&mut self, id: OpenId, message: UserMessage, cx: &mut Context<Self>) {
        if id != self.last || self.state.open != Some(id) {
            return;
        }
        self.close(cx);
        self.state.error = Some(PlayerFailure {
            message,
            kind: FailureKind::SourceGone,
            page: None,
            while_opening: false,
        });
        self.show_error(id);
        self.events.push(PlayerEvent::Failed {
            id,
            kind: FailureKind::SourceGone,
            while_opening: false,
        });
    }

    fn start_or_queue(&mut self, id: OpenId, source: gpui_video::Source, options: OpenOptions, cx: &mut Context<Self>) {
        self.state.open = Some(id);
        match self.decoding {
            DecodingChoice::Known(decoding) => self.start(id, &source, options, decoding, cx),
            // Opened as soon as the window says how to decode (`render` asks).
            DecodingChoice::Unknown | DecodingChoice::Asking(_) => {
                self.queued = Some(Queued { id, source, options });
                cx.notify();
            }
        }
    }

    fn start(
        &mut self,
        id: OpenId,
        source: &gpui_video::Source,
        options: OpenOptions,
        decoding: Decoding,
        cx: &mut Context<Self>,
    ) {
        // "Open anyway" lifts the certificate check for that one open only (`PlayerView.qml:884-898`).
        let network = gpui_video::NetworkOptions {
            referer: options.referrer.as_ref().map(|h| h.as_str().to_owned()),
            user_agent: options.user_agent.as_ref().map(|h| h.as_str().to_owned()),
            verify_tls: self.unchecked != Some(id),
        };
        // Settings → Playback: software only when hardware decoding is off.
        let decoding = if self.settings.hardware_decoding == HardwareDecoding::Software {
            Decoding::Software
        } else {
            decoding
        };
        // How long playback waits for what's cached ahead, at the start and after running dry (`PLAN.md` §3.4).
        let cushion = match options.cache {
            CachePolicy::Live if self.settings.live_cushion => LIVE_CUSHION,
            CachePolicy::Torrent => TORRENT_READY,
            CachePolicy::Live | CachePolicy::Default | CachePolicy::Backdrop => Duration::ZERO,
        };
        let video = gpui_video::VideoOptions {
            stream: self.video_stream,
            deinterlace: self.settings.deinterlace.for_player(),
            mix: self.settings.mix_mode.for_player(),
        };
        match gpui_video::Player::open_with_video(source, options.start, None, decoding, network, cushion, video) {
            Ok(mut player) => {
                player.set_volume(u32::from(self.state.volume));
                player.set_muted(self.state.muted);
                player.set_subtitle_scale(f64::from(self.settings.subtitle_size) / 100.0);
                player.set_subtitle_duration(self.settings.subtitle_duration());
                if let Err(e) = player.set_subtitle_style(self.settings.subtitle_style()) {
                    // Nothing shows yet at the open, so nothing to read again: not expected to fail.
                    log::warn!("player: subtitle style: {e}");
                }
                player.set_equalizer(self.settings.equalizer_values());
                player.set_audio_effects(self.settings.audio_effects_values());
                player.set_stereo_mode(self.settings.stereo_mode.for_player());
                // Zero for a new open; what the last one had when it opens again (another audio device).
                player.set_subtitle_delay(self.subtitle_delay);
                player.set_secondary_subtitle_delay(self.secondary_subtitle_delay);
                player.set_secondary_subtitle_place(self.settings.secondary_subtitle_position.for_player());
                player.set_audio_delay(self.audio_delay);
                apply_speed(&mut player, self.state.speed * self.nudge);
                if options.play_when_open {
                    player.play();
                }
                if let Some(start) = options.start {
                    self.state.position = start;
                }
                self.options = Some(options);
                self.tracks_read = None;
                let adjust = self.adjust;
                self.video = Some(cx.new(|_| {
                    let mut view = VideoView::new(player);
                    view.set_picture_adjust(adjust);
                    view
                }));
            }
            Err(e) => {
                self.options = Some(options);
                self.fail(id, &e.to_string(), None);
            }
        }
        cx.notify();
    }

    fn fail(&mut self, id: OpenId, why: &str, failure: Option<gpui_video::Failure>) {
        let title = self.options.as_ref().map_or("this", |o| o.title.as_str());
        let while_opening = self.state.opening;
        self.state.opening = false;
        // A certificate that didn't check out offers "Open anyway" (`MpvPlayer.cpp:884-898`).
        let (message, kind) = match failure {
            Some(f) if f.kind == gpui_video::FailureKind::Certificate => (
                UserMessage::new(
                    format!(
                        "Couldn't play {title}: the server's certificate didn't check out ({}).",
                        f.message
                    ),
                    "Open it anyway only if you trust where it comes from.",
                ),
                FailureKind::Certificate,
            ),
            _ => (
                UserMessage::just(format!("Couldn't play {title}: {why}")),
                FailureKind::Open,
            ),
        };
        self.state.error = Some(PlayerFailure {
            message,
            kind,
            page: None,
            while_opening,
        });
        self.events.push(PlayerEvent::Failed {
            id,
            kind,
            while_opening,
        });
        self.show_error(id);
    }

    /// The error dialog for the failure of `id`: shown while the player is, or when it's shown next
    /// (`PlayerView.qml:292-295`).
    fn show_error(&mut self, id: OpenId) {
        self.dialogs.open.owner_hidden();
        self.dialogs.error.open();
        self.dialogs.error_for = Some(id);
    }

    /// The features' link handlers, asked before a pasted link plays as a stream.
    pub(crate) fn set_link_handlers(&mut self, handlers: Vec<Rc<dyn LinkHandler>>) {
        self.dialogs.links = handlers;
    }

    /// Shows the Open dialog, with the keyboard in the link field.
    pub(crate) fn show_open_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.dialogs.offered = true;
        self.dialogs.open.open();
        let field = self.dialogs.link.read(cx).focus_handle(cx);
        window.focus(&field, cx);
        cx.notify();
    }

    /// Shows the Open dialog from where there's no window (the test hooks): at the next draw.
    pub(crate) fn ask_open_dialog(&mut self, cx: &mut Context<Self>) {
        self.dialogs.asked = true;
        cx.notify();
    }

    /// The user dismissed the Open dialog (Esc, the dark layer): the empty player shows its button.
    pub(crate) fn dismiss_open_dialog(&mut self, cx: &mut Context<Self>) {
        if self.dialogs.open.dismiss_by_user().is_some() {
            self.dialogs.file_prompt = None;
            cx.notify();
        }
    }

    /// The user closed the error dialog: features hear `ErrorDismissed` (live TV goes back to its channels).
    pub(crate) fn dismiss_error(&mut self, cx: &mut Context<Self>) {
        if self.dialogs.error.dismiss_by_user().is_some() {
            if let Some(id) = self.dialogs.error_for.take() {
                self.events.push(PlayerEvent::ErrorDismissed { id });
            }
            // The Open dialog doesn't offer itself over a failure the user just closed: the button shows.
            self.dialogs.offered = true;
            cx.notify();
            self.send_later(cx);
        }
    }

    /// "Open another video": the error dialog gives way to the Open dialog.
    pub(crate) fn open_another(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.dialogs.error.owner_hidden();
        self.dialogs.error_for = None;
        self.show_open_dialog(window, cx);
    }

    /// "Open anyway" after a certificate failure: the same stream again, this open unchecked.
    pub(crate) fn open_anyway(&mut self, cx: &mut Context<Self>) {
        let (Some(id), Some((url, _)), Some(options)) = (self.state.open, self.url.clone(), self.options.clone())
        else {
            return;
        };
        if self.state.error.as_ref().map(|e| e.kind) != Some(FailureKind::Certificate) {
            return;
        }
        self.dialogs.error.owner_hidden();
        self.dialogs.error_for = None;
        self.state.error = None;
        self.state.opening = true;
        self.unchecked = Some(id);
        self.video = None;
        self.start_or_queue(id, gpui_video::Source::Url(url.as_str().to_owned()), options, cx);
        self.send_later(cx);
    }

    /// "Open on the site": the failure's page, in the browser (only a web page).
    pub(crate) fn open_error_site(&mut self, cx: &mut Context<Self>) {
        let Some(page) = self.state.error.as_ref().and_then(|e| e.page.clone()) else {
            return;
        };
        if page.starts_with("https://") || page.starts_with("http://") {
            cx.open_url(&page);
        }
    }

    /// Play in the Open dialog (or Enter in its link field): a feature's link (web videos) goes to that feature, any
    /// other link plays as a stream. Handlers run once this update is over: they call back into the player.
    pub(crate) fn submit_link(&mut self, cx: &mut Context<Self>) {
        let text = self.dialogs.link.read(cx).text().trim().to_owned();
        if text.is_empty() || self.state.opening || !self.dialogs.open.start_action() {
            return;
        }
        cx.notify();
        let handlers = self.dialogs.links.clone();
        let this = cx.entity().downgrade();
        cx.defer(move |cx| {
            let result = match handlers.iter().find(|h| h.claims(&text)) {
                Some(handler) => handler.open(&text, cx),
                None => this
                    .update(cx, |core, cx| core.open_pasted(&text, Queue::Add, cx))
                    .unwrap_or(Ok(())),
            };
            // The player may be gone (quit).
            let _ = this.update(cx, |core, cx| core.link_done(result, cx));
        });
    }

    /// A pasted link, opened as a stream: checked (`StreamUrl`), named and judged live as the C++ app did
    /// (`PlayerControl.cpp:136-157`); it plays once open.
    pub(crate) fn open_pasted(&mut self, text: &str, queue: Queue, cx: &mut Context<Self>) -> Result<(), UserMessage> {
        let url = StreamUrl::parse(text).map_err(|e| UserMessage::just(e.to_string()))?;
        let link = classify_link(&url);
        let mut options = OpenOptions::new(cv_app_api::player::MediaIdentity::Link, link.title);
        options.live = link.live;
        if link.live {
            options.cache = CachePolicy::Live;
        }
        options.play_when_open = true;
        self.open(&Source::Url(url), options, cx)
            .map(|_| self.queue_opened(queue, Entry::Link(text.to_owned())))
            .map_err(|e| UserMessage::just(e.to_string()))
    }

    /// An open the user made (or the playlist's): it's the playlist's current item from now on.
    fn queue_opened(&mut self, queue: Queue, entry: Entry) {
        let index = match queue {
            Queue::Add => self.playlist.push(entry),
            Queue::Entry(index) => index,
        };
        self.playlist.set_current(index);
        self.queued_from = Some(self.last);
    }

    /// Plays the playlist's item at `index` (a file's size read off the UI thread first).
    pub(crate) fn play_entry(&mut self, index: usize, cx: &mut Context<Self>) {
        let Some(entry) = self.playlist.items().get(index).cloned() else {
            return;
        };
        match entry {
            Entry::File(path) => {
                let asked_after = self.last;
                let stat_path = path.clone();
                self.entry_stat = Some(cx.spawn(async move |this, cx| {
                    let size = cx
                        .background_executor()
                        .spawn(async move { std::fs::metadata(&stat_path).map(|m| m.len()) })
                        .await;
                    // The player may be gone (quit).
                    let _ = this.update(cx, |core, cx| {
                        core.open_chosen_file(path, size, asked_after, Queue::Entry(index), cx);
                    });
                }));
            }
            Entry::Link(url) => {
                if let Err(e) = self.open_pasted(&url, Queue::Entry(index), cx) {
                    cv_app_api::notify_user(e.what, cx);
                }
                self.send_later(cx);
            }
        }
    }

    /// Playback ▸ Next.
    pub(crate) fn play_next(&mut self, cx: &mut Context<Self>) {
        if let Some(index) = self.playlist.next() {
            self.play_entry(index, cx);
        }
    }

    /// Playback ▸ Previous.
    pub(crate) fn play_previous(&mut self, cx: &mut Context<Self>) {
        if let Some(index) = self.playlist.previous() {
            self.play_entry(index, cx);
        }
    }

    /// The playlist, for the panel, the menus and the hooks.
    #[cfg_attr(
        not(feature = "test-hooks"),
        allow(dead_code, reason = "read by the test hooks' state")
    )]
    pub(crate) fn playlist(&self) -> &Playlist {
        &self.playlist
    }

    /// Changes the playlist's modes (Random, Repeat, Quit after Playback) or removes an item.
    pub(crate) fn edit_playlist(&mut self, edit: impl FnOnce(&mut Playlist), cx: &mut Context<Self>) {
        edit(&mut self.playlist);
        self.menu_view = None;
        self.refresh_menus_if_changed(cx);
        cx.notify();
    }

    /// View ▸ Show Previous & Next Buttons, Show Shuffle & Repeat Buttons, Show Playlist.
    pub(crate) fn edit_view(&mut self, edit: impl FnOnce(&mut ViewFlags), cx: &mut Context<Self>) {
        edit(&mut self.view);
        self.sync_tool_window(crate::tools::Tool::Playlist, cx);
        self.menu_view = None;
        self.refresh_menus_if_changed(cx);
        cx.notify();
    }

    /// The View menu's switches.
    #[cfg_attr(
        not(feature = "test-hooks"),
        allow(dead_code, reason = "read by the test hooks' state")
    )]
    pub(crate) fn view(&self) -> ViewFlags {
        self.view
    }

    /// Keeps the tracks and chapters just read, and loops A→B once playback reaches B.
    fn take_tracks(&mut self, tracks: Option<TrackLists>, at: Duration, cx: &mut Context<Self>) {
        if let Some((audio, (subtitles, secondary), chapters, (qualities, quality))) = tracks {
            self.state.audio_tracks = audio;
            self.state.subtitle_tracks = subtitles;
            self.state.secondary_subtitle = secondary;
            if let Some(id) = self.reselect_audio.filter(|_| !self.state.audio_tracks.is_empty()) {
                self.reselect_audio = None;
                let listed = self.state.audio_tracks.iter().find(|t| t.id == id);
                if listed.is_some_and(|t| !t.selected)
                    && let Err(e) = self.select_audio(id, cx)
                {
                    log::warn!("player: the audio track after opening again: {e}");
                }
            }
            self.chapters = chapters;
            self.state.qualities = qualities;
            self.state.quality = quality;
        }
        if let Some(a) = self.ab.loop_back(at).filter(|_| !self.state.paused) {
            self.with_player(cx, |p| p.seek(a));
            self.state.position = a;
        }
    }

    /// The open's chapters.
    #[cfg_attr(
        not(feature = "test-hooks"),
        allow(dead_code, reason = "read by the test hooks' state")
    )]
    pub(crate) fn chapters(&self) -> &[Chapter] {
        &self.chapters
    }

    /// The A→B loop.
    #[cfg_attr(
        not(feature = "test-hooks"),
        allow(dead_code, reason = "read by the test hooks' state")
    )]
    pub(crate) fn ab(&self) -> AbLoop {
        self.ab
    }

    fn chapter_starts(&self) -> Vec<Duration> {
        self.chapters.iter().map(|c| c.start).collect()
    }

    /// Playback ▸ Next Frame (E): paused, one frame on.
    pub(crate) fn step_frame(&mut self, cx: &mut Context<Self>) {
        if self.state.open.is_some() && self.live.is_none() && !self.room_refuses(cx) {
            self.with_player(cx, gpui_video::Player::step_frame);
            self.wake(cx);
        }
    }

    /// Playback ▸ Previous Frame (Shift+E): paused, one frame back. At the first frame it says so; a step that
    /// found no earlier frame after its retries says so when it ends (`take_step_back_result`, read with the state).
    pub(crate) fn step_back(&mut self, cx: &mut Context<Self>) {
        if self.state.open.is_some() && self.live.is_none() && !self.room_refuses(cx) {
            if self.with_player(cx, gpui_video::Player::step_back) == Some(gpui_video::StepBack::AtStart) {
                cv_app_api::notify_user(FIRST_FRAME, cx);
            }
            self.wake(cx);
        }
    }

    /// Video ▸ Snapshot (⌥⌘S): the picture showing, saved as a PNG in the snapshots folder off the UI thread; a
    /// toast says where, with Show in folder.
    pub(crate) fn snapshot(&mut self, cx: &mut Context<Self>) {
        let Some(dir) = self
            .recordings
            .as_ref()
            .map(|d| d.with_file_name(record::SNAPSHOTS_DIR))
        else {
            cv_app_api::notify_user("Snapshots aren't ready yet. Try again in a moment.", cx);
            return;
        };
        let Some(frame) = self.video.as_ref().and_then(|v| v.read(cx).player().current_frame()) else {
            cv_app_api::notify_user("There's no picture to save yet.", cx);
            return;
        };
        let title = self.state.media.as_ref().map_or_else(String::new, |m| m.title.clone());
        let stamp = record::local_stamp();
        self.snapshot_task = Some(cx.spawn(async move |_, cx| {
            let saved = cx
                .background_executor()
                .spawn(async move {
                    record::make_dir(&dir)?;
                    let path = record::free_snapshot_path(&dir, &title, &stamp)?;
                    // Written beside it and renamed: never a half-written picture.
                    frame.save_png(&path).map_err(std::io::Error::other)?;
                    Ok::<_, std::io::Error>(path)
                })
                .await;
            cx.update(|cx| match saved {
                Ok(path) => {
                    cv_app_api::notify_user_with(
                        "Snapshot saved.",
                        "Show in folder",
                        move |cx| cx.reveal_path(&path),
                        cx,
                    );
                }
                Err(e) => {
                    log::warn!("player: snapshot: {e}");
                    cv_app_api::notify_user("Couldn't save the snapshot. Check the home folder can be written.", cx);
                }
            });
        }));
    }

    /// The room that takes the user's play, pause, seek and speed, if a feature gives one.
    pub(crate) fn set_sync(&mut self, sync: Option<Rc<dyn PlaybackSync>>) {
        self.sync = sync;
    }

    /// For a user's action on playback: the room to send it to (`Some`), the player itself (`None`), or refused
    /// (`Err`, with the room's notice shown) when this viewer can't control playback.
    fn route(&self, cx: &mut Context<Self>) -> Result<Option<Rc<dyn PlaybackSync>>, ()> {
        let Some((sync, view)) = self.room(cx) else {
            return Ok(None);
        };
        if view.can_control {
            return Ok(Some(sync));
        }
        cv_app_api::notify_user(
            view.notice
                .unwrap_or_else(|| "Only the host can control playback in this room.".to_owned()),
            cx,
        );
        Err(())
    }

    /// The room we're in, and what it shows: none without rooms or outside one.
    fn room(&self, cx: &App) -> Option<(Rc<dyn PlaybackSync>, cv_app_api::player::SyncView)> {
        let sync = self.sync.clone()?;
        let view = sync.view(cx);
        view.in_room.then_some((sync, view))
    }

    /// The bar's Sync to host (free play in a room): the room moves this viewer to where the host is.
    pub(crate) fn sync_to_host(&mut self, cx: &mut Context<Self>) {
        if let Some(sync) = self.sync.clone() {
            // After this update: the room calls the player back.
            cx.defer(move |cx| sync.sync_to_host(cx));
        }
    }

    /// A user's play or pause (the bar, Space, the menu).
    pub(crate) fn user_play_pause(&mut self, cx: &mut Context<Self>) {
        if self.state.open.is_none() {
            return;
        }
        let paused = self.state.paused;
        // Always the room's, even without control: a member can pause just for themselves, and play catches them up
        // (watch-party PLAN.md section 1).
        match self.room(cx) {
            // After this update: the room calls the player back.
            Some((sync, _)) => cx.defer(move |cx| if paused { sync.play(cx) } else { sync.pause(cx) }),
            None if paused => self.play(cx),
            None => self.pause(cx),
        }
    }

    /// A user's seek (the seek bar, the skips, chapters, Jump to Time).
    pub(crate) fn user_seek(&mut self, to: Duration, cx: &mut Context<Self>) {
        match self.route(cx) {
            Ok(Some(sync)) => cx.defer(move |cx| sync.seek(to, cx)),
            Ok(None) => self.seek(to, SeekMode::Exact, cx),
            Err(()) => {}
        }
    }

    /// A user's speed (the list, the menu).
    pub(crate) fn user_speed(&mut self, speed: f64, cx: &mut Context<Self>) -> Result<(), PlayerError> {
        if !(SPEED_RANGE.0..=SPEED_RANGE.1).contains(&speed) {
            return Err(PlayerError::OutOfRange);
        }
        match self.route(cx) {
            Ok(Some(sync)) => cx.defer(move |cx| sync.set_rate(speed, cx)),
            Ok(None) => return self.set_speed(speed, cx),
            Err(()) => {}
        }
        Ok(())
    }

    /// Whether a room refuses a local-only extra (Next Frame, A→B Loop): it would put this viewer out of step. Says
    /// so when it does.
    fn room_refuses(&self, cx: &mut Context<Self>) -> bool {
        let in_room = self.room(cx).is_some();
        if in_room {
            cv_app_api::notify_user("Not in a room: it would put you out of step with the others.", cx);
        }
        in_room
    }

    /// The features' pause screen card sources.
    pub(crate) fn set_pause_sources(&mut self, sources: Vec<Rc<dyn PauseScreenSource>>) {
        self.pause_sources = sources;
    }

    /// Asks the first source for the card of what `id` opened; a late answer for an open that's gone is dropped.
    fn fetch_pause_card(&mut self, id: OpenId, cx: &mut Context<Self>) {
        let (Some(source), Some(media)) = (self.pause_sources.first().cloned(), self.state.media.clone()) else {
            return;
        };
        let card = source.card(&media, cx);
        self.card_task = Some(cx.spawn(async move |this, cx| {
            let card = card.await;
            // The player may be gone (quit).
            let _ = this.update(cx, |core, cx| {
                if core.state.open == Some(id) {
                    core.pause_card = card.map(|card| (id, card));
                    core.arm_pause_screen(cx);
                }
            });
        }));
    }

    /// Whether the pause screen may show now, its delay aside.
    fn pause_screen_eligible(&self) -> bool {
        PauseScreen {
            has_card: self
                .pause_card
                .as_ref()
                .is_some_and(|(id, _)| self.state.open == Some(*id)),
            enabled: self.settings.pause_screen,
            full: self.state.mode == PlayerMode::Full,
            shown: self.showing(),
            casting: false,
            loaded: self.state.open.is_some(),
            paused: self.state.paused,
            opening: self.state.opening,
            something_open: self.list.is_some() || self.dialogs.showing().is_some(),
        }
        .eligible()
    }

    /// A touch (or a change): the pause screen goes, and comes back after its delay if it still may.
    fn arm_pause_screen(&mut self, cx: &mut Context<Self>) {
        if std::mem::take(&mut self.pause_showing) {
            cx.notify();
        }
        if !self.pause_screen_eligible() {
            self.pause_timer = None;
            return;
        }
        let delay = Duration::from_secs(u64::from(self.settings.pause_screen_delay));
        self.pause_timer = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(delay).await;
            // The player may be gone (quit).
            let _ = this.update(cx, |core, cx| {
                if core.pause_screen_eligible() {
                    core.pause_showing = true;
                    cx.notify();
                }
            });
        }));
    }

    /// Whether the pause screen shows (the test hooks).
    #[cfg(feature = "test-hooks")]
    pub(crate) fn pause_showing(&self) -> bool {
        self.pause_showing
    }

    /// Subtitles ▸ Subtitle Delay: later by `by_ms` (earlier when negative), or back to none with `None`; a notice
    /// says where it is.
    pub(crate) fn nudge_subtitle_delay(&mut self, by_ms: i64, cx: &mut Context<Self>) {
        if self.state.open.is_none() {
            return;
        }
        let delay = if by_ms == 0 {
            0
        } else {
            self.subtitle_delay.saturating_add(by_ms)
        }
        .clamp(-gpui_video::MAX_SUBTITLE_DELAY_MS, gpui_video::MAX_SUBTITLE_DELAY_MS);
        self.subtitle_delay = delay;
        self.with_player(cx, |p| p.set_subtitle_delay(delay));
        cv_app_api::notify_user_as("subtitle delay", subtitle_delay_text(delay), cx);
    }

    /// Audio ▸ Audio Delay: the sound later by `by_ms` (earlier when negative), or back in time with 0; a notice
    /// says where it is.
    pub(crate) fn nudge_audio_delay(&mut self, by_ms: i64, cx: &mut Context<Self>) {
        if self.state.open.is_none() {
            return;
        }
        let delay = if by_ms == 0 {
            0
        } else {
            self.audio_delay.saturating_add(by_ms)
        }
        .clamp(-MAX_AUDIO_DELAY_MS, MAX_AUDIO_DELAY_MS);
        self.audio_delay = delay;
        self.with_player(cx, |p| p.set_audio_delay(delay));
        cv_app_api::notify_user_as("audio delay", audio_delay_text(delay), cx);
    }

    /// The audio delay, in ms.
    #[cfg(feature = "test-hooks")]
    pub(crate) fn audio_delay(&self) -> i64 {
        self.audio_delay
    }

    /// The subtitle delay, in ms.
    #[cfg(feature = "test-hooks")]
    pub(crate) fn subtitle_delay(&self) -> i64 {
        self.subtitle_delay
    }

    /// Subtitles ▸ Secondary Subtitle Delay: as [`PlayerCore::nudge_subtitle_delay`], for the secondary track.
    pub(crate) fn nudge_secondary_subtitle_delay(&mut self, by_ms: i64, cx: &mut Context<Self>) {
        if self.state.open.is_none() {
            return;
        }
        let delay = if by_ms == 0 {
            0
        } else {
            self.secondary_subtitle_delay.saturating_add(by_ms)
        }
        .clamp(-gpui_video::MAX_SUBTITLE_DELAY_MS, gpui_video::MAX_SUBTITLE_DELAY_MS);
        self.secondary_subtitle_delay = delay;
        self.with_player(cx, |p| p.set_secondary_subtitle_delay(delay));
        cv_app_api::notify_user_as("secondary subtitle delay", secondary_subtitle_delay_text(delay), cx);
    }

    /// The secondary subtitle delay, in ms.
    #[cfg(feature = "test-hooks")]
    pub(crate) fn secondary_subtitle_delay(&self) -> i64 {
        self.secondary_subtitle_delay
    }

    /// Subtitles ▸ Secondary Position ▸ one: at once, and kept in the settings.
    pub(crate) fn set_secondary_position(
        &mut self,
        position: crate::settings::SecondaryPosition,
        cx: &mut Context<Self>,
    ) {
        if self.settings.secondary_subtitle_position == position {
            return;
        }
        self.settings.secondary_subtitle_position = position;
        self.with_player(cx, |p| p.set_secondary_subtitle_place(position.for_player()));
        self.save_player_settings("the secondary subtitle position", cx);
        self.menu_view = None;
        self.refresh_menus_if_changed(cx);
    }

    /// Playback ▸ A→B Loop: sets A, then B, then clears.
    pub(crate) fn press_ab(&mut self, cx: &mut Context<Self>) {
        if self.state.open.is_some() && self.live.is_none() && !self.room_refuses(cx) {
            self.ab.press(self.state.position);
            self.refresh_menus_if_changed(cx);
            cx.notify();
        }
    }

    /// Playback ▸ Chapter ▸ one, by its place in the list.
    pub(crate) fn go_to_chapter(&mut self, index: usize, cx: &mut Context<Self>) {
        if let Some(start) = self.chapters.get(index).map(|c| c.start) {
            self.user_seek(start, cx);
        }
    }

    /// Playback ▸ Bookmarks ▸ Add Bookmark (⌘B): where playback is, saying which it is.
    pub(crate) fn add_bookmark(&mut self, cx: &mut Context<Self>) {
        if self.state.open.is_none() || self.live.is_some() {
            return;
        }
        let at = self.state.position;
        let said = match self.bookmarks.add(at) {
            Some(n) => format!(
                "Bookmark {n} at {}",
                cv_player_rules::format_time(at.as_secs_f64().floor())
            ),
            None if self.bookmarks.list().len() >= crate::extras::MAX_BOOKMARKS => {
                "That's as many bookmarks as a video keeps. Clear some first.".to_owned()
            }
            None => "There's a bookmark here already.".to_owned(),
        };
        cv_app_api::notify_user_as("bookmark", said, cx);
        self.menu_view = None;
        self.refresh_menus_if_changed(cx);
    }

    /// Playback ▸ Bookmarks ▸ one.
    pub(crate) fn go_to_bookmark(&mut self, index: usize, cx: &mut Context<Self>) {
        if let Some(&at) = self.bookmarks.list().get(index) {
            self.user_seek(at, cx);
        }
    }

    /// Playback ▸ Bookmarks ▸ Clear Bookmarks.
    pub(crate) fn clear_bookmarks(&mut self, cx: &mut Context<Self>) {
        self.bookmarks.clear();
        self.menu_view = None;
        self.refresh_menus_if_changed(cx);
    }

    /// The bookmarks, for the menus and the test hooks.
    #[cfg_attr(
        not(feature = "test-hooks"),
        allow(dead_code, reason = "read by the test hooks' state")
    )]
    pub(crate) fn bookmarks(&self) -> &[Duration] {
        self.bookmarks.list()
    }

    /// Playback ▸ Next Chapter.
    pub(crate) fn next_chapter(&mut self, cx: &mut Context<Self>) {
        if let Some(start) = crate::extras::next_chapter(&self.chapter_starts(), self.state.position) {
            self.user_seek(start, cx);
        }
    }

    /// Playback ▸ Previous Chapter.
    pub(crate) fn previous_chapter(&mut self, cx: &mut Context<Self>) {
        if let Some(start) = crate::extras::previous_chapter(&self.chapter_starts(), self.state.position) {
            self.user_seek(start, cx);
        }
    }

    /// Playback ▸ Jump to Time… (⌘J): its dialog, the field holding where playback is.
    pub(crate) fn ask_jump(&mut self, cx: &mut Context<Self>) {
        if self.state.open.is_none() || self.live.is_some() || self.state.duration.is_none() {
            return;
        }
        let now = cv_player_rules::format_time(self.state.position.as_secs_f64());
        self.dialogs
            .jump_field
            .update(cx, |field, cx| field.set_text_selected(&now, cx));
        self.dialogs.jump.open();
        self.dialogs.focus_jump = true;
        cx.notify();
    }

    /// Jump to Time's Go (or Enter): a time within the video goes there; anything else says what to write.
    pub(crate) fn submit_jump(&mut self, cx: &mut Context<Self>) {
        let text = self.dialogs.jump_field.read(cx).text().to_owned();
        let duration = self.state.duration.unwrap_or_default();
        match crate::extras::parse_time(&text) {
            Some(to) if to <= duration => {
                self.dialogs.jump.owner_hidden();
                self.user_seek(to, cx);
                self.wants_focus = true;
            }
            Some(_) => {
                let _ = self.dialogs.jump.start_action();
                self.dialogs.jump.action_failed(format!(
                    "That's past the end. The video is {} long.",
                    cv_player_rules::format_time(duration.as_secs_f64())
                ));
            }
            None => {
                let _ = self.dialogs.jump.start_action();
                self.dialogs
                    .jump
                    .action_failed("Write a time like 1:02:03, 2:03 or 75 (seconds).");
            }
        }
        cx.notify();
    }

    /// Window ▸ Media Information… (⌘I, with something open) or Help ▸ Keyboard Shortcuts.
    pub(crate) fn show_info(&mut self, kind: dialogs::InfoKind, cx: &mut Context<Self>) {
        if kind == dialogs::InfoKind::Media && self.state.media.is_none() {
            return;
        }
        self.dialogs.info_kind = kind;
        self.dialogs.info.open();
        // The player takes the keyboard for Esc: opened from the menu, nothing may have it.
        self.wants_focus = true;
        cx.notify();
    }

    /// The user closed the info dialog.
    pub(crate) fn dismiss_info(&mut self, cx: &mut Context<Self>) {
        if self.dialogs.info.dismiss_by_user().is_some() {
            self.wants_focus = true;
            cx.notify();
        }
    }

    /// The user closed Jump to Time.
    pub(crate) fn dismiss_jump(&mut self, cx: &mut Context<Self>) {
        if self.dialogs.jump.dismiss_by_user().is_some() {
            self.wants_focus = true;
            cx.notify();
        }
    }

    /// File ▸ Open Folder…: its videos (listed and sorted off the UI thread) replace the playlist and the first plays.
    pub(crate) fn ask_folder(&mut self, cx: &mut Context<Self>) {
        let answer = cx.prompt_for_paths(gpui::PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            starting_directory: None,
            prompt: Some("Open Folder".into()),
            filters: Vec::new(),
        });
        self.folder_prompt = Some(cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(paths))) = answer.await else { return };
            let Some(dir) = paths.into_iter().next() else { return };
            let _ = this.update(cx, |core, cx| core.open_folder(dir, cx));
        }));
    }

    /// Lists `dir`'s videos off the UI thread, then plays them as the playlist.
    pub(crate) fn open_folder(&mut self, dir: PathBuf, cx: &mut Context<Self>) {
        let listing = cx.background_executor().spawn(async move {
            std::fs::read_dir(&dir).map(|entries| {
                crate::playlist::videos_in(
                    entries
                        .filter_map(Result::ok)
                        .filter(|e| e.file_type().is_ok_and(|t| t.is_file()))
                        .map(|e| e.path())
                        .collect(),
                )
            })
        });
        self.folder_prompt = Some(cx.spawn(async move |this, cx| {
            let videos = listing.await;
            let _ = this.update(cx, |core, cx| match videos {
                Ok(videos) if !videos.is_empty() => {
                    core.playlist.replace(videos.into_iter().map(Entry::File).collect());
                    core.play_entry(0, cx);
                }
                Ok(_) => cv_app_api::notify_user("There are no videos in that folder.", cx),
                Err(e) => {
                    log::warn!("player: open folder: {e}");
                    cv_app_api::notify_user("Couldn't read that folder. Check that it's still there.", cx);
                }
            });
        }));
    }

    /// The test hooks' `open`: `text` in the link field of the showing Open dialog, then Play.
    pub(crate) fn type_link(&mut self, text: &str, cx: &mut Context<Self>) {
        self.dialogs.offered = true;
        if !self.dialogs.open.is_open() {
            self.dialogs.error.owner_hidden();
            self.dialogs.open.open();
        }
        self.dialogs.link.update(cx, |field, cx| field.set_text(text, cx));
        self.submit_link(cx);
    }

    /// The link's open went ahead (the dialog closes) or was refused (it stays, saying why).
    fn link_done(&mut self, result: Result<(), UserMessage>, cx: &mut Context<Self>) {
        match result {
            Ok(()) => {
                self.dialogs.open.action_done();
                self.dialogs.link.update(cx, |field, cx| field.set_text("", cx));
            }
            Err(message) => {
                let text = match message.next {
                    Some(next) => format!("{} {next}", message.what),
                    None => message.what,
                };
                self.dialogs.open.action_failed(text);
            }
        }
        cx.notify();
        self.send_later(cx);
    }

    /// "Open video": asks for a file, reads its size off the UI thread, then opens it paused (`PlayerView.qml:185`).
    /// The answer is dropped if the dialog was dismissed or something else opened meanwhile.
    pub(crate) fn ask_video_file(&mut self, cx: &mut Context<Self>) {
        let answer = cx.prompt_for_paths(gpui::PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            starting_directory: None,
            prompt: Some("Open".into()),
            // The C++ app's kinds (`PlayerView.qml:181-186`).
            filters: vec![
                gpui::PathFilter::new("Videos", &["mkv", "mp4", "m4v", "mov", "avi", "webm", "ts"]),
                gpui::PathFilter::new("All files", &[]),
            ],
        });
        let asked_after = self.last;
        self.dialogs.file_prompt = Some(cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(paths))) = answer.await else { return };
            let Some(path) = paths.into_iter().next() else { return };
            // A stat can wait on a slow network drive: not on the UI thread.
            let stat_path = path.clone();
            let size = cx
                .background_executor()
                .spawn(async move { std::fs::metadata(&stat_path).map(|m| m.len()) })
                .await;
            let _ = this.update(cx, |core, cx| {
                core.open_chosen_file(path, size, asked_after, Queue::Add, cx);
            });
        }));
    }

    /// Opens the file chosen (from the Open dialog or File ▸ Open File…), paused. Dropped if something else
    /// opened after it was asked for (`asked_after`, the open then).
    pub(crate) fn open_chosen_file(
        &mut self,
        path: PathBuf,
        size: std::io::Result<u64>,
        asked_after: OpenId,
        queue: Queue,
        cx: &mut Context<Self>,
    ) {
        if self.last != asked_after {
            return;
        }
        let size = match size {
            Ok(size) => size,
            Err(e) => {
                log::warn!("player: {}: {e}", path.display());
                self.dialogs.open.open();
                let _ = self.dialogs.open.start_action();
                self.dialogs
                    .open
                    .action_failed("That file can't be read. Check that it's still there, then try again.");
                cx.notify();
                return;
            }
        };
        let title = path
            .file_name()
            .map_or_else(String::new, |n| n.to_string_lossy().into_owned());
        let options = OpenOptions::new(
            cv_app_api::player::MediaIdentity::File {
                path: path.clone(),
                size,
            },
            title,
        );
        if self.open(&Source::File(path.clone()), options, cx).is_ok() {
            self.dialogs.open.owner_hidden();
            self.queue_opened(queue, Entry::File(path));
        }
        self.send_later(cx);
    }

    /// Runs `f` on gpui-video's player, if one is open, and redraws.
    fn with_player<R>(&mut self, cx: &mut Context<Self>, f: impl FnOnce(&mut gpui_video::Player) -> R) -> Option<R> {
        let video = self.video.clone()?;
        Some(video.update(cx, |video, cx| {
            cx.notify();
            f(video.player_mut())
        }))
    }

    fn changed(&mut self, cx: &mut Context<Self>) {
        self.events.push(PlayerEvent::Changed);
        cx.notify();
    }

    /// Plays.
    pub(crate) fn play(&mut self, cx: &mut Context<Self>) {
        // Queued until the window says how to decode: played once it opens.
        if self.with_player(cx, gpui_video::Player::play).is_none()
            && let Some(queued) = &mut self.queued
        {
            queued.options.play_when_open = true;
        }
        self.state.paused = false;
        self.changed(cx);
    }

    /// Pauses.
    pub(crate) fn pause(&mut self, cx: &mut Context<Self>) {
        if self.with_player(cx, gpui_video::Player::pause).is_none()
            && let Some(queued) = &mut self.queued
        {
            queued.options.play_when_open = false;
        }
        self.state.paused = true;
        self.changed(cx);
    }

    /// Seeks, clamped to the media. (Keyframe-only seeks need gpui-video G5; until then every seek is exact.)
    pub(crate) fn seek(&mut self, to: Duration, mode: SeekMode, cx: &mut Context<Self>) {
        let to = self.state.duration.map_or(to, |d| to.min(d));
        let sought = self.with_player(cx, |p| match mode {
            SeekMode::Exact => p.seek(to),
            SeekMode::Keyframe => p.seek_keyframe(to),
        });
        if sought.is_none()
            && let Some(queued) = &mut self.queued
        {
            queued.options.start = Some(to);
        }
        self.state.position = to;
        self.reported = to;
        self.changed(cx);
    }

    /// Sets the speed.
    pub(crate) fn set_speed(&mut self, speed: f64, cx: &mut Context<Self>) -> Result<(), PlayerError> {
        if !(SPEED_RANGE.0..=SPEED_RANGE.1).contains(&speed) {
            return Err(PlayerError::OutOfRange);
        }
        self.state.speed = speed;
        let rate = speed * self.nudge;
        self.with_player(cx, |p| apply_speed(p, rate));
        self.changed(cx);
        Ok(())
    }

    /// Plays at speed × `factor` for sync, without changing the speed shown.
    pub(crate) fn set_rate_nudge(&mut self, factor: f64, cx: &mut Context<Self>) {
        self.nudge = if factor.is_finite() {
            factor.clamp(0.9, 1.1)
        } else {
            1.0
        };
        let rate = self.state.speed * self.nudge;
        self.with_player(cx, |p| apply_speed(p, rate));
    }

    /// Sets the volume.
    pub(crate) fn set_volume(&mut self, volume: u8, cx: &mut Context<Self>) {
        let volume = volume.min(VOLUME_MAX);
        self.state.volume = volume;
        self.with_player(cx, |p| p.set_volume(u32::from(volume)));
        self.changed(cx);
    }

    /// Mutes or not.
    pub(crate) fn set_muted(&mut self, muted: bool, cx: &mut Context<Self>) {
        self.state.muted = muted;
        self.with_player(cx, |p| p.set_muted(muted));
        self.changed(cx);
    }

    /// Plays the audio track `id`.
    pub(crate) fn select_audio(&mut self, id: u32, cx: &mut Context<Self>) -> Result<(), PlayerError> {
        self.with_player(cx, |p| p.select_audio_track(id))
            .ok_or(PlayerError::NothingOpen)?
            .map_err(|_| PlayerError::NoSuchTrack(id))?;
        self.tracks_read = None;
        self.changed(cx);
        Ok(())
    }

    /// Shows the subtitle track `id`, or none.
    pub(crate) fn select_subtitle(&mut self, id: Option<u32>, cx: &mut Context<Self>) -> Result<(), PlayerError> {
        self.with_player(cx, |p| p.select_subtitle_track(id))
            .ok_or(PlayerError::NothingOpen)?
            .map_err(|_| PlayerError::NoSuchTrack(id.unwrap_or_default()))?;
        self.tracks_read = None;
        self.changed(cx);
        Ok(())
    }

    /// Shows the subtitle track `id` as the secondary, or none.
    pub(crate) fn select_secondary_subtitle(
        &mut self,
        id: Option<u32>,
        cx: &mut Context<Self>,
    ) -> Result<(), PlayerError> {
        self.with_player(cx, |p| p.select_secondary_subtitle_track(id))
            .ok_or(PlayerError::NothingOpen)?
            .map_err(|e| match e {
                gpui_video::PlayerError::Subtitle(gpui_video::SubtitleError::SameTrack(id)) => {
                    PlayerError::SameTrack(id)
                }
                _ => PlayerError::NoSuchTrack(id.unwrap_or_default()),
            })?;
        self.tracks_read = None;
        self.changed(cx);
        Ok(())
    }

    /// Loads subtitles from `path` and shows them.
    pub(crate) fn add_subtitle(&mut self, path: &Path, cx: &mut Context<Self>) -> Result<u32, PlayerError> {
        let id = self
            .with_player(cx, |p| p.add_subtitle(path))
            .ok_or(PlayerError::NothingOpen)?
            .map_err(|e| PlayerError::File(UserMessage::just(e.to_string())))?;
        self.tracks_read = None;
        self.changed(cx);
        Ok(id)
    }

    /// Forces an aspect ratio.
    pub(crate) fn set_aspect(&mut self, shape: Option<Shape>, cx: &mut Context<Self>) {
        self.state.aspect = shape;
        if let Some(video) = self.video.clone() {
            video.update(cx, |v, cx| {
                v.set_aspect(shape.map(Shape::ratio));
                cx.notify();
            });
        }
        self.changed(cx);
    }

    /// Crops to a shape.
    pub(crate) fn set_crop(&mut self, shape: Option<Shape>, cx: &mut Context<Self>) {
        self.state.crop = shape;
        if let Some(video) = self.video.clone() {
            video.update(cx, |v, cx| {
                v.set_crop(shape.map(Shape::ratio));
                cx.notify();
            });
        }
        self.changed(cx);
    }

    /// Fills the frame (drawn once gpui-video G6 lands; kept in the state until then).
    pub(crate) fn set_fill(&mut self, fill: bool, cx: &mut Context<Self>) {
        self.state.fill = fill;
        self.changed(cx);
    }

    /// Skips by `seconds`: a clamped seek on a file. Live skips need gpui-video's cache (G2): nothing until then.
    pub(crate) fn skip(&mut self, seconds: f64, cx: &mut Context<Self>) {
        if !seconds.is_finite() {
            return;
        }
        // Live: within what's cached behind, and forward no further than live (`PlayerView.qml:144-152`).
        let seconds = if self.live.is_some() {
            let (now, back) = (self.clock(), self.cached(cx).0);
            match self.live.as_mut().and_then(|clock| clock.skip(seconds, back, now)) {
                Some(step) => step,
                None => return,
            }
        } else {
            seconds
        };
        let to = (self.state.position.as_secs_f64() + seconds).max(0.0);
        self.user_seek(Duration::try_from_secs_f64(to).unwrap_or_default(), cx);
    }

    /// The live minute bar was set to `at` (0 is a minute behind, 1 is live): there, within what's cached.
    pub(crate) fn live_bar_from(&mut self, at: f32, cx: &mut Context<Self>) {
        let (now, back) = (self.clock(), self.cached(cx).0);
        let value = f64::from(at.clamp(0.0, 1.0)) * cv_player_rules::limits::LIVE_REWIND;
        if let Some(step) = self.live.as_mut().and_then(|clock| clock.bar_seek(value, back, now)) {
            let to = (self.state.position.as_secs_f64() + step).max(0.0);
            self.user_seek(Duration::try_from_secs_f64(to).unwrap_or_default(), cx);
            self.send_later(cx);
        }
    }

    /// Seconds cached behind (at most a minute) and ahead of playback (gpui-video's cache, G2).
    fn cached(&self, cx: &App) -> (f64, f64) {
        self.video
            .as_ref()
            .and_then(|v| v.read(cx).player().cache_state())
            .map_or((0.0, 0.0), |c| {
                (
                    c.back.as_secs_f64().min(cv_player_rules::limits::LIVE_REWIND),
                    c.ahead.as_secs_f64(),
                )
            })
    }

    /// Shows or hides the player.
    pub(crate) fn set_shown(&mut self, shown: bool, cx: &mut Context<Self>) {
        self.shown = shown;
        self.changed(cx);
    }

    /// Where an open stream comes from.
    pub(crate) fn stream_source(&self) -> Option<StreamSource> {
        self.state.open?;
        let (url, live) = self.url.clone()?;
        Some(StreamSource {
            video: url,
            audio: None,
            referrer: None,
            user_agent: None,
            live,
        })
    }

    /// The controls' state, for the test hooks.
    pub(crate) fn ui(&self, cx: &App) -> Ui {
        Ui {
            controls: self.controls,
            fullscreen: self.fullscreen,
            remaining: self.remaining,
            list: self.list,
            more: self.more_open,
            dialog: self.dialogs.showing(),
            dialog_error: (self.dialogs.open.error())
                .or_else(|| self.dialogs.jump.error())
                .map(ToString::to_string),
            finishing: self.finishing.len(),
            link: self.dialogs.link.read(cx).text().to_owned(),
        }
    }

    /// Shows the controls, and hides them again after [`CONTROLS_HIDE`] if nothing keeps them up
    /// ([`controls_hide`]: playing, the pointer off the bar).
    pub(crate) fn wake(&mut self, cx: &mut Context<Self>) {
        self.arm_pause_screen(cx);
        if !self.controls {
            self.controls = true;
            cx.notify();
        }
        self.hide_timer = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(CONTROLS_HIDE).await;
            // The player may be gone (quit); then there's nothing to hide.
            let _ = this.update(cx, |core, cx| {
                let playing = core.state.open.is_some() && !core.state.paused;
                if controls_hide(
                    playing,
                    false,
                    core.over_bar,
                    core.list.is_some() || core.seek_drag.is_some() || core.volume_drag,
                ) {
                    core.controls = false;
                    // The caret's row goes with them (`PlayerView.qml`: onControlsShownChanged).
                    core.more_open = false;
                    // The pointer goes with them, over the full player (`PlayerView.qml:175-179`); a move brings both.
                    if core.state.mode == PlayerMode::Full {
                        cx.hide_cursor_until_mouse_moves();
                    }
                    cx.notify();
                }
            });
        }));
    }

    /// The pointer went onto the bar or off it. Only a change counts: the bar is drawn anew each frame.
    pub(crate) fn bar_hovered(&mut self, hovered: bool, cx: &mut Context<Self>) {
        if self.over_bar != hovered {
            self.over_bar = hovered;
            self.wake(cx);
        }
    }

    /// The quality list's choice: a quality by its id, or Auto (`None`: chosen from the connection). This viewer's
    /// own, as the C++ app's (never sent to a room).
    pub(crate) fn select_quality(&mut self, id: Option<u32>, cx: &mut Context<Self>) -> Result<(), PlayerError> {
        match self.with_player(cx, |p| p.select_variant(id)) {
            Some(Ok(())) => {
                self.state.quality = id;
                // Read again at once: the one playing changes as the stream switches.
                self.tracks_read = None;
                cx.notify();
                Ok(())
            }
            Some(Err(_)) => Err(PlayerError::OutOfRange),
            None => Err(PlayerError::NothingOpen),
        }
    }

    /// The caret: shows the row of buttons above the bar, or hides it (and a list opened from it).
    pub(crate) fn toggle_more(&mut self, cx: &mut Context<Self>) {
        self.more_open = !self.more_open;
        if !self.more_open && matches!(self.list, Some(List::Aspect | List::Crop)) {
            self.list = None;
        }
        self.wake(cx);
        cx.notify();
    }

    /// Opens `list` over the bar, or closes it if it's the one open.
    pub(crate) fn toggle_list(&mut self, list: Option<List>, cx: &mut Context<Self>) {
        self.list = if self.list == list { None } else { list };
        self.wake(cx);
        cx.notify();
    }

    /// Closes the list open, if any.
    pub(crate) fn close_list(&mut self, cx: &mut Context<Self>) {
        if self.list.take().is_some() {
            self.wake(cx);
            cx.notify();
        }
    }

    /// A row was chosen: the list closes first, then the choice runs (`PlayerView.qml:393-394`).
    pub(crate) fn pick(&mut self, pick: Pick, _window: &mut Window, cx: &mut Context<Self>) {
        self.close_list(cx);
        let result = match pick {
            Pick::Audio(id) => self.select_audio(id, cx),
            Pick::Subtitle(id) => self.select_subtitle(id, cx),
            Pick::Speed(speed) => self.user_speed(speed, cx),
            Pick::Quality(id) => self.select_quality(id, cx),
            Pick::Aspect(shape) => {
                self.set_aspect(shape, cx);
                Ok(())
            }
            Pick::Crop(shape) => {
                self.set_crop(shape, cx);
                Ok(())
            }
            Pick::SubtitleFile => {
                self.ask_subtitle_file(cx);
                Ok(())
            }
        };
        if let Err(e) = result {
            cv_app_api::notify_user(e.to_string(), cx);
        }
        self.send_later(cx);
    }

    /// Asks for a subtitle file, then shows it. The answer is for the video open when asked: a new open drops it.
    pub(crate) fn ask_subtitle_file(&mut self, cx: &mut Context<Self>) {
        let Some(asked_for) = self.state.open else {
            return;
        };
        let answer = cx.prompt_for_paths(gpui::PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            starting_directory: None,
            prompt: Some("Load subtitles".into()),
            filters: vec![
                gpui::PathFilter::new("Subtitles", &["srt", "ass", "ssa", "vtt", "sup", "sub"]),
                gpui::PathFilter::new("All files", &[]),
            ],
        });
        self.subtitle_prompt = Some(cx.spawn(async move |this, cx| {
            let path = match answer.await {
                Ok(Ok(Some(paths))) => paths.into_iter().next(),
                Ok(Ok(None)) | Err(_) => None,
                Ok(Err(e)) => {
                    log::warn!("player: the file dialog failed: {e}");
                    None
                }
            };
            let Some(path) = path else { return };
            // The player may be gone (quit), or playing something else by now.
            let _ = this.update(cx, |core, cx| {
                if core.state.open == Some(asked_for) {
                    core.load_subtitle_file(&path, cx);
                }
            });
        }));
    }

    /// Loads and shows the subtitle file at `path`, telling the user if it can't.
    pub(crate) fn load_subtitle_file(&mut self, path: &Path, cx: &mut Context<Self>) {
        if let Err(e) = self.add_subtitle(path, cx) {
            log::warn!("player: subtitle file: {e}");
            let name = path
                .file_name()
                .map_or_else(String::new, |n| n.to_string_lossy().into_owned());
            cv_app_api::notify_user(
                format!(
                    "Couldn't load the subtitles {name}. Check that the file is there and is a subtitle file \
                     (SRT, ASS, WebVTT or PGS) under 64 MiB."
                ),
                cx,
            );
        }
        self.send_later(cx);
    }

    /// Asks for full screen (or out of it) from where there's no window: done at the next draw.
    pub(crate) fn ask_fullscreen(&mut self, cx: &mut Context<Self>) {
        self.fullscreen_asked = true;
        cx.notify();
    }

    /// Runs a control or key, then shows the controls.
    pub(crate) fn run(&mut self, control: Control, window: &mut Window, cx: &mut Context<Self>) {
        match control {
            Control::PlayPause => self.user_play_pause(cx),
            Control::Back => self.skip(-SKIP, cx),
            Control::Forward => self.skip(SKIP, cx),
            Control::VolumeUp => self.set_volume(self.state.volume.saturating_add(VOLUME_STEP), cx),
            Control::VolumeDown => self.set_volume(self.state.volume.saturating_sub(VOLUME_STEP), cx),
            Control::ToggleMute => self.set_muted(!self.state.muted, cx),
            Control::Fullscreen => window.toggle_fullscreen(),
            Control::ToggleRemaining => {
                self.remaining = !self.remaining;
                cx.notify();
            }
            Control::Record => {
                if self.recording.is_some() {
                    self.stop_recording(cx);
                } else if let Err(e) = self.start_recording(cx) {
                    cv_app_api::notify_user(e.what, cx);
                } else {
                    // Recording: the REC badge takes the row's place (`PlayerView.qml`: onRecordingChanged).
                    self.more_open = false;
                }
            }
            Control::Previous => self.play_previous(cx),
            Control::Next => self.play_next(cx),
            Control::Random => self.edit_playlist(|p| p.set_random(!p.random()), cx),
            Control::Repeat => self.edit_playlist(
                |p| {
                    p.set_repeat(match p.repeat() {
                        Repeat::Off => Repeat::All,
                        Repeat::All => Repeat::One,
                        Repeat::One => Repeat::Off,
                    });
                },
                cx,
            ),
            Control::Playlist => self.edit_view(|v| v.playlist = !v.playlist, cx),
        }
        self.wake(cx);
        self.send_later(cx);
    }

    /// The seek bar was pressed at `at` (0 to 1): it follows the pointer, and seeks on release.
    pub(crate) fn seek_from(&mut self, at: f32, cx: &mut Context<Self>) {
        self.seek_drag = Some(at);
        self.wake(cx);
        cx.notify();
    }

    /// The volume bar was pressed at `at` (0 to 1): the volume follows the pointer.
    pub(crate) fn volume_from(&mut self, at: f32, cx: &mut Context<Self>) {
        self.volume_drag = true;
        self.set_volume_share(at, cx);
    }

    fn set_volume_share(&mut self, at: f32, cx: &mut Context<Self>) {
        #[allow(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "0 to VOLUME_MAX by the clamp"
        )]
        let volume = (at.clamp(0.0, 1.0) * f32::from(VOLUME_MAX)).round() as u8;
        if self.state.muted {
            self.set_muted(false, cx);
        }
        self.set_volume(volume, cx);
        self.send_later(cx);
    }

    /// The pointer moved in the Adjustments and Effects window: a slider being dragged follows it.
    pub(crate) fn tuner_pointer_moved(&mut self, e: &MouseMoveEvent, cx: &mut Context<Self>) {
        if let Some((kind, n)) = self.tuner_drag
            && let (Some(row), Some(area)) = (crate::tuner::rows(kind).get(n), self.tuner_areas[kind.index()].get(n))
        {
            let value = crate::tuner::value_at(row, bar::fraction(area, e.position.x));
            self.set_tuner_value(kind, n, value, false, cx);
        }
    }

    /// The button came up in the Adjustments and Effects window: a slider's drag ends; the equalizer's values are
    /// saved once, then.
    pub(crate) fn tuner_released(&mut self, cx: &mut Context<Self>) {
        if self
            .tuner_drag
            .take()
            .is_some_and(|(kind, _)| kind == crate::tuner::TunerKind::Equalizer)
        {
            self.save_player_settings("the equalizer", cx);
        }
    }

    fn pointer_moved(&mut self, e: &MouseMoveEvent, cx: &mut Context<Self>) {
        if self.seek_drag.is_some() {
            self.seek_drag = Some(bar::fraction(&self.seek_area, e.position.x));
            self.scrub(cx);
            cx.notify();
        }
        if self.volume_drag {
            self.set_volume_share(bar::fraction(&self.volume_area, e.position.x), cx);
        }
        self.wake(cx);
    }

    /// The seek bar is being dragged: the picture follows on keyframes (fast), the exact seek waits for the release.
    /// Not in a room (it would put this viewer out of step) or on live TV.
    fn scrub(&mut self, cx: &mut Context<Self>) {
        let (Some(at), Some(length)) = (self.seek_drag, self.state.duration) else {
            return;
        };
        if self.live.is_some() || self.room(cx).is_some() {
            return;
        }
        let now = std::time::Instant::now();
        if self
            .scrubbed
            .is_some_and(|(when, to)| now.duration_since(when) < SCRUB_EVERY || (to - at).abs() < 0.001)
        {
            return;
        }
        self.scrubbed = Some((now, at));
        self.seek(length.mul_f32(at), SeekMode::Keyframe, cx);
    }

    fn released(&mut self, cx: &mut Context<Self>) {
        self.volume_drag = false;
        self.scrubbed = None;
        if let Some(at) = self.seek_drag.take()
            && let Some(length) = self.state.duration
        {
            self.user_seek(length.mul_f32(at), cx);
            self.send_later(cx);
        }
    }

    /// Asks the window how to decode, once; a waiting open goes ahead when it answers.
    fn ask_decoding(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !matches!(self.decoding, DecodingChoice::Unknown) {
            return;
        }
        let prepared = self.prepared.take();
        let choice = gpui_video::element::decoding_for(window, cx);
        self.decoding = DecodingChoice::Asking(cx.spawn(async move |this, cx| {
            if let Some(prepared) = prepared {
                prepared.await;
            }
            let decoding = choice.await;
            // The player may be gone by now (quit); then nothing waits.
            let _ = this.update(cx, |core, cx| {
                log::info!("player: decoding {decoding:?}");
                core.decoding = DecodingChoice::Known(decoding);
                if let Some(Queued { id, source, options }) = core.queued.take()
                    && id == core.last
                {
                    core.start(id, &source, options, decoding, cx);
                }
                core.send_later(cx);
            });
        }));
    }

    /// Brings the state in step with gpui-video's player, every frame the player draws (gpui-video moves on only when
    /// polled, which drawing does: a player that isn't drawn, hidden or mini, is polled by player slice 10).
    fn sync(&mut self, cx: &mut Context<Self>) {
        let (Some(video), Some(id)) = (self.video.clone(), self.state.open) else {
            return;
        };
        let before = self.state.clone();
        let read_tracks = self.tracks_read.is_none_or(|at| at.elapsed() >= TRACKS_EVERY);
        let (state, position, duration, size, path, tracks, subtitle_error, failure) = {
            let view = video.read(cx);
            let p = view.player();
            let tracks = read_tracks.then(|| (read_audio(p), read_subtitles(p), p.chapters(), read_qualities(p)));
            (
                p.state(),
                p.position(),
                p.duration(),
                p.dimensions(),
                p.decode_path(),
                tracks,
                p.selected_subtitle_track().zip(p.subtitle_error()),
                p.failure().cloned(),
            )
        };
        self.tell_subtitle_error(subtitle_error, cx);
        self.refresh_menus_if_changed(cx);
        if read_tracks {
            self.tracks_read = Some(Instant::now());
        }
        match &state {
            State::Opening => {}
            State::Failed(why) => {
                if self.state.error.is_none() {
                    self.fail(id, why, failure.clone());
                }
            }
            State::Paused | State::Playing | State::Buffering | State::Ended => {
                if self.state.opening {
                    self.state.opening = false;
                    self.state.pending = None;
                    self.state.media = self.options.as_ref().map(|o| MediaInfo {
                        identity: o.identity.clone(),
                        title: o.title.clone(),
                        record_as: o.record_as,
                    });
                    self.events.push(PlayerEvent::Opened { id });
                    self.fetch_pause_card(id, cx);
                    self.tracks_read = None;
                    // Live: marked so when opened (a playlist or TS link), or with no length (`PlayerView.qml:104`).
                    let live = self.options.as_ref().is_some_and(|o| o.live) || duration.is_none();
                    self.live = live.then(|| LiveClock::opened(!matches!(state, State::Playing), self.clock()));
                    self.live_tick = live.then(|| {
                        cx.spawn(async move |this, cx| {
                            loop {
                                cx.background_executor().timer(Duration::from_secs(1)).await;
                                if this.update(cx, |_, cx| cx.notify()).is_err() {
                                    break;
                                }
                            }
                        })
                    });
                }
            }
        }
        self.state.paused = !matches!(state, State::Playing | State::Buffering);
        // Playing started or stopped (the end, a failure): the controls show, and hide again only while playing.
        if self.state.paused != before.paused {
            self.wake(cx);
        }
        self.state.buffering = state == State::Buffering;
        let now = self.clock();
        let paused = self.state.paused;
        let (back, ahead) = self.cached(cx);
        self.state.live = self.live.as_mut().map(|clock| {
            clock.set_stopped(paused, now);
            LiveState {
                behind: Duration::try_from_secs_f64(clock.behind(now)).unwrap_or_default(),
                back: Duration::try_from_secs_f64(back).unwrap_or_default(),
                ahead: Duration::try_from_secs_f64(ahead).unwrap_or_default(),
                at_live: clock.at_live(now),
            }
        });
        self.state.position = position;
        self.state.duration = duration;
        self.state.video_size = size;
        self.state.decode_path = path.map(|p| match p.path {
            DecodePath::Hardware { backend } => format!("hardware: {backend}"),
            DecodePath::Software => format!("software: {}", software_reason(&p.reason)),
        });
        self.take_tracks(tracks, position, cx);
        if self.with_player(cx, gpui_video::Player::take_step_back_result) == Some(Some(gpui_video::StepBack::AtStart))
        {
            cv_app_api::notify_user(FIRST_FRAME, cx);
        }
        if state == State::Ended && !self.ended {
            self.on_ended(id, cx);
        }
        // The position counts as a change only every tenth of a second of video.
        let step = Duration::from_secs(1) / POSITION_STEPS;
        let moved = position.abs_diff(self.reported) >= step;
        let mut without_position = self.state.clone();
        without_position.position = before.position;
        if moved || without_position != before {
            self.reported = position;
            self.events.push(PlayerEvent::Changed);
        }
    }

    /// A subtitle track that turned out unreadable (a file that isn't subtitles): told once per track, the details
    /// only in the log.
    fn tell_subtitle_error(&mut self, error: Option<(u32, gpui_video::SubtitleError)>, cx: &mut Context<Self>) {
        let Some((track, e)) = error else { return };
        if self.subtitle_failed == Some(track) {
            return;
        }
        self.subtitle_failed = Some(track);
        log::warn!("player: subtitle track {track}: {e}");
        cv_app_api::notify_user(
            "Couldn't read these subtitles. Choose another track or file, or turn subtitles off.",
            cx,
        );
    }

    /// Something is opening or showing: not an empty player. A failed open shows nothing.
    fn showing(&self) -> bool {
        self.state.opening || (self.state.open.is_some() && self.state.error.is_none())
    }

    /// The dialog over the player, if any: the error dialog, the Open dialog, or (empty) the "Open a video" button.
    fn dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Option<AnyElement> {
        let empty = !self.showing();
        // The empty full player offers the Open dialog once (`PlayerView.qml:289-290`), then shows its button.
        let asked = std::mem::take(&mut self.dialogs.asked);
        if asked || (empty && !self.dialogs.offered && !self.dialogs.error.is_open()) {
            self.dialogs.error.owner_hidden();
            self.show_open_dialog(window, cx);
        }
        if self.dialogs.error.is_open() {
            let error = self.state.error.as_ref();
            Some(dialogs::error_dialog(
                error.map_or_else(String::new, |e| e.message.what.clone()),
                error.and_then(|e| e.message.next.clone()),
                error.is_some_and(|e| e.page.is_some()),
                error.is_some_and(|e| e.kind == FailureKind::Certificate),
                window,
                cx,
            ))
        } else if self.dialogs.info.is_open() {
            let (title, rows) = match self.dialogs.info_kind {
                dialogs::InfoKind::Media => (
                    "Media information",
                    crate::info::media_rows(
                        &self.state,
                        self.source.as_ref(),
                        self.chapters.len(),
                        self.sound_text(cx),
                    ),
                ),
                dialogs::InfoKind::Shortcuts => ("Keyboard shortcuts", crate::info::shortcut_rows()),
            };
            Some(dialogs::info_dialog(title, rows, window, cx))
        } else if self.dialogs.jump.is_open() {
            if std::mem::take(&mut self.dialogs.focus_jump) {
                let field = self.dialogs.jump_field.read(cx).focus_handle(cx);
                window.focus(&field, cx);
            }
            Some(dialogs::jump_dialog(&self.dialogs, window, cx))
        } else if self.dialogs.open.is_open() {
            Some(dialogs::open_dialog(
                &self.dialogs,
                OPEN_HINT.into(),
                self.state.opening,
                window,
                cx,
            ))
        } else if empty {
            Some(dialogs::open_button(cx))
        } else {
            None
        }
    }

    /// Sends the queued events once the current update is over.
    pub(crate) fn send_later(&mut self, cx: &mut Context<Self>) {
        if self.events.is_empty() {
            return;
        }
        let events = std::mem::take(&mut self.events);
        let listeners = self.listeners.clone();
        cx.defer(move |cx| emit(&listeners, events, cx));
    }
}

/// A speed the player takes, clamped to gpui-video's range (a nudged speed can pass it by a little).
fn apply_speed(player: &mut gpui_video::Player, rate: f64) {
    #[allow(clippy::cast_possible_truncation, reason = "a speed between 0.25 and 4 fits an f32")]
    let rate = rate.clamp(SPEED_RANGE.0, SPEED_RANGE.1) as f32;
    // In range by the clamp above; a NaN was refused before it got here.
    if let Err(e) = player.set_speed(rate) {
        log::warn!("player: speed {rate}: {e}");
    }
}

/// What's read from the player every [`TRACKS_EVERY`]: the audio and subtitle tracks, the chapters, and the
/// qualities with the one chosen by hand.
type TrackLists = (
    Vec<Track>,
    (Vec<Track>, Option<u32>),
    Vec<Chapter>,
    (Vec<Quality>, Option<u32>),
);

/// An adaptive stream's qualities, best first, the one playing marked; and the one chosen by hand (`None`: Auto).
fn read_qualities(p: &gpui_video::Player) -> (Vec<Quality>, Option<u32>) {
    let playing = p.active_variant();
    let qualities = p
        .variants()
        .into_iter()
        .map(|v| Quality {
            id: v.index,
            height: v.height,
            bitrate: v.bitrate,
            playing: playing == Some(v.index),
        })
        .collect();
    (qualities, p.selected_variant())
}

fn read_audio(p: &gpui_video::Player) -> Vec<Track> {
    let selected = p.selected_audio_track();
    // "Track N" counts from 1 in the list's order, as the C++ app's did (mpv's ids); the id stays gpui-video's.
    (1..)
        .zip(p.audio_tracks())
        .map(|(n, t)| Track {
            id: t.index,
            label: track_label(n, t.language.as_deref(), t.title.as_deref()),
            selected: selected == Some(t.index),
            codec: t.codec.unwrap_or_default(),
            stream_index: None,
            file: None,
        })
        .collect()
}

/// The subtitle tracks, and the secondary one shown.
fn read_subtitles(p: &gpui_video::Player) -> (Vec<Track>, Option<u32>) {
    let selected = p.selected_subtitle_track();
    let tracks = (1..)
        .zip(p.subtitle_tracks())
        .map(|(n, t)| Track {
            id: t.id,
            // A file loaded by the user is named by its file, as mpv named it.
            label: track_label(
                n,
                t.language.as_deref(),
                t.title.as_deref().or_else(|| t.file.as_deref()?.file_name()?.to_str()),
            ),
            selected: selected == Some(t.id),
            codec: t.codec.unwrap_or_default(),
            stream_index: None,
            file: t.file,
        })
        .collect();
    (tracks, p.selected_secondary_subtitle_track())
}

/// Now, by the wall clock.
fn now() -> UnixMillis {
    SystemClock.now()
}

/// The fade from the top edge, behind the header floating over the picture.
fn top_fade(cx: &App) -> gpui::Div {
    let t = Theme::get(cx);
    div()
        .absolute()
        .top_0()
        .left_0()
        .right_0()
        .h(t.header_height + px(24.))
        .bg(linear_gradient(
            180.,
            linear_color_stop(t.player_scrim_top, 0.),
            linear_color_stop(gpui::transparent_black(), 1.),
        ))
}

impl PlayerCore {
    /// A click on the picture takes the keyboard; a double click toggles full screen (`PlayerView.qml:253`), a click
    /// only shows the controls.
    fn clicked(&mut self, e: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        window.focus(&self.focus, cx);
        if e.click_count == 2 && self.state.open.is_some() {
            self.run(Control::Fullscreen, window, cx);
        } else {
            self.wake(cx);
        }
    }

    /// Esc: closes the topmost thing (a dialog, a list), then leaves full screen, then goes to the shell.
    fn escape(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.dialogs.error.is_open() {
            self.dismiss_error(cx);
        } else if self.dialogs.jump.is_open() {
            self.dismiss_jump(cx);
        } else if self.dialogs.info.is_open() {
            self.dismiss_info(cx);
        } else if self.dialogs.open.is_open() {
            self.dismiss_open_dialog(cx);
        } else if self.list.is_some() {
            self.close_list(cx);
        } else if window.is_fullscreen() {
            // Esc leaves full screen first (`Main.qml:103-113`).
            window.toggle_fullscreen();
        } else {
            cx.propagate();
        }
    }
}

impl Render for PlayerCore {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.track_window(window);
        self.ask_decoding(window, cx);
        self.sync(cx);
        if std::mem::take(&mut self.fullscreen_asked) {
            window.toggle_fullscreen();
        }
        self.fullscreen = window.is_fullscreen();
        // The shell lays the header over the picture while the full player shows something, with the controls.
        let cover = StageCover {
            covered: self.state.mode == PlayerMode::Full && self.state.open.is_some(),
            header: self.controls,
        };
        if cx.try_global::<StageCover>() != Some(&cover) {
            cx.set_global(cover);
        }
        if let Some(small) = self.hidden_or_mini(window, cx) {
            return small;
        }
        if std::mem::take(&mut self.wants_focus) {
            window.focus(&self.focus, cx);
        }
        let dialog = self.dialog(window, cx);
        let room = self.room(cx).map(|(_, view)| view);
        let controls = (self.controls && self.showing()).then(|| {
            let look = bar::Look {
                state: &self.state,
                played: bar::played(&self.state, self.seek_drag),
                remaining: self.remaining,
                seek_area: &self.seek_area,
                volume_area: &self.volume_area,
                list_areas: &self.list_areas,
                more: self.more_open,
                view: self.view,
                random: self.playlist.random(),
                repeat: self.playlist.repeat(),
                room: room.as_ref(),
            };
            if self.fullscreen {
                bar::floating(&look, window, cx)
            } else {
                bar::docked(&look, window, cx)
            }
        });
        let list = self.list.filter(|_| controls.is_some()).map(|list| {
            lists::render(
                list,
                lists::rows(list, &self.state),
                self.list_areas[list.anchor()].get(),
                cx,
            )
        });
        self.send_later(cx);
        cv_ui::tracked_div("player")
            .key_context("Player")
            .track_focus(&self.focus)
            .relative()
            .size_full()
            .bg(gpui::black())
            .on_action(cx.listener(|core, _: &PlayPause, w, cx| core.run(Control::PlayPause, w, cx)))
            .on_action(cx.listener(|core, _: &SkipBack, w, cx| core.run(Control::Back, w, cx)))
            .on_action(cx.listener(|core, _: &SkipForward, w, cx| core.run(Control::Forward, w, cx)))
            .on_action(cx.listener(|core, _: &VolumeUp, w, cx| core.run(Control::VolumeUp, w, cx)))
            .on_action(cx.listener(|core, _: &VolumeDown, w, cx| core.run(Control::VolumeDown, w, cx)))
            .on_action(cx.listener(|core, _: &ToggleMute, w, cx| core.run(Control::ToggleMute, w, cx)))
            .on_action(cx.listener(|core, _: &ToggleFullscreen, w, cx| core.run(Control::Fullscreen, w, cx)))
            .on_action(cx.listener(|core, _: &ToggleRecord, w, cx| core.run(Control::Record, w, cx)))
            .on_action(cx.listener(|core, _: &StepFrame, _, cx| core.step_frame(cx)))
            .on_action(cx.listener(|core, _: &StepBack, _, cx| core.step_back(cx)))
            .on_action(cx.listener(|core, _: &SubtitlesEarlier, _, cx| {
                core.nudge_subtitle_delay(-SUBTITLE_DELAY_STEP, cx);
            }))
            .on_action(cx.listener(|core, _: &SubtitlesLater, _, cx| {
                core.nudge_subtitle_delay(SUBTITLE_DELAY_STEP, cx);
            }))
            .on_action(cx.listener(|core, _: &CloseList, window, cx| core.escape(window, cx)))
            .on_mouse_move(cx.listener(|core, e: &MouseMoveEvent, _, cx| core.pointer_moved(e, cx)))
            .on_mouse_down(MouseButton::Left, cx.listener(Self::clicked))
            .on_mouse_up(MouseButton::Left, cx.listener(|core, _, _, cx| core.released(cx)))
            .on_mouse_up_out(MouseButton::Left, cx.listener(|core, _, _, cx| core.released(cx)))
            .children(self.video.clone())
            // Behind the floating header, so it reads over a bright picture.
            .children((self.controls && self.showing() && !self.fullscreen).then(|| top_fade(cx)))
            .children(
                self.pause_card
                    .as_ref()
                    .filter(|_| self.pause_showing)
                    .map(|(_, card)| crate::pause::render(card, cx)),
            )
            .children(controls)
            .children(
                self.recording_for()
                    // Not over the caret's row (`PlayerView.qml`: hidden while moreOpen).
                    .filter(|_| !(self.more_open && self.controls && self.showing()))
                    .map(|t| bar::rec_badge(t, self.controls && self.showing(), cx)),
            )
            .children(list)
            .children(dialog)
            .into_any_element()
    }
}

/// Opens the Adjustments and Effects window for `core`; a task the core owns tells it how that went, and the window
/// tells it when the user closes it.
/// Closes a window the player opened.
fn close_window(handle: gpui::AnyWindowHandle, cx: &mut App) {
    #[cfg(feature = "test-hooks")]
    cv_ui::test_ids::forget_window(handle.window_id(), cx);
    // Already gone (closed by hand): nothing to close.
    let _ = handle.update(cx, |_, window, _| window.remove_window());
}

/// Why lumina decodes in software, as a key Media Information words for the user (`info::decoding`).
fn software_reason(reason: &gpui_video::player::DecodePathReason) -> &'static str {
    use gpui_video::player::DecodePathReason as Why;
    match reason {
        // Only Settings ▸ Playback asks for software: the window always picks a hardware decoding.
        Why::HardwareDisabledByHost | Why::Requested => "off",
        // lumina's words for it (`media_decoder.rs`, where deinterlacing skips hardware decoding).
        Why::CapabilityQuery(why) if why.starts_with("deinterlacing") => "deinterlacing",
        Why::CapabilityQuery(_) => "unsupported",
        Why::HardwareOpenFailed(_) => "open-failed",
        Why::HardwareFailedDuringPlayback(_) => "failed",
    }
}

#[cfg(test)]
mod delay_tests {
    #[test]
    fn the_subtitle_delay_notice_says_which_way() {
        assert_eq!(super::subtitle_delay_text(150), "Subtitles 150 ms later");
        assert_eq!(super::audio_delay_text(-50), "Sound 50 ms earlier");
        assert_eq!(super::audio_delay_text(0), "Sound in time");
        assert_eq!(super::subtitle_delay_text(-50), "Subtitles 50 ms earlier");
        assert_eq!(super::subtitle_delay_text(0), "Subtitles in time");
        assert_eq!(
            super::secondary_subtitle_delay_text(-50),
            "Secondary subtitles 50 ms earlier"
        );
        assert_eq!(super::secondary_subtitle_delay_text(0), "Secondary subtitles in time");
    }
}
