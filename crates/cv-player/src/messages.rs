//! Window ▸ Messages (VLC's Tools ▸ Messages): the app's most recent log lines, as the log file has them (scrubbed
//! of secrets and URL query values), newest at the bottom, updated as they come; Copy puts them all on the
//! clipboard. A window of its own, like the Adjustments window.
//!
//! Threads: the refresh task belongs to the window's view and ends with it.

use std::time::Duration;

use cv_ui::{FONT_FAMILY, Theme};
use gpui::{
    App, ClipboardItem, ClipboardKind, Context, FocusHandle, InteractiveElement, IntoElement, KeyDownEvent,
    ParentElement, Render, StatefulInteractiveElement as _, Styled, Task, Window, div, px,
};

/// The window's title.
pub const WINDOW_TITLE: &str = "Messages";
/// How often new lines are looked for.
const REFRESH: Duration = Duration::from_millis(500);

/// The Messages window's view.
pub struct MessagesWindow {
    focus: FocusHandle,
    lines: Vec<String>,
    seen: u64,
    _refresh: Task<()>,
}

impl MessagesWindow {
    /// The view, reading the lines now and looking for new ones every [`REFRESH`].
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let focus = cx.focus_handle();
        window.focus(&focus, cx);
        let refresh = cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(REFRESH).await;
                // The window closed: its view is gone, and so is this task's reason to run.
                if this.update(cx, MessagesWindow::refresh).is_err() {
                    break;
                }
            }
        });
        Self {
            focus,
            lines: cv_core::recent_log::lines(),
            seen: cv_core::recent_log::count(),
            _refresh: refresh,
        }
    }

    fn refresh(&mut self, cx: &mut Context<Self>) {
        let count = cv_core::recent_log::count();
        if count != self.seen {
            self.seen = count;
            self.lines = cv_core::recent_log::lines();
            cx.notify();
        }
    }

    fn copy(&self, cx: &mut App) {
        cx.write_clipboard(
            ClipboardKind::Standard,
            ClipboardItem::new_string(self.lines.join("\n")),
        );
        let n = self.lines.len();
        cv_app_api::notify_user(
            format!("Copied {n} {}.", if n == 1 { "message" } else { "messages" }),
            cx,
        );
    }
}

/// Closes the Messages window (Esc or Close).
pub fn close(window: &mut Window, cx: &mut App) {
    forget(window, cx);
    window.remove_window();
}

/// The window's elements leave the test hooks' record as it closes (also by its title bar's button).
pub fn forget(window: &mut Window, cx: &mut App) {
    #[cfg(feature = "test-hooks")]
    cv_ui::test_ids::forget_window(window.window_handle().window_id(), cx);
    #[cfg(not(feature = "test-hooks"))]
    let _ = (window, cx);
}

impl Render for MessagesWindow {
    #[cfg_attr(
        not(feature = "test-hooks"),
        allow(
            unused_variables,
            reason = "the window is read only for the test hooks' frame marker"
        )
    )]
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        #[cfg(feature = "test-hooks")]
        cv_ui::test_ids::begin_frame(window, cx);
        let t = *Theme::get(cx);
        let body = if self.lines.is_empty() {
            div()
                .text_color(t.player_text_secondary)
                .child("No messages yet.")
                .into_any_element()
        } else {
            div()
                .flex()
                .flex_col()
                .gap(px(2.))
                .children(self.lines.iter().map(|line| div().child(line.clone())))
                .into_any_element()
        };
        let button = |id: &'static str, text: &'static str| {
            cv_ui::tracked_div(id)
                .px(px(10.))
                .py(px(4.))
                .rounded(px(6.))
                .cursor_pointer()
                .bg(t.player_control_hover)
                .child(text)
        };
        cv_ui::tracked_div("player-messages")
            .track_focus(&self.focus)
            .on_key_down(cx.listener(|_, e: &KeyDownEvent, window, cx| {
                if e.keystroke.key == "escape" {
                    close(window, cx);
                }
            }))
            .size_full()
            .flex()
            .flex_col()
            .bg(t.page)
            .font_family(FONT_FAMILY)
            .text_size(t.font_small)
            .text_color(t.player_text)
            .child(
                div()
                    .id("player-messages-lines")
                    .flex_1()
                    .overflow_y_scroll()
                    .px(px(16.))
                    .py(px(12.))
                    .child(body),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .px(px(16.))
                    .py(px(10.))
                    .border_t_1()
                    .border_color(t.divider)
                    .child(
                        div()
                            .flex_1()
                            .text_color(t.player_text_secondary)
                            .child(match self.lines.len() {
                                1 => "The last line of the log".to_owned(),
                                n => format!("The last {n} lines of the log"),
                            }),
                    )
                    .child(button("player-messages-copy", "Copy").on_click(cx.listener(|view, _, _, cx| view.copy(cx))))
                    .child(button("player-messages-close", "Close").on_click(|_, window, cx| close(window, cx))),
            )
    }
}
