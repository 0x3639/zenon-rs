//! Zenon P2P wire protocol manager, downloader, fetcher, chain bridge, and broadcaster.
//!
//! 1:1 port of Go `protocol/`, `protocol/downloader/`, and `protocol/fetcher/`.

#![forbid(unsafe_code)]

pub mod broadcaster;
pub mod chain_bridge;
pub mod clock;
pub mod downloader;
pub mod error;
pub mod fetcher;
pub mod handler;
pub mod interfaces;
pub mod peer;
pub mod peer_broadcast;
pub mod protocol;
pub mod prque;
pub mod quarantine;
pub mod readiness;
pub mod request_budget;
pub mod sidechain_rejection;
pub mod sync;

#[cfg(test)]
mod handler_decode_gather_tests;
#[cfg(test)]
mod tests;

pub use broadcaster::{new_broadcaster, new_broadcaster_with_fatal, BroadcasterImpl};
pub use chain_bridge::{new_chain_bridge, new_chain_bridge_with_clock, ChainBridgeImpl};
pub use clock::{process_exit_fatal_handler, tokio_now, FatalHandler, NowFn, SteppedClock};
pub use error::{
    Error, GoError, ImportDeferredError, Result, Sentinel, ERR_BATCH_INCONCLUSIVE,
    ERR_BATCH_MISPLACED, ERR_BATCH_REJECTED, ERR_IMPORT_DEFERRED,
};
pub use handler::ProtocolManager;
pub use interfaces::{
    Broadcaster, ChainBridge, ChainManager, InsertChainResult, SyncInfo, SyncState, TxPool,
};
pub use protocol::*;
