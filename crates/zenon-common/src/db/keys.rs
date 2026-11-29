//! Bookkeeping and top-level key prefixes for versioned key-value stores.
//!
//! 1:1 port of Go `common/db/keys.go`, `versioned_db.go` prefixes, `enable_delete.go`, and `metadata.go`.

/// Bookkeeping key holding the latest frontier [`crate::types::HashHeight`] protobuf (`[0x00]`).
pub const FRONTIER_IDENTIFIER_KEY: &[u8] = &[0x00];

/// Bookkeeping prefix mapping `hash[32] -> be_u64(height)` (`[0x01]`).
pub const HEIGHT_BY_HASH_PREFIX: &[u8] = &[0x01];

/// Bookkeeping prefix mapping `be_u64(height) -> serialized commit` (`[0x02]`).
pub const ENTRY_BY_HEIGHT_PREFIX: &[u8] = &[0x02];

/// Top-level prefix for live frontier state inside [`crate::db::LdbManager`] (`[0x55]` = `85`).
pub const FRONTIER_BYTE: &[u8] = &[85];

/// Top-level prefix for per-height forward patches inside [`crate::db::LdbManager`] (`[0x66]` = `102`).
pub const PATCH_BYTE: &[u8] = &[102];

/// Top-level prefix for per-height rollback patches inside [`crate::db::LdbManager`] (`[0x77]` = `119`).
pub const ROLLBACK_BYTE: &[u8] = &[119];

/// Top-level prefix for node-local metadata outside versioned state (`[0x6d]` = `109`).
pub const METADATA_BYTE: &[u8] = &[109];

/// Presence prefix byte written by `EnableDeleteDb` before live values (`[0x00]`).
/// A 1-byte `[0x00]` represents a present key with an empty payload; a 0-byte `[]` is a tombstone.
pub const EXISTS_BYTE: &[u8] = &[0x00];
