//! Dialogs (AGENTS.md section 12): one closes when its owner hides; it tells the user's own dismissal (Esc, the
//! scrim, Cancel) apart from a close by the app; and when its action fails it stays open, saying why.
//!
//! The rules live in [`DialogState`] (plain Rust, tested without a window); [`Dialog`] shows it in GPUI and reports
//! [`DialogEvent`]s to its owner.

use gpui::{
    App, Context, EventEmitter, FocusHandle, Focusable, FontWeight, InteractiveElement, IntoElement, KeyDownEvent,
    ParentElement, Render, SharedString, StatefulInteractiveElement as _, Styled, Window, div, px,
};

use crate::assets::FONT_FAMILY;
use crate::button::{ButtonKind, button};
use crate::theme::Theme;

/// Why a dialog closed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CloseReason {
    /// The user dismissed it: Esc, a click on the dark layer, or Cancel.
    User,
    /// Its action finished.
    Done,
    /// Its owner went away (the page or the player it belongs to was hidden).
    OwnerHidden,
}

/// A dialog's state and the rules for changing it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DialogState {
    open: bool,
    busy: bool,
    error: Option<SharedString>,
}

impl DialogState {
    /// Opens it, clearing any earlier error.
    pub fn open(&mut self) {
        *self = Self {
            open: true,
            busy: false,
            error: None,
        };
    }

    /// Whether it shows.
    #[must_use]
    pub fn is_open(&self) -> bool {
        self.open
    }

    /// Whether its action is running (buttons wait; the user can't dismiss it meanwhile).
    #[must_use]
    pub fn is_busy(&self) -> bool {
        self.busy
    }

    /// Why its last action failed, shown in the dialog.
    #[must_use]
    pub fn error(&self) -> Option<&SharedString> {
        self.error.as_ref()
    }

    /// The user asks to dismiss it. Refused while its action runs (that would leave the action's result nowhere to
    /// go); returns the close reason if it closed.
    pub fn dismiss_by_user(&mut self) -> Option<CloseReason> {
        (self.open && !self.busy).then(|| {
            self.open = false;
            CloseReason::User
        })
    }

    /// The action starts. Returns false (and does nothing) if it's not open or already running.
    pub fn start_action(&mut self) -> bool {
        if !self.open || self.busy {
            return false;
        }
        self.busy = true;
        self.error = None;
        true
    }

    /// The action finished: it closes.
    pub fn action_done(&mut self) -> Option<CloseReason> {
        (self.open && self.busy).then(|| {
            *self = Self::default();
            CloseReason::Done
        })
    }

    /// The action failed: it stays open, saying why, and the user can try again or dismiss it.
    pub fn action_failed(&mut self, why: impl Into<SharedString>) {
        if self.open && self.busy {
            self.busy = false;
            self.error = Some(why.into());
        }
    }

    /// Its owner hid: it closes whatever it was doing.
    pub fn owner_hidden(&mut self) -> Option<CloseReason> {
        self.open.then(|| {
            *self = Self::default();
            CloseReason::OwnerHidden
        })
    }
}

/// What a dialog tells its owner.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DialogEvent {
    /// The user pressed the action button: run it, then call [`Dialog::action_done`] or [`Dialog::action_failed`].
    Action,
    /// It closed, and why.
    Closed(CloseReason),
}

/// A modal dialog over the window: a title, a message, Cancel and one action.
pub struct Dialog {
    state: DialogState,
    title: SharedString,
    message: SharedString,
    action: SharedString,
    action_kind: ButtonKind,
    focus: FocusHandle,
}

impl EventEmitter<DialogEvent> for Dialog {}

impl Focusable for Dialog {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Dialog {
    /// A closed dialog with this text.
    #[must_use]
    pub fn new(
        title: impl Into<SharedString>,
        message: impl Into<SharedString>,
        action: impl Into<SharedString>,
        action_kind: ButtonKind,
        cx: &mut Context<Self>,
    ) -> Self {
        Self {
            state: DialogState::default(),
            title: title.into(),
            message: message.into(),
            action: action.into(),
            action_kind,
            focus: cx.focus_handle(),
        }
    }

    /// Opens it and takes keyboard focus (so Esc reaches it).
    pub fn open(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.state.open();
        window.focus(&self.focus, cx);
        cx.notify();
    }

    /// Its state.
    #[must_use]
    pub fn state(&self) -> &DialogState {
        &self.state
    }

    /// The owner's action finished.
    pub fn action_done(&mut self, cx: &mut Context<Self>) {
        if let Some(reason) = self.state.action_done() {
            cx.emit(DialogEvent::Closed(reason));
        }
        cx.notify();
    }

    /// The owner's action failed; `why` is shown and the dialog stays.
    pub fn action_failed(&mut self, why: impl Into<SharedString>, cx: &mut Context<Self>) {
        self.state.action_failed(why);
        cx.notify();
    }

    /// The owner hid: close.
    pub fn owner_hidden(&mut self, cx: &mut Context<Self>) {
        if let Some(reason) = self.state.owner_hidden() {
            cx.emit(DialogEvent::Closed(reason));
        }
        cx.notify();
    }

    fn dismiss(&mut self, cx: &mut Context<Self>) {
        if let Some(reason) = self.state.dismiss_by_user() {
            cx.emit(DialogEvent::Closed(reason));
        }
        cx.notify();
    }
}

impl Render for Dialog {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if !self.state.is_open() {
            return div().id("dialog-closed");
        }
        let t = *Theme::get(cx);
        let busy = self.state.is_busy();
        let mut card = div()
            .id("dialog-card")
            .w(px(440.))
            .p(t.margin)
            .flex()
            .flex_col()
            .gap(t.gap)
            .rounded(t.radius_panel)
            .bg(t.surface)
            .border_1()
            .border_color(t.divider)
            .shadow_lg()
            .font_family(FONT_FAMILY)
            // A click on the card isn't a click on the dark layer behind it.
            .on_click(|_, _, cx| cx.stop_propagation())
            .child(
                div()
                    .text_size(t.font_title)
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(t.text_primary)
                    .child(self.title.clone()),
            )
            .child(
                div()
                    .text_size(t.font_body)
                    .text_color(t.text_secondary)
                    .child(self.message.clone()),
            );
        if let Some(error) = self.state.error() {
            card = card.child(div().text_size(t.font_body).text_color(t.danger).child(error.clone()));
        }
        let cancel = button("dialog-cancel", "Cancel", None, ButtonKind::Secondary, cx)
            .on_click(cx.listener(|this, _, _, cx| this.dismiss(cx)));
        let label = if busy {
            SharedString::from("Working…")
        } else {
            self.action.clone()
        };
        let action =
            button("dialog-action", label, None, self.action_kind, cx).on_click(cx.listener(|this, _, _, cx| {
                if this.state.start_action() {
                    cx.emit(DialogEvent::Action);
                    cx.notify();
                }
            }));
        card = card.child(
            div()
                .flex()
                .flex_row()
                .justify_end()
                .gap(px(8.))
                .pt(px(8.))
                .child(cancel)
                .child(action),
        );

        div()
            .id("dialog-scrim")
            .track_focus(&self.focus)
            .on_key_down(cx.listener(|this, ev: &KeyDownEvent, _, cx| {
                if ev.keystroke.key == "escape" {
                    this.dismiss(cx);
                }
            }))
            .on_click(cx.listener(|this, _, _, cx| this.dismiss(cx)))
            .absolute()
            .inset_0()
            .flex()
            .items_center()
            .justify_center()
            .bg(t.scrim)
            .child(card)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn open() -> DialogState {
        let mut s = DialogState::default();
        s.open();
        s
    }

    #[test]
    fn the_user_can_dismiss_it_unless_its_action_runs() {
        let mut s = open();
        assert_eq!(s.dismiss_by_user(), Some(CloseReason::User));
        assert!(!s.is_open());

        let mut s = open();
        assert!(s.start_action());
        assert_eq!(
            s.dismiss_by_user(),
            None,
            "dismissing while busy would lose the action's result"
        );
        assert!(s.is_open());
    }

    #[test]
    fn a_failed_action_keeps_it_open_saying_why_and_a_retry_clears_it() {
        let mut s = open();
        assert!(s.start_action());
        s.action_failed("The server didn't answer. Try again.");
        assert!(s.is_open() && !s.is_busy());
        assert_eq!(
            s.error().map(SharedString::as_ref),
            Some("The server didn't answer. Try again.")
        );
        assert!(s.start_action());
        assert_eq!(s.error(), None);
        assert_eq!(s.action_done(), Some(CloseReason::Done));
        assert!(!s.is_open());
    }

    #[test]
    fn the_owner_hiding_closes_it_even_while_busy() {
        let mut s = open();
        assert!(s.start_action());
        assert_eq!(s.owner_hidden(), Some(CloseReason::OwnerHidden));
        assert!(!s.is_open() && !s.is_busy());
        // A late "done" or "failed" from the action finds nothing to change.
        assert_eq!(s.action_done(), None);
        s.action_failed("late");
        assert_eq!(s, DialogState::default());
    }

    #[test]
    fn nothing_happens_to_a_closed_dialog() {
        let mut s = DialogState::default();
        assert_eq!(s.dismiss_by_user(), None);
        assert!(!s.start_action());
        assert_eq!(s.owner_hidden(), None);
    }

    #[test]
    fn the_action_cant_start_twice() {
        let mut s = open();
        assert!(s.start_action());
        assert!(!s.start_action(), "a double click mustn't run the action twice");
    }
}
