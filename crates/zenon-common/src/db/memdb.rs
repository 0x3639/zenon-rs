//! In-memory byte-ordered key-value store (`MemDb`).
//!
//! 1:1 port of Go `common/db/memdb.go`.

use std::collections::BTreeMap;
use std::ops::Bound;
use std::sync::Arc;

use crate::sync::RwLock;

use super::enable_delete::enable_delete;
use super::interfaces::{Db, DbError, RawDb, StorageIterator};
use super::patch::Patch;

struct MemDbInner {
    map: BTreeMap<Vec<u8>, Vec<u8>>,
    /// Logical payload byte count (`sum(key.len() + value.len())`), mirroring `goleveldb/memdb.DB.Size()`.
    byte_size: usize,
}

/// Thread-safe in-memory raw KV store backed by a `BTreeMap` under [`crate::sync::RwLock`].
pub(crate) struct MemDbRaw {
    inner: RwLock<MemDbInner>,
}

impl MemDbRaw {
    pub(crate) fn new() -> Self {
        Self {
            inner: RwLock::new(MemDbInner {
                map: BTreeMap::new(),
                byte_size: 0,
            }),
        }
    }

    /// Logical key+value byte count mirroring `memdb.DB.Size()`.
    pub(crate) fn size(&self) -> usize {
        self.inner.read().byte_size
    }
}

impl RawDb for MemDbRaw {
    fn get(&self, key: &[u8]) -> Result<Vec<u8>, DbError> {
        self.inner
            .read()
            .map
            .get(key)
            .cloned()
            .ok_or(DbError::NotFound)
    }

    fn has(&self, key: &[u8]) -> Result<bool, DbError> {
        Ok(self.inner.read().map.contains_key(key))
    }

    fn put(&self, key: &[u8], value: &[u8]) -> Result<(), DbError> {
        let mut inner = self.inner.write();
        if let Some(old) = inner.map.insert(key.to_vec(), value.to_vec()) {
            inner.byte_size = inner.byte_size - old.len() + value.len();
        } else {
            inner.byte_size += key.len() + value.len();
        }
        Ok(())
    }

    fn delete(&self, key: &[u8]) -> Result<(), DbError> {
        let mut inner = self.inner.write();
        if let Some(old) = inner.map.remove(key) {
            inner.byte_size -= key.len() + old.len();
        }
        Ok(())
    }

    /// Creates a bidirectional iterator over keys matching `prefix`.
    ///
    /// **Snapshot-copy semantics (vs. `goleveldb/memdb`)**: this materializes a sorted copy
    /// of the matching key-value entries while holding the read lock. Unlike `goleveldb/memdb`'s
    /// live skip-list iterator (which can observe concurrent inserts/deletes occurring after
    /// `NewIterator`), a `MemDbIterator` always observes a consistent point-in-time view of the
    /// entries present when `new_iterator` was called.
    fn new_iterator(&self, prefix: &[u8]) -> Box<dyn StorageIterator> {
        let inner = self.inner.read();
        let entries: Vec<(Vec<u8>, Vec<u8>)> = if prefix.is_empty() {
            inner
                .map
                .iter()
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect()
        } else {
            let lower = Bound::Included(prefix.to_vec());
            let upper = prefix_upper_bound(prefix);
            inner
                .map
                .range::<[u8], _>((
                    lower.as_ref().map(|v| v.as_slice()),
                    upper.as_ref().map(|v| v.as_slice()),
                ))
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect()
        };
        Box::new(MemDbIterator::new(entries))
    }

    fn changes_internal(&self, prefix: &[u8]) -> Result<Patch, DbError> {
        let mut p = Patch::new();
        let mut iter = self.new_iterator(prefix);
        while iter.next() {
            if let (Some(k), Some(v)) = (iter.key(), iter.value()) {
                p.put(k, v);
            }
        }
        if let Some(err) = iter.error() {
            return Err(DbError::Other(err.to_string()));
        }
        iter.release();
        Ok(p)
    }
}

/// Computes the exclusive upper bound for a byte prefix scan (`util.BytesPrefix` in goleveldb).
pub(crate) fn prefix_upper_bound(prefix: &[u8]) -> Bound<Vec<u8>> {
    if prefix.is_empty() {
        return Bound::Unbounded;
    }
    let mut limit = prefix.to_vec();
    while let Some(last) = limit.last_mut() {
        if *last < 0xff {
            *last += 1;
            return Bound::Excluded(limit);
        }
        limit.pop();
    }
    Bound::Unbounded
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum IterPos {
    BeforeFirst,
    At(usize),
    AfterLast,
    Released,
}

pub(crate) struct MemDbIterator {
    entries: Vec<(Vec<u8>, Vec<u8>)>,
    pos: IterPos,
}

impl MemDbIterator {
    pub(crate) fn new(entries: Vec<(Vec<u8>, Vec<u8>)>) -> Self {
        Self {
            entries,
            pos: IterPos::BeforeFirst,
        }
    }
}

impl StorageIterator for MemDbIterator {
    fn next(&mut self) -> bool {
        match self.pos {
            IterPos::BeforeFirst => {
                if self.entries.is_empty() {
                    self.pos = IterPos::AfterLast;
                    false
                } else {
                    self.pos = IterPos::At(0);
                    true
                }
            }
            IterPos::At(i) => {
                if i + 1 < self.entries.len() {
                    self.pos = IterPos::At(i + 1);
                    true
                } else {
                    self.pos = IterPos::AfterLast;
                    false
                }
            }
            IterPos::AfterLast | IterPos::Released => false,
        }
    }

    fn prev(&mut self) -> bool {
        match self.pos {
            IterPos::BeforeFirst | IterPos::Released => false,
            IterPos::AfterLast => {
                if self.entries.is_empty() {
                    self.pos = IterPos::BeforeFirst;
                    false
                } else {
                    self.pos = IterPos::At(self.entries.len() - 1);
                    true
                }
            }
            IterPos::At(0) => {
                self.pos = IterPos::BeforeFirst;
                false
            }
            IterPos::At(i) => {
                self.pos = IterPos::At(i - 1);
                true
            }
        }
    }

    fn last(&mut self) -> bool {
        if self.pos == IterPos::Released {
            return false;
        }
        if self.entries.is_empty() {
            self.pos = IterPos::AfterLast;
            false
        } else {
            self.pos = IterPos::At(self.entries.len() - 1);
            true
        }
    }

    fn key(&self) -> Option<&[u8]> {
        match self.pos {
            IterPos::At(i) => Some(self.entries[i].0.as_slice()),
            _ => None,
        }
    }

    fn value(&self) -> Option<&[u8]> {
        match self.pos {
            IterPos::At(i) => Some(self.entries[i].1.as_slice()),
            _ => None,
        }
    }

    fn error(&self) -> Option<&DbError> {
        None
    }

    fn release(&mut self) {
        self.entries.clear();
        self.pos = IterPos::Released;
    }
}

pub(crate) fn new_mem_db_internal() -> Arc<MemDbRaw> {
    Arc::new(MemDbRaw::new())
}

/// Returns an empty in-memory [`Db`] supporting [`Db::changes`] (`db.NewMemDB`).
pub fn new_mem_db() -> Arc<dyn Db> {
    enable_delete(new_mem_db_internal(), false)
}
