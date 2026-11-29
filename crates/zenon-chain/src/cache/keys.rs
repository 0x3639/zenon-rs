//! Top-level key prefixes inside `chain/cache` (`chain/cache/keys.go`).

/// Per-account cache entries (`0x03 || {0x00, 0x01} || addr[20] || be_u64(height)`).
pub const ACCOUNT_CACHE_KEY_PREFIX: &[u8] = &[3];
/// Spork cache entries (`0x04 || 0x00 || spork_id[32] || be_u64(height)`).
pub const SPORK_CACHE_KEY_PREFIX: &[u8] = &[4];
