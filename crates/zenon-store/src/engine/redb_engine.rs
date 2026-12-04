//! Persistent [`StateBackend`] over the `redb` 5 copy-on-write B+Tree.
//!
//! One `state.db` file per store directory, guarded by an exclusive [`DirLock`]; every commit
//! is a single `Durability::Immediate` write transaction that also bumps `commit_tx_id`.

use std::ops::Bound;
use std::path::Path;
use std::sync::Arc;

use redb::{
    Builder, Database, Durability, ReadOnlyTable, ReadableDatabase, ReadableTable, TableDefinition,
};
use zenon_common::fs_lock::{DirLock, FileLockError};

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

/// `redb`-backed engine holding an exclusive directory lock for its lifetime.
pub struct RedbEngine {
    db: Database,
    _lock: DirLock,
}

impl RedbEngine {
    /// Opens (creating if needed) `<dir>/state.db` with a `cache_bytes` page cache.
    pub fn open(dir: &Path, cache_bytes: usize) -> Result<Self, StoreError> {
        let lock = DirLock::acquire(dir, LOCK_FILE).map_err(|e| match e {
            FileLockError::Io(io) => StoreError::Io(io),
            FileLockError::Contended(p) => StoreError::InvalidArgument(format!(
                "store directory is locked by another process: {}",
                p.display()
            )),
        })?;
        let db = Builder::new()
            .set_cache_size(cache_bytes)
            .create(dir.join(DB_FILE))?;
        let mut tx = db.begin_write()?;
        tx.set_durability(Durability::Immediate)?;
        for def in TABLES {
            tx.open_table(def)?;
        }
        tx.commit()?;
        Ok(Self { db, _lock: lock })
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
            .get(key)?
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
        let iter = self.tables[table.idx()].range_owned((Bound::Included(start), upper))?;
        Ok(Box::new(iter.map(|item| {
            let (k, v) = item?;
            Ok((k.value().to_vec(), v.value().to_vec()))
        })))
    }
}

impl StateBackend for RedbEngine {
    fn snapshot(&self) -> Result<Arc<dyn StateSnapshot>, StoreError> {
        let tx = self.db.begin_read()?;
        let mut opened = Vec::with_capacity(TableId::COUNT);
        for def in TABLES {
            opened.push(tx.open_table(def)?);
        }
        let tables: [_; TableId::COUNT] = opened
            .try_into()
            .unwrap_or_else(|_| unreachable!("five tables"));
        let tx_id = decode_tx_id(
            tables[TableId::NomMeta.idx()]
                .get(COMMIT_TX_ID_KEY)?
                .as_ref()
                .map(|g| g.value()),
        )?;
        Ok(Arc::new(RedbSnapshot { tables, tx_id }))
    }

    fn commit_batch(&self, batch: WriteBatch) -> Result<u64, StoreError> {
        let ops = batch.into_sorted()?;
        let mut tx = self.db.begin_write()?;
        tx.set_durability(Durability::Immediate)?;
        let tx_id = {
            let mut meta = tx.open_table(TABLES[TableId::NomMeta.idx()])?;
            let prev = decode_tx_id(meta.get(COMMIT_TX_ID_KEY)?.as_ref().map(|g| g.value()))?;
            let next = prev
                .checked_add(1)
                .ok_or_else(|| StoreError::corrupt("commit-tx-id overflow"))?;
            meta.insert(COMMIT_TX_ID_KEY, next.to_be_bytes().as_slice())?;
            next
        };
        for (def, writes) in TABLES.into_iter().zip(ops) {
            if writes.is_empty() {
                continue;
            }
            let mut table = tx.open_table(def)?;
            for w in writes {
                match w {
                    TableWrite::Put(k, v) => {
                        table.insert(k.as_slice(), v.as_slice())?;
                    }
                    TableWrite::Delete(k) => {
                        table.remove(k.as_slice())?;
                    }
                }
            }
        }
        tx.commit()?;
        Ok(tx_id)
    }
}
