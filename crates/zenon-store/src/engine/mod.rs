//! `StateBackend` / `StateSnapshot` abstraction over the five v2 state tables, with a persistent
//! [`RedbEngine`] (`redb` CoW B+Tree) and a deterministic in-memory [`MemEngine`].
//!
//! **C1 contract:** every `commit_batch` stores `commit_tx_id = prev + 1` (NEVER a height) as
//! `be_u64` under [`COMMIT_TX_ID_KEY`] in [`TableId::NomMeta`] inside the same atomic transaction,
//! and [`StateSnapshot::tx_id`] returns the value read through that snapshot's own transaction.

use std::sync::Arc;

use crate::error::StoreError;

pub mod mem_engine;
pub mod redb_engine;
mod unchanged_file;

pub use mem_engine::MemEngine;
pub use redb_engine::RedbEngine;

/// Monotonic commit counter key in [`TableId::NomMeta`] (`be_u64`).
pub const COMMIT_TX_ID_KEY: &[u8] = b"commit-tx-id";

/// The five physical tables of the v2 state store.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
#[repr(u8)]
pub enum TableId {
    NomState = 0,
    NomMeta = 1,
    ChainCache = 2,
    ChainCacheRb = 3,
    Consensus = 4,
}

impl TableId {
    pub const COUNT: usize = 5;
    pub const ALL: [TableId; Self::COUNT] = [
        Self::NomState,
        Self::NomMeta,
        Self::ChainCache,
        Self::ChainCacheRb,
        Self::Consensus,
    ];

    #[inline]
    pub const fn idx(self) -> usize {
        self as usize
    }

    /// Stable on-disk table name.
    pub const fn name(self) -> &'static str {
        match self {
            Self::NomState => "nom_state",
            Self::NomMeta => "nom_meta",
            Self::ChainCache => "chain_cache",
            Self::ChainCacheRb => "chain_cache_rb",
            Self::Consensus => "consensus",
        }
    }
}

/// One mutation of a table.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TableWrite {
    Put(Vec<u8>, Vec<u8>),
    Delete(Vec<u8>),
}

impl TableWrite {
    #[inline]
    pub fn key(&self) -> &[u8] {
        match self {
            Self::Put(k, _) | Self::Delete(k) => k,
        }
    }
}

/// Mutations grouped per table; applied atomically by [`StateBackend::commit_batch`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WriteBatch {
    pub ops: [Vec<TableWrite>; TableId::COUNT],
}

impl WriteBatch {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn put(&mut self, table: TableId, key: impl Into<Vec<u8>>, val: impl Into<Vec<u8>>) {
        self.ops[table.idx()].push(TableWrite::Put(key.into(), val.into()));
    }

    pub fn delete(&mut self, table: TableId, key: impl Into<Vec<u8>>) {
        self.ops[table.idx()].push(TableWrite::Delete(key.into()));
    }

    pub fn len(&self) -> usize {
        self.ops.iter().map(Vec::len).sum()
    }

    pub fn is_empty(&self) -> bool {
        self.ops.iter().all(Vec::is_empty)
    }

    /// Rejects writes to the reserved commit counter and stably sorts each table's ops by key
    /// (sequential B+Tree locality; stability keeps last-write-wins for duplicate keys).
    pub(crate) fn into_sorted(mut self) -> Result<[Vec<TableWrite>; TableId::COUNT], StoreError> {
        if self.ops[TableId::NomMeta.idx()]
            .iter()
            .any(|w| w.key() == COMMIT_TX_ID_KEY)
        {
            return Err(StoreError::InvalidArgument(
                "commit-tx-id is engine-managed".into(),
            ));
        }
        for ops in &mut self.ops {
            ops.sort_by(|a, b| a.key().cmp(b.key()));
        }
        Ok(self.ops)
    }
}

/// Owned, double-ended key/value iterator over a snapshot range.
pub type KvIter =
    Box<dyn DoubleEndedIterator<Item = Result<(Vec<u8>, Vec<u8>), StoreError>> + Send>;

/// Immutable point-in-time view of all tables.
pub trait StateSnapshot: Send + Sync + 'static {
    /// `commit_tx_id` observed by this snapshot (0 before the first commit).
    fn tx_id(&self) -> u64;

    fn get(&self, table: TableId, key: &[u8]) -> Result<Option<Vec<u8>>, StoreError>;

    /// Ascending `[start, end)` iterator; an **empty `end` means unbounded**.
    fn range(&self, table: TableId, start: &[u8], end: &[u8]) -> Result<KvIter, StoreError>;

    /// All keys starting with `prefix` (all-`0xFF` and empty prefixes run to the table end).
    fn prefix_range(&self, table: TableId, prefix: &[u8]) -> Result<KvIter, StoreError> {
        match prefix_upper_bound(prefix) {
            Some(end) => self.range(table, prefix, &end),
            None => self.range(table, prefix, &[]),
        }
    }
}

/// Persistent (or in-memory) store of the five tables.
pub trait StateBackend: Send + Sync + 'static {
    fn snapshot(&self) -> Result<Arc<dyn StateSnapshot>, StoreError>;

    /// Atomically applies `batch` and bumps `commit_tx_id`, returning the new value.
    fn commit_batch(&self, batch: WriteBatch) -> Result<u64, StoreError>;

    /// Latest committed `commit_tx_id`.
    fn commit_tx_id(&self) -> Result<u64, StoreError> {
        Ok(self.snapshot()?.tx_id())
    }

    /// Ends the use of the files, if there are any. After that everything else fails with
    /// [`StoreError::Closed`], the reads of a snapshot at the latest where they need a file. What
    /// has been committed stays, also if this fails.
    fn close(&self) -> Result<(), StoreError> {
        Ok(())
    }
}

/// Smallest key strictly greater than every key prefixed by `prefix`, or `None` (unbounded)
/// when `prefix` is empty or all `0xFF`.
pub fn prefix_upper_bound(prefix: &[u8]) -> Option<Vec<u8>> {
    let last = prefix.iter().rposition(|&b| b != 0xFF)?;
    let mut end = prefix[..=last].to_vec();
    end[last] += 1;
    Some(end)
}

pub(crate) fn decode_tx_id(raw: Option<&[u8]>) -> Result<u64, StoreError> {
    match raw {
        None => Ok(0),
        Some(b) => <[u8; 8]>::try_from(b)
            .map(u64::from_be_bytes)
            .map_err(|_| StoreError::corrupt(format!("commit-tx-id has {} bytes", b.len()))),
    }
}

#[cfg(test)]
mod tests;
