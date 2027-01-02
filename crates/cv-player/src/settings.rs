//! The player's settings (`[player]`, `PLAN.md` §3.6) and its Settings tab, Playback: the live TV cushion and
//! hardware decoding always; the pause screen's switch and delay when a feature gives the pause screen its card.

use std::rc::Rc;

use cv_core::settings::{Fix, SettingsSection};
use cv_ui::{FONT_FAMILY, Theme, switch};
use gpui::{
    Context, FontWeight, IntoElement, ParentElement, Render, SharedString, StatefulInteractiveElement as _, Styled,
    Task, Window, div, px,
};
use serde::{Deserialize, Serialize};

use crate::PlayerHandle;

/// How the player decodes video.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum HardwareDecoding {
    /// On the graphics card where it can, in software otherwise.
    #[default]
    Auto,
    /// Always in software (for a card or driver that shows video wrongly).
    Software,
}

/// Video ▸ Deinterlace: VLC's Off, Automatic (frames flagged interlaced) or On.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DeinterlaceMode {
    Off,
    #[default]
    Auto,
    On,
}

impl DeinterlaceMode {
    /// As gpui-video takes it.
    #[must_use]
    pub fn for_player(self) -> gpui_video::Deinterlace {
        match self {
            Self::Off => gpui_video::Deinterlace::Off,
            Self::Auto => gpui_video::Deinterlace::Auto,
            Self::On => gpui_video::Deinterlace::On,
        }
    }
}

/// The name Audio ▸ Equalizer gives the user's own values (the preamp and bands of the Equalizer panel).
pub const CUSTOM_EQUALIZER: &str = "Custom";

/// `[player]` in `settings.toml`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PlayerSettings {
    /// Play live TV about 10 s behind its edge, with those seconds read ahead (`Main.qml:279`).
    pub live_cushion: bool,
    /// Show the pause screen when paused and untouched (with a card from a feature, `Main.qml:292`).
    pub pause_screen: bool,
    /// After how many seconds: 5, 7, 10 or 20 (`SettingsPage.qml:208`).
    pub pause_screen_delay: u8,
    /// How video is decoded.
    pub hardware_decoding: HardwareDecoding,
    /// The audio output device (its id, from Audio ▸ Audio Device); not written: the system's default.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub audio_device: Option<String>,
    /// Text subtitles' size, in percent of their styled size (Subtitles ▸ Text Size): one of [`SUBTITLE_SIZES`].
    pub subtitle_size: u16,
    /// Plain text subtitles' font (Subtitles ▸ Font): one of [`SUBTITLE_FONTS`].
    pub subtitle_font: String,
    /// Their colour (Subtitles ▸ Colour): one of [`SUBTITLE_COLOURS`].
    pub subtitle_colour: String,
    /// An outline around them, or a dark box behind (Subtitles ▸ Background).
    pub subtitle_background: SubtitleBackground,
    /// How far above the bottom they sit, in percent of the picture's height (Subtitles ▸ Position): one of
    /// [`SUBTITLE_POSITIONS`].
    pub subtitle_position: u8,
    /// Subtitles ▸ Subtitle Duration: how long text subtitles stay, one of [`SUBTITLE_DURATIONS`]' keys.
    pub subtitle_duration: String,
    /// Subtitles ▸ Secondary Position: where a secondary text track shows.
    pub secondary_subtitle_position: SecondaryPosition,
    /// Video ▸ Float on Top: the window stays above other apps' windows (where the platform can).
    pub float_on_top: bool,
    /// Audio ▸ Equalizer: one of VLC's presets by name, or [`CUSTOM_EQUALIZER`]; not written: off.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub equalizer: Option<String>,
    /// The Equalizer panel's own values: the preamp, then the ten bands, in dB; not written: none yet.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub equalizer_custom: Option<Vec<f32>>,
    /// Video ▸ Deinterlace.
    pub deinterlace: DeinterlaceMode,
    /// Audio ▸ Stereo Mode: which channel each speaker plays.
    pub stereo_mode: StereoMode,
    /// Audio ▸ Mix Mode: how the sound's channels reach the device.
    pub mix_mode: MixMode,
    /// Audio ▸ Effects: the ones on, by name (of [`AUDIO_EFFECTS`]).
    pub audio_effects: Vec<String>,
    /// Where the Equalizer window was last, `[x, y, width, height]` in screen points; not written: never moved.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub equalizer_window: Option<[f32; 4]>,
    /// Where the Adjust Image window was last.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub adjust_image_window: Option<[f32; 4]>,
    /// Where the Playlist window was last.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub playlist_window: Option<[f32; 4]>,
}

/// Whether a kept window place could be one: finite, on a plausible desktop, a plausible size.
#[must_use]
pub fn place_is_sane(place: &[f32; 4]) -> bool {
    let [x, y, width, height] = *place;
    place.iter().all(|v| v.is_finite())
        && x.abs() <= 100_000.0
        && y.abs() <= 100_000.0
        && (50.0..=20_000.0).contains(&width)
        && (50.0..=20_000.0).contains(&height)
}

impl PlayerSettings {
    /// The equalizer's values now: the preset chosen, the custom values, or `None` when it's off.
    #[must_use]
    pub fn equalizer_values(&self) -> Option<gpui_video::Equalizer> {
        match self.equalizer.as_deref()? {
            CUSTOM_EQUALIZER => self.equalizer_custom.as_deref().and_then(custom_equalizer),
            name => equalizer_preset(name),
        }
    }
}

/// Eleven values (the preamp, then the bands) as an equalizer; `None` for another count or a value out of range.
#[must_use]
pub fn custom_equalizer(values: &[f32]) -> Option<gpui_video::Equalizer> {
    let (&preamp_db, bands) = values.split_first()?;
    let bands_db: [f32; gpui_video::EQ_BANDS] = bands.try_into().ok()?;
    values
        .iter()
        .all(|v| v.is_finite() && v.abs() <= gpui_video::EQ_MAX_DB)
        .then_some(gpui_video::Equalizer { preamp_db, bands_db })
}

/// The equalizer preset named `name`, if VLC has one by that name.
#[must_use]
pub fn equalizer_preset(name: &str) -> Option<gpui_video::Equalizer> {
    gpui_video::EQ_PRESETS
        .iter()
        .find(|(preset, _)| *preset == name)
        .map(|(_, eq)| *eq)
}

/// Subtitles ▸ Text Size: VLC's five, in percent, with their names.
pub const SUBTITLE_SIZES: [(u16, &str); 5] = [
    (75, "Smaller"),
    (90, "Small"),
    (100, "Normal"),
    (125, "Large"),
    (150, "Larger"),
];

impl Default for PlayerSettings {
    fn default() -> Self {
        Self {
            live_cushion: false,
            pause_screen: true,
            pause_screen_delay: 7,
            hardware_decoding: HardwareDecoding::Auto,
            audio_device: None,
            subtitle_size: 100,
            subtitle_font: "sans-serif".into(),
            subtitle_colour: "white".into(),
            subtitle_background: SubtitleBackground::Outline,
            subtitle_position: 0,
            secondary_subtitle_position: SecondaryPosition::Above,
            subtitle_duration: "normal".into(),
            equalizer: None,
            equalizer_custom: None,
            deinterlace: DeinterlaceMode::Auto,
            stereo_mode: StereoMode::Stereo,
            mix_mode: MixMode::Stereo,
            audio_effects: Vec::new(),
            float_on_top: false,
            equalizer_window: None,
            adjust_image_window: None,
            playlist_window: None,
        }
    }
}

/// Audio ▸ Effects: VLC's audio effects, as written in the settings and by name.
pub const AUDIO_EFFECTS: [(&str, &str); 3] = [
    ("compressor", "Compressor"),
    ("widening", "Stereo Widening"),
    ("normalize", "Normalize Volume"),
];

impl PlayerSettings {
    /// The audio effects on, as gpui-video takes them.
    #[must_use]
    pub fn audio_effects_values(&self) -> gpui_video::AudioEffects {
        let on = |name: &str| self.audio_effects.iter().any(|e| e == name);
        gpui_video::AudioEffects {
            compressor: on("compressor"),
            widening: if on("widening") { 1.0 } else { 0.0 },
            normalize: on("normalize"),
        }
    }
}

/// Subtitles ▸ Background.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SubtitleBackground {
    /// A black outline around the text.
    #[default]
    Outline,
    /// A dark, see-through box behind it.
    Box,
}

/// Audio ▸ Stereo Mode (VLC's `stereo-mode`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum StereoMode {
    /// As it is.
    #[default]
    Stereo,
    /// Both channels mixed, on both speakers.
    Mono,
    /// The left channel on both.
    Left,
    /// The right channel on both.
    Right,
    /// Left and right swapped.
    Reverse,
}

/// Audio ▸ Stereo Mode's items: the mode and its name, in VLC's order.
pub const STEREO_MODES: [(StereoMode, &str); 5] = [
    (StereoMode::Stereo, "Stereo"),
    (StereoMode::Mono, "Mono"),
    (StereoMode::Left, "Left"),
    (StereoMode::Right, "Right"),
    (StereoMode::Reverse, "Reverse"),
];

impl StereoMode {
    /// The player's name for it.
    #[must_use]
    pub fn for_player(self) -> gpui_video::StereoMode {
        match self {
            Self::Stereo => gpui_video::StereoMode::Stereo,
            Self::Mono => gpui_video::StereoMode::Mono,
            Self::Left => gpui_video::StereoMode::Left,
            Self::Right => gpui_video::StereoMode::Right,
            Self::Reverse => gpui_video::StereoMode::Reverse,
        }
    }
}

/// Audio ▸ Mix Mode (VLC's `mix-mode`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum MixMode {
    /// The source's own channels, up to what the device takes.
    #[serde(rename = "original")]
    Original,
    /// Everything on two channels.
    #[default]
    #[serde(rename = "stereo")]
    Stereo,
    /// Surround on headphones: speakers placed around you.
    #[serde(rename = "binaural")]
    Binaural,
    /// 5.1 (when the device takes six channels).
    #[serde(rename = "5.1")]
    Surround51,
    /// 7.1 (when it takes eight).
    #[serde(rename = "7.1")]
    Surround71,
}

/// Audio ▸ Mix Mode's items: the mode and its name, in VLC's order.
pub const MIX_MODES: [(MixMode, &str); 5] = [
    (MixMode::Original, "Original"),
    (MixMode::Stereo, "Stereo"),
    (MixMode::Binaural, "Binaural (Headphones)"),
    (MixMode::Surround51, "5.1"),
    (MixMode::Surround71, "7.1"),
];

impl MixMode {
    /// The player's name for it.
    #[must_use]
    pub fn for_player(self) -> gpui_video::MixMode {
        match self {
            Self::Original => gpui_video::MixMode::Original,
            Self::Stereo => gpui_video::MixMode::Stereo,
            Self::Binaural => gpui_video::MixMode::Binaural,
            Self::Surround51 => gpui_video::MixMode::Surround51,
            Self::Surround71 => gpui_video::MixMode::Surround71,
        }
    }
}

/// Subtitles ▸ Secondary Position.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SecondaryPosition {
    /// Just above the primary's text (decided 2027-01-02).
    #[default]
    Above,
    /// At the top of the picture.
    Top,
}

impl SecondaryPosition {
    /// The player's name for it.
    #[must_use]
    pub fn for_player(self) -> gpui_video::SecondaryPlace {
        match self {
            Self::Above => gpui_video::SecondaryPlace::AbovePrimary,
            Self::Top => gpui_video::SecondaryPlace::Top,
        }
    }
}

/// Subtitles ▸ Font: the family libass asks the system for, and its name.
pub const SUBTITLE_FONTS: [(&str, &str); 3] = [
    ("sans-serif", "Sans-serif"),
    ("serif", "Serif"),
    ("monospace", "Monospace"),
];

/// Subtitles ▸ Colour: as written in the settings, the colour, and its name.
pub const SUBTITLE_COLOURS: [(&str, (u8, u8, u8), &str); 4] = [
    ("white", (255, 255, 255), "White"),
    ("yellow", (255, 255, 0), "Yellow"),
    ("green", (0, 255, 0), "Green"),
    ("cyan", (0, 255, 255), "Cyan"),
];

/// Subtitles ▸ Position: percent of the picture's height above the bottom, and its name.
pub const SUBTITLE_POSITIONS: [(u8, &str); 3] = [(0, "Bottom"), (10, "Raised"), (25, "Higher")];

impl PlayerSettings {
    /// How long text subtitles stay, as gpui-video takes it.
    #[must_use]
    pub fn subtitle_duration(&self) -> gpui_video::SubtitleDuration {
        SUBTITLE_DURATIONS
            .iter()
            .find(|(key, _, _)| *key == self.subtitle_duration)
            .map_or(gpui_video::SubtitleDuration::Normal, |(_, _, mode)| *mode)
    }

    /// How plain text subtitles look, for the player.
    #[must_use]
    pub fn subtitle_style(&self) -> gpui_video::SubtitleStyle {
        let colour = SUBTITLE_COLOURS
            .iter()
            .find(|(name, _, _)| *name == self.subtitle_colour)
            .map_or((255, 255, 255), |(_, rgb, _)| *rgb);
        gpui_video::SubtitleStyle {
            font: self.subtitle_font.clone(),
            colour,
            boxed: self.subtitle_background == SubtitleBackground::Box,
            raise: self.subtitle_position,
        }
    }
}

/// Subtitles ▸ Subtitle Duration: the setting's key, the menu's name, and the player's mode (VLC's three modes, at
/// its usual values; a separator goes before each group in the menu).
pub const SUBTITLE_DURATIONS: [(&str, &str, gpui_video::SubtitleDuration); 11] = {
    use gpui_video::SubtitleDuration::{ByText, LongerBy, LongerTimes, Normal};
    [
        ("normal", "Normal", Normal),
        ("plus:500", "Longer by 0.5 s", LongerBy { ms: 500 }),
        ("plus:1000", "Longer by 1 s", LongerBy { ms: 1000 }),
        ("plus:2000", "Longer by 2 s", LongerBy { ms: 2000 }),
        ("plus:3000", "Longer by 3 s", LongerBy { ms: 3000 }),
        ("times:1.5", "Longer ×1.5", LongerTimes { factor: 1.5 }),
        ("times:2", "Longer ×2", LongerTimes { factor: 2.0 }),
        ("times:3", "Longer ×3", LongerTimes { factor: 3.0 }),
        ("text:1.5", "By Length of Text, Slow Reader", ByText { factor: 1.5 }),
        ("text:1", "By Length of Text, Normal Reader", ByText { factor: 1.0 }),
        ("text:0.75", "By Length of Text, Fast Reader", ByText { factor: 0.75 }),
    ]
};

/// The pause screen delays offered.
pub const PAUSE_SCREEN_DELAYS: [u8; 4] = [5, 7, 10, 20];

impl SettingsSection for PlayerSettings {
    const NAME: &'static str = "player";
    const OPTIONAL_KEYS: &'static [&'static str] = &[
        "audio_device",
        "equalizer",
        "equalizer_custom",
        "equalizer_window",
        "adjust_image_window",
        "playlist_window",
    ];

    fn validate(&mut self) -> Vec<Fix> {
        let mut fixes = Vec::new();
        if !PAUSE_SCREEN_DELAYS.contains(&self.pause_screen_delay) {
            self.pause_screen_delay = 7;
            fixes.push(Fix::default_used(Self::NAME, "pause_screen_delay"));
        }
        if !SUBTITLE_SIZES.iter().any(|(size, _)| *size == self.subtitle_size) {
            self.subtitle_size = 100;
            fixes.push(Fix::default_used(Self::NAME, "subtitle_size"));
        }
        if !SUBTITLE_FONTS.iter().any(|(font, _)| *font == self.subtitle_font) {
            self.subtitle_font = "sans-serif".into();
            fixes.push(Fix::default_used(Self::NAME, "subtitle_font"));
        }
        if !SUBTITLE_COLOURS
            .iter()
            .any(|(colour, _, _)| *colour == self.subtitle_colour)
        {
            self.subtitle_colour = "white".into();
            fixes.push(Fix::default_used(Self::NAME, "subtitle_colour"));
        }
        if !SUBTITLE_DURATIONS
            .iter()
            .any(|(key, _, _)| *key == self.subtitle_duration)
        {
            self.subtitle_duration = "normal".into();
            fixes.push(Fix::default_used(Self::NAME, "subtitle_duration"));
        }
        if !SUBTITLE_POSITIONS
            .iter()
            .any(|(raise, _)| *raise == self.subtitle_position)
        {
            self.subtitle_position = 0;
            fixes.push(Fix::default_used(Self::NAME, "subtitle_position"));
        }
        let known: Vec<String> = AUDIO_EFFECTS
            .iter()
            .filter(|(name, _)| self.audio_effects.iter().any(|e| e == name))
            .map(|(name, _)| (*name).to_owned())
            .collect();
        if known != self.audio_effects {
            // Names this app doesn't know, or twice: the ones it knows, once, in its order.
            self.audio_effects = known;
            fixes.push(Fix::default_used(Self::NAME, "audio_effects"));
        }
        // A device id is short, one line: anything else wasn't written by the app.
        if self
            .audio_device
            .as_ref()
            .is_some_and(|id| id.is_empty() || id.len() > 512 || id.chars().any(char::is_control))
        {
            self.audio_device = None;
            fixes.push(Fix::default_used(Self::NAME, "audio_device"));
        }
        if self
            .equalizer_custom
            .as_deref()
            .is_some_and(|v| custom_equalizer(v).is_none())
        {
            self.equalizer_custom = None;
            fixes.push(Fix::default_used(Self::NAME, "equalizer_custom"));
        }
        if self.equalizer.is_some() && self.equalizer_values().is_none() {
            self.equalizer = None;
            fixes.push(Fix::default_used(Self::NAME, "equalizer"));
        }
        for (key, place) in [
            ("equalizer_window", &mut self.equalizer_window),
            ("adjust_image_window", &mut self.adjust_image_window),
            ("playlist_window", &mut self.playlist_window),
        ] {
            if place.as_ref().is_some_and(|p| !place_is_sane(p)) {
                *place = None;
                fixes.push(Fix::default_used(Self::NAME, key));
            }
        }
        fixes
    }
}

/// The Playback tab.
pub struct PlaybackTab {
    settings: PlayerSettings,
    player: Rc<PlayerHandle>,
    /// Whether a feature gives the pause screen its card (its switch and delay show only then).
    pause_screen: bool,
    /// The save running; a newer one replaces it (the last one asked for is what's written).
    saving: Option<Task<()>>,
}

impl PlaybackTab {
    /// The tab for `player`, showing `settings`.
    pub fn new(settings: PlayerSettings, player: Rc<PlayerHandle>, pause_screen: bool) -> Self {
        Self {
            settings,
            player,
            pause_screen,
            saving: None,
        }
    }

    /// Changes the settings, tells the player, and saves them; a save that fails says so.
    fn change(&mut self, change: impl FnOnce(&mut PlayerSettings), cx: &mut Context<Self>) {
        // From the player's: the menus change some (the audio device), and a stale copy would write them back.
        self.settings = self.player.settings(cx);
        change(&mut self.settings);
        self.player.set_settings(self.settings.clone(), cx);
        let save = cv_app_api::save_settings(self.settings.clone(), cx);
        self.saving = Some(cx.spawn(async move |_, cx| {
            if let Err(e) = save.await {
                log::warn!("player: settings not saved: {e}");
                cx.update(|cx| {
                    cv_app_api::notify_user("Couldn't save the setting. Check the home folder can be written.", cx);
                });
            }
        }));
        cx.notify();
    }
}

/// A setting's switch and the line explaining it.
fn row(control: impl IntoElement, about: &'static str, cx: &Context<PlaybackTab>) -> gpui::Div {
    let t = Theme::get(cx);
    div().flex().flex_col().gap(px(4.)).child(control).child(
        div()
            .pl(px(46.))
            .max_w(px(560.))
            .text_size(t.font_small)
            .text_color(t.text_secondary)
            .child(about),
    )
}

impl Render for PlaybackTab {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = *Theme::get(cx);
        let s = self.settings.clone();
        let mut tab = div()
            .flex()
            .flex_col()
            .gap(px(18.))
            .font_family(FONT_FAMILY)
            .child(
                div()
                    .text_size(t.font_title)
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(t.text_primary)
                    .child("Playback"),
            )
            .child(row(
                switch("settings-live-cushion", s.live_cushion, "Live TV cushion", cx)
                    .on_click(cx.listener(|tab, _, _, cx| tab.change(|s| s.live_cushion = !s.live_cushion, cx))),
                "Plays live TV about 10 seconds behind its edge, with those seconds downloaded, so a slow \
                 connection doesn't stop it. Applies to the next channel.",
                cx,
            ))
            .child(row(
                switch(
                    "settings-hardware-decoding",
                    s.hardware_decoding == HardwareDecoding::Auto,
                    "Hardware decoding",
                    cx,
                )
                .on_click(cx.listener(|tab, _, _, cx| {
                    tab.change(
                        |s| {
                            s.hardware_decoding = match s.hardware_decoding {
                                HardwareDecoding::Auto => HardwareDecoding::Software,
                                HardwareDecoding::Software => HardwareDecoding::Auto,
                            };
                        },
                        cx,
                    );
                })),
                "Decodes video on the graphics card when it can. Turn it off if video shows wrongly. Applies to \
                 the next video.",
                cx,
            ));
        if self.pause_screen {
            tab = tab.child(row(
                switch("settings-pause-screen", s.pause_screen, "Pause screen", cx)
                    .on_click(cx.listener(|tab, _, _, cx| tab.change(|s| s.pause_screen = !s.pause_screen, cx))),
                "When the video is paused and left alone, the picture darkens and what's playing shows.",
                cx,
            ));
            let mut delays = div().flex().gap(px(8.)).pl(px(46.));
            for delay in PAUSE_SCREEN_DELAYS {
                let chosen = s.pause_screen_delay == delay;
                delays = delays.child(
                    cv_ui::button(
                        SharedString::from(format!("settings-pause-delay-{delay}")),
                        format!("{delay} s"),
                        None,
                        if chosen {
                            cv_ui::ButtonKind::Primary
                        } else {
                            cv_ui::ButtonKind::Secondary
                        },
                        cx,
                    )
                    .on_click(cx.listener(move |tab, _, _, cx| tab.change(|s| s.pause_screen_delay = delay, cx))),
                );
            }
            tab = tab.child(delays);
        }
        tab
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_section_reads_its_keys_and_fixes_a_delay_not_offered() {
        let mut s: PlayerSettings =
            toml::from_str("live_cushion = true\nhardware_decoding = \"software\"\npause_screen_delay = 9\n")
                .expect("parses");
        assert!(s.live_cushion);
        assert_eq!(s.hardware_decoding, HardwareDecoding::Software);
        assert_eq!(s.validate().len(), 1);
        assert_eq!(s.pause_screen_delay, 7);
        assert!(s.pause_screen, "a key not written keeps its default");
        assert_eq!(s.audio_device, None);
        assert_eq!(s.subtitle_size, 100);
        let mut s: PlayerSettings = toml::from_str("subtitle_size = 333\n").expect("parses");
        assert_eq!(s.validate().len(), 1);
        assert_eq!(s.subtitle_size, 100, "a size not offered");
    }

    #[test]
    fn audio_effects_the_app_doesnt_know_or_twice_are_dropped() {
        let mut s: PlayerSettings =
            toml::from_str("audio_effects = [\"normalize\", \"reverb\", \"compressor\", \"normalize\"]\n")
                .expect("parses");
        assert_eq!(s.validate().len(), 1);
        assert_eq!(s.audio_effects, ["compressor", "normalize"]);
        let fx = s.audio_effects_values();
        assert!(fx.compressor && fx.normalize && fx.widening == 0.0);
        let mut s: PlayerSettings = toml::from_str("audio_effects = [\"widening\"]\n").expect("parses");
        assert_eq!(s.validate().len(), 0);
        assert!((s.audio_effects_values().widening - 1.0).abs() < f32::EPSILON);
    }

    #[test]
    fn a_subtitle_duration_not_offered_falls_back_to_normal() {
        let mut s: PlayerSettings = toml::from_str("subtitle_duration = \"times:2\"\n").expect("parses");
        assert_eq!(s.validate().len(), 0);
        assert_eq!(
            s.subtitle_duration(),
            gpui_video::SubtitleDuration::LongerTimes { factor: 2.0 }
        );
        for bad in ["times:20", "plus:-1", "", "normal\n"] {
            let mut s = PlayerSettings {
                subtitle_duration: bad.to_owned(),
                ..PlayerSettings::default()
            };
            assert_eq!(s.validate().len(), 1, "{bad:?}");
            assert_eq!(s.subtitle_duration, "normal");
        }
        // Every key offered is its own, and the first is the default.
        let keys: std::collections::HashSet<_> = SUBTITLE_DURATIONS.iter().map(|(k, _, _)| *k).collect();
        assert_eq!(keys.len(), SUBTITLE_DURATIONS.len());
        assert_eq!(SUBTITLE_DURATIONS[0].0, PlayerSettings::default().subtitle_duration);
    }

    #[test]
    fn a_subtitle_look_not_offered_falls_back_and_one_offered_is_kept() {
        let mut s: PlayerSettings = toml::from_str(
            "subtitle_font = \"Comic, Sans\\n\"\nsubtitle_colour = \"#ff00ff\"\nsubtitle_position = 40\n",
        )
        .expect("parses");
        assert_eq!(s.validate().len(), 3);
        assert_eq!(s.subtitle_style(), gpui_video::SubtitleStyle::default());
        let mut s: PlayerSettings = toml::from_str(
            "subtitle_font = \"serif\"\nsubtitle_colour = \"yellow\"\nsubtitle_background = \"box\"\n\
             subtitle_position = 25\n",
        )
        .expect("parses");
        assert_eq!(s.validate().len(), 0);
        let style = s.subtitle_style();
        assert_eq!(
            (style.font.as_str(), style.colour, style.boxed, style.raise),
            ("serif", (255, 255, 0), true, 25)
        );
        assert!(
            toml::from_str::<PlayerSettings>("subtitle_background = \"glow\"\n").is_err(),
            "not a background"
        );
    }

    #[test]
    fn an_equalizer_preset_vlc_doesnt_have_is_dropped() {
        let mut s: PlayerSettings = toml::from_str("equalizer = \"Rock\"\n").expect("parses");
        assert_eq!(s.validate().len(), 0);
        assert!(equalizer_preset(s.equalizer.as_deref().unwrap_or_default()).is_some());
        let mut s: PlayerSettings = toml::from_str("equalizer = \"Loud\"\n").expect("parses");
        assert_eq!(s.validate().len(), 1);
        assert_eq!(s.equalizer, None);
        // Custom needs eleven values in range; without them it's off.
        let good = "equalizer = \"Custom\"\nequalizer_custom = [12.0, 6.0, 0, 0, 0, 0, 0, 0, 0, 0, -6.5]\n";
        let mut s: PlayerSettings = toml::from_str(good).expect("parses");
        assert_eq!(s.validate().len(), 0);
        assert_eq!(s.equalizer_values().map(|e| e.bands_db[9]), Some(-6.5));
        let short = "equalizer = \"Custom\"\nequalizer_custom = [12.0, 99.0]\n";
        let mut s: PlayerSettings = toml::from_str(short).expect("parses");
        assert_eq!(s.validate().len(), 2);
        assert_eq!((s.equalizer, s.equalizer_custom), (None, None));
    }

    #[test]
    fn an_audio_device_the_app_couldnt_have_written_is_dropped() {
        let mut s: PlayerSettings = toml::from_str("audio_device = \"coreaudio:42\"\n").expect("parses");
        assert_eq!(s.validate().len(), 0);
        assert_eq!(s.audio_device.as_deref(), Some("coreaudio:42"));
        let mut s: PlayerSettings = toml::from_str("audio_device = \"a\\nb\"\n").expect("parses");
        assert_eq!(s.validate().len(), 1);
        assert_eq!(s.audio_device, None);
    }
}
