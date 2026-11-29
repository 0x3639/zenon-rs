//! Error types and sentinel predicates for `zenon-chain`.

use std::fmt;
use std::sync::Arc;

use zenon_abi::definition::DefinitionError;
use zenon_common::db::DbError;
use zenon_common::types::{Hash, TypeError};
use zenon_nom::NomError;

use crate::cache::storage::CacheStorageError;

/// Unified error type across `zenon-chain` (`store`, `account`, `momentum`, `cache`, pools,
/// acknowledgement recency, and `Chain` lifecycle).
#[derive(Debug, thiserror::Error)]
pub enum ChainError {
    /// Returned when a failed canonical insertion cannot be rolled back or a multi-step
    /// rollback stops after already mutating the canonical chain (`chain.ErrCanonicalStateUncertain`).
    #[error("canonical chain state uncertain: operation failed ({cause}); recovery failed ({rollback_err})")]
    CanonicalStateUncertain {
        #[source]
        cause: Box<ChainError>,
        rollback_err: Box<ChainError>,
    },

    /// Returned by `Chain::init` when the genesis config names a different spork address than
    /// the one recorded in the chain database metadata (`chain.ErrSporkAddressMismatch`).
    #[error(
        "the genesis spork address differs from the one this database was initialized with: {0}"
    )]
    SporkAddressMismatch(String),

    /// Wraps structural insertion failures in `AccountPool`
    /// (`chain.ErrFailedToAddAccountBlockTransaction`).
    #[error("failed to insert account-block-transaction {0}")]
    FailedToAddAccountBlockTransaction(String),

    /// Rejects a forking account block whose `TotalPlasma / BasePlasma` ratio is lower than
    /// the unconfirmed block it would replace (`chain.ErrPlasmaRatioIsWorse`).
    #[error("plasma ratio is smaller for current block")]
    PlasmaRatioIsWorse,

    /// Rejects a forking account block that ties on price/ratio but does not have the strictly
    /// smaller hash (`chain.ErrHashTieBreak`).
    #[error("hash tie-break is worse for current block")]
    HashTieBreak,

    /// Rejects a forking account block whose Dynamic Plasma price is strictly worse than the
    /// competing block (`dp.ErrBlockPriceWorse`).
    #[error("block price is smaller for current block")]
    BlockPriceWorse,

    /// Reports a request for a height with no unconfirmed block cached in an account manager
    /// (`chain.ErrBlockHeightNotFound`).
    #[error("block height does not exist in account manager")]
    BlockHeightNotFound,

    /// Rejects a user account block whose `MomentumAcknowledged` predates a spork enforced at
    /// the parent momentum (`chain.ErrStaleMomentumAcknowledged`).
    #[error(
        "account-block momentum-acknowledged predates a spork enforced at the parent momentum: {0}"
    )]
    StaleMomentumAcknowledged(String),

    /// Rejects a user account block whose `MomentumAcknowledged` is not canonical at or below
    /// the parent momentum (`chain.ErrMomentumAcknowledgedNotCanonical`).
    #[error("account-block momentum-acknowledged is not canonical at the parent momentum: {0}")]
    MomentumAcknowledgedNotCanonical(String),

    /// Active unimplemented spork(s) encountered during `Chain::init` or
    /// `MomentumPool::add_momentum_transaction`.
    #[error("{message}")]
    UnimplementedSporks {
        hash: Hash,
        height: u64,
        spork_ids: Vec<Hash>,
        message: String,
    },

    /// Cache storage layer error (`cache::storage::CacheStorageError`).
    #[error(transparent)]
    CacheStorage(#[from] CacheStorageError),

    /// Underlying versioned database error (`common/db`).
    #[error(transparent)]
    Db(#[from] DbError),

    /// Wire/model deserialization error (`chain/nom`).
    #[error(transparent)]
    Nom(#[from] NomError),

    /// Core type decoding error (`common/types`).
    #[error(transparent)]
    Type(#[from] TypeError),

    /// Embedded contract definition decoding error (`vm/embedded/definition`).
    #[error(transparent)]
    Definition(#[from] DefinitionError),

    /// Shared cached error (used by `AcknowledgementRequirement` per-`HashHeight` memoization).
    #[error("{0}")]
    Shared(Arc<ChainError>),

    /// Multiple joined errors (matching Go's `errors.Join` in `Chain::stop`).
    #[error("{}", format_joined(.0))]
    Multiple(Vec<ChainError>),

    /// General chain error with diagnostic context.
    #[error("{0}")]
    Other(String),
}

fn format_joined(errors: &[ChainError]) -> String {
    let mut out = String::new();
    for (i, err) in errors.iter().enumerate() {
        if i > 0 {
            out.push('\n');
        }
        use fmt::Write as _;
        let _ = write!(out, "{err}");
    }
    out
}

impl ChainError {
    /// Reports whether this error represents an acknowledgement recency rule rejection
    /// (`ErrStaleMomentumAcknowledged` or `ErrMomentumAcknowledgedNotCanonical`), as opposed to
    /// a read/infrastructure failure (`chain.IsAcknowledgementRejection`).
    pub fn is_acknowledgement_rejection(&self) -> bool {
        match self {
            Self::StaleMomentumAcknowledged(_) | Self::MomentumAcknowledgedNotCanonical(_) => true,
            Self::Shared(inner) => inner.is_acknowledgement_rejection(),
            _ => false,
        }
    }

    /// Reports whether this error is `StaleMomentumAcknowledged`.
    pub fn is_stale_momentum_acknowledged(&self) -> bool {
        match self {
            Self::StaleMomentumAcknowledged(_) => true,
            Self::Shared(inner) => inner.is_stale_momentum_acknowledged(),
            _ => false,
        }
    }

    /// Reports whether this error is `MomentumAcknowledgedNotCanonical`.
    pub fn is_momentum_acknowledged_not_canonical(&self) -> bool {
        match self {
            Self::MomentumAcknowledgedNotCanonical(_) => true,
            Self::Shared(inner) => inner.is_momentum_acknowledged_not_canonical(),
            _ => false,
        }
    }

    /// Reports whether this error is `CanonicalStateUncertain`.
    pub fn is_canonical_state_uncertain(&self) -> bool {
        matches!(self, Self::CanonicalStateUncertain { .. })
    }

    /// Reports whether this error is `SporkAddressMismatch`.
    pub fn is_spork_address_mismatch(&self) -> bool {
        matches!(self, Self::SporkAddressMismatch(_))
    }

    /// Reports whether this error is `FailedToAddAccountBlockTransaction`.
    pub fn is_failed_to_add_account_block_transaction(&self) -> bool {
        matches!(self, Self::FailedToAddAccountBlockTransaction(_))
    }

    /// Reports whether this error wraps `CacheStorageError::Stopped`.
    pub fn is_cache_stopped(&self) -> bool {
        match self {
            Self::CacheStorage(e) => e.is_stopped(),
            Self::Shared(inner) => inner.is_cache_stopped(),
            _ => false,
        }
    }

    /// Reports whether this error wraps a closed database (`DbError::Closed`).
    pub fn is_closed(&self) -> bool {
        match self {
            Self::Db(e) => e.is_closed(),
            Self::CacheStorage(e) => e.is_closed(),
            Self::Shared(inner) => inner.is_closed(),
            _ => false,
        }
    }

    /// Joins zero, one, or more errors matching Go's `errors.Join`.
    pub fn join(errors: Vec<ChainError>) -> Result<(), ChainError> {
        let mut flat = Vec::new();
        for err in errors {
            match err {
                Self::Multiple(sub) => flat.extend(sub),
                other => flat.push(other),
            }
        }
        match flat.len() {
            0 => Ok(()),
            1 => Err(flat.pop().unwrap()),
            _ => Err(Self::Multiple(flat)),
        }
    }
}

/// Convenience free function mirroring Go `chain.IsAcknowledgementRejection`.
#[inline]
pub fn is_acknowledgement_rejection(err: &ChainError) -> bool {
    err.is_acknowledgement_rejection()
}

/// Clones a [`DbError`] reference while preserving sentinel variants (`Closed`, `NotFound`,
/// `ReverseIterationNotSupported`, `InvalidPatchDump`, `Unsupported`) so callers such as
/// [`ChainError::is_closed`] observe exact Go `errors.Is(err, leveldb.ErrClosed)` parity
/// across iterator error paths.
pub(crate) fn clone_db_error(err: &DbError) -> DbError {
    match err {
        DbError::NotFound => DbError::NotFound,
        DbError::Closed => DbError::Closed,
        DbError::InvalidPatchDump(msg) => DbError::InvalidPatchDump(msg.clone()),
        DbError::ReverseIterationNotSupported => DbError::ReverseIterationNotSupported,
        DbError::Unsupported(msg) => DbError::Unsupported(msg.clone()),
        DbError::Fjall(inner) => DbError::Other(format!("fjall error: {inner}")),
        DbError::Other(msg) => DbError::Other(msg.clone()),
    }
}
