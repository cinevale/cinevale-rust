//! When the controls hide, when the pause screen may show, and where the mini player sits.

/// Whether the controls hide when the [`crate::limits::CONTROLS_HIDE`] timer fires: only while playing, not
/// casting, the pointer off the bar and no list open (`PlayerView.qml:175-179`).
#[must_use]
#[allow(
    clippy::fn_params_excessive_bools,
    reason = "one flag per condition, as the rule reads"
)]
pub fn controls_hide(playing: bool, casting: bool, bar_hovered: bool, lists_open: bool) -> bool {
    playing && !casting && !bar_hovered && !lists_open
}

/// What decides whether the pause screen may show (`PlayerView.qml:68-70`).
#[allow(clippy::struct_excessive_bools, reason = "one flag per condition, as the rule reads")]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct PauseScreen {
    /// A feature supplies the card (with `media-library`).
    pub has_card: bool,
    /// Turned on in Settings.
    pub enabled: bool,
    /// The full player, not the mini one.
    pub full: bool,
    /// The player is showing.
    pub shown: bool,
    /// Playing on a TV.
    pub casting: bool,
    /// Something is open.
    pub loaded: bool,
    /// Paused.
    pub paused: bool,
    /// An open is under way.
    pub opening: bool,
    /// A pick list, the Open dialog or the error dialog is open over the video.
    pub something_open: bool,
}

impl PauseScreen {
    /// Whether the pause screen may show (after its delay, untouched).
    #[must_use]
    pub fn eligible(&self) -> bool {
        self.has_card
            && self.enabled
            && self.full
            && self.shown
            && !self.casting
            && self.loaded
            && self.paused
            && !self.opening
            && !self.something_open
    }
}

/// The mini player's place on the stage, in pixels.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MiniFrame {
    /// Left edge.
    pub x: f32,
    /// Top edge.
    pub y: f32,
    /// Width.
    pub width: f32,
    /// Height (16:9).
    pub height: f32,
}

/// Where the mini player sits on a `stage_width` × `stage_height` stage: 30 % of the width within
/// [`crate::limits::MINI_WIDTH`], 16:9; in the bottom right corner `margin` from the edges until dragged, then where
/// it was dragged to, kept on the stage and below the header (`Main.qml:387-394`).
#[must_use]
pub fn mini_frame(
    stage_width: f32,
    stage_height: f32,
    dragged_to: Option<(f32, f32)>,
    margin: f32,
    header_height: f32,
) -> MiniFrame {
    let (min, max) = crate::limits::MINI_WIDTH;
    let width = (stage_width * 0.3).clamp(min, max);
    let height = width * 9.0 / 16.0;
    let (x, y) = match dragged_to {
        None => (stage_width - width - margin, stage_height - height - margin),
        Some((x, y)) => (
            x.min(stage_width - width).max(0.0),
            y.min(stage_height - height).max(header_height),
        ),
    };
    MiniFrame { x, y, width, height }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn controls_hide_only_while_playing_untouched() {
        assert!(controls_hide(true, false, false, false));
        assert!(!controls_hide(false, false, false, false), "paused");
        assert!(!controls_hide(true, true, false, false), "casting");
        assert!(!controls_hide(true, false, true, false), "pointer on the bar");
        assert!(!controls_hide(true, false, false, true), "a list open");
    }

    #[test]
    fn the_pause_screen_needs_every_condition() {
        let all = PauseScreen {
            has_card: true,
            enabled: true,
            full: true,
            shown: true,
            casting: false,
            loaded: true,
            paused: true,
            opening: false,
            something_open: false,
        };
        assert!(all.eligible());
        for broken in [
            PauseScreen { has_card: false, ..all },
            PauseScreen { enabled: false, ..all },
            PauseScreen { full: false, ..all },
            PauseScreen { shown: false, ..all },
            PauseScreen { casting: true, ..all },
            PauseScreen { loaded: false, ..all },
            PauseScreen { paused: false, ..all },
            PauseScreen { opening: true, ..all },
            PauseScreen {
                something_open: true,
                ..all
            },
        ] {
            assert!(!broken.eligible(), "{broken:?}");
        }
    }

    #[test]
    fn the_mini_player_sizes_and_stays_on_the_stage() {
        let f = mini_frame(1280.0, 720.0, None, 16.0, 56.0);
        assert_eq!((f.width, f.height), (384.0, 216.0));
        assert_eq!((f.x, f.y), (1280.0 - 384.0 - 16.0, 720.0 - 216.0 - 16.0));
        assert_eq!(
            mini_frame(600.0, 400.0, None, 16.0, 56.0).width,
            240.0,
            "never narrower"
        );
        assert_eq!(mini_frame(3000.0, 2000.0, None, 16.0, 56.0).width, 400.0, "never wider");
        let dragged = mini_frame(1280.0, 720.0, Some((-50.0, 0.0)), 16.0, 56.0);
        assert_eq!((dragged.x, dragged.y), (0.0, 56.0), "on the stage, below the header");
        let dragged = mini_frame(1280.0, 720.0, Some((5000.0, 5000.0)), 16.0, 56.0);
        assert_eq!((dragged.x, dragged.y), (1280.0 - 384.0, 720.0 - 216.0));
    }
}
