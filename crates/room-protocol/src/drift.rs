//! How a member follows the host's playback: where the host is now, and whether to jump there or play a little faster
//! or slower until caught up. The C++ app's `src/room/Drift.h`, unchanged.

use std::time::Duration;

/// Where the host is at `now_ms`: its `position` at `at_ms` (both on our clock), moved on by the time since at `rate`
/// if it's playing. Never before the start.
#[must_use]
pub fn target(playing: bool, position: Duration, at_ms: i64, now_ms: i64, rate: f64) -> Duration {
    if !playing {
        return position;
    }
    #[allow(clippy::cast_precision_loss, reason = "millisecond gaps far below 2^52")]
    let moved = (now_ms.saturating_sub(at_ms)) as f64 / 1000.0 * rate;
    Duration::try_from_secs_f64((position.as_secs_f64() + moved).max(0.0)).unwrap_or(Duration::MAX)
}

/// What to do about the drift.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Step {
    /// Jump straight to the target.
    pub seek: bool,
    /// Otherwise play at this multiple of the room's rate until caught up.
    pub speed: f64,
}

/// `drift_secs` = target − our position. Big gaps jump (over 1 s playing; over 40 ms paused, where speed does nothing,
/// so we land within a frame); small ones are played away at 1.05 or 0.95, starting above 100 ms and stopping under
/// 30 ms once `nudging`, so it doesn't flicker around one line.
#[must_use]
pub fn decide(drift_secs: f64, playing: bool, nudging: bool) -> Step {
    let gap = drift_secs.abs();
    if gap > if playing { 1.0 } else { 0.04 } {
        return Step { seek: true, speed: 1.0 };
    }
    if playing && gap > if nudging { 0.03 } else { 0.1 } {
        return Step {
            seek: false,
            speed: if drift_secs > 0.0 { 1.05 } else { 0.95 },
        };
    }
    Step {
        seek: false,
        speed: 1.0,
    }
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;

    fn secs(s: f64) -> Duration {
        Duration::from_secs_f64(s)
    }

    /// `drift_test.cpp:20-36`, all 11 cases.
    #[test]
    fn the_cpp_cases() {
        assert_eq!(
            target(true, secs(10.0), 1000, 3000, 1.0),
            secs(12.0),
            "playing: moves on with time"
        );
        assert_eq!(
            target(true, secs(10.0), 1000, 3000, 2.0),
            secs(14.0),
            "playing: at the room's rate"
        );
        assert_eq!(
            target(false, secs(10.0), 1000, 3000, 1.0),
            secs(10.0),
            "paused: stays put"
        );
        assert!(decide(1.5, true, false).seek, "1.5 s behind while playing: seek");
        assert_eq!(
            decide(0.5, true, false),
            Step {
                seek: false,
                speed: 1.05
            },
            "0.5 s behind: speed up"
        );
        assert_eq!(
            decide(-0.5, true, false),
            Step {
                seek: false,
                speed: 0.95
            },
            "0.5 s ahead: slow down"
        );
        assert_eq!(
            decide(0.08, true, false),
            Step {
                seek: false,
                speed: 1.0
            },
            "80 ms: leave it"
        );
        assert!(
            (decide(0.08, true, true).speed - 1.05).abs() < f64::EPSILON,
            "80 ms while catching up: keep going"
        );
        assert!(
            (decide(0.02, true, true).speed - 1.0).abs() < f64::EPSILON,
            "20 ms: caught up, stop"
        );
        assert!(
            decide(0.5, false, false).seek,
            "paused and 0.5 s off: seek, speed can't fix it"
        );
        assert!(
            decide(0.07, false, false).seek,
            "paused and 70 ms off: seek to the host's frame"
        );
        assert!(
            !decide(0.02, false, false).seek,
            "paused and 20 ms off (under a frame): leave it"
        );
    }

    #[test]
    fn a_target_never_goes_before_the_start() {
        assert_eq!(target(true, secs(1.0), 5000, 1000, 1.0), Duration::ZERO);
        assert_eq!(target(true, secs(1.0), i64::MAX, i64::MIN, 4.0), Duration::ZERO);
    }

    proptest! {
        // PLAN.md section 7.1: never seeks within 40 ms, always seeks past 1 s while playing, speed is 0.95, 1 or 1.05.
        #[test]
        fn decide_properties(drift in -5.0f64..5.0, playing in any::<bool>(), nudging in any::<bool>()) {
            let step = decide(drift, playing, nudging);
            if drift.abs() <= 0.04 {
                prop_assert!(!step.seek);
            }
            if playing && drift.abs() > 1.0 {
                prop_assert!(step.seek);
            }
            prop_assert!([0.95, 1.0, 1.05].contains(&step.speed));
        }
    }
}
