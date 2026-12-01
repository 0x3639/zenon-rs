//! Pure-Rust LSM on-disk storage backend implemented on `fjall` (`PORTING.md` §2.2).
//!
//! 1:1 behavioral port of Go `common/db/leveldb.go`, providing:
//! - [`FjallDb`]: thread-safe `Send + Sync` LSM handle with atomic batches (`Buffer` vs `SyncAll`),
//!   concurrent MVCC snapshots, bidirectional prefix iterators (`next`/`prev`/`last`), lock-free
//!   `&self` [`FjallDb::compact`], and explicit close semantics returning [`DbError::Closed`].
//! - [`FjallSnapshot`]: point-in-time MVCC snapshot (`Send + Sync`, automatically released on `Drop`).
//! - [`WriteBatch`]: atomic batch of raw puts/deletes.
//! - Wrapper constructors [`new_leveldb`], [`new_leveldb_wrapper`],
//!   [`new_leveldb_wrapper_with_full_delete`], and [`new_leveldb_snapshot_wrapper`].

use std::fs::{File, OpenOptions};
use std::ops::Bound;
use std::path::Path;
#[cfg(test)]
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Weak};

use fjall::config::{PartitioningPolicy, PinningPolicy};
use fjall::{Database, Keyspace, KeyspaceCreateOptions, PersistMode, Readable};
use fs2::FileExt;
use parking_lot::{Mutex, RwLock};

use super::enable_delete::enable_delete;
use super::interfaces::{Db, DbError, RawDb, StorageIterator};
use super::memdb::{new_mem_db_internal, prefix_upper_bound};
use super::merged::MergedDb;
use super::patch::Patch;

const DEFAULT_KEYSPACE_NAME: &str = "default";
/// Distinct from `fjall 3`'s internal `<dir>/lock` file so case-insensitive filesystems
/// (macOS APFS / Windows) never collide with `fjall`'s own lockfile.
const ZENON_LOCK_FILE_NAME: &str = "ZENON.LOCK";
/// Maximum raw key byte length accepted by `fjall` / `lsm-tree` (`u16::MAX` = 65535;
/// 0-byte keys and >= 65536-byte keys panic / corrupt the WAL journal inside `fjall`).
const MAX_RAW_KEY_LEN: usize = u16::MAX as usize;

static CLOSED_DB_ERROR: DbError = DbError::Closed;

type SnapshotSlot = RwLock<Option<(fjall::Snapshot, Keyspace)>>;
type SnapshotCell = Arc<SnapshotSlot>;

#[inline]
fn validate_raw_key(key: &[u8]) -> Result<(), DbError> {
    if key.is_empty() {
        return Err(DbError::Other(
            "fjall key must not be empty (valid length: 1..=65535 bytes)".into(),
        ));
    }
    if key.len() > MAX_RAW_KEY_LEN {
        return Err(DbError::Other(format!(
            "fjall key length {} exceeds maximum {} bytes",
            key.len(),
            MAX_RAW_KEY_LEN
        )));
    }
    Ok(())
}

/// Returns the open-files cache capacity for consensus/cache DBs, matching Go `common/db/leveldb.go`.
pub const fn consensus_open_files_cache_capacity() -> usize {
    #[cfg(target_os = "macos")]
    {
        20
    }
    #[cfg(not(target_os = "macos"))]
    {
        200
    }
}

/// Returns the open-files cache capacity for main ledger DBs, matching Go `common/db/versioned_db.go`.
pub const fn ledger_open_files_cache_capacity() -> usize {
    #[cfg(target_os = "macos")]
    {
        100
    }
    #[cfg(not(target_os = "macos"))]
    {
        200
    }
}

/// Atomic raw write batch applied to a [`FjallDb`].
#[derive(Clone, Debug, Default)]
pub struct WriteBatch {
    ops: Vec<WriteOp>,
}

#[derive(Clone, Debug)]
enum WriteOp {
    Put { key: Vec<u8>, value: Vec<u8> },
    Delete { key: Vec<u8> },
}

impl WriteBatch {
    /// Creates an empty write batch.
    pub fn new() -> Self {
        Self::default()
    }

    /// Appends a raw `Put(key, value)` operation.
    pub fn put(&mut self, key: Vec<u8>, value: Vec<u8>) {
        self.ops.push(WriteOp::Put { key, value });
    }

    /// Appends a raw `Delete(key)` operation.
    pub fn delete(&mut self, key: Vec<u8>) {
        self.ops.push(WriteOp::Delete { key });
    }

    /// Number of operations in this batch.
    pub fn len(&self) -> usize {
        self.ops.len()
    }

    /// Returns `true` if the batch has no operations.
    pub fn is_empty(&self) -> bool {
        self.ops.is_empty()
    }
}

struct SnapshotRevoker(Mutex<Vec<Weak<SnapshotSlot>>>);

impl SnapshotRevoker {
    fn new() -> Self {
        Self(Mutex::new(Vec::new()))
    }

    fn track(&self, cell: &SnapshotCell) {
        let mut tracked = self.0.lock();
        tracked.retain(|w| w.strong_count() > 0);
        tracked.push(Arc::downgrade(cell));
    }

    fn revoke_all(&self) {
        let tracked = std::mem::take(&mut *self.0.lock());
        for weak in tracked {
            if let Some(cell) = weak.upgrade() {
                let taken = cell.write().take();
                drop(taken);
            }
        }
    }

    #[cfg(test)]
    fn live_count(&self) -> usize {
        let mut tracked = self.0.lock();
        tracked.retain(|w| w.strong_count() > 0);
        tracked.len()
    }
}

impl Drop for SnapshotRevoker {
    fn drop(&mut self) {
        self.revoke_all();
    }
}

struct LockFileGuard(File);

impl Drop for LockFileGuard {
    fn drop(&mut self) {
        let _ = FileExt::unlock(&self.0);
    }
}

struct FjallOpenState {
    // Field drop order is declaration order:
    // 1. `snapshots` revokes all live `SnapshotCell` handles so no view/iterator retains fjall.
    // 2. `keyspace` drops.
    // 3. `database` stops background workers and releases fjall's `<dir>/lock`.
    // 4. `lock_file` unlocks and closes `<dir>/ZENON.LOCK`.
    snapshots: SnapshotRevoker,
    keyspace: Keyspace,
    database: Database,
    _lock_file: LockFileGuard,
}

/// Thread-safe pure-Rust LSM database handle backed by `fjall` 3.
///
/// Holds an exclusive OS file lock on `<dir>/ZENON.LOCK` via `fs2` (in addition to `fjall 3`'s
/// built-in `<dir>/lock`, providing immediate non-blocking rejection matching `goleveldb`'s `LOCK`
/// contract) for the open lifetime of the database. Operations take a shared read lock on
/// `state`; [`FjallDb::close`] takes an exclusive write lock, revokes all live snapshot cells so
/// stale views/iterators return [`DbError::Closed`] and release `fjall` immediately, persists and
/// drops the database, and unlocks the lock file.
pub struct FjallDb {
    state: RwLock<Option<FjallOpenState>>,
    #[cfg(test)]
    sync_batch_count: AtomicU64,
}

/// Block cache size for the main ledger (`nom`) DB (lazy-allocated via `quick_cache`).
const LEDGER_CACHE_BYTES: u64 = 256 * 1024 * 1024;
/// Block cache size for consensus/cache DBs (lazy-allocated via `quick_cache`).
const CONSENSUS_CACHE_BYTES: u64 = 64 * 1024 * 1024;
/// Block cache size for small auxiliary DBs (peerstore/discovery).
const AUX_CACHE_BYTES: u64 = 32 * 1024 * 1024;

fn default_worker_threads(max_threads: usize) -> usize {
    std::thread::available_parallelism()
        .map(usize::from)
        .unwrap_or(1)
        .clamp(1, max_threads.max(1))
}

impl FjallDb {
    fn open_with_options(
        dir: impl AsRef<Path>,
        max_open_files: usize,
        cache_bytes: u64,
        worker_threads: usize,
        pin_metadata_blocks: bool,
    ) -> Result<Arc<Self>, DbError> {
        let dir_path = dir.as_ref();
        std::fs::create_dir_all(dir_path).map_err(|e| {
            DbError::Other(format!(
                "create database directory {}: {e}",
                dir_path.display()
            ))
        })?;
        let lock_path = dir_path.join(ZENON_LOCK_FILE_NAME);
        let lock_file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&lock_path)
            .map_err(|e| DbError::Other(format!("open lock file {}: {e}", lock_path.display())))?;
        lock_file.try_lock_exclusive().map_err(|e| {
            DbError::Other(format!(
                "database directory {} is already locked: {e}",
                dir_path.display()
            ))
        })?;

        let database = Database::builder(dir_path)
            .cache_size(cache_bytes)
            .max_cached_files(Some(max_open_files.max(10)))
            .worker_threads(worker_threads.max(1))
            .open()?;
        let keyspace = database.keyspace(DEFAULT_KEYSPACE_NAME, move || {
            let opts = KeyspaceCreateOptions::default();
            if pin_metadata_blocks {
                // Pin index and bloom filter blocks across L0..L3 (and top-level indexes at L4+)
                // so hot point lookups avoid repeated disk `pread` + `xxh3` checksum verification
                // on uncached index/filter blocks, matching `goleveldb`'s table-cache behavior.
                opts.index_block_pinning_policy(PinningPolicy::all(true))
                    .filter_block_pinning_policy(PinningPolicy::all(true))
                    .index_block_partitioning_policy(PartitioningPolicy::new([
                        false, false, false, false, true,
                    ]))
                    .filter_block_partitioning_policy(PartitioningPolicy::new([
                        false, false, false, false, true,
                    ]))
            } else {
                opts
            }
        })?;
        Ok(Arc::new(Self {
            state: RwLock::new(Some(FjallOpenState {
                snapshots: SnapshotRevoker::new(),
                keyspace,
                database,
                _lock_file: LockFileGuard(lock_file),
            })),
            #[cfg(test)]
            sync_batch_count: AtomicU64::new(0),
        }))
    }

    /// Opens or creates a `fjall` database at `dir` with the specified open-file limit,
    /// acquiring an exclusive OS lock on `<dir>/ZENON.LOCK` before opening `fjall`.
    pub fn open_with_max_open_files(
        dir: impl AsRef<Path>,
        max_open_files: usize,
    ) -> Result<Arc<Self>, DbError> {
        Self::open_with_options(dir, max_open_files, AUX_CACHE_BYTES, 1, false)
    }

    /// Opens or creates a `fjall` database at `dir` with default ledger file-handle limits,
    /// block cache, compaction workers, and pinned index/filter blocks.
    pub fn open(dir: impl AsRef<Path>) -> Result<Arc<Self>, DbError> {
        Self::open_with_options(
            dir,
            ledger_open_files_cache_capacity(),
            LEDGER_CACHE_BYTES,
            default_worker_threads(4),
            true,
        )
    }

    /// Opens or creates a `fjall` database at `dir` with consensus/cache limits.
    pub fn open_consensus(dir: impl AsRef<Path>) -> Result<Arc<Self>, DbError> {
        Self::open_with_options(
            dir,
            consensus_open_files_cache_capacity(),
            CONSENSUS_CACHE_BYTES,
            default_worker_threads(2),
            true,
        )
    }

    /// Reads the raw value for `key` at the last published batch watermark
    /// (`database.snapshot()`), preventing torn reads of in-flight `WriteBatch` commits.
    /// Returns [`DbError::NotFound`] if absent or [`DbError::Closed`] if closed.
    pub fn get(&self, key: &[u8]) -> Result<Vec<u8>, DbError> {
        let guard = self.state.read();
        let st = guard.as_ref().ok_or(DbError::Closed)?;
        if key.is_empty() || key.len() > MAX_RAW_KEY_LEN {
            return Err(DbError::NotFound);
        }
        let snap = st.database.snapshot();
        match snap.get(&st.keyspace, key)? {
            Some(val) => Ok(val.to_vec()),
            None => Err(DbError::NotFound),
        }
    }

    /// Returns `true` if `key` exists at the last published batch watermark (`database.snapshot()`).
    pub fn has(&self, key: &[u8]) -> Result<bool, DbError> {
        let guard = self.state.read();
        let st = guard.as_ref().ok_or(DbError::Closed)?;
        if key.is_empty() || key.len() > MAX_RAW_KEY_LEN {
            return Ok(false);
        }
        let snap = st.database.snapshot();
        Ok(snap.contains_key(&st.keyspace, key)?)
    }

    /// Inserts a raw `(key, value)` pair (`key.len()` must be in `1..=65535`).
    pub fn put(&self, key: &[u8], value: &[u8]) -> Result<(), DbError> {
        let guard = self.state.read();
        let st = guard.as_ref().ok_or(DbError::Closed)?;
        validate_raw_key(key)?;
        st.keyspace.insert(key, value)?;
        Ok(())
    }

    /// Removes a raw `key` (`key.len()` must be in `1..=65535`).
    pub fn delete(&self, key: &[u8]) -> Result<(), DbError> {
        let guard = self.state.read();
        let st = guard.as_ref().ok_or(DbError::Closed)?;
        validate_raw_key(key)?;
        st.keyspace.remove(key)?;
        Ok(())
    }

    /// Commits `batch` atomically with `PersistMode::SyncAll` when `sync == true` or
    /// `PersistMode::Buffer` when `sync == false`.
    ///
    /// Validates every key length (`1..=65535`) before touching `fjall` so invalid keys
    /// cannot panic or corrupt the WAL journal.
    pub fn write_batch(&self, batch: &WriteBatch, sync: bool) -> Result<(), DbError> {
        let guard = self.state.read();
        let st = guard.as_ref().ok_or(DbError::Closed)?;
        for op in &batch.ops {
            let key = match op {
                WriteOp::Put { key, .. } | WriteOp::Delete { key } => key.as_slice(),
            };
            validate_raw_key(key)?;
        }
        let durability = if sync {
            PersistMode::SyncAll
        } else {
            PersistMode::Buffer
        };
        let mut fjall_batch = st.database.batch().durability(Some(durability));
        for op in &batch.ops {
            match op {
                WriteOp::Put { key, value } => {
                    fjall_batch.insert(&st.keyspace, key.as_slice(), value.as_slice());
                }
                WriteOp::Delete { key } => {
                    fjall_batch.remove(&st.keyspace, key.as_slice());
                }
            }
        }
        fjall_batch.commit()?;
        #[cfg(test)]
        if sync {
            self.sync_batch_count.fetch_add(1, Ordering::SeqCst);
        }
        Ok(())
    }

    /// Captures a point-in-time MVCC snapshot pinned strictly to the published sequence
    /// watermark (`database.snapshot()`), guaranteeing atomic, immutable views that never
    /// observe torn or in-flight `WriteBatch` commits.
    ///
    /// Tracked in `FjallOpenState::snapshots` so [`FjallDb::close`] revokes all outstanding
    /// snapshots before dropping `fjall::Database`, releasing `<dir>/lock` immediately.
    pub fn snapshot(&self) -> Result<FjallSnapshot, DbError> {
        let guard = self.state.read();
        let st = guard.as_ref().ok_or(DbError::Closed)?;
        let cell: SnapshotCell = Arc::new(RwLock::new(Some((
            st.database.snapshot(),
            st.keyspace.clone(),
        ))));
        st.snapshots.track(&cell);
        Ok(FjallSnapshot { cell })
    }

    /// Flushes the active memtable and runs a full-range major compaction without requiring
    /// `&mut self` (PR #344 / `PORTING.md` §2.2).
    ///
    /// Holds only the shared read lock on `state`, so concurrent reads/writes/snapshots are
    /// unblocked while [`FjallDb::close`] waits for compaction to complete.
    pub fn compact(&self) -> Result<(), DbError> {
        let guard = self.state.read();
        let st = guard.as_ref().ok_or(DbError::Closed)?;
        st.keyspace.rotate_memtable_and_wait()?;
        st.keyspace.major_compact()?;
        Ok(())
    }

    /// Flushes and closes the database, revoking all live snapshots and releasing both
    /// `fjall`'s `<dir>/lock` and the exclusive `<dir>/ZENON.LOCK` file.
    ///
    /// Returns [`DbError::Closed`] if already closed (matching Go `leveldb.DB.Close()`).
    pub fn close(&self) -> Result<(), DbError> {
        let mut guard = self.state.write();
        let Some(st) = guard.take() else {
            return Err(DbError::Closed);
        };
        st.snapshots.revoke_all();
        let persist_res = st.database.persist(PersistMode::SyncAll);
        // Drops fields in declaration order: snapshots -> keyspace -> database -> _lock_file.
        drop(st);
        persist_res.map_err(DbError::from)
    }

    /// Returns `true` if [`FjallDb::close`] has been called.
    pub fn is_closed(&self) -> bool {
        self.state.read().is_none()
    }

    /// Creates a raw prefix iterator over a point-in-time snapshot of the current DB state.
    pub fn new_raw_iterator(&self, prefix: &[u8]) -> Box<dyn StorageIterator> {
        match self.snapshot() {
            Ok(snap) => Box::new(FjallIterator::new(snap, prefix)),
            Err(e) => Box::new(FjallIterator::with_error(e)),
        }
    }

    #[cfg(test)]
    pub(crate) fn table_count(&self) -> usize {
        self.state
            .read()
            .as_ref()
            .map_or(0, |st| st.keyspace.table_count())
    }

    #[cfg(test)]
    pub(crate) fn sync_batch_count(&self) -> u64 {
        self.sync_batch_count.load(Ordering::SeqCst)
    }

    #[cfg(test)]
    pub(crate) fn live_snapshot_count(&self) -> usize {
        self.state
            .read()
            .as_ref()
            .map_or(0, |st| st.snapshots.live_count())
    }
}

/// Point-in-time MVCC snapshot of a [`FjallDb`].
///
/// Cloning shares the underlying tracked `SnapshotCell`; when the parent [`FjallDb::close`]
/// runs, the cell is cleared so `fjall`'s `SnapshotNonce` and `Keyspace` drop immediately and
/// any subsequent read returns [`DbError::Closed`].
#[derive(Clone)]
pub struct FjallSnapshot {
    cell: SnapshotCell,
}

impl FjallSnapshot {
    /// Returns `true` if the parent [`FjallDb`] has been closed and revoked this snapshot.
    pub(crate) fn is_closed(&self) -> bool {
        self.cell.read().is_none()
    }

    /// Reads the raw value for `key` at the snapshot's sequence number.
    pub fn get(&self, key: &[u8]) -> Result<Vec<u8>, DbError> {
        let guard = self.cell.read();
        let (snap, ks) = guard.as_ref().ok_or(DbError::Closed)?;
        if key.is_empty() || key.len() > MAX_RAW_KEY_LEN {
            return Err(DbError::NotFound);
        }
        match snap.get(ks, key)? {
            Some(val) => Ok(val.to_vec()),
            None => Err(DbError::NotFound),
        }
    }

    /// Returns `true` if `key` exists in the snapshot.
    pub fn has(&self, key: &[u8]) -> Result<bool, DbError> {
        let guard = self.cell.read();
        let (snap, ks) = guard.as_ref().ok_or(DbError::Closed)?;
        if key.is_empty() || key.len() > MAX_RAW_KEY_LEN {
            return Ok(false);
        }
        Ok(snap.contains_key(ks, key)?)
    }

    /// Creates a bidirectional prefix iterator over this snapshot.
    pub fn new_raw_iterator(&self, prefix: &[u8]) -> Box<dyn StorageIterator> {
        Box::new(FjallIterator::new(self.clone(), prefix))
    }
}

/// Initial and maximum streaming window sizes in [`FjallIterator`].
/// Starting small avoids copying 256 KV pairs on single-entry lookups (such as `last()` for
/// frontier queries) while ramping up geometrically to `ITER_MAX_CHUNK_SIZE` on full scans.
const ITER_INITIAL_CHUNK_SIZE: usize = 4;
const ITER_MAX_CHUNK_SIZE: usize = 256;

#[derive(Clone, Copy, PartialEq, Eq)]
enum ChunkDir {
    Forward,
    Reverse,
}

enum FjallIterPos {
    BeforeFirst,
    Positioned { key: Vec<u8>, value: Vec<u8> },
    AfterLast,
    Released,
}

/// Bidirectional, `Send` prefix iterator backed by [`FjallSnapshot`].
///
/// Streams forward (`next`) and reverse (`last` + `prev`) in bounded chunks so memory stays
/// O(1) and `last()` seeks directly to the end of the prefix in O(log N) time. Matches
/// `goleveldb` SOI/EOI boundary semantics: `prev()` past the first key moves to `BeforeFirst`
/// (recoverable via `next()`), and `next()` past the last key moves to `AfterLast`
/// (recoverable via `prev()`).
struct FjallIterator {
    snapshot: Option<FjallSnapshot>,
    prefix: Vec<u8>,
    pos: FjallIterPos,
    /// Remaining buffered entries in the current travel direction (popped from the back in O(1)).
    buf: Vec<(Vec<u8>, Vec<u8>)>,
    buf_dir: Option<ChunkDir>,
    buf_hit_end: bool,
    chunk_size: usize,
    err: Option<DbError>,
}

impl FjallIterator {
    fn new(snapshot: FjallSnapshot, prefix: &[u8]) -> Self {
        Self {
            snapshot: Some(snapshot),
            prefix: prefix.to_vec(),
            pos: FjallIterPos::BeforeFirst,
            buf: Vec::new(),
            buf_dir: None,
            buf_hit_end: false,
            chunk_size: ITER_INITIAL_CHUNK_SIZE,
            err: None,
        }
    }

    fn with_error(err: DbError) -> Self {
        Self {
            snapshot: None,
            prefix: Vec::new(),
            pos: FjallIterPos::Released,
            buf: Vec::new(),
            buf_dir: None,
            buf_hit_end: true,
            chunk_size: ITER_INITIAL_CHUNK_SIZE,
            err: Some(err),
        }
    }

    fn lower_bound(&self) -> Bound<Vec<u8>> {
        if self.prefix.is_empty() {
            Bound::Unbounded
        } else {
            Bound::Included(self.prefix.clone())
        }
    }

    fn upper_bound(&self) -> Bound<Vec<u8>> {
        prefix_upper_bound(&self.prefix)
    }

    fn fill_chunk(
        &mut self,
        dir: ChunkDir,
        lower: Bound<Vec<u8>>,
        upper: Bound<Vec<u8>>,
        limit: usize,
    ) -> bool {
        let Some(ref snap) = self.snapshot else {
            self.pos = FjallIterPos::Released;
            return false;
        };

        let guard = snap.cell.read();
        let Some((ref fj_snap, ref ks)) = *guard else {
            self.buf.clear();
            self.buf_dir = None;
            self.err = Some(DbError::Closed);
            self.pos = FjallIterPos::Released;
            return false;
        };

        self.buf.clear();
        self.buf_dir = Some(dir);
        self.buf_hit_end = false;

        if self.prefix.len() > MAX_RAW_KEY_LEN {
            self.buf_dir = None;
            self.buf_hit_end = true;
            self.pos = match dir {
                ChunkDir::Forward => FjallIterPos::AfterLast,
                ChunkDir::Reverse => FjallIterPos::BeforeFirst,
            };
            return false;
        }

        let limit = limit.max(1);
        let mut raw_chunk = Vec::with_capacity(limit);
        let range = fj_snap.range(ks, (lower, upper));
        let mut hit_err: Option<DbError> = None;

        match dir {
            ChunkDir::Forward => {
                for guard in range.take(limit) {
                    match guard.into_inner() {
                        Ok((k, v)) => raw_chunk.push((k.to_vec(), v.to_vec())),
                        Err(e) => {
                            hit_err = Some(DbError::Fjall(e));
                            break;
                        }
                    }
                }
            }
            ChunkDir::Reverse => {
                for guard in range.rev().take(limit) {
                    match guard.into_inner() {
                        Ok((k, v)) => raw_chunk.push((k.to_vec(), v.to_vec())),
                        Err(e) => {
                            hit_err = Some(DbError::Fjall(e));
                            break;
                        }
                    }
                }
            }
        }

        drop(guard);

        if let Some(e) = hit_err {
            self.err = Some(e);
            self.buf_dir = None;
            self.pos = FjallIterPos::Released;
            return false;
        }

        if raw_chunk.len() < limit {
            self.buf_hit_end = true;
        }

        // Reverse so `pop()` yields entries in iteration order in O(1).
        raw_chunk.reverse();
        self.buf = raw_chunk;

        match self.buf.pop() {
            Some((key, value)) => {
                self.pos = FjallIterPos::Positioned { key, value };
                true
            }
            None => {
                self.buf_dir = None;
                self.pos = match dir {
                    ChunkDir::Forward => FjallIterPos::AfterLast,
                    ChunkDir::Reverse => FjallIterPos::BeforeFirst,
                };
                false
            }
        }
    }

    fn next_limit_for(&mut self, dir: ChunkDir) -> usize {
        if self.buf_dir == Some(dir) {
            let limit = self.chunk_size;
            self.chunk_size = (self.chunk_size * 4).min(ITER_MAX_CHUNK_SIZE);
            limit
        } else {
            self.chunk_size = (ITER_INITIAL_CHUNK_SIZE * 4).min(ITER_MAX_CHUNK_SIZE);
            ITER_INITIAL_CHUNK_SIZE
        }
    }

    fn check_not_closed(&mut self) -> bool {
        if self.err.is_some() || self.snapshot.is_none() {
            return false;
        }
        if self.snapshot.as_ref().is_some_and(FjallSnapshot::is_closed) {
            self.buf.clear();
            self.buf_dir = None;
            self.err = Some(DbError::Closed);
            self.pos = FjallIterPos::Released;
            return false;
        }
        true
    }
}

impl StorageIterator for FjallIterator {
    fn next(&mut self) -> bool {
        if !self.check_not_closed() {
            return false;
        }

        if self.buf_dir == Some(ChunkDir::Forward) {
            if let Some((key, value)) = self.buf.pop() {
                self.pos = FjallIterPos::Positioned { key, value };
                return true;
            }
            if self.buf_hit_end {
                self.buf_dir = None;
                self.pos = FjallIterPos::AfterLast;
                return false;
            }
        }

        let lower = match &self.pos {
            FjallIterPos::BeforeFirst => self.lower_bound(),
            FjallIterPos::Positioned { key, .. } => Bound::Excluded(key.clone()),
            FjallIterPos::AfterLast | FjallIterPos::Released => return false,
        };
        let upper = self.upper_bound();
        let limit = self.next_limit_for(ChunkDir::Forward);
        self.fill_chunk(ChunkDir::Forward, lower, upper, limit)
    }

    fn prev(&mut self) -> bool {
        if !self.check_not_closed() {
            return false;
        }

        if self.buf_dir == Some(ChunkDir::Reverse) {
            if let Some((key, value)) = self.buf.pop() {
                self.pos = FjallIterPos::Positioned { key, value };
                return true;
            }
            if self.buf_hit_end {
                self.buf_dir = None;
                self.pos = FjallIterPos::BeforeFirst;
                return false;
            }
        }

        let upper = match &self.pos {
            FjallIterPos::Positioned { key, .. } => Bound::Excluded(key.clone()),
            FjallIterPos::AfterLast => self.upper_bound(),
            FjallIterPos::BeforeFirst | FjallIterPos::Released => return false,
        };
        let lower = self.lower_bound();
        let limit = self.next_limit_for(ChunkDir::Reverse);
        self.fill_chunk(ChunkDir::Reverse, lower, upper, limit)
    }

    fn last(&mut self) -> bool {
        if !self.check_not_closed() {
            return false;
        }
        if matches!(self.pos, FjallIterPos::Released) {
            return false;
        }
        let lower = self.lower_bound();
        let upper = self.upper_bound();
        self.chunk_size = ITER_INITIAL_CHUNK_SIZE;
        if self.fill_chunk(ChunkDir::Reverse, lower, upper, 1) {
            true
        } else {
            if self.err.is_none() {
                self.pos = FjallIterPos::AfterLast;
            }
            false
        }
    }

    fn key(&self) -> Option<&[u8]> {
        if self.err.is_some() || self.snapshot.as_ref().is_none_or(FjallSnapshot::is_closed) {
            return None;
        }
        match &self.pos {
            FjallIterPos::Positioned { key, .. } => Some(key.as_slice()),
            _ => None,
        }
    }

    fn value(&self) -> Option<&[u8]> {
        if self.err.is_some() || self.snapshot.as_ref().is_none_or(FjallSnapshot::is_closed) {
            return None;
        }
        match &self.pos {
            FjallIterPos::Positioned { value, .. } => Some(value.as_slice()),
            _ => None,
        }
    }

    fn error(&self) -> Option<&DbError> {
        if let Some(ref e) = self.err {
            return Some(e);
        }
        if self.snapshot.as_ref().is_some_and(FjallSnapshot::is_closed) {
            return Some(&CLOSED_DB_ERROR);
        }
        None
    }

    fn release(&mut self) {
        self.buf.clear();
        self.buf_dir = None;
        self.snapshot = None;
        self.pos = FjallIterPos::Released;
    }
}

struct FjallRoRaw {
    snapshot: FjallSnapshot,
}

impl RawDb for FjallRoRaw {
    fn get(&self, key: &[u8]) -> Result<Vec<u8>, DbError> {
        self.snapshot.get(key)
    }

    fn has(&self, key: &[u8]) -> Result<bool, DbError> {
        self.snapshot.has(key)
    }

    fn put(&self, _key: &[u8], _value: &[u8]) -> Result<(), DbError> {
        Err(DbError::Unsupported(
            "put on read-only snapshot wrapper".into(),
        ))
    }

    fn delete(&self, _key: &[u8]) -> Result<(), DbError> {
        Err(DbError::Unsupported(
            "delete on read-only snapshot wrapper".into(),
        ))
    }

    fn new_iterator(&self, prefix: &[u8]) -> Box<dyn StorageIterator> {
        self.snapshot.new_raw_iterator(prefix)
    }

    fn changes_internal(&self, _prefix: &[u8]) -> Result<Patch, DbError> {
        Err(DbError::Unsupported(
            "changes on read-only snapshot wrapper".into(),
        ))
    }
}

struct FjallRwRaw {
    db: Arc<FjallDb>,
}

impl RawDb for FjallRwRaw {
    fn get(&self, key: &[u8]) -> Result<Vec<u8>, DbError> {
        self.db.get(key)
    }

    fn has(&self, key: &[u8]) -> Result<bool, DbError> {
        self.db.has(key)
    }

    fn put(&self, key: &[u8], value: &[u8]) -> Result<(), DbError> {
        self.db.put(key, value)
    }

    fn delete(&self, key: &[u8]) -> Result<(), DbError> {
        self.db.delete(key)
    }

    fn new_iterator(&self, prefix: &[u8]) -> Box<dyn StorageIterator> {
        self.db.new_raw_iterator(prefix)
    }

    fn changes_internal(&self, _prefix: &[u8]) -> Result<Patch, DbError> {
        Err(DbError::Unsupported(
            "changes on raw on-disk DB wrapper".into(),
        ))
    }
}

pub(crate) fn new_leveldb_snapshot_raw(snapshot: FjallSnapshot) -> Arc<dyn RawDb> {
    MergedDb::new(vec![
        new_mem_db_internal(),
        Arc::new(FjallRoRaw { snapshot }),
    ])
}

/// Exposes a point-in-time [`FjallSnapshot`] as a copy-on-write [`Db`] (`db.NewLevelDBSnapshotWrapper`).
///
/// Reads fall through to the frozen snapshot; writes land in an in-memory overlay and never
/// touch the underlying database, and `changes()` reports those overlay writes.
pub fn new_leveldb_snapshot_wrapper(snapshot: FjallSnapshot) -> Arc<dyn Db> {
    enable_delete(new_leveldb_snapshot_raw(snapshot), false)
}

/// Exposes an open [`FjallDb`] handle as a tombstone-mode [`Db`] (`full_delete = false`;
/// `db.NewLevelDBWrapper`).
pub fn new_leveldb_wrapper(db: Arc<FjallDb>) -> Arc<dyn Db> {
    enable_delete(Arc::new(FjallRwRaw { db }), false)
}

/// Exposes an open [`FjallDb`] handle as a physical-delete [`Db`] (`full_delete = true`;
/// `db.NewLevelDBWrapperWithFullDelete`), used by `chain/cache/storage`.
pub fn new_leveldb_wrapper_with_full_delete(db: Arc<FjallDb>) -> Arc<dyn Db> {
    enable_delete(Arc::new(FjallRwRaw { db }), true)
}

/// Opens (or creates) an on-disk `fjall` database at `dirname` using consensus open-file
/// limits and returns both its [`Db`] wrapper and raw [`Arc<FjallDb>`] handle
/// (`db.NewLevelDB`).
pub fn new_leveldb(dirname: impl AsRef<Path>) -> Result<(Arc<dyn Db>, Arc<FjallDb>), DbError> {
    let db = FjallDb::open_consensus(dirname)?;
    let wrapped = new_leveldb_wrapper(Arc::clone(&db));
    Ok((wrapped, db))
}
