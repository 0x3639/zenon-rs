//! Spork-gated dual-stack P2P switcher (`p2p/switcher`).

pub mod oracle;
pub mod server;

pub use oracle::SporkOracle;
pub use server::{
    BackendFactory, SwitcherConfig, SwitcherServer, SwitcherServerHandle,
    DEFAULT_SPORK_POLL_INTERVAL, DEFAULT_SWAP_RETRY_BASE, DEFAULT_SWAP_RETRY_CAP,
};
