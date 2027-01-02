//! Cinevale's player (`communications/plans/app/player/PLAN.md`): the one video player in the window, behind the
//! [`PlayerApi`] every feature uses. Always built, and started before every feature, which find it as the
//! `dyn PlayerApi` service.
//!
//! [`PlayerCore`] (in `core`) is the player; [`PlayerHandle`] is how features call it; [`PlayerFeature`] plugs it
//! into the app (its overlay over the stage, its test-hook commands).

#![forbid(unsafe_code)]

mod bar;
mod core;
mod dialogs;
pub mod extras;
pub mod info;
mod lists;
pub mod menus;
mod messages;
mod panel;
mod pause;
pub mod playlist;
mod record;
mod settings;
mod tools;
mod tuner;

pub use crate::settings::{HardwareDecoding, PlayerSettings};

use std::cell::{Cell, RefCell};
use std::path::Path;
use std::rc::Rc;
use std::time::Duration;

use cv_app_api::player::{
    LinkHandler, MediaIdentity, OpenError, OpenId, OpenOptions, PlayerApi, PlayerError, PlayerFailure, PlayerListener,
    PlayerState, SeekMode, Shape, SidePlayer, Source, StreamSource,
};
use cv_app_api::{Feature, InitContext, InitError, UiContributions};
use cv_core::error::UserMessage;
use gpui::{AnyView, App, AppContext as _, Context, Entity, Subscription};

pub use crate::core::PlayerCore;
use crate::core::emit;

/// How features call the player. Main thread only; cheap to clone through `Rc`.
pub struct PlayerHandle {
    core: Entity<PlayerCore>,
    next_listener: Cell<u64>,
    /// The features' link handlers, until the core takes them (at its first draw: `ui` has no `App`).
    link_handlers: RefCell<Vec<Rc<dyn LinkHandler>>>,
    /// The features' pause screen cards, handed over the same way.
    pause_sources: RefCell<Vec<Rc<dyn cv_app_api::player::PauseScreenSource>>>,
    /// A room that takes the user's playback actions, handed over the same way.
    sync: RefCell<Option<Rc<dyn cv_app_api::player::PlaybackSync>>>,
}

impl PlayerHandle {
    /// A new player, with nothing open.
    pub fn new(cx: &mut App) -> Self {
        Self {
            core: cx.new(PlayerCore::new),
            next_listener: Cell::new(0),
            link_handlers: RefCell::new(Vec::new()),
            pause_sources: RefCell::new(Vec::new()),
            sync: RefCell::new(None),
        }
    }

    /// The player's view (the overlay over the stage, or a side player's picture). Hands the core the features'
    /// link handlers first, if `ui` gathered them.
    pub fn view(&self, cx: &mut App) -> AnyView {
        let handlers = std::mem::take(&mut *self.link_handlers.borrow_mut());
        if !handlers.is_empty() {
            self.core.update(cx, |core, _| core.set_link_handlers(handlers));
        }
        if let Some(sync) = self.sync.borrow_mut().take() {
            self.core.update(cx, |core, _| core.set_sync(Some(sync)));
        }
        let sources = std::mem::take(&mut *self.pause_sources.borrow_mut());
        if !sources.is_empty() {
            self.core.update(cx, |core, _| core.set_pause_sources(sources));
        }
        self.core.clone().into()
    }

    /// The controls' state: for the test hooks.
    #[must_use]
    pub fn ui(&self, cx: &App) -> crate::core::Ui {
        self.core.read(cx).ui(cx)
    }

    /// Opens a list over the bar (or closes it), as its button does.
    pub fn toggle_list(&self, list: Option<lists::List>, cx: &mut App) {
        self.core.update(cx, |core, cx| core.toggle_list(list, cx));
    }

    /// Types `text` into the Open dialog's link field and presses Play, as the user would (the dialog shows first).
    pub fn open_link(&self, text: &str, cx: &mut App) {
        self.core.update(cx, |core, cx| core.type_link(text, cx));
    }

    /// Shows the Open dialog at the next draw.
    pub fn show_open_dialog(&self, cx: &mut App) {
        self.core.update(cx, PlayerCore::ask_open_dialog);
    }

    /// Closes the dialog showing as the user would (Esc).
    pub fn dismiss_dialog(&self, cx: &mut App) {
        self.core.update(cx, |core, cx| {
            core.dismiss_error(cx);
            core.dismiss_open_dialog(cx);
        });
    }

    /// File ▸ Open File…: the file dialog, then the file opens paused.
    pub fn menu_open_file(&self, cx: &mut App) {
        self.core.update(cx, PlayerCore::ask_video_file);
    }

    /// File ▸ Add Subtitle File….
    pub fn menu_subtitle_file(&self, cx: &mut App) {
        self.core.update(cx, PlayerCore::ask_subtitle_file);
    }

    /// File/Playback ▸ Record.
    pub fn menu_record(&self, cx: &mut App) {
        self.run(cx, PlayerCore::toggle_recording);
    }

    /// Playback ▸ Playback Speed ▸ Slower (`direction` < 0) or Faster.
    pub fn step_speed(&self, direction: i8, cx: &mut App) {
        self.run(cx, |core, cx| core.step_speed(direction, cx));
    }

    /// What the menu bar shows of the player now.
    #[must_use]
    pub fn menu_view(&self, cx: &App) -> menus::MenuView {
        self.core.read(cx).menu_view(cx)
    }

    /// File ▸ Open Folder….
    pub fn menu_open_folder(&self, cx: &mut App) {
        self.core.update(cx, PlayerCore::ask_folder);
    }

    /// Plays `dir`'s videos as the playlist (Open Folder… once a folder is chosen; the test hooks).
    pub fn open_folder(&self, dir: std::path::PathBuf, cx: &mut App) {
        self.core.update(cx, |core, cx| core.open_folder(dir, cx));
    }

    /// Playback ▸ Previous.
    pub fn menu_previous(&self, cx: &mut App) {
        self.run(cx, PlayerCore::play_previous);
    }

    /// Playback ▸ Next.
    pub fn menu_next(&self, cx: &mut App) {
        self.run(cx, PlayerCore::play_next);
    }

    /// Changes the playlist's modes or items.
    pub fn edit_playlist(&self, edit: impl FnOnce(&mut playlist::Playlist), cx: &mut App) {
        self.core.update(cx, |core, cx| core.edit_playlist(edit, cx));
    }

    /// Video ▸ Half/Normal/Double Size (`percent` of the video's pixels; the window's frame aside) or, with `None`,
    /// Fit to Screen (the window zoomed to the screen). Not in full screen or with no picture.
    #[allow(
        clippy::cast_precision_loss,
        reason = "video sizes and percents are far below f32's exact range"
    )]
    pub fn size_window(&self, percent: Option<u32>, cx: &mut App) {
        let core = self.core.read(cx);
        // The player's own window: the active one is none while another app is in front (a menu run from a test).
        let (Some((width, height)), Some(window)) = (core.state().video_size, core.window()) else {
            return;
        };
        // After the action: a menu's action runs while its window is being updated, and a nested update fails.
        cx.defer(move |cx| {
            let sized = window.update(cx, |_, window, _| {
                if window.is_fullscreen() {
                    return;
                }
                match percent {
                    // Physical pixels: a "normal" picture is one video pixel per screen pixel.
                    Some(percent) => {
                        let scale = window.scale_factor().max(1.0) * 100.0 / percent as f32;
                        window.resize(gpui::size(
                            gpui::px(width as f32 / scale),
                            gpui::px(height as f32 / scale),
                        ));
                    }
                    None => window.zoom_window(),
                }
            });
            if let Err(e) = sized {
                // The window closed meanwhile: nothing to size.
                log::debug!("player: window size: {e}");
            }
        });
    }

    /// Runs `f` on the core (the menus' actions that need no more).
    pub(crate) fn with_core(&self, cx: &mut App, f: impl FnOnce(&mut PlayerCore, &mut gpui::Context<PlayerCore>)) {
        self.core.update(cx, f);
    }

    /// Changes the View menu's switches.
    pub fn edit_view(&self, edit: impl FnOnce(&mut core::ViewFlags), cx: &mut App) {
        self.core.update(cx, |core, cx| core.edit_view(edit, cx));
    }

    /// The player's settings now.
    #[must_use]
    pub fn settings(&self, cx: &App) -> PlayerSettings {
        self.core.read(cx).settings().clone()
    }

    /// Settings → Playback changed: they apply to the next open.
    pub fn set_settings(&self, settings: PlayerSettings, cx: &mut App) {
        self.core.update(cx, |core, _| core.set_settings(settings));
    }

    /// Loads a subtitle file as "Load from file…" does once a file is chosen.
    pub fn load_subtitle_file(&self, path: &Path, cx: &mut App) {
        self.run(cx, |core, cx| core.load_subtitle_file(path, cx));
    }

    /// Full screen, or out of it, at the next draw.
    pub fn toggle_fullscreen(&self, cx: &mut App) {
        self.core.update(cx, PlayerCore::ask_fullscreen);
    }

    /// Runs `f` on the core, then sends the events it queued, outside the update.
    fn run<R>(&self, cx: &mut App, f: impl FnOnce(&mut PlayerCore, &mut Context<PlayerCore>) -> R) -> R {
        let (result, events, listeners) = self.core.update(cx, |core, cx| {
            let result = f(core, cx);
            (result, std::mem::take(&mut core.events), core.listeners.clone())
        });
        emit(&listeners, events, cx);
        result
    }
}

impl PlayerApi for PlayerHandle {
    fn open(&self, source: Source, options: OpenOptions, cx: &mut App) -> Result<OpenId, OpenError> {
        self.run(cx, |core, cx| core.open(&source, options, cx))
    }

    fn reserve(&self, identity: MediaIdentity, _title: &str, cx: &mut App) -> OpenId {
        self.run(cx, |core, cx| core.reserve(identity, cx))
    }

    fn open_reserved(&self, id: OpenId, source: Source, options: OpenOptions, cx: &mut App) -> Result<(), OpenError> {
        self.run(cx, |core, cx| core.open_reserved(id, &source, options, cx))
    }

    fn fail_reserved(&self, id: OpenId, failure: PlayerFailure, cx: &mut App) -> Result<(), OpenError> {
        self.run(cx, |core, cx| core.fail_reserved(id, failure, cx))
    }

    fn replace_source(&self, id: OpenId, source: Source, cx: &mut App) -> Result<(), OpenError> {
        self.run(cx, |core, cx| core.replace_source(id, &source, cx))
    }

    fn stop(&self, cx: &mut App) {
        self.run(cx, PlayerCore::close);
    }

    fn source_gone(&self, id: OpenId, message: UserMessage, cx: &mut App) {
        self.run(cx, |core, cx| core.source_gone(id, message, cx));
    }

    fn play(&self, cx: &mut App) {
        self.run(cx, PlayerCore::play);
    }

    fn pause(&self, cx: &mut App) {
        self.run(cx, PlayerCore::pause);
    }

    fn seek(&self, to: Duration, mode: SeekMode, cx: &mut App) {
        self.run(cx, |core, cx| core.seek(to, mode, cx));
    }

    fn set_speed(&self, speed: f64, cx: &mut App) -> Result<(), PlayerError> {
        self.run(cx, |core, cx| core.set_speed(speed, cx))
    }

    fn set_rate_nudge(&self, factor: f64, cx: &mut App) {
        self.run(cx, |core, cx| core.set_rate_nudge(factor, cx));
    }

    fn set_volume(&self, volume: u8, cx: &mut App) {
        self.run(cx, |core, cx| core.set_volume(volume, cx));
    }

    fn set_muted(&self, muted: bool, cx: &mut App) {
        self.run(cx, |core, cx| core.set_muted(muted, cx));
    }

    fn select_audio(&self, id: u32, cx: &mut App) -> Result<(), PlayerError> {
        self.run(cx, |core, cx| core.select_audio(id, cx))
    }

    fn select_subtitle(&self, id: Option<u32>, cx: &mut App) -> Result<(), PlayerError> {
        self.run(cx, |core, cx| core.select_subtitle(id, cx))
    }

    fn select_secondary_subtitle(&self, id: Option<u32>, cx: &mut App) -> Result<(), PlayerError> {
        self.run(cx, |core, cx| core.select_secondary_subtitle(id, cx))
    }

    fn add_subtitle(&self, path: &Path, cx: &mut App) -> Result<u32, PlayerError> {
        self.run(cx, |core, cx| core.add_subtitle(path, cx))
    }

    fn set_aspect(&self, shape: Option<Shape>, cx: &mut App) {
        self.run(cx, |core, cx| core.set_aspect(shape, cx));
    }

    fn set_crop(&self, shape: Option<Shape>, cx: &mut App) {
        self.run(cx, |core, cx| core.set_crop(shape, cx));
    }

    fn set_fill(&self, fill: bool, cx: &mut App) {
        self.run(cx, |core, cx| core.set_fill(fill, cx));
    }

    fn skip(&self, seconds: f64, cx: &mut App) {
        self.run(cx, |core, cx| core.skip(seconds, cx));
    }

    fn go_live(&self, cx: &mut App) {
        self.run(cx, PlayerCore::go_live);
    }

    fn start_recording(&self, cx: &mut App) -> Result<(), UserMessage> {
        self.run(cx, PlayerCore::start_recording)
    }

    fn stop_recording(&self, cx: &mut App) {
        self.run(cx, PlayerCore::stop_recording);
    }

    fn state(&self, cx: &App) -> PlayerState {
        self.core.read(cx).state()
    }

    fn subscribe(&self, cx: &mut App, f: PlayerListener) -> Subscription {
        let key = self.next_listener.get();
        self.next_listener.set(key + 1);
        let listeners = self.core.read(cx).listeners.clone();
        listeners.borrow_mut().push((key, Rc::new(RefCell::new(f))));
        let weak = Rc::downgrade(&listeners);
        Subscription::new(move || {
            if let Some(listeners) = weak.upgrade() {
                listeners.borrow_mut().retain(|(k, _)| *k != key);
            }
        })
    }

    fn stream_source(&self, cx: &App) -> Option<StreamSource> {
        self.core.read(cx).stream_source()
    }

    fn set_shown(&self, shown: bool, cx: &mut App) {
        self.run(cx, |core, cx| core.set_shown(shown, cx));
    }

    /// The bar arrives with player slice 4; until then nothing hides.
    fn chrome_visible(&self, _cx: &App) -> bool {
        true
    }

    fn side_player(&self, cx: &mut App) -> Rc<dyn SidePlayer> {
        Rc::new(PlayerHandle::new(cx))
    }
}

/// A side player (backdrop trailers) is a second, separate player: never the app's, never a service, so no room or
/// other feature hears of it.
impl SidePlayer for PlayerHandle {
    fn open(&self, source: Source, options: OpenOptions, cx: &mut App) -> Result<OpenId, OpenError> {
        PlayerApi::open(self, source, options, cx)
    }
    fn play(&self, cx: &mut App) {
        PlayerApi::play(self, cx);
    }
    fn pause(&self, cx: &mut App) {
        PlayerApi::pause(self, cx);
    }
    fn seek(&self, to: Duration, mode: SeekMode, cx: &mut App) {
        PlayerApi::seek(self, to, mode, cx);
    }
    fn set_volume(&self, volume: u8, cx: &mut App) {
        PlayerApi::set_volume(self, volume, cx);
    }
    fn set_muted(&self, muted: bool, cx: &mut App) {
        PlayerApi::set_muted(self, muted, cx);
    }
    fn set_fill(&self, fill: bool, cx: &mut App) {
        PlayerApi::set_fill(self, fill, cx);
    }
    fn state(&self, cx: &App) -> PlayerState {
        PlayerApi::state(self, cx)
    }
    fn view(&self) -> AnyView {
        self.core.clone().into()
    }
}

/// The player as a built-in feature: the `dyn PlayerApi` service, its overlay over the stage, its hook commands.
#[derive(Default)]
pub struct PlayerFeature {
    handle: RefCell<Option<Rc<PlayerHandle>>>,
}

impl Feature for PlayerFeature {
    fn id(&self) -> &'static str {
        "player"
    }

    fn init(&self, ctx: &mut InitContext<'_>, cx: &mut App) -> Result<(), InitError> {
        crate::core::bind_keys(cx);
        let handle = Rc::new(PlayerHandle::new(cx));
        menus::bind(&handle, cx);
        let (settings, fixes) = ctx.settings.section::<PlayerSettings>();
        for fix in fixes {
            log::warn!("settings: {}", fix.message);
        }
        handle.set_settings(settings, cx);
        let recordings = ctx.home.root().join(crate::record::DIR);
        handle.core.update(cx, |core, cx| {
            core.set_recordings_folder(recordings, cx);
            core.refresh_devices(cx);
        });
        ctx.services
            .provide::<dyn PlayerApi>(handle.clone())
            .map_err(|e| InitError(e.to_string().into()))?;
        *self.handle.borrow_mut() = Some(handle);
        Ok(())
    }

    fn ui(&self, services: &cv_app_api::Services) -> UiContributions {
        let Some(handle) = self.handle.borrow().clone() else {
            return UiContributions::default();
        };
        *handle.link_handlers.borrow_mut() = services.all::<dyn LinkHandler>();
        let sources = services.all::<dyn cv_app_api::player::PauseScreenSource>();
        let pause_screen = !sources.is_empty();
        *handle.pause_sources.borrow_mut() = sources;
        *handle.sync.borrow_mut() = services.get::<dyn cv_app_api::player::PlaybackSync>();
        let tab_player = Rc::clone(&handle);
        let menu_player = Rc::clone(&handle);
        UiContributions {
            overlays: vec![Rc::new(move |_, cx| handle.view(cx))],
            menus: vec![Rc::new(move |cx| menus::menus(&menu_player.menu_view(cx)))],
            settings_tabs: vec![cv_app_api::SettingsTabSpec {
                title: "Playback".into(),
                order: 100,
                view: Rc::new(move |_, cx| {
                    let settings = cv_app_api::read_settings::<PlayerSettings>(cx);
                    let player = Rc::clone(&tab_player);
                    cx.new(|_| settings::PlaybackTab::new(settings, player, pause_screen))
                        .into()
                }),
            }],
            ..UiContributions::default()
        }
    }

    /// Ends what plays: its decoder threads stop and are joined (gpui-video's drop, under 2 s even mid-playback).
    fn shutdown(&self, cx: &mut App) {
        if let Some(handle) = self.handle.borrow().clone() {
            handle.core.update(cx, PlayerCore::finish_recording_now);
            handle.stop(cx);
        }
    }

    #[cfg(feature = "test-hooks")]
    fn hook_state(&self, cx: &App) -> Option<cv_app_api::serde_json::Value> {
        let handle = self.handle.borrow().clone()?;
        let mut state = hooks::state(&PlayerApi::state(&*handle, cx), &handle.ui(cx));
        state["pointer_visible"] = cx.is_cursor_visible().into();
        let core = handle.core.read(cx);
        let playlist = core.playlist();
        state["playlist"] = cv_app_api::serde_json::json!({
            "items": playlist.items().iter().map(playlist::Entry::title).collect::<Vec<_>>(),
            "current": playlist.current(),
            "random": playlist.random(),
            "repeat": format!("{:?}", playlist.repeat()).to_lowercase(),
            "shown": core.view().playlist,
        });
        let ms = |d: std::time::Duration| u64::try_from(d.as_millis()).unwrap_or(u64::MAX);
        state["chapters"] = core.chapters().iter().map(|c| ms(c.start)).collect::<Vec<_>>().into();
        state["ab"] = cv_app_api::serde_json::json!([core.ab().a().map(ms), core.ab().b().map(ms)]);
        state["bookmarks"] = core.bookmarks().iter().copied().map(ms).collect::<Vec<_>>().into();
        let (devices, device) = core.audio_devices();
        state["audio_devices"] = devices.iter().map(|(_, name)| name.clone()).collect::<Vec<_>>().into();
        state["audio_device"] = device.into();
        state["subtitle_delay_ms"] = core.subtitle_delay().into();
        state["mix_mode"] = cv_app_api::serde_json::to_value(core.settings().mix_mode).unwrap_or_default();
        let (modes, out, decoded) = core.sound_channels(cx);
        state["mix_modes"] = modes.iter().map(|m| format!("{m:?}")).collect::<Vec<_>>().into();
        state["audio_channels_out"] = out.into();
        state["audio_channels_decoded"] = decoded.into();
        state["stereo_mode"] = format!("{:?}", core.settings().stereo_mode).to_lowercase().into();
        state["subtitle_duration"] = core.settings().subtitle_duration.clone().into();
        state["secondary_subtitle_delay_ms"] = core.secondary_subtitle_delay().into();
        state["secondary_subtitle_position"] = format!("{:?}", core.settings().secondary_subtitle_position)
            .to_lowercase()
            .into();
        state["audio_delay_ms"] = core.audio_delay().into();
        state["equalizer"] = core.settings().equalizer.clone().into();
        let (tuners, values) = core.tuner_state();
        state["tuners"] = tuners.iter().map(|k| k.key()).collect::<Vec<_>>().into();
        state["equalizer_values"] = values.into();
        let a = core.adjust();
        state["adjust"] = vec![a.brightness, a.contrast, a.saturation, a.hue, a.gamma, a.sharpen].into();
        state["transform"] = format!("{:?}", a.transform).into();
        state["deinterlace"] = format!("{:?}", core.settings().deinterlace).to_lowercase().into();
        let player = core.video_player_info(cx);
        state["video_tracks"] = player.0.into();
        state["video_track"] = player.1.into();
        state["decode_software"] = player.2.into();
        state["pause_screen"] = core.pause_showing().into();
        state["subtitle_size"] = core.settings().subtitle_size.into();
        state["audio_effects"] = core.settings().audio_effects.clone().into();
        state["subtitle_font"] = core.settings().subtitle_font.clone().into();
        state["subtitle_colour"] = core.settings().subtitle_colour.clone().into();
        state["subtitle_box"] =
            (core.settings().subtitle_background == crate::settings::SubtitleBackground::Box).into();
        state["subtitle_position"] = core.settings().subtitle_position.into();
        Some(state)
    }

    #[cfg(feature = "test-hooks")]
    fn hook_command(
        &self,
        name: &str,
        args: &[String],
        cx: &mut App,
    ) -> Option<Result<cv_app_api::serde_json::Value, String>> {
        let handle = self.handle.borrow().clone()?;
        hooks::command(&handle, name, args, cx)
    }
}

#[cfg(feature = "test-hooks")]
mod hooks;
