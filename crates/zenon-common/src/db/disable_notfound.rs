//! Decorator converting `DbError::NotFound` into `Ok(Vec::new())` for embedded contract storage.
//!
//! 1:1 port of Go `common/db/dissable_notfound.go`.

use std::sync::Arc;

use super::interfaces::{Db, DbError, StorageIterator};
use super::patch::Patch;

struct DisableNotFoundDb {
    inner: Arc<dyn Db>,
}

impl Db for DisableNotFoundDb {
    fn get(&self, key: &[u8]) -> Result<Vec<u8>, DbError> {
        match self.inner.get(key) {
            Err(DbError::NotFound) => Ok(Vec::new()),
            other => other,
        }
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

    fn overlay_depth(&self) -> usize {
        self.inner.overlay_depth()
    }
}

/// Wraps `db` so that `get` returns `Ok(Vec::new())` for missing keys instead of
/// [`DbError::NotFound`] (`db.DisableNotFound`).
pub fn disable_not_found(db: Arc<dyn Db>) -> Arc<dyn Db> {
    Arc::new(DisableNotFoundDb { inner: db })
}
