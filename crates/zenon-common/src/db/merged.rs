//! Layered copy-on-write merged database and forward-only merged iterator.
//!
//! 1:1 port of Go `common/db/merged.go`.
//! Reverse iteration (`prev`, `last`) is explicitly unsupported on `MergedIterator`
//! (`PORTING.md` §2.2 & `OWNERSHIP.tsv` line 6).

use std::sync::Arc;

use super::interfaces::{DbError, RawDb, StorageIterator};
use super::patch::Patch;

pub(crate) struct MergedDb {
    dbs: Vec<Arc<dyn RawDb>>,
}

impl MergedDb {
    pub(crate) fn new(dbs: Vec<Arc<dyn RawDb>>) -> Arc<Self> {
        assert!(!dbs.is_empty(), "MergedDb requires at least one layer");
        Arc::new(Self { dbs })
    }
}

impl RawDb for MergedDb {
    fn get(&self, key: &[u8]) -> Result<Vec<u8>, DbError> {
        for layer in &self.dbs {
            match layer.get(key) {
                Ok(val) => return Ok(val),
                Err(DbError::NotFound) => continue,
                Err(e) => return Err(e),
            }
        }
        Err(DbError::NotFound)
    }

    fn has(&self, key: &[u8]) -> Result<bool, DbError> {
        for layer in &self.dbs {
            if layer.has(key)? {
                return Ok(true);
            }
        }
        Ok(false)
    }

    fn put(&self, key: &[u8], value: &[u8]) -> Result<(), DbError> {
        self.dbs[0].put(key, value)
    }

    fn delete(&self, key: &[u8]) -> Result<(), DbError> {
        for layer in &self.dbs {
            if layer.has(key)? {
                return layer.delete(key);
            }
        }
        Ok(())
    }

    fn new_iterator(&self, prefix: &[u8]) -> Box<dyn StorageIterator> {
        let iterators = self.dbs.iter().map(|d| d.new_iterator(prefix)).collect();
        Box::new(MergedIterator::new(iterators))
    }

    fn changes_internal(&self, prefix: &[u8]) -> Result<Patch, DbError> {
        self.dbs[0].changes_internal(prefix)
    }

    fn overlay_depth(&self) -> usize {
        let max_inner = self
            .dbs
            .iter()
            .map(|d| d.overlay_depth())
            .max()
            .unwrap_or(0);
        1 + max_inner
    }
}

pub(crate) struct MergedIterator {
    iterators: Vec<Box<dyn StorageIterator>>,
    finished: Vec<bool>,
    current: Option<usize>,
    err: Option<DbError>,
}

impl MergedIterator {
    fn new(mut iterators: Vec<Box<dyn StorageIterator>>) -> Self {
        let mut finished = vec![false; iterators.len()];
        let mut err = None;

        for (idx, it) in iterators.iter_mut().enumerate() {
            if !it.next() {
                if let Some(e) = it.error() {
                    if !e.is_not_found() {
                        err = Some(clone_db_error(e));
                    }
                }
                finished[idx] = true;
            }
        }

        Self {
            iterators,
            finished,
            current: None,
            err,
        }
    }

    fn step(&mut self) -> bool {
        if self.err.is_some() {
            return false;
        }

        // Advance all iterators whose current key equals the previously yielded key.
        if let Some(cur) = self.current {
            if let Some(cur_key) = self.iterators[cur].key().map(|k| k.to_vec()) {
                for (idx, it) in self.iterators.iter_mut().enumerate() {
                    if self.finished[idx] {
                        continue;
                    }
                    if it.key() == Some(cur_key.as_slice()) && !it.next() {
                        if let Some(e) = it.error() {
                            if !e.is_not_found() {
                                self.err = Some(clone_db_error(e));
                                return false;
                            }
                        }
                        self.finished[idx] = true;
                    }
                }
            }
        }

        // Select the lexicographically smallest key; ties break in favor of lower layer index (higher priority).
        let mut best_index: Option<usize> = None;
        let mut best_key: Option<&[u8]> = None;

        for (idx, it) in self.iterators.iter().enumerate() {
            if self.finished[idx] {
                continue;
            }
            if let Some(e) = it.error() {
                if !e.is_not_found() {
                    self.err = Some(clone_db_error(e));
                    self.current = None;
                    return false;
                }
            }
            let Some(k) = it.key() else {
                continue;
            };
            if best_key.is_none_or(|bk| k < bk) {
                best_index = Some(idx);
                best_key = Some(k);
            }
        }

        self.current = best_index;
        best_index.is_some()
    }
}

impl StorageIterator for MergedIterator {
    fn next(&mut self) -> bool {
        self.step()
    }

    fn prev(&mut self) -> bool {
        if self.err.is_none() {
            self.err = Some(DbError::ReverseIterationNotSupported);
        }
        false
    }

    fn last(&mut self) -> bool {
        if self.err.is_none() {
            self.err = Some(DbError::ReverseIterationNotSupported);
        }
        false
    }

    fn key(&self) -> Option<&[u8]> {
        if self.error().is_some() {
            return None;
        }
        self.current.and_then(|idx| self.iterators[idx].key())
    }

    fn value(&self) -> Option<&[u8]> {
        if self.error().is_some() {
            return None;
        }
        self.current.and_then(|idx| self.iterators[idx].value())
    }

    fn error(&self) -> Option<&DbError> {
        if let Some(ref e) = self.err {
            return Some(e);
        }
        self.iterators
            .iter()
            .find_map(|it| it.error().filter(|e| !e.is_not_found()))
    }

    fn release(&mut self) {
        for it in &mut self.iterators {
            it.release();
        }
    }
}

fn clone_db_error(e: &DbError) -> DbError {
    match e {
        DbError::NotFound => DbError::NotFound,
        DbError::Closed => DbError::Closed,
        DbError::ReverseIterationNotSupported => DbError::ReverseIterationNotSupported,
        DbError::InvalidPatchDump(s) => DbError::InvalidPatchDump(s.clone()),
        DbError::Unsupported(s) => DbError::Unsupported(s.clone()),
        DbError::Fjall(fe) => DbError::Other(fe.to_string()),
        DbError::Other(s) => DbError::Other(s.clone()),
    }
}
