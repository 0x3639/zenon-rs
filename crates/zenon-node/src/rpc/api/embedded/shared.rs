//! Shared helpers and reward history types for embedded RPC namespaces (`rpc/api/embedded/shared.go`).

use std::sync::Arc;

use num_bigint::BigInt;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use zenon_abi::constants::PILLAR_NAME_LENGTH_MAX;
use zenon_abi::definition::{
    get_last_epoch_update, get_qsr_deposit, get_reward_deposit, get_reward_deposit_history,
    RewardDeposit,
};
use zenon_chain::store::Account;
use zenon_chain::Chain;
use zenon_common::bytes::string_to_big_int;
use zenon_common::params::ProtocolParams;
use zenon_common::types::Address;

use crate::rpc::api::errors::{err_name_param_too_long, err_page_size_param_too_big};
use crate::rpc::api::utils::{get_frontier_context, RPC_MAX_PAGE_SIZE};
use crate::rpc::server::RpcCallError;

/// Rejects a pillar name longer than `PILLAR_NAME_LENGTH_MAX` before any state read.
pub fn check_pillar_name(name: &str) -> Result<(), RpcCallError> {
    if name.len() > PILLAR_NAME_LENGTH_MAX {
        return Err(err_name_param_too_long().into());
    }
    Ok(())
}

pub fn get_deposited_qsr(
    chain: &Arc<dyn Chain>,
    params: &Arc<ProtocolParams>,
    contract: Address,
    address: Address,
) -> Result<BigInt, RpcCallError> {
    let (_, ctx) = get_frontier_context(chain, params, contract)?;
    let deposit = get_qsr_deposit(&*ctx.storage(), &address).map_err(RpcCallError::from_display)?;
    Ok(deposit.qsr)
}

pub fn get_uncollected_reward(
    chain: &Arc<dyn Chain>,
    params: &Arc<ProtocolParams>,
    contract: Address,
    address: Address,
) -> Result<RewardDeposit, RpcCallError> {
    let (_, ctx) = get_frontier_context(chain, params, contract)?;
    get_reward_deposit(&*ctx.storage(), &address).map_err(RpcCallError::from_display)
}

/// Reward earned by an address from one embedded contract during one epoch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RewardHistoryEntry {
    pub epoch: i64,
    pub znn: BigInt,
    pub qsr: BigInt,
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
            znn: string_to_big_int(&aux.znn),
            qsr: string_to_big_int(&aux.qsr),
        })
    }
}

/// Paginated list of per-epoch reward history (descending epoch order).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct RewardHistoryList {
    pub count: i64,
    pub list: Vec<RewardHistoryEntry>,
}

pub fn get_frontier_reward_by_page(
    chain: &Arc<dyn Chain>,
    params: &Arc<ProtocolParams>,
    contract: Address,
    address: Address,
    page_index: u32,
    page_size: u32,
) -> Result<RewardHistoryList, RpcCallError> {
    if page_size > RPC_MAX_PAGE_SIZE {
        return Err(err_page_size_param_too_big().into());
    }

    let (_, ctx) = get_frontier_context(chain, params, contract)?;
    let last_epoch = get_last_epoch_update(&*ctx.storage()).map_err(RpcCallError::from_display)?;

    let mut epoch = last_epoch.last_epoch - (page_index as i64) * (page_size as i64);
    let mut list = Vec::with_capacity(page_size as usize);

    for _ in 0..page_size {
        if epoch < 0 {
            break;
        }
        let d = get_reward_deposit_history(&*ctx.storage(), epoch as u64, &address)
            .map_err(RpcCallError::from_display)?;
        list.push(RewardHistoryEntry {
            epoch,
            znn: d.znn,
            qsr: d.qsr,
        });
        epoch -= 1;
    }

    Ok(RewardHistoryList {
        count: last_epoch.last_epoch + 1,
        list,
    })
}
