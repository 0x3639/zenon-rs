//! Pure-Rust v2 storage engine for `zenon-rs`:
//! - [`HeightLog`] (`heights.idx` + rolling CRC-32C `seg_NNNNNN.dat` segments, lock-free `pread`)
//! - [`AtomicSnapFile`] (`ZSNP` SHA3-256 atomic snapshot envelope)
//! - [`RedbEngine`] (`redb` 5.0 CoW B+Tree, 5 tables, `Durability::Immediate`, monotonic `commit_tx_id`) and [`MemEngine`]
//! - [`WriteOnceStore`] (crash-safe immutable sorted runs + 14-bit/key Bloom filters for the 8 write-once `NomState` prefixes)
//! - [`HotStateCache`] (256-shard C1 `committed_tx_id`-coherent RAM cache)
//! - [`FlatOverlay`] + [`AccountKeyBuf`] + [`StateView`] (single-owner arena overlay & 1-byte `ChainCache` tag)
//! - [`HistoricalView`] + [`RollbackCache`] (lock-free ancestor reconstruction) and
//!   [`HistoricalStepper`] (many ancestors in one walk)
//! - [`VersionedStore`] + [`FrontierView`] + [`StagedBatchView`] + [`FinalityWatermark`] (B3+C1 Stage-5 FIFO flusher)

#![forbid(unsafe_code)]

pub mod batch_committer;
pub mod engine;
pub mod error;
pub mod height_log;
pub mod historical;
pub mod hot_cache;
pub mod offline;
pub mod overlay;
pub mod patch;
pub mod snap_file;
pub mod write_once;

pub use batch_committer::{
    chain_cache_rb_key, entry_by_height_key, height_by_hash_key, parse_entry_by_height_key,
    read_frontier_from_snapshot, FinalityWatermark, FlushPolicy, FrontierView, MomentumCommitInput,
    PinnedStagedView, StagedBatchView, StoreConfig, VersionedStore, CHAIN_CACHE_ROLLBACK_WINDOW,
    DEFAULT_FLUSH_MAX_AGE, DEFAULT_FLUSH_MAX_COUNT, DEFAULT_FLUSH_MAX_STAGED_BYTES,
    DEFAULT_REDB_CACHE_BYTES, ENTRY_BY_HEIGHT_PREFIX, FRONTIER_IDENTIFIER_KEY,
    HEIGHT_BY_HASH_PREFIX,
};
pub use engine::{
    prefix_upper_bound, KvIter, MemEngine, RedbEngine, StateBackend, StateSnapshot, TableId,
    TableWrite, WriteBatch, COMMIT_TX_ID_KEY,
};
pub use error::StoreError;
pub use height_log::{
    HeightLog, HeightLogConfig, HeightLogPin, HeightRecord, HeightRecordRef, RemovedRecords,
    REMOVED_RECORDS_MAX_BYTES,
};
pub use historical::{DeltaMap, HistoricalStepper, HistoricalView, RollbackCache};
pub use hot_cache::{
    default_budget_for_ram, CacheLookup, CachedValue, HotCacheStats, HotStateCache,
    DEFAULT_HOT_CACHE_BYTES, NUM_SHARDS,
};
pub use offline::{compact_store, UnchangedStore};
pub use overlay::{
    decode_cache_value, encode_cache_value, encode_cache_value_into, AccountKeyBuf, FlatOverlay,
    StateView, ValueSpan, CACHE_PRESENT_TAG,
};
pub use patch::{
    append_entry_to_buf, entry_encoded_len, stream_patch_hash, Patch, PatchHasher, TAG_DELETE,
    TAG_PUT,
};
pub use snap_file::AtomicSnapFile;
pub use write_once::{
    is_write_once_key, range_may_overlap_write_once, size_tier, PreparedWriteOnceCommit, RunMeta,
    WriteOnceManifest, WriteOnceRangeIter, WriteOnceSnapshot, WriteOnceStore, WO_MANIFEST_META_KEY,
    WRITE_ONCE_BLOOM_BITS_PER_KEY, WRITE_ONCE_BLOOM_K, WRITE_ONCE_DIR_NAME, WRITE_ONCE_FANOUT,
    WRITE_ONCE_MAX_LEVEL, WRITE_ONCE_MAX_RUNS,
};
