//! The bar's pick lists (`PLAN.md` §5, `PlayerView.qml:356-398`): above their button, a check on the chosen row,
//! names as the files give them. Which rows a list has comes from the player's state ([`rows`]); what a row does is
//! the core's ([`PlayerCore::pick`]).

use cv_app_api::player::{PlayerState, Shape};
use cv_player_rules::limits::SPEEDS;
use cv_player_rules::shape::{ASPECTS, CROPS};
use cv_ui::{FONT_FAMILY, Icon, Theme, faded, icon};
use gpui::{
    Anchor, AnyElement, Bounds, Context, InteractiveElement, IntoElement, MouseButton, ParentElement, Pixels,
    SharedString, StatefulInteractiveElement as _, Styled, anchored, deferred, div, point, px,
};

use crate::core::PlayerCore;

/// A list the bar can open.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum List {
    /// The audio tracks (the button shows with two or more).
    Audio,
    /// Off, the subtitle tracks, and loading one from a file.
    Subtitles,
    /// The playback speeds.
    Speed,
    /// The caret's list: the aspect ratio and crop (the C++ app's second row; the Video menu with slice 14).
    More,
    /// The aspect ratios, VLC's list.
    Aspect,
    /// The crops, VLC's list.
    Crop,
}

/// How many list buttons there are (where the lists open).
pub const BUTTONS: usize = 4;

impl List {
    /// Every list.
    pub const ALL: [Self; 6] = [
        Self::Audio,
        Self::Subtitles,
        Self::Speed,
        Self::More,
        Self::Aspect,
        Self::Crop,
    ];

    /// The button it opens above, below [`BUTTONS`] (where that button's bounds are kept): the aspect and crop lists
    /// open where the caret's list was.
    #[must_use]
    pub fn anchor(self) -> usize {
        match self {
            Self::Audio => 0,
            Self::Subtitles => 1,
            Self::Speed => 2,
            Self::More | Self::Aspect | Self::Crop => 3,
        }
    }

    /// Its name in element ids and the test hooks.
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Self::Audio => "audio",
            Self::Subtitles => "subtitles",
            Self::Speed => "speed",
            Self::More => "more",
            Self::Aspect => "aspect",
            Self::Crop => "crop",
        }
    }

    /// The list called `name`.
    #[must_use]
    pub fn named(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|l| l.name() == name)
    }
}

/// What choosing a row does.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Pick {
    /// Plays the audio track with this id.
    Audio(u32),
    /// Shows the subtitle track with this id, or none.
    Subtitle(Option<u32>),
    /// Asks for a subtitle file and shows it.
    SubtitleFile,
    /// Plays at this speed.
    Speed(f64),
    /// Shows the picture in this shape (`None`: its own).
    Aspect(Option<Shape>),
    /// Crops the picture to this shape (`None`: no crop).
    Crop(Option<Shape>),
    /// Starts or stops recording.
    Record,
    /// Opens another list in this one's place.
    Open(List),
}

/// One row of a list.
#[derive(Debug, Clone, PartialEq)]
pub struct Row {
    /// What it says.
    pub text: SharedString,
    /// It's the one chosen now.
    pub checked: bool,
    /// What choosing it does.
    pub pick: Pick,
}

/// The rows of `list` for the player in `state`.
#[must_use]
pub fn rows(list: List, state: &PlayerState) -> Vec<Row> {
    match list {
        List::Audio => state
            .audio_tracks
            .iter()
            .map(|t| Row {
                text: t.label.clone().into(),
                checked: t.selected,
                pick: Pick::Audio(t.id),
            })
            .collect(),
        List::Subtitles => {
            let none = !state.subtitle_tracks.iter().any(|t| t.selected);
            std::iter::once(Row {
                text: "Off".into(),
                checked: none,
                pick: Pick::Subtitle(None),
            })
            .chain(state.subtitle_tracks.iter().map(|t| Row {
                text: t.label.clone().into(),
                checked: t.selected,
                pick: Pick::Subtitle(Some(t.id)),
            }))
            .chain(std::iter::once(Row {
                text: "Load from file…".into(),
                checked: false,
                pick: Pick::SubtitleFile,
            }))
            .collect()
        }
        List::More => vec![
            Row {
                text: if state.recording.is_some() {
                    "Stop recording (R)"
                } else {
                    "Record (R)"
                }
                .into(),
                checked: false,
                pick: Pick::Record,
            },
            Row {
                text: format!("Aspect ratio · {}", shape_text(state.aspect, &ASPECTS)).into(),
                checked: false,
                pick: Pick::Open(List::Aspect),
            },
            Row {
                text: format!("Crop · {}", shape_text(state.crop, &CROPS)).into(),
                checked: false,
                pick: Pick::Open(List::Crop),
            },
        ],
        List::Aspect => shape_rows(&ASPECTS, state.aspect, Pick::Aspect),
        List::Crop => shape_rows(&CROPS, state.crop, Pick::Crop),
        List::Speed => SPEEDS
            .iter()
            .map(|&s| Row {
                text: speed_text(s).into(),
                checked: (s - state.speed).abs() < 1e-9,
                pick: Pick::Speed(s),
            })
            .collect(),
    }
}

/// The rows of a shape list: each of `names` (`""` is Default), the one matching `current` checked.
fn shape_rows(names: &[&str], current: Option<Shape>, pick: fn(Option<Shape>) -> Pick) -> Vec<Row> {
    names
        .iter()
        // The lists are ours and all parse; one that didn't would be left out, not shown wrong.
        .filter_map(|name| Shape::parse(name).ok().map(|shape| (*name, shape)))
        .map(|(name, shape)| Row {
            text: if name.is_empty() {
                "Default".into()
            } else {
                name.to_owned().into()
            },
            checked: same_shape(shape, current),
            pick: pick(shape),
        })
        .collect()
}

/// `current` as its list names it, or as a ratio if the list hasn't it (set through the API).
fn shape_text(current: Option<Shape>, names: &[&str]) -> String {
    let Some(current) = current else {
        return "Default".to_owned();
    };
    names
        .iter()
        .find(|name| {
            Shape::parse(name)
                .ok()
                .flatten()
                .is_some_and(|s| same_shape(Some(s), Some(current)))
        })
        .map_or_else(|| current.to_string(), |name| (*name).to_owned())
}

fn same_shape(a: Option<Shape>, b: Option<Shape>) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some(a), Some(b)) => (a.ratio() - b.ratio()).abs() < 1e-4,
        _ => false,
    }
}

/// A speed as the bar shows it: "Normal" for 1, else "1.5×".
#[must_use]
pub fn speed_text(speed: f64) -> String {
    if (speed - 1.0).abs() < 1e-9 {
        "Normal".to_owned()
    } else {
        format!("{speed}×")
    }
}

/// `list` drawn above `anchor` (its button), over everything, kept inside the window.
pub fn render(list: List, rows: Vec<Row>, anchor: Bounds<Pixels>, cx: &mut Context<PlayerCore>) -> AnyElement {
    let t = *Theme::get(cx);
    let mut panel = div()
        .id("player-list")
        .min_w(px(160.))
        .max_w(px(320.))
        .py(px(6.))
        .rounded(px(12.))
        .bg(faded(t.player_scrim_bottom, 0.95))
        .border_1()
        .border_color(faded(t.player_text, 0.1))
        .shadow_lg()
        .font_family(FONT_FAMILY)
        .text_size(t.font_small)
        .text_color(t.player_text)
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_mouse_down_out(cx.listener(|core, _, _, cx| core.close_list(cx)));
    for (n, row) in rows.into_iter().enumerate() {
        let pick = row.pick;
        panel = panel.child(
            cv_ui::tracked_div(SharedString::from(format!("player-{}-{n}", list.name())))
                .flex()
                .items_center()
                .gap(px(8.))
                .px(px(12.))
                .py(px(6.))
                .cursor_pointer()
                .hover(|s| s.bg(t.player_control_hover))
                .child(
                    div()
                        .size(px(14.))
                        .flex_none()
                        .children(row.checked.then(|| icon(Icon::Check, px(14.), t.player_text))),
                )
                .child(
                    div()
                        .overflow_hidden()
                        .text_ellipsis()
                        .whitespace_nowrap()
                        .child(row.text),
                )
                .on_click(cx.listener(move |core, _, window, cx| core.pick(pick, window, cx))),
        );
    }
    deferred(
        anchored()
            .position(point(anchor.right(), anchor.top() - px(8.)))
            .anchor(Anchor::BottomRight)
            .snap_to_window_with_margin(px(8.))
            .child(panel),
    )
    .with_priority(1)
    .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;
    use cv_app_api::player::Track;

    fn track(id: u32, label: &str, selected: bool) -> Track {
        Track {
            id,
            label: label.to_owned(),
            selected,
            codec: String::new(),
            stream_index: None,
            file: None,
        }
    }

    #[test]
    fn subtitles_list_off_the_tracks_and_loading_a_file() {
        let mut state = PlayerState {
            subtitle_tracks: vec![track(3, "English", false), track(7, "Track 2", false)],
            ..PlayerState::default()
        };
        let r = rows(List::Subtitles, &state);
        let texts: Vec<_> = r.iter().map(|r| r.text.to_string()).collect();
        assert_eq!(texts, ["Off", "English", "Track 2", "Load from file…"]);
        assert!(r[0].checked, "nothing shown: Off is checked");
        assert_eq!(r[2].pick, Pick::Subtitle(Some(7)), "the id, not the position");
        state.subtitle_tracks[1].selected = true;
        let r = rows(List::Subtitles, &state);
        assert!(!r[0].checked && r[2].checked);
        assert!(!r[3].checked, "loading a file is never checked");
    }

    #[test]
    fn audio_lists_the_tracks_with_the_one_playing_checked() {
        let state = PlayerState {
            audio_tracks: vec![track(1, "Tone", true), track(2, "High tone", false)],
            ..PlayerState::default()
        };
        let r = rows(List::Audio, &state);
        assert_eq!(r.len(), 2);
        assert!(r[0].checked && !r[1].checked);
        assert_eq!(r[1].pick, Pick::Audio(2));
    }

    #[test]
    fn speed_lists_the_presets_with_the_current_one_checked() {
        let state = PlayerState {
            speed: 1.5,
            ..PlayerState::default()
        };
        let r = rows(List::Speed, &state);
        assert_eq!(r.len(), SPEEDS.len());
        let checked: Vec<_> = r.iter().filter(|r| r.checked).map(|r| r.text.to_string()).collect();
        assert_eq!(checked, ["1.5×"]);
        assert!(r.iter().any(|r| r.text == "Normal"));
    }

    #[test]
    fn names_round_trip() {
        for list in List::ALL {
            assert_eq!(List::named(list.name()), Some(list));
            assert!(list.anchor() < BUTTONS);
        }
        assert_eq!(List::named("nope"), None);
    }

    #[test]
    fn every_shape_in_the_lists_is_offered_with_default_first() {
        let state = PlayerState::default();
        let aspect = rows(List::Aspect, &state);
        assert_eq!(aspect.len(), ASPECTS.len(), "every aspect parses");
        assert_eq!(aspect[0].text, "Default");
        assert!(aspect[0].checked, "the picture's own shape to start");
        assert_eq!(rows(List::Crop, &state).len(), CROPS.len(), "every crop parses");
    }

    #[test]
    fn the_shape_chosen_is_checked_and_named_in_the_caret_list() {
        let state = PlayerState {
            aspect: Shape::parse("4:3").unwrap(),
            crop: Shape::parse("2.39:1").unwrap(),
            ..PlayerState::default()
        };
        let checked: Vec<_> = rows(List::Aspect, &state)
            .into_iter()
            .filter(|r| r.checked)
            .map(|r| r.text.to_string())
            .collect();
        assert_eq!(checked, ["4:3"]);
        let more: Vec<_> = rows(List::More, &state)
            .into_iter()
            .map(|r| r.text.to_string())
            .collect();
        assert_eq!(more, ["Record (R)", "Aspect ratio · 4:3", "Crop · 2.39:1"]);
        // 16:9 and 16:10 are close; only the right one is checked.
        let state = PlayerState {
            crop: Shape::parse("16:10").unwrap(),
            ..PlayerState::default()
        };
        let checked: Vec<_> = rows(List::Crop, &state)
            .into_iter()
            .filter(|r| r.checked)
            .map(|r| r.text.to_string())
            .collect();
        assert_eq!(checked, ["16:10"]);
    }

    #[test]
    fn a_shape_not_in_the_list_is_named_by_its_ratio() {
        let state = PlayerState {
            aspect: Shape::parse("3:1").unwrap(),
            ..PlayerState::default()
        };
        let more = rows(List::More, &state);
        assert_eq!(more[1].text, "Aspect ratio · 3.00:1");
        assert!(rows(List::Aspect, &state).iter().all(|r| !r.checked));
    }
}
