//! Errors safe to show and log (AGENTS.md sections 5 and 8): messages say what happened and what to do, secrets never
//! print, and text that may carry a URL goes through [`scrub`] first.

use std::fmt;

/// A message for the user: what happened, and what to do next. Never internals or a key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UserMessage {
    /// What happened ("The server didn't answer in time.").
    pub what: String,
    /// What to do next ("Check the address in Settings, then try again."), if anything.
    pub next: Option<String>,
}

impl UserMessage {
    /// A message with what happened and what to do.
    #[must_use]
    pub fn new(what: impl Into<String>, next: impl Into<String>) -> Self {
        Self {
            what: what.into(),
            next: Some(next.into()),
        }
    }

    /// A message with what happened only.
    #[must_use]
    pub fn just(what: impl Into<String>) -> Self {
        Self {
            what: what.into(),
            next: None,
        }
    }
}

impl fmt::Display for UserMessage {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.next {
            Some(next) => write!(f, "{} {}", self.what, next),
            None => f.write_str(&self.what),
        }
    }
}

/// A secret (an API key, a password, a session cookie). Printing it shows only its length; the value is reachable
/// only through [`Secret::expose`], at the one place that sends it.
#[derive(Clone, PartialEq, Eq)]
pub struct Secret(String);

impl Secret {
    /// Wraps a secret value.
    #[must_use]
    pub fn new(value: impl Into<String>) -> Self {
        Self(value.into())
    }

    /// The value, for the one place that sends it. Never log or show what this returns.
    #[must_use]
    pub fn expose(&self) -> &str {
        &self.0
    }

    /// Whether the secret is empty (nothing saved).
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

impl fmt::Debug for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Secret({} chars)", self.0.chars().count())
    }
}

impl fmt::Display for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(self, f)
    }
}

/// What [`scrub`] puts in place of a secret or a URL query value.
pub const HIDDEN: &str = "…";

/// Makes text safe to log or show: every non-empty secret in `secrets` is replaced by [`HIDDEN`], and so is every
/// query value of every `http(s)://` URL in it (servers take keys in query strings), keeping the parameter names.
#[must_use]
pub fn scrub(text: &str, secrets: &[&Secret]) -> String {
    let mut out = text.to_owned();
    for secret in secrets.iter().filter(|s| !s.is_empty()) {
        out = out.replace(secret.expose(), HIDDEN);
    }
    hide_query_values(&out)
}

fn hide_query_values(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = find_url(rest) {
        let (before, url_and_after) = rest.split_at(start);
        out.push_str(before);
        let end = url_and_after
            .find(|c: char| c.is_whitespace() || matches!(c, '"' | '\'' | '<' | '>' | '`'))
            .unwrap_or(url_and_after.len());
        let (url, after) = url_and_after.split_at(end);
        out.push_str(&scrub_url(url));
        rest = after;
    }
    out.push_str(rest);
    out
}

fn find_url(text: &str) -> Option<usize> {
    let lower = text.to_ascii_lowercase();
    [lower.find("http://"), lower.find("https://")]
        .into_iter()
        .flatten()
        .min()
}

fn scrub_url(url: &str) -> String {
    let Some((base, query_and_fragment)) = url.split_once('?') else {
        return url.to_owned();
    };
    let (query, fragment) = match query_and_fragment.split_once('#') {
        Some((q, f)) => (q, Some(f)),
        None => (query_and_fragment, None),
    };
    let hidden: Vec<String> = query
        .split('&')
        .map(|pair| match pair.split_once('=') {
            Some((name, _)) => format!("{name}={HIDDEN}"),
            None => pair.to_owned(),
        })
        .collect();
    let mut out = format!("{base}?{}", hidden.join("&"));
    if let Some(f) = fragment {
        out.push('#');
        out.push_str(f);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    #[test]
    fn secrets_print_their_length_only() {
        let key = Secret::new("0123456789abcdef");
        assert_eq!(format!("{key}"), "Secret(16 chars)");
        assert_eq!(format!("{key:?}"), "Secret(16 chars)");
    }

    #[test]
    fn scrub_hides_secrets_and_query_values() {
        let key = Secret::new("sekrit-key-1234");
        let text = "GET https://indexer.example/api?t=search&apikey=sekrit-key-1234&q=a b failed; key sekrit-key-1234";
        let out = scrub(text, &[&key]);
        assert!(!out.contains("sekrit"), "{out}");
        assert!(out.contains("https://indexer.example/api?t=…&apikey=…&q=…"), "{out}");
        assert!(out.ends_with("key …"), "{out}");
    }

    #[test]
    fn scrub_keeps_urls_without_queries_and_their_fragments() {
        assert_eq!(scrub("see http://host/a/b.", &[]), "see http://host/a/b.");
        assert_eq!(scrub("HTTPS://h/p?x=1#frag", &[]), "HTTPS://h/p?x=…#frag");
    }

    #[test]
    fn user_messages_read_as_one_sentence() {
        let m = UserMessage::new("The server didn't answer in time.", "Try again.");
        assert_eq!(m.to_string(), "The server didn't answer in time. Try again.");
    }

    proptest! {
        // Wherever a secret sits in the text, it never survives.
        #[test]
        fn a_secret_never_survives_scrubbing(
            before in "\\PC{0,40}", after in "\\PC{0,40}", secret in "[A-Za-z0-9]{8,40}",
        ) {
            let s = Secret::new(secret.clone());
            let out = scrub(&format!("{before}{secret}{after}"), &[&s]);
            prop_assert!(!out.contains(&secret));
        }

        // In a URL, a query value never survives, whatever it is.
        #[test]
        fn a_query_value_never_survives(value in "[A-Za-z0-9]{12,40}") {
            let out = scrub(&format!("failed: https://h.example/p?apikey={value}&x=1"), &[]);
            prop_assert!(!out.contains(&value));
        }
    }
}
