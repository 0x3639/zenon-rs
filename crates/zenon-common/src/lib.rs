//! Foundational types, crypto primitives, versioned DB, protocol parameters, and build metadata
//! for `zenon-rs`.
//!
//! 1:1 port of Go packages `metadata`, `common`, `common/crypto`, `common/types`, and `common/db`.

pub mod bytes;
pub mod crypto;
pub mod db;
pub mod errors;
pub mod logs;
pub mod math;
pub mod metadata;
pub mod params;
pub mod task;
pub mod ticker;
pub mod time;
pub mod types;

/// Re-export the pure-Rust Send+Sync LSM storage engine backing `zenon_common::db`.
pub use fjall;
