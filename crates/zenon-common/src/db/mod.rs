//! Versioned key-value storage layer (`Db`, `Patch`, `Manager`, `FjallDb`, `MemDb`, `MetadataStore`).
//!
//! 1:1 port of all 13 files in Go `common/db/`.

pub mod disable_notfound;
pub mod enable_delete;
pub mod interfaces;
pub mod keys;
pub mod leveldb;
pub mod memdb;
pub mod merged;
pub mod metadata;
pub mod patch;
pub mod skip_deleted;
pub mod store;
pub mod subdb;
pub mod versioned_db;

#[cfg(test)]
mod tests;

pub use disable_notfound::disable_not_found;
pub use interfaces::{Commit, Db, DbError, PatchReplayer, StorageIterator, Transaction};
pub use keys::{
    ENTRY_BY_HEIGHT_PREFIX, EXISTS_BYTE, FRONTIER_BYTE, FRONTIER_IDENTIFIER_KEY,
    HEIGHT_BY_HASH_PREFIX, METADATA_BYTE, PATCH_BYTE, ROLLBACK_BYTE,
};
pub use leveldb::{
    consensus_open_files_cache_capacity, ledger_open_files_cache_capacity, new_leveldb,
    new_leveldb_snapshot_wrapper, new_leveldb_wrapper, new_leveldb_wrapper_with_full_delete,
    FjallDb, FjallSnapshot, WriteBatch,
};
pub use memdb::new_mem_db;
pub use metadata::MetadataStore;
pub use patch::{
    append_patch_to_batch, apply_patch, debug_db, debug_patch, dump_db, patch_hash,
    prefix_patch_values, remove_keys, rollback_patch, Patch,
};
pub use store::{
    frontier_write_keys, get_entry_by_hash, get_entry_by_height, get_frontier_identifier,
    get_identifier_by_hash, read_frontier_identifier, set_frontier,
};
pub use versioned_db::{
    new_leveldb_manager, new_mem_db_manager, Cloneable, LdbManager, Manager, MemDbManager,
    L1_CACHE_SIZE, L2_CACHE_MAX_BYTES, L2_CACHE_SIZE, MAXIMUM_CACHE_HEIGHT_DIFFERENCE,
};
