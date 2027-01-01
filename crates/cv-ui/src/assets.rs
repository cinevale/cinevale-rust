//! The font and icons, built into the binary: nothing is read from disk at run time.
//!
//! Be Vietnam Pro (SIL Open Font License 1.1, `assets/fonts/LICENSE-BeVietnamPro.txt`) and Phosphor icons (MIT,
//! `assets/icons/LICENSE-phosphor`), the same files the Qt app shipped, plus `stop` (Phosphor 2.1.1, fill weight, as
//! `play` and `pause` are).

use std::borrow::Cow;

use gpui::{App, AssetSource, SharedString};

/// The UI font's family name.
pub const FONT_FAMILY: &str = "Be Vietnam Pro";

const FONTS: [&[u8]; 2] = [
    include_bytes!("../assets/fonts/BeVietnamPro-Regular.ttf"),
    include_bytes!("../assets/fonts/BeVietnamPro-SemiBold.ttf"),
];

/// Registers the UI font with GPUI's text system. Call once at start, before any window opens.
///
/// # Errors
/// When the text system refuses the font files.
pub fn register_fonts(cx: &App) -> gpui::Result<()> {
    cx.text_system()
        .add_fonts(FONTS.iter().map(|f| Cow::Borrowed(*f)).collect())
}

macro_rules! icons {
    ($($variant:ident => $file:literal,)*) => {
        /// An icon from the built-in set. Draw it with [`crate::icon`].
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
        #[allow(missing_docs, reason = "each variant is named after its Phosphor icon")]
        pub enum Icon { $($variant,)* }

        impl Icon {
            /// Every icon, for the gallery and the tests.
            pub const ALL: &[Icon] = &[$(Icon::$variant,)*];

            /// The asset path GPUI loads it from.
            #[must_use]
            pub fn path(self) -> &'static str {
                match self { $(Icon::$variant => concat!("icons/", $file, ".svg"),)* }
            }

            fn bytes(self) -> &'static [u8] {
                match self { $(Icon::$variant => include_bytes!(concat!("../assets/icons/", $file, ".svg")),)* }
            }
        }
    };
}

icons! {
    ArrowCounterClockwise => "arrow-counter-clockwise",
    ArrowLeft => "arrow-left",
    ArrowsDownUp => "arrows-down-up",
    CaretLeft => "caret-left",
    CaretRight => "caret-right",
    CaretUp => "caret-up",
    ChatCircleText => "chat-circle-text",
    Check => "check",
    Clock => "clock",
    Copy => "copy",
    CornersIn => "corners-in",
    CornersOut => "corners-out",
    Crop => "crop",
    Door => "door",
    DotsThreeVertical => "dots-three-vertical",
    FastForward => "fast-forward",
    FilmStrip => "film-strip",
    FolderOpen => "folder-open",
    FrameCorners => "frame-corners",
    Gear => "gear",
    Info => "info",
    LinkSimple => "link-simple",
    ListBullets => "list-bullets",
    ListPlus => "list-plus",
    MagnifyingGlass => "magnifying-glass",
    Minus => "minus",
    MonitorPlay => "monitor-play",
    Pause => "pause",
    Play => "play",
    Plus => "plus",
    Record => "record",
    RecordFill => "record-fill",
    Repeat => "repeat",
    RepeatOnce => "repeat-once",
    Rewind => "rewind",
    Screencast => "screencast",
    ShieldCheck => "shield-check",
    ShieldWarning => "shield-warning",
    Shuffle => "shuffle",
    SkipBack => "skip-back",
    SkipForward => "skip-forward",
    SpeakerHigh => "speaker-high",
    SpeakerX => "speaker-x",
    Star => "star",
    StarFill => "star-fill",
    Stop => "stop",
    Subtitles => "subtitles",
    TelevisionSimple => "television-simple",
    Translate => "translate",
    Trash => "trash",
    TrendUp => "trend-up",
    UserCircleMinus => "user-circle-minus",
    UserSwitch => "user-switch",
    Warehouse => "warehouse",
    X => "x",
}

/// Where GPUI loads Cinevale's mark from (a circle running on into an alpha, drawn in the text colour).
pub const LOGO_PATH: &str = "images/logo.svg";
const LOGO: &[u8] = include_bytes!("../assets/images/logo.svg");

/// The app's assets for GPUI (`Application::with_assets`): the icons, by [`Icon::path`], and the logo.
#[derive(Debug, Clone, Copy, Default)]
pub struct Assets;

impl AssetSource for Assets {
    fn load(&self, path: &str) -> gpui::Result<Option<Cow<'static, [u8]>>> {
        if path == LOGO_PATH {
            return Ok(Some(Cow::Borrowed(LOGO)));
        }
        Ok(Icon::ALL
            .iter()
            .find(|i| i.path() == path)
            .map(|i| Cow::Borrowed(i.bytes())))
    }

    fn list(&self, path: &str) -> gpui::Result<Vec<SharedString>> {
        Ok(Icon::ALL
            .iter()
            .map(|i| i.path())
            .chain([LOGO_PATH])
            .filter(|p| p.starts_with(path))
            .map(SharedString::from)
            .collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_icon_loads_and_is_an_svg_drawn_in_the_text_colour() {
        for icon in Icon::ALL {
            let bytes = Assets.load(icon.path()).unwrap().unwrap();
            let text = std::str::from_utf8(&bytes).unwrap();
            assert!(text.starts_with("<svg"), "{icon:?}");
            // currentColor lets GPUI tint the icon with the text colour.
            assert!(text.contains("currentColor"), "{icon:?}");
        }
    }

    #[test]
    fn the_logo_loads_and_takes_the_text_colour() {
        let bytes = Assets.load(LOGO_PATH).unwrap().unwrap();
        assert!(std::str::from_utf8(&bytes).unwrap().contains("currentColor"));
    }

    #[test]
    fn unknown_paths_load_nothing() {
        assert!(Assets.load("icons/nope.svg").unwrap().is_none());
        assert!(Assets.load("../Cargo.toml").unwrap().is_none());
    }

    #[test]
    fn every_icon_file_in_the_folder_is_listed() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("assets/icons");
        let mut on_disk: Vec<String> = std::fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .filter(|n| {
                std::path::Path::new(n)
                    .extension()
                    .is_some_and(|e| e.eq_ignore_ascii_case("svg"))
            })
            .map(|n| format!("icons/{n}"))
            .collect();
        on_disk.sort();
        let mut listed: Vec<String> = Icon::ALL.iter().map(|i| i.path().to_owned()).collect();
        listed.sort();
        assert_eq!(listed, on_disk);
    }
}
