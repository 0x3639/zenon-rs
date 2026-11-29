//! Protocol constants, consensus cadence, plasma cost model, economic parameters,
//! and VM/embedded sentinel errors.
//!
//! 1:1 port of Go `vm/constants/`.

pub mod consensus;
pub mod embedded;
pub mod errors;
pub mod plasma;

pub use consensus::*;
pub use embedded::*;
pub use errors::*;
pub use plasma::*;
