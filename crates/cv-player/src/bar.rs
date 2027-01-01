//! The player's controls (`PLAN.md` §1.1): VLC's layout in the app's look. In a window, a bar docked along the
//! bottom; in full screen, VLC's floating panel. Both are drawn from the player's state by [`PlayerCore`]'s render;
//! what they do is the core's ([`Control`]).

use std::cell::Cell;
use std::rc::Rc;

use cv_app_api::player::{LiveState, PlayerState, SyncView};
use cv_player_rules::format_time;
use cv_player_rules::limits::{VOLUME_FULL, VOLUME_MAX};
use cv_player_rules::shape::{ASPECTS, CROPS};
use cv_ui::Tooltip;
use cv_ui::{
    FONT_FAMILY, Icon, Theme, bar_button, bar_button_showing, disc_button, faded, icon, progress_bar, text_bar_button,
};
use gpui::{
    AnyElement, Bounds, Context, ElementId, FontWeight, InteractiveElement, IntoElement, MouseButton, MouseDownEvent,
    ParentElement, Pixels, StatefulInteractiveElement as _, Styled, Window, canvas, div, linear_color_stop,
    linear_gradient, px, relative,
};

use crate::core::{Control, PlayerCore, ViewFlags};
use crate::lists::{BUTTONS, List, shape_text, speed_text};
use crate::playlist::Repeat;

/// A slider's bounds, as last drawn (where a click lands on it).
pub type Area = Rc<Cell<Bounds<Pixels>>>;

/// Where `x` falls along `area`, from 0 to 1.
pub fn fraction(area: &Area, x: Pixels) -> f32 {
    let b = area.get();
    let width = f32::from(b.size.width);
    if width <= 0.0 {
        0.0
    } else {
        (f32::from(x - b.origin.x) / width).clamp(0.0, 1.0)
    }
}

/// A slider: a thin track, filled to `filled` (0 to 1), in a taller strip that takes the clicks. Its bounds go to
/// `area` each frame; a press starts `start` at where it landed.
fn slider(
    id: &'static str,
    filled: f32,
    knob: bool,
    area: &Area,
    start: fn(&mut PlayerCore, f32, &mut Context<PlayerCore>),
    cx: &mut Context<PlayerCore>,
) -> AnyElement {
    let record = area.clone();
    let hit = area.clone();
    let t = Theme::get(cx);
    let share = if filled.is_finite() { filled.clamp(0., 1.) } else { 0. };
    cv_ui::tracked_div(id)
        .relative()
        .flex()
        .items_center()
        .h(px(16.))
        .cursor_pointer()
        .child(progress_bar(filled, filled, cx))
        // The volume's mark at full (100 %): above it is amplified. Dark over the filled track, light past it.
        .children(knob.then(|| {
            let full = f32::from(VOLUME_FULL) / f32::from(VOLUME_MAX);
            div()
                .absolute()
                .left(relative(full))
                .w(px(2.))
                .h(px(10.))
                .rounded_full()
                .bg(if share > full {
                    t.player_scrim_bottom
                } else {
                    t.player_text_secondary
                })
        }))
        // The volume's knob, as in the reference: a dot at the level.
        .children(knob.then(|| {
            div()
                .absolute()
                .left(relative(share))
                .ml(px(-6.))
                .size(px(12.))
                .rounded_full()
                .bg(t.progress_played)
        }))
        .child(
            canvas(move |bounds, _, _| record.set(bounds), |_, (), _, _| {})
                .absolute()
                .size_full(),
        )
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |core, e: &MouseDownEvent, _, cx| {
                cx.stop_propagation();
                start(core, fraction(&hit, e.position.x), cx);
            }),
        )
        .into_any_element()
}

/// A flat control (an icon, no disc) that runs `run` on the core; `size` is the icon's.
fn control(
    id: &'static str,
    icon: Icon,
    size: f32,
    label: impl Into<gpui::SharedString>,
    run: Control,
    cx: &mut Context<PlayerCore>,
) -> AnyElement {
    bar_button(ElementId::from(id), icon, px(size), label, cx)
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_click(cx.listener(move |core, _, window, cx| core.run(run, window, cx)))
        .into_any_element()
}

/// Back or forward: on live, back only with a second or more cached behind, forward only when behind live
/// (`PlayerView.qml:546`).
fn skip_control(
    look: &Look<'_>,
    id: &'static str,
    icon: Icon,
    size: f32,
    label: &'static str,
    run: Control,
    cx: &mut Context<PlayerCore>,
) -> AnyElement {
    let greyed = look.state.live.as_ref().is_some_and(|live| match run {
        Control::Back => live.back < std::time::Duration::from_secs(1),
        _ => live.at_live,
    });
    if greyed {
        bar_button(ElementId::from(id), icon, px(size), label, cx)
            .opacity(0.35)
            .cursor_default()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .into_any_element()
    } else {
        control(id, icon, size, label, run, cx)
    }
}

/// The live minute bar (`PlayerView.qml:564-605`): the last minute, the playhead where playback is in it; a press
/// goes there (within what's cached). Shown once something is cached behind.
fn minute_bar(look: &Look<'_>, live: &LiveState, cx: &mut Context<PlayerCore>) -> Option<AnyElement> {
    if live.back < std::time::Duration::from_secs(1) {
        return None;
    }
    let rewind = cv_player_rules::limits::LIVE_REWIND;
    #[allow(clippy::cast_possible_truncation, reason = "a share between 0 and 1")]
    let at = ((rewind - live.behind.as_secs_f64().min(rewind)) / rewind) as f32;
    Some(
        div()
            .w(px(160.))
            .child(slider(
                "player-live-bar",
                at,
                true,
                look.seek_area,
                PlayerCore::live_bar_from,
                cx,
            ))
            .into_any_element(),
    )
}

/// The LIVE mark (`PlayerView.qml:564-605`): a red dot and LIVE at the edge; behind it, grey with how far, and a click
/// goes back to live.
fn live_mark(live: &LiveState, cx: &mut Context<PlayerCore>) -> AnyElement {
    let t = *Theme::get(cx);
    let behind = !live.at_live;
    let mark = cv_ui::tracked_div("player-live")
        .flex()
        .items_center()
        .gap(px(6.))
        .px(px(8.))
        .h(px(26.))
        .rounded_full()
        .font_family(FONT_FAMILY)
        .text_size(t.font_small)
        .font_weight(FontWeight::SEMIBOLD)
        .child(
            div()
                .size(px(8.))
                .rounded_full()
                .bg(if behind { t.player_text_secondary } else { t.danger }),
        );
    if behind {
        mark.text_color(t.player_text_secondary)
            .cursor_pointer()
            .hover(|s| s.bg(t.player_control_hover))
            .child(format!("LIVE −{}", format_time(live.behind.as_secs_f64())))
            .tooltip(cv_ui::Tooltip::text("Back to live"))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(cx.listener(|core, _, _, cx| core.go_live(cx)))
            .into_any_element()
    } else {
        mark.text_color(t.player_text).child("LIVE").into_any_element()
    }
}

/// The time, elapsed or (after a click) remaining, against the length.
fn time(state: &PlayerState, shown_at: f32, remaining: bool, cx: &mut Context<PlayerCore>) -> AnyElement {
    let t = Theme::get(cx);
    let length = state.duration.map_or(0.0, |d| d.as_secs_f64());
    let at = f64::from(shown_at) * length;
    let now = if remaining {
        format!("−{}", format_time(length - at))
    } else {
        format_time(at)
    };
    cv_ui::tracked_div("player-time")
        .text_size(t.font_small)
        .text_color(t.player_text)
        .cursor_pointer()
        .child(format!("{now} / {}", format_time(length)))
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_click(cx.listener(|core, _, window, cx| core.run(Control::ToggleRemaining, window, cx)))
        .into_any_element()
}

/// What both bars show.
pub struct Look<'a> {
    /// The player's state.
    pub state: &'a PlayerState,
    /// Where the seek bar's handle is, 0 to 1 (the drag, while dragging).
    pub played: f32,
    /// Remaining time shown in place of elapsed.
    pub remaining: bool,
    /// The seek bar's bounds.
    pub seek_area: &'a Area,
    /// The volume bar's bounds.
    pub volume_area: &'a Area,
    /// Each list button's bounds, by [`List::anchor`] (the list opens above it).
    pub list_areas: &'a [Area; BUTTONS],
    /// The View menu's switches (Previous/Next and Shuffle/Repeat on the bar).
    pub view: ViewFlags,
    /// Random on.
    pub random: bool,
    /// The repeat mode.
    pub repeat: Repeat,
    /// In a room: what the room shows on the bar.
    pub room: Option<&'a SyncView>,
    /// The caret's row shows above the bar.
    pub more: bool,
}

/// In a room: its status line ("Waiting for Ana") and, in free play, Sync to host. Nothing when there's neither.
fn room_status(look: &Look<'_>, cx: &mut Context<PlayerCore>) -> Option<AnyElement> {
    let room = look.room?;
    if room.notice.is_none() && !room.can_sync_to_host {
        return None;
    }
    let t = *Theme::get(cx);
    Some(
        div()
            .flex()
            .items_center()
            .gap(px(8.))
            .min_w_0()
            .children(room.notice.clone().map(|notice| {
                cv_ui::tracked_div("player-room-notice")
                    .max_w(px(280.))
                    .overflow_hidden()
                    .text_ellipsis()
                    .whitespace_nowrap()
                    .text_size(t.font_small)
                    .text_color(t.player_text_secondary)
                    .child(notice)
            }))
            .children(room.can_sync_to_host.then(|| {
                text_bar_button(
                    "player-sync-host",
                    "Sync to host",
                    px(12.),
                    "Go to where the host is",
                    cx,
                )
                .rounded_full()
                .border_1()
                .border_color(faded(t.player_text, 0.3))
                .text_size(t.font_small)
                .text_color(t.player_text)
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(cx.listener(|core, _, _, cx| core.sync_to_host(cx)))
            }))
            .into_any_element(),
    )
}

/// Previous and Next, when View shows them (VLC's toolbar buttons).
fn previous_next(look: &Look<'_>, cx: &mut Context<PlayerCore>) -> Option<(AnyElement, AnyElement)> {
    look.view.previous_next.then(|| {
        (
            control(
                "player-previous",
                Icon::SkipBack,
                20.,
                "Previous",
                Control::Previous,
                cx,
            ),
            control("player-next", Icon::SkipForward, 20., "Next", Control::Next, cx),
        )
    })
}

/// Random and Repeat, when View shows them: lit when on; Repeat's icon says One or All.
fn shuffle_repeat(look: &Look<'_>, cx: &mut Context<PlayerCore>) -> Vec<AnyElement> {
    if !look.view.shuffle_repeat {
        return Vec::new();
    }
    let dim = |on: bool, button: gpui::Stateful<gpui::Div>| if on { button } else { button.opacity(0.45) };
    let random = dim(
        look.random,
        bar_button(ElementId::from("player-random"), Icon::Shuffle, px(20.), "Random", cx),
    )
    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
    .on_click(cx.listener(|core, _, window, cx| core.run(Control::Random, window, cx)));
    let (icon, label) = match look.repeat {
        Repeat::One => (Icon::RepeatOnce, "Repeat One"),
        Repeat::All | Repeat::Off => (
            Icon::Repeat,
            if look.repeat == Repeat::All {
                "Repeat All"
            } else {
                "Repeat"
            },
        ),
    };
    let repeat = dim(
        look.repeat != Repeat::Off,
        bar_button(ElementId::from("player-repeat"), icon, px(20.), label, cx),
    )
    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
    .on_click(cx.listener(|core, _, window, cx| core.run(Control::Repeat, window, cx)));
    vec![random.into_any_element(), repeat.into_any_element()]
}

/// What a list button shows.
enum Face {
    Icon(Icon),
    Text(String),
}

/// The button that opens `list`. Its bounds go to its area each frame.
fn list_button(look: &Look<'_>, list: List, face: Face, cx: &mut Context<PlayerCore>) -> AnyElement {
    let label: gpui::SharedString = match list {
        List::Audio => "Audio track".into(),
        List::Subtitles => "Subtitles".into(),
        List::Speed => "Playback speed".into(),
        List::Aspect => format!("Aspect ratio · {}", shape_text(look.state.aspect, &ASPECTS)).into(),
        List::Crop => format!("Crop · {}", shape_text(look.state.crop, &CROPS)).into(),
        List::Quality => "Video quality".into(),
    };
    let id = ElementId::from(gpui::SharedString::from(format!("player-{}-button", list.name())));
    let button = match face {
        Face::Text(text) => text_bar_button(id, text, px(20.), label, cx),
        Face::Icon(which) => bar_button(id, which, px(20.), label, cx),
    };
    let record = look.list_areas[list.anchor()].clone();
    button
        .relative()
        .child(
            canvas(move |bounds, _, _| record.set(bounds), |_, (), _, _| {})
                .absolute()
                .size_full(),
        )
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_click(cx.listener(move |core, _, _, cx| core.toggle_list(Some(list), cx)))
        .into_any_element()
}

/// The list buttons, as the bar shows them: speed, audio (with two or more tracks), subtitles.
fn list_buttons(look: &Look<'_>, cx: &mut Context<PlayerCore>) -> Vec<AnyElement> {
    let speed = if (look.state.speed - 1.0).abs() < 1e-9 {
        "1×".to_owned()
    } else {
        speed_text(look.state.speed)
    };
    // No speed on live (`PlayerView.qml:636`).
    let mut buttons = Vec::new();
    // An adaptive stream with a choice (`PlayerView.qml` qualityButton): the quality playing, or Auto before it's
    // known.
    if look.state.qualities.len() > 1 {
        let playing = look.state.qualities.iter().find(|q| q.playing);
        let text = playing.map_or_else(|| "Auto".to_owned(), crate::lists::quality_text);
        buttons.push(list_button(look, List::Quality, Face::Text(text), cx));
    }
    if look.state.live.is_none() {
        buttons.push(list_button(look, List::Speed, Face::Text(speed), cx));
    }
    if look.state.audio_tracks.len() >= 2 {
        buttons.push(list_button(look, List::Audio, Face::Icon(Icon::Translate), cx));
    }
    buttons.push(list_button(look, List::Subtitles, Face::Icon(Icon::Subtitles), cx));
    buttons
}

fn volume(look: &Look<'_>, cx: &mut Context<PlayerCore>) -> AnyElement {
    let (icon, label) = if look.state.muted {
        (Icon::SpeakerX, "Unmute (M)")
    } else {
        (Icon::SpeakerHigh, "Mute (M)")
    };
    let level = if look.state.muted {
        0.0
    } else {
        f32::from(look.state.volume) / f32::from(VOLUME_MAX)
    };
    div()
        .flex()
        .items_center()
        .gap(px(6.))
        .child(control("player-mute", icon, 20., label, Control::ToggleMute, cx))
        .child(
            cv_ui::tracked_div("player-volume-box")
                .w(px(80.))
                .tooltip(Tooltip::text(format!("Volume {} %", look.state.volume)))
                .child(slider(
                    "player-volume",
                    level,
                    true,
                    look.volume_area,
                    PlayerCore::volume_from,
                    cx,
                )),
        )
        .into_any_element()
}

fn play_pause(state: &PlayerState, size: f32, cx: &mut Context<PlayerCore>) -> AnyElement {
    if state.paused {
        control("player-play", Icon::Play, size, "Play (Space)", Control::PlayPause, cx)
    } else {
        control(
            "player-play",
            Icon::Pause,
            size,
            "Pause (Space)",
            Control::PlayPause,
            cx,
        )
    }
}

/// In a window: a flat bar along the bottom over a fade (the reference build's: play, back, forward; the seek bar;
/// the time; volume with its knob; full screen).
pub fn docked(look: &Look<'_>, window: &Window, cx: &mut Context<PlayerCore>) -> AnyElement {
    let t = *Theme::get(cx);
    let has_length = look.state.duration.is_some();
    let is_live = look.state.live.is_some();
    let wide = f32::from(window.viewport_size().width) > 700.0;
    let row = div()
        .flex()
        .items_center()
        .gap(px(6.))
        .children(previous_next(look, cx).map(|(previous, _)| previous))
        .child(play_pause(look.state, 20., cx))
        .children(previous_next(look, cx).map(|(_, next)| next))
        .child(skip_control(
            look,
            "player-back",
            Icon::Rewind,
            20.,
            "Back 10 seconds (←)",
            Control::Back,
            cx,
        ))
        .child(skip_control(
            look,
            "player-forward",
            Icon::FastForward,
            20.,
            "Forward 10 seconds (→)",
            Control::Forward,
            cx,
        ))
        .children(shuffle_repeat(look, cx))
        .children(room_status(look, cx))
        .children(look.state.live.as_ref().map(|live| live_mark(live, cx)))
        .children(look.state.live.as_ref().and_then(|live| minute_bar(look, live, cx)))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .mx(px(10.))
                .children((has_length && !is_live).then(|| {
                    slider(
                        "player-seekbar",
                        look.played,
                        false,
                        look.seek_area,
                        PlayerCore::seek_from,
                        cx,
                    )
                })),
        )
        .children((has_length && !is_live).then(|| time(look.state, look.played, look.remaining, cx)))
        .children(list_buttons(look, cx))
        .children(wide.then(|| volume(look, cx)))
        .child(control(
            "player-playlist",
            Icon::ListBullets,
            20.,
            if look.view.playlist {
                "Hide playlist"
            } else {
                "Show playlist"
            },
            Control::Playlist,
            cx,
        ))
        .child(control(
            "player-fullscreen",
            Icon::CornersOut,
            20.,
            "Full screen (F)",
            Control::Fullscreen,
            cx,
        ))
        .child(more_button(look, cx));
    div()
        .id("player-bar")
        .absolute()
        .bottom_0()
        .left_0()
        .right_0()
        .px(t.margin)
        .pt(px(48.))
        .pb(px(14.))
        .bg(linear_gradient(
            180.,
            linear_color_stop(gpui::transparent_black(), 0.),
            linear_color_stop(t.player_scrim_bottom, 1.),
        ))
        .flex()
        .flex_col()
        .gap(px(8.))
        .font_family(FONT_FAMILY)
        .on_hover(cx.listener(|core, hovered: &bool, _, cx| core.bar_hovered(*hovered, cx)))
        .children(look.more.then(|| more_row(look, cx)))
        .child(row)
        .into_any_element()
}

/// The caret: shows the row of buttons above the bar, or hides it, turned over while it shows (`PlayerView.qml`
/// moreButton).
fn more_button(look: &Look<'_>, cx: &mut Context<PlayerCore>) -> AnyElement {
    let t = *Theme::get(cx);
    let caret = icon(Icon::CaretUp, px(20.), t.player_text);
    let (caret, label) = if look.more {
        let turned = gpui::Transformation::rotate(gpui::radians(std::f32::consts::PI));
        (caret.with_transformation(turned), "Fewer controls")
    } else {
        (caret, "More controls")
    };
    // Keyed by what it does, so its tooltip is made afresh when that changes under a pointer that stays (GPUI keeps a
    // tooltip for as long as the pointer stays on the element); the tests' id is the wrapper's.
    let inner = if look.more {
        "player-more-fewer"
    } else {
        "player-more-more"
    };
    cv_ui::tracked_div("player-more-button")
        .child(
            bar_button_showing(inner, caret, px(20.), label, cx)
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(cx.listener(|core, _, _, cx| core.toggle_more(cx))),
        )
        .into_any_element()
}

/// The caret's row (`PlayerView.qml` moreRow), right-aligned above the bar: what's used now and then, kept out of the
/// way until the caret opens it. Record (red while it does), the aspect ratio and crop lists, and Open video.
fn more_row(look: &Look<'_>, cx: &mut Context<PlayerCore>) -> AnyElement {
    let t = *Theme::get(cx);
    let recording = look.state.recording.is_some();
    let record = look.state.open.is_some().then(|| {
        let (shown, label) = if recording {
            (icon(Icon::RecordFill, px(20.), t.danger), "Stop recording (R)")
        } else {
            (icon(Icon::Record, px(20.), t.player_text), "Record (R)")
        };
        bar_button_showing("player-record-button", shown, px(20.), label, cx)
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(cx.listener(|core, _, window, cx| core.run(Control::Record, window, cx)))
    });
    div()
        .flex()
        .justify_end()
        .items_center()
        .gap(px(4.))
        .children(record)
        .child(list_button(look, List::Aspect, Face::Icon(Icon::FrameCorners), cx))
        .child(list_button(look, List::Crop, Face::Icon(Icon::Crop), cx))
        .child(
            bar_button("player-open-button", Icon::FolderOpen, px(20.), "Open video", cx)
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(cx.listener(|core, _, window, cx| core.open_another(window, cx))),
        )
        .into_any_element()
}

/// The panel's title line.
fn panel_title(title: String, cx: &mut Context<PlayerCore>) -> gpui::Div {
    let t = Theme::get(cx);
    div()
        .overflow_hidden()
        .text_ellipsis()
        .whitespace_nowrap()
        .text_center()
        .text_size(t.font_body)
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(t.player_text)
        .child(title)
}

/// The panel's middle row: the LIVE mark on live, else the seek row (when there's a length).
fn panel_middle(look: &Look<'_>, cx: &mut Context<PlayerCore>) -> Option<AnyElement> {
    match &look.state.live {
        Some(live) => Some(
            div()
                .flex()
                .justify_center()
                .child(live_mark(live, cx))
                .into_any_element(),
        ),
        None => look.state.duration.is_some().then(|| panel_seek(look, cx)),
    }
}

/// The panel's seek row: elapsed, the seek bar, the length (click for remaining).
fn panel_seek(look: &Look<'_>, cx: &mut Context<PlayerCore>) -> AnyElement {
    let t = *Theme::get(cx);
    let length = look.state.duration.map_or(0.0, |d| d.as_secs_f64());
    let at = f64::from(look.played) * length;
    let end = if look.remaining {
        format!("−{}", format_time(length - at))
    } else {
        format_time(length)
    };
    let time_text = |text: String| {
        div()
            .flex_none()
            .min_w(px(44.))
            .text_size(t.font_small)
            .text_color(t.player_text_secondary)
            .child(text)
    };
    div()
        .flex()
        .items_center()
        .gap(px(12.))
        .child(time_text(format_time(at)))
        .child(div().flex_1().min_w_0().child(slider(
            "player-seekbar",
            look.played,
            false,
            look.seek_area,
            PlayerCore::seek_from,
            cx,
        )))
        .child(
            time_text(end)
                .id("player-time")
                .flex()
                .justify_end()
                .cursor_pointer()
                .on_click(cx.listener(|core, _, window, cx| core.run(Control::ToggleRemaining, window, cx))),
        )
        .into_any_element()
}

/// In full screen: VLC's floating panel, in the docked bar's look. The title; elapsed, the seek bar and the length
/// (click for remaining); volume on the left, back, play on a white disc and forward in the middle, leaving full
/// screen on the right.
pub fn floating(look: &Look<'_>, window: &Window, cx: &mut Context<PlayerCore>) -> AnyElement {
    let t = *Theme::get(cx);
    let title = look.state.media.as_ref().map_or(String::new(), |m| m.title.clone());
    let width = (f32::from(window.viewport_size().width) - 48.0).min(720.0);
    let play = {
        let (icon, label) = if look.state.paused {
            (Icon::Play, "Play (Space)")
        } else {
            (Icon::Pause, "Pause (Space)")
        };
        disc_button("player-play", icon, px(22.), label, cx)
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(cx.listener(|core, _, window, cx| core.run(Control::PlayPause, window, cx)))
    };
    div()
        .absolute()
        .bottom(px(40.))
        .left_0()
        .right_0()
        .flex()
        .justify_center()
        .child(
            div()
                .id("player-panel")
                .w(px(width))
                .px(px(22.))
                .pt(px(16.))
                .pb(px(14.))
                .rounded(px(18.))
                .bg(faded(t.player_scrim_bottom, 0.9))
                .border_1()
                .border_color(faded(t.player_text, 0.1))
                .shadow_lg()
                .flex()
                .flex_col()
                .gap(px(12.))
                .font_family(FONT_FAMILY)
                .on_hover(cx.listener(|core, hovered: &bool, _, cx| core.bar_hovered(*hovered, cx)))
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .children(look.more.then(|| more_row(look, cx)))
                .child(panel_title(title, cx))
                .children(room_status(look, cx).map(|room| div().flex().justify_center().child(room)))
                .children(panel_middle(look, cx))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .child(div().flex_1().child(volume(look, cx)))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(18.))
                                .child(skip_control(
                                    look,
                                    "player-back",
                                    Icon::Rewind,
                                    24.,
                                    "Back 10 seconds (←)",
                                    Control::Back,
                                    cx,
                                ))
                                .child(play)
                                .child(skip_control(
                                    look,
                                    "player-forward",
                                    Icon::FastForward,
                                    24.,
                                    "Forward 10 seconds (→)",
                                    Control::Forward,
                                    cx,
                                )),
                        )
                        .child(
                            div()
                                .flex_1()
                                .flex()
                                .items_center()
                                .justify_end()
                                .gap(px(4.))
                                .children(list_buttons(look, cx))
                                .child(more_button(look, cx))
                                .child(control(
                                    "player-fullscreen",
                                    Icon::CornersIn,
                                    20.,
                                    "Leave full screen (F)",
                                    Control::Fullscreen,
                                    cx,
                                )),
                        ),
                ),
        )
        .into_any_element()
}

/// Where the seek bar shows the playhead, 0 to 1.
pub fn played(state: &PlayerState, drag: Option<f32>) -> f32 {
    drag.unwrap_or_else(|| {
        let length = state.duration.map_or(0.0, |d| d.as_secs_f64());
        if length > 0.0 {
            #[allow(clippy::cast_possible_truncation, reason = "a share between 0 and 1")]
            let share = (state.position.as_secs_f64() / length).clamp(0.0, 1.0) as f32;
            share
        } else {
            0.0
        }
    })
}

/// The REC badge (`PlayerView.qml:865-902`): a red dot, "REC" and the time; above the bar while it shows, in the
/// corner when it hides. A click stops recording.
pub fn rec_badge(recording_for: std::time::Duration, above_bar: bool, cx: &mut Context<PlayerCore>) -> AnyElement {
    let t = *Theme::get(cx);
    let badge = cv_ui::tracked_div("player-rec")
        .absolute()
        .right(t.margin)
        .flex()
        .items_center()
        .gap(px(6.))
        .px(px(10.))
        .py(px(4.))
        .rounded_full()
        .bg(faded(t.player_scrim_bottom, 0.85))
        .font_family(FONT_FAMILY)
        .text_size(t.font_small)
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(t.player_text)
        .cursor_pointer()
        .child(div().size(px(8.)).rounded_full().bg(t.danger))
        .child(format!("REC {}", format_time(recording_for.as_secs_f64())))
        .tooltip(cv_ui::Tooltip::text("Stop recording (R)"))
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_click(cx.listener(|core, _, window, cx| core.run(Control::Record, window, cx)));
    if above_bar {
        badge.bottom(px(76.)).into_any_element()
    } else {
        badge.top(t.margin).into_any_element()
    }
}
