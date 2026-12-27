//! Core Zenon node engine (`zenon/`) and mock test harness (`zenon/mock/`).

pub mod config;
mod genesis;
pub mod interfaces;
pub mod legacy_db;
pub mod mock;
pub mod printer;
#[allow(clippy::module_inception)]
pub mod zenon;

pub use config::{Config, NodeFatalPolicy, ZenonConfig, STORE_DIR_NAME};
pub use interfaces::{BoxFuture, ErrorList, SubscribeHook, Zenon, ZenonError};
pub use printer::EventPrinter;
pub use zenon::{fatal_handler_for, new_zenon, FatalState, SporkActivationListener, ZenonImpl};
