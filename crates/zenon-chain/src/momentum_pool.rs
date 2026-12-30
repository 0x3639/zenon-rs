//! Persistent momentum-chain pool (`chain/momentum_pool.go`).
//!
//! Concrete v2 coordinator owning:
//! - `store: Mutex<VersionedStore>` (rank **`L5`**) with lock-free `AtomicView<FrontierView>`
//!   and `RollbackCache` reader handles.
//! - Coalesced `ChainCache` (`TableId::ChainCache` + `TableId::ChainCacheRb`, `L6` `last_plasma`).
//! - O(1) materialized indexes: [`SporkIndex`], [`TimestampIndex`], [`DelegationIndex`] (`L6`).
//! - Copy-on-write [`MomentumEventHub`] (`L6`, Unlock-Before-Callback Law).
//!
//! CRITICAL LOCK INVARIANT (`OWNERSHIP.tsv` line 10 & `docs/ARCHITECTURE_UPGRADE_PLAN.md` §7.1):
//! `add_momentum_transaction` and `rollback_to` MUST drop `self.store` (`L5`) BEFORE invoking
//! `broadcast_insert_momentum` / `broadcast_delete_momentum` (while still under `L1` `InsertGuard`),
//! because listeners (e.g. `AccountPool`, `L4`) call back into `MomentumPool` & `ChainCache`.

use std::cell::Cell;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

use zenon_abi::definition::Spork;
use zenon_common::atomic_view::AtomicView;
use zenon_common::cancel::CancellationToken;
use zenon_common::logs::targets;
use zenon_common::params::ProtocolParams;
use zenon_common::storage::{KvRead, PrefixedKv};
use zenon_common::sync::{lock_rank, Mutex};
use zenon_common::types::{Address, Hash, HashHeight, ImplementedSpork, PillarDelegationDetail};
use zenon_common::{zdebug, zerror, zinfo, zwarn};
use zenon_nom::{DetailedMomentum, Momentum, MomentumTransaction};
use zenon_store::patch::remove_keys;
use zenon_store::{
    chain_cache_rb_key, entry_by_height_key, height_by_hash_key, FlatOverlay, FrontierView,
    HistoricalStepper, HistoricalView, MomentumCommitInput, Patch, PinnedStagedView, RollbackCache,
    StateView, TableId, TableWrite, VersionedStore, WriteOnceStore, FRONTIER_IDENTIFIER_KEY,
};

use crate::account_pool::Stable;
use crate::cache::position::{chain_cache_position, has_inverses_for_a_reorg, CachePosition};
use crate::chain_cache::{check_cache_rollback_window, ChainCache};
use crate::error::ChainError;
use crate::indexes::{DelegationIndex, SporkIndex, TimestampIndex};
use crate::interface::{InsertGuard, MomentumEventListener};
use crate::momentum::{get_account_store_prefix, MomentumStore};
use crate::momentum_events::MomentumEventHub;
use crate::store::{read_frontier_identifier, Genesis};

/// Momentums per commit while the chain cache is made again (go-zenon-v1 `backfillBatchChunkSize`).
const CACHE_REBUILD_CHUNK: u64 = 256;

/// How often the log says how far that is.
const CACHE_REBUILD_LOG_INTERVAL: Duration = Duration::from_secs(10);

/// One momentum taken off the canonical chain by a rollback, paired with the state patch
/// (with frontier bookkeeping keys stripped) that re-inserts it (`chain.RemovedMomentum`).
#[derive(Clone, Debug)]
pub struct RemovedMomentum {
    pub detailed: DetailedMomentum,
    pub changes: Patch,
}

/// Checks every spork defined on-chain in `store` against `params.implemented_sporks`
/// (`chain.GotAllActiveSporksImplemented`).
///
/// Returns `(just_now, unimplemented)`:
/// - `just_now`: the activated spork whose `enforcement_height == frontier.height`, if any.
/// - `unimplemented`: all activated sporks with `enforcement_height <= frontier.height` absent
///   from `params.implemented_sporks`.
pub fn got_all_active_sporks_implemented<S: KvRead>(
    store: &MomentumStore<S>,
    params: &ProtocolParams,
) -> Result<(Option<Spork>, Vec<Spork>), ChainError> {
    let Some(momentum) = store.get_frontier_momentum()? else {
        return Ok((None, Vec::new()));
    };

    let sporks = store.get_all_defined_sporks()?;
    let mut just_now: Option<Spork> = None;
    let mut unimplemented: Vec<Spork> = Vec::new();

    for spork in sporks {
        if spork.activated
            && spork.enforcement_height <= momentum.height
            && !params.is_spork_implemented(&spork.id)
        {
            unimplemented.push(spork.clone());
        }
        if spork.activated && spork.enforcement_height == momentum.height {
            just_now = Some(spork);
        }
    }

    Ok((just_now, unimplemented))
}

/// The stores of many momentums of one chain in a single walk, from the newest to the oldest
/// (`chain.HistoricalStepper`, see [`HistoricalStepper`]).
pub struct MomentumStepper {
    view: Arc<PinnedStagedView>,
    states: HistoricalStepper,
    genesis: Option<Arc<dyn Genesis>>,
    params: Arc<ProtocolParams>,
}

impl MomentumStepper {
    /// The store of the momentum `identifier`, or `None` if it is not on this chain.
    pub fn step_to(
        &mut self,
        identifier: HashHeight,
    ) -> Result<Option<MomentumStore<HistoricalView>>, ChainError> {
        // Before the walk, which a momentum of another branch is not worth (`IsCanonical`).
        let height = self.view.get(&height_by_hash_key(identifier.hash))?;
        if height.as_deref() != Some(identifier.height.to_be_bytes().as_slice()) {
            return Ok(None);
        }
        let state = self.states.step_to(identifier.height)?;
        Ok(Some(MomentumStore::with_params(
            self.genesis.clone(),
            state,
            Arc::clone(&self.params),
        )))
    }
}

/// Concrete persistent momentum-chain pool (`chain.momentumPool`).
pub struct MomentumPool {
    store: Mutex<VersionedStore>,
    write_once: Arc<WriteOnceStore>,
    frontier_view: Arc<AtomicView<FrontierView>>,
    staged_view: Arc<AtomicView<PinnedStagedView>>,
    rollback_cache: Arc<RollbackCache>,
    location: String,
    genesis: Option<Arc<dyn Genesis>>,
    params: Arc<ProtocolParams>,
    chain_cache: Arc<ChainCache>,
    events: Arc<MomentumEventHub>,
    sporks: Arc<SporkIndex>,
    timestamps: Arc<TimestampIndex>,
    delegations: Arc<DelegationIndex>,
}

impl MomentumPool {
    /// Creates a new [`MomentumPool`] with default Alphanet [`ProtocolParams`]
    /// (`chain.NewMomentumPool`).
    pub fn new(
        store: VersionedStore,
        location: impl Into<String>,
        genesis: Option<Arc<dyn Genesis>>,
    ) -> Arc<Self> {
        Self::with_params(
            store,
            location,
            genesis,
            Arc::new(ProtocolParams::default()),
        )
    }

    /// Creates a new [`MomentumPool`] with explicit [`ProtocolParams`].
    pub fn with_params(
        store: VersionedStore,
        location: impl Into<String>,
        genesis: Option<Arc<dyn Genesis>>,
        params: Arc<ProtocolParams>,
    ) -> Arc<Self> {
        let chain_cache = ChainCache::from_staged(store.shared_staged_view());
        Self::with_parts(store, location, genesis, params, chain_cache)
    }

    /// Creates a new [`MomentumPool`] sharing an existing [`ChainCache`] over `store`.
    pub fn with_parts(
        store: VersionedStore,
        location: impl Into<String>,
        genesis: Option<Arc<dyn Genesis>>,
        params: Arc<ProtocolParams>,
        chain_cache: Arc<ChainCache>,
    ) -> Arc<Self> {
        let write_once = store.write_once();
        let frontier_view = store.shared_frontier_view();
        let staged_view = store.shared_staged_view();
        let rollback_cache = store.rollback_cache();
        let sporks = Arc::new(SporkIndex::new(Arc::clone(&params)));
        let timestamps = TimestampIndex::with_file_in(store.height_log().dir());
        Arc::new(Self {
            store: Mutex::with_rank(store, lock_rank::L5),
            write_once,
            frontier_view,
            staged_view,
            rollback_cache,
            location: location.into(),
            genesis,
            params,
            chain_cache,
            events: Arc::new(MomentumEventHub::new()),
            sporks,
            timestamps: Arc::new(timestamps),
            delegations: Arc::new(DelegationIndex::new()),
        })
    }

    /// Returns the human-readable storage location label (directory path or `"mem"`).
    #[inline]
    #[must_use]
    pub fn location(&self) -> &str {
        &self.location
    }

    /// Returns the [`ProtocolParams`] bound to this pool.
    #[inline]
    #[must_use]
    pub fn params(&self) -> &Arc<ProtocolParams> {
        &self.params
    }

    /// Returns the configured [`Genesis`] descriptor, if any.
    #[inline]
    #[must_use]
    pub fn genesis(&self) -> Option<&Arc<dyn Genesis>> {
        self.genesis.as_ref()
    }

    /// Returns the coalesced [`ChainCache`] sharing this pool's [`VersionedStore`].
    #[inline]
    #[must_use]
    pub fn chain_cache(&self) -> Arc<ChainCache> {
        Arc::clone(&self.chain_cache)
    }

    /// Returns the copy-on-write [`MomentumEventHub`].
    #[inline]
    #[must_use]
    pub fn event_hub(&self) -> Arc<MomentumEventHub> {
        Arc::clone(&self.events)
    }

    /// Returns the O(1) materialized [`SporkIndex`].
    #[inline]
    #[must_use]
    pub fn spork_index(&self) -> &Arc<SporkIndex> {
        &self.sporks
    }

    /// Returns the O(log N) in-RAM [`TimestampIndex`].
    #[inline]
    #[must_use]
    pub fn timestamp_index(&self) -> &Arc<TimestampIndex> {
        &self.timestamps
    }

    /// Returns the O(1) incremental [`DelegationIndex`].
    #[inline]
    #[must_use]
    pub fn delegation_index(&self) -> &Arc<DelegationIndex> {
        &self.delegations
    }

    /// Returns the lock-free shared [`AtomicView<FrontierView>`] (durably flushed state).
    #[inline]
    #[must_use]
    pub fn shared_frontier_view(&self) -> Arc<AtomicView<FrontierView>> {
        Arc::clone(&self.frontier_view)
    }

    /// Clones the latest durably committed [`FrontierView`] lock-free (`0` mutexes).
    #[inline]
    #[must_use]
    pub fn frontier_view(&self) -> Arc<FrontierView> {
        self.frontier_view.load()
    }

    /// The part of the store that merges its files. It can be asked to stop that while others wait
    /// for the store.
    #[inline]
    #[must_use]
    pub fn write_once(&self) -> Arc<WriteOnceStore> {
        Arc::clone(&self.write_once)
    }

    /// Returns the shared 256-shard [`zenon_store::HotStateCache`] used by Stage-3 prefetchers.
    #[must_use]
    pub fn hot_cache(&self) -> Arc<zenon_store::HotStateCache> {
        Arc::clone(&self.store.lock().hot_cache())
    }

    /// Returns the lock-free shared [`AtomicView<PinnedStagedView>`] (linearizable over staged +
    /// frozen + committed momentums, immutably pinned at capture).
    #[inline]
    #[must_use]
    pub fn shared_staged_view(&self) -> Arc<AtomicView<PinnedStagedView>> {
        Arc::clone(&self.staged_view)
    }

    /// Clones the latest immutable [`PinnedStagedView`] lock-free (`0` mutexes).
    #[inline]
    #[must_use]
    pub fn staged_view(&self) -> Arc<PinnedStagedView> {
        self.staged_view.load()
    }

    /// Drains all staged and frozen momentums/consensus writes durably to disk (`L5`, B3 barrier).
    pub fn drain(&self) -> Result<(), ChainError> {
        Ok(self.store.lock().drain()?)
    }

    /// The failed write that has ended the store, if one has, or the panic that has cut one off: it
    /// takes nothing any more, and readers may see momentums that are not on disk.
    pub fn storage_failure(&self) -> Option<String> {
        self.store.lock().fatal_error().map(str::to_owned)
    }

    /// Registers a [`MomentumEventListener`].
    pub fn register(&self, listener: Arc<dyn MomentumEventListener>) {
        self.events.register(listener);
    }

    /// Unregisters a previously registered [`MomentumEventListener`].
    pub fn unregister(&self, listener: &Arc<dyn MomentumEventListener>) {
        self.events.unregister(listener);
    }

    /// Returns a lock-free immutable [`MomentumStore`] over the current staged frontier (`None` if closed).
    #[must_use]
    pub fn get_frontier_momentum_store(&self) -> Option<MomentumStore<Arc<PinnedStagedView>>> {
        let view = self.staged_view.load();
        if view.is_closed() {
            return None;
        }
        Some(MomentumStore::with_params(
            self.genesis.clone(),
            view,
            Arc::clone(&self.params),
        ))
    }

    /// Returns a lock-free [`MomentumStore`] anchored at historical or frontier `identifier`,
    /// or `None` if not on the canonical chain or closed.
    #[must_use]
    pub fn get_momentum_store(
        &self,
        identifier: HashHeight,
    ) -> Option<MomentumStore<Arc<dyn KvRead + Send + Sync>>> {
        self.try_get_momentum_store(identifier).ok().flatten()
    }

    /// Like [`Self::get_momentum_store`], telling a momentum that is not on the canonical chain
    /// (`None`) from a store this node can't open (go-zenon-v1 `GetMomentumStoreAt`).
    pub fn try_get_momentum_store(
        &self,
        identifier: HashHeight,
    ) -> Result<Option<MomentumStore<Arc<dyn KvRead + Send + Sync>>>, ChainError> {
        self.momentum_store_in(self.staged_view.load(), identifier)
    }

    /// The same on the chain that `view` shows, whatever became of it since
    /// (`MomentumPool.OpenHistoricalStepper`).
    pub fn momentum_store_in(
        &self,
        view: Arc<PinnedStagedView>,
        identifier: HashHeight,
    ) -> Result<Option<MomentumStore<Arc<dyn KvRead + Send + Sync>>>, ChainError> {
        if view.is_closed() {
            return Err(ChainError::MomentumPoolClosed);
        }
        let frontier = view.frontier();
        let kv: Arc<dyn KvRead + Send + Sync> = if frontier == identifier {
            view
        } else {
            if identifier.height == 0 || identifier.height > frontier.height {
                return Ok(None);
            }
            let hv = view.historical_view(identifier.height, &self.rollback_cache)?;
            if read_frontier_identifier(&hv)? != identifier {
                return Ok(None);
            }
            Arc::new(hv)
        };
        Ok(Some(MomentumStore::with_params(
            self.genesis.clone(),
            kv,
            Arc::clone(&self.params),
        )))
    }

    /// Walks back through the stores of the momentums on the chain that `view` shows
    /// (`MomentumPool.OpenHistoricalStepper`).
    #[must_use]
    pub fn momentum_stepper_in(&self, view: Arc<PinnedStagedView>) -> MomentumStepper {
        MomentumStepper {
            states: HistoricalStepper::new(Arc::clone(&view)),
            view,
            genesis: self.genesis.clone(),
            params: Arc::clone(&self.params),
        }
    }

    /// Returns an independent copy of the stored state [`Patch`] (including frontier bookkeeping
    /// keys) for staged or committed momentum `identifier`, or `None` if absent (`momentumPool.GetMomentumPatch`).
    #[must_use]
    pub fn get_momentum_patch(&self, identifier: HashHeight) -> Option<Patch> {
        let view = self.staged_view.load();
        if view.is_closed() || identifier.height == 0 || identifier.height > view.frontier().height
        {
            return None;
        }
        let bytes = view.read_momentum(identifier.height).ok()??;
        let momentum = Momentum::deserialize(&bytes).ok()?;
        if momentum.hash != identifier.hash {
            return None;
        }
        view.read_patch(identifier.height).ok()?
    }

    /// Returns the latest canonical momentum strictly before `timestamp` using the O(log N)
    /// in-RAM [`TimestampIndex`] (O(1) staged/hot-cache hit or 1 `HeightLog` `pread`).
    pub fn get_momentum_before_time(
        &self,
        timestamp: SystemTime,
    ) -> Result<Option<Momentum>, ChainError> {
        let view = self.staged_view.load();
        if view.is_closed() {
            return Err(ChainError::Store(zenon_store::StoreError::Closed));
        }
        let frontier = view.frontier();
        if frontier.height == 0 {
            return Ok(None);
        }
        if let Some(opt_h) = self
            .timestamps
            .height_before_time_if_frontier(frontier, timestamp)
        {
            let Some(h) = opt_h else {
                return Ok(None);
            };
            let bytes = view.read_momentum(h)?.ok_or_else(|| {
                ChainError::Other(format!(
                    "get_momentum_before_time: missing momentum at indexed height {h}"
                ))
            })?;
            return Ok(Some(Momentum::deserialize(&bytes)?));
        }
        // Fallback when `TimestampIndex` has not been bootstrapped yet or frontier moved/reorged.
        let store =
            MomentumStore::with_params(self.genesis.clone(), view, Arc::clone(&self.params));
        store.get_momentum_before_time(timestamp)
    }

    /// Whether `implemented` is active at the published frontier (`MomentumStore.IsSporkActive`).
    /// It is not if the pool is closed or the sporks can't be read.
    ///
    /// Reads one view of the store. [`SporkIndex`] moves before a momentum is published, and back
    /// if that fails, so it can be ahead of the frontier or on another branch.
    #[must_use]
    pub fn is_spork_active(&self, implemented: &ImplementedSpork) -> bool {
        self.get_frontier_momentum_store()
            .is_some_and(|store| store.is_spork_active(implemented).unwrap_or(false))
    }

    /// O(1) materialized pillar delegation weights backed by [`DelegationIndex`].
    #[inline]
    #[must_use]
    pub fn compute_pillar_delegations(&self) -> Vec<PillarDelegationDetail> {
        self.delegations.compute_pillar_delegations()
    }

    /// Bootstraps all three O(1) materialized indexes (`SporkIndex`, `TimestampIndex`,
    /// `DelegationIndex`) from the current pinned staged view.
    pub fn bootstrap_indexes(&self) -> Result<(), ChainError> {
        let view = self.staged_view.load();
        self.bootstrap_indexes_from_pinned(&view)
    }

    fn bootstrap_indexes_from_pinned(&self, view: &PinnedStagedView) -> Result<(), ChainError> {
        let frontier = view.frontier();
        self.sporks
            .bootstrap_from_state_view(StateView::Pinned(view), frontier.height)?;
        self.timestamps.bootstrap_from_pinned_id(view, frontier)?;
        self.delegations
            .bootstrap_from_state_view_id(StateView::Pinned(view), frontier)?;
        Ok(())
    }

    /// Brings a chain cache that is not at the frontier there (go-zenon-v1 `ChainCache.Init`, which
    /// `NewMomentumPool` calls). One that is ahead, because a rollback was cut off, goes back. One
    /// that stopped at an earlier momentum of this chain goes on from the stored momentums and
    /// their patches. Any other one is emptied and made from height 1, also one that could not
    /// follow a reorg.
    ///
    /// Every commit leaves a cache that a later call goes on from. `cancel` ends it between two.
    pub fn align_chain_cache(
        &self,
        _insert_guard: &InsertGuard<'_>,
        cancel: &CancellationToken,
    ) -> Result<(), ChainError> {
        let mut store = self.store.lock();
        if self.chain_cache.is_stopped() {
            return Err(ChainError::cache_stopped());
        }
        store.drain()?;
        let frontier = store.staged_frontier();
        let (position, cached) = chain_cache_position(&store.frontier_view(), frontier)?;
        let mut kept = match position {
            CachePosition::Aligned | CachePosition::Ahead => Some(frontier.height),
            CachePosition::Behind => Some(cached.height),
            CachePosition::Empty | CachePosition::Unusable => None,
        };
        if let Some(height) = kept {
            if !has_inverses_for_a_reorg(&store.frontier_view(), height, frontier.height)? {
                kept = None;
            }
        }
        if kept == Some(frontier.height) {
            if position == CachePosition::Ahead {
                store.pop_chain_cache(frontier.height)?;
                self.chain_cache.invalidate_last_plasma();
                zinfo!(
                    target: targets::CHAIN,
                    submodule = "chain-cache",
                    from_identifier = ?cached,
                    to_identifier = ?frontier,
                    "took the chain cache back to the frontier of the chain"
                );
            }
            return Ok(());
        }

        let from = kept.unwrap_or(0);
        let started = Instant::now();
        zwarn!(
            target: targets::CHAIN,
            submodule = "chain-cache",
            cache_identifier = ?cached,
            frontier_identifier = ?frontier,
            from_height = from + 1,
            "the chain cache is not at the frontier of the chain, or can't follow a reorg from \
             there. The node rebuilds it before it starts, and goes on with that at its next start \
             if it is stopped meanwhile"
        );
        if kept.is_none() {
            store.clear_chain_cache()?;
        }
        self.chain_cache.invalidate_last_plasma();

        let mut done = from;
        let mut logged = started;
        while done < frontier.height {
            if cancel.is_cancelled() {
                return Err(ChainError::CacheRebuildCancelled);
            }
            // One view per commit, so that the database can use the space of old ones again.
            let view = store.pinned_staged_view();
            let momentums = MomentumStore::with_params(
                self.genesis.clone(),
                Arc::clone(&view),
                Arc::clone(&self.params),
            );
            let end = frontier.height.min(done + CACHE_REBUILD_CHUNK);
            for height in done + 1..=end {
                let staged = self.stage_chain_cache(&mut store, &momentums, &view, height);
                staged.map_err(|err| {
                    ChainError::Other(format!(
                        "can't rebuild the chain cache at height {height}: {err}"
                    ))
                })?;
            }
            store.flush_if_idle()?;
            done = end;
            if logged.elapsed() >= CACHE_REBUILD_LOG_INTERVAL {
                logged = Instant::now();
                zinfo!(
                    target: targets::CHAIN,
                    submodule = "chain-cache",
                    height = done,
                    frontier_height = frontier.height,
                    percent = (done - from) * 100 / (frontier.height - from),
                    "rebuilding the chain cache"
                );
            }
        }
        store.drain()?;
        zinfo!(
            target: targets::CHAIN,
            submodule = "chain-cache",
            momentums = done - from,
            elapsed = ?started.elapsed(),
            "rebuilt the chain cache"
        );
        Ok(())
    }

    /// Empties the chain cache. The next [`Self::align_chain_cache`] makes it again.
    pub fn clear_chain_cache(&self, _insert_guard: &InsertGuard<'_>) -> Result<(), ChainError> {
        self.store.lock().clear_chain_cache()?;
        self.chain_cache.invalidate_last_plasma();
        Ok(())
    }

    /// Stages what the momentum at `height` of `view` changes in the chain cache.
    fn stage_chain_cache(
        &self,
        store: &mut VersionedStore,
        momentums: &MomentumStore<Arc<PinnedStagedView>>,
        view: &PinnedStagedView,
        height: u64,
    ) -> Result<(), ChainError> {
        let missing = |what: &str| ChainError::Other(format!("the {what} is missing"));
        let momentum = momentums.get_momentum_by_height(height)?;
        let momentum = momentum.ok_or_else(|| missing("momentum"))?;
        let patch = view.read_patch(height)?.ok_or_else(|| missing("patch"))?;
        let detailed = momentums.stored_blocks_of(&momentum)?;
        let cache_patch = self.chain_cache.extract_momentum_patch(
            &detailed,
            &patch,
            StateView::Staged(&store.staged_view()),
        )?;
        Ok(store.stage_chain_cache(momentum.identifier(), cache_patch)?)
    }

    /// Reads a node-local metadata entry from `TableId::NomMeta` (`L5`).
    pub fn get_metadata(&self, key: &[u8]) -> Result<Option<Vec<u8>>, ChainError> {
        Ok(self.store.lock().get_metadata(key)?)
    }

    /// Durably writes a node-local metadata entry into `TableId::NomMeta` (`L5`).
    pub fn put_metadata(&self, key: &[u8], value: &[u8]) -> Result<(), ChainError> {
        Ok(self.store.lock().put_metadata(key, value)?)
    }

    /// Reads an entry from `TableId::Consensus` lock-free through the pinned staged view
    /// (`B_staging -> B_frozen -> FrontierView`).
    pub fn get_consensus(&self, key: &[u8]) -> Result<Option<Vec<u8>>, ChainError> {
        let view = self.staged_view.load();
        Ok(PinnedStagedView::get(&view, TableId::Consensus, key)?)
    }

    /// Stages `(key, value)` into `TableId::Consensus` (`L5`); immediately readable via
    /// `PinnedStagedView` and flushed atomically with the next Stage-5 batch commit or `drain()`.
    pub fn put_consensus(&self, key: &[u8], value: &[u8]) -> Result<(), ChainError> {
        Ok(self.store.lock().put_consensus(key, value)?)
    }

    /// Stages a deletion of `key` from `TableId::Consensus` (`L5`); immediately reflected via
    /// `PinnedStagedView` and flushed atomically with the next Stage-5 batch commit or `drain()`.
    pub fn delete_consensus(&self, key: &[u8]) -> Result<(), ChainError> {
        Ok(self.store.lock().delete_consensus(key)?)
    }

    /// Atomically stages `ops` (`Put`/`Delete`) into `TableId::Consensus` (`L5`); flushed with
    /// the next Stage-5 batch commit or `drain()`.
    pub fn put_consensus_batch(&self, ops: &[TableWrite]) -> Result<(), ChainError> {
        Ok(self.store.lock().put_consensus_batch(ops)?)
    }

    /// Stops `ChainCache` and cleanly drains/closes the underlying [`VersionedStore`] (`L5`).
    pub fn stop(&self) -> Result<(), ChainError> {
        // Whoever has the store may wait for a merge of its files.
        self.write_once.stop_merging();
        self.chain_cache.stop();
        Ok(self.store.lock().stop()?)
    }

    /// Atomically commits `transaction` across `VersionedStore` (`NomState` + coalesced
    /// `ChainCache` + `ChainCacheRb`) and updates `SporkIndex`, `TimestampIndex`, and
    /// `DelegationIndex` under `L5`, rolling back cleanly on any post-stage validation failure
    /// and dropping `L5` BEFORE broadcasting `insert_momentum`.
    pub fn add_momentum_transaction(
        &self,
        insert_guard: &InsertGuard<'_>,
        transaction: MomentumTransaction,
    ) -> Result<(), ChainError> {
        self.add_noting_changes(insert_guard, transaction, &Cell::new(false))
    }

    /// [`Self::add_momentum_transaction`], which sets `has_changed` right before the first change.
    pub(crate) fn add_noting_changes(
        &self,
        _insert_guard: &InsertGuard<'_>,
        transaction: MomentumTransaction,
        has_changed: &Cell<bool>,
    ) -> Result<(), ChainError> {
        let momentum = transaction.momentum;
        let nom_patch = transaction.changes.unwrap_or_default();
        let id = momentum.identifier();
        zdebug!(
            target: targets::CHAIN,
            submodule = "momentum-pool",
            identifier = ?id,
            "inserting new momentum"
        );

        let momentum_proto = momentum.serialize()?;
        let expected_prev = if momentum.height <= 1 {
            HashHeight::ZERO
        } else {
            HashHeight::new(momentum.previous_hash, momentum.height - 1)
        };

        let (detailed, just_now) = {
            let mut store = self.store.lock();
            if self.chain_cache.is_stopped() {
                return Err(ChainError::cache_stopped());
            }

            let prev_frontier = store.staged_frontier();
            if expected_prev != prev_frontier
                || momentum.height != prev_frontier.height.saturating_add(1)
            {
                return Err(ChainError::Store(zenon_store::StoreError::InvalidArgument(
                    format!(
                        "momentum {id:?} (prev {expected_prev:?}) does not extend frontier {prev_frontier:?}"
                    ),
                )));
            }

            let base_view = store.pinned_staged_view();
            // Ensure indexes are synced if this pool was opened over a pre-populated store
            // without a prior `Chain::init()` call.
            if prev_frontier.height > 0
                && (self.timestamps.frontier_id() != prev_frontier
                    || self.delegations.frontier_id() != prev_frontier)
            {
                self.bootstrap_indexes_from_pinned(&base_view)?;
            }

            // Staging publishes the momentum to lock-free readers and may hand it to the Stage-5
            // flusher, so a momentum this node must reject is refused before that point.
            let just_now = self.check_sporks_before_commit(&momentum, &nom_patch)?;

            // Without the executed blocks they are read back over a temporary `FlatOverlay`, so
            // `ChainCache` extraction observes them BEFORE atomic staging.
            let detailed = if let Some(account_blocks) = transaction.account_blocks {
                DetailedMomentum::new(momentum.clone(), account_blocks)
            } else if momentum.content.0.is_empty() {
                DetailedMomentum::new(momentum.clone(), Vec::new())
            } else {
                let staged = store.staged_view();
                let mut overlay = FlatOverlay::new(StateView::Staged(&staged), TableId::NomState);
                overlay.apply_patch(&nom_patch);
                let ms = MomentumStore::with_params(
                    self.genesis.clone(),
                    &overlay,
                    Arc::clone(&self.params),
                );
                ms.prefetch_momentum(&momentum)?
            };

            // Extract coalesced `TableId::ChainCache` patch against `base_height = height - 1`.
            let cache_patch = {
                let staged = store.staged_view();
                self.chain_cache.extract_momentum_patch(
                    &detailed,
                    &nom_patch,
                    StateView::Staged(&staged),
                )?
            };

            let input = MomentumCommitInput {
                identifier: id,
                momentum_proto,
                nom_patch: nom_patch.clone(),
                chain_cache_patch: cache_patch,
                consensus_ops: Vec::new(),
                meta_ops: Vec::new(),
            };

            // Stage into `B_staging` without per-momentum synchronous `drain()`, allowing the
            // double-buffered Stage-5 flusher to coalesce writes up to `flush_max_count`,
            // `flush_max_bytes` (`64 MiB`), or `flush_max_age` (when checked via `flush_if_idle`
            // or a subsequent write) per `fdatasync`. Readers observe staged state immediately via
            // `AtomicView<PinnedStagedView>`.
            //
            // The spork index moves first: a reader that sees the new frontier must never be
            // answered from the previous height's sporks.
            has_changed.set(true);
            self.sporks.apply_patch(momentum.height, &nom_patch)?;
            if let Err(err) = store.stage_momentum_checked(input, expected_prev) {
                self.chain_cache.on_rollback(prev_frontier.height);
                let cause = ChainError::Store(err);
                return Err(
                    match self
                        .sporks
                        .unwind_to_state_view(prev_frontier.height, StateView::Pinned(&base_view))
                    {
                        Ok(()) => cause,
                        Err(rollback_err) => ChainError::CanonicalStateUncertain {
                            cause: Box::new(cause),
                            rollback_err: Box::new(rollback_err),
                        },
                    },
                );
            }

            // Remaining index updates: any failure rolls back `VersionedStore`, `ChainCache`, and
            // all 3 materialized indexes atomically!
            let post_stage_res = self
                .delegations
                .apply_patch_id(id, &nom_patch, StateView::Pinned(&base_view))
                .and_then(|()| self.timestamps.push_with_hash(id, momentum.timestamp_unix));
            if let Err(cause) = post_stage_res {
                return Err(self.rollback_failed_insert(
                    &mut store,
                    prev_frontier.height,
                    cause,
                    id,
                ));
            }

            (detailed, just_now)
            // MANDATORY: `store` (`L5`) is DROPPED here BEFORE broadcasting!
        };

        self.events.broadcast_insert_momentum(&detailed);

        if let Some(spork) = just_now {
            zinfo!(
                target: targets::CHAIN,
                submodule = "momentum-pool",
                spork = %spork.name,
                height = momentum.height,
                "just activated spork"
            );
        }

        Ok(())
    }

    /// Rejects `momentum` if any spork active at its height, including those its own `patch`
    /// writes, is not implemented by this node (`validateSingleSporkBeforeCommitLocked`).
    /// Returns the spork whose enforcement starts at this height, if any.
    fn check_sporks_before_commit(
        &self,
        momentum: &Momentum,
        patch: &Patch,
    ) -> Result<Option<Spork>, ChainError> {
        let (just_now, unimplemented) =
            self.sporks
                .probe_patch(momentum.height, patch, &self.params)?;
        if unimplemented.is_empty() {
            return Ok(just_now);
        }
        let spork_ids: Vec<Hash> = unimplemented.iter().map(|s| s.id).collect();
        let names: Vec<String> = unimplemented.iter().map(|s| s.name.to_string()).collect();
        zerror!(
            target: targets::CHAIN,
            submodule = "momentum-pool",
            hash = %momentum.hash,
            height = momentum.height,
            unimplemented = ?names,
            "can't insert momentum because don't have all sporks implemented"
        );
        let message = format!(
            "chain: unknown active spork enforced at momentum height: height={} spork={}",
            momentum.height, spork_ids[0]
        );
        Err(ChainError::UnimplementedSporks {
            hash: momentum.hash,
            height: momentum.height,
            spork_ids,
            message,
        })
    }

    fn rollback_failed_insert(
        &self,
        store: &mut VersionedStore,
        prev_height: u64,
        cause: ChainError,
        identifier: HashHeight,
    ) -> ChainError {
        if let Err(pop_err) = store.pop_to(prev_height) {
            zerror!(
                target: targets::CHAIN,
                submodule = "momentum-pool",
                reason = %pop_err,
                cause = %cause,
                identifier = ?identifier,
                "failed to roll back canonical chain after failed momentum insertion"
            );
            return ChainError::CanonicalStateUncertain {
                cause: Box::new(cause),
                rollback_err: Box::new(ChainError::Store(pop_err)),
            };
        }
        let restored = store.frontier_view();
        let restored_id = restored.frontier();
        self.chain_cache.on_rollback(prev_height);
        self.timestamps.truncate_to_id(restored_id);
        if let Err(idx_err) = self
            .sporks
            .unwind_to(prev_height, &restored)
            .and_then(|()| self.delegations.unwind_to_id(restored_id, &restored))
        {
            return ChainError::CanonicalStateUncertain {
                cause: Box::new(cause),
                rollback_err: Box::new(idx_err),
            };
        }
        cause
    }

    /// Captures all canonical momentums strictly above `identifier` along with their stripped
    /// forward state patches (`chain.CaptureBranchAbove`), ready for rollback & re-application.
    pub fn capture_branch_above(
        &self,
        _insert_guard: &InsertGuard<'_>,
        identifier: HashHeight,
    ) -> Result<Vec<RemovedMomentum>, ChainError> {
        let view = {
            let store = self.store.lock();
            store.pinned_staged_view()
        };
        if view.is_closed() {
            return Err(ChainError::Store(zenon_store::StoreError::Closed));
        }

        capture_branch_above_in_store(
            &self.genesis,
            &self.params,
            view.clone(),
            |height| view.read_patch(height).map_err(ChainError::from),
            identifier,
        )
    }

    /// Rolls back the canonical chain, coalesced `ChainCache`, and all three materialized indexes
    /// one height at a time down to `identifier`, dropping `L5` BEFORE each `delete_momentum`
    /// broadcast and wrapping any failure after `>= 1` pop in [`ChainError::CanonicalStateUncertain`].
    pub fn rollback_to(
        &self,
        _insert_guard: &InsertGuard<'_>,
        identifier: HashHeight,
    ) -> Result<(), ChainError> {
        zinfo!(
            target: targets::CHAIN,
            submodule = "momentum-pool",
            to_identifier = ?identifier,
            "rollbacking momentums"
        );

        // Validate target is on the canonical chain before mutating anything.
        {
            let store = self.store.lock();
            zinfo!(
                target: targets::CHAIN,
                submodule = "momentum-pool",
                identifier = ?identifier,
                "preparing to rollback momentums"
            );
            let view = store.pinned_staged_view();
            if view.is_closed() {
                return Err(ChainError::Store(zenon_store::StoreError::Closed));
            }
            let ms = MomentumStore::with_params(
                self.genesis.clone(),
                Arc::clone(&view),
                Arc::clone(&self.params),
            );
            let frontier = ms.identifier()?;
            let frontier_height = frontier.height;
            if identifier.height > frontier_height {
                return Err(ChainError::Other(format!(
                    "can't rollback momentums. Target height {} exceeds frontier height {frontier_height}",
                    identifier.height
                )));
            }
            let Some(momentum) = ms.get_momentum_by_height(identifier.height)? else {
                return Err(ChainError::Other(format!(
                    "can't rollback momentums. No momentum at height {} for {identifier:?}",
                    identifier.height
                )));
            };
            if momentum.hash != identifier.hash {
                return Err(ChainError::Other(format!(
                    "can't rollback momentums. Expected {:?} but got {identifier:?} instead",
                    momentum.identifier()
                )));
            }

            // `NomState` and the coalesced `ChainCache` roll back together, one height at a
            // time, so every popped height needs its `ChainCacheRb` inverse. Refuse the whole
            // rollback up front (Go `chainCache.rollbackTo` checks the window before its first
            // `Pop`) instead of failing at the window edge after popping part of the range.
            check_cache_rollback_window(frontier, identifier)?;
            for below in identifier.height..frontier_height {
                let height = below + 1;
                let rollback = PinnedStagedView::get(
                    &view,
                    TableId::ChainCacheRb,
                    &chain_cache_rb_key(height),
                )?;
                if rollback.is_none() {
                    return Err(ChainError::Other(format!(
                        "can't rollback momentums to {identifier:?}. Height {height} is outside the chain cache rollback window"
                    )));
                }
            }
        }

        let mut popped: usize = 0;
        let wrap_rollback_err = |popped: usize, err: ChainError| -> ChainError {
            if popped == 0 {
                err
            } else {
                ChainError::CanonicalStateUncertain {
                    cause: Box::new(ChainError::Other(format!(
                        "canonical rollback to {identifier:?} stopped after {popped} successful pop(s)"
                    ))),
                    rollback_err: Box::new(err),
                }
            }
        };

        loop {
            let detailed = {
                let mut store = self.store.lock();
                let view = store.pinned_staged_view();
                if view.is_closed() {
                    return Err(wrap_rollback_err(
                        popped,
                        ChainError::Store(zenon_store::StoreError::Closed),
                    ));
                }
                let ms = MomentumStore::with_params(
                    self.genesis.clone(),
                    view,
                    Arc::clone(&self.params),
                );
                let frontier = match ms.get_frontier_momentum() {
                    Ok(Some(f)) => f,
                    Ok(None) => {
                        return Err(wrap_rollback_err(
                            popped,
                            ChainError::Other("frontier momentum is nil".into()),
                        ));
                    }
                    Err(err) => return Err(wrap_rollback_err(popped, err)),
                };

                if frontier.height == identifier.height {
                    break;
                }
                if frontier.height < identifier.height {
                    return Err(wrap_rollback_err(
                        popped,
                        ChainError::Other(format!(
                            "can't rollback momentums. Frontier height {} dropped below target {identifier:?}",
                            frontier.height
                        )),
                    ));
                }

                zinfo!(
                    target: targets::CHAIN,
                    submodule = "momentum-pool",
                    momentum_identifier = ?frontier.identifier(),
                    "rollbacking"
                );
                let detailed = match ms.stored_blocks_of(&frontier) {
                    Ok(d) => d,
                    Err(err) => return Err(wrap_rollback_err(popped, err)),
                };

                let next_height = frontier.height - 1;
                if let Err(err) = store.pop_to(next_height) {
                    return Err(wrap_rollback_err(popped, ChainError::Store(err)));
                }
                popped += 1;

                let restored = store.frontier_view();
                let restored_id = restored.frontier();
                self.chain_cache.on_rollback(next_height);
                self.timestamps.truncate_to_id(restored_id);
                if let Err(err) = self
                    .sporks
                    .unwind_to(next_height, &restored)
                    .and_then(|()| self.delegations.unwind_to_id(restored_id, &restored))
                {
                    return Err(wrap_rollback_err(popped, err));
                }

                detailed
                // MANDATORY: `store` (`L5`) is DROPPED here BEFORE broadcasting!
            };

            self.events.broadcast_delete_momentum(&detailed);
        }

        Ok(())
    }
}

/// Compatibility alias for downstream crates still referring to `MomentumPoolImpl`.
pub type MomentumPoolImpl = MomentumPool;

impl Stable for MomentumPool {
    fn get_stable_account_kv(&self, address: Address) -> Arc<dyn KvRead + Send + Sync> {
        Arc::new(PrefixedKv::new(
            self.staged_view.load(),
            get_account_store_prefix(address),
        ))
    }

    fn get_frontier_momentum_store(&self) -> Option<MomentumStore<Arc<dyn KvRead + Send + Sync>>> {
        let view = self.staged_view.load();
        if view.is_closed() {
            return None;
        }
        let kv: Arc<dyn KvRead + Send + Sync> = view;
        Some(MomentumStore::with_params(
            self.genesis.clone(),
            kv,
            Arc::clone(&self.params),
        ))
    }
}

/// Convenience constructor mirroring Go's `chain.NewMomentumPool`.
pub fn new_momentum_pool(
    store: VersionedStore,
    location: impl Into<String>,
    genesis: Option<Arc<dyn Genesis>>,
) -> Arc<MomentumPool> {
    MomentumPool::new(store, location, genesis)
}

/// Convenience constructor with explicit [`ProtocolParams`].
pub fn new_momentum_pool_with_params(
    store: VersionedStore,
    location: impl Into<String>,
    genesis: Option<Arc<dyn Genesis>>,
    params: Arc<ProtocolParams>,
) -> Arc<MomentumPool> {
    MomentumPool::with_params(store, location, genesis, params)
}

fn capture_branch_above_in_store<S, F>(
    genesis: &Option<Arc<dyn Genesis>>,
    params: &Arc<ProtocolParams>,
    kv: S,
    mut read_patch: F,
    identifier: HashHeight,
) -> Result<Vec<RemovedMomentum>, ChainError>
where
    S: KvRead,
    F: FnMut(u64) -> Result<Option<Patch>, ChainError>,
{
    let ms = MomentumStore::with_params(genesis.clone(), kv, Arc::clone(params));
    let target = ms.get_momentum_by_height(identifier.height)?;
    if target.as_ref().is_none_or(|t| t.hash != identifier.hash) {
        return Err(ChainError::Other(format!(
            "can't capture branch above {identifier:?}. Not on the canonical chain"
        )));
    }
    let frontier = ms
        .get_frontier_momentum()?
        .ok_or_else(|| ChainError::Other("frontier momentum is nil".into()))?;

    let Some(start_height) = identifier.height.checked_add(1) else {
        return Ok(Vec::new());
    };
    if frontier.height < start_height {
        return Ok(Vec::new());
    }
    let cap = usize::try_from(frontier.height - identifier.height)
        .unwrap_or(1024)
        .min(1024);
    let mut removed = Vec::with_capacity(cap);
    for height in start_height..=frontier.height {
        let Some(momentum) = ms.get_momentum_by_height(height)? else {
            return Err(ChainError::Other(format!(
                "can't capture branch above {identifier:?}. Missing momentum at height {height}"
            )));
        };
        let detailed = ms.prefetch_momentum(&momentum)?;
        let Some(stored) = read_patch(height)? else {
            return Err(ChainError::Other(format!(
                "can't capture branch above {identifier:?}. Missing patch for momentum {:?}",
                momentum.identifier()
            )));
        };
        let h_by_hash_k = height_by_hash_key(momentum.hash);
        let entry_by_h_k = entry_by_height_key(momentum.height);
        let changes = remove_keys(
            &stored,
            &[
                FRONTIER_IDENTIFIER_KEY,
                h_by_hash_k.as_slice(),
                entry_by_h_k.as_slice(),
            ],
        );
        removed.push(RemovedMomentum { detailed, changes });
    }
    Ok(removed)
}

#[cfg(test)]
mod tests {
    use std::error::Error as _;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
    use std::time::{Duration, UNIX_EPOCH};

    use zenon_abi::definition::{PILLAR_INFO_KEY_PREFIX, SPORK_INFO_PREFIX};
    use zenon_common::bytes::{join_bytes, uint64_to_bytes};
    use zenon_common::logs::SaveLogs;
    use zenon_common::types::{AccountHeader, Address, Hash, PILLAR_CONTRACT, SPORK_CONTRACT};
    use zenon_nom::{Momentum, MomentumContent};
    use zenon_store::{
        encode_cache_value, FlushPolicy, HeightLog, HeightLogConfig, MemEngine, StateBackend,
        StateSnapshot, StoreConfig, StoreError, WriteBatch,
    };

    use crate::account::{CHAIN_PLASMA_KEY, STORAGE_KEY_PREFIX};
    use crate::cache::account::chain_plasma_key_prefix_arr;
    use crate::momentum::ACCOUNT_STORE_PREFIX;

    use super::*;

    static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(tag: &str) -> Self {
            let n = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
            let p = std::env::temp_dir().join(format!(
                "zenon_chain_mpool_{tag}_{}_{}",
                std::process::id(),
                n
            ));
            let _ = std::fs::remove_dir_all(&p);
            std::fs::create_dir_all(&p).unwrap();
            Self(p)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// Test-only `StateBackend` wrapper around `MemEngine` that fails the N-th `commit_batch` call
    /// (allowing exact verification of clean rollback & `CanonicalStateUncertain` error wrapping
    /// with ZERO production fault hooks).
    struct FaultBackend {
        inner: MemEngine,
        commit_calls: AtomicUsize,
        fail_on_call: AtomicUsize, // 0 = disabled, N >= 1 = fail on N-th commit_batch call
        err_msg: Mutex<String>,
        /// Runs at the start of every `commit_batch`, so a test can record what a concurrent
        /// reader sees at that exact point instead of racing a polling thread.
        on_commit: Mutex<Option<Box<dyn Fn() + Send + Sync>>>,
    }

    impl FaultBackend {
        fn new() -> Arc<Self> {
            Arc::new(Self {
                inner: MemEngine::new(),
                commit_calls: AtomicUsize::new(0),
                fail_on_call: AtomicUsize::new(0),
                err_msg: Mutex::new("injected backend failure".into()),
                on_commit: Mutex::new(None),
            })
        }

        fn arm_fail_after(&self, ok_commits: usize, msg: &str) {
            let cur = self.commit_calls.load(Ordering::SeqCst);
            *self.err_msg.lock() = msg.to_string();
            self.fail_on_call
                .store(cur + ok_commits + 1, Ordering::SeqCst);
        }
    }

    impl StateBackend for FaultBackend {
        fn snapshot(&self) -> Result<Arc<dyn StateSnapshot>, StoreError> {
            self.inner.snapshot()
        }

        fn commit_batch(&self, batch: WriteBatch) -> Result<u64, StoreError> {
            let call = self.commit_calls.fetch_add(1, Ordering::SeqCst) + 1;
            if let Some(observe) = self.on_commit.lock().as_ref() {
                observe();
            }
            let fail_at = self.fail_on_call.load(Ordering::SeqCst);
            if fail_at != 0 && call == fail_at {
                return Err(StoreError::Io(std::io::Error::other(
                    self.err_msg.lock().clone(),
                )));
            }
            self.inner.commit_batch(batch)
        }
    }

    fn test_store_cfg() -> StoreConfig {
        StoreConfig {
            hot_cache_bytes: 64 * 1024,
            flush_policy: FlushPolicy {
                max_count: 1,
                ..FlushPolicy::default()
            },
            ..StoreConfig::default()
        }
    }

    fn open_pool_with_fault(tag: &str) -> (TempDir, Arc<FaultBackend>, Arc<MomentumPool>) {
        open_pool_with_fault_cfg(tag, test_store_cfg())
    }

    fn open_pool_with_fault_cfg(
        tag: &str,
        cfg: StoreConfig,
    ) -> (TempDir, Arc<FaultBackend>, Arc<MomentumPool>) {
        let (dir, backend, store) = open_store_with_fault(tag, cfg);
        let pool = new_momentum_pool(store, "mem", None);
        (dir, backend, pool)
    }

    fn open_store_with_fault(
        tag: &str,
        cfg: StoreConfig,
    ) -> (TempDir, Arc<FaultBackend>, VersionedStore) {
        let dir = TempDir::new(tag);
        let backend = FaultBackend::new();
        let hlog = Arc::new(HeightLog::open_with(&dir.0, HeightLogConfig::default()).unwrap());
        let store = VersionedStore::from_parts_in_dir(
            Arc::clone(&backend) as Arc<dyn StateBackend>,
            hlog,
            None,
            cfg,
        )
        .unwrap();
        (dir, backend, store)
    }

    fn open_pool(tag: &str) -> (TempDir, Arc<MomentumPool>) {
        let (dir, _, pool) = open_pool_with_fault(tag);
        (dir, pool)
    }

    struct FakeMomentumListener {
        inserts: AtomicUsize,
        deletes: AtomicUsize,
        callback_pool: Option<Arc<MomentumPool>>,
    }

    impl FakeMomentumListener {
        fn new() -> Arc<Self> {
            Arc::new(Self {
                inserts: AtomicUsize::new(0),
                deletes: AtomicUsize::new(0),
                callback_pool: None,
            })
        }
    }

    impl MomentumEventListener for FakeMomentumListener {
        fn insert_momentum(&self, _: &DetailedMomentum) {
            if let Some(ref pool) = self.callback_pool {
                // Re-enters MomentumPool reads & L6 indexes — verifies L5 was dropped!
                let _ = pool.get_frontier_momentum_store();
                let _ = pool.compute_pillar_delegations();
            }
            self.inserts.fetch_add(1, Ordering::SeqCst);
        }

        fn delete_momentum(&self, _: &DetailedMomentum) {
            if let Some(ref pool) = self.callback_pool {
                let _ = pool.get_frontier_momentum_store();
                let _ = pool.compute_pillar_delegations();
            }
            self.deletes.fetch_add(1, Ordering::SeqCst);
        }
    }

    fn test_hash_height(height: u64) -> HashHeight {
        if height == 0 {
            HashHeight::ZERO
        } else {
            HashHeight::new(Hash::new(&uint64_to_bytes(height)), height)
        }
    }

    fn make_tx(height: u64, content: MomentumContent, patch: Patch) -> MomentumTransaction {
        let id = test_hash_height(height);
        let prev = test_hash_height(height.saturating_sub(1));
        MomentumTransaction::new(
            Momentum {
                version: 1,
                chain_identifier: 1,
                hash: id.hash,
                previous_hash: prev.hash,
                height,
                timestamp_unix: 1_700_000_000 + height * 10,
                content,
                ..Default::default()
            },
            patch,
        )
    }

    fn spork_nom_key(id: Hash) -> Vec<u8> {
        join_bytes(&[
            ACCOUNT_STORE_PREFIX,
            SPORK_CONTRACT.bytes(),
            STORAGE_KEY_PREFIX,
            &[SPORK_INFO_PREFIX],
            id.bytes(),
        ])
    }

    /// A patch only the delegation index rejects, which runs after the momentum is staged.
    fn corrupt_pillar_patch() -> Patch {
        let mut patch = Patch::new();
        patch.put(
            &join_bytes(&[
                ACCOUNT_STORE_PREFIX,
                PILLAR_CONTRACT.bytes(),
                STORAGE_KEY_PREFIX,
                &PILLAR_INFO_KEY_PREFIX,
                Hash::new(b"corrupt").bytes(),
            ]),
            &[0xff],
        );
        patch
    }

    fn commit_chain(pool: &MomentumPool, heights: u64) {
        let guard = InsertGuard::standalone("seed");
        for h in 1..=heights {
            pool.add_momentum_transaction(
                &guard,
                make_tx(h, MomentumContent::default(), Patch::new()),
            )
            .unwrap();
        }
    }

    fn cache_rows(backend: &FaultBackend) -> usize {
        let rows = backend.inner.snapshot().unwrap();
        rows.range(TableId::ChainCache, &[], &[]).unwrap().count()
    }

    #[test]
    fn a_stopped_chain_cache_is_not_rebuilt() {
        let (_dir, backend, pool) = open_pool_with_fault("align_stopped");
        commit_chain(&pool, 3);
        pool.drain().unwrap();
        let mut lost = WriteBatch::new();
        lost.put(TableId::ChainCache, b"row".to_vec(), Vec::new());
        lost.delete(TableId::ChainCache, FRONTIER_IDENTIFIER_KEY.to_vec());
        backend.inner.commit_batch(lost).unwrap();
        // The store reads what it has committed itself.
        pool.put_metadata(b"any", b"").unwrap();
        let commits = backend.commit_calls.load(Ordering::SeqCst);
        let guard = InsertGuard::standalone("align");

        pool.chain_cache.stop();
        let err = pool
            .align_chain_cache(&guard, &CancellationToken::new())
            .unwrap_err();
        assert!(err.is_cache_stopped(), "{err}");
        assert_eq!(backend.commit_calls.load(Ordering::SeqCst), commits);
        assert_eq!(cache_rows(&backend), 1);
    }

    #[test]
    fn an_empty_store_has_no_chain_cache_to_rebuild() {
        let (_dir, backend, pool) = open_pool_with_fault("align_empty");
        let guard = InsertGuard::standalone("align");
        let (aligned, logs) =
            SaveLogs::of(|| pool.align_chain_cache(&guard, &CancellationToken::new()));
        aligned.unwrap();
        assert_eq!(logs, "");
        assert_eq!(backend.commit_calls.load(Ordering::SeqCst), 0);
    }

    /// Only a cache without a row fits a chain without a momentum.
    #[test]
    fn a_chain_cache_of_momentums_that_are_gone_is_emptied() {
        let id = |id: HashHeight| encode_cache_value(&id.serialize());
        let other = Hash::new(b"another chain");
        for (what, frontier, position) in [
            ("ahead", id(test_hash_height(5)), CachePosition::Unusable),
            ("lost", Vec::new(), CachePosition::Empty),
            ("no identifier", vec![9, 9], CachePosition::Empty),
            ("at height 0", id(HashHeight::ZERO), CachePosition::Empty),
            (
                "nowhere",
                id(HashHeight::new(other, 0)),
                CachePosition::Unusable,
            ),
        ] {
            let (_dir, backend, pool) = open_pool_with_fault("align_gone");
            commit_chain(&pool, 5);
            pool.store.lock().pop_nom_to(0).unwrap();
            let mut batch = WriteBatch::new();
            batch.delete(TableId::ChainCache, FRONTIER_IDENTIFIER_KEY.to_vec());
            if !frontier.is_empty() {
                let key = FRONTIER_IDENTIFIER_KEY.to_vec();
                batch.put(TableId::ChainCache, key, frontier);
            }
            backend.inner.commit_batch(batch).unwrap();
            // The store reads what it has committed itself.
            pool.put_metadata(b"any", b"").unwrap();
            let found = || chain_cache_position(&pool.frontier_view(), HashHeight::ZERO);
            assert_eq!(found().unwrap().0, position, "{what}");

            let guard = InsertGuard::standalone("align");
            for commits in [2, 0] {
                let before = backend.commit_calls.load(Ordering::SeqCst);
                pool.align_chain_cache(&guard, &CancellationToken::new())
                    .unwrap();
                pool.chain_cache.verify_aligned().unwrap();
                let made = backend.commit_calls.load(Ordering::SeqCst) - before;
                assert!(made <= commits, "{what}: {made} commits");
                let rows = backend.inner.snapshot().unwrap();
                for table in [TableId::ChainCache, TableId::ChainCacheRb] {
                    assert_eq!(rows.range(table, &[], &[]).unwrap().count(), 0, "{what}");
                }
            }
            assert_eq!(found().unwrap().0, CachePosition::Aligned, "{what}");
        }
    }

    /// The cache on disk is behind then, and its rows are staged as those of the momentums are.
    #[test]
    fn a_chain_that_is_not_on_disk_yet_has_its_chain_cache() {
        let cfg = StoreConfig {
            flush_policy: FlushPolicy {
                max_age: Duration::from_secs(3600),
                ..FlushPolicy::default()
            },
            ..test_store_cfg()
        };
        let (_dir, _backend, pool) = open_pool_with_fault_cfg("align_staged", cfg);
        commit_chain(&pool, 3);
        assert_eq!(pool.frontier_view().frontier(), HashHeight::ZERO);
        let guard = InsertGuard::standalone("align");
        let (aligned, logs) =
            SaveLogs::of(|| pool.align_chain_cache(&guard, &CancellationToken::new()));
        aligned.unwrap();
        assert_eq!(logs, "");
        assert_eq!(pool.frontier_view().frontier(), test_hash_height(3));
    }

    /// Whoever has the store may wait for a merge of its files. A stop ends that merge before it
    /// waits for the store.
    #[test]
    fn a_stop_ends_the_merge_that_the_holder_of_the_store_waits_for() {
        let (_dir, pool) = open_pool("stop_beside_a_merge");
        commit_chain(&pool, 3);
        pool.drain().unwrap();
        let write_once = pool.write_once();
        write_once.hold_a_merge(0);
        std::thread::scope(|scope| {
            let store = pool.store.lock();
            let stop = scope.spawn(|| pool.stop());
            // It would never end by itself.
            write_once.wait_for_the_merge();
            drop(store);
            stop.join().unwrap().unwrap();
        });
    }

    /// A momentum off the canonical chain and a store that can't be opened are different answers
    /// (go-zenon-v1 `ErrMomentumNotFound`, `ErrMomentumPoolClosed`).
    #[test]
    fn try_get_momentum_store_tells_missing_from_unreadable() {
        let (_dir, _backend, pool) = open_pool_with_fault("try_get_store");
        commit_chain(&pool, 3);
        for h in 1..=3 {
            let store = pool.try_get_momentum_store(test_hash_height(h)).unwrap();
            assert_eq!(store.unwrap().identifier().unwrap(), test_hash_height(h));
        }
        for unknown in [
            HashHeight::ZERO,
            HashHeight::new(Hash::new(b"other"), 2),
            HashHeight::new(Hash::new(b"other"), 3),
            test_hash_height(4),
        ] {
            let store = pool.try_get_momentum_store(unknown).unwrap();
            assert!(store.is_none(), "{unknown:?} is not on the chain");
        }

        pool.stop().unwrap();
        for h in 1..=4 {
            let err = pool
                .try_get_momentum_store(test_hash_height(h))
                .map(|_| ())
                .unwrap_err();
            assert!(err.is_closed(), "height {h}: {err}");
            assert!(pool.get_momentum_store(test_hash_height(h)).is_none());
        }
    }

    #[test]
    fn add_momentum_transaction_add_fails() {
        let (_dir, backend, pool) = open_pool_with_fault("add_fails");
        let listener = FakeMomentumListener::new();
        pool.register(Arc::clone(&listener) as Arc<dyn MomentumEventListener>);

        // Pre-stage rejection (non-contiguous height) fails cleanly without mutating or broadcasting.
        let guard = InsertGuard::standalone("test");
        let bad_err = pool
            .add_momentum_transaction(&guard, make_tx(2, MomentumContent::default(), Patch::new()))
            .unwrap_err();
        assert!(!bad_err.is_canonical_state_uncertain(), "got {bad_err}");
        assert_eq!(listener.inserts.load(Ordering::SeqCst), 0);
        assert_eq!(listener.deletes.load(Ordering::SeqCst), 0);

        // Armed Stage-5 backend failure surfaces on drain() and latches the store cleanly so
        // subsequent inserts fail without CanonicalStateUncertain.
        backend.arm_fail_after(0, "add failed");
        pool.add_momentum_transaction(&guard, make_tx(1, MomentumContent::default(), Patch::new()))
            .unwrap();
        let drain_err = pool.drain().unwrap_err();
        assert!(
            drain_err.to_string().contains("add failed"),
            "got {drain_err}"
        );
        let latched_err = pool
            .add_momentum_transaction(&guard, make_tx(2, MomentumContent::default(), Patch::new()))
            .unwrap_err();
        assert!(
            !latched_err.is_canonical_state_uncertain(),
            "got {latched_err}"
        );
        assert_eq!(listener.deletes.load(Ordering::SeqCst), 0);
        // The spork index moves before staging, so a refused stage must move it back.
        assert_eq!(pool.spork_index().frontier_height(), 1);
        assert_eq!(pool.staged_view().frontier(), test_hash_height(1));
    }

    #[test]
    fn spork_index_never_lags_the_published_frontier() {
        let (_dir, backend, pool) = open_pool_with_fault("spork_index_order");
        let lagging = Arc::new(AtomicUsize::new(0));
        *backend.on_commit.lock() = Some(Box::new({
            let (lagging, pool) = (Arc::clone(&lagging), Arc::downgrade(&pool));
            move || {
                if let Some(pool) = pool.upgrade() {
                    let published = pool.staged_view().frontier().height;
                    if pool.spork_index().frontier_height() < published {
                        lagging.fetch_add(1, Ordering::SeqCst);
                    }
                }
            }
        }));
        commit_chain(&pool, 64);
        pool.drain().unwrap();
        *backend.on_commit.lock() = None;
        assert_eq!(lagging.load(Ordering::SeqCst), 0);
    }

    /// The spork index moves before its momentum is published and back if that fails, and in a
    /// reorg it follows another branch than a reader may have seen. The switch to libp2p can't be
    /// taken back, so only the published frontier may start it.
    #[test]
    fn a_spork_is_active_on_the_published_frontier_only() {
        let (_dir, pool) = open_pool("spork_unpublished");
        let libp2p = pool.params.spork_ids.libp2p;
        let patch = |enforcement_height| {
            let spork = Spork {
                id: libp2p.spork_id,
                name: "libp2p".into(),
                description: "".into(),
                activated: true,
                enforcement_height,
            };
            let mut patch = Patch::new();
            patch.put(&spork_nom_key(spork.id), &spork.data());
            patch
        };
        assert!(!pool.is_spork_active(&libp2p), "no momentum yet");
        commit_chain(&pool, 5);
        let published = pool.staged_view();
        let unwind_to = |height| {
            pool.sporks
                .unwind_to_state_view(height, StateView::Pinned(&published))
                .unwrap();
        };

        pool.sporks.apply_patch(6, &patch(6)).unwrap();
        assert!(!pool.is_spork_active(&libp2p), "momentum 6 is unpublished");
        unwind_to(5);
        assert!(!pool.is_spork_active(&libp2p), "momentum 6 was refused");

        // Another branch, whose momentum 3 activates it for the height that is published here.
        unwind_to(2);
        pool.sporks.apply_patch(3, &patch(5)).unwrap();
        assert!(!pool.is_spork_active(&libp2p), "active on another branch");
        unwind_to(2);
        for height in 3..=5 {
            pool.sporks.apply_patch(height, &Patch::new()).unwrap();
        }

        let guard = InsertGuard::standalone("test");
        pool.add_momentum_transaction(&guard, make_tx(6, MomentumContent::default(), patch(6)))
            .unwrap();
        assert!(pool.is_spork_active(&libp2p), "momentum 6 is published");
        pool.stop().unwrap();
        assert!(!pool.is_spork_active(&libp2p), "the pool is closed");

        let (_dir, pool) = open_pool("spork_at_genesis");
        for (height, sporks) in [(1, patch(0)), (2, Patch::new())] {
            pool.add_momentum_transaction(
                &guard,
                make_tx(height, MomentumContent::default(), sporks),
            )
            .unwrap();
            assert_eq!(pool.is_spork_active(&libp2p), height > 1);
        }
    }

    #[test]
    fn add_momentum_transaction_prefetch_fails_pop_succeeds() {
        let (_dir, pool) = open_pool("prefetch_fails");
        let listener = FakeMomentumListener::new();
        pool.register(Arc::clone(&listener) as Arc<dyn MomentumEventListener>);

        // Reference a corrupt account block in momentum content so prefetch_momentum fails.
        let missing_addr = Address::ZERO;
        let missing_header = AccountHeader::new(missing_addr, HashHeight::new(Hash::ZERO, 1));
        let mut bad_patch = Patch::new();
        let corrupt_acct_key = join_bytes(&[
            ACCOUNT_STORE_PREFIX,
            missing_addr.bytes(),
            &entry_by_height_key(1),
        ]);
        bad_patch.put(&corrupt_acct_key, &[0xff]);

        let guard = InsertGuard::standalone("test");
        let err = pool
            .add_momentum_transaction(
                &guard,
                make_tx(1, MomentumContent(vec![missing_header]), bad_patch),
            )
            .unwrap_err();
        assert!(!err.is_canonical_state_uncertain());
        assert_eq!(pool.frontier_view().frontier(), HashHeight::ZERO);
        assert_eq!(listener.inserts.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn add_momentum_transaction_spork_validation_fails_pop_succeeds() {
        let (_dir, pool) = open_pool("spork_decode_fails");
        let listener = FakeMomentumListener::new();
        pool.register(Arc::clone(&listener) as Arc<dyn MomentumEventListener>);

        // Corrupt sporkInfo ABI bytes fail the pre-commit spork check: nothing is staged.
        let mut patch = Patch::new();
        patch.put(&spork_nom_key(Hash::new(b"corrupt")), &[0xff]);

        let guard = InsertGuard::standalone("test");
        let err = pool
            .add_momentum_transaction(&guard, make_tx(1, MomentumContent::default(), patch))
            .unwrap_err();
        assert!(!err.is_canonical_state_uncertain(), "got {err}");
        assert_eq!(pool.frontier_view().frontier(), HashHeight::ZERO);
        assert_eq!(pool.spork_index().frontier_height(), 0);
        assert_eq!(pool.timestamp_index().len(), 0);
        assert_eq!(listener.inserts.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn add_momentum_transaction_index_failure_after_staging_rolls_back() {
        let (_dir, pool) = open_pool("index_fails");
        commit_chain(&pool, 4);
        let listener = FakeMomentumListener::new();
        pool.register(Arc::clone(&listener) as Arc<dyn MomentumEventListener>);

        let guard = InsertGuard::standalone("test");
        let err = pool
            .add_momentum_transaction(
                &guard,
                make_tx(5, MomentumContent::default(), corrupt_pillar_patch()),
            )
            .unwrap_err();
        assert!(!err.is_canonical_state_uncertain(), "got {err}");
        assert_eq!(pool.staged_view().frontier(), test_hash_height(4));
        assert_eq!(pool.frontier_view().frontier(), test_hash_height(4));
        assert_eq!(pool.spork_index().frontier_height(), 4);
        assert_eq!(pool.timestamp_index().len(), 4);
        assert_eq!(listener.inserts.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn add_momentum_transaction_unimplemented_spork_rolls_back() {
        let (_dir, pool) = open_pool("unimplemented_spork");
        commit_chain(&pool, 4);
        // The refused insert commits nothing, so flush the seed here.
        pool.drain().unwrap();

        let listener = FakeMomentumListener::new();
        pool.register(Arc::clone(&listener) as Arc<dyn MomentumEventListener>);

        let unknown_spork_id = Hash::new(b"unknown-future-spork");
        let spork = Spork {
            id: unknown_spork_id,
            name: "future-spork".into(),
            description: "desc".into(),
            activated: true,
            enforcement_height: 5,
        };
        let mut patch = Patch::new();
        patch.put(&spork_nom_key(unknown_spork_id), &spork.data());

        let guard = InsertGuard::standalone("test");
        let err = pool
            .add_momentum_transaction(&guard, make_tx(5, MomentumContent::default(), patch))
            .unwrap_err();
        assert!(matches!(
            err,
            ChainError::UnimplementedSporks { height: 5, .. }
        ));
        assert_eq!(
            err.to_string(),
            format!(
                "chain: unknown active spork enforced at momentum height: height=5 spork={unknown_spork_id}"
            )
        );
        assert!(!err.is_canonical_state_uncertain());
        assert_eq!(pool.frontier_view().frontier(), test_hash_height(4));
        assert_eq!(pool.spork_index().frontier_height(), 4);
        assert_eq!(pool.timestamp_index().len(), 4);
        assert_eq!(listener.inserts.load(Ordering::SeqCst), 0);
    }

    /// A momentum rejected by the spork gate must never have been published or committed.
    ///
    /// Ports the single-momentum half of go-zenon-v1 `coalesced_rollback_test.go`
    /// `TestCommitCoalescedBatchFailureRejectsBeforePublication` and
    /// `TestCommitCoalescedBatchRejectedBatchInvisibleToConcurrentReaders`, and of
    /// `coalesced_cache_prepare_test.go`
    /// `TestCommitCoalescedBatchRejectedBatchLeavesChainCacheUntouched`.
    fn assert_rejected_before_publication(tag: &str, flush_every: usize, patch: Patch) {
        let mut cfg = test_store_cfg();
        cfg.flush_policy.max_count = flush_every;
        let (_dir, backend, pool) = open_pool_with_fault_cfg(tag, cfg);
        commit_chain(&pool, 4);
        pool.drain().unwrap();

        let height_log = pool.store.lock().height_log();
        let reorg_epoch = height_log.reorg_epoch();
        let commits = backend.commit_calls.load(Ordering::SeqCst);
        let commit_tx_id = pool.frontier_view().commit_tx_id();
        let staged = pool.staged_view();

        let seen = Arc::new(Mutex::new(Vec::new()));
        *backend.on_commit.lock() = Some(Box::new({
            let (seen, pool) = (Arc::clone(&seen), Arc::downgrade(&pool));
            move || {
                if let Some(pool) = pool.upgrade() {
                    seen.lock().push(pool.staged_view().frontier().height);
                }
            }
        }));

        let guard = InsertGuard::standalone("test");
        let err = pool
            .add_momentum_transaction(&guard, make_tx(5, MomentumContent::default(), patch))
            .unwrap_err();
        assert!(!err.is_canonical_state_uncertain(), "got {err}");

        assert_eq!(
            *seen.lock(),
            Vec::<u64>::new(),
            "frontier heights readers saw while the rejected momentum was being committed"
        );
        assert_eq!(backend.commit_calls.load(Ordering::SeqCst), commits);
        assert!(
            Arc::ptr_eq(&staged, &pool.staged_view()),
            "no new view may be published for a rejected momentum"
        );
        assert_eq!(pool.frontier_view().commit_tx_id(), commit_tx_id);
        assert_eq!(height_log.tip_height(), 4);
        assert_eq!(height_log.reorg_epoch(), reorg_epoch);
        assert_eq!(
            pool.chain_cache()
                .get_frontier_cache_store()
                .unwrap()
                .identifier(),
            test_hash_height(4)
        );
        assert_eq!(pool.spork_index().frontier_height(), 4);

        // The same height is still free for a momentum this node does accept.
        pool.add_momentum_transaction(&guard, make_tx(5, MomentumContent::default(), Patch::new()))
            .unwrap();
        assert_eq!(pool.staged_view().frontier(), test_hash_height(5));
        *backend.on_commit.lock() = None;
    }

    fn unknown_spork_patch(enforcement_height: u64) -> Patch {
        let id = Hash::new(b"unknown-future-spork");
        let spork = Spork {
            id,
            name: "future-spork".into(),
            description: "desc".into(),
            activated: true,
            enforcement_height,
        };
        let mut patch = Patch::new();
        patch.put(&spork_nom_key(id), &spork.data());
        patch
    }

    #[test]
    fn unimplemented_spork_is_rejected_before_publication() {
        // Staged only: the rejected momentum would reach disk through the rollback's drain.
        assert_rejected_before_publication("unimpl_staged", 64, unknown_spork_patch(5));
        // Flushed on every momentum: it would reach disk through the Stage-5 handoff.
        assert_rejected_before_publication("unimpl_flushed", 1, unknown_spork_patch(5));
    }

    #[test]
    fn undecodable_spork_is_rejected_before_publication() {
        let mut patch = Patch::new();
        patch.put(&spork_nom_key(Hash::new(b"corrupt")), &[0xff]);
        assert_rejected_before_publication("corrupt_staged", 64, patch);
    }

    /// The enforcing momentum usually carries no spork write at all: the spork was activated
    /// earlier and only its enforcement height is reached now.
    #[test]
    fn earlier_activated_unimplemented_spork_is_rejected_at_its_enforcement_height() {
        let (_dir, backend, pool) = open_pool_with_fault("unimpl_enforced_later");
        commit_chain(&pool, 3);
        let guard = InsertGuard::standalone("test");
        pool.add_momentum_transaction(
            &guard,
            make_tx(4, MomentumContent::default(), unknown_spork_patch(5)),
        )
        .unwrap();
        pool.drain().unwrap();
        let commits = backend.commit_calls.load(Ordering::SeqCst);
        let staged = pool.staged_view();

        let err = pool
            .add_momentum_transaction(&guard, make_tx(5, MomentumContent::default(), Patch::new()))
            .unwrap_err();
        assert!(
            matches!(err, ChainError::UnimplementedSporks { height: 5, .. }),
            "got {err}"
        );
        assert_eq!(backend.commit_calls.load(Ordering::SeqCst), commits);
        assert!(Arc::ptr_eq(&staged, &pool.staged_view()));
        assert_eq!(pool.spork_index().frontier_height(), 4);
    }

    #[test]
    fn add_momentum_transaction_pop_fails_is_unrecoverable() {
        let (_dir, backend, pool) = open_pool_with_fault("pop_fails_uncertain");
        let listener = FakeMomentumListener::new();
        pool.register(Arc::clone(&listener) as Arc<dyn MomentumEventListener>);

        // Allow momentum-1 commit_batch (call 1) to succeed, then fail the rollback pop_to (call 2)!
        backend.arm_fail_after(1, "pop failed");

        let guard = InsertGuard::standalone("test");
        let err = pool
            .add_momentum_transaction(
                &guard,
                make_tx(1, MomentumContent::default(), corrupt_pillar_patch()),
            )
            .unwrap_err();
        assert!(err.is_canonical_state_uncertain(), "got {err}");
        let source = err
            .source()
            .expect("CanonicalStateUncertain must expose cause via Error::source");
        assert!(
            err.to_string().contains(&source.to_string()),
            "display '{err}' should contain source '{source}'"
        );
        assert_eq!(listener.inserts.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn add_and_rollback_unlock_before_broadcast_no_self_deadlock() {
        let (_dir, pool) = open_pool("unlock_before_broadcast");
        let reentrant = Arc::new(FakeMomentumListener {
            inserts: AtomicUsize::new(0),
            deletes: AtomicUsize::new(0),
            callback_pool: Some(Arc::clone(&pool)),
        });
        pool.register(Arc::clone(&reentrant) as Arc<dyn MomentumEventListener>);

        let guard = InsertGuard::standalone("test");
        pool.add_momentum_transaction(&guard, make_tx(1, MomentumContent::default(), Patch::new()))
            .unwrap();
        pool.add_momentum_transaction(&guard, make_tx(2, MomentumContent::default(), Patch::new()))
            .unwrap();
        assert_eq!(reentrant.inserts.load(Ordering::SeqCst), 2);

        // Also verify O(log N) TimestampIndex lookup via MomentumPool.
        let m1 = pool
            .get_momentum_before_time(UNIX_EPOCH + Duration::from_secs(1_700_000_015))
            .unwrap()
            .unwrap();
        assert_eq!(m1.height, 1);

        pool.rollback_to(&guard, test_hash_height(1)).unwrap();
        assert_eq!(reentrant.deletes.load(Ordering::SeqCst), 1);
        assert_eq!(pool.frontier_view().frontier(), test_hash_height(1));
        assert_eq!(pool.timestamp_index().len(), 1);
    }

    #[test]
    fn rollback_to_failure_after_pop_is_unrecoverable() {
        let (_dir, backend, pool) = open_pool_with_fault("rb_fail_after_pop");
        commit_chain(&pool, 3);
        pool.drain().unwrap();
        let listener = FakeMomentumListener::new();
        pool.register(Arc::clone(&listener) as Arc<dyn MomentumEventListener>);

        // 1st pop (3 -> 2) succeeds; 2nd pop (2 -> 1) fails -> CanonicalStateUncertain!
        backend.arm_fail_after(1, "second pop failed");

        let guard = InsertGuard::standalone("test");
        let err = pool.rollback_to(&guard, test_hash_height(1)).unwrap_err();
        assert!(err.is_canonical_state_uncertain(), "got {err}");
        let source = err
            .source()
            .expect("CanonicalStateUncertain must expose cause via Error::source");
        assert!(
            source
                .to_string()
                .contains("stopped after 1 successful pop(s)"),
            "expected source to carry rollback cause, got '{source}'"
        );
        assert!(err.to_string().contains("second pop failed"), "got {err}");
        assert_eq!(listener.deletes.load(Ordering::SeqCst), 1);
        assert_eq!(pool.frontier_view().frontier(), test_hash_height(2));
    }

    #[test]
    fn rollback_to_first_pop_failure_leaves_canonical_state_certain() {
        let (_dir, backend, pool) = open_pool_with_fault("rb_first_pop_fails");
        commit_chain(&pool, 2);
        pool.drain().unwrap();
        let listener = FakeMomentumListener::new();
        pool.register(Arc::clone(&listener) as Arc<dyn MomentumEventListener>);

        // Fail the very first pop (2 -> 1): canonical state has NOT yet been mutated!
        backend.arm_fail_after(0, "first pop failed");

        let guard = InsertGuard::standalone("test");
        let err = pool.rollback_to(&guard, test_hash_height(1)).unwrap_err();
        assert!(err.to_string().contains("first pop failed"), "got {err}");
        assert!(!err.is_canonical_state_uncertain(), "got {err}");
        assert_eq!(listener.deletes.load(Ordering::SeqCst), 0);
        assert_eq!(pool.frontier_view().frontier(), test_hash_height(2));
    }

    #[test]
    fn get_momentum_patch_returns_independent_copy() {
        let (_dir, pool) = open_pool("patch_copy");
        let mut changes = Patch::new();
        changes.put(b"key", b"value");
        let tx = make_tx(1, MomentumContent::default(), changes);
        let id = tx.momentum.identifier();
        let guard = InsertGuard::standalone("test");
        pool.add_momentum_transaction(&guard, tx).unwrap();

        let original = pool.get_momentum_patch(id).unwrap().dump();
        let mut returned = pool.get_momentum_patch(id).unwrap();
        returned.put(b"mutated", b"1");

        assert_eq!(pool.get_momentum_patch(id).unwrap().dump(), original);
    }

    #[test]
    fn rollback_to_missing_target_is_error() {
        let (_dir, pool) = open_pool("rb_missing");
        commit_chain(&pool, 2);
        let listener = FakeMomentumListener::new();
        pool.register(Arc::clone(&listener) as Arc<dyn MomentumEventListener>);

        let guard = InsertGuard::standalone("test");
        assert!(pool.rollback_to(&guard, test_hash_height(3)).is_err());
        assert!(pool
            .rollback_to(&guard, HashHeight::new(Hash::new(b"wrong-hash"), 1))
            .is_err());
        assert_eq!(listener.deletes.load(Ordering::SeqCst), 0);
        assert_eq!(pool.staged_view().frontier(), test_hash_height(2));
    }

    // Go `chain/tests/cache_test.go::TestCacheRollback`: a rollback past the 100-height cache
    // window fails before anything is popped, so the frontier stays at 200.
    #[test]
    fn rollback_past_cache_window_fails_before_popping() {
        let (_dir, pool) = open_pool("rb_past_window");
        commit_chain(&pool, 200);
        let listener = FakeMomentumListener::new();
        pool.register(Arc::clone(&listener) as Arc<dyn MomentumEventListener>);
        let guard = InsertGuard::standalone("test");

        let err = pool.rollback_to(&guard, test_hash_height(99)).unwrap_err();
        assert!(!err.is_canonical_state_uncertain(), "got {err}");
        assert!(
            err.to_string().contains("outside the rollback cache"),
            "got {err}"
        );
        assert_eq!(listener.deletes.load(Ordering::SeqCst), 0);
        assert_eq!(pool.staged_view().frontier(), test_hash_height(200));
        assert_eq!(pool.timestamp_index().len(), 200);
        assert_eq!(
            pool.chain_cache()
                .get_frontier_cache_store()
                .unwrap()
                .identifier(),
            test_hash_height(200)
        );

        // Exactly the window (100 heights) still rolls back.
        pool.rollback_to(&guard, test_hash_height(100)).unwrap();
        assert_eq!(listener.deletes.load(Ordering::SeqCst), 100);
        assert_eq!(pool.staged_view().frontier(), test_hash_height(100));
        assert_eq!(
            pool.chain_cache()
                .get_frontier_cache_store()
                .unwrap()
                .identifier(),
            test_hash_height(100)
        );
    }

    // After a rollback the cache inverses of the popped heights are gone and the ones pruned
    // below the old window are not restored, so a target inside the 100-height distance can
    // still lack inverses; that rollback must also fail before popping.
    #[test]
    fn rollback_into_pruned_cache_inverses_fails_before_popping() {
        let (_dir, pool) = open_pool("rb_pruned_inverses");
        commit_chain(&pool, 200);
        let guard = InsertGuard::standalone("test");
        pool.rollback_to(&guard, test_hash_height(150)).unwrap();

        let listener = FakeMomentumListener::new();
        pool.register(Arc::clone(&listener) as Arc<dyn MomentumEventListener>);
        let err = pool.rollback_to(&guard, test_hash_height(60)).unwrap_err();
        assert!(!err.is_canonical_state_uncertain(), "got {err}");
        assert!(
            err.to_string()
                .contains("outside the chain cache rollback window"),
            "got {err}"
        );
        assert_eq!(listener.deletes.load(Ordering::SeqCst), 0);
        assert_eq!(pool.staged_view().frontier(), test_hash_height(150));
        assert_eq!(pool.timestamp_index().len(), 150);

        // Heights 101..=150 still have their inverses.
        pool.rollback_to(&guard, test_hash_height(100)).unwrap();
        assert_eq!(listener.deletes.load(Ordering::SeqCst), 50);
        assert_eq!(pool.staged_view().frontier(), test_hash_height(100));
    }

    #[test]
    fn add_momentum_transaction_stopped_store_and_post_stage_rollback_error() {
        // Case 1: stopped pool refuses insert cleanly (!CanonicalStateUncertain).
        let (_dir1, pool1) = open_pool("stopped_add");
        pool1.stop().unwrap();
        let guard = InsertGuard::standalone("test");
        let err = pool1
            .add_momentum_transaction(&guard, make_tx(1, MomentumContent::default(), Patch::new()))
            .unwrap_err();
        assert!(!err.is_canonical_state_uncertain(), "got {err}");
        assert!(err.is_closed() || err.is_cache_stopped(), "got {err}");

        // Case 2: an index error fails post-stage AND rollback pop fails -> CanonicalStateUncertain!
        let (_dir2, backend2, pool2) = open_pool_with_fault("index_pop_fail");
        commit_chain(&pool2, 1);
        pool2.drain().unwrap();
        backend2.arm_fail_after(1, "closed during rollback");
        let err2 = pool2
            .add_momentum_transaction(
                &guard,
                make_tx(2, MomentumContent::default(), corrupt_pillar_patch()),
            )
            .unwrap_err();
        let ChainError::CanonicalStateUncertain {
            cause,
            rollback_err,
        } = &err2
        else {
            panic!("expected CanonicalStateUncertain, got {err2}");
        };
        assert!(
            rollback_err.to_string().contains("closed during rollback"),
            "got {rollback_err}"
        );
        let source2 = err2
            .source()
            .expect("CanonicalStateUncertain must expose its cause via source()");
        assert_eq!(source2.to_string(), cause.to_string());
        assert!(
            source2.downcast_ref::<ChainError>().is_some(),
            "unexpected source: {source2}"
        );
    }

    #[test]
    fn capture_branch_above_at_frontier_returns_empty_and_above_target_strips_frontier_keys() {
        let (_dir, pool) = open_pool("capture_branch");
        let guard = InsertGuard::standalone("test");
        let mut p1 = Patch::new();
        p1.put(b"k1", b"v1");
        pool.add_momentum_transaction(&guard, make_tx(1, MomentumContent::default(), p1))
            .unwrap();
        let mut p2 = Patch::new();
        p2.put(b"k2", b"v2");
        pool.add_momentum_transaction(&guard, make_tx(2, MomentumContent::default(), p2))
            .unwrap();

        // At frontier itself -> empty without overflow.
        let empty = pool
            .capture_branch_above(&guard, test_hash_height(2))
            .unwrap();
        assert!(empty.is_empty());

        // Above height 1 -> captures height 2 with [0x00]/[0x01]/[0x02] stripped cleanly!
        let branch = pool
            .capture_branch_above(&guard, test_hash_height(1))
            .unwrap();
        assert_eq!(branch.len(), 1);
        assert_eq!(branch[0].detailed.momentum.height, 2);
        let keys: Vec<&[u8]> = branch[0].changes.iter().map(|(k, _)| k).collect();
        assert_eq!(keys, vec![b"k2".as_slice()]);
    }

    #[test]
    fn capture_branch_above_at_u64_max_returns_empty() {
        let (_dir, pool) = open_pool("capture_branch_u64_max");
        let view = pool.frontier_view();
        let max_id = test_hash_height(u64::MAX);
        let m = Momentum {
            version: 1,
            chain_identifier: 1,
            height: u64::MAX,
            hash: max_id.hash,
            ..Default::default()
        };
        let mut patch = Patch::new();
        patch.put(FRONTIER_IDENTIFIER_KEY, &max_id.serialize());
        patch.put(&height_by_hash_key(max_id.hash), &u64::MAX.to_be_bytes());
        patch.put(&entry_by_height_key(u64::MAX), &m.serialize().unwrap());
        let mut overlay = FlatOverlay::new(StateView::Frontier(&view), TableId::NomState);
        overlay.apply_patch(&patch);

        let branch = capture_branch_above_in_store(
            &pool.genesis,
            &pool.params,
            &overlay,
            |_| Ok(None),
            max_id,
        )
        .unwrap();
        assert!(branch.is_empty());
    }

    #[test]
    fn rollback_to_non_contiguous_or_finalized_target_fails_cleanly() {
        let (_dir, pool) = open_pool("finalized_rb");
        commit_chain(&pool, 3);
        // Pin finality watermark at height 2: pop 3 -> 2 succeeds, then pop 2 -> 1 fails with Finalized -> CanonicalStateUncertain!
        pool.store.lock().finality().advance(2);

        let guard = InsertGuard::standalone("test");
        let err = pool.rollback_to(&guard, test_hash_height(1)).unwrap_err();
        assert!(err.is_canonical_state_uncertain(), "got {err}");
        assert_eq!(pool.frontier_view().frontier(), test_hash_height(2));
        assert_eq!(pool.timestamp_index().len(), 2);
    }

    /// A block that a momentum lists is not at its height. Only one of a contract can have lost it:
    /// for any other the store is damaged. (`PruneTargetsAtHeight` passes over both.)
    #[test]
    fn a_lost_block_of_a_user_ends_a_rollback_and_a_rebuild_of_the_chain_cache() {
        let user = Address([0u8; 20]);
        let other = zenon_nom::AccountBlock {
            hash: Hash::new(b"other"),
            ..Default::default()
        };
        for (n, address, block) in [
            (0, user, None),
            (1, user, Some(&other)),
            (2, PILLAR_CONTRACT, None),
            (3, PILLAR_CONTRACT, Some(&other)),
        ] {
            let (_dir, pool) = open_pool(&format!("lost_block_{n}"));
            commit_chain(&pool, 2);
            let guard = InsertGuard::standalone("test");
            let header = AccountHeader::new(address, HashHeight::new(Hash::new(b"block"), 7));
            let mut patch = Patch::new();
            if let Some(block) = block {
                let mut key = get_account_store_prefix(address);
                key.extend_from_slice(&entry_by_height_key(7));
                patch.put(&key, &block.serialize().unwrap());
            }
            let commit = || {
                let mut tx = make_tx(3, MomentumContent(vec![header]), patch.clone());
                tx.account_blocks = Some(Vec::new());
                pool.add_momentum_transaction(&guard, tx).unwrap();
                pool.drain().unwrap();
            };
            let rebuild = || {
                pool.store.lock().clear_chain_cache().unwrap();
                pool.align_chain_cache(&guard, &CancellationToken::new())
            };

            commit();
            let rolled_back = pool.rollback_to(&guard, test_hash_height(2));
            let frontier = pool.frontier_view().frontier();
            if address != user {
                rolled_back.unwrap();
                assert_eq!(frontier, test_hash_height(2));
                commit();
                rebuild().unwrap();
                continue;
            }
            let reason = match block {
                None => format!("missing account block for header {header:?}"),
                Some(block) => format!(
                    "account-block at height 7 of {user} is {}, not {}",
                    block.hash, header.hash_height.hash
                ),
            };
            let reason = format!(
                "error while prefetching account-blocks for insert-momentum event. {reason}"
            );
            assert_eq!(rolled_back.unwrap_err().to_string(), reason);
            assert_eq!(frontier, test_hash_height(3));
            assert_eq!(
                rebuild().unwrap_err().to_string(),
                format!("can't rebuild the chain cache at height 3: {reason}")
            );
        }
    }

    /// Whatever is pending can only be judged on a chain that is in a known state.
    #[test]
    fn only_a_rollback_that_stops_half_way_ends_block_admission() {
        let dir = TempDir::new("halted_admission");
        let store = VersionedStore::open_mem(&dir.0, test_store_cfg()).unwrap();
        let chain = crate::chain::new_chain(store, "mem", false, None);
        commit_chain(&chain.momentum_pool(), 3);
        let guard = chain.acquire_insert("test");

        let err = chain.rollback_to(&guard, test_hash_height(9)).unwrap_err();
        assert!(!err.is_canonical_state_uncertain(), "got {err}");
        assert!(chain.account_pool().admission_halted_error().is_none());

        chain.momentum_pool().store.lock().finality().advance(2);
        let err = chain.rollback_to(&guard, test_hash_height(1)).unwrap_err();
        assert!(err.is_canonical_state_uncertain(), "got {err}");
        guard.unlock();
        let halted = chain.account_pool().admission_halted_error();
        assert!(
            halted.is_some_and(|halted| halted.to_string().ends_with(&err.to_string())),
            "the cause is reported"
        );
    }

    /// Nothing is written on top of a chain in an unknown state, whoever gets the insert lock
    /// next (`applyLocked`: "perform zero further canonical writes").
    #[test]
    fn a_rollback_that_stops_half_way_ends_all_writes() {
        let dir = TempDir::new("halted_writes");
        let store = VersionedStore::open_mem(&dir.0, test_store_cfg()).unwrap();
        let chain = crate::chain::new_chain(store, "mem", false, None);
        commit_chain(&chain.momentum_pool(), 4);
        chain.put_consensus(b"old", b"value").unwrap();
        chain.momentum_pool().store.lock().finality().advance(3);
        let guard = chain.acquire_insert("a side chain");
        let cause = chain.rollback_to(&guard, test_hash_height(1)).unwrap_err();
        assert!(cause.is_canonical_state_uncertain(), "got {cause}");
        drop(guard);
        let frontier = || chain.momentum_pool().frontier_view().frontier();
        assert_eq!(frontier(), test_hash_height(3));

        let guard = chain.acquire_insert("a producer that waited");
        let next = make_tx(4, MomentumContent::default(), Patch::new());
        let block = zenon_nom::AccountBlock {
            address: zenon_common::types::PLASMA_CONTRACT,
            height: 1,
            ..Default::default()
        };
        let block = zenon_nom::AccountBlockTransaction::new(block, Patch::new());
        let batch = [TableWrite::Put(b"new".to_vec(), b"value".to_vec())];
        for (what, refused) in [
            ("add", chain.add_momentum_transaction(&guard, next)),
            ("roll back", chain.rollback_to(&guard, test_hash_height(3))),
            (
                "force a block in",
                chain.force_add_account_block_transaction(&guard, block),
            ),
            ("write to disk", chain.drain_storage()),
            ("put", chain.put_consensus(b"new", b"value")),
            ("delete", chain.delete_consensus(b"old")),
            ("put a batch", chain.put_consensus_batch(&batch)),
        ] {
            let err = refused.expect_err(what);
            assert!(err.is_canonical_state_uncertain(), "{what}: {err}");
            assert!(err.to_string().ends_with(&cause.to_string()), "{err}");
        }
        let later = chain.halt(&guard, &ChainError::Other("no old branch".into()));
        assert_eq!(
            later.to_string(),
            cause.to_string(),
            "the first cause stays"
        );
        assert_eq!(frontier(), test_hash_height(3));
        let consensus = |key| chain.get_consensus(key).unwrap();
        assert_eq!(consensus(b"new"), None);
        assert_eq!(consensus(b"old").as_deref(), Some(&b"value"[..]));
    }

    /// A panic ends no more than the task it is in, so nobody else tells the node that the chain is
    /// halted. In go-zenon-v1 it ends the process.
    #[test]
    fn a_panic_in_a_reorg_halts_the_chain_and_tells_the_node_once() {
        let dir = TempDir::new("panic_in_a_reorg");
        let store = VersionedStore::open_mem(&dir.0, test_store_cfg()).unwrap();
        let chain = crate::chain::new_chain(store, "mem", false, None);
        commit_chain(&chain.momentum_pool(), 3);
        let told = Arc::new(Mutex::new(Vec::new()));
        let tell = Arc::clone(&told);
        chain.on_halt(move |msg, err| tell.lock().push((msg.to_owned(), err.to_string())));

        let panicked = std::thread::scope(|scope| {
            let reorg = || {
                let guard = chain.acquire_insert("a side chain");
                chain.rollback_to(&guard, test_hash_height(2)).unwrap();
                assert_eq!(*told.lock(), [], "it can still end well");
                panic!("a momentum of the side chain");
            };
            scope.spawn(reorg).join()
        });
        assert!(panicked.is_err());

        let cause = "chain: canonical state uncertain after failed rollback: \
                     panic inside momentum reorg window";
        let msg = "the chain is in an unknown state, can't continue";
        assert_eq!(*told.lock(), [(msg.into(), cause.into())]);
        let guard = chain.acquire_insert("the next import");
        let next = make_tx(3, MomentumContent::default(), Patch::new());
        let refused = chain.add_momentum_transaction(&guard, next).unwrap_err();
        assert!(refused.is_canonical_state_uncertain(), "got {refused}");
        assert_eq!(refused.to_string(), cause);
        assert_eq!(chain.halt(&guard, &refused).to_string(), cause);
        assert_eq!(told.lock().len(), 1);
    }

    /// Whoever writes the momentum, and whether or not anybody asks how that task has ended. What
    /// has changed nothing yet halts nothing, since a peer may have caused it.
    #[test]
    fn a_panic_halts_the_chain_once_a_momentum_has_begun_to_change_it() {
        /// A store that panics when what starts with `trap` is read.
        struct Trapped<T: ?Sized> {
            inner: Arc<T>,
            trap: Vec<u8>,
        }
        impl StateBackend for Trapped<MemEngine> {
            fn snapshot(&self) -> Result<Arc<dyn StateSnapshot>, StoreError> {
                Ok(Arc::new(Trapped {
                    inner: self.inner.snapshot()?,
                    trap: self.trap.clone(),
                }))
            }
            fn commit_batch(&self, batch: WriteBatch) -> Result<u64, StoreError> {
                self.inner.commit_batch(batch)
            }
        }
        impl StateSnapshot for Trapped<dyn StateSnapshot> {
            fn tx_id(&self) -> u64 {
                self.inner.tx_id()
            }
            fn get(&self, table: TableId, key: &[u8]) -> Result<Option<Vec<u8>>, StoreError> {
                assert!(!key.starts_with(&self.trap), "the trap");
                self.inner.get(table, key)
            }
            fn range(
                &self,
                table: TableId,
                start: &[u8],
                end: &[u8],
            ) -> Result<zenon_store::KvIter, StoreError> {
                assert!(!start.starts_with(&self.trap), "the trap");
                self.inner.range(table, start, end)
            }
        }
        struct PanickingListener;
        impl MomentumEventListener for PanickingListener {
            fn insert_momentum(&self, _: &DetailedMomentum) {
                panic!("a listener");
            }
            fn delete_momentum(&self, _: &DetailedMomentum) {}
        }

        let user = Address::ZERO;
        let cached_plasma = chain_plasma_key_prefix_arr(user).to_vec();
        let its_plasma = join_bytes(&[ACCOUNT_STORE_PREFIX, user.bytes(), CHAIN_PLASMA_KEY]);
        let key = b"\x7fa key of nobody".to_vec();
        for (when, trap, writes, halts) in [
            // The chain cache asks what the plasma was.
            ("before", cached_plasma, its_plasma, false),
            // The store asks what is overwritten.
            ("while it is staged", key.clone(), key.clone(), true),
            ("in a listener", b"\xff".to_vec(), key, true),
        ] {
            let dir = TempDir::new("panic_in_a_write");
            let hlog = HeightLog::open_with(&dir.0, HeightLogConfig::default()).unwrap();
            let backend = Arc::new(Trapped {
                inner: Arc::new(MemEngine::new()),
                trap,
            });
            let store =
                VersionedStore::from_parts_in_dir(backend, Arc::new(hlog), None, test_store_cfg());
            let chain = crate::chain::new_chain(store.unwrap(), "mem", false, None);
            commit_chain(&chain.momentum_pool(), 2);
            let told = Arc::new(Mutex::new(Vec::new()));
            let tell = Arc::clone(&told);
            chain.on_halt(move |msg, err| tell.lock().push((msg.to_owned(), err.to_string())));
            if when == "in a listener" {
                chain.register(Arc::new(PanickingListener));
            }

            let mut patch = Patch::new();
            patch.put(&writes, &[1]);
            let written = std::thread::scope(|scope| {
                let write = || {
                    let guard = chain.acquire_insert("a slot of the pillar");
                    let next = make_tx(3, MomentumContent::default(), patch);
                    chain.add_momentum_transaction(&guard, next)
                };
                scope.spawn(write).join()
            });
            assert!(written.is_err(), "{when}: no panic");

            let guard = chain.acquire_insert("the next import");
            let height = chain.momentum_pool().staged_view().frontier().height;
            let next = make_tx(height + 1, MomentumContent::default(), Patch::new());
            let next = chain.add_momentum_transaction(&guard, next);
            if halts {
                let cause = "chain: canonical state uncertain after failed rollback: \
                             panic while a momentum was added";
                let msg = "the chain is in an unknown state, can't continue";
                assert_eq!(*told.lock(), [(msg.into(), cause.into())], "{when}");
                let refused = next.expect_err(when);
                assert!(refused.is_canonical_state_uncertain(), "{when}: {refused}");
                assert_eq!(refused.to_string(), cause, "{when}");
            } else {
                next.expect(when);
                assert_eq!(*told.lock(), [], "{when}");
                assert_eq!(height, 2, "{when}");
            }
        }
    }

    /// Every write to the store can be the first to find out that one before it has failed. That
    /// one is the cause, whatever fails after it. It is logged and told once, also if the node only
    /// listens later.
    #[test]
    fn a_failed_write_halts_the_chain_once_and_is_the_cause_from_then_on() {
        let (key, value) = (&b"key"[..], &b"value"[..]);
        type Write = fn(&crate::chain::Chain, &[u8], &[u8]) -> Result<(), ChainError>;
        let writes: [(&str, Write); 5] = [
            ("put", |chain, key, value| chain.put_consensus(key, value)),
            ("delete", |chain, key, _| chain.delete_consensus(key)),
            ("batch", |chain, key, value| {
                chain.put_consensus_batch(&[TableWrite::Put(key.to_vec(), value.to_vec())])
            }),
            ("drain", |chain, _, _| chain.drain_storage()),
            ("stop", |chain, _, _| chain.stop()),
        ];
        for (what, write) in writes {
            let (_dir, backend, store) = open_store_with_fault(what, test_store_cfg());
            let chain = crate::chain::new_chain(store, "mem", false, None);
            let told = Arc::new(Mutex::new(Vec::new()));
            for listener in ["first", "second"] {
                let told = Arc::clone(&told);
                chain.on_halt(move |msg, err| {
                    told.lock()
                        .push((listener, msg.to_owned(), err.to_string()));
                });
            }
            let pool = chain.momentum_pool();
            commit_chain(&pool, 2);
            pool.drain().unwrap();
            backend.arm_fail_after(0, "disk full");
            pool.add_momentum_transaction(
                &InsertGuard::standalone("an import"),
                make_tx(3, MomentumContent::default(), Patch::new()),
            )
            .unwrap();
            pool.drain().unwrap_err();
            assert_eq!(*told.lock(), [], "nobody has asked the chain");

            let (found, lines) = SaveLogs::of(|| {
                let found = write(&chain, key, value).expect_err(what);
                let insert = chain.acquire_insert("another failure");
                let later = chain.halt(&insert, &ChainError::Other("no old branch".into()));
                assert_eq!(later.to_string(), found.to_string());
                found.to_string()
            });
            assert!(
                found.starts_with("chain: canonical state uncertain after failed rollback\n"),
                "{what}: {found}"
            );
            assert!(found.contains("disk full"), "{what}: {found}");
            assert_eq!(lines.matches("chain state unknown").count(), 1, "{lines}");
            let msg = "the chain could not be stored, can't continue";
            assert_eq!(*told.lock(), [("first", msg.into(), found.clone())]);
            for (again, write) in writes {
                if again != "stop" {
                    let refused = write(&chain, key, value).expect_err(again);
                    assert_eq!(refused.to_string(), found, "{again} after {what}");
                }
            }
            chain.on_halt(|_, _| panic!("the chain was halted before"));
            assert_eq!(chain.check_not_halted().unwrap_err().to_string(), found);
            assert_eq!(told.lock().len(), 1);
        }
    }

    #[test]
    fn indexes_track_exact_hash_height_across_sibling_reorg_and_reject_aba() {
        let (_dir, pool) = open_pool("aba_sibling_reorg");
        let guard = InsertGuard::standalone("test");

        let tx1 = make_tx(1, MomentumContent::default(), Patch::new());
        let id1 = tx1.momentum.identifier();
        pool.add_momentum_transaction(&guard, tx1).unwrap();

        let tx2_a = make_tx(2, MomentumContent::default(), Patch::new());
        let id2_a = tx2_a.momentum.identifier();
        pool.add_momentum_transaction(&guard, tx2_a).unwrap();

        let query_t = UNIX_EPOCH + Duration::from_secs(1_700_000_025);
        assert_eq!(pool.timestamp_index().frontier_id(), id2_a);
        assert_eq!(pool.delegation_index().frontier_id(), id2_a);
        assert_eq!(
            pool.timestamp_index()
                .height_before_time_if_frontier(id2_a, query_t),
            Some(Some(2))
        );
        assert!(pool
            .delegation_index()
            .compute_pillar_delegations_if_frontier(id2_a)
            .is_some());

        // Roll back to height 1 and commit sibling momentum at height 2 with distinct hash & timestamp.
        pool.rollback_to(&guard, id1).unwrap();
        assert_eq!(pool.timestamp_index().frontier_id(), id1);
        assert_eq!(pool.delegation_index().frontier_id(), id1);

        let id2_b = HashHeight::new(Hash::new(b"sibling-branch-b-h2"), 2);
        let tx2_b = MomentumTransaction::new(
            Momentum {
                version: 1,
                chain_identifier: 1,
                hash: id2_b.hash,
                previous_hash: id1.hash,
                height: 2,
                timestamp_unix: 1_700_000_030,
                content: MomentumContent::default(),
                ..Default::default()
            },
            Patch::new(),
        );
        pool.add_momentum_transaction(&guard, tx2_b).unwrap();

        // Sibling hash id2_a MUST be rejected by BOTH indexes; exact id2_b hits both.
        assert_eq!(pool.timestamp_index().frontier_id(), id2_b);
        assert_eq!(pool.delegation_index().frontier_id(), id2_b);
        assert_eq!(
            pool.timestamp_index()
                .height_before_time_if_frontier(id2_a, query_t),
            None
        );
        assert!(pool
            .delegation_index()
            .compute_pillar_delegations_if_frontier(id2_a)
            .is_none());
        assert_eq!(
            pool.timestamp_index()
                .height_before_time_if_frontier(id2_b, query_t),
            Some(Some(1))
        );
        assert!(pool
            .delegation_index()
            .compute_pillar_delegations_if_frontier(id2_b)
            .is_some());
    }

    #[test]
    fn get_momentum_before_time_falls_back_when_timestamp_index_unbootstrapped() {
        struct TestGenesis(Momentum);
        impl Genesis for TestGenesis {
            fn chain_identifier(&self) -> u64 {
                1
            }
            fn is_genesis_momentum(&self, hash: Hash) -> bool {
                self.0.hash == hash
            }
            fn get_genesis_momentum(&self) -> Momentum {
                self.0.clone()
            }
            fn get_genesis_transaction(&self) -> MomentumTransaction {
                MomentumTransaction::new(self.0.clone(), Patch::new())
            }
            fn get_spork_address(&self) -> Option<Address> {
                None
            }
        }

        let dir = TempDir::new("unbootstrapped_ts_fallback");
        let genesis: Arc<dyn Genesis> = Arc::new(TestGenesis(
            make_tx(1, MomentumContent::default(), Patch::new()).momentum,
        ));

        // Populate heights 1..=3 (timestamps 1_700_000_010, 020, 030) through a persistent store.
        {
            let store = VersionedStore::open_redb(&dir.0, test_store_cfg()).unwrap();
            let pool = new_momentum_pool(store, "redb", Some(Arc::clone(&genesis)));
            commit_chain(&pool, 3);
            pool.stop().unwrap();
            assert_eq!(pool.frontier_view().frontier(), test_hash_height(3));
        }

        // Reopen a fresh MomentumPool over the persisted store WITHOUT calling bootstrap_indexes().
        let store2 = VersionedStore::open_redb(&dir.0, test_store_cfg()).unwrap();
        let reopened = new_momentum_pool(store2, "redb", Some(genesis));
        assert_eq!(reopened.frontier_view().frontier(), test_hash_height(3));
        assert_eq!(reopened.timestamp_index().len(), 0);
        assert_eq!(reopened.timestamp_index().frontier_id(), HashHeight::ZERO);

        let before_genesis = UNIX_EPOCH + Duration::from_secs(1_700_000_005);
        let between_2_and_3 = UNIX_EPOCH + Duration::from_secs(1_700_000_025);
        let after_tip = UNIX_EPOCH + Duration::from_secs(1_700_000_035);

        // Unbootstrapped TimestampIndex must miss the frontier guard and fall back to MomentumStore.
        assert!(reopened
            .get_momentum_before_time(before_genesis)
            .unwrap()
            .is_none());
        let m2_fallback = reopened
            .get_momentum_before_time(between_2_and_3)
            .unwrap()
            .expect("unbootstrapped fallback must find height 2");
        assert_eq!(m2_fallback.identifier(), test_hash_height(2));
        let m3_fallback = reopened
            .get_momentum_before_time(after_tip)
            .unwrap()
            .expect("unbootstrapped fallback must find height 3");
        assert_eq!(m3_fallback.identifier(), test_hash_height(3));

        // After bootstrap_indexes(), the indexed fast path must return exact identical results.
        reopened.bootstrap_indexes().unwrap();
        assert_eq!(reopened.timestamp_index().len(), 3);
        assert_eq!(
            reopened.timestamp_index().frontier_id(),
            test_hash_height(3)
        );
        assert!(reopened
            .get_momentum_before_time(before_genesis)
            .unwrap()
            .is_none());
        assert_eq!(
            reopened
                .get_momentum_before_time(between_2_and_3)
                .unwrap()
                .unwrap()
                .identifier(),
            test_hash_height(2)
        );
        assert_eq!(
            reopened
                .get_momentum_before_time(after_tip)
                .unwrap()
                .unwrap()
                .identifier(),
            test_hash_height(3)
        );
    }

    #[test]
    fn full_pages_of_timestamps_are_kept_beside_the_history() {
        let dir = TempDir::new("timestamps_file");
        let file = dir.0.join("history/timestamps.dat");
        let page = crate::indexes::TIMESTAMP_PAGE_SIZE as u64;
        let mut store = VersionedStore::open_redb(&dir.0, StoreConfig::default()).unwrap();
        for h in 1..page {
            let momentum = make_tx(h, MomentumContent::default(), Patch::new()).momentum;
            let proto = momentum.serialize().unwrap();
            store
                .stage_momentum(MomentumCommitInput::nom_only(
                    momentum.identifier(),
                    proto,
                    Patch::new(),
                ))
                .unwrap();
        }
        let pool = new_momentum_pool(store, "redb", None);
        pool.bootstrap_indexes().unwrap();
        assert!(!file.exists());
        pool.add_momentum_transaction(
            &InsertGuard::standalone("the last one of the page"),
            make_tx(page, MomentumContent::default(), Patch::new()),
        )
        .unwrap();
        assert!(file.exists());
        pool.stop().unwrap();

        // A start makes the file where there is none.
        std::fs::remove_file(&file).unwrap();
        drop(pool);
        let store = VersionedStore::open_redb(&dir.0, StoreConfig::default()).unwrap();
        let pool = new_momentum_pool(store, "redb", None);
        pool.bootstrap_indexes().unwrap();
        assert!(file.exists());
        assert_eq!(pool.timestamp_index().frontier_id(), test_hash_height(page));
    }

    #[test]
    fn staged_view_observes_unflushed_batches_and_pins_immutably() {
        let dir = TempDir::new("staged_batch_pin");
        let cfg = StoreConfig {
            hot_cache_bytes: 64 * 1024,
            flush_policy: FlushPolicy {
                max_count: 64,
                max_staged_bytes: 64 * 1024 * 1024,
                max_age: Duration::from_secs(60),
            },
            ..StoreConfig::default()
        };
        let store = VersionedStore::open_mem(&dir.0, cfg).unwrap();
        let pool = new_momentum_pool(store, "mem", None);
        let guard = InsertGuard::standalone("staged");

        // Stage momentums 1..=3 without triggering Stage-5 flush.
        for h in 1..=3u64 {
            let mut patch = Patch::new();
            patch.put(format!("k{h}").as_bytes(), format!("v{h}").as_bytes());
            pool.add_momentum_transaction(&guard, make_tx(h, MomentumContent::default(), patch))
                .unwrap();
        }
        pool.put_consensus(b"ckey", b"cval").unwrap();

        // Durable FrontierView is still at height 0, while PinnedStagedView sees height 3 & consensus!
        assert_eq!(pool.frontier_view().frontier(), HashHeight::ZERO);
        assert_eq!(pool.staged_view().frontier(), test_hash_height(3));
        assert_eq!(pool.get_consensus(b"ckey").unwrap(), Some(b"cval".to_vec()));
        assert_eq!(
            pool.chain_cache()
                .get_frontier_cache_store()
                .unwrap()
                .identifier(),
            test_hash_height(3)
        );

        // Pin frontier store & view at height 3 before mutating k1 and advancing to height 5.
        let pinned_view_3 = pool.staged_view();
        let pinned_at_3 = pool.get_frontier_momentum_store().unwrap();
        assert_eq!(pinned_at_3.identifier().unwrap(), test_hash_height(3));

        let mut p4 = Patch::new();
        p4.put(b"k1", b"v1_updated");
        p4.put(b"k4", b"v4");
        pool.add_momentum_transaction(&guard, make_tx(4, MomentumContent::default(), p4))
            .unwrap();
        pool.add_momentum_transaction(&guard, make_tx(5, MomentumContent::default(), Patch::new()))
            .unwrap();

        // Pinned snapshot at height 3 MUST remain strictly immutable!
        assert_eq!(pinned_at_3.identifier().unwrap(), test_hash_height(3));
        assert_eq!(
            PinnedStagedView::get(&pinned_view_3, TableId::NomState, b"k1").unwrap(),
            Some(b"v1".to_vec())
        );
        assert_eq!(
            PinnedStagedView::get(&pinned_view_3, TableId::NomState, b"k4").unwrap(),
            None
        );

        // Fresh frontier store & view see height 5 + updated k1 + k4.
        let live_view_5 = pool.staged_view();
        let live_at_5 = pool.get_frontier_momentum_store().unwrap();
        assert_eq!(live_at_5.identifier().unwrap(), test_hash_height(5));
        assert_eq!(
            PinnedStagedView::get(&live_view_5, TableId::NomState, b"k1").unwrap(),
            Some(b"v1_updated".to_vec())
        );
        assert_eq!(
            PinnedStagedView::get(&live_view_5, TableId::NomState, b"k4").unwrap(),
            Some(b"v4".to_vec())
        );

        // Drain barrier flushes all 5 momentums + consensus entry durably into FrontierView.
        pool.drain().unwrap();
        let fv = pool.frontier_view();
        assert_eq!(fv.frontier(), test_hash_height(5));
        assert_eq!(
            FrontierView::get(&fv, TableId::Consensus, b"ckey").unwrap(),
            Some(b"cval".to_vec())
        );
        pool.stop().unwrap();
    }
}
