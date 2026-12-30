//! B3 + C1 Stage-5 double-buffered FIFO flusher, [`FrontierView`], [`StagedBatchView`],
//! [`FinalityWatermark`], and [`VersionedStore`].
//!
//! Decouples disk `fdatasync` from Stage 4's serial execution thread while guaranteeing:
//! - Exact Stage-4 visibility (`FlatOverlay -> B_staging -> B_frozen -> HotStateCache[T] -> Snapshot[T] + HeightLog`)
//!   across all three domains (`NomState`, `ChainCache` + `ChainCacheRb`, `Consensus`).
//! - Strict C1 `commit_tx_id` lockstep across all 256 `HotStateCache` shards and `AtomicView<FrontierView>`.
//! - Crash-safe commit order (`HeightLog` `fdatasync` -> atomic `redb` `Durability::Immediate` -> `HotStateCache` -> `AtomicView`)
//!   and crash-safe `pop_to` order (`FinalityWatermark` -> `drain()` -> atomic `redb` rollback `fdatasync` -> `HeightLog::pop_above` -> `HotStateCache` -> `RollbackCache::purge` -> `AtomicView`).

use std::cmp::Ordering;
use std::collections::BTreeMap;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering as AtomicOrdering};
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use zenon_common::atomic_view::AtomicView;
use zenon_common::storage::{
    map_range, read_range_over, KvEntries, KvError, KvIter as StorageKvIter, KvWrites,
};
use zenon_common::sync::RwLock;
use zenon_common::types::{deserialize_hash_height, Hash, HashHeight};

use crate::engine::{
    prefix_upper_bound, KvIter, MemEngine, RedbEngine, StateBackend, StateSnapshot, TableId,
    TableWrite, WriteBatch, COMMIT_TX_ID_KEY,
};
use crate::error::StoreError;
use crate::height_log::{HeightLog, HeightLogConfig, HeightLogPin, HeightRecordRef};
use crate::historical::{apply_patch_without_override, DeltaMap, HistoricalView, RollbackCache};
use crate::hot_cache::{CacheLookup, HotStateCache, DEFAULT_HOT_CACHE_BYTES};
use crate::overlay::{decode_cache_value, encode_cache_value, MergedKvIter, PeekBothEnds};
use crate::patch::Patch;
use crate::write_once::{
    is_write_once_key, range_may_overlap_write_once, WriteOnceManifest, WriteOnceSnapshot,
    WriteOnceStore, WO_MANIFEST_META_KEY,
};

/// Bookkeeping key holding the latest frontier [`HashHeight`] protobuf (`[0x00]`).
pub const FRONTIER_IDENTIFIER_KEY: &[u8] = &[0x00];

/// Bookkeeping prefix mapping `hash[32] -> be_u64(height)` (`[0x01]`).
pub const HEIGHT_BY_HASH_PREFIX: &[u8] = &[0x01];

/// Bookkeeping prefix mapping `be_u64(height) -> serialized MomentumProto` (`[0x02]`).
pub const ENTRY_BY_HEIGHT_PREFIX: &[u8] = &[0x02];

/// Rolling retention window of per-height `ChainCacheRb` rollback patches (`100` heights).
pub const CHAIN_CACHE_ROLLBACK_WINDOW: u64 = 100;

/// Default Stage-5 batch flush count target (`4096`, calibrated from the Phase 1b tip-scale
/// benchmark suite and bounded by [`DEFAULT_FLUSH_MAX_STAGED_BYTES`]).
pub const DEFAULT_FLUSH_MAX_COUNT: usize = 4096;

/// Default hard staging byte cap (`64 MiB`), bounding `B_staging + B_frozen <= 128 MiB`.
pub const DEFAULT_FLUSH_MAX_STAGED_BYTES: usize = 64 * 1024 * 1024;

/// Default maximum wall-clock age target of the oldest staged momentum before flushing (`250 ms`).
pub const DEFAULT_FLUSH_MAX_AGE: Duration = Duration::from_millis(250);

/// Default `redb` page cache size, that of the block cache of go-zenon-v1
/// (`DefaultNodeSharedCacheBytes`).
pub const DEFAULT_REDB_CACHE_BYTES: usize = 160 * 1024 * 1024;

/// Rows per commit while the chain cache is deleted (about 3 MiB of keys).
const CLEAR_CHAIN_CACHE_ROWS: usize = 65_536;

/// Builds `[0x01] || hash[32]` (`height_by_hash` bookkeeping key).
#[inline]
#[must_use]
pub fn height_by_hash_key(hash: Hash) -> [u8; 33] {
    let mut k = [0u8; 33];
    k[0] = HEIGHT_BY_HASH_PREFIX[0];
    k[1..33].copy_from_slice(hash.as_bytes());
    k
}

/// Builds `[0x02] || be_u64(height)` (`entry_by_height` momentum bookkeeping key).
#[inline]
#[must_use]
pub fn entry_by_height_key(height: u64) -> [u8; 9] {
    let mut k = [0u8; 9];
    k[0] = ENTRY_BY_HEIGHT_PREFIX[0];
    k[1..9].copy_from_slice(&height.to_be_bytes());
    k
}

/// Parses `[0x02] || be_u64(height)` (exact 9-byte key) into `Some(height)`.
#[inline]
#[must_use]
pub fn parse_entry_by_height_key(key: &[u8]) -> Option<u64> {
    if key.len() == 9 && key[0] == ENTRY_BY_HEIGHT_PREFIX[0] {
        let mut arr = [0u8; 8];
        arr.copy_from_slice(&key[1..9]);
        Some(u64::from_be_bytes(arr))
    } else {
        None
    }
}

/// Builds `be_u64(height)` key for `TableId::ChainCacheRb`.
#[inline]
#[must_use]
pub fn chain_cache_rb_key(height: u64) -> [u8; 8] {
    height.to_be_bytes()
}

/// Reads the frontier [`HashHeight`] stored at `NomState[[0x00]]` (`HashHeight::ZERO` if absent).
pub fn read_frontier_from_snapshot(snap: &dyn StateSnapshot) -> Result<HashHeight, StoreError> {
    match snap.get(TableId::NomState, FRONTIER_IDENTIFIER_KEY)? {
        None => Ok(HashHeight::ZERO),
        Some(raw) => deserialize_hash_height(&raw).map_err(|e| {
            StoreError::Corrupt(format!("corrupt frontier HashHeight at [0x00]: {e}"))
        }),
    }
}

// ---------------------------------------------------------------------------
// FinalityWatermark: Monotonic floor preventing reorgs below finalized height
// ---------------------------------------------------------------------------

/// Monotonic finality height guard (default `0`, never raised in production unless explicitly set).
///
/// Any `pop_to(target_height)` with `target_height < finalized_height` is rejected with
/// [`StoreError::Finalized`].
#[derive(Debug, Default)]
pub struct FinalityWatermark {
    finalized_height: AtomicU64,
}

impl FinalityWatermark {
    /// Creates a new watermark initialized to `0` (all reorgs allowed until raised).
    #[inline]
    #[must_use]
    pub const fn new() -> Self {
        Self {
            finalized_height: AtomicU64::new(0),
        }
    }

    /// Returns the current finalized height floor.
    #[inline]
    #[must_use]
    pub fn get(&self) -> u64 {
        self.finalized_height.load(AtomicOrdering::Acquire)
    }

    /// Monotonically advances the finalized floor to `max(current, height)`.
    #[inline]
    pub fn advance(&self, height: u64) -> u64 {
        self.finalized_height
            .fetch_max(height, AtomicOrdering::AcqRel)
            .max(height)
    }

    /// Rejects any rollback whose `target_height` falls below the finalized height.
    #[inline]
    pub fn check_pop(&self, target_height: u64) -> Result<(), StoreError> {
        let finalized = self.get();
        if target_height < finalized {
            Err(StoreError::Finalized {
                requested: target_height,
                finalized,
            })
        } else {
            Ok(())
        }
    }
}

// ---------------------------------------------------------------------------
// HeightLogRangeIter + TwoWayKvIter for transparent [0x02]||h range scanning
// ---------------------------------------------------------------------------

/// Computes the exact inclusive height range `[h_lo, h_hi]` within `1..=max_height` whose
/// `[0x02] || be_u64(h)` keys fall inside `[start, end)` (`end.is_empty()` = unbounded).
pub(crate) fn compute_height_range(
    start: &[u8],
    end: &[u8],
    max_height: u64,
) -> Option<(u64, u64)> {
    if max_height == 0 {
        return None;
    }
    let min_key = entry_by_height_key(1);
    let max_key = entry_by_height_key(max_height);

    if start > max_key.as_slice() {
        return None;
    }
    if !end.is_empty() && end <= min_key.as_slice() {
        return None;
    }

    let h_lo = if start <= min_key.as_slice() {
        1
    } else {
        debug_assert_eq!(start[0], ENTRY_BY_HEIGHT_PREFIX[0]);
        let mut padded = [0u8; 8];
        let copy_len = (start.len() - 1).min(8);
        padded[..copy_len].copy_from_slice(&start[1..1 + copy_len]);
        let raw = u64::from_be_bytes(padded);
        if start.len() > 9 {
            raw.checked_add(1)?
        } else {
            raw.max(1)
        }
    };

    let h_hi = if end.is_empty() || end > max_key.as_slice() {
        max_height
    } else {
        debug_assert_eq!(end[0], ENTRY_BY_HEIGHT_PREFIX[0]);
        let mut padded = [0u8; 8];
        let copy_len = (end.len() - 1).min(8);
        padded[..copy_len].copy_from_slice(&end[1..1 + copy_len]);
        let raw = u64::from_be_bytes(padded);
        if end.len() > 9 {
            raw.min(max_height)
        } else {
            raw.checked_sub(1)?.min(max_height)
        }
    };

    if h_lo <= h_hi {
        Some((h_lo, h_hi))
    } else {
        None
    }
}

struct HeightLogRangeIter {
    height_log: Arc<HeightLog>,
    pin: HeightLogPin,
    next_lo: u64,
    next_hi: u64,
    exhausted: bool,
}

impl HeightLogRangeIter {
    fn new(height_log: Arc<HeightLog>, pin: HeightLogPin, lo: u64, hi: u64) -> Self {
        Self {
            height_log,
            pin,
            next_lo: lo,
            next_hi: hi,
            exhausted: lo > hi,
        }
    }

    fn read_entry(&self, h: u64) -> Result<(Vec<u8>, Vec<u8>), StoreError> {
        let mom = self.height_log.read_momentum_at(&self.pin, h)?;
        Ok((entry_by_height_key(h).to_vec(), mom))
    }
}

impl Iterator for HeightLogRangeIter {
    type Item = Result<(Vec<u8>, Vec<u8>), StoreError>;

    fn next(&mut self) -> Option<Self::Item> {
        if self.exhausted {
            return None;
        }
        let h = self.next_lo;
        if self.next_lo == self.next_hi {
            self.exhausted = true;
        } else {
            self.next_lo += 1;
        }
        Some(self.read_entry(h))
    }
}

impl DoubleEndedIterator for HeightLogRangeIter {
    fn next_back(&mut self) -> Option<Self::Item> {
        if self.exhausted {
            return None;
        }
        let h = self.next_hi;
        if self.next_hi == self.next_lo {
            self.exhausted = true;
        } else {
            self.next_hi -= 1;
        }
        Some(self.read_entry(h))
    }
}

/// Lazy bidirectional merge of two disjoint/precedence-ordered [`KvIter`]s (`primary` wins on tie).
struct TwoWayKvIter {
    primary: PeekBothEnds,
    secondary: PeekBothEnds,
}

impl TwoWayKvIter {
    fn new(primary: KvIter, secondary: KvIter) -> Self {
        Self {
            primary: PeekBothEnds::new(primary),
            secondary: PeekBothEnds::new(secondary),
        }
    }
}

impl Iterator for TwoWayKvIter {
    type Item = Result<(Vec<u8>, Vec<u8>), StoreError>;

    fn next(&mut self) -> Option<Self::Item> {
        let p_key = match self.primary.peek_front() {
            None => return self.secondary.next_front(),
            Some(Err(_)) => return self.primary.next_front(),
            Some(Ok((k, _))) => k.as_slice(),
        };
        let s_key = match self.secondary.peek_front() {
            None => return self.primary.next_front(),
            Some(Err(_)) => return self.secondary.next_front(),
            Some(Ok((k, _))) => k.as_slice(),
        };
        match p_key.cmp(s_key) {
            Ordering::Less => self.primary.next_front(),
            Ordering::Greater => self.secondary.next_front(),
            Ordering::Equal => {
                let _ = self.secondary.next_front();
                self.primary.next_front()
            }
        }
    }
}

impl DoubleEndedIterator for TwoWayKvIter {
    fn next_back(&mut self) -> Option<Self::Item> {
        let p_key = match self.primary.peek_back() {
            None => return self.secondary.next_back_item(),
            Some(Err(_)) => return self.primary.next_back_item(),
            Some(Ok((k, _))) => k.as_slice(),
        };
        let s_key = match self.secondary.peek_back() {
            None => return self.primary.next_back_item(),
            Some(Err(_)) => return self.secondary.next_back_item(),
            Some(Ok((k, _))) => k.as_slice(),
        };
        match p_key.cmp(s_key) {
            Ordering::Greater => self.primary.next_back_item(),
            Ordering::Less => self.secondary.next_back_item(),
            Ordering::Equal => {
                let _ = self.secondary.next_back_item();
                self.primary.next_back_item()
            }
        }
    }
}

/// Decodes `[0x01]` presence tags from a raw `TableId::ChainCache` [`KvIter`].
struct DecodedCacheIter {
    inner: KvIter,
}

impl DecodedCacheIter {
    fn decode_item(
        item: Result<(Vec<u8>, Vec<u8>), StoreError>,
    ) -> Result<(Vec<u8>, Vec<u8>), StoreError> {
        let (k, raw) = item?;
        let logical = decode_cache_value(&raw)?.to_vec();
        Ok((k, logical))
    }
}

impl Iterator for DecodedCacheIter {
    type Item = Result<(Vec<u8>, Vec<u8>), StoreError>;

    fn next(&mut self) -> Option<Self::Item> {
        self.inner.next().map(Self::decode_item)
    }
}

impl DoubleEndedIterator for DecodedCacheIter {
    fn next_back(&mut self) -> Option<Self::Item> {
        self.inner.next_back().map(Self::decode_item)
    }
}

/// Wraps any [`KvIter`] so every step checks whether the backing [`VersionedStore`] or
/// [`HeightLog`] was closed via `stop()` / `Drop`, yielding `Err(StoreError::Closed)` immediately
/// once revoked (B2).
struct RevocableKvIter {
    inner: KvIter,
    closed: Arc<AtomicBool>,
    height_log: Arc<HeightLog>,
    revoked_emitted: bool,
}

impl RevocableKvIter {
    fn new(inner: KvIter, closed: Arc<AtomicBool>, height_log: Arc<HeightLog>) -> Self {
        Self {
            inner,
            closed,
            height_log,
            revoked_emitted: false,
        }
    }

    #[inline]
    fn is_closed(&self) -> bool {
        self.closed.load(AtomicOrdering::Acquire) || self.height_log.is_closed()
    }
}

impl Iterator for RevocableKvIter {
    type Item = Result<(Vec<u8>, Vec<u8>), StoreError>;

    fn next(&mut self) -> Option<Self::Item> {
        if self.revoked_emitted {
            return None;
        }
        if self.is_closed() {
            self.revoked_emitted = true;
            return Some(Err(StoreError::Closed));
        }
        let item = self.inner.next()?;
        if self.is_closed() {
            self.revoked_emitted = true;
            return Some(Err(StoreError::Closed));
        }
        Some(item)
    }
}

impl DoubleEndedIterator for RevocableKvIter {
    fn next_back(&mut self) -> Option<Self::Item> {
        if self.revoked_emitted {
            return None;
        }
        if self.is_closed() {
            self.revoked_emitted = true;
            return Some(Err(StoreError::Closed));
        }
        let item = self.inner.next_back()?;
        if self.is_closed() {
            self.revoked_emitted = true;
            return Some(Err(StoreError::Closed));
        }
        Some(item)
    }
}

// ---------------------------------------------------------------------------
// FrontierView: Immutable committed point-in-time view published via AtomicView
// ---------------------------------------------------------------------------

/// Immutable committed snapshot view published atomically via [`AtomicView<FrontierView>`].
///
/// Enforces C1 Rule 4: `HotStateCache` hits are trusted ONLY when
/// `shard.committed_tx_id == self.commit_tx_id`; any mismatch falls through cleanly to
/// `self.snapshot`. Routes `[0x02] || be_u64(h)` directly to `HeightLog` (`0` B+Tree reads),
/// routes the 8 write-once `NomState` prefixes directly to [`WriteOnceSnapshot`] (bypassing
/// `HotStateCache` and `redb`), and strips the 1-byte `[0x01]` tag on `TableId::ChainCache` reads.
///
/// Every part of it stays as it is while the store goes on: the snapshot by copy-on-write, the
/// write-once runs because their files live as long as whoever holds them, and the `HeightLog`
/// through its [`HeightLogPin`].
pub struct FrontierView {
    frontier: HashHeight,
    commit_tx_id: u64,
    log_pin: HeightLogPin,
    closed: Arc<AtomicBool>,
    snapshot: Arc<dyn StateSnapshot>,
    height_log: Arc<HeightLog>,
    hot_cache: Arc<HotStateCache>,
    write_once: Arc<WriteOnceSnapshot>,
}

impl FrontierView {
    /// Constructs a new [`FrontierView`] pinned to `snapshot`'s `tx_id()` and to `height_log` as
    /// it is now (B3: prevents cross-fork `HeightLog` bleed after reorgs), backed by an empty
    /// [`WriteOnceSnapshot`].
    #[must_use]
    pub fn new(
        frontier: HashHeight,
        snapshot: Arc<dyn StateSnapshot>,
        height_log: Arc<HeightLog>,
        hot_cache: Arc<HotStateCache>,
    ) -> Self {
        let empty_wo = WriteOnceStore::open(None, None)
            .expect("empty in-memory WriteOnceStore")
            .snapshot();
        Self::with_closed(
            frontier,
            snapshot,
            height_log,
            hot_cache,
            empty_wo,
            Arc::new(AtomicBool::new(false)),
        )
    }

    pub(crate) fn with_closed(
        frontier: HashHeight,
        snapshot: Arc<dyn StateSnapshot>,
        height_log: Arc<HeightLog>,
        hot_cache: Arc<HotStateCache>,
        write_once: Arc<WriteOnceSnapshot>,
        closed: Arc<AtomicBool>,
    ) -> Self {
        let commit_tx_id = snapshot.tx_id();
        let log_pin = height_log.pin();
        Self {
            frontier,
            commit_tx_id,
            log_pin,
            closed,
            snapshot,
            height_log,
            hot_cache,
            write_once,
        }
    }

    /// Ends every read, also through what the view has handed out: its iterators and its history.
    pub(crate) fn close(&self) {
        self.closed.store(true, AtomicOrdering::Release);
        self.height_log.close();
    }

    /// Returns `true` if the backing [`VersionedStore`] or [`HeightLog`] has been closed (B2).
    #[inline]
    #[must_use]
    pub fn is_closed(&self) -> bool {
        self.closed.load(AtomicOrdering::Acquire) || self.height_log.is_closed()
    }

    #[inline]
    fn check_open(&self) -> Result<(), StoreError> {
        if self.is_closed() {
            return Err(StoreError::Closed);
        }
        Ok(())
    }

    /// Returns the durable frontier [`HashHeight`].
    #[inline]
    #[must_use]
    pub const fn frontier(&self) -> HashHeight {
        self.frontier
    }

    /// Returns the strictly monotonic `commit_tx_id` of this snapshot.
    #[inline]
    #[must_use]
    pub const fn commit_tx_id(&self) -> u64 {
        self.commit_tx_id
    }

    /// Returns how many rollbacks the `HeightLog` had seen when this view was constructed (B3).
    #[inline]
    #[must_use]
    pub fn reorg_epoch(&self) -> u64 {
        self.log_pin.epoch()
    }

    /// Whether the momentums of this view are still those of the store, so that whatever is cached
    /// by height holds for it too. Not so once a rollback has gone below its frontier.
    #[inline]
    pub(crate) fn is_on_branch(&self) -> bool {
        self.log_pin.is_in_log(self.frontier.height)
    }

    /// Borrows the pinned [`StateSnapshot`].
    #[inline]
    #[must_use]
    pub fn snapshot(&self) -> &Arc<dyn StateSnapshot> {
        &self.snapshot
    }

    /// Borrows the backing [`HeightLog`].
    #[inline]
    #[must_use]
    pub fn height_log(&self) -> &Arc<HeightLog> {
        &self.height_log
    }

    /// Borrows the shared C1 [`HotStateCache`].
    #[inline]
    #[must_use]
    pub fn hot_cache(&self) -> &Arc<HotStateCache> {
        &self.hot_cache
    }

    /// Reads the serialized `MomentumProto` at `height` (`1..=self.frontier.height`) lock-free from
    /// the `HeightLog` as it was when this view was pinned (returns `Err(StoreError::Closed)` if
    /// closed, see [`HeightLog::read_record_at`] for `Err(StoreError::StaleSnapshot)`).
    pub fn read_momentum(&self, height: u64) -> Result<Option<Vec<u8>>, StoreError> {
        self.check_open()?;
        if height == 0 || height > self.frontier.height {
            return Ok(None);
        }
        match self.height_log.read_momentum_at(&self.log_pin, height) {
            Ok(bytes) => Ok(Some(bytes)),
            Err(StoreError::NotFound) => Ok(None),
            Err(e) => Err(e),
        }
    }

    /// Reads the forward `Patch` dump at `height` (`1..=self.frontier.height`) as it was when this
    /// view was pinned.
    pub fn read_patch(&self, height: u64) -> Result<Option<Patch>, StoreError> {
        self.check_open()?;
        if height == 0 || height > self.frontier.height {
            return Ok(None);
        }
        match self.height_log.read_patch_at(&self.log_pin, height) {
            Ok(bytes) => Ok(Some(Patch::from_dump(&bytes)?)),
            Err(StoreError::NotFound) => Ok(None),
            Err(e) => Err(e),
        }
    }

    /// Reads the inverse rollback `Patch` dump at `height` (`1..=self.frontier.height`) as it was
    /// when this view was pinned.
    pub fn read_rollback(&self, height: u64) -> Result<Option<Patch>, StoreError> {
        self.check_open()?;
        if height == 0 || height > self.frontier.height {
            return Ok(None);
        }
        match self.height_log.read_rollback_at(&self.log_pin, height) {
            Ok(bytes) => Ok(Some(Patch::from_dump(&bytes)?)),
            Err(StoreError::NotFound) => Ok(None),
            Err(e) => Err(e),
        }
    }

    /// Looks up `key` in `table` at this pinned snapshot.
    ///
    /// - `NomState`: routes `[0x02]||be_u64(h)` to `HeightLog`, routes the 8 write-once prefixes
    ///   directly to [`WriteOnceSnapshot`] (skipping `HotStateCache` & `redb`), and probes
    ///   `HotStateCache::get_for_tx(self.commit_tx_id, key)` -> `snapshot` for mutable keys.
    /// - `ChainCache`: decodes the 1-byte `[0x01]` presence tag so `Some(vec![])` represents a
    ///   live zero-shadow and `None` represents a physically absent/pruned key.
    /// - Other tables: read directly from `snapshot`.
    pub fn get(&self, table: TableId, key: &[u8]) -> Result<Option<Vec<u8>>, StoreError> {
        self.check_open()?;
        match table {
            TableId::NomState => {
                if let Some(h) = parse_entry_by_height_key(key) {
                    return self.read_momentum(h);
                }
                if is_write_once_key(key) {
                    return match self.write_once.get(key)? {
                        Some(Some(val)) => Ok(Some(val)),
                        Some(None) | None => Ok(None),
                    };
                }
                match self.hot_cache.get_for_tx(self.commit_tx_id, key) {
                    CacheLookup::Hit(opt) => Ok(opt.map(|arc| arc.to_vec())),
                    CacheLookup::Miss => {
                        // What is read again and again but never written gets in only here.
                        let val = self.snapshot.get(TableId::NomState, key)?;
                        self.hot_cache
                            .try_prefetch_fill(self.commit_tx_id, key, val.as_deref());
                        Ok(val)
                    }
                    CacheLookup::StaleTx => self.snapshot.get(TableId::NomState, key),
                }
            }
            TableId::ChainCache => match self.snapshot.get(TableId::ChainCache, key)? {
                Some(raw) => Ok(Some(decode_cache_value(&raw)?.to_vec())),
                None => Ok(None),
            },
            TableId::NomMeta | TableId::ChainCacheRb | TableId::Consensus => {
                self.snapshot.get(table, key)
            }
        }
    }

    /// Internal helper returning a bidirectional `NomState` iterator merging `redb`,
    /// `WriteOnceSnapshot` (when `[start, end)` may overlap any write-once prefix), and
    /// `HeightLog` `[0x02]||h` capped at `max_height` (used by [`Self::range`] and
    /// [`HistoricalView::range`]).
    pub(crate) fn range_nom_up_to(
        &self,
        start: &[u8],
        end: &[u8],
        max_height: u64,
    ) -> Result<KvIter, StoreError> {
        self.check_open()?;
        let btree_iter = self.snapshot.range(TableId::NomState, start, end)?;
        let after_wo: KvIter =
            if self.write_once.run_count() > 0 && range_may_overlap_write_once(start, end) {
                let wo_iter: KvIter = Box::new(self.write_once.range(start, end)?);
                Box::new(TwoWayKvIter::new(wo_iter, btree_iter))
            } else {
                btree_iter
            };
        let capped = max_height.min(self.frontier.height);
        let merged: KvIter = if let Some((lo, hi)) = compute_height_range(start, end, capped) {
            let hlog_iter: KvIter = Box::new(HeightLogRangeIter::new(
                Arc::clone(&self.height_log),
                self.log_pin.clone(),
                lo,
                hi,
            ));
            Box::new(TwoWayKvIter::new(hlog_iter, after_wo))
        } else {
            after_wo
        };
        Ok(Box::new(RevocableKvIter::new(
            merged,
            Arc::clone(&self.closed),
            Arc::clone(&self.height_log),
        )))
    }

    /// Returns a bidirectional iterator over `[start, end)` in `table` (`end.is_empty()` = unbounded).
    pub fn range(&self, table: TableId, start: &[u8], end: &[u8]) -> Result<KvIter, StoreError> {
        self.check_open()?;
        match table {
            TableId::NomState => self.range_nom_up_to(start, end, self.frontier.height),
            TableId::ChainCache => {
                let raw = self.snapshot.range(TableId::ChainCache, start, end)?;
                Ok(Box::new(RevocableKvIter::new(
                    Box::new(DecodedCacheIter { inner: raw }),
                    Arc::clone(&self.closed),
                    Arc::clone(&self.height_log),
                )))
            }
            TableId::NomMeta | TableId::ChainCacheRb | TableId::Consensus => {
                let raw = self.snapshot.range(table, start, end)?;
                Ok(Box::new(RevocableKvIter::new(
                    raw,
                    Arc::clone(&self.closed),
                    Arc::clone(&self.height_log),
                )))
            }
        }
    }

    /// Returns the first `limit` entries of `[start, end)` in `table` (`end.is_empty()` =
    /// unbounded). The iterators of all layers read ahead by one entry at most.
    pub(crate) fn read_range_up_to(
        &self,
        table: TableId,
        start: &[u8],
        end: &[u8],
        limit: usize,
        max_height: u64,
    ) -> Result<KvEntries, StoreError> {
        let entries = match table {
            TableId::NomState => self.range_nom_up_to(start, end, max_height),
            _ => self.range(table, start, end),
        };
        entries?.take(limit).collect()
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

impl zenon_common::storage::KvRead for FrontierView {
    fn get(&self, key: &[u8]) -> Result<Option<Vec<u8>>, KvError> {
        FrontierView::get(self, TableId::NomState, key).map_err(KvError::from)
    }

    fn iter_prefix<'a>(&'a self, prefix: &[u8]) -> Result<StorageKvIter<'a>, KvError> {
        let iter = FrontierView::prefix_iter(self, TableId::NomState, prefix)?;
        Ok(Box::new(iter.map(|item| item.map_err(KvError::from))))
    }

    fn read_range(&self, start: &[u8], end: &[u8], limit: usize) -> Result<KvEntries, KvError> {
        let height = self.frontier.height;
        let entries = self.read_range_up_to(TableId::NomState, start, end, limit, height);
        entries.map_err(KvError::from)
    }
}

// ---------------------------------------------------------------------------
// Unified Batch-Close Policy (`FlushPolicy`) & Staged Batch Representation
// ---------------------------------------------------------------------------

/// Unified batch-close policy for Stage 4 -> Stage 5 handoffs (zero IBD-vs-tip mode switch).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FlushPolicy {
    /// Close `B_staging` when momentum count reaches `max_count` (default `4096`).
    pub max_count: usize,
    /// Hard staging byte cap (default `64 MiB`), bounding `B_staging + B_frozen <= 128 MiB`.
    pub max_staged_bytes: usize,
    /// Maximum age of the oldest staged momentum before closing (default `250 ms`).
    pub max_age: Duration,
}

impl Default for FlushPolicy {
    fn default() -> Self {
        Self {
            max_count: DEFAULT_FLUSH_MAX_COUNT,
            max_staged_bytes: DEFAULT_FLUSH_MAX_STAGED_BYTES,
            max_age: DEFAULT_FLUSH_MAX_AGE,
        }
    }
}

impl FlushPolicy {
    /// Returns `true` when any uniform batch-close trigger fires.
    #[inline]
    #[must_use]
    pub fn should_flush(
        &self,
        count: usize,
        staged_bytes: usize,
        age: Duration,
        queue_idle: bool,
    ) -> bool {
        count > 0
            && (count >= self.max_count.max(1)
                || staged_bytes >= self.max_staged_bytes.max(1)
                || age >= self.max_age
                || queue_idle)
    }
}

/// Configuration for [`VersionedStore`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StoreConfig {
    /// Total byte budget for the 256-shard [`HotStateCache`] (default `32 MiB`).
    pub hot_cache_bytes: usize,
    /// `redb` page cache size in bytes (default `160 MiB`).
    pub redb_cache_bytes: usize,
    /// `HeightLog` segment rolling configuration (default `256 MiB` segments).
    pub height_log: HeightLogConfig,
    /// Unified Stage-4 -> Stage-5 batch-close triggers.
    pub flush_policy: FlushPolicy,
}

impl Default for StoreConfig {
    fn default() -> Self {
        Self {
            hot_cache_bytes: DEFAULT_HOT_CACHE_BYTES,
            redb_cache_bytes: DEFAULT_REDB_CACHE_BYTES,
            height_log: HeightLogConfig::default(),
            flush_policy: FlushPolicy::default(),
        }
    }
}

/// Input bundle for staging one verified momentum at `identifier` (`height = staged_frontier + 1`).
#[derive(Clone, Debug)]
pub struct MomentumCommitInput {
    /// Canonical `HashHeight` of this momentum.
    pub identifier: HashHeight,
    /// Serialized `MomentumProto` bytes (stored in `HeightLog` `[0x02]||h` and recorded in `Patch`).
    pub momentum_proto: Vec<u8>,
    /// Logical `NomState` mutations produced by executing this momentum (BEFORE `[0x00]`/`[0x01]`/`[0x02]` bookkeeping).
    pub nom_patch: Patch,
    /// Logical `ChainCache` mutations (`Put(k, &[])` = zero-shadow, `Delete(k)` = prune).
    pub chain_cache_patch: Patch,
    /// Optional `Consensus` table writes (`0x00||period`, `0x01||epoch`, `0x0a||hash`).
    pub consensus_ops: Vec<TableWrite>,
    /// Optional `NomMeta` writes (excluding `COMMIT_TX_ID_KEY`).
    pub meta_ops: Vec<TableWrite>,
}

impl MomentumCommitInput {
    /// Convenience constructor for a momentum touching `NomState` only.
    #[must_use]
    pub fn nom_only(identifier: HashHeight, momentum_proto: Vec<u8>, nom_patch: Patch) -> Self {
        Self {
            identifier,
            momentum_proto,
            nom_patch,
            chain_cache_patch: Patch::new(),
            consensus_ops: Vec::new(),
            meta_ops: Vec::new(),
        }
    }
}

/// Per-key versioned mutation log inside [`StagedBatch`] so any [`PinnedStagedView`] captured at
/// `staging_seq = S` observes ONLY mutations with `seq <= S` (strictly immutable snapshot pinning).
#[derive(Default)]
struct VersionedEntries {
    versions: Vec<(u64, Option<Vec<u8>>)>,
}

impl VersionedEntries {
    #[inline]
    fn push(&mut self, seq: u64, val: Option<Vec<u8>>) {
        if let Some(last) = self.versions.last_mut() {
            if last.0 == seq {
                last.1 = val;
                return;
            }
            debug_assert!(last.0 < seq);
        }
        self.versions.push((seq, val));
    }

    #[inline]
    fn latest(&self) -> Option<&Option<Vec<u8>>> {
        self.versions.last().map(|(_, v)| v)
    }

    #[inline]
    fn at_seq(&self, seq: u64) -> Option<&Option<Vec<u8>>> {
        // Fast path (tip view): check latest entry first in O(1).
        let last = self.versions.last()?;
        if last.0 <= seq {
            return Some(&last.1);
        }
        // Historical pinned view from earlier in the same batch: find largest index with `s <= seq`.
        let pos = self.versions.partition_point(|(s, _)| *s <= seq);
        pos.checked_sub(1).map(|idx| &self.versions[idx].1)
    }
}

struct StagedHeightRecord {
    height: u64,
    momentum_proto: Arc<[u8]>,
    nom_patch_dump: Vec<u8>,
    nom_rb_dump: Vec<u8>,
}

#[derive(Default)]
struct StagedBatch {
    seq: u64,
    records: Vec<StagedHeightRecord>,
    nom_state: BTreeMap<Vec<u8>, VersionedEntries>,
    momentums: BTreeMap<u64, Arc<[u8]>>,
    chain_cache: BTreeMap<Vec<u8>, VersionedEntries>,
    chain_cache_rb: BTreeMap<u64, VersionedEntries>,
    consensus: BTreeMap<Vec<u8>, VersionedEntries>,
    meta: BTreeMap<Vec<u8>, VersionedEntries>,
    staged_bytes: usize,
    first_staged_at: Option<Instant>,
}

impl StagedBatch {
    /// Returns `true` if ANY table or height record has pending uncommitted writes in this batch
    /// (including `TableId::Consensus`-only batches with `records.is_empty()`).
    #[inline]
    fn has_pending_writes(&self) -> bool {
        !self.records.is_empty()
            || !self.nom_state.is_empty()
            || !self.chain_cache.is_empty()
            || !self.chain_cache_rb.is_empty()
            || !self.consensus.is_empty()
            || !self.meta.is_empty()
    }

    /// Records the `ChainCache` rows that `patch` writes at `height`, and their inverse `rollback`,
    /// which pushes the one below the window out.
    fn push_chain_cache(&mut self, seq: u64, height: u64, patch: &Patch, rollback: Vec<u8>) {
        for (k, opt_v) in patch.iter() {
            self.chain_cache
                .entry(k.to_vec())
                .or_default()
                .push(seq, opt_v.map(|v| v.to_vec()));
        }
        self.chain_cache_rb
            .entry(height)
            .or_default()
            .push(seq, Some(rollback));
        if height > CHAIN_CACHE_ROLLBACK_WINDOW {
            self.chain_cache_rb
                .entry(height - CHAIN_CACHE_ROLLBACK_WINDOW)
                .or_default()
                .push(seq, None);
        }
    }

    #[inline]
    fn len(&self) -> usize {
        self.records.len()
    }

    fn age(&self) -> Duration {
        self.first_staged_at.map_or(Duration::ZERO, |t| t.elapsed())
    }

    #[inline]
    fn record_at(&self, height: u64, max_records: usize) -> Option<&StagedHeightRecord> {
        let recs = &self.records[..max_records.min(self.records.len())];
        let first = recs.first()?;
        let idx = usize::try_from(height.checked_sub(first.height)?).ok()?;
        let rec = recs.get(idx)?;
        debug_assert_eq!(rec.height, height);
        Some(rec)
    }

    #[inline]
    fn momentum_at(&self, height: u64, max_records: usize, max_height: u64) -> Option<Vec<u8>> {
        if height == 0 || height > max_height {
            return None;
        }
        if let Some(rec) = self.record_at(height, max_records) {
            return Some(rec.momentum_proto.to_vec());
        }
        self.momentums.get(&height).map(|b| b.to_vec())
    }

    fn table_map(&self, table: TableId) -> Option<&BTreeMap<Vec<u8>, VersionedEntries>> {
        match table {
            TableId::NomState => Some(&self.nom_state),
            TableId::NomMeta => Some(&self.meta),
            TableId::ChainCache => Some(&self.chain_cache),
            TableId::Consensus => Some(&self.consensus),
            TableId::ChainCacheRb => None,
        }
    }

    /// The first `limit` writes in `[start, end)` that a view up to `max_seq` sees.
    fn collect_range_at(
        &self,
        table: TableId,
        start: &[u8],
        end: &[u8],
        max_seq: u64,
        max_height: u64,
        limit: usize,
    ) -> KvWrites {
        if max_seq == 0 || (!end.is_empty() && start >= end) {
            return Vec::new();
        }
        match table {
            TableId::ChainCacheRb => {
                let mut out = Vec::new();
                for (&h, versions) in &self.chain_cache_rb {
                    if out.len() >= limit {
                        break;
                    }
                    let Some(opt_v) = versions.at_seq(max_seq) else {
                        continue;
                    };
                    let k = chain_cache_rb_key(h);
                    if k.as_slice() >= start && (end.is_empty() || k.as_slice() < end) {
                        out.push((k.to_vec(), opt_v.clone()));
                    }
                }
                out
            }
            TableId::NomState => {
                // Merge staged non-[0x02] NomState keys (<= max_seq) + staged [0x02]||h (<= max_height).
                let mut merged: BTreeMap<Vec<u8>, Option<Vec<u8>>> =
                    map_range(&self.nom_state, start, end)
                        .filter_map(|(k, v)| v.at_seq(max_seq).map(|opt| (k.clone(), opt.clone())))
                        .take(limit)
                        .collect();
                if let Some((lo, hi)) = compute_height_range(start, end, max_height) {
                    for (&h, mom) in self.momentums.range(lo..=hi).take(limit) {
                        merged.insert(entry_by_height_key(h).to_vec(), Some(mom.to_vec()));
                    }
                }
                merged.into_iter().take(limit).collect()
            }
            _ => self
                .table_map(table)
                .map(|m| {
                    map_range(m, start, end)
                        .filter_map(|(k, v)| v.at_seq(max_seq).map(|opt| (k.clone(), opt.clone())))
                        .take(limit)
                        .collect()
                })
                .unwrap_or_default(),
        }
    }
}

// ---------------------------------------------------------------------------
// PinnedStagedView & StagedBatchView<'a>: Immutable Stage-4/Lock-Free Views
// ---------------------------------------------------------------------------

/// Owned, `'static + Send + Sync`, strictly immutable point-in-time read view across
/// **`B_staging(<= staging_seq) -> B_frozen -> HotStateCache[base_tx_id] -> base StateSnapshot + HeightLog`**
/// for ALL five tables (`NomState`, `NomMeta`, `ChainCache`, `ChainCacheRb`, `Consensus`).
///
/// Capturing a [`PinnedStagedView`] via [`VersionedStore::pinned_staged_view`] or lock-free
/// [`AtomicView<PinnedStagedView>`] takes O(1) time (zero staging-map clones). Subsequent
/// `stage_momentum` / `put_consensus_batch` writes increment `staging.seq` and are strictly
/// invisible to any earlier [`PinnedStagedView`], preserving Go's immutable `MomentumStore`
/// snapshot contract (`store_pin_test`) while eliminating per-momentum Stage-5 drains.
pub struct PinnedStagedView {
    staged_frontier: HashHeight,
    staging_seq: u64,
    staging_records: usize,
    staging: Option<Arc<RwLock<StagedBatch>>>,
    frozen: Option<Arc<RwLock<StagedBatch>>>,
    base_view: Arc<FrontierView>,
}

impl PinnedStagedView {
    fn from_durable(base_view: Arc<FrontierView>) -> Self {
        let staged_frontier = base_view.frontier();
        Self {
            staged_frontier,
            staging_seq: 0,
            staging_records: 0,
            staging: None,
            frozen: None,
            base_view,
        }
    }

    /// Returns the exact staged frontier [`HashHeight`] pinned by this view.
    #[inline]
    #[must_use]
    pub const fn frontier(&self) -> HashHeight {
        self.staged_frontier
    }

    /// Returns `true` if the backing [`VersionedStore`] or [`HeightLog`] has been closed (B2).
    #[inline]
    #[must_use]
    pub fn is_closed(&self) -> bool {
        self.base_view.is_closed()
    }

    #[inline]
    fn check_open(&self) -> Result<(), StoreError> {
        self.base_view.check_open()
    }

    /// Returns the durable base [`FrontierView`] pinned beneath any staged/frozen batches.
    #[inline]
    #[must_use]
    pub fn base_view(&self) -> &Arc<FrontierView> {
        &self.base_view
    }

    /// Reads the serialized `MomentumProto` at `height` (`1..=self.frontier().height`) in O(1)
    /// across `B_staging -> B_frozen -> HeightLog`.
    pub fn read_momentum(&self, height: u64) -> Result<Option<Vec<u8>>, StoreError> {
        self.check_open()?;
        if height == 0 || height > self.staged_frontier.height {
            return Ok(None);
        }
        if self.staging_seq > 0 {
            if let Some(ref s) = self.staging {
                let guard = s.read();
                if let Some(m) =
                    guard.momentum_at(height, self.staging_records, self.staged_frontier.height)
                {
                    return Ok(Some(m));
                }
            }
        }
        if let Some(ref f) = self.frozen {
            let guard = f.read();
            if let Some(m) =
                guard.momentum_at(height, guard.records.len(), self.staged_frontier.height)
            {
                return Ok(Some(m));
            }
        }
        self.base_view.read_momentum(height)
    }

    /// Reads the forward `Patch` dump at `height` (`1..=self.frontier().height`) across
    /// `B_staging -> B_frozen -> HeightLog`.
    pub fn read_patch(&self, height: u64) -> Result<Option<Patch>, StoreError> {
        self.check_open()?;
        if height == 0 || height > self.staged_frontier.height {
            return Ok(None);
        }
        if self.staging_records > 0 {
            if let Some(ref s) = self.staging {
                let guard = s.read();
                if let Some(rec) = guard.record_at(height, self.staging_records) {
                    return Ok(Some(Patch::from_dump(&rec.nom_patch_dump)?));
                }
            }
        }
        if let Some(ref f) = self.frozen {
            let guard = f.read();
            if let Some(rec) = guard.record_at(height, guard.records.len()) {
                return Ok(Some(Patch::from_dump(&rec.nom_patch_dump)?));
            }
        }
        self.base_view.read_patch(height)
    }

    /// Reads the inverse rollback `Patch` dump at `height` (`1..=self.frontier().height`) across
    /// `B_staging -> B_frozen -> HeightLog`.
    pub fn read_rollback(&self, height: u64) -> Result<Option<Patch>, StoreError> {
        self.check_open()?;
        if height == 0 || height > self.staged_frontier.height {
            return Ok(None);
        }
        if self.staging_records > 0 {
            if let Some(ref s) = self.staging {
                let guard = s.read();
                if let Some(rec) = guard.record_at(height, self.staging_records) {
                    return Ok(Some(Patch::from_dump(&rec.nom_rb_dump)?));
                }
            }
        }
        if let Some(ref f) = self.frozen {
            let guard = f.read();
            if let Some(rec) = guard.record_at(height, guard.records.len()) {
                return Ok(Some(Patch::from_dump(&rec.nom_rb_dump)?));
            }
        }
        self.base_view.read_rollback(height)
    }

    /// Looks up `key` in `table` following the exact Stage-4 precedence order while strictly
    /// ignoring any mutations with `seq > self.staging_seq`.
    pub fn get(&self, table: TableId, key: &[u8]) -> Result<Option<Vec<u8>>, StoreError> {
        self.check_open()?;
        match table {
            TableId::NomState => {
                if let Some(h) = parse_entry_by_height_key(key) {
                    return self.read_momentum(h);
                }
                if self.staging_seq > 0 {
                    if let Some(ref s) = self.staging {
                        let guard = s.read();
                        if let Some(opt) = guard
                            .nom_state
                            .get(key)
                            .and_then(|v| v.at_seq(self.staging_seq))
                        {
                            return Ok(opt.clone());
                        }
                    }
                }
                if let Some(ref f) = self.frozen {
                    let guard = f.read();
                    if let Some(opt) = guard.nom_state.get(key).and_then(VersionedEntries::latest) {
                        return Ok(opt.clone());
                    }
                }
                self.base_view.get(TableId::NomState, key)
            }
            TableId::ChainCacheRb => {
                if key.len() == 8 {
                    let mut arr = [0u8; 8];
                    arr.copy_from_slice(key);
                    let h = u64::from_be_bytes(arr);
                    if self.staging_seq > 0 {
                        if let Some(ref s) = self.staging {
                            let guard = s.read();
                            if let Some(opt) = guard
                                .chain_cache_rb
                                .get(&h)
                                .and_then(|v| v.at_seq(self.staging_seq))
                            {
                                return Ok(opt.clone());
                            }
                        }
                    }
                    if let Some(ref f) = self.frozen {
                        let guard = f.read();
                        if let Some(opt) = guard
                            .chain_cache_rb
                            .get(&h)
                            .and_then(VersionedEntries::latest)
                        {
                            return Ok(opt.clone());
                        }
                    }
                }
                self.base_view.get(TableId::ChainCacheRb, key)
            }
            TableId::ChainCache | TableId::Consensus | TableId::NomMeta => {
                if self.staging_seq > 0 {
                    if let Some(ref s) = self.staging {
                        let guard = s.read();
                        if let Some(opt) = guard
                            .table_map(table)
                            .and_then(|m| m.get(key))
                            .and_then(|v| v.at_seq(self.staging_seq))
                        {
                            return Ok(opt.clone());
                        }
                    }
                }
                if let Some(ref f) = self.frozen {
                    let guard = f.read();
                    if let Some(opt) = guard
                        .table_map(table)
                        .and_then(|m| m.get(key))
                        .and_then(VersionedEntries::latest)
                    {
                        return Ok(opt.clone());
                    }
                }
                self.base_view.get(table, key)
            }
        }
    }

    /// Returns a bidirectional iterator over `[start, end)` in `table` across
    /// `B_staging(<= staging_seq) -> B_frozen -> base_view`.
    pub fn range(&self, table: TableId, start: &[u8], end: &[u8]) -> Result<KvIter, StoreError> {
        self.check_open()?;
        let base_iter = self.base_view.range(table, start, end)?;
        let mut has_overlay = false;
        let after_frozen: KvIter = match &self.frozen {
            Some(f) => {
                let entries = f.read().collect_range_at(
                    table,
                    start,
                    end,
                    u64::MAX,
                    self.staged_frontier.height,
                    usize::MAX,
                );
                if entries.is_empty() {
                    base_iter
                } else {
                    has_overlay = true;
                    Box::new(MergedKvIter::new(entries, base_iter))
                }
            }
            None => base_iter,
        };
        let merged: KvIter = if self.staging_seq > 0 {
            match &self.staging {
                Some(s) => {
                    let staging_entries = s.read().collect_range_at(
                        table,
                        start,
                        end,
                        self.staging_seq,
                        self.staged_frontier.height,
                        usize::MAX,
                    );
                    if staging_entries.is_empty() {
                        after_frozen
                    } else {
                        has_overlay = true;
                        Box::new(MergedKvIter::new(staging_entries, after_frozen))
                    }
                }
                None => after_frozen,
            }
        } else {
            after_frozen
        };
        if has_overlay {
            Ok(Box::new(RevocableKvIter::new(
                merged,
                Arc::clone(&self.base_view.closed),
                Arc::clone(&self.base_view.height_log),
            )))
        } else {
            Ok(merged)
        }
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

    /// Clones a lightweight `Arc<Self>` pinning the exact same `(staged_frontier, staging_seq,
    /// staging_records, staging, frozen, base_view)` snapshot (`O(1)`, zero data copies).
    #[inline]
    fn snapshot_arc(&self) -> Arc<Self> {
        Arc::new(Self {
            staged_frontier: self.staged_frontier,
            staging_seq: self.staging_seq,
            staging_records: self.staging_records,
            staging: self.staging.as_ref().map(Arc::clone),
            frozen: self.frozen.as_ref().map(Arc::clone),
            base_view: Arc::clone(&self.base_view),
        })
    }

    /// Internal helper returning a bidirectional `NomState` iterator merging `B_staging`,
    /// `B_frozen`, and `base_view` with `[0x02]||h` momentums capped at `max_height`
    /// (used by backward-unwound [`HistoricalView::range`]).
    pub(crate) fn range_nom_up_to(
        &self,
        start: &[u8],
        end: &[u8],
        max_height: u64,
    ) -> Result<KvIter, StoreError> {
        self.check_open()?;
        let capped = max_height.min(self.staged_frontier.height);
        let base_iter = self.base_view.range_nom_up_to(start, end, capped)?;
        let mut has_overlay = false;
        let after_frozen: KvIter = match &self.frozen {
            Some(f) => {
                let entries = f.read().collect_range_at(
                    TableId::NomState,
                    start,
                    end,
                    u64::MAX,
                    capped,
                    usize::MAX,
                );
                if entries.is_empty() {
                    base_iter
                } else {
                    has_overlay = true;
                    Box::new(MergedKvIter::new(entries, base_iter))
                }
            }
            None => base_iter,
        };
        let merged: KvIter = if self.staging_seq > 0 {
            match &self.staging {
                Some(s) => {
                    let staging_entries = s.read().collect_range_at(
                        TableId::NomState,
                        start,
                        end,
                        self.staging_seq,
                        capped,
                        usize::MAX,
                    );
                    if staging_entries.is_empty() {
                        after_frozen
                    } else {
                        has_overlay = true;
                        Box::new(MergedKvIter::new(staging_entries, after_frozen))
                    }
                }
                None => after_frozen,
            }
        } else {
            after_frozen
        };
        if has_overlay {
            Ok(Box::new(RevocableKvIter::new(
                merged,
                Arc::clone(&self.base_view.closed),
                Arc::clone(&self.base_view.height_log),
            )))
        } else {
            Ok(merged)
        }
    }

    /// Returns the first `limit` entries of `[start, end)` in `table` (`end.is_empty()` =
    /// unbounded). Unlike [`Self::range`], which copies everything that is staged in the range,
    /// this reads parts whose size depends on `limit` only.
    pub fn read_range(
        &self,
        table: TableId,
        start: &[u8],
        end: &[u8],
        limit: usize,
    ) -> Result<KvEntries, StoreError> {
        self.read_range_up_to(table, start, end, limit, self.staged_frontier.height)
    }

    /// [`Self::read_range`] with `[0x02]||h` momentums capped at `max_height`.
    pub(crate) fn read_range_up_to(
        &self,
        table: TableId,
        start: &[u8],
        end: &[u8],
        limit: usize,
        max_height: u64,
    ) -> Result<KvEntries, StoreError> {
        self.check_open()?;
        let capped = max_height.min(self.staged_frontier.height);
        let staged =
            |batch: &Option<Arc<RwLock<StagedBatch>>>, seq, start: &[u8], end: &[u8], n| {
                batch.as_ref().map_or_else(Vec::new, |batch| {
                    let batch = batch.read();
                    batch.collect_range_at(table, start, end, seq, capped, n)
                })
            };
        read_range_over(
            start,
            end,
            limit,
            |start, end, n| staged(&self.staging, self.staging_seq, start, end, n),
            |start, end, n| {
                read_range_over(
                    start,
                    end,
                    n,
                    |start, end, n| staged(&self.frozen, u64::MAX, start, end, n),
                    |start, end, n| {
                        self.base_view
                            .read_range_up_to(table, start, end, n, capped)
                    },
                )
            },
        )
    }

    /// Reconstructs `NomState` at any height `target_height <= self.frontier().height`.
    ///
    /// - Heights `<= base_view.frontier().height` use lock-free [`HistoricalView::reconstruct`].
    /// - Heights inside `B_frozen`/`B_staging` choose the cheaper direction automatically in RAM:
    ///   - When `frontier - target <= target - base_height` (e.g. `H - 1` tick boundaries), unwinds
    ///     inverse `nom_rb_dump` patches backwards over `self` in **`O(frontier - target)`**!
    ///   - Otherwise folds forward `nom_patch_dump` patches over `base_view` in **`O(target - base)`**.
    pub fn historical_view(
        &self,
        target_height: u64,
        rollback_cache: &RollbackCache,
    ) -> Result<HistoricalView, StoreError> {
        self.check_open()?;
        let frontier_height = self.staged_frontier.height;
        if target_height > frontier_height {
            return Err(StoreError::InvalidArgument(format!(
                "requested staged historical height {target_height} exceeds staged frontier {frontier_height}"
            )));
        }
        if target_height == 0 {
            return Ok(HistoricalView::empty(Arc::clone(&self.base_view)));
        }
        let base_height = self.base_view.frontier().height;
        if target_height <= base_height {
            return HistoricalView::reconstruct(
                Arc::clone(&self.base_view),
                target_height,
                rollback_cache,
            );
        }

        let backward_steps = frontier_height - target_height;
        let forward_steps = target_height - base_height;

        if backward_steps <= forward_steps {
            // O(frontier - target) backward unwind using staged inverse rollback patches!
            let mut delta = DeltaMap::new();
            if backward_steps > 0 {
                // First-write-wins in ascending height order `(target_height + 1)..=frontier_height`:
                // the earliest height `h > target_height` touching key `k` holds `k`'s exact value
                // immediately prior to `h` (i.e. at `target_height`).
                let frozen_guard = self.frozen.as_ref().map(|f| f.read());
                let staging_guard = if self.staging_records > 0 {
                    self.staging.as_ref().map(|s| s.read())
                } else {
                    None
                };
                for h in (target_height + 1)..=frontier_height {
                    let rb_dump = staging_guard
                        .as_deref()
                        .and_then(|g| g.record_at(h, self.staging_records))
                        .or_else(|| {
                            frozen_guard
                                .as_deref()
                                .and_then(|g| g.record_at(h, g.records.len()))
                        })
                        .map(|rec| rec.nom_rb_dump.as_slice())
                        .ok_or_else(|| {
                            StoreError::Corrupt(format!(
                                "missing staged rollback record for height {h} (base={base_height}, frontier={frontier_height})"
                            ))
                        })?;
                    let rb_patch = Patch::from_dump(rb_dump)?;
                    apply_patch_without_override(&mut delta, &rb_patch);
                }
            }
            return Ok(HistoricalView::from_staged_unwound(
                self.snapshot_arc(),
                target_height,
                Arc::new(delta),
            ));
        }

        // O(target - base) forward fold of `(base_height + 1)..=target_height` over `base_view`.
        let mut delta = DeltaMap::new();
        if let Some(ref f) = self.frozen {
            let guard = f.read();
            for rec in &guard.records {
                if rec.height > target_height {
                    break;
                }
                let patch = Patch::from_dump(&rec.nom_patch_dump)?;
                for (k, opt_v) in patch.iter() {
                    delta.insert(k.to_vec(), opt_v.map(|v| v.to_vec()));
                }
            }
        }
        if self.staging_records > 0 {
            if let Some(ref s) = self.staging {
                let guard = s.read();
                let limit = self.staging_records.min(guard.records.len());
                for rec in &guard.records[..limit] {
                    if rec.height > target_height {
                        break;
                    }
                    let patch = Patch::from_dump(&rec.nom_patch_dump)?;
                    for (k, opt_v) in patch.iter() {
                        delta.insert(k.to_vec(), opt_v.map(|v| v.to_vec()));
                    }
                }
            }
        }
        Ok(HistoricalView::from_folded(
            Arc::clone(&self.base_view),
            target_height,
            Arc::new(delta),
        ))
    }
}

impl zenon_common::storage::KvRead for PinnedStagedView {
    fn get(&self, key: &[u8]) -> Result<Option<Vec<u8>>, KvError> {
        PinnedStagedView::get(self, TableId::NomState, key).map_err(KvError::from)
    }

    fn iter_prefix<'a>(&'a self, prefix: &[u8]) -> Result<StorageKvIter<'a>, KvError> {
        let iter = PinnedStagedView::prefix_iter(self, TableId::NomState, prefix)?;
        Ok(Box::new(iter.map(|item| item.map_err(KvError::from))))
    }

    fn read_range(&self, start: &[u8], end: &[u8], limit: usize) -> Result<KvEntries, KvError> {
        let entries = PinnedStagedView::read_range(self, TableId::NomState, start, end, limit);
        entries.map_err(KvError::from)
    }
}

/// Borrowed Stage-4 read view observing **`B_staging -> B_frozen -> HotStateCache[base_tx_id] -> base StateSnapshot + HeightLog`**
/// across ALL tables (`NomState`, `NomMeta`, `ChainCache`, `ChainCacheRb`, `Consensus`).
pub struct StagedBatchView<'a> {
    pinned: &'a PinnedStagedView,
}

impl<'a> StagedBatchView<'a> {
    /// Returns the latest staged frontier [`HashHeight`] (including uncommitted `B_staging`).
    #[inline]
    #[must_use]
    pub const fn frontier(&self) -> HashHeight {
        self.pinned.frontier()
    }

    /// Returns the durable base [`FrontierView`].
    #[inline]
    #[must_use]
    pub fn base_view(&self) -> &Arc<FrontierView> {
        self.pinned.base_view()
    }

    /// Reads the serialized `MomentumProto` at `height` (`B_staging -> B_frozen -> HeightLog`).
    pub fn read_momentum(&self, height: u64) -> Result<Option<Vec<u8>>, StoreError> {
        self.pinned.read_momentum(height)
    }

    /// Looks up `key` in `table` following the exact Stage-4 precedence order.
    pub fn get(&self, table: TableId, key: &[u8]) -> Result<Option<Vec<u8>>, StoreError> {
        self.pinned.get(table, key)
    }

    /// [`PinnedStagedView::read_range`].
    pub fn read_range(
        &self,
        table: TableId,
        start: &[u8],
        end: &[u8],
        limit: usize,
    ) -> Result<KvEntries, StoreError> {
        self.pinned.read_range(table, start, end, limit)
    }

    /// Returns a bidirectional iterator over `[start, end)` in `table` across
    /// `B_staging -> B_frozen -> base_view`.
    pub fn range(&self, table: TableId, start: &[u8], end: &[u8]) -> Result<KvIter, StoreError> {
        self.pinned.range(table, start, end)
    }

    /// Returns a bidirectional iterator over all keys in `table` starting with `prefix`.
    pub fn prefix_iter(&self, table: TableId, prefix: &[u8]) -> Result<KvIter, StoreError> {
        self.pinned.prefix_iter(table, prefix)
    }

    /// Returns a descending-order iterator over all keys in `table` starting with `prefix`.
    pub fn reverse_prefix_iter(&self, table: TableId, prefix: &[u8]) -> Result<KvIter, StoreError> {
        self.pinned.reverse_prefix_iter(table, prefix)
    }

    /// Reconstructs `NomState` at any height `target_height <= self.staged_frontier.height`.
    pub fn historical_view(
        &self,
        target_height: u64,
        rollback_cache: &RollbackCache,
    ) -> Result<HistoricalView, StoreError> {
        self.pinned.historical_view(target_height, rollback_cache)
    }
}

/// The dump of what undoes `patch` on the `ChainCache` of `view`.
fn chain_cache_rollback(view: &StagedBatchView<'_>, patch: &Patch) -> Result<Vec<u8>, StoreError> {
    let mut rollback = Patch::with_capacity(patch.len());
    for (k, _) in patch.iter() {
        match view.get(TableId::ChainCache, k)? {
            Some(prev) => rollback.put(k, &prev),
            None => rollback.delete(k),
        }
    }
    Ok(rollback.dump())
}

/// Puts into `wb` what takes the chain cache back from height `from` to `target_height`.
fn unwind_chain_cache(
    snap: &dyn StateSnapshot,
    from: u64,
    target_height: u64,
    wb: &mut WriteBatch,
) -> Result<(), StoreError> {
    let mut merged: BTreeMap<Vec<u8>, Option<Vec<u8>>> = BTreeMap::new();
    for h in ((target_height + 1)..=from).rev() {
        let row = chain_cache_rb_key(h);
        let Some(rollback) = snap.get(TableId::ChainCacheRb, &row)? else {
            return Err(StoreError::InvalidArgument(format!(
                "height {h} is outside the {CHAIN_CACHE_ROLLBACK_WINDOW}-height chain cache rollback window"
            )));
        };
        for (k, opt_v) in Patch::from_dump(&rollback)?.iter() {
            merged.insert(k.to_vec(), opt_v.map(|v| v.to_vec()));
        }
        wb.delete(TableId::ChainCacheRb, row.to_vec());
    }
    for (k, opt_v) in merged {
        match opt_v {
            Some(v) => wb.put(TableId::ChainCache, k, encode_cache_value(&v)),
            None => wb.delete(TableId::ChainCache, k),
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Stage-5 Background FIFO Flusher Thread
// ---------------------------------------------------------------------------

struct FlushJob {
    batch: Arc<RwLock<StagedBatch>>,
    new_frontier: HashHeight,
}

enum FlusherCmd {
    Flush(FlushJob),
    Shutdown,
}

fn run_stage5_flush_job(
    job: FlushJob,
    backend: &Arc<dyn StateBackend>,
    height_log: &Arc<HeightLog>,
    write_once: &Arc<WriteOnceStore>,
    hot_cache: &Arc<HotStateCache>,
    frontier_view: &Arc<AtomicView<FrontierView>>,
    closed: &Arc<AtomicBool>,
) -> Result<Arc<FrontierView>, StoreError> {
    let batch = job.batch.read();

    let refs: Vec<HeightRecordRef<'_>> = batch
        .records
        .iter()
        .map(|r| HeightRecordRef {
            height: r.height,
            momentum: r.momentum_proto.as_ref(),
            patch: &r.nom_patch_dump,
            rollback: &r.nom_rb_dump,
        })
        .collect();

    let mut wb = WriteBatch::new();
    let mut wo_entries: Vec<(Vec<u8>, Option<Vec<u8>>)> = Vec::new();
    for (k, versions) in &batch.nom_state {
        let Some(opt_v) = versions.latest() else {
            continue;
        };
        if is_write_once_key(k) {
            wo_entries.push((k.clone(), opt_v.clone()));
        } else {
            match opt_v {
                Some(v) => wb.put(TableId::NomState, k.clone(), v.clone()),
                None => wb.delete(TableId::NomState, k.clone()),
            }
        }
    }
    for (k, versions) in &batch.chain_cache {
        let Some(opt_v) = versions.latest() else {
            continue;
        };
        match opt_v {
            Some(v) => wb.put(TableId::ChainCache, k.clone(), encode_cache_value(v)),
            None => wb.delete(TableId::ChainCache, k.clone()),
        }
    }
    for (&h, versions) in &batch.chain_cache_rb {
        let Some(opt_dump) = versions.latest() else {
            continue;
        };
        let k = chain_cache_rb_key(h).to_vec();
        match opt_dump {
            Some(d) => wb.put(TableId::ChainCacheRb, k, d.clone()),
            None => wb.delete(TableId::ChainCacheRb, k),
        }
    }
    for (k, versions) in &batch.consensus {
        let Some(opt_v) = versions.latest() else {
            continue;
        };
        match opt_v {
            Some(v) => wb.put(TableId::Consensus, k.clone(), v.clone()),
            None => wb.delete(TableId::Consensus, k.clone()),
        }
    }
    for (k, versions) in &batch.meta {
        let Some(opt_v) = versions.latest() else {
            continue;
        };
        match opt_v {
            Some(v) => wb.put(TableId::NomMeta, k.clone(), v.clone()),
            None => wb.delete(TableId::NomMeta, k.clone()),
        }
    }

    // Step A1: Prepare and fsync write-once sorted run (unactivated until Step B commits).
    let prepared_wo = if !wo_entries.is_empty() {
        let min_h = batch.records.first().map_or(0, |r| r.height);
        let max_h = batch.records.last().map_or(0, |r| r.height);
        let prepared = write_once.prepare_commit(wo_entries, min_h, max_h)?;
        wb.put(
            TableId::NomMeta,
            WO_MANIFEST_META_KEY.to_vec(),
            prepared.manifest_bytes().to_vec(),
        );
        Some(prepared)
    } else {
        None
    };

    // Step A2: Append all height records to HeightLog and fdatasync segments + heights.idx
    // (skipped cleanly for consensus-only batches with `refs.is_empty()`).
    if !refs.is_empty() {
        if let Err(e) = height_log.append_batch(&refs) {
            if let Some(p) = prepared_wo {
                // B2: NEVER unlink prepared `.dat` runs on error; open-time orphan cleanup handles
                // uncommitted runs while monotonic `next_run_id` prevents any later clobber.
                write_once.discard_uncommitted_after_commit_error(p);
            }
            return Err(e);
        }
    }

    // Step B: Single atomic WriteBatch across all 5 tables (Durability::Immediate fdatasync),
    // bumping `NomMeta[b"commit-tx-id"] = prev + 1` and persisting `NomMeta[b"wo-manifest"]`
    // inside the same transaction!
    let new_tx_id = match backend.commit_batch(wb) {
        Ok(id) => id,
        Err(e) => {
            if let Some(p) = prepared_wo {
                // B2: NEVER unlink prepared `.dat` runs on `commit_batch` error! If `commit_batch`
                // committed durably before returning `Err`, reopen MUST find every manifest run
                // intact; if it failed pre-commit, open-time orphan cleanup removes it safely.
                write_once.discard_uncommitted_after_commit_error(p);
            }
            return Err(e);
        }
    };

    // Step C: Activate committed WriteOnceStore snapshot immediately (infallible!) so
    // PreparedWriteOnceCommit::Drop can never unlink a committed run, then update the mutable keys
    // in HotStateCache and bump committed_tx_id = new_tx_id across ALL 256 shards!
    let wo_snap = match prepared_wo {
        Some(p) => write_once.activate_committed(p),
        None => write_once.snapshot(),
    };
    hot_cache.apply_commit(
        new_tx_id,
        batch
            .nom_state
            .iter()
            .filter(|(k, _)| !is_write_once_key(k))
            .filter_map(|(k, v)| v.latest().map(|opt| (k.as_slice(), opt.as_deref()))),
    );

    // Step D: Open FrontierView(new_tx_id) and publish via AtomicView::store BEFORE signalling Stage 4!
    let snap = backend.snapshot()?;
    debug_assert_eq!(snap.tx_id(), new_tx_id);
    let next_view = Arc::new(FrontierView::with_closed(
        job.new_frontier,
        snap,
        Arc::clone(height_log),
        Arc::clone(hot_cache),
        wo_snap,
        Arc::clone(closed),
    ));
    frontier_view.store(Arc::clone(&next_view));
    Ok(next_view)
}

// ---------------------------------------------------------------------------
// VersionedStore: Unified Stage-4 + Stage-5 Single-Writer Store Manager
// ---------------------------------------------------------------------------

/// Unified v2 versioned store combining `StateBackend`, `HeightLog`, [`WriteOnceStore`], C1
/// `HotStateCache`, sharded `RollbackCache`, `FinalityWatermark`, `AtomicView<FrontierView>`,
/// and the Stage-5 double-buffered FIFO flusher thread.
pub struct VersionedStore {
    backend: Arc<dyn StateBackend>,
    height_log: Arc<HeightLog>,
    write_once: Arc<WriteOnceStore>,
    hot_cache: Arc<HotStateCache>,
    rollback_cache: Arc<RollbackCache>,
    finality: Arc<FinalityWatermark>,
    frontier_view: Arc<AtomicView<FrontierView>>,
    staged_frontier_view: Arc<AtomicView<PinnedStagedView>>,
    closed: Arc<AtomicBool>,
    policy: FlushPolicy,

    // Stage-4 single-writer state:
    base_view: Arc<FrontierView>,
    staged_frontier: HashHeight,
    staging: Arc<RwLock<StagedBatch>>,
    frozen: Option<Arc<RwLock<StagedBatch>>>,
    current_pinned: Arc<PinnedStagedView>,
    in_flight: bool,

    // Stage-5 flusher thread handles:
    job_tx: Option<Sender<FlusherCmd>>,
    done_rx: Receiver<Result<Arc<FrontierView>, StoreError>>,
    flusher_handle: Option<JoinHandle<()>>,
    /// Merges write-once runs, so that Stage 5 does not have to.
    merger_handle: Option<JoinHandle<()>>,
    fatal_error: Option<String>,
    stopped: bool,
}

impl VersionedStore {
    /// Opens a persistent [`RedbEngine`] + [`HeightLog`] + [`WriteOnceStore`] [`VersionedStore`]
    /// under `dir`, automatically reconciling `HeightLog` to the B+Tree's committed
    /// `frontier.height` and cleaning up any uncommitted orphan write-once runs.
    ///
    /// On-disk layout: `<dir>/state.db` + `<dir>/history/{heights.idx, seg_*.dat}` +
    /// `<dir>/write_once/run_*.dat`.
    pub fn open_redb(dir: &Path, cfg: StoreConfig) -> Result<Self, StoreError> {
        let backend: Arc<dyn StateBackend> = Arc::new(RedbEngine::open(dir, cfg.redb_cache_bytes)?);
        let height_log = Arc::new(HeightLog::open_with(dir, cfg.height_log)?);
        Self::from_parts_in_dir(backend, height_log, Some(dir), cfg)
    }

    /// Opens an in-memory [`MemEngine`] + in-memory [`WriteOnceStore`] backed by a [`HeightLog`]
    /// under `dir` (`<dir>/history/{heights.idx, seg_*.dat}`, for deterministic tests and
    /// `MockNode`).
    pub fn open_mem(dir: &Path, cfg: StoreConfig) -> Result<Self, StoreError> {
        let backend: Arc<dyn StateBackend> = Arc::new(MemEngine::new());
        let height_log = Arc::new(HeightLog::open_with(dir, cfg.height_log)?);
        Self::from_parts_in_dir(backend, height_log, None, cfg)
    }

    /// Crate-private test constructor pairing `backend` and `height_log` with an in-memory
    /// [`WriteOnceStore`] (N26/N34: gated behind `#[cfg(test)]` so production callers cannot
    /// accidentally pair a persistent `RedbEngine` with `dir = None`; use [`Self::open_redb`],
    /// [`Self::open_mem`], or [`Self::from_parts_in_dir`] instead).
    #[cfg(test)]
    pub(crate) fn from_parts(
        backend: Arc<dyn StateBackend>,
        height_log: Arc<HeightLog>,
        cfg: StoreConfig,
    ) -> Result<Self, StoreError> {
        Self::from_parts_in_dir(backend, height_log, None, cfg)
    }

    /// Constructs a [`VersionedStore`] from an existing `backend` and `height_log`, opening
    /// [`WriteOnceStore`] under `dir` (`Some(root)` -> `<root>/write_once/`, `None` -> in-memory)
    /// from the committed `NomMeta[WO_MANIFEST_META_KEY]` manifest.
    ///
    /// Persistent backends (including wrappers around [`RedbEngine`]) MUST pass `Some(store_root)`
    /// so committed `NomMeta[WO_MANIFEST_META_KEY]` manifests match on-disk run files; pass `None`
    /// only for ephemeral in-memory backends ([`MemEngine`]).
    pub fn from_parts_in_dir(
        backend: Arc<dyn StateBackend>,
        height_log: Arc<HeightLog>,
        dir: Option<&Path>,
        cfg: StoreConfig,
    ) -> Result<Self, StoreError> {
        let snap = backend.snapshot()?;
        let initial_tx_id = snap.tx_id();
        let frontier = read_frontier_from_snapshot(&*snap)?;

        // Crash recovery: CoW B+Tree's committed frontier is the single source of truth.
        height_log.reconcile_to(frontier.height)?;

        let wo_manifest = snap.get(TableId::NomMeta, WO_MANIFEST_META_KEY)?;
        let write_once = Arc::new(WriteOnceStore::open(dir, wo_manifest.as_deref())?);
        let wo_snap = write_once.snapshot();

        let hot_cache = Arc::new(HotStateCache::with_capacity_bytes(
            cfg.hot_cache_bytes,
            initial_tx_id,
        ));
        let rollback_cache = Arc::new(RollbackCache::new());
        let finality = Arc::new(FinalityWatermark::new());
        let closed = Arc::new(AtomicBool::new(false));
        let base_view = Arc::new(FrontierView::with_closed(
            frontier,
            snap,
            Arc::clone(&height_log),
            Arc::clone(&hot_cache),
            wo_snap,
            Arc::clone(&closed),
        ));
        let frontier_view = Arc::new(AtomicView::new(Arc::clone(&base_view)));
        let current_pinned = Arc::new(PinnedStagedView::from_durable(Arc::clone(&base_view)));
        let staged_frontier_view = Arc::new(AtomicView::new(Arc::clone(&current_pinned)));

        let (job_tx, job_rx) = mpsc::channel::<FlusherCmd>();
        let (done_tx, done_rx) = mpsc::channel::<Result<Arc<FrontierView>, StoreError>>();

        let bg_backend = Arc::clone(&backend);
        let bg_hlog = Arc::clone(&height_log);
        let bg_wo = Arc::clone(&write_once);
        let bg_cache = Arc::clone(&hot_cache);
        let bg_view = Arc::clone(&frontier_view);
        let bg_closed = Arc::clone(&closed);
        let flusher_handle = thread::Builder::new()
            .name("zenon-store-flusher".into())
            .spawn(move || {
                while let Ok(cmd) = job_rx.recv() {
                    match cmd {
                        FlusherCmd::Shutdown => break,
                        FlusherCmd::Flush(job) => {
                            let res = run_stage5_flush_job(
                                job,
                                &bg_backend,
                                &bg_hlog,
                                &bg_wo,
                                &bg_cache,
                                &bg_view,
                                &bg_closed,
                            );
                            if done_tx.send(res).is_err() {
                                break;
                            }
                        }
                    }
                }
            })?;
        let merger_handle = write_once.spawn_merger()?;

        Ok(Self {
            backend,
            height_log,
            write_once,
            hot_cache,
            rollback_cache,
            finality,
            frontier_view,
            staged_frontier_view,
            closed,
            policy: cfg.flush_policy,
            base_view,
            staged_frontier: frontier,
            staging: Arc::new(RwLock::new(StagedBatch::default())),
            frozen: None,
            current_pinned,
            in_flight: false,
            job_tx: Some(job_tx),
            done_rx,
            flusher_handle: Some(flusher_handle),
            merger_handle: Some(merger_handle),
            fatal_error: None,
            stopped: false,
        })
    }

    /// Returns `true` if the store has latched a fatal Stage-5 or post-commit error and halted
    /// further mutations (B1), or if a panic has cut off a change of `B_staging`.
    #[inline]
    #[must_use]
    pub fn is_fatally_halted(&self) -> bool {
        self.fatal_error().is_some()
    }

    /// The failure that ended the store (see [`Self::is_fatally_halted`]), whatever else has failed
    /// since.
    #[inline]
    #[must_use]
    pub fn fatal_error(&self) -> Option<&str> {
        // What is staged may be half a momentum, which must not get to disk when the node stops.
        let is_half = self.staging.is_poisoned();
        let half = is_half.then_some("panic while a change was staged");
        self.fatal_error.as_deref().or(half)
    }

    #[inline]
    fn check_healthy(&self) -> Result<(), StoreError> {
        if let Some(msg) = self.fatal_error() {
            return Err(StoreError::Corrupt(format!("store fatally halted: {msg}")));
        }
        if self.stopped {
            return Err(StoreError::Closed);
        }
        Ok(())
    }

    fn latch_fatal(&mut self, context: &str, err: StoreError) -> StoreError {
        let msg = format!("{context}: {err}");
        if self.fatal_error.is_none() {
            self.fatal_error = Some(msg);
        }
        if err.is_fatal_io_or_corrupt() {
            err
        } else {
            StoreError::Corrupt(format!("store fatally halted ({context}): {err}"))
        }
    }

    /// Returns a lock-free handle to the latest durably committed [`FrontierView`] for
    /// concurrent readers (RPC, P2P, Stage-3 prefetcher).
    #[inline]
    #[must_use]
    pub fn frontier_view(&self) -> Arc<FrontierView> {
        self.frontier_view.load()
    }

    /// Returns a shared handle to the [`AtomicView<FrontierView>`] (e.g. for Stage-3 prefetchers).
    #[inline]
    #[must_use]
    pub fn shared_frontier_view(&self) -> Arc<AtomicView<FrontierView>> {
        Arc::clone(&self.frontier_view)
    }

    /// Returns a shared handle to the [`HotStateCache`].
    #[inline]
    #[must_use]
    pub fn hot_cache(&self) -> Arc<HotStateCache> {
        Arc::clone(&self.hot_cache)
    }

    /// Returns a shared handle to the [`HeightLog`].
    #[inline]
    #[must_use]
    pub fn height_log(&self) -> Arc<HeightLog> {
        Arc::clone(&self.height_log)
    }

    /// Returns a shared handle to the [`WriteOnceStore`], whose merges can be ended with it while
    /// the store is in use.
    #[inline]
    #[must_use]
    pub fn write_once(&self) -> Arc<WriteOnceStore> {
        Arc::clone(&self.write_once)
    }

    /// Returns `(bloom_bytes, index_bytes)` resident in RAM across active write-once runs.
    #[inline]
    #[must_use]
    pub fn write_once_ram_bytes(&self) -> (usize, usize) {
        self.write_once.ram_usage_bytes()
    }

    /// Returns the number of active sorted runs currently backing the write-once store.
    #[inline]
    #[must_use]
    pub fn write_once_run_count(&self) -> usize {
        self.write_once.run_count()
    }

    /// Returns a cloned snapshot of the active [`WriteOnceManifest`] for read-only telemetry.
    #[inline]
    #[must_use]
    pub fn write_once_manifest(&self) -> WriteOnceManifest {
        self.write_once.manifest()
    }

    /// Returns the summed entry count across all active write-once runs for read-only telemetry.
    #[inline]
    #[must_use]
    pub fn write_once_entry_count_estimate(&self) -> u64 {
        self.write_once.snapshot().entry_count_estimate()
    }

    /// Returns a shared handle to the [`RollbackCache`].
    #[inline]
    #[must_use]
    pub fn rollback_cache(&self) -> Arc<RollbackCache> {
        Arc::clone(&self.rollback_cache)
    }

    /// Returns a shared handle to the [`FinalityWatermark`].
    #[inline]
    #[must_use]
    pub fn finality(&self) -> Arc<FinalityWatermark> {
        Arc::clone(&self.finality)
    }

    /// Returns the latest staged frontier [`HashHeight`] (including uncommitted `B_staging`).
    #[inline]
    #[must_use]
    pub const fn staged_frontier(&self) -> HashHeight {
        self.staged_frontier
    }

    /// Returns the latest durably committed frontier [`HashHeight`] known to Stage 4.
    #[inline]
    #[must_use]
    pub fn durable_frontier(&self) -> HashHeight {
        self.frontier_view.load().frontier()
    }

    /// Publishes an immutable [`PinnedStagedView`] reflecting the exact current Stage-4 state
    /// (`B_staging(<= seq) -> B_frozen -> base_view`) into `self.current_pinned` and the lock-free
    /// `AtomicView<PinnedStagedView>`.
    fn publish_pinned_view(&mut self) {
        let (staging_seq, staging_records, has_staging) = {
            let guard = self.staging.read();
            (guard.seq, guard.records.len(), guard.has_pending_writes())
        };
        let pinned = Arc::new(PinnedStagedView {
            staged_frontier: self.staged_frontier,
            staging_seq,
            staging_records,
            staging: if has_staging {
                Some(Arc::clone(&self.staging))
            } else {
                None
            },
            frozen: self.frozen.as_ref().map(Arc::clone),
            base_view: Arc::clone(&self.base_view),
        });
        self.staged_frontier_view.store(Arc::clone(&pinned));
        self.current_pinned = pinned;
    }

    /// Returns a lock-free handle to the latest immutable [`PinnedStagedView`] (observing
    /// `B_staging -> B_frozen -> FrontierView`, strictly isolated from subsequent writes).
    #[inline]
    #[must_use]
    pub fn pinned_staged_view(&self) -> Arc<PinnedStagedView> {
        Arc::clone(&self.current_pinned)
    }

    /// Returns a shared handle to the lock-free [`AtomicView<PinnedStagedView>`] for concurrent
    /// readers (`MomentumPool`, `AccountPool`, `ChainCache`, `Consensus`).
    #[inline]
    #[must_use]
    pub fn shared_staged_view(&self) -> Arc<AtomicView<PinnedStagedView>> {
        Arc::clone(&self.staged_frontier_view)
    }

    /// Returns the number of momentums currently buffered in `B_staging`.
    #[inline]
    #[must_use]
    pub fn staging_len(&self) -> usize {
        self.staging.read().len()
    }

    /// Returns `true` if a `B_frozen` batch is currently flushing in Stage 5.
    #[inline]
    #[must_use]
    pub const fn has_frozen_in_flight(&self) -> bool {
        self.in_flight
    }

    /// Borrows the complete Stage-4 [`StagedBatchView`] (`B_staging -> B_frozen -> FrontierView`).
    #[must_use]
    pub fn staged_view(&self) -> StagedBatchView<'_> {
        StagedBatchView {
            pinned: &self.current_pinned,
        }
    }

    /// Lock-free historical ancestor reconstruction from the current durable [`FrontierView`].
    pub fn historical_view(&self, target_height: u64) -> Result<HistoricalView, StoreError> {
        HistoricalView::reconstruct(
            self.frontier_view.load(),
            target_height,
            &self.rollback_cache,
        )
    }

    /// Reconstructs `NomState` at any height `<= staged_frontier.height` (including staged/frozen heights).
    pub fn staged_historical_view(&self, target_height: u64) -> Result<HistoricalView, StoreError> {
        self.staged_view()
            .historical_view(target_height, &self.rollback_cache)
    }

    /// Reads a node-local metadata key from `TableId::NomMeta` (observing staged writes too).
    pub fn get_metadata(&self, key: &[u8]) -> Result<Option<Vec<u8>>, StoreError> {
        if self.stopped {
            return Err(StoreError::Closed);
        }
        self.staged_view().get(TableId::NomMeta, key)
    }

    /// Durably writes a node-local metadata key into `TableId::NomMeta` while maintaining strict
    /// C1 `commit_tx_id` lockstep across `HotStateCache` and `FrontierView`.
    pub fn put_metadata(&mut self, key: &[u8], value: &[u8]) -> Result<(), StoreError> {
        self.check_healthy()?;
        if key == COMMIT_TX_ID_KEY || key == WO_MANIFEST_META_KEY {
            return Err(StoreError::InvalidArgument(
                "cannot overwrite reserved store metadata key".into(),
            ));
        }
        self.drain()?;
        let mut wb = WriteBatch::new();
        wb.put(TableId::NomMeta, key.to_vec(), value.to_vec());
        // A commit that fails may be on disk nevertheless. Writing the same key again is harmless,
        // so it does not end the store.
        self.commit_beside_nom_state(wb, "post-commit put_metadata snapshot failed")
    }

    /// Commits writes to other tables than `NomState` and publishes them. Nothing may be staged.
    fn commit_beside_nom_state(
        &mut self,
        wb: WriteBatch,
        on_snapshot_error: &str,
    ) -> Result<(), StoreError> {
        let new_tx_id = self.backend.commit_batch(wb)?;
        self.hot_cache.apply_commit(new_tx_id, std::iter::empty());
        let snap = self
            .backend
            .snapshot()
            .map_err(|e| self.latch_fatal(on_snapshot_error, e))?;
        let next_view = Arc::new(FrontierView::with_closed(
            self.base_view.frontier(),
            snap,
            Arc::clone(&self.height_log),
            Arc::clone(&self.hot_cache),
            self.write_once.snapshot(),
            Arc::clone(&self.closed),
        ));
        self.frontier_view.store(Arc::clone(&next_view));
        self.base_view = next_view;
        self.publish_pinned_view();
        Ok(())
    }

    /// Reads a consensus entry from `TableId::Consensus` (observing staged writes too).
    pub fn get_consensus(&self, key: &[u8]) -> Result<Option<Vec<u8>>, StoreError> {
        if self.stopped {
            return Err(StoreError::Closed);
        }
        self.staged_view().get(TableId::Consensus, key)
    }

    /// Returns a bidirectional iterator over all keys in `TableId::Consensus` starting with
    /// `prefix` (linearizable across `B_staging -> B_frozen -> FrontierView`).
    pub fn iter_consensus_prefix(&self, prefix: &[u8]) -> Result<KvIter, StoreError> {
        if self.stopped {
            return Err(StoreError::Closed);
        }
        self.staged_view().prefix_iter(TableId::Consensus, prefix)
    }

    /// Stages `ops` (`Put` / `Delete`) into `B_staging`'s `TableId::Consensus` map without
    /// forcing a per-call Stage-5 `drain()` or `fdatasync`.
    ///
    /// Staged consensus entries are immediately visible through [`Self::get_consensus`],
    /// [`Self::iter_consensus_prefix`], [`Self::staged_view`], and [`Self::pinned_staged_view`],
    /// and are flushed atomically with the next Stage-5 batch commit (or on [`Self::drain`],
    /// [`Self::pop_to`], [`Self::put_metadata`], or [`Self::stop`]) while maintaining strict C1
    /// `commit_tx_id` lockstep.
    pub fn put_consensus_batch(&mut self, ops: &[TableWrite]) -> Result<(), StoreError> {
        self.check_healthy()?;
        let _ = self.poll_completed_frozen()?;
        if ops.is_empty() {
            return Ok(());
        }

        let mut delta_bytes = 0usize;
        for op in ops {
            match op {
                TableWrite::Put(k, v) => delta_bytes += k.len() + v.len(),
                TableWrite::Delete(k) => delta_bytes += k.len(),
            }
        }
        let projected_bytes = self.staging.read().staged_bytes.saturating_add(delta_bytes);
        let will_flush = projected_bytes >= self.policy.max_staged_bytes.max(1);
        if will_flush && self.in_flight {
            self.wait_for_frozen()?;
        }

        {
            let mut staging = self.staging.write();
            if staging.first_staged_at.is_none() {
                staging.first_staged_at = Some(Instant::now());
            }
            staging.seq += 1;
            let seq = staging.seq;
            for op in ops {
                match op {
                    TableWrite::Put(k, v) => {
                        staging
                            .consensus
                            .entry(k.clone())
                            .or_default()
                            .push(seq, Some(v.clone()));
                    }
                    TableWrite::Delete(k) => {
                        staging
                            .consensus
                            .entry(k.clone())
                            .or_default()
                            .push(seq, None);
                    }
                }
            }
            staging.staged_bytes = projected_bytes;
        }
        self.publish_pinned_view();

        if will_flush {
            self.handoff_staging_to_stage5()?;
        }
        Ok(())
    }

    /// Stages `(key, value)` into `TableId::Consensus` (linearizable immediately; flushed
    /// atomically with the next Stage-5 batch commit or drain barrier).
    pub fn put_consensus(&mut self, key: &[u8], value: &[u8]) -> Result<(), StoreError> {
        self.put_consensus_batch(&[TableWrite::Put(key.to_vec(), value.to_vec())])
    }

    /// Stages deletion of `key` in `TableId::Consensus` (linearizable immediately; flushed
    /// atomically with the next Stage-5 batch commit or drain barrier).
    pub fn delete_consensus(&mut self, key: &[u8]) -> Result<(), StoreError> {
        self.put_consensus_batch(&[TableWrite::Delete(key.to_vec())])
    }

    /// Non-blocking poll for Stage-5 `B_frozen` completion (C1 Rule 5 atomic swap at momentum boundary).
    fn poll_completed_frozen(&mut self) -> Result<bool, StoreError> {
        if !self.in_flight {
            return Ok(false);
        }
        match self.done_rx.try_recv() {
            Ok(Ok(next_view)) => {
                self.frozen = None;
                self.in_flight = false;
                self.base_view = next_view;
                self.publish_pinned_view();
                Ok(true)
            }
            Ok(Err(e)) => {
                self.frozen = None;
                self.in_flight = false;
                Err(self.latch_fatal("stage-5 flush failed", e))
            }
            Err(TryRecvError::Empty) => Ok(false),
            Err(TryRecvError::Disconnected) => {
                self.frozen = None;
                self.in_flight = false;
                Err(self.latch_fatal("stage-5 flusher disconnected", StoreError::Closed))
            }
        }
    }

    /// Blocks until any in-flight `B_frozen` batch finishes in Stage 5 and atomically swaps
    /// `(B_frozen = None, base_view = new_frontier_view)`.
    fn wait_for_frozen(&mut self) -> Result<(), StoreError> {
        if !self.in_flight {
            return Ok(());
        }
        match self.done_rx.recv() {
            Ok(Ok(next_view)) => {
                self.frozen = None;
                self.in_flight = false;
                self.base_view = next_view;
                self.publish_pinned_view();
                Ok(())
            }
            Ok(Err(e)) => {
                self.frozen = None;
                self.in_flight = false;
                Err(self.latch_fatal("stage-5 flush failed", e))
            }
            Err(_) => {
                self.frozen = None;
                self.in_flight = false;
                Err(self.latch_fatal("stage-5 flusher disconnected", StoreError::Closed))
            }
        }
    }

    /// Promotes non-empty `B_staging` to `B_frozen` and hands it off to Stage 5 (waiting for any
    /// prior `B_frozen` first so at most 1 frozen batch is ever in flight).
    fn handoff_staging_to_stage5(&mut self) -> Result<(), StoreError> {
        self.check_healthy()?;
        if !self.staging.read().has_pending_writes() {
            return Ok(());
        }
        self.wait_for_frozen()?;
        if self.job_tx.is_none() {
            return Err(self.latch_fatal("stage-5 flusher unavailable", StoreError::Closed));
        }
        let batch = std::mem::replace(
            &mut self.staging,
            Arc::new(RwLock::new(StagedBatch::default())),
        );
        self.frozen = Some(Arc::clone(&batch));
        self.in_flight = true;
        let send_err = self
            .job_tx
            .as_ref()
            .expect("checked job_tx is Some")
            .send(FlusherCmd::Flush(FlushJob {
                batch,
                new_frontier: self.staged_frontier,
            }))
            .is_err();
        if send_err {
            self.frozen = None;
            self.in_flight = false;
            return Err(self.latch_fatal("stage-5 flusher send failed", StoreError::Closed));
        }
        self.publish_pinned_view();
        Ok(())
    }

    /// Stages one verified momentum after verifying `expected_previous == self.staged_frontier`
    /// (both height AND hash, matching Go `versioned_db.go` frontier continuity check).
    pub fn stage_momentum_checked(
        &mut self,
        input: MomentumCommitInput,
        expected_previous: HashHeight,
    ) -> Result<(), StoreError> {
        self.check_healthy()?;
        if expected_previous != self.staged_frontier {
            return Err(StoreError::InvalidArgument(format!(
                "previous identifier {:?} does not match staged frontier {:?}",
                expected_previous, self.staged_frontier
            )));
        }
        self.stage_momentum(input)
    }

    /// Stages one verified momentum into `B_staging` with 0-miss in-RAM `rb_patch` synthesis
    /// across `NomState` and `ChainCache`, automatically triggering Stage-5 handoff whenever any
    /// [`FlushPolicy`] threshold fires.
    ///
    /// Atomic on error (B1): if an in-flight `B_frozen` flush has failed or fails when awaiting
    /// handoff capacity, `fatal_error` is latched and `B_staging` / `staged_frontier` remain
    /// untouched.
    pub fn stage_momentum(&mut self, input: MomentumCommitInput) -> Result<(), StoreError> {
        self.check_healthy()?;
        // C1 Rule 5: atomically swap completed B_frozen at momentum boundary (or latch fatal error).
        let _ = self.poll_completed_frozen()?;

        let expected_h = self.staged_frontier.height.saturating_add(1);
        if input.identifier.height != expected_h {
            return Err(StoreError::InvalidArgument(format!(
                "non-contiguous momentum height {}: expected {}",
                input.identifier.height, expected_h
            )));
        }
        for op in &input.meta_ops {
            let k = match op {
                TableWrite::Put(k, _) | TableWrite::Delete(k) => k.as_slice(),
            };
            if k == COMMIT_TX_ID_KEY || k == WO_MANIFEST_META_KEY {
                return Err(StoreError::InvalidArgument(
                    "cannot write reserved store metadata key in meta_ops".into(),
                ));
            }
        }

        let h = input.identifier.height;
        let id_bytes = input.identifier.serialize();
        let h_by_hash_k = height_by_hash_key(input.identifier.hash);
        let h_bytes = h.to_be_bytes();
        let entry_by_h_k = entry_by_height_key(h);

        // 1. Build full NomState forward patch (user patch + exact Go set_frontier order:
        //    [0x00], [0x01]||hash, [0x02]||be_u64(h)).
        let mut full_nom_patch = input.nom_patch;
        full_nom_patch.put(FRONTIER_IDENTIFIER_KEY, &id_bytes);
        full_nom_patch.put(&h_by_hash_k, &h_bytes);
        full_nom_patch.put(&entry_by_h_k, &input.momentum_proto);

        // 2. Build full ChainCache forward patch (user cache patch + [0x00] frontier).
        let mut full_cache_patch = input.chain_cache_patch;
        full_cache_patch.put(FRONTIER_IDENTIFIER_KEY, &id_bytes);

        // 3. 0-miss in-RAM rollback synthesis against StagedBatchView BEFORE updating B_staging!
        let (nom_rb_dump, cache_rb_dump) = {
            let view = self.staged_view();
            let mut nom_rb = Patch::with_capacity(full_nom_patch.len());
            for (k, _) in full_nom_patch.iter() {
                match view.get(TableId::NomState, k)? {
                    Some(prev) => nom_rb.put(k, &prev),
                    None => nom_rb.delete(k),
                }
            }
            (
                nom_rb.dump(),
                chain_cache_rollback(&view, &full_cache_patch)?,
            )
        };

        let nom_patch_dump = full_nom_patch.dump();

        // Compute exact projected delta_bytes BEFORE mutating B_staging so we can check
        // FlushPolicy and wait_for_frozen() atomically before altering staging/staged_frontier!
        let mut delta_bytes = input.momentum_proto.len()
            + nom_patch_dump.len()
            + nom_rb_dump.len()
            + cache_rb_dump.len();
        for (k, opt_v) in full_nom_patch.iter() {
            if parse_entry_by_height_key(k).is_none() {
                delta_bytes += k.len() + opt_v.map_or(0, <[u8]>::len);
            }
        }
        for (k, opt_v) in full_cache_patch.iter() {
            delta_bytes += k.len() + opt_v.map_or(0, <[u8]>::len);
        }
        for op in &input.consensus_ops {
            match op {
                TableWrite::Put(k, v) => delta_bytes += k.len() + v.len(),
                TableWrite::Delete(k) => delta_bytes += k.len(),
            }
        }
        for op in &input.meta_ops {
            match op {
                TableWrite::Put(k, v) => delta_bytes += k.len() + v.len(),
                TableWrite::Delete(k) => delta_bytes += k.len(),
            }
        }

        let (projected_count, projected_bytes, projected_age) = {
            let s = self.staging.read();
            (
                s.len() + 1,
                s.staged_bytes.saturating_add(delta_bytes),
                s.age(),
            )
        };
        let will_flush =
            self.policy
                .should_flush(projected_count, projected_bytes, projected_age, false);
        if will_flush && self.in_flight {
            // B1: Join in-flight B_frozen BEFORE mutating B_staging / staged_frontier so a
            // Stage-5 failure latches cleanly without leaving a partially staged height behind!
            self.wait_for_frozen()?;
        }

        // 4. Update B_staging across all three domains (routing [0x02]||h strictly to momentums/HeightLog!).
        let mom_arc: Arc<[u8]> = Arc::from(input.momentum_proto);
        {
            let mut staging = self.staging.write();
            if staging.first_staged_at.is_none() {
                staging.first_staged_at = Some(Instant::now());
            }
            staging.seq += 1;
            let seq = staging.seq;
            for (k, opt_v) in full_nom_patch.iter() {
                if let Some(mh) = parse_entry_by_height_key(k) {
                    if let Some(v) = opt_v {
                        let bytes = if mh == h && v == mom_arc.as_ref() {
                            Arc::clone(&mom_arc)
                        } else {
                            Arc::from(v)
                        };
                        staging.momentums.insert(mh, bytes);
                    } else {
                        staging.momentums.remove(&mh);
                    }
                } else {
                    staging
                        .nom_state
                        .entry(k.to_vec())
                        .or_default()
                        .push(seq, opt_v.map(|v| v.to_vec()));
                }
            }
            staging.push_chain_cache(seq, h, &full_cache_patch, cache_rb_dump);
            for op in input.consensus_ops {
                match op {
                    TableWrite::Put(k, v) => {
                        staging.consensus.entry(k).or_default().push(seq, Some(v));
                    }
                    TableWrite::Delete(k) => {
                        staging.consensus.entry(k).or_default().push(seq, None);
                    }
                }
            }
            for op in input.meta_ops {
                match op {
                    TableWrite::Put(k, v) => {
                        staging.meta.entry(k).or_default().push(seq, Some(v));
                    }
                    TableWrite::Delete(k) => {
                        staging.meta.entry(k).or_default().push(seq, None);
                    }
                }
            }

            staging.records.push(StagedHeightRecord {
                height: h,
                momentum_proto: mom_arc,
                nom_patch_dump,
                nom_rb_dump,
            });
            staging.staged_bytes = projected_bytes;
        }
        self.staged_frontier = input.identifier;
        self.publish_pinned_view();

        // 5. Hand off to Stage 5 if FlushPolicy fired (in_flight is already false if it was set).
        if will_flush {
            self.handoff_staging_to_stage5()?;
        }
        Ok(())
    }

    /// Stages the `ChainCache` rows of a momentum that `NomState` already has, for a cache that is
    /// behind it: `patch`, its inverse and the frontier, as [`Self::stage_momentum`] does.
    ///
    /// The caller hands them to Stage 5 ([`Self::flush_if_idle`], [`Self::drain`]) unless they
    /// reach [`FlushPolicy::max_staged_bytes`] before.
    pub fn stage_chain_cache(
        &mut self,
        identifier: HashHeight,
        mut patch: Patch,
    ) -> Result<(), StoreError> {
        self.check_healthy()?;
        let _ = self.poll_completed_frozen()?;
        let height = identifier.height;
        let rollback = {
            let view = self.staged_view();
            let cached = self.staged_chain_cache_frontier()?;
            if height != cached.height.saturating_add(1) || height > self.staged_frontier.height {
                return Err(StoreError::InvalidArgument(format!(
                    "chain cache at height {} below frontier {}: height {height} does not follow",
                    cached.height, self.staged_frontier.height
                )));
            }
            patch.put(FRONTIER_IDENTIFIER_KEY, &identifier.serialize());
            chain_cache_rollback(&view, &patch)?
        };
        let full = {
            let mut staging = self.staging.write();
            if staging.first_staged_at.is_none() {
                staging.first_staged_at = Some(Instant::now());
            }
            staging.seq += 1;
            let seq = staging.seq;
            let bytes = patch.encoded_len().saturating_add(rollback.len());
            staging.staged_bytes = staging.staged_bytes.saturating_add(bytes);
            staging.push_chain_cache(seq, height, &patch, rollback);
            staging.staged_bytes >= self.policy.max_staged_bytes.max(1)
        };
        self.publish_pinned_view();
        if full {
            self.handoff_staging_to_stage5()?;
        }
        Ok(())
    }

    fn staged_chain_cache_frontier(&self) -> Result<HashHeight, StoreError> {
        let raw = self
            .staged_view()
            .get(TableId::ChainCache, FRONTIER_IDENTIFIER_KEY)?;
        raw.map_or(Ok(HashHeight::ZERO), |raw| {
            deserialize_hash_height(&raw).map_err(|e| {
                StoreError::Corrupt(format!("corrupt chain cache frontier at [0x00]: {e}"))
            })
        })
    }

    /// Deletes every row of `ChainCache` and `ChainCacheRb` durably. The frontier of the cache goes
    /// in the first commit, so that a cache of which only a part is deleted has none.
    pub fn clear_chain_cache(&mut self) -> Result<(), StoreError> {
        self.check_healthy()?;
        self.drain()?;
        for table in [TableId::ChainCache, TableId::ChainCacheRb] {
            loop {
                // The raw rows: also those that no reader of the cache can decode.
                let rows = self.base_view.snapshot().range(table, &[], &[])?;
                let mut wb = WriteBatch::new();
                for row in rows.take(CLEAR_CHAIN_CACHE_ROWS) {
                    wb.delete(table, row?.0);
                }
                if wb.is_empty() {
                    break;
                }
                // If a commit that failed is on disk nevertheless, the views show rows that are
                // gone, and the next momentum would put its frontier on top of the rest.
                self.commit_beside_nom_state(wb, "post-commit clear_chain_cache snapshot failed")
                    .map_err(|e| self.latch_fatal("clear_chain_cache failed", e))?;
            }
        }
        Ok(())
    }

    /// Triggers an immediate Stage-5 flush of non-empty `B_staging` when Stage 3->4 input is idle
    /// (giving sub-millisecond tip commit latency with zero IBD/tip mode switch!).
    pub fn flush_if_idle(&mut self) -> Result<(), StoreError> {
        self.check_healthy()?;
        let _ = self.poll_completed_frozen()?;
        if self.staging.read().has_pending_writes() {
            self.handoff_staging_to_stage5()?;
        }
        Ok(())
    }

    /// Mandatory Stage-5 drain barrier: flushes any non-empty `B_staging` and blocks until
    /// Stage 5 has durably committed all in-flight data (`B_staging` and `B_frozen` both empty).
    pub fn drain(&mut self) -> Result<(), StoreError> {
        self.check_healthy()?;
        self.handoff_staging_to_stage5()?;
        self.wait_for_frozen()?;
        debug_assert!(!self.staging.read().has_pending_writes());
        debug_assert!(self.frozen.is_none());
        debug_assert!(!self.in_flight);
        Ok(())
    }

    /// Rewinds the store cleanly to `target_height` following the exact crash-safe & C1-exact
    /// commit-before-truncate order:
    /// 1. Check [`FinalityWatermark`].
    /// 2. Full Stage-5 [`Self::drain`] barrier.
    /// 3. Read inverse rollbacks `frontier down to target_height + 1` from `HeightLog` + `ChainCacheRb`
    ///    (failing closed BEFORE any mutation if any popped height lies outside the
    ///    100-height `ChainCacheRb` window — B2) and apply ALL inverse writes in **ONE atomic
    ///    `StateBackend::commit_batch`** (`fdatasync`, strictly monotonic `new_tx_id = prev + 1`)
    ///    **BEFORE** touching `HeightLog`!
    /// 4. Call [`HeightLog::pop_above`] ONLY AFTER `redb` rollback is durable. It leaves the records
    ///    read in step 3 to the views from before, which stay complete, also for whoever takes one
    ///    of them until step 5.
    /// 5. Call [`HotStateCache::apply_rollback(new_tx_id, ...)`] (all 256 shards),
    ///    [`RollbackCache::purge()`], and publish the rewound [`FrontierView`]!
    pub fn pop_to(&mut self, target_height: u64) -> Result<(), StoreError> {
        self.rewind(target_height, true)
    }

    /// [`Self::pop_to`] without the chain cache, which stays at its height, so that a rollback may
    /// go as deep as it likes. It is for a store without readers: the views from before lose the
    /// momentums that are removed.
    pub fn pop_nom_to(&mut self, target_height: u64) -> Result<(), StoreError> {
        self.rewind(target_height, false)
    }

    /// Takes the chain cache alone back to `target_height`, in one commit.
    pub fn pop_chain_cache(&mut self, target_height: u64) -> Result<(), StoreError> {
        self.check_healthy()?;
        self.drain()?;
        let from = self.staged_chain_cache_frontier()?.height;
        if target_height > from {
            return Err(StoreError::InvalidArgument(format!(
                "cannot pop the chain cache to {target_height} above its height {from}"
            )));
        }
        if target_height == from {
            return Ok(());
        }
        let mut wb = WriteBatch::new();
        unwind_chain_cache(&**self.base_view.snapshot(), from, target_height, &mut wb)?;
        self.commit_beside_nom_state(wb, "post-commit pop_chain_cache snapshot failed")
            .map_err(|e| self.latch_fatal("pop_chain_cache failed", e))
    }

    fn rewind(&mut self, target_height: u64, with_chain_cache: bool) -> Result<(), StoreError> {
        self.check_healthy()?;
        // Step 1: Enforce FinalityWatermark BEFORE touching anything.
        self.finality.check_pop(target_height)?;

        // Step 2: Drain Stage 5 so Stage 4 is the sole writer.
        self.drain()?;

        let frontier_height = self.base_view.frontier().height;
        if target_height > frontier_height {
            return Err(StoreError::InvalidArgument(format!(
                "cannot pop_to({target_height}) above frontier height {frontier_height}"
            )));
        }
        if target_height == frontier_height {
            return Ok(());
        }

        // Step 3: Collect inverse mutations for `frontier_height down to target_height + 1`.
        // Fails closed BEFORE mutating redb or HeightLog if any ChainCacheRb entry is missing (B2).
        let mut wb = WriteBatch::new();
        if with_chain_cache {
            let snap = self.base_view.snapshot();
            unwind_chain_cache(&**snap, frontier_height, target_height, &mut wb)?;
        }
        let mut nom_rb_merged: BTreeMap<Vec<u8>, Option<Vec<u8>>> = BTreeMap::new();
        // Only a rollback of both has readers who may want them.
        let mut removed = self.height_log.removed_records();

        for h in ((target_height + 1)..=frontier_height).rev() {
            let record = self.height_log.read_record(h)?;
            let nom_rb = Patch::from_dump(&record.rollback)?;
            if with_chain_cache {
                removed.push(record);
            }
            for (k, opt_v) in nom_rb.iter() {
                if parse_entry_by_height_key(k).is_some() {
                    // [0x02]||be_u64(h) is physically owned by HeightLog, not NomState B+Tree.
                    continue;
                }
                nom_rb_merged.insert(k.to_vec(), opt_v.map(|v| v.to_vec()));
            }
        }

        let mut wo_rb_entries: Vec<(Vec<u8>, Option<Vec<u8>>)> = Vec::new();
        for (k, opt_v) in &nom_rb_merged {
            if is_write_once_key(k) {
                wo_rb_entries.push((k.clone(), opt_v.clone()));
            } else {
                match opt_v {
                    Some(v) => wb.put(TableId::NomState, k.clone(), v.clone()),
                    None => wb.delete(TableId::NomState, k.clone()),
                }
            }
        }
        // Step 3b: Prepare WriteOnceStore rollback run (tombstones / restored values) BEFORE
        // committing the atomic redb WriteBatch so the new manifest is persisted in the exact
        // same Durability::Immediate transaction!
        let prepared_wo = if !wo_rb_entries.is_empty() {
            let prepared =
                self.write_once
                    .prepare_commit(wo_rb_entries, target_height, frontier_height)?;
            wb.put(
                TableId::NomMeta,
                WO_MANIFEST_META_KEY.to_vec(),
                prepared.manifest_bytes().to_vec(),
            );
            Some(prepared)
        } else {
            None
        };

        // CRITICAL ORDER: Commit `redb` rollback durably BEFORE truncating `HeightLog`!
        // N31: Any `commit_batch` error is ambiguous (may have committed durably before returning
        // `Err`), so ALWAYS discard the prepared write-once handle WITHOUT unlinking `.dat` files
        // (B2) AND latch fatal immediately so in-memory state can never diverge from disk!
        let new_tx_id = match self.backend.commit_batch(wb) {
            Ok(tx_id) => tx_id,
            Err(e) => {
                if let Some(p) = prepared_wo {
                    self.write_once.discard_uncommitted_after_commit_error(p);
                }
                return Err(self.latch_fatal("pop_to backend commit failed", e));
            }
        };

        // Activate committed WriteOnceStore snapshot immediately after redb commit succeeds so
        // PreparedWriteOnceCommit::Drop can never unlink a committed run!
        let wo_snap = match prepared_wo {
            Some(p) => self.write_once.activate_committed(p),
            None => self.write_once.snapshot(),
        };

        // Step 4: Truncate HeightLog ONLY AFTER `redb` rollback is durable.
        // Any error AFTER `backend.commit_batch(wb)` latches fatal_error immediately (B1)!
        self.height_log
            .pop_above(target_height, removed)
            .map_err(|e| self.latch_fatal("post-commit pop_to HeightLog::pop_above failed", e))?;

        // Step 5: Bump ALL 256 HotStateCache shards (mutable keys), purge RollbackCache, and
        // publish rewound FrontierView + PinnedStagedView!
        self.hot_cache.apply_rollback(
            new_tx_id,
            nom_rb_merged
                .iter()
                .filter(|(k, _)| !is_write_once_key(k))
                .map(|(k, v)| (k.as_slice(), v.as_deref())),
        );
        self.rollback_cache.purge();

        let new_snap = self
            .backend
            .snapshot()
            .map_err(|e| self.latch_fatal("post-commit pop_to snapshot failed", e))?;
        debug_assert_eq!(new_snap.tx_id(), new_tx_id);
        let rewound_frontier = read_frontier_from_snapshot(&*new_snap)
            .map_err(|e| self.latch_fatal("post-commit pop_to frontier read failed", e))?;
        debug_assert_eq!(rewound_frontier.height, target_height);

        let next_view = Arc::new(FrontierView::with_closed(
            rewound_frontier,
            new_snap,
            Arc::clone(&self.height_log),
            Arc::clone(&self.hot_cache),
            wo_snap,
            Arc::clone(&self.closed),
        ));
        self.frontier_view.store(Arc::clone(&next_view));
        self.base_view = next_view;
        self.staged_frontier = rewound_frontier;
        self.publish_pinned_view();
        Ok(())
    }

    /// Rewinds the store by exactly one momentum (`pop_to(staged_frontier.height - 1)`).
    pub fn pop(&mut self) -> Result<(), StoreError> {
        self.check_healthy()?;
        if self.staged_frontier.height == 0 {
            return Err(StoreError::InvalidArgument("cannot pop at height 0".into()));
        }
        self.pop_to(self.staged_frontier.height - 1)
    }

    /// Drains all staged/in-flight batches (unless a fatal error is latched!), cleanly shuts
    /// down the Stage-5 flusher thread, revokes every live [`FrontierView`]/[`HistoricalView`]
    /// and [`HeightLog`] handle so subsequent reads return [`StoreError::Closed`] (B2), and closes
    /// the [`StateBackend`]. The process may end after that without dropping the store.
    pub fn stop(&mut self) -> Result<(), StoreError> {
        if self.stopped {
            self.closed.store(true, AtomicOrdering::Release);
            self.height_log.close();
            return match &self.fatal_error {
                Some(msg) => Err(StoreError::Corrupt(format!("store fatally halted: {msg}"))),
                None => Ok(()),
            };
        }
        // The drain must not wait for a merge.
        self.write_once.stop_merging();
        // The lock that knows of a panic goes away below.
        self.fatal_error = self.fatal_error().map(str::to_owned);
        // B1: NEVER hand off or drain B_staging once a fatal error has been latched!
        let drain_res = if let Some(ref msg) = self.fatal_error {
            Err(StoreError::Corrupt(format!("store fatally halted: {msg}")))
        } else {
            self.drain()
        };
        self.stopped = true;
        self.staging = Arc::new(RwLock::new(StagedBatch::default()));
        self.frozen = None;
        self.in_flight = false;
        if let Some(tx) = self.job_tx.take() {
            let _ = tx.send(FlusherCmd::Shutdown);
        }
        for handle in [self.flusher_handle.take(), self.merger_handle.take()] {
            let _ = handle.map(JoinHandle::join);
        }
        self.write_once.forget_merge();
        // B2: Revoke all live views AFTER joining Stage 5 so no stale handle can observe
        // cross-fork data if the same directory is reopened in-process!
        self.closed.store(true, AtomicOrdering::Release);
        self.height_log.close();
        let close_res = self.backend.close();
        drain_res.and(close_res)
    }
}

impl Drop for VersionedStore {
    fn drop(&mut self) {
        let _ = self.stop();
        self.closed.store(true, AtomicOrdering::Release);
        self.height_log.close();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;
    use std::sync::Mutex;
    use zenon_testkit::{
        check_prop, check_prop_with, prop_assert, prop_assert_eq, Gen, PropConfig,
    };

    use crate::overlay::{FlatOverlay, StateView};

    static TEST_DIR_SEQ: AtomicUsize = AtomicUsize::new(0);

    struct TempDir {
        path: std::path::PathBuf,
    }

    impl TempDir {
        fn new(label: &str) -> Self {
            let seq = TEST_DIR_SEQ.fetch_add(1, AtomicOrdering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "zenon_store_bc_{label}_{}_{seq}",
                std::process::id()
            ));
            let _ = std::fs::remove_dir_all(&path);
            std::fs::create_dir_all(&path).unwrap();
            Self { path }
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.path);
        }
    }

    fn mk_hh(h: u64, salt: u8) -> HashHeight {
        let mut b = [salt; 32];
        b[0..8].copy_from_slice(&h.to_be_bytes());
        HashHeight::new(Hash::from(b), h)
    }

    /// Staged momentums are not under their keys, so a range has to be translated into heights.
    #[test]
    fn a_range_finds_the_staged_momentums_in_it_and_no_others() {
        let tmp = TempDir::new("staged_range");
        let cfg = StoreConfig {
            flush_policy: FlushPolicy {
                max_count: 100,
                max_staged_bytes: usize::MAX,
                max_age: Duration::from_secs(3600),
            },
            ..StoreConfig::default()
        };
        let mut store = VersionedStore::open_redb(&tmp.path, cfg).unwrap();
        let mut stage = |heights: std::ops::RangeInclusive<u64>| {
            for h in heights {
                let mut patch = Patch::new();
                for prefix in [0x01, 0x03] {
                    patch.put(&[&[prefix], &h.to_be_bytes()[..]].concat(), &[h as u8]);
                }
                store
                    .stage_momentum(MomentumCommitInput::nom_only(
                        mk_hh(h, 1),
                        vec![h as u8],
                        patch,
                    ))
                    .unwrap();
            }
            store.pinned_staged_view()
        };
        // The views share one batch, of which the first may only see a part.
        let views = [stage(1..=7), stage(8..=12)];

        let mut bounds = vec![vec![], vec![0x01], vec![0x02], vec![0x02, 0], vec![0x03]];
        bounds.push([&[0x02], &[0xff; 8][..]].concat());
        for h in 0..=14 {
            let key = entry_by_height_key(h).to_vec();
            bounds.extend([[&key[..], &[0]].concat(), key]);
        }
        for (view, top) in views.iter().zip([7, 12]) {
            let list = |start: &[u8], end: &[u8]| -> Vec<(Vec<u8>, Vec<u8>)> {
                let range = || view.range(TableId::NomState, start, end).unwrap();
                let found: Vec<_> = range().map(Result::unwrap).collect();
                let mut backwards: Vec<_> = range().rev().map(Result::unwrap).collect();
                backwards.reverse();
                assert_eq!(found, backwards);
                for limit in [0, 1, 4, usize::MAX] {
                    let first = view.read_range(TableId::NomState, start, end, limit);
                    let limit = limit.min(found.len());
                    assert_eq!(first.unwrap(), found[..limit]);
                }
                found
            };
            let all = list(&[], &[]);
            for h in 1..=top {
                assert!(all.contains(&(entry_by_height_key(h).to_vec(), vec![h as u8])));
            }
            let in_log = all.iter().filter(|(key, _)| key[0] == 0x02).count();
            assert_eq!(in_log as u64, top);
            for start in &bounds {
                for end in &bounds {
                    let expected = all.iter().filter(|(key, _)| {
                        key >= start && (end.is_empty() || (key < end && start < end))
                    });
                    let expected: Vec<_> = expected.cloned().collect();
                    assert_eq!(list(start, end), expected, "{start:02x?}..{end:02x?}");
                }
            }
        }
        store.stop().unwrap();
    }

    #[test]
    fn prop_compute_height_range_exact_for_all_bounds() {
        check_prop("compute_height_range_matches_brute_force", |g| {
            let max_h = g.range_u64(0..=32);
            let start = if g.bool() {
                let mut v = vec![0x02];
                v.extend(g.bytes(0..=10));
                v
            } else {
                g.bytes(0..=10)
            };
            let end = if g.bool() {
                Vec::new()
            } else if g.bool() {
                let mut v = vec![0x02];
                v.extend(g.bytes(0..=10));
                v
            } else {
                g.bytes(0..=10)
            };

            let expected: Vec<u64> = (1..=max_h)
                .filter(|&h| {
                    let k = entry_by_height_key(h);
                    k.as_slice() >= start.as_slice()
                        && (end.is_empty() || k.as_slice() < end.as_slice())
                })
                .collect();
            let got: Vec<u64> = match compute_height_range(&start, &end, max_h) {
                Some((lo, hi)) => (lo..=hi).collect(),
                None => Vec::new(),
            };
            prop_assert_eq!(got, expected);
            Ok(())
        });
    }

    #[test]
    fn staged_frozen_durable_visibility_chain_cache_zero_shadow_and_historical() {
        let tmp = TempDir::new("staged_vis");
        let cfg = StoreConfig {
            hot_cache_bytes: 256 * 4096,
            redb_cache_bytes: 4 * 1024 * 1024,
            height_log: HeightLogConfig {
                segment_max_bytes: 64 * 1024,
            },
            flush_policy: FlushPolicy {
                max_count: 3,
                max_staged_bytes: 1024 * 1024,
                max_age: Duration::from_secs(60),
            },
        };

        let mut store = VersionedStore::open_redb(&tmp.path, cfg).unwrap();

        // Stage heights 1..=5: batch 1..=3 flushes to Stage 5; heights 4..=5 remain in B_staging!
        for h in 1u64..=5 {
            let hh = mk_hh(h, 0x10);
            let mut nom_p = Patch::new();
            nom_p.put(b"counter", &h.to_be_bytes());
            nom_p.put(&[0x03, h as u8], format!("val-{h}").as_bytes());
            if h == 4 {
                // Delete key created at height 2.
                nom_p.delete(&[0x03, 2]);
            }

            // ChainCache: height 1 writes plasma=100, height 3 writes zero-shadow `[]` (1-byte 0x01!),
            // height 5 prunes height 1 entry via native Delete!
            let mut cc_p = Patch::new();
            let cc_k = [0x03u8, 0x00, 0xaa, h as u8];
            if h == 1 {
                cc_p.put(&cc_k, b"100");
            } else if h == 3 {
                cc_p.put(&cc_k, b""); // empty live zero-shadow!
            } else if h == 5 {
                cc_p.delete(&[0x03u8, 0x00, 0xaa, 1]);
            }

            let cons_ops = vec![TableWrite::Put(
                [0x00u8, h as u8].to_vec(),
                format!("pt-{h}").into_bytes(),
            )];

            store
                .stage_momentum(MomentumCommitInput {
                    identifier: hh,
                    momentum_proto: format!("mom-proto-{h}").into_bytes(),
                    nom_patch: nom_p,
                    chain_cache_patch: cc_p,
                    consensus_ops: cons_ops,
                    meta_ops: Vec::new(),
                })
                .unwrap();
        }

        // Before drain: heights 4 & 5 are staged in RAM, visible through StagedBatchView!
        {
            let sv = store.staged_view();
            assert_eq!(sv.frontier().height, 5);
            assert_eq!(
                sv.get(TableId::NomState, b"counter").unwrap(),
                Some(5u64.to_be_bytes().to_vec())
            );
            assert_eq!(sv.get(TableId::NomState, &[0x03, 2]).unwrap(), None);
            assert_eq!(
                sv.get(TableId::NomState, &entry_by_height_key(5)).unwrap(),
                Some(b"mom-proto-5".to_vec())
            );
            // ChainCache zero-shadow at h=3 MUST read as Some(vec![]), pruned h=1 as None!
            assert_eq!(
                sv.get(TableId::ChainCache, &[0x03, 0x00, 0xaa, 3]).unwrap(),
                Some(Vec::new())
            );
            assert_eq!(
                sv.get(TableId::ChainCache, &[0x03, 0x00, 0xaa, 1]).unwrap(),
                None
            );
            // Consensus visible through StagedBatchView!
            assert_eq!(
                sv.get(TableId::Consensus, &[0x00, 5]).unwrap(),
                Some(b"pt-5".to_vec())
            );
            // Reverse prefix iter on ChainCache yields h=3 zero-shadow!
            let rev: Vec<_> = sv
                .reverse_prefix_iter(TableId::ChainCache, &[0x03, 0x00, 0xaa])
                .unwrap()
                .collect::<Result<Vec<_>, _>>()
                .unwrap();
            assert_eq!(rev, vec![(vec![0x03, 0x00, 0xaa, 3], Vec::new())]);
        }

        // Historical reconstruction for staged height 4 AND committed heights 1..=3!
        for h in 0u64..=5 {
            let hv = store.staged_historical_view(h).unwrap();
            if h == 0 {
                assert_eq!(hv.get(TableId::NomState, b"counter").unwrap(), None);
            } else {
                assert_eq!(
                    hv.get(TableId::NomState, b"counter").unwrap(),
                    Some(h.to_be_bytes().to_vec())
                );
                let expect_k2 = if (2..=3).contains(&h) {
                    Some(b"val-2".to_vec())
                } else {
                    None
                };
                assert_eq!(hv.get(TableId::NomState, &[0x03, 2]).unwrap(), expect_k2);
                assert_eq!(
                    hv.get(TableId::NomState, &entry_by_height_key(h)).unwrap(),
                    Some(format!("mom-proto-{h}").into_bytes())
                );
                assert_eq!(
                    hv.get(TableId::NomState, &entry_by_height_key(h + 1))
                        .unwrap(),
                    None
                );
            }
        }

        // Drain to disk and verify FrontierView + raw redb ChainCache [0x01] tag!
        store.drain().unwrap();
        let fv = store.frontier_view();
        assert_eq!(fv.frontier().height, 5);
        assert!(store.hot_cache().all_shards_at_tx(fv.commit_tx_id()));
        assert_eq!(
            fv.get(TableId::ChainCache, &[0x03, 0x00, 0xaa, 3]).unwrap(),
            Some(Vec::new())
        );
        // Raw on-disk byte in redb MUST be 1-byte [0x01]!
        assert_eq!(
            fv.snapshot()
                .get(TableId::ChainCache, &[0x03, 0x00, 0xaa, 3])
                .unwrap(),
            Some(vec![0x01])
        );
        // Physically [0x02]||h MUST NOT exist in redb NomState B+Tree (owned strictly by HeightLog!).
        assert_eq!(
            fv.snapshot()
                .get(TableId::NomState, &entry_by_height_key(3))
                .unwrap(),
            None
        );
        // Yet transparent FrontierView::get & range DO return [0x02]||h!
        assert_eq!(
            fv.get(TableId::NomState, &entry_by_height_key(3)).unwrap(),
            Some(b"mom-proto-3".to_vec())
        );
        let all_moms: Vec<_> = fv
            .prefix_iter(TableId::NomState, ENTRY_BY_HEIGHT_PREFIX)
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap();
        assert_eq!(all_moms.len(), 5);
        assert_eq!(all_moms[0].1, b"mom-proto-1");
        assert_eq!(all_moms[4].1, b"mom-proto-5");

        // FlatOverlay layered directly over FrontierView!
        let mut ov = FlatOverlay::for_nom(StateView::Frontier(&fv));
        ov.save();
        ov.put(b"counter", &99u64.to_be_bytes());
        assert_eq!(
            ov.get(b"counter").unwrap(),
            Some(99u64.to_be_bytes().to_vec())
        );
        ov.reset();
        assert_eq!(
            ov.get(b"counter").unwrap(),
            Some(5u64.to_be_bytes().to_vec())
        );
    }

    #[test]
    fn pop_to_finality_guard_c1_tx_monotonicity_and_rollback_cache_purge() {
        let tmp = TempDir::new("pop_finality");
        let cfg = StoreConfig {
            hot_cache_bytes: 256 * 4096,
            redb_cache_bytes: 4 * 1024 * 1024,
            height_log: HeightLogConfig {
                segment_max_bytes: 64 * 1024,
            },
            flush_policy: FlushPolicy {
                max_count: 10,
                max_staged_bytes: 1024 * 1024,
                max_age: Duration::from_secs(60),
            },
        };
        let mut store = VersionedStore::open_redb(&tmp.path, cfg).unwrap();

        for h in 1u64..=6 {
            let mut nom_p = Patch::new();
            nom_p.put(b"k", format!("v{h}").as_bytes());
            let mut cc_p = Patch::new();
            cc_p.put(b"cc", format!("c{h}").as_bytes());
            store
                .stage_momentum(MomentumCommitInput {
                    identifier: mk_hh(h, 0x22),
                    momentum_proto: format!("m{h}").into_bytes(),
                    nom_patch: nom_p,
                    chain_cache_patch: cc_p,
                    consensus_ops: Vec::new(),
                    meta_ops: Vec::new(),
                })
                .unwrap();
        }
        store.drain().unwrap();

        // Warm RollbackCache L1/L2 before pop.
        let hv2 = store.historical_view(2).unwrap();
        assert_eq!(
            hv2.get(TableId::NomState, b"k").unwrap(),
            Some(b"v2".to_vec())
        );
        assert!(store.rollback_cache().l1_len() > 0);
        assert!(store.rollback_cache().l2_len() > 0);

        // Set FinalityWatermark = 3 -> pop_to(2) MUST fail with StoreError::Finalized!
        store.finality().advance(3);
        assert!(matches!(
            store.pop_to(2),
            Err(StoreError::Finalized {
                requested: 2,
                finalized: 3
            })
        ));
        assert_eq!(store.durable_frontier().height, 6);

        let tx_before_pop = store.frontier_view().commit_tx_id();
        let gen_before_pop = store.rollback_cache().generation();

        // pop_to(3) succeeds, strictly increases commit_tx_id, purges RollbackCache, and truncates HeightLog!
        store.pop_to(3).unwrap();
        let fv = store.frontier_view();
        assert_eq!(fv.frontier(), mk_hh(3, 0x22));
        assert!(fv.commit_tx_id() > tx_before_pop);
        assert!(store.hot_cache().all_shards_at_tx(fv.commit_tx_id()));
        assert!(store.rollback_cache().generation() > gen_before_pop);
        assert_eq!(store.rollback_cache().l1_len(), 0);
        assert_eq!(store.rollback_cache().l2_len(), 0);
        assert_eq!(store.height_log().tip_height(), 3);
        assert_eq!(
            fv.get(TableId::NomState, b"k").unwrap(),
            Some(b"v3".to_vec())
        );
        assert_eq!(
            fv.get(TableId::ChainCache, b"cc").unwrap(),
            Some(b"c3".to_vec())
        );

        // Old reader pinned at tx_before_pop MUST see StaleTx in HotStateCache (C1 Rule 4)!
        assert_eq!(
            store.hot_cache().get_for_tx(tx_before_pop, b"k"),
            CacheLookup::StaleTx
        );

        // Re-append alternate fork heights 4..=5 and verify clean state & historical views!
        for h in 4u64..=5 {
            let mut nom_p = Patch::new();
            nom_p.put(b"k", format!("fork-{h}").as_bytes());
            store
                .stage_momentum(MomentumCommitInput::nom_only(
                    mk_hh(h, 0x99),
                    format!("fork-m{h}").into_bytes(),
                    nom_p,
                ))
                .unwrap();
        }
        store.drain().unwrap();
        let fv_fork = store.frontier_view();
        assert_eq!(fv_fork.frontier(), mk_hh(5, 0x99));
        assert_eq!(
            fv_fork.get(TableId::NomState, b"k").unwrap(),
            Some(b"fork-5".to_vec())
        );
        assert_eq!(
            store
                .historical_view(4)
                .unwrap()
                .get(TableId::NomState, b"k")
                .unwrap(),
            Some(b"fork-4".to_vec())
        );
    }

    #[test]
    fn startup_crash_reconciliation_truncates_uncommitted_height_log_tail() {
        let tmp = TempDir::new("crash_reconcile");
        let cfg = StoreConfig {
            hot_cache_bytes: 256 * 2048,
            redb_cache_bytes: 4 * 1024 * 1024,
            height_log: HeightLogConfig {
                segment_max_bytes: 64 * 1024,
            },
            flush_policy: FlushPolicy::default(),
        };

        {
            let mut store = VersionedStore::open_redb(&tmp.path, cfg).unwrap();
            for h in 1u64..=3 {
                let mut p = Patch::new();
                p.put(b"x", &h.to_be_bytes());
                store
                    .stage_momentum(MomentumCommitInput::nom_only(
                        mk_hh(h, 0x33),
                        format!("m{h}").into_bytes(),
                        p,
                    ))
                    .unwrap();
            }
            store.drain().unwrap();

            // Simulate SIGKILL right between Step A (HeightLog append) and Step B (redb commit),
            // OR between pop_to Step 3 (redb commit) and Step 4 (HeightLog::pop_above):
            // append extra HeightLog records at heights 4 and 5 that redb never committed!
            store
                .height_log()
                .append_batch(&[
                    HeightRecordRef {
                        height: 4,
                        momentum: b"uncommitted-4",
                        patch: b"",
                        rollback: b"",
                    },
                    HeightRecordRef {
                        height: 5,
                        momentum: b"uncommitted-5",
                        patch: b"",
                        rollback: b"",
                    },
                ])
                .unwrap();
            assert_eq!(store.height_log().tip_height(), 5);
            store.stop().unwrap();
        }

        // Reopen: HeightLog MUST automatically reconcile down to redb's frontier (height 3)!
        let mut reopened = VersionedStore::open_redb(&tmp.path, cfg).unwrap();
        assert_eq!(reopened.durable_frontier(), mk_hh(3, 0x33));
        assert_eq!(reopened.height_log().tip_height(), 3);
        assert_eq!(
            reopened
                .frontier_view()
                .get(TableId::NomState, b"x")
                .unwrap(),
            Some(3u64.to_be_bytes().to_vec())
        );

        // Appending height 4 after recovery MUST succeed cleanly!
        let mut p4 = Patch::new();
        p4.put(b"x", &4u64.to_be_bytes());
        reopened
            .stage_momentum(MomentumCommitInput::nom_only(
                mk_hh(4, 0x44),
                b"committed-4".to_vec(),
                p4,
            ))
            .unwrap();
        reopened.drain().unwrap();
        assert_eq!(reopened.durable_frontier().height, 4);
        assert_eq!(reopened.height_log().tip_height(), 4);
        assert_eq!(
            reopened.frontier_view().read_momentum(4).unwrap(),
            Some(b"committed-4".to_vec())
        );
    }

    #[test]
    fn metadata_put_maintains_c1_hot_cache_coherence() {
        let tmp = TempDir::new("meta_c1");
        let mut store = VersionedStore::open_mem(&tmp.path, StoreConfig::default()).unwrap();
        let tx0 = store.frontier_view().commit_tx_id();
        store
            .put_metadata(b"genesis-spork-address", b"z1test")
            .unwrap();
        assert_eq!(
            store.get_metadata(b"genesis-spork-address").unwrap(),
            Some(b"z1test".to_vec())
        );
        let fv = store.frontier_view();
        assert_eq!(fv.commit_tx_id(), tx0 + 1);
        assert!(store.hot_cache().all_shards_at_tx(tx0 + 1));
    }

    #[test]
    fn b1_fatal_stage5_latch_blocks_writes_and_stop_never_flushes_over_hole() {
        use std::sync::atomic::AtomicBool;
        use std::sync::{Condvar, Mutex};

        struct ControlledFailBackend {
            inner: Arc<RedbEngine>,
            fail_first_commit: AtomicBool,
            gate: Mutex<bool>,
            cv: Condvar,
        }

        impl ControlledFailBackend {
            fn release_gate(&self) {
                let mut open = self.gate.lock().unwrap();
                *open = true;
                self.cv.notify_all();
            }
        }

        impl StateBackend for ControlledFailBackend {
            fn snapshot(&self) -> Result<Arc<dyn StateSnapshot>, StoreError> {
                self.inner.snapshot()
            }
            fn commit_batch(&self, batch: WriteBatch) -> Result<u64, StoreError> {
                let mut open = self.gate.lock().unwrap();
                while !*open {
                    open = self.cv.wait(open).unwrap();
                }
                drop(open);
                if self.fail_first_commit.swap(false, AtomicOrdering::AcqRel) {
                    return Err(StoreError::Io(std::io::Error::other(
                        "injected stage-5 backend commit failure",
                    )));
                }
                self.inner.commit_batch(batch)
            }
            fn commit_tx_id(&self) -> Result<u64, StoreError> {
                self.inner.commit_tx_id()
            }
        }

        let tmp = TempDir::new("b1_fatal_latch");
        let cfg = StoreConfig {
            hot_cache_bytes: 256 * 2048,
            redb_cache_bytes: 4 * 1024 * 1024,
            height_log: HeightLogConfig {
                segment_max_bytes: 64 * 1024,
            },
            flush_policy: FlushPolicy {
                max_count: 2,
                max_staged_bytes: 1024 * 1024,
                max_age: Duration::from_secs(60),
            },
        };

        {
            let redb = Arc::new(RedbEngine::open(&tmp.path, cfg.redb_cache_bytes).unwrap());
            let controlled = Arc::new(ControlledFailBackend {
                inner: redb,
                fail_first_commit: AtomicBool::new(true),
                gate: Mutex::new(false),
                cv: Condvar::new(),
            });
            let backend: Arc<dyn StateBackend> = controlled.clone();
            let hlog = Arc::new(HeightLog::open_with(&tmp.path, cfg.height_log).unwrap());
            let mut store = VersionedStore::from_parts(backend, hlog, cfg).unwrap();

            // Stage heights 1 and 2 -> auto-handoff freezes [1, 2] into B_frozen (blocked at gate).
            for h in 1u64..=2 {
                let mut p = Patch::new();
                p.put(format!("k{h}").as_bytes(), format!("v{h}").as_bytes());
                store
                    .stage_momentum(MomentumCommitInput::nom_only(
                        mk_hh(h, 0x11),
                        format!("m{h}").into_bytes(),
                        p,
                    ))
                    .unwrap();
            }
            assert!(store.has_frozen_in_flight());

            // Stage height 3 while B_frozen [1, 2] is still in flight (lands in B_staging).
            let mut p3 = Patch::new();
            p3.put(b"k3", b"v3");
            store
                .stage_momentum(MomentumCommitInput::nom_only(
                    mk_hh(3, 0x11),
                    b"m3".to_vec(),
                    p3,
                ))
                .unwrap();
            assert_eq!(store.staging_len(), 1);

            // Release gate so B_frozen [1, 2] fails its backend commit!
            controlled.release_gate();

            // Staging height 4 triggers wait_for_frozen() BEFORE mutating B_staging -> MUST fail
            // with fatal error, latch the store, and leave B_staging/staged_frontier untouched!
            let mut p4 = Patch::new();
            p4.put(b"k4", b"v4");
            let err4 = store
                .stage_momentum(MomentumCommitInput::nom_only(
                    mk_hh(4, 0x11),
                    b"m4".to_vec(),
                    p4,
                ))
                .unwrap_err();
            assert!(err4.is_fatal_io_or_corrupt());
            assert!(store.is_fatally_halted());
            assert_eq!(store.staged_frontier().height, 3);
            assert_eq!(store.staging_len(), 1);

            // Every subsequent mutating call MUST fail immediately!
            assert!(matches!(store.flush_if_idle(), Err(StoreError::Corrupt(_))));
            assert!(matches!(store.drain(), Err(StoreError::Corrupt(_))));
            assert!(matches!(store.pop_to(0), Err(StoreError::Corrupt(_))));
            assert!(matches!(
                store.put_metadata(b"meta", b"val"),
                Err(StoreError::Corrupt(_))
            ));
            assert!(matches!(
                store.stage_momentum(MomentumCommitInput::nom_only(
                    mk_hh(4, 0x11),
                    b"m4".to_vec(),
                    Patch::new(),
                )),
                Err(StoreError::Corrupt(_))
            ));

            // stop() MUST return Err WITHOUT flushing B_staging (height 3) over the hole!
            assert!(matches!(store.stop(), Err(StoreError::Corrupt(_))));
        }

        // Reopen persistent RedbEngine + HeightLog: frontier MUST be 0 (NOT 3 or 4 with missing k1/k2!).
        let reopened = VersionedStore::open_redb(&tmp.path, cfg).unwrap();
        assert_eq!(reopened.durable_frontier(), HashHeight::ZERO);
        assert_eq!(reopened.height_log().tip_height(), 0);
        let fv = reopened.frontier_view();
        assert_eq!(fv.get(TableId::NomState, b"k1").unwrap(), None);
        assert_eq!(fv.get(TableId::NomState, b"k2").unwrap(), None);
        assert_eq!(fv.get(TableId::NomState, b"k3").unwrap(), None);
        assert_eq!(fv.get(TableId::NomState, b"k4").unwrap(), None);
        drop(reopened);

        // N6: When the Stage-5 flusher thread dies/panics and `latch_fatal` is invoked with
        // `StoreError::Closed`, the VERY FIRST returned error MUST be fatal-classified
        // (`StoreError::Corrupt(_)` with `is_fatal_io_or_corrupt() == true`).
        struct PanicCommitBackend {
            inner: MemEngine,
        }
        impl StateBackend for PanicCommitBackend {
            fn snapshot(&self) -> Result<Arc<dyn StateSnapshot>, StoreError> {
                self.inner.snapshot()
            }
            fn commit_batch(&self, _batch: WriteBatch) -> Result<u64, StoreError> {
                panic!("injected stage-5 flusher panic");
            }
            fn commit_tx_id(&self) -> Result<u64, StoreError> {
                self.inner.commit_tx_id()
            }
        }

        let tmp_panic = TempDir::new("b1_flusher_panic");
        let hlog_panic = Arc::new(HeightLog::open_with(&tmp_panic.path, cfg.height_log).unwrap());
        let backend_panic: Arc<dyn StateBackend> = Arc::new(PanicCommitBackend {
            inner: MemEngine::new(),
        });
        let mut store_panic = VersionedStore::from_parts(backend_panic, hlog_panic, cfg).unwrap();
        store_panic
            .stage_momentum(MomentumCommitInput::nom_only(
                mk_hh(1, 0x22),
                b"m1".to_vec(),
                Patch::new(),
            ))
            .unwrap();
        let first_err = store_panic.drain().unwrap_err();
        assert!(
            first_err.is_fatal_io_or_corrupt(),
            "first flusher-death error must be fatal-classified, got: {first_err:?}"
        );
        assert!(matches!(first_err, StoreError::Corrupt(_)));
        assert!(store_panic.is_fatally_halted());
        assert!(matches!(store_panic.stop(), Err(StoreError::Corrupt(_))));
    }

    /// A node that stops after a panic writes the momentums before it, but not half of one.
    #[test]
    fn a_change_that_panics_half_way_is_never_written() {
        let tmp = TempDir::new("half_a_change");
        let cfg = StoreConfig::default();
        let momentum = |h: u64| {
            let mut patch = Patch::new();
            patch.put(format!("k{h}").as_bytes(), b"v");
            MomentumCommitInput::nom_only(mk_hh(h, 0x11), format!("m{h}").into_bytes(), patch)
        };
        let mut store = VersionedStore::open_redb(&tmp.path, cfg).unwrap();
        store.stage_momentum(momentum(1)).unwrap();
        store.drain().unwrap();
        let half = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let mut staging = store.staging.write();
            staging.seq += 1;
            let seq = staging.seq;
            let row = staging.nom_state.entry(b"k2".to_vec());
            row.or_default().push(seq, Some(b"v".to_vec()));
            panic!("before the rest of momentum 2");
        }));
        assert!(half.is_err());
        // Also before anybody has tried to write.
        assert!(store.is_fatally_halted());
        let why = "panic while a change was staged";
        assert_eq!(store.fatal_error(), Some(why));
        for refused in [
            store.drain(),
            store.flush_if_idle(),
            store.stage_momentum(momentum(2)),
            store.put_consensus(b"k", b"v"),
            store.stop(),
            store.stop(),
        ] {
            let refused = refused.unwrap_err();
            assert!(refused.is_fatal_io_or_corrupt());
            assert!(refused.to_string().ends_with(why), "{refused}");
            assert_eq!(store.fatal_error(), Some(why));
        }
        drop(store);

        let store = VersionedStore::open_redb(&tmp.path, cfg).unwrap();
        assert_eq!(store.durable_frontier(), mk_hh(1, 0x11));
        let view = store.frontier_view();
        let row = |key: &[u8]| view.get(TableId::NomState, key).unwrap();
        assert_eq!(row(b"k1"), Some(b"v".to_vec()));
        assert_eq!(row(b"k2"), None);
    }

    #[test]
    fn b2_pop_to_beyond_100_height_chain_cache_window_fails_closed() {
        let tmp = TempDir::new("b2_pop_window");
        let cfg = StoreConfig {
            hot_cache_bytes: 256 * 2048,
            redb_cache_bytes: 4 * 1024 * 1024,
            height_log: HeightLogConfig {
                segment_max_bytes: 256 * 1024,
            },
            flush_policy: FlushPolicy {
                max_count: 32,
                max_staged_bytes: 1024 * 1024,
                max_age: Duration::from_secs(60),
            },
        };
        let mut store = VersionedStore::open_mem(&tmp.path, cfg).unwrap();

        for h in 1u64..=105 {
            let mut nom_p = Patch::new();
            nom_p.put(b"h", &h.to_be_bytes());
            let mut cc_p = Patch::new();
            cc_p.put(b"cc", &h.to_be_bytes());
            store
                .stage_momentum(MomentumCommitInput {
                    identifier: mk_hh(h, 0x77),
                    momentum_proto: format!("m{h}").into_bytes(),
                    nom_patch: nom_p,
                    chain_cache_patch: cc_p,
                    consensus_ops: Vec::new(),
                    meta_ops: Vec::new(),
                })
                .unwrap();
        }
        store.drain().unwrap();
        assert_eq!(store.durable_frontier().height, 105);

        // pop_to(2) crosses 103 heights (> 100-height ChainCacheRb window) -> MUST fail closed
        // BEFORE mutating redb or HeightLog, leaving frontier at 105 & ChainCache consistent!
        let err = store.pop_to(2).unwrap_err();
        assert!(matches!(err, StoreError::InvalidArgument(_)));
        assert!(!store.is_fatally_halted());
        assert_eq!(store.durable_frontier().height, 105);
        assert_eq!(store.height_log().tip_height(), 105);
        let fv = store.frontier_view();
        assert_eq!(
            fv.get(TableId::NomState, b"h").unwrap(),
            Some(105u64.to_be_bytes().to_vec())
        );
        assert_eq!(
            fv.get(TableId::ChainCache, b"cc").unwrap(),
            Some(105u64.to_be_bytes().to_vec())
        );

        // pop_to(5) pops exactly 100 heights (6..=105, all present in ChainCacheRb) -> MUST succeed!
        store.pop_to(5).unwrap();
        assert_eq!(store.durable_frontier().height, 5);
        assert_eq!(store.height_log().tip_height(), 5);
        let fv5 = store.frontier_view();
        assert_eq!(
            fv5.get(TableId::NomState, b"h").unwrap(),
            Some(5u64.to_be_bytes().to_vec())
        );
        assert_eq!(
            fv5.get(TableId::ChainCache, b"cc").unwrap(),
            Some(5u64.to_be_bytes().to_vec())
        );
    }

    #[test]
    fn b3_pinned_frontier_view_and_historical_reject_cross_fork_bleed_after_reorg() {
        let tmp = TempDir::new("b3_cross_fork");
        let cfg = StoreConfig {
            hot_cache_bytes: 256 * 2048,
            redb_cache_bytes: 4 * 1024 * 1024,
            height_log: HeightLogConfig {
                segment_max_bytes: 64 * 1024,
            },
            flush_policy: FlushPolicy {
                max_count: 8,
                max_staged_bytes: 1024 * 1024,
                max_age: Duration::from_secs(60),
            },
        };
        let mut store = VersionedStore::open_redb(&tmp.path, cfg).unwrap();

        // Commit fork A heights 1..=4.
        for h in 1u64..=4 {
            let mut p = Patch::new();
            p.put(b"val", format!("forkA-{h}").as_bytes());
            store
                .stage_momentum(MomentumCommitInput::nom_only(
                    mk_hh(h, 0x0A),
                    format!("momA-{h}").into_bytes(),
                    p,
                ))
                .unwrap();
        }
        store.drain().unwrap();

        // Pin FrontierView on fork A at height 4!
        let fork_a_view = store.frontier_view();
        assert_eq!(fork_a_view.frontier().height, 4);
        assert_eq!(
            fork_a_view
                .get(TableId::NomState, &entry_by_height_key(4))
                .unwrap(),
            Some(b"momA-4".to_vec())
        );

        // Reorg via pop_to(2) and commit fork B heights 3..=4!
        store.pop_to(2).unwrap();
        for h in 3u64..=4 {
            let mut p = Patch::new();
            p.put(b"val", format!("forkB-{h}").as_bytes());
            store
                .stage_momentum(MomentumCommitInput::nom_only(
                    mk_hh(h, 0x0B),
                    format!("momB-{h}").into_bytes(),
                    p,
                ))
                .unwrap();
        }
        store.drain().unwrap();

        // Warm RollbackCache with Fork B's height 3 so even L1/L2 cache hits are tested!
        let fork_b_h3 = store.historical_view(3).unwrap();
        assert_eq!(
            fork_b_h3.get(TableId::NomState, b"val").unwrap(),
            Some(b"forkB-3".to_vec())
        );
        assert!(store.rollback_cache().l1_len() > 0);
        assert!(store.rollback_cache().l2_len() > 0);

        // The pinned fork-A FrontierView MUST read fork A on ALL HeightLog paths (point [0x02]||h,
        // read_momentum/patch/rollback, [0x02] range scan, HistoricalView)!
        for h in 1u64..=4 {
            let mom = format!("momA-{h}").into_bytes();
            assert_eq!(
                fork_a_view
                    .get(TableId::NomState, &entry_by_height_key(h))
                    .unwrap(),
                Some(mom.clone())
            );
            assert_eq!(fork_a_view.read_momentum(h).unwrap(), Some(mom));
            let patch = fork_a_view.read_patch(h).unwrap().unwrap();
            let val = format!("forkA-{h}").into_bytes();
            assert_eq!(
                patch.iter().find(|(k, _)| *k == b"val"),
                Some((&b"val"[..], Some(&val[..])))
            );
            let rollback = fork_a_view.read_rollback(h).unwrap().unwrap();
            let before = (h > 1).then(|| format!("forkA-{}", h - 1).into_bytes());
            assert_eq!(
                rollback.iter().find(|(k, _)| *k == b"val"),
                Some((&b"val"[..], before.as_deref()))
            );
            let past =
                HistoricalView::reconstruct(Arc::clone(&fork_a_view), h, &store.rollback_cache())
                    .unwrap();
            assert_eq!(past.get(TableId::NomState, b"val").unwrap(), Some(val));
        }
        let scan: Vec<_> = fork_a_view
            .prefix_iter(TableId::NomState, ENTRY_BY_HEIGHT_PREFIX)
            .unwrap()
            .map(|entry| entry.unwrap().1)
            .collect();
        assert_eq!(scan, [b"momA-1", b"momA-2", b"momA-3", b"momA-4"]);

        // Meanwhile live Fork B FrontierView reads Fork B cleanly with the new reorg_epoch!
        let fork_b_view = store.frontier_view();
        assert!(fork_b_view.reorg_epoch() > fork_a_view.reorg_epoch());
        assert_eq!(
            fork_b_view
                .get(TableId::NomState, &entry_by_height_key(4))
                .unwrap(),
            Some(b"momB-4".to_vec())
        );
        let fork_b_h3 = store.historical_view(3).unwrap();
        assert_eq!(
            fork_b_h3.get(TableId::NomState, b"val").unwrap(),
            Some(b"forkB-3".to_vec())
        );
    }

    #[test]
    fn stage5_flushes_height_log_before_backend_commit_and_checked_prev_hash() {
        struct AssertHeightLogFirstBackend {
            inner: Arc<MemEngine>,
            height_log: Arc<HeightLog>,
            expected_tip: Arc<AtomicU64>,
        }

        impl StateBackend for AssertHeightLogFirstBackend {
            fn snapshot(&self) -> Result<Arc<dyn StateSnapshot>, StoreError> {
                self.inner.snapshot()
            }
            fn commit_batch(&self, batch: WriteBatch) -> Result<u64, StoreError> {
                let want = self.expected_tip.load(AtomicOrdering::Acquire);
                let got = self.height_log.tip_height();
                if got < want {
                    return Err(StoreError::Corrupt(format!(
                        "Stage-5 order violation: backend commit ran while HeightLog tip={got} < expected={want}"
                    )));
                }
                self.inner.commit_batch(batch)
            }
            fn commit_tx_id(&self) -> Result<u64, StoreError> {
                self.inner.commit_tx_id()
            }
        }

        let tmp = TempDir::new("stage5_order");
        let hlog = Arc::new(HeightLog::open(&tmp.path).unwrap());
        let expected_tip = Arc::new(AtomicU64::new(0));
        let backend: Arc<dyn StateBackend> = Arc::new(AssertHeightLogFirstBackend {
            inner: Arc::new(MemEngine::new()),
            height_log: Arc::clone(&hlog),
            expected_tip: Arc::clone(&expected_tip),
        });
        let mut store = VersionedStore::from_parts(backend, hlog, StoreConfig::default()).unwrap();

        // N4: stage_momentum_checked rejects mismatched previous hash!
        let hh1 = mk_hh(1, 0x41);
        let wrong_prev = mk_hh(0, 0x99);
        assert!(matches!(
            store.stage_momentum_checked(
                MomentumCommitInput::nom_only(hh1, b"m1".to_vec(), Patch::new()),
                wrong_prev
            ),
            Err(StoreError::InvalidArgument(_))
        ));

        expected_tip.store(1, AtomicOrdering::Release);
        store
            .stage_momentum_checked(
                MomentumCommitInput::nom_only(hh1, b"m1".to_vec(), Patch::new()),
                HashHeight::ZERO,
            )
            .unwrap();
        store.drain().unwrap();
        assert_eq!(store.durable_frontier(), hh1);

        // On-disk layout check (N2): HeightLog creates `<dir>/history/` directly (never `<dir>/history/history/`).
        assert!(tmp.path.join("history").join("heights.idx").is_file());
        assert!(!tmp.path.join("history").join("history").exists());
    }

    #[test]
    fn pop_to_backend_commit_failure_leaves_height_log_intact() {
        use std::sync::atomic::AtomicBool;

        struct FailOnceBackend {
            inner: Arc<dyn StateBackend>,
            fail_next: Arc<AtomicBool>,
        }

        impl StateBackend for FailOnceBackend {
            fn snapshot(&self) -> Result<Arc<dyn StateSnapshot>, StoreError> {
                self.inner.snapshot()
            }
            fn commit_batch(&self, batch: WriteBatch) -> Result<u64, StoreError> {
                if self.fail_next.swap(false, AtomicOrdering::AcqRel) {
                    return Err(StoreError::Io(std::io::Error::other(
                        "injected redb rollback commit failure",
                    )));
                }
                self.inner.commit_batch(batch)
            }
            fn commit_tx_id(&self) -> Result<u64, StoreError> {
                self.inner.commit_tx_id()
            }
        }

        let tmp = TempDir::new("pop_order");
        let cfg = StoreConfig {
            hot_cache_bytes: 256 * 1024,
            redb_cache_bytes: 4 * 1024 * 1024,
            height_log: HeightLogConfig {
                segment_max_bytes: 64 * 1024,
            },
            flush_policy: FlushPolicy::default(),
        };
        {
            let fail_next = Arc::new(AtomicBool::new(false));
            let raw_backend: Arc<dyn StateBackend> =
                Arc::new(RedbEngine::open(&tmp.path, cfg.redb_cache_bytes).unwrap());
            let backend: Arc<dyn StateBackend> = Arc::new(FailOnceBackend {
                inner: raw_backend,
                fail_next: Arc::clone(&fail_next),
            });
            let hlog = Arc::new(HeightLog::open_with(&tmp.path, cfg.height_log).unwrap());
            let mut store =
                VersionedStore::from_parts_in_dir(backend, hlog, Some(&tmp.path), cfg).unwrap();

            for h in 1u64..=4 {
                let mut p = Patch::new();
                p.put(b"k", &h.to_be_bytes());
                store
                    .stage_momentum(MomentumCommitInput::nom_only(
                        mk_hh(h, 0x55),
                        format!("m{h}").into_bytes(),
                        p,
                    ))
                    .unwrap();
            }
            store.drain().unwrap();
            assert_eq!(store.height_log().tip_height(), 4);

            // Inject failure on redb rollback commit: HeightLog MUST NOT be truncated yet, AND N31
            // latches fatal immediately because `commit_batch` failure is ambiguous!
            fail_next.store(true, AtomicOrdering::Release);
            let err = store.pop_to(2).unwrap_err();
            assert!(err.is_fatal_io_or_corrupt());
            assert!(store.is_fatally_halted());
            assert_eq!(
                store.height_log().tip_height(),
                4,
                "HeightLog must remain untouched when redb rollback commit fails"
            );
            assert!(store.height_log().read_rollback(4).is_ok());
            assert!(store.height_log().read_rollback(3).is_ok());
            assert!(matches!(store.stop(), Err(StoreError::Corrupt(_))));
        }

        // Reopen persistent store with intact HeightLog: rollback MUST succeed cleanly!
        let mut reopened = VersionedStore::open_redb(&tmp.path, cfg).unwrap();
        assert_eq!(reopened.durable_frontier().height, 4);
        reopened.pop_to(2).unwrap();
        assert_eq!(reopened.durable_frontier().height, 2);
        assert_eq!(reopened.height_log().tip_height(), 2);
        assert_eq!(
            reopened
                .frontier_view()
                .get(TableId::NomState, b"k")
                .unwrap(),
            Some(2u64.to_be_bytes().to_vec())
        );
        reopened.stop().unwrap();
    }

    #[test]
    fn concurrent_stage4_stage5_readers_and_prefetchers_zero_torn_reads() {
        use std::sync::atomic::AtomicBool;

        let tmp = TempDir::new("concurrent_s4_s5");
        let cfg = StoreConfig {
            hot_cache_bytes: 256 * 4096,
            redb_cache_bytes: 4 * 1024 * 1024,
            height_log: HeightLogConfig {
                segment_max_bytes: 64 * 1024,
            },
            flush_policy: FlushPolicy {
                max_count: 4,
                max_staged_bytes: 1024 * 1024,
                max_age: Duration::from_millis(5),
            },
        };
        let mut store = VersionedStore::open_mem(&tmp.path, cfg).unwrap();
        let shared_view = store.shared_frontier_view();
        let shared_cache = store.hot_cache();
        let stop = Arc::new(AtomicBool::new(false));

        // 4 concurrent readers asserting NomState[k_a], NomState[k_b], and ChainCache[c_a]
        // ALWAYS match the exact frontier height pinned in their FrontierView!
        let mut threads = Vec::new();
        for _ in 0..4 {
            let av = Arc::clone(&shared_view);
            let s = Arc::clone(&stop);
            threads.push(thread::spawn(move || {
                while !s.load(AtomicOrdering::Acquire) {
                    let fv = av.load();
                    let h = fv.frontier().height;
                    let a = fv.get(TableId::NomState, b"k_a").unwrap();
                    let b = fv.get(TableId::NomState, b"k_b").unwrap();
                    let c = fv.get(TableId::ChainCache, b"c_a").unwrap();
                    if h == 0 {
                        assert_eq!(a, None);
                        assert_eq!(b, None);
                        assert_eq!(c, None);
                    } else {
                        let expected = h.to_be_bytes().to_vec();
                        assert_eq!(a, Some(expected.clone()), "torn k_a at h={h}");
                        assert_eq!(b, Some(expected.clone()), "torn k_b at h={h}");
                        let expected_cc = if h.is_multiple_of(2) {
                            Vec::new()
                        } else {
                            expected
                        };
                        assert_eq!(c, Some(expected_cc), "torn ChainCache c_a at h={h}");
                    }
                }
            }));
        }

        // 2 concurrent Stage-3 prefetchers warming HotStateCache from their pinned FrontierView.
        for _ in 0..2 {
            let av = Arc::clone(&shared_view);
            let hc = Arc::clone(&shared_cache);
            let s = Arc::clone(&stop);
            threads.push(thread::spawn(move || {
                while !s.load(AtomicOrdering::Acquire) {
                    let fv = av.load();
                    let tx = fv.commit_tx_id();
                    for k in [b"k_a".as_slice(), b"k_b".as_slice()] {
                        let raw = fv.snapshot().get(TableId::NomState, k).unwrap();
                        let _ = hc.try_prefetch_fill(tx, k, raw.as_deref());
                    }
                }
            }));
        }

        // Single Stage-4 writer staging 60 heights with interleaved reorgs!
        for round in 0u64..3 {
            let base = store.staged_frontier().height;
            for step in 1u64..=20 {
                let h = base + step;
                let mut nom_p = Patch::new();
                nom_p.put(b"k_a", &h.to_be_bytes());
                nom_p.put(b"k_b", &h.to_be_bytes());
                let mut cc_p = Patch::new();
                if h.is_multiple_of(2) {
                    cc_p.put(b"c_a", b"");
                } else {
                    cc_p.put(b"c_a", &h.to_be_bytes());
                }
                store
                    .stage_momentum(MomentumCommitInput {
                        identifier: mk_hh(h, (round as u8).wrapping_add(1)),
                        momentum_proto: format!("m-{round}-{h}").into_bytes(),
                        nom_patch: nom_p,
                        chain_cache_patch: cc_p,
                        consensus_ops: Vec::new(),
                        meta_ops: Vec::new(),
                    })
                    .unwrap();
            }
            if round < 2 {
                let rewind_to = store.staged_frontier().height - 5;
                store.pop_to(rewind_to).unwrap();
            }
        }
        store.drain().unwrap();
        stop.store(true, AtomicOrdering::Release);
        for t in threads {
            t.join().expect("reader/prefetcher thread panicked");
        }
        assert_eq!(store.durable_frontier().height, 50);
    }

    /// Bounds in and around everything that the model below has under the keys of `NomState`.
    fn arbitrary_range(g: &mut Gen, top: u64) -> (Vec<u8>, Vec<u8>, usize) {
        let bound = |g: &mut Gen| match g.range_usize(0..=3) {
            0 => vec![0x03, g.range_usize(0..=8) as u8],
            1 => entry_by_height_key(g.range_u64(0..=top + 1)).to_vec(),
            2 => vec![g.range_usize(0..=4) as u8],
            _ => Vec::new(),
        };
        let bounds = (bound(g), bound(g));
        (bounds.0, bounds.1, *g.one_of(&[1, 2, 3, 7, usize::MAX]))
    }

    fn first_of(
        all: &BTreeMap<Vec<u8>, Vec<u8>>,
        start: &[u8],
        end: &[u8],
        limit: usize,
    ) -> KvEntries {
        let entries = map_range(all, start, end).take(limit);
        entries.map(|(k, v)| (k.clone(), v.clone())).collect()
    }

    /// Thousands of blocks of one account can be in the range that a client asks for the first few
    /// of, in each layer: on disk, on the way there, and staged.
    #[test]
    fn a_range_read_takes_few_entries_from_every_layer() {
        struct CountingSnapshot(Arc<dyn StateSnapshot>, Arc<AtomicUsize>);

        impl StateSnapshot for CountingSnapshot {
            fn tx_id(&self) -> u64 {
                self.0.tx_id()
            }

            fn get(&self, table: TableId, key: &[u8]) -> Result<Option<Vec<u8>>, StoreError> {
                self.0.get(table, key)
            }

            fn range(&self, t: TableId, start: &[u8], end: &[u8]) -> Result<KvIter, StoreError> {
                let read = Arc::clone(&self.1);
                let entries = self.0.range(t, start, end)?;
                Ok(Box::new(entries.inspect(move |_| {
                    read.fetch_add(1, AtomicOrdering::AcqRel);
                })))
            }
        }

        /// Commits one batch, and the next ones once `open` says so.
        struct SlowBackend {
            inner: MemEngine,
            read: Arc<AtomicUsize>,
            open: Mutex<Receiver<()>>,
        }

        impl StateBackend for SlowBackend {
            fn snapshot(&self) -> Result<Arc<dyn StateSnapshot>, StoreError> {
                let read = Arc::clone(&self.read);
                Ok(Arc::new(CountingSnapshot(self.inner.snapshot()?, read)))
            }

            fn commit_batch(&self, batch: WriteBatch) -> Result<u64, StoreError> {
                // An error if the test has failed, and nothing will open it any more.
                let _ = self.open.lock().unwrap().recv();
                self.inner.commit_batch(batch)
            }

            fn commit_tx_id(&self) -> Result<u64, StoreError> {
                self.inner.commit_tx_id()
            }
        }

        let tmp = TempDir::new("few_entries");
        let read = Arc::new(AtomicUsize::new(0));
        let (open, gate) = mpsc::channel();
        let backend = SlowBackend {
            inner: MemEngine::new(),
            read: Arc::clone(&read),
            open: Mutex::new(gate),
        };
        let hlog = Arc::new(HeightLog::open(&tmp.path).unwrap());
        let cfg = StoreConfig {
            flush_policy: FlushPolicy {
                max_count: 1000,
                max_staged_bytes: usize::MAX,
                max_age: Duration::from_secs(3600),
            },
            ..StoreConfig::default()
        };
        let mut store = VersionedStore::from_parts(Arc::new(backend), hlog, cfg).unwrap();
        // Dropped before the store, which waits for its writes.
        let open = open;
        let key = |n: u32| [&[0x03][..], &n.to_be_bytes()].concat();
        let stage = |store: &mut VersionedStore, h: u64, put: &[u32], delete: &[u32]| {
            let mut patch = Patch::new();
            for &n in put {
                patch.put(&key(n), &[h as u8]);
            }
            for &n in delete {
                patch.delete(&key(n));
            }
            let input = MomentumCommitInput::nom_only(mk_hh(h, 1), vec![h as u8], patch);
            store.stage_momentum(input).unwrap();
        };
        // The numbers below 9000 are spread over the layers. The others are on disk.
        let every_third = |rest: u32| (0..9000).filter(move |n| n % 3 == rest);
        let on_disk: Vec<u32> = every_third(0).chain(9000..18_000).collect();
        stage(&mut store, 1, &on_disk, &[]);
        open.send(()).unwrap();
        store.drain().unwrap();
        let on_its_way: Vec<u32> = every_third(1).collect();
        stage(&mut store, 2, &on_its_way, &[]);
        store.flush_if_idle().unwrap();
        assert!(store.has_frozen_in_flight());
        let staged: Vec<u32> = every_third(2).collect();
        stage(&mut store, 3, &staged, &[0, 1]);

        let entries = |numbers: std::ops::Range<u32>| -> KvEntries {
            let height = |n: u32| if n < 9000 { n % 3 + 1 } else { 1 };
            numbers.map(|n| (key(n), vec![height(n) as u8])).collect()
        };
        let read_from = |view: &dyn zenon_common::storage::KvRead, start: Vec<u8>, limit| {
            read.store(0, AtomicOrdering::Release);
            let found = view.read_range(&start, &[0x04], limit).unwrap();
            let read = read.load(AtomicOrdering::Acquire);
            assert!(read <= 4 * limit, "{read} from disk for {limit}");
            found
        };
        let newest = store.pinned_staged_view();
        // One height below what is staged last.
        let past = store.staged_historical_view(2).unwrap();
        let in_the_past = |(_, height): &(_, Vec<u8>)| height != &[3];
        assert_eq!(read_from(&*newest, key(3000), 6), entries(3000..3006));
        assert_eq!(read_from(&*newest, key(0), 6), entries(2..8));
        let expected: KvEntries = entries(0..9).into_iter().filter(in_the_past).collect();
        assert_eq!(read_from(&past, key(0), 6), expected);
        for view in [&*newest as &dyn zenon_common::storage::KvRead, &past] {
            assert_eq!(read_from(view, key(9000), 6), entries(9000..9006));
            assert_eq!(read_from(view, key(17_998), 6), entries(17_998..18_000));
        }
        let momentum = |h: u8| (entry_by_height_key(h.into()).to_vec(), vec![h]);
        let found = read_from(&*newest, vec![0x02], 4);
        assert_eq!(found[..3], [1, 2, 3].map(momentum));
        assert_eq!(found[3..], entries(2..3));
        let found = read_from(&past, vec![0x02], 4);
        assert_eq!(found[..2], [1, 2].map(momentum));
        assert_eq!(found[2..], entries(0..2));

        for height in 4..=12 {
            stage(&mut store, height, &[], &[]);
        }
        let rollbacks = |limit| {
            let staged = store.staging.read();
            let table = TableId::ChainCacheRb;
            staged.collect_range_at(table, &[], &[], u64::MAX, u64::MAX, limit)
        };
        assert_eq!(rollbacks(usize::MAX).len(), 10);
        assert_eq!(rollbacks(5), rollbacks(usize::MAX)[..5]);
        for batch in [&store.staging, store.frozen.as_ref().unwrap()] {
            let batch = batch.read();
            for table in [
                TableId::NomState,
                TableId::ChainCache,
                TableId::ChainCacheRb,
            ] {
                let few = batch.collect_range_at(table, &[], &[], u64::MAX, u64::MAX, 5);
                assert!(few.len() <= 5, "{} of {table:?}", few.len());
            }
        }
        open.send(()).unwrap();
        open.send(()).unwrap();
        store.stop().unwrap();
    }

    #[test]
    fn prop_versioned_store_stage_flush_pop_matches_reference_model() {
        type KvMap = BTreeMap<Vec<u8>, Vec<u8>>;
        check_prop_with(
            "versioned_store_stage_pop_historical_equivalence",
            PropConfig::default().cases(32),
            |g| {
                let tmp = TempDir::new("prop_vs");
                let max_count = g.range_usize(1..=4);
                let cfg = StoreConfig {
                    hot_cache_bytes: 256 * 2048,
                    redb_cache_bytes: 1024 * 1024,
                    height_log: HeightLogConfig {
                        segment_max_bytes: 4096, // exercise segment rollovers too!
                    },
                    flush_policy: FlushPolicy {
                        max_count,
                        max_staged_bytes: 64 * 1024,
                        max_age: Duration::from_secs(60),
                    },
                };
                let mut store = VersionedStore::open_mem(&tmp.path, cfg).unwrap();

                // Reference history per height: snapshots[h] = (nom_state, chain_cache).
                let mut snapshots: Vec<(KvMap, KvMap)> = vec![(KvMap::new(), KvMap::new())];
                let key_pool: Vec<Vec<u8>> = (0u8..8).map(|i| vec![0x03, i]).collect();
                let cc_pool: Vec<Vec<u8>> = (0u8..6).map(|i| vec![0x03, 0x00, i]).collect();

                let ops = g.range_usize(1..=25);
                for step in 0..ops {
                    let cur_h = (snapshots.len() - 1) as u64;
                    match g.range_usize(0..=3) {
                        0 | 1 => {
                            // Stage next height.
                            let next_h = cur_h + 1;
                            let hh = mk_hh(next_h, (step as u8).wrapping_add(1));
                            let mom_proto = format!("mom-{next_h}-{step}").into_bytes();
                            let (mut next_nom, mut next_cc) = snapshots.last().unwrap().clone();

                            let mut nom_p = Patch::new();
                            for _ in 0..g.range_usize(0..=4) {
                                let k = &key_pool[g.choose_index(key_pool.len())];
                                if g.bool() {
                                    let v = g.bytes(0..=12);
                                    nom_p.put(k, &v);
                                    next_nom.insert(k.clone(), v);
                                } else {
                                    nom_p.delete(k);
                                    next_nom.remove(k);
                                }
                            }
                            // Mirror set_frontier bookkeeping in reference model.
                            next_nom.insert(FRONTIER_IDENTIFIER_KEY.to_vec(), hh.serialize());
                            next_nom.insert(
                                height_by_hash_key(hh.hash).to_vec(),
                                next_h.to_be_bytes().to_vec(),
                            );
                            next_nom
                                .insert(entry_by_height_key(next_h).to_vec(), mom_proto.clone());

                            let mut cc_p = Patch::new();
                            for _ in 0..g.range_usize(0..=3) {
                                let k = &cc_pool[g.choose_index(cc_pool.len())];
                                if g.bool() {
                                    // Include empty zero-shadow values (`[]`)!
                                    let v = if g.bool() { Vec::new() } else { g.bytes(1..=8) };
                                    cc_p.put(k, &v);
                                    next_cc.insert(k.clone(), v);
                                } else {
                                    cc_p.delete(k);
                                    next_cc.remove(k);
                                }
                            }
                            next_cc.insert(FRONTIER_IDENTIFIER_KEY.to_vec(), hh.serialize());

                            store
                                .stage_momentum(MomentumCommitInput {
                                    identifier: hh,
                                    momentum_proto: mom_proto,
                                    nom_patch: nom_p,
                                    chain_cache_patch: cc_p,
                                    consensus_ops: Vec::new(),
                                    meta_ops: Vec::new(),
                                })
                                .map_err(|e| e.to_string())?;
                            snapshots.push((next_nom, next_cc));
                        }
                        2 => {
                            // Flush or drain.
                            if g.bool() {
                                store.drain().map_err(|e| e.to_string())?;
                            } else {
                                store.flush_if_idle().map_err(|e| e.to_string())?;
                            }
                        }
                        _ => {
                            // Pop to arbitrary target height <= cur_h (including 0!).
                            if cur_h > 0 {
                                let target = g.range_u64(0..=cur_h);
                                store.pop_to(target).map_err(|e| e.to_string())?;
                                snapshots.truncate((target as usize) + 1);
                            }
                        }
                    }

                    // Verify StagedBatchView matches latest snapshot across NomState & ChainCache!
                    let cur_h = (snapshots.len() - 1) as u64;
                    let (ref_nom, ref_cc) = snapshots.last().unwrap();
                    let sv = store.staged_view();
                    prop_assert_eq!(sv.frontier().height, cur_h);
                    for k in &key_pool {
                        prop_assert_eq!(
                            sv.get(TableId::NomState, k).unwrap(),
                            ref_nom.get(k).cloned()
                        );
                    }
                    for k in &cc_pool {
                        prop_assert_eq!(
                            sv.get(TableId::ChainCache, k).unwrap(),
                            ref_cc.get(k).cloned()
                        );
                    }
                    let (start, end, limit) = arbitrary_range(g, cur_h);
                    for (table, all) in
                        [(TableId::NomState, ref_nom), (TableId::ChainCache, ref_cc)]
                    {
                        let got = sv.read_range(table, &start, &end, limit).unwrap();
                        prop_assert_eq!(got, first_of(all, &start, &end, limit));
                    }
                    // Check a random historical height against snapshots[h_check]!
                    let h_check = g.range_u64(0..=cur_h);
                    let hv = store
                        .staged_historical_view(h_check)
                        .map_err(|e| e.to_string())?;
                    for k in &key_pool {
                        prop_assert_eq!(
                            hv.get(TableId::NomState, k).unwrap(),
                            snapshots[h_check as usize].0.get(k).cloned()
                        );
                    }
                    let got = hv.read_range(TableId::NomState, &start, &end, limit);
                    let all = &snapshots[h_check as usize].0;
                    prop_assert_eq!(got.unwrap(), first_of(all, &start, &end, limit));
                }

                // Final drain + full forward/reverse scan verification.
                store.drain().map_err(|e| e.to_string())?;
                let fv = store.frontier_view();
                let (ref_nom, ref_cc) = snapshots.last().unwrap();
                let got_nom: BTreeMap<Vec<u8>, Vec<u8>> = fv
                    .range(TableId::NomState, &[], &[])
                    .unwrap()
                    .collect::<Result<BTreeMap<_, _>, _>>()
                    .unwrap();
                prop_assert_eq!(&got_nom, ref_nom);
                let got_cc: BTreeMap<Vec<u8>, Vec<u8>> = fv
                    .range(TableId::ChainCache, &[], &[])
                    .unwrap()
                    .collect::<Result<BTreeMap<_, _>, _>>()
                    .unwrap();
                prop_assert_eq!(&got_cc, ref_cc);
                let (start, end, limit) = arbitrary_range(g, snapshots.len() as u64);
                let got =
                    zenon_common::storage::KvRead::read_range(&*fv, &start, &end, limit).unwrap();
                prop_assert_eq!(got, first_of(ref_nom, &start, &end, limit));
                prop_assert!(store.hot_cache().all_shards_at_tx(fv.commit_tx_id()));
                Ok(())
            },
        );
    }

    #[test]
    fn frontier_identifier_absent_and_corrupted_rejected() {
        // Ported from v1 `db/tests.rs::test_get_frontier_identifier_{not_found,corrupted}`.
        let mem = MemEngine::new();
        let snap0 = mem.snapshot().unwrap();
        assert_eq!(
            read_frontier_from_snapshot(&*snap0).unwrap(),
            HashHeight::ZERO
        );

        let mut wb = WriteBatch::new();
        wb.put(
            TableId::NomState,
            FRONTIER_IDENTIFIER_KEY.to_vec(),
            vec![0xff, 0xfe, 0xfd],
        );
        mem.commit_batch(wb).unwrap();
        let snap_bad = mem.snapshot().unwrap();
        assert!(matches!(
            read_frontier_from_snapshot(&*snap_bad),
            Err(StoreError::Corrupt(_))
        ));
    }

    #[test]
    fn metadata_persists_across_reopen_stays_outside_nom_state_and_survives_pop_to_zero() {
        // Ported from v1 `db/tests.rs::test_leveldb_manager_metadata{_outside_versions}`.
        let dir = zenon_common::fs_lock::ScratchDir::new("zenon_store_metadata_lifecycle").unwrap();
        let cfg = StoreConfig {
            hot_cache_bytes: 256 * 1024,
            redb_cache_bytes: 4 * 1024 * 1024,
            height_log: HeightLogConfig {
                segment_max_bytes: 64 * 1024,
            },
            flush_policy: FlushPolicy {
                max_count: 1,
                ..FlushPolicy::default()
            },
        };

        {
            let mut store = VersionedStore::open_redb(dir.path(), cfg).unwrap();
            assert_eq!(store.get_metadata(b"chain-id").unwrap(), None);
            store.put_metadata(b"chain-id", b"alphanet").unwrap();
            assert_eq!(
                store.get_metadata(b"chain-id").unwrap().as_deref(),
                Some(b"alphanet".as_slice())
            );

            // Stage height 1 with a normal NomState key and verify metadata stays strictly outside NomState.
            let mut p1 = Patch::new();
            p1.put(b"k1", b"v1");
            store
                .stage_momentum(MomentumCommitInput::nom_only(
                    HashHeight::new(Hash([0x11; 32]), 1),
                    b"m1".to_vec(),
                    p1,
                ))
                .unwrap();
            store.drain().unwrap();

            let fv = store.frontier_view();
            assert_eq!(fv.get(TableId::NomState, b"chain-id").unwrap(), None);
            let fwd = fv.read_patch(1).unwrap().unwrap();
            assert!(fwd.iter().all(|(k, _)| k != b"chain-id"));

            // Pop all the way to height 0: metadata MUST survive untouched!
            store.pop_to(0).unwrap();
            assert_eq!(store.durable_frontier(), HashHeight::ZERO);
            assert_eq!(
                store.get_metadata(b"chain-id").unwrap().as_deref(),
                Some(b"alphanet".as_slice())
            );
            store.stop().unwrap();
        }

        // Reopen from disk: metadata persists cleanly.
        let mut reopened = VersionedStore::open_redb(dir.path(), cfg).unwrap();
        assert_eq!(
            reopened.get_metadata(b"chain-id").unwrap().as_deref(),
            Some(b"alphanet".as_slice())
        );
        reopened.stop().unwrap();
    }

    #[test]
    fn stop_is_idempotent_rejects_post_stop_ops_and_releases_dir_lock_on_drop() {
        // Ported from v1 `db/tests.rs::test_manager_stop_is_idempotent`.
        let dir = zenon_common::fs_lock::ScratchDir::new("zenon_store_stop_idempotent").unwrap();
        let cfg = StoreConfig {
            hot_cache_bytes: 256 * 1024,
            redb_cache_bytes: 4 * 1024 * 1024,
            height_log: HeightLogConfig {
                segment_max_bytes: 64 * 1024,
            },
            flush_policy: FlushPolicy {
                max_count: 1,
                ..FlushPolicy::default()
            },
        };

        {
            let mut store = VersionedStore::open_redb(dir.path(), cfg).unwrap();
            store.put_metadata(b"k", b"v").unwrap();
            store.stop().unwrap();
            store.stop().unwrap(); // Second stop is idempotent.

            assert!(matches!(store.get_metadata(b"k"), Err(StoreError::Closed)));
            assert!(matches!(
                store.put_metadata(b"k", b"v2"),
                Err(StoreError::Closed)
            ));
            assert!(matches!(store.drain(), Err(StoreError::Closed)));
            assert!(matches!(store.pop_to(0), Err(StoreError::Closed)));
            assert!(matches!(
                store.stage_momentum(MomentumCommitInput::nom_only(
                    HashHeight::new(Hash([0x01; 32]), 1),
                    b"m1".to_vec(),
                    Patch::new(),
                )),
                Err(StoreError::Closed)
            ));
        }

        // Dropping releases DirLock cleanly for immediate reopen.
        let mut reopened = VersionedStore::open_redb(dir.path(), cfg).unwrap();
        assert_eq!(
            reopened.get_metadata(b"k").unwrap().as_deref(),
            Some(b"v".as_slice())
        );
        reopened.stop().unwrap();
    }

    /// Whoever stops the store may end the process without dropping it.
    #[test]
    fn stop_closes_the_backend_after_the_last_commit() {
        struct Backend {
            inner: MemEngine,
            commit_fails: bool,
            close_fails: bool,
            log: Mutex<Vec<&'static str>>,
        }

        impl StateBackend for Backend {
            fn snapshot(&self) -> Result<Arc<dyn StateSnapshot>, StoreError> {
                self.inner.snapshot()
            }
            fn commit_batch(&self, batch: WriteBatch) -> Result<u64, StoreError> {
                self.log.lock().unwrap().push("commit");
                if self.commit_fails {
                    return Err(StoreError::Io(std::io::Error::other("no commit")));
                }
                self.inner.commit_batch(batch)
            }
            fn close(&self) -> Result<(), StoreError> {
                self.log.lock().unwrap().push("close");
                if self.close_fails {
                    return Err(StoreError::Io(std::io::Error::other("no close")));
                }
                Ok(())
            }
        }

        for (commit_fails, close_fails, want) in [
            (false, false, None),
            (false, true, Some("no close")),
            (true, false, Some("no commit")),
            (true, true, Some("no commit")),
        ] {
            let tmp = TempDir::new("stop_closes_the_backend");
            let backend = Arc::new(Backend {
                inner: MemEngine::new(),
                commit_fails,
                close_fails,
                log: Mutex::default(),
            });
            let mut store = VersionedStore::from_parts(
                Arc::clone(&backend) as Arc<dyn StateBackend>,
                Arc::new(HeightLog::open(&tmp.path).unwrap()),
                StoreConfig::default(),
            )
            .unwrap();
            let first = MomentumCommitInput::nom_only(mk_hh(1, 1), b"m1".to_vec(), Patch::new());
            store.stage_momentum(first).unwrap();

            let err = store.stop().err().map(|err| err.to_string());
            match (&err, want) {
                (None, None) => {}
                (Some(err), Some(want)) => assert!(err.contains(want), "{err}"),
                _ => panic!("{err:?} and not {want:?}"),
            }
            assert_eq!(*backend.log.lock().unwrap(), ["commit", "close"]);
        }
    }

    #[test]
    fn kv_read_trait_on_frontier_and_historical_views() {
        use zenon_common::storage::KvRead;

        let dir = zenon_common::fs_lock::ScratchDir::new("zenon_store_kv_read_views").unwrap();
        let cfg = StoreConfig {
            hot_cache_bytes: 256 * 1024,
            redb_cache_bytes: 4 * 1024 * 1024,
            height_log: HeightLogConfig {
                segment_max_bytes: 64 * 1024,
            },
            flush_policy: FlushPolicy {
                max_count: 1,
                ..FlushPolicy::default()
            },
        };
        let mut store = VersionedStore::open_mem(dir.path(), cfg).unwrap();

        let mut p1 = Patch::new();
        p1.put(b"a:1", b"v1");
        p1.put(b"a:2", b"v2");
        p1.put(b"b:1", b"other");
        p1.put(&[0xFF, 0x01], b"ff1");
        store
            .stage_momentum(MomentumCommitInput::nom_only(
                HashHeight::new(Hash([0x11; 32]), 1),
                b"m1".to_vec(),
                p1,
            ))
            .unwrap();

        let mut p2 = Patch::new();
        p2.put(b"a:1", b"v1-h2");
        p2.delete(b"a:2");
        p2.put(b"a:3", b"v3-h2");
        p2.put(&[0xFF, 0x02], b"ff2");
        store
            .stage_momentum(MomentumCommitInput::nom_only(
                HashHeight::new(Hash([0x22; 32]), 2),
                b"m2".to_vec(),
                p2,
            ))
            .unwrap();
        store.drain().unwrap();

        // Polymorphic KvRead checks on FrontierView (height 2).
        let fv = store.frontier_view();
        let fr: &dyn KvRead = &*fv;
        assert_eq!(
            fr.get(b"a:1").unwrap().as_deref(),
            Some(b"v1-h2".as_slice())
        );
        assert_eq!(fr.get(b"a:2").unwrap(), None);
        assert!(!fr.has(b"a:2").unwrap());
        assert!(fr.has(b"a:3").unwrap());
        let f_fwd: Vec<_> = fr
            .iter_prefix(b"a:")
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap();
        assert_eq!(
            f_fwd,
            vec![
                (b"a:1".to_vec(), b"v1-h2".to_vec()),
                (b"a:3".to_vec(), b"v3-h2".to_vec()),
            ]
        );
        let f_rev: Vec<_> = fr
            .iter_prefix(b"a:")
            .unwrap()
            .rev()
            .collect::<Result<Vec<_>, _>>()
            .unwrap();
        assert_eq!(
            f_rev,
            vec![
                (b"a:3".to_vec(), b"v3-h2".to_vec()),
                (b"a:1".to_vec(), b"v1-h2".to_vec()),
            ]
        );
        let f_ff: Vec<_> = fr
            .iter_prefix(&[0xFF])
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap();
        assert_eq!(
            f_ff,
            vec![
                (vec![0xFF, 0x01], b"ff1".to_vec()),
                (vec![0xFF, 0x02], b"ff2".to_vec()),
            ]
        );

        // Polymorphic KvRead checks on HistoricalView (height 1).
        let hv = store.historical_view(1).unwrap();
        let hr: &dyn KvRead = &hv;
        assert_eq!(hr.get(b"a:1").unwrap().as_deref(), Some(b"v1".as_slice()));
        assert_eq!(hr.get(b"a:2").unwrap().as_deref(), Some(b"v2".as_slice()));
        assert_eq!(hr.get(b"a:3").unwrap(), None);
        assert!(hr.has(b"a:2").unwrap());
        assert!(!hr.has(b"a:3").unwrap());
        let h_fwd: Vec<_> = hr
            .iter_prefix(b"a:")
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap();
        assert_eq!(
            h_fwd,
            vec![
                (b"a:1".to_vec(), b"v1".to_vec()),
                (b"a:2".to_vec(), b"v2".to_vec()),
            ]
        );
        let h_rev: Vec<_> = hr
            .iter_prefix(b"a:")
            .unwrap()
            .rev()
            .collect::<Result<Vec<_>, _>>()
            .unwrap();
        assert_eq!(
            h_rev,
            vec![
                (b"a:2".to_vec(), b"v2".to_vec()),
                (b"a:1".to_vec(), b"v1".to_vec()),
            ]
        );
        let h_ff: Vec<_> = hr
            .iter_prefix(&[0xFF])
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap();
        assert_eq!(h_ff, vec![(vec![0xFF, 0x01], b"ff1".to_vec())]);

        store.stop().unwrap();
    }

    #[test]
    fn locked_tip_scale_default_store_and_flush_config() {
        let cfg = StoreConfig::default();
        assert_eq!(cfg.hot_cache_bytes, 32 * 1024 * 1024);
        assert_eq!(cfg.redb_cache_bytes, 160 * 1024 * 1024);
        assert_eq!(cfg.flush_policy.max_count, 4096);
        assert_eq!(cfg.flush_policy.max_staged_bytes, 64 * 1024 * 1024);
        assert_eq!(cfg.flush_policy.max_age, Duration::from_millis(250));

        // Verify trigger boundaries under locked defaults.
        assert!(!cfg
            .flush_policy
            .should_flush(0, 64 * 1024 * 1024, Duration::from_secs(1), true));
        assert!(!cfg.flush_policy.should_flush(
            4095,
            64 * 1024 * 1024 - 1,
            Duration::from_millis(249),
            false
        ));
        assert!(cfg
            .flush_policy
            .should_flush(4096, 1, Duration::ZERO, false));
        assert!(cfg
            .flush_policy
            .should_flush(1, 64 * 1024 * 1024, Duration::ZERO, false));
        assert!(cfg
            .flush_policy
            .should_flush(1, 1, Duration::from_millis(250), false));
        assert!(cfg.flush_policy.should_flush(1, 1, Duration::ZERO, true));
    }

    #[test]
    fn b2_stale_view_revoked_on_stop_and_drop_across_reopen_reorg() {
        let small_cfg = StoreConfig {
            hot_cache_bytes: 256 * 1024,
            redb_cache_bytes: 4 * 1024 * 1024,
            height_log: HeightLogConfig {
                segment_max_bytes: 64 * 1024,
            },
            flush_policy: FlushPolicy {
                max_count: 1,
                ..FlushPolicy::default()
            },
        };

        // Part 1: Explicit stop() immediately revokes held FrontierView, HistoricalView, and open
        // range iterators — every operation returns Err(StoreError::Closed).
        let tmp1 = TempDir::new("b2_revoke_stop");
        let mut store1 = VersionedStore::open_redb(&tmp1.path, small_cfg).unwrap();
        for h in 1u64..=3 {
            let mut nom = Patch::new();
            nom.put(b"k", format!("forkA-{h}").as_bytes());
            let mut cc = Patch::new();
            cc.put(b"c", format!("ccA-{h}").as_bytes());
            store1
                .stage_momentum(MomentumCommitInput {
                    identifier: mk_hh(h, 0x0A),
                    momentum_proto: format!("momA-{h}").into_bytes(),
                    nom_patch: nom,
                    chain_cache_patch: cc,
                    consensus_ops: Vec::new(),
                    meta_ops: Vec::new(),
                })
                .unwrap();
        }
        store1.drain().unwrap();

        let fv = store1.frontier_view();
        let hv = store1.historical_view(2).unwrap();
        let hlog = store1.height_log();
        let rb_cache = store1.rollback_cache();
        let mut open_iter = fv.range(TableId::NomState, &[], &[]).unwrap();
        assert_eq!(
            fv.get(TableId::NomState, b"k").unwrap().as_deref(),
            Some(b"forkA-3".as_slice())
        );
        assert_eq!(
            hv.get(TableId::NomState, b"k").unwrap().as_deref(),
            Some(b"forkA-2".as_slice())
        );

        store1.stop().unwrap();

        assert!(fv.is_closed());
        assert!(hlog.is_closed());
        assert!(matches!(hlog.read_momentum(3), Err(StoreError::Closed)));
        assert!(matches!(
            fv.get(TableId::NomState, b"k"),
            Err(StoreError::Closed)
        ));
        assert!(matches!(
            fv.get(TableId::NomState, &entry_by_height_key(3)),
            Err(StoreError::Closed)
        ));
        assert!(matches!(
            fv.get(TableId::ChainCache, b"c"),
            Err(StoreError::Closed)
        ));
        assert!(matches!(
            fv.range(TableId::NomState, &[], &[]),
            Err(StoreError::Closed)
        ));
        assert!(matches!(fv.read_momentum(3), Err(StoreError::Closed)));
        assert!(matches!(fv.read_patch(3), Err(StoreError::Closed)));
        assert!(matches!(fv.read_rollback(3), Err(StoreError::Closed)));
        assert!(matches!(
            HistoricalView::reconstruct(Arc::clone(&fv), 2, &rb_cache),
            Err(StoreError::Closed)
        ));
        assert!(matches!(
            hv.get(TableId::NomState, b"k"),
            Err(StoreError::Closed)
        ));
        assert!(matches!(
            hv.get(TableId::NomState, &entry_by_height_key(2)),
            Err(StoreError::Closed)
        ));
        assert!(matches!(
            hv.range(TableId::NomState, &[], &[]),
            Err(StoreError::Closed)
        ));
        assert!(matches!(open_iter.next(), Some(Err(StoreError::Closed))));

        // Part 2: Dropping store A (without explicit stop()) while holding Fork-A views, then
        // reopening the SAME directory as store B, calling pop_to(1), and committing Fork B
        // heights 2..=3 MUST NEVER leak Fork-B data into the stale Fork-A views!
        let tmp2 = TempDir::new("b2_revoke_drop_reopen");
        let (fork_a_fv, fork_a_hv, fork_a_rb) = {
            let mut store_a = VersionedStore::open_redb(&tmp2.path, small_cfg).unwrap();
            for h in 1u64..=3 {
                let mut nom = Patch::new();
                nom.put(b"k", format!("forkA-{h}").as_bytes());
                store_a
                    .stage_momentum(MomentumCommitInput::nom_only(
                        mk_hh(h, 0x0A),
                        format!("momA-{h}").into_bytes(),
                        nom,
                    ))
                    .unwrap();
            }
            store_a.drain().unwrap();
            (
                store_a.frontier_view(),
                store_a.historical_view(2).unwrap(),
                store_a.rollback_cache(),
            )
            // store_a dropped here!
        };

        let mut store_b = VersionedStore::open_redb(&tmp2.path, small_cfg).unwrap();
        store_b.pop_to(1).unwrap();
        for h in 2u64..=3 {
            let mut nom = Patch::new();
            nom.put(b"k", format!("forkB-{h}").as_bytes());
            store_b
                .stage_momentum(MomentumCommitInput::nom_only(
                    mk_hh(h, 0x0B),
                    format!("momB-{h}").into_bytes(),
                    nom,
                ))
                .unwrap();
        }
        store_b.drain().unwrap();

        // Stale Fork-A views MUST return Err(StoreError::Closed) across ALL read paths (ZERO Fork-B bleed!).
        assert!(matches!(
            fork_a_fv.get(TableId::NomState, b"k"),
            Err(StoreError::Closed)
        ));
        assert!(matches!(
            fork_a_fv.get(TableId::NomState, &entry_by_height_key(3)),
            Err(StoreError::Closed)
        ));
        assert!(matches!(
            fork_a_fv.range(TableId::NomState, &[], &[]),
            Err(StoreError::Closed)
        ));
        assert!(matches!(
            fork_a_fv.read_momentum(3),
            Err(StoreError::Closed)
        ));
        assert!(matches!(fork_a_fv.read_patch(3), Err(StoreError::Closed)));
        assert!(matches!(
            fork_a_fv.read_rollback(3),
            Err(StoreError::Closed)
        ));
        assert!(matches!(
            HistoricalView::reconstruct(Arc::clone(&fork_a_fv), 2, &fork_a_rb),
            Err(StoreError::Closed)
        ));
        assert!(matches!(
            fork_a_hv.get(TableId::NomState, b"k"),
            Err(StoreError::Closed)
        ));
        assert!(matches!(
            fork_a_hv.range(TableId::NomState, &[], &[]),
            Err(StoreError::Closed)
        ));

        // Meanwhile live Fork B reads cleanly.
        let fork_b_fv = store_b.frontier_view();
        assert_eq!(
            fork_b_fv.get(TableId::NomState, b"k").unwrap().as_deref(),
            Some(b"forkB-3".as_slice())
        );
        assert_eq!(
            fork_b_fv.read_momentum(3).unwrap().as_deref(),
            Some(b"momB-3".as_slice())
        );
        store_b.stop().unwrap();
    }

    #[test]
    fn stage_momentum_read_failure_writes_nothing_and_retry_succeeds() {
        struct FaultyGetSnap {
            inner: Arc<dyn StateSnapshot>,
            fail_get: Arc<AtomicBool>,
        }

        impl StateSnapshot for FaultyGetSnap {
            fn tx_id(&self) -> u64 {
                self.inner.tx_id()
            }
            fn get(&self, table: TableId, key: &[u8]) -> Result<Option<Vec<u8>>, StoreError> {
                if table == TableId::NomState
                    && key == b"k2"
                    && self.fail_get.load(AtomicOrdering::Acquire)
                {
                    return Err(StoreError::Io(std::io::Error::other(
                        "injected inverse rollback read failure",
                    )));
                }
                self.inner.get(table, key)
            }
            fn range(
                &self,
                table: TableId,
                start: &[u8],
                end: &[u8],
            ) -> Result<KvIter, StoreError> {
                self.inner.range(table, start, end)
            }
        }

        struct FaultyGetBackend {
            inner: MemEngine,
            fail_get: Arc<AtomicBool>,
        }

        impl StateBackend for FaultyGetBackend {
            fn snapshot(&self) -> Result<Arc<dyn StateSnapshot>, StoreError> {
                Ok(Arc::new(FaultyGetSnap {
                    inner: self.inner.snapshot()?,
                    fail_get: Arc::clone(&self.fail_get),
                }))
            }
            fn commit_batch(&self, batch: WriteBatch) -> Result<u64, StoreError> {
                self.inner.commit_batch(batch)
            }
            fn commit_tx_id(&self) -> Result<u64, StoreError> {
                self.inner.commit_tx_id()
            }
        }

        let tmp = TempDir::new("stage_read_fail");
        let fail_get = Arc::new(AtomicBool::new(false));
        let backend: Arc<dyn StateBackend> = Arc::new(FaultyGetBackend {
            inner: MemEngine::new(),
            fail_get: Arc::clone(&fail_get),
        });
        let hlog = Arc::new(HeightLog::open(&tmp.path).unwrap());
        let cfg = StoreConfig {
            hot_cache_bytes: 0, // force snapshot fallback during inverse rollback synthesis
            ..StoreConfig::default()
        };
        let mut store = VersionedStore::from_parts(backend, hlog, cfg).unwrap();

        let mut p1 = Patch::new();
        p1.put(b"k1", b"v1");
        store
            .stage_momentum(MomentumCommitInput::nom_only(
                mk_hh(1, 0x31),
                b"m1".to_vec(),
                p1,
            ))
            .unwrap();
        store.drain().unwrap();
        assert_eq!(store.staged_frontier().height, 1);

        // Inject StateSnapshot::get error during height-2 rollback synthesis -> MUST fail cleanly,
        // write nothing into staging, leave staged_frontier at 1, and NOT latch fatal!
        fail_get.store(true, AtomicOrdering::Release);
        let mut p2 = Patch::new();
        p2.put(b"k2", b"v2");
        let err = store
            .stage_momentum(MomentumCommitInput::nom_only(
                mk_hh(2, 0x31),
                b"m2".to_vec(),
                p2.clone(),
            ))
            .unwrap_err();
        assert!(matches!(err, StoreError::Io(_)));
        assert!(!store.is_fatally_halted());
        assert_eq!(store.staging_len(), 0);
        assert_eq!(store.staged_frontier().height, 1);
        assert_eq!(store.durable_frontier().height, 1);

        // Clear read fault and retry: staging, draining, and rollback MUST all succeed cleanly.
        fail_get.store(false, AtomicOrdering::Release);
        store
            .stage_momentum(MomentumCommitInput::nom_only(
                mk_hh(2, 0x31),
                b"m2".to_vec(),
                p2,
            ))
            .unwrap();
        store.drain().unwrap();
        assert_eq!(store.durable_frontier().height, 2);
        assert_eq!(
            store.frontier_view().get(TableId::NomState, b"k2").unwrap(),
            Some(b"v2".to_vec())
        );
        store.pop_to(1).unwrap();
        assert_eq!(
            store.frontier_view().get(TableId::NomState, b"k2").unwrap(),
            None
        );
    }

    #[test]
    fn put_metadata_pre_commit_failure_preserves_state_and_does_not_latch() {
        struct FailOnceCommitBackend {
            inner: MemEngine,
            fail_next: Arc<AtomicBool>,
        }

        impl StateBackend for FailOnceCommitBackend {
            fn snapshot(&self) -> Result<Arc<dyn StateSnapshot>, StoreError> {
                self.inner.snapshot()
            }
            fn commit_batch(&self, batch: WriteBatch) -> Result<u64, StoreError> {
                if self.fail_next.swap(false, AtomicOrdering::AcqRel) {
                    return Err(StoreError::Io(std::io::Error::other(
                        "injected pre-commit metadata write failure",
                    )));
                }
                self.inner.commit_batch(batch)
            }
            fn commit_tx_id(&self) -> Result<u64, StoreError> {
                self.inner.commit_tx_id()
            }
        }

        let tmp = TempDir::new("meta_write_fail");
        let fail_next = Arc::new(AtomicBool::new(false));
        let backend: Arc<dyn StateBackend> = Arc::new(FailOnceCommitBackend {
            inner: MemEngine::new(),
            fail_next: Arc::clone(&fail_next),
        });
        let hlog = Arc::new(HeightLog::open(&tmp.path).unwrap());
        let mut store = VersionedStore::from_parts(backend, hlog, StoreConfig::default()).unwrap();

        store.put_metadata(b"meta-k", b"v1").unwrap();
        assert_eq!(store.get_metadata(b"meta-k").unwrap(), Some(b"v1".to_vec()));

        // Inject pre-commit commit_batch failure: MUST return Io error, preserve existing value,
        // and NOT latch fatal!
        fail_next.store(true, AtomicOrdering::Release);
        let err = store.put_metadata(b"meta-k", b"v2").unwrap_err();
        assert!(matches!(err, StoreError::Io(_)));
        assert!(!store.is_fatally_halted());
        assert_eq!(store.get_metadata(b"meta-k").unwrap(), Some(b"v1".to_vec()));

        // Subsequent metadata & momentum writes succeed cleanly.
        store.put_metadata(b"meta-k", b"v2").unwrap();
        assert_eq!(store.get_metadata(b"meta-k").unwrap(), Some(b"v2".to_vec()));
        store
            .stage_momentum(MomentumCommitInput::nom_only(
                mk_hh(1, 0x44),
                b"m1".to_vec(),
                Patch::new(),
            ))
            .unwrap();
        store.drain().unwrap();
        assert_eq!(store.durable_frontier().height, 1);
    }

    #[test]
    fn historical_corrupt_rollback_preserves_l2_cache_accounting() {
        use std::io::{Seek, SeekFrom, Write};

        let tmp = TempDir::new("hist_corrupt_l2");
        let cfg = StoreConfig {
            hot_cache_bytes: 256 * 1024,
            redb_cache_bytes: 4 * 1024 * 1024,
            height_log: HeightLogConfig {
                segment_max_bytes: 64 * 1024,
            },
            flush_policy: FlushPolicy {
                max_count: 1,
                ..FlushPolicy::default()
            },
        };
        let mut store = VersionedStore::open_redb(&tmp.path, cfg).unwrap();

        for h in 1u64..=6 {
            let mut p = Patch::new();
            p.put(format!("k{h}").as_bytes(), format!("val-{h}").as_bytes());
            p.put(b"shared", format!("shared-{h}").as_bytes());
            store
                .stage_momentum(MomentumCommitInput::nom_only(
                    mk_hh(h, 0x66),
                    format!("mom-{h}").into_bytes(),
                    p,
                ))
                .unwrap();
        }
        store.drain().unwrap();

        // Warm L2 with valid height-5 reconstruction first.
        let hv5 = store.historical_view(5).unwrap();
        assert_eq!(
            hv5.get(TableId::NomState, b"shared").unwrap().as_deref(),
            Some(b"shared-5".as_slice())
        );
        let cache = store.rollback_cache();
        assert_eq!(cache.l2_len(), 1);
        let bytes_before = cache.l2_used_bytes();
        assert!(bytes_before > 0);
        assert_eq!(bytes_before, cache.l2_actual_bytes_sum());

        // Corrupt height 3's record payload inside seg_000000.dat (reading its exact offset from heights.idx).
        let hist_dir = tmp.path.join("history");
        let idx_bytes = std::fs::read(hist_dir.join("heights.idx")).unwrap();
        let h3_entry = &idx_bytes[(2 * 16)..(3 * 16)];
        let h3_offset = u32::from_le_bytes(h3_entry[4..8].try_into().unwrap()) as u64;
        let mut seg = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(hist_dir.join("seg_000000.dat"))
            .unwrap();
        let mut raw_seg = std::fs::read(hist_dir.join("seg_000000.dat")).unwrap();
        let corrupt_pos = h3_offset as usize + crate::height_log::RECORD_HEADER_LEN;
        raw_seg[corrupt_pos] ^= 0xFF;
        seg.seek(SeekFrom::Start(0)).unwrap();
        seg.write_all(&raw_seg).unwrap();
        seg.sync_data().unwrap();

        // Reconstructing height 2 replays 3..=6 and MUST fail with Corrupt at height 3 without
        // leaking or desynchronizing RollbackCache L2 byte accounting!
        assert!(matches!(
            store.historical_view(2),
            Err(StoreError::Corrupt(_))
        ));
        assert_eq!(cache.l2_len(), 1);
        assert_eq!(cache.l2_used_bytes(), bytes_before);
        assert_eq!(cache.l2_used_bytes(), cache.l2_actual_bytes_sum());

        // Valid heights above the corruption (4 and 5) still reconstruct cleanly with exact accounting!
        let hv4 = store.historical_view(4).unwrap();
        assert_eq!(
            hv4.get(TableId::NomState, b"shared").unwrap().as_deref(),
            Some(b"shared-4".as_slice())
        );
        assert_eq!(hv4.get(TableId::NomState, b"k5").unwrap(), None);
        assert_eq!(cache.l2_len(), 2);
        assert_eq!(cache.l2_used_bytes(), cache.l2_actual_bytes_sum());

        // Restore height 3 on disk so we can test N20: interrupting an INCREMENTAL EXTENSION of
        // an already-cached L2 entry (`(target=2, frontier=6)` extended across corrupted `h=8`).
        raw_seg[corrupt_pos] ^= 0xFF;
        seg.seek(SeekFrom::Start(0)).unwrap();
        seg.write_all(&raw_seg).unwrap();
        seg.sync_data().unwrap();

        let hv2 = store.historical_view(2).unwrap();
        assert_eq!(
            hv2.get(TableId::NomState, b"shared").unwrap().as_deref(),
            Some(b"shared-2".as_slice())
        );
        assert_eq!(hv2.get(TableId::NomState, b"k3").unwrap(), None);
        assert_eq!(cache.l2_len(), 3);
        let bytes_after_h2 = cache.l2_used_bytes();
        assert_eq!(bytes_after_h2, cache.l2_actual_bytes_sum());

        // Stage & commit heights 7 and 8.
        for h in 7u64..=8 {
            let mut p = Patch::new();
            p.put(format!("k{h}").as_bytes(), format!("val-{h}").as_bytes());
            p.put(b"shared", format!("shared-{h}").as_bytes());
            store
                .stage_momentum(MomentumCommitInput::nom_only(
                    mk_hh(h, 0x66),
                    format!("mom-{h}").into_bytes(),
                    p,
                ))
                .unwrap();
        }
        store.drain().unwrap();
        assert_eq!(store.durable_frontier().height, 8);

        // Corrupt height 8's record payload on disk.
        let idx_bytes8 = std::fs::read(hist_dir.join("heights.idx")).unwrap();
        let h8_entry = &idx_bytes8[(7 * 16)..(8 * 16)];
        let h8_offset = u32::from_le_bytes(h8_entry[4..8].try_into().unwrap()) as u64;
        let mut raw_seg8 = std::fs::read(hist_dir.join("seg_000000.dat")).unwrap();
        let corrupt_pos8 = h8_offset as usize + crate::height_log::RECORD_HEADER_LEN;
        raw_seg8[corrupt_pos8] ^= 0xFF;
        seg.seek(SeekFrom::Start(0)).unwrap();
        seg.write_all(&raw_seg8).unwrap();
        seg.sync_data().unwrap();

        // Reconstructing height 2 from frontier 8 loads cached L2 entry `(target=2, frontier=6)`
        // and attempts incremental extension across `7..=8`, failing at corrupted `h=8` without
        // mutating or desynchronizing L2 accounting!
        assert!(matches!(
            store.historical_view(2),
            Err(StoreError::Corrupt(_))
        ));
        assert_eq!(cache.l2_len(), 3);
        assert_eq!(cache.l2_used_bytes(), bytes_after_h2);
        assert_eq!(cache.l2_used_bytes(), cache.l2_actual_bytes_sum());

        // Restoring height 8 lets the incremental extension succeed and update `(target=2)` in place.
        raw_seg8[corrupt_pos8] ^= 0xFF;
        seg.seek(SeekFrom::Start(0)).unwrap();
        seg.write_all(&raw_seg8).unwrap();
        seg.sync_data().unwrap();

        let hv2_ext = store.historical_view(2).unwrap();
        assert_eq!(
            hv2_ext
                .get(TableId::NomState, b"shared")
                .unwrap()
                .as_deref(),
            Some(b"shared-2".as_slice())
        );
        assert_eq!(hv2_ext.get(TableId::NomState, b"k8").unwrap(), None);
        assert_eq!(cache.l2_len(), 3);
        assert_eq!(cache.l2_used_bytes(), cache.l2_actual_bytes_sum());
    }

    /// Helper producing all 8 write-once `NomState` keys + 2 mutable siblings for height `h`.
    fn write_once_prefix_keys_for_height(h: u64) -> ([Vec<u8>; 8], [Vec<u8>; 2]) {
        let mut addr = [0u8; 20];
        addr[0] = 0xAA;
        addr[19] = (h % 4) as u8;
        let hb = h.to_be_bytes();

        let mut k_01 = vec![0x01];
        k_01.extend_from_slice(&[0x11; 24]);
        k_01.extend_from_slice(&hb);

        let mut k_05 = vec![0x05];
        k_05.extend_from_slice(&[0x55; 24]);
        k_05.extend_from_slice(&hb);

        let mut k_09 = vec![0x09];
        k_09.extend_from_slice(&[0x99; 24]);
        k_09.extend_from_slice(&hb);

        let mut k_03_01 = vec![0x03];
        k_03_01.extend_from_slice(&addr);
        k_03_01.push(0x01);
        k_03_01.extend_from_slice(&hb);

        let mut k_03_02 = vec![0x03];
        k_03_02.extend_from_slice(&addr);
        k_03_02.push(0x02);
        k_03_02.extend_from_slice(&hb);

        let mut k_03_06 = vec![0x03];
        k_03_06.extend_from_slice(&addr);
        k_03_06.push(0x06);
        k_03_06.extend_from_slice(&hb);

        let mut k_04_04 = vec![0x04];
        k_04_04.extend_from_slice(&addr);
        k_04_04.push(0x04);
        k_04_04.extend_from_slice(&hb);

        let mut k_04_06 = vec![0x04];
        k_04_06.extend_from_slice(&addr);
        k_04_06.push(0x06);
        k_04_06.extend_from_slice(&hb);

        // Non-write-once mutable siblings under 0x03 and 0x04 that MUST remain in redb.
        let mut mut_03_04 = vec![0x03];
        mut_03_04.extend_from_slice(&addr);
        mut_03_04.push(0x04);
        mut_03_04.extend_from_slice(&hb);

        let mut mut_04_05 = vec![0x04];
        mut_04_05.extend_from_slice(&addr);
        mut_04_05.push(0x05);
        mut_04_05.extend_from_slice(&hb);

        (
            [
                k_01, k_05, k_09, k_03_01, k_03_02, k_03_06, k_04_04, k_04_06,
            ],
            [mut_03_04, mut_04_05],
        )
    }

    /// On mainnet a send could be received twice below height 10,109,240, which writes its
    /// receiving-block entry again. The store must not take that key for a new one when it
    /// records how to undo the second write (go-zenon-v1 #87).
    #[test]
    fn overwritten_receiving_block_entry_is_undone_to_its_first_value() {
        let key = [&[0x04][..], &[0xaa; 20], &[0x06], &[0x77; 32]].concat();
        assert!(is_write_once_key(&key));
        let stage = |store: &mut VersionedStore, height: u64, value: Option<&[u8]>| {
            let mut patch = Patch::new();
            if let Some(value) = value {
                patch.put(&key, value);
            }
            store
                .stage_momentum(MomentumCommitInput::nom_only(
                    mk_hh(height, 0x87),
                    b"momentum".to_vec(),
                    patch,
                ))
                .unwrap();
        };
        let at = |view: &FrontierView| view.get(TableId::NomState, &key).unwrap();
        let (first, second) = (Some(b"first".to_vec()), Some(b"second".to_vec()));

        // The first write is still staged, is durable, or was read back from disk.
        for (drain, reopen) in [(false, false), (true, false), (true, true)] {
            let tmp = TempDir::new("wo_overwrite");
            let cfg = StoreConfig::default();
            let mut store = VersionedStore::open_redb(&tmp.path, cfg).unwrap();
            stage(&mut store, 1, first.as_deref());
            if drain {
                store.drain().unwrap();
            }
            if reopen {
                store.stop().unwrap();
                drop(store);
                store = VersionedStore::open_redb(&tmp.path, cfg).unwrap();
            }
            stage(&mut store, 2, None);
            stage(&mut store, 3, second.as_deref());
            stage(&mut store, 4, None);
            store.drain().unwrap();

            for (height, value) in [(2, &first), (3, &second)] {
                let view = store.historical_view(height).unwrap();
                assert_eq!(&view.get(TableId::NomState, &key).unwrap(), value);
            }
            store.pop_to(3).unwrap();
            assert_eq!(at(&store.frontier_view()), second);
            store.pop_to(2).unwrap();
            assert_eq!(at(&store.frontier_view()), first);
            store.stop().unwrap();
            drop(store);

            let mut store = VersionedStore::open_redb(&tmp.path, cfg).unwrap();
            assert_eq!(at(&store.frontier_view()), first);
            store.pop_to(0).unwrap();
            assert_eq!(at(&store.frontier_view()), None);
            store.stop().unwrap();
        }
    }

    #[test]
    fn write_once_all_eight_prefixes_routing_reopen_pop_reinsert_and_historical() {
        let tmp = TempDir::new("wo_all8");
        let cfg = StoreConfig {
            hot_cache_bytes: 256 * 1024,
            redb_cache_bytes: 4 * 1024 * 1024,
            height_log: HeightLogConfig {
                segment_max_bytes: 64 * 1024,
            },
            flush_policy: FlushPolicy {
                max_count: 1, // 10 single-momentum flushes -> exercises universal size-tiered compaction (`MAX_RUNS = 12`)!
                ..FlushPolicy::default()
            },
        };

        let mut expected_fork_a: BTreeMap<Vec<u8>, Vec<u8>> = BTreeMap::new();
        {
            let mut store = VersionedStore::open_redb(&tmp.path, cfg).unwrap();

            // Reserved WO_MANIFEST_META_KEY cannot be overwritten via put_metadata or meta_ops.
            assert!(matches!(
                store.put_metadata(WO_MANIFEST_META_KEY, b"forged"),
                Err(StoreError::InvalidArgument(_))
            ));
            assert!(matches!(
                store.stage_momentum(MomentumCommitInput {
                    identifier: mk_hh(1, 0x70),
                    momentum_proto: b"bad".to_vec(),
                    nom_patch: Patch::new(),
                    chain_cache_patch: Patch::new(),
                    consensus_ops: Vec::new(),
                    meta_ops: vec![TableWrite::Put(
                        WO_MANIFEST_META_KEY.to_vec(),
                        b"forged".to_vec()
                    )],
                }),
                Err(StoreError::InvalidArgument(_))
            ));

            for h in 1u64..=10 {
                let hh = mk_hh(h, 0x71);
                let (wo_keys, mut_keys) = write_once_prefix_keys_for_height(h);
                let mut nom_p = Patch::new();
                for (idx, k) in wo_keys.iter().enumerate() {
                    let v = format!("forkA-wo-{h}-{idx}").into_bytes();
                    nom_p.put(k, &v);
                    expected_fork_a.insert(k.clone(), v);
                }
                for (idx, k) in mut_keys.iter().enumerate() {
                    let v = format!("forkA-mut-{h}-{idx}").into_bytes();
                    nom_p.put(k, &v);
                    expected_fork_a.insert(k.clone(), v);
                }
                let mom_bytes = format!("mom-forkA-{h}").into_bytes();
                expected_fork_a.insert(FRONTIER_IDENTIFIER_KEY.to_vec(), hh.serialize());
                expected_fork_a.insert(
                    height_by_hash_key(hh.hash).to_vec(),
                    h.to_be_bytes().to_vec(),
                );
                expected_fork_a.insert(entry_by_height_key(h).to_vec(), mom_bytes.clone());

                store
                    .stage_momentum(MomentumCommitInput::nom_only(hh, mom_bytes, nom_p))
                    .unwrap();
            }
            store.drain().unwrap();

            let (bloom_bytes, index_bytes) = store.write_once_ram_bytes();
            assert!(bloom_bytes > 0 && index_bytes > 0);
            // 10 single-momentum flushes under universal size-tiered compaction
            // fold runs well below 10.
            assert!(
                store.write_once_run_count() < 10,
                "expected compaction, got {} runs",
                store.write_once_run_count()
            );

            // Physical separation check: ALL 8 write-once prefixes + auto [0x01]||hash MUST be
            // absent from redb NomState, while mutable 0x03||addr||0x04 & 0x04||addr||0x05 MUST
            // reside inside redb NomState!
            let fv = store.frontier_view();
            for h in 1u64..=10 {
                let hh = mk_hh(h, 0x71);
                assert_eq!(
                    fv.snapshot()
                        .get(TableId::NomState, &height_by_hash_key(hh.hash))
                        .unwrap(),
                    None,
                    "auto [0x01]||hash must NOT be written into redb"
                );
                assert_eq!(
                    fv.get(TableId::NomState, &height_by_hash_key(hh.hash))
                        .unwrap(),
                    Some(h.to_be_bytes().to_vec())
                );
                let (wo_keys, mut_keys) = write_once_prefix_keys_for_height(h);
                for (idx, k) in wo_keys.iter().enumerate() {
                    assert_eq!(
                        fv.snapshot().get(TableId::NomState, k).unwrap(),
                        None,
                        "write-once key prefix #{idx} at h={h} leaked into redb!"
                    );
                    assert_eq!(
                        fv.get(TableId::NomState, k).unwrap(),
                        Some(format!("forkA-wo-{h}-{idx}").into_bytes())
                    );
                }
                for (idx, k) in mut_keys.iter().enumerate() {
                    let expected_v = Some(format!("forkA-mut-{h}-{idx}").into_bytes());
                    assert_eq!(fv.snapshot().get(TableId::NomState, k).unwrap(), expected_v);
                    assert_eq!(fv.get(TableId::NomState, k).unwrap(), expected_v);
                }
            }

            // Full-range forward AND reverse merge parity across redb + WriteOnceStore + HeightLog!
            let fwd: Vec<_> = fv
                .range(TableId::NomState, &[], &[])
                .unwrap()
                .collect::<Result<Vec<_>, _>>()
                .unwrap();
            let mut rev: Vec<_> = fv
                .range(TableId::NomState, &[], &[])
                .unwrap()
                .rev()
                .collect::<Result<Vec<_>, _>>()
                .unwrap();
            rev.reverse();
            assert_eq!(fwd, rev);
            let fwd_map: BTreeMap<Vec<u8>, Vec<u8>> = fwd.into_iter().collect();
            assert_eq!(fwd_map, expected_fork_a);

            // Narrow non-overlapping mutable sibling prefix fast-path check.
            let mut addr1 = [0u8; 20];
            addr1[0] = 0xAA;
            addr1[19] = 1;
            let mut mut_prefix = vec![0x03];
            mut_prefix.extend_from_slice(&addr1);
            mut_prefix.push(0x04);
            let mut_scan: Vec<_> = fv
                .prefix_iter(TableId::NomState, &mut_prefix)
                .unwrap()
                .collect::<Result<Vec<_>, _>>()
                .unwrap();
            let expected_mut_scan: Vec<_> = expected_fork_a
                .iter()
                .filter(|(k, _)| k.starts_with(&mut_prefix))
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect();
            assert_eq!(mut_scan, expected_mut_scan);

            store.stop().unwrap();
        }

        // Reopen from disk -> verify durability, HistoricalView, pinned isolation, pop_to, Fork B!
        let mut store = VersionedStore::open_redb(&tmp.path, cfg).unwrap();
        assert_eq!(store.durable_frontier().height, 10);
        let pinned_fork_a = store.frontier_view();
        let reopened_fwd: BTreeMap<Vec<u8>, Vec<u8>> = pinned_fork_a
            .range(TableId::NomState, &[], &[])
            .unwrap()
            .collect::<Result<BTreeMap<_, _>, _>>()
            .unwrap();
        assert_eq!(reopened_fwd, expected_fork_a);

        // HistoricalView at h=4 sees write-once keys <= 4 and hides write-once keys > 4 in get & range!
        let hv4 = store.historical_view(4).unwrap();
        let (wo_h4, _) = write_once_prefix_keys_for_height(4);
        let (wo_h7, _) = write_once_prefix_keys_for_height(7);
        for (idx, k) in wo_h4.iter().enumerate() {
            assert_eq!(
                hv4.get(TableId::NomState, k).unwrap(),
                Some(format!("forkA-wo-4-{idx}").into_bytes())
            );
        }
        for k in &wo_h7 {
            assert_eq!(hv4.get(TableId::NomState, k).unwrap(), None);
        }
        let hv4_range: BTreeMap<Vec<u8>, Vec<u8>> = hv4
            .range(TableId::NomState, &[], &[])
            .unwrap()
            .collect::<Result<BTreeMap<_, _>, _>>()
            .unwrap();
        for k in &wo_h4 {
            assert!(hv4_range.contains_key(k));
        }
        for k in &wo_h7 {
            assert!(!hv4_range.contains_key(k));
        }

        // Rewind to h=5 (pop_to writes write-once tombstones for 6..=10 atomically with redb!).
        store.pop_to(5).unwrap();
        let fv_after_pop = store.frontier_view();
        for h in 6u64..=10 {
            let (wo_keys, mut_keys) = write_once_prefix_keys_for_height(h);
            for k in &wo_keys {
                assert_eq!(fv_after_pop.get(TableId::NomState, k).unwrap(), None);
            }
            for k in &mut_keys {
                assert_eq!(fv_after_pop.get(TableId::NomState, k).unwrap(), None);
            }
        }
        let (wo_h5, _) = write_once_prefix_keys_for_height(5);
        for (idx, k) in wo_h5.iter().enumerate() {
            assert_eq!(
                fv_after_pop.get(TableId::NomState, k).unwrap(),
                Some(format!("forkA-wo-5-{idx}").into_bytes())
            );
        }

        // Stage Fork B across 6..=15 (re-inserting popped keys 6..=10 with Fork-B values +
        // triggering universal size-tiered compaction under `MAX_RUNS = 12`).
        let mut expected_fork_b: BTreeMap<Vec<u8>, Vec<u8>> = BTreeMap::new();
        for h in 1u64..=5 {
            let hh = mk_hh(h, 0x71);
            let (wo_keys, mut_keys) = write_once_prefix_keys_for_height(h);
            for (idx, k) in wo_keys.iter().enumerate() {
                expected_fork_b.insert(k.clone(), format!("forkA-wo-{h}-{idx}").into_bytes());
            }
            for (idx, k) in mut_keys.iter().enumerate() {
                expected_fork_b.insert(k.clone(), format!("forkA-mut-{h}-{idx}").into_bytes());
            }
            expected_fork_b.insert(
                height_by_hash_key(hh.hash).to_vec(),
                h.to_be_bytes().to_vec(),
            );
            expected_fork_b.insert(
                entry_by_height_key(h).to_vec(),
                format!("mom-forkA-{h}").into_bytes(),
            );
        }
        for h in 6u64..=15 {
            let hh = mk_hh(h, 0x72);
            let (wo_keys, mut_keys) = write_once_prefix_keys_for_height(h);
            let mut nom_p = Patch::new();
            for (idx, k) in wo_keys.iter().enumerate() {
                let v = format!("forkB-wo-{h}-{idx}").into_bytes();
                nom_p.put(k, &v);
                expected_fork_b.insert(k.clone(), v);
            }
            for (idx, k) in mut_keys.iter().enumerate() {
                let v = format!("forkB-mut-{h}-{idx}").into_bytes();
                nom_p.put(k, &v);
                expected_fork_b.insert(k.clone(), v);
            }
            let mom_bytes = format!("mom-forkB-{h}").into_bytes();
            expected_fork_b.insert(FRONTIER_IDENTIFIER_KEY.to_vec(), hh.serialize());
            expected_fork_b.insert(
                height_by_hash_key(hh.hash).to_vec(),
                h.to_be_bytes().to_vec(),
            );
            expected_fork_b.insert(entry_by_height_key(h).to_vec(), mom_bytes.clone());

            store
                .stage_momentum(MomentumCommitInput::nom_only(hh, mom_bytes, nom_p))
                .unwrap();
        }
        store.drain().unwrap();

        // New frontier sees exact Fork-B state (forward & reverse).
        let fv_fork_b = store.frontier_view();
        let fork_b_fwd: Vec<_> = fv_fork_b
            .range(TableId::NomState, &[], &[])
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap();
        let mut fork_b_rev: Vec<_> = fv_fork_b
            .range(TableId::NomState, &[], &[])
            .unwrap()
            .rev()
            .collect::<Result<Vec<_>, _>>()
            .unwrap();
        fork_b_rev.reverse();
        assert_eq!(fork_b_fwd, fork_b_rev);
        let fork_b_map: BTreeMap<Vec<u8>, Vec<u8>> = fork_b_fwd.into_iter().collect();
        assert_eq!(fork_b_map, expected_fork_b);

        // Pinned pre-reorg FrontierView (Fork A h=10) MUST stay isolated across pop_to + Fork B +
        // compaction! Its write-once keys still resolve exact Fork-A values (and None for h=15).
        let (wo_h8, _) = write_once_prefix_keys_for_height(8);
        let (wo_h15, _) = write_once_prefix_keys_for_height(15);
        for (idx, k) in wo_h8.iter().enumerate() {
            assert_eq!(
                pinned_fork_a.get(TableId::NomState, k).unwrap(),
                Some(format!("forkA-wo-8-{idx}").into_bytes())
            );
        }
        for k in &wo_h15 {
            assert_eq!(pinned_fork_a.get(TableId::NomState, k).unwrap(), None);
        }
        drop(pinned_fork_a);
        store.stop().unwrap();
        drop(store);

        // Final reopen confirms Fork B + compacted WriteOnceStore persisted cleanly on disk.
        let mut reopened_b = VersionedStore::open_redb(&tmp.path, cfg).unwrap();
        let final_map: BTreeMap<Vec<u8>, Vec<u8>> = reopened_b
            .frontier_view()
            .range(TableId::NomState, &[], &[])
            .unwrap()
            .collect::<Result<BTreeMap<_, _>, _>>()
            .unwrap();
        assert_eq!(final_map, expected_fork_b);
        reopened_b.stop().unwrap();
    }

    fn list_wo_files(dir: &Path) -> Vec<String> {
        let wo_dir = dir.join(crate::write_once::WRITE_ONCE_DIR_NAME);
        if !wo_dir.exists() {
            return Vec::new();
        }
        let mut names: Vec<String> = std::fs::read_dir(&wo_dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

    #[test]
    fn write_once_preserves_prepared_run_on_commit_error_and_reopen_cleans_orphans() {
        struct ToggleFailBackend {
            inner: RedbEngine,
            fail_next: Arc<AtomicBool>,
        }

        impl StateBackend for ToggleFailBackend {
            fn snapshot(&self) -> Result<Arc<dyn StateSnapshot>, StoreError> {
                self.inner.snapshot()
            }
            fn commit_batch(&self, batch: WriteBatch) -> Result<u64, StoreError> {
                if self.fail_next.swap(false, AtomicOrdering::AcqRel) {
                    return Err(StoreError::Io(std::io::Error::other(
                        "injected pre-commit backend failure for WriteOnceStore B2 test",
                    )));
                }
                self.inner.commit_batch(batch)
            }
            fn commit_tx_id(&self) -> Result<u64, StoreError> {
                self.inner.commit_tx_id()
            }
        }

        let cfg = StoreConfig {
            hot_cache_bytes: 256 * 1024,
            redb_cache_bytes: 4 * 1024 * 1024,
            height_log: HeightLogConfig {
                segment_max_bytes: 64 * 1024,
            },
            flush_policy: FlushPolicy {
                max_count: 1,
                ..FlushPolicy::default()
            },
        };

        // 1) Genuine pre-commit failure on `pop_to`: prepared run stays harmlessly on disk (B2:
        //    never unlinked on commit error!), store latches fatal immediately (N31: commit_batch
        //    failure is ambiguous), and `VersionedStore::open_redb` deletes the uncommitted orphan
        //    and lets rollback succeed cleanly!
        let tmp_pop = TempDir::new("wo_precommit_pop");
        let orphan_from_pop: String;
        {
            let fail_next = Arc::new(AtomicBool::new(false));
            let backend: Arc<dyn StateBackend> = Arc::new(ToggleFailBackend {
                inner: RedbEngine::open(&tmp_pop.path, cfg.redb_cache_bytes).unwrap(),
                fail_next: Arc::clone(&fail_next),
            });
            let hlog = Arc::new(HeightLog::open_with(&tmp_pop.path, cfg.height_log).unwrap());
            let mut store =
                VersionedStore::from_parts_in_dir(backend, hlog, Some(&tmp_pop.path), cfg).unwrap();

            for h in 1u64..=3 {
                let (wo_keys, _) = write_once_prefix_keys_for_height(h);
                let mut p = Patch::new();
                p.put(&wo_keys[1], format!("v-{h}").as_bytes());
                store
                    .stage_momentum(MomentumCommitInput::nom_only(
                        mk_hh(h, 0x81),
                        format!("m-{h}").into_bytes(),
                        p,
                    ))
                    .unwrap();
            }
            store.drain().unwrap();

            let files_before = list_wo_files(&tmp_pop.path);
            assert!(!files_before.is_empty());

            fail_next.store(true, AtomicOrdering::Release);
            let err = store.pop_to(1).unwrap_err();
            assert!(matches!(err, StoreError::Io(_)));
            assert!(
                store.is_fatally_halted(),
                "N31: ambiguous pop_to commit_batch error must latch fatal immediately"
            );

            let files_after_fail = list_wo_files(&tmp_pop.path);
            assert_eq!(
                files_after_fail.len(),
                files_before.len() + 1,
                "B2: failed pop_to must leave prepared run on disk (never unlink on error)"
            );
            orphan_from_pop = files_after_fail
                .iter()
                .find(|f| !files_before.contains(f))
                .expect("prepared orphan run present")
                .clone();

            assert!(matches!(store.pop_to(1), Err(StoreError::Corrupt(_))));
            assert!(matches!(store.stop(), Err(StoreError::Corrupt(_))));
        }
        // Reopen cleans up the uncommitted orphan run while keeping committed frontier 3 intact,
        // and executing `pop_to(1)` on the clean reopened store succeeds and persists!
        {
            let mut reopened_pop = VersionedStore::open_redb(&tmp_pop.path, cfg).unwrap();
            assert_eq!(reopened_pop.durable_frontier().height, 3);
            assert!(
                !list_wo_files(&tmp_pop.path).contains(&orphan_from_pop),
                "open_redb must delete uncommitted orphan run {orphan_from_pop}"
            );
            assert_eq!(
                list_wo_files(&tmp_pop.path).len(),
                reopened_pop.write_once_run_count()
            );
            reopened_pop.pop_to(1).unwrap();
            assert_eq!(reopened_pop.durable_frontier().height, 1);
            reopened_pop.stop().unwrap();
        }
        let verified_pop = VersionedStore::open_redb(&tmp_pop.path, cfg).unwrap();
        assert_eq!(verified_pop.durable_frontier().height, 1);
        let (wo_h1, _) = write_once_prefix_keys_for_height(1);
        let (wo_h3, _) = write_once_prefix_keys_for_height(3);
        assert_eq!(
            verified_pop
                .frontier_view()
                .get(TableId::NomState, &wo_h1[1])
                .unwrap(),
            Some(b"v-1".to_vec())
        );
        assert_eq!(
            verified_pop
                .frontier_view()
                .get(TableId::NomState, &wo_h3[1])
                .unwrap(),
            None
        );

        // 2) Genuine pre-commit failure on Stage-5: prepared run stays harmlessly on disk while
        //    halted and is cleanly deleted as an orphan upon `VersionedStore::open_redb`!
        let tmp_s5 = TempDir::new("wo_precommit_stage5");
        {
            let fail_next = Arc::new(AtomicBool::new(true));
            let backend: Arc<dyn StateBackend> = Arc::new(ToggleFailBackend {
                inner: RedbEngine::open(&tmp_s5.path, cfg.redb_cache_bytes).unwrap(),
                fail_next: Arc::clone(&fail_next),
            });
            let hlog = Arc::new(HeightLog::open_with(&tmp_s5.path, cfg.height_log).unwrap());
            let mut store =
                VersionedStore::from_parts_in_dir(backend, hlog, Some(&tmp_s5.path), cfg).unwrap();

            let (wo_keys, _) = write_once_prefix_keys_for_height(1);
            let mut p = Patch::new();
            p.put(&wo_keys[1], b"uncommitted");
            store
                .stage_momentum(MomentumCommitInput::nom_only(
                    mk_hh(1, 0x82),
                    b"m-1".to_vec(),
                    p,
                ))
                .unwrap();
            let err = store.drain().unwrap_err();
            assert!(err.is_fatal_io_or_corrupt());
            assert!(store.is_fatally_halted());
            assert_eq!(
                list_wo_files(&tmp_s5.path).len(),
                1,
                "B2: failed Stage-5 commit must leave prepared run on disk until reopen"
            );
            assert!(matches!(store.stop(), Err(StoreError::Corrupt(_))));
        }
        let reopened_s5 = VersionedStore::open_redb(&tmp_s5.path, cfg).unwrap();
        assert_eq!(reopened_s5.durable_frontier().height, 0);
        assert!(
            list_wo_files(&tmp_s5.path).is_empty(),
            "open_redb must clean up uncommitted Stage-5 orphan run"
        );
    }

    #[test]
    fn b2_commit_then_error_stage5_preserves_write_once_run_on_reopen() {
        /// Fault-injection backend that ACTUALLY commits `WriteBatch` durably to `RedbEngine`
        /// (persisting `NomMeta[WO_MANIFEST_META_KEY]` + frontier) and THEN returns `Err(Io)`!
        struct CommitThenErrorBackend {
            inner: RedbEngine,
            fail_after_commit: Arc<AtomicBool>,
        }

        impl StateBackend for CommitThenErrorBackend {
            fn snapshot(&self) -> Result<Arc<dyn StateSnapshot>, StoreError> {
                self.inner.snapshot()
            }
            fn commit_batch(&self, batch: WriteBatch) -> Result<u64, StoreError> {
                let tx_id = self.inner.commit_batch(batch)?;
                if self.fail_after_commit.swap(false, AtomicOrdering::AcqRel) {
                    return Err(StoreError::Io(std::io::Error::other(
                        "injected post-commit ambiguous I/O error (B2)",
                    )));
                }
                Ok(tx_id)
            }
            fn commit_tx_id(&self) -> Result<u64, StoreError> {
                self.inner.commit_tx_id()
            }
        }

        let tmp = TempDir::new("b2_commit_err_s5");
        let cfg = StoreConfig {
            hot_cache_bytes: 256 * 1024,
            redb_cache_bytes: 4 * 1024 * 1024,
            height_log: HeightLogConfig {
                segment_max_bytes: 64 * 1024,
            },
            flush_policy: FlushPolicy {
                max_count: 1,
                ..FlushPolicy::default()
            },
        };

        {
            let fail_after = Arc::new(AtomicBool::new(false));
            let backend: Arc<dyn StateBackend> = Arc::new(CommitThenErrorBackend {
                inner: RedbEngine::open(&tmp.path, cfg.redb_cache_bytes).unwrap(),
                fail_after_commit: Arc::clone(&fail_after),
            });
            let hlog = Arc::new(HeightLog::open_with(&tmp.path, cfg.height_log).unwrap());
            let mut store =
                VersionedStore::from_parts_in_dir(backend, hlog, Some(&tmp.path), cfg).unwrap();

            for h in 1u64..=2 {
                let (wo_keys, mut_keys) = write_once_prefix_keys_for_height(h);
                let mut p = Patch::new();
                for (i, k) in wo_keys.iter().enumerate() {
                    p.put(k, format!("h{h}-wo-{i}").as_bytes());
                }
                p.put(&mut_keys[0], format!("h{h}-mut").as_bytes());
                store
                    .stage_momentum(MomentumCommitInput::nom_only(
                        mk_hh(h, 0xB2),
                        format!("mom-{h}").into_bytes(),
                        p,
                    ))
                    .unwrap();
            }
            store.drain().unwrap();
            assert_eq!(store.durable_frontier().height, 2);

            // Height 3: RedbEngine commits durably (including NomMeta[wo-manifest]), THEN returns Err!
            fail_after.store(true, AtomicOrdering::Release);
            let (wo_h3, mut_h3) = write_once_prefix_keys_for_height(3);
            let mut p3 = Patch::new();
            for (i, k) in wo_h3.iter().enumerate() {
                p3.put(k, format!("h3-wo-{i}").as_bytes());
            }
            p3.put(&mut_h3[0], b"h3-mut");
            store
                .stage_momentum(MomentumCommitInput::nom_only(
                    mk_hh(3, 0xB2),
                    b"mom-3".to_vec(),
                    p3,
                ))
                .unwrap();
            let err = store.drain().unwrap_err();
            assert!(err.is_fatal_io_or_corrupt());
            assert!(store.is_fatally_halted());
            assert!(matches!(store.stop(), Err(StoreError::Corrupt(_))));
        }

        // Reopen MUST succeed cleanly at height 3 with ZERO `write_once run N missing` errors!
        let mut reopened = VersionedStore::open_redb(&tmp.path, cfg).unwrap();
        assert_eq!(reopened.durable_frontier().height, 3);
        let fv = reopened.frontier_view();
        for h in 1u64..=3 {
            let (wo_keys, mut_keys) = write_once_prefix_keys_for_height(h);
            for (i, k) in wo_keys.iter().enumerate() {
                assert_eq!(
                    fv.get(TableId::NomState, k).unwrap(),
                    Some(format!("h{h}-wo-{i}").into_bytes())
                );
            }
            assert_eq!(
                fv.get(TableId::NomState, &mut_keys[0]).unwrap(),
                Some(format!("h{h}-mut").into_bytes())
            );
        }
        reopened.stop().unwrap();
    }

    #[test]
    fn b2_commit_then_error_pop_to_preserves_write_once_run_on_reopen() {
        struct CommitThenErrorBackend {
            inner: RedbEngine,
            fail_after_commit: Arc<AtomicBool>,
        }

        impl StateBackend for CommitThenErrorBackend {
            fn snapshot(&self) -> Result<Arc<dyn StateSnapshot>, StoreError> {
                self.inner.snapshot()
            }
            fn commit_batch(&self, batch: WriteBatch) -> Result<u64, StoreError> {
                let tx_id = self.inner.commit_batch(batch)?;
                if self.fail_after_commit.swap(false, AtomicOrdering::AcqRel) {
                    return Err(StoreError::Io(std::io::Error::other(
                        "injected post-commit pop_to ambiguous I/O error (B2)",
                    )));
                }
                Ok(tx_id)
            }
            fn commit_tx_id(&self) -> Result<u64, StoreError> {
                self.inner.commit_tx_id()
            }
        }

        let tmp = TempDir::new("b2_commit_err_pop");
        let cfg = StoreConfig {
            hot_cache_bytes: 256 * 1024,
            redb_cache_bytes: 4 * 1024 * 1024,
            height_log: HeightLogConfig {
                segment_max_bytes: 64 * 1024,
            },
            flush_policy: FlushPolicy {
                max_count: 1,
                ..FlushPolicy::default()
            },
        };

        {
            let fail_after = Arc::new(AtomicBool::new(false));
            let backend: Arc<dyn StateBackend> = Arc::new(CommitThenErrorBackend {
                inner: RedbEngine::open(&tmp.path, cfg.redb_cache_bytes).unwrap(),
                fail_after_commit: Arc::clone(&fail_after),
            });
            let hlog = Arc::new(HeightLog::open_with(&tmp.path, cfg.height_log).unwrap());
            let mut store =
                VersionedStore::from_parts_in_dir(backend, hlog, Some(&tmp.path), cfg).unwrap();

            for h in 1u64..=4 {
                let (wo_keys, mut_keys) = write_once_prefix_keys_for_height(h);
                let mut p = Patch::new();
                for (i, k) in wo_keys.iter().enumerate() {
                    p.put(k, format!("h{h}-wo-{i}").as_bytes());
                }
                p.put(&mut_keys[0], format!("h{h}-mut").as_bytes());
                store
                    .stage_momentum(MomentumCommitInput::nom_only(
                        mk_hh(h, 0xB3),
                        format!("mom-{h}").into_bytes(),
                        p,
                    ))
                    .unwrap();
            }
            store.drain().unwrap();
            assert_eq!(store.durable_frontier().height, 4);

            // pop_to(2): RedbEngine commits rollback durably (with new wo-manifest referencing the
            // tombstone run), THEN returns Err! Prepared run MUST stay on disk AND store MUST
            // latch fatal immediately (N31)!
            fail_after.store(true, AtomicOrdering::Release);
            let err = store.pop_to(2).unwrap_err();
            assert!(matches!(err, StoreError::Io(_)));
            assert!(store.is_fatally_halted());
            assert!(matches!(store.stop(), Err(StoreError::Corrupt(_))));
        }

        // Reopen MUST succeed cleanly at height 2, reconcile HeightLog back to 2, keep 1..=2
        // intact, and reflect popped 3..=4 write-once keys as absent (ZERO missing run errors!).
        let mut reopened = VersionedStore::open_redb(&tmp.path, cfg).unwrap();
        assert_eq!(reopened.durable_frontier().height, 2);
        assert_eq!(reopened.height_log().tip_height(), 2);
        let fv = reopened.frontier_view();
        for h in 1u64..=2 {
            let (wo_keys, mut_keys) = write_once_prefix_keys_for_height(h);
            for (i, k) in wo_keys.iter().enumerate() {
                assert_eq!(
                    fv.get(TableId::NomState, k).unwrap(),
                    Some(format!("h{h}-wo-{i}").into_bytes())
                );
            }
            assert_eq!(
                fv.get(TableId::NomState, &mut_keys[0]).unwrap(),
                Some(format!("h{h}-mut").into_bytes())
            );
        }
        for h in 3u64..=4 {
            let (wo_keys, mut_keys) = write_once_prefix_keys_for_height(h);
            for k in &wo_keys {
                assert_eq!(fv.get(TableId::NomState, k).unwrap(), None);
            }
            assert_eq!(fv.get(TableId::NomState, &mut_keys[0]).unwrap(), None);
        }
        reopened.stop().unwrap();
    }

    #[test]
    fn b1_versioned_store_600_single_flushes_enforces_max_runs_cap() {
        let tmp = TempDir::new("b1_600_flushes");
        let cfg = StoreConfig {
            hot_cache_bytes: 256 * 1024,
            redb_cache_bytes: 4 * 1024 * 1024,
            height_log: HeightLogConfig {
                segment_max_bytes: 256 * 1024,
            },
            flush_policy: FlushPolicy {
                max_count: 1, // Every single momentum triggers a real Stage-5 flush!
                ..FlushPolicy::default()
            },
        };

        const TOTAL: u64 = 600;
        {
            let mut store = VersionedStore::open_redb(&tmp.path, cfg).unwrap();
            for h in 1u64..=TOTAL {
                let mut wo_k = vec![0x05];
                wo_k.extend_from_slice(&[0x55; 24]);
                wo_k.extend_from_slice(&h.to_be_bytes());
                let mut p = Patch::new();
                p.put(&wo_k, &h.to_be_bytes());
                store
                    .stage_momentum(MomentumCommitInput::nom_only(
                        mk_hh(h, 0xB1),
                        h.to_be_bytes().to_vec(),
                        p,
                    ))
                    .unwrap();
                store.drain().unwrap();
                assert!(
                    store.write_once_run_count() <= crate::write_once::WRITE_ONCE_USUAL_RUNS,
                    "B1 violation at flush h={h}: run_count={} > {}",
                    store.write_once_run_count(),
                    crate::write_once::WRITE_ONCE_USUAL_RUNS
                );
            }
            let manifest = store.write_once_manifest();
            assert!(manifest.runs.len() <= crate::write_once::WRITE_ONCE_USUAL_RUNS);
            assert_eq!(
                store.write_once_entry_count_estimate(),
                TOTAL * 2 // 0x01||hash + 0x05||h per momentum
            );
            store.stop().unwrap();
        }

        let mut reopened = VersionedStore::open_redb(&tmp.path, cfg).unwrap();
        assert_eq!(reopened.durable_frontier().height, TOTAL);
        assert!(reopened.write_once_run_count() <= crate::write_once::WRITE_ONCE_USUAL_RUNS);
        assert_eq!(
            list_wo_files(&tmp.path).len(),
            reopened.write_once_run_count()
        );
        let fv = reopened.frontier_view();
        for h in 1u64..=TOTAL {
            let mut wo_k = vec![0x05];
            wo_k.extend_from_slice(&[0x55; 24]);
            wo_k.extend_from_slice(&h.to_be_bytes());
            assert_eq!(
                fv.get(TableId::NomState, &wo_k).unwrap(),
                Some(h.to_be_bytes().to_vec())
            );
            assert_eq!(
                fv.get(TableId::NomState, &height_by_hash_key(mk_hh(h, 0xB1).hash))
                    .unwrap(),
                Some(h.to_be_bytes().to_vec())
            );
        }
        reopened.stop().unwrap();
    }

    /// While write-once runs are merged, which may take long, the store does all that it does.
    #[test]
    fn a_merge_holds_nobody_up() {
        /// Runs `f`, which must not wait for the merge: that would never end.
        fn at_once(
            mut store: VersionedStore,
            f: impl FnOnce(&mut VersionedStore) + Send + 'static,
        ) -> VersionedStore {
            let (tx, rx) = mpsc::channel();
            thread::spawn(move || {
                f(&mut store);
                let _ = tx.send(store);
            });
            let store = rx.recv_timeout(Duration::from_secs(60));
            store.expect("it failed, or waits for the merge")
        }
        fn stage(store: &mut VersionedStore, heights: std::ops::RangeInclusive<u64>, fork: u8) {
            for h in heights {
                let (wo_keys, mut_keys) = write_once_prefix_keys_for_height(h);
                let mut patch = Patch::new();
                for k in wo_keys.iter().chain(&mut_keys) {
                    patch.put(k, &[fork, h as u8]);
                }
                let input = MomentumCommitInput::nom_only(mk_hh(h, fork), vec![fork], patch);
                store.stage_momentum(input).unwrap();
            }
        }
        // Heights with the fork that they belong to.
        fn check(store: &VersionedStore, heights: &[(std::ops::RangeInclusive<u64>, u8)]) {
            let view = store.frontier_view();
            let expected = heights.iter().flat_map(|(heights, fork)| {
                let heights = heights.clone().map(|h| (h, *fork));
                heights.flat_map(|(h, fork)| {
                    let (wo_keys, _) = write_once_prefix_keys_for_height(h);
                    let entries = wo_keys.into_iter().map(move |k| (k, vec![fork, h as u8]));
                    let by_hash = height_by_hash_key(mk_hh(h, fork).hash).to_vec();
                    entries.chain([(by_hash, h.to_be_bytes().to_vec())])
                })
            });
            let expected: BTreeMap<_, _> = expected.collect();
            let all = view.range(TableId::NomState, &[], &[]).unwrap();
            let all = all.map(Result::unwrap);
            let all: BTreeMap<_, _> = all.filter(|(k, _)| is_write_once_key(k)).collect();
            assert_eq!(all, expected);
        }

        let tmp = TempDir::new("merge_beside");
        let cfg = StoreConfig {
            flush_policy: FlushPolicy {
                max_count: 4,
                ..FlushPolicy::default()
            },
            ..StoreConfig::default()
        };
        let mut store = VersionedStore::open_redb(&tmp.path, cfg).unwrap();
        stage(&mut store, 1..=20, 1);
        store.drain().unwrap();
        let old_files = list_wo_files(&tmp.path);

        let write_once = store.write_once();
        write_once.hold_a_merge(0);
        store = at_once(store, |store| {
            stage(store, 21..=33, 1);
            store.drain().unwrap();
        });
        check(&store, &[(1..=33, 1)]);
        // Into the runs that are being merged, and up again on another branch.
        store = at_once(store, |store| store.pop_to(6).unwrap());
        check(&store, &[(1..=6, 1)]);
        store = at_once(store, |store| {
            stage(store, 7..=12, 2);
            store.drain().unwrap();
        });
        check(&store, &[(1..=6, 1), (7..=12, 2)]);

        write_once.let_the_merge_go();
        check(&store, &[(1..=6, 1), (7..=12, 2)]);
        // This commit puts the new run in the place of the old ones, below the rollback.
        stage(&mut store, 13..=13, 2);
        store.drain().unwrap();
        check(&store, &[(1..=6, 1), (7..=13, 2)]);
        let named = store.write_once_manifest().runs;
        assert!(named.iter().all(|run| {
            let file = format!("run_{:06}.dat", run.run_id);
            !old_files.contains(&file)
        }));

        write_once.hold_a_merge(0);
        store = at_once(store, |store| {
            stage(store, 14..=14, 2);
            store.stop().unwrap();
        });
        let left = list_wo_files(&tmp.path);
        assert!(left.iter().all(|file| file.ends_with(".dat")), "{left:?}");
        drop(store);
        let store = VersionedStore::open_redb(&tmp.path, cfg).unwrap();
        check(&store, &[(1..=6, 1), (7..=14, 2)]);
    }

    #[test]
    fn write_once_open_mem_parity_compaction_pop_reinsert_and_range() {
        let tmp = TempDir::new("wo_open_mem");
        let cfg = StoreConfig {
            hot_cache_bytes: 128 * 1024,
            redb_cache_bytes: 0,
            height_log: HeightLogConfig {
                segment_max_bytes: 64 * 1024,
            },
            flush_policy: FlushPolicy {
                max_count: 1,
                ..FlushPolicy::default()
            },
        };
        let mut store = VersionedStore::open_mem(&tmp.path, cfg).unwrap();

        for h in 1u64..=10 {
            let (wo_keys, mut_keys) = write_once_prefix_keys_for_height(h);
            let mut p = Patch::new();
            for (idx, k) in wo_keys.iter().enumerate() {
                p.put(k, format!("memA-{h}-{idx}").as_bytes());
            }
            p.put(&mut_keys[0], format!("mutA-{h}").as_bytes());
            store
                .stage_momentum(MomentumCommitInput::nom_only(
                    mk_hh(h, 0x91),
                    format!("m-{h}").into_bytes(),
                    p,
                ))
                .unwrap();
        }
        store.drain().unwrap();
        assert!(store.write_once_run_count() < 10);

        store.pop_to(4).unwrap();
        for h in 5u64..=12 {
            let (wo_keys, mut_keys) = write_once_prefix_keys_for_height(h);
            let mut p = Patch::new();
            for (idx, k) in wo_keys.iter().enumerate() {
                p.put(k, format!("memB-{h}-{idx}").as_bytes());
            }
            p.put(&mut_keys[0], format!("mutB-{h}").as_bytes());
            store
                .stage_momentum(MomentumCommitInput::nom_only(
                    mk_hh(h, 0x92),
                    format!("mB-{h}").into_bytes(),
                    p,
                ))
                .unwrap();
        }
        store.drain().unwrap();

        let fv = store.frontier_view();
        let (wo_h3, _) = write_once_prefix_keys_for_height(3);
        let (wo_h7, _) = write_once_prefix_keys_for_height(7);
        assert_eq!(
            fv.get(TableId::NomState, &wo_h3[0]).unwrap(),
            Some(b"memA-3-0".to_vec())
        );
        assert_eq!(
            fv.get(TableId::NomState, &wo_h7[0]).unwrap(),
            Some(b"memB-7-0".to_vec())
        );

        let fwd: Vec<_> = fv
            .range(TableId::NomState, &[], &[])
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap();
        let mut rev: Vec<_> = fv
            .range(TableId::NomState, &[], &[])
            .unwrap()
            .rev()
            .collect::<Result<Vec<_>, _>>()
            .unwrap();
        rev.reverse();
        assert_eq!(fwd, rev);

        let hv4 = store.historical_view(4).unwrap();
        assert_eq!(
            hv4.get(TableId::NomState, &wo_h3[0]).unwrap(),
            Some(b"memA-3-0".to_vec())
        );
        assert_eq!(hv4.get(TableId::NomState, &wo_h7[0]).unwrap(), None);
        store.stop().unwrap();
    }

    #[test]
    fn n31_pop_to_commit_error_latches_fatal_preventing_corrupt_frontier() {
        /// Fault backend that durably commits `WriteBatch` to `RedbEngine` and then returns `Err`.
        struct CommitThenErrorBackend {
            inner: RedbEngine,
            fail_after_commit: Arc<AtomicBool>,
        }

        impl StateBackend for CommitThenErrorBackend {
            fn snapshot(&self) -> Result<Arc<dyn StateSnapshot>, StoreError> {
                self.inner.snapshot()
            }
            fn commit_batch(&self, batch: WriteBatch) -> Result<u64, StoreError> {
                let tx_id = self.inner.commit_batch(batch)?;
                if self.fail_after_commit.swap(false, AtomicOrdering::AcqRel) {
                    return Err(StoreError::Io(std::io::Error::other(
                        "injected durable-then-error pop_to fault (N31)",
                    )));
                }
                Ok(tx_id)
            }
            fn commit_tx_id(&self) -> Result<u64, StoreError> {
                self.inner.commit_tx_id()
            }
        }

        let tmp = TempDir::new("n31_pop_latch");
        let cfg = StoreConfig {
            hot_cache_bytes: 256 * 1024,
            redb_cache_bytes: 4 * 1024 * 1024,
            height_log: HeightLogConfig {
                segment_max_bytes: 64 * 1024,
            },
            flush_policy: FlushPolicy {
                max_count: 1,
                ..FlushPolicy::default()
            },
        };

        {
            let fail_after = Arc::new(AtomicBool::new(false));
            let backend: Arc<dyn StateBackend> = Arc::new(CommitThenErrorBackend {
                inner: RedbEngine::open(&tmp.path, cfg.redb_cache_bytes).unwrap(),
                fail_after_commit: Arc::clone(&fail_after),
            });
            let hlog = Arc::new(HeightLog::open_with(&tmp.path, cfg.height_log).unwrap());
            let mut store =
                VersionedStore::from_parts_in_dir(backend, hlog, Some(&tmp.path), cfg).unwrap();

            for h in 1u64..=4 {
                let (wo_keys, mut_keys) = write_once_prefix_keys_for_height(h);
                let mut p = Patch::new();
                p.put(&wo_keys[1], format!("wo-{h}").as_bytes());
                p.put(&mut_keys[0], format!("mut-{h}").as_bytes());
                store
                    .stage_momentum(MomentumCommitInput::nom_only(
                        mk_hh(h, 0x31),
                        format!("m-{h}").into_bytes(),
                        p,
                    ))
                    .unwrap();
            }
            store.drain().unwrap();
            assert_eq!(store.durable_frontier().height, 4);

            // Ambiguous durable-then-error `pop_to(2)` MUST latch fatal so the caller CANNOT
            // stage height 5 on top of a stale in-memory height-4 frontier while disk is at 2!
            fail_after.store(true, AtomicOrdering::Release);
            let err = store.pop_to(2).unwrap_err();
            assert!(err.is_fatal_io_or_corrupt());
            assert!(store.is_fatally_halted());

            let stage5_err = store
                .stage_momentum(MomentumCommitInput::nom_only(
                    mk_hh(5, 0x31),
                    b"m-5".to_vec(),
                    Patch::new(),
                ))
                .unwrap_err();
            assert!(matches!(stage5_err, StoreError::Corrupt(_)));
            assert!(matches!(store.drain(), Err(StoreError::Corrupt(_))));
            assert!(matches!(store.pop_to(1), Err(StoreError::Corrupt(_))));
            assert!(matches!(store.stop(), Err(StoreError::Corrupt(_))));
        }

        // Reopen recovers cleanly at the durably committed height 2 with HeightLog reconciled
        // and all write-once + mutable keys matching height 2!
        let mut reopened = VersionedStore::open_redb(&tmp.path, cfg).unwrap();
        assert_eq!(reopened.durable_frontier().height, 2);
        assert_eq!(reopened.height_log().tip_height(), 2);
        let fv = reopened.frontier_view();
        for h in 1u64..=2 {
            let (wo_keys, mut_keys) = write_once_prefix_keys_for_height(h);
            assert_eq!(
                fv.get(TableId::NomState, &wo_keys[1]).unwrap(),
                Some(format!("wo-{h}").into_bytes())
            );
            assert_eq!(
                fv.get(TableId::NomState, &mut_keys[0]).unwrap(),
                Some(format!("mut-{h}").into_bytes())
            );
        }
        for h in 3u64..=4 {
            let (wo_keys, mut_keys) = write_once_prefix_keys_for_height(h);
            assert_eq!(fv.get(TableId::NomState, &wo_keys[1]).unwrap(), None);
            assert_eq!(fv.get(TableId::NomState, &mut_keys[0]).unwrap(), None);
        }
        reopened.stop().unwrap();
    }

    #[test]
    fn prefixed_kv_over_flat_overlay_and_frontier_view() {
        use zenon_common::storage::{KvRead, KvWrite, PrefixedKv};

        let tmp = TempDir::new("prefixed_kv_store");
        let mut store = VersionedStore::open_mem(&tmp.path, StoreConfig::default()).unwrap();

        let mut pfx_a = vec![0x03];
        pfx_a.extend_from_slice(&[0xAA; 20]);
        pfx_a.push(0x04);
        let mut pfx_b = vec![0x03];
        pfx_b.extend_from_slice(&[0xBB; 20]);
        pfx_b.push(0x04);

        let full = |pfx: &[u8], suffix: &[u8]| {
            let mut k = Vec::with_capacity(pfx.len() + suffix.len());
            k.extend_from_slice(pfx);
            k.extend_from_slice(suffix);
            k
        };

        // Height 1 & 2 commit keys under both account prefixes.
        let mut p1 = Patch::new();
        p1.put(&full(&pfx_a, b"zts1"), b"100");
        p1.put(&full(&pfx_a, b"zts2"), b"200");
        p1.put(&full(&pfx_b, b"zts1"), b"999");
        store
            .stage_momentum(MomentumCommitInput::nom_only(
                mk_hh(1, 0x51),
                b"m1".to_vec(),
                p1,
            ))
            .unwrap();

        let mut p2 = Patch::new();
        p2.put(&full(&pfx_a, b"zts2"), b"250");
        p2.put(&full(&pfx_a, b"zts3"), b"300");
        store
            .stage_momentum(MomentumCommitInput::nom_only(
                mk_hh(2, 0x51),
                b"m2".to_vec(),
                p2,
            ))
            .unwrap();
        store.drain().unwrap();

        // 1) Read-only PrefixedKv over FrontierView isolates strictly to `pfx_a`.
        let fv = store.frontier_view();
        let fv_a = PrefixedKv::new(&*fv, pfx_a.clone());
        assert_eq!(fv_a.get(b"zts1").unwrap(), Some(b"100".to_vec()));
        assert_eq!(fv_a.get(b"zts2").unwrap(), Some(b"250".to_vec()));
        assert!(fv_a.has(b"zts3").unwrap());
        assert!(!fv_a.has(b"missing").unwrap());
        let fv_fwd: Vec<_> = fv_a
            .iter_prefix(b"zts")
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap();
        assert_eq!(
            fv_fwd,
            vec![
                (b"zts1".to_vec(), b"100".to_vec()),
                (b"zts2".to_vec(), b"250".to_vec()),
                (b"zts3".to_vec(), b"300".to_vec()),
            ]
        );
        let mut fv_rev: Vec<_> = fv_a
            .iter_prefix(b"zts")
            .unwrap()
            .rev()
            .collect::<Result<Vec<_>, _>>()
            .unwrap();
        fv_rev.reverse();
        assert_eq!(fv_rev, fv_fwd);

        // 2) Read-write PrefixedKv over FlatOverlay merges puts/overwrites/deletes cleanly while
        //    leaving sibling `pfx_b` completely untouched.
        let mut overlay = FlatOverlay::for_nom(StateView::Frontier(&fv));
        {
            let mut sub = PrefixedKv::new(&mut overlay, pfx_a.clone());
            sub.put(b"zts1", b"111").unwrap();
            sub.delete(b"zts2").unwrap();
            sub.put(b"zts4", b"400").unwrap();
            assert_eq!(sub.get(b"zts1").unwrap(), Some(b"111".to_vec()));
            assert_eq!(sub.get(b"zts2").unwrap(), None);
            assert!(!sub.has(b"zts2").unwrap());
            assert_eq!(sub.get(b"zts4").unwrap(), Some(b"400".to_vec()));

            let ov_fwd: Vec<_> = sub
                .iter_prefix(b"")
                .unwrap()
                .collect::<Result<Vec<_>, _>>()
                .unwrap();
            assert_eq!(
                ov_fwd,
                vec![
                    (b"zts1".to_vec(), b"111".to_vec()),
                    (b"zts3".to_vec(), b"300".to_vec()),
                    (b"zts4".to_vec(), b"400".to_vec()),
                ]
            );
            let mut ov_rev: Vec<_> = sub
                .iter_prefix(b"")
                .unwrap()
                .rev()
                .collect::<Result<Vec<_>, _>>()
                .unwrap();
            ov_rev.reverse();
            assert_eq!(ov_rev, ov_fwd);
        }
        // Verify sibling `pfx_b` remained untouched in the underlying overlay!
        assert_eq!(
            overlay.get(&full(&pfx_b, b"zts1")).unwrap(),
            Some(b"999".to_vec())
        );

        // 3) Read-only PrefixedKv over HistoricalView at height 1 sees pre-h2 values only!
        let hv1 = store.historical_view(1).unwrap();
        let hv1_a = PrefixedKv::new(&hv1, pfx_a);
        let hv1_entries: Vec<_> = hv1_a
            .iter_prefix(b"")
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap();
        assert_eq!(
            hv1_entries,
            vec![
                (b"zts1".to_vec(), b"100".to_vec()),
                (b"zts2".to_vec(), b"200".to_vec()),
            ]
        );
        store.stop().unwrap();
    }

    #[test]
    fn consensus_table_put_delete_and_batch_maintain_c1_lockstep() {
        let dir = zenon_common::fs_lock::ScratchDir::new("zenon_store_consensus_table").unwrap();
        let mut store = VersionedStore::open_redb(dir.path(), StoreConfig::default()).unwrap();

        let tx0 = store.frontier_view().commit_tx_id();
        let pv0 = store.pinned_staged_view();
        assert_eq!(store.get_consensus(b"\x00key1").unwrap(), None);

        // Staged consensus writes MUST NOT force a per-call drain or commit_tx_id bump!
        store.put_consensus(b"\x00key1", b"val1").unwrap();
        assert_eq!(store.frontier_view().commit_tx_id(), tx0);
        assert_eq!(
            store.get_consensus(b"\x00key1").unwrap(),
            Some(b"val1".to_vec())
        );
        // Earlier PinnedStagedView MUST stay immutable and NOT see the later write!
        assert_eq!(pv0.get(TableId::Consensus, b"\x00key1").unwrap(), None);
        let pv1 = store.pinned_staged_view();
        assert_eq!(
            pv1.get(TableId::Consensus, b"\x00key1").unwrap(),
            Some(b"val1".to_vec())
        );

        // Empty batch is a clean no-op.
        store.put_consensus_batch(&[]).unwrap();
        assert_eq!(store.frontier_view().commit_tx_id(), tx0);

        // Atomic staged batch put + delete is immediately linearizable across get & prefix_iter.
        store
            .put_consensus_batch(&[
                TableWrite::Put(b"\x01key2".to_vec(), b"val2".to_vec()),
                TableWrite::Put(b"\x01key3".to_vec(), b"val3".to_vec()),
                TableWrite::Delete(b"\x00key1".to_vec()),
            ])
            .unwrap();
        assert_eq!(store.frontier_view().commit_tx_id(), tx0);
        assert_eq!(store.get_consensus(b"\x00key1").unwrap(), None);
        assert_eq!(
            store.get_consensus(b"\x01key2").unwrap(),
            Some(b"val2".to_vec())
        );
        // pv1 STILL sees key1 and NOT key2!
        assert_eq!(
            pv1.get(TableId::Consensus, b"\x00key1").unwrap(),
            Some(b"val1".to_vec())
        );
        assert_eq!(pv1.get(TableId::Consensus, b"\x01key2").unwrap(), None);
        let pfx: Vec<_> = store
            .iter_consensus_prefix(b"\x01")
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap();
        assert_eq!(
            pfx,
            vec![
                (b"\x01key2".to_vec(), b"val2".to_vec()),
                (b"\x01key3".to_vec(), b"val3".to_vec()),
            ]
        );

        // Single drain commits ALL staged consensus ops atomically with strict C1 lockstep!
        store.drain().unwrap();
        let fv1 = store.frontier_view();
        assert_eq!(fv1.commit_tx_id(), tx0 + 1);
        assert!(store.hot_cache().all_shards_at_tx(fv1.commit_tx_id()));
        assert_eq!(fv1.get(TableId::Consensus, b"\x00key1").unwrap(), None);
        assert_eq!(
            fv1.get(TableId::Consensus, b"\x01key2").unwrap(),
            Some(b"val2".to_vec())
        );

        // delete_consensus + put_consensus staged before stop() flush cleanly and persist on reopen.
        store.delete_consensus(b"\x01key2").unwrap();
        assert_eq!(store.get_consensus(b"\x01key2").unwrap(), None);
        store.put_consensus(b"\x0akeep", b"persisted").unwrap();
        store.stop().unwrap();

        assert!(matches!(
            store.get_consensus(b"\x0akeep"),
            Err(StoreError::Closed)
        ));
        assert!(matches!(
            store.put_consensus(b"\x0akeep", b"x"),
            Err(StoreError::Closed)
        ));
        drop(pv0);
        drop(pv1);
        drop(fv1);
        drop(store);

        let mut reopened = VersionedStore::open_redb(dir.path(), StoreConfig::default()).unwrap();
        assert_eq!(reopened.get_consensus(b"\x01key2").unwrap(), None);
        assert_eq!(
            reopened.get_consensus(b"\x01key3").unwrap(),
            Some(b"val3".to_vec())
        );
        assert_eq!(
            reopened.get_consensus(b"\x0akeep").unwrap(),
            Some(b"persisted".to_vec())
        );
        reopened.stop().unwrap();
    }

    #[test]
    fn pinned_staged_view_immutable_across_staging_freeze_commit_and_reopen() {
        let tmp = TempDir::new("pinned_immut");
        let cfg = StoreConfig {
            hot_cache_bytes: 256 * 4096,
            redb_cache_bytes: 4 * 1024 * 1024,
            height_log: HeightLogConfig {
                segment_max_bytes: 64 * 1024,
            },
            flush_policy: FlushPolicy {
                max_count: 3,
                max_staged_bytes: 1024 * 1024,
                max_age: Duration::from_secs(60),
            },
        };
        let mut store = VersionedStore::open_redb(&tmp.path, cfg).unwrap();
        let shared = store.shared_staged_view();

        let mut pinned = Vec::new();
        for h in 1u64..=5 {
            let mut p = Patch::new();
            p.put(b"k", format!("v{h}").as_bytes());
            p.put(&[0x03, h as u8], format!("only-{h}").as_bytes());
            if h == 4 {
                p.delete(&[0x03, 2]);
            }
            store
                .stage_momentum(MomentumCommitInput::nom_only(
                    mk_hh(h, 0x55),
                    format!("mom-{h}").into_bytes(),
                    p,
                ))
                .unwrap();
            store
                .put_consensus(&[0x00, h as u8], format!("c-{h}").as_bytes())
                .unwrap();
            pinned.push(shared.load());
        }

        // Verify ALL 5 pinned views BEFORE drain (spanning B_staging + B_frozen + base_view)!
        let verify_all = |views: &[Arc<PinnedStagedView>], rb: &RollbackCache| {
            for (idx, v) in views.iter().enumerate() {
                let h = (idx as u64) + 1;
                assert_eq!(v.frontier().height, h);
                assert_eq!(
                    v.get(TableId::NomState, b"k").unwrap(),
                    Some(format!("v{h}").into_bytes())
                );
                assert_eq!(
                    v.read_momentum(h).unwrap(),
                    Some(format!("mom-{h}").into_bytes())
                );
                assert_eq!(v.read_momentum(h + 1).unwrap(), None);
                assert!(v.read_patch(h).unwrap().is_some());
                assert!(v.read_patch(h + 1).unwrap().is_none());
                let expect_k2 = if (2..=3).contains(&h) {
                    Some(b"only-2".to_vec())
                } else {
                    None
                };
                assert_eq!(v.get(TableId::NomState, &[0x03, 2]).unwrap(), expect_k2);
                assert_eq!(
                    v.get(TableId::NomState, &[0x03, (h + 1) as u8]).unwrap(),
                    None
                );
                assert_eq!(
                    v.get(TableId::Consensus, &[0x00, h as u8]).unwrap(),
                    Some(format!("c-{h}").into_bytes())
                );
                assert_eq!(
                    v.get(TableId::Consensus, &[0x00, (h + 1) as u8]).unwrap(),
                    None
                );
                // Range scan over [0x02] MUST stop at `h`!
                let moms: Vec<_> = v
                    .prefix_iter(TableId::NomState, ENTRY_BY_HEIGHT_PREFIX)
                    .unwrap()
                    .collect::<Result<Vec<_>, _>>()
                    .unwrap();
                assert_eq!(moms.len(), h as usize);
                // Historical view at height 1 from every pinned view sees v1!
                let hv1 = v.historical_view(1, rb).unwrap();
                assert_eq!(
                    hv1.get(TableId::NomState, b"k").unwrap(),
                    Some(b"v1".to_vec())
                );
            }
        };

        verify_all(&pinned, &store.rollback_cache());

        // Drain to disk and stage height 6 — ALL 5 earlier pinned views MUST remain 100% unchanged!
        store.drain().unwrap();
        let mut p6 = Patch::new();
        p6.put(b"k", b"v6");
        store
            .stage_momentum(MomentumCommitInput::nom_only(
                mk_hh(6, 0x55),
                b"mom-6".to_vec(),
                p6,
            ))
            .unwrap();
        verify_all(&pinned, &store.rollback_cache());

        // Current tip view sees height 6 immediately!
        let tip = shared.load();
        assert_eq!(tip.frontier().height, 6);
        assert_eq!(
            tip.get(TableId::NomState, b"k").unwrap(),
            Some(b"v6".to_vec())
        );

        store.stop().unwrap();
        assert!(tip.is_closed());
        assert!(matches!(
            tip.get(TableId::NomState, b"k"),
            Err(StoreError::Closed)
        ));
    }

    #[test]
    fn momentums_are_read_past_the_hot_cache_also_over_a_pop_to() {
        let tmp = TempDir::new("hot_cache_moms");
        let mut store = VersionedStore::open_redb(&tmp.path, StoreConfig::default()).unwrap();

        for h in 1u64..=5 {
            let mut p = Patch::new();
            p.put(b"x", &h.to_be_bytes());
            p.put(&[5, h as u8], b"write-once");
            store
                .stage_momentum(MomentumCommitInput::nom_only(
                    mk_hh(h, 0x77),
                    format!("forkA-mom-{h}").into_bytes(),
                    p,
                ))
                .unwrap();
        }
        store.drain().unwrap();

        let fv = store.frontier_view();
        let cache = store.hot_cache();
        let untouched = |tx_id: u64| {
            for h in 1u64..=5 {
                let key = entry_by_height_key(h);
                assert_eq!(cache.get_for_tx(tx_id, &key), CacheLookup::Miss, "{h}");
            }
        };
        assert!(fv.get(TableId::NomState, &[5, 1]).unwrap().is_some());
        assert_eq!(cache.len(), 2, "the frontier and the one mutable key");
        for h in 1u64..=5 {
            assert_eq!(
                fv.read_momentum(h).unwrap(),
                Some(format!("forkA-mom-{h}").into_bytes())
            );
            assert_eq!(
                fv.get(TableId::NomState, &entry_by_height_key(h)).unwrap(),
                Some(format!("forkA-mom-{h}").into_bytes())
            );
        }
        untouched(fv.commit_tx_id());

        // After pop_to(2) the old pre-reorg FrontierView still has 3..=5, and the new one does not.
        store.pop_to(2).unwrap();
        for h in 1u64..=5 {
            assert_eq!(
                fv.read_momentum(h).unwrap(),
                Some(format!("forkA-mom-{h}").into_bytes())
            );
        }
        let fv_pop = store.frontier_view();
        assert!(store.hot_cache().all_shards_at_tx(fv_pop.commit_tx_id()));
        assert_eq!(fv_pop.read_momentum(3).unwrap(), None);
        untouched(fv_pop.commit_tx_id());
        assert_eq!(
            fv_pop.read_momentum(2).unwrap(),
            Some(b"forkA-mom-2".to_vec())
        );

        // Commit alternate forkB at height 3: each view has its own.
        store
            .stage_momentum(MomentumCommitInput::nom_only(
                mk_hh(3, 0x88),
                b"forkB-mom-3".to_vec(),
                Patch::new(),
            ))
            .unwrap();
        store.drain().unwrap();
        let fv_b = store.frontier_view();
        assert_eq!(
            fv_b.read_momentum(3).unwrap(),
            Some(b"forkB-mom-3".to_vec())
        );
        assert_eq!(fv.read_momentum(3).unwrap(), Some(b"forkA-mom-3".to_vec()));
        untouched(fv_b.commit_tx_id());
        store.stop().unwrap();
    }

    /// What is read and never written gets into the hot cache with the first read, there or not.
    /// A view from before the last commit takes nothing from it and puts nothing into it.
    #[test]
    fn a_view_caches_what_it_reads() {
        let tmp = TempDir::new("hot_cache_reads");
        let stage = |store: &mut VersionedStore, h: u64, key: &[u8]| {
            let mut p = Patch::new();
            p.put(key, &h.to_be_bytes());
            let input = MomentumCommitInput::nom_only(mk_hh(h, 0x77), vec![h as u8], p);
            store.stage_momentum(input).unwrap();
            store.drain().unwrap();
        };
        let mut store = VersionedStore::open_redb(&tmp.path, StoreConfig::default()).unwrap();
        stage(&mut store, 1, b"read");
        store.stop().unwrap();
        drop(store);

        let mut store = VersionedStore::open_redb(&tmp.path, StoreConfig::default()).unwrap();
        let cache = store.hot_cache();
        let first = store.frontier_view();
        let (before, entries) = (cache.stats(), cache.len());
        let read = |view: &FrontierView, key: &[u8]| view.get(TableId::NomState, key).unwrap();
        for _ in 0..3 {
            assert_eq!(read(&first, b"read"), Some(1u64.to_be_bytes().to_vec()));
            assert_eq!(read(&first, b"absent"), None);
        }
        let stats = cache.stats();
        assert_eq!(stats.misses, before.misses + 2);
        assert_eq!(cache.len(), entries + 2);
        assert_eq!(stats.hits_present, before.hits_present + 2);
        assert_eq!(stats.hits_absent, before.hits_absent + 2);

        stage(&mut store, 2, b"other");
        assert_eq!(read(&first, b"other"), None);
        assert_eq!(cache.stats().stale_tx, stats.stale_tx + 1);
        let second = store.frontier_view();
        let misses = cache.stats().misses;
        assert_eq!(read(&second, b"other"), Some(2u64.to_be_bytes().to_vec()));
        assert_eq!(cache.stats().misses, misses);
        store.stop().unwrap();
    }

    #[test]
    fn pinned_staged_historical_backward_unwind_matches_forward_fold() {
        let tmp = TempDir::new("hist_backward_unwind");
        let cfg = StoreConfig {
            hot_cache_bytes: 256 * 4096,
            redb_cache_bytes: 4 * 1024 * 1024,
            height_log: HeightLogConfig {
                segment_max_bytes: 64 * 1024,
            },
            flush_policy: FlushPolicy {
                max_count: 20,
                max_staged_bytes: 4 * 1024 * 1024,
                max_age: Duration::from_secs(60),
            },
        };
        let mut store = VersionedStore::open_redb(&tmp.path, cfg).unwrap();

        // Build ground-truth NomState map at every height 0..=12 with creates, overwrites,
        // deletes, and re-creates after deletes across durable (1..=3) + staged (4..=12).
        let mut snapshots: Vec<BTreeMap<Vec<u8>, Vec<u8>>> = vec![BTreeMap::new()];
        let mut cur: BTreeMap<Vec<u8>, Vec<u8>> = BTreeMap::new();

        for h in 1u64..=12 {
            let hh = mk_hh(h, 0x66);
            let mom = format!("mom-{h}").into_bytes();
            let mut p = Patch::new();
            // Overwrite hot key on every height.
            p.put(b"\x03hot", format!("v{h}").as_bytes());
            // Create a per-height key.
            p.put(&[0x03, b'k', h as u8], format!("born-{h}").as_bytes());
            // Delete key from h-2 when h >= 4, and re-create key 2 at h = 10!
            if h >= 4 && h % 2 == 0 {
                let del_k = [0x03, b'k', (h - 2) as u8];
                p.delete(&del_k);
                cur.remove(&del_k[..]);
            }
            if h == 10 {
                p.put(&[0x03, b'k', 2], b"reborn-10");
                cur.insert(vec![0x03, b'k', 2], b"reborn-10".to_vec());
            }
            if h == 12 {
                // Delete a key that originated in durable base_view (h=1)!
                p.delete(&[0x03, b'k', 1]);
                cur.remove(&[0x03, b'k', 1][..]);
            }

            cur.insert(b"\x03hot".to_vec(), format!("v{h}").into_bytes());
            cur.insert(vec![0x03, b'k', h as u8], format!("born-{h}").into_bytes());
            cur.insert(FRONTIER_IDENTIFIER_KEY.to_vec(), hh.serialize());
            cur.insert(
                height_by_hash_key(hh.hash).to_vec(),
                h.to_be_bytes().to_vec(),
            );
            cur.insert(entry_by_height_key(h).to_vec(), mom.clone());

            store
                .stage_momentum(MomentumCommitInput::nom_only(hh, mom, p))
                .unwrap();
            if h == 3 {
                // Make 1..=3 durable in base_view, while 4..=12 remain in B_staging!
                store.drain().unwrap();
            }
            snapshots.push(cur.clone());
        }

        // Verify heights 4..=12 are still staged above durable base_height=3.
        assert_eq!(store.durable_frontier().height, 3);
        assert_eq!(store.staged_frontier().height, 12);

        let pinned_12 = store.pinned_staged_view();
        let rb = store.rollback_cache();

        // Check EVERY height 0..=12 (durable 0..=3, forward-fold 4..=7, backward-unwind 8..=12)!
        let mut hvs = Vec::new();
        for h in 0u64..=12 {
            let hv = pinned_12.historical_view(h, &rb).unwrap();
            let expected = &snapshots[h as usize];

            // 1. Point gets on hot key, all per-height keys, frontier, and [0x02]||1..=13.
            assert_eq!(
                hv.get(TableId::NomState, b"\x03hot").unwrap(),
                expected.get(b"\x03hot".as_slice()).cloned(),
                "hot key mismatch at height {h}"
            );
            for k_idx in 1u8..=13 {
                let k = [0x03, b'k', k_idx];
                assert_eq!(
                    hv.get(TableId::NomState, &k).unwrap(),
                    expected.get(k.as_slice()).cloned(),
                    "key {k_idx} mismatch at height {h}"
                );
            }
            for mh in 1u64..=13 {
                let mk = entry_by_height_key(mh);
                assert_eq!(
                    hv.get(TableId::NomState, &mk).unwrap(),
                    expected.get(mk.as_slice()).cloned(),
                    "momentum key {mh} mismatch at height {h}"
                );
            }

            // 2. Full forward & reverse range scan MUST match ground-truth BTreeMap identically!
            let expected_vec: Vec<(Vec<u8>, Vec<u8>)> = expected
                .iter()
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect();
            let got_fwd: Vec<_> = hv
                .range(TableId::NomState, b"", b"")
                .unwrap()
                .collect::<Result<Vec<_>, _>>()
                .unwrap();
            assert_eq!(
                got_fwd, expected_vec,
                "forward range mismatch at height {h}"
            );

            let mut expected_rev = expected_vec;
            expected_rev.reverse();
            let got_rev: Vec<_> = hv
                .range(TableId::NomState, b"", b"")
                .unwrap()
                .rev()
                .collect::<Result<Vec<_>, _>>()
                .unwrap();
            assert_eq!(
                got_rev, expected_rev,
                "reverse range mismatch at height {h}"
            );
            hvs.push(hv);
        }

        // Stage height 13 mutating hot key & deleting k=2, then drain -> previously captured
        // backward-unwound HistoricalView at H-1 (11) & H (12) MUST stay 100% immutable!
        let mut p13 = Patch::new();
        p13.put(b"\x03hot", b"v13-later");
        p13.delete(&[0x03, b'k', 2]);
        store
            .stage_momentum(MomentumCommitInput::nom_only(
                mk_hh(13, 0x66),
                b"mom-13".to_vec(),
                p13,
            ))
            .unwrap();
        store.drain().unwrap();

        assert_eq!(
            hvs[11].get(TableId::NomState, b"\x03hot").unwrap(),
            Some(b"v11".to_vec())
        );
        assert_eq!(
            hvs[11].get(TableId::NomState, &[0x03, b'k', 2]).unwrap(),
            Some(b"reborn-10".to_vec())
        );
        assert_eq!(
            hvs[11].get(TableId::NomState, &[0x03, b'k', 1]).unwrap(),
            Some(b"born-1".to_vec())
        );
        assert_eq!(
            hvs[12].get(TableId::NomState, b"\x03hot").unwrap(),
            Some(b"v12".to_vec())
        );
        assert_eq!(
            hvs[12].get(TableId::NomState, &[0x03, b'k', 1]).unwrap(),
            None
        );
        assert_eq!(
            hvs[12]
                .get(TableId::NomState, &entry_by_height_key(13))
                .unwrap(),
            None
        );

        store.stop().unwrap();
    }
}
