//! Per-instance mockable clock abstraction (eliminating Go's mutable process-global `common.Clock`).
//!
//! 1:1 behavioral port of Go `common/time.go` following `PORTING.md` §5.3.

use std::fmt;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use parking_lot::RwLock;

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

/// Converts signed Unix seconds to a [`SystemTime`].
pub fn unix_secs_to_system_time(secs: i64) -> SystemTime {
    if secs >= 0 {
        UNIX_EPOCH + Duration::from_secs(secs as u64)
    } else {
        UNIX_EPOCH - Duration::from_secs(secs.unsigned_abs())
    }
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
    fn min_i64_unix_secs_roundtrip_no_panic() {
        let t = unix_secs_to_system_time(i64::MIN);
        assert_eq!(system_time_to_unix_secs(t), i64::MIN);
        let t_sub = UNIX_EPOCH - Duration::new(i64::MAX as u64, 500_000_000);
        assert_eq!(system_time_to_unix_secs(t_sub), i64::MIN);
    }
}
