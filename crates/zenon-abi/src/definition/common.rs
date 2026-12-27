//! Shared embedded-contract ABI (`ABI_COMMON`), reward bookkeeping, QSR deposits,
//! update markers, pillar voting, time challenges, and security info.
//!
//! 1:1 port of Go `vm/embedded/definition/common.go`.
//!
//! **CRITICAL ENDIANNESS**: `RewardDepositHistory` encodes its epoch suffix as **little-endian `u64`**
//! (`[132] || address[20] || le_u64(epoch)`).

use std::collections::HashSet;
use std::sync::LazyLock;

use serde::{Deserialize, Serialize};
use zenon_common::crypto;
use zenon_common::math::I512;
use zenon_common::params::ProtocolParams;
use zenon_common::storage::{KvRead, KvWrite};
use zenon_common::types::{Address, Hash, ADDRESS_SIZE, HASH_SIZE};

use crate::abi::{AbiContract, GoString};
use crate::constants::{VmError, MIN_ADMINISTRATOR_DELAY, MIN_SOFT_DELAY};

use super::error::DefinitionError;
use super::listing::Listing;
use super::macros::{
    collect_skip_nonexistent, decode_var_values, get_or_empty, key_with_prefix,
    or_default_if_nonexistent, unmarshal_prefixed_addr,
};
use super::serde_helpers::{bigint_number, bigint_string};

pub const VOTE_YES: u8 = 0;
pub const VOTE_NO: u8 = 1;
pub const VOTE_ABSTAIN: u8 = 2;
pub const VOTE_NOT_VALID: u8 = 3;

pub const JSON_COMMON: &str = r#"[
	{"type":"variable","name":"lastUpdate","inputs":[{"name":"height","type":"uint64"}]},
	{"type":"variable","name":"lastEpochUpdate","inputs":[{"name":"lastEpoch","type":"int64"}]},
	{"type":"variable","name":"rewardDeposit","inputs":[{"name":"znn","type":"uint256"},{"name":"qsr","type":"uint256"}]},
	{"type":"variable","name":"rewardDepositHistory","inputs":[{"name":"znn","type":"uint256"},{"name":"qsr","type":"uint256"}]},
	{"type":"variable","name":"qsrDeposit","inputs":[{"name":"qsr","type":"uint256"}]},
	{"type":"variable","name":"pillarVote","inputs":[{"name":"id","type":"hash"},{"name":"name","type":"string"},{"name":"vote","type":"uint8"}]},
	{"type":"variable","name":"votableHash","inputs":[{"name":"exists","type":"bool"}]},
	{"type":"function","name":"Update","inputs":[]},
	{"type":"function","name":"CollectReward","inputs":[]},
	{"type":"function","name":"DepositQsr","inputs":[]},
	{"type":"function","name":"WithdrawQsr","inputs":[]},
	{"type":"function","name":"Donate","inputs":[]},
	{"type":"function","name":"VoteByName","inputs":[{"name":"id","type":"hash"},{"name":"name","type":"string"},{"name":"vote","type":"uint8"}]},
	{"type":"function","name":"VoteByProdAddress","inputs":[{"name":"id","type":"hash"},{"name":"vote","type":"uint8"}]},
	{"type":"variable","name":"timeChallengeInfo","inputs":[{"name":"methodName","type":"string"},{"name":"paramsHash","type":"hash"},{"name":"challengeStartHeight","type":"uint64"}]},
	{"type":"variable","name":"securityInfo","inputs":[{"name":"guardians","type":"address[]"},{"name":"guardiansVotes","type":"address[]"},{"name":"administratorDelay","type":"uint64"},{"name":"softDelay","type":"uint64"}]}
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

pub static ABI_COMMON: LazyLock<AbiContract> =
    LazyLock::new(|| AbiContract::from_json(JSON_COMMON).expect("valid static embedded ABI JSON"));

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
    pub znn: I512,
    #[serde(rename = "qsrAmount", with = "bigint_string")]
    pub qsr: I512,
}

impl RewardDeposit {
    pub fn new(address: Address) -> Self {
        Self {
            address,
            znn: I512::ZERO,
            qsr: I512::ZERO,
        }
    }

    pub fn save(&self, db: &mut dyn KvWrite) -> Result<(), DefinitionError> {
        let data = ABI_COMMON
            .pack_variable_panic(REWARD_DEPOSIT_VARIABLE_NAME, abi_vals![self.znn, self.qsr]);
        db.put(&get_reward_deposit_key(&self.address), &data)?;
        Ok(())
    }

    pub fn delete(&self, db: &mut dyn KvWrite) -> Result<(), DefinitionError> {
        db.delete(&get_reward_deposit_key(&self.address))?;
        Ok(())
    }
}

pub fn get_reward_deposit_key(address: &Address) -> Vec<u8> {
    key_with_prefix(REWARD_DEPOSIT_KEY_PREFIX[0], &[address.bytes()])
}

fn parse_reward_deposit(key: &[u8], data: &[u8]) -> Result<RewardDeposit, DefinitionError> {
    let mut vals = decode_var_values(&ABI_COMMON, REWARD_DEPOSIT_VARIABLE_NAME, data)?;
    let znn = abi_next!(vals);
    let qsr = abi_next!(vals);
    let address = unmarshal_prefixed_addr(
        key,
        REWARD_DEPOSIT_KEY_PREFIX[0],
        "invalid key! Not reward deposit key",
    )?;
    Ok(RewardDeposit { address, znn, qsr })
}

pub fn get_reward_deposit(
    db: &dyn KvRead,
    address: &Address,
) -> Result<RewardDeposit, DefinitionError> {
    let key = get_reward_deposit_key(address);
    let data = get_or_empty(db, &key)?;
    or_default_if_nonexistent(parse_reward_deposit(&key, &data), || {
        RewardDeposit::new(*address)
    })
}

// === LastUpdateVariable ===

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct LastUpdateVariable {
    pub height: u64,
}

impl LastUpdateVariable {
    pub fn save(&self, db: &mut dyn KvWrite) -> Result<(), DefinitionError> {
        let data = ABI_COMMON.pack_variable(LAST_UPDATE_VARIABLE_NAME, abi_vals![self.height])?;
        db.put(&LAST_UPDATE_KEY, &data)?;
        Ok(())
    }
}

pub fn get_last_update(db: &dyn KvRead) -> Result<LastUpdateVariable, DefinitionError> {
    let data = get_or_empty(db, &LAST_UPDATE_KEY)?;
    or_default_if_nonexistent(
        decode_var_values(&ABI_COMMON, LAST_UPDATE_VARIABLE_NAME, &data).and_then(|mut vals| {
            Ok(LastUpdateVariable {
                height: abi_next!(vals),
            })
        }),
        || LastUpdateVariable { height: 0 },
    )
}

// === QsrDeposit ===

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct QsrDeposit {
    pub address: Address,
    #[serde(with = "bigint_number")]
    pub qsr: I512,
}

impl QsrDeposit {
    pub fn new(address: Address) -> Self {
        Self {
            address,
            qsr: I512::ZERO,
        }
    }

    pub fn save(&self, db: &mut dyn KvWrite) -> Result<(), DefinitionError> {
        let data = ABI_COMMON.pack_variable(QSR_DEPOSIT_VARIABLE_NAME, abi_vals![self.qsr])?;
        db.put(&get_qsr_deposit_key(&self.address), &data)?;
        Ok(())
    }

    pub fn delete(&self, db: &mut dyn KvWrite) -> Result<(), DefinitionError> {
        db.delete(&get_qsr_deposit_key(&self.address))?;
        Ok(())
    }
}

pub fn get_qsr_deposit_key(address: &Address) -> Vec<u8> {
    key_with_prefix(QSR_DEPOSIT_KEY_PREFIX[0], &[address.bytes()])
}

fn parse_qsr_deposit(key: &[u8], data: &[u8]) -> Result<QsrDeposit, DefinitionError> {
    let mut vals = decode_var_values(&ABI_COMMON, QSR_DEPOSIT_VARIABLE_NAME, data)?;
    let qsr = abi_next!(vals);
    let address = unmarshal_prefixed_addr(
        key,
        QSR_DEPOSIT_KEY_PREFIX[0],
        "invalid key! Not qsr deposit key",
    )?;
    Ok(QsrDeposit { address, qsr })
}

pub fn get_qsr_deposit(db: &dyn KvRead, address: &Address) -> Result<QsrDeposit, DefinitionError> {
    let key = get_qsr_deposit_key(address);
    let data = get_or_empty(db, &key)?;
    or_default_if_nonexistent(parse_qsr_deposit(&key, &data), || QsrDeposit::new(*address))
}

// === LastEpochUpdate ===

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct LastEpochUpdate {
    pub last_epoch: i64,
}

impl LastEpochUpdate {
    pub fn save(&self, db: &mut dyn KvWrite) -> Result<(), DefinitionError> {
        let data = ABI_COMMON
            .pack_variable(LAST_EPOCH_UPDATE_VARIABLE_NAME, abi_vals![self.last_epoch])?;
        db.put(&LAST_EPOCH_UPDATE_KEY, &data)?;
        Ok(())
    }
}

pub fn get_last_epoch_update(db: &dyn KvRead) -> Result<LastEpochUpdate, DefinitionError> {
    let data = get_or_empty(db, &LAST_EPOCH_UPDATE_KEY)?;
    or_default_if_nonexistent(
        decode_var_values(&ABI_COMMON, LAST_EPOCH_UPDATE_VARIABLE_NAME, &data).and_then(
            |mut vals| {
                Ok(LastEpochUpdate {
                    last_epoch: abi_next!(vals),
                })
            },
        ),
        || LastEpochUpdate { last_epoch: -1 },
    )
}

// === RewardDepositHistory (LITTLE-ENDIAN u64 epoch suffix!) ===

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RewardDepositHistory {
    #[serde(rename = "Epoch")]
    pub epoch: u64,
    #[serde(rename = "address")]
    pub address: Address,
    #[serde(rename = "znnAmount", with = "bigint_number")]
    pub znn: I512,
    #[serde(rename = "qsrAmount", with = "bigint_number")]
    pub qsr: I512,
}

impl RewardDepositHistory {
    pub fn save(&self, db: &mut dyn KvWrite) -> Result<(), DefinitionError> {
        let data = ABI_COMMON.pack_variable(
            REWARD_DEPOSIT_HISTORY_VARIABLE_NAME,
            abi_vals![self.znn, self.qsr],
        )?;
        db.put(
            &get_reward_deposit_history_entry_key(self.epoch, &self.address),
            &data,
        )?;
        Ok(())
    }
}

pub fn get_reward_deposit_history_prefix_key(address: &Address) -> Vec<u8> {
    key_with_prefix(REWARD_DEPOSIT_HISTORY_KEY_PREFIX[0], &[address.bytes()])
}

/// Storage key: `[0x84] || address[20] || le_u64(epoch)` (CRITICAL: **Little-Endian**!).
pub fn get_reward_deposit_history_entry_key(epoch: u64, address: &Address) -> Vec<u8> {
    let epoch_bytes = epoch.to_le_bytes();
    key_with_prefix(
        REWARD_DEPOSIT_HISTORY_KEY_PREFIX[0],
        &[address.bytes(), &epoch_bytes],
    )
}

fn unmarshal_reward_deposit_history_entry_key(
    key: &[u8],
) -> Result<(u64, Address), DefinitionError> {
    if key.len() != 1 + ADDRESS_SIZE + 8 || key[0] != REWARD_DEPOSIT_HISTORY_KEY_PREFIX[0] {
        return Err(DefinitionError::InvalidKey(
            "invalid key! Not RewardDepositHistory key".to_owned(),
        ));
    }
    let address = Address::from_bytes(&key[1..1 + ADDRESS_SIZE])?;
    let epoch = u64::from_le_bytes(
        key[1 + ADDRESS_SIZE..1 + ADDRESS_SIZE + 8]
            .try_into()
            .unwrap(),
    );
    Ok((epoch, address))
}

fn parse_reward_deposit_history_entry(
    key: &[u8],
    data: &[u8],
) -> Result<RewardDepositHistory, DefinitionError> {
    let mut vals = decode_var_values(&ABI_COMMON, REWARD_DEPOSIT_HISTORY_VARIABLE_NAME, data)?;
    let znn = abi_next!(vals);
    let qsr = abi_next!(vals);
    let (epoch, address) = unmarshal_reward_deposit_history_entry_key(key)?;
    Ok(RewardDepositHistory {
        epoch,
        address,
        znn,
        qsr,
    })
}

pub fn get_reward_deposit_history(
    db: &dyn KvRead,
    epoch: u64,
    address: &Address,
) -> Result<RewardDepositHistory, DefinitionError> {
    let key = get_reward_deposit_history_entry_key(epoch, address);
    let data = get_or_empty(db, &key)?;
    or_default_if_nonexistent(parse_reward_deposit_history_entry(&key, &data), || {
        RewardDepositHistory {
            epoch,
            address: *address,
            znn: I512::ZERO,
            qsr: I512::ZERO,
        }
    })
}

// === PillarVote ===

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PillarVote {
    pub id: Hash,
    pub name: GoString,
    pub vote: u8,
}

impl PillarVote {
    pub fn unpack_vote_by_name(input: &[u8]) -> Result<Self, DefinitionError> {
        let mut vals = ABI_COMMON
            .unpack_method(VOTE_BY_NAME_METHOD_NAME, input)?
            .into_iter();
        Ok(Self {
            id: abi_next!(vals),
            name: abi_next!(vals),
            vote: abi_next!(vals),
        })
    }

    pub fn pack_vote_by_name(&self) -> Result<Vec<u8>, DefinitionError> {
        Ok(ABI_COMMON.pack_method(
            VOTE_BY_NAME_METHOD_NAME,
            abi_vals![self.id, self.name, self.vote],
        )?)
    }

    pub fn save(&self, db: &mut dyn KvWrite) -> Result<(), DefinitionError> {
        db.put(&self.key(), &self.data())?;
        Ok(())
    }

    pub fn delete(&self, db: &mut dyn KvWrite) -> Result<(), DefinitionError> {
        db.delete(&self.key())?;
        Ok(())
    }

    /// Key: `[133] || id[32] || SHA3_256(name)[..20]`.
    pub fn key(&self) -> Vec<u8> {
        let name_hash = crypto::hash_bytes(self.name.as_bytes());
        key_with_prefix(
            PILLAR_VOTE_KEY_PREFIX[0],
            &[self.id.bytes(), &name_hash[..20]],
        )
    }

    pub fn data(&self) -> Vec<u8> {
        ABI_COMMON.pack_variable_panic(
            PILLAR_VOTE_VARIABLE_NAME,
            abi_vals![self.id, self.name, self.vote],
        )
    }
}

pub(super) fn parse_pillar_vote(data: &[u8]) -> Result<PillarVote, DefinitionError> {
    let mut vals = decode_var_values(&ABI_COMMON, PILLAR_VOTE_VARIABLE_NAME, data)?;
    Ok(PillarVote {
        id: abi_next!(vals),
        name: abi_next!(vals),
        vote: abi_next!(vals),
    })
}

/// Returns every recorded vote for `id`, iterating only the per-`id` sub-range.
pub fn get_all_pillar_votes(db: &dyn KvRead, id: Hash) -> Result<Vec<PillarVote>, DefinitionError> {
    let prefix = key_with_prefix(PILLAR_VOTE_KEY_PREFIX[0], &[id.bytes()]);
    collect_skip_nonexistent(db, &prefix, |_, val| parse_pillar_vote(val))
}

pub fn get_pillar_vote(
    db: &dyn KvRead,
    id: Hash,
    name: impl AsRef<[u8]>,
) -> Result<PillarVote, DefinitionError> {
    let key = PillarVote {
        id,
        name: GoString(name.as_ref().to_vec()),
        vote: 0,
    }
    .key();
    parse_pillar_vote(&get_or_empty(db, &key)?)
}

// === VotableHash ===

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct VotableHash {
    pub id: Hash,
    pub exists: bool,
}

impl VotableHash {
    pub fn save(&self, db: &mut dyn KvWrite) -> Result<(), DefinitionError> {
        db.put(&self.key(), &self.data())?;
        Ok(())
    }

    pub fn delete(&self, db: &mut dyn KvWrite) -> Result<(), DefinitionError> {
        db.delete(&self.key())?;
        Ok(())
    }

    /// Key: `[134] || id[32]`.
    pub fn key(&self) -> Vec<u8> {
        key_with_prefix(VOTABLE_HASH_KEY_PREFIX[0], &[self.id.bytes()])
    }

    /// Packs `exists = true` unconditionally (matching Go `VotableHash.Data()`).
    pub fn data(&self) -> Vec<u8> {
        ABI_COMMON.pack_variable_panic(VOTABLE_HASH_VARIABLE_NAME, abi_vals![true])
    }
}

fn parse_votable_hash(data: &[u8], key: &[u8]) -> Result<VotableHash, DefinitionError> {
    let mut vals = decode_var_values(&ABI_COMMON, VOTABLE_HASH_VARIABLE_NAME, data)?;
    let exists = abi_next!(vals);
    if key.len() < 1 + HASH_SIZE {
        return Err(DefinitionError::InvalidKey(
            "invalid key! Not votable hash key".to_owned(),
        ));
    }
    let id = Hash::from_bytes(&key[1..1 + HASH_SIZE])?;
    Ok(VotableHash { id, exists })
}

pub fn get_votable_hash(db: &dyn KvRead, id: Hash) -> Result<VotableHash, DefinitionError> {
    let key = VotableHash { id, exists: false }.key();
    parse_votable_hash(&get_or_empty(db, &key)?, &key)
}

// === VoteBreakdown ===

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VoteBreakdown {
    pub id: Hash,
    pub total: u32,
    pub yes: u32,
    pub no: u32,
}

pub fn get_vote_breakdown(db: &dyn KvRead, id: Hash) -> Result<VoteBreakdown, DefinitionError> {
    let votes = get_all_pillar_votes(db, id)?;
    Ok(tally_votes(id, &votes, None))
}

/// [`get_vote_breakdown`] as the RPC reports it: votes that do not decode are not counted.
pub fn get_readable_vote_breakdown(
    db: &dyn KvRead,
    id: Hash,
) -> Result<VoteBreakdown, DefinitionError> {
    let votes = Listing::votes_on(id).collect(db)?;
    Ok(tally_votes(id, &votes, None))
}

pub fn get_vote_breakdown_for_pillars(
    db: &dyn KvRead,
    id: Hash,
    eligible: Option<&HashSet<GoString>>,
) -> Result<VoteBreakdown, DefinitionError> {
    let empty = HashSet::new();
    let votes = get_all_pillar_votes(db, id)?;
    Ok(tally_votes(id, &votes, Some(eligible.unwrap_or(&empty))))
}

fn tally_votes(
    id: Hash,
    votes: &[PillarVote],
    eligible: Option<&HashSet<GoString>>,
) -> VoteBreakdown {
    let mut b = VoteBreakdown {
        id,
        total: 0,
        yes: 0,
        no: 0,
    };
    for vote in votes {
        if eligible.is_some_and(|set| !set.contains(&vote.name)) {
            continue;
        }
        b.total += 1;
        if vote.vote == VOTE_YES {
            b.yes += 1;
        } else if vote.vote == VOTE_NO {
            b.no += 1;
        }
    }
    b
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
    pub fn save(&self, db: &mut dyn KvWrite) -> Result<(), DefinitionError> {
        let data = ABI_COMMON.pack_variable(
            TIME_CHALLENGE_INFO_VARIABLE_NAME,
            abi_vals![
                self.method_name,
                self.params_hash,
                self.challenge_start_height
            ],
        )?;
        db.put(&self.key(), &data)?;
        Ok(())
    }

    pub fn key(&self) -> Vec<u8> {
        time_challenge_key(&self.method_name)
    }

    pub fn delete(&self, db: &mut dyn KvWrite) -> Result<(), DefinitionError> {
        db.delete(&self.key())?;
        Ok(())
    }
}

pub fn time_challenge_key(method_name: impl AsRef<[u8]>) -> Vec<u8> {
    let digest = crypto::hash_bytes(method_name.as_ref());
    key_with_prefix(TIME_CHALLENGE_KEY_PREFIX[0], &[&digest])
}

pub fn get_time_challenge_info_variable(
    db: &dyn KvRead,
    method_name: impl AsRef<[u8]>,
) -> Result<Option<TimeChallengeInfo>, DefinitionError> {
    let data = get_or_empty(db, &time_challenge_key(method_name))?;
    match decode_var_values(&ABI_COMMON, TIME_CHALLENGE_INFO_VARIABLE_NAME, &data) {
        Ok(mut vals) => Ok(Some(TimeChallengeInfo {
            method_name: abi_next!(vals),
            params_hash: abi_next!(vals),
            challenge_start_height: abi_next!(vals),
        })),
        Err(DefinitionError::Vm(VmError::DataNonExistent)) => Ok(None),
        Err(e) => Err(e),
    }
}

// === SecurityInfoVariable ===

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SecurityInfoVariable {
    pub guardians: Vec<Address>,
    pub guardians_votes: Vec<Address>,
    pub administrator_delay: u64,
    pub soft_delay: u64,
}

impl SecurityInfoVariable {
    pub fn save(&self, db: &mut dyn KvWrite) -> Result<(), DefinitionError> {
        let data = ABI_COMMON.pack_variable(
            SECURITY_INFO_VARIABLE_NAME,
            abi_vals![
                self.guardians,
                self.guardians_votes,
                self.administrator_delay,
                self.soft_delay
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
    let mut vals = decode_var_values(&ABI_COMMON, SECURITY_INFO_VARIABLE_NAME, data)?;
    Ok(SecurityInfoVariable {
        guardians: abi_next!(vals),
        guardians_votes: abi_next!(vals),
        administrator_delay: abi_next!(vals),
        soft_delay: abi_next!(vals),
    })
}

pub fn get_security_info_variable(
    db: &dyn KvRead,
) -> Result<SecurityInfoVariable, DefinitionError> {
    parse_security_info_variable(
        &get_or_empty(db, &SECURITY_INFO_KEY_PREFIX)?,
        MIN_ADMINISTRATOR_DELAY,
        MIN_SOFT_DELAY,
    )
}

pub fn get_security_info_variable_with_params(
    db: &dyn KvRead,
    params: &ProtocolParams,
) -> Result<SecurityInfoVariable, DefinitionError> {
    parse_security_info_variable(
        &get_or_empty(db, &SECURITY_INFO_KEY_PREFIX)?,
        params.min_administrator_delay,
        params.min_soft_delay,
    )
}
