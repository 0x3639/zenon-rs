//! Embedded-contract ABI definitions, method/variable names, storage keys, and typed codecs.
//!
//! 1:1 port of all 13 Go files in `vm/embedded/definition/`.

pub mod accelerator;
pub mod bridge;
pub mod common;
pub mod error;
pub mod htlc;
pub mod liquidity;
pub mod pillars;
pub mod plasma;
pub mod ptlc;
pub mod sentinel;
pub mod serde_helpers;
pub mod spork;
pub mod stake;
pub mod swap;
pub mod token;

#[cfg(test)]
mod tests;

pub use crate::abi::GoString;
pub use accelerator::*;
pub use bridge::*;
pub use common::*;
pub use error::DefinitionError;
pub use htlc::*;
pub use liquidity::*;
pub use pillars::*;
pub use plasma::*;
pub use ptlc::*;
pub use sentinel::*;
pub use spork::*;
pub use stake::*;
pub use swap::*;
pub use token::*;

use zenon_common::types::{
    Address, ACCELERATOR_CONTRACT, BRIDGE_CONTRACT, HTLC_CONTRACT, LIQUIDITY_CONTRACT,
    PILLAR_CONTRACT, PLASMA_CONTRACT, PTLC_CONTRACT, SENTINEL_CONTRACT, SPORK_CONTRACT,
    STAKE_CONTRACT, SWAP_CONTRACT, TOKEN_CONTRACT,
};

use crate::abi::AbiContract;

/// Looks up the compiled [`AbiContract`] for an embedded contract address.
pub fn abi_for_address(addr: &Address) -> Option<&'static AbiContract> {
    match *addr {
        ACCELERATOR_CONTRACT => Some(&ABI_ACCELERATOR),
        BRIDGE_CONTRACT => Some(&ABI_BRIDGE),
        HTLC_CONTRACT => Some(&ABI_HTLC),
        LIQUIDITY_CONTRACT => Some(&ABI_LIQUIDITY),
        PILLAR_CONTRACT => Some(&ABI_PILLARS),
        PLASMA_CONTRACT => Some(&ABI_PLASMA),
        PTLC_CONTRACT => Some(&ABI_PTLC),
        SENTINEL_CONTRACT => Some(&ABI_SENTINEL),
        SPORK_CONTRACT => Some(&ABI_SPORK),
        STAKE_CONTRACT => Some(&ABI_STAKE),
        SWAP_CONTRACT => Some(&ABI_SWAP),
        TOKEN_CONTRACT => Some(&ABI_TOKEN),
        _ => None,
    }
}

/// Looks up the compiled [`AbiContract`] by canonical contract name (`"Accelerator"`, `"Bridge"`,
/// `"Htlc"`, `"Liquidity"`, `"Pillar"`, `"Plasma"`, `"Ptlc"`, `"Sentinel"`, `"Spork"`, `"Stake"`,
/// `"Swap"`, `"Token"`, `"Common"`).
pub fn abi_for_name(name: &str) -> Option<&'static AbiContract> {
    match name {
        "Accelerator" => Some(&ABI_ACCELERATOR),
        "Bridge" => Some(&ABI_BRIDGE),
        "Htlc" => Some(&ABI_HTLC),
        "Liquidity" => Some(&ABI_LIQUIDITY),
        "Pillar" => Some(&ABI_PILLARS),
        "Plasma" => Some(&ABI_PLASMA),
        "Ptlc" => Some(&ABI_PTLC),
        "Sentinel" => Some(&ABI_SENTINEL),
        "Spork" => Some(&ABI_SPORK),
        "Stake" => Some(&ABI_STAKE),
        "Swap" => Some(&ABI_SWAP),
        "Token" => Some(&ABI_TOKEN),
        "Common" => Some(&ABI_COMMON),
        _ => None,
    }
}
