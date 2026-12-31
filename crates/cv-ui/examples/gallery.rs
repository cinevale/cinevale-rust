//! Every cv-ui component on the themed page, to look at and compare.
//!
//! `cargo run -p cv-ui --example gallery [-- --toast] [-- --dialog]`: the flags open a toast or the dialog at start
//! (for screenshots). The dialog's action fails the first time and succeeds the second, to show both.

use std::time::Duration;

use cv_ui::{
    Assets, ButtonKind, Dialog, DialogEvent, FONT_FAMILY, Icon, IconButtonSize, TextField, TextFieldEvent, Theme,
    Toasts, button, icon_button, player_button, progress_bar,
};
use gpui::{
    App, Bounds, Context, Entity, Focusable, FontWeight, IntoElement, ParentElement, Render,
    StatefulInteractiveElement as _, Styled, Subscription, Task, Window, WindowBounds, WindowOptions, div, prelude::*,
    px, size,
};

struct Gallery {
    toasts: Entity<Toasts>,
    search: Entity<TextField>,
    key: Entity<TextField>,
    _field_events: Vec<Subscription>,
    dialog: Entity<Dialog>,
    attempts: u32,
    work: Option<Task<()>>,
    _events: Subscription,
}

impl Gallery {
    fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let toasts = cx.new(Toasts::new);
        let search = cx.new(|cx| TextField::new("Search movies and series", cx));
        let key = cx.new(|cx| TextField::new("TMDB API key", cx).secret());
        let field_events = vec![
            cx.subscribe(&search, |this, _, event: &TextFieldEvent, cx| {
                if let TextFieldEvent::Submitted(text) = event {
                    this.toasts
                        .update(cx, |t, cx| t.show(format!("Searching for “{text}”"), cx));
                }
            }),
            cx.subscribe(&key, |this, _, event: &TextFieldEvent, cx| {
                if let TextFieldEvent::Submitted(text) = event {
                    let n = text.chars().count();
                    this.toasts
                        .update(cx, |t, cx| t.show(format!("A key of {n} characters"), cx));
                }
            }),
        ];
        let dialog = cx.new(|cx| {
            Dialog::new(
                "Delete this recording?",
                "It's removed from your computer. This can't be undone.",
                "Delete",
                ButtonKind::Danger,
                cx,
            )
        });
        let events = cx.subscribe_in(&dialog, window, |this, dialog, event, _window, cx| match event {
            DialogEvent::Action => {
                this.attempts += 1;
                let fail = this.attempts == 1;
                let dialog = dialog.clone();
                // Pretend work, owned by the gallery so it's dropped with it.
                this.work = Some(cx.spawn(async move |this, cx| {
                    cx.background_executor().timer(Duration::from_millis(600)).await;
                    dialog.update(cx, |d, cx| {
                        if fail {
                            d.action_failed("The file is in use. Close it elsewhere, then try again.", cx);
                        } else {
                            d.action_done(cx);
                        }
                    });
                    let _ = this.update(cx, |this, _| this.work = None);
                }));
            }
            DialogEvent::Closed(reason) => {
                this.toasts
                    .update(cx, |t, cx| t.show(format!("Dialog closed ({reason:?})."), cx));
            }
        });
        Self {
            toasts,
            search,
            key,
            _field_events: field_events,
            dialog,
            attempts: 0,
            work: None,
            _events: events,
        }
    }
}

impl Render for Gallery {
    #[allow(clippy::too_many_lines, reason = "the whole example screen, laid out in one place")]
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = *Theme::get(cx);
        let label = |text: &'static str| div().text_size(t.font_small).text_color(t.text_tertiary).child(text);
        let row = || div().flex().flex_row().flex_wrap().items_center().gap(t.gap);
        let icons = Icon::ALL.iter().enumerate().map(|(i, &icon)| {
            icon_button(("icon", i), icon, IconButtonSize::Normal, format!("{icon:?}"), cx).on_click(cx.listener(
                move |this, _, _, cx| {
                    this.toasts.update(cx, |t, cx| t.show(format!("{icon:?}"), cx));
                },
            ))
        });

        div()
            .relative()
            .size_full()
            .bg(t.page_background())
            .font_family(FONT_FAMILY)
            .text_color(t.text_primary)
            .child(
                div()
                    .size_full()
                    .p(t.margin)
                    .flex()
                    .flex_col()
                    .gap(t.row_gap)
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(8.))
                            .child(
                                div()
                                    .text_size(t.font_hero)
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child("Cinevale"),
                            )
                            .child(
                                div()
                                    .text_size(t.font_body)
                                    .text_color(t.text_secondary)
                                    .child("The theme and components every screen is built from."),
                            ),
                    )
                    .child(
                        div().flex().flex_col().gap(t.gap).child(label("BUTTONS")).child(
                            row()
                                .child(button("play", "Play", Some(Icon::Play), ButtonKind::Primary, cx))
                                .child(button("details", "Details", None, ButtonKind::Secondary, cx))
                                .child(button(
                                    "trailer",
                                    "Watch trailer",
                                    Some(Icon::MonitorPlay),
                                    ButtonKind::Secondary,
                                    cx,
                                ))
                                .child(button("delete", "Delete", Some(Icon::Trash), ButtonKind::Danger, cx)),
                        ),
                    )
                    .child(
                        div().flex().flex_col().gap(t.gap).child(label("ICON BUTTONS")).child(
                            row()
                                .child(icon_button(
                                    "drawer",
                                    Icon::CaretLeft,
                                    IconButtonSize::Large,
                                    "More",
                                    cx,
                                ))
                                .child(icon_button(
                                    "settings",
                                    Icon::Gear,
                                    IconButtonSize::Large,
                                    "Settings",
                                    cx,
                                ))
                                .children(icons),
                        ),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(t.gap)
                            .child(label("TEXT FIELDS"))
                            .child(div().w(px(420.)).child(self.search.clone()))
                            .child(div().w(px(420.)).child(self.key.clone())),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(t.gap)
                            .child(label("PLAYER"))
                            .child(player_preview(cx)),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(t.gap)
                            .child(label("DIALOG AND TOAST"))
                            .child(
                                row()
                                    .child(
                                        button("open-dialog", "Open the dialog", None, ButtonKind::Secondary, cx)
                                            .on_click(cx.listener(|this, _, window, cx| {
                                                this.dialog.update(cx, |d, cx| d.open(window, cx));
                                            })),
                                    )
                                    .child(
                                        button("show-toast", "Show a toast", None, ButtonKind::Secondary, cx).on_click(
                                            cx.listener(|this, _, _, cx| {
                                                this.toasts.update(cx, |t, cx| t.show("Saved.", cx));
                                            }),
                                        ),
                                    ),
                            ),
                    ),
            )
            .child(self.toasts.clone())
            .child(self.dialog.clone())
    }
}

/// The player's colours over a stand-in picture: the top and bottom scrims, the title, the progress bar and the round
/// controls.
fn player_preview(cx: &mut Context<Gallery>) -> impl IntoElement {
    let t = *Theme::get(cx);
    let controls = [
        Icon::Rewind,
        Icon::Pause,
        Icon::FastForward,
        Icon::SpeakerHigh,
        Icon::Subtitles,
        Icon::CornersOut,
    ];
    div()
        .relative()
        .w(px(640.))
        .h(px(360.))
        .rounded(t.radius_tile)
        .overflow_hidden()
        // A stand-in for a frame of video: a dusk sky.
        .bg(gpui::linear_gradient(
            160.,
            gpui::linear_color_stop(gpui::rgb(0x3d_6c8f), 0.),
            gpui::linear_color_stop(gpui::rgb(0xc9_8a4b), 1.),
        ))
        .child(
            div()
                .absolute()
                .top_0()
                .left_0()
                .right_0()
                .h(px(110.))
                .bg(gpui::linear_gradient(
                    180.,
                    gpui::linear_color_stop(t.player_scrim_top, 0.),
                    gpui::linear_color_stop(gpui::rgba(0x0000_0000), 1.),
                ))
                .p(px(16.))
                .child(
                    div()
                        .text_size(t.font_title)
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(t.player_text)
                        .child("Sintel"),
                )
                .child(
                    div()
                        .text_size(t.font_small)
                        .text_color(t.player_text_secondary)
                        .child("2010 · 15 min"),
                ),
        )
        .child(
            div()
                .absolute()
                .bottom_0()
                .left_0()
                .right_0()
                .h(px(140.))
                .bg(gpui::linear_gradient(
                    0.,
                    gpui::linear_color_stop(t.player_scrim_bottom, 0.),
                    gpui::linear_color_stop(gpui::rgba(0x0000_0000), 1.),
                ))
                .flex()
                .flex_col()
                .justify_end()
                .gap(px(10.))
                .p(px(16.))
                .child(progress_bar(0.42, 0.6, cx))
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(10.))
                        .children(
                            controls
                                .iter()
                                .enumerate()
                                .map(|(i, &c)| player_button(("player", i), c, px(40.), format!("{c:?}"), cx)),
                        )
                        .child(div().flex_1())
                        .child(
                            div()
                                .text_size(t.font_small)
                                .text_color(t.player_text_secondary)
                                .child("6:18 / 14:48"),
                        ),
                ),
        )
}

fn main() {
    let open_dialog = std::env::args().any(|a| a == "--dialog");
    let show_toast = std::env::args().any(|a| a == "--toast");
    let fill_fields = std::env::args().any(|a| a == "--fields");
    gpui_platform::application()
        .with_assets(Assets)
        .run(move |cx: &mut App| {
            if let Err(e) = cv_ui::init(cx) {
                eprintln!("the UI font couldn't be loaded: {e:#}");
            }
            let bounds = Bounds::centered(None, size(px(1280.), px(1180.)), cx);
            let options = WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                ..WindowOptions::default()
            };
            cx.open_window(options, move |window, cx| {
                cx.new(|cx| {
                    let gallery = Gallery::new(window, cx);
                    if show_toast {
                        gallery.toasts.update(cx, |t, cx| {
                            t.show("Couldn't reach TMDB. Check your connection, then try again.", cx);
                        });
                    }
                    if fill_fields {
                        gallery
                            .key
                            .update(cx, |f, cx| f.set_text("0123456789abcdef0123456789abcdef", cx));
                        gallery.search.update(cx, |f, cx| {
                            f.set_text(
                                "The Lord of the Rings: The Return of the King (2003), extended edition",
                                cx,
                            );
                        });
                        let focus = gallery.search.read(cx).focus_handle(cx);
                        window.focus(&focus, cx);
                    }
                    if open_dialog {
                        gallery.dialog.update(cx, |d, cx| d.open(window, cx));
                    }
                    gallery
                })
            })
            // An example: the task only waits for the window and ends with the app. The app owns its own.
            .detach();
            cx.activate(true);
        });
}
