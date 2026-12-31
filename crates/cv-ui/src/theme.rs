//! Every colour, size and timing the UI uses, in one place. Screens read the [`Theme`] global; nothing else writes
//! a colour or a size.
//!
//! The look follows the design reference's approach (`communications/plans/app/README.md`, "Look and feel"): white
//! text, a white pill for the main action, translucent surfaces over the page, which is a gradient from deep indigo
//! to dark blue-grey. Sizes and type keep the Qt theme's values (`Theme.qml`).

use std::time::Duration;

use gpui::{App, Background, Global, Hsla, Pixels, Rgba, linear_color_stop, linear_gradient, px};

/// The app's colours and measures.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Theme {
    /// The page gradient's colour at the top.
    pub page_top: Rgba,
    /// The page gradient's colour from [`Theme::page_fade_end`] to the bottom.
    pub page_bottom: Rgba,
    /// Where (0–1 of the height) the page gradient reaches [`Theme::page_bottom`].
    pub page_fade_end: f32,
    /// Raised surfaces over the page: cards, the dialog, menus.
    pub surface: Rgba,
    /// Controls at rest (a secondary button, a field).
    pub control: Rgba,
    /// Controls under the pointer.
    pub control_hover: Rgba,
    /// Lines between things.
    pub divider: Rgba,
    /// The dark layer behind a dialog.
    pub scrim: Rgba,
    /// Main text.
    pub text_primary: Rgba,
    /// Secondary text (meta lines, labels).
    pub text_secondary: Rgba,
    /// Least important text (hints, counts).
    pub text_tertiary: Rgba,
    /// The main action's fill: the white pill.
    pub accent: Rgba,
    /// Text and icons on the accent.
    pub on_accent: Rgba,
    /// The accent under the pointer.
    pub accent_hover: Rgba,
    /// The highlight colour (the Qt theme's mint): progress, live marks, the focus ring.
    pub highlight: Rgba,
    /// Errors and destructive actions.
    pub danger: Rgba,

    /// Small text (meta, counts).
    pub font_small: Pixels,
    /// Body text.
    pub font_body: Pixels,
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
        page_top: rgb_const(0x1e_1b4b),
        page_bottom: rgb_const(0x11_1827),
        page_fade_end: 0.6,
        surface: rgba_const(0x1b_1e30f2),
        control: rgba_const(0xff_ffff1f),
        control_hover: rgba_const(0xff_ffff33),
        divider: rgba_const(0xff_ffff1f),
        scrim: rgba_const(0x00_0000a6),
        text_primary: rgb_const(0xed_eded),
        text_secondary: rgba_const(0xed_ededb3),
        text_tertiary: rgba_const(0xed_eded80),
        accent: rgb_const(0xff_ffff),
        on_accent: rgb_const(0x11_1827),
        accent_hover: rgb_const(0xd9_d9de),
        highlight: rgb_const(0x45_ffbc),
        danger: rgb_const(0xff_8a80),

        font_small: px(12.),
        font_body: px(14.),
        font_title: px(24.),
        font_hero: px(40.),

        radius_tile: px(8.),
        radius_panel: px(12.),
        icon_button: px(32.),
        icon_button_large: px(42.),
        icon: px(18.),
        button_height: px(36.),
        header_height: px(72.),
        margin: px(24.),
        row_gap: px(36.),
        gap: px(12.),

        toast_time: Duration::from_secs(5),
        motion: Duration::from_millis(250),
    };

    /// The page's background: the gradient from [`Theme::page_top`] to [`Theme::page_bottom`].
    #[must_use]
    pub fn page_background(&self) -> Background {
        linear_gradient(
            180.,
            linear_color_stop(self.page_top, 0.),
            linear_color_stop(self.page_bottom, self.page_fade_end),
        )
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
    fn text_is_readable_on_the_page_and_the_accent() {
        let t = Theme::DARK;
        // WCAG AA asks 4.5:1 for body text; checked against both ends of the page gradient.
        for page in [t.page_top, t.page_bottom] {
            assert!(
                contrast(t.text_primary, page) >= 7.0,
                "{}",
                contrast(t.text_primary, page)
            );
            assert!(contrast(t.highlight, page) >= 4.5);
            assert!(contrast(t.danger, page) >= 4.5);
        }
        assert!(contrast(t.on_accent, t.accent) >= 7.0);
        assert!(contrast(t.on_accent, t.accent_hover) >= 4.5);
    }
}
