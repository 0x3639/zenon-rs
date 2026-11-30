//! Zenon engine, JSON-RPC 2.0 server/APIs/subscriptions, Node lifecycle, and mock node harness.
//!
//! 1:1 behavioral port of Go packages `zenon/`, `zenon/mock/`, `node/`, `rpc/`, `rpc/server/`,
//! `rpc/api/`, `rpc/api/subscribe/`, and `rpc/api/embedded/`.

#![forbid(unsafe_code)]

pub mod node;
pub mod rpc;
pub mod zenon;

/// Re-export of the mock node harness (`zenon/mock`) at crate root per `PORTING.md`.
pub use zenon::mock;
