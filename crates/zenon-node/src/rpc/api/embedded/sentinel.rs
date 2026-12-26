//! `"embedded.sentinel"` JSON-RPC namespace (`rpc/api/embedded/sentinel.go`).

use std::sync::Arc;

use serde::{Deserialize, Serialize};
use zenon_abi::definition::{
    get_all_sentinel_info, get_sentinel_info_by_owner, RewardDeposit,
    SentinelInfo as DefSentinelInfo,
};

use zenon_chain::Chain;
use zenon_common::params::ProtocolParams;
use zenon_common::types::{Address, SENTINEL_CONTRACT};
use zenon_nom::Momentum;
use zenon_vm::embedded::implementation::group_b::sentinel::get_sentinel_revoke_status;

use crate::rpc::api::embedded::shared::{
    get_deposited_qsr, get_frontier_reward_by_page, get_uncollected_reward, RewardHistoryList,
};
use crate::rpc::api::errors::check_page_size;
use crate::rpc::api::utils::{get_frontier_context, get_range, ChainFrontier, RPC_MAX_PAGE_SIZE};
use crate::rpc::server::{
    decode_arg, decode_params, RpcCallError, RpcContext, RpcService, ServiceBuilder,
};
use crate::zenon::Zenon;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SentinelInfo {
    pub owner: Address,
    #[serde(rename = "registrationTimestamp")]
    pub registration_timestamp: i64,
    #[serde(rename = "isRevocable")]
    pub can_be_revoked: bool,
    #[serde(rename = "revokeCooldown")]
    pub revoke_cooldown: i64,
    pub active: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct SentinelInfoList {
    pub count: usize,
    pub list: Vec<SentinelInfo>,
}

/// Implements the `"embedded.sentinel"` JSON-RPC namespace.
#[derive(Clone)]
pub struct SentinelApi {
    chain: Arc<Chain>,
    params: Arc<ProtocolParams>,
    /// The call being served.
    call: RpcContext,
}

impl SentinelApi {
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

    fn to_sentinel_info(&self, m: &Momentum, sentinel: &DefSentinelInfo) -> SentinelInfo {
        let (can_be_revoked, revoke_cooldown) =
            get_sentinel_revoke_status(sentinel.registration_timestamp, m, &self.params);
        SentinelInfo {
            owner: sentinel.owner,
            registration_timestamp: sentinel.registration_timestamp,
            can_be_revoked,
            revoke_cooldown,
            active: sentinel.revoke_timestamp == 0,
        }
    }

    pub fn get_by_owner(&self, owner: Address) -> Result<Option<SentinelInfo>, RpcCallError> {
        let (m, ctx) = get_frontier_context(&self.chain, &self.params, SENTINEL_CONTRACT)?;
        Ok(get_sentinel_info_by_owner(&*ctx.storage(), owner)
            .map_err(RpcCallError::from_display)?
            .map(|s| self.to_sentinel_info(&m, &s)))
    }

    pub fn get_all_active(
        &self,
        page_index: u32,
        page_size: u32,
    ) -> Result<SentinelInfoList, RpcCallError> {
        check_page_size(page_size, RPC_MAX_PAGE_SIZE)?;
        let (m, ctx) = get_frontier_context(&self.chain, &self.params, SENTINEL_CONTRACT)?;
        let raw_list =
            get_all_sentinel_info(&*ctx.storage()).map_err(RpcCallError::from_display)?;
        let list: Vec<SentinelInfo> = raw_list
            .iter()
            .filter(|raw| raw.revoke_timestamp == 0)
            .map(|raw| self.to_sentinel_info(&m, raw))
            .collect();
        let count = list.len();
        let (start, end) = get_range(page_index, page_size, count as u32);
        Ok(SentinelInfoList {
            count,
            list: list[start..end].to_vec(),
        })
    }

    pub fn get_deposited_qsr(&self, address: Address) -> Result<String, RpcCallError> {
        let amt = get_deposited_qsr(
            &*ChainFrontier::new(Arc::clone(&self.chain), Arc::clone(&self.params)),
            SENTINEL_CONTRACT,
            address,
        )?;
        Ok(amt.to_string())
    }

    pub fn get_uncollected_reward(&self, address: Address) -> Result<RewardDeposit, RpcCallError> {
        get_uncollected_reward(
            &*ChainFrontier::new(Arc::clone(&self.chain), Arc::clone(&self.params)),
            SENTINEL_CONTRACT,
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
            SENTINEL_CONTRACT,
            address,
            page_index,
            page_size,
        )
    }
}

impl RpcService for SentinelApi {
    fn register(&self, builder: &mut ServiceBuilder) {
        let api = self.clone();
        builder.method("getByOwner", move |_ctx, params| {
            let args = decode_params(&params, 1, 1)?;
            let owner: Address = decode_arg(&args, 0)?;
            api.get_by_owner(owner)
        });

        let api = self.clone();
        builder.method("getAllActive", move |_ctx, params| {
            let args = decode_params(&params, 2, 2)?;
            let page_index: u32 = decode_arg(&args, 0)?;
            let page_size: u32 = decode_arg(&args, 1)?;
            api.get_all_active(page_index, page_size)
        });

        let api = self.clone();
        builder.method("getDepositedQsr", move |_ctx, params| {
            let args = decode_params(&params, 1, 1)?;
            let addr: Address = decode_arg(&args, 0)?;
            api.get_deposited_qsr(addr)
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
    }
}
