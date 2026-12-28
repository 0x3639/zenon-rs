//! Per-instance mockable clock abstraction (eliminating Go's mutable process-global `common.Clock`).
//!
//! 1:1 behavioral port of Go `common/time.go` following `PORTING.md` §5.3.

use std::fmt;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::sync::RwLock;

/// Time source threaded through node subsystems via [`crate::params::ProtocolParams`].
pub trait Clock: Send + Sync + fmt::Debug {
    /// Returns the current point in time.
    fn now(&self) -> SystemTime;

    /// Returns the current Unix timestamp in whole seconds (signed, matching Go `time.Time.Unix()`).
    fn now_unix(&self) -> i64 {
        system_time_to_unix_secs(self.now())
    }
}

/// Converts a [`SystemTime`] to signed Unix seconds (truncating toward negative infinity
/// for pre-epoch sub-second values, matching Go `time.Time.Unix()`).
pub fn system_time_to_unix_secs(t: SystemTime) -> i64 {
    match t.duration_since(UNIX_EPOCH) {
        Ok(d) => d.as_secs() as i64,
        Err(err) => {
            let d = err.duration();
            let secs = d.as_secs() as i64;
            if d.subsec_nanos() == 0 {
                secs.wrapping_neg()
            } else {
                secs.wrapping_neg().wrapping_sub(1)
            }
        }
    }
}

/// Converts signed Unix seconds to a [`SystemTime`], or to the nearest one there is. Windows knows
/// none after the year 30828, and whoever sends us a momentum chooses its timestamp.
pub fn unix_secs_to_system_time(secs: i64) -> SystemTime {
    let offset = Duration::from_secs(secs.unsigned_abs());
    if secs >= 0 {
        farthest(UNIX_EPOCH, offset, |d| UNIX_EPOCH.checked_add(d))
    } else {
        farthest(UNIX_EPOCH, offset, |d| UNIX_EPOCH.checked_sub(d))
    }
}

/// The time that is `offset` away from `base`, or as many whole seconds as `at` can still say.
pub(crate) fn farthest(
    base: SystemTime,
    offset: Duration,
    at: impl Fn(Duration) -> Option<SystemTime>,
) -> SystemTime {
    if let Some(t) = at(offset) {
        return t;
    }
    // Binary search, 64 steps at most.
    let (mut lo, mut hi) = (0, offset.as_secs());
    while lo < hi {
        let mid = lo + (hi - lo).div_ceil(2);
        if at(Duration::from_secs(mid)).is_some() {
            lo = mid;
        } else {
            hi = mid - 1;
        }
    }
    at(Duration::from_secs(lo)).unwrap_or(base)
}

/// Production wall clock backed by [`SystemTime::now`].
#[derive(Debug, Default, Clone, Copy)]
pub struct RealClock;

impl Clock for RealClock {
    fn now(&self) -> SystemTime {
        SystemTime::now()
    }
}

/// Deterministic, thread-safe mock clock for parallel tests and mock chains.
#[derive(Debug)]
pub struct MockClock {
    now: RwLock<SystemTime>,
}

impl MockClock {
    /// Creates a mock clock initialized to `initial`.
    pub fn new(initial: SystemTime) -> Self {
        Self {
            now: RwLock::new(initial),
        }
    }

    /// Creates a mock clock initialized to Unix timestamp `secs`.
    pub fn from_unix(secs: i64) -> Self {
        Self::new(unix_secs_to_system_time(secs))
    }

    /// Sets the mock clock to `time`.
    pub fn set(&self, time: SystemTime) {
        *self.now.write() = time;
    }

    /// Sets the mock clock to Unix timestamp `secs`.
    pub fn set_unix(&self, secs: i64) {
        self.set(unix_secs_to_system_time(secs));
    }

    /// Advances the mock clock forward by `delta`.
    pub fn advance(&self, delta: Duration) {
        let mut guard = self.now.write();
        *guard += delta;
    }
}

impl Clock for MockClock {
    fn now(&self) -> SystemTime {
        *self.now.read()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mock_clock_set_and_advance() {
        let clock = MockClock::from_unix(1_700_000_000);
        assert_eq!(clock.now_unix(), 1_700_000_000);
        clock.advance(Duration::from_secs(10));
        assert_eq!(clock.now_unix(), 1_700_000_010);
        clock.set_unix(1_600_000_000);
        assert_eq!(clock.now_unix(), 1_600_000_000);
    }

    #[test]
    fn pre_epoch_conversion() {
        let t = unix_secs_to_system_time(-10);
        assert_eq!(system_time_to_unix_secs(t), -10);
        let t_sub = UNIX_EPOCH - Duration::from_millis(500);
        assert_eq!(system_time_to_unix_secs(t_sub), -1);
    }

    #[test]
    fn a_time_out_of_range_is_as_far_away_as_can_be() {
        // Windows counts steps of 100 ns since 1601 in 63 bits.
        const LAST: u64 = 910_692_730_085;
        let on_windows = |d: Duration| (d.as_secs() <= LAST).then(|| UNIX_EPOCH + d);
        for (secs, want) in [
            (0, 0),
            (1_700_000_000, 1_700_000_000),
            (LAST, LAST),
            (LAST + 1, LAST),
            (i64::MAX as u64, LAST),
            (u64::MAX, LAST),
        ] {
            let got = farthest(UNIX_EPOCH, Duration::from_secs(secs), on_windows);
            assert_eq!(system_time_to_unix_secs(got), want as i64, "{secs}");
        }
        let never = farthest(UNIX_EPOCH, Duration::from_secs(9), |_| None);
        assert_eq!(never, UNIX_EPOCH);
    }

    #[test]
    fn min_i64_unix_secs_roundtrip_no_panic() {
        let t = unix_secs_to_system_time(i64::MIN);
        assert_eq!(system_time_to_unix_secs(t), i64::MIN);
        let t_sub = UNIX_EPOCH - Duration::new(i64::MAX as u64, 500_000_000);
        assert_eq!(system_time_to_unix_secs(t_sub), i64::MIN);
    }
}
