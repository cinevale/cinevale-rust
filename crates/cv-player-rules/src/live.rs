//! How far behind live a live stream is, and what the skip buttons, the minute bar and LIVE do
//! (`PlayerView.qml:100-153`, `:603`, `PLAN.md` §3.4).
//!
//! "Behind" is a clock, not the stream's own reports, which move in whole segments: the time spent paused plus what
//! was rewound. Callers pass a monotonic `now` (time since any fixed start).

use std::time::Duration;

use crate::limits::{AT_LIVE, LIVE_REWIND, MIN_SKIP};

/// What jumping to live needs.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum GoLive {
    /// Already live: nothing.
    Nothing,
    /// Seek forward by this many seconds: what was missed is cached ahead, or the stream has a window (HLS).
    Seek(f64),
    /// Open the same stream again, at its edge (a plain stream with nothing cached ahead).
    Reopen,
}

/// The live clock of one opened stream. Owner: the player, on the UI thread; a new open makes a new one.
#[derive(Debug, Clone)]
pub struct LiveClock {
    /// Seconds behind, not counting the stop running now.
    behind: f64,
    /// When the current stop (a pause) began.
    stopped_since: Option<Duration>,
    /// Whether it has played once: the wait before the first play builds the cushion, which isn't falling behind.
    started: bool,
}

fn secs(d: Duration) -> f64 {
    d.as_secs_f64()
}

impl LiveClock {
    /// A stream just opened, stopped (paused) or not.
    #[must_use]
    pub fn opened(stopped: bool, now: Duration) -> Self {
        Self {
            behind: 0.0,
            stopped_since: stopped.then_some(now),
            started: false,
        }
    }

    /// The stream stopped (paused) or went on.
    pub fn set_stopped(&mut self, stopped: bool, now: Duration) {
        if !stopped && !self.started {
            *self = Self {
                behind: 0.0,
                stopped_since: None,
                started: true,
            };
        } else if stopped {
            self.stopped_since.get_or_insert(now);
        } else if let Some(since) = self.stopped_since.take() {
            self.behind += secs(now.saturating_sub(since));
        }
    }

    /// Seconds behind live now.
    #[must_use]
    pub fn behind(&self, now: Duration) -> f64 {
        self.behind + self.stopped_since.map_or(0.0, |since| secs(now.saturating_sub(since)))
    }

    /// Whether it counts as live (under [`AT_LIVE`] behind).
    #[must_use]
    pub fn at_live(&self, now: Duration) -> bool {
        self.behind(now) < AT_LIVE
    }

    /// Folds the running stop into `behind`.
    fn settle(&mut self, now: Duration) {
        self.behind = self.behind(now);
        if self.stopped_since.is_some() {
            self.stopped_since = Some(now);
        }
    }

    /// A skip of `seconds` (negative is back), with `cached_back` seconds cached behind the playhead. Back goes no
    /// further than what's cached nor more than [`LIVE_REWIND`] behind in all; forward goes up to live. Returns the
    /// step to seek by, or `None` when it's under [`MIN_SKIP`] (`PlayerView.qml:144-152`).
    pub fn skip(&mut self, seconds: f64, cached_back: f64, now: Duration) -> Option<f64> {
        // `f64::min` skips a NaN, which would make a NaN skip jump to live.
        if !seconds.is_finite() {
            return None;
        }
        self.settle(now);
        let behind = self.behind;
        let step = if seconds < 0.0 {
            -(-seconds)
                .min(cached_back.max(0.0))
                .min((LIVE_REWIND - behind).max(0.0))
        } else {
            seconds.min(behind)
        };
        if step.is_nan() || step.abs() < MIN_SKIP {
            return None;
        }
        self.behind = (behind - step).max(0.0);
        Some(step)
    }

    /// Where the minute bar's playhead is: 0 is a minute behind, [`LIVE_REWIND`] is live.
    #[must_use]
    pub fn bar_playhead(&self, now: Duration) -> f64 {
        LIVE_REWIND - self.behind(now).min(LIVE_REWIND)
    }

    /// The minute bar was set to `value` (0 to [`LIVE_REWIND`]): the skip it means (`PlayerView.qml:603`).
    pub fn bar_seek(&mut self, value: f64, cached_back: f64, now: Duration) -> Option<f64> {
        let behind = self.behind(now);
        self.skip(
            behind - (LIVE_REWIND - value).min(behind + cached_back.max(0.0)),
            cached_back,
            now,
        )
    }

    /// LIVE was clicked, with `ahead` seconds cached ahead and `has_duration` when the stream has a window
    /// (`PlayerView.qml:134-143`).
    pub fn go_live(&mut self, ahead: f64, has_duration: bool, now: Duration) -> GoLive {
        self.settle(now);
        let behind = self.behind;
        if behind < AT_LIVE {
            return GoLive::Nothing;
        }
        self.behind = 0.0;
        if behind <= ahead + 1.0 || has_duration {
            GoLive::Seek(behind)
        } else {
            GoLive::Reopen
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    proptest! {
        // Whatever happens, in any order: never ahead of live, and skips never take it past the minute.
        #[test]
        fn behind_stays_between_live_and_what_was_missed(
            ops in proptest::collection::vec((0u8..4, -120.0f64..120.0, 0.0f64..90.0, 0u64..30), 0..60),
        ) {
            let mut c = LiveClock::opened(true, at(0));
            let mut now = at(0);
            for (op, seconds, cached, wait) in ops {
                now += at(wait);
                match op {
                    0 => c.set_stopped(true, now),
                    1 => c.set_stopped(false, now),
                    2 => { let _ = c.skip(seconds, cached, now); }
                    _ => { let _ = c.go_live(cached, false, now); }
                }
                prop_assert!(c.behind(now) >= 0.0);
                prop_assert!(c.bar_playhead(now) >= 0.0 && c.bar_playhead(now) <= LIVE_REWIND);
            }
        }
    }

    fn at(s: u64) -> Duration {
        Duration::from_secs(s)
    }

    /// Opened paused at 0, played at 2 (the opening wait), paused at 10 for 30 s.
    fn paused_thirty() -> LiveClock {
        let mut c = LiveClock::opened(true, at(0));
        c.set_stopped(false, at(2));
        c.set_stopped(true, at(10));
        c.set_stopped(false, at(40));
        c
    }

    #[test]
    fn a_pause_counts_and_the_opening_wait_doesnt() {
        let mut c = LiveClock::opened(true, at(0));
        assert!((c.behind(at(5)) - 5.0).abs() < 1e-9, "counts while stopped");
        c.set_stopped(false, at(5));
        assert_eq!(c.behind(at(6)), 0.0, "the first play starts live");
        assert_eq!(paused_thirty().behind(at(41)), 30.0);
        assert!(!paused_thirty().at_live(at(41)));
        assert!(
            LiveClock::opened(false, at(0)).at_live(at(100)),
            "playing never falls behind"
        );
    }

    #[test]
    fn back_is_limited_by_the_cache_and_the_minute() {
        let mut c = LiveClock::opened(false, at(0));
        c.set_stopped(false, at(0));
        assert_eq!(c.skip(-10.0, 4.0, at(1)), Some(-4.0), "only 4 s cached");
        assert_eq!(c.skip(-10.0, 0.2, at(1)), None, "under half a second");
        let mut c = paused_thirty();
        assert_eq!(c.skip(-60.0, 60.0, at(40)), Some(-30.0), "a minute in all");
        assert_eq!(c.skip(-10.0, 60.0, at(40)), None, "already a minute behind");
    }

    #[test]
    fn forward_never_passes_live() {
        let mut c = paused_thirty();
        assert_eq!(c.skip(10.0, 0.0, at(40)), Some(10.0));
        assert_eq!(c.skip(100.0, 0.0, at(40)), Some(20.0));
        assert_eq!(c.skip(10.0, 0.0, at(40)), None, "at live");
        assert!(c.at_live(at(40)));
    }

    #[test]
    fn the_minute_bar_maps_to_skips() {
        let mut c = paused_thirty();
        assert_eq!(c.bar_playhead(at(40)), 30.0);
        assert_eq!(c.bar_seek(60.0, 10.0, at(40)), Some(30.0), "the right end is live");
        let mut c = paused_thirty();
        assert_eq!(
            c.bar_seek(0.0, 10.0, at(40)),
            Some(-10.0),
            "the left end, as far as is cached"
        );
    }

    #[test]
    fn going_live_seeks_when_cached_or_windowed_else_reopens() {
        assert_eq!(paused_thirty().go_live(30.0, false, at(40)), GoLive::Seek(30.0));
        assert_eq!(paused_thirty().go_live(0.0, true, at(40)), GoLive::Seek(30.0));
        let mut c = paused_thirty();
        assert_eq!(c.go_live(5.0, false, at(40)), GoLive::Reopen);
        assert!(c.at_live(at(40)), "live after either");
        assert_eq!(
            LiveClock::opened(false, at(0)).go_live(0.0, false, at(1)),
            GoLive::Nothing
        );
    }

    #[test]
    fn odd_numbers_do_nothing_strange() {
        let mut c = paused_thirty();
        assert_eq!(c.skip(f64::NAN, 10.0, at(40)), None);
        assert_eq!(c.skip(f64::INFINITY, 10.0, at(40)), None);
        assert_eq!(c.skip(-10.0, f64::NAN, at(40)), None);
        assert_eq!(c.behind(at(40)), 30.0);
        assert_eq!(c.behind(at(1)), 30.0, "a clock going back counts nothing");
    }
}
