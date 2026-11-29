//! Storage key prefixes and rollback depth constants for `chain/cache/storage`.
//!
//! 1:1 port of Go `chain/cache/storage/keys.go` and prefix constants in `db.go`.

/// Number of recent momentum rollback patches retained by `CacheDbManager` (`100`).
pub const ROLLBACK_CACHE_SIZE: usize = 100;

/// Frontier identifier key inside the cache `0x55` namespace (`[0x00]`).
pub const FRONTIER_IDENTIFIER_KEY: &[u8] = &[0];

/// Live cache namespace prefix (`0x55` = 85; `full_delete = true`).
pub const STORAGE_BYTE: &[u8] = &[85];

/// Per-height cache rollback patch prefix (`0x77` = 119).
pub const ROLLBACK_BYTE: &[u8] = &[119];

/// Returns how many momentums' rollback patches the cache retains (`100`).
#[inline]
pub const fn get_rollback_cache_size() -> usize {
    ROLLBACK_CACHE_SIZE
}
