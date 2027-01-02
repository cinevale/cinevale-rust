//! The room's panel in the window's dock (watch-party PLAN.md section 5, `RoomPanel.qml`): join or create outside a
//! room; inside one the room menu (code, people, host actions), join requests, chat. It shows the [`RoomService`]'s
//! state and asks it to act; it keeps only what's on screen (fields, switches, the open menu, the confirmation).
//!
//! Owner: the shell builds it once, the first time the dock shows, and keeps it for the window's life; it holds the
//! service entity (the service doesn't know it). Main thread only.

use cv_app_api::dock_open;
use cv_room_protocol::ledger::{InvitePolicy, MediaPolicy, MemberKey};
use cv_ui::{
    ButtonKind, Dialog, DialogEvent, FONT_FAMILY, Icon, IconButtonSize, TextField, TextFieldEvent, Theme, button,
    icon_button, switch,
};
use gpui::{
    AnyElement, App, AppContext as _, ClipboardItem, Context, Entity, FocusHandle, Focusable, FontWeight,
    InteractiveElement as _, IntoElement, KeyDownEvent, ParentElement, Render, ScrollHandle, SharedString,
    StatefulInteractiveElement as _, Styled, Subscription, Task, Window, anchored, deferred, div, point,
    prelude::FluentBuilder as _, px, relative,
};

use crate::app::{LineKind, Phase, RoomService};
use cv_room_protocol::media::Share;

/// The longest chat message peers show (`P2PBridge::MaxChatLength`).
const MAX_CHAT: usize = 4000;
/// How long the copy button says "Copied".
const COPIED_FOR: std::time::Duration = std::time::Duration::from_millis(1500);

/// What a confirmation does once accepted.
#[derive(Debug, Clone, Copy)]
enum Confirm {
    Kick(MemberKey),
    NewCode,
    End,
}

/// The room panel.
#[allow(clippy::struct_excessive_bools, reason = "independent switches and flags")]
pub struct RoomPanel {
    service: Entity<RoomService>,
    code_field: Entity<TextField>,
    chat_field: Entity<TextField>,
    /// The create switches (fixed once the room exists).
    invite_all: bool,
    media_all: bool,
    free_play: bool,
    menu_open: bool,
    /// The copy button says "Copied" while this runs.
    copied: Option<Task<()>>,
    confirm: Option<(Entity<Dialog>, Confirm, Subscription)>,
    chat_scroll: ScrollHandle,
    /// Stick to the newest message unless the user scrolled up to read.
    following: bool,
    chat_count: usize,
    /// The dock showed at the last draw (focus goes to a field when it opens).
    was_open: bool,
    last_phase: Phase,
    focus: FocusHandle,
    _subscriptions: Vec<Subscription>,
}

impl RoomPanel {
    /// The panel for `service`.
    pub fn new(service: Entity<RoomService>, cx: &mut Context<Self>) -> Self {
        let code_field = cx.new(|cx| TextField::new("Paste an invite code", cx).max_chars(256));
        let chat_field = cx.new(|cx| TextField::new("Message", cx).max_chars(MAX_CHAT));
        let subscriptions = vec![
            cx.observe(&service, |_, _, cx| cx.notify()),
            cx.subscribe(&code_field, |this, _, e: &TextFieldEvent, cx| match e {
                TextFieldEvent::Submitted(_) => this.join(cx),
                TextFieldEvent::Changed(_) => cx.notify(),
            }),
            cx.subscribe(&chat_field, |this, _, e: &TextFieldEvent, cx| match e {
                TextFieldEvent::Submitted(_) => this.send_chat(cx),
                TextFieldEvent::Changed(_) => cx.notify(),
            }),
            cx.observe_global::<cv_app_api::DockOpen>(|_, cx| cx.notify()),
        ];
        let phase = service.read(cx).phase();
        Self {
            service,
            code_field,
            chat_field,
            invite_all: true,
            media_all: false,
            free_play: false,
            menu_open: false,
            copied: None,
            confirm: None,
            chat_scroll: ScrollHandle::new(),
            following: true,
            chat_count: 0,
            was_open: false,
            last_phase: phase,
            focus: cx.focus_handle(),
            _subscriptions: subscriptions,
        }
    }

    fn join(&mut self, cx: &mut Context<Self>) {
        let code = self.code_field.read(cx).text().trim().to_owned();
        if code.is_empty() || self.service.read(cx).phase() != Phase::Idle {
            return;
        }
        self.service.update(cx, |s, cx| {
            s.clear_error(cx);
            s.join_from_panel(&code, cx);
        });
    }

    fn create(&mut self, cx: &mut Context<Self>) {
        if self.service.read(cx).phase() != Phase::Idle {
            return;
        }
        let media = if self.free_play {
            MediaPolicy::FreePlay
        } else if self.media_all {
            MediaPolicy::Anyone
        } else {
            MediaPolicy::HostOnly
        };
        let invite_all = self.invite_all;
        self.service.update(cx, |s, cx| {
            s.clear_error(cx);
            s.create_from_panel(invite_all, media, cx);
        });
    }

    fn can_send(&self, cx: &App) -> bool {
        !self.chat_field.read(cx).text().trim().is_empty() && !self.service.read(cx).peers().is_empty()
    }

    fn send_chat(&mut self, cx: &mut Context<Self>) {
        if !self.can_send(cx) {
            return;
        }
        let text = self.chat_field.read(cx).text().to_owned();
        self.service.update(cx, |s, cx| s.chat(&text, cx));
        // Your own message always scrolls into view.
        self.following = true;
        self.chat_field.update(cx, |f, cx| f.set_text("", cx));
    }

    fn copy_code(&mut self, cx: &mut Context<Self>) {
        let Some(code) = self.service.read(cx).code().map(str::to_owned) else {
            return;
        };
        cx.write_clipboard(gpui::ClipboardKind::Standard, ClipboardItem::new_string(code));
        self.copied = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(COPIED_FOR).await;
            // The panel is gone: nothing to put back.
            let _ = this.update(cx, |this, cx| {
                this.copied = None;
                cx.notify();
            });
        }));
        cx.notify();
    }

    /// Asks before an action that can't be undone. The title is fixed text: a member's name goes only in the message.
    fn ask(
        &mut self,
        action: Confirm,
        title: &str,
        message: String,
        accept: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.menu_open = false;
        let kind = if matches!(action, Confirm::NewCode) {
            ButtonKind::Primary
        } else {
            ButtonKind::Danger
        };
        let title = title.to_owned();
        let accept = accept.to_owned();
        let dialog = cx.new(|cx| Dialog::new(title, message, accept, kind, cx));
        let sub = cx.subscribe_in(&dialog, window, |this, dialog, e: &DialogEvent, window, cx| match e {
            DialogEvent::Action => {
                if let Some((_, action, _)) = &this.confirm {
                    let action = *action;
                    this.service.update(cx, |s, _| match action {
                        Confirm::Kick(k) => s.kick(k),
                        Confirm::NewCode => s.new_code(),
                        Confirm::End => s.end_room(),
                    });
                }
                dialog.update(cx, Dialog::action_done);
            }
            DialogEvent::Closed(_) => {
                this.confirm = None;
                window.focus(&this.focus, cx);
                cx.notify();
            }
        });
        dialog.update(cx, |d, cx| d.open(window, cx));
        self.confirm = Some((dialog, action, sub));
        cx.notify();
    }

    /// The room menu (`RoomPanel.qml:74-283`): the code, the status line, who's here, the actions.
    #[allow(clippy::too_many_lines, reason = "the menu's sections, in order")]
    fn menu(&self, cx: &mut Context<Self>) -> AnyElement {
        let t = *Theme::get(cx);
        let s = self.service.read(cx);
        let host = s.is_host();
        let peers = s.peers();
        let options = s.options();
        let invite_all = options.is_none_or(|o| o.invite == InvitePolicy::Anyone);
        let free_play = options.is_some_and(|o| o.media == MediaPolicy::FreePlay);
        let peers_line = if peers.len() == 1 {
            "1 peer connected".to_owned()
        } else {
            format!("{} peers connected", peers.len())
        };
        let mut status = if s.code().is_some() {
            format!("Share this invite code · {peers_line}")
        } else {
            peers_line
        };
        status.push_str(" · ");
        if host {
            status.push_str("you're the host");
        } else {
            status.push_str("host: ");
            status.push_str(&s.host_label());
        }
        if !invite_all {
            status.push_str(" · only the host lets people in");
        }
        if free_play {
            status.push_str(" · free play");
        }
        let mut menu = div()
            .id("room-menu")
            .w(px(340.))
            .p(px(16.))
            .flex()
            .flex_col()
            .gap(px(12.))
            .rounded(t.radius_tile)
            .bg(t.surface)
            .border_1()
            .border_color(t.divider)
            .shadow_lg()
            .on_mouse_down_out(cx.listener(|this, _, _, cx| {
                this.menu_open = false;
                cx.notify();
            }));
        if let Some(code) = s.code() {
            let copied = self.copied.is_some();
            menu = menu.child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(12.))
                    .child(
                        div()
                            .id("room-code")
                            .flex_1()
                            .min_w_0()
                            .p(px(16.))
                            .rounded(t.radius_tile)
                            .bg(t.accent)
                            .text_color(t.on_accent)
                            .text_size(px(16.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(code.to_owned()),
                    )
                    .child(
                        icon_button(
                            "room-copy",
                            if copied { Icon::Check } else { Icon::Copy },
                            IconButtonSize::Large,
                            if copied { "Copied" } else { "Copy" },
                            cx,
                        )
                        .on_click(cx.listener(|this, _, _, cx| this.copy_code(cx))),
                    ),
            );
        } else {
            let text = if s.invites_open() {
                "Getting the invite code…"
            } else if host {
                "Invitations are closed. Make a new invite code to let people ask to join."
            } else {
                "Invitations are closed. Nobody new can ask to join until the host makes a new invite code."
            };
            menu = menu.child(div().text_color(t.text_secondary).child(text));
        }
        menu = menu
            .child(div().text_size(t.font_small).text_color(t.text_tertiary).child(status))
            .child(div().h(px(1.)).bg(t.divider))
            .child(
                div()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(t.text_primary)
                    .child("People here"),
            )
            .child(
                div()
                    .text_color(t.text_secondary)
                    .child(if host { "You · host" } else { "You" }),
            );
        for (i, p) in peers.iter().enumerate() {
            let key = p.key;
            let label = p.label.clone();
            let muted = p.muted;
            let mut row = div().flex().flex_row().items_center().gap(px(8.)).child(
                div()
                    .flex_1()
                    .min_w_0()
                    .text_color(t.text_secondary)
                    .text_ellipsis()
                    .whitespace_nowrap()
                    .overflow_hidden()
                    .child(if p.host {
                        format!("{label} · host")
                    } else {
                        label.clone()
                    }),
            );
            row = row.child(
                icon_button(
                    SharedString::from(format!("room-mute-{i}")),
                    if muted { Icon::SpeakerX } else { Icon::ChatCircleText },
                    IconButtonSize::Normal,
                    if muted {
                        "Show their messages"
                    } else {
                        "Hide their messages"
                    },
                    cx,
                )
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.service.update(cx, |s, cx| s.set_muted(key, !muted, cx));
                })),
            );
            if host {
                row = row
                    .child(
                        icon_button(
                            SharedString::from(format!("room-make-host-{i}")),
                            Icon::UserSwitch,
                            IconButtonSize::Normal,
                            "Make host",
                            cx,
                        )
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.service.update(cx, |s, _| s.make_host(key));
                            this.menu_open = false;
                            cx.notify();
                        })),
                    )
                    .child(
                        icon_button(
                            SharedString::from(format!("room-remove-{i}")),
                            Icon::UserCircleMinus,
                            IconButtonSize::Normal,
                            "Remove from the room",
                            cx,
                        )
                        .text_color(t.danger)
                        .on_click(cx.listener(move |this, _, window, cx| {
                            let message = if invite_all {
                                format!(
                                    "{label} and anyone they let in will be disconnected and can't come back with this identity."
                                )
                            } else {
                                format!("{label} will be disconnected and can't come back with this identity.")
                            };
                            this.ask(
                                Confirm::Kick(key),
                                "Remove from the room?",
                                message,
                                "Remove",
                                window,
                                cx,
                            );
                        })),
                    );
            }
            menu = menu.child(row);
        }
        if peers.is_empty() {
            menu = menu.child(
                div()
                    .text_size(t.font_small)
                    .text_color(t.text_tertiary)
                    .child("Nobody else yet"),
            );
        }
        menu = menu.child(div().h(px(1.)).bg(t.divider)).child(
            button("room-exit", "Exit room", None, ButtonKind::Secondary, cx)
                .w_full()
                .justify_center()
                .on_click(cx.listener(|this, _, window, cx| {
                    this.menu_open = false;
                    this.service.update(cx, RoomService::leave);
                    window.focus(&this.focus, cx);
                })),
        );
        if host {
            let open = s.invites_open();
            menu = menu.child(
                button(
                    "room-new-code",
                    if open {
                        "New invite code"
                    } else {
                        "Open invitations with a new code"
                    },
                    None,
                    ButtonKind::Secondary,
                    cx,
                )
                .w_full()
                .justify_center()
                .on_click(cx.listener(|this, _, window, cx| {
                    this.ask(
                        Confirm::NewCode,
                        "Make a new invite code?",
                        "The current code stops working. People who leave and come back will need to be let in again."
                            .to_owned(),
                        "New code",
                        window,
                        cx,
                    );
                })),
            );
            if open {
                menu = menu.child(
                    button(
                        "room-close-invites",
                        "Close invitations",
                        None,
                        ButtonKind::Secondary,
                        cx,
                    )
                    .w_full()
                    .justify_center()
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.menu_open = false;
                        this.service.update(cx, |s, _| s.close_invites());
                        cx.notify();
                    })),
                );
            }
            menu = menu.child(
                button("room-end", "End room for everyone", None, ButtonKind::Secondary, cx)
                    .w_full()
                    .justify_center()
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.ask(
                            Confirm::End,
                            "End the room?",
                            "Everyone is disconnected, and the room can't be opened again.".to_owned(),
                            "End room",
                            window,
                            cx,
                        );
                    })),
            );
        }
        deferred(menu).with_priority(1).into_any_element()
    }

    /// Outside a room: the code and Join, "or", the three switches and Create (`RoomPanel.qml:293-352`).
    fn outside(&self, phase: Phase, cx: &mut Context<Self>) -> AnyElement {
        let t = *Theme::get(cx);
        let idle = phase == Phase::Idle;
        let has_code = !self.code_field.read(cx).text().trim().is_empty();
        let join_label = if phase == Phase::Joining {
            "Waiting for someone in the room…"
        } else {
            "Join"
        };
        let join = enabled(
            button("room-join", join_label, None, ButtonKind::Primary, cx)
                .w_full()
                .justify_center(),
            idle && has_code,
        )
        .on_click(cx.listener(|this, _, _, cx| this.join(cx)));
        let divider_line = || div().flex_1().h(px(1.)).bg(t.divider);
        let switches = [
            (
                "room-invite-all",
                self.invite_all,
                "Anyone in the room can let people in",
                true,
                0,
            ),
            (
                "room-media-all",
                self.media_all,
                "Anyone in the room can control playback",
                !self.free_play,
                1,
            ),
            (
                "room-free-play",
                self.free_play,
                "Free play: everyone watches at their own pace",
                true,
                2,
            ),
        ];
        let mut form = div()
            .flex()
            .flex_col()
            .gap(px(16.))
            .child(div().when(!idle, |d| d.opacity(0.5)).child(self.code_field.clone()))
            .child(join)
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(12.))
                    .child(divider_line())
                    .child(div().text_color(t.text_tertiary).child("or"))
                    .child(divider_line()),
            );
        for (id, on, label, usable, which) in switches {
            let usable = usable && idle;
            form = form.child(enabled(switch(id, on, label, cx), usable).on_click(cx.listener(
                move |this, _, _, cx| {
                    if !usable {
                        return;
                    }
                    match which {
                        0 => this.invite_all = !this.invite_all,
                        1 => this.media_all = !this.media_all,
                        _ => this.free_play = !this.free_play,
                    }
                    cx.notify();
                },
            )));
        }
        let create_label = if phase == Phase::Creating {
            "Creating…"
        } else {
            "Create a room"
        };
        form.child(
            enabled(
                button("room-create", create_label, None, ButtonKind::Secondary, cx)
                    .w_full()
                    .justify_center(),
                idle,
            )
            .on_click(cx.listener(|this, _, _, cx| this.create(cx))),
        )
        .into_any_element()
    }

    /// Join requests (`RoomPanel.qml:354-411`): answered here, never in a dialog over the window.
    fn requests(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let t = *Theme::get(cx);
        let s = self.service.read(cx);
        let requests = s.requests().to_vec();
        if requests.is_empty() {
            return None;
        }
        let host_only = s.is_host() && s.options().is_some_and(|o| o.invite == InvitePolicy::HostOnly);
        let intro = if host_only {
            "Waiting to join. Names are their own claim: check the key with them if unsure."
        } else {
            "Waiting to join. Names are their own claim: check the key with them if unsure. Whoever in the room answers first decides."
        };
        let mut list = div()
            .flex()
            .flex_col()
            .gap(px(8.))
            .child(div().text_size(t.font_small).text_color(t.text_secondary).child(intro));
        for (i, r) in requests.iter().enumerate() {
            let key = r.key;
            let id = crate::app::key_hex(&r.key);
            let label = if r.name.is_empty() {
                id.chars().take(6).collect()
            } else {
                format!("{} ({})", r.name, &id[..6])
            };
            let usable = !r.answering;
            list = list.child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(8.))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .child(
                                div()
                                    .text_color(t.text_primary)
                                    .text_ellipsis()
                                    .whitespace_nowrap()
                                    .overflow_hidden()
                                    .child(label),
                            )
                            .child(
                                div()
                                    .text_size(t.font_small)
                                    .text_color(t.text_tertiary)
                                    .child(format!("Key {}", &id[..12])),
                            ),
                    )
                    .child(
                        enabled(
                            button(
                                SharedString::from(format!("room-decline-{i}")),
                                "Decline",
                                None,
                                ButtonKind::Secondary,
                                cx,
                            ),
                            usable,
                        )
                        .on_click(cx.listener(move |this, _, _, cx| {
                            if usable {
                                this.service.update(cx, |s, cx| s.approve(key, false, cx));
                            }
                        })),
                    )
                    .child(
                        enabled(
                            button(
                                SharedString::from(format!("room-allow-{i}")),
                                "Allow",
                                None,
                                ButtonKind::Primary,
                                cx,
                            ),
                            usable,
                        )
                        .on_click(cx.listener(move |this, _, _, cx| {
                            if usable {
                                this.service.update(cx, |s, cx| s.approve(key, true, cx));
                            }
                        })),
                    ),
            );
        }
        Some(list.into_any_element())
    }

    /// The chat (`RoomPanel.qml:424-568`): mine on the right, others on the left with their name, notes centred.
    fn chat(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let t = *Theme::get(cx);
        let lines = self.service.read(cx).chat_lines().to_vec();
        // Stick to the newest line unless the user scrolled up to read.
        let offset = self.chat_scroll.offset().y;
        let max = self.chat_scroll.max_offset().y;
        if lines.len() == self.chat_count {
            self.following = -offset >= max - px(4.);
        } else {
            if lines.len() < self.chat_count {
                self.following = true;
            }
            self.chat_count = lines.len();
            if self.following {
                self.chat_scroll.scroll_to_bottom();
            }
        }
        let mut list = div()
            .id("room-chat")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .track_scroll(&self.chat_scroll)
            .flex()
            .flex_col()
            .gap(px(12.));
        for line in lines {
            if let (LineKind::Share, Some(share)) = (line.kind, &line.share) {
                list = list.child(self.share_card(&line.who, share, cx));
                continue;
            }
            list = list.child(match line.kind {
                LineKind::Share => div().into_any_element(),
                LineKind::System => div()
                    .w_full()
                    .text_center()
                    .text_size(t.font_small)
                    .text_color(t.text_tertiary)
                    .child(line.text)
                    .into_any_element(),
                LineKind::Me => div()
                    .w_full()
                    .flex()
                    .flex_row()
                    .justify_end()
                    .child(
                        div()
                            .max_w(relative(0.8))
                            .px(px(12.))
                            .py(px(8.))
                            .rounded(t.radius_tile)
                            .bg(t.accent)
                            .text_color(t.on_accent)
                            .child(line.text),
                    )
                    .into_any_element(),
                LineKind::Peer => div()
                    .w_full()
                    .flex()
                    .flex_col()
                    .items_start()
                    .gap(px(4.))
                    .child(
                        div()
                            .max_w(relative(0.8))
                            .text_size(t.font_small)
                            .text_color(t.text_tertiary)
                            .child(line.who),
                    )
                    .child(
                        div()
                            .max_w(relative(0.8))
                            .px(px(12.))
                            .py(px(8.))
                            .rounded(t.radius_tile)
                            .bg(t.control_hover)
                            .text_color(t.text_primary)
                            .child(line.text),
                    )
                    .into_any_element(),
            });
        }
        list.into_any_element()
    }
}

impl RoomPanel {
    /// A title a member offered (`RoomPanel.qml:447-514`): "You have it", or Add to collection where this build
    /// downloads; what pressing Add did stays on the card.
    fn share_card(&self, who: &str, share: &Share, cx: &mut Context<Self>) -> AnyElement {
        let t = *Theme::get(cx);
        let s = self.service.read(cx);
        let have = s.have(share, cx);
        let can_take = s.can_take();
        let outcome = s.outcome(share.info_hash).map(|(text, added)| (text.to_owned(), added));
        let label = crate::share::card_label(share);
        let status = if have {
            Some("You have it.".to_owned())
        } else if !can_take {
            Some("This build can't download it.".to_owned())
        } else {
            outcome.as_ref().map(|(text, _)| text.clone())
        };
        let added = outcome.is_some_and(|(_, added)| added);
        let hash = crate::app::hash_hex(&share.info_hash);
        let mut card = div()
            .max_w(px(420.))
            .p(px(12.))
            .flex()
            .flex_col()
            .gap(px(8.))
            .rounded(t.radius_tile)
            .bg(t.control_hover)
            .child(
                div()
                    .text_size(t.font_small)
                    .text_color(t.text_tertiary)
                    .child(format!("{who} shared")),
            )
            .child(div().text_color(t.text_primary).child(label));
        if !share.name.is_empty() && share.name != share.title_text {
            card = card.child(
                div()
                    .text_size(t.font_small)
                    .text_color(t.text_secondary)
                    .child(share.name.clone()),
            );
        }
        if let Some(status) = status {
            card = card.child(div().text_size(t.font_small).text_color(t.text_secondary).child(status));
        }
        if can_take && !have && !added {
            let offer = share.clone();
            card = card.child(
                button(
                    SharedString::from(format!("room-take-{}", &hash[..12])),
                    "Add to collection",
                    None,
                    ButtonKind::Secondary,
                    cx,
                )
                .on_click(cx.listener(move |this, _, _, cx| {
                    let offer = offer.clone();
                    this.service.update(cx, |s, cx| s.take(&offer, cx));
                })),
            );
        }
        card.into_any_element()
    }
}

/// `b`, dimmed and inert when not `usable` (its click handler checks too).
fn enabled<E: Styled>(b: E, usable: bool) -> E {
    if usable { b } else { b.opacity(0.4) }
}

impl Focusable for RoomPanel {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for RoomPanel {
    #[allow(clippy::too_many_lines, reason = "the panel's parts, top to bottom")]
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = *Theme::get(cx);
        let phase = self.service.read(cx).phase();
        let in_room = phase == Phase::InRoom;
        // Leaving a room: nothing left to act on, and no draft carried into the next one.
        if phase != self.last_phase {
            if phase != Phase::InRoom {
                self.menu_open = false;
                if let Some((dialog, _, _)) = &self.confirm {
                    dialog.update(cx, Dialog::owner_hidden);
                }
            }
            if phase == Phase::Idle {
                self.chat_field.update(cx, |f, cx| f.set_text("", cx));
            }
            // In the room with the panel showing: the keys go to the chat, not to the code field that just went.
            if phase == Phase::InRoom && dock_open(cx) {
                let handle = self.chat_field.read(cx).focus_handle(cx);
                window.focus(&handle, cx);
            }
            self.following = true;
            self.last_phase = phase;
        }
        // Keyboard users land in the panel's field when the dock opens (`Main.qml:213-215`).
        let open = dock_open(cx);
        if open && !self.was_open {
            let field = if in_room {
                Some(&self.chat_field)
            } else if phase == Phase::Idle {
                Some(&self.code_field)
            } else {
                None
            };
            if let Some(field) = field {
                let handle = field.read(cx).focus_handle(cx);
                window.focus(&handle, cx);
            }
        }
        self.was_open = open;

        let title = div()
            .flex_1()
            .min_w_0()
            .text_size(t.font_title)
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(t.text_primary)
            .text_ellipsis()
            .whitespace_nowrap()
            .overflow_hidden()
            .child(if in_room { "Room" } else { "Join a room" });
        let mut head = div()
            .relative()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(8.))
            .child(title);
        if in_room {
            head = head.child(
                icon_button(
                    "room-menu-button",
                    Icon::DotsThreeVertical,
                    IconButtonSize::Large,
                    "Room settings",
                    cx,
                )
                .when(self.menu_open, |b| b.bg(t.control_hover))
                .on_click(cx.listener(|this, _, _, cx| {
                    this.menu_open = !this.menu_open;
                    cx.notify();
                })),
            );
            if self.menu_open {
                head = head.child(
                    div()
                        .absolute()
                        .top(t.icon_button_large + px(8.))
                        .right_0()
                        .child(self.menu(cx)),
                );
            }
        }
        if matches!(phase, Phase::Joining | Phase::Creating) {
            // A wrong code would otherwise leave the form locked for a minute.
            head = head.child(
                button("room-cancel", "Cancel", None, ButtonKind::Secondary, cx)
                    .on_click(cx.listener(|this, _, _, cx| this.service.update(cx, RoomService::leave))),
            );
        }

        let mut column = div()
            .id("room-panel")
            .track_focus(&self.focus)
            .key_context("RoomPanel")
            .on_key_down(cx.listener(|this, ev: &KeyDownEvent, _, cx| {
                if ev.keystroke.key == "escape" && this.menu_open {
                    this.menu_open = false;
                    cx.stop_propagation();
                    cx.notify();
                }
            }))
            .size_full()
            .pt(px(24.)) // below the dock's own margin, as `RoomPanel.qml:47`
            .flex()
            .flex_col()
            .gap(px(16.))
            .font_family(FONT_FAMILY)
            .text_size(t.font_body)
            .child(head);
        if !in_room {
            column = column.child(self.outside(phase, cx));
        }
        if in_room && let Some(requests) = self.requests(cx) {
            column = column.child(requests);
        }
        if let Some(error) = self.service.read(cx).error() {
            column = column.child(div().text_color(t.danger).child(error.to_owned()));
        }
        if in_room {
            let can_send = self.can_send(cx);
            column = column
                .child(div().h(px(1.)).bg(t.divider).flex_none())
                .child(self.chat(cx))
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(12.))
                        .flex_none()
                        .child(div().flex_1().min_w_0().child(self.chat_field.clone()))
                        .child(
                            enabled(button("room-send", "Send", None, ButtonKind::Primary, cx), can_send)
                                .on_click(cx.listener(|this, _, _, cx| this.send_chat(cx))),
                        ),
                );
        }
        let viewport = window.viewport_size();
        column.children(self.confirm.as_ref().map(|(dialog, _, _)| {
            // Over the whole window, as the Qt dialog.
            deferred(
                anchored()
                    .position(point(px(0.), px(0.)))
                    .child(div().w(viewport.width).h(viewport.height).child(dialog.clone())),
            )
            .with_priority(2)
        }))
    }
}
