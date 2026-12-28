//! Stage 3 — 8-Thread MVCC Snapshot State Prefetcher (`ARCHITECTURE_UPGRADE_PLAN.md` §6.1).
//!
//! Reads every account frontier, ZNN balance mirror, `from_block_hash`, and confirmation-height key
//! touched by an upcoming momentum batch from the latest lock-free [`AtomicView<FrontierView>`].
//! The view fills its `HotStateCache` with what it reads (C1: a stale view does not).

use std::collections::hash_map::RandomState;
use std::collections::HashSet;
use std::sync::mpsc::{self, SyncSender};
use std::sync::Arc;
use std::thread::{self, JoinHandle};

use zenon_chain::momentum::{
    get_account_mailbox_prefix, get_account_store_prefix, BLOCK_CONFIRMATION_HEIGHT_PREFIX,
};
use zenon_common::atomic_view::AtomicView;
use zenon_common::bytes::join_bytes;
use zenon_common::sync::{lock_rank, Mutex};
use zenon_common::types::{Address, Hash, ADDRESS_SIZE};
use zenon_nom::DetailedMomentum;
use zenon_store::{FrontierView, TableId};

/// Default Stage-3 MVCC snapshot prefetcher OS thread count (§6.1).
pub const DEFAULT_PREFETCH_THREADS: usize = 8;

const ZNN_BALANCE_PREFIX: u8 = 8;
const ACCOUNT_BLOCK_HEADER_PREFIX: u8 = 9;

/// Collects deduplicated `NomState` keys touched by `detailed` for Stage-3 prefetching.
pub fn collect_prefetch_keys(detailed: &DetailedMomentum) -> Vec<Vec<u8>> {
    let mut keys: Vec<Vec<u8>> = Vec::with_capacity(detailed.account_blocks.len() * 4);
    let mut seen_addrs: HashSet<Address, RandomState> = HashSet::with_hasher(RandomState::new());
    let mut seen_hashes: HashSet<Hash, RandomState> = HashSet::with_hasher(RandomState::new());

    for block in &detailed.account_blocks {
        if seen_addrs.insert(block.address) {
            // Account frontier key `[0x03] || addr || [0x00]`.
            let acct_prefix = get_account_store_prefix(block.address);
            keys.push(join_bytes(&[&acct_prefix, &[0u8]]));
            // ZNN balance mirror `[0x08] || addr`.
            let mut znn_key = Vec::with_capacity(1 + ADDRESS_SIZE);
            znn_key.push(ZNN_BALANCE_PREFIX);
            znn_key.extend_from_slice(block.address.bytes());
            keys.push(znn_key);
        }
        if !block.to_address.is_zero() && seen_addrs.insert(block.to_address) {
            let mbox_prefix = get_account_mailbox_prefix(block.to_address);
            keys.push(join_bytes(&[&mbox_prefix, &[0u8]]));
        }
        if !block.from_block_hash.is_zero() && seen_hashes.insert(block.from_block_hash) {
            // Account block header index `[0x09] || from_block_hash`.
            keys.push(join_bytes(&[
                &[ACCOUNT_BLOCK_HEADER_PREFIX],
                block.from_block_hash.bytes(),
            ]));
            // Confirmation height index `[0x05] || from_block_hash`.
            keys.push(join_bytes(&[
                BLOCK_CONFIRMATION_HEIGHT_PREFIX,
                block.from_block_hash.bytes(),
            ]));
        }
    }
    keys
}

/// Reads `keys` from `view`, which keeps in its hot cache what it reads there. Write-once keys are
/// read past that cache: for them this only brings their pages into memory.
pub fn prefetch(view: &FrontierView, keys: &[Vec<u8>]) {
    for key in keys {
        let _ = view.get(TableId::NomState, key);
    }
}

/// Dedicated `8`-thread Stage-3 MVCC snapshot prefetcher pool.
pub struct PrefetchPool {
    work_tx: Option<SyncSender<Vec<Vec<u8>>>>,
    workers: Vec<JoinHandle<()>>,
}

impl PrefetchPool {
    /// Spawns `num_threads` (default `8`) dedicated OS reader threads that read from lock-free
    /// `frontier_view` snapshots.
    pub fn spawn(
        num_threads: usize,
        frontier_view: Arc<AtomicView<FrontierView>>,
        queue_cap: usize,
    ) -> Self {
        let threads = num_threads.max(1);
        let (work_tx, work_rx) = mpsc::sync_channel::<Vec<Vec<u8>>>(queue_cap.max(threads * 2));
        let shared_rx = Arc::new(Mutex::with_rank(work_rx, lock_rank::L6));

        let mut workers = Vec::with_capacity(threads);
        for idx in 0..threads {
            let rx = Arc::clone(&shared_rx);
            let fv = Arc::clone(&frontier_view);
            let handle = thread::Builder::new()
                .name(format!("zenon-stage3-prefetch-{idx}"))
                .spawn(move || loop {
                    let keys = {
                        let guard = rx.lock();
                        guard.recv()
                    };
                    let Ok(keys) = keys else {
                        break;
                    };
                    prefetch(&fv.load(), &keys);
                })
                .expect("spawn Stage-3 prefetch worker thread");
            workers.push(handle);
        }

        Self {
            work_tx: Some(work_tx),
            workers,
        }
    }

    /// Non-blocking hint to warm keys touched by `detailed` (drops silently if the prefetch queue
    /// is full so Stage 3 never backpressures Stage 4!).
    pub fn hint_momentum(&self, detailed: &DetailedMomentum) {
        let keys = collect_prefetch_keys(detailed);
        if keys.is_empty() {
            return;
        }
        if let Some(ref tx) = self.work_tx {
            let _ = tx.try_send(keys);
        }
    }

    /// Cleanly shuts down and joins all Stage-3 OS worker threads.
    pub fn shutdown(mut self) {
        self.work_tx.take();
        for h in self.workers.drain(..) {
            let _ = h.join();
        }
    }
}

impl Drop for PrefetchPool {
    fn drop(&mut self) {
        self.work_tx.take();
        for h in self.workers.drain(..) {
            let _ = h.join();
        }
    }
}
