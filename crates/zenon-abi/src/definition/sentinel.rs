//! Sentinel embedded-contract ABI and storage types.
//!
//! 1:1 port of Go `vm/embedded/definition/sentinel.go`.

use std::sync::LazyLock;

use serde::{Deserialize, Serialize};
use zenon_common::db::Db;
use zenon_common::errors::deal_with_err;
use zenon_common::math::I512;
use zenon_common::types::Address;

use crate::abi::AbiContract;

use super::error::DefinitionError;
use super::macros::{key_with_prefix, scan_prefix_panic};
use super::serde_helpers::bigint_number;

pub const JSON_SENTINEL: &str = r#"[
	{"type":"function","name":"DepositQsr","inputs":[]},
	{"type":"function","name":"WithdrawQsr","inputs":[]},
	{"type":"function","name":"Register","inputs":[]},
	{"type":"function","name":"Revoke","inputs":[]},
	{"type":"function","name":"Update","inputs":[]},
	{"type":"function","name":"CollectReward","inputs":[]},
	{"type":"variable","name":"sentinelInfo","inputs":[{"name":"owner","type":"address"},{"name":"registrationTimestamp","type":"int64"},{"name":"revokeTimestamp","type":"int64"},{"name":"znnAmount","type":"uint256"},{"name":"qsrAmount","type":"uint256"}]}
]"#;

pub const REGISTER_SENTINEL_METHOD_NAME: &str = "Register";
pub const REVOKE_SENTINEL_METHOD_NAME: &str = "Revoke";
pub const SENTINEL_INFO_VARIABLE_NAME: &str = "sentinelInfo";

pub static ABI_SENTINEL: LazyLock<AbiContract> =
    LazyLock::new(|| AbiContract::from_json_panic(JSON_SENTINEL));

pub const SENTINEL_INFO_PREFIX: u8 = 1;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SentinelInfoKey {
    pub owner: Address,
}

impl SentinelInfoKey {
    pub fn key(&self) -> Vec<u8> {
        key_with_prefix(SENTINEL_INFO_PREFIX, &[self.owner.bytes()])
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SentinelInfo {
    pub owner: Address,
    pub registration_timestamp: i64,
    pub revoke_timestamp: i64,
    #[serde(with = "bigint_number")]
    pub znn_amount: I512,
    #[serde(with = "bigint_number")]
    pub qsr_amount: I512,
}

impl SentinelInfo {
    pub fn key(&self) -> Vec<u8> {
        SentinelInfoKey { owner: self.owner }.key()
    }

    pub fn data(&self) -> Vec<u8> {
        ABI_SENTINEL.pack_variable_panic(
            SENTINEL_INFO_VARIABLE_NAME,
            abi_vals![
                self.owner,
                self.registration_timestamp,
                self.revoke_timestamp,
                self.znn_amount,
                self.qsr_amount
            ],
        )
    }

    pub fn save(&self, db: &dyn Db) {
        deal_with_err(db.put(&self.key(), &self.data()));
    }

    pub fn delete(&self, db: &dyn Db) {
        deal_with_err(db.delete(&self.key()));
    }
}

fn parse_sentinel_info(data: &[u8]) -> SentinelInfo {
    let mut vals = ABI_SENTINEL
        .unpack_variable_panic(SENTINEL_INFO_VARIABLE_NAME, data)
        .into_iter();
    SentinelInfo {
        owner: abi_next_panic!(vals),
        registration_timestamp: abi_next_panic!(vals),
        revoke_timestamp: abi_next_panic!(vals),
        znn_amount: abi_next_panic!(vals),
        qsr_amount: abi_next_panic!(vals),
    }
}

pub fn get_sentinel_info_by_owner(db: &dyn Db, address: Address) -> Option<SentinelInfo> {
    let data = deal_with_err(db.get(&SentinelInfoKey { owner: address }.key()));
    (!data.is_empty()).then(|| parse_sentinel_info(&data))
}

pub fn get_all_sentinel_info(db: &dyn Db) -> Vec<SentinelInfo> {
    let mut list = Vec::new();
    scan_prefix_panic(db, &[SENTINEL_INFO_PREFIX], |_, data| {
        if !data.is_empty() {
            list.push(parse_sentinel_info(data));
        }
    });
    list
}

pub fn iterate_sentinel_entries<F>(db: &dyn Db, mut f: F) -> Result<(), DefinitionError>
where
    F: FnMut(SentinelInfo) -> Result<(), DefinitionError>,
{
    let mut iterator = db.new_iterator(&[SENTINEL_INFO_PREFIX]);
    while iterator.next() {
        let data = iterator.value().unwrap_or(&[]);
        if !data.is_empty() {
            if let Err(e) = f(parse_sentinel_info(data)) {
                iterator.release();
                return Err(e);
            }
        }
    }
    if let Some(err) = iterator.error() {
        deal_with_err(Err::<(), _>(err));
    }
    iterator.release();
    Ok(())
}
