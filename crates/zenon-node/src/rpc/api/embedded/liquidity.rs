//! `"embedded.liquidity"` JSON-RPC namespace (`rpc/api/embedded/liquidity.go`).

use std::sync::Arc;

use serde::{Deserialize, Deserializer, Serialize, Serializer};
use zenon_abi::definition::{
    get_liquidity_info_with_params, get_liquidity_stake_list_by_address,
    get_security_info_variable_with_params, sort_liquidity_stake_by_expiration_time, LiquidityInfo,
    LiquidityStakeEntry, RewardDeposit, SecurityInfoVariable,
};
use zenon_common::math::WireInt;

use zenon_chain::Chain;
use zenon_common::bytes::string_to_wire_int;
use zenon_common::params::ProtocolParams;
use zenon_common::types::{Address, LIQUIDITY_CONTRACT};

use crate::rpc::api::embedded::shared::{
    get_frontier_reward_by_page, get_time_challenges, get_uncollected_reward, RewardHistoryList,
    TimeChallengesList,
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
pub struct LiquidityStakeList {
    pub total_amount: WireInt,
    pub total_weighted_amount: WireInt,
    pub count: usize,
    pub entries: Vec<LiquidityStakeEntry>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct LiquidityStakeListMarshal {
    #[serde(rename = "totalAmount", default)]
    pub total_amount: String,
    #[serde(rename = "totalWeightedAmount", default)]
    pub total_weighted_amount: String,
    #[serde(default)]
    pub count: usize,
    #[serde(rename = "list", default)]
    pub entries: Vec<LiquidityStakeEntry>,
}

impl Serialize for LiquidityStakeList {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        LiquidityStakeListMarshal {
            total_amount: self.total_amount.to_string(),
            total_weighted_amount: self.total_weighted_amount.to_string(),
            count: self.count,
            entries: self.entries.clone(),
        }
        .serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for LiquidityStakeList {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let aux = LiquidityStakeListMarshal::deserialize(deserializer)?;
        Ok(Self {
            total_amount: string_to_wire_int(&aux.total_amount),
            total_weighted_amount: string_to_wire_int(&aux.total_weighted_amount),
            count: aux.count,
            entries: aux.entries,
        })
    }
}

/// Implements the `"embedded.liquidity"` JSON-RPC namespace.
#[derive(Clone)]
pub struct LiquidityApi {
    chain: Arc<Chain>,
    params: Arc<ProtocolParams>,
    /// The call being served.
    call: RpcContext,
}

impl LiquidityApi {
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

    pub fn get_liquidity_info(&self) -> Result<LiquidityInfo, RpcCallError> {
        let (_, ctx) = get_frontier_context(&self.chain, &self.params, LIQUIDITY_CONTRACT)?;
        get_liquidity_info_with_params(&*ctx.storage(), &self.params)
            .map_err(RpcCallError::from_display)
    }

    pub fn get_security_info(&self) -> Result<SecurityInfoVariable, RpcCallError> {
        let (_, ctx) = get_frontier_context(&self.chain, &self.params, LIQUIDITY_CONTRACT)?;
        get_security_info_variable_with_params(&*ctx.storage(), &self.params)
            .map_err(RpcCallError::from_display)
    }

    pub fn get_liquidity_stake_entries_by_address(
        &self,
        address: Address,
        page_index: u32,
        page_size: u32,
    ) -> Result<LiquidityStakeList, RpcCallError> {
        check_page_size(page_size, RPC_MAX_PAGE_SIZE)?;
        let (_, ctx) = get_frontier_context(&self.chain, &self.params, LIQUIDITY_CONTRACT)?;
        let (mut list, total, total_weighted) =
            get_liquidity_stake_list_by_address(&*ctx.storage(), address)
                .map_err(RpcCallError::from_display)?;
        sort_liquidity_stake_by_expiration_time(&mut list);

        let list_len = list.len();
        let (start, end) = get_range(page_index, page_size, list_len as u32);
        Ok(LiquidityStakeList {
            total_amount: total.to_wire(),
            total_weighted_amount: total_weighted.to_wire(),
            count: list_len,
            entries: list[start..end].to_vec(),
        })
    }

    pub fn get_uncollected_reward(&self, address: Address) -> Result<RewardDeposit, RpcCallError> {
        get_uncollected_reward(
            &*ChainFrontier::new(Arc::clone(&self.chain), Arc::clone(&self.params)),
            LIQUIDITY_CONTRACT,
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
            LIQUIDITY_CONTRACT,
            address,
            page_index,
            page_size,
        )
    }

    pub fn get_time_challenges_info(&self) -> Result<TimeChallengesList, RpcCallError> {
        let (_, ctx) = get_frontier_context(&self.chain, &self.params, LIQUIDITY_CONTRACT)?;
        get_time_challenges(
            &*ctx.storage(),
            &[
                "NominateGuardians",
                "SetTokenTuple",
                "ChangeAdministrator",
                "SetAdditionalReward",
            ],
        )
    }
}

impl RpcService for LiquidityApi {
    fn register(&self, builder: &mut ServiceBuilder) {
        let api = self.clone();
        builder.method("getLiquidityInfo", move |_ctx, params| {
            decode_params(&params, 0, 0)?;
            api.get_liquidity_info()
        });

        let api = self.clone();
        builder.method("getSecurityInfo", move |_ctx, params| {
            decode_params(&params, 0, 0)?;
            api.get_security_info()
        });

        let api = self.clone();
        builder.method("getLiquidityStakeEntriesByAddress", move |_ctx, params| {
            let args = decode_params(&params, 3, 3)?;
            let addr: Address = decode_arg(&args, 0)?;
            let page_index: u32 = decode_arg(&args, 1)?;
            let page_size: u32 = decode_arg(&args, 2)?;
            api.get_liquidity_stake_entries_by_address(addr, page_index, page_size)
        });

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
        builder.method("getTimeChallengesInfo", move |_ctx, params| {
            decode_params(&params, 0, 0)?;
            api.get_time_challenges_info()
        });
    }
}
