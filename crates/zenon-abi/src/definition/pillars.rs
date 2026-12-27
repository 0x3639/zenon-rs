//! Pillar embedded-contract ABI, registration params, delegation, epoch history, and epoch terms.
//!
//! 1:1 port of Go `vm/embedded/definition/pillars.go`.
//!
//! **CRITICAL ENDIANNESS DISTINCTION**:
//! - `PillarEpochHistory` key: `[0x05] || le_u64(epoch) || name.as_bytes()` (**LITTLE-ENDIAN** `u64`!)
//! - `PillarEpochTerms` key: `[0x06] || SHA3_256(name) || be_u64(effective_epoch)` (**BIG-ENDIAN** `u64`!)

use std::sync::LazyLock;

use serde::{Deserialize, Serialize};
use zenon_common::math::I512;
use zenon_common::storage::{KvRead, KvWrite};
use zenon_common::types::{Address, Hash, HASH_SIZE};

use crate::abi::{AbiContract, GoString};

use super::error::DefinitionError;
use super::macros::{
    collect_skip_nonexistent, collect_strict, decode_var_values, get_or_empty,
    iterate_skip_nonexistent, key_with_prefix, unmarshal_prefixed_addr, unmarshal_prefixed_hash,
};
use super::serde_helpers::{bigint_number, bigint_string};

pub const JSON_PILLARS: &str = r#"[
	{"type":"function","name":"Update","inputs":[]},
	{"type":"function","name":"Register","inputs":[{"name":"name","type":"string"},{"name":"producerAddress","type":"address"},{"name":"rewardAddress","type":"address"},{"name":"giveBlockRewardPercentage","type":"uint8"},{"name":"giveDelegateRewardPercentage","type":"uint8"}]},
	{"type":"function","name":"RegisterLegacy","inputs":[{"name":"name","type":"string"},{"name":"producerAddress","type":"address"},{"name":"rewardAddress","type":"address"},{"name":"giveBlockRewardPercentage","type":"uint8"},{"name":"giveDelegateRewardPercentage","type":"uint8"},{"name":"publicKey","type":"string"},{"name":"signature","type":"string"}]},
	{"type":"function","name":"UpdatePillar","inputs":[{"name":"name","type":"string"},{"name":"producerAddress","type":"address"},{"name":"rewardAddress","type":"address"},{"name":"giveBlockRewardPercentage","type":"uint8"},{"name":"giveDelegateRewardPercentage","type":"uint8"}]},
	{"type":"function","name":"DepositQsr","inputs":[]},
	{"type":"function","name":"WithdrawQsr","inputs":[]},
	{"type":"function","name":"Revoke","inputs":[{"name":"name","type":"string"}]},
	{"type":"function","name":"Delegate","inputs":[{"name":"name","type":"string"}]},
	{"type":"function","name":"Undelegate","inputs":[]},
	{"type":"function","name":"CollectReward","inputs":[]},
	{"type":"variable","name":"pillarInfo","inputs":[{"name":"name","type":"string"},{"name":"blockProducingAddress","type":"address"},{"name":"rewardWithdrawAddress","type":"address"},{"name":"stakeAddress","type":"address"},{"name":"amount","type":"uint256"},{"name":"registrationTime","type":"int64"},{"name":"revokeTime","type":"int64"},{"name":"giveBlockRewardPercentage","type":"uint8"},{"name":"giveDelegateRewardPercentage","type":"uint8"},{"name":"pillarType","type":"uint8"}]},
	{"type":"variable","name":"producingPillarName","inputs":[{"name":"name","type":"string"}]},
	{"type":"variable","name":"LegacyPillarEntry","inputs":[{"name":"pillarCount","type":"uint8"}]},
	{"type":"variable","name":"delegationInfo","inputs":[{"name":"name","type":"string"}]},
	{"type":"variable","name":"pillarEpochHistory","inputs":[{"name":"giveBlockRewardPercentage","type":"uint8"},{"name":"giveDelegateRewardPercentage","type":"uint8"},{"name":"producedBlockNum","type":"int32"},{"name":"expectedBlockNum","type":"int32"},{"name":"weight","type":"uint256"}]},
	{"type":"variable","name":"pillarEpochTerms","inputs":[{"name":"giveBlockRewardPercentage","type":"uint8"},{"name":"giveDelegateRewardPercentage","type":"uint8"}]}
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

pub static ABI_PILLARS: LazyLock<AbiContract> =
    LazyLock::new(|| AbiContract::from_json(JSON_PILLARS).expect("valid static embedded ABI JSON"));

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
    fn read_from(
        vals: &mut std::vec::IntoIter<crate::abi::AbiValue>,
    ) -> Result<Self, DefinitionError> {
        Ok(Self {
            name: abi_next!(vals),
            producer_address: abi_next!(vals),
            reward_address: abi_next!(vals),
            give_block_reward_percentage: abi_next!(vals),
            give_delegate_reward_percentage: abi_next!(vals),
        })
    }

    pub fn unpack(method: &str, input: &[u8]) -> Result<Self, DefinitionError> {
        Self::read_from(&mut ABI_PILLARS.unpack_method(method, input)?.into_iter())
    }

    pub fn pack(&self, method: &str) -> Result<Vec<u8>, DefinitionError> {
        Ok(ABI_PILLARS.pack_method(
            method,
            abi_vals![
                self.name,
                self.producer_address,
                self.reward_address,
                self.give_block_reward_percentage,
                self.give_delegate_reward_percentage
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
        Ok(Self {
            register: RegisterParam::read_from(&mut vals)?,
            public_key: abi_next!(vals),
            signature: abi_next!(vals),
        })
    }

    pub fn pack(&self) -> Result<Vec<u8>, DefinitionError> {
        Ok(ABI_PILLARS.pack_method(
            LEGACY_REGISTER_METHOD_NAME,
            abi_vals![
                self.register.name,
                self.register.producer_address,
                self.register.reward_address,
                self.register.give_block_reward_percentage,
                self.register.give_delegate_reward_percentage,
                self.public_key,
                self.signature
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
    pub amount: I512,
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

    pub fn save(&self, db: &mut dyn KvWrite) -> Result<(), DefinitionError> {
        let data = ABI_PILLARS.pack_variable(
            PILLAR_INFO_VARIABLE_NAME,
            abi_vals![
                self.name,
                self.block_producing_address,
                self.reward_withdraw_address,
                self.stake_address,
                self.amount,
                self.registration_time,
                self.revoke_time,
                self.give_block_reward_percentage,
                self.give_delegate_reward_percentage,
                self.pillar_type
            ],
        )?;
        db.put(&get_pillar_info_key(&self.name), &data)?;
        Ok(())
    }
}

pub fn get_pillar_info_key(name: impl AsRef<[u8]>) -> Vec<u8> {
    key_with_prefix(
        PILLAR_INFO_KEY_PREFIX[0],
        &[Hash::new(name.as_ref()).bytes()],
    )
}

pub fn parse_pillar_info(data: &[u8]) -> Result<PillarInfo, DefinitionError> {
    let mut vals = decode_var_values(&ABI_PILLARS, PILLAR_INFO_VARIABLE_NAME, data)?;
    Ok(PillarInfo {
        name: abi_next!(vals),
        block_producing_address: abi_next!(vals),
        reward_withdraw_address: abi_next!(vals),
        stake_address: abi_next!(vals),
        amount: abi_next!(vals),
        registration_time: abi_next!(vals),
        revoke_time: abi_next!(vals),
        give_block_reward_percentage: abi_next!(vals),
        give_delegate_reward_percentage: abi_next!(vals),
        pillar_type: abi_next!(vals),
    })
}

pub fn get_pillar_info(
    db: &dyn KvRead,
    name: impl AsRef<[u8]>,
) -> Result<PillarInfo, DefinitionError> {
    parse_pillar_info(&get_or_empty(db, &get_pillar_info_key(name))?)
}

pub fn get_pillars_list(
    db: &dyn KvRead,
    only_active: bool,
    pillar_type: u8,
) -> Result<Vec<PillarInfo>, DefinitionError> {
    let mut list = Vec::new();
    iterate_skip_nonexistent(
        db,
        &PILLAR_INFO_KEY_PREFIX,
        |_, val| parse_pillar_info(val),
        |pillar| {
            if (!only_active || pillar.revoke_time == 0)
                && (pillar_type == ANY_PILLAR_TYPE || pillar_type == pillar.pillar_type)
            {
                list.push(pillar);
            }
            Ok(())
        },
    )?;
    Ok(list)
}

// === ProducingPillar ===

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProducingPillar {
    pub producing: Address,
    pub name: GoString,
}

impl ProducingPillar {
    pub fn save(&self, db: &mut dyn KvWrite) -> Result<(), DefinitionError> {
        let data =
            ABI_PILLARS.pack_variable(PRODUCING_PILLAR_NAME_VARIABLE_NAME, abi_vals![self.name])?;
        db.put(&get_producing_pillar_key(self.producing), &data)?;
        Ok(())
    }
}

pub fn get_producing_pillar_key(producing: Address) -> Vec<u8> {
    key_with_prefix(PRODUCING_PILLAR_NAME_KEY_PREFIX[0], &[producing.bytes()])
}

pub fn get_producing_pillar_name(
    db: &dyn KvRead,
    address: Address,
) -> Result<ProducingPillar, DefinitionError> {
    let key = get_producing_pillar_key(address);
    let data = get_or_empty(db, &key)?;
    let mut vals = decode_var_values(&ABI_PILLARS, PRODUCING_PILLAR_NAME_VARIABLE_NAME, &data)?;
    let name = abi_next!(vals);
    let producing = unmarshal_prefixed_addr(
        &key,
        PRODUCING_PILLAR_NAME_KEY_PREFIX[0],
        "invalid key! Not producing pillar key",
    )?;
    Ok(ProducingPillar { producing, name })
}

// === DelegationInfo ===

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct DelegationInfo {
    pub backer: Address,
    pub name: GoString,
}

impl DelegationInfo {
    pub fn save(&self, db: &mut dyn KvWrite) -> Result<(), DefinitionError> {
        let data =
            ABI_PILLARS.pack_variable(DELEGATION_INFO_VARIABLE_NAME, abi_vals![self.name])?;
        db.put(&get_delegation_info_key(self.backer), &data)?;
        Ok(())
    }

    pub fn delete(&self, db: &mut dyn KvWrite) -> Result<(), DefinitionError> {
        db.delete(&get_delegation_info_key(self.backer))?;
        Ok(())
    }
}

pub fn get_delegation_info_key(addr: Address) -> Vec<u8> {
    key_with_prefix(DELEGATION_INFO_KEY_PREFIX[0], &[addr.bytes()])
}

pub fn parse_delegation_info(key: &[u8], data: &[u8]) -> Result<DelegationInfo, DefinitionError> {
    let mut vals = decode_var_values(&ABI_PILLARS, DELEGATION_INFO_VARIABLE_NAME, data)?;
    let name = abi_next!(vals);
    let backer = unmarshal_prefixed_addr(
        key,
        DELEGATION_INFO_KEY_PREFIX[0],
        "invalid key! Not delegation info key",
    )?;
    Ok(DelegationInfo { backer, name })
}

pub fn get_delegation_info(
    db: &dyn KvRead,
    address: Address,
) -> Result<DelegationInfo, DefinitionError> {
    let key = get_delegation_info_key(address);
    parse_delegation_info(&key, &get_or_empty(db, &key)?)
}

pub fn get_delegations_list(db: &dyn KvRead) -> Result<Vec<DelegationInfo>, DefinitionError> {
    collect_skip_nonexistent(db, &DELEGATION_INFO_KEY_PREFIX, parse_delegation_info)
}

// === LegacyPillarEntry ===

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LegacyPillarEntry {
    pub pillar_count: u8,
    pub key_id_hash: Hash,
}

impl LegacyPillarEntry {
    pub fn save(&self, db: &mut dyn KvWrite) -> Result<(), DefinitionError> {
        let data = ABI_PILLARS.pack_variable(
            LEGACY_PILLAR_ENTRY_VARIABLE_NAME,
            abi_vals![self.pillar_count],
        )?;
        db.put(&get_legacy_pillar_entry_key(self.key_id_hash), &data)?;
        Ok(())
    }

    pub fn delete(&self, db: &mut dyn KvWrite) -> Result<(), DefinitionError> {
        db.delete(&get_legacy_pillar_entry_key(self.key_id_hash))?;
        Ok(())
    }
}

pub fn get_legacy_pillar_entry_key(key_id_hash: Hash) -> Vec<u8> {
    key_with_prefix(LEGACY_PILLAR_ENTRY_KEY_PREFIX[0], &[key_id_hash.bytes()])
}

pub(super) fn parse_legacy_pillar_entry(
    key: &[u8],
    data: &[u8],
) -> Result<LegacyPillarEntry, DefinitionError> {
    let mut vals = decode_var_values(&ABI_PILLARS, LEGACY_PILLAR_ENTRY_VARIABLE_NAME, data)?;
    let pillar_count = abi_next!(vals);
    let key_id_hash = unmarshal_prefixed_hash(
        key,
        LEGACY_PILLAR_ENTRY_KEY_PREFIX[0],
        "invalid key! Not legacy pillar key",
    )?;
    Ok(LegacyPillarEntry {
        pillar_count,
        key_id_hash,
    })
}

pub fn get_legacy_pillar_entry(
    db: &dyn KvRead,
    key_id_hash: Hash,
) -> Result<LegacyPillarEntry, DefinitionError> {
    let key = get_legacy_pillar_entry_key(key_id_hash);
    parse_legacy_pillar_entry(&key, &get_or_empty(db, &key)?)
}

pub fn get_legacy_pillar_list(db: &dyn KvRead) -> Result<Vec<LegacyPillarEntry>, DefinitionError> {
    collect_skip_nonexistent(
        db,
        &LEGACY_PILLAR_ENTRY_KEY_PREFIX,
        parse_legacy_pillar_entry,
    )
}

// === PillarEpochHistory (LITTLE-ENDIAN u64 epoch!) ===

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PillarEpochHistory {
    pub name: GoString,
    pub epoch: u64,
    pub give_block_reward_percentage: u8,
    pub give_delegate_reward_percentage: u8,
    pub produced_block_num: i32,
    pub expected_block_num: i32,
    #[serde(with = "bigint_string")]
    pub weight: I512,
}

impl PillarEpochHistory {
    pub fn save(&self, db: &mut dyn KvWrite) -> Result<(), DefinitionError> {
        let data = ABI_PILLARS.pack_variable(
            PILLAR_EPOCH_HISTORY_VARIABLE_NAME,
            abi_vals![
                self.give_block_reward_percentage,
                self.give_delegate_reward_percentage,
                self.produced_block_num,
                self.expected_block_num,
                self.weight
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
    key_with_prefix(PILLAR_EPOCH_HISTORY_KEY_PREFIX[0], &[&epoch.to_le_bytes()])
}

/// Entry key: `[0x05] || le_u64(epoch) || name.as_bytes()` (CRITICAL: **Little-Endian**!).
pub fn get_pillar_epoch_history_entry_key(epoch: u64, name: impl AsRef<[u8]>) -> Vec<u8> {
    key_with_prefix(
        PILLAR_EPOCH_HISTORY_KEY_PREFIX[0],
        &[&epoch.to_le_bytes(), name.as_ref()],
    )
}

pub(super) fn parse_pillar_epoch_history_entry(
    key: &[u8],
    data: &[u8],
) -> Result<PillarEpochHistory, DefinitionError> {
    let mut vals = decode_var_values(&ABI_PILLARS, PILLAR_EPOCH_HISTORY_VARIABLE_NAME, data)?;
    let give_block_reward_percentage = abi_next!(vals);
    let give_delegate_reward_percentage = abi_next!(vals);
    let produced_block_num = abi_next!(vals);
    let expected_block_num = abi_next!(vals);
    let weight = abi_next!(vals);
    if key.len() < 9 || key[0] != PILLAR_EPOCH_HISTORY_KEY_PREFIX[0] {
        return Err(DefinitionError::InvalidKey(
            "invalid key! Not PillarEpochHistory key".to_owned(),
        ));
    }
    let epoch = u64::from_le_bytes(key[1..9].try_into().unwrap());
    Ok(PillarEpochHistory {
        name: GoString(key[9..].to_vec()),
        epoch,
        give_block_reward_percentage,
        give_delegate_reward_percentage,
        produced_block_num,
        expected_block_num,
        weight,
    })
}

/// The record of one pillar for one epoch, if there is one.
pub fn get_pillar_epoch_history(
    db: &dyn KvRead,
    epoch: u64,
    name: impl AsRef<[u8]>,
) -> Result<Option<PillarEpochHistory>, DefinitionError> {
    let key = get_pillar_epoch_history_entry_key(epoch, name);
    let data = get_or_empty(db, &key)?;
    if data.is_empty() {
        return Ok(None);
    }
    parse_pillar_epoch_history_entry(&key, &data).map(Some)
}

pub fn get_pillar_epoch_history_list(
    db: &dyn KvRead,
    epoch: u64,
) -> Result<Vec<PillarEpochHistory>, DefinitionError> {
    collect_strict(
        db,
        &get_pillar_epoch_history_prefix_key(epoch),
        parse_pillar_epoch_history_entry,
    )
}

// === PillarEpochTerms (BIG-ENDIAN u64 effective_epoch!) ===

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PillarEpochTerms {
    pub name: GoString,
    pub effective_epoch: u64,
    pub give_block_reward_percentage: u8,
    pub give_delegate_reward_percentage: u8,
}

impl PillarEpochTerms {
    pub fn save(&self, db: &mut dyn KvWrite) -> Result<(), DefinitionError> {
        let data = ABI_PILLARS.pack_variable(
            PILLAR_EPOCH_TERMS_VARIABLE_NAME,
            abi_vals![
                self.give_block_reward_percentage,
                self.give_delegate_reward_percentage
            ],
        )?;
        db.put(
            &get_pillar_epoch_terms_key(&self.name, self.effective_epoch),
            &data,
        )?;
        Ok(())
    }

    pub fn delete(&self, db: &mut dyn KvWrite) -> Result<(), DefinitionError> {
        db.delete(&get_pillar_epoch_terms_key(
            &self.name,
            self.effective_epoch,
        ))?;
        Ok(())
    }
}

pub fn get_pillar_epoch_terms_prefix_key(name: impl AsRef<[u8]>) -> Vec<u8> {
    key_with_prefix(
        PILLAR_EPOCH_TERMS_KEY_PREFIX[0],
        &[Hash::new(name.as_ref()).bytes()],
    )
}

/// Entry key: `[0x06] || SHA3_256(name) || be_u64(effective_epoch)` (**Big-Endian** `u64`!).
pub fn get_pillar_epoch_terms_key(name: impl AsRef<[u8]>, effective_epoch: u64) -> Vec<u8> {
    key_with_prefix(
        PILLAR_EPOCH_TERMS_KEY_PREFIX[0],
        &[
            Hash::new(name.as_ref()).bytes(),
            &effective_epoch.to_be_bytes(),
        ],
    )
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
    let mut vals = decode_var_values(&ABI_PILLARS, PILLAR_EPOCH_TERMS_VARIABLE_NAME, data)?;
    let give_block_reward_percentage = abi_next!(vals);
    let give_delegate_reward_percentage = abi_next!(vals);
    let effective_epoch = u64::from_be_bytes(key[1 + HASH_SIZE..].try_into().unwrap());
    Ok(PillarEpochTerms {
        name: GoString(name.to_vec()),
        effective_epoch,
        give_block_reward_percentage,
        give_delegate_reward_percentage,
    })
}

pub fn get_pillar_epoch_terms_list(
    db: &dyn KvRead,
    name: impl AsRef<[u8]>,
) -> Result<Vec<PillarEpochTerms>, DefinitionError> {
    let name_bytes = name.as_ref();
    collect_strict(
        db,
        &get_pillar_epoch_terms_prefix_key(name_bytes),
        |k, v| parse_pillar_epoch_terms_entry(name_bytes, k, v),
    )
}
