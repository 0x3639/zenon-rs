//! `"embedded.pillar"` JSON-RPC namespace (`rpc/api/embedded/pillar.go`).

use std::cmp::Ordering;
use std::sync::Arc;

use serde::{Deserialize, Deserializer, Serialize, Serializer};
use zenon_abi::abi::GoString;
use zenon_abi::constants::{
    ERR_DATA_NON_EXISTENT, PILLAR_QSR_STAKE_BASE_AMOUNT, PILLAR_QSR_STAKE_INCREASE_AMOUNT,
};
use zenon_abi::definition::{
    get_delegation_info, get_last_epoch_update, get_pillar_epoch_history_list, get_pillar_info,
    get_pillars_list, DefinitionError, PillarEpochHistory, RewardDeposit, ANY_PILLAR_TYPE,
    NORMAL_PILLAR_TYPE,
};
use zenon_common::math::{WireInt, I512};

use zenon_chain::Chain;
use zenon_common::bytes::string_to_wire_int;
use zenon_common::params::ProtocolParams;
use zenon_common::types::{Address, PILLAR_CONTRACT, ZNN_TOKEN_STANDARD};
use zenon_vm::embedded::implementation::group_b::pillars::pillar_get_revoke_status;

use crate::rpc::api::embedded::consensus_cache::{new_consensus_cache, ConsensusCache};
use crate::rpc::api::embedded::shared::{
    check_pillar_name, get_deposited_qsr, get_frontier_reward_by_page, get_uncollected_reward,
    RewardHistoryList,
};
use crate::rpc::api::errors::err_page_size_param_too_big;
use crate::rpc::api::utils::{get_range, ChainFrontier, FrontierSource, ToWire, RPC_MAX_PAGE_SIZE};
use crate::rpc::server::{check_max_args, decode_arg, RpcCallError, RpcService, ServiceBuilder};
use crate::zenon::Zenon;

pub const PILLAR_ACTIVE: u8 = 1;
pub const PILLAR_INACTIVE: u8 = 2;

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct PillarStats {
    #[serde(rename = "producedMomentums")]
    pub produced_momentums: u64,
    #[serde(rename = "expectedMomentums")]
    pub expected_momentums: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PillarInfo {
    pub name: String,
    pub rank: usize,
    pub pillar_type: u8,
    pub stake_address: Address,
    pub block_producing_address: Address,
    pub reward_withdraw_address: Address,
    pub can_be_revoked: bool,
    pub revoke_cooldown: i64,
    pub revoke_time: i64,
    pub give_momentum_reward_percentage: u8,
    pub give_delegate_reward_percentage: u8,
    pub current_stats: PillarStats,
    pub weight: WireInt,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct PillarInfoMarshal {
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub rank: usize,
    #[serde(rename = "type", default)]
    pub pillar_type: u8,
    #[serde(rename = "ownerAddress", default)]
    pub stake_address: Address,
    #[serde(rename = "producerAddress", default)]
    pub block_producing_address: Address,
    #[serde(rename = "withdrawAddress", default)]
    pub reward_withdraw_address: Address,
    #[serde(rename = "isRevocable", default)]
    pub can_be_revoked: bool,
    #[serde(rename = "revokeCooldown", default)]
    pub revoke_cooldown: i64,
    #[serde(rename = "revokeTimestamp", default)]
    pub revoke_time: i64,
    #[serde(rename = "giveMomentumRewardPercentage", default)]
    pub give_momentum_reward_percentage: u8,
    #[serde(rename = "giveDelegateRewardPercentage", default)]
    pub give_delegate_reward_percentage: u8,
    #[serde(rename = "currentStats", default)]
    pub current_stats: PillarStats,
    #[serde(default)]
    pub weight: String,
}

impl PillarInfo {
    pub fn to_marshal(&self) -> PillarInfoMarshal {
        PillarInfoMarshal {
            name: self.name.clone(),
            rank: self.rank,
            pillar_type: self.pillar_type,
            stake_address: self.stake_address,
            block_producing_address: self.block_producing_address,
            reward_withdraw_address: self.reward_withdraw_address,
            can_be_revoked: self.can_be_revoked,
            revoke_cooldown: self.revoke_cooldown,
            revoke_time: self.revoke_time,
            give_momentum_reward_percentage: self.give_momentum_reward_percentage,
            give_delegate_reward_percentage: self.give_delegate_reward_percentage,
            current_stats: self.current_stats.clone(),
            weight: self.weight.to_string(),
        }
    }
}

impl Serialize for PillarInfo {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        self.to_marshal().serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for PillarInfo {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let aux = PillarInfoMarshal::deserialize(deserializer)?;
        Ok(Self {
            name: aux.name,
            rank: aux.rank,
            pillar_type: aux.pillar_type,
            stake_address: aux.stake_address,
            block_producing_address: aux.block_producing_address,
            reward_withdraw_address: aux.reward_withdraw_address,
            can_be_revoked: aux.can_be_revoked,
            revoke_cooldown: aux.revoke_cooldown,
            revoke_time: aux.revoke_time,
            give_momentum_reward_percentage: aux.give_momentum_reward_percentage,
            give_delegate_reward_percentage: aux.give_delegate_reward_percentage,
            current_stats: aux.current_stats,
            weight: string_to_wire_int(&aux.weight),
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct PillarInfoList {
    pub count: u32,
    pub list: Vec<PillarInfo>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GetDelegatedPillarResponse {
    pub name: String,
    pub node_status: u8,
    pub balance: WireInt,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct GetDelegatedPillarResponseMarshal {
    #[serde(default)]
    pub name: String,
    #[serde(rename = "status", default)]
    pub node_status: u8,
    #[serde(rename = "weight", default)]
    pub balance: String,
}

impl Serialize for GetDelegatedPillarResponse {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        GetDelegatedPillarResponseMarshal {
            name: self.name.clone(),
            node_status: self.node_status,
            balance: self.balance.to_string(),
        }
        .serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for GetDelegatedPillarResponse {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let aux = GetDelegatedPillarResponseMarshal::deserialize(deserializer)?;
        Ok(Self {
            name: aux.name,
            node_status: aux.node_status,
            balance: string_to_wire_int(&aux.balance),
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct PillarEpochHistoryList {
    pub count: i64,
    pub list: Vec<PillarEpochHistory>,
}

/// Implements the `"embedded.pillar"` JSON-RPC namespace.
#[derive(Clone)]
pub struct PillarApi {
    chain: Arc<Chain>,
    params: Arc<ProtocolParams>,
    source: Arc<dyn FrontierSource>,
    consensus_cache: Arc<dyn ConsensusCache>,
}

impl PillarApi {
    pub fn new(z: &Arc<dyn Zenon>, testing: bool) -> Self {
        Self {
            chain: z.chain(),
            params: z.params(),
            source: ChainFrontier::new(z.chain(), z.params()),
            consensus_cache: new_consensus_cache(z, testing),
        }
    }

    #[cfg(test)]
    pub(super) fn from_source(
        chain: Arc<Chain>,
        params: Arc<ProtocolParams>,
        source: Arc<dyn FrontierSource>,
    ) -> Self {
        struct EmptyCache;
        impl ConsensusCache for EmptyCache {
            fn get(
                &self,
            ) -> Option<Arc<crate::rpc::api::embedded::consensus_cache::ConsensusCacheSnapshot>>
            {
                None
            }
        }
        Self {
            chain,
            params,
            source,
            consensus_cache: Arc::new(EmptyCache),
        }
    }

    pub fn get_deposited_qsr(&self, address: Address) -> Result<String, RpcCallError> {
        let amt = get_deposited_qsr(&*self.source, PILLAR_CONTRACT, address)?;
        Ok(amt.to_string())
    }

    pub fn get_uncollected_reward(&self, address: Address) -> Result<RewardDeposit, RpcCallError> {
        get_uncollected_reward(&*self.source, PILLAR_CONTRACT, address)
    }

    pub fn get_frontier_reward_by_page(
        &self,
        address: Address,
        page_index: u32,
        page_size: u32,
    ) -> Result<RewardHistoryList, RpcCallError> {
        if page_size > RPC_MAX_PAGE_SIZE {
            return Err(err_page_size_param_too_big().into());
        }
        get_frontier_reward_by_page(
            &*self.source,
            PILLAR_CONTRACT,
            address,
            page_index,
            page_size,
        )
    }

    pub fn get_qsr_registration_cost(&self) -> Result<String, RpcCallError> {
        let (_, ctx) = self.source.frontier_context(PILLAR_CONTRACT)?;
        // `implementation.GetQsrCostForNextPillar`: base + increase * active normal pillars.
        let pillars = get_pillars_list(&*ctx.storage(), true, NORMAL_PILLAR_TYPE)
            .map_err(RpcCallError::from_display)?;
        let cost = PILLAR_QSR_STAKE_INCREASE_AMOUNT
            .checked_mul_u64(pillars.len() as u64)
            .and_then(|increase| PILLAR_QSR_STAKE_BASE_AMOUNT.checked_add(increase))
            .ok_or_else(|| RpcCallError::default_code("pillar qsr cost overflow"))?;
        Ok(cost.to_string())
    }

    pub fn get_all(&self, page_index: u32, page_size: u32) -> Result<PillarInfoList, RpcCallError> {
        if page_size > RPC_MAX_PAGE_SIZE {
            return Err(err_page_size_param_too_big().into());
        }

        let (m, ctx) = self.source.frontier_context(PILLAR_CONTRACT)?;
        let candidate_list = get_pillars_list(&*ctx.storage(), true, ANY_PILLAR_TYPE)
            .map_err(RpcCallError::from_display)?;

        let mut target_list: Vec<PillarInfo> = candidate_list
            .iter()
            .map(|pillar| {
                let (can_be_revoked, revoke_cooldown) =
                    pillar_get_revoke_status(pillar, &m, &self.params);
                PillarInfo {
                    name: pillar.name.to_string_lossy().into_owned(),
                    rank: 0,
                    pillar_type: pillar.pillar_type,
                    stake_address: pillar.stake_address,
                    block_producing_address: pillar.block_producing_address,
                    reward_withdraw_address: pillar.reward_withdraw_address,
                    revoke_time: pillar.revoke_time,
                    give_momentum_reward_percentage: pillar.give_block_reward_percentage,
                    give_delegate_reward_percentage: pillar.give_delegate_reward_percentage,
                    can_be_revoked,
                    revoke_cooldown,
                    current_stats: PillarStats::default(),
                    weight: WireInt::ZERO,
                }
            })
            .collect();

        let snapshot = self.consensus_cache.get();
        if let Some(ref snap) = snapshot {
            for pillar in &mut target_list {
                pillar.weight = snap
                    .weights
                    .get(&pillar.name)
                    .map_or(WireInt::ZERO, ToWire::to_wire);
            }
        }
        if let Some(stats) = snapshot.as_ref().and_then(|s| s.current_stats.as_ref()) {
            for pillar in &mut target_list {
                if let Some(ps) = stats.pillars.get(&pillar.name) {
                    pillar.current_stats.produced_momentums = ps.block_num;
                    pillar.current_stats.expected_momentums = ps.expected_block_num;
                }
            }
        }

        // Descending weight, ties broken by ascending name.
        target_list.sort_by(|a, b| match b.weight.cmp(&a.weight) {
            Ordering::Equal => a.name.cmp(&b.name),
            ord => ord,
        });
        for (i, p) in target_list.iter_mut().enumerate() {
            p.rank = i;
        }

        let total = target_list.len() as u32;
        let (start, end) = get_range(page_index, page_size, total);
        Ok(PillarInfoList {
            count: total,
            list: target_list[start..end].to_vec(),
        })
    }

    pub fn get_by_owner(&self, stake_address: Address) -> Result<Vec<PillarInfo>, RpcCallError> {
        let list = self.get_all(0, RPC_MAX_PAGE_SIZE)?;
        Ok(list
            .list
            .into_iter()
            .filter(|p| p.stake_address == stake_address)
            .collect())
    }

    pub fn get_by_name(&self, name: &str) -> Result<Option<PillarInfo>, RpcCallError> {
        let list = self.get_all(0, RPC_MAX_PAGE_SIZE)?;
        Ok(list.list.into_iter().find(|p| p.name == name))
    }

    pub fn check_name_availability(&self, name: &str) -> Result<bool, RpcCallError> {
        let (_, ctx) = self.source.frontier_context(PILLAR_CONTRACT)?;
        let pillars = get_pillars_list(&*ctx.storage(), false, ANY_PILLAR_TYPE)
            .map_err(RpcCallError::from_display)?;
        Ok(!pillars.iter().any(|p| p.name == name))
    }

    pub fn get_delegated_pillar(
        &self,
        addr: Address,
    ) -> Result<Option<GetDelegatedPillarResponse>, RpcCallError> {
        let (_, ctx) = self.source.frontier_context(PILLAR_CONTRACT)?;
        let delegation_info = match get_delegation_info(&*ctx.storage(), addr) {
            Ok(info) => info,
            Err(DefinitionError::Vm(ERR_DATA_NON_EXISTENT)) => return Ok(None),
            Err(e) => return Err(RpcCallError::from_display(e)),
        };

        let store = self
            .chain
            .get_frontier_momentum_store()
            .ok_or_else(|| RpcCallError::default_code("frontier momentum store is unavailable"))?;
        let balance = store
            .account_store(addr)
            .get_balance(ZNN_TOKEN_STANDARD)
            .map_err(RpcCallError::from_display)?;

        let status = match get_pillar_info(&*ctx.storage(), delegation_info.name.as_bytes()) {
            Ok(pillar) => {
                if pillar.revoke_time == 0 {
                    PILLAR_ACTIVE
                } else {
                    PILLAR_INACTIVE
                }
            }
            Err(DefinitionError::Vm(ERR_DATA_NON_EXISTENT)) => PILLAR_INACTIVE,
            Err(e) => return Err(RpcCallError::from_display(e)),
        };

        Ok(Some(GetDelegatedPillarResponse {
            name: delegation_info.name.to_string_lossy().into_owned(),
            node_status: status,
            balance: balance.to_wire(),
        }))
    }

    pub fn get_pillar_epoch_history(
        &self,
        pillar_name: &str,
        page_index: u32,
        page_size: u32,
    ) -> Result<PillarEpochHistoryList, RpcCallError> {
        if page_size > RPC_MAX_PAGE_SIZE {
            return Err(err_page_size_param_too_big().into());
        }
        check_pillar_name(pillar_name)?;

        let (_, ctx) = self.source.frontier_context(PILLAR_CONTRACT)?;
        let last_epoch =
            get_last_epoch_update(&*ctx.storage()).map_err(RpcCallError::from_display)?;

        let mut epoch = last_epoch.last_epoch - (page_index as i64) * (page_size as i64);
        let mut list = Vec::with_capacity(page_size as usize);

        for _ in 0..page_size {
            if epoch < 0 {
                break;
            }
            let pillars = get_pillar_epoch_history_list(&*ctx.storage(), epoch as u64)
                .map_err(RpcCallError::from_display)?;
            if let Some(found) = pillars
                .into_iter()
                .find(|p| p.name.as_bytes() == pillar_name.as_bytes())
            {
                list.push(found);
            } else {
                list.push(PillarEpochHistory {
                    name: GoString::from(pillar_name),
                    epoch: epoch as u64,
                    give_delegate_reward_percentage: 0,
                    give_block_reward_percentage: 0,
                    produced_block_num: 0,
                    expected_block_num: 0,
                    weight: I512::ZERO,
                });
            }
            epoch -= 1;
        }

        Ok(PillarEpochHistoryList {
            count: last_epoch.last_epoch + 1,
            list,
        })
    }

    pub fn get_pillars_history_by_epoch(
        &self,
        epoch: u64,
        page_index: u32,
        page_size: u32,
    ) -> Result<PillarEpochHistoryList, RpcCallError> {
        if page_size > RPC_MAX_PAGE_SIZE {
            return Err(err_page_size_param_too_big().into());
        }

        let (_, ctx) = self.source.frontier_context(PILLAR_CONTRACT)?;
        let pillars = get_pillar_epoch_history_list(&*ctx.storage(), epoch)
            .map_err(RpcCallError::from_display)?;
        let count = pillars.len() as i64;
        let (start, end) = get_range(page_index, page_size, pillars.len() as u32);
        Ok(PillarEpochHistoryList {
            count,
            list: pillars[start..end].to_vec(),
        })
    }
}

impl RpcService for PillarApi {
    fn register(&self, builder: &mut ServiceBuilder) {
        let api = self.clone();
        builder.method_inline("getDepositedQsr", move |_ctx, args| {
            check_max_args(&args, 1)?;
            let addr: Address = decode_arg(&args, 0)?;
            Ok(serde_json::to_value(api.get_deposited_qsr(addr)?)?)
        });

        let api = self.clone();
        builder.method_inline("getUncollectedReward", move |_ctx, args| {
            check_max_args(&args, 1)?;
            let addr: Address = decode_arg(&args, 0)?;
            Ok(serde_json::to_value(api.get_uncollected_reward(addr)?)?)
        });

        let api = self.clone();
        builder.method_inline("getFrontierRewardByPage", move |_ctx, args| {
            check_max_args(&args, 3)?;
            let addr: Address = decode_arg(&args, 0)?;
            let page_index: u32 = decode_arg(&args, 1)?;
            let page_size: u32 = decode_arg(&args, 2)?;
            Ok(serde_json::to_value(api.get_frontier_reward_by_page(
                addr, page_index, page_size,
            )?)?)
        });

        let api = self.clone();
        builder.method_inline("getQsrRegistrationCost", move |_ctx, args| {
            check_max_args(&args, 0)?;
            Ok(serde_json::to_value(api.get_qsr_registration_cost()?)?)
        });

        let api = self.clone();
        builder.method_inline("getAll", move |_ctx, args| {
            check_max_args(&args, 2)?;
            let page_index: u32 = decode_arg(&args, 0)?;
            let page_size: u32 = decode_arg(&args, 1)?;
            Ok(serde_json::to_value(api.get_all(page_index, page_size)?)?)
        });

        let api = self.clone();
        builder.method_inline("getByOwner", move |_ctx, args| {
            check_max_args(&args, 1)?;
            let addr: Address = decode_arg(&args, 0)?;
            Ok(serde_json::to_value(api.get_by_owner(addr)?)?)
        });

        let api = self.clone();
        builder.method_inline("getByName", move |_ctx, args| {
            check_max_args(&args, 1)?;
            let name: String = decode_arg(&args, 0)?;
            Ok(serde_json::to_value(api.get_by_name(&name)?)?)
        });

        let api = self.clone();
        builder.method_inline("checkNameAvailability", move |_ctx, args| {
            check_max_args(&args, 1)?;
            let name: String = decode_arg(&args, 0)?;
            Ok(serde_json::to_value(api.check_name_availability(&name)?)?)
        });

        let api = self.clone();
        builder.method_inline("getDelegatedPillar", move |_ctx, args| {
            check_max_args(&args, 1)?;
            let addr: Address = decode_arg(&args, 0)?;
            Ok(serde_json::to_value(api.get_delegated_pillar(addr)?)?)
        });

        let api = self.clone();
        builder.method_inline("getPillarEpochHistory", move |_ctx, args| {
            check_max_args(&args, 3)?;
            let name: String = decode_arg(&args, 0)?;
            let page_index: u32 = decode_arg(&args, 1)?;
            let page_size: u32 = decode_arg(&args, 2)?;
            Ok(serde_json::to_value(
                api.get_pillar_epoch_history(&name, page_index, page_size)?,
            )?)
        });

        let api = self.clone();
        builder.method_inline("getPillarsHistoryByEpoch", move |_ctx, args| {
            check_max_args(&args, 3)?;
            let epoch: u64 = decode_arg(&args, 0)?;
            let page_index: u32 = decode_arg(&args, 1)?;
            let page_size: u32 = decode_arg(&args, 2)?;
            Ok(serde_json::to_value(api.get_pillars_history_by_epoch(
                epoch, page_index, page_size,
            )?)?)
        });
    }
}
