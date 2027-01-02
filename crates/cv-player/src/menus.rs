//! The player's menus in the menu bar (`PLAN.md` §1.1, VLC's): File, Playback, Audio, Video and Subtitles, built
//! from the player's state (checks on the chosen speed, track and shape; items that can't act now greyed), with
//! VLC's shortcuts. The shell adds its own (the app menu, Edit, Window, Help) and puts the bar together.
//!
//! Items that need a feature not built yet aren't shown (VLC greys what doesn't apply now; what can't exist in this
//! build isn't listed).

use std::rc::Rc;
use std::time::Duration;

use cv_app_api::player::{PlayerApi as _, PlayerState, Shape};
use cv_player_rules::limits::SPEEDS;
use cv_player_rules::shape::{ASPECTS, CROPS};
use gpui::{Action, App, KeyBinding, Menu, MenuItem, actions};

use crate::PlayerHandle;
use crate::core::ViewFlags;
use crate::core::{AUDIO_DELAY_STEP, PlayerCore, SUBTITLE_DELAY_STEP};
use crate::extras::AbLoop;
use crate::lists::speed_text;
use crate::playlist::{Playlist, Repeat};

actions!(
    player_menu,
    [
        /// File ▸ Open File…
        OpenFile,
        /// File ▸ Open Link… (the Open dialog).
        OpenLink,
        /// File ▸ Add Subtitle File… (also Subtitles ▸).
        AddSubtitleFile,
        /// File ▸ Close, Playback ▸ Stop.
        Stop,
        /// Playback ▸ Play/Pause.
        PlayPause,
        /// Playback ▸ Record.
        Record,
        /// Playback ▸ Playback Speed ▸ Slower.
        Slower,
        /// ... Normal.
        NormalSpeed,
        /// ... Faster.
        Faster,
        /// Playback ▸ Jump Forward.
        JumpForward,
        /// Playback ▸ Jump Back.
        JumpBack,
        /// Audio ▸ Increase Volume.
        Louder,
        /// Audio ▸ Decrease Volume.
        Quieter,
        /// Audio ▸ Mute.
        Mute,
        /// Video ▸ Full Screen.
        FullScreen,
        /// File ▸ Open Folder….
        OpenFolder,
        /// Playback ▸ Previous.
        Previous,
        /// Playback ▸ Next.
        Next,
        /// Playback ▸ Random.
        Random,
        /// Playback ▸ Repeat One.
        RepeatOne,
        /// Playback ▸ Repeat All.
        RepeatAll,
        /// Playback ▸ Quit after Playback.
        QuitAfterPlayback,
        /// View ▸ Show Previous & Next Buttons.
        ShowPreviousNext,
        /// View ▸ Show Shuffle & Repeat Buttons.
        ShowShuffleRepeat,
        /// View ▸ Show Playlist, Window ▸ Playlist….
        ShowPlaylist,
        /// Playback ▸ Next Frame.
        NextFrame,
        /// Playback ▸ Previous Frame.
        PreviousFrame,
        /// Playback ▸ Jump to Time….
        JumpToTime,
        /// Playback ▸ A→B Loop.
        AbLoopPress,
        /// Playback ▸ Next Chapter.
        NextChapter,
        /// Playback ▸ Previous Chapter.
        PreviousChapter,
        /// Playback ▸ Bookmarks ▸ Add Bookmark.
        AddBookmark,
        /// Playback ▸ Bookmarks ▸ Clear Bookmarks.
        ClearBookmarks,
        /// Video ▸ Snapshot.
        Snapshot,
        /// Video ▸ Fit to Screen.
        FitToScreen,
        /// Video ▸ Float on Top.
        FloatOnTop,
        /// Audio ▸ Equalizer ▸ Equalizer…: the panel.
        ShowEqualizer,
        /// Video ▸ Adjust Image…: the panel.
        ShowAdjustImage,
        /// Window ▸ Media Information….
        MediaInformation,
        /// Window ▸ Messages…: the app's recent log lines.
        ShowMessages,
        /// Help ▸ Keyboard Shortcuts.
        KeyboardShortcuts
    ]
);

/// Playback ▸ Playback Speed ▸ a preset.
#[derive(Clone, PartialEq, Debug, Action)]
#[action(namespace = player_menu, no_json)]
pub struct SetSpeed {
    /// The speed.
    pub speed: f64,
}

/// Video ▸ Half, Normal or Double Size: the window sized to the video at this percent of its pixels.
#[derive(Clone, PartialEq, Eq, Debug, Action)]
#[action(namespace = player_menu, no_json)]
pub struct VideoSize {
    /// 50, 100 or 200.
    pub percent: u32,
}

/// Subtitles ▸ Subtitle Delay ▸ later by `by_ms` (earlier when negative; 0 resets it).
#[derive(Clone, PartialEq, Eq, Debug, Action)]
#[action(namespace = player_menu, no_json)]
pub struct SubtitleDelay {
    /// How much later, in ms; 0 is back in time.
    pub by_ms: i64,
}

/// Subtitles ▸ Secondary Subtitle Delay ▸ later by `by_ms` (earlier when negative; 0 resets it).
#[derive(Clone, PartialEq, Eq, Debug, Action)]
#[action(namespace = player_menu, no_json)]
pub struct SecondarySubtitleDelay {
    /// How much later, in ms; 0 is back in time.
    pub by_ms: i64,
}

/// Subtitles ▸ Secondary Position ▸ one.
#[derive(Clone, PartialEq, Eq, Debug, Action)]
#[action(namespace = player_menu, no_json)]
pub struct SetSecondaryPosition {
    /// Above the primary or at the top.
    pub position: crate::settings::SecondaryPosition,
}

/// Audio ▸ Audio Delay ▸ the sound later by `by_ms` (earlier when negative; 0 resets it).
#[derive(Clone, PartialEq, Eq, Debug, Action)]
#[action(namespace = player_menu, no_json)]
pub struct AudioDelay {
    /// How much later, in ms; 0 is back in time.
    pub by_ms: i64,
}

/// Subtitles ▸ Text Size ▸ one, in percent.
#[derive(Clone, PartialEq, Eq, Debug, Action)]
#[action(namespace = player_menu, no_json)]
pub struct SubtitleSize {
    /// One of `SUBTITLE_SIZES`.
    pub percent: u16,
}

/// Audio ▸ Effects ▸ one (an index into `AUDIO_EFFECTS`): on or off.
#[derive(Clone, PartialEq, Eq, Debug, Action)]
#[action(namespace = player_menu, no_json)]
pub struct ToggleAudioEffect {
    /// An index into `AUDIO_EFFECTS`.
    pub index: usize,
}

/// Subtitles ▸ Font, Colour, Background or Position ▸ one.
#[derive(Clone, PartialEq, Eq, Debug, Action)]
#[action(namespace = player_menu, no_json)]
pub struct SubtitleLook {
    /// What changes, to what.
    pub change: LookChange,
}

/// One change of how plain text subtitles look.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum LookChange {
    /// An index into `SUBTITLE_FONTS`.
    Font(usize),
    /// An index into `SUBTITLE_COLOURS`.
    Colour(usize),
    /// An outline or a box.
    Background(crate::settings::SubtitleBackground),
    /// One of `SUBTITLE_POSITIONS`.
    Position(u8),
}

/// Audio ▸ Audio Device ▸ one, by its id (`None`: System Default).
#[derive(Clone, PartialEq, Eq, Debug, Action)]
#[action(namespace = player_menu, no_json)]
pub struct SetAudioDevice {
    /// The device's id.
    pub id: Option<String>,
}

/// Playback ▸ Chapter ▸ one, by its place in the list.
#[derive(Clone, PartialEq, Eq, Debug, Action)]
#[action(namespace = player_menu, no_json)]
pub struct GoToChapter {
    /// Its place in the chapter list.
    pub index: usize,
}

/// Playback ▸ Bookmarks ▸ one, by its place in the list.
#[derive(Clone, PartialEq, Eq, Debug, Action)]
#[action(namespace = player_menu, no_json)]
pub struct GoToBookmark {
    /// Its place in the list, earliest first.
    pub index: usize,
}

/// Audio ▸ Equalizer ▸ a preset by name, or Off (`None`).
#[derive(Clone, PartialEq, Eq, Debug, Action)]
#[action(namespace = player_menu, no_json)]
pub struct SetEqualizer {
    /// The preset's name.
    pub preset: Option<String>,
}

/// Video ▸ Video Track ▸ one, by its stream index.
#[derive(Clone, PartialEq, Eq, Debug, Action)]
#[action(namespace = player_menu, no_json)]
pub struct SelectVideo {
    /// The stream's index in the container.
    pub index: usize,
}

/// Video ▸ Deinterlace ▸ one.
#[derive(Clone, PartialEq, Eq, Debug, Action)]
#[action(namespace = player_menu, no_json)]
pub struct SetDeinterlace {
    /// Off, Auto or On.
    pub mode: crate::settings::DeinterlaceMode,
}

/// Video ▸ Transform ▸ one (an index into `TRANSFORMS`).
#[derive(Clone, PartialEq, Eq, Debug, Action)]
#[action(namespace = player_menu, no_json)]
pub struct SetTransform {
    /// An index into `TRANSFORMS`.
    pub index: usize,
}

/// VLC's Transform choices, as Video ▸ Transform lists them.
pub const TRANSFORMS: [(gpui_video::PictureTransform, &str); 8] = [
    (gpui_video::PictureTransform::None, "Off"),
    (gpui_video::PictureTransform::Rotate90, "Rotate 90° Clockwise"),
    (gpui_video::PictureTransform::Rotate180, "Rotate 180°"),
    (gpui_video::PictureTransform::Rotate270, "Rotate 90° Anticlockwise"),
    (gpui_video::PictureTransform::FlipHorizontal, "Flip Horizontally"),
    (gpui_video::PictureTransform::FlipVertical, "Flip Vertically"),
    (gpui_video::PictureTransform::Transpose, "Transpose"),
    (gpui_video::PictureTransform::AntiTranspose, "Anti-transpose"),
];

/// Audio ▸ Audio Track ▸ one.
#[derive(Clone, PartialEq, Eq, Debug, Action)]
#[action(namespace = player_menu, no_json)]
pub struct SelectAudio {
    /// The track's id.
    pub id: u32,
}

/// Subtitles ▸ Subtitle Track ▸ one, or Off.
#[derive(Clone, PartialEq, Eq, Debug, Action)]
#[action(namespace = player_menu, no_json)]
pub struct SelectSubtitle {
    /// The track's id; `None` is Off.
    pub id: Option<u32>,
}

/// Audio ▸ Stereo Mode ▸ one.
#[derive(Clone, PartialEq, Eq, Debug, Action)]
#[action(namespace = player_menu, no_json)]
pub struct SetStereoMode {
    /// Which channel each speaker plays.
    pub mode: crate::settings::StereoMode,
}

/// Audio ▸ Mix Mode ▸ one.
#[derive(Clone, PartialEq, Eq, Debug, Action)]
#[action(namespace = player_menu, no_json)]
pub struct SetMixMode {
    /// How the sound's channels reach the device.
    pub mode: crate::settings::MixMode,
}

/// Subtitles ▸ Subtitle Duration ▸ one.
#[derive(Clone, PartialEq, Eq, Debug, Action)]
#[action(namespace = player_menu, no_json)]
pub struct SetSubtitleDuration {
    /// An index into `SUBTITLE_DURATIONS`.
    pub index: usize,
}

/// Subtitles ▸ Secondary Subtitle Track ▸ one, or Off.
#[derive(Clone, PartialEq, Eq, Debug, Action)]
#[action(namespace = player_menu, no_json)]
pub struct SelectSecondarySubtitle {
    /// The track's id; `None` is Off.
    pub id: Option<u32>,
}

/// Video ▸ Aspect Ratio ▸ one (`""` is Default).
#[derive(Clone, PartialEq, Eq, Debug, Action)]
#[action(namespace = player_menu, no_json)]
pub struct SetAspect {
    /// As the list names it.
    pub name: &'static str,
}

/// Video ▸ Crop ▸ one (`""` is Default).
#[derive(Clone, PartialEq, Eq, Debug, Action)]
#[action(namespace = player_menu, no_json)]
pub struct SetCrop {
    /// As the list names it.
    pub name: &'static str,
}

/// What the menus show, compared to rebuild them only when it changes (not at every position tick).
#[derive(Debug, Clone, PartialEq)]
#[allow(clippy::struct_excessive_bools, reason = "independent facts the menus show")]
pub struct MenuView {
    open: bool,
    paused: bool,
    muted: bool,
    live: bool,
    recording: bool,
    speed: f64,
    audio: Vec<(u32, String, bool)>,
    subtitles: Vec<(u32, String, bool)>,
    secondary_subtitle: Option<u32>,
    secondary_position: crate::settings::SecondaryPosition,
    subtitle_duration: String,
    stereo_mode: crate::settings::StereoMode,
    mix_mode: crate::settings::MixMode,
    /// The mix modes the device can use (empty before the sound starts: Original, Stereo, Binaural then).
    mix_modes: Vec<gpui_video::MixMode>,
    /// More than two channels reach the device: stereo modes don't apply.
    surround_out: bool,
    aspect: Option<Shape>,
    crop: Option<Shape>,
    queued: usize,
    random: bool,
    repeat: Repeat,
    quit_after: bool,
    view: ViewFlags,
    chapters: Vec<String>,
    chapter: Option<usize>,
    ab: (bool, bool),
    sized: bool,
    devices: Vec<(String, String)>,
    device: Option<String>,
    subtitle_size: u16,
    subtitle_style: gpui_video::SubtitleStyle,
    audio_effects: Vec<String>,
    bookmarks: Vec<String>,
    equalizer: Option<String>,
    float_on_top: bool,
    video_tracks: Vec<(usize, String)>,
    video_track: Option<usize>,
    /// The source's programs (a recording of several channels): each one's number and video stream.
    programs: Vec<(usize, usize)>,
    deinterlace: crate::settings::DeinterlaceMode,
    transform: gpui_video::PictureTransform,
}

impl MenuView {
    /// What the menus show for the player in `state`.
    #[must_use]
    pub fn of(state: &PlayerState, playlist: &Playlist, view: ViewFlags) -> Self {
        let tracks = |list: &[cv_app_api::player::Track]| {
            list.iter()
                .map(|t| (t.id, t.label.clone(), t.selected))
                .collect::<Vec<_>>()
        };
        Self {
            open: state.open.is_some() && state.error.is_none(),
            paused: state.paused,
            muted: state.muted,
            live: state.live.is_some(),
            recording: state.recording.is_some(),
            speed: state.speed,
            audio: tracks(&state.audio_tracks),
            subtitles: tracks(&state.subtitle_tracks),
            secondary_subtitle: state.secondary_subtitle,
            secondary_position: crate::settings::SecondaryPosition::Above,
            subtitle_duration: "normal".to_owned(),
            stereo_mode: crate::settings::StereoMode::Stereo,
            mix_mode: crate::settings::MixMode::Stereo,
            mix_modes: Vec::new(),
            surround_out: false,
            aspect: state.aspect,
            crop: state.crop,
            queued: playlist.items().len(),
            random: playlist.random(),
            repeat: playlist.repeat(),
            quit_after: playlist.quit_after(),
            view,
            chapters: Vec::new(),
            chapter: None,
            ab: (false, false),
            sized: state.video_size.is_some() && state.error.is_none(),
            devices: Vec::new(),
            device: None,
            subtitle_size: 100,
            subtitle_style: gpui_video::SubtitleStyle::default(),
            audio_effects: Vec::new(),
            bookmarks: Vec::new(),
            equalizer: None,
            float_on_top: false,
            video_tracks: Vec::new(),
            video_track: None,
            programs: Vec::new(),
            deinterlace: crate::settings::DeinterlaceMode::Auto,
            transform: gpui_video::PictureTransform::None,
        }
    }

    /// With the audio output devices (id, name) and the one chosen.
    #[must_use]
    pub fn with_devices(mut self, devices: &[(String, String)], chosen: Option<&str>) -> Self {
        self.devices = devices.to_vec();
        self.device = chosen.map(str::to_owned);
        self
    }

    /// With the subtitle size chosen (percent).
    #[must_use]
    pub fn with_subtitle_size(mut self, percent: u16) -> Self {
        self.subtitle_size = percent;
        self
    }

    /// With the audio effects on (their names).
    #[must_use]
    pub fn with_audio_effects(mut self, on: &[String]) -> Self {
        self.audio_effects = on.to_vec();
        self
    }

    /// With how plain text subtitles look.
    #[must_use]
    pub fn with_subtitle_style(mut self, style: gpui_video::SubtitleStyle) -> Self {
        self.subtitle_style = style;
        self
    }

    /// With the stereo mode.
    #[must_use]
    pub fn with_stereo_mode(mut self, mode: crate::settings::StereoMode) -> Self {
        self.stereo_mode = mode;
        self
    }

    /// With the mix mode chosen, and the sound's channels now (the modes the device can use, the channels reaching
    /// it, and those decoded).
    #[must_use]
    pub fn with_mix(
        mut self,
        mode: crate::settings::MixMode,
        (modes, out, _): (Vec<gpui_video::MixMode>, Option<u32>, Option<u16>),
    ) -> Self {
        self.mix_mode = mode;
        self.mix_modes = modes;
        self.surround_out = out.is_some_and(|n| n > 2);
        self
    }

    /// With how long text subtitles stay (the setting's key).
    #[must_use]
    pub fn with_subtitle_duration(mut self, key: &str) -> Self {
        key.clone_into(&mut self.subtitle_duration);
        self
    }

    /// With where a secondary subtitle track shows.
    #[must_use]
    pub fn with_secondary_position(mut self, position: crate::settings::SecondaryPosition) -> Self {
        self.secondary_position = position;
        self
    }

    /// With the open's chapters (the one playing at `position` checked) and its A→B loop.
    #[must_use]
    pub fn with_extras(mut self, chapters: &[gpui_video::Chapter], position: Duration, ab: AbLoop) -> Self {
        self.chapters = (1..)
            .zip(chapters)
            .map(|(n, c)| {
                c.title
                    .clone()
                    .filter(|t| !t.trim().is_empty())
                    .unwrap_or_else(|| format!("Chapter {n}"))
            })
            .collect();
        let starts: Vec<Duration> = chapters.iter().map(|c| c.start).collect();
        self.chapter = crate::extras::chapter_at(&starts, position);
        self.ab = (ab.a().is_some(), ab.b().is_some());
        self
    }
}

impl MenuView {
    /// With the video streams (their names), the one playing, and the deinterlacing chosen.
    #[must_use]
    pub fn with_video(
        mut self,
        tracks: Vec<gpui_video::VideoTrack>,
        playing: Option<usize>,
        deinterlace: crate::settings::DeinterlaceMode,
    ) -> Self {
        self.video_tracks = (1..)
            .zip(tracks)
            .map(|(n, t)| {
                let name = t
                    .title
                    .clone()
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or_else(|| format!("Track {n}"));
                (t.index, format!("{name} · {} × {} · {}", t.width, t.height, t.codec))
            })
            .collect();
        self.video_track = playing;
        self.deinterlace = deinterlace;
        self
    }

    /// With the picture's turn or flip.
    #[must_use]
    pub fn with_transform(mut self, transform: gpui_video::PictureTransform) -> Self {
        self.transform = transform;
        self
    }

    /// With the source's programs (those with a video: one plays by opening again on it, its sound with it).
    #[must_use]
    pub fn with_programs(mut self, programs: &[gpui_video::Program]) -> Self {
        self.programs = programs.iter().filter_map(|p| Some((p.number, p.video?))).collect();
        self
    }

    /// With Float on Top on or off.
    #[must_use]
    pub fn with_float_on_top(mut self, on: bool) -> Self {
        self.float_on_top = on;
        self
    }

    /// With the equalizer preset chosen (`None`: off).
    #[must_use]
    pub fn with_equalizer(mut self, preset: Option<&str>) -> Self {
        self.equalizer = preset.map(str::to_owned);
        self
    }

    /// With this open's bookmarks.
    #[must_use]
    pub fn with_bookmarks(mut self, bookmarks: &[Duration]) -> Self {
        self.bookmarks = (1..)
            .zip(bookmarks)
            .map(|(n, at)| format!("Bookmark {n}  {}", cv_player_rules::format_time(at.as_secs_f64())))
            .collect();
        self
    }
}

fn same_shape(a: Option<Shape>, b: Option<Shape>) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some(a), Some(b)) => (a.ratio() - b.ratio()).abs() < 1e-4,
        _ => false,
    }
}

fn shape_menu(
    title: &'static str,
    names: &[&'static str],
    current: Option<Shape>,
    open: bool,
    pick: fn(&'static str) -> Box<dyn Action>,
) -> MenuItem {
    MenuItem::submenu(Menu::new(title).items(names.iter().map(|&name| {
        let shape = Shape::parse(name).ok().flatten();
        let mut item = MenuItem::Action {
            name: if name.is_empty() { "Default".into() } else { name.into() },
            action: pick(name),
            os_action: None,
            checked: false,
            disabled: false,
        };
        item = item.checked(same_shape(shape, current)).disabled(!open);
        item
    })))
}

/// Audio ▸ Audio Device ▸ System Default and each device, the chosen one checked (System Default when the chosen
/// one isn't plugged in, as that's what plays).
fn device_menu(view: &MenuView) -> MenuItem {
    let chosen = view
        .device
        .as_deref()
        .filter(|id| view.devices.iter().any(|(d, _)| d == id));
    MenuItem::submenu(
        Menu::new("Audio Device").items(
            [MenuItem::action("System Default", SetAudioDevice { id: None }).checked(chosen.is_none())]
                .into_iter()
                .chain(view.devices.iter().map(|(id, name)| {
                    MenuItem::action(name.clone(), SetAudioDevice { id: Some(id.clone()) })
                        .checked(chosen == Some(id.as_str()))
                })),
        ),
    )
}

/// Audio ▸ Stereo Mode, only for stereo out: on 5.1 or 7.1 there's no left and right pair to pick from.
fn stereo_menu(view: &MenuView) -> MenuItem {
    MenuItem::submenu(
        Menu::new("Stereo Mode").items(crate::settings::STEREO_MODES.iter().map(|&(mode, name)| {
            MenuItem::action(name, SetStereoMode { mode })
                .checked(view.stereo_mode == mode)
                .disabled(view.surround_out)
        })),
    )
}

/// Audio ▸ Mix Mode: what the device can use (5.1 and 7.1 only when it takes that many channels); a mode kept in the
/// settings that this device can't use shows greyed (it plays as stereo).
fn mix_menu(view: &MenuView) -> MenuItem {
    let offered = |mode: crate::settings::MixMode| {
        let player = mode.for_player();
        if view.mix_modes.is_empty() {
            matches!(
                player,
                gpui_video::MixMode::Original | gpui_video::MixMode::Stereo | gpui_video::MixMode::Binaural
            )
        } else {
            view.mix_modes.contains(&player)
        }
    };
    MenuItem::submenu(
        Menu::new("Mix Mode").items(
            crate::settings::MIX_MODES
                .iter()
                .filter(|(mode, _)| offered(*mode) || view.mix_mode == *mode)
                .map(|&(mode, name)| {
                    MenuItem::action(name, SetMixMode { mode })
                        .checked(view.mix_mode == mode)
                        .disabled(!offered(mode))
                }),
        ),
    )
}

/// Audio ▸ Equalizer: Off or one of VLC's presets, the one chosen checked.
fn equalizer_menu(view: &MenuView) -> MenuItem {
    let custom = crate::settings::CUSTOM_EQUALIZER;
    let head = [
        MenuItem::action("Equalizer…", ShowEqualizer),
        MenuItem::separator(),
        MenuItem::action("Off", SetEqualizer { preset: None }).checked(view.equalizer.is_none()),
        MenuItem::action(
            custom,
            SetEqualizer {
                preset: Some(custom.to_owned()),
            },
        )
        .checked(view.equalizer.as_deref() == Some(custom)),
        MenuItem::separator(),
    ];
    MenuItem::submenu(
        Menu::new("Equalizer").items(head.into_iter().chain(gpui_video::EQ_PRESETS.iter().map(|(name, _)| {
            MenuItem::action(
                *name,
                SetEqualizer {
                    preset: Some((*name).to_owned()),
                },
            )
            .checked(view.equalizer.as_deref() == Some(*name))
        }))),
    )
}

/// Video ▸ Video Track: the streams, the one playing checked (greyed with one or none).
fn video_track_menu(view: &MenuView) -> MenuItem {
    if view.video_tracks.len() < 2 {
        return MenuItem::action("Video Track", SelectVideo { index: 0 }).disabled(true);
    }
    MenuItem::submenu(
        Menu::new("Video Track").items(view.video_tracks.iter().map(|(index, name)| {
            MenuItem::action(name.clone(), SelectVideo { index: *index }).checked(view.video_track == Some(*index))
        })),
    )
}

/// Playback ▸ Program (VLC's): a recording's channels, the one playing checked; greyed with one or none.
fn program_menu(view: &MenuView) -> MenuItem {
    if view.programs.len() < 2 {
        return MenuItem::action("Program", SelectVideo { index: 0 }).disabled(true);
    }
    MenuItem::submenu(Menu::new("Program").items(view.programs.iter().map(|(number, video)| {
        MenuItem::action(format!("Program {number}"), SelectVideo { index: *video })
            .checked(view.video_track == Some(*video))
    })))
}

/// Video ▸ Deinterlace: VLC's Off, Automatic and On.
fn deinterlace_menu(view: &MenuView) -> MenuItem {
    use crate::settings::DeinterlaceMode;
    MenuItem::submenu(
        Menu::new("Deinterlace").items(
            [
                (DeinterlaceMode::Off, "Off"),
                (DeinterlaceMode::Auto, "Automatic"),
                (DeinterlaceMode::On, "On"),
            ]
            .map(|(mode, name)| MenuItem::action(name, SetDeinterlace { mode }).checked(view.deinterlace == mode)),
        ),
    )
}

/// Video ▸ Transform: VLC's turns and flips, the one chosen checked.
fn transform_menu(view: &MenuView) -> MenuItem {
    MenuItem::submenu(
        Menu::new("Transform").items(TRANSFORMS.iter().enumerate().map(|(index, (transform, name))| {
            MenuItem::action(*name, SetTransform { index }).checked(view.transform == *transform)
        })),
    )
}

/// Audio ▸ Audio Delay: the sound earlier or later in VLC's steps, or back in time.
fn audio_delay_menu(open: bool) -> MenuItem {
    MenuItem::submenu(
        Menu::new("Audio Delay").items([
            MenuItem::action(
                "Earlier",
                AudioDelay {
                    by_ms: -AUDIO_DELAY_STEP,
                },
            )
            .disabled(!open),
            MenuItem::action(
                "Later",
                AudioDelay {
                    by_ms: AUDIO_DELAY_STEP,
                },
            )
            .disabled(!open),
            MenuItem::action("Reset", AudioDelay { by_ms: 0 }).disabled(!open),
        ]),
    )
}

/// What A→B Loop's next press does.
fn ab_label((a, b): (bool, bool)) -> &'static str {
    match (a, b) {
        (false, _) => "A→B Loop: Set A",
        (true, false) => "A→B Loop: Set B",
        (true, true) => "A→B Loop: Clear",
    }
}

/// Playback ▸ Bookmarks: add one where playback is, go to one, or clear them.
fn bookmarks_menu(view: &MenuView) -> MenuItem {
    let mut items = vec![MenuItem::action("Add Bookmark", AddBookmark).disabled(!view.open || view.live)];
    if !view.bookmarks.is_empty() {
        items.push(MenuItem::separator());
        items.extend(
            view.bookmarks
                .iter()
                .enumerate()
                .map(|(index, name)| MenuItem::action(name.clone(), GoToBookmark { index })),
        );
        items.push(MenuItem::separator());
        items.push(MenuItem::action("Clear Bookmarks", ClearBookmarks));
    }
    MenuItem::submenu(Menu::new("Bookmarks").items(items))
}

/// Playback ▸ Chapter ▸ the chapters, the one playing checked (greyed when there are none).
fn chapter_menu(view: &MenuView) -> MenuItem {
    if view.chapters.is_empty() {
        return MenuItem::action("Chapter", NextChapter).disabled(true);
    }
    MenuItem::submenu(
        Menu::new("Chapter").items(view.chapters.iter().enumerate().map(|(index, title)| {
            MenuItem::action(title.clone(), GoToChapter { index }).checked(view.chapter == Some(index))
        })),
    )
}

/// Video: the window's sizes, full screen, snapshot and the picture's shape.
fn video_menu(view: &MenuView) -> Menu {
    let open = view.open;
    Menu::new("Video").items([
        MenuItem::action("Half Size", VideoSize { percent: 50 }).disabled(!view.sized),
        MenuItem::action("Normal Size", VideoSize { percent: 100 }).disabled(!view.sized),
        MenuItem::action("Double Size", VideoSize { percent: 200 }).disabled(!view.sized),
        MenuItem::action("Fit to Screen", FitToScreen).disabled(!view.sized),
        MenuItem::action("Full Screen", FullScreen).disabled(!open),
        // Only where the platform can keep a window on top (macOS for now).
        #[cfg(target_os = "macos")]
        MenuItem::action("Float on Top", FloatOnTop).checked(view.float_on_top),
        MenuItem::separator(),
        MenuItem::action("Snapshot", Snapshot).disabled(!view.sized),
        MenuItem::separator(),
        video_track_menu(view),
        deinterlace_menu(view),
        MenuItem::action("Adjust Image…", ShowAdjustImage),
        transform_menu(view),
        MenuItem::separator(),
        shape_menu("Aspect Ratio", &ASPECTS, view.aspect, open, |name| {
            Box::new(SetAspect { name })
        }),
        shape_menu("Crop", &CROPS, view.crop, open, |name| Box::new(SetCrop { name })),
    ])
}

/// Subtitles: add a file, the tracks, and the delay.
/// Subtitles ▸ Font, Colour, Background or Position (`which`): how plain text subtitles look, the current one
/// checked.
fn look_menu(view: &MenuView, which: &'static str) -> MenuItem {
    use crate::settings::{SUBTITLE_COLOURS, SUBTITLE_FONTS, SUBTITLE_POSITIONS};
    let style = &view.subtitle_style;
    let item = |name: &'static str, change: LookChange, checked: bool| {
        MenuItem::action(name, SubtitleLook { change }).checked(checked)
    };
    let items: Vec<MenuItem> = match which {
        "Font" => SUBTITLE_FONTS
            .iter()
            .enumerate()
            .map(|(i, (font, name))| item(name, LookChange::Font(i), style.font == *font))
            .collect(),
        "Colour" => SUBTITLE_COLOURS
            .iter()
            .enumerate()
            .map(|(i, (_, rgb, name))| item(name, LookChange::Colour(i), style.colour == *rgb))
            .collect(),
        "Background" => vec![
            item(
                "Outline",
                LookChange::Background(crate::settings::SubtitleBackground::Outline),
                !style.boxed,
            ),
            item(
                "Box",
                LookChange::Background(crate::settings::SubtitleBackground::Box),
                style.boxed,
            ),
        ],
        _ => SUBTITLE_POSITIONS
            .iter()
            .map(|(raise, name)| item(name, LookChange::Position(*raise), style.raise == *raise))
            .collect(),
    };
    MenuItem::submenu(Menu::new(which).items(items))
}

/// Subtitles ▸ Subtitle Duration: Normal, then VLC's three modes, each group after a separator.
fn subtitle_duration_menu(view: &MenuView) -> MenuItem {
    let mut items = Vec::new();
    for (index, (key, name, _)) in crate::settings::SUBTITLE_DURATIONS.iter().enumerate() {
        if matches!(*key, "plus:500" | "times:1.5" | "text:1.5") {
            items.push(MenuItem::separator());
        }
        items.push(MenuItem::action(*name, SetSubtitleDuration { index }).checked(view.subtitle_duration == *key));
    }
    MenuItem::submenu(Menu::new("Subtitle Duration").items(items))
}

fn subtitles_menu(view: &MenuView) -> Menu {
    let open = view.open;
    let subtitle_tracks = MenuItem::submenu(
        Menu::new("Subtitle Track").items(
            std::iter::once(
                MenuItem::action("Off", SelectSubtitle { id: None })
                    .checked(!view.subtitles.iter().any(|(_, _, s)| *s))
                    .disabled(!open),
            )
            .chain(view.subtitles.iter().map(|(id, label, selected)| {
                MenuItem::action(label.clone(), SelectSubtitle { id: Some(*id) }).checked(*selected)
            })),
        ),
    );
    // The primary's own track can't be the secondary too: greyed.
    let secondary_tracks = MenuItem::submenu(
        Menu::new("Secondary Subtitle Track").items(
            std::iter::once(
                MenuItem::action("Off", SelectSecondarySubtitle { id: None })
                    .checked(view.secondary_subtitle.is_none())
                    .disabled(!open),
            )
            .chain(view.subtitles.iter().map(|(id, label, selected)| {
                MenuItem::action(label.clone(), SelectSecondarySubtitle { id: Some(*id) })
                    .checked(view.secondary_subtitle == Some(*id))
                    .disabled(!open || *selected)
            })),
        ),
    );
    let secondary_position = MenuItem::submenu(
        Menu::new("Secondary Position").items(
            [
                (crate::settings::SecondaryPosition::Above, "Above the Primary"),
                (crate::settings::SecondaryPosition::Top, "Top"),
            ]
            .map(|(position, name)| {
                MenuItem::action(name, SetSecondaryPosition { position }).checked(view.secondary_position == position)
            }),
        ),
    );
    Menu::new("Subtitles").items([
        MenuItem::action("Add Subtitle File…", AddSubtitleFile).disabled(!open),
        subtitle_tracks,
        secondary_tracks,
        MenuItem::submenu(Menu::new("Text Size").items(crate::settings::SUBTITLE_SIZES.iter().map(
            |(percent, name)| {
                MenuItem::action(*name, SubtitleSize { percent: *percent }).checked(view.subtitle_size == *percent)
            },
        ))),
        look_menu(view, "Font"),
        look_menu(view, "Colour"),
        look_menu(view, "Background"),
        look_menu(view, "Position"),
        subtitle_duration_menu(view),
        MenuItem::submenu(
            Menu::new("Subtitle Delay").items([
                MenuItem::action(
                    "Earlier (G)",
                    SubtitleDelay {
                        by_ms: -SUBTITLE_DELAY_STEP,
                    },
                )
                .disabled(!open),
                MenuItem::action(
                    "Later (H)",
                    SubtitleDelay {
                        by_ms: SUBTITLE_DELAY_STEP,
                    },
                )
                .disabled(!open),
                MenuItem::action("Reset", SubtitleDelay { by_ms: 0 }).disabled(!open),
            ]),
        ),
        // No keys: G and H stay the primary's, as VLC's.
        MenuItem::submenu(
            Menu::new("Secondary Subtitle Delay").items([
                MenuItem::action(
                    "Earlier",
                    SecondarySubtitleDelay {
                        by_ms: -SUBTITLE_DELAY_STEP,
                    },
                )
                .disabled(!open || view.secondary_subtitle.is_none()),
                MenuItem::action(
                    "Later",
                    SecondarySubtitleDelay {
                        by_ms: SUBTITLE_DELAY_STEP,
                    },
                )
                .disabled(!open || view.secondary_subtitle.is_none()),
                MenuItem::action("Reset", SecondarySubtitleDelay { by_ms: 0 }).disabled(!open),
            ]),
        ),
        secondary_position,
    ])
}

/// The player's menus for the menu bar.
#[must_use]
pub fn menus(view: &MenuView) -> Vec<Menu> {
    let open = view.open;
    let speed = MenuItem::submenu(
        Menu::new("Playback Speed").items(
            [
                MenuItem::action("Slower", Slower).disabled(!open || view.live),
                MenuItem::action("Normal", NormalSpeed).disabled(!open || view.live),
                MenuItem::action("Faster", Faster).disabled(!open || view.live),
                MenuItem::separator(),
            ]
            .into_iter()
            .chain(SPEEDS.iter().map(|&s| {
                MenuItem::action(speed_text(s), SetSpeed { speed: s })
                    .checked((s - view.speed).abs() < 1e-9)
                    .disabled(!open || view.live)
            })),
        ),
    );
    let audio_tracks = MenuItem::submenu(
        Menu::new("Audio Track")
            .items(view.audio.iter().map(|(id, label, selected)| {
                MenuItem::action(label.clone(), SelectAudio { id: *id }).checked(*selected)
            }))
            .disabled(view.audio.is_empty()),
    );
    vec![
        Menu::new("File").items([
            MenuItem::action("Open File…", OpenFile),
            MenuItem::action("Open Folder…", OpenFolder),
            MenuItem::action("Open Link…", OpenLink),
            MenuItem::separator(),
            MenuItem::action("Add Subtitle File…", AddSubtitleFile).disabled(!open),
            MenuItem::action(if view.recording { "Stop Recording" } else { "Record" }, Record).disabled(!open),
            MenuItem::separator(),
            MenuItem::action("Close", Stop).disabled(!open),
        ]),
        Menu::new("Playback").items([
            MenuItem::action(if view.paused { "Play" } else { "Pause" }, PlayPause).disabled(!open),
            MenuItem::action("Stop", Stop).disabled(!open),
            MenuItem::action(if view.recording { "Stop Recording" } else { "Record" }, Record).disabled(!open),
            MenuItem::separator(),
            speed,
            MenuItem::separator(),
            MenuItem::action("Jump Forward", JumpForward).disabled(!open),
            MenuItem::action("Jump Back", JumpBack).disabled(!open),
            MenuItem::action("Jump to Time…", JumpToTime).disabled(!open || view.live),
            MenuItem::action("Next Frame", NextFrame).disabled(!open || view.live),
            MenuItem::action("Previous Frame", PreviousFrame).disabled(!open || view.live),
            MenuItem::action(ab_label(view.ab), AbLoopPress)
                .checked(view.ab.0)
                .disabled(!open || view.live),
            MenuItem::separator(),
            program_menu(view),
            chapter_menu(view),
            MenuItem::action("Previous Chapter", PreviousChapter).disabled(view.chapters.is_empty()),
            MenuItem::action("Next Chapter", NextChapter).disabled(view.chapters.is_empty()),
            bookmarks_menu(view),
            MenuItem::separator(),
            MenuItem::action("Previous", Previous).disabled(view.queued == 0),
            MenuItem::action("Next", Next).disabled(view.queued == 0),
            MenuItem::action("Random", Random).checked(view.random),
            MenuItem::action("Repeat One", RepeatOne).checked(view.repeat == Repeat::One),
            MenuItem::action("Repeat All", RepeatAll).checked(view.repeat == Repeat::All),
            MenuItem::action("Quit after Playback", QuitAfterPlayback).checked(view.quit_after),
        ]),
        Menu::new("View").items([
            MenuItem::action("Show Previous & Next Buttons", ShowPreviousNext).checked(view.view.previous_next),
            MenuItem::action("Show Shuffle & Repeat Buttons", ShowShuffleRepeat).checked(view.view.shuffle_repeat),
            MenuItem::action("Show Playlist", ShowPlaylist).checked(view.view.playlist),
        ]),
        Menu::new("Window").items([
            MenuItem::action("Media Information…", MediaInformation).disabled(!open),
            MenuItem::action("Messages…", ShowMessages),
            MenuItem::action("Playlist…", ShowPlaylist).checked(view.view.playlist),
        ]),
        Menu::new("Help").items([MenuItem::action("Keyboard Shortcuts", KeyboardShortcuts)]),
        Menu::new("Audio").items([
            MenuItem::action("Increase Volume", Louder),
            MenuItem::action("Decrease Volume", Quieter),
            MenuItem::action("Mute", Mute).checked(view.muted),
            MenuItem::separator(),
            audio_tracks,
            device_menu(view),
            stereo_menu(view),
            mix_menu(view),
            audio_delay_menu(open),
            equalizer_menu(view),
            MenuItem::submenu(
                Menu::new("Effects").items(crate::settings::AUDIO_EFFECTS.iter().enumerate().map(
                    |(index, (key, name))| {
                        MenuItem::action(*name, ToggleAudioEffect { index })
                            .checked(view.audio_effects.iter().any(|e| e == key))
                    },
                )),
            ),
        ]),
        video_menu(view),
        subtitles_menu(view),
    ]
}

/// The menus' shortcuts: VLC's, where they don't clash with the C++ app's keys.
fn bind_keys(cx: &mut App) {
    // Cmd on macOS, Ctrl elsewhere.
    macro_rules! keys {
        ($m:literal, $alt_m:literal) => {
            [
                KeyBinding::new(concat!($m, "-o"), OpenFile, None),
                KeyBinding::new(concat!($m, "-n"), OpenLink, None),
                KeyBinding::new(concat!($m, "-w"), Stop, None),
                KeyBinding::new(concat!($m, "-."), Stop, None),
                KeyBinding::new(concat!($m, "-p"), PlayPause, None),
                KeyBinding::new(concat!($alt_m, "-r"), Record, None),
                KeyBinding::new(concat!($m, "-up"), Louder, None),
                KeyBinding::new(concat!($m, "-down"), Quieter, None),
                KeyBinding::new(concat!($alt_m, "-down"), Mute, None),
                KeyBinding::new(concat!($m, "-f"), FullScreen, None),
                KeyBinding::new(concat!($m, "--"), Slower, None),
                KeyBinding::new(concat!($m, "-="), NormalSpeed, None),
                KeyBinding::new(concat!($m, "-+"), Faster, None),
                KeyBinding::new(concat!($m, "-j"), JumpToTime, None),
                KeyBinding::new(concat!($m, "-b"), AddBookmark, None),
                KeyBinding::new(concat!($m, "-i"), MediaInformation, None),
                KeyBinding::new(concat!($alt_m, "-s"), Snapshot, None),
                KeyBinding::new(concat!($m, "-0"), VideoSize { percent: 50 }, None),
                KeyBinding::new(concat!($m, "-1"), VideoSize { percent: 100 }, None),
                KeyBinding::new(concat!($m, "-2"), VideoSize { percent: 200 }, None),
                KeyBinding::new(concat!($m, "-3"), FitToScreen, None),
                KeyBinding::new(concat!("shift-", $m, "-o"), OpenFolder, None),
                KeyBinding::new(concat!($m, "-left"), Previous, None),
                KeyBinding::new(concat!($m, "-right"), Next, None),
                KeyBinding::new(concat!($m, "-z"), Random, None),
                KeyBinding::new(concat!($m, "-l"), RepeatAll, None),
                KeyBinding::new(concat!($alt_m, "-p"), ShowPlaylist, None),
            ]
        };
    }
    #[cfg(target_os = "macos")]
    cx.bind_keys(keys!("cmd", "alt-cmd"));
    #[cfg(not(target_os = "macos"))]
    cx.bind_keys(keys!("ctrl", "alt-ctrl"));
}

/// The menus' shortcuts (VLC's, Cmd on macOS and Ctrl elsewhere, where they don't clash with the C++ app's keys)
/// and what their actions do, app-wide.
pub fn bind(handle: &Rc<PlayerHandle>, cx: &mut App) {
    bind_keys(cx);
    macro_rules! on {
        ($action:ty, |$h:ident, $a:ident, $cx:ident| $body:expr) => {{
            let $h = Rc::clone(handle);
            cx.on_action(move |$a: &$action, $cx: &mut App| {
                let _ = $a;
                $body;
            });
        }};
    }
    on!(OpenFile, |h, a, cx| h.menu_open_file(cx));
    on!(OpenLink, |h, a, cx| h.show_open_dialog(cx));
    on!(AddSubtitleFile, |h, a, cx| h.menu_subtitle_file(cx));
    on!(Stop, |h, a, cx| h.stop(cx));
    on!(PlayPause, |h, a, cx| h.with_core(cx, PlayerCore::user_play_pause));
    on!(Record, |h, a, cx| h.menu_record(cx));
    on!(Slower, |h, a, cx| h.step_speed(-1, cx));
    on!(NormalSpeed, |h, a, cx| h.with_core(cx, |core, cx| {
        // In range: 1 is.
        let _ = core.user_speed(1.0, cx);
    }));
    on!(Faster, |h, a, cx| h.step_speed(1, cx));
    on!(JumpForward, |h, a, cx| h.skip(cv_player_rules::limits::SKIP, cx));
    on!(JumpBack, |h, a, cx| h.skip(-cv_player_rules::limits::SKIP, cx));
    on!(Louder, |h, a, cx| {
        let v = h.state(cx).volume;
        h.set_volume(v.saturating_add(cv_player_rules::limits::VOLUME_STEP), cx);
    });
    on!(Quieter, |h, a, cx| {
        let v = h.state(cx).volume;
        h.set_volume(v.saturating_sub(cv_player_rules::limits::VOLUME_STEP), cx);
    });
    on!(Mute, |h, a, cx| {
        let muted = h.state(cx).muted;
        h.set_muted(!muted, cx);
    });
    on!(FullScreen, |h, a, cx| h.toggle_fullscreen(cx));
    on!(SetSpeed, |h, a, cx| {
        let speed = a.speed;
        h.with_core(cx, move |core, cx| {
            // From the presets: in range.
            let _ = core.user_speed(speed, cx);
        });
    });
    on!(SelectAudio, |h, a, cx| {
        if let Err(e) = h.select_audio(a.id, cx) {
            cv_app_api::notify_user(e.to_string(), cx);
        }
    });
    on!(SelectSubtitle, |h, a, cx| {
        if let Err(e) = h.select_subtitle(a.id, cx) {
            cv_app_api::notify_user(e.to_string(), cx);
        }
    });
    on!(SelectSecondarySubtitle, |h, a, cx| {
        if let Err(e) = h.select_secondary_subtitle(a.id, cx) {
            cv_app_api::notify_user(e.to_string(), cx);
        }
    });
    on!(SetAspect, |h, a, cx| h
        .set_aspect(Shape::parse(a.name).ok().flatten(), cx));
    on!(SetCrop, |h, a, cx| h.set_crop(Shape::parse(a.name).ok().flatten(), cx));
    bind_playlist(handle, cx);
    bind_extras(handle, cx);
    bind_secondary_subtitles(handle, cx);
}

/// Subtitles ▸ Secondary Subtitle Delay and Secondary Position.
fn bind_secondary_subtitles(handle: &Rc<PlayerHandle>, cx: &mut App) {
    macro_rules! on {
        ($action:ty, |$h:ident, $a:ident, $cx:ident| $body:expr) => {{
            let $h = Rc::clone(handle);
            cx.on_action(move |$a: &$action, $cx: &mut App| {
                $body;
            });
        }};
    }
    on!(SetMixMode, |h, a, cx| {
        let mode = a.mode;
        h.with_core(cx, move |core, cx| core.set_mix_mode(mode, cx));
    });
    on!(SetStereoMode, |h, a, cx| {
        let mode = a.mode;
        h.with_core(cx, move |core, cx| core.set_stereo_mode(mode, cx));
    });
    on!(SetSubtitleDuration, |h, a, cx| {
        let index = a.index;
        h.with_core(cx, move |core, cx| core.set_subtitle_duration(index, cx));
    });
    on!(SecondarySubtitleDelay, |h, a, cx| {
        let by = a.by_ms;
        h.with_core(cx, move |core, cx| core.nudge_secondary_subtitle_delay(by, cx));
    });
    on!(SetSecondaryPosition, |h, a, cx| {
        let position = a.position;
        h.with_core(cx, move |core, cx| core.set_secondary_position(position, cx));
    });
}

/// The Messages window's, the audio effects' and the subtitle look's menu actions.
fn bind_extras(handle: &Rc<PlayerHandle>, cx: &mut App) {
    macro_rules! on {
        ($action:ty, |$h:ident, $a:ident, $cx:ident| $body:expr) => {{
            let $h = Rc::clone(handle);
            cx.on_action(move |$a: &$action, $cx: &mut App| {
                let _ = $a;
                $body;
            });
        }};
    }
    on!(ShowMessages, |h, a, cx| h.with_core(cx, PlayerCore::show_messages));
    on!(ToggleAudioEffect, |h, a, cx| {
        let index = a.index;
        h.with_core(cx, move |core, cx| core.toggle_audio_effect(index, cx));
    });
    on!(SubtitleLook, |h, a, cx| {
        let change = a.change;
        h.with_core(cx, move |core, cx| core.set_subtitle_look(change, cx));
    });
}

/// The playlist's and View's menu actions.
fn bind_playlist(handle: &Rc<PlayerHandle>, cx: &mut App) {
    macro_rules! on {
        ($action:ty, |$h:ident, $a:ident, $cx:ident| $body:expr) => {{
            let $h = Rc::clone(handle);
            cx.on_action(move |$a: &$action, $cx: &mut App| {
                let _ = $a;
                $body;
            });
        }};
    }
    on!(OpenFolder, |h, a, cx| h.menu_open_folder(cx));
    on!(Previous, |h, a, cx| h.menu_previous(cx));
    on!(Next, |h, a, cx| h.menu_next(cx));
    on!(Random, |h, a, cx| h.edit_playlist(|p| p.set_random(!p.random()), cx));
    on!(RepeatOne, |h, a, cx| h.edit_playlist(
        |p| p.set_repeat(if p.repeat() == Repeat::One {
            Repeat::Off
        } else {
            Repeat::One
        }),
        cx
    ));
    on!(RepeatAll, |h, a, cx| h.edit_playlist(
        |p| p.set_repeat(if p.repeat() == Repeat::All {
            Repeat::Off
        } else {
            Repeat::All
        }),
        cx
    ));
    on!(QuitAfterPlayback, |h, a, cx| h
        .edit_playlist(|p| p.set_quit_after(!p.quit_after()), cx));
    on!(ShowPreviousNext, |h, a, cx| h
        .edit_view(|v| v.previous_next = !v.previous_next, cx));
    on!(ShowShuffleRepeat, |h, a, cx| h
        .edit_view(|v| v.shuffle_repeat = !v.shuffle_repeat, cx));
    on!(ShowPlaylist, |h, a, cx| h.edit_view(|v| v.playlist = !v.playlist, cx));
    on!(NextFrame, |h, a, cx| h.with_core(cx, PlayerCore::step_frame));
    on!(PreviousFrame, |h, a, cx| h.with_core(cx, PlayerCore::step_back));
    on!(Snapshot, |h, a, cx| h.with_core(cx, PlayerCore::snapshot));
    on!(MediaInformation, |h, a, cx| h.with_core(cx, |core, cx| core
        .show_info(crate::dialogs::InfoKind::Media, cx)));
    on!(KeyboardShortcuts, |h, a, cx| h.with_core(cx, |core, cx| core
        .show_info(crate::dialogs::InfoKind::Shortcuts, cx)));
    on!(SubtitleSize, |h, a, cx| {
        let percent = a.percent;
        h.with_core(cx, move |core, cx| core.set_subtitle_size(percent, cx));
    });
    on!(SubtitleDelay, |h, a, cx| {
        let by = a.by_ms;
        h.with_core(cx, move |core, cx| core.nudge_subtitle_delay(by, cx));
    });
    on!(SetEqualizer, |h, a, cx| {
        let preset = a.preset.clone();
        h.with_core(cx, move |core, cx| core.set_equalizer(preset, cx));
    });
    on!(AudioDelay, |h, a, cx| {
        let by = a.by_ms;
        h.with_core(cx, move |core, cx| core.nudge_audio_delay(by, cx));
    });
    on!(SetAudioDevice, |h, a, cx| {
        let id = a.id.clone();
        h.with_core(cx, move |core, cx| core.set_audio_device(id, cx));
    });
    on!(FitToScreen, |h, a, cx| h.size_window(None, cx));
    on!(FloatOnTop, |h, a, cx| h.with_core(cx, PlayerCore::toggle_float_on_top));
    on!(ShowEqualizer, |h, a, cx| h.with_core(cx, |core, cx| core
        .toggle_tuner(crate::tuner::TunerKind::Equalizer, cx)));
    on!(ShowAdjustImage, |h, a, cx| h.with_core(cx, |core, cx| core
        .toggle_tuner(crate::tuner::TunerKind::Picture, cx)));
    on!(SelectVideo, |h, a, cx| {
        let index = a.index;
        h.with_core(cx, move |core, cx| core.set_video_track(index, cx));
    });
    on!(SetTransform, |h, a, cx| {
        if let Some(&(transform, _)) = TRANSFORMS.get(a.index) {
            h.with_core(cx, move |core, cx| core.set_transform(transform, cx));
        }
    });
    on!(SetDeinterlace, |h, a, cx| {
        let mode = a.mode;
        h.with_core(cx, move |core, cx| core.set_deinterlace(mode, cx));
    });
    on!(VideoSize, |h, a, cx| h.size_window(Some(a.percent), cx));
    on!(JumpToTime, |h, a, cx| h.with_core(cx, PlayerCore::ask_jump));
    on!(AbLoopPress, |h, a, cx| h.with_core(cx, PlayerCore::press_ab));
    on!(NextChapter, |h, a, cx| h.with_core(cx, PlayerCore::next_chapter));
    on!(PreviousChapter, |h, a, cx| h
        .with_core(cx, PlayerCore::previous_chapter));
    on!(AddBookmark, |h, a, cx| h.with_core(cx, PlayerCore::add_bookmark));
    on!(ClearBookmarks, |h, a, cx| h.with_core(cx, PlayerCore::clear_bookmarks));
    on!(GoToBookmark, |h, a, cx| {
        let index = a.index;
        h.with_core(cx, move |core, cx| core.go_to_bookmark(index, cx));
    });
    on!(GoToChapter, |h, a, cx| {
        let index = a.index;
        h.with_core(cx, move |core, cx| core.go_to_chapter(index, cx));
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use cv_app_api::player::{OpenId, Track};

    fn names(menu: &Menu) -> Vec<String> {
        menu.items
            .iter()
            .map(|i| match i {
                MenuItem::Action { name, .. } => name.to_string(),
                MenuItem::Submenu(m) => format!("{} ▸", m.name),
                MenuItem::Separator => "—".into(),
                MenuItem::SystemMenu(_) => "system".into(),
            })
            .collect()
    }

    fn find<'a>(menus: &'a [Menu], name: &str) -> &'a Menu {
        menus.iter().find(|m| m.name == name).expect("the menu")
    }

    fn sub<'a>(menu: &'a Menu, name: &str) -> &'a Menu {
        menu.items
            .iter()
            .find_map(|i| match i {
                MenuItem::Submenu(m) if m.name == name => Some(m),
                _ => None,
            })
            .expect("the submenu")
    }

    fn item(menu: &Menu, name: &str) -> (bool, bool) {
        menu.items
            .iter()
            .find_map(|i| match i {
                MenuItem::Action {
                    name: n,
                    checked,
                    disabled,
                    ..
                } if n == name => Some((*checked, *disabled)),
                _ => None,
            })
            .expect("the item")
    }

    #[test]
    fn with_nothing_open_only_opening_and_volume_act() {
        let menus = menus(&MenuView::of(
            &PlayerState::default(),
            &Playlist::default(),
            ViewFlags::default(),
        ));
        let names: Vec<_> = menus.iter().map(|m| m.name.to_string()).collect();
        assert_eq!(
            names,
            [
                "File",
                "Playback",
                "View",
                "Window",
                "Help",
                "Audio",
                "Video",
                "Subtitles"
            ]
        );
        let file = find(&menus, "File");
        assert!(!item(file, "Open File…").1);
        assert!(item(file, "Close").1, "nothing to close");
        assert!(item(find(&menus, "Playback"), "Play").1);
        assert!(!item(find(&menus, "Audio"), "Increase Volume").1);
    }

    #[test]
    fn the_chosen_speed_track_and_shape_are_checked() {
        let state = PlayerState {
            open: Some(OpenId::new(1)),
            paused: false,
            speed: 1.5,
            muted: true,
            aspect: Shape::parse("4:3").unwrap(),
            audio_tracks: vec![
                Track {
                    id: 1,
                    label: "en · Tone".into(),
                    selected: false,
                    codec: String::new(),
                    stream_index: None,
                    file: None,
                },
                Track {
                    id: 2,
                    label: "fr · High tone".into(),
                    selected: true,
                    codec: String::new(),
                    stream_index: None,
                    file: None,
                },
            ],
            ..PlayerState::default()
        };
        let menus = menus(&MenuView::of(&state, &Playlist::default(), ViewFlags::default()));
        let playback = find(&menus, "Playback");
        assert_eq!(names(playback)[0], "Pause", "playing: Pause");
        let speeds = sub(playback, "Playback Speed");
        assert_eq!(item(speeds, "1.5×"), (true, false));
        assert!(!item(speeds, "Normal").0);
        assert!(item(find(&menus, "Audio"), "Mute").0);
        let tracks = sub(find(&menus, "Audio"), "Audio Track");
        assert!(item(tracks, "fr · High tone").0);
        assert!(!item(tracks, "en · Tone").0);
        let aspects = sub(find(&menus, "Video"), "Aspect Ratio");
        assert!(item(aspects, "4:3").0);
        assert!(!item(aspects, "Default").0);
        let subs = sub(find(&menus, "Subtitles"), "Subtitle Track");
        assert!(item(subs, "Off").0, "no subtitles shown");
    }

    #[test]
    fn the_menus_change_only_when_what_they_show_does() {
        let mut state = PlayerState {
            open: Some(OpenId::new(1)),
            ..PlayerState::default()
        };
        let before = MenuView::of(&state, &Playlist::default(), ViewFlags::default());
        state.position = std::time::Duration::from_secs(30);
        assert_eq!(
            MenuView::of(&state, &Playlist::default(), ViewFlags::default()),
            before,
            "a position tick rebuilds nothing"
        );
        state.paused = !state.paused;
        assert_ne!(MenuView::of(&state, &Playlist::default(), ViewFlags::default()), before);
    }

    #[test]
    fn live_has_no_speed() {
        let state = PlayerState {
            open: Some(OpenId::new(1)),
            live: Some(cv_app_api::player::LiveState {
                behind: std::time::Duration::ZERO,
                back: std::time::Duration::ZERO,
                ahead: std::time::Duration::ZERO,
                at_live: true,
            }),
            ..PlayerState::default()
        };
        let menus = menus(&MenuView::of(&state, &Playlist::default(), ViewFlags::default()));
        assert!(item(sub(find(&menus, "Playback"), "Playback Speed"), "Faster").1);
    }
}
