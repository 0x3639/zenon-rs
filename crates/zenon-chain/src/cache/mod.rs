//! Derived chain cache (`CacheStore`) and persistent cache storage (`storage`).
//!
//! 1:1 port of Go `chain/cache/` and `chain/cache/storage/`.

pub mod account;
pub mod extractor;
pub mod keys;
pub mod spork;
pub mod storage;
pub mod store;

pub use account::{CHAIN_PLASMA_KEY_PREFIX, FUSED_AMOUNT_KEY_PREFIX};
pub use keys::{ACCOUNT_CACHE_KEY_PREFIX, SPORK_CACHE_KEY_PREFIX};
pub use spork::SPORK_INFO_KEY_PREFIX;
pub use store::{new_cache_store, CacheStore};
