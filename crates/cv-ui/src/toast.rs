//! Toasts: short messages at the bottom of the window ("Saved.", "Couldn't reach TMDB."), one at a time, each for
//! [`Theme::toast_time`], or until the user closes it.
//!
//! The rules live in [`ToastQueue`] (plain Rust, tested without a window); [`Toasts`] shows it in GPUI.

use std::collections::VecDeque;
use std::rc::Rc;
use std::time::{Duration, Instant};

use gpui::{
    App, Context, FontWeight, IntoElement, ParentElement, Render, SharedString, StatefulInteractiveElement as _,
    Styled, Task, Window, div, px,
};

use crate::assets::{FONT_FAMILY, Icon};
use crate::button::{ButtonKind, IconButtonSize, button, icon_button};
use crate::theme::Theme;

/// The most messages waiting behind the one showing. When full, the oldest waiting one is dropped: newer news
/// matters more, and a burst of errors mustn't queue for minutes.
pub const MAX_WAITING: usize = 8;

/// A toast: its message and, maybe, a button that does something ("Show in folder").
#[derive(Clone)]
pub struct Toast {
    /// What it says.
    pub message: SharedString,
    /// Its button, if any: the label and what a click runs (the toast closes after).
    pub action: Option<(SharedString, ToastRun)>,
    /// A running notice's kind ("subtitle delay"): a newer one of the same kind takes its place at once, as VLC's
    /// on-screen notices do, instead of queueing behind it.
    pub kind: Option<&'static str>,
}

/// What a toast's button runs.
pub type ToastRun = Rc<dyn Fn(&mut App)>;

impl Toast {
    /// A toast with a button labelled `label` that runs `run`.
    pub fn with_action(
        message: impl Into<SharedString>,
        label: impl Into<SharedString>,
        run: impl Fn(&mut App) + 'static,
    ) -> Self {
        Self {
            message: message.into(),
            action: Some((label.into(), Rc::new(run))),
            kind: None,
        }
    }

    /// A running notice of `kind`: it replaces one of the same kind showing or waiting.
    pub fn of_kind(kind: &'static str, message: impl Into<SharedString>) -> Self {
        Self {
            message: message.into(),
            action: None,
            kind: Some(kind),
        }
    }
}

impl PartialEq for Toast {
    /// The same words and button label: a repeat, whatever the button runs.
    fn eq(&self, other: &Self) -> bool {
        self.message == other.message && self.action.as_ref().map(|(l, _)| l) == other.action.as_ref().map(|(l, _)| l)
    }
}

impl std::fmt::Debug for Toast {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Toast")
            .field("message", &self.message)
            .field("action", &self.action.as_ref().map(|(l, _)| l))
            .field("kind", &self.kind)
            .finish()
    }
}

impl From<SharedString> for Toast {
    fn from(message: SharedString) -> Self {
        Self {
            message,
            action: None,
            kind: None,
        }
    }
}

impl From<&'static str> for Toast {
    fn from(message: &'static str) -> Self {
        SharedString::from(message).into()
    }
}

impl From<String> for Toast {
    fn from(message: String) -> Self {
        SharedString::from(message).into()
    }
}

/// One toast at a time, the rest waiting in order.
#[derive(Debug, Clone)]
pub struct ToastQueue {
    showing: Option<(Toast, Instant)>,
    waiting: VecDeque<Toast>,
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

    /// Adds a message. The same message as the one showing, or the last waiting, isn't repeated; one of a kind
    /// showing or waiting is replaced (showing, it starts its time again).
    pub fn push(&mut self, message: impl Into<Toast>, now: Instant) {
        let message = message.into();
        if let Some(kind) = message.kind {
            if let Some((showing, since)) = self.showing.as_mut().filter(|(m, _)| m.kind == Some(kind)) {
                *showing = message;
                *since = now;
                return;
            }
            if let Some(waiting) = self.waiting.iter_mut().find(|m| m.kind == Some(kind)) {
                *waiting = message;
                return;
            }
        }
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
        self.showing.as_ref().map(|(t, _)| &t.message)
    }

    /// The toast showing, with its button.
    #[must_use]
    pub fn current_toast(&self) -> Option<&Toast> {
        self.showing.as_ref().map(|(t, _)| t)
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
    pub fn show(&mut self, message: impl Into<Toast>, cx: &mut Context<Self>) {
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
        let Some(toast) = self.queue.current_toast().cloned() else {
            return div();
        };
        let action = toast.action.map(|(label, run)| {
            button("toast-action", label, None, ButtonKind::Secondary, cx).on_click(cx.listener(
                move |this, _, _, cx| {
                    run(cx);
                    this.queue.dismiss(Instant::now());
                    this.schedule(cx);
                    cx.notify();
                },
            ))
        });
        div()
            .absolute()
            .bottom(t.margin)
            .left_0()
            .right_0()
            .flex()
            .justify_center()
            .child(
                crate::tracked_div("toast")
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
                    // Takes what's left beside the buttons and wraps there, so a long notice stays inside the box.
                    .child(
                        crate::tracked_div("toast-message")
                            .flex_1()
                            .min_w_0()
                            .child(toast.message),
                    )
                    .children(action)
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
    fn a_running_notice_replaces_its_kind_instead_of_queueing() {
        let t0 = Instant::now();
        let later = t0 + Duration::from_secs(1);
        let mut q = ToastQueue::new(FIVE);
        q.push(Toast::of_kind("delay", "Subtitles 50 ms later"), t0);
        q.push(Toast::of_kind("delay", "Subtitles 100 ms later"), later);
        assert_eq!(q.current().map(AsRef::as_ref), Some("Subtitles 100 ms later"));
        assert_eq!(q.waiting.len(), 0);
        assert!(!q.tick(t0 + FIVE), "its time started again");
        // Waiting behind another message, it's replaced where it waits.
        q.push("Saved.", later);
        q.push(Toast::of_kind("other", "Speed 1.5×"), later);
        q.push(Toast::of_kind("other", "Speed 2×"), later);
        assert_eq!(q.waiting.len(), 2);
        assert_eq!(q.waiting.back().map(|t| t.message.as_ref()), Some("Speed 2×"));
    }

    #[test]
    fn a_toast_keeps_its_button_and_a_button_makes_it_a_different_toast() {
        let t0 = Instant::now();
        let mut q = ToastQueue::new(FIVE);
        q.push(Toast::with_action("Recording saved.", "Show in folder", |_| {}), t0);
        q.push("Recording saved.", t0);
        let showing = q.current_toast().unwrap();
        assert_eq!(showing.action.as_ref().map(|(l, _)| l.as_ref()), Some("Show in folder"));
        assert!(q.tick(t0 + FIVE));
        assert!(
            q.current_toast().unwrap().action.is_none(),
            "the plain one wasn't taken for a repeat"
        );
        q.push(
            Toast::with_action("Recording saved.", "Show in folder", |_| {}),
            t0 + FIVE,
        );
        q.push(
            Toast::with_action("Recording saved.", "Show in folder", |_| {}),
            t0 + FIVE,
        );
        assert_eq!(q.waiting.len(), 1, "the same toast with the same button is a repeat");
    }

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
        assert_eq!(q.waiting.front().map(|t| t.message.as_ref()), Some("error 12"));
        assert_eq!(q.waiting.back().map(|t| t.message.as_ref()), Some("error 19"));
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
