//! Dual-ledger chain orchestrator (`chain/chain.go`).
//!
//! Coordinates the concrete v2 [`MomentumPool`] (`VersionedStore` `L5`, O(1) materialized
//! `SporkIndex` / `TimestampIndex` / `DelegationIndex` `L6`), in-memory [`AccountPool`] (`L4`),
//! copy-on-write [`MomentumEventHub`] (`L6`), and coalesced [`ChainCache`] (`TableId::ChainCache`
//! and `TableId::ChainCacheRb`, `L6` `last_plasma`) under a single chain-wide insert lock
//! ([`InsertGuard`], rank **`L1`**).

use std::cell::Cell;
use std::path::Path;
use std::sync::Arc;
use std::time::SystemTime;

use zenon_common::cancel::CancellationToken;
use zenon_common::encoding::hex::encode_hex;
use zenon_common::logs::targets;
use zenon_common::params::{ProtocolParams, ALPHANET_CHAIN_IDENTIFIER};
use zenon_common::storage::KvRead;
use zenon_common::sync::{lock_rank, Mutex, MutexGuard};
use zenon_common::types::{Address, Hash, HashHeight, ImplementedSpork, PillarDelegationDetail};
use zenon_common::{zerror, zinfo};
use zenon_nom::{
    AccountBlock, AccountBlockTransaction, DetailedMomentum, Momentum, MomentumTransaction,
};
use zenon_store::{Patch, PinnedStagedView, StoreConfig, TableWrite, VersionedStore};

use crate::account_pool::{
    new_account_pool_with_params, AccountPool, PoolAccountStore, PriceGrace, Stable,
    UncommittedSnapshot,
};
use crate::admission_fence::{AdmissionTicket, AdmissionWaitPolicy, WaitBudget};
use crate::chain_cache::{check_cache_rollback_window, ChainCache};
use crate::error::{ChainError, CANONICAL_STATE_UNCERTAIN, CHAIN_UNKNOWN};
use crate::indexes::{DelegationIndex, SporkIndex, TimestampIndex};
use crate::interface::{InsertGuard, MomentumEventListener};
use crate::momentum::MomentumStore;
use crate::momentum_events::MomentumEventHub;
use crate::momentum_overlay::MomentumOverlay;
use crate::momentum_pool::{new_momentum_pool_with_params, MomentumPool, RemovedMomentum};
use crate::store::{CacheReader, Genesis};

/// `TableId::NomMeta` key under which persistent chain databases record the genesis spork
/// address they were first initialized with (`chain.sporkAddressMetadataKey`).
pub const SPORK_ADDRESS_METADATA_KEY: &[u8] = b"genesis-spork-address";

/// `TableId::NomMeta` key under which the databases of networks other than Alphanet record the
/// name of their [`PlasmaProfile`](zenon_common::params::PlasmaProfile)
/// (go-zenon-v1 `plasmaProfileMetaKey`).
pub const PLASMA_PROFILE_METADATA_KEY: &[u8] = b"node:plasma_profile";

/// Concrete dual-ledger chain coordinator (`chain.chain`).
pub struct Chain {
    genesis: Option<Arc<dyn Genesis>>,
    account_pool: Arc<AccountPool>,
    momentum_pool: Arc<MomentumPool>,
    momentum_events: Arc<MomentumEventHub>,
    chain_cache: Arc<ChainCache>,
    params: Arc<ProtocolParams>,
    insert: Mutex<()>,
    bind_spork_metadata: bool,
    #[cfg(feature = "test-hooks")]
    test_hooks: crate::test_hooks::HookSlot,
}

/// Compatibility alias for downstream callers referring to `ChainImpl`.
pub type ChainImpl = Chain;

impl Chain {
    /// Opens a persistent `redb`-backed [`Chain`] at `dir` with default Alphanet [`ProtocolParams`]
    /// (deriving `params.spork_address` from `genesis` and enforcing `SPORK_ADDRESS_METADATA_KEY`).
    pub fn open_redb(
        dir: impl AsRef<Path>,
        cfg: StoreConfig,
        genesis: Option<Arc<dyn Genesis>>,
    ) -> Result<Arc<Self>, ChainError> {
        let path = dir.as_ref();
        let store = VersionedStore::open_redb(path, cfg)?;
        Ok(Self::new(store, path.display().to_string(), true, genesis))
    }

    /// Assembles a [`Chain`] over an already-opened [`VersionedStore`], populating
    /// `params.spork_address` from `genesis`.
    ///
    /// Pass `bind_spork_metadata = true` for persistent stores (records and checks
    /// `SPORK_ADDRESS_METADATA_KEY` and `PLASMA_PROFILE_METADATA_KEY`) and `false` for ephemeral
    /// in-memory test stores.
    pub fn new(
        store: VersionedStore,
        location: impl Into<String>,
        bind_spork_metadata: bool,
        genesis: Option<Arc<dyn Genesis>>,
    ) -> Arc<Self> {
        let spork_address = genesis.as_ref().and_then(|g| g.get_spork_address());
        let params = Arc::new(ProtocolParams::default().with_spork_address(spork_address));
        Self::with_params(store, location, bind_spork_metadata, genesis, params)
    }

    /// Assembles a [`Chain`] with explicit [`ProtocolParams`].
    pub fn with_params(
        store: VersionedStore,
        location: impl Into<String>,
        bind_spork_metadata: bool,
        genesis: Option<Arc<dyn Genesis>>,
        params: Arc<ProtocolParams>,
    ) -> Arc<Self> {
        let momentum_pool =
            new_momentum_pool_with_params(store, location, genesis.clone(), Arc::clone(&params));
        let momentum_events = momentum_pool.event_hub();
        let chain_cache = momentum_pool.chain_cache();
        let account_pool = new_account_pool_with_params(
            Arc::clone(&momentum_pool) as Arc<dyn Stable>,
            Arc::clone(&params),
        );
        account_pool.set_cache_at(Some(chain_cache.cache_store_at()));
        account_pool.set_spork_index(Some(Arc::clone(momentum_pool.spork_index())));

        Arc::new(Self {
            genesis,
            account_pool,
            momentum_pool,
            momentum_events,
            chain_cache,
            params,
            insert: Mutex::with_rank((), lock_rank::L1),
            bind_spork_metadata,
            #[cfg(feature = "test-hooks")]
            test_hooks: crate::test_hooks::HookSlot::default(),
        })
    }

    /// Attaches dev-only call counters and fault injectors (feature `test-hooks`), replacing any
    /// hooks attached before.
    #[cfg(feature = "test-hooks")]
    pub fn set_test_hooks(&self, hooks: Arc<crate::test_hooks::ChainTestHooks>) {
        self.test_hooks.set(Some(hooks));
    }

    /// Detaches the dev-only hooks attached by [`Self::set_test_hooks`].
    #[cfg(feature = "test-hooks")]
    pub fn clear_test_hooks(&self) {
        self.test_hooks.set(None);
    }

    #[cfg(feature = "test-hooks")]
    pub(crate) fn test_hooks(&self) -> Option<Arc<crate::test_hooks::ChainTestHooks>> {
        self.test_hooks.get()
    }

    /// Returns the underlying [`AccountPool`].
    #[inline]
    #[must_use]
    pub fn account_pool(&self) -> Arc<AccountPool> {
        Arc::clone(&self.account_pool)
    }

    /// Returns the underlying [`MomentumPool`].
    #[inline]
    #[must_use]
    pub fn momentum_pool(&self) -> Arc<MomentumPool> {
        Arc::clone(&self.momentum_pool)
    }

    /// Ends what the store does with its files in the background. The chain goes on without.
    pub fn stop_merging(&self) {
        self.momentum_pool.write_once().stop_merging();
    }

    /// Returns the underlying coalesced [`ChainCache`].
    #[inline]
    #[must_use]
    pub fn chain_cache(&self) -> Arc<ChainCache> {
        Arc::clone(&self.chain_cache)
    }

    /// Returns the underlying [`MomentumEventHub`].
    #[inline]
    #[must_use]
    pub fn event_hub(&self) -> Arc<MomentumEventHub> {
        Arc::clone(&self.momentum_events)
    }

    /// Returns the O(1) materialized [`SporkIndex`].
    #[inline]
    #[must_use]
    pub fn spork_index(&self) -> &Arc<SporkIndex> {
        self.momentum_pool.spork_index()
    }

    /// Returns the O(log N) in-RAM [`TimestampIndex`].
    #[inline]
    #[must_use]
    pub fn timestamp_index(&self) -> &Arc<TimestampIndex> {
        self.momentum_pool.timestamp_index()
    }

    /// Returns the O(1) incremental [`DelegationIndex`].
    #[inline]
    #[must_use]
    pub fn delegation_index(&self) -> &Arc<DelegationIndex> {
        self.momentum_pool.delegation_index()
    }

    /// Returns the [`ProtocolParams`] bound to this chain instance.
    #[inline]
    #[must_use]
    pub fn params(&self) -> &Arc<ProtocolParams> {
        &self.params
    }

    /// Acquires the outermost chain-wide insert lock (`L1`, `chain.AcquireInsert`).
    pub fn acquire_insert(&self, reason: &str) -> InsertGuard<'_> {
        InsertGuard::acquire(&self.insert, reason).with_pool(&self.account_pool)
    }

    /// Registers a [`MomentumEventListener`].
    pub fn register(&self, listener: Arc<dyn MomentumEventListener>) {
        self.momentum_events.register(listener);
    }

    /// Unregisters a [`MomentumEventListener`].
    pub fn unregister(&self, listener: &Arc<dyn MomentumEventListener>) {
        self.momentum_events.unregister(listener);
    }

    /// Whether `listener` (by pointer identity) is registered for momentum events.
    #[must_use]
    pub fn is_registered(&self, listener: &Arc<dyn MomentumEventListener>) -> bool {
        self.momentum_events.contains(listener)
    }

    // === MomentumPool delegation ===

    /// Returns a lock-free [`MomentumStore`] over the current staged frontier (`B_staging ->
    /// B_frozen -> FrontierView`, strictly snapshot-pinned).
    #[must_use]
    pub fn get_frontier_momentum_store(&self) -> Option<MomentumStore<Arc<PinnedStagedView>>> {
        #[cfg(feature = "test-hooks")]
        if let Some(hooks) = self.test_hooks.get() {
            hooks.on_get_frontier_store(crate::test_hooks::Moment::Before);
        }
        let store = self.momentum_pool.get_frontier_momentum_store();
        #[cfg(feature = "test-hooks")]
        if let Some(hooks) = self.test_hooks.get() {
            hooks.on_get_frontier_store(crate::test_hooks::Moment::After);
        }
        store
    }

    /// B3 drain barrier: flushes all staged momentums and consensus writes to Stage 5 durably
    /// before returning (for block production, snapshots, and explicit durability boundaries).
    ///
    /// Momentums get into the chain before they are on disk. If they can't be written the state of
    /// the chain is uncertain, as after any other failed change of it, and it is halted. So it is
    /// by whatever else finds that out first.
    pub fn drain_storage(&self) -> Result<(), ChainError> {
        self.check_not_halted()?;
        self.momentum_pool
            .drain()
            .map_err(|err| self.halt_if_lost(err))
    }

    /// Returns the lock-free shared [`zenon_common::atomic_view::AtomicView`] of the durably
    /// flushed [`zenon_store::FrontierView`] (consumed by Stage-3 MVCC prefetchers).
    #[inline]
    #[must_use]
    pub fn shared_frontier_view(
        &self,
    ) -> Arc<zenon_common::atomic_view::AtomicView<zenon_store::FrontierView>> {
        self.momentum_pool.shared_frontier_view()
    }

    /// Returns the shared 256-shard [`zenon_store::HotStateCache`] (warmed by Stage-3 MVCC
    /// prefetchers via `try_prefetch_fill`).
    #[must_use]
    pub fn hot_cache(&self) -> Arc<zenon_store::HotStateCache> {
        self.momentum_pool.hot_cache()
    }

    /// Returns a lock-free [`MomentumStore`] anchored at `identifier`.
    #[must_use]
    pub fn get_momentum_store(
        &self,
        identifier: HashHeight,
    ) -> Option<MomentumStore<Arc<dyn KvRead + Send + Sync>>> {
        self.try_get_momentum_store(identifier).ok().flatten()
    }

    /// Like [`Self::get_momentum_store`], telling a momentum that is not on the canonical chain
    /// (`None`) from a store this node can't open.
    pub fn try_get_momentum_store(
        &self,
        identifier: HashHeight,
    ) -> Result<Option<MomentumStore<Arc<dyn KvRead + Send + Sync>>>, ChainError> {
        #[cfg(feature = "test-hooks")]
        if let Some(hooks) = self.test_hooks.get() {
            hooks.on_get_momentum_store(identifier);
        }
        self.momentum_pool.try_get_momentum_store(identifier)
    }

    /// Returns an independent copy of the stored state [`Patch`] for `identifier`.
    #[must_use]
    pub fn get_momentum_patch(&self, identifier: HashHeight) -> Option<Patch> {
        self.momentum_pool.get_momentum_patch(identifier)
    }

    /// Returns the latest canonical momentum strictly before `timestamp` via [`TimestampIndex`].
    pub fn get_momentum_before_time(
        &self,
        timestamp: SystemTime,
    ) -> Result<Option<Momentum>, ChainError> {
        self.momentum_pool.get_momentum_before_time(timestamp)
    }

    /// Whether `implemented` is active at the published frontier.
    #[inline]
    #[must_use]
    pub fn is_spork_active(&self, implemented: &ImplementedSpork) -> bool {
        self.momentum_pool.is_spork_active(implemented)
    }

    /// O(1) materialized pillar delegation weights backed by [`DelegationIndex`].
    #[inline]
    #[must_use]
    pub fn compute_pillar_delegations(&self) -> Vec<PillarDelegationDetail> {
        self.momentum_pool.compute_pillar_delegations()
    }

    /// Reads an entry from `TableId::Consensus` lock-free through the durable [`FrontierView`].
    pub fn get_consensus(&self, key: &[u8]) -> Result<Option<Vec<u8>>, ChainError> {
        self.momentum_pool.get_consensus(key)
    }

    /// Durably writes `(key, value)` into `TableId::Consensus` (`L5`).
    pub fn put_consensus(&self, key: &[u8], value: &[u8]) -> Result<(), ChainError> {
        self.check_not_halted()?;
        self.momentum_pool
            .put_consensus(key, value)
            .map_err(|err| self.halt_if_lost(err))
    }

    /// Durably deletes `key` from `TableId::Consensus` (`L5`).
    pub fn delete_consensus(&self, key: &[u8]) -> Result<(), ChainError> {
        self.check_not_halted()?;
        self.momentum_pool
            .delete_consensus(key)
            .map_err(|err| self.halt_if_lost(err))
    }

    /// Atomically applies `ops` (`Put`/`Delete`) into `TableId::Consensus` (`L5`).
    pub fn put_consensus_batch(&self, ops: &[TableWrite]) -> Result<(), ChainError> {
        self.check_not_halted()?;
        self.momentum_pool
            .put_consensus_batch(ops)
            .map_err(|err| self.halt_if_lost(err))
    }

    pub fn add_momentum_transaction(
        &self,
        insert_guard: &InsertGuard<'_>,
        transaction: MomentumTransaction,
    ) -> Result<(), ChainError> {
        self.check_not_halted()?;
        #[cfg(feature = "test-hooks")]
        if let Some(hooks) = self.test_hooks.get() {
            hooks.before_commit(transaction.momentum.identifier())?;
        }
        let halt = HaltOnPanic {
            chain: self,
            has_changed: Cell::new(false),
        };
        let res =
            self.momentum_pool
                .add_noting_changes(insert_guard, transaction, &halt.has_changed);
        res.map_err(|err| self.halt_if_lost(err))
    }

    pub fn capture_branch_above(
        &self,
        insert_guard: &InsertGuard<'_>,
        identifier: HashHeight,
    ) -> Result<Vec<RemovedMomentum>, ChainError> {
        self.momentum_pool
            .capture_branch_above(insert_guard, identifier)
    }

    /// Removes every momentum above `identifier`.
    ///
    /// From the first call under `insert_guard` until that guard is released a reorg is running:
    /// no account block is admitted, and at the end the pool keeps those blocks pending before
    /// it that are valid on the chain as it is then (see [`crate::admission_fence`]).
    pub fn rollback_to(
        &self,
        insert_guard: &InsertGuard<'_>,
        identifier: HashHeight,
    ) -> Result<(), ChainError> {
        self.check_not_halted()?;
        #[cfg(feature = "test-hooks")]
        if let Some(hooks) = self.test_hooks.get() {
            hooks.on_rollback_to();
        }
        self.account_pool.begin_reorg_window();
        let res = self.momentum_pool.rollback_to(insert_guard, identifier);
        res.map_err(|err| self.halt_if_lost(err))
    }

    /// Sets who is told that the chain is halted, with a message and the cause (go-zenon-v1
    /// `OnFatalError`). Whoever finds out first tells, and only once. It holds no lock but its
    /// caller's, which can be the insert lock. A panic during a reorg halts the chain, too, so the
    /// handler must not panic itself.
    ///
    /// The first handler stays. It hears nothing of a chain that is halted already, which
    /// [`Self::check_not_halted`] tells.
    pub fn on_halt(&self, handler: impl Fn(&str, ChainError) + Send + Sync + 'static) {
        self.account_pool.on_halt(handler);
    }

    /// Halts the chain if `err` leaves it in an unknown state, or if the store has ended. That is
    /// often the fault of an earlier momentum, whose write failed after it got into the chain.
    ///
    /// A spork that this node does not know stays what it is: it stops the node, too.
    fn halt_if_lost(&self, err: ChainError) -> ChainError {
        if !err.is_canonical_state_uncertain() && self.momentum_pool.storage_failure().is_none() {
            return err;
        }
        let halted = self.halt_for(&err);
        if err.is_unimplemented_spork() {
            err
        } else {
            halted
        }
    }

    /// Refuses every momentum, rollback and account block from now on
    /// (`AccountPool.FailReorgWindow`). The chain does so itself where a change of it leaves an
    /// unknown state. This is for whoever makes several changes that belong together, such as a
    /// reorg that can't put the old branch back.
    ///
    /// Tells the node ([`Self::on_halt`]), and returns the error for the caller. Whatever `cause`
    /// is, that says that the state is uncertain, with the text that everybody refused later sees
    /// (`errors.Join(chain.ErrCanonicalStateUncertain, ..)`). It names what halted the chain first,
    /// and the failed write if the store has ended, since whatever fails after that is of no use
    /// to anybody.
    pub fn halt(&self, _insert_guard: &InsertGuard<'_>, cause: &ChainError) -> ChainError {
        self.halt_for(cause)
    }

    fn halt_for(&self, cause: &ChainError) -> ChainError {
        let (msg, mut text) = match self.momentum_pool.storage_failure() {
            Some(failed_write) => (
                "the chain could not be stored, can't continue",
                failed_write,
            ),
            None => (CHAIN_UNKNOWN, cause.to_string()),
        };
        if !text.starts_with(CANONICAL_STATE_UNCERTAIN) {
            text = format!("{CANONICAL_STATE_UNCERTAIN}\n{text}");
        }
        ChainError::Halted(self.account_pool.halt_admissions(msg, text))
    }

    /// Fails once the chain is in an unknown state. Nothing is written on top of that, whoever
    /// gets the insert lock next, and no verdict reached on it says anything about a peer.
    ///
    /// go-zenon-v1 has the same rule ("perform zero further canonical writes", `applyLocked`),
    /// but only the import that failed keeps to it; everything else ends with the node.
    pub fn check_not_halted(&self) -> Result<(), ChainError> {
        match self.account_pool.fence().halted() {
            Some(cause) => Err(ChainError::Halted(cause)),
            None => Ok(()),
        }
    }

    /// An empty overlay on the confirmed state, for executing the momentum that follows it.
    #[must_use]
    pub fn momentum_overlay(&self) -> MomentumOverlay {
        MomentumOverlay::new(self)
    }

    // === AccountPool delegation ===

    pub fn add_account_block_transaction(
        &self,
        insert_guard: &InsertGuard<'_>,
        transaction: AccountBlockTransaction,
    ) -> Result<(), ChainError> {
        self.account_pool
            .add_account_block_transaction(insert_guard, transaction)
    }

    /// See [`AccountPool::add_account_block_transaction_with_grace`].
    pub fn add_account_block_transaction_with_grace(
        &self,
        insert_guard: &InsertGuard<'_>,
        transaction: AccountBlockTransaction,
        grace: PriceGrace,
    ) -> Result<(), ChainError> {
        self.account_pool
            .add_account_block_transaction_with_grace(insert_guard, transaction, grace)
    }

    /// Inserts a block that was checked under `ticket`, taking the insert lock for it, for which
    /// it waits as `policy` allows. Fails with [`ChainError::AdmissionReorgInProgress`] once a
    /// reorg voids the ticket, also while waiting. The caller must hold no lock.
    pub fn add_account_block_transaction_with_ticket(
        &self,
        ticket: AdmissionTicket,
        policy: AdmissionWaitPolicy<'_>,
        reason: &str,
        transaction: AccountBlockTransaction,
        grace: PriceGrace,
    ) -> Result<(), ChainError> {
        self.insert_with_ticket(ticket, &policy.into(), reason, transaction, grace)
    }

    pub(crate) fn insert_with_ticket(
        &self,
        ticket: AdmissionTicket,
        budget: &WaitBudget<'_>,
        reason: &str,
        transaction: AccountBlockTransaction,
        grace: PriceGrace,
    ) -> Result<(), ChainError> {
        let lock = self
            .account_pool
            .fence()
            .lock_with_ticket(ticket, budget, || self.try_lock_insert())?;
        let insert_guard = InsertGuard::from_lock(lock, reason).with_pool(&self.account_pool);
        self.account_pool.add_account_block_transaction_with_ticket(
            &insert_guard,
            ticket,
            transaction,
            grace,
        )
    }

    fn try_lock_insert(&self) -> Option<MutexGuard<'_, ()>> {
        let lock = self.insert.try_lock();
        #[cfg(feature = "test-hooks")]
        if let (None, Some(hooks)) = (&lock, self.test_hooks.get()) {
            hooks.on_admission_blocked();
        }
        lock
    }

    pub fn force_add_account_block_transaction(
        &self,
        insert_guard: &InsertGuard<'_>,
        transaction: AccountBlockTransaction,
    ) -> Result<(), ChainError> {
        self.check_not_halted()?;
        #[cfg(feature = "test-hooks")]
        if let Some(hooks) = self.test_hooks.get() {
            hooks.on_force_add(transaction.block.identifier());
        }
        self.account_pool
            .force_add_account_block_transaction(insert_guard, transaction)
    }

    #[must_use]
    pub fn get_patch(&self, address: Address, identifier: HashHeight) -> Option<Patch> {
        self.account_pool.get_patch(address, identifier)
    }

    #[must_use]
    pub fn get_account_store(
        &self,
        address: Address,
        identifier: HashHeight,
    ) -> Option<PoolAccountStore> {
        #[cfg(feature = "test-hooks")]
        if let Some(hooks) = self.test_hooks.get() {
            hooks.on_get_account_store(identifier);
        }
        self.account_pool.get_account_store(address, identifier)
    }

    /// See [`AccountPool::get_account_store_at`].
    pub fn get_account_store_at<S>(
        &self,
        frontier: &MomentumStore<S>,
        address: Address,
        identifier: HashHeight,
    ) -> Result<Option<PoolAccountStore>, ChainError>
    where
        S: KvRead + Clone + Send + Sync + 'static,
    {
        #[cfg(feature = "test-hooks")]
        if let Some(hooks) = self.test_hooks.get() {
            hooks.on_get_account_store(identifier);
        }
        self.account_pool
            .get_account_store_at(frontier, address, identifier)
    }

    #[must_use]
    pub fn get_frontier_account_store(&self, address: Address) -> PoolAccountStore {
        self.account_pool.get_frontier_account_store(address)
    }

    /// See [`AccountPool::get_account_store_for_readers`].
    #[must_use]
    pub fn get_account_store_for_readers(&self, address: Address) -> PoolAccountStore {
        self.account_pool.get_account_store_for_readers(address)
    }

    /// See [`AccountPool::get_account_store_over`].
    pub fn get_account_store_over(
        &self,
        store: &MomentumStore<Arc<PinnedStagedView>>,
        address: Address,
    ) -> Result<PoolAccountStore, ChainError> {
        self.account_pool.get_account_store_over(store, address)
    }

    #[must_use]
    pub fn get_all_uncommitted_account_blocks(&self) -> Vec<AccountBlock> {
        self.account_pool.get_all_uncommitted_account_blocks()
    }

    #[must_use]
    pub fn get_uncommitted_account_blocks_by_address(&self, address: Address) -> Vec<AccountBlock> {
        self.account_pool
            .get_uncommitted_account_blocks_by_address(address)
    }

    pub fn snapshot_uncommitted(
        &self,
        insert_guard: &InsertGuard<'_>,
        addresses: &[Address],
    ) -> UncommittedSnapshot {
        #[cfg(feature = "test-hooks")]
        if let Some(hooks) = self.test_hooks.get() {
            hooks.on_snapshot_uncommitted();
        }
        self.account_pool
            .snapshot_uncommitted(insert_guard, addresses)
    }

    pub fn restore_uncommitted(
        &self,
        insert_guard: &InsertGuard<'_>,
        snapshot: Option<UncommittedSnapshot>,
    ) -> Result<(), ChainError> {
        #[cfg(feature = "test-hooks")]
        if let Some(hooks) = self.test_hooks.get() {
            hooks.on_restore_uncommitted();
        }
        self.account_pool
            .restore_uncommitted(insert_guard, snapshot)
    }

    // === Coalesced ChainCache delegation ===

    /// Lock-free [`CacheReader`] anchored at `identifier`.
    #[must_use]
    pub fn get_cache_store(&self, identifier: HashHeight) -> Option<Arc<dyn CacheReader>> {
        self.chain_cache.get_cache_store(identifier)
    }

    /// Lock-free [`CacheReader`] anchored at the current cache frontier.
    #[must_use]
    pub fn get_frontier_cache_store(&self) -> Option<Arc<dyn CacheReader>> {
        self.chain_cache.get_frontier_cache_store()
    }

    /// Verifies that the coalesced `ChainCache` frontier is already aligned with `detailed`
    /// (since [`Self::add_momentum_transaction`] commits `NomState` + `ChainCache` atomically).
    pub fn update_cache(
        &self,
        _insert_guard: &InsertGuard<'_>,
        detailed: &DetailedMomentum,
        _changes: Option<&Patch>,
    ) -> Result<(), ChainError> {
        #[cfg(feature = "test-hooks")]
        if let Some(hooks) = self.test_hooks.get() {
            hooks.after_commit(detailed.momentum.identifier())?;
        }
        if self.chain_cache.is_stopped() {
            return Err(ChainError::cache_stopped());
        }
        let expected = detailed.momentum.identifier();
        let Some(cs) = self.chain_cache.try_get_frontier_cache_store()? else {
            return Err(ChainError::cache_stopped());
        };
        if cs.identifier() == expected {
            return Ok(());
        }
        Err(ChainError::Other(format!(
            "coalesced chain cache frontier {:?} does not match expected {expected:?}",
            cs.identifier()
        )))
    }

    /// Verifies that the coalesced `ChainCache` frontier is already rolled back to `identifier`
    /// (since [`Self::rollback_to`] rolls back `NomState` + `ChainCache` atomically).
    ///
    /// Refuses a target above the cache frontier or outside the `ROLLBACK_CACHE_SIZE` window
    /// with Go's `chainCache.rollbackTo` errors, in Go's order, before the alignment check.
    pub fn rollback_cache_to(
        &self,
        _insert_guard: &InsertGuard<'_>,
        identifier: HashHeight,
    ) -> Result<(), ChainError> {
        if self.chain_cache.is_stopped() {
            return Err(ChainError::cache_stopped());
        }
        let Some(cs) = self.chain_cache.try_get_frontier_cache_store()? else {
            return Err(ChainError::cache_stopped());
        };
        let frontier = cs.identifier();
        check_cache_rollback_window(frontier, identifier)?;
        if frontier == identifier {
            return Ok(());
        }
        Err(ChainError::Other(format!(
            "coalesced chain cache frontier {frontier:?} does not match rollback target {identifier:?}"
        )))
    }

    // === Lifecycle ===

    /// Initializes the chain module (`chain.Init`):
    /// 1. Commits or verifies the genesis, see [`Self::init_genesis`].
    /// 2. Fails closed if `ProtocolParams::spork_address` differs from genesis spork address.
    /// 3. Rebuilds a `ChainCache` that is not at the frontier, which the indexes read, and
    ///    bootstraps `SporkIndex`, `TimestampIndex`, and `DelegationIndex`.
    /// 4. Registers `AccountPool`, primes Dynamic Plasma & acknowledgement recency.
    /// 5. Logs the frontier.
    pub fn init(&self) -> Result<(), ChainError> {
        zinfo!(target: targets::CHAIN, "initializing ...");
        let frontier_id = self
            .get_frontier_momentum_store()
            .and_then(|s| s.identifier().ok())
            .unwrap_or(HashHeight::ZERO);
        zinfo!(
            target: targets::CHAIN,
            location = self.momentum_pool.location(),
            frontier_identifier = ?frontier_id,
            "starting chain module with db"
        );

        self.init_genesis()?;

        // Fail closed if `ProtocolParams::spork_address` does not match the genesis spork address.
        let genesis_spork = self.genesis.as_ref().and_then(|g| g.get_spork_address());
        if self.params.spork_address != genesis_spork {
            return Err(ChainError::SporkAddressMismatch(format!(
                "ProtocolParams spork_address ({:?}) differs from genesis spork_address ({:?})",
                self.params.spork_address, genesis_spork
            )));
        }

        let insert = self.acquire_insert("align chain cache");
        self.momentum_pool
            .align_chain_cache(&insert, &CancellationToken::new())
            .and_then(|()| self.chain_cache.verify_aligned())
            .map_err(|err| at_step("node: init MomentumPool", err))?;
        insert.unlock();
        self.momentum_pool.bootstrap_indexes()?;

        // Register account pool and prime Dynamic Plasma.
        self.register(Arc::clone(&self.account_pool) as Arc<dyn MomentumEventListener>);
        self.account_pool.refresh_dynamic_plasma();

        let frontier_store = self
            .get_frontier_momentum_store()
            .ok_or_else(|| ChainError::Other("frontier momentum store is nil".into()))?;
        let frontier = frontier_store
            .get_frontier_momentum()?
            .ok_or_else(|| ChainError::Other("frontier momentum is nil".into()))?;

        zinfo!(
            target: targets::CHAIN,
            identifier = ?frontier.identifier(),
            height = frontier.height,
            hash = %frontier.hash,
            "initialized nom"
        );

        zinfo!(target: targets::CHAIN, "initialized");
        Ok(())
    }

    /// Starts the chain module (`chain.Start`).
    pub fn start(&self) -> Result<(), ChainError> {
        zinfo!(target: targets::CHAIN, "starting ...");
        zinfo!(target: targets::CHAIN, "started");
        Ok(())
    }

    /// Unregisters `AccountPool`, marks `ChainCache` stopped, stops `VersionedStore`
    /// (`chain.Stop`), and ends every waiting admission. The chain is halted if the last momentums
    /// can't be written.
    ///
    /// It waits for whoever writes to the chain. What has to end before it may wait for the files
    /// of the store to be merged, so a node begins its stop with [`Self::stop_merging`].
    pub fn stop(&self) -> Result<(), ChainError> {
        zinfo!(target: targets::CHAIN, "stopping ...");
        let listener: Arc<dyn MomentumEventListener> =
            Arc::clone(&self.account_pool) as Arc<dyn MomentumEventListener>;
        self.unregister(&listener);

        let mut errs = Vec::new();
        self.chain_cache.stop();
        if let Err(err) = self.momentum_pool.stop() {
            errs.push(self.halt_if_lost(err));
        }
        self.account_pool.fence().stop();

        zinfo!(target: targets::CHAIN, "stopped");
        ChainError::join(errs)
    }

    /// Commits the genesis of a new database, or checks that the genesis belongs to the existing
    /// one (go-zenon-v1 `Node.initGenesisIfNeeded`), then fails closed on active sporks this
    /// binary does not implement.
    ///
    /// Repeating it is harmless: the node runs it before it opens the wallet, as Go does, so that
    /// a start that fails there has already bound the database to its network.
    pub fn init_genesis(&self) -> Result<(), ChainError> {
        let genesis = self
            .genesis
            .as_ref()
            .ok_or_else(|| ChainError::Other("genesis store is not configured".into()))?;
        let frontier_store = self
            .get_frontier_momentum_store()
            .ok_or_else(|| ChainError::Other("frontier momentum store is nil".into()))?;
        if frontier_store.identifier()?.is_zero() {
            zinfo!(
                target: targets::CHAIN,
                "did not find any blocks. Inserting genesis block"
            );
            // Before height 1: a crash in between must not leave a database that no longer knows
            // its plasma profile or spork address.
            if self.bind_spork_metadata {
                self.record_plasma_profile(genesis.chain_identifier())
                    .map_err(|err| at_step("node: persist plasma profile", err))?;
                self.bind_spork_address()
                    .map_err(|err| at_step("node: bind genesis spork address", err))?;
            }
            let insert = self.acquire_insert("add genesis momentum");
            // Else the genesis would go on top of a chain cache whose momentums are gone.
            self.momentum_pool
                .align_chain_cache(&insert, &CancellationToken::new())
                .map_err(|err| at_step("node: init MomentumPool", err))?;
            self.momentum_pool
                .add_momentum_transaction(&insert, genesis.get_genesis_transaction())
                .and_then(|()| self.momentum_pool.drain())
                .map_err(|err| at_step("node: commit genesis height 1", err))?;
            insert.unlock();
        } else {
            let supplied = genesis.get_genesis_momentum().hash;
            let persisted = frontier_store
                .get_momentum_by_height(1)?
                .map_or(Hash::default(), |m| m.hash);
            if persisted != supplied {
                return Err(ChainError::Other(format!(
                    "node: supplied genesis config does not match persisted height-1 genesis: \
                     supplied={supplied} persisted={persisted}"
                )));
            }
            zinfo!(
                target: targets::CHAIN,
                "found momentums in DB. genesis-hash matches"
            );
            if self.bind_spork_metadata {
                self.bind_spork_address()?;
            }
        }
        self.check_stored_sporks_implemented()
    }

    /// Alphanet has no choice of profile and records none.
    fn record_plasma_profile(&self, chain_identifier: u64) -> Result<(), ChainError> {
        if chain_identifier == ALPHANET_CHAIN_IDENTIFIER {
            return Ok(());
        }
        let profile = self.params.plasma_profile.name();
        self.momentum_pool
            .put_metadata(PLASMA_PROFILE_METADATA_KEY, profile.as_bytes())
    }

    /// Records the genesis spork address, or compares it with the recorded one
    /// (go-zenon-v1 `genesis.BindGenesisSporkAddress`).
    fn bind_spork_address(&self) -> Result<(), ChainError> {
        let configured = self
            .genesis
            .as_ref()
            .and_then(|g| g.get_spork_address())
            .ok_or_else(|| ChainError::Other("the genesis config has no spork address".into()))?;
        let stored = self
            .momentum_pool
            .get_metadata(SPORK_ADDRESS_METADATA_KEY)?;
        let Some(stored) = stored else {
            zinfo!(
                target: targets::CHAIN,
                spork_address = %configured,
                "binding chain database to genesis spork address"
            );
            return self
                .momentum_pool
                .put_metadata(SPORK_ADDRESS_METADATA_KEY, configured.bytes());
        };
        if stored != configured.bytes() {
            return Err(ChainError::SporkAddressMismatch(format!(
                "genesis: spork address mismatch: stored={} want={}",
                encode_hex(&stored),
                encode_hex(configured.bytes())
            )));
        }
        Ok(())
    }

    /// go-zenon-v1 `checkPersistedGenesisUnimplementedSporks`, then the frontier check of
    /// `chain.NewMomentumPool`.
    fn check_stored_sporks_implemented(&self) -> Result<(), ChainError> {
        let frontier_store = self
            .get_frontier_momentum_store()
            .ok_or_else(|| ChainError::Other("frontier momentum store is nil".into()))?;
        let frontier = frontier_store.identifier()?;
        let mut unimplemented = frontier_store.get_all_defined_sporks()?;
        unimplemented.retain(|s| {
            s.activated
                && s.enforcement_height <= frontier.height
                && !self.params.is_spork_implemented(&s.id)
        });
        let Some(first) = unimplemented.first() else {
            return Ok(());
        };
        zerror!(
            target: targets::CHAIN,
            hash = %frontier.hash,
            height = frontier.height,
            unimplemented = ?unimplemented,
            "can't start node because don't have all sporks implemented"
        );
        let from_genesis: Vec<String> = unimplemented
            .iter()
            .filter(|s| s.enforcement_height <= 1)
            .map(|s| format!("{}(height={})", s.id, s.enforcement_height))
            .collect();
        if !from_genesis.is_empty() {
            // A network of another kind, not a chain that this node followed too far.
            return Err(ChainError::Other(format!(
                "node: detected unimplemented spork(s) pre-activated in genesis: {}",
                from_genesis.join(", ")
            )));
        }
        let message = format!(
            "node: init MomentumPool: chain: unknown active spork enforced at momentum height: \
             height={} spork={}",
            frontier.height, first.id
        );
        Err(ChainError::UnimplementedSporks {
            hash: frontier.hash,
            height: frontier.height,
            spork_ids: unimplemented.iter().map(|s| s.id).collect(),
            message,
        })
    }
}

/// Halts the chain when a momentum that had begun to change it ends in a panic, also one of a
/// listener. In go-zenon-v1 that ends the process. Here the node stops, too, but while it does,
/// others may still want to change the chain. A panic before that is of no consequence for it.
struct HaltOnPanic<'a> {
    chain: &'a Chain,
    has_changed: Cell<bool>,
}

impl Drop for HaltOnPanic<'_> {
    fn drop(&mut self) {
        if self.has_changed.get() && std::thread::panicking() {
            self.chain.halt_for(&ChainError::Other(format!(
                "{CANONICAL_STATE_UNCERTAIN}: panic while a momentum was added"
            )));
        }
    }
}

/// `fmt.Errorf("<step>: %w", err)`: a spork address mismatch stays recognizable.
fn at_step(step: &str, err: ChainError) -> ChainError {
    match err {
        ChainError::SporkAddressMismatch(msg) => {
            ChainError::SporkAddressMismatch(format!("{step}: {msg}"))
        }
        err => ChainError::Other(format!("{step}: {err}")),
    }
}

/// Convenience constructor mirroring Go `chain.NewChain`.
pub fn new_chain(
    store: VersionedStore,
    location: impl Into<String>,
    bind_spork_metadata: bool,
    genesis: Option<Arc<dyn Genesis>>,
) -> Arc<Chain> {
    Chain::new(store, location, bind_spork_metadata, genesis)
}

/// Convenience constructor with explicit [`ProtocolParams`].
pub fn new_chain_with_params(
    store: VersionedStore,
    location: impl Into<String>,
    bind_spork_metadata: bool,
    genesis: Option<Arc<dyn Genesis>>,
    params: Arc<ProtocolParams>,
) -> Arc<Chain> {
    Chain::with_params(store, location, bind_spork_metadata, genesis, params)
}

impl Genesis for Chain {
    fn chain_identifier(&self) -> u64 {
        self.genesis.as_ref().map_or(0, |g| g.chain_identifier())
    }

    fn is_genesis_momentum(&self, hash: Hash) -> bool {
        self.genesis
            .as_ref()
            .is_some_and(|g| g.is_genesis_momentum(hash))
    }

    fn get_genesis_momentum(&self) -> Momentum {
        self.genesis
            .as_ref()
            .map_or_else(Momentum::default, |g| g.get_genesis_momentum())
    }

    fn get_genesis_transaction(&self) -> MomentumTransaction {
        self.genesis.as_ref().map_or_else(
            || MomentumTransaction::new(Momentum::default(), Patch::new()),
            |g| g.get_genesis_transaction(),
        )
    }

    fn get_spork_address(&self) -> Option<Address> {
        self.genesis.as_ref().and_then(|g| g.get_spork_address())
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

    use zenon_abi::definition::{Spork, SPORK_INFO_PREFIX};
    use zenon_common::bytes::join_bytes;
    use zenon_common::params::PlasmaProfile;
    use zenon_common::types::SPORK_CONTRACT;
    use zenon_nom::MomentumContent;
    use zenon_store::{
        FlushPolicy, HeightLog, HeightLogConfig, MemEngine, MomentumCommitInput, StateBackend,
        StateSnapshot, StoreError, WriteBatch,
    };

    use crate::account::STORAGE_KEY_PREFIX;
    use crate::momentum::ACCOUNT_STORE_PREFIX;

    use super::*;

    static CHAIN_TMP_SEQ: AtomicU64 = AtomicU64::new(0);

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(tag: &str) -> Self {
            let n = CHAIN_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
            let p = std::env::temp_dir().join(format!(
                "zenon_chain_tests_{tag}_{}_{}",
                std::process::id(),
                n
            ));
            let _ = std::fs::remove_dir_all(&p);
            std::fs::create_dir_all(&p).unwrap();
            Self(p)
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn test_store_cfg() -> StoreConfig {
        StoreConfig {
            hot_cache_bytes: 64 * 1024,
            redb_cache_bytes: 1024 * 1024,
            flush_policy: FlushPolicy {
                max_count: 1,
                ..FlushPolicy::default()
            },
            ..StoreConfig::default()
        }
    }

    fn open_mem_store(dir: &Path) -> VersionedStore {
        VersionedStore::open_mem(dir, test_store_cfg()).unwrap()
    }

    #[derive(Clone)]
    struct TestGenesis {
        momentum: Momentum,
        spork_address: Option<Address>,
    }

    impl TestGenesis {
        fn new(spork_address: Option<Address>, hash_byte: u8) -> Arc<Self> {
            let mut h = [0u8; 32];
            h[0] = hash_byte;
            let momentum = Momentum {
                version: 1,
                chain_identifier: 1,
                height: 1,
                timestamp_unix: 1_700_000_000,
                hash: Hash(h),
                content: MomentumContent::default(),
                ..Default::default()
            };
            Arc::new(Self {
                momentum,
                spork_address,
            })
        }
    }

    impl Genesis for TestGenesis {
        fn chain_identifier(&self) -> u64 {
            self.momentum.chain_identifier
        }
        fn is_genesis_momentum(&self, hash: Hash) -> bool {
            hash == self.momentum.hash
        }
        fn get_genesis_momentum(&self) -> Momentum {
            self.momentum.clone()
        }
        fn get_genesis_transaction(&self) -> MomentumTransaction {
            MomentumTransaction::new(self.momentum.clone(), Patch::new())
        }
        fn get_spork_address(&self) -> Option<Address> {
            self.spork_address
        }
    }

    struct FailingCommitBackend {
        inner: MemEngine,
        fail_after: AtomicUsize,
        commits: AtomicUsize,
        fail_msg: String,
    }

    impl FailingCommitBackend {
        fn new(fail_after_ok: usize, msg: &str) -> Arc<Self> {
            Arc::new(Self {
                inner: MemEngine::new(),
                fail_after: AtomicUsize::new(fail_after_ok),
                commits: AtomicUsize::new(0),
                fail_msg: msg.to_string(),
            })
        }
    }

    impl StateBackend for FailingCommitBackend {
        fn snapshot(&self) -> Result<Arc<dyn StateSnapshot>, StoreError> {
            self.inner.snapshot()
        }
        fn commit_batch(&self, batch: WriteBatch) -> Result<u64, StoreError> {
            let n = self.commits.fetch_add(1, Ordering::SeqCst);
            if n >= self.fail_after.load(Ordering::SeqCst) {
                return Err(StoreError::Io(std::io::Error::other(self.fail_msg.clone())));
            }
            self.inner.commit_batch(batch)
        }
    }

    // Port of chain_stop_test.go::TestChainStopStopsEveryManagerAfterCacheError
    #[test]
    fn chain_stop_stops_every_manager_after_cache_error() {
        let dir = TempDir::new("stop_after_cache");
        let store = open_mem_store(dir.path());
        let chain = new_chain(store, "mem", false, None);
        // Pre-stop cache to simulate cache already stopped/errored before Chain::stop().
        chain.chain_cache().stop();
        assert!(chain.chain_cache().is_stopped());

        chain.stop().unwrap();
        // Both ChainCache AND underlying VersionedStore must be stopped/closed!
        assert!(chain.chain_cache().is_stopped());
        assert!(chain.get_frontier_momentum_store().is_none());
        assert!(chain.get_frontier_cache_store().is_none());
    }

    // Port of chain_stop_test.go::TestChainStopReportsEveryManagerError
    #[test]
    fn chain_stop_reports_every_manager_error() {
        let dir = TempDir::new("stop_reports_err");
        // Latch a fatal commit error on height 1 so `VersionedStore::stop()` surfaces it
        // while still shutting down ChainCache and closing handles cleanly.
        let backend = FailingCommitBackend::new(0, "chain close failed");
        let hlog = Arc::new(HeightLog::open_with(dir.path(), HeightLogConfig::default()).unwrap());
        let store = VersionedStore::from_parts_in_dir(
            backend as Arc<dyn StateBackend>,
            hlog,
            None,
            test_store_cfg(),
        )
        .unwrap();
        let chain = new_chain(store, "mem", false, Some(TestGenesis::new(None, 0x01)));
        let _ = chain.init();

        let err = chain.stop().unwrap_err();
        assert!(err.to_string().contains("chain close failed"), "got {err}");
        assert!(chain.chain_cache().is_stopped());
        assert!(chain.get_frontier_momentum_store().is_none());
    }

    /// Every momentum is stored by then, so nothing is uncertain.
    #[test]
    fn a_database_that_can_not_be_closed_does_not_halt_the_chain() {
        struct FailingClose(MemEngine);

        impl StateBackend for FailingClose {
            fn snapshot(&self) -> Result<Arc<dyn StateSnapshot>, StoreError> {
                self.0.snapshot()
            }
            fn commit_batch(&self, batch: WriteBatch) -> Result<u64, StoreError> {
                self.0.commit_batch(batch)
            }
            fn close(&self) -> Result<(), StoreError> {
                Err(StoreError::Io(std::io::Error::other("no close")))
            }
        }

        let dir = TempDir::new("stop_close_fails");
        let store = VersionedStore::from_parts_in_dir(
            Arc::new(FailingClose(MemEngine::new())),
            Arc::new(HeightLog::open(dir.path()).unwrap()),
            None,
            test_store_cfg(),
        )
        .unwrap();
        let chain = new_chain(store, "mem", false, Some(TestGenesis::new(None, 0x01)));
        chain.init().unwrap();

        let err = chain.stop().unwrap_err();
        assert!(err.to_string().contains("no close"), "got {err}");
        assert!(!err.is_canonical_state_uncertain());
        chain.check_not_halted().unwrap();
    }

    #[test]
    fn spork_address_binding_persists_and_rejects_mismatch() {
        let dir = TempDir::new("spork_bind");
        let db_path = dir.path().join("nom");

        let spork_a = Address([
            0x00, 0xaa, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1,
        ]);
        let spork_b = Address([
            0x00, 0xbb, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 2,
        ]);

        // First start binds genesis-spork-address = spork_a.
        {
            let chain = Chain::open_redb(
                &db_path,
                test_store_cfg(),
                Some(TestGenesis::new(Some(spork_a), 0x11)),
            )
            .unwrap();
            chain.init().unwrap();
            chain.start().unwrap();
            chain.stop().unwrap();
        }

        // Re-opening with the same spork_a succeeds and metadata persisted durably.
        {
            let store = VersionedStore::open_redb(&db_path, test_store_cfg()).unwrap();
            assert_eq!(
                store.get_metadata(SPORK_ADDRESS_METADATA_KEY).unwrap(),
                Some(spork_a.bytes().to_vec())
            );
            let chain = new_chain(
                store,
                db_path.display().to_string(),
                true,
                Some(TestGenesis::new(Some(spork_a), 0x11)),
            );
            chain.init().unwrap();
            chain.stop().unwrap();
        }

        // Re-opening with a different spork_b fails with SporkAddressMismatch.
        {
            let chain = Chain::open_redb(
                &db_path,
                test_store_cfg(),
                Some(TestGenesis::new(Some(spork_b), 0x11)),
            )
            .unwrap();
            let err = chain.init().unwrap_err();
            assert!(err.is_spork_address_mismatch(), "got {err}");
            chain.stop().unwrap();
        }

        // Missing configured spork address fails.
        {
            let chain = Chain::open_redb(
                &db_path,
                test_store_cfg(),
                Some(TestGenesis::new(None, 0x11)),
            )
            .unwrap();
            let err = chain.init().unwrap_err();
            assert!(err.to_string().contains("no spork address"), "got {err}");
            chain.stop().unwrap();
        }

        // Different genesis hash fails before spork check.
        {
            let chain = Chain::open_redb(
                &db_path,
                test_store_cfg(),
                Some(TestGenesis::new(Some(spork_a), 0x22)),
            )
            .unwrap();
            let err = chain.init().unwrap_err();
            assert_eq!(
                err.to_string(),
                format!(
                    "node: supplied genesis config does not match persisted height-1 genesis: \
                     supplied=22{0} persisted=11{0}",
                    "00".repeat(31)
                )
            );
            chain.stop().unwrap();
        }

        // Corrupt spork-address metadata fails cleanly.
        {
            let mut store = VersionedStore::open_redb(&db_path, test_store_cfg()).unwrap();
            store
                .put_metadata(SPORK_ADDRESS_METADATA_KEY, &[1, 2, 3])
                .unwrap();
            let chain = new_chain(
                store,
                db_path.display().to_string(),
                true,
                Some(TestGenesis::new(Some(spork_a), 0x11)),
            );
            let err = chain.init().unwrap_err();
            assert_eq!(
                err.to_string(),
                "genesis: spork address mismatch: \
                 stored=010203 want=00aa000000000000000000000000000000000001"
            );
            chain.stop().unwrap();
        }
    }

    #[test]
    fn init_rejects_unimplemented_active_spork() {
        let dir = TempDir::new("unimpl_init");
        let mut store = open_mem_store(dir.path());
        let genesis = TestGenesis::new(None, 0x01);

        // Pre-populate genesis (height 1) + height 2 with an unimplemented active spork.
        let gm = genesis.get_genesis_momentum();
        store
            .stage_momentum(MomentumCommitInput::nom_only(
                gm.identifier(),
                gm.serialize().unwrap(),
                Patch::new(),
            ))
            .unwrap();
        store.drain().unwrap();

        let unknown_id = Hash([0xfe; 32]);
        let spork = Spork {
            id: unknown_id,
            name: "future-spork".into(),
            description: "not implemented".into(),
            activated: true,
            enforcement_height: 2,
        };
        let spork_key = join_bytes(&[
            ACCOUNT_STORE_PREFIX,
            SPORK_CONTRACT.bytes(),
            STORAGE_KEY_PREFIX,
            &[SPORK_INFO_PREFIX],
            unknown_id.bytes(),
        ]);
        let mut patch = Patch::new();
        patch.put(&spork_key, &spork.data());

        let m2 = Momentum {
            version: 1,
            chain_identifier: 1,
            height: 2,
            timestamp_unix: 1_700_000_010,
            hash: Hash([0x02; 32]),
            previous_hash: gm.hash,
            ..Default::default()
        };
        store
            .stage_momentum(MomentumCommitInput::nom_only(
                m2.identifier(),
                m2.serialize().unwrap(),
                patch,
            ))
            .unwrap();
        store.drain().unwrap();

        let chain = new_chain(store, "mem", false, Some(genesis));
        let err = chain.init().unwrap_err();
        assert!(
            matches!(err, ChainError::UnimplementedSporks { height: 2, ref spork_ids, .. } if spork_ids == &[unknown_id]),
            "got {err:?}"
        );
        assert_eq!(
            err.to_string(),
            format!(
                "node: init MomentumPool: chain: unknown active spork enforced at momentum height: \
                 height=2 spork={unknown_id}"
            )
        );
        assert!(err.is_fatal_state());
        chain.stop().unwrap();
    }

    // Port of chain/tests/spork_address_binding_test.go::TestChainInitFailsWhenSporkAddressBindingIsNotPersisted
    #[test]
    fn init_fails_when_spork_address_binding_is_not_persisted() {
        let dir = TempDir::new("meta_fail");
        let spork_a = Address([
            0x00, 0xaa, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1,
        ]);
        // Commit 0 is the metadata write.
        let backend = FailingCommitBackend::new(0, "injected metadata write failure");
        let hlog = Arc::new(HeightLog::open_with(dir.path(), HeightLogConfig::default()).unwrap());
        let store = VersionedStore::from_parts_in_dir(
            backend as Arc<dyn StateBackend>,
            hlog,
            None,
            test_store_cfg(),
        )
        .unwrap();
        let chain = new_chain(
            store,
            "mem",
            true,
            Some(TestGenesis::new(Some(spork_a), 0x11)),
        );

        let err = chain.init().unwrap_err();
        assert!(
            err.to_string().contains("injected metadata write failure"),
            "got {err}"
        );
        let _ = chain.stop();
    }

    /// go-zenon-v1 `TestInitGenesisBindsSporkAddressBeforeHeightOneCommit`, for a crash before
    /// each of the three commits of a new network: a database never holds height 1 without the
    /// plasma profile and the spork address, and the next start picks up where it stopped.
    #[test]
    fn network_metadata_is_stored_before_height_one() {
        let spork = Address([0x0a; 20]);
        let genesis = |spork| {
            let mut genesis = Arc::unwrap_or_clone(TestGenesis::new(Some(spork), 0x11));
            genesis.momentum.chain_identifier = 777;
            Arc::new(genesis)
        };
        for commits in 0..=2 {
            let dir = TempDir::new("meta_before_h1");
            let backend = FailingCommitBackend::new(commits, "power loss");
            let open = |spork| {
                let hlog = HeightLog::open_with(dir.path(), HeightLogConfig::default()).unwrap();
                let store = VersionedStore::from_parts_in_dir(
                    Arc::clone(&backend) as Arc<dyn StateBackend>,
                    Arc::new(hlog),
                    None,
                    test_store_cfg(),
                )
                .unwrap();
                let params = ProtocolParams::default()
                    .with_spork_address(Some(spork))
                    .with_plasma_profile(PlasmaProfile::Flat);
                Chain::with_params(store, "mem", true, Some(genesis(spork)), Arc::new(params))
            };
            let stored = |chain: &Chain| {
                (
                    chain
                        .get_frontier_momentum_store()
                        .unwrap()
                        .identifier()
                        .unwrap()
                        .height,
                    chain
                        .momentum_pool
                        .get_metadata(PLASMA_PROFILE_METADATA_KEY)
                        .unwrap(),
                    chain
                        .momentum_pool
                        .get_metadata(SPORK_ADDRESS_METADATA_KEY)
                        .unwrap(),
                )
            };
            let profile = Some(b"flat".to_vec());
            let address = Some(spork.bytes().to_vec());

            let chain = open(spork);
            let err = chain.init().unwrap_err().to_string();
            assert!(err.contains("power loss"), "{commits}: {err}");
            let step = [
                "node: persist plasma profile: ",
                "node: bind genesis spork address: ",
                "node: commit genesis height 1: ",
            ][commits];
            assert!(err.starts_with(step), "{commits}: {err}");
            let _ = chain.stop();
            drop(chain);

            backend.fail_after.store(usize::MAX, Ordering::SeqCst);
            let chain = open(spork);
            assert_eq!(
                stored(&chain),
                (
                    0,
                    profile.clone().filter(|_| commits > 0),
                    address.clone().filter(|_| commits > 1)
                ),
                "{commits}"
            );
            chain.stop().unwrap();
            drop(chain);

            if commits == 2 {
                // The recorded address already protects the empty database.
                let chain = open(Address([0x0b; 20]));
                let err = chain.init().unwrap_err();
                assert!(err.is_spork_address_mismatch(), "{err}");
                assert_eq!(
                    err.to_string(),
                    format!(
                        "node: bind genesis spork address: genesis: spork address mismatch: \
                         stored={} want={}",
                        "0a".repeat(20),
                        "0b".repeat(20)
                    )
                );
                chain.stop().unwrap();
            }

            let chain = open(spork);
            chain.init().unwrap();
            assert_eq!(stored(&chain), (1, profile, address), "{commits}");
            chain.stop().unwrap();
        }
    }

    /// Alphanet has no choice of profile, so go-zenon-v1 records none.
    #[test]
    fn alphanet_database_has_no_plasma_profile() {
        let dir = TempDir::new("alphanet_profile");
        let chain = new_chain(
            open_mem_store(dir.path()),
            "mem",
            true,
            Some(TestGenesis::new(Some(Address([0x0a; 20])), 0x11)),
        );
        chain.init().unwrap();
        assert_eq!(
            chain
                .momentum_pool
                .get_metadata(PLASMA_PROFILE_METADATA_KEY)
                .unwrap(),
            None
        );
        chain.stop().unwrap();
    }

    // Port of chain/tests/spork_address_binding_test.go::TestChainInitBindsExistingDatabaseOnFirstStart
    #[test]
    fn init_binds_existing_database_on_first_start() {
        let dir = TempDir::new("bind_existing");
        let db_path = dir.path().join("nom");
        let spork_a = Address([
            0x00, 0xaa, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1,
        ]);
        let spork_b = Address([
            0x00, 0xbb, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 2,
        ]);

        // Pre-populate a persistent DB with genesis momentum ONLY (no spork-address metadata,
        // simulating an existing database created by an older binary before binding existed).
        {
            let mut store = VersionedStore::open_redb(&db_path, test_store_cfg()).unwrap();
            let gm = TestGenesis::new(Some(spork_a), 0x11).get_genesis_momentum();
            store
                .stage_momentum(MomentumCommitInput::nom_only(
                    gm.identifier(),
                    gm.serialize().unwrap(),
                    Patch::new(),
                ))
                .unwrap();
            store.drain().unwrap();
            assert!(store
                .get_metadata(SPORK_ADDRESS_METADATA_KEY)
                .unwrap()
                .is_none());
            store.stop().unwrap();
        }

        // First start on the new binary binds to spork_b.
        {
            let chain = Chain::open_redb(
                &db_path,
                test_store_cfg(),
                Some(TestGenesis::new(Some(spork_b), 0x11)),
            )
            .unwrap();
            chain.init().unwrap();
            chain.stop().unwrap();
        }

        // Subsequent start with spork_a fails with SporkAddressMismatch.
        {
            let chain = Chain::open_redb(
                &db_path,
                test_store_cfg(),
                Some(TestGenesis::new(Some(spork_a), 0x11)),
            )
            .unwrap();
            let err = chain.init().unwrap_err();
            assert!(err.is_spork_address_mismatch(), "got {err}");
            chain.stop().unwrap();
        }
    }

    #[test]
    fn chain_end_to_end_insert_cache_capture_and_rollback() {
        let dir = TempDir::new("e2e_redb");
        let db_path = dir.path().join("nom");
        let spork_addr = Address([
            0x00, 0xaa, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1,
        ]);
        let genesis = TestGenesis::new(Some(spork_addr), 0x01);
        let chain = Chain::open_redb(&db_path, test_store_cfg(), Some(genesis.clone())).unwrap();
        chain.init().unwrap();
        chain.start().unwrap();

        let g_id = genesis.get_genesis_momentum().identifier();
        assert_eq!(
            chain
                .get_frontier_momentum_store()
                .unwrap()
                .identifier()
                .unwrap(),
            g_id
        );
        assert_eq!(chain.get_frontier_cache_store().unwrap().identifier(), g_id);
        assert_eq!(chain.timestamp_index().len(), 1);

        // Insert momentums 2 and 3 under chain.acquire_insert (coalesced cache + indexes!).
        let mut prev_hash = g_id.hash;
        let mut ids = vec![g_id];
        for h in 2..=3u64 {
            let guard = chain.acquire_insert("add-momentum");
            let m = Momentum {
                version: 1,
                chain_identifier: 1,
                height: h,
                timestamp_unix: 1_700_000_000 + h * 10,
                hash: Hash([h as u8; 32]),
                previous_hash: prev_hash,
                ..Default::default()
            };
            let id = m.identifier();
            prev_hash = m.hash;
            ids.push(id);
            let mut patch = Patch::new();
            patch.put(format!("k{h}").as_bytes(), format!("v{h}").as_bytes());
            chain
                .add_momentum_transaction(
                    &guard,
                    MomentumTransaction::new(m.clone(), patch.clone()),
                )
                .unwrap();
            chain
                .update_cache(&guard, &DetailedMomentum::new(m, Vec::new()), Some(&patch))
                .unwrap();
            guard.unlock();
        }

        assert_eq!(
            chain
                .get_frontier_momentum_store()
                .unwrap()
                .identifier()
                .unwrap(),
            ids[2]
        );
        assert_eq!(
            chain.get_frontier_cache_store().unwrap().identifier(),
            ids[2]
        );
        assert_eq!(chain.timestamp_index().len(), 3);

        // Capture branch above genesis, rollback both ledger and cache, then re-insert branch.
        {
            let guard = chain.acquire_insert("rollback-and-reapply");
            let branch = chain.capture_branch_above(&guard, ids[0]).unwrap();
            assert_eq!(branch.len(), 2);
            chain.rollback_to(&guard, ids[0]).unwrap();
            chain.rollback_cache_to(&guard, ids[0]).unwrap();
            assert_eq!(
                chain
                    .get_frontier_momentum_store()
                    .unwrap()
                    .identifier()
                    .unwrap(),
                ids[0]
            );
            assert_eq!(
                chain.get_frontier_cache_store().unwrap().identifier(),
                ids[0]
            );
            assert_eq!(chain.timestamp_index().len(), 1);

            for rm in branch {
                let patch_for_cache = rm.changes.clone();
                chain
                    .add_momentum_transaction(
                        &guard,
                        MomentumTransaction::new(rm.detailed.momentum.clone(), rm.changes),
                    )
                    .unwrap();
                chain
                    .update_cache(&guard, &rm.detailed, Some(&patch_for_cache))
                    .unwrap();
            }
        }

        assert_eq!(
            chain
                .get_frontier_momentum_store()
                .unwrap()
                .identifier()
                .unwrap(),
            ids[2]
        );
        assert_eq!(
            chain.get_frontier_cache_store().unwrap().identifier(),
            ids[2]
        );
        assert_eq!(chain.timestamp_index().len(), 3);
        chain.stop().unwrap();
    }

    #[test]
    fn new_chain_populates_params_spork_address_from_genesis() {
        let dir = TempDir::new("params_spork");
        let spork_a = Address([
            0x00, 0xaa, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1,
        ]);
        let store = open_mem_store(dir.path());
        let chain = new_chain(
            store,
            "mem",
            false,
            Some(TestGenesis::new(Some(spork_a), 0x11)),
        );
        assert_eq!(chain.params().spork_address, Some(spork_a));
        chain.init().unwrap();
        chain.stop().unwrap();
    }

    #[test]
    fn init_fails_closed_when_protocol_params_spork_address_differs_from_genesis() {
        let spork_a = Address([
            0x00, 0xaa, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1,
        ]);
        let spork_b = Address([
            0x00, 0xbb, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 2,
        ]);

        for (params_spork, genesis_spork) in [
            (Some(spork_a), Some(spork_b)),
            (None, Some(spork_a)),
            (Some(spork_a), None),
        ] {
            let dir = TempDir::new("spork_mismatch");
            let store = open_mem_store(dir.path());
            let params = Arc::new(ProtocolParams::default().with_spork_address(params_spork));
            let chain = new_chain_with_params(
                store,
                "mem",
                false,
                Some(TestGenesis::new(genesis_spork, 0x11)),
                params,
            );
            let err = chain.init().unwrap_err();
            assert!(
                err.is_spork_address_mismatch(),
                "expected SporkAddressMismatch for ({params_spork:?}, {genesis_spork:?}), got {err}"
            );
            chain.stop().unwrap();
        }

        // Matching params + genesis spork_address succeeds.
        let dir = TempDir::new("spork_match");
        let store = open_mem_store(dir.path());
        let params = Arc::new(ProtocolParams::default().with_spork_address(Some(spork_a)));
        let chain = new_chain_with_params(
            store,
            "mem",
            false,
            Some(TestGenesis::new(Some(spork_a), 0x11)),
            params,
        );
        chain.init().unwrap();
        chain.stop().unwrap();
    }
}
