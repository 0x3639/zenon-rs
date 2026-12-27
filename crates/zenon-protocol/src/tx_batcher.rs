//! How account-blocks are passed on (go-zenon-v1 `internal/protocol/tx_batcher.go`).
//!
//! With `DynamicPlasmaSpork` they go out in batches: a burst of a few thousand blocks, each in a
//! message of its own, would overflow the queue of a peer that pauses for a moment, and an
//! overflow costs the connection. Before the spork every block is a message of its own, because
//! go-zenon drops whatever follows a refused block in the same message.

use std::borrow::Borrow;
use std::collections::hash_map::RandomState;
use std::collections::{HashSet, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use tokio::sync::Notify;
use tokio::time::Duration;
use zenon_common::logs::targets;
use zenon_common::rlp;
use zenon_common::sync::{lock_rank, Mutex};
use zenon_common::types::Hash;
use zenon_common::{zdebug, zerror};
use zenon_nom::{encode_account_blocks, AccountBlock};

use crate::error::ProtocolError;
use crate::handler::ProtocolManager;
use crate::peer_broadcast::{BroadcastMsg, EnqueueResult};
use crate::protocol::{PROTOCOL_MAX_MSG_SIZE, TX_MSG};

/// How long the first block of a batch waits for others (`DefaultTxBroadcastFlushWindow`).
pub const TX_FLUSH_WINDOW: Duration = Duration::from_millis(25);

/// Blocks that end the wait, and the most in one message (`TxBroadcastMaxBatchBlocks`).
pub const TX_BATCH_MAX_BLOCKS: usize = 64;

/// Bytes that end the wait, and the most in a message of several blocks
/// (`TxBroadcastMaxBatchBytes`).
pub const TX_BATCH_MAX_BYTES: usize = 512 * 1024;

/// The most blocks that wait. Whoever hands in more sends the oldest ones at once
/// (`TxBroadcastMaxPendingBlocks`).
pub const TX_MAX_PENDING_BLOCKS: usize = 16_384;

/// Size of a block without its data, as the sizes of waiting blocks are estimated
/// (`estimatedEmptyBlockRLPBytes`).
const ESTIMATED_EMPTY_BLOCK_BYTES: usize = 400;

/// The longest header of an RLP list.
pub(crate) const MAX_LIST_HEADER_BYTES: usize = 9;

/// What `block` counts for in a batch, before it is encoded (`estimateBlockWireBytes`).
pub(crate) fn estimated_wire_bytes(block: &AccountBlock) -> usize {
    ESTIMATED_EMPTY_BLOCK_BYTES + block.data.len()
}

/// An account-block as it goes out. It is encoded once, however many peers get it.
#[derive(Clone)]
pub(crate) struct EncodedTx {
    pub(crate) hash: Hash,
    /// A `TxMsg` with this block alone.
    message: Arc<[u8]>,
    /// Where the block begins in `message`.
    start: usize,
    pub(crate) estimated_bytes: usize,
}

impl EncodedTx {
    /// `None` for a block that no message can carry.
    pub(crate) fn new(block: &AccountBlock) -> Option<Self> {
        let message = match encode_account_blocks(std::slice::from_ref(block)) {
            Ok(message) => message,
            Err(err) => {
                zerror!(
                    target: targets::PROTOCOL,
                    account_block_header = ?block.header(),
                    reason = %err,
                    "failed to encode account-block for propagation"
                );
                return None;
            }
        };
        let body_len = rlp::decode_list_payload(&mut &message[..]).ok()?.len();
        if body_len + MAX_LIST_HEADER_BYTES > PROTOCOL_MAX_MSG_SIZE {
            return None;
        }
        Some(Self {
            hash: block.hash,
            start: message.len() - body_len,
            message: message.into(),
            estimated_bytes: estimated_wire_bytes(block),
        })
    }

    fn body(&self) -> &[u8] {
        &self.message[self.start..]
    }
}

/// The blocks that wait for the next batch, oldest first.
#[derive(Default)]
struct Pending {
    txs: VecDeque<EncodedTx>,
    hashes: HashSet<Hash, RandomState>,
    estimated_bytes: usize,
    /// Callers that found no room and send in place of [`ProtocolManager::tx_batch_loop`]. While
    /// there is one, nobody may put a block in without waiting for it: the order would be lost.
    overflowing: usize,
}

impl Pending {
    /// Takes blocks from the front of `txs` until `limit` are waiting. Skips those that wait
    /// already.
    fn fill(&mut self, txs: &mut VecDeque<EncodedTx>, limit: usize) {
        while let Some(tx) = txs.front() {
            let is_new = !self.hashes.contains(&tx.hash);
            if is_new && self.txs.len() >= limit {
                return;
            }
            let Some(tx) = txs.pop_front().filter(|_| is_new) else {
                continue;
            };
            self.hashes.insert(tx.hash);
            self.estimated_bytes += tx.estimated_bytes;
            self.txs.push_back(tx);
        }
    }

    fn is_full_batch(&self) -> bool {
        self.txs.len() >= TX_BATCH_MAX_BLOCKS || self.estimated_bytes >= TX_BATCH_MAX_BYTES
    }

    /// The oldest blocks, as many as go into one message.
    fn take_batch(&mut self) -> Vec<EncodedTx> {
        let mut bytes = 0;
        let mut batch = Vec::new();
        while batch.len() < TX_BATCH_MAX_BLOCKS {
            let Some(next) = self.txs.front().map(|tx| tx.estimated_bytes) else {
                break;
            };
            if !batch.is_empty() && bytes + next > TX_BATCH_MAX_BYTES {
                break;
            }
            bytes += next;
            batch.extend(self.txs.pop_front());
        }
        for tx in &batch {
            self.hashes.remove(&tx.hash);
        }
        self.estimated_bytes -= bytes;
        batch
    }
}

/// The batches of account-blocks to all peers (`txBroadcaster`).
///
/// `order` is held from the moment blocks leave `pending` until they are in the queues of the
/// peers, so that they get there in the order they came: a peer refuses a block whose predecessor
/// it does not have. `pending` is a leaf lock and never held while something is sent.
pub(crate) struct TxBatches {
    order: Mutex<()>,
    pending: Mutex<Pending>,
    wake: Notify,
    /// Whether [`ProtocolManager::tx_batch_loop`] is there to send what waits.
    running: AtomicBool,
    max_pending: usize,
    window: Duration,
}

impl TxBatches {
    pub(crate) fn new(window: Duration, max_pending: usize) -> Self {
        Self {
            order: Mutex::with_rank((), lock_rank::L3),
            pending: Mutex::with_rank(Pending::default(), lock_rank::L6),
            wake: Notify::new(),
            running: AtomicBool::new(false),
            // Who finds no room for a single block would wait for it for ever.
            max_pending: max_pending.max(1),
            window,
        }
    }

    pub(crate) fn set_running(&self, running: bool) {
        self.running.store(running, Ordering::SeqCst);
    }

    #[cfg(test)]
    pub(crate) fn waiting(&self) -> usize {
        self.pending.lock().txs.len()
    }

    #[cfg(test)]
    pub(crate) fn overflowing(&self) -> usize {
        self.pending.lock().overflowing
    }

    #[cfg(test)]
    pub(crate) fn is_running(&self) -> bool {
        self.running.load(Ordering::SeqCst)
    }

    /// Drops what waits.
    pub(crate) fn clear(&self) {
        let mut pending = self.pending.lock();
        *pending = Pending {
            overflowing: pending.overflowing,
            ..Pending::default()
        };
    }
}

/// A caller that found no room, for as long as it sends itself.
struct Overflowing<'b>(&'b TxBatches);

impl Drop for Overflowing<'_> {
    fn drop(&mut self) {
        self.0.pending.lock().overflowing -= 1;
        self.0.wake.notify_one();
    }
}

/// [`ProtocolManager::tx_batch_loop`], until it ends.
struct Running<'b>(&'b TxBatches);

impl Drop for Running<'_> {
    fn drop(&mut self) {
        self.0.set_running(false);
    }
}

impl ProtocolManager {
    /// Sends `blocks` to every peer that does not know them (`BroadcastTxs`). The writes happen
    /// later: a peer whose queue is full is disconnected instead of waited for.
    pub fn broadcast_transactions<'b>(&self, blocks: impl IntoIterator<Item = &'b AccountBlock>) {
        if self.peers.is_empty() {
            return;
        }
        let mut seen: HashSet<Hash, RandomState> = HashSet::default();
        let txs: VecDeque<EncodedTx> = blocks
            .into_iter()
            .filter(|block| seen.insert(block.hash))
            .filter_map(EncodedTx::new)
            .collect();
        if txs.is_empty() {
            return;
        }
        let running = self.tx_batches.running.load(Ordering::SeqCst);
        match (self.chainman.dynamic_plasma_active(), running) {
            (true, true) => self.batch_transactions(txs),
            (true, false) => self.send_batch(&Vec::from(txs)),
            (false, true) => {
                let _order = self.tx_batches.order.lock();
                // Left over from before a rollback behind the spork.
                loop {
                    let batch = self.tx_batches.pending.lock().take_batch();
                    if batch.is_empty() {
                        break;
                    }
                    self.send_one_by_one(&batch);
                }
                self.send_one_by_one(&Vec::from(txs));
            }
            (false, false) => self.send_one_by_one(&Vec::from(txs)),
        }
    }

    /// Sends a block a client of this node has just handed in, also to peers that had it before:
    /// it may have left their pools since (`broadcastLocalTxs`).
    pub fn broadcast_account_block(&self, block: &AccountBlock) {
        for peer in self.peers.all() {
            peer.forget_transaction(&block.hash);
        }
        self.broadcast_transactions([block]);
    }

    /// Lets `txs` wait for the next batch. If there is no room for all of them, sends the oldest
    /// ones first (`enqueueTxBatch`).
    fn batch_transactions(&self, mut txs: VecDeque<EncodedTx>) {
        let batches = &self.tx_batches;
        let _overflowing = {
            let mut pending = batches.pending.lock();
            if pending.overflowing == 0 && pending.txs.len() + txs.len() <= batches.max_pending {
                pending.fill(&mut txs, batches.max_pending);
                drop(pending);
                batches.wake.notify_one();
                return;
            }
            pending.overflowing += 1;
            Overflowing(batches)
        };
        let _order = batches.order.lock();
        while !txs.is_empty() {
            let batch = {
                let mut pending = batches.pending.lock();
                pending.fill(&mut txs, batches.max_pending);
                if txs.is_empty() {
                    break;
                }
                pending.take_batch()
            };
            self.send_in_order(&batch);
        }
    }

    fn send_in_order(&self, batch: &[EncodedTx]) {
        if self.chainman.dynamic_plasma_active() {
            self.send_batch(batch);
        } else {
            self.send_one_by_one(batch);
        }
    }

    pub(crate) fn send_next_batch(&self) {
        let _order = self.tx_batches.order.lock();
        let batch = self.tx_batches.pending.lock().take_batch();
        // A caller that found no room may have sent everything meanwhile.
        if !batch.is_empty() {
            self.send_in_order(&batch);
        }
    }

    /// Sends what waits once a batch is full or the window has passed (`runTxBroadcaster`).
    pub(crate) async fn tx_batch_loop(self: Arc<Self>) {
        let batches = &self.tx_batches;
        let _running = Running(batches);
        let state = || {
            let pending = batches.pending.lock();
            (pending.txs.is_empty(), pending.is_full_batch())
        };
        // What still waits when the node stops is not sent any more.
        while !self.quit_sync.is_cancelled() {
            let (is_empty, is_full) = state();
            if is_empty {
                tokio::select! {
                    biased;
                    () = self.quit_sync.cancelled() => return,
                    () = batches.wake.notified() => continue,
                }
            }
            if !is_full {
                let window = tokio::time::sleep(batches.window);
                tokio::pin!(window);
                while !state().1 {
                    tokio::select! {
                        biased;
                        () = self.quit_sync.cancelled() => return,
                        () = &mut window => break,
                        () = batches.wake.notified() => {}
                    }
                }
            }
            let pm = Arc::clone(&self);
            // It reads the chain and encodes messages.
            let sent = tokio::task::spawn_blocking(move || pm.send_next_batch()).await;
            if let Err(join_err) = sent {
                if join_err.is_panic() {
                    (self.fatal)(
                        "protocol broadcast task panicked",
                        &ProtocolError::msg(format!("send_next_batch panicked: {join_err}")),
                    );
                    return;
                }
            }
        }
    }

    /// Sends every block as a message of its own (`broadcastTxsSingleFrames`).
    ///
    /// A peer that has no room left gets none of the blocks behind either. That costs it the
    /// connection only if it was sent a single block: the blocks of a large message somebody else
    /// sent to this node do not fit any queue.
    fn send_one_by_one(&self, txs: &[EncodedTx]) {
        for peer in self.peers.all() {
            for tx in txs {
                if peer.knows_tx(&tx.hash) {
                    continue;
                }
                let message = BroadcastMsg::new(TX_MSG, Arc::clone(&tx.message));
                match peer.queue_transactions(&[tx.hash], message) {
                    EnqueueResult::Enqueued => continue,
                    EnqueueResult::QueueFull if txs.len() == 1 => peer.request_disconnect(),
                    EnqueueResult::QueueFull | EnqueueResult::QueueClosed => {}
                }
                zdebug!(target: targets::PROTOCOL, peer_id = %peer.id, "no room for account-blocks");
                break;
            }
        }
    }

    /// Sends every peer the blocks it does not know in as few messages as possible
    /// (`broadcastTxsNow`). A peer that has no room left is disconnected.
    fn send_batch(&self, txs: &[EncodedTx]) {
        for peer in self.peers.all() {
            let unknown: Vec<&EncodedTx> =
                txs.iter().filter(|tx| !peer.knows_tx(&tx.hash)).collect();
            for (hashes, message) in split_messages(&unknown) {
                match peer.queue_transactions(&hashes, BroadcastMsg::new(TX_MSG, message)) {
                    EnqueueResult::Enqueued => continue,
                    EnqueueResult::QueueFull => peer.request_disconnect(),
                    EnqueueResult::QueueClosed => {}
                }
                zdebug!(target: targets::PROTOCOL, peer_id = %peer.id, "no room for account-blocks");
                break;
            }
        }
    }
}

/// Puts `txs` into messages of at most [`TX_BATCH_MAX_BLOCKS`] blocks and
/// [`TX_BATCH_MAX_BYTES`], in order. A larger block gets one of its own.
fn split_messages<'t>(
    txs: &'t [&'t EncodedTx],
) -> impl Iterator<Item = (Vec<Hash>, Arc<[u8]>)> + 't {
    let mut rest = txs;
    std::iter::from_fn(move || {
        let mut bytes = MAX_LIST_HEADER_BYTES;
        let count = rest
            .iter()
            .take(TX_BATCH_MAX_BLOCKS)
            .take_while(|tx| {
                let is_first = bytes == MAX_LIST_HEADER_BYTES;
                bytes += tx.body().len();
                is_first || bytes <= TX_BATCH_MAX_BYTES
            })
            .count();
        let (txs, later) = rest.split_at(count);
        rest = later;
        (!txs.is_empty()).then(|| join(txs))
    })
}

/// A message with `txs`, and their hashes.
pub(crate) fn join<T: Borrow<EncodedTx>>(txs: &[T]) -> (Vec<Hash>, Arc<[u8]>) {
    let hashes = txs.iter().map(|tx| tx.borrow().hash).collect();
    if let [tx] = txs {
        return (hashes, Arc::clone(&tx.borrow().message));
    }
    let body_len = txs.iter().map(|tx| tx.borrow().body().len()).sum();
    let mut message = Vec::with_capacity(MAX_LIST_HEADER_BYTES + body_len);
    rlp::encode_list_header(body_len, &mut message);
    for tx in txs {
        message.extend_from_slice(tx.borrow().body());
    }
    (hashes, message.into())
}
