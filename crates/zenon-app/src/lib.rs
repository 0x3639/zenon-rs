//! CLI application manager and `libznn` FFI entrypoints.
//!
//! The programs of go-zenon-v1's `cmd/`, except the fuzzer, which is an example of `zenon-node`.

#![deny(unsafe_code)]

pub mod action_license;
pub mod cli;
pub mod config;
pub mod controller;
mod crash;
pub mod error;
pub mod flags;
pub mod goflag;
#[allow(unsafe_code)]
pub mod libznn;
pub mod plasma_setvars;
mod rollback;
mod signals;

pub use cli::run;
pub use config::{apply_flags_to_config, make_config, read_config_from_file};
pub use controller::Controller;
pub use error::{AppError, Result};
