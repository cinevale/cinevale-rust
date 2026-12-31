//! Toasts: short messages at the bottom of the window ("Saved.", "Couldn't reach TMDB."), one at a time, each for
//! [`Theme::toast_time`], or until the user closes it.
//!
//! The rules live in [`ToastQueue`] (plain Rust, tested without a window); [`Toasts`] shows it in GPUI.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use gpui::{
    Context, FontWeight, IntoElement, ParentElement, Render, SharedString, StatefulInteractiveElement as _, Styled,
    Task, Window, div, px,
};

use crate::assets::{FONT_FAMILY, Icon};
use crate::button::{IconButtonSize, icon_button};
use crate::theme::Theme;

/// The most messages waiting behind the one showing. When full, the oldest waiting one is dropped: newer news
/// matters more, and a burst of errors mustn't queue for minutes.
pub const MAX_WAITING: usize = 8;

/// One toast at a time, the rest waiting in order.
#[derive(Debug, Clone)]
pub struct ToastQueue {
    showing: Option<(SharedString, Instant)>,
    waiting: VecDeque<SharedString>,
    time: Duration,
}

impl ToastQueue {
    /// An empty queue whose toasts each show for `time`.
    #[must_use]
    pub fn new(time: Duration) -> Self {
        Self {
            showing: None,
            waiting: VecDeque::new(),
            time,
        }
    }

    /// Adds a message. The same message as the one showing, or the last waiting, isn't repeated.
    pub fn push(&mut self, message: impl Into<SharedString>, now: Instant) {
        let message = message.into();
        let repeat = self.showing.as_ref().is_some_and(|(m, _)| *m == message) && self.waiting.is_empty()
            || self.waiting.back() == Some(&message);
        if repeat {
            return;
        }
        if self.showing.is_none() {
            self.showing = Some((message, now));
            return;
        }
        if self.waiting.len() == MAX_WAITING {
            self.waiting.pop_front();
        }
        self.waiting.push_back(message);
    }

    /// The message showing, if any.
    #[must_use]
    pub fn current(&self) -> Option<&SharedString> {
        self.showing.as_ref().map(|(m, _)| m)
    }

    /// Moves on when the toast showing has had its time. Returns whether anything changed.
    pub fn tick(&mut self, now: Instant) -> bool {
        match &self.showing {
            Some((_, since)) if now.saturating_duration_since(*since) >= self.time => {
                self.next(now);
                true
            }
            _ => false,
        }
    }

    /// The user closed the toast showing: the next one shows at once.
    pub fn dismiss(&mut self, now: Instant) {
        self.next(now);
    }

    /// When the toast showing ends, if one is showing.
    #[must_use]
    pub fn ends_at(&self) -> Option<Instant> {
        self.showing.as_ref().map(|(_, since)| *since + self.time)
    }

    fn next(&mut self, now: Instant) {
        self.showing = self.waiting.pop_front().map(|m| (m, now));
    }
}

/// The window's toasts, drawn at the bottom centre. Owned by the window's root view; its timer task is owned too.
pub struct Toasts {
    queue: ToastQueue,
    timer: Option<Task<()>>,
}

impl Toasts {
    /// No toasts yet.
    #[must_use]
    pub fn new(cx: &mut Context<Self>) -> Self {
        Self {
            queue: ToastQueue::new(Theme::get(cx).toast_time),
            timer: None,
        }
    }

    /// The message showing, if any.
    #[must_use]
    pub fn current(&self) -> Option<&SharedString> {
        self.queue.current()
    }

    /// Shows `message` now, or after the ones before it.
    pub fn show(&mut self, message: impl Into<SharedString>, cx: &mut Context<Self>) {
        self.queue.push(message, Instant::now());
        self.schedule(cx);
        cx.notify();
    }

    /// Plans the wake-up for when the toast showing ends. Replacing the task cancels the previous wake-up.
    fn schedule(&mut self, cx: &mut Context<Self>) {
        let Some(ends) = self.queue.ends_at() else {
            self.timer = None;
            return;
        };
        let wait = ends.saturating_duration_since(Instant::now());
        self.timer = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(wait).await;
            // The view may be gone (window closed); then there's nothing to update.
            let _ = this.update(cx, |this, cx| {
                if this.queue.tick(Instant::now()) {
                    cx.notify();
                }
                this.schedule(cx);
            });
        }));
    }
}

impl Render for Toasts {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = *Theme::get(cx);
        let Some(message) = self.queue.current().cloned() else {
            return div();
        };
        div()
            .absolute()
            .bottom(t.margin)
            .left_0()
            .right_0()
            .flex()
            .justify_center()
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(t.gap)
                    .max_w(px(560.))
                    .pl(px(18.))
                    .pr(px(8.))
                    .py(px(8.))
                    .rounded(t.radius_panel)
                    .bg(t.surface)
                    .border_1()
                    .border_color(t.divider)
                    .shadow_lg()
                    .text_color(t.text_primary)
                    .font_family(FONT_FAMILY)
                    .text_size(t.font_body)
                    .font_weight(FontWeight::NORMAL)
                    .child(message)
                    .child(
                        icon_button("toast-close", Icon::X, IconButtonSize::Normal, "Close", cx).on_click(cx.listener(
                            |this, _, _, cx| {
                                this.queue.dismiss(Instant::now());
                                this.schedule(cx);
                                cx.notify();
                            },
                        )),
                    ),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FIVE: Duration = Duration::from_secs(5);

    #[test]
    fn one_toast_at_a_time_each_for_its_time() {
        let t0 = Instant::now();
        let mut q = ToastQueue::new(FIVE);
        q.push("first", t0);
        q.push("second", t0);
        assert_eq!(q.current().map(SharedString::as_ref), Some("first"));
        assert!(!q.tick(t0 + Duration::from_secs(4)));
        assert!(q.tick(t0 + FIVE));
        assert_eq!(q.current().map(SharedString::as_ref), Some("second"));
        // The second gets its full time from when it showed, not from when it was pushed.
        assert!(!q.tick(t0 + FIVE + Duration::from_secs(4)));
        assert!(q.tick(t0 + FIVE + FIVE));
        assert_eq!(q.current(), None);
        assert_eq!(q.ends_at(), None);
    }

    #[test]
    fn closing_shows_the_next_at_once() {
        let t0 = Instant::now();
        let mut q = ToastQueue::new(FIVE);
        q.push("a", t0);
        q.push("b", t0);
        q.dismiss(t0 + Duration::from_secs(1));
        assert_eq!(q.current().map(SharedString::as_ref), Some("b"));
        assert_eq!(q.ends_at(), Some(t0 + Duration::from_secs(1) + FIVE));
    }

    #[test]
    fn a_burst_keeps_only_the_newest_waiting() {
        let t0 = Instant::now();
        let mut q = ToastQueue::new(FIVE);
        q.push("showing", t0);
        for i in 0..20 {
            q.push(format!("error {i}"), t0);
        }
        assert_eq!(q.waiting.len(), MAX_WAITING);
        assert_eq!(q.waiting.front().map(SharedString::as_ref), Some("error 12"));
        assert_eq!(q.waiting.back().map(SharedString::as_ref), Some("error 19"));
    }

    #[test]
    fn the_same_message_twice_in_a_row_shows_once() {
        let t0 = Instant::now();
        let mut q = ToastQueue::new(FIVE);
        q.push("Saved.", t0);
        q.push("Saved.", t0);
        q.push("Other", t0);
        q.push("Other", t0);
        assert_eq!(q.waiting.len(), 1);
    }
}
