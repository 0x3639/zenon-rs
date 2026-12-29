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

/// Default total memory budget, as in go-zenon-v1 (`DefaultNodeHotCacheBytes`). A sync of the
/// chain is no faster with more.
pub const DEFAULT_HOT_CACHE_BYTES: usize = 32 * 1024 * 1024;

/// What the key and the value of an entry take together, on average, for which a shard has slots.
/// When they take more, there are fewer entries than slots.
const USUAL_PAYLOAD_BYTES: usize = 96;

/// The most slots of a shard, 16.7 million in all: twice as many as the state of the main network has
/// mutable keys. A larger budget is for the keys and values.
const MAX_SHARD_SLOTS: usize = 1 << 16;

/// What an `Arc<[u8]>` of `len` bytes takes on the heap: two counters before it, and what the
/// allocator adds (glibc 8 bytes) and rounds up to (16).
const fn allocated(len: usize) -> usize {
    (16 + len + 8).next_multiple_of(16)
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
    /// What it takes on the heap.
    #[inline]
    fn allocated(&self) -> usize {
        match self {
            Self::Present(b) => allocated(b.len()),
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

type Entries = LruMap<Arc<[u8]>, CachedValue, InternalBuildHasher>;

struct CacheShard {
    committed_tx_id: u64,
    entries: Entries,
    /// What `entries` allocated for its slots, all at once.
    slot_bytes: usize,
    /// What the keys and values take.
    payload_bytes: usize,
    /// The rest of the budget.
    max_payload_bytes: usize,
}

impl CacheShard {
    /// A shard that takes `budget_bytes` at most, with everything that belongs to it.
    fn new(initial_tx_id: u64, budget_bytes: usize) -> Self {
        let slots = Self::slots_for(budget_bytes);
        let slot_bytes = Entries::bytes_for_slots(slots);
        Self {
            committed_tx_id: initial_tx_id,
            entries: LruMap::with_all_slots(slots, InternalBuildHasher::new()),
            slot_bytes,
            payload_bytes: 0,
            max_payload_bytes: if slots == 0 {
                0
            } else {
                budget_bytes - slot_bytes
            },
        }
    }

    /// The most entries with [`USUAL_PAYLOAD_BYTES`] that fit in `budget_bytes`, up to
    /// [`MAX_SHARD_SLOTS`].
    fn slots_for(budget_bytes: usize) -> usize {
        let fits = |slots: usize| {
            Entries::bytes_for_slots(slots) + slots * USUAL_PAYLOAD_BYTES <= budget_bytes
        };
        let most = (budget_bytes / USUAL_PAYLOAD_BYTES).min(MAX_SHARD_SLOTS);
        let (mut fit, mut too_many) = (0, most + 1);
        while too_many - fit > 1 {
            let slots = fit + (too_many - fit) / 2;
            if fits(slots) {
                fit = slots;
            } else {
                too_many = slots;
            }
        }
        fit
    }

    /// Puts `val` under `key`, and drops what was used least recently to make room. When it does
    /// not fit alone nothing stays under `key`, so that no reader finds what was there before.
    fn upsert(&mut self, key: &[u8], val: CachedValue) -> bool {
        let key_bytes = allocated(key.len());
        if key_bytes + val.allocated() > self.max_payload_bytes {
            if let Some(old) = self.entries.pop(key) {
                self.payload_bytes -= key_bytes + old.allocated();
            }
            return false;
        }
        self.payload_bytes += val.allocated();
        if let Some(old) = self.entries.get_mut(key) {
            self.payload_bytes -= std::mem::replace(old, val).allocated();
        } else {
            self.payload_bytes += key_bytes;
            if let Some((key, val)) = self.entries.push(Arc::from(key), val) {
                self.payload_bytes -= allocated(key.len()) + val.allocated();
            }
        }
        while self.payload_bytes > self.max_payload_bytes {
            let Some((key, val)) = self.entries.pop_lru() else {
                break;
            };
            self.payload_bytes -= allocated(key.len()) + val.allocated();
        }
        true
    }

    fn clear_at_tx(&mut self, tx_id: u64) {
        self.entries.clear();
        self.payload_bytes = 0;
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

    /// Creates a new [`HotStateCache`] sized at [`DEFAULT_HOT_CACHE_BYTES`].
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
            Some(value) => {
                let is_present = matches!(value, CachedValue::Present(_));
                (CacheLookup::Hit(value.to_option_arc()), Some(is_present))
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

    /// What all 256 shards take on the heap, the slots without an entry included.
    #[must_use]
    pub fn used_bytes(&self) -> usize {
        let shards = self.shards.iter().map(|s| s.0.lock());
        shards.map(|s| s.slot_bytes + s.payload_bytes).sum()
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

    /// Slots and payload of each shard are within its budget, and what it says of its payload is
    /// the sum of what it holds.
    #[track_caller]
    fn check_bytes(cache: &HotStateCache) {
        let per_shard = cache.capacity_bytes() / NUM_SHARDS;
        let mut used = 0;
        for shard in cache.shards.iter() {
            let shard = shard.0.lock();
            let entries = shard.entries.iter();
            let payload: usize = entries
                .map(|(k, v)| allocated(k.len()) + v.allocated())
                .sum();
            assert_eq!(shard.payload_bytes, payload);
            assert_eq!(
                shard.slot_bytes,
                Entries::bytes_for_slots(shard.entries.cap())
            );
            assert!(shard.slot_bytes + payload <= per_shard);
            used += shard.slot_bytes + payload;
        }
        assert_eq!(cache.used_bytes(), used);
    }

    /// Whatever the size of what comes in, the cache stays within its budget with its tables, and
    /// uses most of it when entries have their usual size.
    #[test]
    fn budget_covers_slots_and_payload() {
        for (value_len, least_percent) in [(0, 60), (24, 85), (48, 85), (1_000, 85)] {
            let cache = HotStateCache::with_capacity_bytes(16 * 1024 * 1024, 0);
            for i in 0u32..250_000 {
                let key = [i.to_be_bytes().as_slice(), &[7; 18]].concat();
                let val = (value_len > 0).then(|| vec![3; value_len]);
                assert!(cache.try_prefetch_fill(0, &key, val.as_deref()));
            }
            check_bytes(&cache);
            let percent = cache.used_bytes() * 100 / cache.capacity_bytes();
            assert!(percent >= least_percent, "{value_len}: {percent}");
            if value_len == 24 {
                // Key and value take what a slot has room for.
                let caps = cache.shards.iter().map(|s| s.0.lock().entries.cap());
                assert!(cache.len() * 100 >= caps.sum::<usize>() * 98);
            }
            cache.clear_at_tx(1);
            check_bytes(&cache);
        }
    }

    /// The largest `HotCacheBytes` that go-zenon-v1 takes does not allocate slots for all of it.
    #[test]
    fn slots_have_a_limit() {
        let cache = HotStateCache::with_capacity_bytes(i64::MAX as usize, 0);
        assert!(cache.used_bytes() < 4 << 30);
        assert!(cache.try_prefetch_fill(0, b"k", Some(&[7; 100_000])));
        check_bytes(&cache);
    }

    #[test]
    fn oversize_commit_evicts_stale_resident_entry() {
        // 1 KiB per shard.
        let cache = HotStateCache::with_capacity_bytes(NUM_SHARDS * 1024, 0);
        cache.apply_commit(1, [(b"k".as_slice(), Some(b"small".as_slice()))]);
        assert_eq!(
            cache.get_for_tx(1, b"k"),
            CacheLookup::Hit(Some(Arc::from(b"small".as_slice())))
        );

        // Commit updates `k` to a 1 KiB value, which leaves no room for the slots of its shard.
        // Old value MUST be evicted rather than left stale!
        let big = vec![0xab; 1024];
        cache.apply_commit(2, [(b"k".as_slice(), Some(big.as_slice()))]);
        assert_eq!(cache.get_for_tx(2, b"k"), CacheLookup::Miss);
        check_bytes(&cache);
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
        let tight = HotStateCache::with_capacity_bytes(NUM_SHARDS * 512, 1);
        for i in 0u32..5_000 {
            let k = i.to_be_bytes();
            let v = [i as u8; 32];
            let _ = tight.try_prefetch_fill(1, &k, Some(&v));
        }
        check_bytes(&tight);
        assert!((NUM_SHARDS..5_000).contains(&tight.len()));

        // Too little for a single slot.
        let nothing = HotStateCache::with_capacity_bytes(NUM_SHARDS * 200, 1);
        assert!(!nothing.try_prefetch_fill(1, b"a", None));
        assert_eq!((nothing.len(), nothing.used_bytes()), (0, 0));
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
            let shard_budget = g.range_usize(300..=2048);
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
                check_bytes(&cache);
            }
            Ok(())
        });
    }
}
