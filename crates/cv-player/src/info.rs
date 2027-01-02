//! What Window ▸ Media Information and Help ▸ Keyboard Shortcuts show (VLC's panels): rows of a name and a value,
//! built from the player's state (tested without a window); `dialogs::info_dialog` draws them.

use cv_app_api::player::{MediaIdentity, PlayerState, Source, Track};
use cv_player_rules::format_time;

/// One row: what, and its value.
pub type Row = (&'static str, String);

/// Media Information for what's open: its title, where it comes from (a link with its query values hidden), its
/// length, picture, decoding and tracks. Empty when nothing is open.
#[must_use]
pub fn media_rows(state: &PlayerState, source: Option<&Source>, chapters: usize, sound: Option<String>) -> Vec<Row> {
    let Some(media) = state.media.as_ref() else {
        return Vec::new();
    };
    let mut rows = vec![("Title", media.title.clone())];
    match (&media.identity, source) {
        (MediaIdentity::File { path, size }, _) => {
            rows.push(("File", path.display().to_string()));
            rows.push(("Size", file_size(*size)));
        }
        (_, Some(Source::Url(url))) => rows.push(("Link", url.to_string())),
        (_, Some(Source::Split { video, .. })) => rows.push(("Link", video.to_string())),
        _ => {}
    }
    rows.push((
        "Length",
        state
            .duration
            .map_or_else(|| "Live".to_owned(), |d| format_time(d.as_secs_f64())),
    ));
    if let Some((w, h)) = state.video_size {
        rows.push(("Picture", format!("{w} × {h}")));
    }
    if let Some(path) = &state.decode_path {
        rows.push(("Decoding", decoding(path)));
    }
    rows.push(("Audio", tracks(&state.audio_tracks)));
    if let Some(sound) = sound {
        rows.push(("Sound", sound));
    }
    rows.push(("Subtitles", tracks(&state.subtitle_tracks)));
    if chapters > 0 {
        rows.push(("Chapters", chapters.to_string()));
    }
    rows
}

/// How the sound reaches the device: "Stereo", "5.1", or "5.1 → Stereo (binaural)" when `decoded` channels are
/// folded to `out`; `None` for counts the player doesn't make.
#[must_use]
pub fn sound(decoded: u16, out: u16) -> Option<String> {
    let name = |n: u16| match n {
        1 => Some("Mono"),
        2 => Some("Stereo"),
        6 => Some("5.1"),
        8 => Some("7.1"),
        _ => None,
    };
    Some(if decoded == out {
        name(out)?.to_owned()
    } else {
        format!("{} → {} (binaural)", name(decoded)?, name(out)?)
    })
}

/// "Hardware (hwmedia:apple)" or "Software".
fn decoding(path: &str) -> String {
    if let Some(backend) = path.strip_prefix("hardware: ") {
        return format!("Hardware ({backend})");
    }
    let why = match path.strip_prefix("software: ") {
        Some("deinterlacing") => "deinterlacing is on",
        Some("off") => "hardware decoding is off in Settings",
        Some("unsupported") => "no hardware decoder for this video",
        Some("open-failed") => "the hardware decoder couldn't open it",
        Some("failed") => "the hardware decoder failed while playing",
        _ => return "Software".to_owned(),
    };
    format!("Software: {why}")
}

/// The tracks' names and codecs, the one playing marked; "None" for none.
fn tracks(list: &[Track]) -> String {
    if list.is_empty() {
        return "None".to_owned();
    }
    list.iter()
        .map(|t| {
            let notes: Vec<&str> = [t.codec.as_str(), if t.selected { "playing" } else { "" }]
                .into_iter()
                .filter(|n| !n.is_empty())
                .collect();
            if notes.is_empty() {
                t.label.clone()
            } else {
                format!("{} ({})", t.label, notes.join(", "))
            }
        })
        .collect::<Vec<_>>()
        .join("; ")
}

/// Bytes as a person reads them: "812 KB", "1.4 GB" (tenths under 10, as file managers show).
fn file_size(bytes: u64) -> String {
    const UNITS: [&str; 4] = ["KB", "MB", "GB", "TB"];
    if bytes < 1000 {
        return format!("{bytes} bytes");
    }
    let (mut unit, mut per) = (0, 1000_u64);
    while bytes / per >= 1000 && unit + 1 < UNITS.len() {
        per *= 1000;
        unit += 1;
    }
    let tenths = bytes / (per / 10);
    let name = UNITS.get(unit).copied().unwrap_or("TB");
    if tenths >= 100 {
        format!("{} {name}", tenths / 10)
    } else {
        format!("{}.{} {name}", tenths / 10, tenths % 10)
    }
}

/// The player's keys (the C++ app's and VLC's) and what they do, for Help ▸ Keyboard Shortcuts. The menus show
/// their own shortcuts beside their items.
pub const SHORTCUTS: [(&str, &str); 12] = [
    ("Space or K", "Play or pause"),
    ("← and →", "Back or forward 10 seconds"),
    ("↑ and ↓", "Volume up or down"),
    ("M", "Mute"),
    ("F, or a double click", "Full screen"),
    ("R", "Record"),
    ("E", "Next frame"),
    ("Shift + E", "Previous frame"),
    ("G and H", "Subtitles earlier or later"),
    ("Esc", "Close a list or dialog, leave full screen"),
    ("Cmd or Ctrl + J", "Jump to a time"),
    ("Cmd or Ctrl + Alt + P", "Show the playlist"),
];

/// The shortcut rows, key and action.
#[must_use]
pub fn shortcut_rows() -> Vec<Row> {
    SHORTCUTS
        .iter()
        .map(|(key, action)| (*key, (*action).to_owned()))
        .collect()
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::time::Duration;

    use cv_app_api::player::{MediaInfo, RecordKind};

    use super::*;

    fn track(label: &str, codec: &str, selected: bool) -> Track {
        Track {
            id: 1,
            label: label.to_owned(),
            selected,
            codec: codec.to_owned(),
            stream_index: None,
            file: None,
        }
    }

    #[test]
    fn a_file_shows_where_it_is_its_size_length_picture_and_tracks() {
        let state = PlayerState {
            media: Some(MediaInfo {
                identity: MediaIdentity::File {
                    path: PathBuf::from("/films/Big Buck Bunny.mp4"),
                    size: 1_450_000_000,
                },
                title: "Big Buck Bunny".to_owned(),
                record_as: RecordKind::File,
            }),
            duration: Some(Duration::from_secs(596)),
            video_size: Some((1920, 1080)),
            decode_path: Some("hardware: hwmedia:apple".to_owned()),
            audio_tracks: vec![track("en · Stereo", "aac", true), track("fr", "", false)],
            ..PlayerState::default()
        };
        let rows = media_rows(&state, None, 3, Some("5.1 → Stereo (binaural)".to_owned()));
        let get = |name: &str| rows.iter().find(|(n, _)| *n == name).map(|(_, v)| v.as_str());
        assert_eq!(get("File"), Some("/films/Big Buck Bunny.mp4"));
        assert_eq!(get("Size"), Some("1.4 GB"));
        assert_eq!(get("Length"), Some("9:56"));
        assert_eq!(get("Picture"), Some("1920 × 1080"));
        assert_eq!(get("Decoding"), Some("Hardware (hwmedia:apple)"));
        assert_eq!(get("Audio"), Some("en · Stereo (aac, playing); fr"));
        assert_eq!(get("Sound"), Some("5.1 → Stereo (binaural)"));
        assert_eq!(super::sound(2, 2).as_deref(), Some("Stereo"));
        assert_eq!(super::sound(8, 8).as_deref(), Some("7.1"));
        assert_eq!(super::sound(3, 2), None, "a count the player doesn't make");
        assert_eq!(get("Subtitles"), Some("None"));
        assert_eq!(get("Chapters"), Some("3"));
        assert_eq!(media_rows(&PlayerState::default(), None, 0, None).len(), 0);
    }

    /// Software decoding said only "Software", so a user with hardware decoding on couldn't tell why (it was
    /// Deinterlace set to On). It now says why.
    #[test]
    fn software_decoding_says_why() {
        assert_eq!(decoding("hardware: hwmedia:apple"), "Hardware (hwmedia:apple)");
        assert_eq!(decoding("software: deinterlacing"), "Software: deinterlacing is on");
        assert_eq!(
            decoding("software: off"),
            "Software: hardware decoding is off in Settings"
        );
        assert_eq!(
            decoding("software: unsupported"),
            "Software: no hardware decoder for this video"
        );
        assert_eq!(
            decoding("software: open-failed"),
            "Software: the hardware decoder couldn't open it"
        );
        assert_eq!(
            decoding("software: failed"),
            "Software: the hardware decoder failed while playing"
        );
        assert_eq!(decoding("software"), "Software");
    }

    #[test]
    fn a_link_shows_with_its_query_values_hidden() {
        let url = cv_player_rules::StreamUrl::parse("https://tv.example/live.m3u8?token=secret").unwrap();
        let state = PlayerState {
            media: Some(MediaInfo {
                identity: MediaIdentity::Link,
                title: "tv.example".to_owned(),
                record_as: RecordKind::Stream,
            }),
            ..PlayerState::default()
        };
        let rows = media_rows(&state, Some(&Source::Url(url)), 0, None);
        let link = rows.iter().find(|(n, _)| *n == "Link").unwrap();
        assert!(!link.1.contains("secret"), "{}", link.1);
        assert_eq!(rows.iter().find(|(n, _)| *n == "Length").unwrap().1, "Live");
    }

    #[test]
    fn sizes_read_as_a_person_reads_them() {
        assert_eq!(file_size(812), "812 bytes");
        assert_eq!(file_size(812_000), "812 KB");
        assert_eq!(file_size(1_450_000), "1.4 MB");
        assert_eq!(file_size(25_300_000_000), "25 GB");
    }
}
