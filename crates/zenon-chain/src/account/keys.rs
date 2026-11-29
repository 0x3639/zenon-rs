//! Key prefixes for the per-account database (`chain/account/keys.go`).
//!
//! Prefixes `0..=2` are reserved by `zenon_common::db::store` (frontier identifier,
//! hash->height, height->serialized AccountBlock).

/// Account token balance prefix (`0x03 || zts[10] -> BigIntToBytes (32B BE)`).
pub const BALANCE_KEY_PREFIX: &[u8] = &[3];
/// Embedded-contract ABI storage subset prefix (`0x04 || contract_key`).
pub const STORAGE_KEY_PREFIX: &[u8] = &[4];
/// Cumulative chain plasma key (`0x05 -> BigIntToBytes (32B BE)`).
pub const CHAIN_PLASMA_KEY: &[u8] = &[5];
/// Received send-block marker prefix (`0x06 || send_hash[32] -> be_u64(1)`).
pub const RECEIVED_BLOCK_PREFIX: &[u8] = &[6];
/// Embedded sequencer last-received cursor (`0x07 -> be_u64`).
pub const SEQUENCER_LAST_RECEIVED_KEY: &[u8] = &[7];

/// Implicit status of hashes with no received marker.
pub const RECEIVE_STATUS_UNKNOWN: u64 = 0;
/// Stored value under [`RECEIVED_BLOCK_PREFIX`] for consumed send blocks.
pub const RECEIVED: u64 = 1;
