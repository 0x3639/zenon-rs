//! `"embedded.pillar"` JSON-RPC namespace (`rpc/api/embedded/pillar.go`).

use std::cmp::Reverse;
use std::collections::HashMap;
use std::sync::Arc;

use serde::{Deserialize, Deserializer, Serialize, Serializer};
use zenon_abi::abi::GoString;
use zenon_abi::constants::{
    ERR_DATA_NON_EXISTENT, PILLAR_QSR_STAKE_BASE_AMOUNT, PILLAR_QSR_STAKE_INCREASE_AMOUNT,
};
use zenon_abi::definition::{
    get_delegation_info, get_last_epoch_update, get_pillar_epoch_history, get_pillar_info,
    get_pillars_list, DefinitionError, Listing, PillarEpochHistory, RewardDeposit,
    NORMAL_PILLAR_TYPE,
};
use zenon_common::math::{WireInt, I512};

use zenon_common::bytes::string_to_wire_int;
use zenon_common::params::ProtocolParams;
use zenon_common::sync::{Condvar, Mutex};
use zenon_common::types::{Address, HashHeight, PILLAR_CONTRACT, ZNN_TOKEN_STANDARD};
use zenon_consensus::{Consensus, ConsensusError, EpochStats};
use zenon_nom::Momentum;
use zenon_vm::embedded::implementation::group_b::pillars::pillar_get_revoke_status;

use crate::rpc::api::embedded::shared::{
    check_pillar_name, epochs_on_page, get_deposited_qsr, get_frontier_reward_by_page,
    get_uncollected_reward, RewardHistoryList,
};
use crate::rpc::api::errors::check_page_size;
use crate::rpc::api::oversized::WAIT_SLICE;
use crate::rpc::api::utils::{
    get_range, ChainFrontier, FrontierContext, FrontierSource, ToWire, RPC_MAX_PAGE_SIZE,
};
use crate::rpc::server::{
    decode_arg, decode_params, RpcCallError, RpcContext, RpcService, ServiceBuilder,
};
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
    pub name: GoString,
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
    pub name: GoString,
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
    pub name: GoString,
    pub node_status: u8,
    pub balance: WireInt,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct GetDelegatedPillarResponseMarshal {
    #[serde(default)]
    pub name: GoString,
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

/// Every active pillar, heaviest first, then by name.
type Ranking = Arc<[PillarInfo]>;

/// The delegated weight of each pillar, by name.
type Weights = Arc<HashMap<String, I512>>;

/// The statistics of the epoch that a frontier belongs to.
type FrontierStats = Option<Arc<EpochStats>>;

/// What was computed at the frontier that was asked for last.
#[derive(Default)]
struct PerFrontier<T> {
    last: Mutex<(HashHeight, Arc<Shared<T>>)>,
}

/// A value that one of those who ask for it computes for all.
struct Shared<T> {
    stage: Mutex<Stage<T>>,
    settled: Condvar,
}

impl<T> Default for Shared<T> {
    fn default() -> Self {
        Self {
            stage: Mutex::new(Stage::Unknown),
            settled: Condvar::new(),
        }
    }
}

enum Stage<T> {
    Unknown,
    BeingComputed,
    Known(T),
}

/// Wakes those who wait for a computation on every path out of it, a panic included. If it had no
/// result, one of them computes.
struct Landing<'a, T>(&'a Shared<T>);

impl<T> Drop for Landing<'_, T> {
    fn drop(&mut self) {
        let mut stage = self.0.stage.lock();
        if matches!(*stage, Stage::BeingComputed) {
            *stage = Stage::Unknown;
        }
        drop(stage);
        self.0.settled.notify_all();
    }
}

impl<T: Clone> PerFrontier<T> {
    /// Everybody who asks at one frontier shares one computation, and waits for it if need be. The
    /// wait of `call` ends when nobody can read its reply anymore.
    fn get(
        &self,
        call: &RpcContext,
        frontier: HashHeight,
        compute: impl FnOnce() -> Result<T, RpcCallError>,
    ) -> Result<T, RpcCallError> {
        let shared = {
            let mut last = self.last.lock();
            if last.0 != frontier {
                *last = (frontier, Arc::default());
            }
            Arc::clone(&last.1)
        };
        let mut stage = shared.stage.lock();
        loop {
            match &*stage {
                Stage::Unknown => break,
                Stage::BeingComputed => {}
                Stage::Known(known) => return Ok(known.clone()),
            }
            call.check_reader()?;
            shared.settled.wait_for(&mut stage, WAIT_SLICE);
        }
        *stage = Stage::BeingComputed;
        drop(stage);

        let _landing = Landing(&shared);
        let computed = compute()?;
        *shared.stage.lock() = Stage::Known(computed.clone());
        Ok(computed)
    }
}

/// Implements the `"embedded.pillar"` JSON-RPC namespace.
#[derive(Clone)]
pub struct PillarApi {
    consensus: Arc<dyn Consensus>,
    params: Arc<ProtocolParams>,
    source: Arc<dyn FrontierSource>,
    rankings: Arc<PerFrontier<Ranking>>,
    weights: Arc<PerFrontier<Weights>>,
    stats: Arc<PerFrontier<FrontierStats>>,
    /// The call being served.
    call: RpcContext,
}

impl PillarApi {
    pub fn new(z: &Arc<dyn Zenon>) -> Self {
        Self::from_source(z, ChainFrontier::new(z.chain(), z.params()))
    }

    pub(in crate::rpc::api) fn from_source(
        z: &Arc<dyn Zenon>,
        source: Arc<dyn FrontierSource>,
    ) -> Self {
        Self {
            consensus: z.consensus(),
            params: z.params(),
            source,
            rankings: Arc::default(),
            weights: Arc::default(),
            stats: Arc::default(),
            call: RpcContext::default(),
        }
    }

    pub fn with_context(mut self, call: RpcContext) -> Self {
        self.call = call;
        self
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
        check_page_size(page_size, RPC_MAX_PAGE_SIZE)?;
        get_frontier_reward_by_page(
            &self.call,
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

    /// The ranking at the frontier, with what the pool is about to change.
    fn ranking(&self) -> Result<Ranking, RpcCallError> {
        match self.source.committed_context(PILLAR_CONTRACT)? {
            Some((frontier, ctx)) => self.rankings.get(&self.call, frontier.identifier(), || {
                self.rank(&frontier, &ctx)
            }),
            None => {
                let (frontier, ctx) = self.source.frontier_context(PILLAR_CONTRACT)?;
                self.rank(&frontier, &ctx)
            }
        }
    }

    /// What the consensus says about `frontier`, or nothing if it cannot tell. Only an answer is
    /// kept, as in go-zenon-v1: whoever asks after a failure asks the consensus again.
    fn ask<T: Clone + Default>(
        &self,
        kept: &PerFrontier<T>,
        frontier: HashHeight,
        consensus: impl FnOnce() -> Result<T, ConsensusError>,
    ) -> Result<T, RpcCallError> {
        let mut failed = false;
        let answer = kept.get(&self.call, frontier, || {
            consensus().map_err(|e| {
                failed = true;
                RpcCallError::from_display(e)
            })
        });
        match answer {
            Err(_) if failed => Ok(T::default()),
            answer => answer,
        }
    }

    /// The consensus takes longer than the rest and does not depend on the pool, so its answers
    /// are shared even where a ranking is not.
    fn rank(&self, frontier: &Momentum, ctx: &FrontierContext) -> Result<Ranking, RpcCallError> {
        let at = frontier.identifier();
        let store = ctx.consensus_store();
        let consensus = self.consensus.fixed_pillar_reader_for_store(Some(store));
        let weights = self.ask(&self.weights, at, || {
            consensus.get_pillar_weights().map(Arc::new)
        })?;
        let stats = self.ask(&self.stats, at, || {
            let epoch = consensus.epoch_ticker().to_tick(frontier.timestamp_time());
            Ok(consensus.epoch_stats(epoch)?.map(Arc::new))
        })?;

        let mut pillars: Vec<PillarInfo> = Listing::pillars()
            .collect(&*ctx.storage())?
            .into_iter()
            .filter(|pillar| pillar.revoke_time == 0)
            .map(|pillar| {
                let name = pillar.name.to_string_lossy();
                let weight = weights
                    .get(name.as_ref())
                    .map_or(WireInt::ZERO, ToWire::to_wire);
                let current_stats = stats
                    .as_ref()
                    .and_then(|s| s.pillars.get(name.as_ref()))
                    .map_or_else(PillarStats::default, |ps| PillarStats {
                        produced_momentums: ps.block_num,
                        expected_momentums: ps.expected_block_num,
                    });
                let (can_be_revoked, revoke_cooldown) =
                    pillar_get_revoke_status(&pillar, frontier, &self.params);
                PillarInfo {
                    name: pillar.name,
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
                    current_stats,
                    weight,
                }
            })
            .collect();

        pillars.sort_by(|a, b| (Reverse(&a.weight), &a.name).cmp(&(Reverse(&b.weight), &b.name)));
        for (rank, pillar) in pillars.iter_mut().enumerate() {
            pillar.rank = rank;
        }
        Ok(pillars.into())
    }

    pub fn get_all(&self, page_index: u32, page_size: u32) -> Result<PillarInfoList, RpcCallError> {
        check_page_size(page_size, RPC_MAX_PAGE_SIZE)?;
        let pillars = self.ranking()?;
        let total = pillars.len() as u32;
        let (start, end) = get_range(page_index, page_size, total);
        Ok(PillarInfoList {
            count: total,
            list: pillars[start..end].to_vec(),
        })
    }

    pub fn get_by_owner(&self, stake_address: Address) -> Result<Vec<PillarInfo>, RpcCallError> {
        Ok(self
            .ranking()?
            .iter()
            .filter(|p| p.stake_address == stake_address)
            .cloned()
            .collect())
    }

    pub fn get_by_name(&self, name: &str) -> Result<Option<PillarInfo>, RpcCallError> {
        Ok(self.ranking()?.iter().find(|p| p.name == name).cloned())
    }

    pub fn check_name_availability(&self, name: &str) -> Result<bool, RpcCallError> {
        let (_, ctx) = self.source.frontier_context(PILLAR_CONTRACT)?;
        match get_pillar_info(&*ctx.storage(), name) {
            Ok(_) => Ok(false),
            Err(DefinitionError::Vm(ERR_DATA_NON_EXISTENT)) => Ok(true),
            Err(e) => Err(e.into()),
        }
    }

    pub fn get_delegated_pillar(
        &self,
        addr: Address,
    ) -> Result<Option<GetDelegatedPillarResponse>, RpcCallError> {
        let (_, ctx) = self.source.frontier_context(PILLAR_CONTRACT)?;
        let delegation_info = match get_delegation_info(&*ctx.storage(), addr) {
            Ok(info) => info,
            Err(DefinitionError::Vm(ERR_DATA_NON_EXISTENT)) => return Ok(None),
            Err(e) => return Err(e.into()),
        };
        // Undelegating leaves an empty name behind.
        if delegation_info.name.is_empty() {
            return Ok(None);
        }

        let balance = ctx
            .confirmed_account(addr)
            .get_balance(ZNN_TOKEN_STANDARD)
            .map_err(RpcCallError::from_display)?;

        let status = match get_pillar_info(&*ctx.storage(), delegation_info.name.as_bytes()) {
            Ok(pillar) if pillar.revoke_time == 0 => PILLAR_ACTIVE,
            _ => PILLAR_INACTIVE,
        };

        Ok(Some(GetDelegatedPillarResponse {
            name: delegation_info.name,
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
        check_page_size(page_size, RPC_MAX_PAGE_SIZE)?;
        check_pillar_name(pillar_name)?;
        self.call.check()?;

        let (_, ctx) = self.source.frontier_context(PILLAR_CONTRACT)?;
        let last_epoch =
            get_last_epoch_update(&*ctx.storage()).map_err(RpcCallError::from_display)?;

        let mut list = Vec::new();
        for epoch in epochs_on_page(last_epoch.last_epoch, page_index, page_size) {
            self.call.check()?;
            let record = get_pillar_epoch_history(&*ctx.storage(), epoch, pillar_name)?;
            list.push(record.unwrap_or_else(|| PillarEpochHistory {
                name: GoString::from(pillar_name),
                epoch,
                give_delegate_reward_percentage: 0,
                give_block_reward_percentage: 0,
                produced_block_num: 0,
                expected_block_num: 0,
                weight: I512::ZERO,
            }));
        }

        Ok(PillarEpochHistoryList {
            count: last_epoch.last_epoch.wrapping_add(1),
            list,
        })
    }

    pub fn get_pillars_history_by_epoch(
        &self,
        epoch: u64,
        page_index: u32,
        page_size: u32,
    ) -> Result<PillarEpochHistoryList, RpcCallError> {
        check_page_size(page_size, RPC_MAX_PAGE_SIZE)?;
        self.call.check()?;

        let (_, ctx) = self.source.frontier_context(PILLAR_CONTRACT)?;
        let pillars =
            Listing::pillar_history(epoch).collect_while(&*ctx.storage(), || self.call.check())?;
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

        let api = self.clone();
        builder.method("getQsrRegistrationCost", move |_ctx, params| {
            decode_params(&params, 0, 0)?;
            api.get_qsr_registration_cost()
        });

        let api = self.clone();
        builder.method("getAll", move |ctx, params| {
            let args = decode_params(&params, 2, 2)?;
            let page_index: u32 = decode_arg(&args, 0)?;
            let page_size: u32 = decode_arg(&args, 1)?;
            let api = api.clone().with_context(ctx);
            api.get_all(page_index, page_size)
        });

        let api = self.clone();
        builder.method("getByOwner", move |ctx, params| {
            let args = decode_params(&params, 1, 1)?;
            let addr: Address = decode_arg(&args, 0)?;
            api.clone().with_context(ctx).get_by_owner(addr)
        });

        let api = self.clone();
        builder.method("getByName", move |ctx, params| {
            let args = decode_params(&params, 1, 1)?;
            let name: String = decode_arg(&args, 0)?;
            api.clone().with_context(ctx).get_by_name(&name)
        });

        let api = self.clone();
        builder.method("checkNameAvailability", move |_ctx, params| {
            let args = decode_params(&params, 1, 1)?;
            let name: String = decode_arg(&args, 0)?;
            api.check_name_availability(&name)
        });

        let api = self.clone();
        builder.method("getDelegatedPillar", move |_ctx, params| {
            let args = decode_params(&params, 1, 1)?;
            let addr: Address = decode_arg(&args, 0)?;
            api.get_delegated_pillar(addr)
        });

        let api = self.clone();
        builder.method("getPillarEpochHistory", move |ctx, params| {
            let args = decode_params(&params, 3, 3)?;
            let name: String = decode_arg(&args, 0)?;
            let page_index: u32 = decode_arg(&args, 1)?;
            let page_size: u32 = decode_arg(&args, 2)?;
            let api = api.clone().with_context(ctx);
            api.get_pillar_epoch_history(&name, page_index, page_size)
        });

        let api = self.clone();
        builder.method("getPillarsHistoryByEpoch", move |ctx, params| {
            let args = decode_params(&params, 3, 3)?;
            let epoch: u64 = decode_arg(&args, 0)?;
            let page_index: u32 = decode_arg(&args, 1)?;
            let page_size: u32 = decode_arg(&args, 2)?;
            let api = api.clone().with_context(ctx);
            api.get_pillars_history_by_epoch(epoch, page_index, page_size)
        });
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::Barrier;
    use std::thread::ScopedJoinHandle;
    use std::time::{Duration, Instant, SystemTime};

    use zenon_common::cancel::CancellationToken;
    use zenon_common::ticker::Ticker;
    use zenon_common::types::PillarDelegationDetail;
    use zenon_consensus::chain_ticker::ConsensusMomentumStore;
    use zenon_consensus::{
        ConsensusVerifier, EventListener, EventManager, PillarReader, ProducerEvent,
    };

    use super::*;
    use crate::rpc::api::utils::Frontier;
    use crate::zenon::mock::{new_mock_zenon, MockZenon, MockZenonImpl};

    /// How often the consensus was asked for the weights and for the statistics, and which of them
    /// it cannot tell.
    #[derive(Default)]
    struct Asked {
        weights: AtomicUsize,
        stats: AtomicUsize,
        no_weights: AtomicBool,
        no_stats: AtomicBool,
    }

    impl Asked {
        fn count(&self) -> (usize, usize) {
            (
                self.weights.load(Ordering::Acquire),
                self.stats.load(Ordering::Acquire),
            )
        }

        fn fails(&self, weights: bool, stats: bool) {
            self.no_weights.store(weights, Ordering::Release);
            self.no_stats.store(stats, Ordering::Release);
        }
    }

    struct CountedConsensus {
        inner: Arc<dyn Consensus>,
        asked: Arc<Asked>,
    }

    struct CountedReader {
        inner: Arc<dyn PillarReader>,
        asked: Arc<Asked>,
    }

    impl PillarReader for CountedReader {
        fn get_pillar_weights(&self) -> Result<HashMap<String, I512>, ConsensusError> {
            self.asked.weights.fetch_add(1, Ordering::AcqRel);
            if self.asked.no_weights.load(Ordering::Acquire) {
                return Err(ConsensusError::NoMomentumStore);
            }
            self.inner.get_pillar_weights()
        }
        fn epoch_ticker(&self) -> Arc<dyn Ticker> {
            self.inner.epoch_ticker()
        }
        fn epoch_stats(&self, epoch: u64) -> Result<Option<EpochStats>, ConsensusError> {
            self.asked.stats.fetch_add(1, Ordering::AcqRel);
            if self.asked.no_stats.load(Ordering::Acquire) {
                return Err(ConsensusError::NoMomentumStore);
            }
            self.inner.epoch_stats(epoch)
        }
        fn get_pillar_delegations_by_epoch(
            &self,
            epoch: u64,
        ) -> Result<HashMap<String, PillarDelegationDetail>, ConsensusError> {
            self.inner.get_pillar_delegations_by_epoch(epoch)
        }
    }

    impl ConsensusVerifier for CountedConsensus {
        fn verify_momentum_producer(&self, momentum: &Momentum) -> Result<bool, ConsensusError> {
            self.inner.verify_momentum_producer(momentum)
        }
        fn verify_momentum_producer_at(
            &self,
            frontier: HashHeight,
            momentum: &Momentum,
        ) -> Result<bool, ConsensusError> {
            self.inner.verify_momentum_producer_at(frontier, momentum)
        }
    }

    impl EventManager for CountedConsensus {
        fn register(&self, callback: Arc<dyn EventListener>) {
            self.inner.register(callback);
        }
        fn unregister(&self, callback: &Arc<dyn EventListener>) {
            self.inner.unregister(callback);
        }
    }

    impl Consensus for CountedConsensus {
        fn init(&self) -> Result<(), ConsensusError> {
            self.inner.init()
        }
        fn start(&self) -> Result<(), ConsensusError> {
            self.inner.start()
        }
        fn stop(&self) -> Result<(), ConsensusError> {
            self.inner.stop()
        }
        fn get_momentum_producer(&self, timestamp: SystemTime) -> Result<Address, ConsensusError> {
            self.inner.get_momentum_producer(timestamp)
        }
        fn slot_at(&self, time: SystemTime) -> Result<Option<ProducerEvent>, ConsensusError> {
            self.inner.slot_at(time)
        }
        fn frontier_pillar_reader(&self) -> Arc<dyn PillarReader> {
            self.inner.frontier_pillar_reader()
        }
        fn fixed_pillar_reader(&self, identifier: HashHeight) -> Arc<dyn PillarReader> {
            self.inner.fixed_pillar_reader(identifier)
        }
        fn fixed_pillar_reader_for_store(
            &self,
            store: Option<Arc<dyn ConsensusMomentumStore>>,
        ) -> Arc<dyn PillarReader> {
            Arc::new(CountedReader {
                inner: self.inner.fixed_pillar_reader_for_store(store),
                asked: Arc::clone(&self.asked),
            })
        }
    }

    /// The chain as it looks while the pool holds a block of every contract.
    struct PoolAhead(Arc<ChainFrontier>);

    impl FrontierSource for PoolAhead {
        fn frontier(&self) -> Result<Frontier, RpcCallError> {
            self.0.frontier()
        }
        fn committed_context(
            &self,
            _address: Address,
        ) -> Result<Option<(Momentum, FrontierContext)>, RpcCallError> {
            Ok(None)
        }
    }

    fn frontier(height: u64) -> HashHeight {
        HashHeight {
            height,
            ..Default::default()
        }
    }

    #[test]
    fn callers_at_one_frontier_share_one_ranking() {
        const CALLERS: usize = 8;
        let mock = new_mock_zenon();
        let api = PillarApi::new(&(mock.clone() as Arc<dyn Zenon>));
        let (at, ctx) = api
            .source
            .committed_context(PILLAR_CONTRACT)
            .unwrap()
            .expect("nothing is in the pool");
        let (asked, computed) = (AtomicUsize::new(0), AtomicUsize::new(0));
        let rank = || {
            computed.fetch_add(1, Ordering::AcqRel);
            while asked.load(Ordering::Acquire) < CALLERS {
                std::thread::yield_now();
            }
            api.rank(&at, &ctx)
        };
        let get = || {
            asked.fetch_add(1, Ordering::AcqRel);
            api.rankings.get(&api.call, at.identifier(), rank).unwrap()
        };
        let rankings: Vec<Ranking> = std::thread::scope(|scope| {
            let callers: Vec<_> = (0..CALLERS).map(|_| scope.spawn(get)).collect();
            callers.into_iter().map(|c| c.join().unwrap()).collect()
        });
        assert_eq!(computed.load(Ordering::Acquire), 1);
        assert!(rankings.iter().all(|r| Arc::ptr_eq(r, &rankings[0])));
        assert!(rankings[0].iter().any(|p| p.weight != WireInt::ZERO));

        // The API itself goes on with that very ranking, until there is a new frontier.
        assert!(Arc::ptr_eq(&api.ranking().unwrap(), &rankings[0]));
        mock.insert_new_momentum();
        assert!(!Arc::ptr_eq(&api.ranking().unwrap(), &rankings[0]));
        mock.stop_panic();
    }

    /// The API of `mock`, with a pool that is empty or holds a block of every contract.
    fn counted_api(mock: &Arc<MockZenonImpl>, pool_is_ahead: bool) -> (PillarApi, Arc<Asked>) {
        let zenon = mock.clone() as Arc<dyn Zenon>;
        let chain = ChainFrontier::new(zenon.chain(), zenon.params());
        let source: Arc<dyn FrontierSource> = if pool_is_ahead {
            Arc::new(PoolAhead(chain))
        } else {
            chain
        };
        let asked = Arc::<Asked>::default();
        let api = PillarApi {
            consensus: Arc::new(CountedConsensus {
                inner: zenon.consensus(),
                asked: Arc::clone(&asked),
            }),
            ..PillarApi::from_source(&zenon, source)
        };
        (api, asked)
    }

    #[test]
    fn consensus_is_asked_once_per_frontier_while_the_pool_is_ahead() {
        let mock = new_mock_zenon();
        let (api, asked) = counted_api(&mock, true);
        for frontiers in 1..=3 {
            let rankings: Vec<Ranking> = (0..4).map(|_| api.ranking().unwrap()).collect();
            assert_eq!(asked.count(), (frontiers, frontiers));
            assert!(rankings[0].iter().any(|p| p.weight != WireInt::ZERO));
            for later in &rankings[1..] {
                assert_eq!(later, &rankings[0]);
                assert!(
                    !Arc::ptr_eq(later, &rankings[0]),
                    "the pool may have changed"
                );
            }
            mock.insert_new_momentum();
        }
        mock.stop_panic();
    }

    /// Whether a ranking has weights, and whether it has statistics.
    fn has(ranking: &Ranking) -> (bool, bool) {
        (
            ranking.iter().any(|p| p.weight != WireInt::ZERO),
            ranking
                .iter()
                .any(|p| p.current_stats != PillarStats::default()),
        )
    }

    /// `computeAllPillarsRanked` in `api_pillar.go` has zeros for what the consensus cannot tell.
    /// The consensus keeps what it could tell (`weightsCache` and `statsCache` in
    /// `legacy_dpos.go`), so the next ranking asks again for the rest only.
    #[test]
    fn what_the_consensus_cannot_tell_is_zero_until_it_can() {
        let mock = new_mock_zenon();
        mock.insert_momentums_to(20);
        let (api, asked) = counted_api(&mock, true);
        let names = |ranking: &Ranking| {
            let mut names: Vec<_> = ranking.iter().map(|p| p.name.clone()).collect();
            names.sort();
            names
        };

        asked.fails(true, true);
        let without = api.ranking().unwrap();
        assert_eq!(has(&without), (false, false));
        assert_eq!(asked.count(), (1, 1));
        asked.fails(true, false);
        assert_eq!(has(&api.ranking().unwrap()), (false, true));
        assert_eq!(asked.count(), (2, 2));
        asked.fails(false, true);
        let complete = api.ranking().unwrap();
        assert_eq!(has(&complete), (true, true));
        assert_eq!(asked.count(), (3, 2));
        assert_eq!(names(&without), names(&complete));
        asked.fails(true, true);
        assert_eq!(api.ranking().unwrap(), complete);
        assert_eq!(asked.count(), (3, 2));
        mock.stop_panic();
    }

    /// Zeros are for a consensus that cannot tell. A call that has ended got no answer at all, and
    /// a ranking made from that would be kept for others.
    #[test]
    fn a_call_that_ends_while_it_waits_for_the_consensus_has_no_ranking() {
        let mock = new_mock_zenon();
        let (api, asked) = counted_api(&mock, false);
        let at = api.source.frontier().unwrap().momentum().identifier();
        let ended = RpcContext::default();
        ended.cancel.cancel();
        let waiting = api.clone().with_context(ended);
        let weights = api.ask(&api.weights, at, || {
            let ranking = waiting.ranking().unwrap_err();
            assert_eq!(ranking.message(), "context canceled");
            Ok(Weights::default())
        });
        assert!(weights.unwrap().is_empty());
        assert_eq!(asked.count(), (0, 0));
        mock.stop_panic();
    }

    /// `pillarRankingCache` keeps a ranking with such zeros as it keeps any other.
    #[test]
    fn a_ranking_without_weights_is_kept_until_the_next_frontier() {
        let mock = new_mock_zenon();
        mock.insert_momentums_to(20);
        let (api, asked) = counted_api(&mock, false);
        asked.fails(true, true);
        let without = api.ranking().unwrap();
        assert_eq!(has(&without), (false, false));
        asked.fails(false, false);
        assert!(Arc::ptr_eq(&api.ranking().unwrap(), &without));
        assert_eq!(asked.count(), (1, 1));
        mock.insert_new_momentum();
        assert_eq!(has(&api.ranking().unwrap()), (true, true));
        assert_eq!(asked.count(), (2, 2));
        mock.stop_panic();
    }

    #[test]
    fn a_failed_ranking_is_not_kept() {
        let cache = PerFrontier::<Ranking>::default();
        let call = RpcContext::default();
        let failed = cache.get(&call, frontier(1), || {
            Err(RpcCallError::default_code("no luck"))
        });
        assert_eq!(failed.unwrap_err().message(), "no luck");
        let ranking = cache.get(&call, frontier(1), || Ok(Arc::default()));
        let ranking = ranking.unwrap();
        let kept = cache.get(&call, frontier(1), || panic!("is known"));
        assert!(Arc::ptr_eq(&kept.unwrap(), &ranking));

        let next = cache.get(&call, frontier(2), || {
            Err(RpcCallError::default_code("no luck"))
        });
        assert!(next.is_err(), "another frontier has another ranking");
    }

    /// Whether `calls` return within a time that is ample. The tests go on if they do not, so a call
    /// that waits for ever fails them and does not hold them up.
    fn all_return<T>(calls: &[ScopedJoinHandle<'_, T>]) -> bool {
        let start = Instant::now();
        while !calls.iter().all(ScopedJoinHandle::is_finished) {
            if start.elapsed() > Duration::from_secs(10) {
                return false;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        true
    }

    /// As in go-zenon-v1 a call that has ended still waits as long as its client may read the
    /// reply. Without such a client it would only keep a thread from others.
    #[test]
    fn a_call_waits_for_a_ranking_until_nobody_can_read_it() {
        let cache = PerFrontier::<u32>::default();
        let half_closed = RpcContext::default().with_reader(CancellationToken::new());
        half_closed.cancel.cancel();
        let reset = RpcContext::default().with_reader(CancellationToken::new());
        let websocket = RpcContext::default();
        let (all_wait, computed) = (Barrier::new(4), Barrier::new(2));
        let wait = |call| {
            all_wait.wait();
            cache.get(call, frontier(1), || unreachable!("is being computed"))
        };
        std::thread::scope(|s| {
            s.spawn(|| {
                let got = cache.get(&RpcContext::default(), frontier(1), || {
                    all_wait.wait();
                    computed.wait();
                    Ok(7)
                });
                assert_eq!(got, Ok(7));
            });
            let patient = s.spawn(|| wait(&half_closed));
            let gone = [s.spawn(|| wait(&reset)), s.spawn(|| wait(&websocket))];
            reset.reader_gone.as_ref().unwrap().cancel();
            websocket.cancel.cancel();
            let gone_return = all_return(&gone);
            let patient_waits = !patient.is_finished();
            computed.wait();
            assert!(gone_return && patient_waits);
            for waiter in gone {
                let ended = waiter.join().unwrap().unwrap_err();
                assert_eq!(ended.message(), "context canceled");
            }
            assert_eq!(patient.join().unwrap(), Ok(7));
        });
    }

    #[test]
    fn the_next_caller_computes_in_place_of_one_that_failed_or_panicked() {
        for panics in [false, true] {
            let cache = PerFrontier::<u32>::default();
            let call = RpcContext::default();
            let waiting = Barrier::new(2);
            std::thread::scope(|s| {
                let first = s.spawn(|| {
                    cache.get(&call, frontier(1), || {
                        waiting.wait();
                        assert!(!panics, "on purpose");
                        Err(RpcCallError::default_code("no luck"))
                    })
                });
                waiting.wait();
                let next = [s.spawn(|| cache.get(&call, frontier(1), || Ok(7)))];
                if !all_return(&next) {
                    call.cancel.cancel();
                }
                let [next] = next;
                assert_eq!(next.join().unwrap(), Ok(7));
                assert_eq!(first.join().is_err(), panics);
            });
            assert_eq!(
                cache.get(&call, frontier(1), || unreachable!("is known")),
                Ok(7)
            );
        }
    }
}
