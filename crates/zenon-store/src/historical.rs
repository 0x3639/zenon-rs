//! Lock-free [`HistoricalView`] ancestor state reconstruction and sharded [`RollbackCache`].
//!
//! Reconstructs `NomState` at any committed ancestor height `target_height <= frontier.height`
//! without holding any global store lock across `HeightLog` disk I/O
//! (`docs/ARCHITECTURE_UPGRADE_PLAN.md` §4.4.1).

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use zenon_common::lru::LruMap;
use zenon_common::storage::{
    map_range, read_range_over, KvEntries, KvError, KvIter as StorageKvIter,
};
use zenon_common::sync::Mutex;

use crate::batch_committer::{parse_entry_by_height_key, FrontierView, PinnedStagedView};
use crate::engine::{prefix_upper_bound, KvIter, TableId};
use crate::error::StoreError;
use crate::overlay::MergedKvIter;
use crate::patch::Patch;

/// Number of recent per-height rollback delta maps cached in L1 (covers the full
/// `360`-momentum `AcknowledgementRequirement` window).
pub const L1_CACHE_SIZE: usize = 400;

/// Number of folded ancestor overlays cached in L2.
pub const L2_CACHE_SIZE: usize = 16;

/// Byte cap across all folded ancestor overlays resident in L2 (`32 MiB`).
pub const L2_CACHE_MAX_BYTES: usize = 32 * 1024 * 1024;

/// Height-distance threshold separating L1 single-height delta reuse from L2 folded caching.
pub const MAXIMUM_CACHE_HEIGHT_DIFFERENCE: u64 = 360;

const L1_SHARDS: usize = 16;

/// Logical delta map representing first-write-wins rollback mutations (`Some(v)` = restored value,
/// `None` = key did not exist at the target height).
pub type DeltaMap = BTreeMap<Vec<u8>, Option<Vec<u8>>>;

/// Estimates the logical key + value payload bytes of a [`DeltaMap`].
#[inline]
#[must_use]
pub fn delta_map_bytes(map: &DeltaMap) -> usize {
    map.iter()
        .map(|(k, v)| k.len() + v.as_ref().map_or(0, Vec::len))
        .sum()
}

/// Applies `patch` into `dst` with **first-write-wins** semantics (`db.ApplyWithoutOverride`):
/// keys already present in `dst` are never overwritten.
pub fn apply_patch_without_override(dst: &mut DeltaMap, patch: &Patch) {
    for (k, opt_v) in patch.iter() {
        if !dst.contains_key(k) {
            dst.insert(k.to_vec(), opt_v.map(|v| v.to_vec()));
        }
    }
}

/// Merges a pre-parsed per-height `src` delta map into `dst` with first-write-wins semantics.
pub fn merge_delta_without_override(dst: &mut DeltaMap, src: &DeltaMap) {
    for (k, opt_v) in src {
        if !dst.contains_key(k) {
            dst.insert(k.clone(), opt_v.clone());
        }
    }
}

struct L2Entry {
    frontier_height: u64,
    delta: Arc<DeltaMap>,
    bytes: usize,
}

struct L2Cache {
    max_entries: usize,
    max_bytes: usize,
    used_bytes: usize,
    lru: LruMap<u64, L2Entry>,
}

impl L2Cache {
    fn new(max_entries: usize, max_bytes: usize) -> Self {
        Self {
            max_entries,
            max_bytes,
            used_bytes: 0,
            lru: LruMap::new(max_entries.max(1)),
        }
    }

    fn get_clone(&mut self, target_height: u64) -> Option<(u64, Arc<DeltaMap>)> {
        let entry = self.lru.get(&target_height)?;
        Some((entry.frontier_height, Arc::clone(&entry.delta)))
    }

    fn insert(
        &mut self,
        target_height: u64,
        frontier_height: u64,
        delta: Arc<DeltaMap>,
        bytes: usize,
    ) {
        if self.max_entries == 0 || bytes > self.max_bytes {
            return;
        }
        if let Some(old) = self.lru.pop(&target_height) {
            self.used_bytes = self.used_bytes.saturating_sub(old.bytes);
        }
        while self.lru.len() >= self.max_entries
            || self.used_bytes.saturating_add(bytes) > self.max_bytes
        {
            let Some((_, evicted)) = self.lru.pop_lru() else {
                break;
            };
            self.used_bytes = self.used_bytes.saturating_sub(evicted.bytes);
        }
        let evicted = self.lru.push(
            target_height,
            L2Entry {
                frontier_height,
                delta,
                bytes,
            },
        );
        if let Some((_, ev)) = evicted {
            self.used_bytes = self.used_bytes.saturating_sub(ev.bytes);
        }
        self.used_bytes = self.used_bytes.saturating_add(bytes);
    }

    fn clear(&mut self) {
        self.lru.clear();
        self.used_bytes = 0;
    }
}

/// Sharded L1/L2 rollback cache supporting lock-free-across-I/O ancestor reconstruction.
///
/// A monotonic `generation` counter ensures that a concurrent [`Self::purge`] during `pop()`
/// can never be polluted by an in-flight reader finishing a pre-`pop()` `HeightLog` read.
pub struct RollbackCache {
    generation: AtomicU64,
    l1_shards: [Mutex<LruMap<u64, Arc<DeltaMap>>>; L1_SHARDS],
    l2: Mutex<L2Cache>,
}

impl Default for RollbackCache {
    fn default() -> Self {
        Self::new()
    }
}

impl RollbackCache {
    /// Creates a [`RollbackCache`] with default production limits (`L1 = 400`, `L2 = 16 / 32 MiB`).
    #[must_use]
    pub fn new() -> Self {
        Self::with_limits(L1_CACHE_SIZE, L2_CACHE_SIZE, L2_CACHE_MAX_BYTES)
    }

    /// Creates a [`RollbackCache`] with explicit L1/L2 entry and byte limits (for tests).
    #[must_use]
    pub fn with_limits(l1_entries: usize, l2_entries: usize, l2_max_bytes: usize) -> Self {
        let per_shard = l1_entries.div_ceil(L1_SHARDS).max(1);
        let l1_shards = std::array::from_fn(|_| Mutex::new(LruMap::new(per_shard)));
        Self {
            generation: AtomicU64::new(0),
            l1_shards,
            l2: Mutex::new(L2Cache::new(l2_entries, l2_max_bytes)),
        }
    }

    /// Purges all L1 and L2 entries and bumps the invalidation generation.
    ///
    /// MUST be called by `VersionedStore::pop_to()` BEFORE publishing the rewound `FrontierView`.
    pub fn purge(&self) {
        self.generation.fetch_add(1, Ordering::AcqRel);
        for shard in &self.l1_shards {
            shard.lock().clear();
        }
        self.l2.lock().clear();
    }

    /// Returns the current purge generation counter.
    #[inline]
    #[must_use]
    pub fn generation(&self) -> u64 {
        self.generation.load(Ordering::Acquire)
    }

    /// Returns the number of per-height delta maps currently cached in L1.
    #[must_use]
    pub fn l1_len(&self) -> usize {
        self.l1_shards.iter().map(|s| s.lock().len()).sum()
    }

    /// Returns the number of folded ancestor overlays currently cached in L2.
    #[must_use]
    pub fn l2_len(&self) -> usize {
        self.l2.lock().lru.len()
    }

    /// Returns the accounted payload bytes resident in L2.
    #[must_use]
    pub fn l2_used_bytes(&self) -> usize {
        self.l2.lock().used_bytes
    }

    /// Recomputes the exact sum of entry byte counts resident in L2 (for accounting invariant tests).
    #[cfg(test)]
    #[must_use]
    pub(crate) fn l2_actual_bytes_sum(&self) -> usize {
        self.l2.lock().lru.iter().map(|(_, e)| e.bytes).sum()
    }

    /// Probes L1 for height `h` without doing I/O.
    fn get_l1(&self, height: u64) -> Option<Arc<DeltaMap>> {
        let idx = (height as usize) & (L1_SHARDS - 1);
        self.l1_shards[idx].lock().get(&height).map(Arc::clone)
    }

    /// Inserts height `h` into L1 ONLY if `generation` has not been bumped by a concurrent `purge()`.
    fn put_l1_if_gen(&self, expected_gen: u64, height: u64, delta: Arc<DeltaMap>) {
        let idx = (height as usize) & (L1_SHARDS - 1);
        let mut shard = self.l1_shards[idx].lock();
        if self.generation.load(Ordering::Acquire) == expected_gen {
            shard.put(height, delta);
        }
    }

    /// Loads the per-height rollback delta as `base_frontier` sees it, or reads it lock-free from
    /// the `HeightLog`, returning `Err(StoreError::Closed)` if the backing store was closed (B2).
    ///
    /// The cache holds the branch of the store. A view that a reorg has cut off goes without it,
    /// both ways (B3). It is asked after the probe, since a reorg between the two could have put
    /// the other branch there, and again before the insert: a reorg after that purges it.
    fn load_height_delta(
        &self,
        expected_gen: u64,
        base_frontier: &FrontierView,
        height: u64,
    ) -> Result<Arc<DeltaMap>, StoreError> {
        if base_frontier.is_closed() {
            return Err(StoreError::Closed);
        }
        if let Some(cached) = self.get_l1(height).filter(|_| base_frontier.is_on_branch()) {
            if base_frontier.is_closed() {
                return Err(StoreError::Closed);
            }
            return Ok(cached);
        }
        // Disk pread runs completely outside ALL cache mutexes.
        let patch = base_frontier
            .read_rollback(height)?
            .ok_or(StoreError::NotFound)?;
        let mut map = DeltaMap::new();
        apply_patch_without_override(&mut map, &patch);
        let arc = Arc::new(map);
        if base_frontier.is_on_branch() {
            self.put_l1_if_gen(expected_gen, height, Arc::clone(&arc));
        }
        Ok(arc)
    }

    /// Probes L2 for a cached folded overlay at `target_height` whose `frontier_height <= max_frontier`.
    fn get_l2(&self, target_height: u64, max_frontier: u64) -> Option<(u64, Arc<DeltaMap>)> {
        let mut l2 = self.l2.lock();
        let (cached_frontier, delta) = l2.get_clone(target_height)?;
        if cached_frontier <= max_frontier {
            Some((cached_frontier, delta))
        } else {
            None
        }
    }

    fn put_l2_if_gen(
        &self,
        expected_gen: u64,
        target_height: u64,
        frontier_height: u64,
        delta: Arc<DeltaMap>,
    ) {
        let bytes = delta_map_bytes(&delta);
        let mut l2 = self.l2.lock();
        if self.generation.load(Ordering::Acquire) == expected_gen {
            l2.insert(target_height, frontier_height, delta, bytes);
        }
    }
}

#[derive(Clone)]
enum HistoricalBase {
    Durable(Arc<FrontierView>),
    Staged(Arc<PinnedStagedView>),
}

impl HistoricalBase {
    #[inline]
    fn durable_view(&self) -> &Arc<FrontierView> {
        match self {
            Self::Durable(fv) => fv,
            Self::Staged(pv) => pv.base_view(),
        }
    }

    #[inline]
    fn is_closed(&self) -> bool {
        self.durable_view().is_closed()
    }

    #[inline]
    fn read_momentum(&self, height: u64) -> Result<Option<Vec<u8>>, StoreError> {
        match self {
            Self::Durable(fv) => fv.read_momentum(height),
            Self::Staged(pv) => pv.read_momentum(height),
        }
    }

    #[inline]
    fn get_nom(&self, key: &[u8]) -> Result<Option<Vec<u8>>, StoreError> {
        match self {
            Self::Durable(fv) => fv.get(TableId::NomState, key),
            Self::Staged(pv) => pv.get(TableId::NomState, key),
        }
    }

    #[inline]
    fn range_nom_up_to(
        &self,
        start: &[u8],
        end: &[u8],
        max_height: u64,
    ) -> Result<KvIter, StoreError> {
        match self {
            Self::Durable(fv) => fv.range_nom_up_to(start, end, max_height),
            Self::Staged(pv) => pv.range_nom_up_to(start, end, max_height),
        }
    }

    #[inline]
    fn read_nom_range_up_to(
        &self,
        start: &[u8],
        end: &[u8],
        limit: usize,
        max_height: u64,
    ) -> Result<KvEntries, StoreError> {
        let table = TableId::NomState;
        match self {
            Self::Durable(fv) => fv.read_range_up_to(table, start, end, limit, max_height),
            Self::Staged(pv) => pv.read_range_up_to(table, start, end, limit, max_height),
        }
    }
}

/// Lock-free reconstructed read view of `NomState` at an ancestor height `target_height`.
#[derive(Clone)]
pub struct HistoricalView {
    target_height: u64,
    base: HistoricalBase,
    folded_delta: Arc<DeltaMap>,
}

impl HistoricalView {
    /// Constructs a [`HistoricalView`] at height `0` (empty logical `NomState`).
    #[must_use]
    pub fn empty(base_frontier: Arc<FrontierView>) -> Self {
        Self {
            target_height: 0,
            base: HistoricalBase::Durable(base_frontier),
            folded_delta: Arc::new(DeltaMap::new()),
        }
    }

    /// Constructs a [`HistoricalView`] directly from an already-folded delta map (used by
    /// `StagedBatchView` / `PinnedStagedView` when reconstructing an ancestor height forward from
    /// `base_frontier`).
    #[must_use]
    pub fn from_folded(
        base_frontier: Arc<FrontierView>,
        target_height: u64,
        folded_delta: Arc<DeltaMap>,
    ) -> Self {
        Self {
            target_height,
            base: HistoricalBase::Durable(base_frontier),
            folded_delta,
        }
    }

    /// Constructs a [`HistoricalView`] by unwinding inverse rollback deltas backwards from an
    /// immutable [`PinnedStagedView`] (`O(frontier - target)` when `target` is close to the staged
    /// tip, e.g. `H - 1` tick boundaries, or when a [`HistoricalStepper`] walks there).
    #[must_use]
    pub(crate) fn from_staged_unwound(
        base_staged: Arc<PinnedStagedView>,
        target_height: u64,
        folded_delta: Arc<DeltaMap>,
    ) -> Self {
        Self {
            target_height,
            base: HistoricalBase::Staged(base_staged),
            folded_delta,
        }
    }

    /// Reconstructs `NomState` at `target_height <= base_frontier.frontier().height` by folding
    /// inverse rollback patches `(target_height + 1)..=frontier_height` over `base_frontier`
    /// without holding any global store lock across disk I/O.
    pub fn reconstruct(
        base_frontier: Arc<FrontierView>,
        target_height: u64,
        cache: &RollbackCache,
    ) -> Result<Self, StoreError> {
        if base_frontier.is_closed() {
            return Err(StoreError::Closed);
        }
        let frontier_height = base_frontier.frontier().height;
        if target_height > frontier_height {
            return Err(StoreError::InvalidArgument(format!(
                "requested historical height {target_height} exceeds frontier height {frontier_height}"
            )));
        }
        if target_height == 0 {
            return Ok(Self::empty(base_frontier));
        }

        if target_height == frontier_height {
            return Ok(Self {
                target_height,
                base: HistoricalBase::Durable(base_frontier),
                folded_delta: Arc::new(DeltaMap::new()),
            });
        }

        let gen = cache.generation();

        // Check L2 for an existing folded overlay at `target_height` we can incrementally extend.
        // B3: once a reorg has cut this view off, L1/L2 hold another branch. They are left alone
        // then (see `RollbackCache::load_height_delta`), and each height is read again.
        let (start_h, mut folded) = if let Some((cached_frontier, cached_delta)) = cache
            .get_l2(target_height, frontier_height)
            .filter(|_| base_frontier.is_on_branch())
        {
            if base_frontier.is_closed() {
                return Err(StoreError::Closed);
            }
            if cached_frontier == frontier_height {
                return Ok(Self {
                    target_height,
                    base: HistoricalBase::Durable(base_frontier),
                    folded_delta: cached_delta,
                });
            }
            (cached_frontier + 1, (*cached_delta).clone())
        } else {
            (target_height + 1, DeltaMap::new())
        };

        // Fold (start_h..=frontier_height) using first-write-wins (`ApplyWithoutOverride`).
        for h in start_h..=frontier_height {
            let step = cache.load_height_delta(gen, &base_frontier, h)?;
            merge_delta_without_override(&mut folded, &step);
        }

        if base_frontier.is_closed() {
            return Err(StoreError::Closed);
        }

        let folded_arc = Arc::new(folded);
        // Cache folded overlays for multi-height ancestors in L2 (bounded by L2_CACHE_MAX_BYTES).
        if frontier_height - target_height >= 1 && base_frontier.is_on_branch() {
            cache.put_l2_if_gen(gen, target_height, frontier_height, Arc::clone(&folded_arc));
        }

        Ok(Self {
            target_height,
            base: HistoricalBase::Durable(base_frontier),
            folded_delta: folded_arc,
        })
    }

    /// Returns the reconstructed ancestor height.
    #[inline]
    #[must_use]
    pub const fn target_height(&self) -> u64 {
        self.target_height
    }

    /// Returns the pinned [`FrontierView`] backing this reconstruction.
    #[inline]
    #[must_use]
    pub fn base_frontier(&self) -> &Arc<FrontierView> {
        self.base.durable_view()
    }

    /// Looks up `key` in `table` at `self.target_height`.
    pub fn get(&self, table: TableId, key: &[u8]) -> Result<Option<Vec<u8>>, StoreError> {
        if self.base.is_closed() {
            return Err(StoreError::Closed);
        }
        if table != TableId::NomState {
            return self.base.durable_view().get(table, key);
        }
        if self.target_height == 0 {
            return Ok(None);
        }
        if let Some(h) = parse_entry_by_height_key(key) {
            if h == 0 || h > self.target_height {
                return Ok(None);
            }
            if let Some(opt_v) = self.folded_delta.get(key) {
                return Ok(opt_v.clone());
            }
            return self.base.read_momentum(h);
        }
        if let Some(opt_v) = self.folded_delta.get(key) {
            return Ok(opt_v.clone());
        }
        self.base.get_nom(key)
    }

    /// Returns a bidirectional iterator over `[start, end)` at `self.target_height`
    /// (`end.is_empty()` = unbounded).
    pub fn range(&self, table: TableId, start: &[u8], end: &[u8]) -> Result<KvIter, StoreError> {
        if self.base.is_closed() {
            return Err(StoreError::Closed);
        }
        if !end.is_empty() && start >= end {
            return Ok(Box::new(std::iter::empty()));
        }
        if table != TableId::NomState {
            return self.base.durable_view().range(table, start, end);
        }
        if self.target_height == 0 {
            return Ok(Box::new(std::iter::empty()));
        }

        let local = map_range(&self.folded_delta, start, end)
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        let base_iter = self.base.range_nom_up_to(start, end, self.target_height)?;
        Ok(Box::new(MergedKvIter::new(local, base_iter)))
    }

    /// Returns the first `limit` entries of `[start, end)` at `self.target_height`
    /// (`end.is_empty()` = unbounded), in parts whose size depends on `limit` only.
    pub fn read_range(
        &self,
        table: TableId,
        start: &[u8],
        end: &[u8],
        limit: usize,
    ) -> Result<KvEntries, StoreError> {
        if table != TableId::NomState || self.target_height == 0 || self.base.is_closed() {
            return self.range(table, start, end)?.take(limit).collect();
        }
        read_range_over(
            start,
            end,
            limit,
            |start, end, n| {
                let writes = map_range(&self.folded_delta, start, end).take(n);
                writes.map(|(k, v)| (k.clone(), v.clone())).collect()
            },
            |start, end, n| {
                self.base
                    .read_nom_range_up_to(start, end, n, self.target_height)
            },
        )
    }

    /// Returns a bidirectional iterator over all keys in `table` starting with `prefix`.
    pub fn prefix_iter(&self, table: TableId, prefix: &[u8]) -> Result<KvIter, StoreError> {
        let end = prefix_upper_bound(prefix).unwrap_or_default();
        self.range(table, prefix, &end)
    }

    /// Returns a descending-order iterator over all keys in `table` starting with `prefix`.
    pub fn reverse_prefix_iter(&self, table: TableId, prefix: &[u8]) -> Result<KvIter, StoreError> {
        Ok(Box::new(self.prefix_iter(table, prefix)?.rev()))
    }
}

/// Walks from the frontier of a view down through the states below it, one rollback patch at a time
/// (`chain.HistoricalStepper`).
///
/// [`HistoricalView::reconstruct`] begins at the frontier again for every height, so that asking for
/// many of them costs their number times their distance. This keeps what it has undone: all heights
/// together cost one walk to the lowest, if they are asked for from the top down.
///
/// It reads through its own view and not through the [`RollbackCache`], so a rollback of the store
/// is of no matter to it, and a long walk does not push out what other readers keep there.
pub struct HistoricalStepper {
    view: Arc<PinnedStagedView>,
    height: u64,
    undone: Arc<DeltaMap>,
}

impl HistoricalStepper {
    /// Starts at the frontier of `view`.
    #[must_use]
    pub fn new(view: Arc<PinnedStagedView>) -> Self {
        Self {
            height: view.frontier().height,
            view,
            undone: Arc::default(),
        }
    }

    /// The state at `target_height`. If that is above the last one, the walk begins again.
    ///
    /// Whoever keeps the returned view while the walk goes on pays for a copy of what is undone.
    pub fn step_to(&mut self, target_height: u64) -> Result<HistoricalView, StoreError> {
        if self.view.is_closed() {
            return Err(StoreError::Closed);
        }
        let frontier_height = self.view.frontier().height;
        if target_height > frontier_height {
            return Err(StoreError::InvalidArgument(format!(
                "requested historical height {target_height} exceeds frontier height {frontier_height}"
            )));
        }
        if target_height == 0 {
            return Ok(HistoricalView::empty(Arc::clone(self.view.base_view())));
        }
        if target_height > self.height {
            self.height = frontier_height;
            self.undone = Arc::default();
        }
        while self.height > target_height {
            let rollback = self
                .view
                .read_rollback(self.height)?
                .ok_or(StoreError::NotFound)?;
            let undone = Arc::make_mut(&mut self.undone);
            // On the way down the lower patch has the older value, so the last write wins here.
            for (key, before) in rollback.iter() {
                undone.insert(key.to_vec(), before.map(<[u8]>::to_vec));
            }
            self.height -= 1;
        }
        Ok(HistoricalView::from_staged_unwound(
            Arc::clone(&self.view),
            target_height,
            Arc::clone(&self.undone),
        ))
    }
}

impl zenon_common::storage::KvRead for HistoricalView {
    fn get(&self, key: &[u8]) -> Result<Option<Vec<u8>>, KvError> {
        HistoricalView::get(self, TableId::NomState, key).map_err(KvError::from)
    }

    fn iter_prefix<'a>(&'a self, prefix: &[u8]) -> Result<StorageKvIter<'a>, KvError> {
        let iter = HistoricalView::prefix_iter(self, TableId::NomState, prefix)?;
        Ok(Box::new(iter.map(|item| item.map_err(KvError::from))))
    }

    fn read_range(&self, start: &[u8], end: &[u8], limit: usize) -> Result<KvEntries, KvError> {
        let entries = HistoricalView::read_range(self, TableId::NomState, start, end, limit);
        entries.map_err(KvError::from)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rollback_cache_l2_byte_budget_and_generation_purge() {
        let cache = RollbackCache::with_limits(64, 4, 128);
        let gen0 = cache.generation();

        let mut d1 = DeltaMap::new();
        d1.insert(b"aaaa".to_vec(), Some(vec![1u8; 40])); // 44 bytes
        cache.put_l2_if_gen(gen0, 10, 20, Arc::new(d1));
        assert_eq!(cache.l2_len(), 1);
        assert_eq!(cache.l2_used_bytes(), 44);

        let mut d2 = DeltaMap::new();
        d2.insert(b"bbbb".to_vec(), Some(vec![2u8; 90])); // 94 bytes -> 44+94=138 > 128 -> evicts d1
        cache.put_l2_if_gen(gen0, 11, 20, Arc::new(d2));
        assert_eq!(cache.l2_len(), 1);
        assert_eq!(cache.l2_used_bytes(), 94);

        // Oversize entry (> 128B) is rejected cleanly.
        let mut big = DeltaMap::new();
        big.insert(b"huge".to_vec(), Some(vec![3u8; 200]));
        cache.put_l2_if_gen(gen0, 12, 20, Arc::new(big));
        assert_eq!(cache.l2_len(), 1);

        // Concurrent purge bumps generation; stale insert with gen0 MUST be dropped!
        cache.purge();
        assert_eq!(cache.l2_len(), 0);
        assert_eq!(cache.l2_used_bytes(), 0);
        assert!(cache.generation() > gen0);

        let mut stale = DeltaMap::new();
        stale.insert(b"stale".to_vec(), Some(b"bad".to_vec()));
        cache.put_l2_if_gen(gen0, 10, 20, Arc::new(stale.clone()));
        cache.put_l1_if_gen(gen0, 10, Arc::new(stale));
        assert_eq!(cache.l2_len(), 0);
        assert_eq!(cache.l1_len(), 0);
    }
}
