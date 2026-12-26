//! Genesis configuration and validation errors.
//!
//! 1:1 port of Go `chain/genesis/errors.go`.

use std::fmt;

/// Sentinel categories matching Go's `Err*` and `ErrGenesis*` error values for
/// `errors.Is`-style matching.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum GenesisErrorKind {
    InvalidGenesisPath,
    InvalidGenesisJson,
    IncompleteGenesisJson,
    InvalidGenesisConfig,
    NoEmbeddedGenesis,

    NilEntry,
    NilAmount,
    NegativeBalance,
    NegativeFusion,
    NegativeSwapAmount,
    NegativeSupply,
    AmountOverflow,
    InvalidFusionAmount,
    DuplicateAddress,
    ZeroLegacySlots,
    PillarStakeAmount,
    InvalidPlasmaVariables,

    CheckFailed,
}

fn fmt_wrapped(f: &mut fmt::Formatter<'_>, context: &str, sentinel: &str) -> fmt::Result {
    if context.is_empty() {
        f.write_str(sentinel)
    } else {
        write!(f, "{context}: {sentinel}")
    }
}

/// Errors returned while loading, validating, or verifying a genesis configuration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GenesisError {
    /// `ErrInvalidGenesisPath`: `"can't open genesis file"`.
    InvalidGenesisPath,
    /// `ErrInvalidGenesisJson`: `"malformed genesis json structure"`.
    InvalidGenesisJson,
    /// `ErrIncompleteGenesisJson`: `"incomplete genesis json"`.
    IncompleteGenesisJson,
    /// `ErrInvalidGenesisConfig`: `"invalid genesis config. Failed to pass tests"`.
    InvalidGenesisConfig,
    /// `ErrNoEmbeddedGenesis`: `"the codebase has no embedded genesis"`.
    NoEmbeddedGenesis,

    /// `ErrGenesisNilEntry`: `"genesis config has a nil entry"`.
    NilEntry(String),
    /// `ErrGenesisNilAmount`: `"genesis config has a nil amount"`.
    NilAmount(String),
    /// `ErrGenesisNegativeBalance`: `"genesis balance is negative"`.
    NegativeBalance(String),
    /// `ErrGenesisNegativeFusion`: `"genesis fusion amount is negative"`.
    NegativeFusion(String),
    /// `ErrGenesisNegativeSwapAmount`: `"genesis swap amount is negative"`.
    NegativeSwapAmount(String),
    /// `ErrGenesisNegativeSupply`: `"genesis token supply is negative"`.
    NegativeSupply(String),
    /// `ErrGenesisAmountOverflow`: `"genesis amount does not fit in uint256"`.
    AmountOverflow(String),
    /// `ErrGenesisInvalidFusionAmount`: `"genesis fusion amount is not a valid fuse amount"`.
    InvalidFusionAmount(String),
    /// `ErrGenesisDuplicateAddress`: `"genesis blocks give an address the same token more than once"`.
    DuplicateAddress(String),
    /// `ErrGenesisZeroLegacySlots`: `"genesis legacy pillar entry has zero slots"`.
    ZeroLegacySlots(String),
    /// `ErrGenesisPillarStakeAmount`: `"genesis pillar stake is not the pillar stake amount"`.
    PillarStakeAmount(String),
    /// go-zenon-v1 `ErrInvalidPlasmaVariables`: `"genesis: invalid PlasmaConfig.Variables"`.
    InvalidPlasmaVariables(String),

    /// Aggregate / structural check failure (missing section, balance mismatch, supply mismatch,
    /// checksum mismatch).
    CheckFailed(String),
}

impl GenesisError {
    /// Returns the sentinel category of this error (analogous to Go `errors.Is`).
    pub const fn kind(&self) -> GenesisErrorKind {
        match self {
            Self::InvalidGenesisPath => GenesisErrorKind::InvalidGenesisPath,
            Self::InvalidGenesisJson => GenesisErrorKind::InvalidGenesisJson,
            Self::IncompleteGenesisJson => GenesisErrorKind::IncompleteGenesisJson,
            Self::InvalidGenesisConfig => GenesisErrorKind::InvalidGenesisConfig,
            Self::NoEmbeddedGenesis => GenesisErrorKind::NoEmbeddedGenesis,
            Self::NilEntry(_) => GenesisErrorKind::NilEntry,
            Self::NilAmount(_) => GenesisErrorKind::NilAmount,
            Self::NegativeBalance(_) => GenesisErrorKind::NegativeBalance,
            Self::NegativeFusion(_) => GenesisErrorKind::NegativeFusion,
            Self::NegativeSwapAmount(_) => GenesisErrorKind::NegativeSwapAmount,
            Self::NegativeSupply(_) => GenesisErrorKind::NegativeSupply,
            Self::AmountOverflow(_) => GenesisErrorKind::AmountOverflow,
            Self::InvalidFusionAmount(_) => GenesisErrorKind::InvalidFusionAmount,
            Self::DuplicateAddress(_) => GenesisErrorKind::DuplicateAddress,
            Self::ZeroLegacySlots(_) => GenesisErrorKind::ZeroLegacySlots,
            Self::PillarStakeAmount(_) => GenesisErrorKind::PillarStakeAmount,
            Self::InvalidPlasmaVariables(_) => GenesisErrorKind::InvalidPlasmaVariables,
            Self::CheckFailed(_) => GenesisErrorKind::CheckFailed,
        }
    }

    /// Reports whether this error matches `kind` (analogous to Go `errors.Is`).
    #[inline]
    pub const fn is(&self, kind: GenesisErrorKind) -> bool {
        matches!(
            (self.kind(), kind),
            (
                GenesisErrorKind::InvalidGenesisPath,
                GenesisErrorKind::InvalidGenesisPath
            ) | (
                GenesisErrorKind::InvalidGenesisJson,
                GenesisErrorKind::InvalidGenesisJson
            ) | (
                GenesisErrorKind::IncompleteGenesisJson,
                GenesisErrorKind::IncompleteGenesisJson
            ) | (
                GenesisErrorKind::InvalidGenesisConfig,
                GenesisErrorKind::InvalidGenesisConfig
            ) | (
                GenesisErrorKind::NoEmbeddedGenesis,
                GenesisErrorKind::NoEmbeddedGenesis
            ) | (GenesisErrorKind::NilEntry, GenesisErrorKind::NilEntry)
                | (GenesisErrorKind::NilAmount, GenesisErrorKind::NilAmount)
                | (
                    GenesisErrorKind::NegativeBalance,
                    GenesisErrorKind::NegativeBalance
                )
                | (
                    GenesisErrorKind::NegativeFusion,
                    GenesisErrorKind::NegativeFusion
                )
                | (
                    GenesisErrorKind::NegativeSwapAmount,
                    GenesisErrorKind::NegativeSwapAmount
                )
                | (
                    GenesisErrorKind::NegativeSupply,
                    GenesisErrorKind::NegativeSupply
                )
                | (
                    GenesisErrorKind::AmountOverflow,
                    GenesisErrorKind::AmountOverflow
                )
                | (
                    GenesisErrorKind::InvalidFusionAmount,
                    GenesisErrorKind::InvalidFusionAmount
                )
                | (
                    GenesisErrorKind::DuplicateAddress,
                    GenesisErrorKind::DuplicateAddress
                )
                | (
                    GenesisErrorKind::ZeroLegacySlots,
                    GenesisErrorKind::ZeroLegacySlots
                )
                | (
                    GenesisErrorKind::PillarStakeAmount,
                    GenesisErrorKind::PillarStakeAmount
                )
                | (
                    GenesisErrorKind::InvalidPlasmaVariables,
                    GenesisErrorKind::InvalidPlasmaVariables
                )
                | (GenesisErrorKind::CheckFailed, GenesisErrorKind::CheckFailed)
        )
    }

    pub(crate) fn wrap_negative(kind: GenesisErrorKind, context: String) -> Self {
        match kind {
            GenesisErrorKind::NegativeBalance => Self::NegativeBalance(context),
            GenesisErrorKind::NegativeFusion => Self::NegativeFusion(context),
            GenesisErrorKind::NegativeSwapAmount => Self::NegativeSwapAmount(context),
            GenesisErrorKind::NegativeSupply => Self::NegativeSupply(context),
            _ => Self::CheckFailed(context),
        }
    }
}

impl fmt::Display for GenesisError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidGenesisPath => f.write_str("can't open genesis file"),
            Self::InvalidGenesisJson => f.write_str("malformed genesis json structure"),
            Self::IncompleteGenesisJson => f.write_str("incomplete genesis json"),
            Self::InvalidGenesisConfig => {
                f.write_str("invalid genesis config. Failed to pass tests")
            }
            Self::NoEmbeddedGenesis => f.write_str("the codebase has no embedded genesis"),
            Self::NilEntry(ctx) => fmt_wrapped(f, ctx, "genesis config has a nil entry"),
            Self::NilAmount(ctx) => fmt_wrapped(f, ctx, "genesis config has a nil amount"),
            Self::NegativeBalance(ctx) => fmt_wrapped(f, ctx, "genesis balance is negative"),
            Self::NegativeFusion(ctx) => fmt_wrapped(f, ctx, "genesis fusion amount is negative"),
            Self::NegativeSwapAmount(ctx) => fmt_wrapped(f, ctx, "genesis swap amount is negative"),
            Self::NegativeSupply(ctx) => fmt_wrapped(f, ctx, "genesis token supply is negative"),
            Self::AmountOverflow(ctx) => {
                fmt_wrapped(f, ctx, "genesis amount does not fit in uint256")
            }
            Self::InvalidFusionAmount(ctx) => {
                fmt_wrapped(f, ctx, "genesis fusion amount is not a valid fuse amount")
            }
            Self::DuplicateAddress(ctx) => fmt_wrapped(
                f,
                ctx,
                "genesis blocks give an address the same token more than once",
            ),
            Self::ZeroLegacySlots(ctx) => {
                fmt_wrapped(f, ctx, "genesis legacy pillar entry has zero slots")
            }
            Self::PillarStakeAmount(ctx) => fmt_wrapped(
                f,
                ctx,
                "genesis pillar stake is not the pillar stake amount",
            ),
            Self::InvalidPlasmaVariables(detail) => {
                write!(f, "genesis: invalid PlasmaConfig.Variables: {detail}")
            }
            Self::CheckFailed(msg) => f.write_str(msg),
        }
    }
}

impl std::error::Error for GenesisError {}
