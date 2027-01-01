//! VLC's Adjustments and Effects, in a window of its own beside the player's (the picture stays in full view while
//! it changes): a tab for the equalizer's preamp and ten bands (Audio ▸ Equalizer…), one for the picture's
//! brightness, contrast, saturation, hue, gamma and sharpness (Video ▸ Adjust Image…). Each row is a slider, with − and + for
//! one step. The rules (ranges, steps, labels) are plain functions here, tested without a window; the values live in
//! the core, which owns the window ([`TunerWindow`]) and closes it with the player.

use cv_ui::{ButtonKind, FONT_FAMILY, Icon, Theme, button, icon, progress_bar};
use gpui::{
    AnyElement, App, Context, FocusHandle, InteractiveElement, IntoElement, KeyDownEvent, MouseButton, MouseDownEvent,
    MouseMoveEvent, ParentElement, Render, SharedString, StatefulInteractiveElement as _, Styled, Subscription,
    WeakEntity, Window, canvas, div, px, relative,
};

use crate::bar::{Area, fraction};
use crate::core::PlayerCore;

/// Which panel shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TunerKind {
    /// Audio ▸ Equalizer…: the preamp, then the ten bands.
    Equalizer,
    /// Video ▸ Adjust Image…: brightness, contrast, saturation, hue, gamma, sharpen.
    Picture,
}

/// One slider: what it's called, its range and step, and how its value reads.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Row {
    /// For the test ids (`player-tuner-<key>`).
    pub key: &'static str,
    pub label: &'static str,
    pub min: f32,
    pub max: f32,
    pub step: f32,
    pub unit: Unit,
}

/// How a row's value reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Unit {
    /// "+6.0 dB".
    Decibels,
    /// "1.20" (VLC's brightness, contrast, saturation, gamma: 1 is unchanged; sharpen: 0 is).
    Factor,
    /// "30°".
    Degrees,
}

/// The equalizer's rows: the preamp, then VLC's bands.
pub const EQUALIZER_ROWS: [Row; 11] = [
    Row {
        key: "preamp",
        label: "Preamp",
        min: -20.0,
        max: 20.0,
        step: 0.5,
        unit: Unit::Decibels,
    },
    Row {
        key: "60",
        label: "60 Hz",
        min: -20.0,
        max: 20.0,
        step: 0.5,
        unit: Unit::Decibels,
    },
    Row {
        key: "170",
        label: "170 Hz",
        min: -20.0,
        max: 20.0,
        step: 0.5,
        unit: Unit::Decibels,
    },
    Row {
        key: "310",
        label: "310 Hz",
        min: -20.0,
        max: 20.0,
        step: 0.5,
        unit: Unit::Decibels,
    },
    Row {
        key: "600",
        label: "600 Hz",
        min: -20.0,
        max: 20.0,
        step: 0.5,
        unit: Unit::Decibels,
    },
    Row {
        key: "1k",
        label: "1 kHz",
        min: -20.0,
        max: 20.0,
        step: 0.5,
        unit: Unit::Decibels,
    },
    Row {
        key: "3k",
        label: "3 kHz",
        min: -20.0,
        max: 20.0,
        step: 0.5,
        unit: Unit::Decibels,
    },
    Row {
        key: "6k",
        label: "6 kHz",
        min: -20.0,
        max: 20.0,
        step: 0.5,
        unit: Unit::Decibels,
    },
    Row {
        key: "12k",
        label: "12 kHz",
        min: -20.0,
        max: 20.0,
        step: 0.5,
        unit: Unit::Decibels,
    },
    Row {
        key: "14k",
        label: "14 kHz",
        min: -20.0,
        max: 20.0,
        step: 0.5,
        unit: Unit::Decibels,
    },
    Row {
        key: "16k",
        label: "16 kHz",
        min: -20.0,
        max: 20.0,
        step: 0.5,
        unit: Unit::Decibels,
    },
];

/// The picture's rows, in VLC's ranges.
pub const PICTURE_ROWS: [Row; 6] = [
    Row {
        key: "brightness",
        label: "Brightness",
        min: 0.0,
        max: 2.0,
        step: 0.05,
        unit: Unit::Factor,
    },
    Row {
        key: "contrast",
        label: "Contrast",
        min: 0.0,
        max: 2.0,
        step: 0.05,
        unit: Unit::Factor,
    },
    Row {
        key: "saturation",
        label: "Saturation",
        min: 0.0,
        max: 3.0,
        step: 0.05,
        unit: Unit::Factor,
    },
    Row {
        key: "hue",
        label: "Hue",
        min: -180.0,
        max: 180.0,
        step: 5.0,
        unit: Unit::Degrees,
    },
    Row {
        key: "gamma",
        label: "Gamma",
        min: 0.01,
        max: 10.0,
        step: 0.05,
        unit: Unit::Factor,
    },
    Row {
        key: "sharpen",
        label: "Sharpen",
        min: 0.0,
        max: 2.0,
        step: 0.05,
        unit: Unit::Factor,
    },
];

/// The rows of `kind`.
#[must_use]
pub fn rows(kind: TunerKind) -> &'static [Row] {
    match kind {
        TunerKind::Equalizer => &EQUALIZER_ROWS,
        TunerKind::Picture => &PICTURE_ROWS,
    }
}

/// The value at `at` (0 to 1) along `row`'s slider, on its steps.
#[must_use]
pub fn value_at(row: &Row, at: f32) -> f32 {
    snap(row, row.min + at.clamp(0.0, 1.0) * (row.max - row.min))
}

/// Where `value` sits along `row`'s slider, 0 to 1.
#[must_use]
pub fn fraction_of(row: &Row, value: f32) -> f32 {
    ((value - row.min) / (row.max - row.min)).clamp(0.0, 1.0)
}

/// `value` one step up (or down), within the range.
#[must_use]
pub fn stepped(row: &Row, value: f32, up: bool) -> f32 {
    snap(row, if up { value + row.step } else { value - row.step })
}

/// `value` on the nearest step, within the range (the ends are steps too).
fn snap(row: &Row, value: f32) -> f32 {
    let value = if value.is_finite() { value } else { row.min };
    let steps = ((value - row.min) / row.step).round();
    (row.min + steps * row.step).clamp(row.min, row.max)
}

/// How `value` reads: "+6.0 dB", "1.20", "-30°".
#[must_use]
pub fn label(row: &Row, value: f32) -> String {
    match row.unit {
        Unit::Decibels => format!("{value:+.1} dB"),
        Unit::Factor => format!("{value:.2}"),
        Unit::Degrees => format!("{value:.0}°"),
    }
}

/// The window's title.
pub const WINDOW_TITLE: &str = "Adjustments and Effects";

/// The window's content: a tab for each panel and Reset, a row per value (scrolling when the window is short), and
/// Close.
pub fn render(kind: TunerKind, values: &[f32], areas: &[Area], cx: &mut Context<PlayerCore>) -> AnyElement {
    let t = *Theme::get(cx);
    let mut list = div().flex().flex_col().gap(px(10.)).px(px(20.)).py(px(12.));
    for (n, (row, area)) in rows(kind).iter().zip(areas).enumerate() {
        let value = values.get(n).copied().unwrap_or(row.min);
        list = list.child(row_view(n, row, value, area, cx));
    }
    cv_ui::tracked_div("player-tuner")
        .size_full()
        .flex()
        .flex_col()
        .bg(t.page)
        .font_family(FONT_FAMILY)
        .text_size(t.font_small)
        .text_color(t.player_text)
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(6.))
                .px(px(16.))
                .py(px(12.))
                .border_b_1()
                .border_color(t.divider)
                .child(tab(
                    "player-tuner-tab-equalizer",
                    "Equalizer",
                    TunerKind::Equalizer,
                    kind,
                    cx,
                ))
                .child(tab(
                    "player-tuner-tab-picture",
                    "Adjust Image",
                    TunerKind::Picture,
                    kind,
                    cx,
                ))
                .child(div().flex_1())
                .child(
                    small_button("player-tuner-reset", None, "Reset", cx)
                        .on_click(cx.listener(|core, _, _, cx| core.reset_tuner(cx))),
                ),
        )
        .child(
            div()
                .id("player-tuner-rows")
                .flex_1()
                .min_h_0()
                .overflow_y_scroll()
                .child(list),
        )
        .child(
            div()
                .flex()
                .justify_end()
                .px(px(16.))
                .py(px(12.))
                .border_t_1()
                .border_color(t.divider)
                .child(
                    button("player-tuner-close", "Close", None, ButtonKind::Secondary, cx)
                        .on_click(cx.listener(|core, _, _, cx| core.close_tuner(cx))),
                ),
        )
        .into_any_element()
}

/// A tab: the panel it shows, marked while it's the one showing.
fn tab(
    id: &'static str,
    label: &'static str,
    kind: TunerKind,
    showing: TunerKind,
    cx: &mut Context<PlayerCore>,
) -> gpui::Stateful<gpui::Div> {
    let t = *Theme::get(cx);
    let tab = cv_ui::tracked_div(id)
        .px(px(12.))
        .py(px(6.))
        .rounded_full()
        .text_size(t.font_body)
        .cursor_pointer()
        .child(label)
        .on_click(cx.listener(move |core, _, _, cx| core.show_tuner(kind, cx)));
    if kind == showing {
        tab.bg(t.surface).text_color(t.text_primary)
    } else {
        tab.text_color(t.text_secondary)
            .hover(move |s| s.bg(t.control_hover).text_color(t.text_primary))
    }
}

/// The Adjustments and Effects window's view: the core's panel, with the drags and Esc that happen in this window
/// passed to the core. It holds the core weakly (the core owns the window); with the core gone it shows nothing.
pub struct TunerWindow {
    core: WeakEntity<PlayerCore>,
    focus: FocusHandle,
    _changed: Option<Subscription>,
}

impl TunerWindow {
    /// The view for `core`'s panel; redrawn when the core changes.
    pub fn new(core: WeakEntity<PlayerCore>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let changed = core.upgrade().map(|core| cx.observe(&core, |_, _, cx| cx.notify()));
        let focus = cx.focus_handle();
        window.focus(&focus, cx);
        Self {
            core,
            focus,
            _changed: changed,
        }
    }
}

impl Render for TunerWindow {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        #[cfg(feature = "test-hooks")]
        cv_ui::test_ids::begin_frame(window, cx);
        #[cfg(not(feature = "test-hooks"))]
        let _ = window;
        let panel = self.core.update(cx, |core, cx| core.tuner_panel(cx)).ok().flatten();
        // Each passes its event to the core; a core that's gone (the player closing) has nothing to do with it, so
        // the updates' failures below are dropped on purpose.
        let (moved, released, escape) = (self.core.clone(), self.core.clone(), self.core.clone());
        let released_out = self.core.clone();
        div()
            .track_focus(&self.focus)
            .size_full()
            .on_mouse_move(move |e: &MouseMoveEvent, _, cx: &mut App| {
                let _ = moved.update(cx, |core, cx| core.tuner_pointer_moved(e, cx));
            })
            .on_mouse_up(MouseButton::Left, move |_, _, cx: &mut App| {
                let _ = released.update(cx, PlayerCore::tuner_released);
            })
            .on_mouse_up_out(MouseButton::Left, move |_, _, cx: &mut App| {
                let _ = released_out.update(cx, PlayerCore::tuner_released);
            })
            .on_key_down(move |e: &KeyDownEvent, _, cx: &mut App| {
                if e.keystroke.key == "escape" {
                    let _ = escape.update(cx, PlayerCore::close_tuner);
                }
            })
            .children(panel)
    }
}

/// One row: its name and value, then −, the slider and +.
fn row_view(n: usize, row: &Row, value: f32, area: &Area, cx: &mut Context<PlayerCore>) -> AnyElement {
    let t = *Theme::get(cx);
    let (record, hit) = (area.clone(), area.clone());
    let share = fraction_of(row, value);
    let id = |part: &str| SharedString::from(format!("player-tuner-{}{part}", row.key));
    div()
        .flex()
        .flex_col()
        .gap(px(4.))
        .child(
            div().flex().child(div().flex_1().child(row.label)).child(
                cv_ui::tracked_div(id("-value"))
                    .text_color(t.player_text_secondary)
                    .child(label(row, value)),
            ),
        )
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(8.))
                .child(
                    small_button(id("-down"), Some(Icon::Minus), "", cx)
                        .on_click(cx.listener(move |core, _, _, cx| core.step_tuner(n, false, cx))),
                )
                .child(
                    cv_ui::tracked_div(id(""))
                        .relative()
                        .flex_1()
                        .flex()
                        .items_center()
                        .h(px(16.))
                        .cursor_pointer()
                        .child(progress_bar(share, share, cx))
                        .child(
                            div()
                                .absolute()
                                .left(relative(share))
                                .ml(px(-6.))
                                .size(px(12.))
                                .rounded_full()
                                .bg(t.player_text),
                        )
                        .child(
                            canvas(move |bounds, _, _| record.set(bounds), |_, (), _, _| {})
                                .absolute()
                                .size_full(),
                        )
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |core, e: &MouseDownEvent, _, cx| {
                                cx.stop_propagation();
                                core.drag_tuner(n, fraction(&hit, e.position.x), cx);
                            }),
                        ),
                )
                .child(
                    small_button(id("-up"), Some(Icon::Plus), "", cx)
                        .on_click(cx.listener(move |core, _, _, cx| core.step_tuner(n, true, cx))),
                ),
        )
        .into_any_element()
}

/// A small flat button with an icon or a word.
fn small_button(
    id: impl Into<SharedString>,
    glyph: Option<Icon>,
    text: &'static str,
    cx: &mut Context<PlayerCore>,
) -> gpui::Stateful<gpui::Div> {
    let t = *Theme::get(cx);
    cv_ui::tracked_div(id.into())
        .flex()
        .items_center()
        .justify_center()
        .min_w(px(24.))
        .h(px(24.))
        .px(px(6.))
        .rounded(px(6.))
        .cursor_pointer()
        .hover(move |s| s.bg(t.player_control_hover))
        .children(glyph.map(|g| icon(g, px(12.), t.player_text)))
        .children((!text.is_empty()).then_some(text))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn values_snap_to_steps_within_the_range_and_read_plainly() {
        let band = &EQUALIZER_ROWS[1];
        assert!((value_at(band, 0.5) - 0.0).abs() < 1e-6);
        assert!((value_at(band, 1.0) - 20.0).abs() < 1e-6);
        assert!((value_at(band, 0.76) - 10.5).abs() < 1e-6, "{}", value_at(band, 0.76));
        assert!((stepped(band, 20.0, true) - 20.0).abs() < 1e-6, "not past the top");
        assert!((stepped(band, 0.0, false) + 0.5).abs() < 1e-6);
        assert!((fraction_of(band, 10.0) - 0.75).abs() < 1e-6);
        assert_eq!(label(band, 6.0), "+6.0 dB");
        assert_eq!(label(band, -2.5), "-2.5 dB");
        let brightness = &PICTURE_ROWS[0];
        assert!((stepped(brightness, 1.0, true) - 1.05).abs() < 1e-5);
        assert_eq!(label(brightness, 1.2), "1.20");
        assert_eq!(label(&PICTURE_ROWS[3], -30.0), "-30°");
        assert!(
            (value_at(brightness, f32::NAN) - 0.0).abs() < 1e-6,
            "not a number: the bottom"
        );
        assert_eq!(rows(TunerKind::Equalizer).len(), gpui_video::EQ_BANDS + 1);
    }
}
