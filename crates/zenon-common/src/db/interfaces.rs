//! Core database, iterator, patch replayer, commit, and transaction traits.
//!
//! 1:1 port of Go `common/db/interfaces.go`.

use std::sync::Arc;

use crate::define_error;
use crate::types::HashHeight;

use super::patch::Patch;

define_error! {
    /// Errors returned by database operations, patch decoding, and versioned managers.
    #[derive(Debug)]
    pub enum DbError {
        /// Missing key sentinel matching Go's `leveldb.ErrNotFound`.
        NotFound => "leveldb: not found",
        /// Closed database sentinel matching Go's `leveldb.ErrClosed`.
        Closed => "leveldb: closed",
        /// Malformed serialized patch dump.
        InvalidPatchDump(msg: String) => "invalid patch dump: {msg}",
        /// Reverse iteration attempted on a [`super::merged::MergedIterator`].
        ReverseIterationNotSupported => "mergedIterator does not support reverse iteration",
        /// Operation unsupported by this DB backend (e.g., `Changes` on raw on-disk DB).
        Unsupported(msg: String) => "unsupported operation: {msg}",
        /// Underlying `fjall` LSM storage error.
        #[from]
        Fjall(err: fjall::Error) => "fjall error: {err}",
        /// General storage / manager error with context message.
        Other(msg: String) => "{msg}",
    }
}

impl DbError {
    /// Returns `true` if this error is the [`DbError::NotFound`] sentinel.
    #[inline]
    pub fn is_not_found(&self) -> bool {
        matches!(self, Self::NotFound)
    }

    /// Returns `true` if this error is the [`DbError::Closed`] sentinel.
    #[inline]
    pub fn is_closed(&self) -> bool {
        matches!(self, Self::Closed)
    }
}

/// Receives the operations of a [`Patch`] in insertion order during [`Patch::replay`].
pub trait PatchReplayer {
    fn put(&mut self, key: &[u8], value: &[u8]);
    fn delete(&mut self, key: &[u8]);
}

/// One ledger entry (an account block or a momentum) being committed to a [`super::Manager`].
pub trait Commit: Send + Sync {
    fn identifier(&self) -> HashHeight;
    fn previous(&self) -> HashHeight;
    fn serialize(&self) -> Result<Vec<u8>, DbError>;
}

/// Bundles the commits of one insertion together with the state [`Patch`] they produce.
///
/// `get_commits` returns entries in chain order, oldest first.
/// `steal_changes` transfers ownership of the patch (consuming the internal reference).
pub trait Transaction: Send {
    fn get_commits(&self) -> Vec<Arc<dyn Commit>>;
    fn steal_changes(&mut self) -> Patch;
}

/// Byte-ordered key-value iterator mirroring Go's `db.StorageIterator`.
///
/// Starts positioned before the first entry. Single-backend iterators (`FjallIterator`,
/// `MemDbIterator`) support `next`, `prev`, and `last`; `MergedIterator` does not support
/// reverse iteration (`prev` and `last` record [`DbError::ReverseIterationNotSupported`]
/// and return `false`).
pub trait StorageIterator: Send {
    fn next(&mut self) -> bool;
    fn prev(&mut self) -> bool;
    fn last(&mut self) -> bool;

    fn key(&self) -> Option<&[u8]>;
    fn value(&self) -> Option<&[u8]>;
    fn error(&self) -> Option<&DbError>;
    fn release(&mut self);
}

/// Public delete-aware key-value store interface mirroring Go's `db.DB`.
///
/// - `get` returns `Err(DbError::NotFound)` for absent or tombstoned keys; `has` never returns `NotFound`.
/// - `new_iterator(prefix)` iterates all live keys beginning with `prefix` in ascending byte order.
/// - `subset(prefix)` returns a prefixed view stripping `prefix` from keys on reads and writes.
/// - `snapshot()` returns a copy-on-write view where writes accumulate in a fresh in-memory layer.
/// - `changes()` exports the writes accumulated by this instance (supported on memory/snapshot views).
pub trait Db: Send + Sync {
    fn get(&self, key: &[u8]) -> Result<Vec<u8>, DbError>;
    fn has(&self, key: &[u8]) -> Result<bool, DbError>;
    fn put(&self, key: &[u8], value: &[u8]) -> Result<(), DbError>;
    fn delete(&self, key: &[u8]) -> Result<(), DbError>;

    fn new_iterator(&self, prefix: &[u8]) -> Box<dyn StorageIterator>;
    fn subset(&self, prefix: &[u8]) -> Arc<dyn Db>;

    fn apply(&self, patch: &Patch) -> Result<(), DbError>;
    fn changes(&self) -> Result<Patch, DbError>;
    fn snapshot(&self) -> Arc<dyn Db>;

    /// Returns the number of nested `MergedDb` overlay layers beneath this view (used by Rebase tests).
    fn overlay_depth(&self) -> usize {
        0
    }
}

/// Internal raw (pre-`EnableDeleteDb`) key-value store interface mirroring Go's unexported `db.db`.
pub(crate) trait RawDb: Send + Sync {
    fn get(&self, key: &[u8]) -> Result<Vec<u8>, DbError>;
    fn has(&self, key: &[u8]) -> Result<bool, DbError>;
    fn put(&self, key: &[u8], value: &[u8]) -> Result<(), DbError>;
    fn delete(&self, key: &[u8]) -> Result<(), DbError>;

    fn new_iterator(&self, prefix: &[u8]) -> Box<dyn StorageIterator>;
    fn changes_internal(&self, prefix: &[u8]) -> Result<Patch, DbError>;

    fn overlay_depth(&self) -> usize {
        0
    }
}
