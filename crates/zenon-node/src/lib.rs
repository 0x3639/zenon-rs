//! Zenon engine, JSON-RPC 2.0 server/APIs/subscriptions, Node lifecycle, and mock node harness.
//!
//! 1:1 behavioral port of Go packages `zenon/`, `zenon/mock/`, `node/`, `rpc/`, `rpc/server/`,
//! `rpc/api/`, `rpc/api/subscribe/`, and `rpc/api/embedded/`.

#![forbid(unsafe_code)]

pub mod node;
pub mod os_info;
pub mod rpc;
pub mod zenon;

/// Boxed `Send` future used by asynchronous trait methods across the crate.
pub type BoxFuture<'a, T> = std::pin::Pin<Box<dyn std::future::Future<Output = T> + Send + 'a>>;

/// Re-export of the mock node harness (`zenon/mock`) at crate root per `PORTING.md`.
pub use zenon::mock;

/// Whether this build links the test-only `bend-faults` fault-injection hooks of `zenon-vm`
/// ([`zenon_vm::bend_faults::COMPILED_IN`]). Production entry points must refuse to run a node
/// when this is `true`.
pub const BEND_FAULTS_COMPILED_IN: bool = zenon_vm::bend_faults::COMPILED_IN;
