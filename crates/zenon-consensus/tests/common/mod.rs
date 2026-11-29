//! Shared test harness mocks for `zenon-consensus` integration tests.
//!
//! Provides composable in-memory [`store::Momentum`] and [`Chain`] test doubles with a real
//! [`MomentumEventHub`] and real [`AccountPoolImpl`] (zero `todo!()` / `unimplemented!()`).

#![allow(dead_code)]

use std::collections::HashMap;
use std::sync::atomic::{AtomicIsize, Ordering};
use std::sync::Arc;
use std::time::SystemTime;

use num_bigint::BigInt;
use parking_lot::RwLock;
use zenon_abi::definition::{PillarInfo, PlasmaVariables, Spork, TokenInfo};
use zenon_chain::account::mailbox::new_account_mailbox;
use zenon_chain::account::new_account_store;
use zenon_chain::account_pool::{new_account_pool, AccountPoolImpl, Stable, UncommittedSnapshot};
use zenon_chain::cache::storage::{CacheManager, CacheStorageError};
use zenon_chain::store::{Account, AccountMailbox, Cache, Genesis, Momentum as MomentumStore};
use zenon_chain::{
    new_chain, AccountPool, Chain, ChainCache, ChainDb, ChainError, ChainImpl, InsertGuard,
    MomentumEventHub, MomentumEventListener, MomentumEventManager, MomentumPool, RemovedMomentum,
};
use zenon_common::db::{new_mem_db, new_mem_db_manager, Db, Patch};
use zenon_common::types::{
    AccountHeader, Address, Hash, HashHeight, ImplementedSpork, PillarDelegationDetail,
    ZenonTokenStandard,
};
use zenon_nom::{
    AccountBlock, AccountBlockTransaction, DetailedMomentum, Momentum, MomentumTransaction,
};

/// Immutable snapshot [`MomentumStore`] backed by an in-memory momentum slice and optional
/// per-store pillar delegations.
pub struct InMemoryMomentumStore {
    pub momentums: Vec<Momentum>,
    pub delegations: Vec<PillarDelegationDetail>,
    pub drop_range: bool,
}

impl InMemoryMomentumStore {
    pub fn new(momentums: Vec<Momentum>, delegations: Vec<PillarDelegationDetail>) -> Arc<Self> {
        Arc::new(Self {
            momentums,
            delegations,
            drop_range: false,
        })
    }

    pub fn with_drop_range(mut momentums: Vec<Momentum>, drop_range: bool) -> Arc<Self> {
        for m in &mut momentums {
            m.ensure_cache();
        }
        Arc::new(Self {
            momentums,
            delegations: Vec::new(),
            drop_range,
        })
    }
}

impl Genesis for InMemoryMomentumStore {
    fn chain_identifier(&self) -> u64 {
        1
    }

    fn is_genesis_momentum(&self, hash: Hash) -> bool {
        self.momentums
            .first()
            .map(|m| m.hash == hash)
            .unwrap_or(false)
    }

    fn get_genesis_momentum(&self) -> Momentum {
        self.momentums.first().cloned().unwrap_or_default()
    }

    fn get_genesis_transaction(&self) -> MomentumTransaction {
        MomentumTransaction::new(self.get_genesis_momentum(), Patch::new())
    }

    fn get_spork_address(&self) -> Option<Address> {
        None
    }
}

impl MomentumStore for InMemoryMomentumStore {
    fn identifier(&self) -> HashHeight {
        self.momentums
            .last()
            .map(Momentum::identifier)
            .unwrap_or(HashHeight::ZERO)
    }

    fn get_frontier_momentum(&self) -> Result<Option<Momentum>, ChainError> {
        Ok(self.momentums.last().cloned())
    }

    fn get_momentum_by_hash(&self, hash: Hash) -> Result<Option<Momentum>, ChainError> {
        Ok(self.momentums.iter().find(|m| m.hash == hash).cloned())
    }

    fn get_momentum_by_height(&self, height: u64) -> Result<Option<Momentum>, ChainError> {
        Ok(self.momentums.iter().find(|m| m.height == height).cloned())
    }

    fn get_account_block(
        &self,
        _header: AccountHeader,
    ) -> Result<Option<AccountBlock>, ChainError> {
        Ok(None)
    }

    fn get_frontier_account_block(
        &self,
        _address: Address,
    ) -> Result<Option<AccountBlock>, ChainError> {
        Ok(None)
    }

    fn get_account_block_by_hash(&self, _hash: Hash) -> Result<Option<AccountBlock>, ChainError> {
        Ok(None)
    }

    fn get_account_block_by_height(
        &self,
        _address: Address,
        _height: u64,
    ) -> Result<Option<AccountBlock>, ChainError> {
        Ok(None)
    }

    fn get_account_blocks_by_height(
        &self,
        _address: Address,
        _height: u64,
        _count: u64,
    ) -> Result<Vec<AccountBlock>, ChainError> {
        Ok(Vec::new())
    }

    fn get_momentums_by_hash(
        &self,
        block_hash: Hash,
        higher: bool,
        count: u64,
    ) -> Result<Vec<Momentum>, ChainError> {
        let Some(m) = self.momentums.iter().find(|m| m.hash == block_hash) else {
            return Ok(Vec::new());
        };
        self.get_momentums_by_height(m.height, higher, count)
    }

    fn get_momentums_by_height(
        &self,
        height: u64,
        higher: bool,
        count: u64,
    ) -> Result<Vec<Momentum>, ChainError> {
        if self.drop_range {
            return Ok(Vec::new());
        }
        if !higher {
            let mut out: Vec<Momentum> = self
                .momentums
                .iter()
                .filter(|m| m.height <= height)
                .rev()
                .take(count as usize)
                .cloned()
                .collect();
            out.reverse();
            return Ok(out);
        }
        let mut out = Vec::new();
        for h in height..height.saturating_add(count) {
            if let Some(m) = self.momentums.iter().find(|m| m.height == h) {
                out.push(m.clone());
            }
        }
        Ok(out)
    }

    fn get_momentum_before_time(
        &self,
        timestamp: SystemTime,
    ) -> Result<Option<Momentum>, ChainError> {
        let mut best: Option<&Momentum> = None;
        for m in &self.momentums {
            if m.timestamp_time() < timestamp {
                best = Some(m);
            }
        }
        Ok(best.cloned())
    }

    fn prefetch_momentum(&self, momentum: &Momentum) -> Result<DetailedMomentum, ChainError> {
        Ok(DetailedMomentum::new(momentum.clone(), Vec::new()))
    }

    fn get_block_which_receives(&self, _hash: Hash) -> Result<Option<AccountBlock>, ChainError> {
        Ok(None)
    }

    fn get_block_confirmation_height(&self, _hash: Hash) -> Result<u64, ChainError> {
        Ok(0)
    }

    fn get_all_defined_sporks(&self) -> Result<Vec<Spork>, ChainError> {
        Ok(Vec::new())
    }

    fn get_active_pillars(&self) -> Result<Vec<PillarInfo>, ChainError> {
        Ok(Vec::new())
    }

    fn is_spork_active(&self, _implemented: &ImplementedSpork) -> Result<bool, ChainError> {
        Ok(false)
    }

    fn get_stake_beneficial_amount(&self, _addr: Address) -> Result<BigInt, ChainError> {
        Ok(BigInt::ZERO)
    }

    fn get_plasma_variables(&self) -> Result<PlasmaVariables, ChainError> {
        Ok(PlasmaVariables::default())
    }

    fn get_token_info_by_ts(&self, _ts: ZenonTokenStandard) -> Result<TokenInfo, ChainError> {
        Err(ChainError::Other("token not found".to_string()))
    }

    fn compute_pillar_delegations(&self) -> Result<Vec<PillarDelegationDetail>, ChainError> {
        Ok(self.delegations.clone())
    }

    fn get_account_store(&self, address: Address) -> Arc<dyn Account> {
        new_account_store(address, new_mem_db())
    }

    fn get_account_db(&self, _address: Address) -> Arc<dyn Db> {
        new_mem_db()
    }

    fn get_account_mailbox(&self, address: Address) -> Arc<dyn AccountMailbox> {
        new_account_mailbox(address, new_mem_db())
    }

    fn snapshot(&self) -> Arc<dyn MomentumStore> {
        Arc::new(Self {
            momentums: self.momentums.clone(),
            delegations: self.delegations.clone(),
            drop_range: self.drop_range,
        })
    }

    fn changes(&self) -> Result<Patch, ChainError> {
        Ok(Patch::new())
    }

    fn add_account_block_transaction(
        &self,
        _header: AccountHeader,
        _patch: Option<&Patch>,
    ) -> Result<(), ChainError> {
        Ok(())
    }
}

struct MockStable {
    live: Arc<RwLock<Option<Arc<dyn MomentumStore>>>>,
}

impl Stable for MockStable {
    fn get_stable_account_db(&self, _address: Address) -> Arc<dyn Db> {
        new_mem_db()
    }

    fn get_frontier_momentum_store(&self) -> Option<Arc<dyn MomentumStore>> {
        self.live.read().clone()
    }
}

struct NoopCacheManager;

impl CacheManager for NoopCacheManager {
    fn db(&self) -> Option<Arc<dyn Db>> {
        None
    }

    fn add(&self, _identifier: HashHeight, _patch: Patch) -> Result<(), CacheStorageError> {
        Ok(())
    }

    fn pop(&self) -> Result<(), CacheStorageError> {
        Ok(())
    }

    fn compact(&self) -> Result<(), CacheStorageError> {
        Ok(())
    }

    fn stop(&self) -> Result<(), CacheStorageError> {
        Ok(())
    }
}

/// Configurable in-memory [`Chain`] test double with live-frontier switching, fixed historical
/// store lookup by [`HashHeight`], and a real [`MomentumEventHub`].
pub struct MockChain {
    genesis: Momentum,
    live: Arc<RwLock<Option<Arc<dyn MomentumStore>>>>,
    by_identifier: RwLock<HashMap<HashHeight, Arc<dyn MomentumStore>>>,
    events: Arc<MomentumEventHub>,
    registered_listeners: AtomicIsize,
    account_pool: Arc<AccountPoolImpl>,
    insert_chain: Arc<ChainImpl>,
}

impl MockChain {
    pub fn new(genesis: Momentum, live: Option<Arc<dyn MomentumStore>>) -> Arc<Self> {
        let live_lock = Arc::new(RwLock::new(live));
        let stable: Arc<dyn Stable> = Arc::new(MockStable {
            live: Arc::clone(&live_lock),
        });
        let insert_chain = new_chain(
            ChainDb::from_mem(new_mem_db_manager(new_mem_db())),
            Arc::new(NoopCacheManager),
            None,
        );
        Arc::new(Self {
            genesis,
            live: live_lock,
            by_identifier: RwLock::new(HashMap::new()),
            events: Arc::new(MomentumEventHub::new()),
            registered_listeners: AtomicIsize::new(0),
            account_pool: new_account_pool(stable),
            insert_chain,
        })
    }

    pub fn registered_listener_count(&self) -> isize {
        self.registered_listeners.load(Ordering::Acquire)
    }

    pub fn set_live(&self, store: Option<Arc<dyn MomentumStore>>) {
        *self.live.write() = store;
    }

    pub fn put_store(&self, id: HashHeight, store: Arc<dyn MomentumStore>) {
        self.by_identifier.write().insert(id, store);
    }

    pub fn broadcast_insert(&self, detailed: &DetailedMomentum) {
        self.events.broadcast_insert_momentum(detailed);
    }

    pub fn broadcast_delete(&self, detailed: &DetailedMomentum) {
        self.events.broadcast_delete_momentum(detailed);
    }
}

impl Genesis for MockChain {
    fn chain_identifier(&self) -> u64 {
        1
    }

    fn is_genesis_momentum(&self, hash: Hash) -> bool {
        self.genesis.hash == hash
    }

    fn get_genesis_momentum(&self) -> Momentum {
        self.genesis.clone()
    }

    fn get_genesis_transaction(&self) -> MomentumTransaction {
        MomentumTransaction::new(self.genesis.clone(), Patch::new())
    }

    fn get_spork_address(&self) -> Option<Address> {
        None
    }
}

impl MomentumEventManager for MockChain {
    fn register(&self, listener: Arc<dyn MomentumEventListener>) {
        self.events.register(listener);
        self.registered_listeners.fetch_add(1, Ordering::AcqRel);
    }

    fn unregister(&self, listener: &Arc<dyn MomentumEventListener>) {
        self.events.unregister(listener);
        self.registered_listeners.fetch_sub(1, Ordering::AcqRel);
    }
}

impl MomentumPool for MockChain {
    fn capture_branch_above(
        &self,
        _insert_guard: &InsertGuard<'_>,
        _identifier: HashHeight,
    ) -> Result<Vec<RemovedMomentum>, ChainError> {
        Ok(Vec::new())
    }

    fn add_momentum_transaction(
        &self,
        _insert_guard: &InsertGuard<'_>,
        _transaction: MomentumTransaction,
    ) -> Result<(), ChainError> {
        Ok(())
    }

    fn rollback_to(
        &self,
        _insert_guard: &InsertGuard<'_>,
        _identifier: HashHeight,
    ) -> Result<(), ChainError> {
        Ok(())
    }

    fn get_frontier_momentum_store(&self) -> Option<Arc<dyn MomentumStore>> {
        self.live.read().clone()
    }

    fn get_momentum_store(&self, identifier: HashHeight) -> Option<Arc<dyn MomentumStore>> {
        self.by_identifier.read().get(&identifier).cloned()
    }
}

impl AccountPool for MockChain {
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
    ) -> Option<Arc<dyn Account>> {
        self.account_pool.get_account_store(address, identifier)
    }

    fn get_frontier_account_store(&self, address: Address) -> Arc<dyn Account> {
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

impl ChainCache for MockChain {
    fn update_cache(
        &self,
        _insert_guard: &InsertGuard<'_>,
        _detailed: &DetailedMomentum,
        _changes: Option<&Patch>,
    ) -> Result<(), ChainError> {
        Ok(())
    }

    fn rollback_cache_to(
        &self,
        _insert_guard: &InsertGuard<'_>,
        _identifier: HashHeight,
    ) -> Result<(), ChainError> {
        Ok(())
    }

    fn get_cache_store(&self, _identifier: HashHeight) -> Option<Arc<dyn Cache>> {
        None
    }

    fn get_frontier_cache_store(&self) -> Option<Arc<dyn Cache>> {
        None
    }
}

impl Chain for MockChain {
    fn init(&self) -> Result<(), ChainError> {
        Ok(())
    }

    fn start(&self) -> Result<(), ChainError> {
        Ok(())
    }

    fn stop(&self) -> Result<(), ChainError> {
        Ok(())
    }

    fn acquire_insert(&self, reason: &str) -> InsertGuard<'_> {
        self.insert_chain.acquire_insert(reason)
    }
}
