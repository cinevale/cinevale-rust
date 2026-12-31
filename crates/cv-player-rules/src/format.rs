//! Times and track names as the player shows them.

/// `h:mm:ss` from an hour, `m:ss` below; whole seconds, rounded down, never negative (`PlayerView.qml:55-60`).
#[must_use]
pub fn format_time(seconds: f64) -> String {
    // `as` saturates: NaN and negatives are 0, the absurdly large stop at u64::MAX.
    #[allow(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "saturating on purpose; the value is floored and clamped at 0 first"
    )]
    let s = seconds.max(0.0).floor() as u64;
    let (h, m, sec) = (s / 3600, s / 60 % 60, s % 60);
    if h > 0 {
        format!("{h}:{m:02}:{sec:02}")
    } else {
        format!("{m}:{sec:02}")
    }
}

/// A track's name: "language · title" from what the file says, or "Track N" when it says nothing
/// (`MpvPlayer.cpp:1283-1295`).
#[must_use]
pub fn track_label(id: u32, language: Option<&str>, title: Option<&str>) -> String {
    let parts: Vec<&str> = [language, title]
        .into_iter()
        .flatten()
        .filter(|s| !s.is_empty())
        .collect();
    if parts.is_empty() {
        format!("Track {id}")
    } else {
        parts.join(" · ")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn times_read_as_the_qt_app_writes_them() {
        for (s, text) in [
            (0.0, "0:00"),
            (9.99, "0:09"),
            (61.0, "1:01"),
            (3599.0, "59:59"),
            (3600.0, "1:00:00"),
            (9_327.4, "2:35:27"),
            (-5.0, "0:00"),
            (f64::NAN, "0:00"),
        ] {
            assert_eq!(format_time(s), text, "{s}");
        }
        assert!(format_time(f64::INFINITY).contains(':'));
    }

    #[test]
    fn tracks_are_named_from_the_file_or_numbered() {
        assert_eq!(
            track_label(2, Some("English"), Some("Commentary")),
            "English · Commentary"
        );
        assert_eq!(track_label(2, Some("fra"), None), "fra");
        assert_eq!(track_label(2, None, Some("Director")), "Director");
        assert_eq!(track_label(3, Some(""), Some("")), "Track 3");
        assert_eq!(track_label(4, None, None), "Track 4");
    }
}
