//! Error type for embedded-contract storage definitions and key/value codecs.

use zenon_common::db::DbError;
use zenon_common::types::TypeError;

use crate::abi::AbiError;
use crate::constants::VmError;

/// Errors returned by embedded-contract definition storage getters, savers, and parsers.
#[derive(Debug, thiserror::Error)]
pub enum DefinitionError {
    #[error(transparent)]
    Vm(#[from] VmError),
    #[error(transparent)]
    Abi(#[from] AbiError),
    #[error(transparent)]
    Db(#[from] DbError),
    #[error(transparent)]
    Type(#[from] TypeError),
    #[error("{0}")]
    InvalidKey(String),
    #[error("malformed bridge request key")]
    MalformedRequestKey,
    #[error("{0}")]
    Other(String),
}

impl DefinitionError {
    /// Returns `true` if this error is [`VmError::DataNonExistent`].
    #[inline]
    pub fn is_data_non_existent(&self) -> bool {
        matches!(self, Self::Vm(VmError::DataNonExistent))
    }

    /// Returns `true` if this error is [`DbError::NotFound`].
    #[inline]
    pub fn is_not_found(&self) -> bool {
        matches!(self, Self::Db(DbError::NotFound))
    }
}
