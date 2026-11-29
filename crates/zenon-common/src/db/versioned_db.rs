//! Versioned database managers: [`MemDbManager`] (in-memory overlays + `Rebase` + `Cloneable`)
//! and [`LdbManager`] (`fjall`-backed persistent ledger store with L1/L2 rollback caches,
//! byte-budget eviction, `Pop()` cache purge, `&self compact()`, and [`MetadataStore`]).
//!
//! 1:1 port of Go `common/db/versioned_db.go` and `common/db/metadata.go` following
//! `OWNERSHIP.tsv` lines 3–5 and `PORTING.md` §2.2.

use std::collections::HashMap;
use std::num::NonZeroUsize;
use std::path::Path;
use std::sync::Arc;

use lru::LruCache;
use parking_lot::Mutex;

use crate::bytes::{join_bytes, uint64_to_bytes};
use crate::types::HashHeight;

use super::enable_delete::enable_delete;
use super::interfaces::{Db, DbError, Transaction};
use super::keys::{FRONTIER_BYTE, METADATA_BYTE, PATCH_BYTE, ROLLBACK_BYTE};
use super::leveldb::{
    new_leveldb_snapshot_raw, new_leveldb_snapshot_wrapper, new_leveldb_wrapper, FjallDb,
    FjallSnapshot, WriteBatch,
};
use super::memdb::{new_mem_db, new_mem_db_internal, MemDbRaw};
use super::merged::MergedDb;
use super::metadata::MetadataStore;
use super::patch::{append_patch_to_batch, apply_without_override, rollback_patch, Patch};
use super::skip_deleted::SkipDeletedDb;
use super::store::{get_frontier_identifier, get_identifier_by_hash, set_frontier};
use super::subdb::SubDb;

pub const L1_CACHE_SIZE: usize = 400;
pub const L2_CACHE_SIZE: usize = 16;
/// Bounds the total logical key+value payload across far rollback overlays in `l2_cache`.
pub const L2_CACHE_MAX_BYTES: usize = 32 * 1024 * 1024;
pub const MAXIMUM_CACHE_HEIGHT_DIFFERENCE: u64 = 360;

/// Versioned database interface mirroring Go's `db.Manager`.
///
/// Individual methods are internally synchronized, while writers (`add`, `pop`, `rebase`)
/// are externally serialized (in production by `chain.insert`).
pub trait Manager: Send + Sync {
    /// Returns a copy-on-write snapshot of the current frontier (`None` after `stop`).
    fn frontier(&self) -> Option<Arc<dyn Db>>;
    /// Returns a copy-on-write snapshot of the committed version `identifier` (`None` if unknown or stopped).
    fn get(&self, identifier: HashHeight) -> Option<Arc<dyn Db>>;
    /// Returns the state patch applied at `identifier` (`None` if absent or stopped).
    fn get_patch(&self, identifier: HashHeight) -> Option<Patch>;

    /// Appends `transaction` on top of the current frontier.
    fn add(&self, transaction: &mut dyn Transaction) -> Result<(), DbError>;
    /// Rolls the frontier back one version.
    fn pop(&self) -> Result<(), DbError>;
    /// Moves the stable base to `new_stable_db`, rebuilding pending overlays atomically.
    fn rebase(&self, new_stable_db: Arc<dyn Db>) -> Result<(), DbError>;

    /// Releases resources idempotently; returns `Ok(())` on any call after the first.
    fn stop(&self) -> Result<(), DbError>;
    /// Returns the human-readable backing location (`"in-memory"` or filesystem directory).
    fn location(&self) -> &str;
}

/// Implemented by managers whose uncommitted state can be cloned into an independent manager
/// sharing the same immutable stable base (`db.Cloneable`).
pub trait Cloneable: Manager {
    fn clone_manager(&self) -> Arc<dyn Manager>;
}

// ============================================================================
// MemDbManager
// ============================================================================

struct MemDbManagerInner {
    stable_db: Arc<dyn Db>,
    stable_identifier: HashHeight,
    frontier_identifier: HashHeight,
    previous: HashMap<HashHeight, HashHeight>,
    versions: HashMap<HashHeight, Arc<dyn Db>>,
    patches: HashMap<HashHeight, Patch>,
    stopped: bool,
}

/// In-memory versioned manager used by `AccountPool` for uncommitted per-account overlays.
pub struct MemDbManager {
    inner: Mutex<MemDbManagerInner>,
}

impl MemDbManager {
    /// Creates an in-memory manager rooted at the current frontier of `raw_db`
    /// (`db.NewMemDBManager`).
    pub fn new(raw_db: Arc<dyn Db>) -> Arc<Self> {
        let frontier_identifier = get_frontier_identifier(&*raw_db);
        let mut versions = HashMap::new();
        versions.insert(frontier_identifier, Arc::clone(&raw_db));
        Arc::new(Self {
            inner: Mutex::new(MemDbManagerInner {
                stable_db: raw_db,
                stable_identifier: frontier_identifier,
                frontier_identifier,
                previous: HashMap::new(),
                versions,
                patches: HashMap::new(),
                stopped: false,
            }),
        })
    }

    /// Returns an independent `Arc<MemDbManager>` sharing immutable version snapshots.
    ///
    /// Mirrors Go `common/db/versioned_db.go:152-159`: does NOT copy `stopped` (the clone
    /// starts active).
    pub fn clone_concrete(&self) -> Arc<Self> {
        let inner = self.inner.lock();
        Arc::new(Self {
            inner: Mutex::new(MemDbManagerInner {
                stable_db: Arc::clone(&inner.stable_db),
                stable_identifier: inner.stable_identifier,
                frontier_identifier: inner.frontier_identifier,
                previous: inner.previous.clone(),
                versions: inner.versions.clone(),
                patches: inner.patches.clone(),
                stopped: false,
            }),
        })
    }

    #[cfg(test)]
    pub(crate) fn version_count(&self) -> usize {
        self.inner.lock().versions.len()
    }

    #[cfg(test)]
    pub(crate) fn has_version(&self, id: &HashHeight) -> bool {
        self.inner.lock().versions.contains_key(id)
    }

    #[cfg(test)]
    pub(crate) fn previous_of(&self, id: &HashHeight) -> Option<HashHeight> {
        self.inner.lock().previous.get(id).copied()
    }

    #[cfg(test)]
    pub(crate) fn set_previous_for_test(&self, id: HashHeight, prev: HashHeight) {
        self.inner.lock().previous.insert(id, prev);
    }

    #[cfg(test)]
    pub(crate) fn version_overlay_depth(&self, id: &HashHeight) -> Option<usize> {
        self.inner
            .lock()
            .versions
            .get(id)
            .map(|d| d.overlay_depth())
    }

    #[cfg(test)]
    pub(crate) fn snapshot_state_for_test(&self) -> MemDbManagerTestSnapshot {
        let inner = self.inner.lock();
        MemDbManagerTestSnapshot {
            stable_identifier: inner.stable_identifier,
            frontier_identifier: inner.frontier_identifier,
            versions: inner
                .versions
                .iter()
                .map(|(&k, v)| (k, arc_db_addr(v)))
                .collect(),
            previous: inner.previous.clone(),
            patches: inner
                .patches
                .iter()
                .map(|(&k, v)| (k, v.dump().to_vec()))
                .collect(),
        }
    }
}

#[cfg(test)]
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct MemDbManagerTestSnapshot {
    pub(crate) stable_identifier: HashHeight,
    pub(crate) frontier_identifier: HashHeight,
    pub(crate) versions: HashMap<HashHeight, usize>,
    pub(crate) previous: HashMap<HashHeight, HashHeight>,
    pub(crate) patches: HashMap<HashHeight, Vec<u8>>,
}

/// Convenience constructor mirroring Go's `db.NewMemDBManager`.
pub fn new_mem_db_manager(raw_db: Arc<dyn Db>) -> Arc<MemDbManager> {
    MemDbManager::new(raw_db)
}

#[inline]
fn arc_db_addr(db: &Arc<dyn Db>) -> usize {
    Arc::as_ptr(db) as *const () as usize
}

impl Cloneable for MemDbManager {
    fn clone_manager(&self) -> Arc<dyn Manager> {
        self.clone_concrete()
    }
}

impl Manager for MemDbManager {
    fn frontier(&self) -> Option<Arc<dyn Db>> {
        let frontier_id = {
            let inner = self.inner.lock();
            if inner.stopped {
                return None;
            }
            inner.frontier_identifier
        };
        self.get(frontier_id)
    }

    fn get(&self, identifier: HashHeight) -> Option<Arc<dyn Db>> {
        let inner = self.inner.lock();
        if inner.stopped {
            return None;
        }
        inner.versions.get(&identifier).map(|d| d.snapshot())
    }

    fn get_patch(&self, identifier: HashHeight) -> Option<Patch> {
        let inner = self.inner.lock();
        if inner.stopped {
            return None;
        }
        inner.patches.get(&identifier).cloned()
    }

    fn add(&self, transaction: &mut dyn Transaction) -> Result<(), DbError> {
        let commits = transaction.get_commits();
        if commits.is_empty() {
            return Err(DbError::Other("transaction has no commits".into()));
        }
        let previous = commits[0].previous();
        let head = commits[commits.len() - 1].identifier();

        let (stopped, frontier_id) = {
            let inner = self.inner.lock();
            (inner.stopped, inner.frontier_identifier)
        };
        if stopped {
            return Err(DbError::Other("can't add transaction to stopped db".into()));
        }
        if previous != frontier_id {
            return Err(DbError::Other(format!(
                "can't insert identifier {head:?}. previous doesn't match with current frontier {frontier_id:?}"
            )));
        }

        let db = self
            .get(previous)
            .ok_or_else(|| DbError::Other("can't find prev".into()))?;

        let mut patch = transaction.steal_changes();

        for commit in &commits {
            let temp = new_mem_db();
            let data = commit.serialize()?;
            set_frontier(&*temp, commit.identifier(), &data)?;
            let frontier_patch = temp.changes()?;
            frontier_patch.replay(&mut patch);
            db.apply(&patch)?;
        }

        let mut inner = self.inner.lock();
        if inner.stopped {
            return Err(DbError::Other("can't add transaction to stopped db".into()));
        }
        // Re-check frontier under publication lock (`TestMemDBManagerAddRechecksFrontierAtCommit`).
        if previous != inner.frontier_identifier {
            return Err(DbError::Other(format!(
                "can't insert identifier {head:?}. previous doesn't match with current frontier {:?}",
                inner.frontier_identifier
            )));
        }

        inner.frontier_identifier = head;
        inner.previous.insert(head, previous);
        inner.versions.insert(head, Arc::clone(&db));
        inner.patches.insert(head, patch);

        for commit in &commits[..commits.len() - 1] {
            inner.versions.insert(commit.identifier(), Arc::clone(&db));
            inner.patches.insert(commit.identifier(), Patch::new());
        }

        Ok(())
    }

    fn pop(&self) -> Result<(), DbError> {
        let mut inner = self.inner.lock();
        if inner.stopped {
            return Err(DbError::Other("can't pop stopped db".into()));
        }
        if inner.stable_identifier == inner.frontier_identifier {
            return Err(DbError::Other("can't rollback stable db".into()));
        }

        let frontier_id = inner.frontier_identifier;
        let previous = *inner
            .previous
            .get(&frontier_id)
            .ok_or_else(|| DbError::Other(format!("can't find previous for {frontier_id:?}")))?;

        // Clean up intermediate batched commits sharing the popped head's DB (`TestPop_CleansBatchIntermediates`).
        if let Some(popped_db) = inner.versions.get(&frontier_id).cloned() {
            let popped_addr = arc_db_addr(&popped_db);
            let shared_ids: Vec<HashHeight> = inner
                .versions
                .iter()
                .filter_map(|(&id, ver_db)| {
                    if id != frontier_id && arc_db_addr(ver_db) == popped_addr {
                        Some(id)
                    } else {
                        None
                    }
                })
                .collect();
            for id in shared_ids {
                inner.versions.remove(&id);
                inner.patches.remove(&id);
            }
        }

        inner.previous.remove(&frontier_id);
        inner.versions.remove(&frontier_id);
        inner.patches.remove(&frontier_id);
        inner.frontier_identifier = previous;
        Ok(())
    }

    fn rebase(&self, new_stable_db: Arc<dyn Db>) -> Result<(), DbError> {
        let mut inner = self.inner.lock();
        if inner.stopped {
            return Err(DbError::Other("can't rebase stopped db".into()));
        }

        let new_stable_id = get_frontier_identifier(&*new_stable_db);
        let new_stable_height = new_stable_id.height;

        if new_stable_height < inner.stable_identifier.height {
            return Err(DbError::Other(format!(
                "rebase: new stable height {} is below current stable height {}; no mutation has occurred",
                new_stable_height, inner.stable_identifier.height
            )));
        }

        for &id in inner.versions.keys() {
            if id.height == new_stable_height && id != new_stable_id {
                return Err(DbError::Other(format!(
                    "rebase: new stable frontier {new_stable_id:?} conflicts with existing version {id:?} at same height; no mutation has occurred"
                )));
            }
        }

        if new_stable_height > inner.frontier_identifier.height
            && inner.frontier_identifier != inner.stable_identifier
            && !inner.versions.contains_key(&new_stable_id)
        {
            return Err(DbError::Other(format!(
                "rebase: new stable {new_stable_id:?} is above the frontier {:?} and is not a known version; no mutation has occurred",
                inner.frontier_identifier
            )));
        }

        struct PendingVersion {
            id: HashHeight,
            orig_db: Arc<dyn Db>,
            patch: Option<Patch>,
            prev: Option<HashHeight>,
        }

        let mut pending: Vec<PendingVersion> = inner
            .versions
            .iter()
            .filter_map(|(&id, ver_db)| {
                if id.height > new_stable_height {
                    Some(PendingVersion {
                        id,
                        orig_db: Arc::clone(ver_db),
                        patch: inner.patches.get(&id).cloned(),
                        prev: inner.previous.get(&id).copied(),
                    })
                } else {
                    None
                }
            })
            .collect();
        pending.sort_by_key(|p| p.id.height);

        // Phase 1: Validate and rebuild every pending version without mutating `inner`.
        let mut rebuilt: HashMap<HashHeight, Arc<dyn Db>> = HashMap::with_capacity(pending.len());
        let mut rebuilt_by_orig: HashMap<usize, Arc<dyn Db>> =
            HashMap::with_capacity(pending.len());
        let mut deferred_indices: Vec<usize> = Vec::new();

        for (idx, p) in pending.iter().enumerate() {
            let Some(prev) = p.prev else {
                deferred_indices.push(idx);
                continue;
            };
            let base = if prev.height <= new_stable_height {
                Arc::clone(&new_stable_db)
            } else {
                match rebuilt.get(&prev) {
                    Some(b) => Arc::clone(b),
                    None => {
                        return Err(DbError::Other(format!(
                            "rebase: pending version {:?} previous {:?} not rebuilt; no mutation has occurred",
                            p.id, prev
                        )));
                    }
                }
            };
            let new_db = base.snapshot();
            if let Some(ref patch) = p.patch {
                if let Err(err) = new_db.apply(patch) {
                    return Err(DbError::Other(format!(
                        "rebase: failed to apply patch for pending version {:?}: {err}; no mutation has occurred",
                        p.id
                    )));
                }
            }
            rebuilt.insert(p.id, Arc::clone(&new_db));
            rebuilt_by_orig.insert(arc_db_addr(&p.orig_db), new_db);
        }

        for &idx in &deferred_indices {
            let p = &pending[idx];
            if !rebuilt_by_orig.contains_key(&arc_db_addr(&p.orig_db)) {
                return Err(DbError::Other(format!(
                    "rebase: orphaned intermediate {:?} (batch head popped); no mutation has occurred",
                    p.id
                )));
            }
        }

        // Phase 2: All validation passed; mutate manager state atomically.
        if inner.frontier_identifier.height <= new_stable_height {
            inner.frontier_identifier = new_stable_id;
        }

        let to_discard: Vec<HashHeight> = inner
            .versions
            .keys()
            .copied()
            .filter(|&id| id.height <= new_stable_height && id != new_stable_id)
            .collect();
        for id in to_discard {
            inner.versions.remove(&id);
            inner.previous.remove(&id);
            inner.patches.remove(&id);
        }

        for (id, new_db) in rebuilt {
            inner.versions.insert(id, new_db);
        }
        for p in &pending {
            if let Some(prev) = p.prev {
                if prev.height <= new_stable_height {
                    inner.previous.insert(p.id, new_stable_id);
                }
            }
        }
        for &idx in &deferred_indices {
            let p = &pending[idx];
            let shared_db = Arc::clone(&rebuilt_by_orig[&arc_db_addr(&p.orig_db)]);
            inner.versions.insert(p.id, shared_db);
        }

        inner.previous.remove(&new_stable_id);
        inner.patches.remove(&new_stable_id);

        inner.stable_db = Arc::clone(&new_stable_db);
        inner.stable_identifier = new_stable_id;
        inner.versions.insert(new_stable_id, new_stable_db);
        Ok(())
    }

    fn stop(&self) -> Result<(), DbError> {
        let mut inner = self.inner.lock();
        if inner.stopped {
            return Ok(());
        }
        inner.stopped = true;
        inner.frontier_identifier = HashHeight::ZERO;
        inner.previous.clear();
        inner.versions.clear();
        inner.patches.clear();
        Ok(())
    }

    fn location(&self) -> &str {
        "in-memory"
    }
}

// ============================================================================
// LdbManager (fjall-backed persistent versioned manager)
// ============================================================================

struct RollbackCacheEntry {
    frontier: HashHeight,
    raw: Arc<MemDbRaw>,
    size: usize,
}

/// Byte-budgeted L2 rollback cache mirroring `ldbManager.l2Cache` + `l2Bytes` + `l2MaxBytes`.
struct L2RollbackCache {
    lru: LruCache<HashHeight, RollbackCacheEntry>,
    bytes: usize,
    max_bytes: usize,
}

impl L2RollbackCache {
    fn new(capacity: usize, max_bytes: usize) -> Self {
        Self {
            lru: LruCache::new(NonZeroUsize::new(capacity).expect("non-zero l2 capacity")),
            bytes: 0,
            max_bytes,
        }
    }

    fn pop(&mut self, key: &HashHeight) -> Option<RollbackCacheEntry> {
        let entry = self.lru.pop(key)?;
        self.bytes -= entry.size;
        Some(entry)
    }

    fn insert(&mut self, key: HashHeight, entry: RollbackCacheEntry) {
        if entry.size > self.max_bytes {
            return;
        }
        // Evict existing entry for the same key first if present.
        if let Some(old) = self.lru.pop(&key) {
            self.bytes -= old.size;
        }
        while self.bytes + entry.size > self.max_bytes || self.lru.len() >= self.lru.cap().get() {
            let Some((_, evicted)) = self.lru.pop_lru() else {
                break;
            };
            self.bytes -= evicted.size;
        }
        self.bytes += entry.size;
        if let Some((_, evicted)) = self.lru.push(key, entry) {
            self.bytes -= evicted.size;
        }
    }

    fn purge(&mut self) {
        self.lru.clear();
        self.bytes = 0;
    }

    #[cfg(test)]
    fn contains(&self, key: &HashHeight) -> bool {
        self.lru.contains(key)
    }

    #[cfg(test)]
    fn len(&self) -> usize {
        self.lru.len()
    }
}

type WriteHook = Arc<dyn Fn(&WriteBatch) -> Result<(), DbError> + Send + Sync>;
type RollbackPatchHook = Arc<dyn Fn(&dyn Db, &Patch) -> Result<Patch, DbError> + Send + Sync>;

struct LdbInner {
    ldb: Option<Arc<FjallDb>>,
    l1_cache: LruCache<HashHeight, RollbackCacheEntry>,
    l2_cache: L2RollbackCache,
    write_hook: Option<WriteHook>,
    write_sync_hook: Option<WriteHook>,
    rollback_patch_hook: Option<RollbackPatchHook>,
    stopped: bool,
}

/// Persistent versioned database manager backed by `fjall` (`db.ldbManager`).
///
/// Follows `OWNERSHIP.tsv` line 4:
/// - Frontier live state lives under prefix `0x55` (`full_delete = false`).
/// - Per-height patches live under `0x66 || be_u64(height)`.
/// - Per-height rollback inverses live under `0x77 || be_u64(height)`.
/// - Node-local metadata lives under `0x6d || key` (synced with `PersistMode::SyncAll`).
/// - `pop()` purges both `l1_cache` and `l2_cache` (and resets `l2_bytes`).
/// - `compact(&self)` runs full-range compaction without holding `changes` across compaction I/O.
pub struct LdbManager {
    location: String,
    changes: Mutex<LdbInner>,
}

impl LdbManager {
    /// Opens or creates the persistent versioned database in `dir` (`db.NewLevelDBManager`).
    pub fn open(dir: impl AsRef<Path>) -> Result<Arc<Self>, DbError> {
        let dir_path = dir.as_ref();
        let ldb = FjallDb::open(dir_path)?;
        Ok(Self::from_fjall_db(
            dir_path.to_string_lossy().into_owned(),
            ldb,
        ))
    }

    /// Wraps an already-open [`FjallDb`] in an [`LdbManager`].
    pub fn from_fjall_db(location: String, ldb: Arc<FjallDb>) -> Arc<Self> {
        Arc::new(Self {
            location,
            changes: Mutex::new(LdbInner {
                ldb: Some(ldb),
                l1_cache: LruCache::new(NonZeroUsize::new(L1_CACHE_SIZE).expect("non-zero l1")),
                l2_cache: L2RollbackCache::new(L2_CACHE_SIZE, L2_CACHE_MAX_BYTES),
                write_hook: None,
                write_sync_hook: None,
                rollback_patch_hook: None,
                stopped: false,
            }),
        })
    }

    /// Runs a full-range compaction on the backing `fjall` store without holding the
    /// `changes` mutex across compaction I/O (`PORTING.md` §2.2 & PR #344).
    pub fn compact(&self) -> Result<(), DbError> {
        let ldb = {
            let inner = self.changes.lock();
            if inner.stopped {
                return Err(DbError::Closed);
            }
            inner.ldb.clone().ok_or(DbError::Closed)?
        };
        ldb.compact()
    }

    /// Returns a clone of the underlying [`FjallDb`] handle if not stopped.
    pub fn raw_handle(&self) -> Option<Arc<FjallDb>> {
        let inner = self.changes.lock();
        if inner.stopped {
            return None;
        }
        inner.ldb.clone()
    }

    fn get_rollback_from_snapshot(snapshot: &FjallSnapshot, height: u64) -> Option<Patch> {
        let key = join_bytes(&[ROLLBACK_BYTE, &uint64_to_bytes(height)]);
        let value = match snapshot.get(&key) {
            Ok(v) => v,
            Err(DbError::NotFound) => return None,
            Err(e) => panic!("failed reading rollback patch at height {height}: {e}"),
        };
        let patch = Patch::from_dump(&value)
            .unwrap_or_else(|e| panic!("corrupt rollback patch at height {height}: {e}"));
        Some(patch)
    }

    #[cfg(test)]
    pub(crate) fn set_write_hook(&self, hook: Option<WriteHook>) {
        self.changes.lock().write_hook = hook;
    }

    #[cfg(test)]
    pub(crate) fn set_write_sync_hook(&self, hook: Option<WriteHook>) {
        self.changes.lock().write_sync_hook = hook;
    }

    #[cfg(test)]
    pub(crate) fn set_rollback_patch_hook(&self, hook: Option<RollbackPatchHook>) {
        self.changes.lock().rollback_patch_hook = hook;
    }

    #[cfg(test)]
    pub(crate) fn set_l2_max_bytes(&self, max_bytes: usize) {
        self.changes.lock().l2_cache.max_bytes = max_bytes;
    }

    #[cfg(test)]
    pub(crate) fn l1_contains(&self, id: &HashHeight) -> bool {
        self.changes.lock().l1_cache.contains(id)
    }

    #[cfg(test)]
    pub(crate) fn l2_contains(&self, id: &HashHeight) -> bool {
        self.changes.lock().l2_cache.contains(id)
    }

    #[cfg(test)]
    pub(crate) fn l2_bytes(&self) -> usize {
        self.changes.lock().l2_cache.bytes
    }

    #[cfg(test)]
    pub(crate) fn l2_len(&self) -> usize {
        self.changes.lock().l2_cache.len()
    }

    #[cfg(test)]
    pub(crate) fn l2_purge(&self) {
        self.changes.lock().l2_cache.purge();
    }

    #[cfg(test)]
    pub(crate) fn l2_entry_size(&self, id: &HashHeight) -> Option<usize> {
        self.changes.lock().l2_cache.lru.peek(id).map(|e| e.size)
    }

    #[cfg(test)]
    pub(crate) fn l2_resident_actual_bytes(&self) -> usize {
        let inner = self.changes.lock();
        let mut total = 0;
        for (_, entry) in inner.l2_cache.lru.iter() {
            let actual = entry.raw.size();
            assert_eq!(
                entry.size, actual,
                "l2 entry recorded size {} != memdb size {}",
                entry.size, actual
            );
            total += actual;
        }
        total
    }

    #[cfg(test)]
    pub(crate) fn get_rollback(&self, height: u64) -> Option<Patch> {
        let inner = self.changes.lock();
        if inner.stopped {
            return None;
        }
        let ldb = inner.ldb.as_ref()?;
        let snapshot = ldb
            .snapshot()
            .unwrap_or_else(|e| panic!("failed to take snapshot: {e}"));
        Self::get_rollback_from_snapshot(&snapshot, height)
    }
}

/// Convenience constructor mirroring Go's `db.NewLevelDBManager`.
pub fn new_leveldb_manager(dir: impl AsRef<Path>) -> Result<Arc<LdbManager>, DbError> {
    LdbManager::open(dir)
}

impl MetadataStore for LdbManager {
    fn get_metadata(&self, key: &[u8]) -> Result<Option<Vec<u8>>, DbError> {
        let inner = self.changes.lock();
        if inner.stopped {
            return Err(DbError::Other("can't read metadata from stopped db".into()));
        }
        let ldb = inner.ldb.as_ref().ok_or(DbError::Closed)?;
        match ldb.get(&join_bytes(&[METADATA_BYTE, key])) {
            Ok(val) => Ok(Some(val)),
            Err(DbError::NotFound) => Ok(None),
            Err(e) => Err(DbError::Other(format!(
                "read metadata {:?}: {e}",
                String::from_utf8_lossy(key)
            ))),
        }
    }

    fn put_metadata(&self, key: &[u8], value: &[u8]) -> Result<(), DbError> {
        let inner = self.changes.lock();
        if inner.stopped {
            return Err(DbError::Other("can't write metadata to stopped db".into()));
        }
        let ldb = inner.ldb.as_ref().ok_or(DbError::Closed)?;
        let mut batch = WriteBatch::new();
        batch.put(join_bytes(&[METADATA_BYTE, key]), value.to_vec());
        let res = if let Some(ref hook) = inner.write_sync_hook {
            hook(&batch)
        } else {
            ldb.write_batch(&batch, true)
        };
        res.map_err(|e| {
            DbError::Other(format!(
                "write metadata {:?}: {e}",
                String::from_utf8_lossy(key)
            ))
        })
    }
}

impl Manager for LdbManager {
    fn frontier(&self) -> Option<Arc<dyn Db>> {
        let inner = self.changes.lock();
        if inner.stopped {
            return None;
        }
        let ldb = inner.ldb.as_ref()?;
        let snapshot = ldb.snapshot().ok()?;
        Some(new_leveldb_snapshot_wrapper(snapshot).subset(FRONTIER_BYTE))
    }

    fn get(&self, identifier: HashHeight) -> Option<Arc<dyn Db>> {
        let mut inner = self.changes.lock();
        if inner.stopped {
            return None;
        }
        if identifier.is_zero() {
            return Some(new_mem_db());
        }

        let ldb = inner.ldb.as_ref()?;
        let snapshot = ldb
            .snapshot()
            .unwrap_or_else(|e| panic!("failed to take snapshot: {e}"));

        let frontier = new_leveldb_snapshot_wrapper(snapshot.clone()).subset(FRONTIER_BYTE);
        let frontier_identifier = get_frontier_identifier(&*frontier);
        if identifier == frontier_identifier {
            return Some(frontier);
        }

        let true_identifier = match get_identifier_by_hash(&*frontier, identifier.hash) {
            Ok(id) => id,
            Err(DbError::NotFound) => return None,
            Err(e) => panic!("failed to read identifier by hash: {e}"),
        };
        if true_identifier != identifier {
            return None;
        }

        // Detach any cached overlay before mutating it in place so an interrupted rollback
        // replay (e.g., a recovered panic) cannot leave a grown overlay under a stale size.
        let (to_identifier, raw_changes) = if let Some(entry) = inner.l1_cache.pop(&identifier) {
            (entry.frontier, entry.raw)
        } else if let Some(entry) = inner.l2_cache.pop(&identifier) {
            (entry.frontier, entry.raw)
        } else {
            (identifier, new_mem_db_internal())
        };

        for h in (to_identifier.height + 1)..=frontier_identifier.height {
            let rollback = Self::get_rollback_from_snapshot(&snapshot, h)
                .unwrap_or_else(|| panic!("missing rollback patch at height {h}"));
            apply_without_override(&*raw_changes, &rollback)
                .unwrap_or_else(|e| panic!("apply_without_override failed at height {h}: {e}"));
        }

        let size = raw_changes.size();
        let entry = RollbackCacheEntry {
            frontier: frontier_identifier,
            raw: Arc::clone(&raw_changes),
            size,
        };

        if identifier.height.abs_diff(frontier_identifier.height) < MAXIMUM_CACHE_HEIGHT_DIFFERENCE
        {
            inner.l1_cache.put(identifier, entry);
        } else {
            inner.l2_cache.insert(identifier, entry);
        }

        let u = MergedDb::new(vec![
            new_mem_db_internal(),
            SkipDeletedDb::new(MergedDb::new(vec![
                raw_changes,
                SubDb::new(FRONTIER_BYTE, new_leveldb_snapshot_raw(snapshot)),
            ])),
        ]);
        Some(enable_delete(u, false))
    }

    fn get_patch(&self, identifier: HashHeight) -> Option<Patch> {
        let inner = self.changes.lock();
        if inner.stopped {
            return None;
        }
        let ldb = inner.ldb.as_ref()?;
        let snapshot = ldb
            .snapshot()
            .unwrap_or_else(|e| panic!("failed to take snapshot: {e}"));
        let key = join_bytes(&[PATCH_BYTE, &uint64_to_bytes(identifier.height)]);
        let value = match snapshot.get(&key) {
            Ok(v) => v,
            Err(DbError::NotFound) => return None,
            Err(e) => panic!("failed reading patch at height {}: {e}", identifier.height),
        };
        let patch = Patch::from_dump(&value)
            .unwrap_or_else(|e| panic!("corrupt patch at height {}: {e}", identifier.height));
        Some(patch)
    }

    fn add(&self, transaction: &mut dyn Transaction) -> Result<(), DbError> {
        let commits = transaction.get_commits();
        if commits.is_empty() {
            return Err(DbError::Other("transaction has no commits".into()));
        }
        let previous = commits[0].previous();
        let identifier = commits[commits.len() - 1].identifier();

        let prev_db = self
            .get(previous)
            .ok_or_else(|| DbError::Other("can't find prev".into()))?;

        let mut patch = transaction.steal_changes();

        for commit in &commits {
            let temp = new_mem_db();
            let data = commit.serialize()?;
            set_frontier(&*temp, commit.identifier(), &data)?;
            let frontier_patch = temp.changes()?;
            frontier_patch.replay(&mut patch);
        }

        let rb_hook = self.changes.lock().rollback_patch_hook.clone();
        let rb_patch = match rb_hook {
            Some(hook) => hook(&*prev_db, &patch)?,
            None => rollback_patch(&*prev_db, &patch)?,
        };

        let mut batch = WriteBatch::new();
        batch.put(
            join_bytes(&[PATCH_BYTE, &uint64_to_bytes(identifier.height)]),
            patch.dump().to_vec(),
        );
        batch.put(
            join_bytes(&[ROLLBACK_BYTE, &uint64_to_bytes(identifier.height)]),
            rb_patch.dump().to_vec(),
        );
        append_patch_to_batch(&mut batch, FRONTIER_BYTE, &patch, false);

        let inner = self.changes.lock();
        if inner.stopped {
            return Err(DbError::Other("can't add transaction to stopped db".into()));
        }
        let ldb = inner.ldb.as_ref().ok_or(DbError::Closed)?;

        // Compare against the live disk frontier.
        let live_frontier = new_leveldb_wrapper(Arc::clone(ldb)).subset(FRONTIER_BYTE);
        let frontier_identifier = get_frontier_identifier(&*live_frontier);
        if previous != frontier_identifier {
            return Err(DbError::Other(format!(
                "can't insert identifier {identifier:?}. previous {previous:?} doesn't match with current frontier {frontier_identifier:?}"
            )));
        }

        if let Some(ref hook) = inner.write_hook {
            hook(&batch)
        } else {
            ldb.write_batch(&batch, false)
        }
    }

    fn pop(&self) -> Result<(), DbError> {
        let mut inner = self.changes.lock();
        if inner.stopped {
            return Err(DbError::Other("can't pop stopped db".into()));
        }
        let ldb = inner.ldb.as_ref().ok_or(DbError::Closed)?;

        let live_frontier = new_leveldb_wrapper(Arc::clone(ldb)).subset(FRONTIER_BYTE);
        let frontier_identifier = get_frontier_identifier(&*live_frontier);

        let rollback_key =
            join_bytes(&[ROLLBACK_BYTE, &uint64_to_bytes(frontier_identifier.height)]);
        let rollback_data = ldb.get(&rollback_key)?;
        let rb_patch = Patch::from_dump(&rollback_data)?;

        let mut batch = WriteBatch::new();
        append_patch_to_batch(&mut batch, FRONTIER_BYTE, &rb_patch, false);
        batch.delete(join_bytes(&[
            PATCH_BYTE,
            &uint64_to_bytes(frontier_identifier.height),
        ]));
        batch.delete(rollback_key);

        if let Some(ref hook) = inner.write_hook {
            hook(&batch)?;
        } else {
            ldb.write_batch(&batch, false)?;
        }

        // Purge BOTH L1 and L2 rollback caches so future Adds at popped heights cannot
        // serve stale cached overlays (`TestLevelDBManagerPopInvalidatesRollbackCaches`).
        inner.l1_cache.clear();
        inner.l2_cache.purge();
        Ok(())
    }

    fn rebase(&self, _new_stable_db: Arc<dyn Db>) -> Result<(), DbError> {
        // LdbManager IS the stable store; no-op.
        Ok(())
    }

    fn stop(&self) -> Result<(), DbError> {
        let mut inner = self.changes.lock();
        if inner.stopped {
            return Ok(());
        }
        inner.l1_cache.clear();
        inner.l2_cache.purge();
        let err = match inner.ldb.take() {
            Some(ldb) => ldb.close(),
            None => Ok(()),
        };
        inner.stopped = true;
        err
    }

    fn location(&self) -> &str {
        &self.location
    }
}
