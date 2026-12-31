//! The bar's pick lists (`PLAN.md` §5, `PlayerView.qml:356-398`): above their button, a check on the chosen row,
//! names as the files give them. Which rows a list has comes from the player's state ([`rows`]); what a row does is
//! the core's ([`PlayerCore::pick`]).

use cv_app_api::player::PlayerState;
use cv_player_rules::limits::SPEEDS;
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
}

impl List {
    /// Every list, in the order of [`List::index`].
    pub const ALL: [Self; 3] = [Self::Audio, Self::Subtitles, Self::Speed];

    /// Its place in [`List::ALL`] (where its button's bounds are kept).
    #[must_use]
    pub fn index(self) -> usize {
        match self {
            Self::Audio => 0,
            Self::Subtitles => 1,
            Self::Speed => 2,
        }
    }

    /// Its name in element ids and the test hooks.
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Self::Audio => "audio",
            Self::Subtitles => "subtitles",
            Self::Speed => "speed",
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
            assert_eq!(List::ALL[list.index()], list);
        }
        assert_eq!(List::named("nope"), None);
    }
}
