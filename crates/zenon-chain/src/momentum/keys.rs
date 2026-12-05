//! Key prefixes for the momentum-chain database (`chain/momentum/keys.go`).
//!
//! Prefixes `0..=2` are reserved by `zenon_store` / `crate::store` (frontier identifier,
//! hash->height, height->serialized Momentum).

/// Per-account store subset prefix (`0x03 || addr[20] || subkey`).
pub const ACCOUNT_STORE_PREFIX: &[u8] = &[3];
/// Per-account mailbox subset prefix (`0x04 || addr[20] || subkey`).
pub const ACCOUNT_MAILBOX_PREFIX: &[u8] = &[4];
/// Block confirmation momentum height prefix (`0x05 || block_hash[32] -> be_u64`).
pub const BLOCK_CONFIRMATION_HEIGHT_PREFIX: &[u8] = &[5];
/// Cached per-address ZNN balance prefix (`0x08 || addr[20] -> BigIntToBytes (32B BE)`).
pub const ACCOUNT_ZNN_BALANCE_PREFIX: &[u8] = &[8];
/// Confirmed account-block hash -> `AccountHeaderProto` index (`0x09 || block_hash[32]`).
pub const ACCOUNT_HEADER_BY_HASH_PREFIX: &[u8] = &[9];
