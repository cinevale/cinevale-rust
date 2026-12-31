//! A tooltip: a short line naming what's under the pointer, shown after GPUI's hover delay.

use gpui::{
    AnyView, App, AppContext as _, Context, IntoElement, ParentElement, Render, SharedString, Styled, Window, px,
};

use crate::assets::FONT_FAMILY;
use crate::test_ids::tracked_div;
use crate::theme::Theme;

/// A tooltip's view. Its element id is `tooltip`, so tests see it in the hooks' `elements`.
pub struct Tooltip {
    text: SharedString,
}

impl Tooltip {
    /// What `.tooltip(...)` takes, to show `text`.
    pub fn text(text: impl Into<SharedString>) -> impl Fn(&mut Window, &mut App) -> AnyView + 'static {
        let text = text.into();
        move |_, cx| cx.new(|_| Self { text: text.clone() }).into()
    }
}

impl Render for Tooltip {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = Theme::get(cx);
        tracked_div("tooltip")
            .px(px(8.))
            .py(px(4.))
            .rounded(px(6.))
            .bg(t.surface)
            .border_1()
            .border_color(t.divider)
            .text_color(t.text_primary)
            .font_family(FONT_FAMILY)
            .text_size(t.font_small)
            .child(self.text.clone())
    }
}
