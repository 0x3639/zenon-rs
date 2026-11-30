#![forbid(unsafe_code)]

//! Command `znnd` is the official Zenon Network of Momentum node client.
//!
//! 1:1 port of Go `cmd/znnd/main.go`.

fn main() {
    zenon_app::cli::run();
}
