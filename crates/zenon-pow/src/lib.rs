//! SHA3-256 Proof-of-Work and Dynamic Plasma resource pricing (`pow` + `dp`).
//!
//! 1:1 behavioral port of Go packages `pow/` and `dp/`, plus the pure pre-DP conversion and
//! base-plasma calculation helpers shared with `zenon-vm`.

#![forbid(unsafe_code)]

pub mod dp;
pub mod pow;

pub use dp::{
    BasePlasmaError, DpError, DynamicPlasma, ERR_BLOCK_PRICE_SAME, ERR_BLOCK_PRICE_WORSE,
};
