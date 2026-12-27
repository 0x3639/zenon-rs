//! Spork embedded-contract ABI, community authorization windows, and storage types.
//!
//! 1:1 port of Go `vm/embedded/definition/spork.go`.

use std::sync::LazyLock;

use serde::{Deserialize, Serialize};
use zenon_common::params::{
    ProtocolParams, DEFAULT_COMMUNITY_SPORK_ADDRESS_END_HEIGHT,
    DEFAULT_COMMUNITY_SPORK_ADDRESS_RENEWAL_END_HEIGHT,
    DEFAULT_COMMUNITY_SPORK_ADDRESS_RENEWAL_START_HEIGHT,
    DEFAULT_COMMUNITY_SPORK_ADDRESS_START_HEIGHT,
};
use zenon_common::storage::{KvRead, KvWrite};
use zenon_common::types::Hash;

use crate::abi::{AbiContract, GoString};

use super::error::DefinitionError;
use super::macros::{collect_skip_nonexistent, decode_var_values, get_or_empty, key_with_prefix};

pub const JSON_SPORK: &str = r#"[
	{"type":"function","name":"CreateSpork","inputs":[{"name":"name","type":"string"},{"name":"description","type":"string"}]},
	{"type":"function","name":"ActivateSpork","inputs":[{"name":"id","type":"hash"}]},
	{"type":"variable","name":"sporkInfo","inputs":[{"name":"id","type":"hash"},{"name":"name","type":"string"},{"name":"description","type":"string"},{"name":"activated","type":"bool"},{"name":"enforcementHeight","type":"uint64"}]}
]"#;

pub const SPORK_CREATE_METHOD_NAME: &str = "CreateSpork";
pub const SPORK_ACTIVATE_METHOD_NAME: &str = "ActivateSpork";
pub const SPORK_INFO_VARIABLE_NAME: &str = "sporkInfo";

pub static ABI_SPORK: LazyLock<AbiContract> =
    LazyLock::new(|| AbiContract::from_json(JSON_SPORK).expect("valid static embedded ABI JSON"));

pub const COMMUNITY_SPORK_ADDRESS_START_HEIGHT: u64 = DEFAULT_COMMUNITY_SPORK_ADDRESS_START_HEIGHT;
pub const COMMUNITY_SPORK_ADDRESS_END_HEIGHT: u64 = DEFAULT_COMMUNITY_SPORK_ADDRESS_END_HEIGHT;
pub const COMMUNITY_SPORK_ADDRESS_RENEWAL_START_HEIGHT: u64 =
    DEFAULT_COMMUNITY_SPORK_ADDRESS_RENEWAL_START_HEIGHT;
pub const COMMUNITY_SPORK_ADDRESS_RENEWAL_END_HEIGHT: u64 =
    DEFAULT_COMMUNITY_SPORK_ADDRESS_RENEWAL_END_HEIGHT;

pub const SPORK_INFO_PREFIX: u8 = 1;

#[inline]
pub const fn is_community_spork_height_authorized(height: u64, params: &ProtocolParams) -> bool {
    (height >= params.community_spork_address_start_height
        && height < params.community_spork_address_end_height)
        || (height >= params.community_spork_address_renewal_start_height
            && height < params.community_spork_address_renewal_end_height)
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Spork {
    pub id: Hash,
    pub name: GoString,
    pub description: GoString,
    pub activated: bool,
    pub enforcement_height: u64,
}

impl Spork {
    pub fn key(&self) -> Vec<u8> {
        key_with_prefix(SPORK_INFO_PREFIX, &[self.id.bytes()])
    }

    pub fn data(&self) -> Vec<u8> {
        ABI_SPORK.pack_variable_panic(
            SPORK_INFO_VARIABLE_NAME,
            abi_vals![
                self.id,
                self.name,
                self.description,
                self.activated,
                self.enforcement_height
            ],
        )
    }

    pub fn save(&self, db: &mut dyn KvWrite) -> Result<(), DefinitionError> {
        db.put(&self.key(), &self.data())?;
        Ok(())
    }
}

pub fn parse_spork_info(data: &[u8]) -> Result<Spork, DefinitionError> {
    let mut vals = decode_var_values(&ABI_SPORK, SPORK_INFO_VARIABLE_NAME, data)?;
    Ok(Spork {
        id: abi_next!(vals),
        name: abi_next!(vals),
        description: abi_next!(vals),
        activated: abi_next!(vals),
        enforcement_height: abi_next!(vals),
    })
}

pub fn get_spork_info_by_id(db: &dyn KvRead, id: Hash) -> Result<Option<Spork>, DefinitionError> {
    let data = get_or_empty(db, &key_with_prefix(SPORK_INFO_PREFIX, &[id.bytes()]))?;
    if data.is_empty() {
        return Ok(None);
    }
    Ok(Some(parse_spork_info(&data)?))
}

pub fn get_all_sporks(db: &dyn KvRead) -> Result<Vec<Spork>, DefinitionError> {
    read_all_sporks(db)
}

pub fn read_all_sporks(db: &dyn KvRead) -> Result<Vec<Spork>, DefinitionError> {
    collect_skip_nonexistent(db, &[SPORK_INFO_PREFIX], |_, data| parse_spork_info(data))
}
