//! Raw iterator decorator skipping tombstones and 1-byte empty values (`skipDeletedDb`).
//!
//! 1:1 port of Go `common/db/skip_deleted.go` (strict `val.len() > 1` check in `Next()`,
//! matching `memdb_test.go::TestMergedIterators` and `versioned_db.go:672`).

use std::sync::Arc;

use super::interfaces::{DbError, RawDb, StorageIterator};
use super::patch::Patch;

pub(crate) struct SkipDeletedDb {
    inner: Arc<dyn RawDb>,
}

impl SkipDeletedDb {
    pub(crate) fn new(inner: Arc<dyn RawDb>) -> Arc<Self> {
        Arc::new(Self { inner })
    }
}

impl RawDb for SkipDeletedDb {
    fn get(&self, key: &[u8]) -> Result<Vec<u8>, DbError> {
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
        Box::new(SkipDeletedIterator {
            inner: self.inner.new_iterator(prefix),
        })
    }

    fn changes_internal(&self, prefix: &[u8]) -> Result<Patch, DbError> {
        self.inner.changes_internal(prefix)
    }

    fn overlay_depth(&self) -> usize {
        self.inner.overlay_depth()
    }
}

struct SkipDeletedIterator {
    inner: Box<dyn StorageIterator>,
}

impl StorageIterator for SkipDeletedIterator {
    fn next(&mut self) -> bool {
        while self.inner.next() {
            if let Some(val) = self.inner.value() {
                if val.len() > 1 {
                    return true;
                }
            }
        }
        false
    }

    fn prev(&mut self) -> bool {
        self.inner.prev()
    }

    fn last(&mut self) -> bool {
        self.inner.last()
    }

    fn key(&self) -> Option<&[u8]> {
        self.inner.key()
    }

    fn value(&self) -> Option<&[u8]> {
        self.inner.value()
    }

    fn error(&self) -> Option<&DbError> {
        self.inner.error()
    }

    fn release(&mut self) {
        self.inner.release();
    }
}
