//! The pause screen (`Main.qml:292`, `PlayerView.qml:68-70`): after the player has been paused and left alone for its
//! delay, the picture darkens and the card for what's playing shows at the bottom left: the logo (or the title), the
//! episode, the facts, and the overview. Any touch takes it away.

use cv_app_api::player::PauseCard;
use cv_ui::{FONT_FAMILY, Theme, faded};
use gpui::{
    AnyElement, Context, FontWeight, IntoElement, ObjectFit, ParentElement, Styled, StyledImage as _, div, img,
    linear_color_stop, linear_gradient, px,
};

use crate::core::PlayerCore;

/// The overlay for `card`, over the picture and under the controls.
pub fn render(card: &PauseCard, cx: &mut Context<PlayerCore>) -> AnyElement {
    let t = *Theme::get(cx);
    let heading = match &card.logo {
        Some(logo) => img(logo.clone())
            .max_h(px(120.))
            .max_w(px(420.))
            .object_fit(ObjectFit::Contain)
            .into_any_element(),
        None => div()
            .text_size(px(40.))
            .font_weight(FontWeight::BOLD)
            .child(card.title.clone())
            .into_any_element(),
    };
    let mut text = div()
        .flex()
        .flex_col()
        .gap(px(10.))
        .max_w(px(640.))
        .child(heading)
        .children(
            card.episode
                .clone()
                .map(|e| div().text_size(px(20.)).font_weight(FontWeight::SEMIBOLD).child(e)),
        );
    if !card.facts.is_empty() {
        text = text.child(
            div()
                .text_size(t.font_body)
                .text_color(faded(t.player_text, 0.8))
                .child(card.facts.join(" · ")),
        );
    }
    if let Some(description) = &card.description {
        text = text.child(
            div()
                .text_size(t.font_body)
                .line_height(px(22.))
                .text_color(faded(t.player_text, 0.85))
                .line_clamp(4)
                .child(description.clone()),
        );
    }
    cv_ui::tracked_div("player-pause-screen")
        .absolute()
        .inset_0()
        .flex()
        .flex_col()
        .justify_end()
        .p(px(64.))
        .bg(linear_gradient(
            0.,
            linear_color_stop(faded(gpui::black().into(), 0.85), 0.),
            linear_color_stop(faded(gpui::black().into(), 0.45), 1.),
        ))
        .font_family(FONT_FAMILY)
        .text_color(t.player_text)
        .child(text)
        .into_any_element()
}
