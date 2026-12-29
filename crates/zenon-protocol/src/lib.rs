//! Zenon P2P wire protocol manager, multi-core sync pipeline (Stages 1–5 + Stage 4b),
//! downloader, fetcher, chain bridge, and broadcaster.
//!
//! 1:1 behavioral port of Go `protocol/`, `protocol/downloader/`, and `protocol/fetcher/`,
//! upgraded with the v2 multi-core pipeline (`src/pipeline/`), `define_error!` [`ProtocolError`],
//! C3 anti-poisoning [`ProtocolError::UncommittedBody`], C6 `RandomState` maps, and concrete
//! v2 `zenon-chain` / `zenon-store` / `zenon-vm` integration.

#![forbid(unsafe_code)]

pub mod attribution;
pub mod blocks_reply;
pub mod broadcaster;
pub mod chain_bridge;
pub mod clock;
pub mod deferred_txs;
pub mod downloader;
pub mod error;
pub mod fetcher;
pub mod handler;
pub mod interfaces;
pub mod peer;
pub mod peer_broadcast;
pub mod pipeline;
pub mod protocol;
pub mod quarantine;
pub mod rebroadcast;
pub mod request_budget;
pub mod sidechain_rejection;
pub mod sync;
pub mod tx_batcher;

#[cfg(test)]
mod handler_decode_gather_tests;
#[cfg(test)]
mod tests;

pub use broadcaster::{new_broadcaster, new_broadcaster_with_fatal, BroadcasterImpl};
pub use chain_bridge::{new_chain_bridge, new_chain_bridge_with_clock, ChainBridgeImpl};
pub use clock::{process_exit_fatal_handler, tokio_now, FatalHandler, NowFn, SteppedClock};
pub use error::{Error, ProtocolError, Result};
pub use handler::ProtocolManager;
pub use interfaces::{
    Broadcaster, BuildMomentum, ChainBridge, ChainManager, GossipAdmission, InsertAccountBlock,
    InsertChainResult, SyncInfo, SyncState, TxPool,
};
pub use protocol::*;
