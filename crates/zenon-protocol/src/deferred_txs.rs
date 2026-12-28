//! Account-blocks that come while the chain is busy (go-zenon-v1 `deferTxs` and
//! `runDeferredTxAdmissions`, `manager.go`).
//!
//! The reader of a peer waits for no reorg and no import: the next message may be the answer the
//! sync needs. What it can't admit at once goes to a second task of the peer, which may wait, and
//! so do the messages behind it, because their blocks may follow the ones that wait. How much
//! waits is limited, for one peer and for all of them; what is over the limit is dropped, and no
//! peer is blamed for that.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use tokio::sync::Notify;
use zenon_common::cancel::CancellationToken;
use zenon_common::logs::targets;
use zenon_common::sync::{lock_rank, Mutex};
use zenon_common::zdebug;
use zenon_nom::AccountBlock;

use crate::error::ProtocolError;
use crate::handler::ProtocolManager;
use crate::interfaces::GossipAdmission;
use crate::peer::Peer;

/// How many messages of a peer wait for the end of a reorg (`MaxDeferredTxBatchesPerPeer`).
pub const MAX_DEFERRED_TX_BATCHES: usize = 4;

/// The same behind an import, which go-zenon-v1 does not wait for. A peer passes blocks on every
/// 25 ms at most, so this is what it sends in a second.
pub const MAX_TX_BATCHES_BEHIND_AN_IMPORT: usize = 40;

/// The size of all messages that wait, of all peers together (`MaxDeferredTxBytes`).
pub const MAX_DEFERRED_TX_BYTES: usize = 32 << 20;

/// What a waiting message takes of the limits. Given back when it is dropped.
struct Charge {
    bytes: usize,
    of_all: Arc<AtomicUsize>,
    of_peer: Arc<AtomicUsize>,
}

impl Drop for Charge {
    fn drop(&mut self) {
        self.of_all.fetch_sub(self.bytes, Ordering::AcqRel);
        self.of_peer.fetch_sub(1, Ordering::AcqRel);
    }
}

struct Batch {
    blocks: Vec<AccountBlock>,
    charge: Charge,
}

/// The account-blocks of one peer that wait, in the order they came.
pub(crate) struct DeferredTxs {
    batches: Mutex<VecDeque<Batch>>,
    added: Notify,
    /// The batches in the queue and the one being admitted.
    pending: Arc<AtomicUsize>,
}

impl DeferredTxs {
    pub(crate) fn new() -> Self {
        Self {
            batches: Mutex::with_rank(VecDeque::new(), lock_rank::L6),
            added: Notify::new(),
            pending: Arc::default(),
        }
    }

    fn is_empty(&self) -> bool {
        self.pending.load(Ordering::Acquire) == 0
    }

    /// Queues the rest of a message of `bytes`, or says why there is no room for it.
    fn add(
        &self,
        blocks: Vec<AccountBlock>,
        bytes: usize,
        of_all: &Arc<AtomicUsize>,
        max_batches: usize,
    ) -> Result<(), &'static str> {
        let before = of_all.fetch_add(bytes, Ordering::AcqRel);
        self.pending.fetch_add(1, Ordering::AcqRel);
        let charge = Charge {
            bytes,
            of_all: Arc::clone(of_all),
            of_peer: Arc::clone(&self.pending),
        };
        if before + bytes > MAX_DEFERRED_TX_BYTES {
            return Err("global deferred TxMsg byte budget exhausted");
        }
        let mut batches = self.batches.lock();
        if batches.len() >= max_batches {
            return Err("per-peer deferred TxMsg queue full");
        }
        batches.push_back(Batch { blocks, charge });
        drop(batches);
        self.added.notify_one();
        Ok(())
    }

    /// For one task only.
    async fn next(&self) -> Batch {
        loop {
            let next = self.batches.lock().pop_front();
            match next {
                Some(batch) => return batch,
                None => self.added.notified().await,
            }
        }
    }

    pub(crate) fn clear(&self) {
        // Outside the lock, which the blocks don't need to be freed.
        let _dropped = std::mem::take(&mut *self.batches.lock());
    }
}

/// Ends the work it was given to when it is dropped, however that comes about.
pub(crate) struct CancelOnDrop(pub(crate) CancellationToken);

impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        self.0.cancel();
    }
}

impl ProtocolManager {
    /// Admits the blocks of a `TxMsg` of `bytes` and passes them on, now or later, and in any case
    /// without waiting for the chain (`handleTxMsg`).
    pub(crate) async fn take_txs(
        self: &Arc<Self>,
        p: &Arc<Peer>,
        txs: Vec<AccountBlock>,
        bytes: usize,
    ) {
        let rest = if p.deferred_txs.is_empty() {
            self.admit_txs(p, txs, false, &self.quit_sync).await
        } else {
            txs
        };
        if rest.is_empty() {
            return;
        }
        let max_batches = if self.txpool.reorg_running() {
            MAX_DEFERRED_TX_BATCHES
        } else {
            MAX_TX_BATCHES_BEHIND_AN_IMPORT
        };
        let count = rest.len();
        let added = p
            .deferred_txs
            .add(rest, bytes.max(1), &self.deferred_tx_bytes, max_batches);
        if let Err(reason) = added {
            zdebug!(
                target: targets::PROTOCOL,
                peer_id = %p.id,
                txs = count,
                reason = %reason,
                "dropping gossiped txs that had to wait for the chain"
            );
        }
    }

    /// Admits what the reader of `p` put off, one message after the other, until `session` ends
    /// (`runDeferredTxAdmissions`).
    pub(crate) async fn admit_deferred_txs(
        self: Arc<Self>,
        p: Arc<Peer>,
        session: CancellationToken,
    ) {
        loop {
            let batch = tokio::select! {
                biased;
                () = session.cancelled() => return,
                batch = p.deferred_txs.next() => batch,
            };
            let Batch { blocks, charge } = batch;
            self.admit_txs(&p, blocks, true, &session).await;
            // Only now, so that no block overtakes these.
            drop(charge);
        }
    }

    /// Admits `txs` and passes them on, on a thread that may block. Ends with `p`, with `parent`
    /// and with the caller. Without `wait` it returns the blocks it did not get to because it
    /// would have had to wait.
    async fn admit_txs(
        self: &Arc<Self>,
        p: &Arc<Peer>,
        mut txs: Vec<AccountBlock>,
        wait: bool,
        parent: &CancellationToken,
    ) -> Vec<AccountBlock> {
        let gone = CancelOnDrop(parent.child_token());
        let mut admission = {
            let (pm, gone) = (Arc::clone(self), gone.0.clone());
            self.tx_tracker.spawn_blocking(move || {
                let GossipAdmission {
                    admitted, put_off, ..
                } = if wait {
                    pm.txpool.add_account_blocks(&txs, &gone)
                } else {
                    pm.txpool.try_account_blocks(&txs, &gone)
                };
                pm.broadcast_transactions(admitted.iter().map(|&i| &txs[i]));
                put_off.map_or_else(Vec::new, |first| txs.split_off(first))
            })
        };
        let rest = tokio::select! {
            rest = &mut admission => rest,
            () = p.until_closed() => {
                gone.0.cancel();
                admission.await
            }
        };
        rest.unwrap_or_else(|join_err| {
            if join_err.is_panic() {
                (self.fatal)(
                    "protocol txpool import task panicked",
                    &ProtocolError::msg(format!("add_account_blocks panicked: {join_err}")),
                );
            }
            Vec::new()
        })
    }

    #[cfg(test)]
    pub(crate) fn deferred_tx_bytes(&self) -> usize {
        self.deferred_tx_bytes.load(Ordering::Acquire)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The limits of go-zenon-v1's `deferTxs`: they count messages of one peer and bytes of all.
    #[test]
    fn what_waits_is_limited_for_a_peer_and_for_all() {
        let bytes = Arc::default();
        let (first, second) = (DeferredTxs::new(), DeferredTxs::new());
        let add = |peer: &DeferredTxs, size| {
            peer.add(vec![AccountBlock::default()], size, &bytes, 2)
                .is_ok()
        };
        let in_use = || bytes.load(Ordering::Acquire);

        assert!(first.is_empty());
        assert!(add(&first, 1) && add(&first, 2));
        assert!(!add(&first, 4), "a third message of this peer");
        assert_eq!((in_use(), first.is_empty()), (3, false));

        assert!(!add(&second, MAX_DEFERRED_TX_BYTES - 2), "a byte too much");
        assert_eq!((in_use(), second.is_empty()), (3, true));
        assert!(add(&second, MAX_DEFERRED_TX_BYTES - 3));
        assert!(!add(&second, 1), "all is used up");

        first.clear();
        assert_eq!(in_use(), MAX_DEFERRED_TX_BYTES - 3);
        assert!(first.is_empty() && !second.is_empty());
        assert!(add(&first, 3));
        drop((first, second));
        assert_eq!(in_use(), 0);
    }
}
