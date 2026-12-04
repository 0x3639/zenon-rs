//! Spork embedded-contract ABI, community authorization windows, and storage types.
//!
//! 1:1 port of Go `vm/embedded/definition/spork.go`.

use std::sync::LazyLock;

use serde::{Deserialize, Serialize};
use zenon_common::errors::deal_with_err;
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
use super::macros::{key_with_prefix, scan_prefix};

pub const JSON_SPORK: &str = r#"[
	{"type":"function","name":"CreateSpork","inputs":[{"name":"name","type":"string"},{"name":"description","type":"string"}]},
	{"type":"function","name":"ActivateSpork","inputs":[{"name":"id","type":"hash"}]},
	{"type":"variable","name":"sporkInfo","inputs":[{"name":"id","type":"hash"},{"name":"name","type":"string"},{"name":"description","type":"string"},{"name":"activated","type":"bool"},{"name":"enforcementHeight","type":"uint64"}]}
]"#;

pub const SPORK_CREATE_METHOD_NAME: &str = "CreateSpork";
pub const SPORK_ACTIVATE_METHOD_NAME: &str = "ActivateSpork";
pub const SPORK_INFO_VARIABLE_NAME: &str = "sporkInfo";

pub static ABI_SPORK: LazyLock<AbiContract> =
    LazyLock::new(|| AbiContract::from_json_panic(JSON_SPORK));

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

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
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

    pub fn save(&self, db: &mut dyn KvWrite) {
        deal_with_err(db.put(&self.key(), &self.data()));
    }
}

pub fn parse_spork_info(data: &[u8]) -> Spork {
    let mut vals = ABI_SPORK
        .unpack_variable_panic(SPORK_INFO_VARIABLE_NAME, data)
        .into_iter();
    Spork {
        id: abi_next_panic!(vals),
        name: abi_next_panic!(vals),
        description: abi_next_panic!(vals),
        activated: abi_next_panic!(vals),
        enforcement_height: abi_next_panic!(vals),
    }
}

pub fn get_spork_info_by_id(db: &dyn KvRead, id: Hash) -> Option<Spork> {
    let data = deal_with_err(db.get(&key_with_prefix(SPORK_INFO_PREFIX, &[id.bytes()])))
        .unwrap_or_default();
    (!data.is_empty()).then(|| parse_spork_info(&data))
}

pub fn get_all_sporks(db: &dyn KvRead) -> Vec<Spork> {
    deal_with_err(read_all_sporks(db))
}

pub fn read_all_sporks(db: &dyn KvRead) -> Result<Vec<Spork>, DefinitionError> {
    let mut sporks = Vec::new();
    scan_prefix(db, &[SPORK_INFO_PREFIX], |_, data| {
        if !data.is_empty() {
            sporks.push(parse_spork_info(data));
        }
        Ok(())
    })?;
    Ok(sporks)
}
