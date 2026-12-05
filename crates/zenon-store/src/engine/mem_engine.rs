//! Deterministic in-memory [`StateBackend`] with copy-on-write snapshots (tests, `MockNode`).

use std::collections::BTreeMap;
use std::ops::Bound;
use std::sync::{Arc, Mutex, RwLock};

use super::{
    decode_tx_id, KvIter, StateBackend, StateSnapshot, TableId, TableWrite, WriteBatch,
    COMMIT_TX_ID_KEY,
};
use crate::error::StoreError;

type Tables = [BTreeMap<Vec<u8>, Vec<u8>>; TableId::COUNT];

/// In-memory engine: every commit publishes a new immutable `Arc<Tables>`.
#[derive(Default)]
pub struct MemEngine {
    state: RwLock<Arc<Tables>>,
    commit: Mutex<()>,
}

impl MemEngine {
    pub fn new() -> Self {
        Self::default()
    }
}

struct MemSnapshot {
    tables: Arc<Tables>,
    tx_id: u64,
}

impl StateSnapshot for MemSnapshot {
    fn tx_id(&self) -> u64 {
        self.tx_id
    }

    fn get(&self, table: TableId, key: &[u8]) -> Result<Option<Vec<u8>>, StoreError> {
        Ok(self.tables[table.idx()].get(key).cloned())
    }

    fn range(&self, table: TableId, start: &[u8], end: &[u8]) -> Result<KvIter, StoreError> {
        let upper = if end.is_empty() {
            Bound::Unbounded
        } else {
            Bound::Excluded(end)
        };
        if !end.is_empty() && start >= end {
            return Ok(Box::new(std::iter::empty()));
        }
        let items: Vec<_> = self.tables[table.idx()]
            .range::<[u8], _>((Bound::Included(start), upper))
            .map(|(k, v)| Ok((k.clone(), v.clone())))
            .collect();
        Ok(Box::new(items.into_iter()))
    }
}

impl StateBackend for MemEngine {
    fn snapshot(&self) -> Result<Arc<dyn StateSnapshot>, StoreError> {
        let tables = Arc::clone(&self.state.read().expect("mem state lock"));
        let tx_id = decode_tx_id(
            tables[TableId::NomMeta.idx()]
                .get(COMMIT_TX_ID_KEY)
                .map(Vec::as_slice),
        )?;
        Ok(Arc::new(MemSnapshot { tables, tx_id }))
    }

    fn commit_batch(&self, batch: WriteBatch) -> Result<u64, StoreError> {
        let ops = batch.into_sorted()?;
        let _guard = self.commit.lock().expect("mem commit lock");
        let mut next: Tables = (**self.state.read().expect("mem state lock")).clone();
        let meta = &next[TableId::NomMeta.idx()];
        let tx_id = decode_tx_id(meta.get(COMMIT_TX_ID_KEY).map(Vec::as_slice))? + 1;
        for (table, writes) in next.iter_mut().zip(ops) {
            for w in writes {
                match w {
                    TableWrite::Put(k, v) => {
                        table.insert(k, v);
                    }
                    TableWrite::Delete(k) => {
                        table.remove(&k);
                    }
                }
            }
        }
        next[TableId::NomMeta.idx()]
            .insert(COMMIT_TX_ID_KEY.to_vec(), tx_id.to_be_bytes().to_vec());
        *self.state.write().expect("mem state lock") = Arc::new(next);
        Ok(tx_id)
    }
}
