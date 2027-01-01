//! Playback extras' rules (VLC's Playback menu): Jump to Time's text, the A→B loop, and moving between chapters.
//! Plain values here (tested without a window); the core acts on them.

use std::time::Duration;

/// Jump to Time's text as a time: `1:02:03`, `2:03` or `75` (seconds); minutes and seconds after the first part are
/// under 60. `None` for anything else.
#[must_use]
pub fn parse_time(text: &str) -> Option<Duration> {
    let parts: Vec<&str> = text.trim().split(':').collect();
    if parts.len() > 3
        || parts
            .iter()
            .any(|p| p.is_empty() || !p.bytes().all(|b| b.is_ascii_digit()) || p.len() > 6)
    {
        return None;
    }
    let numbers: Vec<u64> = parts.iter().map(|p| p.parse().ok()).collect::<Option<_>>()?;
    let (first, rest) = numbers.split_first()?;
    if rest.iter().any(|&n| n >= 60) {
        return None;
    }
    let seconds = rest.iter().fold(*first, |total, &n| total * 60 + n);
    Some(Duration::from_secs(seconds))
}

/// The A→B loop: one press sets A, the next B (after A), the third clears it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct AbLoop {
    a: Option<Duration>,
    b: Option<Duration>,
}

impl AbLoop {
    /// Where A is.
    #[must_use]
    pub fn a(&self) -> Option<Duration> {
        self.a
    }

    /// Where B is, once set.
    #[must_use]
    pub fn b(&self) -> Option<Duration> {
        self.b
    }

    /// A press at `position`: sets A, then B (a B at or before A moves A there instead), then clears.
    pub fn press(&mut self, position: Duration) {
        *self = match (self.a, self.b) {
            (Some(a), None) if position > a => Self {
                a: Some(a),
                b: Some(position),
            },
            (Some(_), Some(_)) => Self::default(),
            _ => Self {
                a: Some(position),
                b: None,
            },
        };
    }

    /// Where to go back to, if playback at `position` has reached B.
    #[must_use]
    pub fn loop_back(&self, position: Duration) -> Option<Duration> {
        match (self.a, self.b) {
            (Some(a), Some(b)) if position >= b => Some(a),
            _ => None,
        }
    }
}

/// The chapter playing at `position`: the last one starting at or before it.
#[must_use]
pub fn chapter_at(starts: &[Duration], position: Duration) -> Option<usize> {
    starts.iter().rposition(|&start| start <= position)
}

/// Next Chapter: the start of the one after the one playing.
#[must_use]
pub fn next_chapter(starts: &[Duration], position: Duration) -> Option<Duration> {
    let next = chapter_at(starts, position).map_or(0, |i| i + 1);
    starts.get(next).copied()
}

/// Previous Chapter: the start of the one playing, or of the one before when within its first 3 seconds (as a
/// player's Previous).
#[must_use]
pub fn previous_chapter(starts: &[Duration], position: Duration) -> Option<Duration> {
    let now = chapter_at(starts, position)?;
    let start = *starts.get(now)?;
    if position.saturating_sub(start) < Duration::from_secs(3) && now > 0 {
        starts.get(now - 1).copied()
    } else {
        Some(start)
    }
}

/// The most bookmarks one open keeps: a menu of them stays usable.
pub const MAX_BOOKMARKS: usize = 50;

/// Playback ▸ Bookmarks (VLC's Custom Bookmarks): places in this open, in time order, one per second.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Bookmarks(Vec<Duration>);

impl Bookmarks {
    /// Adds `at` (to the second), returning its number (1 is the earliest), or `None` when that second has one
    /// already or there are [`MAX_BOOKMARKS`].
    pub fn add(&mut self, at: Duration) -> Option<usize> {
        let at = Duration::from_secs(at.as_secs());
        if self.0.len() >= MAX_BOOKMARKS {
            return None;
        }
        match self.0.binary_search(&at) {
            Ok(_) => None,
            Err(place) => {
                self.0.insert(place, at);
                Some(place + 1)
            }
        }
    }

    /// The bookmarks, earliest first.
    #[must_use]
    pub fn list(&self) -> &[Duration] {
        &self.0
    }

    /// Removes them all.
    pub fn clear(&mut self) {
        self.0.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(n: u64) -> Duration {
        Duration::from_secs(n)
    }

    #[test]
    fn times_read_as_a_person_writes_them() {
        assert_eq!(parse_time("75"), Some(s(75)));
        assert_eq!(parse_time("2:03"), Some(s(123)));
        assert_eq!(parse_time(" 1:02:03 "), Some(s(3723)));
        assert_eq!(parse_time("90:00"), Some(s(5400)), "the first part may be large");
        for bad in ["", ":", "1:60", "1:2:3:4", "-5", "1.5", "a:00", "1::2", "9999999"] {
            assert_eq!(parse_time(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn the_loop_sets_a_then_b_then_clears() {
        let mut ab = AbLoop::default();
        ab.press(s(10));
        assert_eq!((ab.a(), ab.b()), (Some(s(10)), None));
        assert_eq!(ab.loop_back(s(50)), None, "no B yet");
        ab.press(s(5));
        assert_eq!((ab.a(), ab.b()), (Some(s(5)), None), "a B before A moves A");
        ab.press(s(20));
        assert_eq!(ab.loop_back(s(19)), None);
        assert_eq!(ab.loop_back(s(20)), Some(s(5)));
        ab.press(s(30));
        assert_eq!(ab, AbLoop::default());
    }

    #[test]
    fn chapters_move_on_and_back_as_a_player_does() {
        let starts = [s(0), s(60), s(120)];
        assert_eq!(chapter_at(&starts, s(90)), Some(1));
        assert_eq!(next_chapter(&starts, s(90)), Some(s(120)));
        assert_eq!(next_chapter(&starts, s(130)), None, "the last");
        assert_eq!(previous_chapter(&starts, s(90)), Some(s(60)), "this one's start");
        assert_eq!(previous_chapter(&starts, s(61)), Some(s(0)), "early on: the one before");
        assert_eq!(previous_chapter(&starts, s(1)), Some(s(0)), "the first stays first");
        assert_eq!(chapter_at(&[], s(5)), None);
        assert_eq!(next_chapter(&[s(10)], s(5)), Some(s(10)), "before the first chapter");
    }

    #[test]
    fn bookmarks_keep_time_order_one_per_second_and_a_limit() {
        let mut marks = Bookmarks::default();
        assert_eq!(marks.add(Duration::from_millis(62_400)), Some(1));
        assert_eq!(marks.add(Duration::from_secs(10)), Some(1), "earlier goes first");
        assert_eq!(marks.add(Duration::from_millis(62_900)), None, "the same second");
        assert_eq!(marks.list(), [Duration::from_secs(10), Duration::from_secs(62)]);
        for s in 100..200 {
            let _ = marks.add(Duration::from_secs(s));
        }
        assert_eq!(marks.list().len(), MAX_BOOKMARKS);
        marks.clear();
        assert_eq!(marks.list().len(), 0);
    }
}
