//! Pillar election manager (`consensus/election.go`).
//!
//! Computes and caches per-tick producer schedules anchored at the proof momentum two ticks back
//! (`end(tick - 2)`, or `genesis + 1s` for ticks 0 and 1), and pre-warms election caches on
//! `MomentumEventListener::insert_momentum`.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use zenon_chain::store::Momentum as MomentumStore;
use zenon_chain::{Chain, MomentumEventListener};
use zenon_common::logs::targets;
use zenon_common::params::ConsensusConfig;
use zenon_common::ticker::{Ticker, TickerError};
use zenon_common::types::{
    to_pillar_delegation, Address, PillarDelegation, PillarDelegationDetail,
};
use zenon_nom::{DetailedMomentum, Momentum};

use crate::context::Context;
use crate::election_algorithm::{new_algorithm_context, new_election_algorithm, ElectionAlgorithm};
use crate::error::ConsensusError;
use crate::events::ProducerEvent;
use crate::storage::{gen_election_data, ConsensusDb, ElectionData};

/// Returns the latest momentum strictly before `t` in `momentum_store`, or
/// [`ConsensusError::NoBlockBeforeTime`] if absent (`consensus.getMomentumBeforeTime`).
pub(crate) fn get_momentum_before_time(
    momentum_store: &dyn MomentumStore,
    t: SystemTime,
) -> Result<Momentum, ConsensusError> {
    let block = momentum_store.get_momentum_before_time(t)?;
    block.ok_or_else(|| ConsensusError::NoBlockBeforeTime(format!("{t:?}")))
}

/// Resolved producer schedule and delegations for one election tick (`consensus.electionResult`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ElectionResult {
    pub s_time: SystemTime,
    pub e_time: SystemTime,
    pub producers: Vec<ProducerEvent>,
    pub delegations: Vec<PillarDelegation>,
    pub tick: u64,
}

fn generate_producer_events(
    info: &Context,
    tick: u64,
    producer_addresses: &[Address],
) -> Result<Vec<ProducerEvent>, ConsensusError> {
    let (mut s_time, _) = info
        .ticker
        .checked_to_time(tick)
        .ok_or(ConsensusError::ElectionTickOverflow(tick))?;
    if producer_addresses.len() != info.consensus.node_count as usize {
        return Ok(Vec::new());
    }

    let slot_duration = Duration::from_secs(info.consensus.block_time as u64);
    let mut producers = Vec::with_capacity(producer_addresses.len());
    for &address in producer_addresses {
        let e_time = s_time
            .checked_add(slot_duration)
            .ok_or(ConsensusError::ElectionTickOverflow(tick))?;
        producers.push(ProducerEvent {
            start_time: s_time,
            end_time: e_time,
            producer: address,
            name: String::new(),
        });
        s_time = e_time;
    }
    Ok(producers)
}

fn gen_election_result(
    info: &Context,
    tick: u64,
    data: &ElectionData,
) -> Result<ElectionResult, ConsensusError> {
    let (s_time, e_time) = info
        .ticker
        .checked_to_time(tick)
        .ok_or(ConsensusError::ElectionTickOverflow(tick))?;
    let producers = generate_producer_events(info, tick, &data.producers)?;
    Ok(ElectionResult {
        s_time,
        e_time,
        producers,
        delegations: data.delegations.clone(),
        tick,
    })
}

/// Exposes election results on the election-tick schedule (`consensus.ElectionReader`).
pub trait ElectionReader: Ticker + Send + Sync {
    /// Returns the election result for the tick containing `t` on the live frontier.
    fn election_by_time(&self, t: SystemTime) -> Result<ElectionResult, ConsensusError>;

    /// Returns the election result for `tick` on the live frontier.
    fn election_by_tick(&self, tick: u64) -> Result<ElectionResult, ConsensusError>;

    /// Returns detailed per-backer delegations at `tick`'s proof momentum on the live frontier.
    fn delegations_by_tick(&self, tick: u64)
        -> Result<Vec<PillarDelegationDetail>, ConsensusError>;

    /// Store-pinned variant of [`Self::election_by_time`].
    fn election_by_time_at(
        &self,
        momentum_store: Option<&dyn MomentumStore>,
        t: SystemTime,
    ) -> Result<ElectionResult, ConsensusError>;

    /// Store-pinned variant of [`Self::election_by_tick`].
    fn election_by_tick_at(
        &self,
        momentum_store: Option<&dyn MomentumStore>,
        tick: u64,
    ) -> Result<ElectionResult, ConsensusError>;

    /// Store-pinned variant of [`Self::delegations_by_tick`].
    fn delegations_by_tick_at(
        &self,
        momentum_store: Option<&dyn MomentumStore>,
        tick: u64,
    ) -> Result<Vec<PillarDelegationDetail>, ConsensusError>;
}

/// Concrete [`ElectionReader`] and [`MomentumEventListener`] (`consensus.electionManager`).
pub struct ElectionManager {
    context: Context,
    chain: Arc<dyn Chain>,
    algo: Arc<dyn ElectionAlgorithm>,
    db: Arc<ConsensusDb>,
}

impl ElectionManager {
    /// Creates a new [`ElectionManager`] using `config` (`consensus.newElectionManager`).
    pub fn new_with_config(
        chain: Arc<dyn Chain>,
        db: Arc<ConsensusDb>,
        config: ConsensusConfig,
    ) -> Arc<Self> {
        let genesis_time = chain.get_genesis_momentum().timestamp_time();
        let context = Context::with_config(genesis_time, config);
        let algo: Arc<dyn ElectionAlgorithm> = Arc::new(new_election_algorithm(context.clone()));
        Arc::new(Self {
            context,
            chain,
            algo,
            db,
        })
    }

    /// Creates a new [`ElectionManager`] with Alphanet default [`ConsensusConfig`].
    pub fn new(chain: Arc<dyn Chain>, db: Arc<ConsensusDb>) -> Arc<Self> {
        Self::new_with_config(chain, db, ConsensusConfig::alphanet())
    }

    /// Returns the consensus [`Context`].
    pub fn context(&self) -> &Context {
        &self.context
    }

    /// Computes the proof cutoff time for `tick` (`genesis + 1s` for ticks 0 and 1,
    /// otherwise `end_time(tick - 2)`), rejecting ticks whose timestamps overflow `SystemTime`.
    fn gen_proof_time(&self, tick: u64) -> Result<SystemTime, ConsensusError> {
        if tick < 2 {
            return self
                .context
                .genesis_time
                .checked_add(Duration::from_secs(1))
                .ok_or(ConsensusError::ElectionTickOverflow(tick));
        }
        let (_, end_time) = self
            .context
            .ticker
            .checked_to_time(tick - 2)
            .ok_or(ConsensusError::ElectionTickOverflow(tick))?;
        Ok(end_time)
    }

    fn generate_producers(
        &self,
        proof_block: &Momentum,
    ) -> Result<Arc<ElectionData>, ConsensusError> {
        let hash_h = proof_block.identifier();

        // Load from cache / consensus DB
        if let Some(cached) = self.db.get_election_result_by_hash(hash_h.hash)? {
            tracing::debug!(
                target: targets::CONSENSUS,
                submodule = "election-manager",
                height = hash_h.height,
                "hit cache for compute producers"
            );
            return Ok(cached);
        }

        // Compute delegations at proof momentum
        let Some(proof_store) = self.chain.get_momentum_store(hash_h) else {
            return Err(ConsensusError::MissingProofMomentumStore(hash_h));
        };
        let delegations_detailed = proof_store.compute_pillar_delegations()?;
        let delegations = to_pillar_delegation(&delegations_detailed);

        let algo_ctx = new_algorithm_context(delegations.clone(), hash_h);
        let final_producers = self.algo.select_producers(&algo_ctx)?;
        let producers: Vec<Address> = final_producers.into_iter().map(|v| v.producing).collect();

        tracing::info!(
            target: targets::CONSENSUS,
            submodule = "election-manager",
            proof_hash = %hash_h.hash,
            proof_height = hash_h.height,
            delegations_count = delegations.len(),
            producers_count = producers.len(),
            "computed producers"
        );

        let election_data = gen_election_data(producers, delegations);
        self.db
            .store_election_result_by_hash(hash_h.hash, &election_data)?;
        Ok(Arc::new(election_data))
    }
}

impl Ticker for ElectionManager {
    fn to_time(&self, tick: u64) -> (SystemTime, SystemTime) {
        self.context.to_time(tick)
    }

    fn to_tick(&self, tm: SystemTime) -> u64 {
        self.context.to_tick(tm)
    }

    fn tick_multiplier(&self, bigger: &dyn Ticker) -> Result<u64, TickerError> {
        self.context.tick_multiplier(bigger)
    }
}

impl ElectionReader for ElectionManager {
    fn election_by_time(&self, t: SystemTime) -> Result<ElectionResult, ConsensusError> {
        let store = self.chain.get_frontier_momentum_store();
        self.election_by_time_at(store.as_deref(), t)
    }

    fn election_by_tick(&self, tick: u64) -> Result<ElectionResult, ConsensusError> {
        let store = self.chain.get_frontier_momentum_store();
        self.election_by_tick_at(store.as_deref(), tick)
    }

    fn delegations_by_tick(
        &self,
        tick: u64,
    ) -> Result<Vec<PillarDelegationDetail>, ConsensusError> {
        let store = self.chain.get_frontier_momentum_store();
        self.delegations_by_tick_at(store.as_deref(), tick)
    }

    fn election_by_time_at(
        &self,
        momentum_store: Option<&dyn MomentumStore>,
        t: SystemTime,
    ) -> Result<ElectionResult, ConsensusError> {
        if t < self.context.genesis_time {
            return Err(ConsensusError::ElectionBeforeGenesis);
        }
        let tick = self.context.to_tick(t);
        self.election_by_tick_at(momentum_store, tick)
    }

    fn election_by_tick_at(
        &self,
        momentum_store: Option<&dyn MomentumStore>,
        tick: u64,
    ) -> Result<ElectionResult, ConsensusError> {
        if (tick as i64) < 0 {
            return Err(ConsensusError::ElectionBeforeGenesis);
        }
        let Some(momentum_store) = momentum_store else {
            return Err(ConsensusError::MissingElectionMomentumStore(tick));
        };
        if self.context.ticker.checked_to_time(tick).is_none() {
            return Err(ConsensusError::ElectionTickOverflow(tick));
        }

        let proof_time = self.gen_proof_time(tick)?;
        let proof_block = match get_momentum_before_time(momentum_store, proof_time) {
            Ok(b) => b,
            Err(err) => {
                tracing::error!(
                    target: targets::CONSENSUS,
                    submodule = "election-manager",
                    reason = %err,
                    "GetMomentumBeforeTime failed"
                );
                return Err(err);
            }
        };

        tracing::debug!(
            target: targets::CONSENSUS,
            submodule = "election-manager",
            tick,
            hash = %proof_block.hash,
            "election"
        );

        let data = match self.generate_producers(&proof_block) {
            Ok(d) => d,
            Err(err) => {
                tracing::error!(
                    target: targets::CONSENSUS,
                    submodule = "election-manager",
                    reason = %err,
                    "generateProducers failed"
                );
                return Err(err);
            }
        };

        let mut result = gen_election_result(&self.context, tick, &data)?;

        // Set name on plan members
        let mut register_map: HashMap<Address, &str> =
            HashMap::with_capacity(data.delegations.len());
        for v in &data.delegations {
            register_map.insert(v.producing, v.name.as_str());
        }
        for p in &mut result.producers {
            if let Some(&name) = register_map.get(&p.producer) {
                p.name = name.to_string();
            } else {
                tracing::error!(
                    target: targets::CONSENSUS,
                    submodule = "election-manager",
                    reason = "can't find name for address",
                    producing_address = %p.producer,
                    "pillar name-lookup failed"
                );
                return Err(ConsensusError::PillarNameLookupFailed(p.producer));
            }
        }

        Ok(result)
    }

    fn delegations_by_tick_at(
        &self,
        momentum_store: Option<&dyn MomentumStore>,
        tick: u64,
    ) -> Result<Vec<PillarDelegationDetail>, ConsensusError> {
        let Some(momentum_store) = momentum_store else {
            return Err(ConsensusError::MissingDelegationsMomentumStore(tick));
        };

        let proof_time = self.gen_proof_time(tick)?;
        let proof_block = match get_momentum_before_time(momentum_store, proof_time) {
            Ok(b) => b,
            Err(err) => {
                tracing::error!(
                    target: targets::CONSENSUS,
                    submodule = "election-manager",
                    reason = %err,
                    "GetMomentumBeforeTime failed"
                );
                return Err(err);
            }
        };

        let Some(proof_store) = self.chain.get_momentum_store(proof_block.identifier()) else {
            return Err(ConsensusError::MissingProofMomentumStoreForTick {
                identifier: proof_block.identifier(),
                tick,
            });
        };

        Ok(proof_store.compute_pillar_delegations()?)
    }
}

impl MomentumEventListener for ElectionManager {
    /// Pre-computes `ElectionData` when a tick completes (`electionManager.InsertMomentum`).
    fn insert_momentum(&self, detailed: &DetailedMomentum) {
        let block = &detailed.momentum;
        let tick = self.to_tick(block.timestamp_time());
        if tick == 0 {
            return;
        }

        let Some((_, e_time)) = self.context.ticker.checked_to_time(tick - 1) else {
            return;
        };
        let Some(frontier) = self.chain.get_frontier_momentum_store() else {
            return;
        };
        let header = match frontier.get_momentum_before_time(e_time) {
            Ok(Some(h)) => h,
            Ok(None) => return,
            Err(err) => {
                tracing::error!(
                    target: targets::CONSENSUS,
                    submodule = "election-manager",
                    reason = %err,
                    "failed to GetMomentumBeforeTime"
                );
                return;
            }
        };

        if let Err(err) = self.generate_producers(&header) {
            tracing::error!(
                target: targets::CONSENSUS,
                submodule = "election-manager",
                reason = %err,
                "failed to generateProducers"
            );
        }
    }

    fn delete_momentum(&self, _detailed: &DetailedMomentum) {
        // No need to invalidate deleted momentums: electionData is keyed by proofBlock hash.
    }
}
