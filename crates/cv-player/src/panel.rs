//! The playlist panel (View ▸ Show Playlist): the queue down the right of the picture, the playing item marked; a
//! click plays an item, × takes it out.

use cv_ui::{FONT_FAMILY, Icon, Theme, faded, icon};
use gpui::{
    AnyElement, Context, InteractiveElement, IntoElement, MouseButton, ParentElement, SharedString,
    StatefulInteractiveElement as _, Styled, div, px,
};

use crate::core::PlayerCore;
use crate::playlist::Playlist;

/// The panel, laid over the picture's right edge between the header (`top`) and the bar (`bottom`).
pub fn render(playlist: &Playlist, top: f32, bottom: f32, cx: &mut Context<PlayerCore>) -> AnyElement {
    let t = *Theme::get(cx);
    let mut list = div()
        .id("player-playlist-items")
        .flex()
        .flex_col()
        .flex_1()
        .overflow_y_scroll();
    if playlist.items().is_empty() {
        list = list.child(
            div()
                .px(px(14.))
                .py(px(10.))
                .text_color(faded(t.player_text, 0.6))
                .child("Nothing queued. Open a file, a folder or a link."),
        );
    }
    for (n, entry) in playlist.items().iter().enumerate() {
        let playing = playlist.current() == Some(n);
        list = list.child(
            cv_ui::tracked_div(SharedString::from(format!("player-playlist-{n}")))
                .flex()
                .items_center()
                .gap(px(8.))
                .px(px(12.))
                .py(px(6.))
                .cursor_pointer()
                .hover(|s| s.bg(t.player_control_hover))
                .when_playing(playing, t.accent)
                .child(
                    div()
                        .size(px(14.))
                        .flex_none()
                        .children(playing.then(|| icon(Icon::Play, px(12.), t.player_text))),
                )
                .child(
                    div()
                        .flex_1()
                        .overflow_hidden()
                        .text_ellipsis()
                        .whitespace_nowrap()
                        .child(entry.title()),
                )
                .child(
                    cv_ui::tracked_div(SharedString::from(format!("player-playlist-remove-{n}")))
                        .flex_none()
                        .p(px(2.))
                        .rounded(px(4.))
                        .hover(|s| s.bg(t.player_control_hover))
                        .child(icon(Icon::X, px(12.), faded(t.player_text, 0.7)))
                        .on_click(cx.listener(move |core, _, _, cx| {
                            cx.stop_propagation();
                            core.edit_playlist(|p| p.remove(n), cx);
                        })),
                )
                .on_click(cx.listener(move |core, _, _, cx| core.play_entry(n, cx))),
        );
    }
    div()
        .id("player-playlist")
        .absolute()
        .top(px(top))
        .right(px(0.))
        .bottom(px(bottom))
        .w(px(300.))
        .flex()
        .flex_col()
        // Nearly opaque: a list read over a bright picture.
        .bg(gpui::Rgba {
            a: 0.9,
            ..t.player_scrim_bottom
        })
        .border_l_1()
        .border_color(faded(t.player_text, 0.1))
        .font_family(FONT_FAMILY)
        .text_size(t.font_small)
        .text_color(t.player_text)
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .child(
            div()
                .px(px(14.))
                .py(px(10.))
                .text_size(t.font_body)
                .child(format!("Playlist · {}", items_text(playlist.items().len()))),
        )
        .child(list)
        .into_any_element()
}

/// "1 item", "3 items" (counts spelled per number, AGENTS.md section 12).
fn items_text(n: usize) -> String {
    if n == 1 {
        "1 item".to_owned()
    } else {
        format!("{n} items")
    }
}

/// The playing row's mark.
trait PlayingLook {
    fn when_playing(self, playing: bool, accent: gpui::Rgba) -> Self;
}

impl PlayingLook for gpui::Stateful<gpui::Div> {
    fn when_playing(self, playing: bool, accent: gpui::Rgba) -> Self {
        if playing { self.bg(faded(accent, 0.25)) } else { self }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn counts_are_spelled_per_number() {
        assert_eq!(super::items_text(1), "1 item");
        assert_eq!(super::items_text(0), "0 items");
        assert_eq!(super::items_text(12), "12 items");
    }
}
