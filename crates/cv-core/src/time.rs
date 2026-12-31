//! Time: one [`Clock`] the app reads, so tests can run on a [`FakeClock`] instead of waiting (fifteen-minute
//! automation checks, seven-day seeding limits); and a checked calendar [`Date`].
//!
//! Sleeping belongs to the async runtime and is added with it; this module only tells the time.

use std::fmt;
use std::str::FromStr;
use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// Milliseconds since 1970-01-01 00:00 UTC. Stored as integers everywhere (database, wire), never floats.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct UnixMillis(pub i64);

impl UnixMillis {
    /// This time plus `d`, saturating.
    #[must_use]
    pub fn plus(self, d: Duration) -> Self {
        Self(self.0.saturating_add(i64::try_from(d.as_millis()).unwrap_or(i64::MAX)))
    }

    /// How long from `earlier` to this time; zero if `earlier` is later.
    #[must_use]
    pub fn since(self, earlier: Self) -> Duration {
        Duration::from_millis(u64::try_from(self.0.saturating_sub(earlier.0)).unwrap_or(0))
    }
}

/// Tells the time. The app uses [`SystemClock`]; tests use [`FakeClock`].
pub trait Clock: Send + Sync {
    /// Now.
    fn now(&self) -> UnixMillis;
}

/// The system's wall clock.
#[derive(Debug, Clone, Copy, Default)]
pub struct SystemClock;

impl Clock for SystemClock {
    fn now(&self) -> UnixMillis {
        let since = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or(Duration::ZERO);
        UnixMillis(i64::try_from(since.as_millis()).unwrap_or(i64::MAX))
    }
}

/// A clock that moves only when told to. Clones share the same time.
#[derive(Debug, Clone)]
pub struct FakeClock(Arc<AtomicI64>);

impl FakeClock {
    /// A clock showing `start`.
    #[must_use]
    pub fn new(start: UnixMillis) -> Self {
        Self(Arc::new(AtomicI64::new(start.0)))
    }

    /// Moves the clock forward by `d`.
    pub fn advance(&self, d: Duration) {
        let ms = i64::try_from(d.as_millis()).unwrap_or(i64::MAX);
        // try_update with a closure that always returns Some can't fail.
        let _ = self
            .0
            .try_update(Ordering::AcqRel, Ordering::Acquire, |t| Some(t.saturating_add(ms)));
    }

    /// Sets the clock to `t` (also backwards, to test a clock change).
    pub fn set(&self, t: UnixMillis) {
        self.0.store(t.0, Ordering::Release);
    }
}

impl Clock for FakeClock {
    fn now(&self) -> UnixMillis {
        UnixMillis(self.0.load(Ordering::Acquire))
    }
}

/// A calendar date (proleptic Gregorian), checked: the month is 1–12 and the day exists in it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Date {
    year: i32,
    month: u8,
    day: u8,
}

/// Why a text or numbers aren't a valid date.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("not a valid date (YYYY-MM-DD)")]
pub struct InvalidDate;

fn is_leap(year: i32) -> bool {
    (year % 4 == 0 && year % 100 != 0) || year % 400 == 0
}

fn days_in_month(year: i32, month: u8) -> u8 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if is_leap(year) => 29,
        2 => 28,
        _ => 0,
    }
}

impl Date {
    /// Checks the numbers. Years 1–9999 (TMDB's range and more).
    ///
    /// # Errors
    /// [`InvalidDate`] for a month or day that doesn't exist, or a year outside 1–9999.
    pub fn new(year: i32, month: u8, day: u8) -> Result<Self, InvalidDate> {
        if (1..=9999).contains(&year) && day >= 1 && day <= days_in_month(year, month) {
            Ok(Self { year, month, day })
        } else {
            Err(InvalidDate)
        }
    }

    /// The UTC date of a time. Times before year 1 or after 9999 give `None`.
    #[must_use]
    pub fn from_unix_utc(t: UnixMillis) -> Option<Self> {
        let days = t.0.div_euclid(86_400_000);
        // Howard Hinnant's days-to-civil algorithm.
        let z = days + 719_468;
        let era = z.div_euclid(146_097);
        let doe = z.rem_euclid(146_097);
        let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
        let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
        let mp = (5 * doy + 2) / 153;
        let day = doy - (153 * mp + 2) / 5 + 1;
        let month = if mp < 10 { mp + 3 } else { mp - 9 };
        let year = yoe + era * 400 + i64::from(month <= 2);
        Self::new(
            i32::try_from(year).ok()?,
            u8::try_from(month).ok()?,
            u8::try_from(day).ok()?,
        )
        .ok()
    }

    /// The year.
    #[must_use]
    pub fn year(self) -> i32 {
        self.year
    }

    /// The month, 1–12.
    #[must_use]
    pub fn month(self) -> u8 {
        self.month
    }

    /// The day of the month.
    #[must_use]
    pub fn day(self) -> u8 {
        self.day
    }
}

impl FromStr for Date {
    type Err = InvalidDate;
    /// Parses exactly `YYYY-MM-DD`.
    fn from_str(s: &str) -> Result<Self, InvalidDate> {
        let b = s.as_bytes();
        let digits = |r: std::ops::Range<usize>| b.get(r).is_some_and(|d| d.iter().all(u8::is_ascii_digit));
        if b.len() != 10 || b.get(4) != Some(&b'-') || b.get(7) != Some(&b'-') {
            return Err(InvalidDate);
        }
        if !(digits(0..4) && digits(5..7) && digits(8..10)) {
            return Err(InvalidDate);
        }
        let num = |r: std::ops::Range<usize>| s.get(r).and_then(|t| t.parse().ok()).ok_or(InvalidDate);
        Self::new(
            num(0..4)?,
            u8::try_from(num(5..7)?).map_err(|_| InvalidDate)?,
            u8::try_from(num(8..10)?).map_err(|_| InvalidDate)?,
        )
    }
}

impl fmt::Display for Date {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:04}-{:02}-{:02}", self.year, self.month, self.day)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    #[test]
    fn the_fake_clock_moves_only_when_told() {
        let clock = FakeClock::new(UnixMillis(1_000));
        let shared = clock.clone();
        assert_eq!(clock.now(), UnixMillis(1_000));
        shared.advance(Duration::from_mins(15));
        assert_eq!(clock.now(), UnixMillis(1_000 + 900_000));
        clock.set(UnixMillis(0));
        assert_eq!(shared.now(), UnixMillis(0));
    }

    #[test]
    fn durations_between_times_never_go_negative() {
        assert_eq!(UnixMillis(5).since(UnixMillis(10)), Duration::ZERO);
        assert_eq!(UnixMillis(10).since(UnixMillis(4)), Duration::from_millis(6));
        assert_eq!(UnixMillis(i64::MAX).plus(Duration::from_secs(1)), UnixMillis(i64::MAX));
    }

    #[test]
    fn dates_parse_strictly() {
        assert_eq!("2026-12-31".parse::<Date>().unwrap().to_string(), "2026-12-31");
        assert!("2024-02-29".parse::<Date>().is_ok());
        for bad in [
            "2026-02-29",
            "1900-02-29",
            "2026-13-01",
            "2026-00-10",
            "2026-04-31",
            "26-12-31",
            "2026-1-1",
            "2026/12/31",
            "0000-01-01",
            "+026-12-31",
            "2026-12-3a",
            "",
        ] {
            assert!(bad.parse::<Date>().is_err(), "{bad:?}");
        }
    }

    #[test]
    fn utc_dates_from_times() {
        assert_eq!(Date::from_unix_utc(UnixMillis(0)).unwrap().to_string(), "1970-01-01");
        assert_eq!(Date::from_unix_utc(UnixMillis(-1)).unwrap().to_string(), "1969-12-31");
        // 2026-12-31 06:47:34 UTC, the time this was written.
        assert_eq!(
            Date::from_unix_utc(UnixMillis(1_798_699_654_000)).unwrap().to_string(),
            "2026-12-31"
        );
        assert_eq!(
            Date::from_unix_utc(UnixMillis(951_782_400_000)).unwrap().to_string(),
            "2000-02-29"
        );
        assert!(Date::from_unix_utc(UnixMillis(i64::MIN)).is_none());
    }

    proptest! {
        // Every valid date prints and parses back to itself.
        #[test]
        fn dates_round_trip(y in 1i32..=9999, m in 1u8..=12, d in 1u8..=31) {
            if let Ok(date) = Date::new(y, m, d) {
                prop_assert_eq!(date.to_string().parse::<Date>(), Ok(date));
            }
        }

        // Consecutive days never skip or repeat a date.
        #[test]
        fn utc_days_advance_one_at_a_time(day in -700_000i64..2_900_000) {
            let a = Date::from_unix_utc(UnixMillis(day * 86_400_000));
            let b = Date::from_unix_utc(UnixMillis((day + 1) * 86_400_000));
            if let (Some(a), Some(b)) = (a, b) {
                prop_assert!(a < b);
            }
        }
    }
}
