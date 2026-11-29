//! Versioned cache database manager (`CacheManager`, `CacheDbManager`) with PR #344 safe
//! concurrent compaction (`lifecycle` RwLock -> `changes` Mutex).
//!
//! 1:1 port of Go `chain/cache/storage/db.go`.

use std::path::Path;
use std::sync::Arc;

use parking_lot::{Mutex, RwLock};
use zenon_common::bytes::{join_bytes, uint64_to_bytes};
use zenon_common::db::{
    append_patch_to_batch, new_leveldb_wrapper, new_leveldb_wrapper_with_full_delete, new_mem_db,
    rollback_patch, Db, DbError, FjallDb, Patch, WriteBatch,
};
use zenon_common::errors::deal_with_err;
use zenon_common::logs::targets;
use zenon_common::types::{deserialize_hash_height, HashHeight, TypeError};

use super::keys::{FRONTIER_IDENTIFIER_KEY, ROLLBACK_BYTE, ROLLBACK_CACHE_SIZE, STORAGE_BYTE};

/// Errors returned by [`CacheManager`] and [`read_frontier_identifier`].
#[derive(Debug, thiserror::Error)]
pub enum CacheStorageError {
    /// Cache manager has been stopped (`storage.ErrCacheStopped`).
    #[error("{}", if .0.is_empty() { "cache manager is stopped".to_string() } else { format!("cache manager is stopped: {}", .0) })]
    Stopped(String),
    /// Underlying storage error (including [`DbError::Closed`]).
    #[error(transparent)]
    Db(#[from] DbError),
    /// Protobuf / type deserialization error.
    #[error(transparent)]
    Type(#[from] TypeError),
    /// General storage diagnostic error.
    #[error("{0}")]
    Other(String),
}

impl CacheStorageError {
    /// Creates a stopped sentinel error with no extra cause suffix.
    #[inline]
    pub fn stopped() -> Self {
        Self::Stopped(String::new())
    }

    /// Reports whether this error is the stopped sentinel (`errors.Is(err, ErrCacheStopped)`).
    #[inline]
    pub fn is_stopped(&self) -> bool {
        matches!(self, Self::Stopped(_))
    }

    /// Reports whether this error wraps [`DbError::Closed`] (`errors.Is(err, leveldb.ErrClosed)`).
    #[inline]
    pub fn is_closed(&self) -> bool {
        matches!(self, Self::Db(DbError::Closed))
    }
}

/// Versioned cache database interface (`storage.CacheManager`).
pub trait CacheManager: Send + Sync {
    /// Returns the live cache keyspace (`0x55`) as a [`Db`], or `None` after [`Self::stop`].
    fn db(&self) -> Option<Arc<dyn Db>>;

    /// Applies `patch` at `identifier`, updates the frontier key, records the rollback inverse,
    /// and evicts the rollback inverse `100` heights behind.
    fn add(&self, identifier: HashHeight, patch: Patch) -> Result<(), CacheStorageError>;

    /// Undoes the frontier momentum using its stored rollback patch (`full_delete = true`).
    fn pop(&self) -> Result<(), CacheStorageError>;

    /// Runs a full-range compaction of the backing LSM store without holding `changes` across
    /// compaction I/O (PR #344). Returns `DbError::Closed` after [`Self::stop`].
    fn compact(&self) -> Result<(), CacheStorageError>;

    /// Releases the backing database handle idempotently.
    fn stop(&self) -> Result<(), CacheStorageError>;
}

/// Reads the frontier momentum identifier stored in cache DB `db`, returning
/// [`HashHeight::ZERO`] for an empty cache (`storage.ReadFrontierIdentifier`).
///
/// Maps [`DbError::Closed`] to [`CacheStorageError::Stopped`] with the closed-handle cause
/// preserved in the message; logs and returns all other storage or decoding errors.
pub fn read_frontier_identifier(db: &dyn Db) -> Result<HashHeight, CacheStorageError> {
    let data = match db.get(FRONTIER_IDENTIFIER_KEY) {
        Ok(d) => d,
        Err(DbError::NotFound) => return Ok(HashHeight::ZERO),
        Err(DbError::Closed) => {
            return Err(CacheStorageError::Stopped(DbError::Closed.to_string()));
        }
        Err(e) => {
            tracing::error!(
                target: targets::CHAIN,
                store = "cache/storage",
                key = ?FRONTIER_IDENTIFIER_KEY,
                err = %e,
                "failed to read frontier identifier"
            );
            return Err(CacheStorageError::Db(e));
        }
    };
    deserialize_hash_height(&data).map_err(|e| {
        tracing::error!(
            target: targets::CHAIN,
            store = "cache/storage",
            key = ?FRONTIER_IDENTIFIER_KEY,
            err = %e,
            "failed to deserialize frontier identifier"
        );
        CacheStorageError::Type(e)
    })
}

/// Panicking variant of [`read_frontier_identifier`] (`storage.GetFrontierIdentifier`).
pub fn get_frontier_identifier(db: &dyn Db) -> HashHeight {
    deal_with_err(read_frontier_identifier(db))
}

#[cfg(test)]
type WriteHook = Arc<dyn Fn(&WriteBatch) -> Result<(), CacheStorageError> + Send + Sync>;
#[cfg(test)]
type RollbackPatchHook = Arc<dyn Fn(&dyn Db, &Patch) -> Result<Patch, DbError> + Send + Sync>;
#[cfg(test)]
type CompactHook = Arc<dyn Fn() -> Result<(), CacheStorageError> + Send + Sync>;

struct CacheDbInner {
    ldb: Option<Arc<FjallDb>>,
    stopped: bool,
    #[cfg(test)]
    write_hook: Option<WriteHook>,
    #[cfg(test)]
    rollback_patch_hook: Option<RollbackPatchHook>,
    #[cfg(test)]
    compact_hook: Option<CompactHook>,
}

/// Persistent `fjall`-backed [`CacheManager`] (`storage.cacheManager`).
///
/// Follows `OWNERSHIP.tsv` line 13 & PR #344 strictly:
/// - **STRICT LOCK ORDER**: ALWAYS acquire `lifecycle` BEFORE `changes`.
/// - `compact()` takes `lifecycle.read()`, checks `!stopped` under a brief `changes` lock,
///   clones the `Arc<FjallDb>` handle, drops `changes`, and runs `ldb.compact()` while holding
///   ONLY `lifecycle.read()`.
/// - `stop()` takes `lifecycle.write()`, then `changes`, preventing close while compaction is
///   in flight.
/// - Prefix `0x55` uses `full_delete = true`.
pub struct CacheDbManager {
    lifecycle: RwLock<()>,
    changes: Mutex<CacheDbInner>,
}

impl CacheDbManager {
    /// Opens or creates the cache database at `<data_dir>/cache` (`storage.NewCacheDBManager`).
    pub fn open(data_dir: impl AsRef<Path>) -> Result<Arc<Self>, CacheStorageError> {
        let cache_path = data_dir.as_ref().join("cache");
        let ldb = FjallDb::open_consensus(&cache_path).map_err(|e| {
            CacheStorageError::Other(format!(
                "open cache database at {}: {e}",
                cache_path.display()
            ))
        })?;
        Ok(Self::from_fjall_db(ldb))
    }

    /// Wraps an already-opened [`FjallDb`] in a [`CacheDbManager`].
    pub fn from_fjall_db(ldb: Arc<FjallDb>) -> Arc<Self> {
        Arc::new(Self {
            lifecycle: RwLock::new(()),
            changes: Mutex::new(CacheDbInner {
                ldb: Some(ldb),
                stopped: false,
                #[cfg(test)]
                write_hook: None,
                #[cfg(test)]
                rollback_patch_hook: None,
                #[cfg(test)]
                compact_hook: None,
            }),
        })
    }

    fn get_rollback(ldb: &FjallDb, height: u64) -> Result<Patch, CacheStorageError> {
        let snapshot = ldb.snapshot()?;
        let value = snapshot.get(&join_bytes(&[ROLLBACK_BYTE, &uint64_to_bytes(height)]))?;
        let patch = Patch::from_dump(&value)?;
        Ok(patch)
    }

    #[cfg(test)]
    pub(crate) fn raw_ldb(&self) -> Option<Arc<FjallDb>> {
        self.changes.lock().ldb.clone()
    }

    #[cfg(test)]
    pub(crate) fn set_write_hook(&self, hook: Option<WriteHook>) {
        self.changes.lock().write_hook = hook;
    }

    #[cfg(test)]
    pub(crate) fn set_rollback_patch_hook(&self, hook: Option<RollbackPatchHook>) {
        self.changes.lock().rollback_patch_hook = hook;
    }

    #[cfg(test)]
    pub(crate) fn set_compact_hook(&self, hook: Option<CompactHook>) {
        self.changes.lock().compact_hook = hook;
    }
}

/// Convenience constructor returning `Arc<dyn CacheManager>` (`storage.NewCacheDBManager`).
pub fn new_cache_db_manager(
    data_dir: impl AsRef<Path>,
) -> Result<Arc<dyn CacheManager>, CacheStorageError> {
    Ok(CacheDbManager::open(data_dir)?)
}

impl CacheManager for CacheDbManager {
    fn db(&self) -> Option<Arc<dyn Db>> {
        let inner = self.changes.lock();
        if inner.stopped {
            return None;
        }
        let ldb = inner.ldb.as_ref()?;
        Some(new_leveldb_wrapper(Arc::clone(ldb)).subset(STORAGE_BYTE))
    }

    fn add(&self, identifier: HashHeight, mut patch: Patch) -> Result<(), CacheStorageError> {
        let temp = new_mem_db();
        temp.put(FRONTIER_IDENTIFIER_KEY, &identifier.serialize())?;
        let frontier_patch = temp.changes()?;
        frontier_patch.replay(&mut patch);

        let inner = self.changes.lock();
        if inner.stopped {
            return Err(CacheStorageError::Db(DbError::Closed));
        }
        let ldb = inner.ldb.as_ref().ok_or(DbError::Closed)?;

        let live_view = new_leveldb_wrapper_with_full_delete(Arc::clone(ldb)).subset(STORAGE_BYTE);
        #[cfg(test)]
        let rb_patch = match inner.rollback_patch_hook {
            Some(ref hook) => hook(&*live_view, &patch)?,
            None => rollback_patch(&*live_view, &patch)?,
        };
        #[cfg(not(test))]
        let rb_patch = rollback_patch(&*live_view, &patch)?;

        let mut batch = WriteBatch::new();
        batch.put(
            join_bytes(&[ROLLBACK_BYTE, &uint64_to_bytes(identifier.height)]),
            rb_patch.dump().to_vec(),
        );
        if identifier.height > ROLLBACK_CACHE_SIZE as u64 {
            batch.delete(join_bytes(&[
                ROLLBACK_BYTE,
                &uint64_to_bytes(identifier.height - ROLLBACK_CACHE_SIZE as u64),
            ]));
        }
        append_patch_to_batch(&mut batch, STORAGE_BYTE, &patch, true);

        #[cfg(test)]
        if let Some(ref hook) = inner.write_hook {
            return hook(&batch);
        }
        ldb.write_batch(&batch, false)?;
        Ok(())
    }

    fn compact(&self) -> Result<(), CacheStorageError> {
        let _life = self.lifecycle.read();

        #[cfg(test)]
        let (ldb, compact_hook) = {
            let inner = self.changes.lock();
            if inner.stopped {
                return Err(CacheStorageError::Db(DbError::Closed));
            }
            let ldb = inner.ldb.clone().ok_or(DbError::Closed)?;
            let hook = inner.compact_hook.clone();
            (ldb, hook)
        };
        #[cfg(not(test))]
        let ldb = {
            let inner = self.changes.lock();
            if inner.stopped {
                return Err(CacheStorageError::Db(DbError::Closed));
            }
            inner.ldb.clone().ok_or(DbError::Closed)?
        };

        // `changes` is dropped before running compaction I/O (PR #344).
        #[cfg(test)]
        if let Some(hook) = compact_hook {
            return hook();
        }
        ldb.compact()?;
        Ok(())
    }

    fn pop(&self) -> Result<(), CacheStorageError> {
        let inner = self.changes.lock();
        if inner.stopped {
            return Err(CacheStorageError::Db(DbError::Closed));
        }
        let ldb = inner.ldb.as_ref().ok_or(DbError::Closed)?;

        let frontier_identifier =
            get_frontier_identifier(&*new_leveldb_wrapper(Arc::clone(ldb)).subset(STORAGE_BYTE));
        let rb_patch = Self::get_rollback(ldb, frontier_identifier.height)?;

        let mut batch = WriteBatch::new();
        append_patch_to_batch(&mut batch, STORAGE_BYTE, &rb_patch, true);
        batch.delete(join_bytes(&[
            ROLLBACK_BYTE,
            &uint64_to_bytes(frontier_identifier.height),
        ]));

        #[cfg(test)]
        if let Some(ref hook) = inner.write_hook {
            return hook(&batch);
        }
        ldb.write_batch(&batch, false)?;
        Ok(())
    }

    fn stop(&self) -> Result<(), CacheStorageError> {
        let _life = self.lifecycle.write();
        let mut inner = self.changes.lock();
        if inner.stopped {
            return Ok(());
        }
        let err = match inner.ldb.take() {
            Some(ldb) => ldb.close(),
            None => Ok(()),
        };
        inner.stopped = true;
        err.map_err(CacheStorageError::from)
    }
}

#[cfg(test)]
mod tests {
    use std::panic::{catch_unwind, AssertUnwindSafe};
    use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
    use std::sync::mpsc;
    use std::thread;
    use std::time::Duration;

    use zenon_common::db::{debug_db, StorageIterator};
    use zenon_common::errors::{expect_string, format_panic_payload};
    use zenon_common::types::Hash;

    use super::*;

    fn mock_patch(value: &[u8]) -> Patch {
        let mut patch = Patch::new();
        patch.put(value, value);
        patch
    }

    fn mock_identifier(height: u64) -> HashHeight {
        HashHeight::new(Hash::new(height.to_string().as_bytes()), height)
    }

    #[test]
    fn add_write_failure_is_atomic() {
        let dir = tempfile::tempdir().unwrap();
        let m = CacheDbManager::open(dir.path()).unwrap();

        m.add(mock_identifier(1), mock_patch(&[1])).unwrap();
        let before_id = get_frontier_identifier(&*m.db().unwrap());
        let before_dump = debug_db(&*m.db().unwrap());

        m.set_write_hook(Some(Arc::new(|_| {
            Err(CacheStorageError::Other("write failed".into()))
        })));

        let err = m.add(mock_identifier(2), mock_patch(&[2])).unwrap_err();
        assert!(err.to_string().contains("write failed"));
        assert_eq!(get_frontier_identifier(&*m.db().unwrap()), before_id);
        expect_string(&debug_db(&*m.db().unwrap()), &before_dump);

        let has_rb = m
            .raw_ldb()
            .unwrap()
            .has(&join_bytes(&[ROLLBACK_BYTE, &uint64_to_bytes(2)]))
            .unwrap();
        assert!(!has_rb);
        m.stop().unwrap();
    }

    #[test]
    fn pop_write_failure_is_atomic() {
        let dir = tempfile::tempdir().unwrap();
        let m = CacheDbManager::open(dir.path()).unwrap();

        m.add(mock_identifier(1), mock_patch(&[1])).unwrap();
        m.add(mock_identifier(2), mock_patch(&[2])).unwrap();
        let before_id = get_frontier_identifier(&*m.db().unwrap());
        let before_dump = debug_db(&*m.db().unwrap());

        m.set_write_hook(Some(Arc::new(|_| {
            Err(CacheStorageError::Other("write failed".into()))
        })));

        let err = m.pop().unwrap_err();
        assert!(err.to_string().contains("write failed"));
        assert_eq!(get_frontier_identifier(&*m.db().unwrap()), before_id);
        expect_string(&debug_db(&*m.db().unwrap()), &before_dump);

        let has_rb = m
            .raw_ldb()
            .unwrap()
            .has(&join_bytes(&[ROLLBACK_BYTE, &uint64_to_bytes(2)]))
            .unwrap();
        assert!(has_rb);
        m.stop().unwrap();
    }

    #[test]
    fn pop_exact_go_hex_parity() {
        let dir = tempfile::tempdir().unwrap();
        let m = CacheDbManager::open(dir.path()).unwrap();

        for i in 1u8..=10 {
            m.add(mock_identifier(u64::from(i)), mock_patch(&[i]))
                .unwrap();
        }

        expect_string(
            &debug_db(&*m.db().unwrap()),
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

        for _ in 0..5 {
            m.pop().unwrap();
        }

        assert_eq!(
            get_frontier_identifier(&*m.db().unwrap()),
            mock_identifier(5)
        );
        expect_string(
            &debug_db(&*m.db().unwrap()),
            "
00 - 0a220a2086bc56fc56af4c3cde021282f6b727ee9f90dd636e0b0c712a85d416c75e652d1005
01 - 01
02 - 02
03 - 03
04 - 04
05 - 05
",
        );
        m.stop().unwrap();
    }

    #[test]
    fn stop_is_idempotent_and_reopenable() {
        let dir = tempfile::tempdir().unwrap();
        let m = CacheDbManager::open(dir.path()).unwrap();
        m.add(mock_identifier(1), mock_patch(&[1])).unwrap();
        m.stop().unwrap();

        let reopened = FjallDb::open_consensus(dir.path().join("cache")).unwrap();
        m.stop().unwrap();
        assert!(m.db().is_none());
        reopened.close().unwrap();
    }

    #[test]
    fn stop_after_failed_close_marks_stopped() {
        let dir = tempfile::tempdir().unwrap();
        let m = CacheDbManager::open(dir.path()).unwrap();
        m.raw_ldb().unwrap().close().unwrap();

        let err = m.stop().unwrap_err();
        assert!(err.is_closed(), "expected Closed, got {err:?}");
        m.stop().unwrap();
        assert!(m.db().is_none());
    }

    #[test]
    fn get_frontier_identifier_corrupted_panics() {
        let mem = new_mem_db();
        mem.put(FRONTIER_IDENTIFIER_KEY, &[0xff, 0xfe, 0xfd])
            .unwrap();
        assert!(catch_unwind(AssertUnwindSafe(|| get_frontier_identifier(&*mem))).is_err());
    }

    #[test]
    fn get_frontier_identifier_read_error_panics_with_closed() {
        let dir = tempfile::tempdir().unwrap();
        let m = CacheDbManager::open(dir.path()).unwrap();
        let raw = m.raw_ldb().unwrap();
        raw.close().unwrap();
        let ldb = new_leveldb_wrapper(raw);

        let res = catch_unwind(AssertUnwindSafe(|| get_frontier_identifier(&*ldb)));
        let msg = format_panic_payload(&*res.expect_err("expected panic"));
        assert!(msg.contains("closed"), "got: {msg}");
    }

    struct FailingGetDb {
        inner: Arc<dyn Db>,
        key: Vec<u8>,
        msg: String,
    }

    impl Db for FailingGetDb {
        fn get(&self, key: &[u8]) -> Result<Vec<u8>, DbError> {
            if key == self.key.as_slice() {
                return Err(DbError::Other(self.msg.clone()));
            }
            self.inner.get(key)
        }
        fn has(&self, key: &[u8]) -> Result<bool, DbError> {
            self.inner.has(key)
        }
        fn put(&self, key: &[u8], value: &[u8]) -> Result<(), DbError> {
            self.inner.put(key, value)
        }
        fn delete(&self, key: &[u8]) -> Result<(), DbError> {
            self.inner.delete(key)
        }
        fn new_iterator(&self, prefix: &[u8]) -> Box<dyn StorageIterator> {
            self.inner.new_iterator(prefix)
        }
        fn subset(&self, prefix: &[u8]) -> Arc<dyn Db> {
            self.inner.subset(prefix)
        }
        fn apply(&self, patch: &Patch) -> Result<(), DbError> {
            self.inner.apply(patch)
        }
        fn changes(&self) -> Result<Patch, DbError> {
            self.inner.changes()
        }
        fn snapshot(&self) -> Arc<dyn Db> {
            self.inner.snapshot()
        }
    }

    #[test]
    fn add_inverse_read_failure_writes_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let m = CacheDbManager::open(dir.path()).unwrap();
        m.add(mock_identifier(1), mock_patch(&[1])).unwrap();

        let before = get_frontier_identifier(&*m.db().unwrap());
        let before_dump = debug_db(&*m.db().unwrap());
        let attempt = || {
            let mut p = Patch::new();
            p.put(&[1], &[9]);
            p.put(&[2], &[2]);
            p
        };

        let writes = Arc::new(AtomicI32::new(0));
        let writes_c = Arc::clone(&writes);
        let raw_for_write = m.raw_ldb().unwrap();
        m.set_write_hook(Some(Arc::new(move |b| {
            writes_c.fetch_add(1, Ordering::SeqCst);
            raw_for_write.write_batch(b, false)?;
            Ok(())
        })));
        m.set_rollback_patch_hook(Some(Arc::new(|d, p| {
            let wrapper = FailingGetDb {
                inner: d.snapshot(),
                key: vec![1],
                msg: "injected read failure".into(),
            };
            rollback_patch(&wrapper, p)
        })));

        let err = m.add(mock_identifier(2), attempt()).unwrap_err();
        assert!(err.to_string().contains("injected read failure"));
        assert_eq!(writes.load(Ordering::SeqCst), 0);
        assert_eq!(get_frontier_identifier(&*m.db().unwrap()), before);
        expect_string(&debug_db(&*m.db().unwrap()), &before_dump);
        assert!(!m
            .raw_ldb()
            .unwrap()
            .has(&join_bytes(&[ROLLBACK_BYTE, &uint64_to_bytes(2)]))
            .unwrap());

        // Control: restoring normal rollbackPatch succeeds and pops cleanly.
        m.set_rollback_patch_hook(None);
        m.add(mock_identifier(2), attempt()).unwrap();
        assert_eq!(
            get_frontier_identifier(&*m.db().unwrap()),
            mock_identifier(2)
        );
        assert_eq!(m.db().unwrap().get(&[1]).unwrap(), vec![9]);
        m.pop().unwrap();
        assert_eq!(get_frontier_identifier(&*m.db().unwrap()), before);
        expect_string(&debug_db(&*m.db().unwrap()), &before_dump);
        m.stop().unwrap();
    }

    #[test]
    fn add_does_not_trigger_manual_compact_and_explicit_compact_preserves_state() {
        let dir = tempfile::tempdir().unwrap();
        let m = CacheDbManager::open(dir.path()).unwrap();

        let compact_calls = Arc::new(AtomicI32::new(0));
        let calls_c = Arc::clone(&compact_calls);
        let raw_c = m.raw_ldb().unwrap();
        m.set_compact_hook(Some(Arc::new(move || {
            calls_c.fetch_add(1, Ordering::SeqCst);
            raw_c.compact()?;
            Ok(())
        })));

        const TOTAL_HEIGHTS: u64 = 250;
        for h in 1..=TOTAL_HEIGHTS {
            let mut patch = Patch::new();
            patch.put(b"counter", &uint64_to_bytes(h));
            patch.put(
                &join_bytes(&[b"k", &uint64_to_bytes(h)]),
                &uint64_to_bytes(h),
            );
            m.add(mock_identifier(h), patch).unwrap();
        }
        assert_eq!(compact_calls.load(Ordering::SeqCst), 0);
        assert_eq!(
            get_frontier_identifier(&*m.db().unwrap()),
            mock_identifier(TOTAL_HEIGHTS)
        );

        m.compact().unwrap();
        assert_eq!(compact_calls.load(Ordering::SeqCst), 1);
        assert_eq!(
            get_frontier_identifier(&*m.db().unwrap()),
            mock_identifier(TOTAL_HEIGHTS)
        );

        for _ in 0..10 {
            m.pop().unwrap();
        }
        let want_height = TOTAL_HEIGHTS - 10;
        assert_eq!(
            get_frontier_identifier(&*m.db().unwrap()),
            mock_identifier(want_height)
        );
        let val = m.db().unwrap().get(b"counter").unwrap();
        assert_eq!(zenon_common::bytes::bytes_to_uint64(&val), want_height);
        m.stop().unwrap();
    }

    #[test]
    fn compact_propagates_error_and_after_stop_returns_closed() {
        let dir = tempfile::tempdir().unwrap();
        let m = CacheDbManager::open(dir.path()).unwrap();
        m.set_compact_hook(Some(Arc::new(|| {
            Err(CacheStorageError::Other(
                "injected compaction failure".into(),
            ))
        })));
        let err = m.compact().unwrap_err();
        assert!(err.to_string().contains("injected compaction failure"));

        m.stop().unwrap();
        let err = m.compact().unwrap_err();
        assert!(err.is_closed(), "want DbError::Closed, got {err:?}");
    }

    #[test]
    fn compact_does_not_hold_changes_lock() {
        let dir = tempfile::tempdir().unwrap();
        let m = CacheDbManager::open(dir.path()).unwrap();
        m.add(mock_identifier(1), mock_patch(&[1])).unwrap();

        let (entered_tx, entered_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let release_rx = Arc::new(Mutex::new(release_rx));
        m.set_compact_hook(Some(Arc::new(move || {
            let _ = entered_tx.send(());
            let _ = release_rx.lock().recv();
            Ok(())
        })));

        let m_compact = Arc::clone(&m);
        let compact_handle = thread::spawn(move || m_compact.compact());

        entered_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("Compact did not enter compaction I/O");

        let m_ops = Arc::clone(&m);
        let (ops_tx, ops_rx) = mpsc::channel();
        let ops_handle = thread::spawn(move || {
            let run = || -> Result<(), String> {
                let got = read_frontier_identifier(&*m_ops.db().unwrap())
                    .map_err(|e| format!("initial read: {e}"))?;
                if got != mock_identifier(1) {
                    return Err(format!("initial frontier = {got:?}"));
                }
                m_ops
                    .add(mock_identifier(2), mock_patch(&[2]))
                    .map_err(|e| format!("add during compact: {e}"))?;
                let got = read_frontier_identifier(&*m_ops.db().unwrap())
                    .map_err(|e| format!("read after add: {e}"))?;
                if got != mock_identifier(2) {
                    return Err(format!("frontier after add = {got:?}"));
                }
                m_ops
                    .pop()
                    .map_err(|e| format!("pop during compact: {e}"))?;
                let got = read_frontier_identifier(&*m_ops.db().unwrap())
                    .map_err(|e| format!("read after pop: {e}"))?;
                if got != mock_identifier(1) {
                    return Err(format!("frontier after pop = {got:?}"));
                }
                Ok(())
            };
            let _ = ops_tx.send(run());
        });

        let ops_res = ops_rx.recv_timeout(Duration::from_secs(5));
        let _ = release_tx.send(());
        compact_handle.join().unwrap().unwrap();
        ops_handle.join().unwrap();
        ops_res
            .expect("DB/Add/Pop blocked while Compact was in flight")
            .unwrap();
        m.stop().unwrap();
    }

    #[test]
    fn compact_concurrent_with_reads_writes_and_stop() {
        for _ in 0..3 {
            let dir = tempfile::tempdir().unwrap();
            let m = CacheDbManager::open(dir.path()).unwrap();
            for h in 1u64..=120 {
                m.add(mock_identifier(h), mock_patch(&uint64_to_bytes(h)))
                    .unwrap();
            }

            let start = Arc::new(AtomicBool::new(false));
            let (compacted_tx, compacted_rx) = mpsc::channel();
            let (err_tx, err_rx) = mpsc::channel::<String>();

            let m1 = Arc::clone(&m);
            let s1 = Arc::clone(&start);
            let e1 = err_tx.clone();
            let h1 = thread::spawn(move || {
                while !s1.load(Ordering::Acquire) {
                    std::hint::spin_loop();
                }
                loop {
                    match m1.compact() {
                        Ok(()) => {
                            let _ = compacted_tx.send(());
                        }
                        Err(e) if e.is_closed() => return,
                        Err(e) => {
                            let _ = e1.send(format!("unexpected Compact error: {e}"));
                            return;
                        }
                    }
                }
            });

            let m2 = Arc::clone(&m);
            let s2 = Arc::clone(&start);
            let e2 = err_tx.clone();
            let h2 = thread::spawn(move || {
                while !s2.load(Ordering::Acquire) {
                    std::hint::spin_loop();
                }
                loop {
                    let Some(d) = m2.db() else { return };
                    match read_frontier_identifier(&*d) {
                        Ok(_) => {}
                        Err(e) if e.is_stopped() || e.is_closed() => {}
                        Err(e) => {
                            let _ = e2.send(format!("unexpected read error: {e}"));
                            return;
                        }
                    }
                }
            });

            let m3 = Arc::clone(&m);
            let s3 = Arc::clone(&start);
            let e3 = err_tx.clone();
            let h3 = thread::spawn(move || {
                while !s3.load(Ordering::Acquire) {
                    std::hint::spin_loop();
                }
                let mut h = 121u64;
                loop {
                    match m3.add(mock_identifier(h), mock_patch(&uint64_to_bytes(h))) {
                        Ok(()) => h += 1,
                        Err(e) if e.is_closed() => return,
                        Err(e) => {
                            let _ = e3.send(format!("unexpected Add error: {e}"));
                            return;
                        }
                    }
                }
            });

            start.store(true, Ordering::Release);
            let _ = compacted_rx.recv_timeout(Duration::from_secs(10));
            let stop_res = m.stop();
            h1.join().unwrap();
            h2.join().unwrap();
            h3.join().unwrap();
            stop_res.unwrap();
            drop(err_tx);
            if let Ok(err) = err_rx.try_recv() {
                panic!("{err}");
            }
        }
    }

    #[test]
    fn read_frontier_identifier_closed_empty_roundtrip_corrupted_other_err() {
        // Closed handle -> Stopped with "closed" in message.
        let dir = tempfile::tempdir().unwrap();
        let m = CacheDbManager::open(dir.path()).unwrap();
        let handle = new_leveldb_wrapper(m.raw_ldb().unwrap()).subset(STORAGE_BYTE);
        m.stop().unwrap();
        let err = read_frontier_identifier(&*handle).unwrap_err();
        assert!(err.is_stopped(), "want Stopped, got {err:?}");
        assert!(err.to_string().contains("closed"), "got: {err}");

        // Empty -> ZeroHashHeight.
        assert_eq!(
            read_frontier_identifier(&*new_mem_db()).unwrap(),
            HashHeight::ZERO
        );

        // Roundtrip.
        let mem = new_mem_db();
        let want = mock_identifier(7);
        mem.put(FRONTIER_IDENTIFIER_KEY, &want.serialize()).unwrap();
        assert_eq!(read_frontier_identifier(&*mem).unwrap(), want);

        // Corrupted -> error, NOT Stopped.
        let mem = new_mem_db();
        mem.put(FRONTIER_IDENTIFIER_KEY, &[0xff, 0xfe, 0xfd])
            .unwrap();
        let err = read_frontier_identifier(&*mem).unwrap_err();
        assert!(!err.is_stopped());

        // Other DB read error -> NOT Stopped.
        let err_db = FailingGetDb {
            inner: new_mem_db(),
            key: FRONTIER_IDENTIFIER_KEY.to_vec(),
            msg: "disk read failed".into(),
        };
        let err = read_frontier_identifier(&err_db).unwrap_err();
        assert!(err.to_string().contains("disk read failed"));
        assert!(!err.is_stopped());
    }
}
