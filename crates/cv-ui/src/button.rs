//! Buttons and icons. Each returns a GPUI element styled from the [`Theme`]; the caller adds `.on_click(...)`.

use gpui::{
    App, Div, ElementId, FontWeight, InteractiveElement, ParentElement, Pixels, Rgba, SharedString, Stateful, Styled,
    Svg, div, px, svg,
};

use crate::assets::{FONT_FAMILY, Icon};
use crate::theme::Theme;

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
    fn colours(self, t: &Theme) -> (Rgba, Rgba, Rgba) {
        match self {
            Self::Primary => (t.accent, t.accent_hover, t.on_accent),
            Self::Secondary => (t.control, t.control_hover, t.text_primary),
            Self::Danger => (t.danger, t.accent_hover, t.on_accent),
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
    let mut b = div()
        .id(id)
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
    if let Some(i) = icon_before {
        b = b.child(icon(i, px(16.), fg));
    }
    b.child(label.into())
}

/// How big a round icon button is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IconButtonSize {
    /// The usual size (32 px).
    Normal,
    /// The header drawer's size (42 px).
    Large,
}

/// A round button showing one icon.
#[must_use]
pub fn icon_button(id: impl Into<ElementId>, which: Icon, size: IconButtonSize, cx: &App) -> Stateful<Div> {
    let t = Theme::get(cx);
    let (diameter, glyph) = match size {
        IconButtonSize::Normal => (t.icon_button, t.icon),
        IconButtonSize::Large => (t.icon_button_large, px(22.)),
    };
    let hover = t.control_hover;
    div()
        .id(id)
        .size(diameter)
        .flex()
        .items_center()
        .justify_center()
        .rounded_full()
        .bg(t.control)
        .cursor_pointer()
        .hover(move |s| s.bg(hover))
        .child(icon(which, glyph, t.text_primary))
}

/// An icon at `size`, drawn in `color`.
#[must_use]
pub fn icon(which: Icon, size: Pixels, color: impl Into<gpui::Hsla>) -> Svg {
    svg().path(which.path()).size(size).flex_none().text_color(color.into())
}
