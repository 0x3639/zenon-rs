//! Protocol constants, Zenon Ethereum-style ABI codec, and embedded contract definitions.
//!
//! 1:1 port of Go packages `vm/constants`, `vm/abi`, and `vm/embedded/definition`.

#![forbid(unsafe_code)]

pub mod abi;
pub mod constants;
pub mod definition;

pub use abi::GoString;
