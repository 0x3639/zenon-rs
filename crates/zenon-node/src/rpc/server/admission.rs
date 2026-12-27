//! How many requests are worked on at once: HTTP requests over the limit are refused
//! (go-zenon-v1 `internal/rpc/server.go`), calls on a connection wait a moment first
//! (`internal/rpc/ws.go`).

use std::sync::Arc;
use std::time::Duration;

use tokio::sync::{OwnedSemaphorePermit, Semaphore};

use crate::rpc::server::handler::MAX_CONCURRENT_CALLS_PER_CONN;

/// Default number of JSON-RPC requests a `Server` serves over HTTP concurrently.
/// Four times `MAX_CONCURRENT_CALLS_PER_CONN` (`4 * 64 = 256`).
pub const DEFAULT_MAX_CONCURRENT_HTTP_REQUESTS: usize = 4 * MAX_CONCURRENT_CALLS_PER_CONN;
/// Default number of calls that all WebSocket connections of a `Server` run at once
/// (`DefaultMaxConcurrentWSRequests`).
pub const DEFAULT_MAX_CONCURRENT_WS_REQUESTS: usize = 4 * MAX_CONCURRENT_CALLS_PER_CONN;
/// How many replies a connection may have that its client has not taken yet
/// (`wsOutboundQueueCap`).
const MAX_PENDING_REPLIES: usize = 256;
/// How long a call waits for a slot, of its connection and of the server together
/// (`wsCallBackpressureTimeout`).
const CALL_ADMISSION_TIMEOUT: Duration = Duration::from_millis(500);

/// How many threads calls run on at once.
pub const MAX_CALL_THREADS: usize = 128;
/// How many threads publishes run on at once: more than may wait for a reorg, so that one more
/// is still refused at once.
pub const MAX_PUBLISH_THREADS: usize = 96;

/// The threads that the RPC servers of a node use between them.
///
/// Calls run on Tokio's blocking pool, as do the producer, the importer, gossip and storage. That
/// has 512 threads by default, and whatever comes when all are taken waits. So RPC takes less than
/// half of them, however many calls come in. Publishes have threads of their own: they may wait for
/// the end of a reorg, and must not keep the reads waiting meanwhile, nor wait behind them.
#[derive(Clone, Debug)]
pub struct CallThreads {
    pub(crate) calls: AdmissionLimiter,
    pub(crate) publishes: AdmissionLimiter,
}

impl CallThreads {
    /// Waits until no call runs on them.
    pub async fn idle(&self) {
        drop((
            self.calls.acquire_all().await,
            self.publishes.acquire_all().await,
        ));
    }
}

impl Default for CallThreads {
    fn default() -> Self {
        Self {
            calls: AdmissionLimiter::new(MAX_CALL_THREADS),
            publishes: AdmissionLimiter::new(MAX_PUBLISH_THREADS),
        }
    }
}

/// RAII admission slot permit; releases the slot on drop.
#[derive(Debug)]
pub struct AdmissionPermit {
    _permit: OwnedSemaphorePermit,
}

/// Bounds what is worked on at once.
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

    /// Takes a slot as soon as one is free, in the order of asking.
    pub async fn acquire(&self) -> AdmissionPermit {
        let permit = Arc::clone(&self.semaphore).acquire_owned().await;
        AdmissionPermit {
            _permit: permit.expect("the semaphore is never closed"),
        }
    }

    /// Takes all slots, once those before have given theirs back.
    async fn acquire_all(&self) -> AdmissionPermit {
        let all = u32::try_from(self.limit).unwrap_or(u32::MAX);
        let permit = Arc::clone(&self.semaphore).acquire_many_owned(all).await;
        AdmissionPermit {
            _permit: permit.expect("the semaphore is never closed"),
        }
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

/// What the calls of one payload hold while they run: a slot of the connection and one of the
/// server.
#[derive(Debug)]
pub(crate) struct CallSlots {
    _conn: AdmissionPermit,
    _server: AdmissionPermit,
}

/// Admits the payloads of one connection.
#[derive(Debug)]
pub(crate) struct ConnAdmission {
    replies: AdmissionLimiter,
    calls: AdmissionLimiter,
    server: AdmissionLimiter,
}

impl ConnAdmission {
    /// `server` bounds the calls of all connections together.
    pub fn new(server: AdmissionLimiter) -> Self {
        Self {
            replies: AdmissionLimiter::new(MAX_PENDING_REPLIES),
            calls: AdmissionLimiter::new(MAX_CONCURRENT_CALLS_PER_CONN),
            server,
        }
    }

    /// Waits for room for one more reply. To be done first: a client that takes none waits here,
    /// where it holds nothing that others need.
    pub async fn reply(&self) -> AdmissionPermit {
        self.replies.acquire().await
    }

    /// Waits for the slots of a call. `None` if they are not free in time.
    pub async fn call(&self) -> Option<CallSlots> {
        let slots = async {
            CallSlots {
                _conn: self.calls.acquire().await,
                _server: self.server.acquire().await,
            }
        };
        tokio::time::timeout(CALL_ADMISSION_TIMEOUT, slots)
            .await
            .ok()
    }

    #[cfg(test)]
    pub fn calls_in_flight(&self) -> usize {
        self.calls.in_flight()
    }
}

#[cfg(test)]
mod tests {
    use tokio::time::{sleep, Instant};

    use super::*;

    #[tokio::test(start_paused = true)]
    async fn a_call_waits_half_a_second_for_both_of_its_slots() {
        let ms = Duration::from_millis;
        let server = AdmissionLimiter::new(1);
        let conn = ConnAdmission::new(server.clone());
        let mut own: Vec<_> = (1..MAX_CONCURRENT_CALLS_PER_CONN)
            .map(|_| conn.calls.try_acquire().unwrap())
            .collect();
        let running = conn.call().await.expect("both are free");
        assert_eq!((conn.calls_in_flight(), server.in_flight()), (64, 1));

        // The first comes after 300 ms, the second not within the 200 ms that are left.
        let start = Instant::now();
        let slot = own.pop().unwrap();
        tokio::spawn(async move {
            sleep(ms(300)).await;
            drop(slot);
        });
        assert!(conn.call().await.is_none());
        assert_eq!(start.elapsed(), ms(500));
        assert_eq!((conn.calls_in_flight(), server.in_flight()), (63, 1));

        // Another connection waits for the server only.
        let other = ConnAdmission::new(server.clone());
        tokio::spawn(async move {
            sleep(ms(499)).await;
            drop(running);
        });
        let slots = other.call().await.expect("free in time");
        assert_eq!(start.elapsed(), ms(999));
        assert_eq!((other.calls_in_flight(), server.in_flight()), (1, 1));
        drop(slots);
        assert_eq!((other.calls_in_flight(), server.in_flight()), (0, 0));
    }

    #[test]
    fn a_server_runs_256_calls_by_default() {
        let server = crate::rpc::server::Server::new();
        assert_eq!(server.max_concurrent_ws_requests(), 256);
        server.set_max_concurrent_ws_requests(3);
        assert_eq!(server.max_concurrent_ws_requests(), 3);
        server.set_max_concurrent_ws_requests(0);
        assert_eq!(server.max_concurrent_ws_requests(), 256);
    }
}
