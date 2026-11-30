//! Per-peer bounded broadcast queue and writer task (`protocol/peer_broadcast.go`).
//!
//! Broadcasts are queued without blocking and written by one task per peer in
//! queue order, so the broadcaster (the pillar worker or the fetcher) never
//! waits on a peer's transport (issue #262). Only broadcasts go through the
//! queue; request replies, requests and the initial transaction sync are
//! written directly by the tasks that make them.

use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::Arc;

use bytes::Bytes;
use parking_lot::Mutex;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;
use tokio_util::task::TaskTracker;
use zenon_common::logs::targets;
use zenon_p2p::{DiscReason, Msg, MsgReadWriter};

use crate::peer::Peer;

/// Bound on the broadcasts waiting for one peer's writer (`maxQueuedBroadcasts`).
pub const MAX_QUEUED_BROADCASTS: usize = 1024;

/// Bound on the encoded bytes of the broadcasts queued for one peer, counting
/// the one being written (`maxQueuedBroadcastBytes`).
pub const MAX_QUEUED_BROADCAST_BYTES: i64 = 16 << 20;

/// One encoded broadcast waiting in a peer's queue (`broadcastMsg`). The
/// payload is encoded once and shared, read-only, by every peer it is queued
/// for.
#[derive(Debug, Clone)]
pub struct BroadcastMsg {
    pub code: u64,
    pub payload: Bytes,
}

impl BroadcastMsg {
    /// `newBroadcastMsg`: `payload` is the already RLP-encoded message body.
    pub fn new(code: u64, payload: impl Into<Bytes>) -> Self {
        Self {
            code,
            payload: payload.into(),
        }
    }

    /// A `p2p::Msg` for one write of the broadcast; the shared payload is
    /// never consumed.
    pub fn msg(&self) -> Msg {
        Msg::with_declared_size(self.code, self.payload.len() as u32, self.payload.clone())
    }
}

/// What happened to a broadcast handed to a peer (`enqueueResult`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EnqueueResult {
    /// In the queue; the writer sends it after everything queued before it.
    Enqueued,
    /// The queue was full, by count or by bytes; not queued.
    QueueFull,
    /// The writer has stopped (or never started... and was stopped); not queued.
    QueueClosed,
}

struct QueueState {
    stopped: bool,
    started: bool,
    rx: Option<mpsc::Receiver<BroadcastMsg>>,
}

/// The broadcasts waiting to be written to one peer and the state of the task
/// that writes them (`broadcastQueue`).
///
/// `state` (Go `mu`) serializes enqueue with stop and is held only for
/// non-blocking work. `tasks` tracks both the writer task and any overflow
/// disconnect task so every concurrent [`Peer::stop_broadcast`] caller awaits
/// full teardown (matching Go's `<-q.done; q.wg.Wait()`).
pub struct BroadcastQueue {
    tx: mpsc::Sender<BroadcastMsg>,
    size: usize,
    /// Encoded size of what is queued or being written.
    bytes: AtomicI64,
    max_bytes: i64,
    term: CancellationToken,
    tasks: TaskTracker,
    state: Mutex<QueueState>,
    /// Set once the peer is being disconnected for an overflow; the writer
    /// then discards what is queued.
    disconnecting: AtomicBool,
}

impl BroadcastQueue {
    /// `newBroadcastQueue`: an empty queue, writer not started, holding at most
    /// `size` broadcasts and `max_bytes` of their encoded payloads.
    pub fn new(size: usize, max_bytes: i64) -> Self {
        let (tx, rx) = mpsc::channel(size.max(1));
        Self {
            tx,
            size,
            bytes: AtomicI64::new(0),
            max_bytes,
            term: CancellationToken::new(),
            tasks: TaskTracker::new(),
            state: Mutex::new(QueueState {
                stopped: false,
                started: false,
                rx: Some(rx),
            }),
            disconnecting: AtomicBool::new(false),
        }
    }

    /// Queues `m` for the writer without blocking (`enqueue`).
    ///
    /// Holds the state lock, which `stop` takes to mark the queue stopped, so a
    /// broadcast is either queued before the writer is told to stop, or refused.
    pub fn enqueue(&self, m: BroadcastMsg) -> EnqueueResult {
        let state = self.state.lock();
        if state.stopped {
            return EnqueueResult::QueueClosed;
        }
        if self.size == 0 {
            return EnqueueResult::QueueFull;
        }
        let n = m.payload.len() as i64;
        let cur = self.bytes.load(Ordering::SeqCst);
        if cur > 0 && cur + n > self.max_bytes {
            return EnqueueResult::QueueFull;
        }
        // Counted before the send, since the writer may dequeue and release
        // m's bytes as soon as it is in the channel.
        self.bytes.fetch_add(n, Ordering::SeqCst);
        match self.tx.try_send(m) {
            Ok(()) => EnqueueResult::Enqueued,
            Err(_) => {
                self.bytes.fetch_add(-n, Ordering::SeqCst);
                EnqueueResult::QueueFull
            }
        }
    }

    /// Number of broadcasts waiting in the channel.
    pub fn len(&self) -> usize {
        self.tx.max_capacity() - self.tx.capacity()
    }

    /// Reports whether no broadcast is waiting.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Encoded bytes queued or being written.
    pub fn queued_bytes(&self) -> i64 {
        self.bytes.load(Ordering::SeqCst)
    }

    /// Whether the peer is being disconnected for an overflow.
    pub fn is_disconnecting(&self) -> bool {
        self.disconnecting.load(Ordering::SeqCst)
    }
}

impl Peer {
    /// Disconnects the peer, once, after a broadcast that must not be lost (an
    /// account block) found its queue full (`requestDisconnect`).
    ///
    /// Runs on its own task (joined by [`Peer::stop_broadcast`]) so the
    /// broadcaster never waits on the transport.
    pub fn request_disconnect(&self) {
        let Some(q) = self.broadcasts.as_ref() else {
            return;
        };
        let state = q.state.lock();
        if state.stopped || q.disconnecting.load(Ordering::SeqCst) {
            return;
        }
        q.disconnecting.store(true, Ordering::SeqCst);
        tracing::info!(target: targets::PROTOCOL, peer_id = %self.id, queued = q.len(), "disconnecting peer whose broadcast queue overflowed");
        let p2p = Arc::clone(&self.p2p);
        q.tasks.spawn_blocking(move || {
            p2p.disconnect(DiscReason::USELESS_PEER);
        });
    }

    /// Starts the task that writes the peer's queued broadcasts. The caller
    /// must call [`Peer::stop_broadcast`], which joins it (`startBroadcast`).
    pub fn start_broadcast(&self) {
        let Some(q) = self.broadcasts.as_ref() else {
            return;
        };
        let mut state = q.state.lock();
        if state.started || state.stopped {
            return;
        }
        let Some(rx) = state.rx.take() else {
            return;
        };
        state.started = true;
        let q2 = Arc::clone(q);
        let rw = Arc::clone(&self.rw);
        let id = self.id.clone();
        q.tasks.spawn(broadcast_loop(q2, rx, rw, id));
    }

    /// Synchronously marks the broadcast queue stopped, cancels its writer
    /// loop, and closes its task tracker without awaiting teardown. Used by
    /// drop guards on panic or task cancellation so the writer exits promptly.
    pub fn cancel_broadcast_sync(&self) {
        let Some(q) = self.broadcasts.as_ref() else {
            return;
        };
        let mut state = q.state.lock();
        if !state.stopped {
            state.stopped = true;
            q.term.cancel();
            q.tasks.close();
        }
    }

    /// Stops the writer and waits for it, and for an overflow disconnect in
    /// progress, to return. Broadcasts still queued are dropped and later ones
    /// refused. Idempotent and safe for concurrent callers (`stopBroadcast`).
    pub async fn stop_broadcast(&self) {
        let Some(q) = self.broadcasts.as_ref() else {
            return;
        };
        self.cancel_broadcast_sync();
        q.tasks.wait().await;
    }

    /// Reports whether the peer's broadcast task tracker is closed and empty
    /// (i.e. the writer task and any overflow-disconnect task have exited).
    #[cfg(test)]
    pub(crate) fn broadcast_tasks_finished(&self) -> bool {
        self.broadcasts
            .as_ref()
            .is_none_or(|q| q.tasks.is_closed() && q.tasks.is_empty())
    }
}

/// Writes queued broadcasts in order until stopped (`broadcastLoop`). Once
/// the peer is being disconnected for an overflow it discards what is queued.
async fn broadcast_loop(
    q: Arc<BroadcastQueue>,
    mut rx: mpsc::Receiver<BroadcastMsg>,
    rw: Arc<dyn MsgReadWriter>,
    id: String,
) {
    loop {
        // Prefer stopping over writing what is queued.
        if q.term.is_cancelled() {
            return;
        }
        let m = tokio::select! {
            biased;
            _ = q.term.cancelled() => return,
            m = rx.recv() => match m {
                Some(m) => m,
                None => return,
            },
        };
        if !q.disconnecting.load(Ordering::SeqCst) {
            if let Err(err) = rw.write_msg(m.msg()).await {
                tracing::debug!(target: targets::PROTOCOL, peer_id = %id, code = m.code, reason = %err, "failed to write broadcast");
            }
        }
        // Released once written, so the budget covers the write too.
        q.bytes
            .fetch_add(-(m.payload.len() as i64), Ordering::SeqCst);
    }
}
