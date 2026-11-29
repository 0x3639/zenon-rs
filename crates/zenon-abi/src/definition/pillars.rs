//! Pillar embedded-contract ABI, registration params, delegation, epoch history, and epoch terms.
//!
//! 1:1 port of Go `vm/embedded/definition/pillars.go`.
//!
//! **CRITICAL ENDIANNESS DISTINCTION**:
//! - `PillarEpochHistory` key: `[0x05] || le_u64(epoch) || name.as_bytes()` (**LITTLE-ENDIAN** `u64`!)
//! - `PillarEpochTerms` key: `[0x06] || SHA3_256(name) || be_u64(effective_epoch)` (**BIG-ENDIAN** `u64`!)

use std::sync::LazyLock;

use num_bigint::BigInt;
use serde::{Deserialize, Serialize};
use zenon_common::bytes::join_bytes;
use zenon_common::db::{Db, DbError};
use zenon_common::types::{Address, Hash, HASH_SIZE};

use crate::abi::{AbiContract, AbiValue, GoString};
use crate::constants::VmError;

use super::error::DefinitionError;
use super::serde_helpers::{bigint_number, bigint_string};

pub const JSON_PILLARS: &str = r#"
	[
{"type":"function","name":"Update", "inputs":[]},
		{"type":"function","name":"Register", "inputs":[
			{"name":"name","type":"string"},
			{"name":"producerAddress","type":"address"},
			{"name":"rewardAddress","type":"address"},
			{"name":"giveBlockRewardPercentage","type":"uint8"},
			{"name":"giveDelegateRewardPercentage","type":"uint8"}
		]},
		{"type":"function","name":"RegisterLegacy", "inputs":[
			{"name":"name","type":"string"},
			{"name":"producerAddress","type":"address"},
			{"name":"rewardAddress","type":"address"},
			{"name":"giveBlockRewardPercentage","type":"uint8"},
			{"name":"giveDelegateRewardPercentage","type":"uint8"}, 
			{"name":"publicKey", "type":"string"}, 
			{"name":"signature","type":"string"}
		]},
		{"type":"function","name":"UpdatePillar", "inputs":[
			{"name":"name","type":"string"},
			{"name":"producerAddress","type":"address"},
			{"name":"rewardAddress","type":"address"},
			{"name":"giveBlockRewardPercentage","type":"uint8"},
			{"name":"giveDelegateRewardPercentage","type":"uint8"}
		]},
		{"type":"function","name":"DepositQsr", "inputs":[]},
		{"type":"function","name":"WithdrawQsr", "inputs":[]},
		{"type":"function","name":"Revoke","inputs":[{"name":"name","type":"string"}]},
		{"type":"function","name":"Delegate", "inputs":[{"name":"name","type":"string"}]},
		{"type":"function","name":"Undelegate","inputs":[]},
		{"type":"function","name":"CollectReward","inputs":[]},

		{"type":"variable","name":"pillarInfo","inputs":[
			{"name":"name","type":"string"},
			{"name":"blockProducingAddress","type":"address"},
			{"name":"rewardWithdrawAddress","type":"address"},
			{"name":"stakeAddress","type":"address"},
			{"name":"amount","type":"uint256"},
			{"name":"registrationTime","type":"int64"},
			{"name":"revokeTime","type":"int64"},
			{"name":"giveBlockRewardPercentage","type":"uint8"},
			{"name":"giveDelegateRewardPercentage","type":"uint8"},
			{"name":"pillarType","type":"uint8"}
		]},
		{"type":"variable","name":"producingPillarName","inputs":[
			{"name":"name","type":"string"}
		]},
		{"type":"variable","name":"LegacyPillarEntry","inputs":[
			{"name":"pillarCount", "type":"uint8"}
		]},
		{"type":"variable","name":"delegationInfo","inputs":[
			{"name":"name","type":"string"}
		]},
		{"type":"variable","name":"pillarEpochHistory","inputs":[
			{"name":"giveBlockRewardPercentage","type":"uint8"},
			{"name":"giveDelegateRewardPercentage","type":"uint8"},
			{"name":"producedBlockNum","type":"int32"},
			{"name":"expectedBlockNum","type":"int32"},
			{"name":"weight","type":"uint256"}
		]},
		{"type":"variable","name":"pillarEpochTerms","inputs":[
			{"name":"giveBlockRewardPercentage","type":"uint8"},
			{"name":"giveDelegateRewardPercentage","type":"uint8"}
		]}
	]"#;

pub const REGISTER_METHOD_NAME: &str = "Register";
pub const LEGACY_REGISTER_METHOD_NAME: &str = "RegisterLegacy";
pub const UPDATE_PILLAR_METHOD_NAME: &str = "UpdatePillar";
pub const REVOKE_METHOD_NAME: &str = "Revoke";
pub const DELEGATE_METHOD_NAME: &str = "Delegate";
pub const UNDELEGATE_METHOD_NAME: &str = "Undelegate";

pub const PILLAR_INFO_VARIABLE_NAME: &str = "pillarInfo";
pub const PRODUCING_PILLAR_NAME_VARIABLE_NAME: &str = "producingPillarName";
pub const LEGACY_PILLAR_ENTRY_VARIABLE_NAME: &str = "LegacyPillarEntry";
pub const DELEGATION_INFO_VARIABLE_NAME: &str = "delegationInfo";
pub const PILLAR_EPOCH_HISTORY_VARIABLE_NAME: &str = "pillarEpochHistory";
pub const PILLAR_EPOCH_TERMS_VARIABLE_NAME: &str = "pillarEpochTerms";

/// Parsed ABI of the pillar embedded contract (`definition.ABIPillars`).
pub static ABI_PILLARS: LazyLock<AbiContract> =
    LazyLock::new(|| AbiContract::from_json_panic(JSON_PILLARS));

pub const PILLAR_INFO_KEY_PREFIX: [u8; 1] = [1];
pub const PRODUCING_PILLAR_NAME_KEY_PREFIX: [u8; 1] = [2];
pub const LEGACY_PILLAR_ENTRY_KEY_PREFIX: [u8; 1] = [3];
pub const DELEGATION_INFO_KEY_PREFIX: [u8; 1] = [4];
pub const PILLAR_EPOCH_HISTORY_KEY_PREFIX: [u8; 1] = [5];
pub const PILLAR_EPOCH_TERMS_KEY_PREFIX: [u8; 1] = [6];

pub const ANY_PILLAR_TYPE: u8 = 0;
pub const LEGACY_PILLAR_TYPE: u8 = 1;
pub const NORMAL_PILLAR_TYPE: u8 = 2;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RegisterParam {
    pub name: GoString,
    pub producer_address: Address,
    pub reward_address: Address,
    pub give_block_reward_percentage: u8,
    pub give_delegate_reward_percentage: u8,
}

impl RegisterParam {
    pub fn unpack(method: &str, input: &[u8]) -> Result<Self, DefinitionError> {
        let mut vals = ABI_PILLARS.unpack_method(method, input)?.into_iter();
        Ok(Self {
            name: vals.next().unwrap().into_go_string()?,
            producer_address: vals.next().unwrap().into_address()?,
            reward_address: vals.next().unwrap().into_address()?,
            give_block_reward_percentage: vals.next().unwrap().into_u8()?,
            give_delegate_reward_percentage: vals.next().unwrap().into_u8()?,
        })
    }

    pub fn pack(&self, method: &str) -> Result<Vec<u8>, DefinitionError> {
        Ok(ABI_PILLARS.pack_method(
            method,
            &[
                AbiValue::from(&self.name),
                self.producer_address.into(),
                self.reward_address.into(),
                self.give_block_reward_percentage.into(),
                self.give_delegate_reward_percentage.into(),
            ],
        )?)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LegacyRegisterParam {
    pub register: RegisterParam,
    pub public_key: GoString,
    pub signature: GoString,
}

impl LegacyRegisterParam {
    pub fn unpack(input: &[u8]) -> Result<Self, DefinitionError> {
        let mut vals = ABI_PILLARS
            .unpack_method(LEGACY_REGISTER_METHOD_NAME, input)?
            .into_iter();
        let register = RegisterParam {
            name: vals.next().unwrap().into_go_string()?,
            producer_address: vals.next().unwrap().into_address()?,
            reward_address: vals.next().unwrap().into_address()?,
            give_block_reward_percentage: vals.next().unwrap().into_u8()?,
            give_delegate_reward_percentage: vals.next().unwrap().into_u8()?,
        };
        let public_key = vals.next().unwrap().into_go_string()?;
        let signature = vals.next().unwrap().into_go_string()?;
        Ok(Self {
            register,
            public_key,
            signature,
        })
    }

    pub fn pack(&self) -> Result<Vec<u8>, DefinitionError> {
        Ok(ABI_PILLARS.pack_method(
            LEGACY_REGISTER_METHOD_NAME,
            &[
                AbiValue::from(&self.register.name),
                self.register.producer_address.into(),
                self.register.reward_address.into(),
                self.register.give_block_reward_percentage.into(),
                self.register.give_delegate_reward_percentage.into(),
                AbiValue::from(&self.public_key),
                AbiValue::from(&self.signature),
            ],
        )?)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct PillarInfo {
    pub name: GoString,
    pub block_producing_address: Address,
    pub reward_withdraw_address: Address,
    pub stake_address: Address,
    #[serde(with = "bigint_number")]
    pub amount: BigInt,
    pub registration_time: i64,
    pub revoke_time: i64,
    pub give_block_reward_percentage: u8,
    pub give_delegate_reward_percentage: u8,
    pub pillar_type: u8,
}

impl PillarInfo {
    #[inline]
    pub fn is_active(&self) -> bool {
        self.revoke_time == 0
    }

    pub fn save(&self, db: &dyn Db) -> Result<(), DefinitionError> {
        let data = ABI_PILLARS.pack_variable(
            PILLAR_INFO_VARIABLE_NAME,
            &[
                AbiValue::from(&self.name),
                self.block_producing_address.into(),
                self.reward_withdraw_address.into(),
                self.stake_address.into(),
                AbiValue::from(&self.amount),
                self.registration_time.into(),
                self.revoke_time.into(),
                self.give_block_reward_percentage.into(),
                self.give_delegate_reward_percentage.into(),
                self.pillar_type.into(),
            ],
        )?;
        db.put(&get_pillar_info_key(&self.name), &data)?;
        Ok(())
    }
}

pub fn get_pillar_info_key(name: impl AsRef<[u8]>) -> Vec<u8> {
    join_bytes(&[&PILLAR_INFO_KEY_PREFIX, Hash::new(name.as_ref()).bytes()])
}

fn parse_pillar_info(data: &[u8]) -> Result<PillarInfo, DefinitionError> {
    if data.is_empty() {
        return Err(VmError::DataNonExistent.into());
    }
    let mut vals = ABI_PILLARS
        .unpack_variable(PILLAR_INFO_VARIABLE_NAME, data)?
        .into_iter();
    Ok(PillarInfo {
        name: vals.next().unwrap().into_go_string()?,
        block_producing_address: vals.next().unwrap().into_address()?,
        reward_withdraw_address: vals.next().unwrap().into_address()?,
        stake_address: vals.next().unwrap().into_address()?,
        amount: vals.next().unwrap().into_big_int()?,
        registration_time: vals.next().unwrap().into_i64()?,
        revoke_time: vals.next().unwrap().into_i64()?,
        give_block_reward_percentage: vals.next().unwrap().into_u8()?,
        give_delegate_reward_percentage: vals.next().unwrap().into_u8()?,
        pillar_type: vals.next().unwrap().into_u8()?,
    })
}

pub fn get_pillar_info(db: &dyn Db, name: impl AsRef<[u8]>) -> Result<PillarInfo, DefinitionError> {
    let key = get_pillar_info_key(name);
    let data = db.get(&key)?;
    parse_pillar_info(&data)
}

pub fn get_pillars_list(
    db: &dyn Db,
    only_active: bool,
    pillar_type: u8,
) -> Result<Vec<PillarInfo>, DefinitionError> {
    let mut iterator = db.new_iterator(&PILLAR_INFO_KEY_PREFIX);
    let mut list = Vec::new();
    loop {
        if !iterator.next() {
            if let Some(err) = iterator.error() {
                let msg = err.to_string();
                iterator.release();
                return Err(DefinitionError::Db(DbError::Other(msg)));
            }
            break;
        }
        let val = iterator.value().unwrap_or(&[]);
        match parse_pillar_info(val) {
            Ok(pillar) => {
                if (!only_active || pillar.revoke_time == 0)
                    && (pillar_type == ANY_PILLAR_TYPE || pillar_type == pillar.pillar_type)
                {
                    list.push(pillar);
                }
            }
            Err(DefinitionError::Vm(VmError::DataNonExistent)) => continue,
            Err(e) => {
                iterator.release();
                return Err(e);
            }
        }
    }
    iterator.release();
    Ok(list)
}

// === ProducingPillar ===

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProducingPillar {
    pub producing: Address,
    pub name: GoString,
}

impl ProducingPillar {
    pub fn save(&self, db: &dyn Db) -> Result<(), DefinitionError> {
        let data = ABI_PILLARS.pack_variable(
            PRODUCING_PILLAR_NAME_VARIABLE_NAME,
            &[AbiValue::from(&self.name)],
        )?;
        db.put(&get_producing_pillar_key(self.producing), &data)?;
        Ok(())
    }
}

pub fn get_producing_pillar_key(producing: Address) -> Vec<u8> {
    join_bytes(&[&PRODUCING_PILLAR_NAME_KEY_PREFIX, producing.bytes()])
}

fn unmarshal_producing_pillar_key(key: &[u8]) -> Result<Address, DefinitionError> {
    if key.first() != Some(&PRODUCING_PILLAR_NAME_KEY_PREFIX[0]) {
        return Err(DefinitionError::InvalidKey(
            "invalid key! Not producing pillar key".to_owned(),
        ));
    }
    Ok(Address::from_bytes(&key[1..])?)
}

fn parse_producing_pillar(key: &[u8], data: &[u8]) -> Result<ProducingPillar, DefinitionError> {
    if data.is_empty() {
        return Err(VmError::DataNonExistent.into());
    }
    let mut vals = ABI_PILLARS
        .unpack_variable(PRODUCING_PILLAR_NAME_VARIABLE_NAME, data)?
        .into_iter();
    let name = vals.next().unwrap().into_go_string()?;
    let producing = unmarshal_producing_pillar_key(key)?;
    Ok(ProducingPillar { producing, name })
}

pub fn get_producing_pillar_name(
    db: &dyn Db,
    address: Address,
) -> Result<ProducingPillar, DefinitionError> {
    let key = get_producing_pillar_key(address);
    let data = db.get(&key)?;
    parse_producing_pillar(&key, &data)
}

// === DelegationInfo ===

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct DelegationInfo {
    pub backer: Address,
    pub name: GoString,
}

impl DelegationInfo {
    pub fn save(&self, db: &dyn Db) -> Result<(), DefinitionError> {
        let data = ABI_PILLARS
            .pack_variable(DELEGATION_INFO_VARIABLE_NAME, &[AbiValue::from(&self.name)])?;
        db.put(&get_delegation_info_key(self.backer), &data)?;
        Ok(())
    }

    pub fn delete(&self, db: &dyn Db) -> Result<(), DefinitionError> {
        db.delete(&get_delegation_info_key(self.backer))?;
        Ok(())
    }
}

pub fn get_delegation_info_key(addr: Address) -> Vec<u8> {
    join_bytes(&[&DELEGATION_INFO_KEY_PREFIX, addr.bytes()])
}

fn unmarshal_delegation_info_key(key: &[u8]) -> Result<Address, DefinitionError> {
    if key.first() != Some(&DELEGATION_INFO_KEY_PREFIX[0]) {
        return Err(DefinitionError::InvalidKey(
            "invalid key! Not delegation info key".to_owned(),
        ));
    }
    Ok(Address::from_bytes(&key[1..])?)
}

fn parse_delegation_info(key: &[u8], data: &[u8]) -> Result<DelegationInfo, DefinitionError> {
    if data.is_empty() {
        return Err(VmError::DataNonExistent.into());
    }
    let mut vals = ABI_PILLARS
        .unpack_variable(DELEGATION_INFO_VARIABLE_NAME, data)?
        .into_iter();
    let name = vals.next().unwrap().into_go_string()?;
    let backer = unmarshal_delegation_info_key(key)?;
    Ok(DelegationInfo { backer, name })
}

pub fn get_delegation_info(
    db: &dyn Db,
    address: Address,
) -> Result<DelegationInfo, DefinitionError> {
    let key = get_delegation_info_key(address);
    let data = db.get(&key)?;
    parse_delegation_info(&key, &data)
}

pub fn get_delegations_list(db: &dyn Db) -> Result<Vec<DelegationInfo>, DefinitionError> {
    let mut iterator = db.new_iterator(&DELEGATION_INFO_KEY_PREFIX);
    let mut list = Vec::new();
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
        match parse_delegation_info(key, val) {
            Ok(info) => list.push(info),
            Err(DefinitionError::Vm(VmError::DataNonExistent)) => continue,
            Err(e) => {
                iterator.release();
                return Err(e);
            }
        }
    }
    iterator.release();
    Ok(list)
}

// === LegacyPillarEntry ===

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct LegacyPillarEntry {
    #[serde(rename = "pillarCount")]
    pub pillar_count: u8,
    #[serde(rename = "keyIdHash")]
    pub key_id_hash: Hash,
}

impl LegacyPillarEntry {
    pub fn save(&self, db: &dyn Db) -> Result<(), DefinitionError> {
        let data = ABI_PILLARS.pack_variable(
            LEGACY_PILLAR_ENTRY_VARIABLE_NAME,
            &[self.pillar_count.into()],
        )?;
        db.put(&get_legacy_pillar_entry_key(self.key_id_hash), &data)?;
        Ok(())
    }

    pub fn delete(&self, db: &dyn Db) -> Result<(), DefinitionError> {
        db.delete(&get_legacy_pillar_entry_key(self.key_id_hash))?;
        Ok(())
    }
}

pub fn get_legacy_pillar_entry_key(key_id_hash: Hash) -> Vec<u8> {
    join_bytes(&[&LEGACY_PILLAR_ENTRY_KEY_PREFIX, key_id_hash.bytes()])
}

fn unmarshal_legacy_pillar_entry_key(key: &[u8]) -> Result<Hash, DefinitionError> {
    if key.first() != Some(&LEGACY_PILLAR_ENTRY_KEY_PREFIX[0]) {
        return Err(DefinitionError::InvalidKey(
            "invalid key! Not legacy pillar key".to_owned(),
        ));
    }
    Ok(Hash::from_bytes(&key[1..])?)
}

fn parse_legacy_pillar_entry(
    key: &[u8],
    data: &[u8],
) -> Result<LegacyPillarEntry, DefinitionError> {
    if data.is_empty() {
        return Err(VmError::DataNonExistent.into());
    }
    let mut vals = ABI_PILLARS
        .unpack_variable(LEGACY_PILLAR_ENTRY_VARIABLE_NAME, data)?
        .into_iter();
    let pillar_count = vals.next().unwrap().into_u8()?;
    let key_id_hash = unmarshal_legacy_pillar_entry_key(key)?;
    Ok(LegacyPillarEntry {
        pillar_count,
        key_id_hash,
    })
}

pub fn get_legacy_pillar_entry(
    db: &dyn Db,
    key_id_hash: Hash,
) -> Result<LegacyPillarEntry, DefinitionError> {
    let key = get_legacy_pillar_entry_key(key_id_hash);
    let data = db.get(&key)?;
    parse_legacy_pillar_entry(&key, &data)
}

pub fn get_legacy_pillar_list(db: &dyn Db) -> Result<Vec<LegacyPillarEntry>, DefinitionError> {
    let mut iterator = db.new_iterator(&LEGACY_PILLAR_ENTRY_KEY_PREFIX);
    let mut list = Vec::new();
    loop {
        if !iterator.next() {
            if let Some(err) = iterator.error() {
                let msg = err.to_string();
                iterator.release();
                return Err(DefinitionError::Db(DbError::Other(msg)));
            }
            break;
        }
        let val = iterator.value().unwrap_or(&[]);
        if val.is_empty() {
            continue;
        }
        let key = iterator.key().unwrap_or(&[]);
        match parse_legacy_pillar_entry(key, val) {
            Ok(entry) => list.push(entry),
            Err(e) => {
                iterator.release();
                return Err(e);
            }
        }
    }
    iterator.release();
    Ok(list)
}

// === PillarEpochHistory (LITTLE-ENDIAN u64 epoch!) ===

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PillarEpochHistory {
    #[serde(rename = "name")]
    pub name: GoString,
    #[serde(rename = "epoch")]
    pub epoch: u64,
    #[serde(rename = "giveBlockRewardPercentage")]
    pub give_block_reward_percentage: u8,
    #[serde(rename = "giveDelegateRewardPercentage")]
    pub give_delegate_reward_percentage: u8,
    #[serde(rename = "producedBlockNum")]
    pub produced_block_num: i32,
    #[serde(rename = "expectedBlockNum")]
    pub expected_block_num: i32,
    #[serde(rename = "weight", with = "bigint_string")]
    pub weight: BigInt,
}

impl PillarEpochHistory {
    pub fn save(&self, db: &dyn Db) -> Result<(), DefinitionError> {
        let data = ABI_PILLARS.pack_variable(
            PILLAR_EPOCH_HISTORY_VARIABLE_NAME,
            &[
                self.give_block_reward_percentage.into(),
                self.give_delegate_reward_percentage.into(),
                self.produced_block_num.into(),
                self.expected_block_num.into(),
                AbiValue::from(&self.weight),
            ],
        )?;
        db.put(
            &get_pillar_epoch_history_entry_key(self.epoch, &self.name),
            &data,
        )?;
        Ok(())
    }
}

/// Prefix key: `[0x05] || le_u64(epoch)` (CRITICAL: **Little-Endian**!).
pub fn get_pillar_epoch_history_prefix_key(epoch: u64) -> Vec<u8> {
    let epoch_bytes = epoch.to_le_bytes();
    join_bytes(&[&PILLAR_EPOCH_HISTORY_KEY_PREFIX, &epoch_bytes])
}

/// Entry key: `[0x05] || le_u64(epoch) || name.as_bytes()` (CRITICAL: **Little-Endian**!).
pub fn get_pillar_epoch_history_entry_key(epoch: u64, name: impl AsRef<[u8]>) -> Vec<u8> {
    join_bytes(&[&get_pillar_epoch_history_prefix_key(epoch), name.as_ref()])
}

fn unmarshal_pillar_epoch_history_entry_key(
    key: &[u8],
) -> Result<(u64, GoString), DefinitionError> {
    if key.len() < 9 || key[0] != PILLAR_EPOCH_HISTORY_KEY_PREFIX[0] {
        return Err(DefinitionError::InvalidKey(
            "invalid key! Not PillarEpochHistory key".to_owned(),
        ));
    }
    let mut epoch_arr = [0u8; 8];
    epoch_arr.copy_from_slice(&key[1..9]);
    let epoch = u64::from_le_bytes(epoch_arr);
    let name = GoString(key[9..].to_vec());
    Ok((epoch, name))
}

fn parse_pillar_epoch_history_entry(
    key: &[u8],
    data: &[u8],
) -> Result<PillarEpochHistory, DefinitionError> {
    if data.is_empty() {
        return Err(VmError::DataNonExistent.into());
    }
    let mut vals = ABI_PILLARS
        .unpack_variable(PILLAR_EPOCH_HISTORY_VARIABLE_NAME, data)?
        .into_iter();
    let give_block_reward_percentage = vals.next().unwrap().into_u8()?;
    let give_delegate_reward_percentage = vals.next().unwrap().into_u8()?;
    let produced_block_num = vals.next().unwrap().into_i32()?;
    let expected_block_num = vals.next().unwrap().into_i32()?;
    let weight = vals.next().unwrap().into_big_int()?;
    let (epoch, name) = unmarshal_pillar_epoch_history_entry_key(key)?;
    Ok(PillarEpochHistory {
        name,
        epoch,
        give_block_reward_percentage,
        give_delegate_reward_percentage,
        produced_block_num,
        expected_block_num,
        weight,
    })
}

pub fn get_pillar_epoch_history_list(
    db: &dyn Db,
    epoch: u64,
) -> Result<Vec<PillarEpochHistory>, DefinitionError> {
    let prefix = get_pillar_epoch_history_prefix_key(epoch);
    let mut iterator = db.new_iterator(&prefix);
    let mut list = Vec::new();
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
        match parse_pillar_epoch_history_entry(key, val) {
            Ok(entry) => list.push(entry),
            Err(e) => {
                iterator.release();
                return Err(e);
            }
        }
    }
    iterator.release();
    Ok(list)
}

// === PillarEpochTerms (BIG-ENDIAN u64 effective_epoch!) ===

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PillarEpochTerms {
    #[serde(rename = "name")]
    pub name: GoString,
    #[serde(rename = "effectiveEpoch")]
    pub effective_epoch: u64,
    #[serde(rename = "giveBlockRewardPercentage")]
    pub give_block_reward_percentage: u8,
    #[serde(rename = "giveDelegateRewardPercentage")]
    pub give_delegate_reward_percentage: u8,
}

impl PillarEpochTerms {
    pub fn save(&self, db: &dyn Db) -> Result<(), DefinitionError> {
        let data = ABI_PILLARS.pack_variable(
            PILLAR_EPOCH_TERMS_VARIABLE_NAME,
            &[
                self.give_block_reward_percentage.into(),
                self.give_delegate_reward_percentage.into(),
            ],
        )?;
        db.put(
            &get_pillar_epoch_terms_key(&self.name, self.effective_epoch),
            &data,
        )?;
        Ok(())
    }

    pub fn delete(&self, db: &dyn Db) -> Result<(), DefinitionError> {
        db.delete(&get_pillar_epoch_terms_key(
            &self.name,
            self.effective_epoch,
        ))?;
        Ok(())
    }
}

pub fn get_pillar_epoch_terms_prefix_key(name: impl AsRef<[u8]>) -> Vec<u8> {
    join_bytes(&[
        &PILLAR_EPOCH_TERMS_KEY_PREFIX,
        Hash::new(name.as_ref()).bytes(),
    ])
}

/// Entry key: `[0x06] || SHA3_256(name) || be_u64(effective_epoch)` (**Big-Endian** `u64`!).
pub fn get_pillar_epoch_terms_key(name: impl AsRef<[u8]>, effective_epoch: u64) -> Vec<u8> {
    let epoch_bytes = effective_epoch.to_be_bytes();
    join_bytes(&[&get_pillar_epoch_terms_prefix_key(name), &epoch_bytes])
}

fn parse_pillar_epoch_terms_entry(
    name: &[u8],
    key: &[u8],
    data: &[u8],
) -> Result<PillarEpochTerms, DefinitionError> {
    if key.len() != 1 + HASH_SIZE + 8 || key[0] != PILLAR_EPOCH_TERMS_KEY_PREFIX[0] {
        return Err(DefinitionError::InvalidKey(
            "invalid key! Not PillarEpochTerms key".to_owned(),
        ));
    }
    if data.is_empty() {
        return Err(VmError::DataNonExistent.into());
    }
    let mut vals = ABI_PILLARS
        .unpack_variable(PILLAR_EPOCH_TERMS_VARIABLE_NAME, data)?
        .into_iter();
    let give_block_reward_percentage = vals.next().unwrap().into_u8()?;
    let give_delegate_reward_percentage = vals.next().unwrap().into_u8()?;
    let mut epoch_arr = [0u8; 8];
    epoch_arr.copy_from_slice(&key[1 + HASH_SIZE..]);
    let effective_epoch = u64::from_be_bytes(epoch_arr);
    Ok(PillarEpochTerms {
        name: GoString(name.to_vec()),
        effective_epoch,
        give_block_reward_percentage,
        give_delegate_reward_percentage,
    })
}

pub fn get_pillar_epoch_terms_list(
    db: &dyn Db,
    name: impl AsRef<[u8]>,
) -> Result<Vec<PillarEpochTerms>, DefinitionError> {
    let name_bytes = name.as_ref();
    let prefix = get_pillar_epoch_terms_prefix_key(name_bytes);
    let mut iterator = db.new_iterator(&prefix);
    let mut list = Vec::new();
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
        match parse_pillar_epoch_terms_entry(name_bytes, key, val) {
            Ok(entry) => list.push(entry),
            Err(e) => {
                iterator.release();
                return Err(e);
            }
        }
    }
    iterator.release();
    Ok(list)
}
