//! Liquidity embedded-contract ABI, method params, token tuples, and stake storage types.
//!
//! 1:1 port of Go `vm/embedded/definition/liquidity.go`.

use std::cmp::Ordering;
use std::sync::LazyLock;

use serde::{Deserialize, Serialize};
use zenon_common::math::I512;
use zenon_common::params::ProtocolParams;
use zenon_common::storage::{KvRead, KvWrite};
use zenon_common::types::{Address, Hash, ZenonTokenStandard, ADDRESS_SIZE, HASH_SIZE};

use crate::abi::{AbiContract, GoString};
use crate::constants::INITIAL_BRIDGE_ADMINISTRATOR;

use super::error::DefinitionError;
use super::macros::{
    decode_var_values, get_or_empty, iterate_skip_nonexistent, key_with_prefix, scan_prefix,
    unmarshal_prefixed_addr_hash,
};
use super::serde_helpers::bigint_string;

pub const JSON_LIQUIDITY: &str = r#"[
	{"type":"function","name":"Update","inputs":[]},
	{"type":"function","name":"Donate","inputs":[]},
	{"type":"function","name":"Fund","inputs":[{"name":"znnReward","type":"uint256"},{"name":"qsrReward","type":"uint256"}]},
	{"type":"function","name":"BurnZnn","inputs":[{"name":"burnAmount","type":"uint256"}]},
	{"type":"function","name":"SetTokenTuple","inputs":[{"name":"tokenStandards","type":"string[]"},{"name":"znnPercentages","type":"uint32[]"},{"name":"qsrPercentages","type":"uint32[]"},{"name":"minAmounts","type":"uint256[]"}]},
	{"type":"variable","name":"liquidityInfo","inputs":[{"name":"administrator","type":"address"},{"name":"isHalted","type":"bool"},{"name":"znnReward","type":"uint256"},{"name":"qsrReward","type":"uint256"},{"name":"tokenTuples","type":"bytes[]"}]},
	{"type":"variable","name":"tokenTuple","inputs":[{"name":"tokenStandard","type":"string"},{"name":"znnPercentage","type":"uint32"},{"name":"qsrPercentage","type":"uint32"},{"name":"minAmount","type":"uint256"}]},
	{"type":"variable","name":"liquidityStakeEntry","inputs":[{"name":"amount","type":"uint256"},{"name":"tokenStandard","type":"tokenStandard"},{"name":"weightedAmount","type":"uint256"},{"name":"startTime","type":"int64"},{"name":"revokeTime","type":"int64"},{"name":"expirationTime","type":"int64"}]},
	{"type":"function","name":"NominateGuardians","inputs":[{"name":"guardiansAddress","type":"address[]"}]},
	{"type":"function","name":"ProposeAdministrator","inputs":[{"name":"address","type":"address"}]},
	{"type":"function","name":"Emergency","inputs":[]},
	{"type":"variable","name":"securityInfo","inputs":[{"name":"guardians","type":"address[]"},{"name":"guardiansVotes","type":"address[]"},{"name":"administratorDelay","type":"uint64"},{"name":"softDelay","type":"uint64"}]},
	{"type":"function","name":"SetIsHalted","inputs":[{"name":"isHalted","type":"bool"}]},
	{"type":"function","name":"LiquidityStake","inputs":[{"name":"durationInSec","type":"int64"}]},
	{"type":"function","name":"CancelLiquidityStake","inputs":[{"name":"id","type":"hash"}]},
	{"type":"function","name":"UnlockLiquidityStakeEntries","inputs":[]},
	{"type":"function","name":"SetAdditionalReward","inputs":[{"name":"znnReward","type":"uint256"},{"name":"qsrReward","type":"uint256"}]},
	{"type":"function","name":"CollectReward","inputs":[]},
	{"type":"function","name":"ChangeAdministrator","inputs":[{"name":"administrator","type":"address"}]}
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

pub static ABI_LIQUIDITY: LazyLock<AbiContract> = LazyLock::new(|| {
    AbiContract::from_json(JSON_LIQUIDITY).expect("valid static embedded ABI JSON")
});

pub const LIQUIDITY_INFO_KEY_PREFIX: [u8; 1] = [1];
pub const LIQUIDITY_STAKE_ENTRY_KEY_PREFIX: [u8; 1] = [2];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LiquidityInfoVariable {
    pub administrator: Address,
    pub is_halted: bool,
    pub znn_reward: I512,
    pub qsr_reward: I512,
    pub token_tuples: Vec<Vec<u8>>,
}

impl LiquidityInfoVariable {
    pub fn save(&self, db: &mut dyn KvWrite) -> Result<(), DefinitionError> {
        let data = ABI_LIQUIDITY.pack_variable(
            LIQUIDITY_INFO_VARIABLE_NAME,
            abi_vals![
                self.administrator,
                self.is_halted,
                self.znn_reward,
                self.qsr_reward,
                self.token_tuples
            ],
        )?;
        db.put(&LIQUIDITY_INFO_KEY_PREFIX, &data)?;
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TokenTuple {
    pub token_standard: GoString,
    pub znn_percentage: u32,
    pub qsr_percentage: u32,
    #[serde(with = "bigint_string")]
    pub min_amount: I512,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LiquidityInfo {
    pub administrator: Address,
    pub is_halted: bool,
    #[serde(with = "bigint_string")]
    pub znn_reward: I512,
    #[serde(with = "bigint_string")]
    pub qsr_reward: I512,
    pub token_tuples: Vec<TokenTuple>,
}

fn parse_token_tuple(raw: &[u8]) -> Result<TokenTuple, DefinitionError> {
    let mut it = ABI_LIQUIDITY
        .unpack_variable(TOKEN_TUPLE_VARIABLE_NAME, raw)?
        .into_iter();
    Ok(TokenTuple {
        token_standard: abi_next!(it),
        znn_percentage: abi_next!(it),
        qsr_percentage: abi_next!(it),
        min_amount: abi_next!(it),
    })
}

fn parse_liquidity_info(
    data: &[u8],
    default_admin: Address,
) -> Result<LiquidityInfo, DefinitionError> {
    if data.is_empty() {
        return Ok(LiquidityInfo {
            administrator: default_admin,
            is_halted: false,
            znn_reward: I512::ZERO,
            qsr_reward: I512::ZERO,
            token_tuples: Vec::new(),
        });
    }
    let mut vals = decode_var_values(&ABI_LIQUIDITY, LIQUIDITY_INFO_VARIABLE_NAME, data)?;
    let administrator = abi_next!(vals);
    let is_halted = abi_next!(vals);
    let znn_reward = abi_next!(vals);
    let qsr_reward = abi_next!(vals);
    let raw_tuples: Vec<Vec<u8>> = abi_next!(vals);
    let token_tuples = raw_tuples
        .iter()
        .map(|raw| parse_token_tuple(raw))
        .collect::<Result<_, _>>()?;
    Ok(LiquidityInfo {
        administrator,
        is_halted,
        znn_reward,
        qsr_reward,
        token_tuples,
    })
}

pub fn get_liquidity_info(db: &dyn KvRead) -> Result<LiquidityInfo, DefinitionError> {
    parse_liquidity_info(
        &get_or_empty(db, &LIQUIDITY_INFO_KEY_PREFIX)?,
        INITIAL_BRIDGE_ADMINISTRATOR,
    )
}

pub fn get_liquidity_info_with_params(
    db: &dyn KvRead,
    params: &ProtocolParams,
) -> Result<LiquidityInfo, DefinitionError> {
    parse_liquidity_info(
        &get_or_empty(db, &LIQUIDITY_INFO_KEY_PREFIX)?,
        params.initial_bridge_administrator,
    )
}

pub fn encode_liquidity_info(
    info: &LiquidityInfo,
) -> Result<LiquidityInfoVariable, DefinitionError> {
    let mut token_tuples = Vec::with_capacity(info.token_tuples.len());
    for t in &info.token_tuples {
        token_tuples.push(ABI_LIQUIDITY.pack_variable(
            TOKEN_TUPLE_VARIABLE_NAME,
            abi_vals![
                t.token_standard,
                t.znn_percentage,
                t.qsr_percentage,
                t.min_amount
            ],
        )?);
    }
    Ok(LiquidityInfoVariable {
        administrator: info.administrator,
        is_halted: info.is_halted,
        znn_reward: info.znn_reward,
        qsr_reward: info.qsr_reward,
        token_tuples,
    })
}

abi_unpack_params! {
    ABI_LIQUIDITY, FUND_METHOD_NAME,
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct FundParam {
        pub znn_reward: I512,
        pub qsr_reward: I512,
    }
}

abi_unpack_params! {
    ABI_LIQUIDITY, BURN_ZNN_METHOD_NAME,
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct BurnParam {
        pub burn_amount: I512,
    }
}

abi_params! {
    ABI_LIQUIDITY, SET_TOKEN_TUPLE_METHOD_NAME,
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct TokenTuplesParam {
        pub token_standards: Vec<GoString>,
        pub znn_percentages: Vec<u32>,
        pub qsr_percentages: Vec<u32>,
        pub min_amounts: Vec<I512>,
    }
}

abi_unpack_params! {
    ABI_LIQUIDITY, SET_ADDITIONAL_REWARD_METHOD_NAME,
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct SetAdditionalRewardParam {
        pub znn_reward: I512,
        pub qsr_reward: I512,
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LiquidityStakeEntry {
    #[serde(with = "bigint_string")]
    pub amount: I512,
    pub token_standard: ZenonTokenStandard,
    #[serde(with = "bigint_string")]
    pub weighted_amount: I512,
    pub start_time: i64,
    pub revoke_time: i64,
    pub expiration_time: i64,
    pub stake_address: Address,
    pub id: Hash,
}

impl LiquidityStakeEntry {
    pub fn save(&self, db: &mut dyn KvWrite) -> Result<(), DefinitionError> {
        let data = ABI_LIQUIDITY.pack_variable_panic(
            LIQUIDITY_STAKE_ENTRY_VARIABLE_NAME,
            abi_vals![
                self.amount,
                self.token_standard,
                self.weighted_amount,
                self.start_time,
                self.revoke_time,
                self.expiration_time
            ],
        );
        db.put(
            &get_liquidity_stake_entry_key(self.id, self.stake_address),
            &data,
        )?;
        Ok(())
    }

    pub fn delete(&self, db: &mut dyn KvWrite) -> Result<(), DefinitionError> {
        db.delete(&get_liquidity_stake_entry_key(self.id, self.stake_address))?;
        Ok(())
    }
}

pub fn get_liquidity_stake_entry_key(id: Hash, address: Address) -> Vec<u8> {
    key_with_prefix(
        LIQUIDITY_STAKE_ENTRY_KEY_PREFIX[0],
        &[address.bytes(), id.bytes()],
    )
}

fn parse_liquidity_stake_entry(
    key: &[u8],
    data: &[u8],
) -> Result<LiquidityStakeEntry, DefinitionError> {
    let mut vals = decode_var_values(&ABI_LIQUIDITY, LIQUIDITY_STAKE_ENTRY_VARIABLE_NAME, data)?;
    let amount = abi_next!(vals);
    let token_standard = abi_next!(vals);
    let weighted_amount = abi_next!(vals);
    let start_time = abi_next!(vals);
    let revoke_time = abi_next!(vals);
    let expiration_time = abi_next!(vals);
    let (id, stake_address) = unmarshal_prefixed_addr_hash(
        key,
        LIQUIDITY_STAKE_ENTRY_KEY_PREFIX[0],
        "invalid key! Not liquidity stake entry key",
    )?;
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
    db: &dyn KvRead,
    id: Hash,
    address: Address,
) -> Result<LiquidityStakeEntry, DefinitionError> {
    let key = get_liquidity_stake_entry_key(id, address);
    parse_liquidity_stake_entry(&key, &get_or_empty(db, &key)?)
}

pub fn iterate_liquidity_stake_entries<F>(db: &dyn KvRead, f: F) -> Result<(), DefinitionError>
where
    F: FnMut(LiquidityStakeEntry) -> Result<(), DefinitionError>,
{
    iterate_skip_nonexistent(
        db,
        &LIQUIDITY_STAKE_ENTRY_KEY_PREFIX,
        parse_liquidity_stake_entry,
        f,
    )
}

/// Returns active (`revoke_time == 0`) liquidity stake entries of `address`, iterating only the
/// per-address sub-range, together with `(total_amount, total_weighted_amount)`.
pub fn get_liquidity_stake_list_by_address(
    db: &dyn KvRead,
    address: Address,
) -> Result<(Vec<LiquidityStakeEntry>, I512, I512), DefinitionError> {
    let mut total = I512::ZERO;
    let mut weighted = I512::ZERO;
    let mut list = Vec::new();
    let prefix = key_with_prefix(LIQUIDITY_STAKE_ENTRY_KEY_PREFIX[0], &[address.bytes()]);
    iterate_skip_nonexistent(db, &prefix, parse_liquidity_stake_entry, |entry| {
        if entry.revoke_time == 0 {
            total = total
                .checked_add(entry.amount)
                .ok_or_else(|| DefinitionError::Other("liquidity total overflow".to_owned()))?;
            weighted = weighted
                .checked_add(entry.weighted_amount)
                .ok_or_else(|| DefinitionError::Other("liquidity weighted overflow".to_owned()))?;
            list.push(entry);
        }
        Ok(())
    })?;
    Ok((list, total, weighted))
}

pub fn get_all_liquidity_stake_entries(
    db: &dyn KvRead,
) -> Result<Vec<LiquidityStakeEntry>, DefinitionError> {
    let mut list = Vec::new();
    scan_prefix(db, &LIQUIDITY_STAKE_ENTRY_KEY_PREFIX, |key, val| {
        // As go-zenon-v1: a key of another length is no entry.
        if key.len() == 1 + ADDRESS_SIZE + HASH_SIZE {
            list.push(parse_liquidity_stake_entry(key, val)?);
        }
        Ok(())
    })?;
    Ok(list)
}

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
