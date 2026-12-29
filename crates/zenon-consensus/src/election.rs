//! Pillar election manager (`consensus/election.go`).
//!
//! Computes and caches per-tick producer schedules anchored at the proof momentum two ticks back
//! (`end(tick - 2)`, or `genesis + 1s` for ticks 0 and 1), accelerates per-proof delegation reads
//! with [`DelegationIndex`] + a bounded proof-hash LRU cache, provides O(1) 0-loop cached epoch
//! delegation lookups backed by a proof-hash-verified `4`-entry `epoch_proof_cache` LRU, and
//! pre-warms caches on `MomentumEventListener::insert_momentum`.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use zenon_chain::indexes::DELEGATION_EPOCH_CACHE_CAP;
use zenon_chain::MomentumEventListener;
use zenon_common::logs::targets;
use zenon_common::lru::LruMap;
use zenon_common::params::ConsensusConfig;
use zenon_common::sync::{lock_rank, Mutex};
use zenon_common::ticker::{Ticker, TickerError};
use zenon_common::time::{system_time_to_unix_secs, unix_secs_to_system_time};
use zenon_common::types::{
    sort_pdd_by_weight, Address, Hash, HashHeight, PillarDelegation, PillarDelegationDetail,
};
use zenon_common::{zdebug, zerror};
use zenon_nom::{DetailedMomentum, Momentum};

use crate::chain_ticker::{ConsensusChain, ConsensusMomentumStore};
use crate::context::Context;
use crate::election_algorithm::{new_algorithm_context, new_election_algorithm, ElectionAlgorithm};
use crate::error::ConsensusError;
use crate::events::ProducerEvent;
use crate::proof_delegations::ProofDelegations;
use crate::storage::{gen_election_data, ConsensusDb, ElectionData};

/// The proof momentums whose delegations are kept: those of two epochs of 288 ticks each.
///
/// Whoever adds up an epoch asks for all of its ticks. That is the update of the rewards, about an
/// hour after the epoch has ended. go-zenon-v1 keeps none, and walks down the chain for each epoch
/// that it adds up.
const DELEGATION_DETAIL_CACHE_CAP: usize = 2 * 288;

type EpochProofCacheEntry = (Hash, Arc<[PillarDelegationDetail]>);

/// The delegations at the last proof momentums, by their hashes.
struct DelegationCache {
    by_proof: LruMap<Hash, ProofDelegations>,
    /// The one that came last. The next one is most like it.
    last: Option<ProofDelegations>,
}

impl DelegationCache {
    fn new() -> Self {
        Self {
            by_proof: LruMap::new(DELEGATION_DETAIL_CACHE_CAP),
            last: None,
        }
    }
}

/// Returns the latest momentum strictly before `t` in `momentum_store`, or
/// [`ConsensusError::NoBlockBeforeTime`] if absent (`consensus.getMomentumBeforeTime`).
pub(crate) fn get_momentum_before_time(
    momentum_store: &dyn ConsensusMomentumStore,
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
        momentum_store: Option<&dyn ConsensusMomentumStore>,
        t: SystemTime,
    ) -> Result<ElectionResult, ConsensusError>;

    /// Store-pinned variant of [`Self::election_by_tick`].
    fn election_by_tick_at(
        &self,
        momentum_store: Option<&dyn ConsensusMomentumStore>,
        tick: u64,
    ) -> Result<ElectionResult, ConsensusError>;

    /// Store-pinned variant of [`Self::delegations_by_tick`].
    fn delegations_by_tick_at(
        &self,
        momentum_store: Option<&dyn ConsensusMomentumStore>,
        tick: u64,
    ) -> Result<Vec<PillarDelegationDetail>, ConsensusError>;

    /// Optional O(1) 0-loop epoch delegation lookup backed by [`ElectionManager`]'s
    /// proof-hash-verified `epoch_proof_cache` (verified against the pinned store's final proof
    /// momentum hash so forked/pinned stores never observe another branch's cached result).
    ///
    /// Returns `Ok(None)` when the reader does not implement epoch-level caching (e.g. custom
    /// test doubles), causing `ConsensusApi::get_pillar_delegations_by_epoch` to fall back to the
    /// exact per-tick loop.
    fn epoch_delegations_at(
        &self,
        momentum_store: Option<&dyn ConsensusMomentumStore>,
        epoch: u64,
        multiplier: u64,
    ) -> Result<Option<HashMap<String, PillarDelegationDetail>>, ConsensusError> {
        let _ = (momentum_store, epoch, multiplier);
        Ok(None)
    }
}

/// Concrete [`ElectionReader`] and [`MomentumEventListener`] (`consensus.electionManager`).
pub struct ElectionManager {
    context: Context,
    chain: Arc<dyn ConsensusChain>,
    algo: Arc<dyn ElectionAlgorithm>,
    db: Arc<ConsensusDb>,
    /// Keyed by proof momentum `Hash` (cryptographically branch-safe); rank `L5`, never held across I/O.
    delegation_details_cache: Mutex<DelegationCache>,
    /// Maps `epoch -> (last_proof_block_hash, averaged_delegations)` in a `4`-entry LRU
    /// (`DELEGATION_EPOCH_CACHE_CAP`); rank `L5`, never held across I/O.
    epoch_proof_cache: Mutex<LruMap<u64, EpochProofCacheEntry>>,
}

impl ElectionManager {
    /// Creates a new [`ElectionManager`] using `config` (`consensus.newElectionManager`).
    pub fn new_with_config(
        chain: Arc<dyn ConsensusChain>,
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
            delegation_details_cache: Mutex::with_rank(DelegationCache::new(), lock_rank::L5),
            epoch_proof_cache: Mutex::with_rank(
                LruMap::new(DELEGATION_EPOCH_CACHE_CAP),
                lock_rank::L5,
            ),
        })
    }

    /// Creates a new [`ElectionManager`] with Alphanet default [`ConsensusConfig`].
    pub fn new(chain: Arc<dyn ConsensusChain>, db: Arc<ConsensusDb>) -> Arc<Self> {
        Self::new_with_config(chain, db, ConsensusConfig::alphanet())
    }

    /// Returns the consensus [`Context`].
    pub fn context(&self) -> &Context {
        &self.context
    }

    /// Reports whether finalized canonical delegations for `epoch` are cached in `epoch_proof_cache`.
    #[must_use]
    pub fn has_cached_epoch_delegations(&self, epoch: u64) -> bool {
        self.epoch_proof_cache.lock().get(&epoch).is_some()
    }

    /// Clears the per-proof-hash delegation details LRU (used by tests to isolate `epoch_proof_cache`).
    pub fn clear_delegation_details_cache(&self) {
        *self.delegation_details_cache.lock() = DelegationCache::new();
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

    /// The slot of `time` and whose it is as seen from the present frontier. `None` before the
    /// genesis time and without a frontier (`startSlotSchedulerLocked`, `ResolveElection`).
    ///
    /// The answer changes in the middle of a tick when the momentum before the proof time does,
    /// because the chain has caught up or has been reorganized. A pillar therefore asks four times
    /// a second, and what goes wrong is only returned.
    pub fn slot_at(&self, time: SystemTime) -> Result<Option<ProducerEvent>, ConsensusError> {
        if time < self.context.genesis_time {
            return Ok(None);
        }
        let Some(momentum_store) = self.chain.get_frontier_momentum_store() else {
            return Ok(None);
        };
        let tick = self.context.to_tick(time);
        let proof_block = get_momentum_before_time(&*momentum_store, self.gen_proof_time(tick)?)?;
        let data = self.generate_producers(&*momentum_store, &proof_block)?;
        let slots = generate_producer_events(&self.context, tick, &data.producers)?;
        let slot = slots.into_iter().find(|slot| time < slot.end_time);
        Ok(slot.map(|mut slot| {
            let of_producer = |pillar: &&PillarDelegation| pillar.producing == slot.producer;
            if let Some(pillar) = data.delegations.iter().find(of_producer) {
                slot.name.clone_from(&pillar.name);
            }
            slot
        }))
    }

    /// The pillar elected for the slot that starts exactly at `timestamp_unix`, as seen from
    /// `momentum_store` (`LegacyDposV1.VerifyMomentumProducer`, `election.VerifySlotProducer`).
    ///
    /// Whoever sends a momentum chooses its timestamp, so this counts in seconds that saturate: it
    /// answers for any time from genesis on, also for one that no [`SystemTime`] can say.
    pub fn slot_producer_at(
        &self,
        momentum_store: Option<&dyn ConsensusMomentumStore>,
        timestamp_unix: u64,
    ) -> Result<Address, ConsensusError> {
        let genesis_unix = system_time_to_unix_secs(self.context.genesis_time) as u64;
        let Some(since_genesis) = timestamp_unix.checked_sub(genesis_unix) else {
            return Err(ConsensusError::ElectionBeforeGenesis);
        };
        let tick_secs = self.context.ticker.interval().as_secs();
        let tick = since_genesis / tick_secs;
        let Some(momentum_store) = momentum_store else {
            return Err(ConsensusError::MissingElectionMomentumStore(tick));
        };

        let proof_offset = if tick < 2 { 1 } else { (tick - 1) * tick_secs };
        let proof_unix = genesis_unix.saturating_add(proof_offset);
        let proof_time = unix_secs_to_system_time(i64::try_from(proof_unix).unwrap_or(i64::MAX));
        let data = self.election_data(momentum_store, tick, proof_time)?;

        let tick_end =
            genesis_unix.saturating_add(tick.saturating_add(1).saturating_mul(tick_secs));
        let in_tick = since_genesis % tick_secs;
        let slot_secs = self.context.consensus.block_time as u64;
        if timestamp_unix >= tick_end || !in_tick.is_multiple_of(slot_secs) {
            return Err(ConsensusError::ProducerNotFoundForTimestamp);
        }
        let slot = usize::try_from(in_tick / slot_secs).ok();
        slot.and_then(|slot| data.producers.get(slot).copied())
            .ok_or(ConsensusError::ProducerNotFoundForTimestamp)
    }

    /// Who was elected for `tick`, whose election looks at the last momentum before `proof_time`.
    fn election_data(
        &self,
        momentum_store: &dyn ConsensusMomentumStore,
        tick: u64,
        proof_time: SystemTime,
    ) -> Result<Arc<ElectionData>, ConsensusError> {
        let proof_block = match get_momentum_before_time(momentum_store, proof_time) {
            Ok(b) => b,
            Err(err) => {
                zerror!(
                    target: targets::CONSENSUS,
                    submodule = "election-manager",
                    reason = %err,
                    "GetMomentumBeforeTime failed"
                );
                return Err(err);
            }
        };

        zdebug!(
            target: targets::CONSENSUS,
            submodule = "election-manager",
            tick = tick,
            hash = %proof_block.hash,
            "election"
        );

        self.generate_producers(momentum_store, &proof_block)
            .inspect_err(|err| {
                zerror!(
                    target: targets::CONSENSUS,
                    submodule = "election-manager",
                    reason = %err,
                    "generateProducers failed"
                );
            })
    }

    /// The delegations at `proof_id`, if that takes no read of the store:
    /// 1. In-RAM `delegation_details_cache` (O(1), keyed by cryptographic `proof_id.hash`).
    /// 2. Live O(1) `DelegationIndex` via single-lock atomic canonical `HashHeight` verification
    ///    (`compute_pillar_delegations_at_id`, `0` DB scans, zero ABA window), which are kept in
    ///    the cache then.
    fn delegations_in_ram(
        &self,
        proof_id: HashHeight,
    ) -> Result<Option<ProofDelegations>, ConsensusError> {
        let mut cache = self.delegation_details_cache.lock();
        let cached = cache.by_proof.get(&proof_id.hash).cloned();
        drop(cache);
        if cached.is_some() || proof_id.height == 0 {
            return Ok(cached);
        }
        // Single-lock canonical `HashHeight` check inside `DelegationIndex` (frontier OR bounded
        // recent undo-ring ancestor such as `H - 1` tick boundaries) prevents ABA same-height
        // sibling-reorg bleed with zero double-read window.
        let index = self.chain.delegation_index();
        let details = index.and_then(|index| index.compute_pillar_delegations_at_id(&proof_id));
        let kept = details.map(|details| self.keep_delegations(proof_id, details));
        kept.transpose()
    }

    fn keep_delegations(
        &self,
        proof_id: HashHeight,
        details: Vec<PillarDelegationDetail>,
    ) -> Result<ProofDelegations, ConsensusError> {
        let last = self.delegation_details_cache.lock().last.clone();
        let kept = ProofDelegations::new(details, last.as_ref())?;
        let mut cache = self.delegation_details_cache.lock();
        cache.by_proof.put(proof_id.hash, kept.clone());
        cache.last = Some(kept.clone());
        Ok(kept)
    }

    /// Resolves detailed pillar delegations at `proof_id`, preferring:
    /// 1. What is in RAM ([`Self::delegations_in_ram`]).
    /// 2. Historical/pinned `proof_store.compute_pillar_delegations()`, out of the chain or, if a
    ///    rollback has taken `proof_id` off it, out of `momentum_store`, where it was found
    ///    (`PointStore.delegationsAtWithStepper`).
    fn delegations_for_proof(
        &self,
        momentum_store: &dyn ConsensusMomentumStore,
        proof_id: HashHeight,
        tick: Option<u64>,
    ) -> Result<ProofDelegations, ConsensusError> {
        if let Some(details) = self.delegations_in_ram(proof_id)? {
            return Ok(details);
        }

        let proof_store = match self.chain.get_momentum_store(proof_id) {
            Some(store) => Some(store),
            None => momentum_store.get_momentum_store(proof_id)?,
        };
        let Some(proof_store) = proof_store else {
            return Err(match tick {
                Some(t) => ConsensusError::MissingProofMomentumStoreForTick {
                    identifier: proof_id,
                    tick: t,
                },
                None => ConsensusError::MissingProofMomentumStore(proof_id),
            });
        };

        let details = proof_store.compute_pillar_delegations()?;
        self.keep_delegations(proof_id, details)
    }

    /// [`Self::delegations_for_proof`] of each of `proofs`, the ticks of an epoch in ascending
    /// order with their proof momentums.
    ///
    /// Those that are not in RAM, as after a start of the node, come out of one walk down the chain
    /// (`LegacyDposV1.GetPillarDelegationsByEpoch`). One at a time, each would undo again all that
    /// is above it. The walk goes over the chain that `momentum_store` ends or, if it can't tell,
    /// over the one of the node.
    fn delegations_for_proofs(
        &self,
        momentum_store: &dyn ConsensusMomentumStore,
        proofs: &[(u64, HashHeight)],
    ) -> Result<HashMap<HashHeight, ProofDelegations>, ConsensusError> {
        let mut found: HashMap<HashHeight, ProofDelegations> = HashMap::new();
        let mut stepper = None;
        for &(tick, proof_id) in proofs.iter().rev() {
            if found.contains_key(&proof_id) {
                continue;
            }
            let mut details = self.delegations_in_ram(proof_id)?;
            if details.is_none() {
                let stepper = stepper.get_or_insert_with(|| {
                    momentum_store.delegation_stepper().or_else(|| {
                        let frontier = self.chain.get_frontier_momentum_store()?;
                        frontier.delegation_stepper()
                    })
                });
                if let Some(stepper) = stepper {
                    details = stepper
                        .pillar_delegations_at(proof_id)?
                        .map(|details| self.keep_delegations(proof_id, details))
                        .transpose()?;
                }
            }
            let details = match details {
                Some(details) => details,
                None => self.delegations_for_proof(momentum_store, proof_id, Some(tick))?,
            };
            found.insert(proof_id, details);
        }
        Ok(found)
    }

    fn generate_producers(
        &self,
        momentum_store: &dyn ConsensusMomentumStore,
        proof_block: &Momentum,
    ) -> Result<Arc<ElectionData>, ConsensusError> {
        let hash_h = proof_block.identifier();

        // Load from cache / consensus DB. A pillar asks four times a second, so not a word here.
        if let Some(cached) = self.db.get_election_result_by_hash(hash_h.hash)? {
            return Ok(cached);
        }

        // Compute delegations at proof momentum (O(1) via DelegationIndex / proof LRU when hot)
        let delegations = self
            .delegations_for_proof(momentum_store, hash_h, None)?
            .pillars();

        let algo_ctx = new_algorithm_context(delegations.clone(), hash_h);
        let final_producers = self.algo.select_producers(&algo_ctx)?;
        let producers: Vec<Address> = final_producers.into_iter().map(|v| v.producing).collect();

        zdebug!(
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
        momentum_store: Option<&dyn ConsensusMomentumStore>,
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
        momentum_store: Option<&dyn ConsensusMomentumStore>,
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

        let data = self.election_data(momentum_store, tick, self.gen_proof_time(tick)?)?;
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
                zerror!(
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
        momentum_store: Option<&dyn ConsensusMomentumStore>,
        tick: u64,
    ) -> Result<Vec<PillarDelegationDetail>, ConsensusError> {
        let Some(momentum_store) = momentum_store else {
            return Err(ConsensusError::MissingDelegationsMomentumStore(tick));
        };

        let proof_time = self.gen_proof_time(tick)?;
        let proof_block = match get_momentum_before_time(momentum_store, proof_time) {
            Ok(b) => b,
            Err(err) => {
                zerror!(
                    target: targets::CONSENSUS,
                    submodule = "election-manager",
                    reason = %err,
                    "GetMomentumBeforeTime failed"
                );
                return Err(err);
            }
        };

        Ok(self
            .delegations_for_proof(momentum_store, proof_block.identifier(), Some(tick))?
            .details())
    }

    fn epoch_delegations_at(
        &self,
        momentum_store: Option<&dyn ConsensusMomentumStore>,
        epoch: u64,
        multiplier: u64,
    ) -> Result<Option<HashMap<String, PillarDelegationDetail>>, ConsensusError> {
        if multiplier == 0 {
            return Ok(Some(HashMap::new()));
        }
        let base_tick = epoch
            .checked_mul(multiplier)
            .ok_or(ConsensusError::ElectionBeforeGenesis)?;
        let last_tick = base_tick
            .checked_add(multiplier - 1)
            .ok_or(ConsensusError::ElectionBeforeGenesis)?;

        let Some(momentum_store) = momentum_store else {
            return Err(ConsensusError::MissingDelegationsMomentumStore(base_tick));
        };

        let last_proof_time = self.gen_proof_time(last_tick)?;
        let last_proof_block = get_momentum_before_time(momentum_store, last_proof_time)?;
        let is_finalized_proof = momentum_store
            .get_frontier_momentum()?
            .is_some_and(|f| f.timestamp_time() >= last_proof_time);

        // O(1) 0-loop cache hit: valid iff this store's final epoch proof momentum hash matches
        // the cached epoch proof hash (cryptographically pinning the entire chain prefix
        // 1..=last_proof_block.height so forked/pinned stores can never receive stale data).
        if is_finalized_proof {
            let cached_opt = {
                let mut guard = self.epoch_proof_cache.lock();
                guard.get(&epoch).and_then(|(h, details)| {
                    (*h == last_proof_block.hash).then(|| Arc::clone(details))
                })
            };
            if let Some(cached) = cached_opt {
                // Serve the proof-hash-verified averaged epoch delegations directly without
                // re-scanning per-tick proofs.
                let mut map = HashMap::with_capacity(cached.len());
                for detail in cached.iter() {
                    map.insert(detail.delegation.name.clone(), detail.clone());
                }
                return Ok(Some(map));
            }
        }

        let mut proofs = Vec::new();
        for i in 0..multiplier {
            let tick = base_tick
                .checked_add(i)
                .ok_or(ConsensusError::ElectionBeforeGenesis)?;
            let proof_block = if i + 1 == multiplier {
                last_proof_block.clone()
            } else {
                let proof_time = self.gen_proof_time(tick)?;
                get_momentum_before_time(momentum_store, proof_time)?
            };
            proofs.push((tick, proof_block.identifier()));
        }
        let delegations = self.delegations_for_proofs(momentum_store, &proofs)?;

        // Exact Go ascending merge + reduce; ticks with the same proof share its delegations.
        let in_order = proofs.iter().map(|(_, proof_id)| &delegations[proof_id]);
        let mut result = ProofDelegations::sum(in_order)?;

        for detail in result.values_mut() {
            detail.reduce(multiplier as i64);
        }

        if is_finalized_proof {
            // Only cache finalized canonical epochs so an orphaned/forked pinned store can
            // never pollute `epoch_proof_cache`. On real `zenon_chain::Chain` (which exposes
            // `timestamp_index()`), use an O(1) height-hash check on the live frontier store
            // (ZERO HistoricalView reconstruction!); on mock `ConsensusChain` doubles, fall back
            // to `get_momentum_store`.
            let last_id = last_proof_block.identifier();
            let is_canonical = if self.chain.timestamp_index().is_some() {
                last_id.height > 0
                    && self
                        .chain
                        .get_frontier_momentum_store()
                        .and_then(|fs| fs.get_momentums_by_height(last_id.height, true, 1).ok())
                        .is_some_and(|ms| ms.first().is_some_and(|m| m.identifier() == last_id))
            } else {
                self.chain.get_momentum_store(last_id).is_some()
            };
            if is_canonical {
                let mut sorted_vec: Vec<PillarDelegationDetail> =
                    result.values().cloned().collect();
                sort_pdd_by_weight(&mut sorted_vec);
                let arc: Arc<[PillarDelegationDetail]> = sorted_vec.into();
                self.epoch_proof_cache
                    .lock()
                    .put(epoch, (last_proof_block.hash, arc));
            }
        }

        Ok(Some(result))
    }
}

impl MomentumEventListener for ElectionManager {
    /// Pre-computes `ElectionData` and warms `delegation_details_cache` when a tick completes
    /// (`electionManager.InsertMomentum`).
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
                zerror!(
                    target: targets::CONSENSUS,
                    submodule = "election-manager",
                    reason = %err,
                    "failed to GetMomentumBeforeTime"
                );
                return;
            }
        };

        if let Err(err) = self.generate_producers(frontier.as_ref(), &header) {
            zerror!(
                target: targets::CONSENSUS,
                submodule = "election-manager",
                reason = %err,
                "failed to generateProducers"
            );
            return;
        }
        // An election that was stored before, as after a rollback, has not asked for these. The end
        // of the epoch does, and here the index still has them.
        if let Err(err) = self.delegations_in_ram(header.identifier()) {
            zerror!(
                target: targets::CONSENSUS,
                submodule = "election-manager",
                reason = %err,
                "failed to keep the delegations"
            );
        }
    }

    fn delete_momentum(&self, _detailed: &DetailedMomentum) {
        // ElectionData and delegation_details_cache are keyed by proofBlock hash (branch-safe).
        // Clear the small 4-entry epoch_proof_cache so orphaned-branch epochs do not consume slots.
        self.epoch_proof_cache.lock().clear();
    }
}

#[cfg(test)]
mod tests {
    use zenon_abi::abi::{AbiValue, GoString};
    use zenon_abi::definition::pillars::{
        get_delegation_info_key, get_pillar_info_key, ABI_PILLARS, DELEGATION_INFO_VARIABLE_NAME,
        PILLAR_INFO_VARIABLE_NAME,
    };
    use zenon_chain::indexes::DelegationIndex;
    use zenon_chain::momentum::get_account_storage_prefix;
    use zenon_chain::ChainError;
    use zenon_common::bytes::{join_bytes, u256_to_bytes};
    use zenon_common::fs_lock::ScratchDir;
    use zenon_common::math::{I512, U256};
    use zenon_common::time::unix_secs_to_system_time;
    use zenon_common::types::{pub_key_to_address, PILLAR_CONTRACT, ZNN_TOKEN_STANDARD};
    use zenon_store::{
        HeightLog, HeightLogConfig, MemEngine, Patch, StateView, StoreConfig, VersionedStore,
    };

    use super::*;

    struct AbaStore {
        momentums: Vec<Momentum>,
        delegations: Vec<PillarDelegationDetail>,
    }

    impl ConsensusMomentumStore for AbaStore {
        fn get_frontier_momentum(&self) -> Result<Option<Momentum>, ChainError> {
            Ok(self.momentums.last().cloned())
        }

        fn get_momentums_by_height(
            &self,
            _height: u64,
            _higher: bool,
            _count: u64,
        ) -> Result<Vec<Momentum>, ChainError> {
            Ok(Vec::new())
        }

        fn get_momentum_before_time(
            &self,
            timestamp: SystemTime,
        ) -> Result<Option<Momentum>, ChainError> {
            Ok(self
                .momentums
                .iter()
                .rev()
                .find(|m| m.timestamp_time() < timestamp)
                .cloned())
        }

        fn compute_pillar_delegations(&self) -> Result<Vec<PillarDelegationDetail>, ChainError> {
            Ok(self.delegations.clone())
        }
    }

    struct AbaChain {
        genesis: Momentum,
        pinned_a: Arc<AbaStore>,
        m2_a_id: HashHeight,
        delegations: Arc<DelegationIndex>,
    }

    impl ConsensusChain for AbaChain {
        fn get_genesis_momentum(&self) -> Momentum {
            self.genesis.clone()
        }

        fn get_frontier_momentum_store(&self) -> Option<Arc<dyn ConsensusMomentumStore>> {
            Some(Arc::clone(&self.pinned_a) as Arc<dyn ConsensusMomentumStore>)
        }

        fn get_momentum_store(
            &self,
            identifier: HashHeight,
        ) -> Option<Arc<dyn ConsensusMomentumStore>> {
            (identifier == self.m2_a_id)
                .then(|| Arc::clone(&self.pinned_a) as Arc<dyn ConsensusMomentumStore>)
        }

        fn register(&self, _listener: Arc<dyn MomentumEventListener>) {}
        fn unregister(&self, _listener: &Arc<dyn MomentumEventListener>) {}

        fn delegation_index(&self) -> Option<&Arc<DelegationIndex>> {
            Some(&self.delegations)
        }

        // Simulate the exact ABA race where `frontier_identifier()` still reports Branch A
        // `(2, hash_A)` while `DelegationIndex` is already at sibling Branch B `(2, hash_B)`.
        fn frontier_identifier(&self) -> Option<HashHeight> {
            Some(self.m2_a_id)
        }
    }

    /// The index at the last of `ids`. At the first, `addr` is pillar "alpha" and backs it with
    /// `weight`, and at each one after that it has one ZNN more.
    fn index_at(ids: &[HashHeight], addr: Address, weight: u64) -> Arc<DelegationIndex> {
        let name = GoString::from("alpha");
        let dir = ScratchDir::new("zenon_election_index").unwrap();
        let hlog = Arc::new(HeightLog::open_with(dir.path(), HeightLogConfig::default()).unwrap());
        let vs = VersionedStore::from_parts_in_dir(
            Arc::new(MemEngine::new()),
            hlog,
            None,
            StoreConfig::default(),
        )
        .unwrap();
        let empty_view = vs.frontier_view();

        let di = Arc::new(DelegationIndex::new());
        let pillar_prefix = get_account_storage_prefix(PILLAR_CONTRACT);
        let pillar_data = ABI_PILLARS
            .pack_variable(
                PILLAR_INFO_VARIABLE_NAME,
                &[
                    AbiValue::from(name.clone()),
                    AbiValue::from(addr),
                    AbiValue::from(addr),
                    AbiValue::from(addr),
                    AbiValue::from(I512::from_u64(15_000)),
                    AbiValue::from(0i64),
                    AbiValue::from(0i64),
                    AbiValue::from(0u8),
                    AbiValue::from(100u8),
                    AbiValue::from(1u8),
                ],
            )
            .unwrap();
        let deleg_data = ABI_PILLARS
            .pack_variable(
                DELEGATION_INFO_VARIABLE_NAME,
                &[AbiValue::from(name.clone())],
            )
            .unwrap();
        let mut znn_key = [0u8; 21];
        znn_key[0] = 8;
        znn_key[1..].copy_from_slice(addr.bytes());

        let mut patch = Patch::new();
        patch.put(
            &join_bytes(&[&pillar_prefix, &get_pillar_info_key(&name)]),
            &pillar_data,
        );
        patch.put(
            &join_bytes(&[&pillar_prefix, &get_delegation_info_key(addr)]),
            &deleg_data,
        );
        for (weight, &id) in (weight..).zip(ids) {
            patch.put(&znn_key, &u256_to_bytes(U256::from_u64(weight)));
            di.apply_patch_id(id, &patch, StateView::Frontier(&empty_view))
                .unwrap();
        }
        di
    }

    #[test]
    fn election_delegations_for_proof_rejects_sibling_reorg_aba() {
        let g_unix = 1_700_000_000u64;
        let pk = vec![0x77u8; 32];
        let addr = pub_key_to_address(&pk);

        let genesis = Momentum {
            version: 1,
            chain_identifier: 1,
            height: 1,
            hash: Hash::new(b"el-aba-g"),
            timestamp_unix: g_unix,
            timestamp: Some(unix_secs_to_system_time(g_unix as i64)),
            public_key: pk.clone(),
            ..Default::default()
        };
        let m2_a = Momentum {
            version: 1,
            chain_identifier: 1,
            height: 2,
            hash: Hash::new(b"el-aba-m2-branch-a"),
            previous_hash: genesis.hash,
            timestamp_unix: g_unix + 2,
            timestamp: Some(unix_secs_to_system_time((g_unix + 2) as i64)),
            public_key: pk,
            ..Default::default()
        };
        let m2_b_id = HashHeight::new(Hash::new(b"el-aba-m2-branch-b"), 2);

        // `DelegationIndex` is at sibling Branch B `(2, m2_b_id.hash)` with 25_000 ZNN.
        let di = index_at(&[m2_b_id], addr, 25_000);
        assert_eq!(di.frontier_id(), m2_b_id);
        assert_eq!(di.frontier_height(), 2);

        // Branch A's pinned store has 10_000 ZNN at `(2, m2_a.hash)`.
        let mut backers_a = HashMap::new();
        backers_a.insert(addr, I512::from_u64(10_000));
        let store_a = Arc::new(AbaStore {
            momentums: vec![genesis.clone(), m2_a.clone()],
            delegations: vec![PillarDelegationDetail::new(
                "alpha",
                addr,
                I512::from_u64(10_000),
                backers_a,
            )],
        });
        let chain: Arc<dyn ConsensusChain> = Arc::new(AbaChain {
            genesis,
            pinned_a: Arc::clone(&store_a),
            m2_a_id: m2_a.identifier(),
            delegations: Arc::clone(&di),
        });
        let db = Arc::new(ConsensusDb::in_memory(16, 16));
        let cfg = ConsensusConfig {
            block_time: 2,
            node_count: 2,
            rand_count: 1,
            counting_zts: ZNN_TOKEN_STANDARD,
        };
        let em = ElectionManager::new_with_config(chain, db, cfg);

        // Tick 2 has proof_time = end(0) = g+4s -> proof_block = m2_a `(2, m2_a.hash)`.
        // Even though `DelegationIndex` is at height 2, its hash is `m2_b_id.hash != m2_a.hash`,
        // so `delegations_for_proof` MUST reject `DelegationIndex` and return Branch A's 10_000!
        let got = em
            .delegations_by_tick_at(Some(store_a.as_ref()), 2)
            .unwrap();
        assert_eq!(got.len(), 1);
        assert_eq!(
            got[0].delegation.weight,
            I512::from_u64(10_000),
            "ElectionManager::delegations_for_proof bled sibling Branch B's DelegationIndex!"
        );
    }

    /// After a rollback the elections are still stored, so nobody asks for the delegations behind
    /// them when the momentums come again. The epoch needs them later, when the index is past them.
    #[test]
    fn delegations_are_kept_for_an_election_that_was_stored_before() {
        let start = 1_700_000_000u64;
        let pk = vec![0x77u8; 32];
        let addr = pub_key_to_address(&pk);
        let momentum = |height: u64, previous: Hash, time: u64| Momentum {
            version: 1,
            chain_identifier: 1,
            height,
            hash: Hash::new(&[height as u8]),
            previous_hash: previous,
            timestamp_unix: start + time,
            timestamp: Some(unix_secs_to_system_time((start + time) as i64)),
            public_key: pk.clone(),
            ..Default::default()
        };
        let genesis = momentum(1, Hash::ZERO, 0);
        let proof = momentum(2, genesis.hash, 2);
        // Ticks take 4 s, so this one is the first after tick 0.
        let next = momentum(3, proof.hash, 4);

        let chain = Arc::new(AbaChain {
            genesis: genesis.clone(),
            pinned_a: Arc::new(AbaStore {
                momentums: vec![genesis, proof.clone(), next.clone()],
                delegations: Vec::new(),
            }),
            m2_a_id: HashHeight::ZERO,
            // The chain brings it to the new momentum before it tells anybody.
            delegations: index_at(&[proof.identifier(), next.identifier()], addr, 25_000),
        });
        let db = Arc::new(ConsensusDb::in_memory(16, 16));
        let stored = gen_election_data(vec![addr], Vec::new());
        db.store_election_result_by_hash(proof.hash, &stored)
            .unwrap();
        let config = ConsensusConfig {
            block_time: 2,
            node_count: 2,
            rand_count: 1,
            counting_zts: ZNN_TOKEN_STANDARD,
        };
        let em = ElectionManager::new_with_config(chain, Arc::clone(&db), config);

        em.insert_momentum(&DetailedMomentum::new(next, Vec::new()));
        let after = db.get_election_result_by_hash(proof.hash).unwrap();
        assert_eq!(*after.unwrap(), stored);
        let mut kept = em.delegation_details_cache.lock();
        let kept = kept.by_proof.get(&proof.hash).expect("kept for the epoch");
        assert_eq!(kept.pillars()[0].weight, I512::from_u64(25_000));
    }
}
