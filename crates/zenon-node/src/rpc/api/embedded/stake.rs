//! `"embedded.stake"` JSON-RPC namespace (`rpc/api/embedded/stake.go`).

use std::sync::Arc;

use serde::{Deserialize, Deserializer, Serialize, Serializer};
use zenon_abi::definition::{
    get_stake_list_by_address, sort_stake_by_expiration_time, RewardDeposit,
};
use zenon_common::math::WireInt;

use zenon_chain::Chain;
use zenon_common::bytes::string_to_wire_int;
use zenon_common::params::ProtocolParams;
use zenon_common::types::{Address, Hash, STAKE_CONTRACT};

use crate::rpc::api::embedded::shared::{
    get_frontier_reward_by_page, get_uncollected_reward, RewardHistoryList,
};
use crate::rpc::api::errors::check_page_size;
use crate::rpc::api::utils::{
    get_frontier_context, get_range, ChainFrontier, ToWire, RPC_MAX_PAGE_SIZE,
};
use crate::rpc::server::{
    decode_arg, decode_params, RpcCallError, RpcContext, RpcService, ServiceBuilder,
};
use crate::zenon::Zenon;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StakeEntry {
    pub amount: WireInt,
    pub weighted_amount: WireInt,
    pub start_timestamp: i64,
    pub expiration_timestamp: i64,
    pub address: Address,
    pub id: Hash,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct StakeEntryMarshal {
    #[serde(default)]
    pub amount: String,
    #[serde(rename = "weightedAmount", default)]
    pub weighted_amount: String,
    #[serde(rename = "startTimestamp", default)]
    pub start_timestamp: i64,
    #[serde(rename = "expirationTimestamp", default)]
    pub expiration_timestamp: i64,
    #[serde(default)]
    pub address: Address,
    #[serde(default)]
    pub id: Hash,
}

impl Serialize for StakeEntry {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        StakeEntryMarshal {
            amount: self.amount.to_string(),
            weighted_amount: self.weighted_amount.to_string(),
            start_timestamp: self.start_timestamp,
            expiration_timestamp: self.expiration_timestamp,
            address: self.address,
            id: self.id,
        }
        .serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for StakeEntry {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let aux = StakeEntryMarshal::deserialize(deserializer)?;
        Ok(Self {
            amount: string_to_wire_int(&aux.amount),
            weighted_amount: string_to_wire_int(&aux.weighted_amount),
            start_timestamp: aux.start_timestamp,
            expiration_timestamp: aux.expiration_timestamp,
            address: aux.address,
            id: aux.id,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StakeList {
    pub total_amount: WireInt,
    pub total_weighted_amount: WireInt,
    pub count: usize,
    pub entries: Vec<StakeEntry>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct StakeListMarshal {
    #[serde(rename = "totalAmount", default)]
    pub total_amount: String,
    #[serde(rename = "totalWeightedAmount", default)]
    pub total_weighted_amount: String,
    #[serde(default)]
    pub count: usize,
    #[serde(rename = "list", default)]
    pub entries: Vec<StakeEntry>,
}

impl Serialize for StakeList {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        StakeListMarshal {
            total_amount: self.total_amount.to_string(),
            total_weighted_amount: self.total_weighted_amount.to_string(),
            count: self.count,
            entries: self.entries.clone(),
        }
        .serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for StakeList {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let aux = StakeListMarshal::deserialize(deserializer)?;
        Ok(Self {
            total_amount: string_to_wire_int(&aux.total_amount),
            total_weighted_amount: string_to_wire_int(&aux.total_weighted_amount),
            count: aux.count,
            entries: aux.entries,
        })
    }
}

/// Implements the `"embedded.stake"` JSON-RPC namespace.
#[derive(Clone)]
pub struct StakeApi {
    chain: Arc<Chain>,
    params: Arc<ProtocolParams>,
    /// The call being served.
    call: RpcContext,
}

impl StakeApi {
    pub fn new(z: &Arc<dyn Zenon>) -> Self {
        Self {
            chain: z.chain(),
            params: z.params(),
            call: RpcContext::default(),
        }
    }

    pub fn with_context(mut self, call: RpcContext) -> Self {
        self.call = call;
        self
    }

    pub fn get_uncollected_reward(&self, address: Address) -> Result<RewardDeposit, RpcCallError> {
        get_uncollected_reward(
            &*ChainFrontier::new(Arc::clone(&self.chain), Arc::clone(&self.params)),
            STAKE_CONTRACT,
            address,
        )
    }

    pub fn get_frontier_reward_by_page(
        &self,
        address: Address,
        page_index: u32,
        page_size: u32,
    ) -> Result<RewardHistoryList, RpcCallError> {
        check_page_size(page_size, RPC_MAX_PAGE_SIZE)?;
        get_frontier_reward_by_page(
            &self.call,
            &*ChainFrontier::new(Arc::clone(&self.chain), Arc::clone(&self.params)),
            STAKE_CONTRACT,
            address,
            page_index,
            page_size,
        )
    }

    pub fn get_entries_by_address(
        &self,
        address: Address,
        page_index: u32,
        page_size: u32,
    ) -> Result<StakeList, RpcCallError> {
        check_page_size(page_size, RPC_MAX_PAGE_SIZE)?;

        let (_, ctx) = get_frontier_context(&self.chain, &self.params, STAKE_CONTRACT)?;
        let (mut list, total, total_weighted) = get_stake_list_by_address(&*ctx.storage(), address)
            .map_err(RpcCallError::from_display)?;
        sort_stake_by_expiration_time(&mut list);

        let list_len = list.len();
        let (start, end) = get_range(page_index, page_size, list_len as u32);
        let entries = list[start..end]
            .iter()
            .map(|info| StakeEntry {
                amount: info.amount.to_wire(),
                weighted_amount: info.weighted_amount.to_wire(),
                start_timestamp: info.start_time,
                expiration_timestamp: info.expiration_time,
                address: info.stake_address,
                id: info.id,
            })
            .collect();

        Ok(StakeList {
            total_amount: total.to_wire(),
            total_weighted_amount: total_weighted.to_wire(),
            count: list_len,
            entries,
        })
    }
}

impl RpcService for StakeApi {
    fn register(&self, builder: &mut ServiceBuilder) {
        let api = self.clone();
        builder.method("getUncollectedReward", move |_ctx, params| {
            let args = decode_params(&params, 1, 1)?;
            let addr: Address = decode_arg(&args, 0)?;
            api.get_uncollected_reward(addr)
        });

        let api = self.clone();
        builder.method("getFrontierRewardByPage", move |ctx, params| {
            let args = decode_params(&params, 3, 3)?;
            let addr: Address = decode_arg(&args, 0)?;
            let page_index: u32 = decode_arg(&args, 1)?;
            let page_size: u32 = decode_arg(&args, 2)?;
            let api = api.clone().with_context(ctx);
            api.get_frontier_reward_by_page(addr, page_index, page_size)
        });

        let api = self.clone();
        builder.method("getEntriesByAddress", move |_ctx, params| {
            let args = decode_params(&params, 3, 3)?;
            let addr: Address = decode_arg(&args, 0)?;
            let page_index: u32 = decode_arg(&args, 1)?;
            let page_size: u32 = decode_arg(&args, 2)?;
            api.get_entries_by_address(addr, page_index, page_size)
        });
    }
}
