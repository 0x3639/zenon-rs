//! Error types and sentinel predicates for `zenon-chain`.

use std::fmt;
use std::ops::Deref;
use std::sync::Arc;

use zenon_abi::definition::DefinitionError;
use zenon_common::storage::KvError;
use zenon_common::types::{Hash, TypeError};
use zenon_nom::NomError;
use zenon_store::StoreError;

/// Text of `chain.ErrCanonicalStateUncertain`. What halts the chain starts with it.
pub(crate) const CANONICAL_STATE_UNCERTAIN: &str =
    "chain: canonical state uncertain after failed rollback";

/// What the node is told if something else than a failed write halts the chain.
pub(crate) const CHAIN_UNKNOWN: &str = "the chain is in an unknown state, can't continue";

/// Newtype formatting multiple joined [`ChainError`]s separated by `\n` (matching Go `errors.Join`).
#[derive(Debug)]
pub struct JoinedErrors(pub Vec<ChainError>);

impl Deref for JoinedErrors {
    type Target = [ChainError];

    #[inline]
    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl fmt::Display for JoinedErrors {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (i, err) in self.0.iter().enumerate() {
            if i > 0 {
                f.write_str("\n")?;
            }
            write!(f, "{err}")?;
        }
        Ok(())
    }
}

/// Unified error type across `zenon-chain` (`store`, `indexes`, `account`, `momentum`, `cache`,
/// pools, acknowledgement recency, and `Chain` lifecycle).
#[derive(Debug)]
pub enum ChainError {
    /// Returned when a failed canonical insertion cannot be rolled back or a multi-step
    /// rollback stops after already mutating the canonical chain
    /// (`chain.ErrCanonicalStateUncertain`, joined with both errors).
    CanonicalStateUncertain {
        cause: Box<ChainError>,
        rollback_err: Box<ChainError>,
    },

    /// Returned by `Chain::init` when the genesis config names a different spork address than
    /// the one recorded in the chain database metadata (`chain.ErrSporkAddressMismatch`).
    SporkAddressMismatch(String),

    /// Wraps structural insertion failures in `AccountPool`
    /// (`chain.ErrFailedToAddAccountBlockTransaction`).
    FailedToAddAccountBlockTransaction(String),

    /// An account block (or its first descendant) claims height 0
    /// (`chain.ErrInvalidBlockHeight`).
    InvalidBlockHeight,

    /// A descendant block belongs to another account than its batch
    /// (`chain.ErrAccountAddressMismatch`).
    AccountAddressMismatch,

    /// The block links neither to the account's confirmed frontier nor to a pending block
    /// (`chain.ErrAccountBlockGap`).
    AccountBlockGap,

    /// The block starts at or below the account's confirmed height
    /// (`chain.ErrAccountHeightAlreadyConfirmed`).
    AccountHeightAlreadyConfirmed,

    /// The identical block is already pending (`chain.ErrBlockAlreadyInPool`).
    BlockAlreadyInPool,

    /// A pending embedded-contract block with a state change is never replaced by a competing
    /// one (`chain.ErrEmbeddedBlockImmutable`).
    EmbeddedBlockImmutable,

    /// Rejects a forking account block that ties on price/ratio but does not have the strictly
    /// smaller hash (`chain.ErrForkLostTieBreak`).
    ForkLostTieBreak,

    /// Rejects a forking account block that pays less than the pending block it would replace,
    /// under either pricing regime (`pow.ErrBlockPriceWorse`).
    BlockPriceWorse,

    /// Rejects a user block appended below the Dynamic Plasma floor price
    /// (`pow.ErrBlockPriceTooSmall`).
    BlockPriceTooSmall,

    /// A per-account or pool-wide capacity limit leaves no room for the block
    /// (`chain.ErrUncommittedPoolFull`).
    UncommittedPoolFull,

    /// A momentum reorg overlapped the block's admission. The block was not inserted and may be
    /// submitted again (`chain.ErrAccountPoolReorgInProgress`).
    AdmissionReorgInProgress,

    /// No block is admitted any more, because a reorg left the chain in an unknown state; names
    /// that failure (`chain.ErrAccountPoolAdmissionHalted`).
    AdmissionHalted(String),

    /// The chain is not changed any more, because a change left it in an unknown state; that
    /// failure is what it shows. go-zenon-v1 stops the node and has no such error.
    Halted(String),

    /// Whoever wanted a block admitted gave up while it waited. The block was not inserted
    /// (Go `context.Canceled`).
    AdmissionCancelled,

    /// The same while the admission waited for a reorg to end, which it reports as well
    /// (`errors.Join(chain.ErrAccountPoolReorgInProgress, context.Canceled)`).
    AdmissionCancelledDuringReorg,

    /// Whoever wanted the chain cache made again gave up. What is done stays
    /// (Go `context.Canceled`).
    CacheRebuildCancelled,

    /// The chain was stopped (`chain.ErrMomentumPoolClosed`).
    MomentumPoolClosed,

    /// Reports a request for a height with no unconfirmed block cached in an account manager
    /// (`chain.ErrBlockHeightNotFound`).
    BlockHeightNotFound,

    /// Rejects a user account block whose `MomentumAcknowledged` predates a spork enforced at
    /// the parent momentum (`chain.ErrABMAStale`).
    StaleMomentumAcknowledged(String),

    /// Rejects a user account block whose `MomentumAcknowledged` is not canonical at or below
    /// the parent momentum (`chain.ErrABMAMissing`).
    MomentumAcknowledgedNotCanonical(String),

    /// Active unimplemented spork(s) encountered during `Chain::init` or
    /// `MomentumPool::add_momentum_transaction` (`chain.ErrUnknownActiveSpork`).
    UnimplementedSporks {
        hash: Hash,
        height: u64,
        spork_ids: Vec<Hash>,
        message: String,
    },

    /// Chain cache has been stopped (`storage.ErrCacheStopped`).
    CacheStopped(String),

    /// Underlying v2 storage engine error (`zenon-store`).
    Store(StoreError),

    /// Backend-agnostic KV trait error (`zenon_common::storage::KvError`).
    Kv(KvError),

    /// Wire/model deserialization error (`zenon-nom`).
    Nom(NomError),

    /// Core type decoding error (`zenon_common::types`).
    Type(TypeError),

    /// Embedded contract definition decoding error (`zenon-abi`).
    Definition(DefinitionError),

    /// Shared cached error (used by `AcknowledgementRequirement` per-`HashHeight` memoization).
    Shared(Arc<ChainError>),

    /// Multiple joined errors (matching Go's `errors.Join` in `Chain::stop`).
    Multiple(JoinedErrors),

    /// General chain error with diagnostic context.
    Other(String),
}

impl fmt::Display for ChainError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::CanonicalStateUncertain {
                cause,
                rollback_err,
            } => write!(
                f,
                "{CANONICAL_STATE_UNCERTAIN}\n{rollback_err}\n{cause}"
            ),
            Self::SporkAddressMismatch(msg) => f.write_str(msg),
            Self::FailedToAddAccountBlockTransaction(msg) => {
                write!(f, "failed to insert account-block-transaction {msg}")
            }
            Self::InvalidBlockHeight => f.write_str("chain: block height must be > 0"),
            Self::AccountAddressMismatch => {
                f.write_str("chain: block address does not match account store")
            }
            Self::AccountBlockGap => {
                f.write_str("chain: uncommitted block does not link to account chain")
            }
            Self::AccountHeightAlreadyConfirmed => {
                f.write_str("chain: block height is already confirmed")
            }
            Self::BlockAlreadyInPool => {
                f.write_str("chain: identical account block already in pool")
            }
            Self::EmbeddedBlockImmutable => f.write_str(
                "chain: embedded block with non-zero changes hash cannot be replaced",
            ),
            Self::ForkLostTieBreak => {
                f.write_str("chain: competing block lost uncommitted fork tie-break")
            }
            Self::BlockPriceWorse => f.write_str("block has a worse price"),
            Self::BlockPriceTooSmall => f.write_str("block price is too small"),
            Self::UncommittedPoolFull => {
                f.write_str("chain: account uncommitted pool limit reached")
            }
            Self::AdmissionReorgInProgress => f.write_str(
                "chain: account-block admission overlapped an in-flight momentum reorg; retry",
            ),
            Self::AdmissionHalted(cause) => write!(
                f,
                "chain: account-block admissions halted after an unrecoverable momentum reorg failure: {cause}"
            ),
            Self::Halted(cause) => f.write_str(cause),
            Self::AdmissionCancelled | Self::CacheRebuildCancelled => {
                f.write_str("context canceled")
            }
            Self::AdmissionCancelledDuringReorg => write!(
                f,
                "{}\n{}",
                Self::AdmissionReorgInProgress,
                Self::AdmissionCancelled
            ),
            Self::MomentumPoolClosed => f.write_str("chain: momentum pool closed"),
            Self::BlockHeightNotFound => {
                f.write_str("block height does not exist in account manager")
            }
            Self::StaleMomentumAcknowledged(msg) => write!(
                f,
                "account-block momentum-acknowledged predates a spork enforced at the frontier momentum: {msg}"
            ),
            Self::MomentumAcknowledgedNotCanonical(msg) => write!(
                f,
                "account-block momentum-acknowledged points to missing momentum: {msg}"
            ),
            Self::UnimplementedSporks { message, .. } => f.write_str(message),
            Self::CacheStopped(msg) => write!(f, "cache manager is stopped{msg}"),
            Self::Store(err) => fmt::Display::fmt(err, f),
            Self::Kv(err) => fmt::Display::fmt(err, f),
            Self::Nom(err) => fmt::Display::fmt(err, f),
            Self::Type(err) => fmt::Display::fmt(err, f),
            Self::Definition(err) => fmt::Display::fmt(err, f),
            Self::Shared(err) => fmt::Display::fmt(err, f),
            Self::Multiple(errs) => fmt::Display::fmt(errs, f),
            Self::Other(msg) => f.write_str(msg),
        }
    }
}

impl std::error::Error for ChainError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::CanonicalStateUncertain { cause, .. } => Some(&**cause),
            Self::Store(err) => Some(err),
            Self::Kv(err) => Some(err),
            Self::Nom(err) => Some(err),
            Self::Type(err) => Some(err),
            Self::Definition(err) => Some(err),
            _ => None,
        }
    }
}

impl From<StoreError> for ChainError {
    fn from(err: StoreError) -> Self {
        Self::Store(err)
    }
}

impl From<KvError> for ChainError {
    fn from(err: KvError) -> Self {
        Self::Kv(err)
    }
}

impl From<NomError> for ChainError {
    fn from(err: NomError) -> Self {
        Self::Nom(err)
    }
}

impl From<TypeError> for ChainError {
    fn from(err: TypeError) -> Self {
        Self::Type(err)
    }
}

impl From<DefinitionError> for ChainError {
    fn from(err: DefinitionError) -> Self {
        Self::Definition(err)
    }
}

impl ChainError {
    /// Creates a stopped-cache sentinel error with no extra suffix (`"cache manager is stopped"`).
    #[inline]
    pub fn cache_stopped() -> Self {
        Self::CacheStopped(String::new())
    }

    /// Creates a stopped-cache sentinel error with a diagnostic cause suffix.
    #[inline]
    pub fn cache_stopped_with(detail: impl fmt::Display) -> Self {
        Self::CacheStopped(format!(": {detail}"))
    }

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

    /// Reports whether the chain is in an unknown state, since this failure or an earlier one.
    pub fn is_canonical_state_uncertain(&self) -> bool {
        match self {
            Self::CanonicalStateUncertain { .. } | Self::Halted(_) | Self::AdmissionHalted(_) => {
                true
            }
            Self::Shared(inner) => inner.is_canonical_state_uncertain(),
            _ => false,
        }
    }

    /// Reports whether the node must stop: the chain is in an unknown state, or enforces a spork
    /// that this node does not know.
    pub fn is_fatal_state(&self) -> bool {
        self.is_canonical_state_uncertain() || self.is_unimplemented_spork()
    }

    /// Reports whether this error is `UnimplementedSporks`.
    pub fn is_unimplemented_spork(&self) -> bool {
        match self {
            Self::UnimplementedSporks { .. } => true,
            Self::Shared(inner) => inner.is_unimplemented_spork(),
            _ => false,
        }
    }

    /// Reports whether this error is `SporkAddressMismatch`.
    pub fn is_spork_address_mismatch(&self) -> bool {
        matches!(self, Self::SporkAddressMismatch(_))
    }

    /// Reports whether this error is `FailedToAddAccountBlockTransaction`.
    pub fn is_failed_to_add_account_block_transaction(&self) -> bool {
        matches!(self, Self::FailedToAddAccountBlockTransaction(_))
    }

    /// Reports whether this error is `CacheStopped`.
    pub fn is_cache_stopped(&self) -> bool {
        match self {
            Self::CacheStopped(_) => true,
            Self::Shared(inner) => inner.is_cache_stopped(),
            _ => false,
        }
    }

    /// Reports whether this error wraps a closed storage handle (`StoreError::Closed` or
    /// `KvError::Closed`), or is that of a stopped chain.
    pub fn is_closed(&self) -> bool {
        match self {
            Self::Store(StoreError::Closed)
            | Self::Kv(KvError::Closed)
            | Self::MomentumPoolClosed => true,
            Self::Shared(inner) => inner.is_closed(),
            _ => false,
        }
    }

    /// Reports whether this error wraps a fatal disk/corruption failure (`FatalStore`).
    pub fn is_fatal_io_or_corrupt(&self) -> bool {
        match self {
            Self::Store(e) => e.is_fatal_io_or_corrupt(),
            Self::Kv(e) => e.is_fatal_io_or_corrupt(),
            Self::Shared(inner) => inner.is_fatal_io_or_corrupt(),
            _ => false,
        }
    }

    /// Joins zero, one, or more errors matching Go's `errors.Join`.
    pub fn join(errors: Vec<ChainError>) -> Result<(), ChainError> {
        let mut flat = Vec::new();
        for err in errors {
            match err {
                Self::Multiple(sub) => flat.extend(sub.0),
                other => flat.push(other),
            }
        }
        match flat.len() {
            0 => Ok(()),
            1 => Err(flat.pop().expect("single error")),
            _ => Err(Self::Multiple(JoinedErrors(flat))),
        }
    }
}

/// Convenience free function mirroring Go `chain.IsAcknowledgementRejection`.
#[inline]
pub fn is_acknowledgement_rejection(err: &ChainError) -> bool {
    err.is_acknowledgement_rejection()
}

#[cfg(test)]
mod tests {
    use super::*;

    // `joinRollbackErr(errors.New("cause"), errors.New("rollback"))` of go-zenon-v1.
    #[test]
    fn an_uncertain_state_is_worded_as_in_go_zenon_v1() {
        let err = ChainError::CanonicalStateUncertain {
            cause: Box::new(ChainError::Other("cause".into())),
            rollback_err: Box::new(ChainError::Other("rollback".into())),
        };
        let text = "chain: canonical state uncertain after failed rollback\nrollback\ncause";
        assert_eq!(err.to_string(), text);
        assert_eq!(ChainError::Halted(text.into()).to_string(), text);
    }

    /// A failure that more than one caller waits for is the same for each of them.
    #[test]
    fn a_shared_error_says_that_the_chain_is_uncertain() {
        let of = |err: ChainError| ChainError::Shared(Arc::new(err));
        // go-zenon-v1 wraps `ErrCanonicalStateUncertain` in the error of an admission after that.
        for halted in [ChainError::Halted, ChainError::AdmissionHalted] {
            let halted = of(halted("before".into()));
            assert!(halted.is_canonical_state_uncertain(), "{halted}");
            assert!(halted.is_fatal_state(), "{halted}");
        }
        let other = of(ChainError::Other("before".into()));
        assert!(!other.is_canonical_state_uncertain());
        assert!(!other.is_fatal_state());
    }
}
