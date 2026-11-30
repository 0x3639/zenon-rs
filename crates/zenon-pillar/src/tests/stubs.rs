//! Minimal trait doubles for `pillar` unit tests.

use std::sync::Arc;
use std::time::SystemTime;

use num_bigint::BigInt;
use parking_lot::Mutex;
use zenon_abi::definition::{PillarInfo, PlasmaVariables, Spork, TokenInfo};
use zenon_chain::account::mailbox::new_account_mailbox;
use zenon_chain::account::new_account_store;
use zenon_chain::store::{Account, AccountMailbox, Cache, Genesis, Momentum as MomentumStore};
use zenon_chain::{
    AccountPool, Chain, ChainCache, ChainError, InsertGuard, MomentumEventListener,
    MomentumEventManager, MomentumPool, RemovedMomentum, UncommittedSnapshot,
};
use zenon_common::db::{new_mem_db, Db, Patch};
use zenon_common::types::{
    AccountHeader, Address, Hash, HashHeight, ImplementedSpork, PillarDelegationDetail,
    ZenonTokenStandard,
};
use zenon_consensus::api::PillarReader;
use zenon_consensus::{Consensus, ConsensusError, ConsensusVerifier, EventListener, EventManager};
use zenon_nom::{
    AccountBlock, AccountBlockTransaction, DetailedMomentum, Momentum, MomentumTransaction,
};
use zenon_protocol::{Broadcaster, SyncInfo, SyncState};

/// Minimal `Broadcaster` stub whose `ready_to_produce` is configurable and whose `sync_info`
/// deliberately reports `Syncing` (`gateBroadcaster` from `manager_gate_test.go`).
pub(crate) struct GateBroadcaster {
    pub(crate) ready: bool,
}

impl Broadcaster for GateBroadcaster {
    fn sync_info(&self) -> SyncInfo {
        // Telemetry deliberately disagrees with the gate: production follows
        // ReadyToProduce, not the reported state.
        SyncInfo {
            state: SyncState::Syncing,
            current_height: 1,
            target_height: 2,
        }
    }

    fn ready_to_produce(&self) -> bool {
        self.ready
    }

    fn create_momentum(&self, _transaction: MomentumTransaction, _detailed: DetailedMomentum) {}

    fn create_account_block(
        &self,
        _transaction: AccountBlockTransaction,
    ) -> Result<(), ChainError> {
        Ok(())
    }
}

/// Minimal `store::Momentum` stub with configurable `identifier`, `account_db` (for spork
/// contract storage), and `get_momentum_by_height` callback.
pub(crate) struct StubMomentumStore {
    pub(crate) identifier: HashHeight,
    pub(crate) account_db: Arc<dyn Db>,
    pub(crate) momentum_hash_fn: Option<Arc<dyn Fn(u64) -> Hash + Send + Sync>>,
}

impl StubMomentumStore {
    pub(crate) fn with_id(identifier: HashHeight) -> Self {
        Self {
            identifier,
            account_db: new_mem_db(),
            momentum_hash_fn: None,
        }
    }
}

impl Genesis for StubMomentumStore {
    fn chain_identifier(&self) -> u64 {
        1
    }
    fn is_genesis_momentum(&self, _hash: Hash) -> bool {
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

impl MomentumStore for StubMomentumStore {
    fn identifier(&self) -> HashHeight {
        self.identifier
    }
    fn get_frontier_momentum(&self) -> Result<Option<Momentum>, ChainError> {
        Ok(None)
    }
    fn get_momentum_by_hash(&self, _hash: Hash) -> Result<Option<Momentum>, ChainError> {
        Ok(None)
    }
    fn get_momentum_by_height(&self, height: u64) -> Result<Option<Momentum>, ChainError> {
        if let Some(f) = &self.momentum_hash_fn {
            return Ok(Some(Momentum {
                hash: f(height),
                height,
                ..Default::default()
            }));
        }
        Ok(None)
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
        _hash: Hash,
        _lower: bool,
        _count: u64,
    ) -> Result<Vec<Momentum>, ChainError> {
        Ok(Vec::new())
    }
    fn get_momentums_by_height(
        &self,
        _height: u64,
        _lower: bool,
        _count: u64,
    ) -> Result<Vec<Momentum>, ChainError> {
        Ok(Vec::new())
    }
    fn get_momentum_before_time(&self, _time: SystemTime) -> Result<Option<Momentum>, ChainError> {
        Ok(None)
    }
    fn prefetch_momentum(&self, m: &Momentum) -> Result<DetailedMomentum, ChainError> {
        Ok(DetailedMomentum::new(m.clone(), Vec::new()))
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
        Err(ChainError::Other("stub token info".into()))
    }
    fn compute_pillar_delegations(&self) -> Result<Vec<PillarDelegationDetail>, ChainError> {
        Ok(Vec::new())
    }
    fn get_account_store(&self, address: Address) -> Arc<dyn Account> {
        new_account_store(address, Arc::clone(&self.account_db))
    }
    fn get_account_db(&self, _address: Address) -> Arc<dyn Db> {
        Arc::clone(&self.account_db)
    }
    fn get_account_mailbox(&self, address: Address) -> Arc<dyn AccountMailbox> {
        new_account_mailbox(address, new_mem_db())
    }
    fn snapshot(&self) -> Arc<dyn MomentumStore> {
        Arc::new(StubMomentumStore {
            identifier: self.identifier,
            account_db: self.account_db.snapshot(),
            momentum_hash_fn: self.momentum_hash_fn.clone(),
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

/// Configurable `Chain` stub for `worker_updater_test` and `manager_gate_test`.
pub(crate) struct StubChain {
    pub(crate) asked_account_stores: Mutex<Vec<HashHeight>>,
    pub(crate) frontier_account: Option<Arc<dyn Account>>,
}

impl StubChain {
    pub(crate) fn new() -> Self {
        Self {
            asked_account_stores: Mutex::new(Vec::new()),
            frontier_account: None,
        }
    }

    pub(crate) fn with_frontier(frontier: Arc<dyn Account>) -> Self {
        Self {
            asked_account_stores: Mutex::new(Vec::new()),
            frontier_account: Some(frontier),
        }
    }
}

impl Genesis for StubChain {
    fn chain_identifier(&self) -> u64 {
        1
    }
    fn is_genesis_momentum(&self, _hash: Hash) -> bool {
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

impl MomentumEventManager for StubChain {
    fn register(&self, _listener: Arc<dyn MomentumEventListener>) {}
    fn unregister(&self, _listener: &Arc<dyn MomentumEventListener>) {}
}

impl MomentumPool for StubChain {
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
        None
    }
    fn get_momentum_store(&self, _identifier: HashHeight) -> Option<Arc<dyn MomentumStore>> {
        None
    }
}

impl AccountPool for StubChain {
    fn add_account_block_transaction(
        &self,
        _insert_guard: &InsertGuard<'_>,
        _transaction: AccountBlockTransaction,
    ) -> Result<(), ChainError> {
        Ok(())
    }
    fn force_add_account_block_transaction(
        &self,
        _insert_guard: &InsertGuard<'_>,
        _transaction: AccountBlockTransaction,
    ) -> Result<(), ChainError> {
        Ok(())
    }
    fn get_patch(&self, _address: Address, _identifier: HashHeight) -> Option<Patch> {
        None
    }
    fn get_account_store(
        &self,
        _address: Address,
        identifier: HashHeight,
    ) -> Option<Arc<dyn Account>> {
        self.asked_account_stores.lock().push(identifier);
        None
    }
    fn get_frontier_account_store(&self, address: Address) -> Arc<dyn Account> {
        self.frontier_account
            .clone()
            .unwrap_or_else(|| new_account_store(address, new_mem_db()))
    }
    fn get_new_momentum_content(&self) -> Vec<AccountBlock> {
        Vec::new()
    }
    fn get_all_uncommitted_account_blocks(&self) -> Vec<AccountBlock> {
        Vec::new()
    }
    fn get_uncommitted_account_blocks_by_address(&self, _address: Address) -> Vec<AccountBlock> {
        Vec::new()
    }
    fn snapshot_uncommitted(
        &self,
        _insert_guard: &InsertGuard<'_>,
        _addresses: &[Address],
    ) -> UncommittedSnapshot {
        unreachable!("StubChain::snapshot_uncommitted not expected in unit test")
    }
    fn restore_uncommitted(
        &self,
        _insert_guard: &InsertGuard<'_>,
        _snapshot: Option<UncommittedSnapshot>,
    ) -> Result<(), ChainError> {
        Ok(())
    }
}

impl ChainCache for StubChain {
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

impl Chain for StubChain {
    fn init(&self) -> Result<(), ChainError> {
        Ok(())
    }
    fn start(&self) -> Result<(), ChainError> {
        Ok(())
    }
    fn stop(&self) -> Result<(), ChainError> {
        Ok(())
    }
    fn acquire_insert(&self, _reason: &str) -> InsertGuard<'_> {
        unreachable!("StubChain::acquire_insert not expected in unit test")
    }
}

/// Minimal `Consensus` stub for manager lifecycle tests.
pub(crate) struct StubConsensus {
    pub(crate) registered: Mutex<Vec<Arc<dyn EventListener>>>,
}

impl StubConsensus {
    pub(crate) fn new() -> Self {
        Self {
            registered: Mutex::new(Vec::new()),
        }
    }
}

impl ConsensusVerifier for StubConsensus {
    fn verify_momentum_producer(&self, _momentum: &Momentum) -> Result<bool, ConsensusError> {
        Ok(true)
    }
    fn verify_momentum_producer_at(
        &self,
        _frontier: HashHeight,
        _momentum: &Momentum,
    ) -> Result<bool, ConsensusError> {
        Ok(true)
    }
}

impl EventManager for StubConsensus {
    fn register(&self, callback: Arc<dyn EventListener>) {
        self.registered.lock().push(callback);
    }
    fn unregister(&self, callback: &Arc<dyn EventListener>) {
        let mut regs = self.registered.lock();
        if let Some(pos) = regs.iter().position(|c| Arc::ptr_eq(c, callback)) {
            regs.remove(pos);
        }
    }
}

impl Consensus for StubConsensus {
    fn init(&self) -> Result<(), ConsensusError> {
        Ok(())
    }
    fn start(&self) -> Result<(), ConsensusError> {
        Ok(())
    }
    fn stop(&self) -> Result<(), ConsensusError> {
        Ok(())
    }
    fn get_momentum_producer(&self, _timestamp: SystemTime) -> Result<Address, ConsensusError> {
        Ok(Address::ZERO)
    }
    fn frontier_pillar_reader(&self) -> Arc<dyn PillarReader> {
        unreachable!("StubConsensus::frontier_pillar_reader not used")
    }
    fn fixed_pillar_reader(&self, _identifier: HashHeight) -> Arc<dyn PillarReader> {
        unreachable!("StubConsensus::fixed_pillar_reader not used")
    }
    fn fixed_pillar_reader_for_store(
        &self,
        _momentum_store: Option<Arc<dyn MomentumStore>>,
    ) -> Arc<dyn PillarReader> {
        unreachable!("StubConsensus::fixed_pillar_reader_for_store not used")
    }
}
