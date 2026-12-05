//! CLI application manager and `libznn` FFI entrypoints.
//!
//! 1:1 behavioral port of Go `app/`, `cmd/znnd/`, `cmd/libznn/`,
//! `cmd/devnet-keygen/`, and `test/devnet/genesishash/`.

#![deny(unsafe_code)]

pub mod action_license;
pub mod action_version;
pub mod cli;
pub mod config;
pub mod error;
pub mod flags;
pub mod goflag;
#[allow(unsafe_code)]
pub mod libznn;
pub mod manager;
pub mod manager_libznn;
pub mod templates;

pub use cli::{run, run_async, AppController};
pub use config::{apply_flags_to_config, make_config, read_config_from_file};
pub use error::{AppError, Result};
pub use manager::{Manager, ZNND_FATAL_EXIT_CODE, ZNND_FATAL_POLICY};
pub use manager_libznn::LibznnManager;
