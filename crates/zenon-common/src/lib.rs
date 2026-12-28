//! Foundational L0 types, stack/wire arithmetic, codecs (`protowire`, `rlp`, `go_json`, `encoding`,
//! `ascii`), crypto primitives, synchronization/runtime helpers, backend-agnostic KV traits
//! (`storage`), protocol parameters, and build metadata for `zenon-rs`.
//!
//! 1:1 behavioral port of Go packages `metadata`, `common`, `common/crypto`, and `common/types`.

#![forbid(unsafe_code)]

pub mod ascii;
pub mod atomic_view;
pub mod bytes;
pub mod cancel;
pub mod crypto;
pub mod encoding;
pub mod errors;
pub mod fs_lock;
pub mod go_fmt;
pub mod go_fs;
mod go_is_print;
pub mod go_json;
pub mod go_net;
pub mod go_unmarshal;
pub mod go_url;
pub mod hash;
pub mod letter_case;
pub mod logs;
pub mod lru;
pub mod math;
pub mod metadata;
pub mod panics;
pub mod params;
pub mod protowire;
pub mod rand;
pub mod rlp;
pub mod storage;
pub mod sync;
pub mod task;
pub mod ticker;
pub mod time;
pub mod types;
