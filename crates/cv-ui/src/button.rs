//! Buttons and icons. Each returns a GPUI element styled from the [`Theme`]; the caller adds `.on_click(...)`.

use gpui::{
    App, Div, ElementId, FontWeight, InteractiveElement, ParentElement, Pixels, Rgba, Role, SharedString, Stateful,
    StatefulInteractiveElement as _, Styled, Svg, div, px, svg,
};

use crate::assets::{FONT_FAMILY, Icon};
use crate::test_ids::tracked_div;
use crate::theme::{Theme, faded};
use crate::tooltip::Tooltip;

/// What a button does, which decides its look.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ButtonKind {
    /// The main action on a screen: a white pill ("Play").
    Primary,
    /// Other actions: a translucent pill ("Details").
    Secondary,
    /// Destructive actions: a red pill ("Delete").
    Danger,
}

impl ButtonKind {
    /// Fill, fill under the pointer, text.
    fn colours(self, t: &Theme) -> (Rgba, Rgba, Rgba) {
        match self {
            Self::Primary => (t.accent, t.accent_hover, t.on_accent),
            Self::Secondary => (t.surface, t.control_hover, t.text_primary),
            Self::Danger => (t.danger_fill, t.danger_fill_hover, t.player_text),
        }
    }
}

/// A pill button with a label and, optionally, an icon before it.
#[must_use]
pub fn button(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    icon_before: Option<Icon>,
    kind: ButtonKind,
    cx: &App,
) -> Stateful<Div> {
    let t = Theme::get(cx);
    let (bg, hover, fg) = kind.colours(t);
    let label = label.into();
    let mut b = tracked_div(id)
        .role(Role::Button)
        .aria_label(label.clone())
        .h(t.button_height)
        .px(px(18.))
        .flex()
        .flex_row()
        .items_center()
        .gap(px(8.))
        .rounded_full()
        .bg(bg)
        .text_color(fg)
        .font_family(FONT_FAMILY)
        .text_size(t.font_body)
        .font_weight(FontWeight::SEMIBOLD)
        .cursor_pointer()
        .hover(move |s| s.bg(hover));
    // A secondary pill is the surface colour, set off from the page by a faint outline.
    if kind == ButtonKind::Secondary {
        b = b.border_1().border_color(t.divider);
    }
    if let Some(i) = icon_before {
        b = b.child(icon(i, px(16.), fg));
    }
    b.child(label)
}

/// How big a round icon button is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IconButtonSize {
    /// The usual size (32 px).
    Normal,
    /// The header drawer's size (42 px).
    Large,
}

/// A round button showing one icon. `label` says what it does: it's the button's name for screen readers and its
/// tooltip (an icon alone says nothing to someone who can't see it, and little to someone new).
#[must_use]
pub fn icon_button(
    id: impl Into<ElementId>,
    which: Icon,
    size: IconButtonSize,
    label: impl Into<SharedString>,
    cx: &App,
) -> Stateful<Div> {
    let t = Theme::get(cx);
    let (diameter, glyph) = match size {
        IconButtonSize::Normal => (t.icon_button, t.icon),
        IconButtonSize::Large => (t.icon_button_large, px(22.)),
    };
    let hover = t.control_hover;
    tracked_div(id)
        .size(diameter)
        .flex()
        .items_center()
        .justify_center()
        .rounded_full()
        .bg(t.surface)
        .border_1()
        .border_color(t.divider)
        .cursor_pointer()
        .hover(move |s| s.bg(hover))
        .child(icon(which, glyph, t.text_primary))
        .named(label)
}

/// A flat control in the player's bar: a white icon with no disc, a faint round highlight under the pointer.
/// `label` as for [`icon_button`].
#[must_use]
pub fn bar_button(
    id: impl Into<ElementId>,
    which: Icon,
    glyph: Pixels,
    label: impl Into<SharedString>,
    cx: &App,
) -> Stateful<Div> {
    let shown = icon(which, glyph, Theme::get(cx).player_text);
    bar_button_showing(id, shown, glyph, label, cx)
}

/// A [`bar_button`] showing `shown`, an icon `glyph` big the caller coloured or turned (the record button's red,
/// the caret turned over while its row shows).
#[must_use]
pub fn bar_button_showing(
    id: impl Into<ElementId>,
    shown: Svg,
    glyph: Pixels,
    label: impl Into<SharedString>,
    cx: &App,
) -> Stateful<Div> {
    let hover = Theme::get(cx).player_control_hover;
    tracked_div(id)
        .size(glyph + px(14.))
        .flex()
        .items_center()
        .justify_center()
        .rounded_full()
        .cursor_pointer()
        .hover(move |s| s.bg(hover))
        .child(shown)
        .named(label)
}

/// A switch (on or off) with its label beside it, for Settings: the whole row is the click target. The caller adds
/// `.on_click(...)` to flip it. Screen readers get a switch named `label`, saying whether it's on.
#[must_use]
pub fn switch(id: impl Into<ElementId>, on: bool, label: impl Into<SharedString>, cx: &App) -> Stateful<Div> {
    let t = Theme::get(cx);
    let label = label.into();
    let (track, knob_at) = if on { (t.accent, px(18.)) } else { (t.divider, px(2.)) };
    tracked_div(id)
        .role(Role::Switch)
        .aria_label(label.clone())
        .aria_toggled(if on { gpui::Toggled::True } else { gpui::Toggled::False })
        .flex()
        .items_center()
        .gap(px(10.))
        .cursor_pointer()
        .child(
            div()
                .relative()
                .flex_none()
                .w(px(36.))
                .h(px(20.))
                .rounded_full()
                .bg(track)
                .child(
                    div()
                        .absolute()
                        .top(px(2.))
                        .left(knob_at)
                        .size(px(16.))
                        .rounded_full()
                        .bg(if on { t.on_accent } else { t.text_primary }),
                ),
        )
        .child(
            // Shrinks and wraps in a narrow column (the room dock) rather than running past its edge.
            div()
                .flex_1()
                .min_w_0()
                .text_size(t.font_body)
                .text_color(t.text_primary)
                .font_family(FONT_FAMILY)
                .child(label),
        )
}

/// A flat control over the video showing `text` (a speed, "1.5×") instead of an icon, as tall as a [`bar_button`]
/// with a `glyph`-sized icon. `label` as for [`icon_button`].
#[must_use]
pub fn text_bar_button(
    id: impl Into<ElementId>,
    text: impl Into<SharedString>,
    glyph: Pixels,
    label: impl Into<SharedString>,
    cx: &App,
) -> Stateful<Div> {
    let t = Theme::get(cx);
    let hover = t.player_control_hover;
    tracked_div(id)
        .h(glyph + px(14.))
        .px(px(8.))
        .flex()
        .items_center()
        .justify_center()
        .rounded_full()
        .cursor_pointer()
        .hover(move |s| s.bg(hover))
        .text_size(t.font_small)
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(t.player_text)
        .child(text.into())
        .named(label)
}

/// The main control of a floating panel: a dark icon on a white disc `glyph` × 2 wide. `label` as for
/// [`icon_button`].
#[must_use]
pub fn disc_button(
    id: impl Into<ElementId>,
    which: Icon,
    glyph: Pixels,
    label: impl Into<SharedString>,
    cx: &App,
) -> Stateful<Div> {
    let t = Theme::get(cx);
    let hover = faded(t.player_text, 0.85);
    tracked_div(id)
        .size(glyph * 2.)
        .flex()
        .items_center()
        .justify_center()
        .rounded_full()
        .bg(t.player_text)
        .cursor_pointer()
        .hover(move |s| s.bg(hover))
        .child(icon(which, glyph, gpui::black()))
        .named(label)
}

/// A round control over the video: a white icon on a dark, see-through disc. `label` as for [`icon_button`].
#[must_use]
pub fn player_button(
    id: impl Into<ElementId>,
    which: Icon,
    diameter: Pixels,
    label: impl Into<SharedString>,
    cx: &App,
) -> Stateful<Div> {
    let t = Theme::get(cx);
    let hover = t.player_control_hover;
    tracked_div(id)
        .size(diameter)
        .flex()
        .items_center()
        .justify_center()
        .rounded_full()
        .bg(t.player_control)
        .cursor_pointer()
        .hover(move |s| s.bg(hover))
        .child(icon(which, diameter * 0.5, t.player_text))
        .named(label)
}

/// Gives an icon-only button its name: the button role, the name for screen readers, and the same text as tooltip.
trait Named {
    fn named(self, label: impl Into<SharedString>) -> Self;
}

impl Named for Stateful<Div> {
    fn named(self, label: impl Into<SharedString>) -> Self {
        let label = label.into();
        self.role(Role::Button)
            .aria_label(label.clone())
            .tooltip(Tooltip::text(label))
    }
}

/// The player's progress bar: the track, what's buffered ahead and what's played, each a share of the whole (clamped
/// to 0–1).
#[must_use]
pub fn progress_bar(played: f32, buffered: f32, cx: &App) -> Div {
    let t = Theme::get(cx);
    let share = |v: f32| gpui::relative(if v.is_finite() { v.clamp(0., 1.) } else { 0. });
    div()
        .relative()
        .w_full()
        .h(px(4.))
        .rounded_full()
        .bg(t.progress_track)
        .child(
            div()
                .absolute()
                .left_0()
                .top_0()
                .h_full()
                .w(share(buffered))
                .rounded_full()
                .bg(t.progress_buffered),
        )
        .child(
            div()
                .absolute()
                .left_0()
                .top_0()
                .h_full()
                .w(share(played))
                .rounded_full()
                .bg(t.progress_played),
        )
}

/// Cinevale's mark at `size`, in the text colour.
#[must_use]
pub fn logo(size: Pixels, cx: &App) -> Svg {
    svg()
        .path(crate::assets::LOGO_PATH)
        .size(size)
        .flex_none()
        .text_color(Theme::get(cx).text_primary)
}

/// An icon at `size`, drawn in `color`.
#[must_use]
pub fn icon(which: Icon, size: Pixels, color: impl Into<gpui::Hsla>) -> Svg {
    svg().path(which.path()).size(size).flex_none().text_color(color.into())
}
