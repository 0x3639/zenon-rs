//! Node-local metadata storage outside versioned ledger state (`MetadataStore`).
//!
//! 1:1 port of Go `common/db/metadata.go`.

use super::interfaces::DbError;

/// Implemented by managers that persist small node-local values (such as
/// `b"genesis-spork-address"`) outside the versioned ledger state (`db.MetadataStore`).
///
/// Metadata keys live under prefix `0x6d` (`109`), never enter any version, patch, or
/// `ChangesHash`, and survive `Add` and `Pop`.
///
/// - `get_metadata` returns `Ok(None)` when the key was never written.
/// - `put_metadata` fsyncs (`PersistMode::SyncAll`) before returning `Ok(())`.
pub trait MetadataStore: Send + Sync {
    fn get_metadata(&self, key: &[u8]) -> Result<Option<Vec<u8>>, DbError>;
    fn put_metadata(&self, key: &[u8], value: &[u8]) -> Result<(), DbError>;
}
