//! Stake embedded-contract ABI and storage types.
//!
//! 1:1 port of Go `vm/embedded/definition/stake.go`.

use std::cmp::Ordering;
use std::sync::LazyLock;

use num_bigint::BigInt;
use serde::{Deserialize, Serialize};
use zenon_common::bytes::join_bytes;
use zenon_common::db::{Db, DbError};
use zenon_common::types::{Address, Hash, ADDRESS_SIZE};

use crate::abi::{AbiContract, AbiValue};
use crate::constants::VmError;

use super::error::DefinitionError;
use super::serde_helpers::bigint_number;

pub const JSON_STAKE: &str = r#"
	[
		{"type":"function","name":"Stake","inputs":[{"name":"durationInSec", "type":"int64"}]},
		{"type":"function","name":"Cancel","inputs":[{"name":"id","type":"hash"}]},
		{"type":"function","name":"CollectReward","inputs":[]},
		{"type":"function","name":"Update", "inputs":[]},

		{"type":"variable", "name":"stakeInfo", "inputs":[
			{"name":"amount", "type":"uint256"},
			{"name":"weightedAmount", "type":"uint256"},
			{"name":"startTime", "type":"int64"},
			{"name":"revokeTime", "type":"int64"},
			{"name":"expirationTime", "type":"int64"}
		]}
	]"#;

pub const STAKE_METHOD_NAME: &str = "Stake";
pub const CANCEL_STAKE_METHOD_NAME: &str = "Cancel";
pub const STAKE_INFO_VARIABLE_NAME: &str = "stakeInfo";

/// Parsed ABI of the stake embedded contract (`definition.ABIStake`).
pub static ABI_STAKE: LazyLock<AbiContract> =
    LazyLock::new(|| AbiContract::from_json_panic(JSON_STAKE));

pub const STAKE_INFO_PREFIX: [u8; 1] = [1];

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StakeInfo {
    #[serde(rename = "amount", with = "bigint_number")]
    pub amount: BigInt,
    #[serde(rename = "weightedAmount", with = "bigint_number")]
    pub weighted_amount: BigInt,
    #[serde(rename = "startTime")]
    pub start_time: i64,
    #[serde(rename = "revokeTime")]
    pub revoke_time: i64,
    #[serde(rename = "expirationTime")]
    pub expiration_time: i64,
    #[serde(rename = "stakeAddress")]
    pub stake_address: Address,
    #[serde(rename = "id")]
    pub id: Hash,
}

impl StakeInfo {
    pub fn save(&self, db: &dyn Db) -> Result<(), DefinitionError> {
        let data = ABI_STAKE.pack_variable_panic(
            STAKE_INFO_VARIABLE_NAME,
            &[
                AbiValue::from(&self.amount),
                AbiValue::from(&self.weighted_amount),
                self.start_time.into(),
                self.revoke_time.into(),
                self.expiration_time.into(),
            ],
        );
        db.put(&get_stake_info_key(self.id, self.stake_address), &data)?;
        Ok(())
    }

    pub fn delete(&self, db: &dyn Db) -> Result<(), DefinitionError> {
        db.delete(&get_stake_info_key(self.id, self.stake_address))?;
        Ok(())
    }
}

pub fn get_stake_info_key(id: Hash, address: Address) -> Vec<u8> {
    join_bytes(&[&STAKE_INFO_PREFIX, address.bytes(), id.bytes()])
}

fn is_stake_info_key(key: &[u8]) -> bool {
    key.len() > 1 + ADDRESS_SIZE && key[0] == STAKE_INFO_PREFIX[0]
}

fn unmarshal_stake_info_key(key: &[u8]) -> Result<(Hash, Address), DefinitionError> {
    if !is_stake_info_key(key) {
        return Err(DefinitionError::InvalidKey(
            "invalid key! Not stake info key".to_owned(),
        ));
    }
    let id = Hash::from_bytes(&key[1 + ADDRESS_SIZE..])?;
    let addr = Address::from_bytes(&key[1..1 + ADDRESS_SIZE])?;
    Ok((id, addr))
}

fn parse_stake_info(key: &[u8], data: &[u8]) -> Result<StakeInfo, DefinitionError> {
    if data.is_empty() {
        return Err(VmError::DataNonExistent.into());
    }
    let mut vals = ABI_STAKE
        .unpack_variable(STAKE_INFO_VARIABLE_NAME, data)?
        .into_iter();
    let amount = vals.next().unwrap().into_big_int()?;
    let weighted_amount = vals.next().unwrap().into_big_int()?;
    let start_time = vals.next().unwrap().into_i64()?;
    let revoke_time = vals.next().unwrap().into_i64()?;
    let expiration_time = vals.next().unwrap().into_i64()?;
    let (id, stake_address) = unmarshal_stake_info_key(key)?;
    Ok(StakeInfo {
        amount,
        weighted_amount,
        start_time,
        revoke_time,
        expiration_time,
        stake_address,
        id,
    })
}

pub fn get_stake_info(
    db: &dyn Db,
    id: Hash,
    address: Address,
) -> Result<StakeInfo, DefinitionError> {
    let key = get_stake_info_key(id, address);
    let data = db.get(&key)?;
    parse_stake_info(&key, &data)
}

pub fn iterate_stake_entries<F>(db: &dyn Db, mut f: F) -> Result<(), DefinitionError>
where
    F: FnMut(StakeInfo) -> Result<(), DefinitionError>,
{
    let mut iterator = db.new_iterator(&STAKE_INFO_PREFIX);
    loop {
        if !iterator.next() {
            if let Some(err) = iterator.error() {
                let msg = err.to_string();
                iterator.release();
                return Err(DefinitionError::Db(DbError::Other(msg)));
            }
            break;
        }
        let key = iterator.key().unwrap_or(&[]);
        let val = iterator.value().unwrap_or(&[]);
        match parse_stake_info(key, val) {
            Ok(info) => {
                if let Err(e) = f(info) {
                    iterator.release();
                    return Err(e);
                }
            }
            Err(DefinitionError::Vm(VmError::DataNonExistent)) => {}
            Err(e) => {
                iterator.release();
                return Err(e);
            }
        }
    }
    iterator.release();
    Ok(())
}

/// Returns active (`revoke_time == 0`) stake entries for `address`, iterating only the per-address
/// sub-range, together with `(total_amount, total_weighted_amount)`.
pub fn get_stake_list_by_address(
    db: &dyn Db,
    address: Address,
) -> Result<(Vec<StakeInfo>, BigInt, BigInt), DefinitionError> {
    let mut total = BigInt::ZERO;
    let mut weighted = BigInt::ZERO;
    let mut list = Vec::new();

    let prefix = join_bytes(&[&STAKE_INFO_PREFIX, address.bytes()]);
    let mut iterator = db.new_iterator(&prefix);
    loop {
        if !iterator.next() {
            if let Some(err) = iterator.error() {
                let msg = err.to_string();
                iterator.release();
                return Err(DefinitionError::Db(DbError::Other(msg)));
            }
            break;
        }
        let key = iterator.key().unwrap_or(&[]);
        let val = iterator.value().unwrap_or(&[]);
        match parse_stake_info(key, val) {
            Ok(info) => {
                if info.revoke_time == 0 {
                    total += &info.amount;
                    weighted += &info.weighted_amount;
                    list.push(info);
                }
            }
            Err(DefinitionError::Vm(VmError::DataNonExistent)) => {}
            Err(e) => {
                iterator.release();
                return Err(e);
            }
        }
    }
    iterator.release();
    Ok((list, total, weighted))
}

/// Ordering helper matching Go `StakeByExpirationTime`: ascending `expiration_time`,
/// ties broken by ascending `id`.
pub fn cmp_stake_by_expiration_time(a: &StakeInfo, b: &StakeInfo) -> Ordering {
    a.expiration_time
        .cmp(&b.expiration_time)
        .then_with(|| a.id.cmp(&b.id))
}

/// Sorts stake entries in place by ascending expiration time, ties broken by ascending id.
pub fn sort_stake_by_expiration_time(entries: &mut [StakeInfo]) {
    entries.sort_by(cmp_stake_by_expiration_time);
}
