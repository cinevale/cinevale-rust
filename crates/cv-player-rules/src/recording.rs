//! Recording file names: `<home>/recordings/<title> <yyyy-MM-dd HH.mm.ss>.mkv` (`MpvPlayer.cpp:900-918`).

use crate::limits::RECORDING_TITLE_MAX;

/// The local date and time a recording starts, for its name. The caller reads the clock and the time zone.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LocalStamp {
    /// The year.
    pub year: i32,
    /// 1–12.
    pub month: u8,
    /// 1–31.
    pub day: u8,
    /// 0–23.
    pub hour: u8,
    /// 0–59.
    pub minute: u8,
    /// 0–59.
    pub second: u8,
}

/// The title part of a recording's name, from the stream's or file's title: letters, digits, space, `-`, `_` and `.`
/// kept, anything else a space, runs of spaces made one, cut to [`RECORDING_TITLE_MAX`] characters, leading dots and
/// spaces removed, "Recording" if nothing is left. Never a path.
#[must_use]
pub fn recording_title(title: &str) -> String {
    let kept: String = title
        .chars()
        .map(|c| {
            if c.is_alphanumeric() || matches!(c, ' ' | '-' | '_' | '.') {
                c
            } else {
                ' '
            }
        })
        .collect();
    let simplified = kept.split_whitespace().collect::<Vec<_>>().join(" ");
    let cut: String = simplified.chars().take(RECORDING_TITLE_MAX).collect();
    // The C++ app removed leading dots only, leaving " .. etc" for "../../etc": spaces go too.
    let name = cut.trim_start_matches(['.', ' ']);
    if name.is_empty() {
        "Recording".to_owned()
    } else {
        name.to_owned()
    }
}

/// The file name for the `n`th recording of `title` started at `stamp`: ` (n)` is added from 2 on, for two in the
/// same second (`MpvPlayer.cpp:916-917`).
#[must_use]
pub fn recording_file_name(title: &str, stamp: &LocalStamp, n: u32) -> String {
    let LocalStamp {
        year,
        month,
        day,
        hour,
        minute,
        second,
    } = *stamp;
    let stamp = format!("{year:04}-{month:02}-{day:02} {hour:02}.{minute:02}.{second:02}");
    let title = recording_title(title);
    if n < 2 {
        format!("{title} {stamp}.mkv")
    } else {
        format!("{title} {stamp} ({n}).mkv")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    const STAMP: LocalStamp = LocalStamp {
        year: 2026,
        month: 12,
        day: 31,
        hour: 9,
        minute: 5,
        second: 7,
    };

    #[test]
    fn names_read_as_the_qt_app_makes_them() {
        assert_eq!(
            recording_file_name("BBC One HD", &STAMP, 1),
            "BBC One HD 2026-12-31 09.05.07.mkv"
        );
        assert_eq!(
            recording_file_name("BBC One HD", &STAMP, 2),
            "BBC One HD 2026-12-31 09.05.07 (2).mkv"
        );
        assert_eq!(
            recording_file_name("BBC One HD", &STAMP, 3),
            "BBC One HD 2026-12-31 09.05.07 (3).mkv"
        );
    }

    #[test]
    fn titles_lose_paths_odd_characters_and_leading_dots() {
        for (raw, title) in [
            ("../../etc/passwd", "etc passwd"),
            ("..hidden", "hidden"),
            ("a/b\\c:d*e?f\"g<h>i|j", "a b c d e f g h i j"),
            ("  spaced   out\t\n", "spaced out"),
            ("Café · Ünïcødé 1080p", "Café Ünïcødé 1080p"),
            ("", "Recording"),
            ("///", "Recording"),
            ("...", "Recording"),
            ("film.2024.mkv", "film.2024.mkv"),
        ] {
            assert_eq!(recording_title(raw), title, "{raw:?}");
        }
        assert_eq!(recording_title(&"x".repeat(200)).chars().count(), RECORDING_TITLE_MAX);
    }

    proptest! {
        #[test]
        fn a_title_is_never_a_path_or_hidden_or_empty_or_long(raw in any::<String>()) {
            let t = recording_title(&raw);
            prop_assert!(!t.is_empty());
            prop_assert!(!t.starts_with(['.', ' ']));
            prop_assert!(t.chars().count() <= RECORDING_TITLE_MAX);
            prop_assert!(!t.chars().any(|c| c.is_control() || matches!(c, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|')));
        }
    }
}
