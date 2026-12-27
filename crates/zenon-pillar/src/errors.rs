//! Producer errors (`pillar/errors.go` and `pillar/worker_contract_generator.go`).
//!
//! The informational variants ([`PillarError::SyncNotDone`] through
//! [`PillarError::EventEnded`]) are returned when the producer declines to process a
//! `ProducerEvent`: the event is skipped rather than failing the node.

use zenon_abi::abi::AbiError;
use zenon_abi::constants::VmError;
use zenon_chain::ChainError;
use zenon_common::define_error;
use zenon_common::logs::Level;
use zenon_common::types::Hash;
use zenon_vm::verifier::VerifierError;
use zenon_vm::{ExecError, VmExecError};

define_error! {
    /// Errors produced by the pillar manager and worker.
    #[derive(Debug)]
    pub enum PillarError {
        /// The node has not finished syncing and so must not produce momentums yet
        /// (`pillar.ErrSyncNotDone`).
        SyncNotDone => "sync is not done",
        /// No coinbase key pair has been set (`pillar.ErrPillarNotDefined`).
        PillarNotDefined => "pillar has no producer address defined",
        /// The event names another producer (`pillar.ErrNotOurEvent`).
        NotOurEvent => "not our event",
        /// The current time is before the event's start (`pillar.ErrEventHasNotStarted`).
        EventHasNotStarted => "current time is before start time",
        /// The current time is after the event's end (`pillar.ErrEventEnded`).
        EventEnded => "current time is after the event's finish time",

        /// The time for the momentum of a slot is over (`pillar.ErrMomentumTooLate`).
        MomentumTooLate => "too late for the momentum of this slot",
        /// The slot was ended, or its time is up (`context.DeadlineExceeded`).
        SlotEnded => "the slot has ended",

        /// The account pool has no store before an underpriced update block that is being
        /// replaced (`pillar.ErrUpdatePredecessorMissing`).
        UpdatePredecessorMissing => "account pool has no store before the update block to replace",
        /// The chain cache has no store at the update template's acknowledged momentum
        /// (`pillar.ErrUpdateCacheStoreMissing`).
        UpdateCacheStoreMissing => "chain cache has no store at the update block's acknowledged momentum",

        /// An embedded contract's sequencer queue is empty, so no auto-generated receive block
        /// is produced for it (`pillar.ErrNothingToGenerate`).
        NothingToGenerate => "nothing to generate. sequencer-queue is empty",
        /// Reading a sequenced send block failed (`errors.Wrapf(err, "failed to read send
        /// block %s for sequencer entry")`).
        ReadSendBlock { hash: Hash, source: Box<ChainError> } =>
            "failed to read send block {hash} for sequencer entry: {source}",
        /// The sequencer references a send block that the momentum store does not hold.
        SequencedBlockMissing => "can't get block but it exists in sequencer",
        /// The supervisor failed to generate an auto-receive block
        /// (`fmt.Errorf("failed to generate block. Reason: %w", err)`).
        #[source]
        GenerateBlock(err: Box<VmExecError>) => "failed to generate block. Reason: {err}",

        /// A chain store error.
        #[from]
        Chain(err: Box<ChainError>) => "{err}",
        /// A VM, verifier, or supervisor error.
        #[from]
        Vm(err: Box<VmExecError>) => "{err}",
        /// Packing the embedded `Update` calldata failed.
        #[from]
        Abi(err: AbiError) => "{err}",
        /// The producer runtime could not be started (no Tokio runtime is available).
        Runtime(msg: String) => "{msg}",
        /// Any other error.
        Other(msg: String) => "{msg}",
    }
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

impl From<ExecError> for PillarError {
    fn from(err: ExecError) -> Self {
        PillarError::Vm(Box::new(VmExecError::Exec(err)))
    }
}

impl From<VmError> for PillarError {
    fn from(err: VmError) -> Self {
        PillarError::Vm(Box::new(VmExecError::Exec(ExecError::Revert(err))))
    }
}

impl PillarError {
    /// Reports whether a reorg kept a block out of the pool, or something that
    /// [`Self::ends_slot`]. Another block would fare no better.
    pub(crate) fn is_admission_over(&self) -> bool {
        let is_reorg = matches!(
            self,
            PillarError::Chain(err) if matches!(**err, ChainError::AdmissionReorgInProgress)
        );
        is_reorg || self.ends_slot()
    }

    /// Reports whether the slot can't go on: it is over, also if that cancelled a wait, or
    /// [`Self::is_chain_lost`].
    pub(crate) fn ends_slot(&self) -> bool {
        let is_over = match self {
            PillarError::SlotEnded => true,
            PillarError::Chain(err) => matches!(
                **err,
                ChainError::AdmissionCancelled | ChainError::AdmissionCancelledDuringReorg
            ),
            _ => false,
        };
        is_over || self.is_chain_lost()
    }

    /// Reports whether nothing can be made on this chain any more: it is in an unknown state, or
    /// has a spork that this node does not know (`isFatalChainError`). Who found that out has told
    /// the node.
    pub(crate) fn is_chain_lost(&self) -> bool {
        matches!(self, PillarError::Chain(err) if err.is_fatal_state())
    }

    /// The level of a line about what a slot could not do. It is no error of this node that a
    /// reorg runs or that other blocks came first, or that the node stops. A lost chain has its
    /// own line, and a missed momentum is a warning.
    pub(crate) fn level(&self) -> Level {
        let is_expected = match self {
            PillarError::MomentumTooLate => return Level::WARN,
            PillarError::Chain(err) => came_too_late(err),
            PillarError::Vm(err) | PillarError::GenerateBlock(err) => {
                err.as_verifier_error().is_some_and(is_about_other_blocks)
            }
            _ => false,
        };
        if is_expected || self.is_admission_over() {
            Level::INFO
        } else {
            Level::ERROR
        }
    }

    /// Returns the embedded-contract [`VmError`] carried by this error, if any: the sentinel of
    /// an [`ExecError::Revert`] (deterministic contract rejection). [`ExecError::VmRunPanic`],
    /// [`ExecError::FatalStore`] and non-execution errors carry none.
    pub fn vm_error(&self) -> Option<&VmError> {
        match self {
            PillarError::Vm(err) => match err.as_ref() {
                VmExecError::Exec(ExecError::Revert(vm_err)) => Some(vm_err),
                _ => None,
            },
            _ => None,
        }
    }

    /// Returns the underlying 3-way [`ExecError`] (`Revert` / `RevertMsg` / `VmRunPanic` /
    /// `FatalStore`) carried by this error, if any.
    pub fn exec_error(&self) -> Option<&ExecError> {
        match self {
            PillarError::Vm(err) | PillarError::GenerateBlock(err) => err.as_exec_error(),
            _ => None,
        }
    }

    /// Reports whether this error is a fatal local storage failure (`ExecError::FatalStore`, or
    /// a chain store `Io`/`Corrupt` error).
    pub fn is_fatal_store(&self) -> bool {
        match self {
            PillarError::Vm(err) | PillarError::GenerateBlock(err) => err.is_fatal_store(),
            PillarError::Chain(err) => err.is_fatal_io_or_corrupt(),
            PillarError::ReadSendBlock { source, .. } => source.is_fatal_io_or_corrupt(),
            _ => false,
        }
    }
}

/// Reports whether the verifier refused something only because of what others added to the chain
/// meanwhile. Any other verdict is about what this node made.
fn is_about_other_blocks(err: &VerifierError) -> bool {
    matches!(
        err,
        VerifierError::MTimestampNotIncreasing
            | VerifierError::AbPreviousMissing
            | VerifierError::AbPrevHasCementedOnTop
            | VerifierError::AbPrevHeightExists
            | VerifierError::AbMaGap
            | VerifierError::AbMaMissing
            | VerifierError::AbMaStale(_)
            | VerifierError::AbFromBlockAlreadyReceived
            | VerifierError::AbFromBlockMissing
            | VerifierError::AbSequencerNothing
            | VerifierError::AbSequencerNotNext
    )
}

/// Reports whether the pool refused a block because of others that came before it, or because of a
/// momentum that did.
fn came_too_late(err: &ChainError) -> bool {
    matches!(
        err,
        ChainError::AccountBlockGap
            | ChainError::AccountHeightAlreadyConfirmed
            | ChainError::EmbeddedBlockImmutable
            | ChainError::ForkLostTieBreak
            | ChainError::BlockPriceWorse
            | ChainError::BlockPriceTooSmall
            | ChainError::UncommittedPoolFull
    ) || err.is_acknowledgement_rejection()
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;

    /// go-zenon-v1 `isFatalChainError`: a slot goes on after any other failure of its receives and
    /// updates.
    #[test]
    fn only_a_lost_chain_ends_a_slot() {
        let other = || Box::new(ChainError::Other("cause".into()));
        let unknown_spork = || ChainError::UnimplementedSporks {
            hash: Hash::ZERO,
            height: 5,
            spork_ids: vec![Hash::ZERO],
            message: String::new(),
        };
        for lost in [
            ChainError::CanonicalStateUncertain {
                cause: other(),
                rollback_err: other(),
            },
            ChainError::Halted(String::new()),
            ChainError::AdmissionHalted(String::new()),
            unknown_spork(),
            ChainError::Shared(Arc::new(unknown_spork())),
        ] {
            assert!(PillarError::from(lost).is_chain_lost());
        }
        for err in [
            ChainError::AdmissionReorgInProgress,
            ChainError::AdmissionCancelled,
            ChainError::AdmissionCancelledDuringReorg,
            ChainError::MomentumPoolClosed,
            ChainError::Shared(Arc::new(ChainError::BlockPriceWorse)),
        ] {
            assert!(!PillarError::from(err).is_chain_lost());
        }
        assert!(!PillarError::NothingToGenerate.is_chain_lost());
    }

    /// go-zenon-v1 logs none of this. What others can cause is no error here, but what the
    /// verifier has against a momentum or block of our own making is one.
    #[test]
    fn only_a_failure_of_this_node_is_an_error() {
        let verdict = |err: VerifierError| PillarError::from(VmExecError::from(err));
        let read = || VerifierError::Internal("read".into());
        for err in [
            PillarError::SlotEnded,
            ChainError::AdmissionReorgInProgress.into(),
            ChainError::AdmissionCancelled.into(),
            ChainError::Halted(String::new()).into(),
            ChainError::AccountBlockGap.into(),
            ChainError::EmbeddedBlockImmutable.into(),
            ChainError::BlockPriceTooSmall.into(),
            ChainError::UncommittedPoolFull.into(),
            ChainError::StaleMomentumAcknowledged(String::new()).into(),
            verdict(VerifierError::MTimestampNotIncreasing),
            verdict(VerifierError::AbPreviousMissing),
            verdict(VerifierError::AbPrevHasCementedOnTop),
            verdict(VerifierError::AbPrevHeightExists),
            verdict(VerifierError::AbMaGap),
            verdict(VerifierError::AbMaMissing),
            verdict(VerifierError::AbMaStale(String::new())),
            verdict(VerifierError::AbFromBlockAlreadyReceived),
            verdict(VerifierError::AbFromBlockMissing),
            verdict(VerifierError::AbSequencerNothing),
            PillarError::GenerateBlock(Box::new(VerifierError::AbSequencerNotNext.into())),
        ] {
            assert_eq!(err.level(), Level::INFO, "{err}");
        }
        assert_eq!(PillarError::MomentumTooLate.level(), Level::WARN);
        for err in [
            PillarError::SequencedBlockMissing,
            PillarError::Other("frontier momentum is missing".into()),
            ChainError::Other("read".into()).into(),
            VmError::NotEnoughPlasma.into(),
            verdict(read()),
            verdict(VerifierError::descendant_verify(read())),
            verdict(VerifierError::descendant_verify(
                VerifierError::AbPreviousMissing,
            )),
            verdict(VerifierError::AbHashInvalid),
            verdict(VerifierError::MChangesHashInvalid),
            verdict(VerifierError::MSignatureInvalid),
            verdict(VerifierError::MProducerInvalid),
        ] {
            assert_eq!(err.level(), Level::ERROR, "{err}");
        }
    }

    /// What keeps one contract's block out of the pool keeps out that of the next contract, too.
    #[test]
    fn a_reorg_and_the_end_of_the_slot_end_the_admission() {
        for over in [
            ChainError::AdmissionReorgInProgress,
            ChainError::AdmissionHalted(String::new()),
            ChainError::AdmissionCancelled,
            ChainError::AdmissionCancelledDuringReorg,
        ] {
            assert!(PillarError::from(over).is_admission_over());
        }
        assert!(!PillarError::from(ChainError::BlockPriceWorse).is_admission_over());
        assert!(!PillarError::NothingToGenerate.is_admission_over());
    }

    /// Only the end of the slot cancels a wait. A reorg that takes too long ends the step, and the
    /// slot goes on with the next one.
    #[test]
    fn a_cancelled_wait_ends_the_slot() {
        for ended in [
            PillarError::SlotEnded,
            ChainError::AdmissionCancelled.into(),
            ChainError::AdmissionCancelledDuringReorg.into(),
            ChainError::Halted(String::new()).into(),
        ] {
            assert!(ended.ends_slot(), "{ended}");
        }
        for err in [
            PillarError::NothingToGenerate,
            ChainError::AdmissionReorgInProgress.into(),
            ChainError::BlockPriceWorse.into(),
        ] {
            assert!(!err.ends_slot(), "{err}");
        }
    }
}
