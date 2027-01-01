//! The player's dialogs (`PLAN.md` §5): the Open dialog (`PlayerView.qml:187-225`, `OpenVideoForm.qml`) and the error
//! dialog (`:301-354`). Their open/busy/error rules are `cv_ui::DialogState`'s; what their buttons do is the core's.
//! Both are drawn over the player only, never over the rest of the app.

use std::rc::Rc;

use cv_app_api::player::{LinkHandler, OpenId};
use cv_ui::{ButtonKind, DialogState, FONT_FAMILY, TextField, TextFieldEvent, Theme, button};
use gpui::{
    AnyElement, AppContext as _, Context, Entity, FontWeight, InteractiveElement, IntoElement, KeyDownEvent,
    ParentElement, SharedString, StatefulInteractiveElement as _, Styled, Subscription, Task, Window, div, px,
};

use crate::core::PlayerCore;

/// The Open dialog's first line, unless a room gives its own.
pub const OPEN_HINT: &str = "A video from this computer, or a link to a video or stream.";

/// Which panel of rows the info dialog shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InfoKind {
    /// Window ▸ Media Information.
    Media,
    /// Help ▸ Keyboard Shortcuts.
    Shortcuts,
}

/// The dialogs' state, owned by the core.
pub struct Dialogs {
    /// The Open dialog.
    pub open: DialogState,
    /// The Open dialog has shown itself since the player was last empty (it does once; then the button).
    pub offered: bool,
    /// Show the Open dialog at the next draw (asked from where there's no window).
    pub asked: bool,
    /// The link field.
    pub link: Entity<TextField>,
    /// The error dialog.
    pub error: DialogState,
    /// The open the error dialog is about (for `ErrorDismissed`).
    pub error_for: Option<OpenId>,
    /// Waiting for the file dialog or the file's size; dropped (cancelled) with the core or a new open.
    pub file_prompt: Option<Task<()>>,
    /// The features' link handlers (web videos), asked before a link plays as a stream.
    pub links: Vec<Rc<dyn LinkHandler>>,
    /// Jump to Time, its field, and whether the field takes the keyboard at the next draw.
    pub jump: DialogState,
    pub jump_field: Entity<TextField>,
    pub focus_jump: bool,
    /// Media Information or Keyboard Shortcuts, which shows.
    pub info: DialogState,
    pub info_kind: InfoKind,
    _link_events: Subscription,
    _jump_events: Subscription,
}

impl Dialogs {
    /// Closed dialogs, with the link field (Enter plays).
    pub fn new(cx: &mut Context<PlayerCore>) -> Self {
        let link = cx.new(|cx| TextField::new("Paste a video or stream link", cx));
        let link_events = cx.subscribe(&link, |core, _, event: &TextFieldEvent, cx| {
            if let TextFieldEvent::Submitted(_) = event {
                core.submit_link(cx);
            }
            cx.notify();
        });
        let jump_field = cx.new(|cx| TextField::new("1:02:03", cx));
        let jump_events = cx.subscribe(&jump_field, |core, _, event: &TextFieldEvent, cx| {
            if let TextFieldEvent::Submitted(_) = event {
                core.submit_jump(cx);
            }
            cx.notify();
        });
        Self {
            open: DialogState::default(),
            offered: false,
            asked: false,
            link,
            error: DialogState::default(),
            error_for: None,
            file_prompt: None,
            links: Vec::new(),
            jump: DialogState::default(),
            jump_field,
            focus_jump: false,
            info: DialogState::default(),
            info_kind: InfoKind::Media,
            _link_events: link_events,
            _jump_events: jump_events,
        }
    }

    /// Which dialog shows, for the test hooks.
    #[must_use]
    pub fn showing(&self) -> Option<&'static str> {
        if self.error.is_open() {
            Some("error")
        } else if self.jump.is_open() {
            Some("jump")
        } else if self.info.is_open() {
            Some(match self.info_kind {
                InfoKind::Media => "media-info",
                InfoKind::Shortcuts => "shortcuts",
            })
        } else if self.open.is_open() {
            Some("open")
        } else {
            None
        }
    }
}

/// A dialog's dark layer and card: a click on the layer or Esc is the user's dismissal (`dismiss`).
fn frame(
    id: &'static str,
    width: f32,
    window: &Window,
    dismiss: fn(&mut PlayerCore, &mut Context<PlayerCore>),
    card: gpui::Stateful<gpui::Div>,
    cx: &mut Context<PlayerCore>,
) -> AnyElement {
    let t = *Theme::get(cx);
    // min(width, window − 32), as the C++ dialogs.
    let width = width.min(f32::from(window.viewport_size().width) - 32.0).max(200.0);
    div()
        .id(id)
        .absolute()
        .inset_0()
        .flex()
        .items_center()
        .justify_center()
        .bg(t.scrim)
        .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_click(cx.listener(move |core, _, _, cx| dismiss(core, cx)))
        .on_key_down(cx.listener(move |core, e: &KeyDownEvent, _, cx| {
            if e.keystroke.key == "escape" {
                dismiss(core, cx);
                cx.stop_propagation();
            }
        }))
        .child(
            card.w(px(width))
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
                .on_click(|_, _, cx| cx.stop_propagation()),
        )
        .into_any_element()
}

/// The Open dialog. `hint`: its first line; `opening`: something is opening (Play waits).
pub fn open_dialog(
    dialogs: &Dialogs,
    hint: SharedString,
    opening: bool,
    window: &Window,
    cx: &mut Context<PlayerCore>,
) -> AnyElement {
    let t = *Theme::get(cx);
    let busy = dialogs.open.is_busy();
    let has_link = !dialogs.link.read(cx).text().trim().is_empty();
    let can_play = has_link && !opening && !busy;
    let mut play = button(
        "open-video-play",
        if busy { "Opening…" } else { "Play" },
        None,
        ButtonKind::Primary,
        cx,
    );
    play = if can_play {
        play.on_click(cx.listener(|core, _, _, cx| core.submit_link(cx)))
    } else {
        play.opacity(0.4).cursor_default()
    };
    let mut card = div()
        .id("open-video")
        .child(
            div()
                .text_size(t.font_title)
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(t.text_primary)
                .child("Open a video"),
        )
        .child(div().text_size(t.font_body).text_color(t.text_secondary).child(hint))
        // As the C++ app's form (`OpenVideoForm.qml`): the file button first and centred, "or" centred under it.
        .child(
            div().flex().justify_center().child(
                button("open-video-file", "Open video", None, ButtonKind::Primary, cx)
                    .on_click(cx.listener(|core, _, _, cx| core.ask_video_file(cx))),
            ),
        )
        .child(
            div()
                .flex()
                .justify_center()
                .text_size(t.font_small)
                .text_color(t.text_tertiary)
                .child("or"),
        )
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(8.))
                .child(div().flex_1().min_w_0().child(dialogs.link.clone()))
                .child(play),
        );
    if let Some(error) = dialogs.open.error() {
        card = card.child(div().text_size(t.font_body).text_color(t.danger).child(error.clone()));
    }
    frame(
        "open-video-scrim",
        440.0,
        window,
        PlayerCore::dismiss_open_dialog,
        card,
        cx,
    )
}

/// Media Information or Keyboard Shortcuts: `title`, then each row's name and value, and Close.
pub fn info_dialog(
    title: &'static str,
    rows: Vec<crate::info::Row>,
    window: &Window,
    cx: &mut Context<PlayerCore>,
) -> AnyElement {
    let t = *Theme::get(cx);
    let mut table = div().flex().flex_col().gap(px(6.));
    for (name, value) in rows {
        table = table.child(
            div()
                .flex()
                .gap(px(12.))
                .text_size(t.font_body)
                .child(div().w(px(140.)).flex_none().text_color(t.text_secondary).child(name))
                .child(div().flex_1().min_w_0().text_color(t.text_primary).child(value)),
        );
    }
    let card = div()
        .id("player-info")
        .child(
            div()
                .text_size(t.font_title)
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(t.text_primary)
                .child(title),
        )
        .child(table)
        .child(
            div().flex().justify_end().child(
                button("player-info-close", "Close", None, ButtonKind::Primary, cx)
                    .on_click(cx.listener(|core, _, _, cx| core.dismiss_info(cx))),
            ),
        );
    frame("player-info-scrim", 520.0, window, PlayerCore::dismiss_info, card, cx)
}

/// Jump to Time: a time field and Go (VLC's ⌘J).
pub fn jump_dialog(dialogs: &Dialogs, window: &Window, cx: &mut Context<PlayerCore>) -> AnyElement {
    let t = *Theme::get(cx);
    let mut card = div()
        .id("jump-to-time")
        .child(
            div()
                .text_size(t.font_title)
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(t.text_primary)
                .child("Jump to time"),
        )
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(8.))
                .child(div().flex_1().min_w_0().child(dialogs.jump_field.clone()))
                .child(
                    button("jump-to-time-go", "Go", None, ButtonKind::Primary, cx)
                        .on_click(cx.listener(|core, _, _, cx| core.submit_jump(cx))),
                ),
        );
    if let Some(error) = dialogs.jump.error() {
        card = card.child(div().text_size(t.font_body).text_color(t.danger).child(error.clone()));
    }
    frame("jump-to-time-scrim", 360.0, window, PlayerCore::dismiss_jump, card, cx)
}

/// The error dialog for `what` (and `next`, what to do); `site`: the page "Open on the site" opens.
pub fn error_dialog(
    what: String,
    next: Option<String>,
    site: bool,
    anyway: bool,
    window: &Window,
    cx: &mut Context<PlayerCore>,
) -> AnyElement {
    let t = *Theme::get(cx);
    let mut buttons = div().flex().flex_wrap().justify_end().gap(px(8.)).pt(px(8.));
    if site {
        buttons = buttons.child(
            button("error-site", "Open on the site", None, ButtonKind::Secondary, cx)
                .on_click(cx.listener(|core, _, _, cx| core.open_error_site(cx))),
        );
    }
    if anyway {
        buttons = buttons.child(
            button("error-anyway", "Open anyway", None, ButtonKind::Secondary, cx)
                .on_click(cx.listener(|core, _, _, cx| core.open_anyway(cx))),
        );
    }
    buttons = buttons
        .child(
            button("error-another", "Open another video", None, ButtonKind::Secondary, cx)
                .on_click(cx.listener(|core, _, window, cx| core.open_another(window, cx))),
        )
        .child(
            button("error-close", "Close", None, ButtonKind::Primary, cx)
                .on_click(cx.listener(|core, _, _, cx| core.dismiss_error(cx))),
        );
    let card = div()
        .id("error-card")
        .child(
            div()
                .text_size(t.font_title)
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(t.text_primary)
                .child("Couldn't play this"),
        )
        .child(div().text_size(t.font_body).text_color(t.text_primary).child(what))
        .children(next.map(|next| div().text_size(t.font_body).text_color(t.text_secondary).child(next)))
        .child(buttons);
    frame("error-scrim", 540.0, window, PlayerCore::dismiss_error, card, cx)
}

/// The empty player's button, once the Open dialog was dismissed.
pub fn open_button(cx: &mut Context<PlayerCore>) -> AnyElement {
    div()
        .absolute()
        .inset_0()
        .flex()
        .items_center()
        .justify_center()
        .child(
            button("open-a-video", "Open a video", None, ButtonKind::Primary, cx)
                .on_click(cx.listener(|core, _, window, cx| core.show_open_dialog(window, cx))),
        )
        .into_any_element()
}
