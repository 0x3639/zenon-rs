//! Tombstone-aware database decorator (`enableDeleteDB` / `enableDeleteIterator`).
//!
//! 1:1 port of Go `common/db/enable_delete.go`:
//! - Live value encoding: `[0x00] || value` (`EXISTS_BYTE`).
//! - Deleted tombstone (`full_delete == false`): `[]` (0-byte empty slice) -> reads as `NotFound`.
//! - Physical deletion (`full_delete == true`): calls underlying `delete(key)`.
//! - Iterator `next()`, `prev()`, and `last()` skip tombstones (`raw.len() == 0`) while
//!   preserving present empty payloads (`raw == [0x00]`, returned as `&[]`).

use std::sync::Arc;

use crate::bytes::join_bytes;

use super::interfaces::{Db, DbError, PatchReplayer, RawDb, StorageIterator};
use super::keys::EXISTS_BYTE;
use super::memdb::new_mem_db_internal;
use super::merged::MergedDb;
use super::patch::{apply_patch, Patch};
use super::subdb::SubDb;

pub(crate) struct EnableDeleteDb {
    inner: Arc<dyn RawDb>,
    full_delete: bool,
}

impl EnableDeleteDb {
    pub(crate) fn new(inner: Arc<dyn RawDb>, full_delete: bool) -> Arc<Self> {
        Arc::new(Self { inner, full_delete })
    }
}

pub(crate) fn enable_delete(inner: Arc<dyn RawDb>, full_delete: bool) -> Arc<dyn Db> {
    EnableDeleteDb::new(inner, full_delete)
}

impl Db for EnableDeleteDb {
    fn has(&self, key: &[u8]) -> Result<bool, DbError> {
        match self.inner.get(key) {
            Ok(data) => Ok(!data.is_empty()),
            Err(DbError::NotFound) => Ok(false),
            Err(e) => Err(e),
        }
    }

    fn get(&self, key: &[u8]) -> Result<Vec<u8>, DbError> {
        let data = self.inner.get(key)?;
        if data.is_empty() {
            return Err(DbError::NotFound);
        }
        Ok(data[1..].to_vec())
    }

    fn put(&self, key: &[u8], value: &[u8]) -> Result<(), DbError> {
        self.inner.put(key, &join_bytes(&[EXISTS_BYTE, value]))
    }

    fn delete(&self, key: &[u8]) -> Result<(), DbError> {
        if self.full_delete {
            self.inner.delete(key)
        } else {
            self.inner.put(key, &[])
        }
    }

    fn new_iterator(&self, prefix: &[u8]) -> Box<dyn StorageIterator> {
        Box::new(EnableDeleteIterator {
            inner: self.inner.new_iterator(prefix),
        })
    }

    fn changes(&self) -> Result<Patch, DbError> {
        let raw_patch = self.inner.changes_internal(&[])?;

        struct DecodePatch {
            out: Patch,
        }
        impl PatchReplayer for DecodePatch {
            fn put(&mut self, key: &[u8], value: &[u8]) {
                if value.is_empty() {
                    self.out.delete(key);
                } else {
                    self.out.put(key, &value[1..]);
                }
            }

            fn delete(&mut self, _key: &[u8]) {
                unreachable!("MemDbRaw::changes_internal only emits Put operations");
            }
        }

        let mut decoder = DecodePatch { out: Patch::new() };
        raw_patch.replay(&mut decoder);
        Ok(decoder.out)
    }

    fn snapshot(&self) -> Arc<dyn Db> {
        enable_delete(
            MergedDb::new(vec![new_mem_db_internal(), Arc::clone(&self.inner)]),
            self.full_delete,
        )
    }

    fn apply(&self, patch: &Patch) -> Result<(), DbError> {
        apply_patch(self, patch)
    }

    fn subset(&self, prefix: &[u8]) -> Arc<dyn Db> {
        enable_delete(
            SubDb::new(prefix, Arc::clone(&self.inner)),
            self.full_delete,
        )
    }

    fn overlay_depth(&self) -> usize {
        self.inner.overlay_depth()
    }
}

struct EnableDeleteIterator {
    inner: Box<dyn StorageIterator>,
}

impl StorageIterator for EnableDeleteIterator {
    fn next(&mut self) -> bool {
        while self.inner.next() {
            if self.inner.value().is_some_and(|v| !v.is_empty()) {
                return true;
            }
        }
        false
    }

    fn prev(&mut self) -> bool {
        while self.inner.prev() {
            if self.inner.value().is_some_and(|v| !v.is_empty()) {
                return true;
            }
        }
        false
    }

    fn last(&mut self) -> bool {
        if !self.inner.last() {
            return false;
        }
        if self.inner.value().is_some_and(|v| !v.is_empty()) {
            return true;
        }
        self.prev()
    }

    fn key(&self) -> Option<&[u8]> {
        self.inner.key()
    }

    fn value(&self) -> Option<&[u8]> {
        let raw = self.inner.value()?;
        if raw.is_empty() {
            None
        } else {
            Some(&raw[1..])
        }
    }

    fn error(&self) -> Option<&DbError> {
        self.inner.error()
    }

    fn release(&mut self) {
        self.inner.release();
    }
}
