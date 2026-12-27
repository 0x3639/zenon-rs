//! Non-blocking server-wide HTTP request admission limiter.
//!
//! 1:1 port of Go `rpc/server/admission.go`.

use std::sync::Arc;

use tokio::sync::{OwnedSemaphorePermit, Semaphore};

use crate::rpc::server::handler::MAX_CONCURRENT_CALLS_PER_CONN;

/// Default number of JSON-RPC requests a `Server` serves over HTTP concurrently.
/// Four times `MAX_CONCURRENT_CALLS_PER_CONN` (`4 * 64 = 256`).
pub const DEFAULT_MAX_CONCURRENT_HTTP_REQUESTS: usize = 4 * MAX_CONCURRENT_CALLS_PER_CONN;

/// RAII admission slot permit; releases the slot on drop.
#[derive(Debug)]
pub struct AdmissionPermit {
    _permit: OwnedSemaphorePermit,
}

/// Non-blocking semaphore bounding concurrent HTTP JSON-RPC requests.
#[derive(Debug, Clone)]
pub struct AdmissionLimiter {
    semaphore: Arc<Semaphore>,
    limit: usize,
}

impl AdmissionLimiter {
    pub fn new(limit: usize) -> Self {
        let effective = limit.clamp(1, Semaphore::MAX_PERMITS);
        Self {
            semaphore: Arc::new(Semaphore::new(effective)),
            limit: effective,
        }
    }

    /// Takes a slot immediately if one is free, returning `None` when saturated.
    pub fn try_acquire(&self) -> Option<AdmissionPermit> {
        self.semaphore
            .clone()
            .try_acquire_owned()
            .ok()
            .map(|permit| AdmissionPermit { _permit: permit })
    }

    /// Reports the configured maximum number of concurrent slots.
    pub fn limit(&self) -> usize {
        self.limit
    }

    /// Reports how many slots are currently held.
    pub fn in_flight(&self) -> usize {
        self.limit
            .saturating_sub(self.semaphore.available_permits())
    }
}
