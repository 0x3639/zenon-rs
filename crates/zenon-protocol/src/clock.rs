//! Per-instance monotonic clocks and the fatal-error hook.
//!
//! Go swaps package-level `now func() time.Time` variables in tests; here every
//! component that reads time takes a [`NowFn`] so parallel tests stay
//! isolated. Values are `tokio::time::Instant`, so `tokio::time::pause()` /
//! `advance()` drive them deterministically too.

use std::sync::Arc;

use tokio::time::{Duration, Instant};

use crate::error::Error;

/// A monotonic time source.
pub type NowFn = Arc<dyn Fn() -> Instant + Send + Sync>;

/// The default clock: `tokio::time::Instant::now()`.
pub fn tokio_now() -> NowFn {
    Arc::new(Instant::now)
}

/// A manually stepped clock for tests (`steppedClock` / `readinessClock`).
#[derive(Debug)]
pub struct SteppedClock {
    t: parking_lot::Mutex<Instant>,
}

impl SteppedClock {
    /// A clock frozen at the current instant.
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            t: parking_lot::Mutex::new(Instant::now()),
        })
    }

    /// The current reading.
    pub fn now(&self) -> Instant {
        *self.t.lock()
    }

    /// Advances the clock by `d`.
    pub fn advance(&self, d: Duration) {
        let mut t = self.t.lock();
        *t += d;
    }

    /// A [`NowFn`] reading this clock.
    pub fn now_fn(self: &Arc<Self>) -> NowFn {
        let c = Arc::clone(self);
        Arc::new(move || c.now())
    }
}

/// Invoked when the node cannot continue safely: canonical chain state is
/// uncertain after a failed momentum insertion, a branch restore failed, or a
/// cache rollback failed. Go calls `log.Crit(...)` then `os.Exit(2)`.
///
/// `znnd` installs [`process_exit_fatal_handler`]; tests and `libznn` install a
/// handler that records the failure instead.
pub type FatalHandler = Arc<dyn Fn(&str, &Error) + Send + Sync>;

/// The production fatal handler: logs at error level and exits with status 2.
pub fn process_exit_fatal_handler() -> FatalHandler {
    Arc::new(|msg: &str, err: &Error| {
        tracing::error!(target: zenon_common::logs::targets::PROTOCOL, reason = %err, "{msg}");
        std::process::exit(2);
    })
}
