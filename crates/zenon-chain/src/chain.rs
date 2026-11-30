//! Dual-ledger chain orchestrator (`chain/chain.go`).
//!
//! Coordinates the persistent [`MomentumPoolImpl`], in-memory [`AccountPoolImpl`],
//! [`MomentumEventHub`], and derived [`ChainCacheImpl`] under a single chain-wide
//! insert lock ([`InsertGuard`]).
//!
//! Lock hierarchy (`OWNERSHIP.tsv` line 9):
//! `chain.insert` (`acquire_insert`) is the outermost lock across all ledger mutations.
//! `ChainImpl::init()` runs startup binding (`genesis-spork-address` via [`MetadataStore`]
//! with `PersistMode::SyncAll`), registers `account_pool`, primes Dynamic Plasma, runs
//! `chain_cache.init()` (PR #344 single post-backfill `compact()`), primes acknowledgement
//! recency, and verifies all active sporks are implemented — with ZERO global mutables.

use std::fmt::Write as _;
use std::sync::Arc;

use parking_lot::Mutex;
use zenon_common::db::{LdbManager, Manager, MemDbManager, MetadataStore, Patch};
use zenon_common::logs::targets;
use zenon_common::params::ProtocolParams;
use zenon_common::types::{Address, Hash, HashHeight};
use zenon_nom::{
    AccountBlock, AccountBlockTransaction, DetailedMomentum, Momentum, MomentumTransaction,
};

use crate::account_pool::{
    new_account_pool_with_params, AccountPoolImpl, Stable, UncommittedSnapshot,
};
use crate::acknowledgement_recency::CacheStoreAt;
use crate::cache::storage::CacheManager;
use crate::chain_cache::{new_chain_cache, ChainCacheImpl};
use crate::error::ChainError;
use crate::interface::{
    AccountPool, Chain, ChainCache, InsertGuard, MomentumEventListener, MomentumEventManager,
    MomentumPool,
};
use crate::momentum_events::MomentumEventHub;
use crate::momentum_pool::{
    got_all_active_sporks_implemented, new_momentum_pool_with_params, MomentumPoolImpl,
    RemovedMomentum,
};
use crate::store::{Account as AccountStoreTrait, Cache, Genesis, Momentum as MomentumStoreTrait};

/// [`MetadataStore`] key under which the persistent chain database records the genesis spork
/// address it was first started with (`chain.sporkAddressMetadataKey`).
pub const SPORK_ADDRESS_METADATA_KEY: &[u8] = b"genesis-spork-address";

/// Pairs a chain [`Manager`] with its optional node-local [`MetadataStore`] capability.
///
/// Mirrors Go's `metadata, ok := c.chainManager.(db.MetadataStore)` check without requiring
/// `Any` downcasting on [`Manager`]:
/// - [`ChainDb::from_ldb`] (and `From<Arc<LdbManager>>`) attaches the persistent [`MetadataStore`].
/// - [`ChainDb::from_mem`] / [`ChainDb::from_manager`] leave `metadata` as `None`.
#[derive(Clone)]
pub struct ChainDb {
    pub manager: Arc<dyn Manager>,
    pub metadata: Option<Arc<dyn MetadataStore>>,
}

impl ChainDb {
    /// Creates a [`ChainDb`] with an explicit optional [`MetadataStore`].
    pub fn new(manager: Arc<dyn Manager>, metadata: Option<Arc<dyn MetadataStore>>) -> Self {
        Self { manager, metadata }
    }

    /// Creates a [`ChainDb`] backed by a persistent [`LdbManager`] (with [`MetadataStore`] enabled).
    pub fn from_ldb(manager: Arc<LdbManager>) -> Self {
        let metadata: Arc<dyn MetadataStore> = Arc::clone(&manager) as Arc<dyn MetadataStore>;
        let mgr: Arc<dyn Manager> = manager;
        Self {
            manager: mgr,
            metadata: Some(metadata),
        }
    }

    /// Creates a [`ChainDb`] backed by an in-memory [`MemDbManager`] (no metadata binding).
    pub fn from_mem(manager: Arc<MemDbManager>) -> Self {
        Self {
            manager,
            metadata: None,
        }
    }

    /// Creates a [`ChainDb`] from any generic [`Manager`] without metadata binding.
    pub fn from_manager(manager: Arc<dyn Manager>) -> Self {
        Self {
            manager,
            metadata: None,
        }
    }
}

impl From<Arc<LdbManager>> for ChainDb {
    fn from(manager: Arc<LdbManager>) -> Self {
        Self::from_ldb(manager)
    }
}

impl From<Arc<MemDbManager>> for ChainDb {
    fn from(manager: Arc<MemDbManager>) -> Self {
        Self::from_mem(manager)
    }
}

impl From<Arc<dyn Manager>> for ChainDb {
    fn from(manager: Arc<dyn Manager>) -> Self {
        Self::from_manager(manager)
    }
}

/// Concrete [`Chain`] implementation (`chain.chain`).
pub struct ChainImpl {
    genesis: Option<Arc<dyn Genesis>>,
    account_pool: Arc<AccountPoolImpl>,
    momentum_pool: Arc<MomentumPoolImpl>,
    momentum_events: Arc<MomentumEventHub>,
    chain_cache: Arc<ChainCacheImpl>,
    chain_manager: Arc<dyn Manager>,
    metadata: Option<Arc<dyn MetadataStore>>,
    cache_manager: Arc<dyn CacheManager>,
    params: Arc<ProtocolParams>,
    insert: Mutex<()>,
}

impl ChainImpl {
    /// Assembles the chain module with default Alphanet [`ProtocolParams`] (`chain.NewChain`).
    ///
    /// Call [`Chain::init`] then [`Chain::start`] before use.
    pub fn new(
        chain_db: impl Into<ChainDb>,
        cache_manager: Arc<dyn CacheManager>,
        genesis: Option<Arc<dyn Genesis>>,
    ) -> Arc<Self> {
        let spork_address = genesis.as_ref().and_then(|g| g.get_spork_address());
        let params = Arc::new(ProtocolParams::default().with_spork_address(spork_address));
        Self::with_params(chain_db, cache_manager, genesis, params)
    }

    /// Assembles the chain module with explicit [`ProtocolParams`].
    pub fn with_params(
        chain_db: impl Into<ChainDb>,
        cache_manager: Arc<dyn CacheManager>,
        genesis: Option<Arc<dyn Genesis>>,
        params: Arc<ProtocolParams>,
    ) -> Arc<Self> {
        let ChainDb { manager, metadata } = chain_db.into();
        let momentum_pool = new_momentum_pool_with_params(
            Arc::clone(&manager),
            genesis.clone(),
            Arc::clone(&params),
        );
        let momentum_events = momentum_pool.event_hub();
        let chain_cache = new_chain_cache(Arc::clone(&cache_manager));
        let account_pool = new_account_pool_with_params(
            Arc::clone(&momentum_pool) as Arc<dyn Stable>,
            Arc::clone(&params),
        );
        let cache_for_pool = Arc::clone(&chain_cache);
        let cache_at: CacheStoreAt = Arc::new(move |id| cache_for_pool.get_cache_store(id));
        account_pool.set_cache_at(Some(cache_at));

        Arc::new(Self {
            genesis,
            account_pool,
            momentum_pool,
            momentum_events,
            chain_cache,
            chain_manager: manager,
            metadata,
            cache_manager,
            params,
            insert: Mutex::new(()),
        })
    }

    /// Returns the underlying [`AccountPoolImpl`].
    pub fn account_pool(&self) -> Arc<AccountPoolImpl> {
        Arc::clone(&self.account_pool)
    }

    /// Returns the underlying [`MomentumPoolImpl`].
    pub fn momentum_pool(&self) -> Arc<MomentumPoolImpl> {
        Arc::clone(&self.momentum_pool)
    }

    /// Returns the underlying [`ChainCacheImpl`].
    pub fn chain_cache(&self) -> Arc<ChainCacheImpl> {
        Arc::clone(&self.chain_cache)
    }

    /// Returns the [`ProtocolParams`] bound to this chain instance.
    pub fn params(&self) -> &Arc<ProtocolParams> {
        &self.params
    }

    /// Returns a deep copy of the stored state patch for committed momentum `identifier`.
    pub fn get_momentum_patch(&self, identifier: HashHeight) -> Option<Patch> {
        self.momentum_pool.get_momentum_patch(identifier)
    }

    fn check_genesis_compatibility(&self) -> Result<(), ChainError> {
        let genesis = self
            .genesis
            .as_ref()
            .ok_or_else(|| ChainError::Other("genesis store is not configured".into()))?;
        let frontier_store = self
            .get_frontier_momentum_store()
            .ok_or_else(|| ChainError::Other("frontier momentum store is nil".into()))?;
        if frontier_store.identifier().is_zero() {
            let insert = self.acquire_insert("add genesis momentum");
            tracing::info!(
                target: targets::CHAIN,
                "did not find any blocks. Inserting genesis block"
            );
            self.momentum_pool
                .add_momentum_transaction(&insert, genesis.get_genesis_transaction())?;
            insert.unlock();
        } else {
            let genesis_momentum = frontier_store.get_momentum_by_height(1)?;
            let expected_hash = genesis.get_genesis_momentum().hash;
            if genesis_momentum.as_ref().map(|m| m.hash) != Some(expected_hash) {
                return Err(ChainError::Other(
                    "The genesis state is incorrect. You can fix the problem by removing the database manually."
                        .into(),
                ));
            }
            tracing::info!(
                target: targets::CHAIN,
                "found momentums in DB. genesis-hash matches"
            );
        }
        Ok(())
    }

    fn check_spork_address_binding(&self) -> Result<(), ChainError> {
        let Some(ref metadata) = self.metadata else {
            return Ok(());
        };
        let configured = self
            .genesis
            .as_ref()
            .and_then(|g| g.get_spork_address())
            .ok_or_else(|| ChainError::Other("the genesis config has no spork address".into()))?;

        let stored = metadata.get_metadata(SPORK_ADDRESS_METADATA_KEY)?;
        let Some(stored) = stored else {
            tracing::info!(
                target: targets::CHAIN,
                spork_address = %configured,
                "binding chain database to genesis spork address"
            );
            metadata.put_metadata(SPORK_ADDRESS_METADATA_KEY, configured.bytes())?;
            return Ok(());
        };

        let bound = Address::from_bytes(&stored).map_err(|err| {
            ChainError::Other(format!(
                "corrupt spork-address record in chain database: {err}"
            ))
        })?;
        if bound != configured {
            tracing::error!(
                target: targets::CHAIN,
                configured = %configured,
                database = %bound,
                "genesis spork address does not match the chain database"
            );
            return Err(ChainError::SporkAddressMismatch(format!(
                "database was initialized with {bound} but the genesis config has {configured}. \
                 Restore SporkAddress {bound} in the genesis config, or remove the database manually to start a new chain"
            )));
        }
        Ok(())
    }
}

/// Convenience constructor mirroring Go `chain.NewChain`.
pub fn new_chain(
    chain_db: impl Into<ChainDb>,
    cache_manager: Arc<dyn CacheManager>,
    genesis: Option<Arc<dyn Genesis>>,
) -> Arc<ChainImpl> {
    ChainImpl::new(chain_db, cache_manager, genesis)
}

/// Convenience constructor with explicit [`ProtocolParams`].
pub fn new_chain_with_params(
    chain_db: impl Into<ChainDb>,
    cache_manager: Arc<dyn CacheManager>,
    genesis: Option<Arc<dyn Genesis>>,
    params: Arc<ProtocolParams>,
) -> Arc<ChainImpl> {
    ChainImpl::with_params(chain_db, cache_manager, genesis, params)
}

impl Genesis for ChainImpl {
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

impl AccountPool for ChainImpl {
    fn add_account_block_transaction(
        &self,
        insert_guard: &InsertGuard<'_>,
        transaction: AccountBlockTransaction,
    ) -> Result<(), ChainError> {
        self.account_pool
            .add_account_block_transaction(insert_guard, transaction)
    }

    fn force_add_account_block_transaction(
        &self,
        insert_guard: &InsertGuard<'_>,
        transaction: AccountBlockTransaction,
    ) -> Result<(), ChainError> {
        self.account_pool
            .force_add_account_block_transaction(insert_guard, transaction)
    }

    fn get_patch(&self, address: Address, identifier: HashHeight) -> Option<Patch> {
        self.account_pool.get_patch(address, identifier)
    }

    fn get_account_store(
        &self,
        address: Address,
        identifier: HashHeight,
    ) -> Option<Arc<dyn AccountStoreTrait>> {
        self.account_pool.get_account_store(address, identifier)
    }

    fn get_frontier_account_store(&self, address: Address) -> Arc<dyn AccountStoreTrait> {
        self.account_pool.get_frontier_account_store(address)
    }

    fn get_new_momentum_content(&self) -> Vec<AccountBlock> {
        self.account_pool.get_new_momentum_content()
    }

    fn get_all_uncommitted_account_blocks(&self) -> Vec<AccountBlock> {
        self.account_pool.get_all_uncommitted_account_blocks()
    }

    fn get_uncommitted_account_blocks_by_address(&self, address: Address) -> Vec<AccountBlock> {
        self.account_pool
            .get_uncommitted_account_blocks_by_address(address)
    }

    fn snapshot_uncommitted(
        &self,
        insert_guard: &InsertGuard<'_>,
        addresses: &[Address],
    ) -> UncommittedSnapshot {
        self.account_pool
            .snapshot_uncommitted(insert_guard, addresses)
    }

    fn restore_uncommitted(
        &self,
        insert_guard: &InsertGuard<'_>,
        snapshot: Option<UncommittedSnapshot>,
    ) -> Result<(), ChainError> {
        self.account_pool
            .restore_uncommitted(insert_guard, snapshot)
    }
}

impl MomentumPool for ChainImpl {
    fn capture_branch_above(
        &self,
        insert_guard: &InsertGuard<'_>,
        identifier: HashHeight,
    ) -> Result<Vec<RemovedMomentum>, ChainError> {
        self.momentum_pool
            .capture_branch_above(insert_guard, identifier)
    }

    fn add_momentum_transaction(
        &self,
        insert_guard: &InsertGuard<'_>,
        transaction: MomentumTransaction,
    ) -> Result<(), ChainError> {
        self.momentum_pool
            .add_momentum_transaction(insert_guard, transaction)
    }

    fn rollback_to(
        &self,
        insert_guard: &InsertGuard<'_>,
        identifier: HashHeight,
    ) -> Result<(), ChainError> {
        self.momentum_pool.rollback_to(insert_guard, identifier)
    }

    fn get_frontier_momentum_store(&self) -> Option<Arc<dyn MomentumStoreTrait>> {
        self.momentum_pool.get_frontier_momentum_store()
    }

    fn get_momentum_store(&self, identifier: HashHeight) -> Option<Arc<dyn MomentumStoreTrait>> {
        self.momentum_pool.get_momentum_store(identifier)
    }
}

impl MomentumEventManager for ChainImpl {
    fn register(&self, listener: Arc<dyn MomentumEventListener>) {
        self.momentum_events.register(listener);
    }

    fn unregister(&self, listener: &Arc<dyn MomentumEventListener>) {
        self.momentum_events.unregister(listener);
    }
}

impl ChainCache for ChainImpl {
    fn update_cache(
        &self,
        insert_guard: &InsertGuard<'_>,
        detailed: &DetailedMomentum,
        changes: Option<&Patch>,
    ) -> Result<(), ChainError> {
        self.chain_cache
            .update_cache(insert_guard, detailed, changes)
    }

    fn rollback_cache_to(
        &self,
        insert_guard: &InsertGuard<'_>,
        identifier: HashHeight,
    ) -> Result<(), ChainError> {
        self.chain_cache.rollback_cache_to(insert_guard, identifier)
    }

    fn get_cache_store(&self, identifier: HashHeight) -> Option<Arc<dyn Cache>> {
        self.chain_cache.get_cache_store(identifier)
    }

    fn get_frontier_cache_store(&self) -> Option<Arc<dyn Cache>> {
        self.chain_cache.get_frontier_cache_store()
    }
}

impl Chain for ChainImpl {
    fn init(&self) -> Result<(), ChainError> {
        tracing::info!(target: targets::CHAIN, "initializing ...");
        let frontier_id = self
            .get_frontier_momentum_store()
            .map(|s| s.identifier())
            .unwrap_or(HashHeight::ZERO);
        tracing::info!(
            target: targets::CHAIN,
            location = self.chain_manager.location(),
            frontier_identifier = ?frontier_id,
            "starting chain module with db"
        );

        self.check_genesis_compatibility()?;
        self.check_spork_address_binding()?;

        // Fail closed if `ProtocolParams::spork_address` does not match the genesis spork address
        // (mirrors Go `chain/chain.go:105` `types.SporkAddress = c.genesis.GetSporkAddress()`
        // without mutating any global static).
        let genesis_spork = self.genesis.as_ref().and_then(|g| g.get_spork_address());
        if self.params.spork_address != genesis_spork {
            return Err(ChainError::SporkAddressMismatch(format!(
                "ProtocolParams spork_address ({:?}) differs from genesis spork_address ({:?})",
                self.params.spork_address, genesis_spork
            )));
        }

        // Register account pool and prime Dynamic Plasma pricing context before first insert.
        self.register(Arc::clone(&self.account_pool) as Arc<dyn MomentumEventListener>);
        self.account_pool.refresh_dynamic_plasma();

        let frontier_store = self
            .get_frontier_momentum_store()
            .ok_or_else(|| ChainError::Other("frontier momentum store is nil".into()))?;
        let frontier = frontier_store
            .get_frontier_momentum()?
            .ok_or_else(|| ChainError::Other("frontier momentum is nil".into()))?;

        self.chain_cache
            .init(&*self.chain_manager, Some(&*frontier_store))?;
        // Prime acknowledgement recency rule once cache is up.
        self.account_pool.prime_acknowledgement();

        // Verbatim stdout line from Go `chain/chain.go:126` (consumed by `test/e2e/sporkhalt_test.go`).
        println!(
            "Initialized NoM. Height: {}, Hash: {}",
            frontier.height, frontier.hash
        );
        tracing::info!(
            target: targets::CHAIN,
            identifier = ?frontier.identifier(),
            height = frontier.height,
            hash = %frontier.hash,
            "initialized nom"
        );

        let (_, unimplemented) = got_all_active_sporks_implemented(&*frontier_store, &self.params)?;
        if !unimplemented.is_empty() {
            let spork_ids: Vec<Hash> = unimplemented.iter().map(|s| s.id).collect();
            tracing::error!(
                target: targets::CHAIN,
                hash = %frontier.hash,
                height = frontier.height,
                unimplemented = ?unimplemented,
                "can't start node because don't have all sporks implemented"
            );
            let mut sb = String::new();
            let _ = writeln!(
                sb,
                "can't start node: unimplemented spork(s) active at height {} hash {}:",
                frontier.height, frontier.hash
            );
            for spork in &unimplemented {
                let _ = writeln!(sb, "  Spork name `{}` id:`{}`", spork.name, spork.id);
            }
            let _ = write!(sb, "Please upgrade your znnd binary");
            return Err(ChainError::UnimplementedSporks {
                hash: frontier.hash,
                height: frontier.height,
                spork_ids,
                message: sb,
            });
        }

        tracing::info!(target: targets::CHAIN, "initialized");
        Ok(())
    }

    fn start(&self) -> Result<(), ChainError> {
        tracing::info!(target: targets::CHAIN, "starting ...");
        tracing::info!(target: targets::CHAIN, "started");
        Ok(())
    }

    fn stop(&self) -> Result<(), ChainError> {
        tracing::info!(target: targets::CHAIN, "stopping ...");
        let listener: Arc<dyn MomentumEventListener> =
            Arc::clone(&self.account_pool) as Arc<dyn MomentumEventListener>;
        self.unregister(&listener);

        // Stop every manager even when an earlier stop fails, joining every error.
        let mut errs = Vec::new();
        if let Err(err) = self.cache_manager.stop() {
            errs.push(ChainError::CacheStorage(err));
        }
        if let Err(err) = self.chain_manager.stop() {
            errs.push(ChainError::Db(err));
        }

        tracing::info!(target: targets::CHAIN, "stopped");
        ChainError::join(errs)
    }

    fn acquire_insert(&self, reason: &str) -> InsertGuard<'_> {
        InsertGuard::acquire(&self.insert, reason)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use tempfile::tempdir;
    use zenon_abi::definition::Spork;
    use zenon_common::bytes::join_bytes;
    use zenon_common::db::{
        new_leveldb_manager, new_mem_db, new_mem_db_manager, Db, DbError, Transaction,
    };
    use zenon_common::types::SPORK_CONTRACT;
    use zenon_nom::MomentumContent;

    use crate::account::STORAGE_KEY_PREFIX;
    use crate::cache::storage::{new_cache_db_manager, CacheStorageError};
    use crate::momentum::ACCOUNT_STORE_PREFIX;

    use super::*;

    struct StopRecordingManager {
        stop_err: Option<String>,
        stop_calls: AtomicUsize,
    }

    impl Manager for StopRecordingManager {
        fn frontier(&self) -> Option<Arc<dyn Db>> {
            None
        }
        fn get(&self, _: HashHeight) -> Option<Arc<dyn Db>> {
            None
        }
        fn get_patch(&self, _: HashHeight) -> Option<Patch> {
            None
        }
        fn add(&self, _: &mut dyn Transaction) -> Result<(), DbError> {
            Ok(())
        }
        fn pop(&self) -> Result<(), DbError> {
            Ok(())
        }
        fn rebase(&self, _: Arc<dyn Db>) -> Result<(), DbError> {
            Ok(())
        }
        fn stop(&self) -> Result<(), DbError> {
            self.stop_calls.fetch_add(1, Ordering::SeqCst);
            match &self.stop_err {
                Some(msg) => Err(DbError::Other(msg.clone())),
                None => Ok(()),
            }
        }
        fn location(&self) -> &str {
            "stop-recording"
        }
    }

    struct StopRecordingCacheManager {
        stop_err: Option<String>,
        stop_calls: AtomicUsize,
    }

    impl CacheManager for StopRecordingCacheManager {
        fn db(&self) -> Option<Arc<dyn Db>> {
            None
        }
        fn add(&self, _: HashHeight, _: Patch) -> Result<(), CacheStorageError> {
            Ok(())
        }
        fn pop(&self) -> Result<(), CacheStorageError> {
            Ok(())
        }
        fn compact(&self) -> Result<(), CacheStorageError> {
            Ok(())
        }
        fn stop(&self) -> Result<(), CacheStorageError> {
            self.stop_calls.fetch_add(1, Ordering::SeqCst);
            match &self.stop_err {
                Some(msg) => Err(CacheStorageError::Db(DbError::Other(msg.clone()))),
                None => Ok(()),
            }
        }
    }

    // Port of chain_stop_test.go::TestChainStopStopsEveryManagerAfterCacheError
    #[test]
    fn chain_stop_stops_every_manager_after_cache_error() {
        let cache_mgr = Arc::new(StopRecordingCacheManager {
            stop_err: Some("cache close failed".into()),
            stop_calls: AtomicUsize::new(0),
        });
        let chain_mgr = Arc::new(StopRecordingManager {
            stop_err: None,
            stop_calls: AtomicUsize::new(0),
        });
        let c = new_chain(
            Arc::clone(&chain_mgr) as Arc<dyn Manager>,
            Arc::clone(&cache_mgr) as Arc<dyn CacheManager>,
            None,
        );

        let err = c.stop().unwrap_err();
        assert!(err.to_string().contains("cache close failed"), "got {err}");
        assert_eq!(cache_mgr.stop_calls.load(Ordering::SeqCst), 1);
        assert_eq!(chain_mgr.stop_calls.load(Ordering::SeqCst), 1);
    }

    // Port of chain_stop_test.go::TestChainStopReportsEveryManagerError
    #[test]
    fn chain_stop_reports_every_manager_error() {
        let cache_mgr = Arc::new(StopRecordingCacheManager {
            stop_err: Some("cache close failed".into()),
            stop_calls: AtomicUsize::new(0),
        });
        let chain_mgr = Arc::new(StopRecordingManager {
            stop_err: Some("chain close failed".into()),
            stop_calls: AtomicUsize::new(0),
        });
        let c = new_chain(
            chain_mgr as Arc<dyn Manager>,
            cache_mgr as Arc<dyn CacheManager>,
            None,
        );

        let err = c.stop().unwrap_err();
        let msg = err.to_string();
        assert!(msg.contains("cache close failed"), "got {msg}");
        assert!(msg.contains("chain close failed"), "got {msg}");
    }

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

    #[test]
    fn spork_address_binding_persists_and_rejects_mismatch() {
        let dir = tempdir().unwrap();
        let chain_path = dir.path().join("nom");
        let cache_path = dir.path().join("cache");

        let spork_a = Address([
            0x00, 0xaa, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1,
        ]);
        let spork_b = Address([
            0x00, 0xbb, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 2,
        ]);

        // First start binds genesis-spork-address = spork_a.
        {
            let ldb = new_leveldb_manager(&chain_path).unwrap();
            let cache = new_cache_db_manager(&cache_path).unwrap();
            let genesis = TestGenesis::new(Some(spork_a), 0x11);
            let chain = new_chain(ldb, cache, Some(genesis));
            chain.init().unwrap();
            chain.start().unwrap();
            chain.stop().unwrap();
        }

        // Re-opening with the same spork_a succeeds.
        {
            let ldb = new_leveldb_manager(&chain_path).unwrap();
            assert_eq!(
                ldb.get_metadata(SPORK_ADDRESS_METADATA_KEY).unwrap(),
                Some(spork_a.bytes().to_vec())
            );
            let cache = new_cache_db_manager(&cache_path).unwrap();
            let genesis = TestGenesis::new(Some(spork_a), 0x11);
            let chain = new_chain(ldb, cache, Some(genesis));
            chain.init().unwrap();
            chain.stop().unwrap();
        }

        // Re-opening with a different spork_b fails with SporkAddressMismatch.
        {
            let ldb = new_leveldb_manager(&chain_path).unwrap();
            let cache = new_cache_db_manager(&cache_path).unwrap();
            let genesis = TestGenesis::new(Some(spork_b), 0x11);
            let chain = new_chain(ldb, cache, Some(genesis));
            let err = chain.init().unwrap_err();
            assert!(err.is_spork_address_mismatch(), "got {err}");
            chain.stop().unwrap();
        }

        // Missing configured spork address fails.
        {
            let ldb = new_leveldb_manager(&chain_path).unwrap();
            let cache = new_cache_db_manager(&cache_path).unwrap();
            let genesis = TestGenesis::new(None, 0x11);
            let chain = new_chain(ldb, cache, Some(genesis));
            let err = chain.init().unwrap_err();
            assert!(err.to_string().contains("no spork address"), "got {err}");
            chain.stop().unwrap();
        }

        // Different genesis hash fails before spork check.
        {
            let ldb = new_leveldb_manager(&chain_path).unwrap();
            let cache = new_cache_db_manager(&cache_path).unwrap();
            let genesis = TestGenesis::new(Some(spork_a), 0x22);
            let chain = new_chain(ldb, cache, Some(genesis));
            let err = chain.init().unwrap_err();
            assert!(
                err.to_string().contains("genesis state is incorrect"),
                "got {err}"
            );
            chain.stop().unwrap();
        }

        // Corrupt spork-address metadata fails cleanly.
        {
            let ldb = new_leveldb_manager(&chain_path).unwrap();
            ldb.put_metadata(SPORK_ADDRESS_METADATA_KEY, &[1, 2, 3])
                .unwrap();
            let cache = new_cache_db_manager(&cache_path).unwrap();
            let genesis = TestGenesis::new(Some(spork_a), 0x11);
            let chain = new_chain(ldb, cache, Some(genesis));
            let err = chain.init().unwrap_err();
            assert!(
                err.to_string().contains("corrupt spork-address record"),
                "got {err}"
            );
            chain.stop().unwrap();
        }
    }

    #[test]
    fn init_rejects_unimplemented_active_spork() {
        let dir = tempdir().unwrap();
        let chain_mgr = new_mem_db_manager(new_mem_db());
        let cache_mgr = new_cache_db_manager(dir.path().join("cache")).unwrap();
        let genesis = TestGenesis::new(None, 0x01);

        // Pre-populate genesis (height 1) + height 2 with an unimplemented active spork.
        let mut g_tx = genesis.get_genesis_transaction();
        chain_mgr.add(&mut g_tx).unwrap();

        let unknown_id = Hash([0xfe; 32]);
        let spork = Spork {
            id: unknown_id,
            name: "future-spork".into(),
            description: "not implemented".into(),
            activated: true,
            enforcement_height: 2,
        };
        let storage_db = new_mem_db();
        spork.save(&*storage_db);
        let mut patch = Patch::new();
        let mut it = storage_db.new_iterator(&[]);
        while it.next() {
            let key = join_bytes(&[
                ACCOUNT_STORE_PREFIX,
                SPORK_CONTRACT.bytes(),
                STORAGE_KEY_PREFIX,
                it.key().unwrap(),
            ]);
            patch.put(&key, it.value().unwrap());
        }

        let m2 = Momentum {
            version: 1,
            chain_identifier: 1,
            height: 2,
            hash: Hash([0x02; 32]),
            previous_hash: genesis.get_genesis_momentum().hash,
            ..Default::default()
        };
        let mut m2_tx = MomentumTransaction::new(m2, patch);
        chain_mgr.add(&mut m2_tx).unwrap();

        let chain = new_chain(chain_mgr, cache_mgr, Some(genesis));
        let err = chain.init().unwrap_err();
        assert!(
            matches!(err, ChainError::UnimplementedSporks { height: 2, ref spork_ids, .. } if spork_ids == &[unknown_id]),
            "got {err:?}"
        );
        assert!(err.to_string().contains("future-spork"));
        chain.stop().unwrap();
    }

    struct FailingMetadataStore {
        inner: Arc<dyn MetadataStore>,
        put_err: String,
    }

    impl MetadataStore for FailingMetadataStore {
        fn get_metadata(&self, key: &[u8]) -> Result<Option<Vec<u8>>, DbError> {
            self.inner.get_metadata(key)
        }
        fn put_metadata(&self, _: &[u8], _: &[u8]) -> Result<(), DbError> {
            Err(DbError::Other(self.put_err.clone()))
        }
    }

    // Port of chain/tests/spork_address_binding_test.go::TestChainInitFailsWhenSporkAddressBindingIsNotPersisted
    #[test]
    fn init_fails_when_spork_address_binding_is_not_persisted() {
        let dir = tempdir().unwrap();
        let ldb = new_leveldb_manager(dir.path().join("nom")).unwrap();
        let cache = new_cache_db_manager(dir.path().join("cache")).unwrap();
        let spork_a = Address([
            0x00, 0xaa, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1,
        ]);
        let failing_meta: Arc<dyn MetadataStore> = Arc::new(FailingMetadataStore {
            inner: Arc::clone(&ldb) as Arc<dyn MetadataStore>,
            put_err: "injected metadata write failure".into(),
        });
        let chain_db = ChainDb::new(Arc::clone(&ldb) as Arc<dyn Manager>, Some(failing_meta));
        let chain = new_chain(chain_db, cache, Some(TestGenesis::new(Some(spork_a), 0x11)));

        let err = chain.init().unwrap_err();
        assert!(
            err.to_string().contains("injected metadata write failure"),
            "got {err}"
        );
        chain.stop().unwrap();
    }

    // Port of chain/tests/spork_address_binding_test.go::TestChainInitBindsExistingDatabaseOnFirstStart
    #[test]
    fn init_binds_existing_database_on_first_start() {
        let dir = tempdir().unwrap();
        let chain_path = dir.path().join("nom");
        let cache_path = dir.path().join("cache");
        let spork_a = Address([
            0x00, 0xaa, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1,
        ]);
        let spork_b = Address([
            0x00, 0xbb, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 2,
        ]);

        // Start once with spork_a, then remove the raw metadata key `mgenesis-spork-address`
        // to simulate a database created by an older binary without the binding.
        {
            let ldb = new_leveldb_manager(&chain_path).unwrap();
            let cache = new_cache_db_manager(&cache_path).unwrap();
            let chain = new_chain(ldb, cache, Some(TestGenesis::new(Some(spork_a), 0x11)));
            chain.init().unwrap();
            chain.stop().unwrap();
        }
        {
            let raw_handle = zenon_common::db::FjallDb::open(&chain_path).unwrap();
            let key = join_bytes(&[zenon_common::db::METADATA_BYTE, SPORK_ADDRESS_METADATA_KEY]);
            raw_handle.delete(&key).unwrap();
            raw_handle.close().unwrap();
        }

        // First start on the new binary binds to spork_b.
        {
            let ldb = new_leveldb_manager(&chain_path).unwrap();
            let cache = new_cache_db_manager(&cache_path).unwrap();
            let chain = new_chain(ldb, cache, Some(TestGenesis::new(Some(spork_b), 0x11)));
            chain.init().unwrap();
            chain.stop().unwrap();
        }
        // Subsequent start with spork_a fails with SporkAddressMismatch.
        {
            let ldb = new_leveldb_manager(&chain_path).unwrap();
            let cache = new_cache_db_manager(&cache_path).unwrap();
            let chain = new_chain(ldb, cache, Some(TestGenesis::new(Some(spork_a), 0x11)));
            let err = chain.init().unwrap_err();
            assert!(err.is_spork_address_mismatch(), "got {err}");
            chain.stop().unwrap();
        }
    }

    #[test]
    fn chain_end_to_end_insert_cache_capture_and_rollback() {
        let dir = tempdir().unwrap();
        let ldb = new_leveldb_manager(dir.path().join("nom")).unwrap();
        let cache = new_cache_db_manager(dir.path().join("cache")).unwrap();
        let spork_addr = Address([
            0x00, 0xaa, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1,
        ]);
        let genesis = TestGenesis::new(Some(spork_addr), 0x01);
        let chain = new_chain(ldb, cache, Some(genesis.clone()));
        chain.init().unwrap();
        chain.start().unwrap();

        let g_id = genesis.get_genesis_momentum().identifier();
        assert_eq!(
            chain.get_frontier_momentum_store().unwrap().identifier(),
            g_id
        );
        assert_eq!(chain.get_frontier_cache_store().unwrap().identifier(), g_id);

        // Insert momentums 2 and 3 under chain.acquire_insert and update cache.
        let mut prev_hash = g_id.hash;
        let mut ids = vec![g_id];
        for h in 2..=3u64 {
            let guard = chain.acquire_insert("add-momentum");
            let m = Momentum {
                version: 1,
                chain_identifier: 1,
                height: h,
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
            chain.get_frontier_momentum_store().unwrap().identifier(),
            ids[2]
        );
        assert_eq!(
            chain.get_frontier_cache_store().unwrap().identifier(),
            ids[2]
        );

        // Capture branch above genesis, rollback both ledger and cache, then re-insert branch.
        {
            let guard = chain.acquire_insert("rollback-and-reapply");
            let branch = chain.capture_branch_above(&guard, ids[0]).unwrap();
            assert_eq!(branch.len(), 2);
            chain.rollback_to(&guard, ids[0]).unwrap();
            chain.rollback_cache_to(&guard, ids[0]).unwrap();
            assert_eq!(
                chain.get_frontier_momentum_store().unwrap().identifier(),
                ids[0]
            );
            assert_eq!(
                chain.get_frontier_cache_store().unwrap().identifier(),
                ids[0]
            );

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
            chain.get_frontier_momentum_store().unwrap().identifier(),
            ids[2]
        );
        assert_eq!(
            chain.get_frontier_cache_store().unwrap().identifier(),
            ids[2]
        );
        chain.stop().unwrap();
    }

    #[test]
    fn new_chain_populates_params_spork_address_from_genesis() {
        let dir = tempdir().unwrap();
        let spork_a = Address([
            0x00, 0xaa, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1,
        ]);
        let chain_mgr = new_mem_db_manager(new_mem_db());
        let cache_mgr = new_cache_db_manager(dir.path().join("cache")).unwrap();
        let chain = new_chain(
            chain_mgr,
            cache_mgr,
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
            let dir = tempdir().unwrap();
            let chain_mgr = new_mem_db_manager(new_mem_db());
            let cache_mgr = new_cache_db_manager(dir.path().join("cache")).unwrap();
            let params = Arc::new(ProtocolParams::default().with_spork_address(params_spork));
            let chain = new_chain_with_params(
                chain_mgr,
                cache_mgr,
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
        let dir = tempdir().unwrap();
        let chain_mgr = new_mem_db_manager(new_mem_db());
        let cache_mgr = new_cache_db_manager(dir.path().join("cache")).unwrap();
        let params = Arc::new(ProtocolParams::default().with_spork_address(Some(spork_a)));
        let chain = new_chain_with_params(
            chain_mgr,
            cache_mgr,
            Some(TestGenesis::new(Some(spork_a), 0x11)),
            params,
        );
        chain.init().unwrap();
        chain.stop().unwrap();
    }
}
