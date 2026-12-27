//! Injectable time source of the discovery modules.

use std::time::{Instant, SystemTime};

/// Bond ages and packet expirations are wall-clock times that outlive a restart or cross the
/// wire; rate limits and in-memory records use the monotonic time.
pub trait Clock: Send + Sync {
    fn wall(&self) -> SystemTime;
    fn now(&self) -> Instant;
}

pub struct SystemClock;

impl Clock for SystemClock {
    fn wall(&self) -> SystemTime {
        SystemTime::now()
    }

    fn now(&self) -> Instant {
        Instant::now()
    }
}

/// A clock that moves only when a test advances it.
#[cfg(test)]
pub(crate) struct TestClock {
    wall: SystemTime,
    start: Instant,
    elapsed: zenon_common::sync::Mutex<std::time::Duration>,
}

#[cfg(test)]
impl TestClock {
    /// Starts at a fixed whole second, as go-zenon-v1's `MockClock` tests do.
    pub(crate) fn new() -> std::sync::Arc<Self> {
        Self::at(std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000))
    }

    /// Starts at the current whole second, for tests that exchange packets with a real clock.
    pub(crate) fn at(wall: SystemTime) -> std::sync::Arc<Self> {
        std::sync::Arc::new(Self {
            wall,
            start: Instant::now(),
            elapsed: zenon_common::sync::Mutex::new(std::time::Duration::ZERO),
        })
    }

    pub(crate) fn advance(&self, by: std::time::Duration) {
        *self.elapsed.lock() += by;
    }
}

#[cfg(test)]
impl Clock for TestClock {
    fn wall(&self) -> SystemTime {
        self.wall + *self.elapsed.lock()
    }

    fn now(&self) -> Instant {
        self.start + *self.elapsed.lock()
    }
}
