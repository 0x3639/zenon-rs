//! Unified VM, embedded contract, auto-receive mismatch, and supervisor error types.
//!
//! Re-exports [`VmError`] (all 70+ protocol sentinel errors from `zenon_abi::constants`)
//! alongside [`VmExecError`], [`AutoReceiveMismatchError`], and
//! [`AutoReceiveFailedGenerationMismatchError`].

use std::fmt;

use zenon_abi::abi::AbiError;
use zenon_abi::definition::DefinitionError;
use zenon_chain::ChainError;
use zenon_common::db::DbError;
use zenon_common::types::{Hash, TypeError};
use zenon_consensus::ConsensusError;
use zenon_nom::NomError;
use zenon_wallet::WalletError;

pub use zenon_abi::constants::VmError;

use crate::verifier::VerifierError;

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

impl std::error::Error for AutoReceiveFailedGenerationMismatchError {}

/// Error type returned by [`crate::Vm`], [`crate::Supervisor`], [`crate::embedded::EmbeddedMethod`],
/// and plasma/embedded helpers.
#[derive(Debug, thiserror::Error)]
pub enum VmExecError {
    #[error(transparent)]
    Vm(#[from] VmError),

    #[error(transparent)]
    Verifier(#[from] VerifierError),

    #[error(transparent)]
    AutoReceiveMismatch(Box<AutoReceiveMismatchError>),

    #[error(transparent)]
    AutoReceiveFailedGenerationMismatch(Box<AutoReceiveFailedGenerationMismatchError>),

    #[error(transparent)]
    Chain(#[from] ChainError),

    #[error(transparent)]
    Consensus(#[from] ConsensusError),

    #[error(transparent)]
    Db(#[from] DbError),

    #[error(transparent)]
    Abi(#[from] AbiError),

    #[error(transparent)]
    Definition(DefinitionError),

    #[error(transparent)]
    Nom(#[from] NomError),

    #[error(transparent)]
    Wallet(#[from] WalletError),

    #[error(transparent)]
    Type(#[from] TypeError),

    #[error("{0}")]
    Other(String),
}

impl From<AutoReceiveMismatchError> for VmExecError {
    fn from(err: AutoReceiveMismatchError) -> Self {
        Self::AutoReceiveMismatch(Box::new(err))
    }
}

impl From<AutoReceiveFailedGenerationMismatchError> for VmExecError {
    fn from(err: AutoReceiveFailedGenerationMismatchError) -> Self {
        Self::AutoReceiveFailedGenerationMismatch(Box::new(err))
    }
}

impl From<DefinitionError> for VmExecError {
    fn from(err: DefinitionError) -> Self {
        match err {
            DefinitionError::Vm(vm_err) => Self::Vm(vm_err),
            other => Self::Definition(other),
        }
    }
}

impl VmExecError {
    /// Returns `true` if this error is (or unwraps to) the protocol sentinel `target`.
    ///
    /// Matches Go's `errors.Is(err, constants.Err...)`:
    /// - `AutoReceiveMismatch` unwraps to its `cause` (`AutoReceiveChangesHashMismatch` or
    ///   `AutoReceiveHashMismatch`).
    /// - `AutoReceiveFailedGenerationMismatch` intentionally returns `false` for all protocol
    ///   sentinels (issue #239).
    #[inline]
    pub fn is_vm_error(&self, target: VmError) -> bool {
        match self {
            Self::Vm(e) => *e == target,
            Self::AutoReceiveMismatch(m) => m.cause == target,
            Self::Definition(DefinitionError::Vm(e)) => *e == target,
            _ => false,
        }
    }

    /// Returns `true` if this error is a verifier validation verdict (`verifier.IsValidationError`).
    #[inline]
    pub fn is_validation_error(&self) -> bool {
        match self {
            Self::Verifier(v) => v.is_validation_error(),
            _ => false,
        }
    }

    /// Returns `true` if this error wraps `ErrVerifierInternal`.
    #[inline]
    pub fn is_verifier_internal(&self) -> bool {
        match self {
            Self::Verifier(v) => v.is_internal(),
            _ => false,
        }
    }

    /// Returns the underlying [`VerifierError`], if any.
    #[inline]
    pub fn as_verifier_error(&self) -> Option<&VerifierError> {
        match self {
            Self::Verifier(v) => Some(v),
            _ => None,
        }
    }

    /// Returns the underlying [`AutoReceiveMismatchError`], if any.
    #[inline]
    pub fn as_auto_receive_mismatch(&self) -> Option<&AutoReceiveMismatchError> {
        match self {
            Self::AutoReceiveMismatch(m) => Some(m),
            _ => None,
        }
    }

    /// Returns the underlying [`AutoReceiveFailedGenerationMismatchError`], if any.
    #[inline]
    pub fn as_auto_receive_failed_generation_mismatch(
        &self,
    ) -> Option<&AutoReceiveFailedGenerationMismatchError> {
        match self {
            Self::AutoReceiveFailedGenerationMismatch(m) => Some(m),
            _ => None,
        }
    }
}

/// Convenience result alias for VM, embedded contract, and supervisor operations.
pub type VmResult<T> = Result<T, VmExecError>;
