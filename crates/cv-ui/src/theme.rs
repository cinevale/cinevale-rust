//! Every colour, size and timing the UI uses, in one place. Screens read the [`Theme`] global; nothing else writes
//! a colour or a size.
//!
//! The colours are the design reference's scheme (`communications/plans/app/README.md`, "Look and feel"): a
//! near-black page, a slightly lighter surface, near-white text, a near-white pill for the main action, faint white
//! outlines, and a monochrome player (white controls on black scrims). Type keeps the Qt theme's values.

use std::time::Duration;

use gpui::{App, Background, Global, Hsla, Pixels, Rgba, px, solid_background};

/// The app's colours and measures.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Theme {
    /// The page behind everything.
    pub page: Rgba,
    /// Raised surfaces: cards, the dialog, menus, a secondary button, a field.
    pub surface: Rgba,
    /// A secondary control under the pointer.
    pub control_hover: Rgba,
    /// Faint outlines around surfaces, and lines between things.
    pub divider: Rgba,
    /// The dark layer behind a dialog.
    pub scrim: Rgba,
    /// Main text.
    pub text_primary: Rgba,
    /// Secondary text (meta lines, labels).
    pub text_secondary: Rgba,
    /// Least important text (hints, placeholders, counts).
    pub text_tertiary: Rgba,
    /// The main action's fill: the near-white pill.
    pub accent: Rgba,
    /// Text and icons on the accent.
    pub on_accent: Rgba,
    /// The accent under the pointer.
    pub accent_hover: Rgba,
    /// The focus ring, the text cursor and selections.
    pub highlight: Rgba,
    /// Error text.
    pub danger: Rgba,
    /// A destructive action's fill (with white text).
    pub danger_fill: Rgba,
    /// A destructive action under the pointer.
    pub danger_fill_hover: Rgba,

    /// Player: the scrim fading down from the top edge (behind the title).
    pub player_scrim_top: Rgba,
    /// Player: the scrim fading up from the bottom edge (behind the controls).
    pub player_scrim_bottom: Rgba,
    /// Player: round controls over the picture.
    pub player_control: Rgba,
    /// Player: a round control under the pointer.
    pub player_control_hover: Rgba,
    /// Player: text and icons over the picture.
    pub player_text: Rgba,
    /// Player: secondary text over the picture (times, the meta line).
    pub player_text_secondary: Rgba,
    /// Player: the progress bar's track.
    pub progress_track: Rgba,
    /// Player: what's buffered ahead.
    pub progress_buffered: Rgba,
    /// Player: what's played.
    pub progress_played: Rgba,

    /// Small text (meta, counts).
    pub font_small: Pixels,
    /// Body text.
    pub font_body: Pixels,
    /// The app's name in the header, sized to sit with its round buttons.
    pub font_header: Pixels,
    /// Page titles.
    pub font_title: Pixels,
    /// Hero titles.
    pub font_hero: Pixels,

    /// Tiles and cards.
    pub radius_tile: Pixels,
    /// Dialogs and menus.
    pub radius_panel: Pixels,
    /// A round icon button.
    pub icon_button: Pixels,
    /// A large round icon button (the header's drawer).
    pub icon_button_large: Pixels,
    /// An icon inside a button.
    pub icon: Pixels,
    /// A button's height.
    pub button_height: Pixels,
    /// The header's height.
    pub header_height: Pixels,
    /// The page's side margin.
    pub margin: Pixels,
    /// The gap between rows on a page.
    pub row_gap: Pixels,
    /// The gap between items in a row.
    pub gap: Pixels,

    /// How long a toast stays.
    pub toast_time: Duration,
    /// The standard animation time.
    pub motion: Duration,
}

impl Theme {
    /// The dark theme: the only one for now; others are palettes of the same fields.
    pub const DARK: Self = Self {
        page: rgb_const(0x0e_0f12),
        surface: rgb_const(0x15_171c),
        control_hover: rgba_const(0xed_eded1f),
        divider: rgba_const(0xff_ffff1f),
        scrim: rgba_const(0x00_0000b3),
        text_primary: rgb_const(0xed_eded),
        text_secondary: rgba_const(0xed_eded99),
        text_tertiary: rgba_const(0xed_eded66),
        accent: rgb_const(0xed_eded),
        on_accent: rgb_const(0x0e_0f12),
        accent_hover: rgba_const(0xed_edede0),
        highlight: rgb_const(0xed_eded),
        danger: rgb_const(0xff_8a80),
        danger_fill: rgb_const(0xb3_261e),
        danger_fill_hover: rgba_const(0xb3_261ee0),

        player_scrim_top: rgba_const(0x00_0000b3),
        player_scrim_bottom: rgba_const(0x00_0000bf),
        player_control: rgba_const(0x00_0000a6),
        player_control_hover: rgba_const(0x26_2626cc),
        player_text: rgb_const(0xff_ffff),
        player_text_secondary: rgba_const(0xff_ffffb3),
        progress_track: rgba_const(0xff_ffff33),
        progress_buffered: rgba_const(0xff_ffff59),
        progress_played: rgb_const(0xff_ffff),

        font_small: px(12.),
        font_body: px(14.),
        font_header: px(16.),
        font_title: px(24.),
        font_hero: px(40.),

        radius_tile: px(8.),
        radius_panel: px(12.),
        icon_button: px(32.),
        icon_button_large: px(42.),
        icon: px(18.),
        button_height: px(44.),
        header_height: px(72.),
        margin: px(24.),
        row_gap: px(36.),
        gap: px(12.),

        toast_time: Duration::from_secs(5),
        motion: Duration::from_millis(250),
    };

    /// The page's background.
    #[must_use]
    pub fn page_background(&self) -> Background {
        solid_background(self.page)
    }

    /// The theme in use.
    #[must_use]
    pub fn get(cx: &App) -> &Self {
        cx.global::<Self>()
    }
}

impl Global for Theme {}

/// `rgb` usable in a `const` (GPUI's isn't).
const fn rgb_const(hex: u32) -> Rgba {
    rgba_const((hex << 8) | 0xff)
}

/// `rgba` usable in a `const`.
#[allow(clippy::cast_precision_loss, reason = "each channel is 0–255, exact in f32")]
const fn rgba_const(hex: u32) -> Rgba {
    Rgba {
        r: ((hex >> 24) & 0xff) as f32 / 255.,
        g: ((hex >> 16) & 0xff) as f32 / 255.,
        b: ((hex >> 8) & 0xff) as f32 / 255.,
        a: (hex & 0xff) as f32 / 255.,
    }
}

/// A colour with a different opacity (for hover and disabled states).
#[must_use]
pub fn faded(color: Rgba, opacity: f32) -> Hsla {
    Hsla::from(color).opacity(opacity)
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{rgb, rgba};

    #[test]
    fn const_colours_match_gpuis() {
        assert_eq!(rgb_const(0x45_ffbc), rgb(0x45_ffbc));
        assert_eq!(rgba_const(0xff_ffff1f), rgba(0xff_ffff1f));
    }

    /// WCAG relative luminance and contrast ratio.
    fn contrast(a: Rgba, b: Rgba) -> f32 {
        let lum = |c: Rgba| {
            let ch = |v: f32| {
                if v <= 0.039_28 {
                    v / 12.92
                } else {
                    ((v + 0.055) / 1.055).powf(2.4)
                }
            };
            0.2126 * ch(c.r) + 0.7152 * ch(c.g) + 0.0722 * ch(c.b)
        };
        let (x, y) = (lum(a), lum(b));
        (x.max(y) + 0.05) / (x.min(y) + 0.05)
    }

    #[test]
    fn text_is_readable_on_the_page_the_surfaces_and_the_fills() {
        let t = Theme::DARK;
        let white = rgb(0xff_ffff);
        // WCAG AA asks 4.5:1 for body text.
        for back in [t.page, t.surface] {
            assert!(
                contrast(t.text_primary, back) >= 7.0,
                "{}",
                contrast(t.text_primary, back)
            );
            assert!(contrast(t.danger, back) >= 4.5);
        }
        assert!(contrast(t.on_accent, t.accent) >= 7.0);
        assert!(
            contrast(white, t.danger_fill) >= 4.5,
            "{}",
            contrast(white, t.danger_fill)
        );
        // Player text over the darkest part of its bottom scrim on a black frame.
        assert!(contrast(t.player_text, t.page) >= 7.0);
    }
}
