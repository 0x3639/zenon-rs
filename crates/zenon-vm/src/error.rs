//! Unified VM execution error ([`ExecError`]), auto-receive mismatch diagnostics,
//! and outer [`VmExecError`] types (`docs/DEAL_WITH_ERR_LEDGER.md` §2.1, B1 + C2).
//!
//! Re-exports [`VmError`] (all 70+ protocol sentinel errors from `zenon_abi::constants`)
//! alongside [`ExecError`], [`ExecResult`], [`VmExecError`], [`VmResult`],
//! [`AutoReceiveMismatchError`], and [`AutoReceiveFailedGenerationMismatchError`].

use std::fmt;
use std::io;

use zenon_abi::abi::AbiError;
use zenon_abi::definition::DefinitionError;
use zenon_chain::ChainError;
use zenon_common::define_error;
use zenon_common::storage::KvError;
use zenon_common::types::{Hash, TypeError};
use zenon_consensus::ConsensusError;
use zenon_nom::NomError;
use zenon_store::StoreError;

pub use zenon_abi::constants::VmError;

use crate::verifier::VerifierError;

define_error! {
    /// VM execution error preserving Go `Supervisor` `recover()` and
    /// `sidechain_rejection.go:128` consensus parity (`docs/DEAL_WITH_ERR_LEDGER.md` §2.1).
    ///
    /// **Strict dispatch invariant:**
    /// 1. [`ExecError::Revert`] — deterministic contract/validation rejection -> rolls back
    ///    `FlatOverlay` to `saved_cp` and emits status-2 `ContractReceive` / refund.
    /// 2. [`ExecError::VmRunPanic`] — deterministic VM abort (ABI/key decode error in a contract,
    ///    `SubBalance` underflow, unexpected numeric overflow, `ChainTicker` overflow, or
    ///    defense-in-depth panic caught at the 7 `Supervisor` boundaries) -> discards the whole
    ///    `FlatOverlay`, produces NO block, and is never remembered in `rejected_candidates`. The
    ///    peer that delivered a user block which causes it is quarantined.
    /// 3. [`ExecError::FatalStore`] — **ONLY** [`StoreError::Io`] or [`StoreError::Corrupt`]
    ///    (never peer-triggerable; aborts batch immediately). Intentionally has no `From<StoreError>`
    ///    impl so callers must classify via [`ExecError::from_dwe_store`] / [`ExecError::from_dwe_kv`].
    /// 4. [`ExecError::Internal`] — any other failure of this node to read its own state: a missing
    ///    snapshot, a closed store, chain state that does not decode. Aborts like `VmRunPanic`, and
    ///    says nothing about the block or the peer (go-zenon-v1 `vmerr.InternalError`).
    #[derive(Debug)]
    pub enum ExecError {
        /// Expected deterministic contract/validation rejection (status = 2 / refund).
        #[from]
        Revert(err: VmError) => "{err}",
        /// Non-sentinel deterministic contract revert matching Go's `errors.New(...)` /
        /// `fmt.Errorf(...)` return paths (status = 2 / refund, never `VmRunPanic`).
        RevertMsg(msg: String) => "{msg}",
        /// Deterministic VM execution abort (whole overlay discarded; excluded from quarantine).
        VmRunPanic(msg: String) => "vm run panic: {msg}",
        /// Local storage I/O error, CRC-32C mismatch, or corrupt B+Tree page (`Io | Corrupt` ONLY).
        #[source]
        FatalStore(err: StoreError) => "{err}",
        /// This node could not read its own state. Reads like [`VerifierError::Internal`].
        Internal(msg: String) => "internal error while verifying - {msg}",
    }
}

/// Convenience result alias for embedded contracts, VM contexts, and inner VM helpers.
pub type ExecResult<T> = Result<T, ExecError>;

impl ExecError {
    /// Constructs a deterministic contract rejection (`ExecError::Revert`).
    #[inline]
    #[must_use]
    pub const fn revert(err: VmError) -> Self {
        Self::Revert(err)
    }

    /// Constructs a non-sentinel deterministic contract revert (`ExecError::RevertMsg`,
    /// status = 2 / refund).
    #[inline]
    #[must_use]
    pub fn revert_msg(msg: impl Into<String>) -> Self {
        Self::RevertMsg(msg.into())
    }

    /// Constructs a deterministic VM execution abort (`ExecError::VmRunPanic`).
    #[inline]
    #[must_use]
    pub fn vm_panic(msg: impl Into<String>) -> Self {
        Self::VmRunPanic(msg.into())
    }

    /// Reports that this node could not read its own state (`ExecError::Internal`).
    #[inline]
    #[must_use]
    pub fn internal(err: impl fmt::Display) -> Self {
        Self::Internal(err.to_string())
    }

    /// Classifies a [`StoreError`] from a former `DealWithErr` site:
    /// - `StoreError::Io | StoreError::Corrupt` -> [`ExecError::FatalStore`]
    /// - All other variants (`NotFound`, `Closed`, `StaleSnapshot`, `InvalidArgument`, etc.) ->
    ///   [`ExecError::Internal`]
    #[inline]
    #[must_use]
    pub fn from_dwe_store(err: StoreError) -> Self {
        if err.is_fatal_io_or_corrupt() {
            Self::FatalStore(err)
        } else {
            Self::internal(err)
        }
    }

    /// Classifies a [`KvError`] from a former `DealWithErr` site:
    /// - `KvError::Io | KvError::Corrupt` -> [`ExecError::FatalStore`]
    /// - All other variants (`NotFound`, `Closed`, `Other`) -> [`ExecError::Internal`]
    #[inline]
    #[must_use]
    pub fn from_dwe_kv(err: KvError) -> Self {
        match err {
            KvError::Io(msg) => Self::FatalStore(StoreError::Io(io::Error::other(msg))),
            KvError::Corrupt(msg) => Self::FatalStore(StoreError::Corrupt(msg)),
            other => Self::internal(other),
        }
    }

    /// Classifies a [`DefinitionError`] from a former `DealWithErr` site (where Go panicked on
    /// ANY non-nil error):
    /// - `DefinitionError::Kv` -> as [`ExecError::from_dwe_kv`]
    /// - All other variants (`Vm`, `Abi`, `Type`, `InvalidKey`, etc.) -> [`ExecError::VmRunPanic`]
    #[inline]
    #[must_use]
    pub fn from_dwe_def(err: DefinitionError) -> Self {
        match err {
            DefinitionError::Kv(kv) => Self::from_dwe_kv(kv),
            other => Self::VmRunPanic(other.to_string()),
        }
    }

    /// Classifies a [`DefinitionError`] from a revertible contract lookup site (where Go returned
    /// `if err != nil { return err }` rather than `DealWithErr`):
    /// - `DefinitionError::Vm(vm_err)` (e.g., `VmError::DataNonExistent`) -> [`ExecError::Revert`]
    /// - `DefinitionError::Kv` -> as [`ExecError::from_dwe_kv`]
    /// - All other variants (ABI/key/type decode) -> [`ExecError::VmRunPanic`]
    #[inline]
    #[must_use]
    pub fn from_revert_def(err: DefinitionError) -> Self {
        match err {
            DefinitionError::Vm(vm_err) => Self::Revert(vm_err),
            DefinitionError::Kv(kv) => Self::from_dwe_kv(kv),
            other => Self::VmRunPanic(other.to_string()),
        }
    }

    /// Classifies a [`ChainError`] from a former `DealWithErr` site: `FatalStore` ONLY when the
    /// underlying cause is a fatal storage I/O or corruption error, otherwise
    /// [`ExecError::Internal`]. That includes chain state that does not decode, such as the spork
    /// list, which every user block needs.
    #[must_use]
    pub fn from_dwe_chain(err: ChainError) -> Self {
        match err {
            ChainError::Store(s) => Self::from_dwe_store(s),
            ChainError::Kv(kv) => Self::from_dwe_kv(kv),
            ChainError::Definition(DefinitionError::Kv(kv)) => Self::from_dwe_kv(kv),
            ChainError::Shared(ref inner) => {
                if let Some(fatal) = clone_fatal_store_from_chain(inner) {
                    Self::FatalStore(fatal)
                } else {
                    Self::internal(err)
                }
            }
            other => Self::internal(other),
        }
    }

    /// Classifies a [`ConsensusError`] from a former `DealWithErr` site. Only a number out of
    /// bounds is an [`ExecError::VmRunPanic`]; anything else is state this node lacks.
    #[must_use]
    pub fn from_dwe_consensus(err: ConsensusError) -> Self {
        match err {
            ConsensusError::Store(s) => Self::from_dwe_store(s),
            ConsensusError::Kv(kv) => Self::from_dwe_kv(kv),
            ConsensusError::Chain(c) => Self::from_dwe_chain(c),
            err @ (ConsensusError::ElectionTickOverflow(_)
            | ConsensusError::WeightOverflow
            | ConsensusError::Ticker(_)) => Self::VmRunPanic(err.to_string()),
            other => Self::internal(other),
        }
    }

    /// Classifies a pure ABI pack/unpack error from a former `DealWithErr` site (always
    /// [`ExecError::VmRunPanic`], never [`ExecError::FatalStore`]).
    #[inline]
    #[must_use]
    pub fn from_dwe_abi(err: AbiError) -> Self {
        Self::VmRunPanic(err.to_string())
    }

    /// Returns `true` if this error matches the protocol sentinel `target`:
    /// - `ExecError::Revert(e)` matches `*e == target`
    /// - `ExecError::VmRunPanic(_)` matches `target == VmError::VmRunPanic`
    /// - `ExecError::FatalStore(_)` and `ExecError::Internal(_)` never match a protocol sentinel
    #[inline]
    #[must_use]
    pub fn is_vm_error(&self, target: VmError) -> bool {
        match self {
            Self::Revert(e) => *e == target,
            Self::RevertMsg(_) => false,
            Self::VmRunPanic(_) => target == VmError::VmRunPanic,
            Self::FatalStore(_) | Self::Internal(_) => false,
        }
    }

    /// Returns `true` if this error is a deterministic contract revert
    /// (`ExecError::Revert` or `ExecError::RevertMsg`).
    #[inline]
    #[must_use]
    pub const fn is_revert(&self) -> bool {
        matches!(self, Self::Revert(_) | Self::RevertMsg(_))
    }

    /// Returns `true` if this error is a deterministic VM abort (`ExecError::VmRunPanic`).
    #[inline]
    #[must_use]
    pub const fn is_vm_run_panic(&self) -> bool {
        matches!(self, Self::VmRunPanic(_))
    }

    /// Returns `true` if this error is a fatal local storage failure (`ExecError::FatalStore`).
    #[inline]
    #[must_use]
    pub const fn is_fatal_store(&self) -> bool {
        matches!(self, Self::FatalStore(_))
    }

    /// Returns `true` if this node could not read its own state (`ExecError::FatalStore` or
    /// `ExecError::Internal`).
    #[inline]
    #[must_use]
    pub const fn is_local_fault(&self) -> bool {
        matches!(self, Self::FatalStore(_) | Self::Internal(_))
    }

    /// Returns the underlying [`VmError`] if this is [`ExecError::Revert`].
    #[inline]
    #[must_use]
    pub const fn as_vm_error(&self) -> Option<VmError> {
        match self {
            Self::Revert(e) => Some(*e),
            _ => None,
        }
    }

    /// Returns the underlying [`StoreError`] if this is [`ExecError::FatalStore`].
    #[inline]
    #[must_use]
    pub const fn as_fatal_store(&self) -> Option<&StoreError> {
        match self {
            Self::FatalStore(s) => Some(s),
            _ => None,
        }
    }
}

fn clone_fatal_store_from_chain(err: &ChainError) -> Option<StoreError> {
    match err {
        ChainError::Store(StoreError::Io(io_err)) => {
            Some(StoreError::Io(io::Error::other(io_err.to_string())))
        }
        ChainError::Store(StoreError::Corrupt(msg)) => Some(StoreError::Corrupt(msg.clone())),
        ChainError::Kv(KvError::Io(msg)) => Some(StoreError::Io(io::Error::other(msg.clone()))),
        ChainError::Kv(KvError::Corrupt(msg)) => Some(StoreError::Corrupt(msg.clone())),
        ChainError::Definition(DefinitionError::Kv(KvError::Io(msg))) => {
            Some(StoreError::Io(io::Error::other(msg.clone())))
        }
        ChainError::Definition(DefinitionError::Kv(KvError::Corrupt(msg))) => {
            Some(StoreError::Corrupt(msg.clone()))
        }
        ChainError::Shared(inner) => clone_fatal_store_from_chain(inner),
        _ => None,
    }
}

/// Reports that an externally supplied `ContractReceive` block disagreed with a deterministic
/// local embedded execution (`execution_err == None`) (`vm.AutoReceiveMismatchError`).
///
/// Unwraps to `cause` (`VmError::AutoReceiveChangesHashMismatch` or
/// `VmError::AutoReceiveHashMismatch`) via [`VmExecError::is_vm_error`] while carrying the
/// unique expected hashes produced for that canonical state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AutoReceiveMismatchError {
    pub cause: VmError,
    pub expected_changes_hash: Hash,
    pub expected_hash: Hash,
    pub got_changes_hash: Hash,
    pub got_hash: Hash,
}

impl fmt::Display for AutoReceiveMismatchError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.cause == VmError::AutoReceiveChangesHashMismatch {
            write!(
                f,
                "expected {} but got {}: {}",
                self.expected_changes_hash, self.got_changes_hash, self.cause
            )
        } else {
            write!(
                f,
                "expected {} but got {}: {}",
                self.expected_hash, self.got_hash, self.cause
            )
        }
    }
}

impl std::error::Error for AutoReceiveMismatchError {}

/// Reports that an externally supplied `ContractReceive` block disagreed with a local embedded
/// execution whose contract method returned a non-nil error (`vm.AutoReceiveFailedGenerationMismatchError`).
///
/// Intentionally does **NOT** match `VmError::AutoReceiveChangesHashMismatch` or
/// `VmError::AutoReceiveHashMismatch` via [`VmExecError::is_vm_error`] so callers treat it as an
/// unclassified import failure rather than a permanent consensus verdict (issue #239), while
/// still exposing the locally produced hashes.
#[derive(Debug)]
pub struct AutoReceiveFailedGenerationMismatchError {
    pub changes_hash_mismatch: bool,
    pub expected_changes_hash: Hash,
    pub expected_hash: Hash,
    pub got_changes_hash: Hash,
    pub got_hash: Hash,
    pub execution_err: Box<VmExecError>,
}

impl fmt::Display for AutoReceiveFailedGenerationMismatchError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.changes_hash_mismatch {
            write!(
                f,
                "auto-received block has different changes-hash expected {} but got {} (local generation failed: {})",
                self.expected_changes_hash, self.got_changes_hash, self.execution_err
            )
        } else {
            write!(
                f,
                "auto-received block has different hash expected {} but got {} (local generation failed: {})",
                self.expected_hash, self.got_hash, self.execution_err
            )
        }
    }
}

impl std::error::Error for AutoReceiveFailedGenerationMismatchError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&*self.execution_err)
    }
}

/// Outer error type returned by [`crate::Vm`], [`crate::Supervisor`], and plasma helpers,
/// combining [`ExecError`] (3-way execution outcomes) with [`VerifierError`] and auto-receive
/// mismatch diagnostics.
#[derive(Debug)]
pub enum VmExecError {
    Exec(ExecError),
    Verifier(VerifierError),
    AutoReceiveMismatch(Box<AutoReceiveMismatchError>),
    AutoReceiveFailedGenerationMismatch(Box<AutoReceiveFailedGenerationMismatchError>),
    Chain(ChainError),
    Consensus(ConsensusError),
    Nom(NomError),
    Type(TypeError),
    Other(String),
}

impl fmt::Display for VmExecError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Exec(e) => fmt::Display::fmt(e, f),
            Self::Verifier(e) => fmt::Display::fmt(e, f),
            Self::AutoReceiveMismatch(e) => fmt::Display::fmt(e, f),
            Self::AutoReceiveFailedGenerationMismatch(e) => fmt::Display::fmt(e, f),
            Self::Chain(e) => fmt::Display::fmt(e, f),
            Self::Consensus(e) => fmt::Display::fmt(e, f),
            Self::Nom(e) => fmt::Display::fmt(e, f),
            Self::Type(e) => fmt::Display::fmt(e, f),
            Self::Other(msg) => f.write_str(msg),
        }
    }
}

impl std::error::Error for VmExecError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Exec(e) => Some(e),
            Self::Verifier(e) => Some(e),
            Self::AutoReceiveMismatch(e) => Some(&**e),
            Self::AutoReceiveFailedGenerationMismatch(e) => Some(&**e),
            Self::Chain(e) => Some(e),
            Self::Consensus(e) => Some(e),
            Self::Nom(e) => Some(e),
            Self::Type(e) => Some(e),
            Self::Other(_) => None,
        }
    }
}

impl From<ExecError> for VmExecError {
    #[inline]
    fn from(err: ExecError) -> Self {
        Self::Exec(err)
    }
}

impl From<VmError> for VmExecError {
    #[inline]
    fn from(err: VmError) -> Self {
        Self::Exec(ExecError::Revert(err))
    }
}

impl From<VerifierError> for VmExecError {
    #[inline]
    fn from(err: VerifierError) -> Self {
        Self::Verifier(err)
    }
}

impl From<AutoReceiveMismatchError> for VmExecError {
    #[inline]
    fn from(err: AutoReceiveMismatchError) -> Self {
        Self::AutoReceiveMismatch(Box::new(err))
    }
}

impl From<AutoReceiveFailedGenerationMismatchError> for VmExecError {
    #[inline]
    fn from(err: AutoReceiveFailedGenerationMismatchError) -> Self {
        Self::AutoReceiveFailedGenerationMismatch(Box::new(err))
    }
}

impl From<ChainError> for VmExecError {
    #[inline]
    fn from(err: ChainError) -> Self {
        Self::Chain(err)
    }
}

impl From<ConsensusError> for VmExecError {
    #[inline]
    fn from(err: ConsensusError) -> Self {
        Self::Consensus(err)
    }
}

impl From<NomError> for VmExecError {
    #[inline]
    fn from(err: NomError) -> Self {
        Self::Nom(err)
    }
}

impl From<TypeError> for VmExecError {
    #[inline]
    fn from(err: TypeError) -> Self {
        Self::Type(err)
    }
}

impl VmExecError {
    /// Constructs a [`VmExecError`] wrapping [`ExecError::VmRunPanic`].
    #[inline]
    #[must_use]
    pub fn vm_panic(msg: impl Into<String>) -> Self {
        Self::Exec(ExecError::vm_panic(msg))
    }

    /// Constructs a [`VmExecError`] wrapping [`ExecError::Internal`].
    #[inline]
    #[must_use]
    pub fn internal(err: impl fmt::Display) -> Self {
        Self::Exec(ExecError::internal(err))
    }

    /// The verifier's view of a failed plasma calculation (go-zenon-v1 `mapPowBasePlasmaErr`): a
    /// send no contract answers is refused without a verdict, any other failure is internal.
    #[must_use]
    pub fn into_verifier_error(self) -> VerifierError {
        match self {
            Self::Verifier(err) => err,
            Self::Exec(ExecError::Internal(msg)) => VerifierError::Internal(msg),
            err if err.is_revert() => VerifierError::Other(err.to_string()),
            err => VerifierError::internal(err),
        }
    }

    /// Returns `true` if this error is (or unwraps to) the protocol sentinel `target`.
    ///
    /// Matches Go's `errors.Is(err, constants.Err...)`:
    /// - `Exec(Revert(e))` matches `*e == target`.
    /// - `Exec(VmRunPanic(_))` matches `target == VmError::VmRunPanic`.
    /// - `AutoReceiveMismatch` unwraps to its `cause` (`AutoReceiveChangesHashMismatch` or
    ///   `AutoReceiveHashMismatch`).
    /// - `AutoReceiveFailedGenerationMismatch` intentionally returns `false` for all protocol
    ///   sentinels (issue #239).
    #[inline]
    #[must_use]
    pub fn is_vm_error(&self, target: VmError) -> bool {
        match self {
            Self::Exec(e) => e.is_vm_error(target),
            Self::AutoReceiveMismatch(m) => m.cause == target,
            _ => false,
        }
    }

    /// Returns `true` if this error is a deterministic contract revert.
    #[inline]
    #[must_use]
    pub const fn is_revert(&self) -> bool {
        matches!(
            self,
            Self::Exec(ExecError::Revert(_) | ExecError::RevertMsg(_))
        )
    }

    /// Returns `true` if this error is a deterministic VM run panic.
    #[inline]
    #[must_use]
    pub const fn is_vm_run_panic(&self) -> bool {
        matches!(self, Self::Exec(ExecError::VmRunPanic(_)))
    }

    /// Returns `true` if this error is a fatal local storage failure (`Io | Corrupt`).
    #[inline]
    #[must_use]
    pub const fn is_fatal_store(&self) -> bool {
        matches!(self, Self::Exec(ExecError::FatalStore(_)))
    }

    /// Returns `true` if the VM stopped because this node could not read its own state.
    #[inline]
    #[must_use]
    pub const fn is_local_fault(&self) -> bool {
        matches!(self, Self::Exec(err) if err.is_local_fault())
    }

    /// Returns `true` if this error is a verifier validation verdict (`verifier.IsValidationError`).
    #[inline]
    #[must_use]
    pub fn is_validation_error(&self) -> bool {
        match self {
            Self::Verifier(v) => v.is_validation_error(),
            _ => false,
        }
    }

    /// Returns `true` if this error wraps `ErrVerifierInternal`.
    #[inline]
    #[must_use]
    pub fn is_verifier_internal(&self) -> bool {
        match self {
            Self::Verifier(v) => v.is_internal(),
            _ => false,
        }
    }

    /// Returns the underlying [`ExecError`], if any.
    #[inline]
    #[must_use]
    pub const fn as_exec_error(&self) -> Option<&ExecError> {
        match self {
            Self::Exec(e) => Some(e),
            _ => None,
        }
    }

    /// Returns the underlying [`VerifierError`], if any.
    #[inline]
    #[must_use]
    pub const fn as_verifier_error(&self) -> Option<&VerifierError> {
        match self {
            Self::Verifier(v) => Some(v),
            _ => None,
        }
    }

    /// Returns the underlying [`AutoReceiveMismatchError`], if any.
    #[inline]
    #[must_use]
    pub fn as_auto_receive_mismatch(&self) -> Option<&AutoReceiveMismatchError> {
        match self {
            Self::AutoReceiveMismatch(m) => Some(m),
            _ => None,
        }
    }

    /// Returns the underlying [`AutoReceiveFailedGenerationMismatchError`], if any.
    #[inline]
    #[must_use]
    pub fn as_auto_receive_failed_generation_mismatch(
        &self,
    ) -> Option<&AutoReceiveFailedGenerationMismatchError> {
        match self {
            Self::AutoReceiveFailedGenerationMismatch(m) => Some(m),
            _ => None,
        }
    }
}

/// Convenience result alias for outer VM, plasma, and supervisor operations.
pub type VmResult<T> = Result<T, VmExecError>;

#[cfg(test)]
mod tests {
    use std::error::Error;
    use std::sync::Arc;

    use super::*;

    /// A failure of this node to read its own state: neither a verdict on a block nor the VM's.
    fn assert_internal(err: &ExecError) {
        assert!(!err.is_vm_run_panic(), "blamed on the VM: {err:?}");
        assert!(!err.is_revert(), "blamed on the block: {err:?}");
        assert!(
            !err.is_fatal_store(),
            "{err:?} is neither I/O nor corruption"
        );
        assert!(err.is_local_fault(), "got {err:?}");
        assert!(!err.is_vm_error(VmError::VmRunPanic), "got {err:?}");
        assert!(
            err.to_string()
                .starts_with("internal error while verifying - "),
            "got {err}"
        );
    }

    #[test]
    fn exec_error_three_way_classification_contract() {
        // 1a. Revert (protocol sentinel)
        let rev: ExecError = VmError::InsufficientBalance.into();
        assert!(rev.is_revert());
        assert!(!rev.is_vm_run_panic());
        assert!(!rev.is_fatal_store());
        assert!(rev.is_vm_error(VmError::InsufficientBalance));
        assert!(!rev.is_vm_error(VmError::VmRunPanic));
        assert_eq!(rev.as_vm_error(), Some(VmError::InsufficientBalance));
        assert!(rev.source().is_some());

        // 1b. RevertMsg (Go non-sentinel revert string -> status-2, never VmRunPanic)
        let rev_msg = ExecError::revert_msg("network type not supported");
        assert!(rev_msg.is_revert());
        assert!(!rev_msg.is_vm_run_panic());
        assert!(!rev_msg.is_fatal_store());
        assert!(!rev_msg.is_vm_error(VmError::VmRunPanic));
        assert!(!rev_msg.is_local_fault());
        assert_eq!(rev_msg.as_vm_error(), None);
        assert_eq!(rev_msg.to_string(), "network type not supported");

        // 2. VmRunPanic
        let panic_err = ExecError::vm_panic("negative balance after sub");
        assert!(panic_err.is_vm_run_panic());
        assert!(!panic_err.is_revert());
        assert!(!panic_err.is_local_fault());
        assert!(panic_err.is_vm_error(VmError::VmRunPanic));
        assert!(!panic_err.is_vm_error(VmError::InsufficientBalance));
        assert!(panic_err.to_string().contains("negative balance after sub"));

        // 3. FatalStore ONLY from StoreError::Io | Corrupt or KvError::Io | Corrupt
        let fatal_io = ExecError::from_dwe_store(StoreError::Io(io::Error::other("disk fail")));
        assert!(fatal_io.is_fatal_store());
        assert!(fatal_io.is_local_fault());
        assert!(!fatal_io.is_vm_error(VmError::VmRunPanic));
        assert!(fatal_io.source().is_some());

        let fatal_corrupt = ExecError::from_dwe_store(StoreError::Corrupt("bad crc".into()));
        assert!(fatal_corrupt.is_fatal_store());

        for non_fatal_store in [
            StoreError::NotFound,
            StoreError::Closed,
            StoreError::StaleSnapshot,
            StoreError::InvalidArgument("bad".into()),
            StoreError::Finalized {
                requested: 1,
                finalized: 5,
            },
            StoreError::UnknownActiveSpork(Hash::ZERO),
        ] {
            let e = ExecError::from_dwe_store(non_fatal_store);
            assert_internal(&e);
        }

        // KvError split
        assert!(ExecError::from_dwe_kv(KvError::Io("eio".into())).is_fatal_store());
        assert!(ExecError::from_dwe_kv(KvError::Corrupt("crc".into())).is_fatal_store());
        assert_internal(&ExecError::from_dwe_kv(KvError::NotFound));
        assert_internal(&ExecError::from_dwe_kv(KvError::Closed));
        assert_internal(&ExecError::from_dwe_kv(KvError::Other("misc".into())));

        // DefinitionError: from_dwe_def vs from_revert_def
        assert!(
            ExecError::from_dwe_def(DefinitionError::Vm(VmError::DataNonExistent))
                .is_vm_run_panic()
        );
        assert!(
            ExecError::from_revert_def(DefinitionError::Vm(VmError::DataNonExistent))
                .is_vm_error(VmError::DataNonExistent)
        );
        assert!(
            ExecError::from_dwe_def(DefinitionError::Kv(KvError::Corrupt("bad".into())))
                .is_fatal_store()
        );
        assert!(
            ExecError::from_revert_def(DefinitionError::Kv(KvError::Io("eio".into())))
                .is_fatal_store()
        );
        assert!(
            ExecError::from_revert_def(DefinitionError::InvalidKey("bad".into())).is_vm_run_panic()
        );

        // ChainError (including Shared) & ConsensusError split
        let shared_fatal =
            ChainError::Shared(Arc::new(ChainError::Kv(KvError::Corrupt("corrupt".into()))));
        assert!(ExecError::from_dwe_chain(shared_fatal).is_fatal_store());
        let shared_non_fatal = ChainError::Shared(Arc::new(ChainError::Other("missing".into())));
        assert_internal(&ExecError::from_dwe_chain(shared_non_fatal));
        // A stored spork this node can't decode.
        assert_internal(&ExecError::from_dwe_chain(ChainError::Definition(
            DefinitionError::InvalidKey("bad".into()),
        )));

        assert!(
            ExecError::from_dwe_consensus(ConsensusError::ElectionTickOverflow(99))
                .is_vm_run_panic()
        );
        assert_internal(&ExecError::from_dwe_consensus(
            ConsensusError::NoMomentumStore,
        ));
        assert!(
            ExecError::from_dwe_consensus(ConsensusError::Kv(KvError::Io("eio".into())))
                .is_fatal_store()
        );
    }

    #[test]
    fn auto_receive_mismatch_and_failed_generation_parity() {
        let mismatch: VmExecError = AutoReceiveMismatchError {
            cause: VmError::AutoReceiveChangesHashMismatch,
            expected_changes_hash: Hash::new(b"a"),
            expected_hash: Hash::new(b"b"),
            got_changes_hash: Hash::new(b"c"),
            got_hash: Hash::new(b"d"),
        }
        .into();
        assert!(mismatch.is_vm_error(VmError::AutoReceiveChangesHashMismatch));
        assert!(!mismatch.is_vm_error(VmError::AutoReceiveHashMismatch));

        // Issue #239: AutoReceiveFailedGenerationMismatch MUST NOT match AutoReceive* sentinels.
        let failed_gen: VmExecError = AutoReceiveFailedGenerationMismatchError {
            changes_hash_mismatch: true,
            expected_changes_hash: Hash::new(b"a"),
            expected_hash: Hash::new(b"b"),
            got_changes_hash: Hash::new(b"c"),
            got_hash: Hash::new(b"d"),
            execution_err: Box::new(VmExecError::from(VmError::ForbiddenParam)),
        }
        .into();
        assert!(!failed_gen.is_vm_error(VmError::AutoReceiveChangesHashMismatch));
        assert!(!failed_gen.is_vm_error(VmError::AutoReceiveHashMismatch));
        assert!(failed_gen
            .as_auto_receive_failed_generation_mismatch()
            .is_some());
    }
}
