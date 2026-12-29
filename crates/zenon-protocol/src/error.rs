//! Typed protocol errors built with [`zenon_common::define_error!`] (zero `GoError` / `Sentinel`
//! / `thiserror`).
//!
//! Preserves exact error classification semantics for:
//! - Wire peer disconnects ([`ProtocolError::Wire`] carrying [`ErrCode`]).
//! - Downloader batch shape verdicts ([`ProtocolError::BatchRejected`],
//!   [`ProtocolError::BatchMisplaced`], [`ProtocolError::BatchInconclusive`]).
//! - Local import deferrals ([`ProtocolError::ImportDeferred`] carrying `retry_after: Instant`).
//! - Consensus rejections ([`ProtocolError::SideChainRejected`], `quarantines_peer() == true`,
//!   `poisons_candidate_hash() == true` for a verdict on the header) vs anti-poisoning
//!   uncommitted-body rejections ([`ProtocolError::UncommittedBody`],
//!   `poisons_candidate_hash() == false`, `quarantines_peer() == true`) per
//!   `ARCHITECTURE_UPGRADE_PLAN.md` §6.1 / C3.
//! - `VmError::VmRunPanic` exclusion from `rejected_candidates`.

use std::sync::Arc;

use tokio::time::Instant;
use zenon_chain::ChainError;
use zenon_common::define_error;
use zenon_common::rlp::RlpError;
use zenon_common::types::HashHeight;
use zenon_p2p::peer_error::P2pError;
use zenon_p2p::{disc_reason_for_error, DiscReason};
use zenon_store::StoreError;
use zenon_vm::verifier::VerifierError;
use zenon_vm::{AutoReceiveMismatchError, ExecError, VmError, VmExecError};

use crate::protocol::ErrCode;

/// Formats a [`HashHeight`] identically to Go's `fmt.Sprintf("%v", hh)`.
#[inline]
pub(crate) fn fmt_hash_height(hh: HashHeight) -> String {
    format!("{{{} {}}}", hh.hash, hh.height)
}

define_error! {
    /// Typed error enum for the Zenon P2P sync/gossip protocol, downloader, fetcher, chain bridge,
    /// and multi-core sync pipeline.
    #[derive(Debug, Clone)]
    pub enum ProtocolError {
        /// Wire protocol violation disconnecting the peer (Go `errResp`).
        Wire { code: ErrCode, detail: String } => "{code} - {detail}",

        /// Batch shape verdict: two consecutive momentums do not chain.
        BatchRejected { cause: Box<ProtocolError> } => "{cause}",

        /// Batch shape verdict: batch does not attach to local chain or exceeds rollback depth.
        BatchMisplaced { cause: Box<ProtocolError> } => "{cause}",

        /// Batch shape verdict: side-chain is not strictly longer than local frontier.
        BatchInconclusive { cause: Box<ProtocolError> } => "{cause}",

        /// Local import deferral (e.g. far embedded-receive reconstruction cooldown).
        /// Never drops or quarantines the peer; Stage 1 parks the session asynchronously until
        /// `retry_after`.
        ImportDeferred {
            retry_after: Instant,
            cause: Option<Box<ProtocolError>>,
        } => "import deferred",

        /// Consensus rejection on a candidate's committed bytes: quarantines the delivering peer,
        /// and the chain bridge remembers the hash of the momentum if that alone decides the
        /// verdict (go-zenon-v1 `shouldBlacklistMomentumHash`).
        SideChainRejected {
            momentum: HashHeight,
            cause: Box<ProtocolError>,
        } => "side-chain momentum {momentum:?} rejected: {cause}",

        /// Anti-poisoning rejection strictly on wire bytes NOT committed under `Momentum.Hash`
        /// (mismatched block list/order, block body hash mismatch, V1 non-zero DP prices, oversized
        /// post-DP wire encoding, failures in the 5 unhashed `AccountBlock` fields, or
        /// `Momentum.ChangesHash` mismatch with `!Content.is_empty()`).
        ///
        /// Quarantines the delivering peer (`quarantines_peer() == true`) while NEVER poisoning
        /// `rejected_candidates` (`poisons_candidate_hash() == false`)!
        UncommittedBody {
            momentum: HashHeight,
            cause: Box<ProtocolError>,
        } => "uncommitted body error at {momentum:?}: {cause}",

        /// The timestamp of a momentum is too far ahead of the local clock, although the producer
        /// elected for its slot signed it (`ErrMomentumEarly`). It can be valid moments later or
        /// on another node, so this says nothing about who served it.
        MomentumEarly => "momentum is ahead of the local clock",

        /// Internal marker wrapping a reproducible validation error on a momentum's bytes.
        Validation { cause: Box<ProtocolError> } => "{cause}",

        // --- Protocol / downloader / fetcher / peer typed variants ---
        ShuttingDown => "protocol manager shutting down",
        PeerQuarantined => "peer is quarantined after serving a rejected side-chain",
        /// The hash of the momentum was refused before.
        SideChainKnownInvalid => "side-chain momentum was already rejected",
        AlreadyRegistered => "peer is already registered",
        NotRegistered => "peer is not registered",
        Terminated => "terminated",
        Busy => "busy",
        SyncCancelled => "sync session cancelled",
        SyncStalled => "sync session stalled",
        SyncOriginRejected => "sync origin rejected",
        SyncPeerRejected => "sync peer rejected",

        // --- Wrapped domain errors (Arc-wrapped to remain Clone + Send + Sync) ---
        Chain(err: Arc<ChainError>) => "{err}",
        Store(err: Arc<StoreError>) => "{err}",
        Verifier(err: Arc<VerifierError>) => "{err}",
        Vm(err: Arc<VmExecError>) => "{err}",
        VmCode(err: VmError) => "{err}",
        AutoReceiveMismatch(err: Arc<AutoReceiveMismatchError>) => "{err}",
        P2p(err: Arc<P2pError>) => "{err}",
        Rlp(err: RlpError) => "{err}",
        Wrap { msg: String, cause: Box<ProtocolError> } => "{msg}: {cause}",
        Msg(msg: String) => "{msg}",
    }
}

/// Alias preserving crate-wide `Error` name.
pub type Error = ProtocolError;

/// `Result` alias using [`ProtocolError`].
pub type Result<T, E = ProtocolError> = std::result::Result<T, E>;

impl ProtocolError {
    /// Creates a plain message error.
    #[inline]
    pub fn msg(msg: impl Into<String>) -> Self {
        Self::Msg(msg.into())
    }

    /// Wraps `cause` with contextual `msg` (`"msg: cause"`).
    #[inline]
    pub fn wrap(cause: ProtocolError, msg: impl Into<String>) -> Self {
        Self::Wrap {
            msg: msg.into(),
            cause: Box::new(cause),
        }
    }

    /// Creates a wire protocol error (`errResp`).
    #[inline]
    pub fn wire(code: ErrCode, detail: impl Into<String>) -> Self {
        Self::Wire {
            code,
            detail: detail.into(),
        }
    }

    /// Creates a `BatchRejected` verdict.
    #[inline]
    pub fn batch_rejected(cause: ProtocolError) -> Self {
        Self::BatchRejected {
            cause: Box::new(cause),
        }
    }

    /// Creates a `BatchMisplaced` verdict.
    #[inline]
    pub fn batch_misplaced(cause: ProtocolError) -> Self {
        Self::BatchMisplaced {
            cause: Box::new(cause),
        }
    }

    /// Creates a `BatchInconclusive` verdict.
    #[inline]
    pub fn batch_inconclusive(cause: ProtocolError) -> Self {
        Self::BatchInconclusive {
            cause: Box::new(cause),
        }
    }

    /// Returns `true` if this error is any downloader batch shape verdict.
    #[inline]
    pub fn is_batch_verdict(&self) -> bool {
        self.is_batch_rejected() || self.is_batch_misplaced() || self.is_batch_inconclusive()
    }

    /// Creates a local import deferral (`ImportDeferred`).
    #[inline]
    pub fn import_deferred(retry_after: Instant, cause: Option<ProtocolError>) -> Self {
        Self::ImportDeferred {
            retry_after,
            cause: cause.map(Box::new),
        }
    }

    /// Creates a `SideChainRejected` error.
    #[inline]
    pub fn side_chain_rejected(momentum: HashHeight, cause: ProtocolError) -> Self {
        Self::SideChainRejected {
            momentum,
            cause: Box::new(cause),
        }
    }

    /// Creates an anti-poisoning `UncommittedBody` error (`poisons_candidate_hash() == false`).
    #[inline]
    pub fn uncommitted_body(momentum: HashHeight, cause: ProtocolError) -> Self {
        Self::UncommittedBody {
            momentum,
            cause: Box::new(cause),
        }
    }

    /// The reason a peer is given when this error ends its session.
    pub fn disc_reason(&self) -> DiscReason {
        match self {
            Self::Wire { code, .. } => match code {
                ErrCode::ProtocolVersionMismatch => DiscReason::INCOMPATIBLE_VERSION,
                ErrCode::SuspendedPeer | ErrCode::RequestBudgetExceeded => DiscReason::USELESS_PEER,
                ErrCode::MsgTooLarge
                | ErrCode::Decode
                | ErrCode::InvalidMsgCode
                | ErrCode::NetworkIdMismatch
                | ErrCode::GenesisBlockMismatch
                | ErrCode::NoStatusMsg
                | ErrCode::ExtraStatusMsg => DiscReason::PROTOCOL_ERROR,
            },
            Self::PeerQuarantined => DiscReason::USELESS_PEER,
            Self::AlreadyRegistered => DiscReason::ALREADY_CONNECTED,
            Self::ShuttingDown => DiscReason::QUITTING,
            Self::P2p(err) => disc_reason_for_error(err),
            Self::Wrap { cause, .. } => cause.disc_reason(),
            _ => DiscReason::SUBPROTOCOL_ERROR,
        }
    }

    /// Returns the immediate inner [`ProtocolError`] if this variant wraps one.
    #[inline]
    pub fn inner_proto(&self) -> Option<&ProtocolError> {
        match self {
            Self::BatchRejected { cause }
            | Self::BatchMisplaced { cause }
            | Self::BatchInconclusive { cause }
            | Self::SideChainRejected { cause, .. }
            | Self::UncommittedBody { cause, .. }
            | Self::Validation { cause }
            | Self::Wrap { cause, .. } => Some(cause),
            Self::ImportDeferred { cause, .. } => cause.as_deref(),
            _ => None,
        }
    }

    /// Walks this error chain, returning `true` if `pred` matches any node.
    pub fn any_in_chain(&self, mut pred: impl FnMut(&ProtocolError) -> bool) -> bool {
        let mut cur = Some(self);
        while let Some(e) = cur {
            if pred(e) {
                return true;
            }
            cur = e.inner_proto();
        }
        false
    }

    /// Reports whether this error can poison `rejected_candidates` for the candidate's hash: a
    /// verdict on the header of the momentum (go-zenon-v1 `isPureHashCommittedHeaderVerdict`).
    /// Whether it does also depends on the candidate, see [`crate::attribution`].
    ///
    /// Strictly **`false`** for:
    /// - [`ProtocolError::UncommittedBody`] (C3 anti-poisoning rule!)
    /// - [`VmError::VmRunPanic`]
    /// - [`ProtocolError::ImportDeferred`]
    /// - Batch shape verdicts (`BatchRejected`/`BatchMisplaced`/`BatchInconclusive`)
    /// - `VerifierError::Internal` / `MTimestampInTheFuture` / verdicts on an account-block
    /// - A wrong hash, signature, public key or producer
    /// - Store/chain/transport errors
    pub fn poisons_candidate_hash(&self) -> bool {
        if self.is_uncommitted_body()
            || self.is_import_deferred()
            || self.is_batch_rejected()
            || self.is_batch_misplaced()
            || self.is_batch_inconclusive()
        {
            return false;
        }
        (self.is_side_chain_rejected() || self.is_validation_tagged())
            && self
                .verifier_error()
                .is_some_and(crate::attribution::is_header_verdict)
    }

    /// Reports whether the delivering peer should be quarantined (1h) for this error.
    ///
    /// Strictly **`true`** for [`ProtocolError::SideChainRejected`],
    /// [`ProtocolError::UncommittedBody`] and [`ProtocolError::BatchRejected`], and **`false`**
    /// for `ImportDeferred`, a batch that is misplaced or inconclusive, and whatever may be the
    /// fault of this node (go-zenon-v1 `isValidationRejection`).
    pub fn quarantines_peer(&self) -> bool {
        self.is_side_chain_rejected() || self.is_uncommitted_body() || self.is_batch_rejected()
    }

    #[inline]
    pub fn is_uncommitted_body(&self) -> bool {
        self.any_in_chain(|e| matches!(e, Self::UncommittedBody { .. }))
    }

    #[inline]
    pub fn is_side_chain_rejected(&self) -> bool {
        self.any_in_chain(|e| matches!(e, Self::SideChainRejected { .. }))
    }

    #[inline]
    pub fn is_validation_tagged(&self) -> bool {
        self.any_in_chain(|e| matches!(e, Self::Validation { .. }))
    }

    #[inline]
    pub fn is_batch_rejected(&self) -> bool {
        self.any_in_chain(|e| matches!(e, Self::BatchRejected { .. }))
    }

    #[inline]
    pub fn is_batch_misplaced(&self) -> bool {
        self.any_in_chain(|e| matches!(e, Self::BatchMisplaced { .. }))
    }

    #[inline]
    pub fn is_batch_inconclusive(&self) -> bool {
        self.any_in_chain(|e| matches!(e, Self::BatchInconclusive { .. }))
    }

    #[inline]
    pub fn is_import_deferred(&self) -> bool {
        self.import_deferred_until().is_some()
    }

    pub fn import_deferred_until(&self) -> Option<Instant> {
        let mut cur = Some(self);
        while let Some(e) = cur {
            if let Self::ImportDeferred { retry_after, .. } = e {
                return Some(*retry_after);
            }
            cur = e.inner_proto();
        }
        None
    }

    #[inline]
    pub fn is_momentum_early(&self) -> bool {
        self.any_in_chain(|e| matches!(e, Self::MomentumEarly))
    }

    #[inline]
    pub fn is_side_chain_known_invalid(&self) -> bool {
        self.any_in_chain(|e| matches!(e, Self::SideChainKnownInvalid))
    }

    #[inline]
    pub fn is_peer_quarantined(&self) -> bool {
        self.any_in_chain(|e| matches!(e, Self::PeerQuarantined))
    }

    /// Reports whether the peer asked for more than its request budget ever covers.
    #[inline]
    pub fn is_request_budget_exceeded(&self) -> bool {
        self.any_in_chain(|e| e.wire_code() == Some(ErrCode::RequestBudgetExceeded))
    }

    #[inline]
    pub fn is_shutting_down(&self) -> bool {
        self.any_in_chain(|e| matches!(e, Self::ShuttingDown))
    }

    #[inline]
    pub fn is_busy(&self) -> bool {
        self.any_in_chain(|e| matches!(e, Self::Busy))
    }

    #[inline]
    pub fn is_sync_cancelled(&self) -> bool {
        self.any_in_chain(|e| matches!(e, Self::SyncCancelled))
    }

    #[inline]
    pub fn is_sync_stalled(&self) -> bool {
        self.any_in_chain(|e| matches!(e, Self::SyncStalled))
    }

    #[inline]
    pub fn is_sync_origin_rejected(&self) -> bool {
        self.any_in_chain(|e| matches!(e, Self::SyncOriginRejected))
    }

    #[inline]
    pub fn is_sync_peer_rejected(&self) -> bool {
        self.any_in_chain(|e| matches!(e, Self::SyncPeerRejected))
    }

    pub fn wire_code(&self) -> Option<ErrCode> {
        let mut cur = Some(self);
        while let Some(e) = cur {
            if let Self::Wire { code, .. } = e {
                return Some(*code);
            }
            cur = e.inner_proto();
        }
        None
    }

    pub fn chain_error(&self) -> Option<&ChainError> {
        let mut cur = Some(self);
        while let Some(e) = cur {
            match e {
                Self::Chain(c) => return Some(c),
                Self::Vm(vm) => {
                    if let VmExecError::Chain(c) = vm.as_ref() {
                        return Some(c);
                    }
                }
                _ => {}
            }
            cur = e.inner_proto();
        }
        None
    }

    #[inline]
    pub fn is_canonical_state_uncertain(&self) -> bool {
        self.chain_error()
            .is_some_and(ChainError::is_canonical_state_uncertain)
    }

    /// Reports whether the chain enforces a spork this node does not implement.
    #[inline]
    pub fn is_unimplemented_spork(&self) -> bool {
        self.chain_error()
            .is_some_and(ChainError::is_unimplemented_spork)
    }

    pub fn verifier_error(&self) -> Option<&VerifierError> {
        let mut cur = Some(self);
        while let Some(e) = cur {
            match e {
                Self::Verifier(v) => return Some(v),
                Self::Vm(vm) => {
                    if let Some(v) = vm.as_verifier_error() {
                        return Some(v);
                    }
                }
                _ => {}
            }
            cur = e.inner_proto();
        }
        None
    }

    pub fn is_vm_error(&self, target: VmError) -> bool {
        self.any_in_chain(|e| match e {
            Self::VmCode(v) => *v == target,
            Self::Vm(vm) => vm.is_vm_error(target),
            Self::AutoReceiveMismatch(m) => m.cause == target,
            _ => false,
        })
    }

    /// Reports whether the VM refused an account-block for what it does.
    pub fn is_vm_refusal(&self) -> bool {
        self.any_in_chain(|e| match e {
            Self::VmCode(v) => *v != VmError::VmRunPanic,
            Self::Vm(vm) => matches!(
                vm.as_ref(),
                VmExecError::Exec(ExecError::Revert(_) | ExecError::RevertMsg(_))
                    | VmExecError::Other(_)
            ),
            _ => false,
        })
    }

    #[inline]
    pub fn is_vm_run_panic(&self) -> bool {
        self.is_vm_error(VmError::VmRunPanic)
    }

    /// Formats `SideChainRejected` identically to Go (`"side-chain momentum {<hash> <h>} rejected: <cause>"`).
    pub fn format_side_chain_rejected(momentum: HashHeight, cause: &ProtocolError) -> String {
        format!(
            "side-chain momentum {} rejected: {cause}",
            fmt_hash_height(momentum)
        )
    }
}

impl From<ChainError> for ProtocolError {
    fn from(e: ChainError) -> Self {
        Self::Chain(Arc::new(e))
    }
}

impl From<StoreError> for ProtocolError {
    fn from(e: StoreError) -> Self {
        Self::Store(Arc::new(e))
    }
}

impl From<VerifierError> for ProtocolError {
    fn from(e: VerifierError) -> Self {
        Self::Verifier(Arc::new(e))
    }
}

impl From<VmError> for ProtocolError {
    fn from(e: VmError) -> Self {
        Self::VmCode(e)
    }
}

impl From<VmExecError> for ProtocolError {
    fn from(e: VmExecError) -> Self {
        match e {
            VmExecError::Verifier(v) => Self::Verifier(Arc::new(v)),
            VmExecError::Exec(ExecError::Revert(v)) => Self::VmCode(v),
            VmExecError::AutoReceiveMismatch(a) => Self::AutoReceiveMismatch(Arc::new(*a)),
            VmExecError::Chain(c) => Self::Chain(Arc::new(c)),
            other => Self::Vm(Arc::new(other)),
        }
    }
}

impl From<AutoReceiveMismatchError> for ProtocolError {
    fn from(e: AutoReceiveMismatchError) -> Self {
        Self::AutoReceiveMismatch(Arc::new(e))
    }
}

impl From<P2pError> for ProtocolError {
    fn from(e: P2pError) -> Self {
        Self::P2p(Arc::new(e))
    }
}

impl From<RlpError> for ProtocolError {
    fn from(e: RlpError) -> Self {
        Self::Rlp(e)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn error_predicates_and_anti_poisoning_contract() {
        let hh = HashHeight::new(zenon_common::types::Hash::new(b"m1"), 10);

        let scr = ProtocolError::side_chain_rejected(
            hh,
            ProtocolError::from(VerifierError::MChangesHashInvalid),
        );
        assert!(scr.is_side_chain_rejected());
        assert!(scr.poisons_candidate_hash());
        assert!(scr.quarantines_peer());

        // C3 anti-poisoning: UncommittedBody quarantines peer, NEVER poisons candidate hash!
        let ub = ProtocolError::uncommitted_body(
            hh,
            ProtocolError::from(VerifierError::AbSignatureInvalid),
        );
        assert!(ub.is_uncommitted_body());
        assert!(!ub.poisons_candidate_hash());
        assert!(ub.quarantines_peer());

        // VmRunPanic: an account-block that panics the VM quarantines the peer and never poisons
        // the candidate hash. That of a contract receive is the fault of this node.
        let panic_err = ProtocolError::from(VmExecError::vm_panic("boom"));
        assert!(panic_err.is_vm_run_panic());
        assert!(!panic_err.poisons_candidate_hash());
        assert!(!panic_err.quarantines_peer());

        for wrapped_panic in [
            ProtocolError::uncommitted_body(hh, panic_err.clone()),
            ProtocolError::side_chain_rejected(hh, panic_err),
        ] {
            assert!(!wrapped_panic.poisons_candidate_hash());
            assert!(wrapped_panic.quarantines_peer());
        }

        // Ahead of the clock, or without the parent of an account-block: held against the peer,
        // but the candidate can be valid later or on another branch. The hash commits to neither
        // signature nor producer.
        for verdict in [
            VerifierError::MSignatureInvalid,
            VerifierError::MProducerInvalid,
            VerifierError::MTimestampInTheFuture,
            VerifierError::AbPreviousMissing,
            VerifierError::AbMaMissing,
            VerifierError::AbFromBlockMissing,
        ] {
            let err = ProtocolError::side_chain_rejected(hh, verdict.into());
            assert!(!err.poisons_candidate_hash(), "{err}");
            assert!(err.quarantines_peer(), "{err}");
        }

        // Of the batch verdicts only one that does not chain says something about the peer.
        let shape = || ProtocolError::msg("shape");
        for (err, quarantines) in [
            (ProtocolError::batch_rejected(shape()), true),
            (ProtocolError::batch_misplaced(shape()), false),
            (ProtocolError::batch_inconclusive(shape()), false),
        ] {
            assert!(!err.poisons_candidate_hash(), "{err:?}");
            assert_eq!(err.quarantines_peer(), quarantines, "{err:?}");
        }

        // ImportDeferred: NEVER poisons AND NEVER quarantines!
        let until = Instant::now();
        let def = ProtocolError::import_deferred(until, Some(ProtocolError::msg("cooldown")));
        assert_eq!(def.import_deferred_until(), Some(until));
        assert!(!def.poisons_candidate_hash());
        assert!(!def.quarantines_peer());

        // Wire error preserves ErrCode across Wrap.
        let wire = ProtocolError::wrap(
            ProtocolError::wire(ErrCode::RequestBudgetExceeded, "over burst"),
            "peer",
        );
        assert_eq!(wire.wire_code(), Some(ErrCode::RequestBudgetExceeded));
    }
}
