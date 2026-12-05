//! Sentinel embedded-contract ABI and storage types.
//!
//! 1:1 port of Go `vm/embedded/definition/sentinel.go`.

use std::sync::LazyLock;

use serde::{Deserialize, Serialize};
use zenon_common::math::I512;
use zenon_common::storage::{KvRead, KvWrite};
use zenon_common::types::Address;

use crate::abi::AbiContract;

use super::error::DefinitionError;
use super::macros::{
    collect_skip_nonexistent, decode_var_values, get_or_empty, iterate_skip_nonexistent,
    key_with_prefix,
};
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

pub static ABI_SENTINEL: LazyLock<AbiContract> = LazyLock::new(|| {
    AbiContract::from_json(JSON_SENTINEL).expect("valid static embedded ABI JSON")
});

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

    pub fn save(&self, db: &mut dyn KvWrite) -> Result<(), DefinitionError> {
        db.put(&self.key(), &self.data())?;
        Ok(())
    }

    pub fn delete(&self, db: &mut dyn KvWrite) -> Result<(), DefinitionError> {
        db.delete(&self.key())?;
        Ok(())
    }
}

fn parse_sentinel_info(data: &[u8]) -> Result<SentinelInfo, DefinitionError> {
    let mut vals = decode_var_values(&ABI_SENTINEL, SENTINEL_INFO_VARIABLE_NAME, data)?;
    Ok(SentinelInfo {
        owner: abi_next!(vals),
        registration_timestamp: abi_next!(vals),
        revoke_timestamp: abi_next!(vals),
        znn_amount: abi_next!(vals),
        qsr_amount: abi_next!(vals),
    })
}

pub fn get_sentinel_info_by_owner(
    db: &dyn KvRead,
    address: Address,
) -> Result<Option<SentinelInfo>, DefinitionError> {
    let data = get_or_empty(db, &SentinelInfoKey { owner: address }.key())?;
    if data.is_empty() {
        return Ok(None);
    }
    Ok(Some(parse_sentinel_info(&data)?))
}

pub fn get_all_sentinel_info(db: &dyn KvRead) -> Result<Vec<SentinelInfo>, DefinitionError> {
    collect_skip_nonexistent(db, &[SENTINEL_INFO_PREFIX], |_, data| {
        parse_sentinel_info(data)
    })
}

pub fn iterate_sentinel_entries<F>(db: &dyn KvRead, f: F) -> Result<(), DefinitionError>
where
    F: FnMut(SentinelInfo) -> Result<(), DefinitionError>,
{
    iterate_skip_nonexistent(
        db,
        &[SENTINEL_INFO_PREFIX],
        |_, data| parse_sentinel_info(data),
        f,
    )
}
