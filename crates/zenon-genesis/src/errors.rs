//! Genesis configuration and validation errors, worded like go-zenon-v1 `internal/genesis`.

use std::fmt;

/// The go-zenon-v1 sentinel an error wraps (Go `errors.Is`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum GenesisErrorKind {
    /// The genesis file could not be read; Go returns the bare file error.
    ReadFile,
    InvalidGenesisJson,
    /// An amount that is too long for a genesis file.
    InvalidAmount,

    NilGenesisConfig,
    MissingSporkAddress,
    MissingSwapConfig,
    MissingTokenConfig,
    MissingPillarConfig,
    MissingPlasmaConfig,
    MissingGenesisBlocks,
    InvalidContractBalance,
    NilGenesisBlock,
    DuplicateGenesisAddress,
    SupplyOverflow,
    InvalidFusion,
    InvalidFusionAmount,
    InvalidPlasmaVariables,
    PlasmaBalanceMismatch,
    InvalidPillar,
    DuplicatePillarProducer,
    InvalidPillarAmount,
    InvalidDelegation,
    DuplicateDelegation,
    InvalidLegacyPillar,
    DuplicateLegacyPillar,
    PillarBalanceMismatch,
    SwapBalanceNonZero,
    InvalidSwapEntry,
    DuplicateSwapEntry,
    InvalidSpork,
    DuplicateSporkId,
    InvalidToken,
    DuplicateTokenStandard,
    TokenSupplyExceedsMax,
    TokenSupplyMismatch,
    UndeclaredTokenStandard,
}

impl GenesisErrorKind {
    const fn text(self) -> &'static str {
        match self {
            Self::ReadFile => "genesis: read file",
            Self::InvalidGenesisJson => "genesis: invalid genesis JSON",
            Self::InvalidAmount => "genesis: invalid uint256 amount",
            Self::NilGenesisConfig => "genesis: nil config",
            Self::MissingSporkAddress => "genesis: missing spork address",
            Self::MissingSwapConfig => "genesis: missing swap config",
            Self::MissingTokenConfig => "genesis: missing token config",
            Self::MissingPillarConfig => "genesis: missing pillar config",
            Self::MissingPlasmaConfig => "genesis: missing plasma config",
            Self::MissingGenesisBlocks => "genesis: missing genesis blocks",
            Self::InvalidContractBalance => {
                "genesis: unexpected token standard on embedded contract"
            }
            Self::NilGenesisBlock => "genesis: nil genesis block config",
            Self::DuplicateGenesisAddress => "genesis: duplicate genesis block address",
            Self::SupplyOverflow => "genesis: balance supply sum overflows uint256",
            Self::InvalidFusion => "genesis: invalid fusion entry",
            Self::InvalidFusionAmount => {
                "genesis: fusion amount must be >= 10 QSR and a multiple of 1 QSR"
            }
            Self::InvalidPlasmaVariables => "genesis: invalid PlasmaConfig.Variables",
            Self::PlasmaBalanceMismatch => {
                "genesis: PlasmaContract QSR balance does not equal sum of fusions"
            }
            Self::InvalidPillar => "genesis: invalid pillar entry",
            Self::DuplicatePillarProducer => "genesis: duplicate pillar producing address",
            Self::InvalidPillarAmount => "genesis: pillar stake amount must equal 15,000 ZNN",
            Self::InvalidDelegation => "genesis: invalid delegation entry",
            Self::DuplicateDelegation => "genesis: duplicate delegation backer",
            Self::InvalidLegacyPillar => "genesis: invalid legacy pillar entry",
            Self::DuplicateLegacyPillar => "genesis: duplicate legacy pillar keyIdHash",
            Self::PillarBalanceMismatch => {
                "genesis: PillarContract ZNN balance does not equal sum of pillars"
            }
            Self::SwapBalanceNonZero => {
                "genesis: SwapContract ZNN and QSR balances must both be zero"
            }
            Self::InvalidSwapEntry => "genesis: invalid swap entry",
            Self::DuplicateSwapEntry => "genesis: duplicate swap entry keyIdHash",
            Self::InvalidSpork => "genesis: invalid spork entry",
            Self::DuplicateSporkId => "genesis: duplicate spork id",
            Self::InvalidToken => "genesis: invalid token entry",
            Self::DuplicateTokenStandard => "genesis: duplicate token standard",
            Self::TokenSupplyExceedsMax => "genesis: token totalSupply exceeds maxSupply",
            Self::TokenSupplyMismatch => {
                "genesis: token totalSupply does not equal sum of genesis balances"
            }
            Self::UndeclaredTokenStandard => {
                "genesis: genesis block carries balance for undeclared token standard"
            }
        }
    }
}

/// Error returned while loading or validating a genesis configuration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GenesisError {
    kind: GenesisErrorKind,
    message: String,
}

impl GenesisError {
    /// Which sentinel this error wraps.
    #[must_use]
    pub const fn kind(&self) -> GenesisErrorKind {
        self.kind
    }

    /// The bare sentinel.
    pub(crate) fn new(kind: GenesisErrorKind) -> Self {
        Self::from_message(kind, kind.text().to_owned())
    }

    /// `"<sentinel>: <detail>"`.
    pub(crate) fn with(kind: GenesisErrorKind, detail: impl fmt::Display) -> Self {
        Self::from_message(kind, format!("{}: {detail}", kind.text()))
    }

    /// `"<sentinel> at index <index>"`.
    pub(crate) fn at(kind: GenesisErrorKind, index: usize) -> Self {
        Self::from_message(kind, format!("{} at index {index}", kind.text()))
    }

    pub(crate) fn from_message(kind: GenesisErrorKind, message: String) -> Self {
        Self { kind, message }
    }
}

impl fmt::Display for GenesisError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for GenesisError {}
