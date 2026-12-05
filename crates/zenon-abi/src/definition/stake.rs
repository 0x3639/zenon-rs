//! Stake embedded-contract ABI and storage types.
//!
//! 1:1 port of Go `vm/embedded/definition/stake.go`.

use std::cmp::Ordering;
use std::sync::LazyLock;

use serde::{Deserialize, Serialize};
use zenon_common::math::I512;
use zenon_common::storage::{KvRead, KvWrite};
use zenon_common::types::{Address, Hash};

use crate::abi::AbiContract;

use super::error::DefinitionError;
use super::macros::{
    decode_var_values, get_or_empty, iterate_skip_nonexistent, key_with_prefix,
    unmarshal_prefixed_addr_hash,
};
use super::serde_helpers::bigint_number;

pub const JSON_STAKE: &str = r#"[
	{"type":"function","name":"Stake","inputs":[{"name":"durationInSec","type":"int64"}]},
	{"type":"function","name":"Cancel","inputs":[{"name":"id","type":"hash"}]},
	{"type":"function","name":"CollectReward","inputs":[]},
	{"type":"function","name":"Update","inputs":[]},
	{"type":"variable","name":"stakeInfo","inputs":[{"name":"amount","type":"uint256"},{"name":"weightedAmount","type":"uint256"},{"name":"startTime","type":"int64"},{"name":"revokeTime","type":"int64"},{"name":"expirationTime","type":"int64"}]}
]"#;

pub const STAKE_METHOD_NAME: &str = "Stake";
pub const CANCEL_STAKE_METHOD_NAME: &str = "Cancel";
pub const STAKE_INFO_VARIABLE_NAME: &str = "stakeInfo";

pub static ABI_STAKE: LazyLock<AbiContract> =
    LazyLock::new(|| AbiContract::from_json(JSON_STAKE).expect("valid static embedded ABI JSON"));

pub const STAKE_INFO_PREFIX: [u8; 1] = [1];

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StakeInfo {
    #[serde(with = "bigint_number")]
    pub amount: I512,
    #[serde(with = "bigint_number")]
    pub weighted_amount: I512,
    pub start_time: i64,
    pub revoke_time: i64,
    pub expiration_time: i64,
    pub stake_address: Address,
    pub id: Hash,
}

impl StakeInfo {
    pub fn save(&self, db: &mut dyn KvWrite) -> Result<(), DefinitionError> {
        let data = ABI_STAKE.pack_variable_panic(
            STAKE_INFO_VARIABLE_NAME,
            abi_vals![
                self.amount,
                self.weighted_amount,
                self.start_time,
                self.revoke_time,
                self.expiration_time
            ],
        );
        db.put(&get_stake_info_key(self.id, self.stake_address), &data)?;
        Ok(())
    }

    pub fn delete(&self, db: &mut dyn KvWrite) -> Result<(), DefinitionError> {
        db.delete(&get_stake_info_key(self.id, self.stake_address))?;
        Ok(())
    }
}

pub fn get_stake_info_key(id: Hash, address: Address) -> Vec<u8> {
    key_with_prefix(STAKE_INFO_PREFIX[0], &[address.bytes(), id.bytes()])
}

fn parse_stake_info(key: &[u8], data: &[u8]) -> Result<StakeInfo, DefinitionError> {
    let mut vals = decode_var_values(&ABI_STAKE, STAKE_INFO_VARIABLE_NAME, data)?;
    let amount = abi_next!(vals);
    let weighted_amount = abi_next!(vals);
    let start_time = abi_next!(vals);
    let revoke_time = abi_next!(vals);
    let expiration_time = abi_next!(vals);
    let (id, stake_address) =
        unmarshal_prefixed_addr_hash(key, STAKE_INFO_PREFIX[0], "invalid key! Not stake info key")?;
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
    db: &dyn KvRead,
    id: Hash,
    address: Address,
) -> Result<StakeInfo, DefinitionError> {
    let key = get_stake_info_key(id, address);
    parse_stake_info(&key, &get_or_empty(db, &key)?)
}

pub fn iterate_stake_entries<F>(db: &dyn KvRead, f: F) -> Result<(), DefinitionError>
where
    F: FnMut(StakeInfo) -> Result<(), DefinitionError>,
{
    iterate_skip_nonexistent(db, &STAKE_INFO_PREFIX, parse_stake_info, f)
}

/// Returns active (`revoke_time == 0`) stake entries for `address`, iterating only the per-address
/// sub-range, together with `(total_amount, total_weighted_amount)`.
pub fn get_stake_list_by_address(
    db: &dyn KvRead,
    address: Address,
) -> Result<(Vec<StakeInfo>, I512, I512), DefinitionError> {
    let mut total = I512::ZERO;
    let mut weighted = I512::ZERO;
    let mut list = Vec::new();
    let prefix = key_with_prefix(STAKE_INFO_PREFIX[0], &[address.bytes()]);
    iterate_skip_nonexistent(db, &prefix, parse_stake_info, |info| {
        if info.revoke_time == 0 {
            total = total
                .checked_add(info.amount)
                .ok_or_else(|| DefinitionError::Other("stake total overflow".to_owned()))?;
            weighted = weighted
                .checked_add(info.weighted_amount)
                .ok_or_else(|| DefinitionError::Other("stake weighted overflow".to_owned()))?;
            list.push(info);
        }
        Ok(())
    })?;
    Ok((list, total, weighted))
}

pub fn cmp_stake_by_expiration_time(a: &StakeInfo, b: &StakeInfo) -> Ordering {
    a.expiration_time
        .cmp(&b.expiration_time)
        .then_with(|| a.id.cmp(&b.id))
}

pub fn sort_stake_by_expiration_time(entries: &mut [StakeInfo]) {
    entries.sort_by(cmp_stake_by_expiration_time);
}
