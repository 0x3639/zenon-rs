//! Shared embedded-contract ABI (`ABI_COMMON`), reward bookkeeping, QSR deposits,
//! update markers, pillar voting, time challenges, and security info.
//!
//! 1:1 port of Go `vm/embedded/definition/common.go`.
//!
//! **CRITICAL ENDIANNESS**: `RewardDepositHistory` encodes its epoch suffix as **little-endian `u64`**
//! (`[132] || address[20] || le_u64(epoch)`).

use std::collections::HashSet;
use std::sync::LazyLock;

use num_bigint::BigInt;
use serde::{Deserialize, Serialize};
use zenon_common::bytes::join_bytes;
use zenon_common::crypto;
use zenon_common::db::Db;
use zenon_common::errors::deal_with_err;
use zenon_common::params::ProtocolParams;
use zenon_common::types::{Address, Hash, ADDRESS_SIZE, HASH_SIZE};

use crate::abi::{AbiContract, AbiValue, GoString};
use crate::constants::{VmError, MIN_ADMINISTRATOR_DELAY, MIN_SOFT_DELAY};

use super::error::DefinitionError;
use super::serde_helpers::{bigint_number, bigint_string};

pub const VOTE_YES: u8 = 0;
pub const VOTE_NO: u8 = 1;
pub const VOTE_ABSTAIN: u8 = 2;
pub const VOTE_NOT_VALID: u8 = 3;

pub const JSON_COMMON: &str = r#"
	[	
		{"type":"variable","name":"lastUpdate","inputs":[{"name":"height","type":"uint64"}]},
		{"type":"variable","name":"lastEpochUpdate","inputs":[{"name":"lastEpoch", "type": "int64"}]},
		{"type":"variable","name":"rewardDeposit","inputs":[
			{"name":"znn","type":"uint256"},
			{"name":"qsr","type":"uint256"}
		]},
		{"type":"variable","name":"rewardDepositHistory","inputs":[
			{"name":"znn","type":"uint256"},
			{"name":"qsr","type":"uint256"}
		]},
		{"type":"variable","name":"qsrDeposit","inputs":[
			{"name":"qsr","type":"uint256"}
		]},
		{"type":"variable","name":"pillarVote","inputs":[
			{"name":"id","type":"hash"},
			{"name":"name","type":"string"},
			{"name":"vote","type":"uint8"}
		]},
		{"type":"variable","name":"votableHash","inputs":[
			{"name":"exists","type":"bool"}
		]},


		{"type":"function","name":"Update", "inputs":[]},
		{"type":"function","name":"CollectReward","inputs":[]},
		{"type":"function","name":"DepositQsr", "inputs":[]},
		{"type":"function","name":"WithdrawQsr", "inputs":[]},
		{"type":"function","name":"Donate", "inputs":[]},

		{"type":"function","name":"VoteByName","inputs":[
			{"name":"id","type":"hash"},
			{"name":"name","type":"string"},
			{"name":"vote","type":"uint8"}
		]},
		{"type":"function","name":"VoteByProdAddress","inputs":[
			{"name":"id","type":"hash"},
			{"name":"vote","type":"uint8"}
		]},
		{"type":"variable","name":"timeChallengeInfo","inputs":[
			{"name":"methodName","type":"string"},
			{"name":"paramsHash","type":"hash"},
			{"name":"challengeStartHeight","type":"uint64"}
		]},
		{"type":"variable","name":"securityInfo","inputs":[
			{"name":"guardians","type":"address[]"},
			{"name":"guardiansVotes","type":"address[]"},
			{"name":"administratorDelay","type":"uint64"},
			{"name":"softDelay","type":"uint64"}
		]}
	]"#;

pub const REWARD_DEPOSIT_VARIABLE_NAME: &str = "rewardDeposit";
pub const REWARD_DEPOSIT_HISTORY_VARIABLE_NAME: &str = "rewardDepositHistory";
pub const LAST_UPDATE_VARIABLE_NAME: &str = "lastUpdate";
pub const QSR_DEPOSIT_VARIABLE_NAME: &str = "qsrDeposit";
pub const LAST_EPOCH_UPDATE_VARIABLE_NAME: &str = "lastEpochUpdate";
pub const PILLAR_VOTE_VARIABLE_NAME: &str = "pillarVote";
pub const VOTABLE_HASH_VARIABLE_NAME: &str = "votableHash";
pub const TIME_CHALLENGE_INFO_VARIABLE_NAME: &str = "timeChallengeInfo";
pub const SECURITY_INFO_VARIABLE_NAME: &str = "securityInfo";

pub const UPDATE_METHOD_NAME: &str = "Update";
pub const COLLECT_REWARD_METHOD_NAME: &str = "CollectReward";
pub const DEPOSIT_QSR_METHOD_NAME: &str = "DepositQsr";
pub const WITHDRAW_QSR_METHOD_NAME: &str = "WithdrawQsr";
pub const DONATE_METHOD_NAME: &str = "Donate";
pub const VOTE_BY_NAME_METHOD_NAME: &str = "VoteByName";
pub const VOTE_BY_PROD_ADDRESS_METHOD_NAME: &str = "VoteByProdAddress";
pub const CHANGE_ADMINISTRATOR_METHOD_NAME: &str = "ChangeAdministrator";
pub const EMERGENCY_METHOD_NAME: &str = "Emergency";
pub const NOMINATE_GUARDIANS_METHOD_NAME: &str = "NominateGuardians";
pub const PROPOSE_ADMINISTRATOR_METHOD_NAME: &str = "ProposeAdministrator";
pub const SET_VARIABLES_METHOD_NAME: &str = "SetVariables";

/// Parsed shared ABI (`definition.ABICommon`).
pub static ABI_COMMON: LazyLock<AbiContract> =
    LazyLock::new(|| AbiContract::from_json_panic(JSON_COMMON));

pub const REWARD_DEPOSIT_KEY_PREFIX: [u8; 1] = [128];
pub const LAST_UPDATE_KEY: [u8; 1] = [129];
pub const QSR_DEPOSIT_KEY_PREFIX: [u8; 1] = [130];
pub const LAST_EPOCH_UPDATE_KEY: [u8; 1] = [131];
pub const REWARD_DEPOSIT_HISTORY_KEY_PREFIX: [u8; 1] = [132];
pub const PILLAR_VOTE_KEY_PREFIX: [u8; 1] = [133];
pub const VOTABLE_HASH_KEY_PREFIX: [u8; 1] = [134];
pub const TIME_CHALLENGE_KEY_PREFIX: [u8; 1] = [135];
pub const SECURITY_INFO_KEY_PREFIX: [u8; 1] = [136];

// === RewardDeposit ===

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RewardDeposit {
    #[serde(rename = "address")]
    pub address: Address,
    #[serde(rename = "znnAmount", with = "bigint_string")]
    pub znn: BigInt,
    #[serde(rename = "qsrAmount", with = "bigint_string")]
    pub qsr: BigInt,
}

impl RewardDeposit {
    pub fn new(address: Address) -> Self {
        Self {
            address,
            znn: BigInt::ZERO,
            qsr: BigInt::ZERO,
        }
    }

    pub fn save(&self, db: &dyn Db) -> Result<(), DefinitionError> {
        let data = ABI_COMMON.pack_variable_panic(
            REWARD_DEPOSIT_VARIABLE_NAME,
            &[AbiValue::from(&self.znn), AbiValue::from(&self.qsr)],
        );
        db.put(&get_reward_deposit_key(&self.address), &data)?;
        Ok(())
    }

    pub fn delete(&self, db: &dyn Db) -> Result<(), DefinitionError> {
        db.delete(&get_reward_deposit_key(&self.address))?;
        Ok(())
    }
}

pub fn get_reward_deposit_key(address: &Address) -> Vec<u8> {
    join_bytes(&[&REWARD_DEPOSIT_KEY_PREFIX, address.bytes()])
}

fn is_reward_deposit_key(key: &[u8]) -> bool {
    key.first() == Some(&REWARD_DEPOSIT_KEY_PREFIX[0])
}

fn unmarshal_reward_deposit_key(key: &[u8]) -> Result<Address, DefinitionError> {
    if !is_reward_deposit_key(key) {
        return Err(DefinitionError::InvalidKey(
            "invalid key! Not reward deposit key".to_owned(),
        ));
    }
    Ok(Address::from_bytes(&key[1..])?)
}

fn parse_reward_deposit(key: &[u8], data: &[u8]) -> Result<RewardDeposit, DefinitionError> {
    if data.is_empty() {
        return Err(VmError::DataNonExistent.into());
    }
    let mut vals = ABI_COMMON
        .unpack_variable(REWARD_DEPOSIT_VARIABLE_NAME, data)?
        .into_iter();
    let znn = vals.next().unwrap().into_big_int()?;
    let qsr = vals.next().unwrap().into_big_int()?;
    let address = unmarshal_reward_deposit_key(key)?;
    Ok(RewardDeposit { address, znn, qsr })
}

/// Returns uncollected ZNN & QSR rewards for `address` (zero-valued deposit when absent).
pub fn get_reward_deposit(
    db: &dyn Db,
    address: &Address,
) -> Result<RewardDeposit, DefinitionError> {
    let key = get_reward_deposit_key(address);
    let data = db.get(&key)?;
    match parse_reward_deposit(&key, &data) {
        Err(DefinitionError::Vm(VmError::DataNonExistent)) => Ok(RewardDeposit::new(*address)),
        other => other,
    }
}

// === LastUpdateVariable ===

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct LastUpdateVariable {
    pub height: u64,
}

impl LastUpdateVariable {
    pub fn save(&self, db: &dyn Db) -> Result<(), DefinitionError> {
        let data = ABI_COMMON.pack_variable(LAST_UPDATE_VARIABLE_NAME, &[self.height.into()])?;
        db.put(&LAST_UPDATE_KEY, &data)?;
        Ok(())
    }
}

fn parse_last_update(data: &[u8]) -> Result<LastUpdateVariable, DefinitionError> {
    if data.is_empty() {
        return Err(VmError::DataNonExistent.into());
    }
    let mut vals = ABI_COMMON
        .unpack_variable(LAST_UPDATE_VARIABLE_NAME, data)?
        .into_iter();
    let height = vals.next().unwrap().into_u64()?;
    Ok(LastUpdateVariable { height })
}

/// Returns the contract's last-update marker (height `0` before first update).
pub fn get_last_update(db: &dyn Db) -> Result<LastUpdateVariable, DefinitionError> {
    let data = db.get(&LAST_UPDATE_KEY)?;
    match parse_last_update(&data) {
        Err(DefinitionError::Vm(VmError::DataNonExistent)) => Ok(LastUpdateVariable { height: 0 }),
        other => other,
    }
}

// === QsrDeposit ===

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct QsrDeposit {
    pub address: Address,
    #[serde(with = "bigint_number")]
    pub qsr: BigInt,
}

impl QsrDeposit {
    pub fn new(address: Address) -> Self {
        Self {
            address,
            qsr: BigInt::ZERO,
        }
    }

    pub fn save(&self, db: &dyn Db) -> Result<(), DefinitionError> {
        let data =
            ABI_COMMON.pack_variable(QSR_DEPOSIT_VARIABLE_NAME, &[AbiValue::from(&self.qsr)])?;
        db.put(&get_qsr_deposit_key(&self.address), &data)?;
        Ok(())
    }

    pub fn delete(&self, db: &dyn Db) -> Result<(), DefinitionError> {
        db.delete(&get_qsr_deposit_key(&self.address))?;
        Ok(())
    }
}

pub fn get_qsr_deposit_key(address: &Address) -> Vec<u8> {
    join_bytes(&[&QSR_DEPOSIT_KEY_PREFIX, address.bytes()])
}

fn is_qsr_deposit_key(key: &[u8]) -> bool {
    key.first() == Some(&QSR_DEPOSIT_KEY_PREFIX[0])
}

fn unmarshal_qsr_deposit_key(key: &[u8]) -> Result<Address, DefinitionError> {
    if !is_qsr_deposit_key(key) {
        return Err(DefinitionError::InvalidKey(
            "invalid key! Not qsr deposit key".to_owned(),
        ));
    }
    Ok(Address::from_bytes(&key[1..])?)
}

fn parse_qsr_deposit(key: &[u8], data: &[u8]) -> Result<QsrDeposit, DefinitionError> {
    if data.is_empty() {
        return Err(VmError::DataNonExistent.into());
    }
    let mut vals = ABI_COMMON
        .unpack_variable(QSR_DEPOSIT_VARIABLE_NAME, data)?
        .into_iter();
    let qsr = vals.next().unwrap().into_big_int()?;
    let address = unmarshal_qsr_deposit_key(key)?;
    Ok(QsrDeposit { address, qsr })
}

/// Returns deposited QSR for sentinel/pillar (zero-valued deposit when absent).
pub fn get_qsr_deposit(db: &dyn Db, address: &Address) -> Result<QsrDeposit, DefinitionError> {
    let key = get_qsr_deposit_key(address);
    let data = db.get(&key)?;
    match parse_qsr_deposit(&key, &data) {
        Err(DefinitionError::Vm(VmError::DataNonExistent)) => Ok(QsrDeposit::new(*address)),
        other => other,
    }
}

// === LastEpochUpdate ===

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct LastEpochUpdate {
    pub last_epoch: i64,
}

impl LastEpochUpdate {
    pub fn save(&self, db: &dyn Db) -> Result<(), DefinitionError> {
        let data =
            ABI_COMMON.pack_variable(LAST_EPOCH_UPDATE_VARIABLE_NAME, &[self.last_epoch.into()])?;
        db.put(&LAST_EPOCH_UPDATE_KEY, &data)?;
        Ok(())
    }
}

/// Returns the contract's epoch-update marker (`last_epoch == -1` before any epoch is processed).
pub fn get_last_epoch_update(db: &dyn Db) -> Result<LastEpochUpdate, DefinitionError> {
    let latest_data = db.get(&LAST_EPOCH_UPDATE_KEY)?;
    if latest_data.is_empty() {
        return Ok(LastEpochUpdate { last_epoch: -1 });
    }
    let mut vals = ABI_COMMON
        .unpack_variable(LAST_EPOCH_UPDATE_VARIABLE_NAME, &latest_data)?
        .into_iter();
    let last_epoch = vals.next().unwrap().into_i64()?;
    Ok(LastEpochUpdate { last_epoch })
}

// === RewardDepositHistory (LITTLE-ENDIAN u64 epoch suffix!) ===

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RewardDepositHistory {
    #[serde(rename = "Epoch")]
    pub epoch: u64,
    #[serde(rename = "address")]
    pub address: Address,
    #[serde(rename = "znnAmount", with = "bigint_number")]
    pub znn: BigInt,
    #[serde(rename = "qsrAmount", with = "bigint_number")]
    pub qsr: BigInt,
}

impl RewardDepositHistory {
    pub fn save(&self, db: &dyn Db) -> Result<(), DefinitionError> {
        let data = ABI_COMMON.pack_variable(
            REWARD_DEPOSIT_HISTORY_VARIABLE_NAME,
            &[AbiValue::from(&self.znn), AbiValue::from(&self.qsr)],
        )?;
        db.put(
            &get_reward_deposit_history_entry_key(self.epoch, &self.address),
            &data,
        )?;
        Ok(())
    }
}

pub fn get_reward_deposit_history_prefix_key(address: &Address) -> Vec<u8> {
    join_bytes(&[&REWARD_DEPOSIT_HISTORY_KEY_PREFIX, address.bytes()])
}

/// Storage key: `[0x84] || address[20] || le_u64(epoch)` (CRITICAL: **Little-Endian**!).
pub fn get_reward_deposit_history_entry_key(epoch: u64, address: &Address) -> Vec<u8> {
    let epoch_bytes = epoch.to_le_bytes();
    join_bytes(&[
        &get_reward_deposit_history_prefix_key(address),
        &epoch_bytes,
    ])
}

fn is_reward_deposit_history_entry_key(key: &[u8]) -> bool {
    key.len() == 1 + ADDRESS_SIZE + 8 && key[0] == REWARD_DEPOSIT_HISTORY_KEY_PREFIX[0]
}

fn unmarshal_reward_deposit_history_entry_key(
    key: &[u8],
) -> Result<(u64, Address), DefinitionError> {
    if !is_reward_deposit_history_entry_key(key) {
        return Err(DefinitionError::InvalidKey(
            "invalid key! Not RewardDepositHistory key".to_owned(),
        ));
    }
    let address = Address::from_bytes(&key[1..1 + ADDRESS_SIZE])?;
    let mut epoch_arr = [0u8; 8];
    epoch_arr.copy_from_slice(&key[1 + ADDRESS_SIZE..1 + ADDRESS_SIZE + 8]);
    let epoch = u64::from_le_bytes(epoch_arr);
    Ok((epoch, address))
}

fn parse_reward_deposit_history_entry(
    key: &[u8],
    data: &[u8],
) -> Result<RewardDepositHistory, DefinitionError> {
    if data.is_empty() {
        return Err(VmError::DataNonExistent.into());
    }
    let mut vals = ABI_COMMON
        .unpack_variable(REWARD_DEPOSIT_HISTORY_VARIABLE_NAME, data)?
        .into_iter();
    let znn = vals.next().unwrap().into_big_int()?;
    let qsr = vals.next().unwrap().into_big_int()?;
    let (epoch, address) = unmarshal_reward_deposit_history_entry_key(key)?;
    Ok(RewardDepositHistory {
        epoch,
        address,
        znn,
        qsr,
    })
}

/// Returns the rewards credited to `address` in `epoch` (zero-valued record when absent).
pub fn get_reward_deposit_history(
    db: &dyn Db,
    epoch: u64,
    address: &Address,
) -> Result<RewardDepositHistory, DefinitionError> {
    let key = get_reward_deposit_history_entry_key(epoch, address);
    let data = db.get(&key)?;
    match parse_reward_deposit_history_entry(&key, &data) {
        Err(DefinitionError::Vm(VmError::DataNonExistent)) => Ok(RewardDepositHistory {
            epoch,
            address: *address,
            znn: BigInt::ZERO,
            qsr: BigInt::ZERO,
        }),
        other => other,
    }
}

// === PillarVote ===

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PillarVote {
    #[serde(rename = "id")]
    pub id: Hash,
    #[serde(rename = "name")]
    pub name: GoString,
    #[serde(rename = "vote")]
    pub vote: u8,
}

impl PillarVote {
    /// Decodes a `VoteByName(hash,string,uint8)` call preserving arbitrary raw bytes in `name`.
    pub fn unpack_vote_by_name(input: &[u8]) -> Result<Self, DefinitionError> {
        let mut vals = ABI_COMMON
            .unpack_method(VOTE_BY_NAME_METHOD_NAME, input)?
            .into_iter();
        Ok(Self {
            id: vals.next().unwrap().into_hash()?,
            name: vals.next().unwrap().into_go_string()?,
            vote: vals.next().unwrap().into_u8()?,
        })
    }

    /// Encodes a `VoteByName(hash,string,uint8)` call preserving arbitrary raw bytes in `name`.
    pub fn pack_vote_by_name(&self) -> Result<Vec<u8>, DefinitionError> {
        Ok(ABI_COMMON.pack_method(
            VOTE_BY_NAME_METHOD_NAME,
            &[self.id.into(), AbiValue::from(&self.name), self.vote.into()],
        )?)
    }

    pub fn save(&self, db: &dyn Db) {
        deal_with_err(db.put(&self.key(), &self.data()));
    }

    pub fn delete(&self, db: &dyn Db) {
        deal_with_err(db.delete(&self.key()));
    }

    /// Key: `[133] || id[32] || SHA3_256(name)[..20]`.
    pub fn key(&self) -> Vec<u8> {
        let name_hash = crypto::hash_bytes(self.name.as_bytes());
        join_bytes(&[&PILLAR_VOTE_KEY_PREFIX, self.id.bytes(), &name_hash[..20]])
    }

    pub fn data(&self) -> Vec<u8> {
        ABI_COMMON.pack_variable_panic(
            PILLAR_VOTE_VARIABLE_NAME,
            &[self.id.into(), AbiValue::from(&self.name), self.vote.into()],
        )
    }
}

fn parse_pillar_vote(data: &[u8]) -> Result<PillarVote, DefinitionError> {
    if data.is_empty() {
        return Err(VmError::DataNonExistent.into());
    }
    let mut vals = ABI_COMMON
        .unpack_variable_panic(PILLAR_VOTE_VARIABLE_NAME, data)
        .into_iter();
    let id = deal_with_err(vals.next().unwrap().into_hash());
    let name = deal_with_err(vals.next().unwrap().into_go_string());
    let vote = deal_with_err(vals.next().unwrap().into_u8());
    Ok(PillarVote { id, name, vote })
}

/// Returns every recorded vote for `id`, iterating only the per-`id` sub-range.
pub fn get_all_pillar_votes(db: &dyn Db, id: Hash) -> Vec<PillarVote> {
    let prefix = join_bytes(&[&PILLAR_VOTE_KEY_PREFIX, id.bytes()]);
    let mut iterator = db.new_iterator(&prefix);
    let mut list = Vec::new();
    loop {
        if !iterator.next() {
            if let Some(err) = iterator.error() {
                deal_with_err(Err::<(), _>(err));
            }
            break;
        }
        let val = iterator.value().unwrap_or(&[]);
        if let Ok(vote) = parse_pillar_vote(val) {
            list.push(vote);
        }
    }
    iterator.release();
    list
}

/// Returns the vote the named pillar cast on `id`, or `VmError::DataNonExistent`.
pub fn get_pillar_vote(
    db: &dyn Db,
    id: Hash,
    name: impl AsRef<[u8]>,
) -> Result<PillarVote, DefinitionError> {
    let key = PillarVote {
        id,
        name: GoString(name.as_ref().to_vec()),
        vote: 0,
    }
    .key();
    let data = db.get(&key)?;
    parse_pillar_vote(&data)
}

// === VotableHash ===

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct VotableHash {
    pub id: Hash,
    pub exists: bool,
}

impl VotableHash {
    pub fn save(&self, db: &dyn Db) {
        deal_with_err(db.put(&self.key(), &self.data()));
    }

    pub fn delete(&self, db: &dyn Db) {
        deal_with_err(db.delete(&self.key()));
    }

    /// Key: `[134] || id[32]`.
    pub fn key(&self) -> Vec<u8> {
        join_bytes(&[&VOTABLE_HASH_KEY_PREFIX, self.id.bytes()])
    }

    /// Packs `exists = true` unconditionally (matching Go `VotableHash.Data()`).
    pub fn data(&self) -> Vec<u8> {
        ABI_COMMON.pack_variable_panic(VOTABLE_HASH_VARIABLE_NAME, &[true.into()])
    }
}

fn unmarshal_votable_hash_key(key: &[u8]) -> Result<Hash, DefinitionError> {
    if key.len() < 1 + HASH_SIZE {
        return Err(DefinitionError::InvalidKey(
            "invalid key! Not votable hash key".to_owned(),
        ));
    }
    Ok(Hash::from_bytes(&key[1..1 + HASH_SIZE])?)
}

fn parse_votable_hash(data: &[u8], key: &[u8]) -> Result<VotableHash, DefinitionError> {
    if data.is_empty() {
        return Err(VmError::DataNonExistent.into());
    }
    let mut vals = ABI_COMMON
        .unpack_variable(VOTABLE_HASH_VARIABLE_NAME, data)?
        .into_iter();
    let exists = vals.next().unwrap().into_bool()?;
    let id = unmarshal_votable_hash_key(key)?;
    Ok(VotableHash { id, exists })
}

pub fn get_votable_hash(db: &dyn Db, id: Hash) -> Result<VotableHash, DefinitionError> {
    let key = VotableHash { id, exists: false }.key();
    let data = db.get(&key)?;
    parse_votable_hash(&data, &key)
}

// === VoteBreakdown ===

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct VoteBreakdown {
    #[serde(rename = "id")]
    pub id: Hash,
    #[serde(rename = "total")]
    pub total: u32,
    #[serde(rename = "yes")]
    pub yes: u32,
    #[serde(rename = "no")]
    pub no: u32,
}

/// Tallies all votes recorded for `id` (unfiltered).
pub fn get_vote_breakdown(db: &dyn Db, id: Hash) -> VoteBreakdown {
    tally_votes(id, &get_all_pillar_votes(db, id), None)
}

/// Tallies votes recorded for `id` cast by pillars present in `eligible`.
/// Passing `None` or an empty set yields all-zero counts (matching Go `GetVoteBreakdownForPillars`).
pub fn get_vote_breakdown_for_pillars(
    db: &dyn Db,
    id: Hash,
    eligible: Option<&HashSet<GoString>>,
) -> VoteBreakdown {
    let empty = HashSet::new();
    let set = eligible.unwrap_or(&empty);
    tally_votes(id, &get_all_pillar_votes(db, id), Some(set))
}

fn tally_votes(
    id: Hash,
    votes: &[PillarVote],
    eligible: Option<&HashSet<GoString>>,
) -> VoteBreakdown {
    let mut breakdown = VoteBreakdown {
        id,
        total: 0,
        yes: 0,
        no: 0,
    };
    for vote in votes {
        if let Some(set) = eligible {
            if !set.contains(&vote.name) {
                continue;
            }
        }
        breakdown.total += 1;
        if vote.vote == VOTE_YES {
            breakdown.yes += 1;
        } else if vote.vote == VOTE_NO {
            breakdown.no += 1;
        }
    }
    breakdown
}

// === TimeChallengeInfo ===

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct TimeChallengeInfo {
    pub method_name: GoString,
    pub params_hash: Hash,
    pub challenge_start_height: u64,
}

impl TimeChallengeInfo {
    pub fn save(&self, db: &dyn Db) -> Result<(), DefinitionError> {
        let data = ABI_COMMON.pack_variable(
            TIME_CHALLENGE_INFO_VARIABLE_NAME,
            &[
                AbiValue::from(&self.method_name),
                self.params_hash.into(),
                self.challenge_start_height.into(),
            ],
        )?;
        db.put(&self.key(), &data)?;
        Ok(())
    }

    pub fn key(&self) -> Vec<u8> {
        time_challenge_key(&self.method_name)
    }

    pub fn delete(&self, db: &dyn Db) -> Result<(), DefinitionError> {
        db.delete(&self.key())?;
        Ok(())
    }
}

pub fn time_challenge_key(method_name: impl AsRef<[u8]>) -> Vec<u8> {
    let digest = crypto::hash_bytes(method_name.as_ref());
    join_bytes(&[&TIME_CHALLENGE_KEY_PREFIX, &digest])
}

fn parse_time_challenge_info_variable(data: &[u8]) -> Result<TimeChallengeInfo, DefinitionError> {
    if data.is_empty() {
        return Err(VmError::DataNonExistent.into());
    }
    let mut vals = ABI_COMMON
        .unpack_variable(TIME_CHALLENGE_INFO_VARIABLE_NAME, data)?
        .into_iter();
    let method_name = vals.next().unwrap().into_go_string()?;
    let params_hash = vals.next().unwrap().into_hash()?;
    let challenge_start_height = vals.next().unwrap().into_u64()?;
    Ok(TimeChallengeInfo {
        method_name,
        params_hash,
        challenge_start_height,
    })
}

/// Returns the challenge state of `method_name`, or `Ok(None)` when no challenge has been recorded.
pub fn get_time_challenge_info_variable(
    db: &dyn Db,
    method_name: impl AsRef<[u8]>,
) -> Result<Option<TimeChallengeInfo>, DefinitionError> {
    let data = db.get(&time_challenge_key(method_name))?;
    match parse_time_challenge_info_variable(&data) {
        Ok(v) => Ok(Some(v)),
        Err(DefinitionError::Vm(VmError::DataNonExistent)) => Ok(None),
        Err(e) => Err(e),
    }
}

// === SecurityInfoVariable ===

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SecurityInfoVariable {
    #[serde(rename = "guardians")]
    pub guardians: Vec<Address>,
    #[serde(rename = "guardiansVotes")]
    pub guardians_votes: Vec<Address>,
    #[serde(rename = "administratorDelay")]
    pub administrator_delay: u64,
    #[serde(rename = "softDelay")]
    pub soft_delay: u64,
}

impl SecurityInfoVariable {
    pub fn save(&self, db: &dyn Db) -> Result<(), DefinitionError> {
        let data = ABI_COMMON.pack_variable(
            SECURITY_INFO_VARIABLE_NAME,
            &[
                self.guardians.as_slice().into(),
                self.guardians_votes.as_slice().into(),
                self.administrator_delay.into(),
                self.soft_delay.into(),
            ],
        )?;
        db.put(&SECURITY_INFO_KEY_PREFIX, &data)?;
        Ok(())
    }
}

fn parse_security_info_variable(
    data: &[u8],
    default_admin_delay: u64,
    default_soft_delay: u64,
) -> Result<SecurityInfoVariable, DefinitionError> {
    if data.is_empty() {
        return Ok(SecurityInfoVariable {
            guardians: Vec::new(),
            guardians_votes: Vec::new(),
            administrator_delay: default_admin_delay,
            soft_delay: default_soft_delay,
        });
    }
    let mut vals = ABI_COMMON
        .unpack_variable(SECURITY_INFO_VARIABLE_NAME, data)?
        .into_iter();
    let guardians = vals.next().unwrap().into_vec_address()?;
    let guardians_votes = vals.next().unwrap().into_vec_address()?;
    let administrator_delay = vals.next().unwrap().into_u64()?;
    let soft_delay = vals.next().unwrap().into_u64()?;
    Ok(SecurityInfoVariable {
        guardians,
        guardians_votes,
        administrator_delay,
        soft_delay,
    })
}

/// Returns the stored security info or Alphanet defaults when absent.
pub fn get_security_info_variable(db: &dyn Db) -> Result<SecurityInfoVariable, DefinitionError> {
    let data = db.get(&SECURITY_INFO_KEY_PREFIX)?;
    parse_security_info_variable(&data, MIN_ADMINISTRATOR_DELAY, MIN_SOFT_DELAY)
}

/// Parameterized variant of [`get_security_info_variable`] using per-instance [`ProtocolParams`].
pub fn get_security_info_variable_with_params(
    db: &dyn Db,
    params: &ProtocolParams,
) -> Result<SecurityInfoVariable, DefinitionError> {
    let data = db.get(&SECURITY_INFO_KEY_PREFIX)?;
    parse_security_info_variable(&data, params.min_administrator_delay, params.min_soft_delay)
}
