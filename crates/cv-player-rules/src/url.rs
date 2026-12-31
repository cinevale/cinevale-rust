//! Links and header values from outside (`PLAN.md` §3.2, §4).

use std::fmt;

use cv_core::error::HIDDEN;
use url::{Position, Url};

use crate::limits::{HEADER_MAX, URL_MAX};

/// Why a link can't be played.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SourceError {
    /// Not an address at all.
    #[error("That isn't a video link.")]
    NotALink,
    /// An address, but not a web one (`file:`, `ftp:`, `data:`...).
    #[error("Only http and https links can be played.")]
    NotWeb,
    /// A web address with no host.
    #[error("That link has no server in it.")]
    NoHost,
    /// A user name or password in the address: it would be sent, and shown, with the link.
    #[error("Links with a user name or password in them can't be played.")]
    UserInfo,
    /// Longer than [`URL_MAX`].
    #[error("That link is too long.")]
    TooLong,
    /// A line break or NUL inside: it could add headers to the request.
    #[error("That link has line breaks in it.")]
    LineBreak,
}

/// An `http(s)` address with a host, at most [`URL_MAX`] bytes, no line breaks or NUL, no user name or password.
/// Printed with its query values and fragment hidden (servers take keys there).
#[derive(Clone, PartialEq, Eq)]
pub struct StreamUrl(Url);

impl StreamUrl {
    /// Checks a pasted link (spaces around it are ignored, `PlayerControl.cpp:138`).
    ///
    /// # Errors
    /// [`SourceError`], in words for the user.
    pub fn parse(text: &str) -> Result<Self, SourceError> {
        let text = text.trim();
        // Checked on the text itself: the URL parser would quietly drop tabs and line breaks.
        if text.contains(['\r', '\n', '\0']) {
            return Err(SourceError::LineBreak);
        }
        if text.len() > URL_MAX {
            return Err(SourceError::TooLong);
        }
        let url = Url::parse(text).map_err(|_| SourceError::NotALink)?;
        if !matches!(url.scheme(), "http" | "https") {
            return Err(SourceError::NotWeb);
        }
        if url.host_str().is_none_or(str::is_empty) {
            return Err(SourceError::NoHost);
        }
        if !url.username().is_empty() || url.password().is_some() {
            return Err(SourceError::UserInfo);
        }
        // Written out, it may have grown (characters percent-encoded).
        if url.as_str().len() > URL_MAX {
            return Err(SourceError::TooLong);
        }
        Ok(Self(url))
    }

    /// The address as sent.
    #[must_use]
    pub fn as_str(&self) -> &str {
        self.0.as_str()
    }

    /// The parsed address.
    #[must_use]
    pub fn url(&self) -> &Url {
        &self.0
    }
}

impl fmt::Display for StreamUrl {
    /// The address with every query value, bare query item and the fragment hidden. Built from the parsed parts, not
    /// by finding the address in text: a backtick or quote inside a query would end the address early there, and
    /// show what follows it.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let url = &self.0;
        f.write_str(&url[..Position::AfterPath])?;
        if let Some(query) = url.query() {
            let hidden: Vec<String> = query
                .split('&')
                .map(|pair| match pair.split_once('=') {
                    Some((name, _)) => format!("{name}={HIDDEN}"),
                    None if pair.is_empty() => String::new(),
                    None => HIDDEN.to_owned(),
                })
                .collect();
            write!(f, "?{}", hidden.join("&"))?;
        }
        if url.fragment().is_some() {
            write!(f, "#{HIDDEN}")?;
        }
        Ok(())
    }
}

impl fmt::Debug for StreamUrl {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "StreamUrl({self})")
    }
}

/// A header value from outside (a referrer, a user agent): line breaks and NUL removed, cut to [`HEADER_MAX`] bytes
/// on a character boundary (`MpvPlayer.cpp:636-637`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HeaderText(String);

impl HeaderText {
    /// Cleans `text`.
    #[must_use]
    pub fn clean(text: &str) -> Self {
        let mut out: String = text.chars().filter(|c| !matches!(c, '\r' | '\n' | '\0')).collect();
        let mut end = out.len().min(HEADER_MAX);
        while !out.is_char_boundary(end) {
            end -= 1;
        }
        out.truncate(end);
        Self(out)
    }

    /// The cleaned value.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    #[test]
    fn web_links_with_a_host_are_taken() {
        for ok in [
            "http://example.org/live.m3u8",
            "https://cdn.example.org/a/b.mp4?token=x#t=3",
            "  https://example.org/x  ",
            "http://192.0.2.1:8080/stream.ts",
            "https://[2001:db8::1]/v.mkv",
        ] {
            assert!(StreamUrl::parse(ok).is_ok(), "{ok}");
        }
    }

    #[test]
    fn everything_else_is_refused_with_why() {
        let long = format!("https://example.org/{}", "a".repeat(URL_MAX));
        for (bad, why) in [
            ("file:///etc/passwd", SourceError::NotWeb),
            ("concat:http://a/b|http://c/d", SourceError::NotWeb),
            ("pipe:cat", SourceError::NotWeb),
            ("data:text/plain,hi", SourceError::NotWeb),
            ("ftp://example.org/x", SourceError::NotWeb),
            ("http://", SourceError::NotALink),
            ("https://user:pass@example.org/x", SourceError::UserInfo),
            ("https://user@example.org/x", SourceError::UserInfo),
            ("https://example.org/a\r\nX-Evil: 1", SourceError::LineBreak),
            ("https://example.org/a\nb", SourceError::LineBreak),
            ("https://example.org/\0", SourceError::LineBreak),
            (long.as_str(), SourceError::TooLong),
            ("not a link", SourceError::NotALink),
            ("", SourceError::NotALink),
        ] {
            assert_eq!(StreamUrl::parse(bad), Err(why), "{bad:?}");
        }
    }

    #[test]
    fn a_link_prints_without_its_query_values() {
        let url = StreamUrl::parse("https://example.org/v.m3u8?token=s3cret&b=2").unwrap();
        assert_eq!(url.to_string(), "https://example.org/v.m3u8?token=…&b=…");
        assert!(!format!("{url:?}").contains("s3cret"));
        assert!(url.as_str().contains("s3cret"), "sent as is");
    }

    #[test]
    fn nothing_after_a_backtick_or_quote_in_the_query_shows() {
        // Found by the stream_url fuzz target: the text scrubber ended the address at the backtick.
        let url = StreamUrl::parse("https://example.org/v?a=x`&key=SECRET&q='&k2=SECRET2#token=SECRET3").unwrap();
        let shown = url.to_string();
        assert!(!shown.contains("SECRET"), "{shown}");
        assert_eq!(shown, "https://example.org/v?a=…&key=…&q=…&k2=…#…");
        let bare = StreamUrl::parse("https://example.org/v?SECRETKEY").unwrap();
        assert_eq!(bare.to_string(), "https://example.org/v?…");
    }

    #[test]
    fn header_text_loses_line_breaks_and_stops_at_500_bytes() {
        assert_eq!(HeaderText::clean("Mozilla\r\nX-Evil: 1\0").as_str(), "MozillaX-Evil: 1");
        let long = "é".repeat(300); // 600 bytes
        let cut = HeaderText::clean(&long);
        assert_eq!(cut.as_str().len(), 500);
        assert_eq!(cut.as_str(), "é".repeat(250));
    }

    proptest! {
        #[test]
        fn an_accepted_link_reparses_to_itself_and_never_prints_a_query_value(
            path in "[a-z0-9/._~%-]{0,40}",
            key in "[a-z]{1,8}",
            value in "[A-Za-z0-9]{6,20}",
        ) {
            let text = format!("https://example.org/{path}?{key}={value}");
            if let Ok(url) = StreamUrl::parse(&text) {
                prop_assert_eq!(StreamUrl::parse(url.as_str()), Ok(url.clone()));
                let shown = format!("={value}");
                prop_assert!(!url.to_string().contains(&shown));
            }
        }

        #[test]
        fn header_text_is_clean_bounded_and_idempotent(text in any::<String>()) {
            let once = HeaderText::clean(&text);
            prop_assert!(!once.as_str().contains(['\r', '\n', '\0']));
            prop_assert!(once.as_str().len() <= HEADER_MAX);
            prop_assert_eq!(HeaderText::clean(once.as_str()), once.clone());
        }

        #[test]
        fn parsing_any_text_never_panics(text in any::<String>()) {
            let _ = StreamUrl::parse(&text);
        }
    }
}
