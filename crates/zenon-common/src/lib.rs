//! Foundational L0 types, stack/wire arithmetic, codecs (`protowire`, `rlp`, `go_json`, `encoding`,
//! `ascii`), crypto primitives, synchronization/runtime helpers, versioned DB (migrating to
//! `zenon-store` in Phase 1), protocol parameters, and build metadata for `zenon-rs`.
//!
//! 1:1 behavioral port of Go packages `metadata`, `common`, `common/crypto`, `common/types`, and
//! `common/db`.

#![forbid(unsafe_code)]

pub mod ascii;
pub mod atomic_view;
pub mod bytes;
pub mod cancel;
pub mod crypto;
pub mod db;
pub mod encoding;
pub mod errors;
pub mod fs_lock;
pub mod go_json;
pub mod hash;
pub mod logs;
pub mod lru;
pub mod math;
pub mod metadata;
pub mod params;
pub mod protowire;
pub mod rand;
pub mod rlp;
pub mod sync;
pub mod task;
pub mod ticker;
pub mod time;
pub mod types;

/// Re-export the pure-Rust Send+Sync LSM storage engine backing `zenon_common::db` (until Phase 1).
pub use fjall;
