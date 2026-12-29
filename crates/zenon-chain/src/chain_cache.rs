//! Coalesced derived chain cache coordinator (`chain/cache.go`).
//!
//! In v2, derived per-address fused QSR, chain plasma, and spork activation records live inside
//! `VersionedStore` (`TableId::ChainCache` with 1-byte `[0x01]` empty-value presence tag +
//! `TableId::ChainCacheRb` 100-height rollback ring) rather than a separate LSM database.
//!
//! Concurrency & Lock Hierarchy (`docs/ARCHITECTURE_UPGRADE_PLAN.md` §7.1):
//! - Read views (`get_frontier_cache_store`, `get_cache_store`) clone a lock-free
//!   `Arc<FrontierView>` from [`AtomicView<FrontierView>`] (zero mutexes on reads!).
//! - `last_plasma` is guarded by a strict **`L6`** leaf [`Mutex`] (`cap = 16,384` [`LruMap`]),
//!   which is NEVER held across storage reads, iterators, or `VersionedStore` (`L5`) calls.

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use zenon_common::atomic_view::AtomicView;
use zenon_common::logs::targets;
use zenon_common::lru::LruMap;
use zenon_common::math::U256;
use zenon_common::sync::{lock_rank, Mutex};
use zenon_common::types::{Address, HashHeight};
use zenon_common::{zdebug, zerror, zinfo};
use zenon_nom::DetailedMomentum;
use zenon_store::{
    FlatOverlay, FrontierView, MomentumCommitInput, Patch, PinnedStagedView, StagedBatchView,
    StateView, TableId, VersionedStore,
};

use crate::cache::account::{
    chain_plasma_key_prefix_arr, decode_cache_u256, prune_account_cache_with,
};
use crate::cache::extractor::CacheExtractor;
use crate::cache::keys::get_rollback_cache_size;
use crate::cache::store::{
    find_expired_keys_in_state_view, find_value_in_state_view, read_cache_frontier_identifier,
    CacheStore, CacheView,
};
use crate::error::ChainError;
use crate::interface::InsertGuard;
use crate::store::{CacheReader, CacheStoreAt};

/// Default bounded capacity of `ChainCache`'s in-RAM per-account chain-plasma LRU (`16,384`).
pub const LAST_PLASMA_CACHE_CAPACITY: usize = 16_384;

/// Number of recent momentum heights retained in `last_plasma`'s rollback undo ring (`512`,
/// strictly covering the `100`-height `TableId::ChainCacheRb` rollback window).
pub const LAST_PLASMA_UNDO_CAPACITY: usize = 512;

struct LastPlasmaUndo {
    height: u64,
    /// Previous value before `height` for each address whose chain plasma changed at `height`
    /// (`Some(old)` -> restore `old`; `None` -> evict so next lookup reads `TableId::ChainCache`).
    prev_entries: Vec<(Address, Option<U256>)>,
}

struct LastPlasmaState {
    synced: bool,
    frontier_height: u64,
    lru: LruMap<Address, U256>,
    undo: VecDeque<LastPlasmaUndo>,
    hits: u64,
    misses: u64,
}

impl LastPlasmaState {
    fn new(cap: usize) -> Self {
        Self {
            synced: false,
            frontier_height: 0,
            lru: LruMap::new(cap),
            undo: VecDeque::new(),
            hits: 0,
            misses: 0,
        }
    }

    fn clear_and_sync(&mut self, height: u64) {
        self.lru.clear();
        self.undo.clear();
        self.frontier_height = height;
        self.synced = true;
    }

    fn invalidate(&mut self) {
        self.lru.clear();
        self.undo.clear();
        self.frontier_height = 0;
        self.synced = false;
    }

    /// Synchronizes `last_plasma` to `base_height` before extracting `base_height + 1`.
    fn prepare_base_height(&mut self, base_height: u64) {
        if !self.synced {
            self.clear_and_sync(base_height);
        } else if base_height == self.frontier_height {
            // Fast path: already coherent with base_view!
        } else if base_height < self.frontier_height {
            self.unwind_to(base_height);
        } else {
            // External commits advanced past `frontier_height`; drop stale entries cleanly.
            self.clear_and_sync(base_height);
        }
    }

    /// Checks `lru` only when coherent with `expected_base_height`.
    fn lookup_at(&mut self, expected_base_height: u64, addr: Address) -> Option<U256> {
        if !self.synced || self.frontier_height != expected_base_height {
            self.misses = self.misses.saturating_add(1);
            return None;
        }
        if let Some(&val) = self.lru.get(&addr) {
            self.hits = self.hits.saturating_add(1);
            Some(val)
        } else {
            self.misses = self.misses.saturating_add(1);
            None
        }
    }

    /// Commits read-through misses and final plasma mutations for `height` into `lru` + `undo`.
    fn commit_height(
        &mut self,
        height: u64,
        base_reads: &HashMap<Address, U256>,
        mutations: &[(Address, U256)],
    ) {
        let expected_base = height.saturating_sub(1);
        if !self.synced || self.frontier_height != expected_base {
            // State was invalidated/rewound concurrently; do not record inconsistent undo data.
            self.invalidate();
            return;
        }

        // Capture prior cached state BEFORE updating LRU (using `base_reads` if the address
        // was just read from `TableId::ChainCache` on a miss, even under tight LRU capacity).
        let mut prev_entries = Vec::with_capacity(mutations.len());
        for &(addr, _) in mutations {
            let prev = base_reads
                .get(&addr)
                .copied()
                .or_else(|| self.lru.peek(&addr).copied());
            prev_entries.push((addr, prev));
        }

        // Seed read-through misses that did not mutate (so subsequent unchanged writes hit RAM).
        for (&addr, &base_val) in base_reads {
            if !self.lru.contains(&addr) {
                self.lru.put(addr, base_val);
            }
        }

        // Apply final mutated values at `height`.
        for &(addr, new_val) in mutations {
            self.lru.put(addr, new_val);
        }

        self.undo.push_back(LastPlasmaUndo {
            height,
            prev_entries,
        });
        while self.undo.len() > LAST_PLASMA_UNDO_CAPACITY {
            self.undo.pop_front();
        }
        self.frontier_height = height;
    }

    /// Unwinds `lru` to `target_height` via the bounded undo ring (clearing `lru` on deep rewind).
    fn unwind_to(&mut self, target_height: u64) {
        if !self.synced {
            self.clear_and_sync(target_height);
            return;
        }
        if target_height == self.frontier_height {
            return;
        }
        if target_height > self.frontier_height {
            self.clear_and_sync(target_height);
            return;
        }

        while let Some(back) = self.undo.back() {
            if back.height <= target_height {
                break;
            }
            if back.height != self.frontier_height {
                // Non-contiguous gap in undo history: clear safely.
                self.clear_and_sync(target_height);
                return;
            }
            let entry = self.undo.pop_back().expect("checked back");
            for &(addr, opt_prev) in entry.prev_entries.iter().rev() {
                match opt_prev {
                    Some(prev) => {
                        self.lru.put(addr, prev);
                    }
                    None => {
                        self.lru.pop(&addr);
                    }
                }
            }
            self.frontier_height = entry.height.saturating_sub(1);
        }

        if self.frontier_height != target_height {
            // Target height predates the retained undo window: clear safely.
            self.clear_and_sync(target_height);
        }
    }
}

enum ChainCacheViewSource {
    Frontier(Arc<AtomicView<FrontierView>>),
    Staged(Arc<AtomicView<PinnedStagedView>>),
}

/// Concrete coalesced chain-cache coordinator over [`VersionedStore`] (`TableId::ChainCache` +
/// `TableId::ChainCacheRb`), paired with a bounded `16,384`-entry `last_plasma` [`LruMap`].
pub struct ChainCache {
    view_source: ChainCacheViewSource,
    stopped: AtomicBool,
    /// Strict `L6` leaf lock guarding `last_plasma` LRU + rollback undo ring.
    last_plasma: Mutex<LastPlasmaState>,
}

impl ChainCache {
    /// Creates a new [`ChainCache`] reading committed [`FrontierView`] with default `16,384`-entry
    /// `last_plasma` capacity.
    #[must_use]
    pub fn new(frontier_view: Arc<AtomicView<FrontierView>>) -> Arc<Self> {
        Self::with_capacity(frontier_view, LAST_PLASMA_CACHE_CAPACITY)
    }

    /// Creates a new [`ChainCache`] over `frontier_view` with an explicit `last_plasma` LRU capacity.
    #[must_use]
    pub fn with_capacity(
        frontier_view: Arc<AtomicView<FrontierView>>,
        last_plasma_cap: usize,
    ) -> Arc<Self> {
        Arc::new(Self {
            view_source: ChainCacheViewSource::Frontier(frontier_view),
            stopped: AtomicBool::new(false),
            last_plasma: Mutex::with_rank(LastPlasmaState::new(last_plasma_cap), lock_rank::L6),
        })
    }

    /// Creates a new [`ChainCache`] reading lock-free [`PinnedStagedView`] snapshots (observing
    /// Stage-4 staged-but-unflushed momentums immediately without per-momentum `drain()`).
    #[must_use]
    pub fn from_staged(staged_view: Arc<AtomicView<PinnedStagedView>>) -> Arc<Self> {
        Self::from_staged_with_capacity(staged_view, LAST_PLASMA_CACHE_CAPACITY)
    }

    /// Creates a new [`ChainCache`] over `staged_view` with an explicit `last_plasma` LRU capacity.
    #[must_use]
    pub fn from_staged_with_capacity(
        staged_view: Arc<AtomicView<PinnedStagedView>>,
        last_plasma_cap: usize,
    ) -> Arc<Self> {
        Arc::new(Self {
            view_source: ChainCacheViewSource::Staged(staged_view),
            stopped: AtomicBool::new(false),
            last_plasma: Mutex::with_rank(LastPlasmaState::new(last_plasma_cap), lock_rank::L6),
        })
    }

    /// Returns `true` if [`Self::stop`] was called or the underlying [`VersionedStore`] is closed.
    #[inline]
    #[must_use]
    pub fn is_stopped(&self) -> bool {
        self.stopped.load(Ordering::Acquire)
            || match &self.view_source {
                ChainCacheViewSource::Frontier(fv) => fv.load().is_closed(),
                ChainCacheViewSource::Staged(sv) => sv.load().is_closed(),
            }
    }

    /// Marks this coordinator stopped idempotently and drops cached `last_plasma` entries.
    pub fn stop(&self) {
        self.stopped.store(true, Ordering::Release);
        self.last_plasma.lock().invalidate();
    }

    /// Clears `last_plasma` and its rollback undo ring so subsequent extractions re-seed from
    /// `TableId::ChainCache`.
    pub fn invalidate_last_plasma(&self) {
        self.last_plasma.lock().invalidate();
    }

    /// Unwinds `last_plasma` to `target_height` after a canonical `pop()` / `pop_to()` or Stage-4b
    /// discard.
    pub fn on_rollback(&self, target_height: u64) {
        self.last_plasma.lock().unwind_to(target_height);
    }

    /// Returns `(current_entries, hits, misses)` for `last_plasma` telemetry & tests.
    #[must_use]
    pub fn last_plasma_stats(&self) -> (usize, u64, u64) {
        let guard = self.last_plasma.lock();
        (guard.lru.len(), guard.hits, guard.misses)
    }

    /// Returns a lock-free read view anchored at the current cache frontier, propagating
    /// non-stopped storage/decode errors cleanly.
    pub fn try_get_frontier_cache_store(&self) -> Result<Option<CacheStore>, ChainError> {
        if self.stopped.load(Ordering::Acquire) {
            return Ok(None);
        }
        match &self.view_source {
            ChainCacheViewSource::Frontier(fv) => {
                let view = fv.load();
                let frontier = match read_cache_frontier_identifier(StateView::Frontier(&view)) {
                    Ok(f) => f,
                    Err(e) if e.is_cache_stopped() => return Ok(None),
                    Err(e) => return Err(e),
                };
                Ok(Some(CacheStore::from_frontier_unchecked(frontier, view)))
            }
            ChainCacheViewSource::Staged(sv) => {
                let view = sv.load();
                let frontier = match read_cache_frontier_identifier(StateView::Pinned(&view)) {
                    Ok(f) => f,
                    Err(e) if e.is_cache_stopped() => return Ok(None),
                    Err(e) => return Err(e),
                };
                Ok(Some(CacheStore::from_pinned_unchecked(frontier, view)))
            }
        }
    }

    /// Returns a lock-free read view anchored at `identifier` (or `Ok(None)` if above cache
    /// frontier or stopped), propagating non-stopped storage/decode errors cleanly.
    pub fn try_get_cache_store(
        &self,
        identifier: HashHeight,
    ) -> Result<Option<CacheStore>, ChainError> {
        if self.stopped.load(Ordering::Acquire) {
            return Ok(None);
        }
        match &self.view_source {
            ChainCacheViewSource::Frontier(fv) => {
                CacheStore::try_open_frontier(identifier, fv.load())
            }
            ChainCacheViewSource::Staged(sv) => CacheStore::try_open_pinned(identifier, sv.load()),
        }
    }

    /// Returns a lock-free [`CacheReader`] anchored at the committed cache frontier, or `None`
    /// if stopped or unreadable (`chainCache.GetFrontierCacheStore`).
    #[must_use]
    pub fn get_frontier_cache_store(&self) -> Option<Arc<dyn CacheReader>> {
        match self.try_get_frontier_cache_store() {
            Ok(Some(cs)) => Some(Arc::new(cs)),
            Ok(None) => None,
            Err(err) => {
                zerror!(
                    target: targets::CHAIN,
                    submodule = "chain-cache",
                    err = %err,
                    "failed to open frontier cache store"
                );
                None
            }
        }
    }

    /// Returns a lock-free [`CacheReader`] anchored at `identifier`, or `None` if above the
    /// committed cache frontier, stopped, or unreadable (`chainCache.GetCacheStore`).
    #[must_use]
    pub fn get_cache_store(&self, identifier: HashHeight) -> Option<Arc<dyn CacheReader>> {
        match self.try_get_cache_store(identifier) {
            Ok(Some(cs)) => Some(Arc::new(cs)),
            Ok(None) => None,
            Err(err) => {
                zerror!(
                    target: targets::CHAIN,
                    submodule = "chain-cache",
                    identifier = ?identifier,
                    err = %err,
                    "failed to open cache store"
                );
                None
            }
        }
    }

    /// Opens a borrowed [`CacheView`] over a Stage-4 [`StagedBatchView`] observing uncommitted
    /// `B_staging -> B_frozen -> FrontierView`.
    pub fn get_staged_cache_store<'a>(
        &self,
        identifier: HashHeight,
        view: &'a StagedBatchView<'a>,
    ) -> Result<Option<CacheView<'a>>, ChainError> {
        if self.stopped.load(Ordering::Acquire) {
            return Ok(None);
        }
        CacheView::try_open(identifier, StateView::Staged(view))
    }

    /// Returns a [`CacheStoreAt`] lookup closure bound to this [`ChainCache`] for
    /// `AcknowledgementRequirement` / `AccountPool::set_cache_at`.
    #[must_use]
    pub fn cache_store_at(self: &Arc<Self>) -> CacheStoreAt {
        let this = Arc::clone(self);
        Arc::new(move |id| this.get_cache_store(id))
    }

    /// Verifies that `TableId::ChainCache[[0x00]]` is aligned with `NomState`'s durable frontier
    /// and synchronizes `last_plasma`'s frontier.
    pub fn verify_aligned(&self) -> Result<(), ChainError> {
        if self.stopped.load(Ordering::Acquire) {
            return Err(ChainError::cache_stopped());
        }
        let (nom_frontier, cache_frontier) = match &self.view_source {
            ChainCacheViewSource::Frontier(fv) => {
                let view = fv.load();
                (
                    view.frontier(),
                    read_cache_frontier_identifier(StateView::Frontier(&view))?,
                )
            }
            ChainCacheViewSource::Staged(sv) => {
                let view = sv.load();
                (
                    view.frontier(),
                    read_cache_frontier_identifier(StateView::Pinned(&view))?,
                )
            }
        };

        if cache_frontier != nom_frontier {
            return Err(ChainError::Other(format!(
                "the chain cache is at {cache_frontier:?}, but the chain at {nom_frontier:?}"
            )));
        }
        self.last_plasma
            .lock()
            .clear_and_sync(cache_frontier.height);
        Ok(())
    }

    /// Extracts and prunes the sorted `TableId::ChainCache` [`Patch`] for `detailed` + `nom_patch`
    /// against `base_view` (`StateView::Staged` or `StateView::Frontier`), using the bounded
    /// `16,384`-entry `last_plasma` LRU to avoid DB seeks on repeated chain-plasma writes.
    ///
    /// Returns the exact [`Patch`] to pass as `MomentumCommitInput.chain_cache_patch`.
    /// If the caller subsequently discards or fails to stage this momentum, call
    /// [`Self::on_rollback`] with `detailed.momentum.height - 1`.
    pub fn extract_momentum_patch(
        &self,
        detailed: &DetailedMomentum,
        nom_patch: &Patch,
        base_view: StateView<'_>,
    ) -> Result<Patch, ChainError> {
        if self.is_stopped() {
            return Err(ChainError::cache_stopped());
        }

        let height = detailed.momentum.height;
        let base_height = height.saturating_sub(1);

        // Brief L6 lock to align `last_plasma` with `base_height`, then drop BEFORE any DB I/O.
        {
            self.last_plasma.lock().prepare_base_height(base_height);
        }

        if detailed.account_blocks.is_empty() && nom_patch.is_empty() {
            self.last_plasma
                .lock()
                .commit_height(height, &HashMap::new(), &[]);
            return Ok(Patch::new());
        }

        // Local per-momentum read-through memo so multiple ops on the same address read `base_view`
        // at most once and ALWAYS observe height `base_height` (matching Go `extractor.go`).
        let mut base_reads: HashMap<Address, U256> = HashMap::new();
        let mut extractor = CacheExtractor::with_plasma_lookup(height, |addr| {
            if let Some(&v) = base_reads.get(&addr) {
                return Ok(v);
            }
            // Brief L6 lookup, dropped BEFORE any `base_view` call!
            if let Some(cached) = self.last_plasma.lock().lookup_at(base_height, addr) {
                return Ok(cached);
            }
            let prefix = chain_plasma_key_prefix_arr(addr);
            let raw = find_value_in_state_view(base_view, &prefix, base_height)?;
            let val = decode_cache_u256(&raw)?;
            base_reads.insert(addr, val);
            Ok(val)
        });
        extractor.extract_patch(nom_patch)?;
        let (extracted, plasma_changes) = extractor.into_parts();

        let mut overlay = FlatOverlay::new(StateView::Empty, TableId::ChainCache);
        overlay.apply_patch(&extracted);
        prune_account_cache_with(&detailed.account_blocks, &mut overlay, |prefix, valid_h| {
            find_expired_keys_in_state_view(base_view, prefix, valid_h)
        })?;
        let sorted_patch = overlay.into_sorted_patch();

        // Deduplicate final mutated plasma values per address (last-write-wins).
        let mut final_mutations: Vec<(Address, U256)> = Vec::with_capacity(plasma_changes.len());
        let mut seen_idx: HashMap<Address, usize> = HashMap::with_capacity(plasma_changes.len());
        for change in plasma_changes {
            if let Some(&idx) = seen_idx.get(&change.address) {
                final_mutations[idx].1 = change.new_value;
            } else {
                seen_idx.insert(change.address, final_mutations.len());
                final_mutations.push((change.address, change.new_value));
            }
        }

        // Commit LRU + undo record ONLY after extraction & pruning succeed!
        self.last_plasma
            .lock()
            .commit_height(height, &base_reads, &final_mutations);

        Ok(sorted_patch)
    }

    /// Coalesced batch commit helper: extracts `TableId::ChainCache` patches sequentially over
    /// `StateView::Staged(&store.staged_view())` and stages each momentum atomically into `store`
    /// (`NomState` + `ChainCache` + `ChainCacheRb` in ONE unified `VersionedStore` commit!).
    pub fn add_coalesced_batch(
        &self,
        _insert_guard: &InsertGuard<'_>,
        store: &mut VersionedStore,
        items: Vec<(DetailedMomentum, Vec<u8>, Patch)>,
    ) -> Result<(), ChainError> {
        if self.is_stopped() {
            return Err(ChainError::cache_stopped());
        }
        for (detailed, momentum_proto, nom_patch) in items {
            let id = detailed.momentum.identifier();
            zdebug!(
                target: targets::CHAIN,
                submodule = "chain-cache",
                identifier = ?id,
                "inserting new momentum to chain cache"
            );
            let cache_patch = {
                let staged = store.staged_view();
                self.extract_momentum_patch(&detailed, &nom_patch, StateView::Staged(&staged))?
            };
            let input = MomentumCommitInput {
                identifier: id,
                momentum_proto,
                nom_patch,
                chain_cache_patch: cache_patch,
                consensus_ops: Vec::new(),
                meta_ops: Vec::new(),
            };
            if let Err(err) = store.stage_momentum(input) {
                // Keep `last_plasma` strictly aligned with `store`'s staged frontier on error.
                self.on_rollback(store.staged_frontier().height);
                return Err(ChainError::Store(err));
            }
        }
        Ok(())
    }

    /// Rolls the unified store & `last_plasma` back to `identifier` within the `100`-height
    /// `TableId::ChainCacheRb` window (`chainCache.RollbackCacheTo`).
    pub fn rollback_to(
        &self,
        _insert_guard: &InsertGuard<'_>,
        store: &mut VersionedStore,
        identifier: HashHeight,
    ) -> Result<(), ChainError> {
        if self.is_stopped() {
            return Err(ChainError::cache_stopped());
        }
        zinfo!(
            target: targets::CHAIN,
            submodule = "chain-cache",
            to_identifier = ?identifier,
            "rollbacking cache"
        );
        check_cache_rollback_window(store.staged_frontier(), identifier)?;
        store.pop_to(identifier.height)?;
        self.on_rollback(identifier.height);
        Ok(())
    }
}

/// Go `chainCache.rollbackTo`'s pre-mutation checks: refuses a target above `frontier` or more
/// than `ROLLBACK_CACHE_SIZE` heights below it (the chain cache keeps the inverse patches of
/// only the last `ROLLBACK_CACHE_SIZE` momentums).
pub(crate) fn check_cache_rollback_window(
    frontier: HashHeight,
    identifier: HashHeight,
) -> Result<(), ChainError> {
    if identifier.height > frontier.height {
        return Err(ChainError::Other(format!(
            "can't rollback cache. Expected identifier height {identifier:?} is greater than frontier {frontier:?}"
        )));
    }
    if frontier.height - identifier.height > get_rollback_cache_size() as u64 {
        return Err(ChainError::Other(format!(
            "can't rollback cache. Target identifier {identifier:?} is outside the rollback cache"
        )));
    }
    Ok(())
}

/// Convenience constructor mirroring Go's `chain.NewChainCache`.
#[must_use]
pub fn new_chain_cache(frontier_view: Arc<AtomicView<FrontierView>>) -> Arc<ChainCache> {
    ChainCache::new(frontier_view)
}

#[cfg(test)]
mod tests {
    use std::fmt::Write as _;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};

    use zenon_abi::definition::FUSED_AMOUNT_KEY_PREFIX;
    use zenon_common::encoding::hex::encode_hex;
    use zenon_common::errors::expect_string;
    use zenon_common::logs::{with_logger, ChannelLogger, Level, LogSink, SaveLogs};
    use zenon_common::time::{Clock, MockClock};
    use zenon_common::types::{Hash, PLASMA_CONTRACT};
    use zenon_nom::{AccountBlock, Momentum};
    use zenon_store::{
        encode_cache_value, FlushPolicy, HeightLog, HeightLogConfig, HeightRecordRef, MemEngine,
        StateBackend, StoreConfig, WriteBatch, FRONTIER_IDENTIFIER_KEY,
    };
    use zenon_testkit::{check_prop_with, prop_assert_eq, PropConfig};

    use crate::account::{CHAIN_PLASMA_KEY, STORAGE_KEY_PREFIX};
    use crate::momentum::ACCOUNT_STORE_PREFIX;

    use super::*;

    struct TestDir(PathBuf);

    impl TestDir {
        fn new(tag: &str) -> Self {
            static COUNTER: AtomicU64 = AtomicU64::new(0);
            let n = COUNTER.fetch_add(1, Ordering::Relaxed);
            let dir = std::env::temp_dir().join(format!(
                "zenon_chain_cc_test_{tag}_{}_{n}",
                std::process::id()
            ));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }
    }

    impl Drop for TestDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn mock_identifier(height: u64) -> HashHeight {
        HashHeight::new(Hash::new(height.to_string().as_bytes()), height)
    }

    fn fused_nom_key(beneficiary: Address) -> Vec<u8> {
        let mut k = Vec::with_capacity(1 + 20 + 1 + 1 + 20);
        k.extend_from_slice(ACCOUNT_STORE_PREFIX);
        k.extend_from_slice(PLASMA_CONTRACT.as_bytes());
        k.extend_from_slice(STORAGE_KEY_PREFIX);
        k.extend_from_slice(&FUSED_AMOUNT_KEY_PREFIX);
        k.extend_from_slice(beneficiary.as_bytes());
        k
    }

    fn chain_plasma_nom_key(addr: Address) -> Vec<u8> {
        let mut k = Vec::with_capacity(1 + 20 + 1);
        k.extend_from_slice(ACCOUNT_STORE_PREFIX);
        k.extend_from_slice(addr.as_bytes());
        k.extend_from_slice(CHAIN_PLASMA_KEY);
        k
    }

    fn build_coalesced_items(
        total_heights: u64,
        beneficiary: Address,
    ) -> Vec<(DetailedMomentum, Vec<u8>, Patch)> {
        let fkey = fused_nom_key(beneficiary);
        let mut items = Vec::with_capacity(total_heights as usize);
        for h in 1..=total_heights {
            let hash = Hash::new(format!("momentum-{h}").as_bytes());
            let m = Momentum {
                height: h,
                hash,
                ..Default::default()
            };
            let proto = m.serialize().unwrap();
            let mut patch = Patch::new();
            let mut blocks = Vec::new();
            if h % 50 == 0 || h > total_heights.saturating_sub(5) {
                patch.put(&fkey, &U256::from_u64(h * 100).to_be_bytes_32());
                blocks.push(AccountBlock {
                    address: PLASMA_CONTRACT,
                    momentum_acknowledged: HashHeight::new(Hash::ZERO, h - 1),
                    ..Default::default()
                });
            }
            items.push((DetailedMomentum::new(m, blocks), proto, patch));
        }
        items
    }

    fn debug_chain_cache_table(view: &FrontierView) -> String {
        let mut out = String::new();
        for item in view.prefix_iter(TableId::ChainCache, &[]).unwrap() {
            let (k, v) = item.unwrap();
            let _ = writeln!(out, "{} - {}", encode_hex(&k), encode_hex(&v));
        }
        out
    }

    #[test]
    fn cache_closed_after_acquisition_suite() {
        let dir = TestDir::new("closed_after_acq");
        let mut store = VersionedStore::open_mem(&dir.0, StoreConfig::default()).unwrap();
        let c = new_chain_cache(store.shared_frontier_view());
        let guard = InsertGuard::standalone("test");

        // Stop underlying store -> views are revoked, all read/write operations fail closed!
        store.stop().unwrap();
        assert!(c.is_stopped());
        assert!(c.get_frontier_cache_store().is_none());
        assert!(c.get_cache_store(HashHeight::ZERO).is_none());
        assert!(c
            .rollback_to(&guard, &mut store, HashHeight::ZERO)
            .unwrap_err()
            .is_cache_stopped());
        assert!(c.verify_aligned().unwrap_err().is_cache_stopped());
        assert!(c
            .extract_momentum_patch(
                &DetailedMomentum::default(),
                &Patch::new(),
                StateView::Empty
            )
            .unwrap_err()
            .is_cache_stopped());
        assert!(c
            .add_coalesced_batch(&guard, &mut store, Vec::new())
            .unwrap_err()
            .is_cache_stopped());
    }

    #[test]
    fn cache_stopped_manager_and_single_acquisition_suite() {
        let dir = TestDir::new("stopped_mgr");
        let mut store = VersionedStore::open_mem(&dir.0, StoreConfig::default()).unwrap();
        let c = new_chain_cache(store.shared_frontier_view());
        let guard = InsertGuard::standalone("test");

        // Single valid acquisition before stop succeeds.
        let s = c.get_cache_store(HashHeight::ZERO).unwrap();
        assert_eq!(
            s.get_stake_beneficial_amount(Address::ZERO).unwrap(),
            U256::ZERO
        );

        // Explicit `stop()` is idempotent and disables further reads/writes.
        c.stop();
        c.stop();
        assert!(c.is_stopped());
        assert!(c.get_cache_store(HashHeight::ZERO).is_none());
        assert!(c.get_frontier_cache_store().is_none());
        assert!(c
            .rollback_to(&guard, &mut store, HashHeight::ZERO)
            .unwrap_err()
            .is_cache_stopped());
        assert!(c.verify_aligned().unwrap_err().is_cache_stopped());

        // Stopping underlying store revokes the previously-acquired `CacheStore` cleanly.
        store.stop().unwrap();
        let err = s.get_stake_beneficial_amount(Address::ZERO).unwrap_err();
        assert!(err.is_closed(), "expected closed error, got {err:?}");
    }

    #[test]
    fn chain_cache_coalesced_commit_historical_reads_and_rollback_suite() {
        let dir = TestDir::new("coalesced_250");
        let mut store = VersionedStore::open_mem(&dir.0, StoreConfig::default()).unwrap();
        let c = new_chain_cache(store.shared_frontier_view());
        let guard = InsertGuard::standalone("test");

        const TOTAL_HEIGHTS: u64 = 250;
        let beneficiary = Address::parse("z1qqjnwjjpnue8xmmpanz6csze6tcmtzzdtfsww7").unwrap();
        let items = build_coalesced_items(TOTAL_HEIGHTS, beneficiary);
        let id_100 = items[99].0.momentum.identifier();
        let id_247 = items[246].0.momentum.identifier();
        let id_250 = items[249].0.momentum.identifier();

        c.add_coalesced_batch(&guard, &mut store, items).unwrap();
        store.drain().unwrap();
        c.verify_aligned().unwrap();

        // Verify frontier and historical fused-amount values across 250 heights.
        let frontier = c.get_frontier_cache_store().unwrap();
        assert_eq!(frontier.identifier(), id_250);
        assert_eq!(
            frontier.get_stake_beneficial_amount(beneficiary).unwrap(),
            U256::from_u64(TOTAL_HEIGHTS * 100)
        );
        assert_eq!(
            c.get_cache_store(id_100)
                .unwrap()
                .get_stake_beneficial_amount(beneficiary)
                .unwrap(),
            U256::from_u64(100 * 100)
        );

        // Rollback 3 heights and verify restored frontier & historical value.
        c.rollback_to(&guard, &mut store, id_247).unwrap();
        assert_eq!(c.get_frontier_cache_store().unwrap().identifier(), id_247);
        assert_eq!(
            c.get_frontier_cache_store()
                .unwrap()
                .get_stake_beneficial_amount(beneficiary)
                .unwrap(),
            U256::from_u64(247 * 100)
        );

        // Rollback outside 100-height window fails closed before mutating anything.
        let err = c.rollback_to(&guard, &mut store, id_100).unwrap_err();
        assert!(err.to_string().contains("outside the rollback cache"));
        assert_eq!(c.get_frontier_cache_store().unwrap().identifier(), id_247);

        store.stop().unwrap();

        // Also verify exact Go hex parity across 10 adds + 5 pops (preserved from deleted db.rs).
        let dir2 = TestDir::new("pop_go_hex_parity");
        let mut store2 = VersionedStore::open_mem(&dir2.0, StoreConfig::default()).unwrap();
        for i in 1u8..=10 {
            let id = mock_identifier(u64::from(i));
            let m = Momentum {
                height: id.height,
                hash: id.hash,
                ..Default::default()
            };
            let mut cp = Patch::new();
            cp.put(&[i], &[i]);
            store2
                .stage_momentum(MomentumCommitInput {
                    identifier: id,
                    momentum_proto: m.serialize().unwrap(),
                    nom_patch: Patch::new(),
                    chain_cache_patch: cp,
                    consensus_ops: Vec::new(),
                    meta_ops: Vec::new(),
                })
                .unwrap();
        }
        store2.drain().unwrap();
        expect_string(
            &debug_chain_cache_table(&store2.frontier_view()),
            "
00 - 0a220a20dd121e36961a04627eacff629765dd3528471ed745c1e32222db4a8a5f3421c4100a
01 - 01
02 - 02
03 - 03
04 - 04
05 - 05
06 - 06
07 - 07
08 - 08
09 - 09
0a - 0a
",
        );
        store2.pop_to(5).unwrap();
        expect_string(
            &debug_chain_cache_table(&store2.frontier_view()),
            "
00 - 0a220a2086bc56fc56af4c3cde021282f6b727ee9f90dd636e0b0c712a85d416c75e652d1005
01 - 01
02 - 02
03 - 03
04 - 04
05 - 05
",
        );
        store2.stop().unwrap();
    }

    #[test]
    fn chain_cache_verify_aligned_and_update_logs_210_heights() {
        let beneficiary = Address::parse("z1qqjnwjjpnue8xmmpanz6csze6tcmtzzdtfsww7").unwrap();
        let guard = InsertGuard::standalone("test");

        let dir = TestDir::new("update_logs_210");
        let mut store = VersionedStore::open_mem(&dir.0, StoreConfig::default()).unwrap();
        let c = new_chain_cache(store.shared_frontier_view());
        let items = build_coalesced_items(210, beneficiary);
        let id_210 = items[209].0.momentum.identifier();

        let clock: Arc<dyn Clock> = Arc::new(MockClock::new(std::time::UNIX_EPOCH));
        let sink = Arc::new(SaveLogs::with_target(Arc::clone(&clock), targets::CHAIN));
        let logger = ChannelLogger::with_sink(
            Level::DEBUG,
            Arc::clone(&clock),
            Arc::clone(&sink) as Arc<dyn LogSink>,
        );
        with_logger(Arc::clone(&logger), || {
            c.add_coalesced_batch(&guard, &mut store, items).unwrap();
        });
        logger.flush();
        store.drain().unwrap();

        let logs = sink.contents();
        assert_eq!(logs.matches("level=debug").count(), 210, "{logs}");
        assert_eq!(logs.lines().count(), 210, "{logs}");
        assert_eq!(c.get_frontier_cache_store().unwrap().identifier(), id_210);
        c.verify_aligned().unwrap();

        // Rollback above frontier returns descriptive error.
        let err = c
            .rollback_to(&guard, &mut store, mock_identifier(211))
            .unwrap_err();
        assert!(err.to_string().contains("greater than frontier"));

        store.stop().unwrap();

        // Divergent cache frontier hash at equal height.
        let dir2 = TestDir::new("verify_aligned_mismatch");
        let engine = Arc::new(MemEngine::new());
        let mut wb = WriteBatch::new();
        wb.put(
            TableId::NomState,
            FRONTIER_IDENTIFIER_KEY.to_vec(),
            HashHeight::new(Hash::new(b"nom-h1"), 1).serialize(),
        );
        wb.put(
            TableId::ChainCache,
            FRONTIER_IDENTIFIER_KEY.to_vec(),
            encode_cache_value(&HashHeight::new(Hash::new(b"cache-h1-bad"), 1).serialize()),
        );
        engine.commit_batch(wb).unwrap();
        let hlog = Arc::new(HeightLog::open_with(&dir2.0, HeightLogConfig::default()).unwrap());
        let m1 = Momentum {
            height: 1,
            hash: Hash::new(b"nom-h1"),
            ..Default::default()
        };
        let m1_bytes = m1.serialize().unwrap();
        hlog.append_batch(&[HeightRecordRef {
            height: 1,
            momentum: &m1_bytes,
            patch: &[],
            rollback: &[],
        }])
        .unwrap();
        let mut bad_store = VersionedStore::from_parts_in_dir(
            engine as Arc<dyn StateBackend>,
            hlog,
            None,
            StoreConfig::default(),
        )
        .unwrap();
        let bad_cc = new_chain_cache(bad_store.shared_frontier_view());
        let err = bad_cc.verify_aligned().unwrap_err();
        let (cached, frontier) = (Hash::new(b"cache-h1-bad"), Hash::new(b"nom-h1"));
        assert_eq!(
            err.to_string(),
            format!(
                "the chain cache is at {:?}, but the chain at {:?}",
                HashHeight::new(cached, 1),
                HashHeight::new(frontier, 1)
            )
        );
        bad_store.stop().unwrap();
    }

    #[test]
    fn last_plasma_lru_suppresses_unchanged_and_unwinds_on_rollback() {
        let dir = TestDir::new("last_plasma_lru");
        let cfg = StoreConfig {
            flush_policy: FlushPolicy {
                max_count: 64,
                ..FlushPolicy::default()
            },
            ..StoreConfig::default()
        };
        let mut store = VersionedStore::open_mem(&dir.0, cfg).unwrap();
        let c = new_chain_cache(store.shared_frontier_view());
        let guard = InsertGuard::standalone("test");

        let alice = Address([0x42; 20]);
        let pkey = chain_plasma_nom_key(alice);

        let make_item = |h: u64, opt_val: Option<u64>| {
            let id = mock_identifier(h);
            let m = Momentum {
                height: h,
                hash: id.hash,
                ..Default::default()
            };
            let proto = m.serialize().unwrap();
            let mut nom = Patch::new();
            match opt_val {
                Some(v) => nom.put(&pkey, &U256::from_u64(v).to_be_bytes_32()),
                None => nom.delete(&pkey),
            }
            let block = AccountBlock {
                address: alice,
                momentum_acknowledged: HashHeight::new(Hash::ZERO, h.saturating_sub(1)),
                ..Default::default()
            };
            (DetailedMomentum::new(m, vec![block]), proto, nom)
        };

        // h=1: plasma = 50 -> cold miss (0 hits, 1 miss), emits key!
        c.add_coalesced_batch(&guard, &mut store, vec![make_item(1, Some(50))])
            .unwrap();
        let (len, hits, misses) = c.last_plasma_stats();
        assert_eq!((len, hits, misses), (1, 0, 1));

        // h=2: plasma = 50 (unchanged!) -> LRU HIT (1 hit, 1 miss), suppressed (empty patch)!
        let (d2, p2, n2) = make_item(2, Some(50));
        let cp2 = {
            let staged = store.staged_view();
            c.extract_momentum_patch(&d2, &n2, StateView::Staged(&staged))
                .unwrap()
        };
        assert!(
            cp2.is_empty(),
            "unchanged chain plasma must be suppressed by last_plasma LRU"
        );
        store
            .stage_momentum(MomentumCommitInput {
                identifier: d2.momentum.identifier(),
                momentum_proto: p2,
                nom_patch: n2,
                chain_cache_patch: cp2,
                consensus_ops: Vec::new(),
                meta_ops: Vec::new(),
            })
            .unwrap();
        let (len, hits, misses) = c.last_plasma_stats();
        assert_eq!((len, hits, misses), (1, 1, 1));

        // h=3: plasma = 90 (changed!) -> LRU HIT (2 hits, 1 miss), emits!
        c.add_coalesced_batch(&guard, &mut store, vec![make_item(3, Some(90))])
            .unwrap();
        let (len, hits, misses) = c.last_plasma_stats();
        assert_eq!((len, hits, misses), (1, 2, 1));

        // h=4: plasma DELETED -> ALWAYS emits present empty value `[0x01]` (`c9d3973d`), LRU -> 0!
        let (d4, p4, n4) = make_item(4, None);
        let cp4 = {
            let staged = store.staged_view();
            c.extract_momentum_patch(&d4, &n4, StateView::Staged(&staged))
                .unwrap()
        };
        let cp4_entries: Vec<_> = cp4.iter().collect();
        assert_eq!(cp4_entries.len(), 2);
        // h=1 is pruned because h=3 is the active baseline at ma=3; h=4 writes empty zero-shadow.
        assert_eq!(cp4_entries[0].1, None);
        assert_eq!(cp4_entries[1].1, Some(&[][..]));
        store
            .stage_momentum(MomentumCommitInput {
                identifier: d4.momentum.identifier(),
                momentum_proto: p4,
                nom_patch: n4,
                chain_cache_patch: cp4,
                consensus_ops: Vec::new(),
                meta_ops: Vec::new(),
            })
            .unwrap();
        store.drain().unwrap();
        assert_eq!(
            c.get_frontier_cache_store()
                .unwrap()
                .get_chain_plasma(alice)
                .unwrap(),
            U256::ZERO
        );

        // Rollback to h=2 -> `last_plasma` unwinds `0 -> 90 -> 50`!
        c.rollback_to(&guard, &mut store, mock_identifier(2))
            .unwrap();
        assert_eq!(
            c.get_frontier_cache_store()
                .unwrap()
                .get_chain_plasma(alice)
                .unwrap(),
            U256::from_u64(50)
        );

        // Re-inserting h=3 with plasma = 50 MUST hit LRU (val == 50) and suppress!
        let (d3_same, _, n3_same) = make_item(3, Some(50));
        let cp3_same = {
            let staged = store.staged_view();
            c.extract_momentum_patch(&d3_same, &n3_same, StateView::Staged(&staged))
                .unwrap()
        };
        assert!(cp3_same.is_empty());

        // Re-inserting h=3 (auto-unwinding tentative h=3!) with plasma = 77 MUST emit!
        let (d3_new, _, n3_new) = make_item(3, Some(77));
        let cp3_new = {
            let staged = store.staged_view();
            c.extract_momentum_patch(&d3_new, &n3_new, StateView::Staged(&staged))
                .unwrap()
        };
        assert_eq!(cp3_new.len(), 1);

        store.stop().unwrap();
    }

    /// All blocks of a momentum can have lost their heights when the cache is made again, and its
    /// patch counts all the same (`backfillLocked` prunes nothing then, but extracts the patch).
    #[test]
    fn a_momentum_without_blocks_changes_the_cache_all_the_same() {
        let dir = TestDir::new("no_blocks");
        let mut store = VersionedStore::open_mem(&dir.0, StoreConfig::default()).unwrap();
        let c = new_chain_cache(store.shared_frontier_view());
        let guard = InsertGuard::standalone("test");
        let alice = Address([0x42; 20]);
        // What a momentum that sets the chain plasma of Alice changes in the cache: the plasma, if
        // it is another one.
        let mut commit = |height: u64, plasma: u64| {
            let id = mock_identifier(height);
            let momentum = Momentum {
                height,
                hash: id.hash,
                ..Default::default()
            };
            let input = |nom_patch: Patch, chain_cache_patch: Patch| MomentumCommitInput {
                identifier: id,
                momentum_proto: momentum.serialize().unwrap(),
                nom_patch,
                chain_cache_patch,
                consensus_ops: Vec::new(),
                meta_ops: Vec::new(),
            };
            let mut patch = Patch::new();
            let plasma = U256::from_u64(plasma).to_be_bytes_32();
            patch.put(&chain_plasma_nom_key(alice), &plasma);
            let detailed = DetailedMomentum::new(momentum.clone(), Vec::new());

            let staged = store.staged_view();
            let view = StateView::Staged(&staged);
            let changes = c.extract_momentum_patch(&detailed, &patch, view).unwrap();
            if height > 1 {
                let before = mock_identifier(height - 1);
                let cold = CacheView::try_open(before, view).unwrap().unwrap();
                let cold = cold.extract_momentum(&detailed, &patch).unwrap();
                assert_eq!(cold.dump(), changes.dump());
                let owned = CacheStore::try_open_pinned(before, store.pinned_staged_view());
                let owned = owned.unwrap().unwrap();
                let owned = owned.extract_momentum(&detailed, &patch).unwrap();
                assert_eq!(owned.dump(), changes.dump());
            }
            store.stage_momentum(input(patch, changes.clone())).unwrap();
            let changed: Vec<_> = changes.iter().collect();
            match changed[..] {
                [] => false,
                [(_, value)] => {
                    assert_eq!(value, Some(&plasma[..]));
                    true
                }
                _ => panic!("{changed:?}"),
            }
        };
        assert!(commit(1, 50));
        assert!(!commit(2, 50));
        assert!(commit(3, 90));
        assert!(!commit(4, 90));
        assert!(commit(5, 50));
        c.rollback_to(&guard, &mut store, mock_identifier(4))
            .unwrap();
        let cached = c.get_frontier_cache_store().unwrap();
        assert_eq!(cached.get_chain_plasma(alice).unwrap(), U256::from_u64(90));
    }

    #[test]
    fn last_plasma_lru_eviction_and_deep_rollback_fallback_matches_store() {
        let dir = TestDir::new("last_plasma_evict");
        let mut store = VersionedStore::open_mem(&dir.0, StoreConfig::default()).unwrap();
        // Tiny capacity = 4 forces continuous LRU eviction across 10 addresses.
        let warm = ChainCache::with_capacity(store.shared_frontier_view(), 4);
        let guard = InsertGuard::standalone("test");

        let addrs: Vec<Address> = (1u8..=10).map(|i| Address([i; 20])).collect();
        for h in 1u64..=30 {
            let addr = addrs[(h as usize) % addrs.len()];
            let val = if h % 3 == 0 {
                // Repeat previous value periodically to exercise both hit & miss suppression.
                (h / 10) * 10
            } else {
                h * 7
            };
            let id = mock_identifier(h);
            let m = Momentum {
                height: h,
                hash: id.hash,
                ..Default::default()
            };
            let proto = m.serialize().unwrap();
            let mut nom = Patch::new();
            nom.put(
                &chain_plasma_nom_key(addr),
                &U256::from_u64(val).to_be_bytes_32(),
            );
            let detailed = DetailedMomentum::new(
                m,
                vec![AccountBlock {
                    address: addr,
                    momentum_acknowledged: HashHeight::new(Hash::ZERO, h - 1),
                    ..Default::default()
                }],
            );

            // Compare warm ChainCache (LRU cap = 4) vs cold CacheView (0 LRU) byte-for-byte!
            let warm_patch = {
                let staged = store.staged_view();
                let cold_view = CacheView::new_unchecked(
                    HashHeight::new(Hash::ZERO, h - 1),
                    StateView::Staged(&staged),
                );
                let cold_patch = cold_view.extract_momentum(&detailed, &nom).unwrap();
                let warm_patch = warm
                    .extract_momentum_patch(&detailed, &nom, StateView::Staged(&staged))
                    .unwrap();
                assert_eq!(
                    warm_patch.dump(),
                    cold_patch.dump(),
                    "eviction mismatch at height {h}"
                );
                warm_patch
            };

            store
                .stage_momentum(MomentumCommitInput {
                    identifier: id,
                    momentum_proto: proto,
                    nom_patch: nom,
                    chain_cache_patch: warm_patch,
                    consensus_ops: Vec::new(),
                    meta_ops: Vec::new(),
                })
                .unwrap();
        }
        store.drain().unwrap();

        // Rollback 15 heights, then invalidate/re-check every address against cold view.
        warm.rollback_to(&guard, &mut store, mock_identifier(15))
            .unwrap();
        for (idx, &addr) in addrs.iter().enumerate() {
            let h = 16 + idx as u64;
            let id = mock_identifier(h);
            let m = Momentum {
                height: h,
                hash: id.hash,
                ..Default::default()
            };
            let mut nom = Patch::new();
            nom.put(
                &chain_plasma_nom_key(addr),
                &U256::from_u64(50).to_be_bytes_32(),
            );
            let detailed = DetailedMomentum::new(
                m,
                vec![AccountBlock {
                    address: addr,
                    momentum_acknowledged: HashHeight::new(Hash::ZERO, h - 1),
                    ..Default::default()
                }],
            );
            let warm_patch = {
                let staged = store.staged_view();
                let cold_view = CacheView::new_unchecked(
                    HashHeight::new(Hash::ZERO, h - 1),
                    StateView::Staged(&staged),
                );
                let cold_patch = cold_view.extract_momentum(&detailed, &nom).unwrap();
                let warm_patch = warm
                    .extract_momentum_patch(&detailed, &nom, StateView::Staged(&staged))
                    .unwrap();
                assert_eq!(warm_patch.dump(), cold_patch.dump());
                warm_patch
            };
            store
                .stage_momentum(MomentumCommitInput {
                    identifier: id,
                    momentum_proto: detailed.momentum.serialize().unwrap(),
                    nom_patch: nom,
                    chain_cache_patch: warm_patch,
                    consensus_ops: Vec::new(),
                    meta_ops: Vec::new(),
                })
                .unwrap();
        }
        store.stop().unwrap();
    }

    #[test]
    fn prop_chain_cache_with_last_plasma_matches_cold_extractor_across_commits_and_rollbacks() {
        let cfg = PropConfig {
            seed: 0xCACE_2026_u64,
            cases: 48,
            ..PropConfig::default()
        };
        check_prop_with("chain_cache_last_plasma_matches_cold", cfg, |t| {
            let dir = TestDir::new("prop_cc");
            let mut store = VersionedStore::open_mem(&dir.0, StoreConfig::default()).unwrap();
            let lru_cap = t.range_u64(1..=5) as usize;
            let warm = ChainCache::with_capacity(store.shared_frontier_view(), lru_cap);
            let guard = InsertGuard::standalone("prop");

            let addrs: [Address; 6] = [
                Address([0x01; 20]),
                Address([0x02; 20]),
                Address([0x03; 20]),
                Address([0x04; 20]),
                Address([0x05; 20]),
                Address([0x06; 20]),
            ];

            let steps = t.range_u64(8..=36) as usize;
            let mut height = 0u64;
            for _ in 0..steps {
                let op = t.range_u64(0..=9);
                if op == 0 && height > 0 {
                    // Roll back 1..=min(5, height) heights.
                    let back = t.range_u64(1..=height.min(5));
                    let target = height - back;
                    warm.rollback_to(&guard, &mut store, mock_identifier(target))
                        .unwrap();
                    height = target;
                    continue;
                }

                height += 1;
                let id = mock_identifier(height);
                let m = Momentum {
                    height,
                    hash: id.hash,
                    ..Default::default()
                };
                let mut nom = Patch::new();
                let mut blocks = Vec::new();
                if op != 1 {
                    let n_ops = t.range_u64(1..=4) as usize;
                    for _ in 0..n_ops {
                        let addr = addrs[t.range_u64(0..=(addrs.len() as u64 - 1)) as usize];
                        let kind = t.range_u64(0..=3);
                        match kind {
                            0 => {
                                // Fused put
                                let v = t.range_u64(0..=5) * 100;
                                nom.put(&fused_nom_key(addr), &U256::from_u64(v).to_be_bytes_32());
                            }
                            1 => {
                                // Fused delete -> zero-shadow `[0x01]`
                                nom.delete(&fused_nom_key(addr));
                            }
                            2 => {
                                // Chain plasma put (small value domain forces repeats!)
                                let v = t.range_u64(0..=4) * 10;
                                nom.put(
                                    &chain_plasma_nom_key(addr),
                                    &U256::from_u64(v).to_be_bytes_32(),
                                );
                            }
                            _ => {
                                // Chain plasma delete -> zero-shadow `[0x01]`
                                nom.delete(&chain_plasma_nom_key(addr));
                            }
                        }
                        let ack_h = if height > 1 {
                            t.range_u64(1..=(height - 1))
                        } else {
                            0
                        };
                        blocks.push(AccountBlock {
                            address: addr,
                            momentum_acknowledged: HashHeight::new(Hash::ZERO, ack_h),
                            ..Default::default()
                        });
                    }
                }
                let detailed = DetailedMomentum::new(m, blocks);

                let warm_patch = {
                    let staged = store.staged_view();
                    let cold = CacheView::new_unchecked(
                        HashHeight::new(Hash::ZERO, height - 1),
                        StateView::Staged(&staged),
                    );
                    let cold_patch = cold.extract_momentum(&detailed, &nom).unwrap();
                    let warm_patch = warm
                        .extract_momentum_patch(&detailed, &nom, StateView::Staged(&staged))
                        .unwrap();
                    prop_assert_eq!(warm_patch.dump(), cold_patch.dump());
                    warm_patch
                };

                store
                    .stage_momentum(MomentumCommitInput {
                        identifier: id,
                        momentum_proto: detailed.momentum.serialize().unwrap(),
                        nom_patch: nom,
                        chain_cache_patch: warm_patch,
                        consensus_ops: Vec::new(),
                        meta_ops: Vec::new(),
                    })
                    .unwrap();
                if t.range_u64(0..=3) == 0 {
                    store.drain().unwrap();
                }
            }
            store.stop().unwrap();
            Ok(())
        });
    }
}
