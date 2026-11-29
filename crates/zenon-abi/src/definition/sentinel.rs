//! Sentinel embedded-contract ABI and storage types.
//!
//! 1:1 port of Go `vm/embedded/definition/sentinel.go`.

use std::sync::LazyLock;

use num_bigint::BigInt;
use serde::{Deserialize, Serialize};
use zenon_common::bytes::join_bytes;
use zenon_common::db::Db;
use zenon_common::errors::deal_with_err;
use zenon_common::types::Address;

use crate::abi::{AbiContract, AbiValue};

use super::error::DefinitionError;
use super::serde_helpers::bigint_number;

pub const JSON_SENTINEL: &str = r#"
	[
		{"type":"function","name":"DepositQsr","inputs":[]},
		{"type":"function","name":"WithdrawQsr","inputs":[]},
		{"type":"function","name":"Register","inputs":[]},
		{"type":"function","name":"Revoke","inputs":[]},
		{"type":"function","name":"Update", "inputs":[]},
		{"type":"function","name":"CollectReward","inputs":[]},

		{"type":"variable","name":"sentinelInfo","inputs":[
			{"name":"owner","type":"address"},
			{"name":"registrationTimestamp","type":"int64"},
			{"name":"revokeTimestamp","type":"int64"},
			{"name":"znnAmount","type":"uint256"},
			{"name":"qsrAmount","type":"uint256"}]}
	]"#;

pub const REGISTER_SENTINEL_METHOD_NAME: &str = "Register";
pub const REVOKE_SENTINEL_METHOD_NAME: &str = "Revoke";
pub const SENTINEL_INFO_VARIABLE_NAME: &str = "sentinelInfo";

/// Parsed ABI of the sentinel embedded contract (`definition.ABISentinel`).
pub static ABI_SENTINEL: LazyLock<AbiContract> =
    LazyLock::new(|| AbiContract::from_json_panic(JSON_SENTINEL));

pub const SENTINEL_INFO_PREFIX: u8 = 1;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct SentinelInfoKey {
    #[serde(rename = "owner")]
    pub owner: Address,
}

impl SentinelInfoKey {
    pub fn key(&self) -> Vec<u8> {
        join_bytes(&[&[SENTINEL_INFO_PREFIX], self.owner.bytes()])
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SentinelInfo {
    #[serde(rename = "owner")]
    pub owner: Address,
    #[serde(rename = "registrationTimestamp")]
    pub registration_timestamp: i64,
    #[serde(rename = "revokeTimestamp")]
    pub revoke_timestamp: i64,
    #[serde(rename = "znnAmount", with = "bigint_number")]
    pub znn_amount: BigInt,
    #[serde(rename = "qsrAmount", with = "bigint_number")]
    pub qsr_amount: BigInt,
}

impl SentinelInfo {
    pub fn key(&self) -> Vec<u8> {
        SentinelInfoKey { owner: self.owner }.key()
    }

    pub fn data(&self) -> Vec<u8> {
        ABI_SENTINEL.pack_variable_panic(
            SENTINEL_INFO_VARIABLE_NAME,
            &[
                self.owner.into(),
                self.registration_timestamp.into(),
                self.revoke_timestamp.into(),
                AbiValue::from(&self.znn_amount),
                AbiValue::from(&self.qsr_amount),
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
    let owner = deal_with_err(vals.next().unwrap().into_address());
    let registration_timestamp = deal_with_err(vals.next().unwrap().into_i64());
    let revoke_timestamp = deal_with_err(vals.next().unwrap().into_i64());
    let znn_amount = deal_with_err(vals.next().unwrap().into_big_int());
    let qsr_amount = deal_with_err(vals.next().unwrap().into_big_int());
    SentinelInfo {
        owner,
        registration_timestamp,
        revoke_timestamp,
        znn_amount,
        qsr_amount,
    }
}

/// Returns the sentinel registered by `address`, or `None` if absent.
pub fn get_sentinel_info_by_owner(db: &dyn Db, address: Address) -> Option<SentinelInfo> {
    let key = SentinelInfoKey { owner: address }.key();
    let data = deal_with_err(db.get(&key));
    if data.is_empty() {
        None
    } else {
        Some(parse_sentinel_info(&data))
    }
}

/// Returns every stored sentinel in storage-key order, skipping empty-value entries/tombstones.
pub fn get_all_sentinel_info(db: &dyn Db) -> Vec<SentinelInfo> {
    let mut iterator = db.new_iterator(&[SENTINEL_INFO_PREFIX]);
    let mut list = Vec::new();
    loop {
        if !iterator.next() {
            if let Some(err) = iterator.error() {
                deal_with_err(Err::<(), _>(err));
            }
            break;
        }
        if let Some(data) = iterator.value() {
            if !data.is_empty() {
                list.push(parse_sentinel_info(data));
            }
        }
    }
    iterator.release();
    list
}

/// Calls `f` for each stored sentinel in storage-key order, skipping empty-value entries/tombstones.
pub fn iterate_sentinel_entries<F>(db: &dyn Db, mut f: F) -> Result<(), DefinitionError>
where
    F: FnMut(SentinelInfo) -> Result<(), DefinitionError>,
{
    let mut iterator = db.new_iterator(&[SENTINEL_INFO_PREFIX]);
    loop {
        if !iterator.next() {
            if let Some(err) = iterator.error() {
                deal_with_err(Err::<(), _>(err));
            }
            break;
        }
        if let Some(data) = iterator.value() {
            if !data.is_empty() {
                let info = parse_sentinel_info(data);
                if let Err(e) = f(info) {
                    iterator.release();
                    return Err(e);
                }
            }
        }
    }
    iterator.release();
    Ok(())
}
