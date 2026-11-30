//! Producer errors (`pillar/errors.go` and `pillar/worker_contract_generator.go`).
//!
//! The informational variants ([`PillarError::SyncNotDone`] through
//! [`PillarError::EventEnded`]) are returned when the producer declines to process a
//! `ProducerEvent`: the event is skipped rather than failing the node.

use zenon_abi::constants::VmError;
use zenon_chain::ChainError;
use zenon_common::types::Hash;
use zenon_vm::VmExecError;

/// Errors produced by the pillar manager and worker.
#[derive(Debug, thiserror::Error)]
pub enum PillarError {
    /// The node has not finished syncing and so must not produce momentums yet
    /// (`pillar.ErrSyncNotDone`).
    #[error("sync is not done")]
    SyncNotDone,
    /// No coinbase key pair has been set (`pillar.ErrPillarNotDefined`).
    #[error("pillar has no producer address defined")]
    PillarNotDefined,
    /// The event names another producer (`pillar.ErrNotOurEvent`).
    #[error("not our event")]
    NotOurEvent,
    /// The current time is before the event's start (`pillar.ErrEventHasNotStarted`).
    #[error("current time is before start time")]
    EventHasNotStarted,
    /// The current time is after the event's end (`pillar.ErrEventEnded`).
    #[error("current time is after the event's finish time")]
    EventEnded,

    /// The account pool has no store before an underpriced update block that is being
    /// replaced (`pillar.ErrUpdatePredecessorMissing`).
    #[error("account pool has no store before the update block to replace")]
    UpdatePredecessorMissing,
    /// The chain cache has no store at the update template's acknowledged momentum
    /// (`pillar.ErrUpdateCacheStoreMissing`).
    #[error("chain cache has no store at the update block's acknowledged momentum")]
    UpdateCacheStoreMissing,

    /// An embedded contract's sequencer queue is empty, so no auto-generated receive block is
    /// produced for it (`pillar.ErrNothingToGenerate`).
    #[error("nothing to generate. sequencer-queue is empty")]
    NothingToGenerate,
    /// Reading a sequenced send block failed (`errors.Wrapf(err, "failed to read send block
    /// %s for sequencer entry")`).
    #[error("failed to read send block {hash} for sequencer entry: {source}")]
    ReadSendBlock {
        hash: Hash,
        #[source]
        source: Box<ChainError>,
    },
    /// The sequencer references a send block that the momentum store does not hold.
    #[error("can't get block but it exists in sequencer")]
    SequencedBlockMissing,
    /// The supervisor failed to generate an auto-receive block
    /// (`fmt.Errorf("failed to generate block. Reason: %w", err)`).
    #[error("failed to generate block. Reason: {0}")]
    GenerateBlock(#[source] Box<VmExecError>),

    /// A chain store error.
    #[error(transparent)]
    Chain(#[from] Box<ChainError>),
    /// A VM, verifier, or supervisor error.
    #[error(transparent)]
    Vm(#[from] Box<VmExecError>),
    /// Any other error.
    #[error("{0}")]
    Other(String),
}

impl From<ChainError> for PillarError {
    fn from(err: ChainError) -> Self {
        PillarError::Chain(Box::new(err))
    }
}

impl From<VmExecError> for PillarError {
    fn from(err: VmExecError) -> Self {
        PillarError::Vm(Box::new(err))
    }
}

impl From<VmError> for PillarError {
    fn from(err: VmError) -> Self {
        PillarError::Vm(Box::new(VmExecError::Vm(err)))
    }
}

impl PillarError {
    /// Returns the embedded-contract [`VmError`] carried by this error, if any.
    pub fn vm_error(&self) -> Option<&VmError> {
        match self {
            PillarError::Vm(err) => match err.as_ref() {
                VmExecError::Vm(vm_err) => Some(vm_err),
                _ => None,
            },
            _ => None,
        }
    }
}
