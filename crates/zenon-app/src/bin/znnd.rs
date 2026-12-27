#![forbid(unsafe_code)]

//! Command `znnd` is the official Zenon Network of Momentum node client.

use std::process::ExitCode;

fn main() -> ExitCode {
    zenon_app::cli::run()
}
