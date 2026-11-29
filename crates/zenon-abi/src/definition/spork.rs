//! Spork embedded-contract ABI, community authorization windows, and storage types.
//!
//! 1:1 port of Go `vm/embedded/definition/spork.go`.

use std::sync::LazyLock;

use serde::{Deserialize, Serialize};
use zenon_common::bytes::join_bytes;
use zenon_common::db::{Db, DbError};
use zenon_common::errors::deal_with_err;
use zenon_common::params::{
    ProtocolParams, DEFAULT_COMMUNITY_SPORK_ADDRESS_END_HEIGHT,
    DEFAULT_COMMUNITY_SPORK_ADDRESS_RENEWAL_END_HEIGHT,
    DEFAULT_COMMUNITY_SPORK_ADDRESS_RENEWAL_START_HEIGHT,
    DEFAULT_COMMUNITY_SPORK_ADDRESS_START_HEIGHT,
};
use zenon_common::types::Hash;

use crate::abi::{AbiContract, AbiValue, GoString};

use super::error::DefinitionError;

pub const JSON_SPORK: &str = r#"
	[
		{"type":"function","name":"CreateSpork","inputs":[{"name":"name","type":"string"},{"name":"description","type":"string"}]},
		{"type":"function","name":"ActivateSpork","inputs":[{"name":"id","type":"hash"}]},

		{"type":"variable", "name":"sporkInfo", "inputs":[
			{"name":"id", "type":"hash"},
			{"name":"name", "type":"string"},
			{"name":"description", "type":"string"},
			{"name":"activated", "type": "bool"},
			{"name":"enforcementHeight", "type": "uint64"}
		]}
	]"#;

pub const SPORK_CREATE_METHOD_NAME: &str = "CreateSpork";
pub const SPORK_ACTIVATE_METHOD_NAME: &str = "ActivateSpork";
pub const SPORK_INFO_VARIABLE_NAME: &str = "sporkInfo";

/// Parsed ABI of the spork embedded contract (`definition.ABISpork`).
pub static ABI_SPORK: LazyLock<AbiContract> =
    LazyLock::new(|| AbiContract::from_json_panic(JSON_SPORK));

/// First momentum height where `CommunitySporkAddress` is authorized (`10_109_240`).
pub const COMMUNITY_SPORK_ADDRESS_START_HEIGHT: u64 = DEFAULT_COMMUNITY_SPORK_ADDRESS_START_HEIGHT;
/// Exclusive end height of the initial community spork window (`13_243_712`).
pub const COMMUNITY_SPORK_ADDRESS_END_HEIGHT: u64 = DEFAULT_COMMUNITY_SPORK_ADDRESS_END_HEIGHT;
/// First momentum height of the renewal community spork window (`14_567_887`).
pub const COMMUNITY_SPORK_ADDRESS_RENEWAL_START_HEIGHT: u64 =
    DEFAULT_COMMUNITY_SPORK_ADDRESS_RENEWAL_START_HEIGHT;
/// Exclusive end height of the renewal community spork window (`19_791_986`).
pub const COMMUNITY_SPORK_ADDRESS_RENEWAL_END_HEIGHT: u64 =
    DEFAULT_COMMUNITY_SPORK_ADDRESS_RENEWAL_END_HEIGHT;

/// Storage prefix of spork entries (`1`).
pub const SPORK_INFO_PREFIX: u8 = 1;

/// Returns whether `height` falls within either `[start, end)` or `[renewal_start, renewal_end)`
/// community spork authorization window configured in `params`.
#[inline]
pub const fn is_community_spork_height_authorized(height: u64, params: &ProtocolParams) -> bool {
    (height >= params.community_spork_address_start_height
        && height < params.community_spork_address_end_height)
        || (height >= params.community_spork_address_renewal_start_height
            && height < params.community_spork_address_renewal_end_height)
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Spork {
    #[serde(rename = "id")]
    pub id: Hash,
    #[serde(rename = "name")]
    pub name: GoString,
    #[serde(rename = "description")]
    pub description: GoString,
    #[serde(rename = "activated")]
    pub activated: bool,
    #[serde(rename = "enforcementHeight")]
    pub enforcement_height: u64,
}

impl Spork {
    pub fn key(&self) -> Vec<u8> {
        join_bytes(&[&[SPORK_INFO_PREFIX], self.id.bytes()])
    }

    pub fn data(&self) -> Vec<u8> {
        ABI_SPORK.pack_variable_panic(
            SPORK_INFO_VARIABLE_NAME,
            &[
                self.id.into(),
                AbiValue::from(&self.name),
                AbiValue::from(&self.description),
                self.activated.into(),
                self.enforcement_height.into(),
            ],
        )
    }

    pub fn save(&self, db: &dyn Db) {
        deal_with_err(db.put(&self.key(), &self.data()));
    }
}

/// Decodes a stored spork entry, panicking via [`deal_with_err`] on malformed bytes
/// (`definition.ParseSporkInfo`).
pub fn parse_spork_info(data: &[u8]) -> Spork {
    let mut vals = ABI_SPORK
        .unpack_variable_panic(SPORK_INFO_VARIABLE_NAME, data)
        .into_iter();
    let id = deal_with_err(vals.next().unwrap().into_hash());
    let name = deal_with_err(vals.next().unwrap().into_go_string());
    let description = deal_with_err(vals.next().unwrap().into_go_string());
    let activated = deal_with_err(vals.next().unwrap().into_bool());
    let enforcement_height = deal_with_err(vals.next().unwrap().into_u64());
    Spork {
        id,
        name,
        description,
        activated,
        enforcement_height,
    }
}

/// Returns the spork registered under `id`, or `None` if absent (`definition.GetSporkInfoById`).
pub fn get_spork_info_by_id(db: &dyn Db, id: Hash) -> Option<Spork> {
    let key = join_bytes(&[&[SPORK_INFO_PREFIX], id.bytes()]);
    let data = deal_with_err(db.get(&key));
    if data.is_empty() {
        None
    } else {
        Some(parse_spork_info(&data))
    }
}

/// Returns every registered spork, skipping empty-value entries/tombstones; panics on DB error
/// (`definition.GetAllSporks`).
pub fn get_all_sporks(db: &dyn Db) -> Vec<Spork> {
    deal_with_err(read_all_sporks(db))
}

/// Fallible variant of [`get_all_sporks`] returning DB iterator errors instead of panicking
/// (`definition.ReadAllSporks`).
pub fn read_all_sporks(db: &dyn Db) -> Result<Vec<Spork>, DefinitionError> {
    let mut iterator = db.new_iterator(&[SPORK_INFO_PREFIX]);
    let mut sporks = Vec::new();
    loop {
        if !iterator.next() {
            if let Some(err) = iterator.error() {
                let msg = err.to_string();
                iterator.release();
                return Err(DefinitionError::Db(DbError::Other(msg)));
            }
            break;
        }
        if let Some(data) = iterator.value() {
            if !data.is_empty() {
                sporks.push(parse_spork_info(data));
            }
        }
    }
    iterator.release();
    Ok(sporks)
}
