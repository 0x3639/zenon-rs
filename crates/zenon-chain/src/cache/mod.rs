//! Derived chain cache (`CacheStore`, `CacheView`, `CacheExtractor`) coalesced onto
//! `zenon-store` (`TableId::ChainCache` + `TableId::ChainCacheRb`).
//!
//! 1:1 behavioral port of Go `chain/cache/` without a separate LSM database.

pub mod account;
pub mod extractor;
pub mod keys;
pub mod position;
pub mod spork;
pub mod store;

pub use account::{CHAIN_PLASMA_KEY_PREFIX, FUSED_AMOUNT_KEY_PREFIX};
pub use extractor::{CacheExtractor, ExtractedPlasmaChange};
pub use keys::{
    get_rollback_cache_size, ACCOUNT_CACHE_KEY_PREFIX, FRONTIER_IDENTIFIER_KEY,
    ROLLBACK_CACHE_SIZE, SPORK_CACHE_KEY_PREFIX,
};
pub use position::{chain_cache_position, CachePosition, CACHE_REORG_DEPTH};
pub use spork::SPORK_INFO_KEY_PREFIX;
pub use store::{
    new_cache_store, read_cache_frontier_identifier, read_cache_frontier_identifier_kv, CacheStore,
    CacheView,
};
