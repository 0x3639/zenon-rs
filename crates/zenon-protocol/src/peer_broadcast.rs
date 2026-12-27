//! Per-peer bounded broadcast queue and writer task (`protocol/peer_broadcast.go`).
//!
//! Broadcasts are queued without blocking and written by one task per peer in
//! queue order, so the broadcaster (the pillar worker or the fetcher) never
//! waits on a peer's transport (issue #262).

use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::Arc;

use tokio::sync::mpsc;
use zenon_common::cancel::CancellationToken;
use zenon_common::logs::targets;
use zenon_common::sync::{lock_rank, Mutex};
use zenon_common::{zdebug, zinfo};
use zenon_p2p::{DiscReason, Msg, MsgReadWriter};

use crate::clock::LocalTaskTracker;
use crate::peer::Peer;

/// Bound on the broadcasts waiting for one peer's writer (`maxQueuedBroadcasts`).
pub const MAX_QUEUED_BROADCASTS: usize = 1024;

/// Bound on the encoded bytes of the broadcasts waiting for one peer's writer
/// (`BroadcastQueueMaxBytes`).
pub const MAX_QUEUED_BROADCAST_BYTES: i64 = 16 << 20;

/// One encoded broadcast waiting in a peer's queue (`broadcastMsg`). The
/// payload is encoded once and shared, read-only (`Arc<[u8]>`), by every peer it is queued for.
#[derive(Debug, Clone)]
pub struct BroadcastMsg {
    pub code: u64,
    pub payload: Arc<[u8]>,
}

impl BroadcastMsg {
    /// `newBroadcastMsg`: `payload` is the already RLP-encoded message body.
    pub fn new(code: u64, payload: impl Into<Arc<[u8]>>) -> Self {
        Self {
            code,
            payload: payload.into(),
        }
    }

    /// A `p2p::Msg` for one write of the broadcast; the shared payload is never consumed.
    pub fn msg(&self) -> Msg {
        Msg::with_declared_size(self.code, self.payload.len() as u32, self.payload.to_vec())
    }
}

/// What happened to a broadcast handed to a peer (`enqueueResult`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EnqueueResult {
    Enqueued,
    QueueFull,
    QueueClosed,
}

struct QueueState {
    stopped: bool,
    started: bool,
    rx: Option<mpsc::Receiver<BroadcastMsg>>,
}

/// The broadcasts waiting to be written to one peer and the state of the task
/// that writes them (`broadcastQueue`).
pub struct BroadcastQueue {
    tx: mpsc::Sender<BroadcastMsg>,
    size: usize,
    bytes: AtomicI64,
    max_bytes: i64,
    term: CancellationToken,
    tasks: LocalTaskTracker,
    state: Mutex<QueueState>,
    disconnecting: AtomicBool,
}

impl BroadcastQueue {
    pub fn new(size: usize, max_bytes: i64) -> Self {
        let (tx, rx) = mpsc::channel(size.max(1));
        Self {
            tx,
            size,
            bytes: AtomicI64::new(0),
            max_bytes,
            term: CancellationToken::new(),
            tasks: LocalTaskTracker::new(),
            state: Mutex::with_rank(
                QueueState {
                    stopped: false,
                    started: false,
                    rx: Some(rx),
                },
                lock_rank::L5,
            ),
            disconnecting: AtomicBool::new(false),
        }
    }

    pub fn enqueue(&self, m: BroadcastMsg) -> EnqueueResult {
        self.enqueue_below(m, self.size, self.max_bytes)
    }

    /// Queues `m` if the queue has less than `size` messages, and not more than `max_bytes` with
    /// it (`enqueueWithLimitsLocked`).
    fn enqueue_below(&self, m: BroadcastMsg, size: usize, max_bytes: i64) -> EnqueueResult {
        let state = self.state.lock();
        if state.stopped {
            return EnqueueResult::QueueClosed;
        }
        if self.len() >= size.min(self.size) {
            return EnqueueResult::QueueFull;
        }
        let n = m.payload.len() as i64;
        if self.bytes.load(Ordering::SeqCst) + n > max_bytes.min(self.max_bytes) {
            return EnqueueResult::QueueFull;
        }
        self.bytes.fetch_add(n, Ordering::SeqCst);
        match self.tx.try_send(m) {
            Ok(()) => EnqueueResult::Enqueued,
            Err(_) => {
                self.bytes.fetch_add(-n, Ordering::SeqCst);
                EnqueueResult::QueueFull
            }
        }
    }

    /// Queues `m` if the queue is less than half full (`EnqueueTxBestEffort`).
    pub(crate) fn enqueue_if_idle(&self, m: BroadcastMsg) -> EnqueueResult {
        self.enqueue_below(m, MAX_QUEUED_BROADCASTS / 2, MAX_QUEUED_BROADCAST_BYTES / 2)
    }

    pub fn len(&self) -> usize {
        self.tx.max_capacity() - self.tx.capacity()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn queued_bytes(&self) -> i64 {
        self.bytes.load(Ordering::SeqCst)
    }

    pub fn is_disconnecting(&self) -> bool {
        self.disconnecting.load(Ordering::SeqCst)
    }
}

impl Peer {
    pub fn request_disconnect(&self) {
        let Some(q) = self.broadcasts.as_ref() else {
            return;
        };
        let state = q.state.lock();
        if state.stopped || q.disconnecting.load(Ordering::SeqCst) {
            return;
        }
        q.disconnecting.store(true, Ordering::SeqCst);
        zinfo!(
            target: targets::PROTOCOL,
            peer_id = %self.id,
            queued = q.len(),
            "disconnecting peer whose broadcast queue overflowed"
        );
        let p2p = Arc::clone(&self.p2p);
        q.tasks.spawn_blocking(move || {
            p2p.disconnect(DiscReason::USELESS_PEER);
        });
    }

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

    pub async fn stop_broadcast(&self) {
        let Some(q) = self.broadcasts.as_ref() else {
            return;
        };
        self.cancel_broadcast_sync();
        q.tasks.wait().await;
    }

    #[cfg(test)]
    pub(crate) fn broadcast_tasks_finished(&self) -> bool {
        self.broadcasts
            .as_ref()
            .is_none_or(|q| q.tasks.is_closed() && q.tasks.is_empty())
    }
}

async fn broadcast_loop(
    q: Arc<BroadcastQueue>,
    mut rx: mpsc::Receiver<BroadcastMsg>,
    rw: Arc<dyn MsgReadWriter>,
    id: String,
) {
    loop {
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
        q.bytes.fetch_sub(m.payload.len() as i64, Ordering::SeqCst);
        if !q.disconnecting.load(Ordering::SeqCst) {
            if let Err(err) = rw.write_msg(m.msg()).await {
                zdebug!(
                    target: targets::PROTOCOL,
                    peer_id = %id,
                    code = m.code,
                    reason = %err,
                    "failed to write broadcast"
                );
            }
        }
    }
}
