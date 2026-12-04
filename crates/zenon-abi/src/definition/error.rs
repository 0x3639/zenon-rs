//! Error type for embedded-contract storage definitions and key/value codecs.

use zenon_common::db::DbError;
use zenon_common::define_error;
use zenon_common::types::TypeError;

use crate::abi::AbiError;
use crate::constants::VmError;

define_error! {
    /// Errors returned by embedded-contract definition storage getters, savers, and parsers.
    #[derive(Debug)]
    pub enum DefinitionError {
        #[from]
        Vm(err: VmError) => "{err}",
        #[from]
        Abi(err: AbiError) => "{err}",
        #[from]
        Db(err: DbError) => "{err}",
        #[from]
        Type(err: TypeError) => "{err}",
        InvalidKey(msg: String) => "{msg}",
        MalformedRequestKey => "malformed bridge request key",
        Other(msg: String) => "{msg}",
    }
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
