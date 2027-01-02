//! O(1) materialized in-RAM chain indexes (`docs/ARCHITECTURE_UPGRADE_PLAN.md` §5.3).
//!
//! - [`SporkIndex`]: lock-free atomic frontier bitmask + `L6` spork table with height-1 guard,
//!   delayed-activation `cache_active_height`, legacy embedded implication ladder, 512-height
//!   undo ring, and `tokio::sync::watch` notification for `LIBP2P_SPORK`.
//! - [`TimestampIndex`]: 65,536-entry paged append-only timestamp table (`L6`) replacing disk
//!   `MomentumProto` binary searches with O(log N) in-RAM `partition_point` (~40 ns).
//! - [`DelegationIndex`]: incremental active-pillar & delegator ZNN weight index (`L6`) with a
//!   512-height undo ring and 4-entry epoch delegation LRU cache.

#![forbid(unsafe_code)]

use std::collections::VecDeque;

use zenon_common::types::{Address, ADDRESS_SIZE};

pub mod delegation_index;
pub mod spork_index;
mod time_file;
pub mod time_index;

pub use delegation_index::{
    DelegationIndex, PillarEntry, DELEGATION_EPOCH_CACHE_CAP, DELEGATION_UNDO_DEPTH,
};
pub use spork_index::{
    SporkEntry, SporkIndex, BIT_ACCELERATOR, BIT_BRIDGE_AND_LIQUIDITY, BIT_DYNAMIC_PLASMA,
    BIT_EMBEDDED_REFUND, BIT_EPOCH_REWARD_TERMS, BIT_HTLC, BIT_LIBP2P, BIT_PTLC, SPORK_UNDO_DEPTH,
};
pub use time_index::{system_time_to_unix_nanos, TimestampIndex, TIMESTAMP_PAGE_SIZE};

/// Length of `[0x03] || contract_addr[20] || [0x04]` in `NomState`.
pub(crate) const CONTRACT_STORAGE_PREFIX_LEN: usize = 1 + ADDRESS_SIZE + 1;
/// Length of `[0x03] || contract_addr[20] || [0x04] || var_prefix[1]` in `NomState`.
pub(crate) const CONTRACT_VAR_PREFIX_LEN: usize = CONTRACT_STORAGE_PREFIX_LEN + 1;

/// Builds compile-time `[0x03] || contract[20] || [0x04] || var_prefix` for `NomState` scans.
pub(crate) const fn contract_var_prefix(
    contract: Address,
    var_prefix: u8,
) -> [u8; CONTRACT_VAR_PREFIX_LEN] {
    let mut out = [0u8; CONTRACT_VAR_PREFIX_LEN];
    out[0] = 3; // ACCOUNT_STORE_PREFIX
    let bytes = contract.0;
    let mut i = 0;
    while i < ADDRESS_SIZE {
        out[1 + i] = bytes[i];
        i += 1;
    }
    out[1 + ADDRESS_SIZE] = 4; // STORAGE_KEY_PREFIX
    out[CONTRACT_STORAGE_PREFIX_LEN] = var_prefix;
    out
}

/// Checks whether a contiguous undo ring covers every step from `cur_height` down to `target_height`.
pub(crate) fn can_unwind_ring<T>(
    undo: &VecDeque<T>,
    cur_height: u64,
    target_height: u64,
    bounds: impl Fn(&T) -> (u64, u64),
) -> bool {
    let mut expected = cur_height;
    for entry in undo.iter().rev() {
        let (h, prev_h) = bounds(entry);
        if h != expected {
            return false;
        }
        expected = prev_h;
        if expected == target_height {
            return true;
        }
        if expected < target_height {
            return false;
        }
    }
    false
}

#[cfg(test)]
pub(crate) mod test_util {
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};

    use zenon_store::{FlushPolicy, StoreConfig, VersionedStore};

    static COUNTER: AtomicU64 = AtomicU64::new(0);

    pub(crate) struct TestStore {
        pub(crate) store: VersionedStore,
        dir: PathBuf,
    }

    impl TestStore {
        pub(crate) fn open() -> Self {
            let id = COUNTER.fetch_add(1, Ordering::Relaxed);
            let dir = std::env::temp_dir().join(format!(
                "zenon_chain_indexes_{}_{}",
                std::process::id(),
                id
            ));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).expect("create test temp dir");
            let cfg = StoreConfig {
                hot_cache_bytes: 64 * 1024,
                flush_policy: FlushPolicy {
                    max_count: 1,
                    ..FlushPolicy::default()
                },
                ..StoreConfig::default()
            };
            let store = VersionedStore::open_mem(&dir, cfg).expect("open_mem test store");
            Self { store, dir }
        }
    }

    impl Drop for TestStore {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }
}
