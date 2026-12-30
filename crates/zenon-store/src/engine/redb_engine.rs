//! Persistent [`StateBackend`] over the `redb` 5 copy-on-write B+Tree.
//!
//! One `state.db` file per store directory, guarded by an exclusive [`DirLock`]; every commit
//! is a single `Durability::Immediate` write transaction that also bumps `commit_tx_id`.
//!
//! An open after a crash takes no longer than any other: every commit also stores which pages of
//! the file are in use (`set_quick_repair`), about 1 MiB for the 8 GiB of Alphanet. `redb` would
//! have to find that out from the whole file otherwise, which takes minutes.

use std::fs::File;
use std::io;
use std::ops::Bound;
use std::path::Path;
use std::sync::Arc;

use redb::{
    Builder, CompactionMode, Database, Durability, ReadOnlyTable, ReadableDatabase, ReadableTable,
    TableDefinition, WriteTransaction,
};
use zenon_common::fs_lock::{DirLock, FileLockError};
use zenon_common::sync::RwLock;

use super::unchanged_file::UnchangedFile;
use super::{
    decode_tx_id, KvIter, StateBackend, StateSnapshot, TableId, TableWrite, WriteBatch,
    COMMIT_TX_ID_KEY,
};
use crate::error::StoreError;

type Table = TableDefinition<'static, &'static [u8], &'static [u8]>;

const fn table_def(t: TableId) -> Table {
    TableDefinition::new(t.name())
}

const TABLES: [Table; TableId::COUNT] = [
    table_def(TableId::NomState),
    table_def(TableId::NomMeta),
    table_def(TableId::ChainCache),
    table_def(TableId::ChainCacheRb),
    table_def(TableId::Consensus),
];

pub const DB_FILE: &str = "state.db";
pub const LOCK_FILE: &str = "LOCK";

/// Maps `redb::StorageError::DatabaseClosed` to non-fatal [`StoreError::Closed`] (N24),
/// delegating all other variants to the standard `From<redb::StorageError>` conversion.
#[inline]
fn map_storage_err(err: redb::StorageError) -> StoreError {
    match err {
        redb::StorageError::DatabaseClosed => StoreError::Closed,
        other => StoreError::from(other),
    }
}

/// Maps any `redb` transaction/table/commit error carrying `DatabaseClosed` to
/// [`StoreError::Closed`], delegating all other errors to `From<redb::Error>`.
#[inline]
fn map_redb_err(err: impl Into<redb::Error>) -> StoreError {
    match err.into() {
        redb::Error::DatabaseClosed => StoreError::Closed,
        other => StoreError::from(other),
    }
}

/// `redb`-backed engine holding an exclusive directory lock for its lifetime.
pub struct RedbEngine {
    /// `None` once it is closed.
    db: RwLock<Option<Database>>,
    _lock: DirLock,
}

/// Begins a transaction that is on disk when its commit returns, see the module documentation.
fn begin_write(db: &Database) -> Result<WriteTransaction, StoreError> {
    let mut tx = db.begin_write().map_err(map_redb_err)?;
    tx.set_durability(Durability::Immediate)
        .map_err(map_redb_err)?;
    tx.set_quick_repair(true);
    Ok(tx)
}

impl RedbEngine {
    /// Opens (creating if needed) `<dir>/state.db` with a `cache_bytes` page cache.
    pub fn open(dir: &Path, cache_bytes: usize) -> Result<Self, StoreError> {
        let lock = Self::lock(dir)?;
        let db = Builder::new()
            .set_cache_size(cache_bytes)
            .create(dir.join(DB_FILE))
            .map_err(map_redb_err)?;
        Self::with_tables(db, lock)
    }

    /// Opens `<dir>/state.db` as it is, also after a crash. What is written to it, a repair
    /// included, stays in memory. `None` if there is no such file.
    pub(crate) fn open_unchanged(
        dir: &Path,
        cache_bytes: usize,
    ) -> Result<Option<Self>, StoreError> {
        let file = match File::open(dir.join(DB_FILE)) {
            Ok(file) => file,
            Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(err) => return Err(err.into()),
        };
        let lock = Self::lock(dir)?;
        let db = Builder::new()
            .set_cache_size(cache_bytes)
            .create_with_backend(UnchangedFile::new(file)?)
            .map_err(map_redb_err)?;
        Self::with_tables(db, lock).map(Some)
    }

    fn lock(dir: &Path) -> Result<DirLock, StoreError> {
        DirLock::acquire(dir, LOCK_FILE).map_err(|e| match e {
            FileLockError::Io(io) => StoreError::Io(io),
            FileLockError::Contended(p) => StoreError::InvalidArgument(format!(
                "store directory is locked by another process: {}",
                p.display()
            )),
        })
    }

    fn with_tables(db: Database, lock: DirLock) -> Result<Self, StoreError> {
        let tx = begin_write(&db)?;
        for def in TABLES {
            tx.open_table(def).map_err(map_redb_err)?;
        }
        tx.commit().map_err(map_redb_err)?;
        Ok(Self {
            db: RwLock::new(Some(db)),
            _lock: lock,
        })
    }

    /// Gives the space of deleted rows back to the file system. No snapshot may be left.
    pub(crate) fn compact(&mut self) -> Result<(), StoreError> {
        let mut db = self.db.write();
        db.as_mut()
            .ok_or(StoreError::Closed)?
            .compact(CompactionMode::default())
            .map_err(map_redb_err)?;
        Ok(())
    }
}

struct RedbSnapshot {
    tables: [ReadOnlyTable<&'static [u8], &'static [u8]>; TableId::COUNT],
    tx_id: u64,
}

impl StateSnapshot for RedbSnapshot {
    fn tx_id(&self) -> u64 {
        self.tx_id
    }

    fn get(&self, table: TableId, key: &[u8]) -> Result<Option<Vec<u8>>, StoreError> {
        Ok(self.tables[table.idx()]
            .get(key)
            .map_err(map_storage_err)?
            .map(|g| g.value().to_vec()))
    }

    fn range(&self, table: TableId, start: &[u8], end: &[u8]) -> Result<KvIter, StoreError> {
        if !end.is_empty() && start >= end {
            return Ok(Box::new(std::iter::empty()));
        }
        let upper = if end.is_empty() {
            Bound::Unbounded
        } else {
            Bound::Excluded(end)
        };
        let iter = self.tables[table.idx()]
            .range_owned((Bound::Included(start), upper))
            .map_err(map_storage_err)?;
        Ok(Box::new(iter.map(|item| {
            let (k, v) = item.map_err(map_storage_err)?;
            Ok((k.value().to_vec(), v.value().to_vec()))
        })))
    }
}

impl StateBackend for RedbEngine {
    fn snapshot(&self) -> Result<Arc<dyn StateSnapshot>, StoreError> {
        let db = self.db.read();
        let db = db.as_ref().ok_or(StoreError::Closed)?;
        let tx = db.begin_read().map_err(map_redb_err)?;
        let mut opened = Vec::with_capacity(TableId::COUNT);
        for def in TABLES {
            opened.push(tx.open_table(def).map_err(map_redb_err)?);
        }
        let tables: [_; TableId::COUNT] = opened
            .try_into()
            .unwrap_or_else(|_| unreachable!("five tables"));
        let tx_id = decode_tx_id(
            tables[TableId::NomMeta.idx()]
                .get(COMMIT_TX_ID_KEY)
                .map_err(map_storage_err)?
                .as_ref()
                .map(|g| g.value()),
        )?;
        Ok(Arc::new(RedbSnapshot { tables, tx_id }))
    }

    fn commit_batch(&self, batch: WriteBatch) -> Result<u64, StoreError> {
        let ops = batch.into_sorted()?;
        let db = self.db.read();
        let tx = begin_write(db.as_ref().ok_or(StoreError::Closed)?)?;
        let tx_id = {
            let mut meta = tx
                .open_table(TABLES[TableId::NomMeta.idx()])
                .map_err(map_redb_err)?;
            let prev = decode_tx_id(
                meta.get(COMMIT_TX_ID_KEY)
                    .map_err(map_storage_err)?
                    .as_ref()
                    .map(|g| g.value()),
            )?;
            let next = prev
                .checked_add(1)
                .ok_or_else(|| StoreError::corrupt("commit-tx-id overflow"))?;
            meta.insert(COMMIT_TX_ID_KEY, next.to_be_bytes().as_slice())
                .map_err(map_storage_err)?;
            next
        };
        for (def, writes) in TABLES.into_iter().zip(ops) {
            if writes.is_empty() {
                continue;
            }
            let mut table = tx.open_table(def).map_err(map_redb_err)?;
            for w in writes {
                match w {
                    TableWrite::Put(k, v) => {
                        table
                            .insert(k.as_slice(), v.as_slice())
                            .map_err(map_storage_err)?;
                    }
                    TableWrite::Delete(k) => {
                        table.remove(k.as_slice()).map_err(map_storage_err)?;
                    }
                }
            }
        }
        tx.commit().map_err(map_redb_err)?;
        Ok(tx_id)
    }

    /// Also gives the free space at the end of the file back.
    fn close(&self) -> Result<(), StoreError> {
        let db = self.db.write().take();
        db.map_or(Ok(()), |db| db.close().map_err(map_redb_err))
    }
}

#[cfg(test)]
mod tests {
    use zenon_common::fs_lock::ScratchDir;

    use super::*;

    fn batch(n: u8) -> WriteBatch {
        let mut batch = WriteBatch::new();
        for i in 0..200u8 {
            batch.put(TableId::NomState, vec![i, i % n.max(1)], vec![n; 100]);
        }
        batch
    }

    /// Opens what a crash would leave of the store in `dir`, but repairs nothing.
    fn open_after_a_crash(dir: &Path) -> Result<Database, redb::DatabaseError> {
        let left = ScratchDir::new("zenon_store_redb_crash").unwrap();
        let file = left.path().join(DB_FILE);
        std::fs::copy(dir.join(DB_FILE), &file).unwrap();
        Builder::new()
            .set_repair_callback(|repair| repair.abort())
            .open(file)
    }

    /// A repair reads all of the file, and there are gigabytes of it.
    #[test]
    fn a_start_after_a_crash_repairs_nothing() {
        let dir = ScratchDir::new("zenon_store_redb_no_repair").unwrap();
        let check = |when: &str| {
            if let Err(err) = open_after_a_crash(dir.path()) {
                panic!("{when}: {err}");
            }
        };
        let mut engine = RedbEngine::open(dir.path(), 1 << 20).unwrap();
        check("a new store");
        for n in 0..5 {
            engine.commit_batch(batch(n)).unwrap();
            check(&format!("commit {n}"));
        }
        engine.compact().unwrap();
        drop(engine);
        let _engine = RedbEngine::open(dir.path(), 1 << 20).unwrap();
        check("opened again");
    }

    #[test]
    fn a_closed_engine_has_let_go_of_the_file() {
        let dir = ScratchDir::new("zenon_store_redb_close").unwrap();
        let mut engine = RedbEngine::open(dir.path(), 1 << 20).unwrap();
        engine.commit_batch(batch(1)).unwrap();
        let open = || {
            Builder::new()
                .set_repair_callback(|repair| repair.abort())
                .open(dir.path().join(DB_FILE))
        };
        assert!(matches!(
            open(),
            Err(redb::DatabaseError::DatabaseAlreadyOpen)
        ));

        engine.close().unwrap();
        let db = open().unwrap();
        let rows = db.begin_read().unwrap();
        let rows = rows.open_table(TABLES[TableId::NomState.idx()]).unwrap();
        assert_eq!(redb::ReadableTableMetadata::len(&rows).unwrap(), 200);

        assert!(matches!(engine.snapshot().err(), Some(StoreError::Closed)));
        assert!(matches!(
            engine.commit_batch(batch(2)),
            Err(StoreError::Closed)
        ));
        assert!(matches!(engine.compact(), Err(StoreError::Closed)));
        engine.close().unwrap();
    }

    #[test]
    fn storage_database_closed_maps_to_store_closed() {
        let direct = map_storage_err(redb::StorageError::DatabaseClosed);
        assert!(matches!(direct, StoreError::Closed));
        assert!(!direct.is_fatal_io_or_corrupt());

        let via_redb = map_redb_err(redb::Error::DatabaseClosed);
        assert!(matches!(via_redb, StoreError::Closed));
        assert!(!via_redb.is_fatal_io_or_corrupt());

        // Real RedbSnapshot queried after dropping RedbEngine with zero page cache so leaf reads
        // must hit the closed backend and surface StorageError::DatabaseClosed -> StoreError::Closed.
        let dir = ScratchDir::new("zenon_store_redb_closed").unwrap();
        let engine = RedbEngine::open(dir.path(), 0).unwrap();
        let mut wb = WriteBatch::default();
        let val = vec![0xABu8; 256];
        for i in 0u32..512 {
            let mut key = Vec::with_capacity(8);
            key.extend_from_slice(b"k_");
            key.extend_from_slice(&i.to_be_bytes());
            wb.put(TableId::NomState, key, val.clone());
        }
        engine.commit_batch(wb).unwrap();

        let snap = engine.snapshot().unwrap();
        drop(engine);

        let mut target = Vec::with_capacity(8);
        target.extend_from_slice(b"k_");
        target.extend_from_slice(&250u32.to_be_bytes());
        let get_err = snap.get(TableId::NomState, &target).unwrap_err();
        assert!(
            matches!(get_err, StoreError::Closed),
            "expected StoreError::Closed from closed snapshot get, got {get_err:?}"
        );
        assert!(!get_err.is_fatal_io_or_corrupt());

        let range_err = match snap.range(TableId::NomState, b"", b"") {
            Err(e) => e,
            Ok(mut it) => it
                .find_map(Result::err)
                .expect("closed snapshot range iteration must fail with StoreError::Closed"),
        };
        assert!(
            matches!(range_err, StoreError::Closed),
            "expected StoreError::Closed from closed snapshot range, got {range_err:?}"
        );
        assert!(!range_err.is_fatal_io_or_corrupt());
    }
}
