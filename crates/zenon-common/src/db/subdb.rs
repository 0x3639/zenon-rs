//! Prefixed sub-database decorator (`subDB` / `subIterator`).
//!
//! 1:1 port of Go `common/db/subdb.go`.

use std::sync::Arc;

use crate::bytes::join_bytes;

use super::interfaces::{DbError, PatchReplayer, RawDb, StorageIterator};
use super::patch::Patch;

pub(crate) struct SubDb {
    prefix: Vec<u8>,
    inner: Arc<dyn RawDb>,
}

impl SubDb {
    pub(crate) fn new(prefix: &[u8], inner: Arc<dyn RawDb>) -> Arc<Self> {
        Arc::new(Self {
            prefix: prefix.to_vec(),
            inner,
        })
    }
}

impl RawDb for SubDb {
    fn get(&self, key: &[u8]) -> Result<Vec<u8>, DbError> {
        self.inner.get(&join_bytes(&[&self.prefix, key]))
    }

    fn has(&self, key: &[u8]) -> Result<bool, DbError> {
        self.inner.has(&join_bytes(&[&self.prefix, key]))
    }

    fn put(&self, key: &[u8], value: &[u8]) -> Result<(), DbError> {
        self.inner.put(&join_bytes(&[&self.prefix, key]), value)
    }

    fn delete(&self, key: &[u8]) -> Result<(), DbError> {
        self.inner.delete(&join_bytes(&[&self.prefix, key]))
    }

    fn new_iterator(&self, prefix: &[u8]) -> Box<dyn StorageIterator> {
        let full_prefix = join_bytes(&[&self.prefix, prefix]);
        Box::new(SubIterator {
            prefix_len: self.prefix.len(),
            inner: self.inner.new_iterator(&full_prefix),
        })
    }

    fn changes_internal(&self, prefix: &[u8]) -> Result<Patch, DbError> {
        let full_prefix = join_bytes(&[&self.prefix, prefix]);
        let changes = self.inner.changes_internal(&full_prefix)?;

        struct StripPrefix {
            prefix_len: usize,
            out: Patch,
        }
        impl PatchReplayer for StripPrefix {
            fn put(&mut self, key: &[u8], value: &[u8]) {
                self.out.put(&key[self.prefix_len..], value);
            }

            fn delete(&mut self, key: &[u8]) {
                self.out.delete(&key[self.prefix_len..]);
            }
        }

        let mut stripper = StripPrefix {
            prefix_len: self.prefix.len(),
            out: Patch::new(),
        };
        changes.replay(&mut stripper);
        Ok(stripper.out)
    }

    fn overlay_depth(&self) -> usize {
        self.inner.overlay_depth()
    }
}

struct SubIterator {
    prefix_len: usize,
    inner: Box<dyn StorageIterator>,
}

impl StorageIterator for SubIterator {
    fn next(&mut self) -> bool {
        self.inner.next()
    }

    fn prev(&mut self) -> bool {
        self.inner.prev()
    }

    fn last(&mut self) -> bool {
        self.inner.last()
    }

    fn key(&self) -> Option<&[u8]> {
        self.inner.key().map(|k| &k[self.prefix_len..])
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
