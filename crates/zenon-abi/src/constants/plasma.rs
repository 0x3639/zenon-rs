//! Plasma cost model constants and `PlasmaTable`.
//!
//! 1:1 port of Go `vm/constants/plasma.go`.

use std::sync::LazyLock;

use num_bigint::BigInt;

/// Plasma costs used to price account blocks, data payloads, and embedded calls.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PlasmaTable {
    pub tx_plasma: u64,
    pub tx_data_plasma: u64,

    /// Embedded plasma costs.
    pub embedded_simple: u64,
    pub embedded_w_withdraw: u64,
    pub embedded_w_double_withdraw: u64,
}

/// Flat plasma cost of any plain account block: every receive block, and every send to a
/// user address before the data surcharge (`21_000`).
pub const ACCOUNT_BLOCK_BASE_PLASMA: u64 = 21_000;

/// Additional plasma charged per byte of `Data` on a send block addressed to a user address (`68`).
pub const AB_BYTE_DATA_PLASMA: u64 = 68;

/// Flat cost of calling an embedded contract method that sends no response block
/// (`2.5 * 21_000 = 52_500`).
pub const EMBEDDED_SIMPLE_PLASMA: u64 = (ACCOUNT_BLOCK_BASE_PLASMA * 5) / 2;

/// Flat cost of calling an embedded contract method that sends one response block
/// (`3.5 * 21_000 = 73_500`).
pub const EMBEDDED_W_RESPONSE: u64 = (ACCOUNT_BLOCK_BASE_PLASMA * 7) / 2;

/// Flat cost of calling an embedded contract method that sends two response blocks
/// (`4.5 * 21_000 = 94_500`).
pub const EMBEDDED_W_DOUBLE_RESPONSE: u64 = (ACCOUNT_BLOCK_BASE_PLASMA * 9) / 2;

/// Number of fusion units needed to cover one base account block (`10`).
pub const NUM_FUSION_UNITS_FOR_BASE_PLASMA: u64 = 10;

/// Plasma capacity each fusion unit grants the beneficiary per account block (`2_100`).
pub const PLASMA_PER_FUSION_UNIT: u64 =
    ACCOUNT_BLOCK_BASE_PLASMA / NUM_FUSION_UNITS_FOR_BASE_PLASMA;

/// QSR price of one fusion unit, in smallest units: 1 QSR (`100_000_000`).
pub const COST_PER_FUSION_UNIT: u64 = 100_000_000;

/// Proof-of-work difficulty that yields one unit of plasma (`1_500`).
pub const POW_DIFFICULTY_PER_PLASMA: u64 = 1_500;

/// Maximum length of account-block data: 16 KiB (`16_384`).
pub const MAX_DATA_LENGTH: usize = 1024 * 16;

/// Maximum fusion units per account before the Dynamic Plasma spork (`5_000`).
pub const MAX_FUSION_UNITS_PER_ACCOUNT: u64 = 5_000;

/// Plasma capacity of an account at the fusion-unit cap (`10_500_000`).
pub const MAX_FUSION_PLASMA_FOR_ACCOUNT: u64 =
    MAX_FUSION_UNITS_PER_ACCOUNT * PLASMA_PER_FUSION_UNIT;

/// QSR amount (smallest units) that buys the fusion-unit cap (`500_000_000_000`).
pub const MAX_FUSSED_AMOUNT_FOR_ACCOUNT: u64 = COST_PER_FUSION_UNIT * MAX_FUSION_UNITS_PER_ACCOUNT;

/// Maximum available plasma for an account block before the Dynamic Plasma spork (`10_500_000`).
pub const MAX_PLASMA_FOR_ACCOUNT_BLOCK: u64 = MAX_FUSION_PLASMA_FOR_ACCOUNT;

/// Maximum plasma a single block may obtain from proof of work (`94_500`).
pub const MAX_POW_PLASMA_FOR_ACCOUNT_BLOCK: u64 = EMBEDDED_W_DOUBLE_RESPONSE;

/// `MAX_POW_PLASMA_FOR_ACCOUNT_BLOCK` expressed as proof-of-work difficulty (`141_750_000`).
pub const MAX_DIFFICULTY_FOR_ACCOUNT_BLOCK: u64 =
    MAX_POW_PLASMA_FOR_ACCOUNT_BLOCK * POW_DIFFICULTY_PER_PLASMA;

/// The [`PlasmaTable`] in force on Alphanet.
pub const ALPHANET_PLASMA_TABLE: PlasmaTable = PlasmaTable {
    tx_plasma: ACCOUNT_BLOCK_BASE_PLASMA,
    tx_data_plasma: AB_BYTE_DATA_PLASMA,
    embedded_simple: EMBEDDED_SIMPLE_PLASMA,
    embedded_w_withdraw: EMBEDDED_W_RESPONSE,
    embedded_w_double_withdraw: EMBEDDED_W_DOUBLE_RESPONSE,
};

/// `MAX_FUSSED_AMOUNT_FOR_ACCOUNT` as a `BigInt`, for balance comparisons.
pub static MAX_FUSSED_AMOUNT_FOR_ACCOUNT_BIG: LazyLock<BigInt> =
    LazyLock::new(|| BigInt::from(MAX_FUSSED_AMOUNT_FOR_ACCOUNT));

/// `MAX_FUSION_PLASMA_FOR_ACCOUNT` as a `BigInt`.
pub static MAX_FUSION_PLASMA_FOR_ACCOUNT_BIG: LazyLock<BigInt> =
    LazyLock::new(|| BigInt::from(MAX_FUSION_PLASMA_FOR_ACCOUNT));
