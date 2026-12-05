//! Top-level key prefixes and rollback window constants for `chain/cache`
//! (`chain/cache/keys.go` and `chain/cache/storage/keys.go`).

use zenon_store::{CHAIN_CACHE_ROLLBACK_WINDOW, FRONTIER_IDENTIFIER_KEY as STORE_FRONTIER_KEY};

/// Frontier identifier key inside `TableId::ChainCache` (`[0x00]`).
pub const FRONTIER_IDENTIFIER_KEY: &[u8] = STORE_FRONTIER_KEY;

/// Per-account cache entries (`0x03 || {0x00, 0x01} || addr[20] || be_u64(height)`).
pub const ACCOUNT_CACHE_KEY_PREFIX: &[u8] = &[3];

/// Spork cache entries (`0x04 || 0x00 || spork_id[32] || be_u64(height)`).
pub const SPORK_CACHE_KEY_PREFIX: &[u8] = &[4];

/// Number of recent momentum rollback patches retained in `TableId::ChainCacheRb` (`100`).
pub const ROLLBACK_CACHE_SIZE: usize = CHAIN_CACHE_ROLLBACK_WINDOW as usize;

/// Returns how many momentums' rollback patches the cache retains (`100`).
#[inline]
#[must_use]
pub const fn get_rollback_cache_size() -> usize {
    ROLLBACK_CACHE_SIZE
}
