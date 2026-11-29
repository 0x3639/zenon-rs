//! Key prefixes for the per-account mailbox subset (`chain/account/mailbox/keys.go`).

/// Permanent index of every send ever addressed to this account (`0x04 || send_hash[32] -> be_u64(1)`).
pub const UNRECEIVED_BLOCK_PREFIX: &[u8] = &[4];
/// Pending index of unreceived sends (`0x05 || send_hash[32] -> be_u64(1)`).
pub const PENDING_BLOCK_PREFIX: &[u8] = &[5];
/// Mapping from send-block hash to receiving `AccountHeaderProto` (`0x06 || send_hash[32]`).
pub const BLOCK_WHICH_RECEIVES: &[u8] = &[6];
/// Sequencer counter of total headers inserted (`0x07 -> be_u64`).
pub const SEQUENCER_NUM_INSERTED_KEY: &[u8] = &[7];
/// Sequencer queue entries (`0x08 || be_u64(seq_idx) -> AccountHeaderProto`).
pub const SEQUENCER_HEADER_BY_HEIGHT_PREFIX: &[u8] = &[8];
