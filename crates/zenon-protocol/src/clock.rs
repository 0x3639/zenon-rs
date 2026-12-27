//! Per-instance monotonic clocks and the fatal-error hook.
//!
//! Go swaps package-level `now func() time.Time` variables in tests; here every
//! component that reads time takes a [`NowFn`] so parallel tests stay
//! isolated. Values are `tokio::time::Instant`, so `tokio::time::pause()` /
//! `advance()` drive them deterministically too.

use std::sync::Arc;

use tokio::time::{Duration, Instant};
use zenon_common::logs::targets;
use zenon_common::sync::{lock_rank, Mutex};
use zenon_common::zcrit;

use crate::error::ProtocolError;

/// A monotonic time source.
pub type NowFn = Arc<dyn Fn() -> Instant + Send + Sync>;

/// The default clock: `tokio::time::Instant::now()`.
pub fn tokio_now() -> NowFn {
    Arc::new(Instant::now)
}

/// A manually stepped clock for tests (`steppedClock` / `readinessClock`).
#[derive(Debug)]
pub struct SteppedClock {
    t: Mutex<Instant>,
}

impl SteppedClock {
    /// A clock frozen at the current instant.
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            t: Mutex::with_rank(Instant::now(), lock_rank::L7),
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
/// uncertain after a failed momentum insertion, a branch restore failed, a
/// cache rollback failed, or a momentum needs a spork that this node does not
/// know (go-zenon-v1 `OnFatalError`).
///
/// The node installs a handler that records the failure and stops it.
pub type FatalHandler = Arc<dyn Fn(&str, &ProtocolError) + Send + Sync>;

/// A fatal handler that logs the failure and exits with status 2.
pub fn process_exit_fatal_handler() -> FatalHandler {
    Arc::new(|msg: &str, err: &ProtocolError| {
        // Waits until it is written, with everything before it.
        zcrit!(target: targets::PROTOCOL, fatal = msg, reason = %err, "fatal protocol error");
        std::process::exit(2);
    })
}

struct TrackerInner {
    closed: bool,
    active: usize,
}

/// Lightweight Tokio task tracker replacing `tokio_util::task::TaskTracker` (zero `tokio-util`).
///
/// Tracks spawned async and blocking tasks with a panic-safe RAII decrement guard so `wait().await`
/// always observes full completion after `close()`.
#[derive(Clone)]
pub(crate) struct LocalTaskTracker {
    inner: Arc<Mutex<TrackerInner>>,
    done: Arc<tokio::sync::Notify>,
}

struct TaskGuard {
    inner: Arc<Mutex<TrackerInner>>,
    done: Arc<tokio::sync::Notify>,
}

impl Drop for TaskGuard {
    fn drop(&mut self) {
        let notify = {
            let mut g = self.inner.lock();
            g.active = g.active.saturating_sub(1);
            g.closed && g.active == 0
        };
        if notify {
            self.done.notify_waiters();
        }
    }
}

impl LocalTaskTracker {
    pub(crate) fn new() -> Self {
        Self {
            inner: Arc::new(Mutex::with_rank(
                TrackerInner {
                    closed: false,
                    active: 0,
                },
                lock_rank::L7,
            )),
            done: Arc::new(tokio::sync::Notify::new()),
        }
    }

    fn arm_guard(&self) -> TaskGuard {
        self.inner.lock().active += 1;
        TaskGuard {
            inner: Arc::clone(&self.inner),
            done: Arc::clone(&self.done),
        }
    }

    pub(crate) fn spawn<F>(&self, fut: F) -> tokio::task::JoinHandle<F::Output>
    where
        F: std::future::Future + Send + 'static,
        F::Output: Send + 'static,
    {
        let guard = self.arm_guard();
        tokio::spawn(async move {
            let _guard = guard;
            fut.await
        })
    }

    pub(crate) fn spawn_blocking<F, R>(&self, f: F) -> tokio::task::JoinHandle<R>
    where
        F: FnOnce() -> R + Send + 'static,
        R: Send + 'static,
    {
        let guard = self.arm_guard();
        tokio::task::spawn_blocking(move || {
            let _guard = guard;
            f()
        })
    }

    pub(crate) fn close(&self) {
        let notify = {
            let mut g = self.inner.lock();
            g.closed = true;
            g.active == 0
        };
        if notify {
            self.done.notify_waiters();
        }
    }

    pub(crate) async fn wait(&self) {
        loop {
            let notified = self.done.notified();
            {
                let g = self.inner.lock();
                if g.closed && g.active == 0 {
                    return;
                }
            }
            notified.await;
        }
    }

    #[cfg(test)]
    pub(crate) fn is_closed(&self) -> bool {
        self.inner.lock().closed
    }

    #[cfg(test)]
    pub(crate) fn is_empty(&self) -> bool {
        self.inner.lock().active == 0
    }
}

#[cfg(test)]
mod tests {
    use std::process::Command;

    use zenon_chain::ChainError;

    use super::*;

    /// In a process of its own, which ends, and which has not set up a log.
    #[test]
    fn the_end_of_the_process_is_explained() {
        const CHILD: &str = "ZENON_TEST_FATAL_HANDLER";
        if std::env::var_os(CHILD).is_some() {
            let err = ProtocolError::from(ChainError::Halted("before".into()));
            process_exit_fatal_handler()("gone", &err);
        }
        let mut child = Command::new(std::env::current_exe().unwrap());
        child.args([
            "--exact",
            "clock::tests::the_end_of_the_process_is_explained",
        ]);
        let out = child.env(CHILD, "1").output().unwrap();
        let stderr = String::from_utf8(out.stderr).unwrap();
        assert_eq!(out.status.code(), Some(2), "{stderr}");
        let line = " level=crit msg=\"fatal protocol error\" fatal=gone reason=";
        assert!(stderr.contains(line), "{stderr}");
    }
}
