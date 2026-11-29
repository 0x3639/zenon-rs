//! Derived chain cache coordinator (`chain/cache.go`).
//!
//! PR #344 invariant (`OWNERSHIP.tsv` line 12):
//! `ChainCacheImpl::init` runs `init_locked` under `self.changes`, drops `self.changes`, and
//! calls `self.manager.compact()` ONCE outside `self.changes` when `replayed == true`.

use std::sync::Arc;

use parking_lot::Mutex;
use zenon_common::db::{get_frontier_identifier, Manager, Patch};
use zenon_common::errors::deal_with_err;
use zenon_common::logs::targets;
use zenon_common::types::HashHeight;
use zenon_nom::DetailedMomentum;

use crate::cache::new_cache_store;
use crate::cache::storage::{
    get_rollback_cache_size, read_frontier_identifier, CacheManager, CacheStorageError,
};
use crate::error::ChainError;
use crate::interface::{ChainCache, InsertGuard};
use crate::store::{Cache, Momentum as MomentumStoreTrait};

/// Concrete [`ChainCache`] maintaining derived per-address fused QSR, chain plasma, and spork
/// activation state (`chain.chainCache`).
pub struct ChainCacheImpl {
    manager: Arc<dyn CacheManager>,
    changes: Mutex<()>,
}

impl ChainCacheImpl {
    /// Creates a new [`ChainCacheImpl`] over `cache_manager` (`chain.NewChainCache`).
    pub fn new(cache_manager: Arc<dyn CacheManager>) -> Arc<Self> {
        Arc::new(Self {
            manager: cache_manager,
            changes: Mutex::new(()),
        })
    }

    fn get_frontier_store_locked(&self) -> Option<Arc<dyn Cache>> {
        let db = self.manager.db()?;
        let frontier = match read_frontier_identifier(&*db) {
            Ok(f) => f,
            Err(e) if e.is_stopped() => return None,
            Err(e) => deal_with_err(Err::<HashHeight, _>(e)),
        };
        new_cache_store(frontier, &*self.manager)
    }

    fn update_locked(
        &self,
        detailed: &DetailedMomentum,
        changes: &Patch,
    ) -> Result<(), ChainError> {
        let Some(store) = self.get_frontier_store_locked() else {
            return Err(ChainError::Other("cache frontier store is nil".into()));
        };
        store.apply_momentum(detailed, changes)?;
        let patch = store.changes()?;
        self.manager.add(detailed.momentum.identifier(), patch)?;
        Ok(())
    }

    fn rollback_to_locked(&self, identifier: HashHeight) -> Result<(), ChainError> {
        tracing::info!(
            target: targets::CHAIN,
            submodule = "chain-cache",
            to_identifier = ?identifier,
            "rollbacking cache"
        );
        let Some(frontier_store) = self.get_frontier_store_locked() else {
            return Err(CacheStorageError::stopped().into());
        };
        let frontier = frontier_store.identifier();

        if identifier.height > frontier.height {
            return Err(ChainError::Other(format!(
                "can't rollback cache. Expected identifier height {identifier:?} is greater than frontier {frontier:?}"
            )));
        }

        if frontier.height - identifier.height > get_rollback_cache_size() as u64 {
            return Err(ChainError::Other(format!(
                "can't rollback cache. Target identifier {identifier:?} is outside the rollback cache"
            )));
        }

        loop {
            let Some(store) = self.get_frontier_store_locked() else {
                return Err(CacheStorageError::stopped().into());
            };
            let frontier = store.identifier();
            if frontier.height == identifier.height {
                break;
            }
            if frontier.height < identifier.height {
                return Err(ChainError::Other(format!(
                    "can't rollback cache. Frontier height {} dropped below target {identifier:?}",
                    frontier.height
                )));
            }
            tracing::info!(
                target: targets::CHAIN,
                submodule = "chain-cache",
                momentum_identifier = ?frontier,
                "rollbacking"
            );
            self.manager.pop()?;
        }

        Ok(())
    }

    /// Synchronizes the cache DB with `chain_manager` (rolling back if ahead, backfilling if
    /// behind) and runs a single `compact()` AFTER releasing `self.changes` if any heights were
    /// replayed (`chainCache.Init`, PR #344).
    pub fn init(
        &self,
        chain_manager: &dyn Manager,
        momentum_store: Option<&dyn MomentumStoreTrait>,
    ) -> Result<(), ChainError> {
        let replayed = self.init_locked(chain_manager, momentum_store)?;
        if replayed {
            if let Err(err) = self.manager.compact() {
                tracing::error!(
                    target: targets::CHAIN,
                    submodule = "chain-cache",
                    err = %err,
                    "failed to compact chain cache after init backfill"
                );
                return Err(err.into());
            }
        }
        Ok(())
    }

    fn init_locked(
        &self,
        chain_manager: &dyn Manager,
        momentum_store: Option<&dyn MomentumStoreTrait>,
    ) -> Result<bool, ChainError> {
        let _guard = self.changes.lock();
        let chain_frontier_db = chain_manager
            .frontier()
            .ok_or_else(|| ChainError::Other("chain manager frontier is nil".into()))?;
        let chain_frontier = get_frontier_identifier(&*chain_frontier_db);

        let Some(manager_db) = self.manager.db() else {
            return Err(CacheStorageError::stopped().into());
        };
        let cache_frontier = read_frontier_identifier(&*manager_db)?;

        if cache_frontier.height == chain_frontier.height {
            if cache_frontier.hash != chain_frontier.hash {
                return Err(ChainError::Other(
                    "The cache's state is incorrect. You can fix the problem by removing the cache database manually.".into(),
                ));
            }
            return Ok(false);
        }

        if cache_frontier.height > chain_frontier.height {
            self.rollback_to_locked(chain_frontier)?;
            return Ok(false);
        }

        let Some(momentum_store) = momentum_store else {
            return Err(ChainError::Other(
                "momentum store is required to backfill chain cache".into(),
            ));
        };

        tracing::info!(
            target: targets::CHAIN,
            submodule = "chain-cache",
            from_height = cache_frontier.height + 1,
            to_height = chain_frontier.height,
            "backfilling chain cache"
        );

        for i in (cache_frontier.height + 1)..=chain_frontier.height {
            let Some(momentum) = momentum_store.get_momentum_by_height(i)? else {
                return Err(ChainError::Other(format!(
                    "missing momentum at height {i} while backfilling chain cache"
                )));
            };
            let changes = chain_manager
                .get_patch(momentum.identifier())
                .ok_or_else(|| {
                    ChainError::Other(format!(
                        "missing patch for momentum {:?} while backfilling chain cache",
                        momentum.identifier()
                    ))
                })?;
            let detailed = momentum_store.prefetch_momentum(&momentum)?;
            tracing::debug!(
                target: targets::CHAIN,
                submodule = "chain-cache",
                identifier = ?detailed.momentum.identifier(),
                "inserting new momentum to chain cache"
            );
            self.update_locked(&detailed, &changes)?;
        }

        Ok(true)
    }
}

/// Convenience constructor mirroring Go's `chain.NewChainCache`.
pub fn new_chain_cache(cache_manager: Arc<dyn CacheManager>) -> Arc<ChainCacheImpl> {
    ChainCacheImpl::new(cache_manager)
}

impl ChainCache for ChainCacheImpl {
    fn get_frontier_cache_store(&self) -> Option<Arc<dyn Cache>> {
        let _guard = self.changes.lock();
        self.get_frontier_store_locked()
    }

    fn get_cache_store(&self, identifier: HashHeight) -> Option<Arc<dyn Cache>> {
        let _guard = self.changes.lock();
        new_cache_store(identifier, &*self.manager)
    }

    fn update_cache(
        &self,
        _insert_guard: &InsertGuard<'_>,
        detailed: &DetailedMomentum,
        changes: Option<&Patch>,
    ) -> Result<(), ChainError> {
        let Some(changes) = changes else {
            return Err(ChainError::Other("changes can't be nil".into()));
        };
        let _guard = self.changes.lock();
        tracing::info!(
            target: targets::CHAIN,
            submodule = "chain-cache",
            identifier = ?detailed.momentum.identifier(),
            "inserting new momentum to chain cache"
        );
        self.update_locked(detailed, changes)
    }

    fn rollback_cache_to(
        &self,
        _insert_guard: &InsertGuard<'_>,
        identifier: HashHeight,
    ) -> Result<(), ChainError> {
        let _guard = self.changes.lock();
        self.rollback_to_locked(identifier)
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::sync::atomic::{AtomicI32, AtomicUsize, Ordering};
    use std::sync::mpsc;
    use std::thread;
    use std::time::{Duration, SystemTime};

    use num_bigint::BigInt;
    use zenon_abi::definition::{
        PillarInfo, PlasmaVariables, Spork, TokenInfo, FUSED_AMOUNT_KEY_PREFIX,
    };
    use zenon_common::bytes::join_bytes;
    use zenon_common::db::{
        new_mem_db, new_mem_db_manager, set_frontier, Db, DbError, Transaction,
    };
    use zenon_common::types::{
        AccountHeader, Address, Hash, ImplementedSpork, PillarDelegationDetail, ZenonTokenStandard,
        PLASMA_CONTRACT,
    };
    use zenon_nom::{AccountBlock, Momentum, MomentumTransaction};

    use crate::account::STORAGE_KEY_PREFIX;
    use crate::cache::storage::CacheDbManager;
    use crate::momentum::ACCOUNT_STORE_PREFIX;
    use crate::store::{Account, AccountMailbox, Genesis};

    use super::*;

    #[derive(Clone, Default)]
    struct CaptureSubscriber {
        info_count: Arc<AtomicUsize>,
        error_count: Arc<AtomicUsize>,
    }

    impl tracing::Subscriber for CaptureSubscriber {
        fn enabled(&self, metadata: &tracing::Metadata<'_>) -> bool {
            metadata.target() == targets::CHAIN
        }
        fn new_span(&self, _: &tracing::span::Attributes<'_>) -> tracing::span::Id {
            tracing::span::Id::from_u64(1)
        }
        fn record(&self, _: &tracing::span::Id, _: &tracing::span::Record<'_>) {}
        fn record_follows_from(&self, _: &tracing::span::Id, _: &tracing::span::Id) {}
        fn event(&self, event: &tracing::Event<'_>) {
            let meta = event.metadata();
            if meta.target() != targets::CHAIN {
                return;
            }
            match *meta.level() {
                tracing::Level::INFO => {
                    self.info_count.fetch_add(1, Ordering::SeqCst);
                }
                tracing::Level::ERROR => {
                    self.error_count.fetch_add(1, Ordering::SeqCst);
                }
                _ => {}
            }
        }
        fn enter(&self, _: &tracing::span::Id) {}
        fn exit(&self, _: &tracing::span::Id) {}
    }

    struct StopsOnAcquire {
        inner: Arc<dyn CacheManager>,
        n: usize,
        calls: AtomicUsize,
    }

    impl StopsOnAcquire {
        fn new(inner: Arc<dyn CacheManager>, n: usize) -> Arc<Self> {
            Arc::new(Self {
                inner,
                n,
                calls: AtomicUsize::new(0),
            })
        }
    }

    impl CacheManager for StopsOnAcquire {
        fn db(&self) -> Option<Arc<dyn Db>> {
            let handle = self.inner.db();
            let c = self.calls.fetch_add(1, Ordering::SeqCst) + 1;
            if c == self.n {
                let _ = self.inner.stop();
            }
            handle
        }
        fn add(&self, id: HashHeight, p: Patch) -> Result<(), CacheStorageError> {
            self.inner.add(id, p)
        }
        fn pop(&self) -> Result<(), CacheStorageError> {
            self.inner.pop()
        }
        fn compact(&self) -> Result<(), CacheStorageError> {
            self.inner.compact()
        }
        fn stop(&self) -> Result<(), CacheStorageError> {
            self.inner.stop()
        }
    }

    struct StoppedManager;
    impl CacheManager for StoppedManager {
        fn db(&self) -> Option<Arc<dyn Db>> {
            None
        }
        fn add(&self, _: HashHeight, _: Patch) -> Result<(), CacheStorageError> {
            Err(CacheStorageError::stopped())
        }
        fn pop(&self) -> Result<(), CacheStorageError> {
            Err(CacheStorageError::stopped())
        }
        fn compact(&self) -> Result<(), CacheStorageError> {
            Err(CacheStorageError::stopped())
        }
        fn stop(&self) -> Result<(), CacheStorageError> {
            Ok(())
        }
    }

    struct StopsAfter {
        inner: Arc<dyn CacheManager>,
        calls: AtomicUsize,
        limit: usize,
    }

    impl CacheManager for StopsAfter {
        fn db(&self) -> Option<Arc<dyn Db>> {
            let c = self.calls.fetch_add(1, Ordering::SeqCst) + 1;
            if c > self.limit {
                return None;
            }
            self.inner.db()
        }
        fn add(&self, id: HashHeight, p: Patch) -> Result<(), CacheStorageError> {
            self.inner.add(id, p)
        }
        fn pop(&self) -> Result<(), CacheStorageError> {
            self.inner.pop()
        }
        fn compact(&self) -> Result<(), CacheStorageError> {
            self.inner.compact()
        }
        fn stop(&self) -> Result<(), CacheStorageError> {
            self.inner.stop()
        }
    }

    #[test]
    fn cache_closed_after_acquisition_suite() {
        // GetFrontierCacheStore stopped on 1st acquisition.
        {
            let dir = tempfile::tempdir().unwrap();
            let inner = CacheDbManager::open(dir.path()).unwrap();
            let c = new_chain_cache(StopsOnAcquire::new(inner, 1));
            assert!(c.get_frontier_cache_store().is_none());
        }
        // GetCacheStore stopped on 1st acquisition.
        {
            let dir = tempfile::tempdir().unwrap();
            let inner = CacheDbManager::open(dir.path()).unwrap();
            let c = new_chain_cache(StopsOnAcquire::new(inner, 1));
            assert!(c.get_cache_store(HashHeight::ZERO).is_none());
        }
        // RollbackCacheTo stopped on 1st acquisition.
        {
            let dir = tempfile::tempdir().unwrap();
            let inner = CacheDbManager::open(dir.path()).unwrap();
            let c = new_chain_cache(StopsOnAcquire::new(inner, 1));
            let guard = InsertGuard::standalone("test");
            let err = c.rollback_cache_to(&guard, HashHeight::ZERO).unwrap_err();
            assert!(err.is_cache_stopped(), "got {err:?}");
        }
        // Init stopped on 1st acquisition.
        {
            let dir = tempfile::tempdir().unwrap();
            let inner = CacheDbManager::open(dir.path()).unwrap();
            let c = new_chain_cache(StopsOnAcquire::new(inner, 1));
            let mgr = new_mem_db_manager(new_mem_db());
            let err = c.init(&*mgr, None).unwrap_err();
            assert!(err.is_cache_stopped(), "got {err:?}");
        }
        // GetFrontierCacheStore stopped on 2nd acquisition.
        {
            let dir = tempfile::tempdir().unwrap();
            let inner = CacheDbManager::open(dir.path()).unwrap();
            let c = new_chain_cache(StopsOnAcquire::new(inner, 2));
            assert!(c.get_frontier_cache_store().is_none());
        }
        // UpdateCache stopped after acquisition.
        {
            let dir = tempfile::tempdir().unwrap();
            let inner = CacheDbManager::open(dir.path()).unwrap();
            let c = new_chain_cache(StopsOnAcquire::new(inner, 1));
            let guard = InsertGuard::standalone("test");
            let err = c
                .update_cache(&guard, &DetailedMomentum::default(), Some(&Patch::new()))
                .unwrap_err();
            assert!(err.to_string().contains("cache frontier store is nil"));
        }
        // RollbackCacheTo stopped on 5th acquisition (in second iteration).
        {
            let dir = tempfile::tempdir().unwrap();
            let inner = CacheDbManager::open(dir.path()).unwrap();
            for h in 1u64..=2 {
                let mut hb = [0u8; 32];
                hb[0] = h as u8;
                inner
                    .add(HashHeight::new(Hash(hb), h), Patch::new())
                    .unwrap();
            }
            let c = new_chain_cache(StopsOnAcquire::new(inner, 5));
            let guard = InsertGuard::standalone("test");
            let err = c.rollback_cache_to(&guard, HashHeight::ZERO).unwrap_err();
            assert!(err.is_cache_stopped(), "got {err:?}");
        }
    }

    #[test]
    fn cache_stopped_manager_and_single_acquisition_suite() {
        let c = new_chain_cache(Arc::new(StoppedManager));
        let guard = InsertGuard::standalone("test");
        assert!(c
            .rollback_cache_to(&guard, HashHeight::ZERO)
            .unwrap_err()
            .is_cache_stopped());
        assert!(c.get_cache_store(HashHeight::ZERO).is_none());
        assert!(c.get_frontier_cache_store().is_none());

        // Single acquisition succeeds.
        let dir = tempfile::tempdir().unwrap();
        let inner = CacheDbManager::open(dir.path()).unwrap();
        let c = new_chain_cache(Arc::new(StopsAfter {
            inner: Arc::clone(&inner) as Arc<dyn CacheManager>,
            calls: AtomicUsize::new(0),
            limit: 1,
        }));
        let s = c.get_cache_store(HashHeight::ZERO).unwrap();
        assert_eq!(
            s.get_stake_beneficial_amount(Address::ZERO).unwrap(),
            BigInt::ZERO
        );
        inner.stop().unwrap();

        // Stop inside rollback loop.
        let dir = tempfile::tempdir().unwrap();
        let inner = CacheDbManager::open(dir.path()).unwrap();
        for h in 1u64..=2 {
            let mut hb = [0u8; 32];
            hb[0] = h as u8;
            inner
                .add(HashHeight::new(Hash(hb), h), Patch::new())
                .unwrap();
        }
        let c = new_chain_cache(Arc::new(StopsAfter {
            inner: Arc::clone(&inner) as Arc<dyn CacheManager>,
            calls: AtomicUsize::new(0),
            limit: 2,
        }));
        assert!(c
            .rollback_cache_to(&guard, HashHeight::ZERO)
            .unwrap_err()
            .is_cache_stopped());
        inner.stop().unwrap();
    }

    struct CountingCacheManager {
        inner: Arc<dyn CacheManager>,
        add_calls: AtomicI32,
        compact_calls: AtomicI32,
        compact_err: Option<String>,
        on_compact: Mutex<Option<Box<dyn Fn() + Send + Sync>>>,
    }

    impl CountingCacheManager {
        fn new(inner: Arc<dyn CacheManager>) -> Arc<Self> {
            Arc::new(Self {
                inner,
                add_calls: AtomicI32::new(0),
                compact_calls: AtomicI32::new(0),
                compact_err: None,
                on_compact: Mutex::new(None),
            })
        }
    }

    impl CacheManager for CountingCacheManager {
        fn db(&self) -> Option<Arc<dyn Db>> {
            self.inner.db()
        }
        fn add(&self, id: HashHeight, patch: Patch) -> Result<(), CacheStorageError> {
            self.add_calls.fetch_add(1, Ordering::SeqCst);
            self.inner.add(id, patch)
        }
        fn pop(&self) -> Result<(), CacheStorageError> {
            self.inner.pop()
        }
        fn compact(&self) -> Result<(), CacheStorageError> {
            self.compact_calls.fetch_add(1, Ordering::SeqCst);
            if let Some(ref f) = *self.on_compact.lock() {
                f();
            }
            if let Some(ref e) = self.compact_err {
                return Err(CacheStorageError::Other(e.clone()));
            }
            self.inner.compact()
        }
        fn stop(&self) -> Result<(), CacheStorageError> {
            self.inner.stop()
        }
    }

    struct StubBackfillChainManager {
        frontier: Arc<dyn Db>,
        patches: HashMap<HashHeight, Patch>,
    }

    impl Manager for StubBackfillChainManager {
        fn frontier(&self) -> Option<Arc<dyn Db>> {
            Some(Arc::clone(&self.frontier))
        }
        fn get(&self, _: HashHeight) -> Option<Arc<dyn Db>> {
            None
        }
        fn get_patch(&self, id: HashHeight) -> Option<Patch> {
            self.patches.get(&id).cloned()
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
            Ok(())
        }
        fn location(&self) -> &str {
            "stub-backfill"
        }
    }

    struct StubBackfillMomentumStore {
        momentums: HashMap<u64, Momentum>,
        detailed: HashMap<u64, DetailedMomentum>,
    }

    impl Genesis for StubBackfillMomentumStore {
        fn chain_identifier(&self) -> u64 {
            1
        }
        fn is_genesis_momentum(&self, _: Hash) -> bool {
            false
        }
        fn get_genesis_momentum(&self) -> Momentum {
            Momentum::default()
        }
        fn get_genesis_transaction(&self) -> MomentumTransaction {
            MomentumTransaction::new(Momentum::default(), Patch::new())
        }
        fn get_spork_address(&self) -> Option<Address> {
            None
        }
    }

    impl MomentumStoreTrait for StubBackfillMomentumStore {
        fn identifier(&self) -> HashHeight {
            HashHeight::ZERO
        }
        fn get_frontier_momentum(&self) -> Result<Option<Momentum>, ChainError> {
            Ok(None)
        }
        fn get_momentum_by_hash(&self, _: Hash) -> Result<Option<Momentum>, ChainError> {
            Ok(None)
        }
        fn get_momentum_by_height(&self, height: u64) -> Result<Option<Momentum>, ChainError> {
            Ok(self.momentums.get(&height).cloned())
        }
        fn get_account_block(&self, _: AccountHeader) -> Result<Option<AccountBlock>, ChainError> {
            Ok(None)
        }
        fn get_frontier_account_block(
            &self,
            _: Address,
        ) -> Result<Option<AccountBlock>, ChainError> {
            Ok(None)
        }
        fn get_account_block_by_hash(&self, _: Hash) -> Result<Option<AccountBlock>, ChainError> {
            Ok(None)
        }
        fn get_account_block_by_height(
            &self,
            _: Address,
            _: u64,
        ) -> Result<Option<AccountBlock>, ChainError> {
            Ok(None)
        }
        fn get_account_blocks_by_height(
            &self,
            _: Address,
            _: u64,
            _: u64,
        ) -> Result<Vec<AccountBlock>, ChainError> {
            Ok(Vec::new())
        }
        fn get_momentums_by_hash(
            &self,
            _: Hash,
            _: bool,
            _: u64,
        ) -> Result<Vec<Momentum>, ChainError> {
            Ok(Vec::new())
        }
        fn get_momentums_by_height(
            &self,
            _: u64,
            _: bool,
            _: u64,
        ) -> Result<Vec<Momentum>, ChainError> {
            Ok(Vec::new())
        }
        fn get_momentum_before_time(&self, _: SystemTime) -> Result<Option<Momentum>, ChainError> {
            Ok(None)
        }
        fn prefetch_momentum(&self, m: &Momentum) -> Result<DetailedMomentum, ChainError> {
            self.detailed
                .get(&m.height)
                .cloned()
                .ok_or_else(|| ChainError::Other(format!("missing detailed at {}", m.height)))
        }
        fn get_block_which_receives(&self, _: Hash) -> Result<Option<AccountBlock>, ChainError> {
            Ok(None)
        }
        fn get_block_confirmation_height(&self, _: Hash) -> Result<u64, ChainError> {
            Ok(0)
        }
        fn get_all_defined_sporks(&self) -> Result<Vec<Spork>, ChainError> {
            Ok(Vec::new())
        }
        fn get_active_pillars(&self) -> Result<Vec<PillarInfo>, ChainError> {
            Ok(Vec::new())
        }
        fn is_spork_active(&self, _: &ImplementedSpork) -> Result<bool, ChainError> {
            Ok(false)
        }
        fn get_stake_beneficial_amount(&self, _: Address) -> Result<BigInt, ChainError> {
            Ok(BigInt::ZERO)
        }
        fn get_plasma_variables(&self) -> Result<PlasmaVariables, ChainError> {
            Ok(PlasmaVariables::default())
        }
        fn get_token_info_by_ts(&self, _: ZenonTokenStandard) -> Result<TokenInfo, ChainError> {
            Err(ChainError::Other("unused".into()))
        }
        fn compute_pillar_delegations(&self) -> Result<Vec<PillarDelegationDetail>, ChainError> {
            Ok(Vec::new())
        }
        fn get_account_store(&self, addr: Address) -> Arc<dyn Account> {
            crate::account::new_account_store(addr, new_mem_db())
        }
        fn get_account_db(&self, _: Address) -> Arc<dyn Db> {
            new_mem_db()
        }
        fn get_account_mailbox(&self, addr: Address) -> Arc<dyn AccountMailbox> {
            crate::account::mailbox::new_account_mailbox(addr, new_mem_db())
        }
        fn snapshot(&self) -> Arc<dyn MomentumStoreTrait> {
            Arc::new(StubBackfillMomentumStore {
                momentums: self.momentums.clone(),
                detailed: self.detailed.clone(),
            })
        }
        fn changes(&self) -> Result<Patch, ChainError> {
            Ok(Patch::new())
        }
        fn add_account_block_transaction(
            &self,
            _: AccountHeader,
            _: Option<&Patch>,
        ) -> Result<(), ChainError> {
            Ok(())
        }
    }

    fn build_backfill_fixture(
        total_heights: u64,
        beneficiary: Address,
    ) -> (StubBackfillChainManager, StubBackfillMomentumStore) {
        let mut momentums = HashMap::new();
        let mut detailed = HashMap::new();
        let mut patches = HashMap::new();

        let fused_key = join_bytes(&[
            ACCOUNT_STORE_PREFIX,
            PLASMA_CONTRACT.bytes(),
            STORAGE_KEY_PREFIX,
            &FUSED_AMOUNT_KEY_PREFIX,
            beneficiary.bytes(),
        ]);

        let mut frontier_id = HashHeight::ZERO;
        for h in 1..=total_heights {
            let hash = Hash::new(format!("momentum-{h}").as_bytes());
            let m = Momentum {
                height: h,
                hash,
                ..Default::default()
            };
            frontier_id = m.identifier();
            momentums.insert(h, m.clone());

            let mut patch = Patch::new();
            let mut blocks = Vec::new();
            if h % 50 == 0 || h > total_heights.saturating_sub(5) {
                let amount = BigInt::from(h * 100);
                patch.put(&fused_key, &amount.to_bytes_be().1);
                blocks.push(AccountBlock {
                    address: PLASMA_CONTRACT,
                    momentum_acknowledged: HashHeight::new(Hash::ZERO, h - 1),
                    ..Default::default()
                });
            }
            detailed.insert(h, DetailedMomentum::new(m, blocks));
            patches.insert(frontier_id, patch);
        }

        let frontier_db = new_mem_db();
        if total_heights > 0 {
            set_frontier(&*frontier_db, frontier_id, &[]).unwrap();
        }
        (
            StubBackfillChainManager {
                frontier: frontier_db,
                patches,
            },
            StubBackfillMomentumStore {
                momentums,
                detailed,
            },
        )
    }

    #[test]
    fn chain_cache_init_backfill_compacts_once_outside_changes_lock() {
        let dir = tempfile::tempdir().unwrap();
        let inner = CacheDbManager::open(dir.path()).unwrap();
        let mgr = CountingCacheManager::new(Arc::clone(&inner) as Arc<dyn CacheManager>);
        let c = new_chain_cache(Arc::clone(&mgr) as Arc<dyn CacheManager>);

        let c_reader = Arc::clone(&c);
        let reader_height = Arc::new(Mutex::new(None::<u64>));
        let rh_c = Arc::clone(&reader_height);
        *mgr.on_compact.lock() = Some(Box::new(move || {
            let c_inner = Arc::clone(&c_reader);
            let (tx, rx) = mpsc::channel();
            let handle = thread::spawn(move || {
                let h = c_inner
                    .get_frontier_cache_store()
                    .map_or(0, |fs| fs.identifier().height);
                let _ = tx.send(h);
            });
            let got = rx
                .recv_timeout(Duration::from_secs(5))
                .expect("GetFrontierCacheStore blocked while Init ran manager.compact()");
            handle.join().unwrap();
            *rh_c.lock() = Some(got);
        }));

        const TOTAL_HEIGHTS: u64 = 250;
        let beneficiary = Address::parse("z1qqjnwjjpnue8xmmpanz6csze6tcmtzzdtfsww7").unwrap();
        let (chain_mgr, mom_store) = build_backfill_fixture(TOTAL_HEIGHTS, beneficiary);

        let saver = CaptureSubscriber::default();
        tracing::subscriber::with_default(saver.clone(), || {
            c.init(&chain_mgr, Some(&mom_store)).unwrap();
        });

        assert_eq!(mgr.add_calls.load(Ordering::SeqCst), TOTAL_HEIGHTS as i32);
        assert_eq!(mgr.compact_calls.load(Ordering::SeqCst), 1);
        assert_eq!(*reader_height.lock(), Some(TOTAL_HEIGHTS));

        let info_lines = saver.info_count.load(Ordering::SeqCst);
        assert!(
            info_lines <= 2,
            "expected summary-only info logs, got {info_lines}"
        );

        // Verify frontier and historical fused-amount values after backfill + compaction.
        let frontier = c.get_frontier_cache_store().unwrap();
        assert_eq!(
            frontier.identifier(),
            mom_store.momentums[&TOTAL_HEIGHTS].identifier()
        );
        assert_eq!(
            frontier.get_stake_beneficial_amount(beneficiary).unwrap(),
            BigInt::from(TOTAL_HEIGHTS * 100)
        );
        assert_eq!(
            c.get_cache_store(mom_store.momentums[&100].identifier())
                .unwrap()
                .get_stake_beneficial_amount(beneficiary)
                .unwrap(),
            BigInt::from(100 * 100u64)
        );

        // Re-running Init when caught up must not replay or compact.
        c.init(&chain_mgr, Some(&mom_store)).unwrap();
        assert_eq!(mgr.add_calls.load(Ordering::SeqCst), TOTAL_HEIGHTS as i32);
        assert_eq!(mgr.compact_calls.load(Ordering::SeqCst), 1);

        // Rollback across compacted state still restores prior height and value.
        let guard = InsertGuard::standalone("test");
        let target = mom_store.momentums[&247].identifier();
        c.rollback_cache_to(&guard, target).unwrap();
        assert_eq!(c.get_frontier_cache_store().unwrap().identifier(), target);
        assert_eq!(
            c.get_frontier_cache_store()
                .unwrap()
                .get_stake_beneficial_amount(beneficiary)
                .unwrap(),
            BigInt::from(247 * 100u64)
        );

        inner.stop().unwrap();
    }

    #[test]
    fn chain_cache_init_already_caught_up_and_compact_error_and_update_logs() {
        let beneficiary = Address::parse("z1qqjnwjjpnue8xmmpanz6csze6tcmtzzdtfsww7").unwrap();
        let guard = InsertGuard::standalone("test");

        // Already caught up -> 0 compactions.
        {
            let dir = tempfile::tempdir().unwrap();
            let inner = CacheDbManager::open(dir.path()).unwrap();
            let mgr = CountingCacheManager::new(Arc::clone(&inner) as Arc<dyn CacheManager>);
            let c = new_chain_cache(Arc::clone(&mgr) as Arc<dyn CacheManager>);
            let (chain_mgr, mom_store) = build_backfill_fixture(10, beneficiary);
            for h in 1..=10 {
                let d = &mom_store.detailed[&h];
                let patch = chain_mgr.get_patch(d.momentum.identifier());
                c.update_cache(&guard, d, patch.as_ref()).unwrap();
            }
            assert_eq!(mgr.compact_calls.load(Ordering::SeqCst), 0);
            c.init(&chain_mgr, Some(&mom_store)).unwrap();
            assert_eq!(mgr.compact_calls.load(Ordering::SeqCst), 0);
            inner.stop().unwrap();
        }

        // Compact error propagates and emits 1 error log.
        {
            let dir = tempfile::tempdir().unwrap();
            let inner = CacheDbManager::open(dir.path()).unwrap();
            let mgr = Arc::new(CountingCacheManager {
                inner: Arc::clone(&inner) as Arc<dyn CacheManager>,
                add_calls: AtomicI32::new(0),
                compact_calls: AtomicI32::new(0),
                compact_err: Some("compaction disk failure".into()),
                on_compact: Mutex::new(None),
            });
            let c = new_chain_cache(Arc::clone(&mgr) as Arc<dyn CacheManager>);
            let (chain_mgr, mom_store) = build_backfill_fixture(5, beneficiary);

            let saver = CaptureSubscriber::default();
            let err = tracing::subscriber::with_default(saver.clone(), || {
                c.init(&chain_mgr, Some(&mom_store)).unwrap_err()
            });
            assert!(err.to_string().contains("compaction disk failure"));
            assert_eq!(mgr.compact_calls.load(Ordering::SeqCst), 1);
            let err_lines = saver.error_count.load(Ordering::SeqCst);
            assert_eq!(err_lines, 1);
            inner.stop().unwrap();
        }

        // UpdateCache across 210 heights does not compact and logs info per call.
        {
            let dir = tempfile::tempdir().unwrap();
            let inner = CacheDbManager::open(dir.path()).unwrap();
            let mgr = CountingCacheManager::new(Arc::clone(&inner) as Arc<dyn CacheManager>);
            let c = new_chain_cache(Arc::clone(&mgr) as Arc<dyn CacheManager>);
            let (chain_mgr, mom_store) = build_backfill_fixture(210, beneficiary);

            let saver = CaptureSubscriber::default();
            tracing::subscriber::with_default(saver.clone(), || {
                for h in 1..=210 {
                    let d = &mom_store.detailed[&h];
                    let patch = chain_mgr.get_patch(d.momentum.identifier());
                    c.update_cache(&guard, d, patch.as_ref()).unwrap();
                }
            });
            assert_eq!(mgr.compact_calls.load(Ordering::SeqCst), 0);
            let info_lines = saver.info_count.load(Ordering::SeqCst);
            assert_eq!(info_lines, 210);
            assert_eq!(
                c.get_frontier_cache_store().unwrap().identifier(),
                mom_store.momentums[&210].identifier()
            );
            inner.stop().unwrap();
        }
    }
}
