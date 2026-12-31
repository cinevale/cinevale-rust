//! What a pasted stream link is (`PlayerControl.cpp:136-143`).

use percent_encoding::percent_decode_str;

use crate::url::StreamUrl;

/// A stream link, judged.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Link {
    /// Whether it plays as live: its path ends in `.m3u8`, `.m3u` or `.ts`, in any case, whatever the query.
    pub live: bool,
    /// What the player shows: "host · file name", or the host when the path names no file.
    pub title: String,
}

/// Judges a link the way the C++ app did. `shortcut:` (as there) live is judged by the extension: HLS playlists and
/// TS are nearly always live TV, so a VOD `.m3u8` gets no seek bar.
#[must_use]
pub fn classify_link(url: &StreamUrl) -> Link {
    let url = url.url();
    let path = percent_decode_str(url.path()).decode_utf8_lossy().to_lowercase();
    let live = [".m3u8", ".m3u", ".ts"].iter().any(|end| path.ends_with(end));
    let host = url.host_str().unwrap_or_default();
    let file = url
        .path_segments()
        .and_then(|mut s| s.next_back())
        .map_or_else(String::new, |f| percent_decode_str(f).decode_utf8_lossy().into_owned());
    // A decoded name can hold anything (%0A); a title never shows control characters.
    let file: String = file.chars().filter(|c| !c.is_control()).collect();
    let title = if file.is_empty() {
        host.to_owned()
    } else {
        format!("{host} · {file}")
    };
    Link { live, title }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn link(text: &str) -> Link {
        classify_link(&StreamUrl::parse(text).unwrap())
    }

    #[test]
    fn playlists_and_ts_are_live_in_any_case_whatever_the_query() {
        for live in [
            "http://tv.example/ch1/index.m3u8",
            "http://tv.example/list.M3U",
            "http://tv.example/stream.ts?token=abc",
            "http://tv.example/a/B.TS#x",
        ] {
            assert!(link(live).live, "{live}");
        }
        for not in [
            "http://tv.example/film.mp4",
            "http://tv.example/film.mkv?f=x.m3u8",
            "http://tv.example/",
            "http://tv.example/stream.tsx",
        ] {
            assert!(!link(not).live, "{not}");
        }
    }

    #[test]
    fn the_title_is_host_and_file_name() {
        assert_eq!(
            link("https://cdn.example.org/a/b/My%20Film.mp4?x=1").title,
            "cdn.example.org · My Film.mp4"
        );
        assert_eq!(link("https://cdn.example.org/").title, "cdn.example.org");
        assert_eq!(link("https://cdn.example.org").title, "cdn.example.org");
        assert_eq!(
            link("https://cdn.example.org/a%0Ab.ts").title,
            "cdn.example.org · ab.ts"
        );
    }
}
