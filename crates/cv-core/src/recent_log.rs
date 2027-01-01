//! The app's most recent log lines in memory, for Window ▸ Messages (VLC's Tools ▸ Messages): the same scrubbed
//! lines the log file gets, the last [`KEPT`] of them. The logger adds them from any thread; the lock is held only
//! to push or copy, never across I/O.

use std::collections::VecDeque;
use std::sync::{Mutex, PoisonError};

/// Lines kept; the oldest go first.
pub const KEPT: usize = 500;

static LINES: Mutex<(VecDeque<String>, u64)> = Mutex::new((VecDeque::new(), 0));

/// Adds a line (already scrubbed).
pub fn push(line: &str) {
    let mut lines = LINES.lock().unwrap_or_else(PoisonError::into_inner);
    if lines.0.len() == KEPT {
        lines.0.pop_front();
    }
    lines.0.push_back(line.to_owned());
    lines.1 = lines.1.wrapping_add(1);
}

/// How many lines were ever added: a change means there's something new to show.
#[must_use]
pub fn count() -> u64 {
    LINES.lock().unwrap_or_else(PoisonError::into_inner).1
}

/// The lines kept, oldest first.
#[must_use]
pub fn lines() -> Vec<String> {
    LINES
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .0
        .iter()
        .cloned()
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_last_lines_are_kept_in_order() {
        let before = count();
        for n in 0..KEPT + 10 {
            push(&format!("line {n}"));
        }
        let lines = lines();
        assert_eq!(lines.len(), KEPT);
        assert_eq!(
            lines.last().map(String::as_str),
            Some(format!("line {}", KEPT + 9).as_str())
        );
        assert_eq!(lines.first().map(String::as_str), Some("line 10"));
        assert_eq!(count() - before, (KEPT + 10) as u64);
    }
}
