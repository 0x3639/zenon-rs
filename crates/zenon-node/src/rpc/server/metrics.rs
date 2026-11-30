//! Per-server atomic RPC metrics (no process-global mutable state in tests).
//!
//! Port of Go `rpc/server/metrics.go`.

use std::sync::atomic::{AtomicU64, Ordering};

/// Lightweight atomic counters tracking RPC server activity.
#[derive(Debug, Default)]
pub struct RpcMetrics {
    pub requests: AtomicU64,
    pub successes: AtomicU64,
    pub failures: AtomicU64,
    pub overloaded_http: AtomicU64,
}

impl RpcMetrics {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn inc_request(&self, success: bool) {
        self.requests.fetch_add(1, Ordering::Relaxed);
        if success {
            self.successes.fetch_add(1, Ordering::Relaxed);
        } else {
            self.failures.fetch_add(1, Ordering::Relaxed);
        }
    }

    pub fn inc_overloaded_http(&self) {
        self.overloaded_http.fetch_add(1, Ordering::Relaxed);
    }

    pub fn overloaded_http_count(&self) -> u64 {
        self.overloaded_http.load(Ordering::Relaxed)
    }
}
