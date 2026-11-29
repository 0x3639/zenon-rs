//! Liquidity embedded-contract ABI, method params, token tuples, and stake storage types.
//!
//! 1:1 port of Go `vm/embedded/definition/liquidity.go`.

use std::cmp::Ordering;
use std::sync::LazyLock;

use num_bigint::BigInt;
use serde::{Deserialize, Serialize};
use zenon_common::bytes::join_bytes;
use zenon_common::db::{Db, DbError};
use zenon_common::errors::deal_with_err;
use zenon_common::params::ProtocolParams;
use zenon_common::types::{Address, Hash, ZenonTokenStandard, ADDRESS_SIZE};

use crate::abi::{AbiContract, AbiValue, GoString};
use crate::constants::{VmError, INITIAL_BRIDGE_ADMINISTRATOR};

use super::error::DefinitionError;
use super::serde_helpers::bigint_string;

pub const JSON_LIQUIDITY: &str = r#"
	[
		{"type":"function","name":"Update", "inputs":[]},
		{"type":"function","name":"Donate", "inputs":[]},
		{"type":"function","name":"Fund", "inputs":[
			{"name":"znnReward","type":"uint256"},
			{"name":"qsrReward","type":"uint256"}
		]},
		{"type":"function","name":"BurnZnn", "inputs":[
			{"name":"burnAmount","type":"uint256"}
		]},
		{"type":"function","name":"SetTokenTuple", "inputs":[
			{"name":"tokenStandards","type":"string[]"},
			{"name":"znnPercentages","type":"uint32[]"},
			{"name":"qsrPercentages","type":"uint32[]"},
			{"name":"minAmounts","type":"uint256[]"}
		]},
		{"type":"variable","name":"liquidityInfo","inputs":[
			{"name":"administrator","type":"address"},
			{"name":"isHalted","type":"bool"},
			{"name":"znnReward","type":"uint256"},
			{"name":"qsrReward","type":"uint256"},
			{"name":"tokenTuples","type":"bytes[]"}
		]},
		{"type":"variable","name":"tokenTuple","inputs":[
			{"name":"tokenStandard","type":"string"},
			{"name":"znnPercentage","type":"uint32"},
			{"name":"qsrPercentage","type":"uint32"},
			{"name":"minAmount","type":"uint256"}
		]},
		{"type":"variable", "name":"liquidityStakeEntry", "inputs":[
			{"name":"amount", "type":"uint256"},
			{"name":"tokenStandard", "type":"tokenStandard"},
			{"name":"weightedAmount", "type":"uint256"},
			{"name":"startTime", "type":"int64"},
			{"name":"revokeTime", "type":"int64"},
			{"name":"expirationTime", "type":"int64"}
		]},
		{"type":"function","name":"NominateGuardians","inputs":[
			{"name":"guardians","type":"address[]"}
		]},
		{"type":"function","name":"ProposeAdministrator","inputs":[
			{"name":"address","type":"address"}
		]},
		{"type":"function","name":"Emergency","inputs":[]},

		{"type":"variable","name":"securityInfo","inputs":[
			{"name":"guardians","type":"address[]"},
			{"name":"guardiansVotes","type":"address[]"},
			{"name":"administratorDelay","type":"uint64"},
			{"name":"softDelay","type":"uint64"}
		]},
		{"type":"function","name":"SetIsHalted","inputs":[
			{"name":"isHalted","type":"bool"}
		]},
		{"type":"function","name":"LiquidityStake","inputs":[
			{"name":"durationInSec", "type":"int64"}
		]},
		{"type":"function","name":"CancelLiquidityStake","inputs":[
			{"name":"id","type":"hash"}
		]},
		{"type":"function","name":"UnlockLiquidityStakeEntries","inputs":[]},
		{"type":"function","name":"SetAdditionalReward","inputs":[
			{"name":"znnReward", "type":"uint256"},
			{"name":"qsrReward", "type":"uint256"}
		]},
		{"type":"function","name":"CollectReward","inputs":[]},
		{"type":"function","name":"ChangeAdministrator","inputs":[
			{"name":"administrator","type":"address"}
		]}
	]"#;

pub const FUND_METHOD_NAME: &str = "Fund";
pub const BURN_ZNN_METHOD_NAME: &str = "BurnZnn";
pub const SET_TOKEN_TUPLE_METHOD_NAME: &str = "SetTokenTuple";
pub const LIQUIDITY_STAKE_METHOD_NAME: &str = "LiquidityStake";
pub const CANCEL_LIQUIDITY_STAKE_METHOD_NAME: &str = "CancelLiquidityStake";
pub const UNLOCK_LIQUIDITY_STAKE_ENTRIES_METHOD_NAME: &str = "UnlockLiquidityStakeEntries";
pub const SET_ADDITIONAL_REWARD_METHOD_NAME: &str = "SetAdditionalReward";
pub const SET_IS_HALTED_METHOD_NAME: &str = "SetIsHalted";

pub const LIQUIDITY_INFO_VARIABLE_NAME: &str = "liquidityInfo";
pub const TOKEN_TUPLE_VARIABLE_NAME: &str = "tokenTuple";
pub const LIQUIDITY_STAKE_ENTRY_VARIABLE_NAME: &str = "liquidityStakeEntry";

/// Parsed ABI of the liquidity embedded contract (`definition.ABILiquidity`).
pub static ABI_LIQUIDITY: LazyLock<AbiContract> =
    LazyLock::new(|| AbiContract::from_json_panic(JSON_LIQUIDITY));

pub const LIQUIDITY_INFO_KEY_PREFIX: [u8; 1] = [1];
pub const LIQUIDITY_STAKE_ENTRY_KEY_PREFIX: [u8; 1] = [2];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LiquidityInfoVariable {
    pub administrator: Address,
    pub is_halted: bool,
    pub znn_reward: BigInt,
    pub qsr_reward: BigInt,
    pub token_tuples: Vec<Vec<u8>>,
}

impl LiquidityInfoVariable {
    pub fn save(&self, db: &dyn Db) -> Result<(), DefinitionError> {
        let data = ABI_LIQUIDITY.pack_variable(
            LIQUIDITY_INFO_VARIABLE_NAME,
            &[
                self.administrator.into(),
                self.is_halted.into(),
                AbiValue::from(&self.znn_reward),
                AbiValue::from(&self.qsr_reward),
                self.token_tuples.as_slice().into(),
            ],
        )?;
        db.put(&LIQUIDITY_INFO_KEY_PREFIX, &data)?;
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TokenTuple {
    #[serde(rename = "tokenStandard")]
    pub token_standard: GoString,
    #[serde(rename = "znnPercentage")]
    pub znn_percentage: u32,
    #[serde(rename = "qsrPercentage")]
    pub qsr_percentage: u32,
    #[serde(rename = "minAmount", with = "bigint_string")]
    pub min_amount: BigInt,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LiquidityInfo {
    #[serde(rename = "administrator")]
    pub administrator: Address,
    #[serde(rename = "isHalted")]
    pub is_halted: bool,
    #[serde(rename = "znnReward", with = "bigint_string")]
    pub znn_reward: BigInt,
    #[serde(rename = "qsrReward", with = "bigint_string")]
    pub qsr_reward: BigInt,
    #[serde(rename = "tokenTuples")]
    pub token_tuples: Vec<TokenTuple>,
}

fn parse_liquidity_info(
    data: &[u8],
    default_admin: Address,
) -> Result<LiquidityInfo, DefinitionError> {
    if data.is_empty() {
        return Ok(LiquidityInfo {
            administrator: default_admin,
            is_halted: false,
            znn_reward: BigInt::ZERO,
            qsr_reward: BigInt::ZERO,
            token_tuples: Vec::new(),
        });
    }
    let mut vals = ABI_LIQUIDITY
        .unpack_variable(LIQUIDITY_INFO_VARIABLE_NAME, data)?
        .into_iter();
    let administrator = vals.next().unwrap().into_address()?;
    let is_halted = vals.next().unwrap().into_bool()?;
    let znn_reward = vals.next().unwrap().into_big_int()?;
    let qsr_reward = vals.next().unwrap().into_big_int()?;
    let raw_tuples = vals.next().unwrap().into_vec_bytes()?;

    let mut token_tuples = Vec::new();
    for raw in raw_tuples {
        if let Ok(tvals) = ABI_LIQUIDITY.unpack_variable(TOKEN_TUPLE_VARIABLE_NAME, &raw) {
            let mut it = tvals.into_iter();
            if let (Ok(token_standard), Ok(znn_percentage), Ok(qsr_percentage), Ok(min_amount)) = (
                it.next().unwrap().into_go_string(),
                it.next().unwrap().into_u32(),
                it.next().unwrap().into_u32(),
                it.next().unwrap().into_big_int(),
            ) {
                token_tuples.push(TokenTuple {
                    token_standard,
                    znn_percentage,
                    qsr_percentage,
                    min_amount,
                });
            }
        }
    }

    Ok(LiquidityInfo {
        administrator,
        is_halted,
        znn_reward,
        qsr_reward,
        token_tuples,
    })
}

pub fn get_liquidity_info(db: &dyn Db) -> Result<LiquidityInfo, DefinitionError> {
    let data = db.get(&LIQUIDITY_INFO_KEY_PREFIX)?;
    parse_liquidity_info(&data, INITIAL_BRIDGE_ADMINISTRATOR)
}

pub fn get_liquidity_info_with_params(
    db: &dyn Db,
    params: &ProtocolParams,
) -> Result<LiquidityInfo, DefinitionError> {
    let data = db.get(&LIQUIDITY_INFO_KEY_PREFIX)?;
    parse_liquidity_info(&data, params.initial_bridge_administrator)
}

pub fn encode_liquidity_info(
    info: &LiquidityInfo,
) -> Result<LiquidityInfoVariable, DefinitionError> {
    let mut token_tuples = Vec::with_capacity(info.token_tuples.len());
    for token in &info.token_tuples {
        let encoded = ABI_LIQUIDITY.pack_variable(
            TOKEN_TUPLE_VARIABLE_NAME,
            &[
                AbiValue::from(&token.token_standard),
                token.znn_percentage.into(),
                token.qsr_percentage.into(),
                AbiValue::from(&token.min_amount),
            ],
        )?;
        token_tuples.push(encoded);
    }
    Ok(LiquidityInfoVariable {
        administrator: info.administrator,
        is_halted: info.is_halted,
        znn_reward: info.znn_reward.clone(),
        qsr_reward: info.qsr_reward.clone(),
        token_tuples,
    })
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FundParam {
    pub znn_reward: BigInt,
    pub qsr_reward: BigInt,
}

impl FundParam {
    pub fn unpack(input: &[u8]) -> Result<Self, DefinitionError> {
        let mut vals = ABI_LIQUIDITY
            .unpack_method(FUND_METHOD_NAME, input)?
            .into_iter();
        Ok(Self {
            znn_reward: vals.next().unwrap().into_big_int()?,
            qsr_reward: vals.next().unwrap().into_big_int()?,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BurnParam {
    pub burn_amount: BigInt,
}

impl BurnParam {
    pub fn unpack(input: &[u8]) -> Result<Self, DefinitionError> {
        let mut vals = ABI_LIQUIDITY
            .unpack_method(BURN_ZNN_METHOD_NAME, input)?
            .into_iter();
        Ok(Self {
            burn_amount: vals.next().unwrap().into_big_int()?,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TokenTuplesParam {
    pub token_standards: Vec<GoString>,
    pub znn_percentages: Vec<u32>,
    pub qsr_percentages: Vec<u32>,
    pub min_amounts: Vec<BigInt>,
}

impl TokenTuplesParam {
    pub fn unpack(input: &[u8]) -> Result<Self, DefinitionError> {
        let mut vals = ABI_LIQUIDITY
            .unpack_method(SET_TOKEN_TUPLE_METHOD_NAME, input)?
            .into_iter();
        Ok(Self {
            token_standards: vals.next().unwrap().into_vec_go_string()?,
            znn_percentages: vals.next().unwrap().into_vec_u32()?,
            qsr_percentages: vals.next().unwrap().into_vec_u32()?,
            min_amounts: vals.next().unwrap().into_vec_big_int()?,
        })
    }

    pub fn pack(&self) -> Result<Vec<u8>, DefinitionError> {
        Ok(ABI_LIQUIDITY.pack_method(
            SET_TOKEN_TUPLE_METHOD_NAME,
            &[
                self.token_standards.as_slice().into(),
                self.znn_percentages.as_slice().into(),
                self.qsr_percentages.as_slice().into(),
                self.min_amounts.as_slice().into(),
            ],
        )?)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SetAdditionalRewardParam {
    pub znn_reward: BigInt,
    pub qsr_reward: BigInt,
}

impl SetAdditionalRewardParam {
    pub fn unpack(input: &[u8]) -> Result<Self, DefinitionError> {
        let mut vals = ABI_LIQUIDITY
            .unpack_method(SET_ADDITIONAL_REWARD_METHOD_NAME, input)?
            .into_iter();
        Ok(Self {
            znn_reward: vals.next().unwrap().into_big_int()?,
            qsr_reward: vals.next().unwrap().into_big_int()?,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LiquidityStakeEntry {
    #[serde(rename = "amount", with = "bigint_string")]
    pub amount: BigInt,
    #[serde(rename = "tokenStandard")]
    pub token_standard: ZenonTokenStandard,
    #[serde(rename = "weightedAmount", with = "bigint_string")]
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

impl LiquidityStakeEntry {
    pub fn save(&self, db: &dyn Db) -> Result<(), DefinitionError> {
        let data = ABI_LIQUIDITY.pack_variable_panic(
            LIQUIDITY_STAKE_ENTRY_VARIABLE_NAME,
            &[
                AbiValue::from(&self.amount),
                self.token_standard.into(),
                AbiValue::from(&self.weighted_amount),
                self.start_time.into(),
                self.revoke_time.into(),
                self.expiration_time.into(),
            ],
        );
        db.put(
            &get_liquidity_stake_entry_key(self.id, self.stake_address),
            &data,
        )?;
        Ok(())
    }

    pub fn delete(&self, db: &dyn Db) -> Result<(), DefinitionError> {
        db.delete(&get_liquidity_stake_entry_key(self.id, self.stake_address))?;
        Ok(())
    }
}

pub fn get_liquidity_stake_entry_key(id: Hash, address: Address) -> Vec<u8> {
    join_bytes(&[
        &LIQUIDITY_STAKE_ENTRY_KEY_PREFIX,
        address.bytes(),
        id.bytes(),
    ])
}

fn unmarshal_liquidity_stake_entry_key(key: &[u8]) -> Result<(Hash, Address), DefinitionError> {
    if key.len() <= 1 + ADDRESS_SIZE || key[0] != LIQUIDITY_STAKE_ENTRY_KEY_PREFIX[0] {
        return Err(DefinitionError::InvalidKey(
            "invalid key! Not liquidity stake entry key".to_owned(),
        ));
    }
    let id = Hash::from_bytes(&key[1 + ADDRESS_SIZE..])?;
    let addr = Address::from_bytes(&key[1..1 + ADDRESS_SIZE])?;
    Ok((id, addr))
}

fn parse_liquidity_stake_entry(
    key: &[u8],
    data: &[u8],
) -> Result<LiquidityStakeEntry, DefinitionError> {
    if data.is_empty() {
        return Err(VmError::DataNonExistent.into());
    }
    let mut vals = ABI_LIQUIDITY
        .unpack_variable(LIQUIDITY_STAKE_ENTRY_VARIABLE_NAME, data)?
        .into_iter();
    let amount = vals.next().unwrap().into_big_int()?;
    let token_standard = vals.next().unwrap().into_token_standard()?;
    let weighted_amount = vals.next().unwrap().into_big_int()?;
    let start_time = vals.next().unwrap().into_i64()?;
    let revoke_time = vals.next().unwrap().into_i64()?;
    let expiration_time = vals.next().unwrap().into_i64()?;
    let (id, stake_address) = unmarshal_liquidity_stake_entry_key(key)?;
    Ok(LiquidityStakeEntry {
        amount,
        token_standard,
        weighted_amount,
        start_time,
        revoke_time,
        expiration_time,
        stake_address,
        id,
    })
}

pub fn get_liquidity_stake_entry(
    db: &dyn Db,
    id: Hash,
    address: Address,
) -> Result<LiquidityStakeEntry, DefinitionError> {
    let key = get_liquidity_stake_entry_key(id, address);
    let data = db.get(&key)?;
    parse_liquidity_stake_entry(&key, &data)
}

pub fn iterate_liquidity_stake_entries<F>(db: &dyn Db, mut f: F) -> Result<(), DefinitionError>
where
    F: FnMut(LiquidityStakeEntry) -> Result<(), DefinitionError>,
{
    let mut iterator = db.new_iterator(&LIQUIDITY_STAKE_ENTRY_KEY_PREFIX);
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
        match parse_liquidity_stake_entry(key, val) {
            Ok(entry) => {
                if let Err(e) = f(entry) {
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

/// Returns active (`revoke_time == 0`) liquidity stake entries of `address`, iterating only the
/// per-address sub-range, together with `(total_amount, total_weighted_amount)`.
pub fn get_liquidity_stake_list_by_address(
    db: &dyn Db,
    address: Address,
) -> Result<(Vec<LiquidityStakeEntry>, BigInt, BigInt), DefinitionError> {
    let mut total = BigInt::ZERO;
    let mut weighted = BigInt::ZERO;
    let mut list = Vec::new();

    let prefix = join_bytes(&[&LIQUIDITY_STAKE_ENTRY_KEY_PREFIX, address.bytes()]);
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
        match parse_liquidity_stake_entry(key, val) {
            Ok(entry) => {
                if entry.revoke_time == 0 {
                    total += &entry.amount;
                    weighted += &entry.weighted_amount;
                    list.push(entry);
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

pub fn get_all_liquidity_stake_entries(db: &dyn Db) -> Vec<LiquidityStakeEntry> {
    let mut iterator = db.new_iterator(&LIQUIDITY_STAKE_ENTRY_KEY_PREFIX);
    let mut list = Vec::new();
    loop {
        if !iterator.next() {
            if let Some(err) = iterator.error() {
                deal_with_err(Err::<(), _>(err));
            }
            break;
        }
        let key = iterator.key().unwrap_or(&[]);
        let val = iterator.value().unwrap_or(&[]);
        if let Ok(entry) = parse_liquidity_stake_entry(key, val) {
            list.push(entry);
        }
    }
    iterator.release();
    list
}

/// Ordering helper matching Go `LiquidityStakeByExpirationTime`: ascending `expiration_time`,
/// ties broken by ascending `id`.
pub fn cmp_liquidity_stake_by_expiration_time(
    a: &LiquidityStakeEntry,
    b: &LiquidityStakeEntry,
) -> Ordering {
    a.expiration_time
        .cmp(&b.expiration_time)
        .then_with(|| a.id.cmp(&b.id))
}

pub fn sort_liquidity_stake_by_expiration_time(entries: &mut [LiquidityStakeEntry]) {
    entries.sort_by(cmp_liquidity_stake_by_expiration_time);
}
