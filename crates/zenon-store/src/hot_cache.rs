//! C1-exact 256-shard [`HotStateCache`] with strict `commit_tx_id` coherence.
//!
//! Enforces all 5 C1 coherence rules (`docs/ARCHITECTURE_UPGRADE_PLAN.md` §4.4.2):
//! 1. Each of the 256 cache-line-padded shards stores `committed_tx_id: u64` (zero per-entry version tags).
//! 2. Single writer: ONLY Stage 5 calls [`HotStateCache::apply_commit`], and ONLY Stage 4 calls
//!    [`HotStateCache::apply_rollback`] on `pop()` after a full Stage-5 drain barrier.
//! 3. Both `apply_commit` and `apply_rollback` bump `committed_tx_id = new_tx_id` across **ALL 256
//!    shards** in ascending index order (`0..256`), even shards with zero mutated keys.
//! 4. Stage-3 prefetch fills ([`HotStateCache::try_prefetch_fill`]) are discarded under the shard
//!    lock unless `snap_tx_id == shard.committed_tx_id`.
//! 5. Readers ([`HotStateCache::get_for_tx`]) observe a cache hit ONLY when
//!    `shard.committed_tx_id == view_tx_id`; any mismatch returns [`CacheLookup::StaleTx`] so
//!    the caller falls back to its pinned `StateSnapshot` with zero torn reads.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use zenon_common::hash::{process_wyhash_secret, InternalBuildHasher, WyHash64};
use zenon_common::lru::LruMap;
use zenon_common::sync::Mutex;

/// Fixed number of cache-line-padded shards (`256`).
pub const NUM_SHARDS: usize = 256;

/// Candidate default total memory budget (`512 MiB`).
pub const DEFAULT_HOT_CACHE_BYTES: usize = 512 * 1024 * 1024;

/// Conservative per-entry accounting overhead (bytes) so negative (`Absent`) entries remain
/// strictly bounded under the shard byte budget.
const ENTRY_OVERHEAD_BYTES: usize = 64;

/// Computes the default cache budget `min(512 MiB, system_ram_bytes / 16)`.
#[inline]
#[must_use]
pub const fn default_budget_for_ram(system_ram_bytes: usize) -> usize {
    let sixteenth = system_ram_bytes / 16;
    if sixteenth < DEFAULT_HOT_CACHE_BYTES {
        sixteenth
    } else {
        DEFAULT_HOT_CACHE_BYTES
    }
}

/// Cached logical `NomState` entry: positive payload or explicit negative absence.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CachedValue {
    /// Key exists at `committed_tx_id` with payload bytes (empty slice is a valid live value).
    Present(Arc<[u8]>),
    /// Key is proved absent at `committed_tx_id` (turns repeated miss probes into RAM hits).
    Absent,
}

impl CachedValue {
    #[inline]
    fn value_bytes(&self) -> usize {
        match self {
            Self::Present(b) => b.len(),
            Self::Absent => 0,
        }
    }

    #[inline]
    fn to_option_arc(&self) -> Option<Arc<[u8]>> {
        match self {
            Self::Present(b) => Some(Arc::clone(b)),
            Self::Absent => None,
        }
    }
}

/// Outcome of a version-checked lookup against [`HotStateCache::get_for_tx`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CacheLookup {
    /// Shard matches `view_tx_id` and cached either `Some(bytes)` (present) or `None` (absent).
    Hit(Option<Arc<[u8]>>),
    /// Shard matches `view_tx_id`, but `key` is not resident in cache.
    Miss,
    /// Shard's `committed_tx_id != view_tx_id`; caller MUST bypass cache and read its pinned snapshot.
    StaleTx,
}

/// Snapshot of lifetime [`HotStateCache`] hit/miss/stale/prefetch counters.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct HotCacheStats {
    pub hits_present: u64,
    pub hits_absent: u64,
    pub misses: u64,
    pub stale_tx: u64,
    pub prefetch_accepted: u64,
    pub prefetch_discarded_stale: u64,
}

struct ShardEntry {
    value: CachedValue,
    cost_bytes: usize,
}

struct CacheShard {
    committed_tx_id: u64,
    budget_bytes: usize,
    used_bytes: usize,
    entries: LruMap<Arc<[u8]>, ShardEntry, InternalBuildHasher>,
}

impl CacheShard {
    fn new(initial_tx_id: u64, budget_bytes: usize) -> Self {
        // Bound entry cap conservatively by byte budget so LruMap never over-preallocates in tiny tests.
        let entry_cap = if budget_bytes == 0 {
            0
        } else {
            (budget_bytes / ENTRY_OVERHEAD_BYTES).clamp(1, (u32::MAX as usize) - 1)
        };
        Self {
            committed_tx_id: initial_tx_id,
            budget_bytes,
            used_bytes: 0,
            entries: LruMap::with_hasher(entry_cap, InternalBuildHasher::new()),
        }
    }

    #[inline]
    fn entry_cost(key_len: usize, val: &CachedValue) -> usize {
        key_len
            .saturating_add(val.value_bytes())
            .saturating_add(ENTRY_OVERHEAD_BYTES)
    }

    /// Upserts `(key, val)` while strictly maintaining `self.used_bytes <= self.budget_bytes`.
    /// If `key` already exists and the new entry exceeds `budget_bytes`, removes the old entry
    /// so stale bytes can NEVER remain resident after a commit/rollback.
    fn upsert(&mut self, key: &[u8], val: CachedValue) -> bool {
        if let Some(old) = self.entries.pop(key) {
            self.used_bytes = self.used_bytes.saturating_sub(old.cost_bytes);
        }
        let cost = Self::entry_cost(key.len(), &val);
        if self.budget_bytes == 0 || cost > self.budget_bytes {
            return false;
        }
        while self.used_bytes.saturating_add(cost) > self.budget_bytes {
            let Some((_, evicted)) = self.entries.pop_lru() else {
                break;
            };
            self.used_bytes = self.used_bytes.saturating_sub(evicted.cost_bytes);
        }
        let key_arc: Arc<[u8]> = Arc::from(key);
        let evicted = self.entries.push(
            key_arc,
            ShardEntry {
                value: val,
                cost_bytes: cost,
            },
        );
        if let Some((_, ev)) = evicted {
            self.used_bytes = self.used_bytes.saturating_sub(ev.cost_bytes);
        }
        self.used_bytes = self.used_bytes.saturating_add(cost);
        true
    }

    fn clear_at_tx(&mut self, tx_id: u64) {
        self.entries.clear();
        self.used_bytes = 0;
        self.committed_tx_id = tx_id;
    }
}

#[repr(align(64))]
struct PaddedShard(Mutex<CacheShard>);

/// 256-shard cache-line-padded positive/negative state cache governed by exact `commit_tx_id`
/// coherence (C1).
pub struct HotStateCache {
    shards: Box<[PaddedShard; NUM_SHARDS]>,
    hash_secret: [u64; 4],
    total_budget_bytes: usize,
    hits_present: AtomicU64,
    hits_absent: AtomicU64,
    misses: AtomicU64,
    stale_tx: AtomicU64,
    prefetch_accepted: AtomicU64,
    prefetch_discarded_stale: AtomicU64,
}

impl HotStateCache {
    /// Creates a new [`HotStateCache`] with total capacity `total_budget_bytes` split evenly
    /// across all 256 shards, initialized at `initial_tx_id`.
    #[must_use]
    pub fn with_capacity_bytes(total_budget_bytes: usize, initial_tx_id: u64) -> Self {
        let per_shard = total_budget_bytes / NUM_SHARDS;
        let shards = Box::new(std::array::from_fn(|_| {
            PaddedShard(Mutex::new(CacheShard::new(initial_tx_id, per_shard)))
        }));
        Self {
            shards,
            hash_secret: process_wyhash_secret(),
            total_budget_bytes: per_shard.saturating_mul(NUM_SHARDS),
            hits_present: AtomicU64::new(0),
            hits_absent: AtomicU64::new(0),
            misses: AtomicU64::new(0),
            stale_tx: AtomicU64::new(0),
            prefetch_accepted: AtomicU64::new(0),
            prefetch_discarded_stale: AtomicU64::new(0),
        }
    }

    /// Creates a new [`HotStateCache`] sized at [`DEFAULT_HOT_CACHE_BYTES`] (`512 MiB`).
    #[must_use]
    pub fn new(initial_tx_id: u64) -> Self {
        Self::with_capacity_bytes(DEFAULT_HOT_CACHE_BYTES, initial_tx_id)
    }

    /// Returns the shard index (`0..256`) that owns `key` using the process-randomized WyHash64.
    #[inline]
    #[must_use]
    pub fn shard_index_for_key(&self, key: &[u8]) -> usize {
        // Use top 8 bits so shard selection is uncorrelated with low-bit HashMap bucket indices.
        let h = WyHash64::hash_bytes_with_secret(key, self.hash_secret);
        (h >> 56) as usize
    }

    /// C1 Rule 5 — Version-checked read for a caller holding `FrontierView(view_tx_id)`.
    ///
    /// Returns [`CacheLookup::Hit`] ONLY when `shard.committed_tx_id == view_tx_id`; any mismatch
    /// returns [`CacheLookup::StaleTx`] so the caller reads its pinned snapshot instead.
    pub fn get_for_tx(&self, view_tx_id: u64, key: &[u8]) -> CacheLookup {
        let idx = self.shard_index_for_key(key);
        let mut shard = self.shards[idx].0.lock();
        if shard.committed_tx_id != view_tx_id {
            drop(shard);
            self.stale_tx.fetch_add(1, Ordering::Relaxed);
            return CacheLookup::StaleTx;
        }
        let lookup = match shard.entries.get(key) {
            Some(entry) => {
                let is_present = matches!(entry.value, CachedValue::Present(_));
                let val = entry.value.to_option_arc();
                (CacheLookup::Hit(val), Some(is_present))
            }
            None => (CacheLookup::Miss, None),
        };
        drop(shard);
        match lookup.1 {
            Some(true) => {
                self.hits_present.fetch_add(1, Ordering::Relaxed);
            }
            Some(false) => {
                self.hits_absent.fetch_add(1, Ordering::Relaxed);
            }
            None => {
                self.misses.fetch_add(1, Ordering::Relaxed);
            }
        }
        lookup.0
    }

    /// C1 Rule 4 — Stage-3 prefetcher fill.
    ///
    /// Discards the fill unconditionally (returning `false`) unless
    /// `snap_tx_id == shard.committed_tx_id` under the shard lock.
    pub fn try_prefetch_fill(&self, snap_tx_id: u64, key: &[u8], val: Option<&[u8]>) -> bool {
        let idx = self.shard_index_for_key(key);
        let mut shard = self.shards[idx].0.lock();
        if shard.committed_tx_id != snap_tx_id {
            drop(shard);
            self.prefetch_discarded_stale
                .fetch_add(1, Ordering::Relaxed);
            return false;
        }
        let cached = match val {
            Some(bytes) => CachedValue::Present(Arc::from(bytes)),
            None => CachedValue::Absent,
        };
        let stored = shard.upsert(key, cached);
        drop(shard);
        if stored {
            self.prefetch_accepted.fetch_add(1, Ordering::Relaxed);
        }
        stored
    }

    /// C1 Rules 2 & 3 — Single-writer commit update (called exclusively by Stage-5 flusher).
    ///
    /// Applies all `(key, Option<val>)` mutations in order and bumps `committed_tx_id = new_tx_id`
    /// across **ALL 256 shards** in ascending index order (`0..256`), including untouched shards.
    ///
    /// # Panics
    /// Panics if `new_tx_id` is not strictly greater than a shard's previous `committed_tx_id`.
    pub fn apply_commit<'a, I>(&self, new_tx_id: u64, mutations: I)
    where
        I: IntoIterator<Item = (&'a [u8], Option<&'a [u8]>)>,
    {
        self.apply_epoch_update(new_tx_id, mutations);
    }

    /// C1 Rules 2 & 3 — Single-writer rollback update (called exclusively by Stage 4 on `pop()`
    /// AFTER a full Stage-5 drain barrier).
    ///
    /// Replays inverse `(key, Option<val>)` mutations and bumps `committed_tx_id = new_tx_id`
    /// across **ALL 256 shards** in ascending index order (`0..256`).
    ///
    /// # Panics
    /// Panics if `new_tx_id` is not strictly greater than a shard's previous `committed_tx_id`.
    pub fn apply_rollback<'a, I>(&self, new_tx_id: u64, rb_mutations: I)
    where
        I: IntoIterator<Item = (&'a [u8], Option<&'a [u8]>)>,
    {
        self.apply_epoch_update(new_tx_id, rb_mutations);
    }

    fn apply_epoch_update<'a, I>(&self, new_tx_id: u64, mutations: I)
    where
        I: IntoIterator<Item = (&'a [u8], Option<&'a [u8]>)>,
    {
        type ShardMut<'b> = (&'b [u8], Option<&'b [u8]>);
        let mut per_shard: Vec<Vec<ShardMut<'a>>> = (0..NUM_SHARDS).map(|_| Vec::new()).collect();
        for (k, v) in mutations {
            let idx = self.shard_index_for_key(k);
            per_shard[idx].push((k, v));
        }
        for (idx, shard_muts) in per_shard.into_iter().enumerate() {
            let mut shard = self.shards[idx].0.lock();
            assert!(
                new_tx_id > shard.committed_tx_id,
                "HotStateCache C1 violation on shard {idx}: non-monotonic tx_id {new_tx_id} <= {}",
                shard.committed_tx_id
            );
            for (k, opt_v) in shard_muts {
                let cv = match opt_v {
                    Some(bytes) => CachedValue::Present(Arc::from(bytes)),
                    None => CachedValue::Absent,
                };
                let _ = shard.upsert(k, cv);
            }
            shard.committed_tx_id = new_tx_id;
        }
    }

    /// Clears all cached entries across all 256 shards and aligns every shard to `tx_id`.
    pub fn clear_at_tx(&self, tx_id: u64) {
        for padded in self.shards.iter() {
            let mut shard = padded.0.lock();
            assert!(
                tx_id >= shard.committed_tx_id,
                "HotStateCache clear_at_tx regressed tx_id {tx_id} < {}",
                shard.committed_tx_id
            );
            shard.clear_at_tx(tx_id);
        }
    }

    /// Returns the `committed_tx_id` of `shard_idx` (`0..256`).
    #[must_use]
    pub fn shard_tx_id(&self, shard_idx: usize) -> u64 {
        self.shards[shard_idx].0.lock().committed_tx_id
    }

    /// Returns `true` iff every one of the 256 shards currently has `committed_tx_id == tx_id`.
    #[must_use]
    pub fn all_shards_at_tx(&self, tx_id: u64) -> bool {
        self.shards
            .iter()
            .all(|s| s.0.lock().committed_tx_id == tx_id)
    }

    /// Returns total configured byte budget across all 256 shards.
    #[inline]
    #[must_use]
    pub fn capacity_bytes(&self) -> usize {
        self.total_budget_bytes
    }

    /// Returns total currently accounted byte usage across all 256 shards.
    #[must_use]
    pub fn used_bytes(&self) -> usize {
        self.shards.iter().map(|s| s.0.lock().used_bytes).sum()
    }

    /// Returns total resident entries (positive + negative) across all 256 shards.
    #[must_use]
    pub fn len(&self) -> usize {
        self.shards.iter().map(|s| s.0.lock().entries.len()).sum()
    }

    /// Returns `true` if all 256 shards hold zero entries.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Returns a snapshot of cumulative cache statistics.
    #[must_use]
    pub fn stats(&self) -> HotCacheStats {
        HotCacheStats {
            hits_present: self.hits_present.load(Ordering::Relaxed),
            hits_absent: self.hits_absent.load(Ordering::Relaxed),
            misses: self.misses.load(Ordering::Relaxed),
            stale_tx: self.stale_tx.load(Ordering::Relaxed),
            prefetch_accepted: self.prefetch_accepted.load(Ordering::Relaxed),
            prefetch_discarded_stale: self.prefetch_discarded_stale.load(Ordering::Relaxed),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;
    use std::sync::atomic::AtomicBool;
    use zenon_testkit::{check_prop, prop_assert, prop_assert_eq};

    #[test]
    fn c1_all_256_shards_bumped_on_commit_and_rollback() {
        let cache = HotStateCache::with_capacity_bytes(256 * 4096, 1);
        assert!(cache.all_shards_at_tx(1));

        // Commit mutating only ONE key MUST still bump all 256 shards to tx_id = 2.
        cache.apply_commit(2, [(b"only-one-key".as_slice(), Some(b"v1".as_slice()))]);
        assert!(cache.all_shards_at_tx(2));

        // Reader pinned at old tx_id = 1 sees StaleTx on BOTH touched AND untouched shards!
        assert_eq!(cache.get_for_tx(1, b"only-one-key"), CacheLookup::StaleTx);
        assert_eq!(cache.get_for_tx(1, b"untouched-key"), CacheLookup::StaleTx);

        // Reader at tx_id = 2 sees Present on touched key and Miss on untouched key.
        assert_eq!(
            cache.get_for_tx(2, b"only-one-key"),
            CacheLookup::Hit(Some(Arc::from(b"v1".as_slice())))
        );
        assert_eq!(cache.get_for_tx(2, b"untouched-key"), CacheLookup::Miss);

        // Stale prefetcher at tx_id = 1 is discarded; matching prefetcher at tx_id = 2 succeeds.
        assert!(!cache.try_prefetch_fill(1, b"untouched-key", Some(b"stale")));
        assert_eq!(cache.get_for_tx(2, b"untouched-key"), CacheLookup::Miss);
        assert!(cache.try_prefetch_fill(2, b"untouched-key", None));
        assert_eq!(
            cache.get_for_tx(2, b"untouched-key"),
            CacheLookup::Hit(None)
        );

        // Rollback bumps ALL 256 shards to tx_id = 3 (NEVER reuses tx_id = 1!).
        cache.apply_rollback(3, [(b"only-one-key".as_slice(), None)]);
        assert!(cache.all_shards_at_tx(3));
        assert_eq!(cache.get_for_tx(2, b"only-one-key"), CacheLookup::StaleTx);
        assert_eq!(cache.get_for_tx(2, b"untouched-key"), CacheLookup::StaleTx);
        assert_eq!(cache.get_for_tx(3, b"only-one-key"), CacheLookup::Hit(None));
        // Untouched key that was cached at tx 2 remains validly cached at tx 3 because
        // rollback did not modify it.
        assert_eq!(
            cache.get_for_tx(3, b"untouched-key"),
            CacheLookup::Hit(None)
        );
    }

    #[test]
    fn oversize_commit_evicts_stale_resident_entry() {
        // 256 bytes per shard.
        let cache = HotStateCache::with_capacity_bytes(NUM_SHARDS * 256, 0);
        cache.apply_commit(1, [(b"k".as_slice(), Some(b"small".as_slice()))]);
        assert_eq!(
            cache.get_for_tx(1, b"k"),
            CacheLookup::Hit(Some(Arc::from(b"small".as_slice())))
        );

        // Commit updates `k` to a 512-byte value (> 256-byte shard budget).
        // Old value MUST be evicted rather than left stale!
        let big = vec![0xab; 512];
        cache.apply_commit(2, [(b"k".as_slice(), Some(big.as_slice()))]);
        assert_eq!(cache.get_for_tx(2, b"k"), CacheLookup::Miss);
        assert!(cache.used_bytes() <= cache.capacity_bytes());
    }

    #[test]
    fn budget_eviction_and_zero_capacity_mode() {
        let disabled = HotStateCache::with_capacity_bytes(0, 5);
        assert!(!disabled.try_prefetch_fill(5, b"a", Some(b"b")));
        assert_eq!(disabled.get_for_tx(5, b"a"), CacheLookup::Miss);
        disabled.apply_commit(6, [(b"a".as_slice(), Some(b"b".as_slice()))]);
        assert!(disabled.all_shards_at_tx(6));
        assert_eq!(disabled.get_for_tx(5, b"a"), CacheLookup::StaleTx);
        assert_eq!(disabled.get_for_tx(6, b"a"), CacheLookup::Miss);

        // Tight shard budget: verify LRU eviction keeps used_bytes <= capacity_bytes.
        let tight = HotStateCache::with_capacity_bytes(NUM_SHARDS * 200, 1);
        for i in 0u32..500 {
            let k = i.to_be_bytes();
            let v = [i as u8; 32];
            let _ = tight.try_prefetch_fill(1, &k, Some(&v));
        }
        assert!(tight.used_bytes() <= tight.capacity_bytes());
        assert!(!tight.is_empty());
    }

    #[test]
    fn c1_concurrent_readers_prefetchers_and_writer_zero_torn_reads() {
        use zenon_common::atomic_view::AtomicView;

        struct World {
            tx_id: u64,
            state: BTreeMap<Vec<u8>, Vec<u8>>,
        }

        let cache = Arc::new(HotStateCache::with_capacity_bytes(NUM_SHARDS * 4096, 1));
        let keys: Arc<Vec<Vec<u8>>> = Arc::new(
            (0u32..64)
                .map(|i| format!("key-{i:04}").into_bytes())
                .collect(),
        );

        let mut init_state = BTreeMap::new();
        for k in keys.iter() {
            init_state.insert(k.clone(), b"epoch-1".to_vec());
        }
        let view = Arc::new(AtomicView::new(Arc::new(World {
            tx_id: 1,
            state: init_state,
        })));
        let stop = Arc::new(AtomicBool::new(false));

        // 4 concurrent reader threads asserting EVERY cache Hit matches their pinned World!
        let mut handles = Vec::new();
        for tid in 0..4usize {
            let c = Arc::clone(&cache);
            let v = Arc::clone(&view);
            let ks = Arc::clone(&keys);
            let s = Arc::clone(&stop);
            handles.push(std::thread::spawn(move || {
                let mut iter = 0usize;
                while !s.load(Ordering::Acquire) {
                    let snap = v.load();
                    let k = &ks[(iter + tid) % ks.len()];
                    match c.get_for_tx(snap.tx_id, k) {
                        CacheLookup::Hit(got) => {
                            let expected = snap.state.get(k).map(|b| b.as_slice());
                            assert_eq!(
                                got.as_deref(),
                                expected,
                                "C1 TORN READ at tx_id={} for key {:?}",
                                snap.tx_id,
                                k
                            );
                        }
                        CacheLookup::Miss | CacheLookup::StaleTx => {}
                    }
                    iter = iter.wrapping_add(1);
                }
            }));
        }

        // 2 concurrent Stage-3 prefetcher threads filling from their pinned World snapshots.
        for tid in 0..2usize {
            let c = Arc::clone(&cache);
            let v = Arc::clone(&view);
            let ks = Arc::clone(&keys);
            let s = Arc::clone(&stop);
            handles.push(std::thread::spawn(move || {
                let mut iter = 0usize;
                while !s.load(Ordering::Acquire) {
                    let snap = v.load();
                    let k = &ks[(iter * 7 + tid) % ks.len()];
                    let val = snap.state.get(k).map(|b| b.as_slice());
                    let _ = c.try_prefetch_fill(snap.tx_id, k, val);
                    iter = iter.wrapping_add(1);
                }
            }));
        }

        // Single writer advancing tx_id = 2..=300 (mixing commits & deletes & rollbacks).
        let mut cur_state = view.load().state.clone();
        for tx in 2u64..=300 {
            let mut batch_owned: Vec<(Vec<u8>, Option<Vec<u8>>)> = Vec::new();
            for j in 0..6 {
                let k = keys[((tx as usize) * 5 + j) % keys.len()].clone();
                if (tx + j as u64).is_multiple_of(3) {
                    cur_state.remove(&k);
                    batch_owned.push((k, None));
                } else {
                    let v = format!("epoch-{tx}-{j}").into_bytes();
                    cur_state.insert(k.clone(), v.clone());
                    batch_owned.push((k, Some(v)));
                }
            }
            let refs = batch_owned
                .iter()
                .map(|(k, v)| (k.as_slice(), v.as_deref()));
            if tx % 17 == 0 {
                cache.apply_rollback(tx, refs);
            } else {
                cache.apply_commit(tx, refs);
            }
            // Publish AtomicView STRICTLY AFTER all 256 shards reach `tx`.
            view.store(Arc::new(World {
                tx_id: tx,
                state: cur_state.clone(),
            }));
        }

        stop.store(true, Ordering::Release);
        for h in handles {
            h.join().expect("worker thread panicked");
        }
        assert!(cache.all_shards_at_tx(300));
    }

    #[test]
    fn prop_c1_hot_cache_matches_reference_model() {
        check_prop("c1_hot_cache_model_equivalence", |g| {
            let shard_budget = g.range_usize(128..=1024);
            let cache = HotStateCache::with_capacity_bytes(NUM_SHARDS * shard_budget, 0);
            let mut history: Vec<BTreeMap<Vec<u8>, Vec<u8>>> = vec![BTreeMap::new()];
            let key_pool: Vec<Vec<u8>> = (0u8..12).map(|i| vec![0x03, i]).collect();

            let steps = g.range_usize(1..=40);
            for _ in 0..steps {
                let cur_tx = (history.len() - 1) as u64;
                match g.range_usize(0..=3) {
                    0 => {
                        // Commit new tx_id with random puts/deletes.
                        let mut next = history.last().unwrap().clone();
                        let n = g.range_usize(0..=5);
                        let mut muts = Vec::with_capacity(n);
                        for _ in 0..n {
                            let k = key_pool[g.choose_index(key_pool.len())].clone();
                            if g.bool() {
                                let v = g.bytes(0..=40);
                                next.insert(k.clone(), v.clone());
                                muts.push((k, Some(v)));
                            } else {
                                next.remove(&k);
                                muts.push((k, None));
                            }
                        }
                        let new_tx = cur_tx + 1;
                        cache.apply_commit(
                            new_tx,
                            muts.iter().map(|(k, v)| (k.as_slice(), v.as_deref())),
                        );
                        history.push(next);
                        prop_assert!(cache.all_shards_at_tx(new_tx));
                    }
                    1 => {
                        // Prefetch at arbitrary historical tx_id (stale or current).
                        let snap_tx = g.range_u64(0..=cur_tx);
                        let k = &key_pool[g.choose_index(key_pool.len())];
                        let val = history[snap_tx as usize].get(k).map(|v| v.as_slice());
                        let accepted = cache.try_prefetch_fill(snap_tx, k, val);
                        if snap_tx != cur_tx {
                            prop_assert!(!accepted, "stale prefetch must be discarded");
                        }
                    }
                    2 => {
                        // Read at arbitrary tx_id: stale MUST return StaleTx; current Hit MUST match model.
                        let view_tx = g.range_u64(0..=cur_tx);
                        let k = &key_pool[g.choose_index(key_pool.len())];
                        match cache.get_for_tx(view_tx, k) {
                            CacheLookup::StaleTx => {
                                prop_assert!(view_tx != cur_tx);
                            }
                            CacheLookup::Hit(got) => {
                                prop_assert_eq!(view_tx, cur_tx);
                                let expected =
                                    history[cur_tx as usize].get(k).map(|v| v.as_slice());
                                prop_assert_eq!(got.as_deref(), expected);
                            }
                            CacheLookup::Miss => {
                                prop_assert_eq!(view_tx, cur_tx);
                            }
                        }
                    }
                    _ => {
                        // Simulated rollback to an earlier state with strictly monotonic new_tx!
                        if history.len() >= 2 {
                            let target = g.range_usize(0..=(history.len() - 2));
                            let target_state = history[target].clone();
                            let prev_state = history.last().unwrap();
                            let mut rb = Vec::new();
                            for k in &key_pool {
                                let old_v = prev_state.get(k);
                                let new_v = target_state.get(k);
                                if old_v != new_v {
                                    rb.push((k.clone(), new_v.cloned()));
                                }
                            }
                            let new_tx = cur_tx + 1;
                            cache.apply_rollback(
                                new_tx,
                                rb.iter().map(|(k, v)| (k.as_slice(), v.as_deref())),
                            );
                            history.push(target_state);
                            prop_assert!(cache.all_shards_at_tx(new_tx));
                        }
                    }
                }
                prop_assert!(cache.used_bytes() <= cache.capacity_bytes());
            }
            Ok(())
        });
    }
}
