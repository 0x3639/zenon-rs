//! Fixed-interval tick arithmetic anchored at a genesis start time.
//!
//! 1:1 port of Go `common/ticker.go` and `common/ticker_test.go`.

use std::time::{Duration, SystemTime};

use crate::define_error;

define_error! {
    /// Error returned by [`Ticker::tick_multiplier`].
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub enum TickerError {
        DifferentStartTime => "ticker error - start time is different - can't convert ticks",
        CalleeHasBiggerDuration => "ticker error - callee has bigger thick duration than argument",
        IndivisibleDurations { small_ns: u128, big_ns: u128 } =>
            "ticker error - can't convert - small duration(ns) {small_ns} - big duration(ns) {big_ns}",
    }
}

/// Converts timestamps into discrete tick numbers and back.
/// The end time of a tick is exclusive: `[start_time, end_time)`.
pub trait Ticker: Send + Sync {
    /// Returns `[start_time, end_time)` for `tick`.
    fn to_time(&self, tick: u64) -> (SystemTime, SystemTime);
    /// Returns the tick number containing `tm` (clamping times `<= start_time` to `0`).
    fn to_tick(&self, tm: SystemTime) -> u64;
    /// Returns how many of `self`'s ticks fit evenly into one tick of `bigger`.
    fn tick_multiplier(&self, bigger: &dyn Ticker) -> Result<u64, TickerError>;
}

/// Concrete fixed-interval ticker.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FixedTicker {
    start_time: SystemTime,
    interval_secs: u64,
}

impl FixedTicker {
    /// Creates a new ticker whose tick 0 starts at `start_time` with duration `interval`.
    ///
    /// # Panics
    /// Panics if `interval` is less than 1 second or not a whole number of seconds,
    /// matching Go's `common.NewTicker`.
    pub fn new(start_time: SystemTime, interval: Duration) -> Self {
        if interval < Duration::from_secs(1) || interval.subsec_nanos() != 0 {
            panic!("ticker interval must be a whole number of seconds");
        }
        Self {
            start_time,
            interval_secs: interval.as_secs(),
        }
    }

    /// Returns the anchor start time.
    pub fn start_time(&self) -> SystemTime {
        self.start_time
    }

    /// Returns the tick interval duration.
    pub fn interval(&self) -> Duration {
        Duration::from_secs(self.interval_secs)
    }

    /// Checked version of [`Ticker::to_time`] returning `None` if the resulting timestamp
    /// overflows `u64` seconds or platform [`SystemTime`] bounds.
    pub fn checked_to_time(&self, tick: u64) -> Option<(SystemTime, SystemTime)> {
        let s_secs = self.interval_secs.checked_mul(tick)?;
        let e_secs = self.interval_secs.checked_mul(tick.checked_add(1)?)?;
        let s_time = self.start_time.checked_add(Duration::from_secs(s_secs))?;
        let e_time = self.start_time.checked_add(Duration::from_secs(e_secs))?;
        Some((s_time, e_time))
    }
}

/// Saturating addition onto `SystemTime` that never panics when `offset` exceeds platform
/// `SystemTime` range (e.g., `i64::MAX` seconds on Unix / macOS).
fn saturating_add_system_time(base: SystemTime, offset: Duration) -> SystemTime {
    if let Some(t) = base.checked_add(offset) {
        return t;
    }
    // Binary-search the largest representable duration addable to `base` (at most 64 steps).
    let mut lo: u64 = 0;
    let mut hi: u64 = offset.as_secs();
    while lo < hi {
        let mid = lo + (hi - lo).div_ceil(2);
        if base.checked_add(Duration::from_secs(mid)).is_some() {
            lo = mid;
        } else {
            hi = mid - 1;
        }
    }
    base.checked_add(Duration::from_secs(lo)).unwrap_or(base)
}

impl Ticker for FixedTicker {
    fn to_time(&self, tick: u64) -> (SystemTime, SystemTime) {
        let s_offset = Duration::from_secs(self.interval_secs.saturating_mul(tick));
        let e_offset =
            Duration::from_secs(self.interval_secs.saturating_mul(tick.saturating_add(1)));
        (
            saturating_add_system_time(self.start_time, s_offset),
            saturating_add_system_time(self.start_time, e_offset),
        )
    }

    fn to_tick(&self, tm: SystemTime) -> u64 {
        // Times at or before start_time belong to tick 0.
        match tm.duration_since(self.start_time) {
            Err(_) => 0,
            Ok(diff) if diff.is_zero() => 0,
            Ok(diff) => diff.as_secs() / self.interval_secs,
        }
    }

    fn tick_multiplier(&self, bigger: &dyn Ticker) -> Result<u64, TickerError> {
        let (c_start, c_end) = self.to_time(0);
        let (b_start, b_end) = bigger.to_time(0);
        if c_start != b_start {
            return Err(TickerError::DifferentStartTime);
        }

        let c_duration = c_end
            .duration_since(c_start)
            .expect("tick end >= start")
            .as_nanos();
        let b_duration = b_end
            .duration_since(b_start)
            .expect("tick end >= start")
            .as_nanos();

        if c_duration > b_duration {
            return Err(TickerError::CalleeHasBiggerDuration);
        }

        if b_duration % c_duration != 0 {
            return Err(TickerError::IndivisibleDurations {
                small_ns: c_duration,
                big_ns: b_duration,
            });
        }

        Ok((b_duration / c_duration) as u64)
    }
}

/// Convenience constructor mirroring Go's `common.NewTicker`.
pub fn new_ticker(start_time: SystemTime, interval: Duration) -> FixedTicker {
    FixedTicker::new(start_time, interval)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::time::unix_secs_to_system_time;

    #[test]
    fn test_to_tick_clamps_pre_start_times() {
        let start = unix_secs_to_system_time(1_000_000_000);
        let tk = new_ticker(start, Duration::from_secs(10));

        assert_eq!(tk.to_tick(start - Duration::from_secs(5)), 0);
        assert_eq!(tk.to_tick(start), 0);
        assert_eq!(tk.to_tick(start + Duration::from_secs(25)), 2);
        assert_eq!(tk.to_tick(start + Duration::from_secs(10)), 1);
    }

    #[test]
    #[should_panic(expected = "ticker interval must be a whole number of seconds")]
    fn test_new_ticker_rejects_sub_second_interval() {
        let _ = new_ticker(
            unix_secs_to_system_time(1_000_000_000),
            Duration::from_millis(100),
        );
    }

    #[test]
    #[should_panic(expected = "ticker interval must be a whole number of seconds")]
    fn test_new_ticker_rejects_non_whole_second_interval() {
        let _ = new_ticker(
            unix_secs_to_system_time(1_000_000_000),
            Duration::from_millis(1500),
        );
    }

    #[test]
    fn test_to_time_and_tick_multiplier() {
        let start = unix_secs_to_system_time(1_000_000_000);
        let small = new_ticker(start, Duration::from_secs(10));
        let period = new_ticker(start, Duration::from_secs(300));
        let epoch = new_ticker(start, Duration::from_secs(86_400));
        let bad = new_ticker(start, Duration::from_secs(15));
        let shifted = new_ticker(start + Duration::from_secs(1), Duration::from_secs(300));

        let (s, e) = small.to_time(3);
        assert_eq!(s, start + Duration::from_secs(30));
        assert_eq!(e, start + Duration::from_secs(40));

        assert_eq!(small.tick_multiplier(&period).unwrap(), 30);
        assert_eq!(period.tick_multiplier(&epoch).unwrap(), 288);
        assert_eq!(
            small.tick_multiplier(&shifted),
            Err(TickerError::DifferentStartTime)
        );
        assert_eq!(
            period.tick_multiplier(&small),
            Err(TickerError::CalleeHasBiggerDuration)
        );
        assert!(matches!(
            small.tick_multiplier(&bad),
            Err(TickerError::IndivisibleDurations { .. })
        ));
    }

    #[test]
    fn test_to_time_extreme_tick_never_panics() {
        let start = unix_secs_to_system_time(1_000_000_000);
        let tk = new_ticker(start, Duration::from_secs(10));

        assert!(tk.checked_to_time(u64::MAX).is_none());
        assert!(tk.checked_to_time(u64::MAX / 2).is_none());
        let (s, e) = tk.to_time(u64::MAX);
        assert!(e >= s);
        assert!(s >= start);

        let (s2, e2) = tk.to_time(i64::MAX as u64);
        assert!(e2 >= s2);
    }
}
