//! Shared helpers and reward history types for embedded RPC namespaces (`rpc/api/embedded/shared.go`).

use serde::{Deserialize, Deserializer, Serialize, Serializer};
use zenon_abi::constants::PILLAR_NAME_LENGTH_MAX;
use zenon_abi::definition::{
    get_last_epoch_update, get_qsr_deposit, get_reward_deposit, get_reward_deposit_history,
    get_time_challenge_info_variable, RewardDeposit, TimeChallengeInfo,
};
use zenon_common::math::WireInt;

use zenon_common::bytes::string_to_wire_int;
use zenon_common::storage::KvRead;
use zenon_common::types::{Address, Hash};

use crate::rpc::api::errors::{check_page_size, err_name_param_too_long};
use crate::rpc::api::utils::{FrontierSource, ToWire, RPC_MAX_PAGE_SIZE};
use crate::rpc::server::{RpcCallError, RpcContext};

/// Rejects a pillar name longer than `PILLAR_NAME_LENGTH_MAX` before any state read.
pub fn check_pillar_name(name: &str) -> Result<(), RpcCallError> {
    if name.len() > PILLAR_NAME_LENGTH_MAX {
        return Err(err_name_param_too_long().into());
    }
    Ok(())
}

pub fn get_deposited_qsr(
    source: &dyn FrontierSource,
    contract: Address,
    address: Address,
) -> Result<WireInt, RpcCallError> {
    let (_, ctx) = source.frontier_context(contract)?;
    let deposit = get_qsr_deposit(&*ctx.storage(), &address).map_err(RpcCallError::from_display)?;
    Ok(deposit.qsr.to_wire())
}

pub fn get_uncollected_reward(
    source: &dyn FrontierSource,
    contract: Address,
    address: Address,
) -> Result<RewardDeposit, RpcCallError> {
    let (_, ctx) = source.frontier_context(contract)?;
    get_reward_deposit(&*ctx.storage(), &address).map_err(RpcCallError::from_display)
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct TimeChallengesList {
    pub count: usize,
    pub list: Vec<TimeChallengeInfo>,
}

/// The open time challenges of `methods`, in that order. A finished challenge leaves a zero
/// record behind, which is not listed.
pub fn get_time_challenges(
    storage: &dyn KvRead,
    methods: &[&str],
) -> Result<TimeChallengesList, RpcCallError> {
    let mut list = Vec::new();
    for method in methods {
        if let Some(tc) = get_time_challenge_info_variable(storage, method)? {
            if tc.challenge_start_height != 0 || tc.params_hash != Hash::ZERO {
                list.push(tc);
            }
        }
    }
    Ok(TimeChallengesList {
        count: list.len(),
        list,
    })
}

/// The epochs on one page of a history that has reached `last_epoch`, newest first. A history
/// that has not started, whatever negative number marks that, has none.
pub fn epochs_on_page(
    last_epoch: i64,
    page_index: u32,
    page_size: u32,
) -> impl Iterator<Item = u64> {
    let newest = if last_epoch < 0 {
        -1
    } else {
        last_epoch - i64::from(page_index) * i64::from(page_size)
    };
    (0..i64::from(page_size)).map_while(move |i| u64::try_from(newest - i).ok())
}

/// Reward earned by an address from one embedded contract during one epoch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RewardHistoryEntry {
    pub epoch: i64,
    pub znn: WireInt,
    pub qsr: WireInt,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct RewardHistoryEntryMarshal {
    #[serde(default)]
    pub epoch: i64,
    #[serde(rename = "znnAmount", default)]
    pub znn: String,
    #[serde(rename = "qsrAmount", default)]
    pub qsr: String,
}

impl RewardHistoryEntry {
    pub fn to_marshal(&self) -> RewardHistoryEntryMarshal {
        RewardHistoryEntryMarshal {
            epoch: self.epoch,
            znn: self.znn.to_string(),
            qsr: self.qsr.to_string(),
        }
    }
}

impl Serialize for RewardHistoryEntry {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        self.to_marshal().serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for RewardHistoryEntry {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let aux = RewardHistoryEntryMarshal::deserialize(deserializer)?;
        Ok(Self {
            epoch: aux.epoch,
            znn: string_to_wire_int(&aux.znn),
            qsr: string_to_wire_int(&aux.qsr),
        })
    }
}

/// Paginated list of per-epoch reward history (descending epoch order).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct RewardHistoryList {
    pub count: i64,
    pub list: Vec<RewardHistoryEntry>,
}

/// One page of the rewards of `address`. Reading them ends with `call`.
pub fn get_frontier_reward_by_page(
    call: &RpcContext,
    source: &dyn FrontierSource,
    contract: Address,
    address: Address,
    page_index: u32,
    page_size: u32,
) -> Result<RewardHistoryList, RpcCallError> {
    check_page_size(page_size, RPC_MAX_PAGE_SIZE)?;
    call.check()?;

    let (_, ctx) = source.frontier_context(contract)?;
    let last_epoch = get_last_epoch_update(&*ctx.storage()).map_err(RpcCallError::from_display)?;

    let mut list = Vec::new();
    for epoch in epochs_on_page(last_epoch.last_epoch, page_index, page_size) {
        call.check()?;
        let d = get_reward_deposit_history(&*ctx.storage(), epoch, &address)?;
        list.push(RewardHistoryEntry {
            epoch: epoch as i64,
            znn: d.znn.to_wire(),
            qsr: d.qsr.to_wire(),
        });
    }

    Ok(RewardHistoryList {
        count: last_epoch.last_epoch.wrapping_add(1),
        list,
    })
}
