//! Cinevale's test hooks (`foundation/PLAN.md` §3.8): a socket in the app's home that drives the app the way a user
//! would (keys, typing, clicks and pointer moves on elements by their id), reads its state as JSON, waits on that
//! state and takes screenshots. Only in builds with the `test-hooks` feature, never in a build for users.
//!
//! The protocol: connect to the socket named in `<home>/hooks.json`, send the token from that file as the first
//! line, then one JSON command per line (`{"cmd":"click","args":["header-settings"]}`); each gets one JSON answer
//! per line (`{"ok":...}` or `{"error":"..."}`).
//!
//! This crate has the protocol, the socket server (which hands each command to the app's UI thread) and a Rust
//! client; the commands themselves are run by the app (`cv-app/src/hooks.rs`).

#![forbid(unsafe_code)]

pub mod client;
#[cfg(unix)]
pub mod server;

use std::path::PathBuf;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// The file in the home that says where the socket is and what the token is.
pub const HOOKS_FILE: &str = "hooks.json";
/// The socket's name in the home (or its fallback, see the app's `instance::socket_path`).
pub const SOCKET_NAME: &str = "hooks";
/// The protocol's version, in `hooks.json`.
pub const VERSION: u32 = 1;
/// The longest `wait` allowed.
pub const MAX_WAIT: Duration = Duration::from_secs(300);

/// What `hooks.json` holds.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HooksFile {
    /// The socket's path.
    pub socket: PathBuf,
    /// The token to send first.
    pub token: String,
    /// The app's process id.
    pub pid: u32,
    /// The protocol's version.
    pub version: u32,
}

/// One command.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Command {
    /// Its name: a core command (`state`, `key`...) or a feature's (`demo.greet`).
    pub cmd: String,
    /// Its arguments.
    #[serde(default)]
    pub args: Vec<String>,
}

/// One answer.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Answer {
    /// It worked, with its result.
    Ok(Value),
    /// It didn't, and why.
    Error(String),
}

impl Answer {
    /// An error answer.
    pub fn error(why: impl Into<String>) -> Self {
        Self::Error(why.into())
    }

    /// As a `Result`.
    ///
    /// # Errors
    /// The error answer's text.
    pub fn into_result(self) -> Result<Value, String> {
        match self {
            Self::Ok(v) => Ok(v),
            Self::Error(e) => Err(e),
        }
    }
}

/// A new token: 32 random bytes as hex.
///
/// # Errors
/// When the system has no randomness to give.
pub fn new_token() -> Result<String, getrandom::Error> {
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes)?;
    Ok(bytes
        .iter()
        .flat_map(|b| [b >> 4, b & 0xf])
        .filter_map(|n| char::from_digit(u32::from(n), 16))
        .collect())
}

/// Whether `given` is the token, taking the same time wherever they differ (no guessing it byte by byte).
#[must_use]
pub fn token_matches(given: &str, token: &str) -> bool {
    given.len() == token.len() && given.bytes().zip(token.bytes()).fold(0u8, |acc, (a, b)| acc | (a ^ b)) == 0
}

/// A `wait` condition: a path into the state tree (`page`, `features.demo.greeting`, `toasts.0`) and the value it
/// must (`==`) or mustn't (`!=`) have. A string is compared as written, anything else as its JSON (`2`, `true`,
/// `null`); a path that isn't there reads as `null`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Condition {
    path: Vec<String>,
    equal: bool,
    value: String,
}

impl Condition {
    /// Reads `path==value` or `path!=value`.
    ///
    /// # Errors
    /// When it has neither, or an empty path.
    pub fn parse(text: &str) -> Result<Self, String> {
        let (path, equal, value) = if let Some((p, v)) = text.split_once("!=") {
            (p, false, v)
        } else if let Some((p, v)) = text.split_once("==") {
            (p, true, v)
        } else {
            return Err(format!("a condition is path==value or path!=value, not {text:?}"));
        };
        let path = path.trim();
        if path.is_empty() {
            return Err("the condition has no path".to_owned());
        }
        Ok(Self {
            path: path.split('.').map(str::to_owned).collect(),
            equal,
            value: value.trim().to_owned(),
        })
    }

    /// Whether `state` meets it.
    #[must_use]
    pub fn holds(&self, state: &Value) -> bool {
        let mut at = Some(state);
        for step in &self.path {
            at = at.and_then(|v| match v {
                Value::Object(map) => map.get(step),
                Value::Array(items) => step.parse::<usize>().ok().and_then(|i| items.get(i)),
                _ => None,
            });
        }
        let text = match at.unwrap_or(&Value::Null) {
            Value::String(s) => s.clone(),
            other => other.to_string(),
        };
        (text == self.value) == self.equal
    }
}

/// Reads a duration: `500ms`, `5s`; at most [`MAX_WAIT`].
///
/// # Errors
/// When it isn't one, or is longer.
pub fn parse_duration(text: &str) -> Result<Duration, String> {
    let bad = || {
        format!(
            "a duration is like 500ms or 5s, at most {}s, not {text:?}",
            MAX_WAIT.as_secs()
        )
    };
    let d = if let Some(ms) = text.strip_suffix("ms") {
        Duration::from_millis(ms.parse().map_err(|_| bad())?)
    } else if let Some(s) = text.strip_suffix('s') {
        Duration::from_secs(s.parse().map_err(|_| bad())?)
    } else {
        return Err(bad());
    };
    if d > MAX_WAIT { Err(bad()) } else { Ok(d) }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;
    use serde_json::json;

    #[test]
    fn answers_are_one_key_objects() {
        assert_eq!(serde_json::to_string(&Answer::Ok(json!(1))).unwrap(), r#"{"ok":1}"#);
        assert_eq!(
            serde_json::to_string(&Answer::error("no")).unwrap(),
            r#"{"error":"no"}"#
        );
        let c: Command = serde_json::from_str(r#"{"cmd":"state"}"#).unwrap();
        assert_eq!(
            c,
            Command {
                cmd: "state".into(),
                args: vec![]
            }
        );
    }

    #[test]
    fn tokens_are_long_random_and_compared_whole() {
        let (a, b) = (new_token().unwrap(), new_token().unwrap());
        assert_eq!(a.len(), 64);
        assert_ne!(a, b);
        assert!(token_matches(&a, &a));
        assert!(!token_matches(&a[..63], &a));
        assert!(!token_matches("", &a));
        let mut wrong = a.clone().into_bytes();
        wrong[63] = if wrong[63] == b'0' { b'1' } else { b'0' };
        assert!(!token_matches(std::str::from_utf8(&wrong).unwrap(), &a));
    }

    #[test]
    fn conditions_read_the_state_tree() {
        let state = json!({"page": "settings", "toasts": ["Saved"], "features": {"demo": {"visits": 2, "on": true}}});
        for (cond, want) in [
            ("page==settings", true),
            ("page!=settings", false),
            ("page==home", false),
            ("toasts.0==Saved", true),
            ("toasts.1==null", true),
            ("features.demo.visits==2", true),
            ("features.demo.on==true", true),
            ("missing.path==null", true),
            ("missing.path!=null", false),
        ] {
            assert_eq!(Condition::parse(cond).unwrap().holds(&state), want, "{cond}");
        }
        for bad in ["page", "==x", " != x", ""] {
            assert!(Condition::parse(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn durations_are_bounded() {
        assert_eq!(parse_duration("500ms"), Ok(Duration::from_millis(500)));
        assert_eq!(parse_duration("5s"), Ok(Duration::from_secs(5)));
        for bad in ["5", "s", "-1s", "301s", "1h", "5 s", "99999999999999999999s"] {
            assert!(parse_duration(bad).is_err(), "{bad}");
        }
    }

    proptest! {
        // Whatever arrives on the socket, reading it never panics.
        #[test]
        fn reading_any_text_never_panics(text in ".{0,200}") {
            let _ = serde_json::from_str::<Command>(&text);
            let _ = parse_duration(&text);
            if let Ok(c) = Condition::parse(&text) {
                let _ = c.holds(&json!({"a": [1, {"b": null}]}));
            }
        }
    }
}
