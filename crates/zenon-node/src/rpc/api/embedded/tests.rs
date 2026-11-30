//! 1:1 port of Go `rpc/api/embedded/*_test.go` (all 22 tests across 8 files):
//! - `accelerator_test.go` (1)
//! - `bridge_unmarshal_test.go` (2)
//! - `bridge_countdown_getter_test.go` (1)
//! - `bridge_request_paging_test.go` (3)
//! - `collection_work_test.go` (3)
//! - `input_bounds_test.go` (4)
//! - `page_offset_test.go` (3)
//! - `plasma_test.go` (5)

use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use num_bigint::BigInt;
use parking_lot::Mutex;
use zenon_abi::abi::AbiValue;
use zenon_abi::constants::{COST_PER_FUSION_UNIT, PILLAR_NAME_LENGTH_MAX, PROJECT_CREATION_AMOUNT};
use zenon_abi::definition::{
    encode_network_info, get_orchestrator_info_variable, get_unwrap_token_requests,
    get_wrap_token_requests, scan_unwrap_token_requests, scan_wrap_token_requests, LastEpochUpdate,
    NetworkInfo, OrchestratorInfo, Phase as DefPhase, PillarEpochHistory, PillarVote,
    PlasmaVariables, RewardDepositHistory, TokenInfo, TokenPair,
    UnwrapTokenRequest as DefUnwrapTokenRequest, VoteBreakdown,
    WrapTokenRequest as DefWrapTokenRequest, ABI_ACCELERATOR, ABI_SPORK, ACTIVE_STATUS,
    ADD_PHASE_METHOD_NAME, CREATE_PROJECT_METHOD_NAME, SPORK_ACTIVATE_METHOD_NAME,
    SPORK_CREATE_METHOD_NAME, VOTE_BY_PROD_ADDRESS_METHOD_NAME, VOTE_YES, VOTING_STATUS,
};
use zenon_abi::GoString;
use zenon_chain::account::new_account_store;
use zenon_chain::account_pool::UncommittedSnapshot;
use zenon_chain::momentum_pool::RemovedMomentum;
use zenon_chain::store::{Account, AccountMailbox, Cache, Genesis, Momentum as MomentumStore};
use zenon_chain::{
    AccountPool, Chain, ChainCache, ChainError, InsertGuard, MomentumEventListener,
    MomentumEventManager, MomentumPool,
};
use zenon_common::bytes::join_bytes;
use zenon_common::db::{new_mem_db, Db, DbError, Patch, StorageIterator};
use zenon_common::params::{ProtocolParams, SporkKind};
use zenon_common::types::{
    AccountHeader, Address, Hash, HashHeight, ImplementedSpork, PillarDelegationDetail,
    ZenonTokenStandard, ACCELERATOR_CONTRACT, BRIDGE_CONTRACT, HASH_SIZE, PILLAR_CONTRACT,
    PLASMA_CONTRACT, QSR_TOKEN_STANDARD, SPORK_CONTRACT, STAKE_CONTRACT, TOKEN_CONTRACT,
    ZERO_ADDRESS, ZNN_TOKEN_STANDARD,
};
use zenon_genesis::mock as g;
use zenon_nom::{
    AccountBlock, AccountBlockTransaction, DetailedMomentum, Momentum, MomentumTransaction,
    BLOCK_TYPE_USER_SEND,
};
use zenon_pow::dp::DynamicPlasma;
use zenon_vm::vm_context::AccountVmContext;

use crate::rpc::api::embedded::accelerator::{AcceleratorApi, Phase, Project, ProjectList};
use crate::rpc::api::embedded::bridge::{
    countdown_from, select_unsigned_wrap_requests, BridgeApi, UnwrapTokenRequest,
    UnwrapTokenRequestList, WrapTokenRequest, WrapTokenRequestList,
};
use crate::rpc::api::embedded::pillar::PillarApi;
use crate::rpc::api::embedded::plasma::{
    FusionEntry, FusionEntryList, GetRequiredParam, GetRequiredResult, PlasmaApi,
};
use crate::rpc::api::embedded::shared::{check_pillar_name, get_frontier_reward_by_page};
use crate::rpc::api::embedded::spork::SporkApi;
use crate::rpc::api::errors::{
    err_list_param_too_big, err_name_param_too_long, err_page_size_param_too_big,
};
use crate::rpc::api::ledger_types::ledger_token_info_to_rpc;
use crate::rpc::api::utils::{get_frontier_context, get_range, RPC_MAX_PAGE_SIZE};
use crate::rpc::server::RpcCallError;
use crate::zenon::mock::{
    new_mock_zenon, new_mock_zenon_with_custom_epoch_duration, new_mock_zenon_with_params,
    MockZenon, SKIP_VM_CHANGES,
};
use crate::zenon::Zenon;

// ---------------------------------------------------------------------------
// Synthetic chain / store overlays (mirrors Go requiredPoWQuoteChain & countingChain)
// ---------------------------------------------------------------------------

struct CountingDb {
    inner: Arc<dyn Db>,
    counter: Arc<dyn Fn() + Send + Sync>,
}

impl Db for CountingDb {
    fn get(&self, key: &[u8]) -> Result<Vec<u8>, DbError> {
        (self.counter)();
        self.inner.get(key)
    }
    fn has(&self, key: &[u8]) -> Result<bool, DbError> {
        self.inner.has(key)
    }
    fn put(&self, key: &[u8], value: &[u8]) -> Result<(), DbError> {
        self.inner.put(key, value)
    }
    fn delete(&self, key: &[u8]) -> Result<(), DbError> {
        self.inner.delete(key)
    }
    fn new_iterator(&self, prefix: &[u8]) -> Box<dyn StorageIterator> {
        (self.counter)();
        self.inner.new_iterator(prefix)
    }
    fn subset(&self, prefix: &[u8]) -> Arc<dyn Db> {
        self.inner.subset(prefix)
    }
    fn apply(&self, patch: &Patch) -> Result<(), DbError> {
        self.inner.apply(patch)
    }
    fn changes(&self) -> Result<Patch, DbError> {
        self.inner.changes()
    }
    fn snapshot(&self) -> Arc<dyn Db> {
        self.inner.snapshot()
    }
}

struct CountingAccount {
    inner: Arc<dyn Account>,
    storage: Arc<dyn Db>,
}

impl Account for CountingAccount {
    fn identifier(&self) -> HashHeight {
        self.inner.identifier()
    }
    fn address(&self) -> Address {
        self.inner.address()
    }
    fn storage(&self) -> Arc<dyn Db> {
        Arc::clone(&self.storage)
    }
    fn frontier(&self) -> Result<Option<AccountBlock>, ChainError> {
        self.inner.frontier()
    }
    fn by_hash(&self, hash: Hash) -> Result<Option<AccountBlock>, ChainError> {
        self.inner.by_hash(hash)
    }
    fn by_height(&self, height: u64) -> Result<Option<AccountBlock>, ChainError> {
        self.inner.by_height(height)
    }
    fn more_by_height(&self, height: u64, count: u64) -> Result<Vec<AccountBlock>, ChainError> {
        self.inner.more_by_height(height, count)
    }
    fn get_balance(&self, zts: ZenonTokenStandard) -> Result<BigInt, ChainError> {
        self.inner.get_balance(zts)
    }
    fn set_balance(&self, zts: ZenonTokenStandard, balance: &BigInt) -> Result<(), ChainError> {
        self.inner.set_balance(zts, balance)
    }
    fn get_balance_map(&self) -> Result<HashMap<ZenonTokenStandard, BigInt>, ChainError> {
        self.inner.get_balance_map()
    }
    fn get_chain_plasma(&self) -> Result<BigInt, ChainError> {
        self.inner.get_chain_plasma()
    }
    fn add_chain_plasma(&self, add: u64) -> Result<(), ChainError> {
        self.inner.add_chain_plasma(add)
    }
    fn mark_as_received(&self, hash: Hash) -> Result<(), ChainError> {
        self.inner.mark_as_received(hash)
    }
    fn is_received(&self, hash: Hash) -> bool {
        self.inner.is_received(hash)
    }
    fn sequencer_front(
        &self,
        mailbox: &dyn AccountMailbox,
    ) -> Result<Option<AccountHeader>, ChainError> {
        self.inner.sequencer_front(mailbox)
    }
    fn sequencer_pop_front(&self) {
        self.inner.sequencer_pop_front()
    }
    fn apply(&self, patch: &Patch) -> Result<(), ChainError> {
        self.inner.apply(patch)
    }
    fn snapshot(&self) -> Arc<dyn Account> {
        self.inner.snapshot()
    }
    fn changes(&self) -> Result<Patch, ChainError> {
        self.inner.changes()
    }
}

struct OverrideMomentumStore {
    inner: Arc<dyn MomentumStore>,
    frontier: Momentum,
}

impl Genesis for OverrideMomentumStore {
    fn get_genesis_momentum(&self) -> Momentum {
        self.inner.get_genesis_momentum()
    }
    fn is_genesis_momentum(&self, hash: Hash) -> bool {
        self.inner.is_genesis_momentum(hash)
    }
    fn get_genesis_transaction(&self) -> MomentumTransaction {
        self.inner.get_genesis_transaction()
    }
    fn get_spork_address(&self) -> Option<Address> {
        self.inner.get_spork_address()
    }
    fn chain_identifier(&self) -> u64 {
        self.inner.chain_identifier()
    }
}

impl MomentumStore for OverrideMomentumStore {
    fn identifier(&self) -> HashHeight {
        self.frontier.identifier()
    }
    fn get_frontier_momentum(&self) -> Result<Option<Momentum>, ChainError> {
        Ok(Some(self.frontier.clone()))
    }
    fn get_momentum_by_hash(&self, hash: Hash) -> Result<Option<Momentum>, ChainError> {
        self.inner.get_momentum_by_hash(hash)
    }
    fn get_momentum_by_height(&self, height: u64) -> Result<Option<Momentum>, ChainError> {
        self.inner.get_momentum_by_height(height)
    }
    fn get_account_block(&self, header: AccountHeader) -> Result<Option<AccountBlock>, ChainError> {
        self.inner.get_account_block(header)
    }
    fn get_frontier_account_block(
        &self,
        address: Address,
    ) -> Result<Option<AccountBlock>, ChainError> {
        self.inner.get_frontier_account_block(address)
    }
    fn get_account_block_by_hash(&self, hash: Hash) -> Result<Option<AccountBlock>, ChainError> {
        self.inner.get_account_block_by_hash(hash)
    }
    fn get_account_block_by_height(
        &self,
        address: Address,
        height: u64,
    ) -> Result<Option<AccountBlock>, ChainError> {
        self.inner.get_account_block_by_height(address, height)
    }
    fn get_account_blocks_by_height(
        &self,
        address: Address,
        height: u64,
        count: u64,
    ) -> Result<Vec<AccountBlock>, ChainError> {
        self.inner
            .get_account_blocks_by_height(address, height, count)
    }
    fn get_momentums_by_hash(
        &self,
        block_hash: Hash,
        higher: bool,
        count: u64,
    ) -> Result<Vec<Momentum>, ChainError> {
        self.inner.get_momentums_by_hash(block_hash, higher, count)
    }
    fn get_momentums_by_height(
        &self,
        height: u64,
        higher: bool,
        count: u64,
    ) -> Result<Vec<Momentum>, ChainError> {
        self.inner.get_momentums_by_height(height, higher, count)
    }
    fn get_momentum_before_time(
        &self,
        timestamp: SystemTime,
    ) -> Result<Option<Momentum>, ChainError> {
        self.inner.get_momentum_before_time(timestamp)
    }
    fn prefetch_momentum(&self, momentum: &Momentum) -> Result<DetailedMomentum, ChainError> {
        self.inner.prefetch_momentum(momentum)
    }
    fn get_block_which_receives(&self, hash: Hash) -> Result<Option<AccountBlock>, ChainError> {
        self.inner.get_block_which_receives(hash)
    }
    fn get_block_confirmation_height(&self, hash: Hash) -> Result<u64, ChainError> {
        self.inner.get_block_confirmation_height(hash)
    }
    fn get_all_defined_sporks(&self) -> Result<Vec<zenon_abi::definition::Spork>, ChainError> {
        self.inner.get_all_defined_sporks()
    }
    fn get_active_pillars(&self) -> Result<Vec<zenon_abi::definition::PillarInfo>, ChainError> {
        self.inner.get_active_pillars()
    }
    fn is_spork_active(&self, implemented: &ImplementedSpork) -> Result<bool, ChainError> {
        self.inner.is_spork_active(implemented)
    }
    fn get_stake_beneficial_amount(&self, addr: Address) -> Result<BigInt, ChainError> {
        self.inner.get_stake_beneficial_amount(addr)
    }
    fn get_plasma_variables(&self) -> Result<zenon_abi::definition::PlasmaVariables, ChainError> {
        self.inner.get_plasma_variables()
    }
    fn get_token_info_by_ts(&self, ts: ZenonTokenStandard) -> Result<TokenInfo, ChainError> {
        self.inner.get_token_info_by_ts(ts)
    }
    fn compute_pillar_delegations(&self) -> Result<Vec<PillarDelegationDetail>, ChainError> {
        self.inner.compute_pillar_delegations()
    }
    fn get_account_store(&self, address: Address) -> Arc<dyn Account> {
        self.inner.get_account_store(address)
    }
    fn get_account_db(&self, address: Address) -> Arc<dyn Db> {
        self.inner.get_account_db(address)
    }
    fn get_account_mailbox(&self, address: Address) -> Arc<dyn AccountMailbox> {
        self.inner.get_account_mailbox(address)
    }
    fn snapshot(&self) -> Arc<dyn MomentumStore> {
        self.inner.snapshot()
    }
    fn changes(&self) -> Result<Patch, ChainError> {
        self.inner.changes()
    }
    fn add_account_block_transaction(
        &self,
        header: AccountHeader,
        patch: Option<&Patch>,
    ) -> Result<(), ChainError> {
        self.inner.add_account_block_transaction(header, patch)
    }
}

struct QuoteCache {
    id: HashHeight,
    active: bool,
    fused: BigInt,
    dp_spork_id: Hash,
}

impl Cache for QuoteCache {
    fn identifier(&self) -> HashHeight {
        self.id
    }
    fn get_stake_beneficial_amount(&self, _address: Address) -> Result<BigInt, ChainError> {
        Ok(self.fused.clone())
    }
    fn get_chain_plasma(&self, _address: Address) -> Result<BigInt, ChainError> {
        Ok(BigInt::ZERO)
    }
    fn is_spork_active(&self, implemented: &ImplementedSpork) -> Result<bool, ChainError> {
        Ok(self.active && implemented.spork_id == self.dp_spork_id)
    }
    fn apply_momentum(&self, _: &DetailedMomentum, _: &Patch) -> Result<(), ChainError> {
        Ok(())
    }
    fn changes(&self) -> Result<Patch, ChainError> {
        Ok(Patch::default())
    }
}

/// Delegating chain overlay used by embedded RPC unit tests to substitute frontier momentum,
/// contract storage, cache stores, and count store/storage lookups.
struct OverlayChain {
    inner: Arc<dyn Chain>,
    frontier_override: Option<Momentum>,
    replaced_storage: Mutex<HashMap<Address, Arc<dyn Db>>>,
    replaced_account: Mutex<HashMap<Address, Arc<dyn Account>>>,
    cache_for_frontier: Option<Option<Arc<dyn Cache>>>,
    cache_at_frontier: Option<Arc<dyn Cache>>,
    store_handle_lookups: AtomicUsize,
    storage_lookups: Arc<Mutex<HashMap<Address, usize>>>,
}

impl OverlayChain {
    fn new(inner: Arc<dyn Chain>) -> Arc<Self> {
        Arc::new(Self {
            inner,
            frontier_override: None,
            replaced_storage: Mutex::new(HashMap::new()),
            replaced_account: Mutex::new(HashMap::new()),
            cache_for_frontier: None,
            cache_at_frontier: None,
            store_handle_lookups: AtomicUsize::new(0),
            storage_lookups: Arc::new(Mutex::new(HashMap::new())),
        })
    }

    fn with_frontier(mut self, frontier: Momentum) -> Self {
        self.frontier_override = Some(frontier);
        self
    }

    fn with_account(self, addr: Address, acc: Arc<dyn Account>) -> Self {
        self.replaced_account.lock().insert(addr, acc);
        self
    }

    fn with_cache(
        mut self,
        cache_for_frontier: Option<Arc<dyn Cache>>,
        cache_at_frontier: Arc<dyn Cache>,
    ) -> Self {
        self.cache_for_frontier = Some(cache_for_frontier);
        self.cache_at_frontier = Some(cache_at_frontier);
        self
    }

    fn replace_storage(&self, addr: Address, db: Arc<dyn Db>) {
        self.replaced_storage.lock().insert(addr, db);
    }

    fn store_lookups(&self) -> usize {
        self.store_handle_lookups.load(Ordering::Acquire)
    }

    fn storage_lookups_on(&self, addr: Address) -> usize {
        *self.storage_lookups.lock().get(&addr).unwrap_or(&0)
    }

    fn reset_lookups(&self) {
        self.store_handle_lookups.store(0, Ordering::Release);
        self.storage_lookups.lock().clear();
    }
}

impl Genesis for OverlayChain {
    fn get_genesis_momentum(&self) -> Momentum {
        self.inner.get_genesis_momentum()
    }
    fn is_genesis_momentum(&self, hash: Hash) -> bool {
        self.inner.is_genesis_momentum(hash)
    }
    fn get_genesis_transaction(&self) -> MomentumTransaction {
        self.inner.get_genesis_transaction()
    }
    fn get_spork_address(&self) -> Option<Address> {
        self.inner.get_spork_address()
    }
    fn chain_identifier(&self) -> u64 {
        self.inner.chain_identifier()
    }
}

impl MomentumEventManager for OverlayChain {
    fn register(&self, listener: Arc<dyn MomentumEventListener>) {
        self.inner.register(listener);
    }
    fn unregister(&self, listener: &Arc<dyn MomentumEventListener>) {
        self.inner.unregister(listener);
    }
}

impl MomentumPool for OverlayChain {
    fn capture_branch_above(
        &self,
        g: &InsertGuard<'_>,
        id: HashHeight,
    ) -> Result<Vec<RemovedMomentum>, ChainError> {
        self.inner.capture_branch_above(g, id)
    }
    fn add_momentum_transaction(
        &self,
        g: &InsertGuard<'_>,
        tx: MomentumTransaction,
    ) -> Result<(), ChainError> {
        self.inner.add_momentum_transaction(g, tx)
    }
    fn rollback_to(&self, g: &InsertGuard<'_>, id: HashHeight) -> Result<(), ChainError> {
        self.inner.rollback_to(g, id)
    }
    fn get_frontier_momentum_store(&self) -> Option<Arc<dyn MomentumStore>> {
        self.store_handle_lookups.fetch_add(1, Ordering::AcqRel);
        let base = self.inner.get_frontier_momentum_store()?;
        if let Some(ref frontier) = self.frontier_override {
            Some(Arc::new(OverrideMomentumStore {
                inner: base,
                frontier: frontier.clone(),
            }))
        } else {
            Some(base)
        }
    }
    fn get_momentum_store(&self, id: HashHeight) -> Option<Arc<dyn MomentumStore>> {
        self.inner.get_momentum_store(id)
    }
}

impl AccountPool for OverlayChain {
    fn add_account_block_transaction(
        &self,
        g: &InsertGuard<'_>,
        tx: AccountBlockTransaction,
    ) -> Result<(), ChainError> {
        self.inner.add_account_block_transaction(g, tx)
    }
    fn force_add_account_block_transaction(
        &self,
        g: &InsertGuard<'_>,
        tx: AccountBlockTransaction,
    ) -> Result<(), ChainError> {
        self.inner.force_add_account_block_transaction(g, tx)
    }
    fn get_patch(&self, addr: Address, id: HashHeight) -> Option<Patch> {
        self.inner.get_patch(addr, id)
    }
    fn get_account_store(&self, addr: Address, id: HashHeight) -> Option<Arc<dyn Account>> {
        self.inner.get_account_store(addr, id)
    }
    fn get_frontier_account_store(&self, addr: Address) -> Arc<dyn Account> {
        self.store_handle_lookups.fetch_add(1, Ordering::AcqRel);
        let acc = self
            .replaced_account
            .lock()
            .get(&addr)
            .cloned()
            .unwrap_or_else(|| self.inner.get_frontier_account_store(addr));
        let storage = self
            .replaced_storage
            .lock()
            .get(&addr)
            .cloned()
            .unwrap_or_else(|| acc.storage());
        let lookups = Arc::clone(&self.storage_lookups);
        let counted_db: Arc<dyn Db> = Arc::new(CountingDb {
            inner: storage,
            counter: Arc::new(move || {
                *lookups.lock().entry(addr).or_insert(0) += 1;
            }),
        });
        Arc::new(CountingAccount {
            inner: acc,
            storage: counted_db,
        })
    }
    fn get_new_momentum_content(&self) -> Vec<AccountBlock> {
        self.inner.get_new_momentum_content()
    }
    fn get_all_uncommitted_account_blocks(&self) -> Vec<AccountBlock> {
        self.inner.get_all_uncommitted_account_blocks()
    }
    fn get_uncommitted_account_blocks_by_address(&self, addr: Address) -> Vec<AccountBlock> {
        self.inner.get_uncommitted_account_blocks_by_address(addr)
    }
    fn snapshot_uncommitted(&self, g: &InsertGuard<'_>, addrs: &[Address]) -> UncommittedSnapshot {
        self.inner.snapshot_uncommitted(g, addrs)
    }
    fn restore_uncommitted(
        &self,
        g: &InsertGuard<'_>,
        snap: Option<UncommittedSnapshot>,
    ) -> Result<(), ChainError> {
        self.inner.restore_uncommitted(g, snap)
    }
}

impl ChainCache for OverlayChain {
    fn update_cache(
        &self,
        g: &InsertGuard<'_>,
        d: &DetailedMomentum,
        p: Option<&Patch>,
    ) -> Result<(), ChainError> {
        self.inner.update_cache(g, d, p)
    }
    fn rollback_cache_to(&self, g: &InsertGuard<'_>, id: HashHeight) -> Result<(), ChainError> {
        self.inner.rollback_cache_to(g, id)
    }
    fn get_cache_store(&self, identifier: HashHeight) -> Option<Arc<dyn Cache>> {
        if let Some(ref opt_cache) = self.cache_for_frontier {
            let expected = self
                .frontier_override
                .as_ref()
                .map(|m| m.identifier())
                .unwrap_or(HashHeight::ZERO);
            if identifier != expected {
                return None;
            }
            return opt_cache.clone();
        }
        self.inner.get_cache_store(identifier)
    }
    fn get_frontier_cache_store(&self) -> Option<Arc<dyn Cache>> {
        if let Some(ref c) = self.cache_at_frontier {
            return Some(Arc::clone(c));
        }
        self.inner.get_frontier_cache_store()
    }
}

impl Chain for OverlayChain {
    fn init(&self) -> Result<(), ChainError> {
        self.inner.init()
    }
    fn start(&self) -> Result<(), ChainError> {
        self.inner.start()
    }
    fn stop(&self) -> Result<(), ChainError> {
        self.inner.stop()
    }
    fn acquire_insert(&self, reason: &str) -> InsertGuard<'_> {
        self.inner.acquire_insert(reason)
    }
}

// ---------------------------------------------------------------------------
// 1. accelerator_test.go (1 test)
// ---------------------------------------------------------------------------

#[test]
fn test_project_unmarshal_fresh_receiver() {
    let original = Project {
        id: Hash::new(&[1]),
        owner: ACCELERATOR_CONTRACT,
        name: "project".to_owned(),
        description: String::new(),
        url: String::new(),
        znn_funds_needed: BigInt::from(100),
        qsr_funds_needed: BigInt::from(200),
        creation_timestamp: 0,
        last_update_timestamp: 0,
        status: VOTING_STATUS,
        phase_ids: vec![Hash::new(&[2])],
        votes: VoteBreakdown {
            id: Hash::new(&[1]),
            total: 0,
            yes: 0,
            no: 0,
        },
        phases: vec![Some(Phase {
            phase: DefPhase {
                id: Hash::new(&[2]),
                project_id: Hash::new(&[1]),
                name: GoString::from("phase"),
                description: GoString::default(),
                url: GoString::default(),
                znn_funds_needed: BigInt::from(10),
                qsr_funds_needed: BigInt::from(20),
                creation_timestamp: 0,
                accepted_timestamp: 0,
                status: 0,
            },
            votes: VoteBreakdown {
                id: Hash::new(&[2]),
                total: 0,
                yes: 0,
                no: 0,
            },
        })],
    };
    let data = serde_json::to_vec(&original).unwrap();
    let decoded: Project = serde_json::from_slice(&data).unwrap();
    assert_eq!(decoded.phases.len(), 1);
    let reencoded = serde_json::to_vec(&decoded).unwrap();
    assert_eq!(reencoded, data);
}

// ---------------------------------------------------------------------------
// 2. bridge_unmarshal_test.go (2 tests)
// ---------------------------------------------------------------------------

#[test]
fn test_wrap_token_request_unmarshal_empty() {
    for input in ["{}", "null"] {
        let w: WrapTokenRequest =
            serde_json::from_str(input).unwrap_or_else(|e| panic!("input {input}: {e}"));
        assert_eq!(w.inner.amount, BigInt::ZERO);
        assert_eq!(w.inner.fee, BigInt::ZERO);
        assert_eq!(w.confirmations_to_finality, 0);
        assert!(w.token_info.is_none());
    }
}

#[test]
fn test_unwrap_token_request_unmarshal_empty() {
    for input in ["{}", "null"] {
        let u: UnwrapTokenRequest =
            serde_json::from_str(input).unwrap_or_else(|e| panic!("input {input}: {e}"));
        assert_eq!(u.inner.amount, BigInt::ZERO);
        assert_eq!(u.redeemable_in, 0);
        assert!(u.token_info.is_none());
    }
}

// ---------------------------------------------------------------------------
// 3. bridge_countdown_getter_test.go (1 test)
// ---------------------------------------------------------------------------

const BRIDGE_COUNTDOWN_NETWORK_CLASS: u32 = 2;
const BRIDGE_COUNTDOWN_CHAIN_ID: u32 = 123;
const BRIDGE_COUNTDOWN_DELAY: u32 = 20;

fn bridge_countdown_chain(
    base: &Arc<dyn Chain>,
    height: u64,
    creation: u64,
) -> (Arc<OverlayChain>, Hash, Hash) {
    let wrap_id = Hash::new(b"wrap");
    let unwrap_tx = Hash::new(b"unwrap");
    let acc_store = new_account_store(BRIDGE_CONTRACT, new_mem_db());
    let storage = acc_store.storage();

    OrchestratorInfo {
        window_size: 10,
        key_gen_threshold: 1,
        confirmations_to_finality: BRIDGE_COUNTDOWN_DELAY,
        estimated_momentum_time: 10,
        allow_key_gen_height: 0,
    }
    .save(&*storage)
    .unwrap();

    let net_var = encode_network_info(&NetworkInfo {
        network_class: BRIDGE_COUNTDOWN_NETWORK_CLASS,
        id: BRIDGE_COUNTDOWN_CHAIN_ID,
        name: GoString::from("test"),
        contract_address: GoString::from("0x0000000000000000000000000000000000000001"),
        metadata: GoString::from("{}"),
        token_pairs: Some(vec![TokenPair {
            token_standard: ZNN_TOKEN_STANDARD,
            token_address: GoString::from("0x5fbdb2315678afecb367f032d93f642f64180aa3"),
            bridgeable: true,
            redeemable: true,
            owned: false,
            min_amount: BigInt::from(1),
            fee_percentage: 0,
            redeem_delay: BRIDGE_COUNTDOWN_DELAY,
            metadata: GoString::from("{}"),
        }]),
    })
    .unwrap();
    net_var.save(&*storage).unwrap();

    DefWrapTokenRequest {
        network_class: BRIDGE_COUNTDOWN_NETWORK_CLASS,
        chain_id: BRIDGE_COUNTDOWN_CHAIN_ID,
        id: wrap_id,
        to_address: GoString::from("0xb794f5ea0ba39494ce839613fffba74279579268"),
        token_standard: ZNN_TOKEN_STANDARD,
        token_address: GoString::from("0x5fbdb2315678afecb367f032d93f642f64180aa3"),
        amount: BigInt::from(100),
        fee: BigInt::ZERO,
        signature: GoString::default(),
        creation_momentum_height: creation,
    }
    .save(&*storage)
    .unwrap();

    DefUnwrapTokenRequest {
        registration_momentum_height: creation,
        network_class: BRIDGE_COUNTDOWN_NETWORK_CLASS,
        chain_id: BRIDGE_COUNTDOWN_CHAIN_ID,
        transaction_hash: unwrap_tx,
        log_index: 0,
        to_address: Address::from_bytes(&[
            0, 0x73, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
        ])
        .unwrap(),
        token_address: GoString::from("0x5fbdb2315678afecb367f032d93f642f64180aa3"),
        token_standard: ZNN_TOKEN_STANDARD,
        amount: BigInt::from(100),
        signature: GoString::default(),
        redeemed: 0,
        revoked: 0,
    }
    .save(&*storage)
    .unwrap();

    let overlay = Arc::new(
        OverlayChain {
            inner: Arc::clone(base),
            frontier_override: Some(Momentum {
                height,
                ..Default::default()
            }),
            replaced_storage: Mutex::new(HashMap::new()),
            replaced_account: Mutex::new(HashMap::new()),
            cache_for_frontier: None,
            cache_at_frontier: None,
            store_handle_lookups: AtomicUsize::new(0),
            storage_lookups: Arc::new(Mutex::new(HashMap::new())),
        }
        .with_account(BRIDGE_CONTRACT, acc_store),
    );
    (overlay, wrap_id, unwrap_tx)
}

#[test]
fn test_bridge_getters_countdown_stays_positive_for_request_ahead_of_momentum() {
    let mock = new_mock_zenon();
    let cases = [
        ("request one ahead of the momentum", 10u64, 11u64, 21u64),
        ("request far ahead of the momentum", 1, 11, 30),
        ("request behind the momentum", 25, 11, 6),
        ("request exactly final", 31, 11, 0),
    ];
    for (name, height, creation, want) in cases {
        let (overlay, wrap_id, unwrap_tx) = bridge_countdown_chain(&mock.chain(), height, creation);
        let bridge_api = BridgeApi::from_chain(overlay, mock.params());

        let wrap = bridge_api.get_wrap_token_request_by_id(wrap_id).unwrap();
        assert_eq!(wrap.confirmations_to_finality, want, "{name}: wrap");

        let unwrap = bridge_api
            .get_unwrap_token_request_by_hash_and_log(unwrap_tx, 0)
            .unwrap();
        assert_eq!(unwrap.redeemable_in, want, "{name}: unwrap");
    }
    mock.stop_panic();
}

// ---------------------------------------------------------------------------
// 4. page_offset_test.go (3 tests) & input_bounds_test.go (4 tests)
// ---------------------------------------------------------------------------

fn epoch_history_chain(
    base: &Arc<dyn Chain>,
    contract: Address,
    user: Address,
    pillar_name: &str,
    last_epoch: i64,
) -> Arc<OverlayChain> {
    let acc_store = new_account_store(contract, new_mem_db());
    let storage = acc_store.storage();
    LastEpochUpdate { last_epoch }.save(&*storage).unwrap();
    for e in 0..=(last_epoch as u64) {
        RewardDepositHistory {
            epoch: e,
            address: user,
            znn: BigInt::from(e + 1),
            qsr: BigInt::ZERO,
        }
        .save(&*storage)
        .unwrap();
        PillarEpochHistory {
            name: GoString::from(pillar_name),
            epoch: e,
            give_block_reward_percentage: 0,
            give_delegate_reward_percentage: 0,
            produced_block_num: (e + 1) as i32,
            expected_block_num: 0,
            weight: BigInt::ZERO,
        }
        .save(&*storage)
        .unwrap();
    }
    Arc::new(
        OverlayChain {
            inner: Arc::clone(base),
            frontier_override: Some(Momentum {
                height: 1,
                ..Default::default()
            }),
            replaced_storage: Mutex::new(HashMap::new()),
            replaced_account: Mutex::new(HashMap::new()),
            cache_for_frontier: None,
            cache_at_frontier: None,
            store_handle_lookups: AtomicUsize::new(0),
            storage_lookups: Arc::new(Mutex::new(HashMap::new())),
        }
        .with_account(contract, acc_store),
    )
}

#[test]
fn test_reward_history_page_large_index_does_not_wrap() {
    let mock = new_mock_zenon();
    let user = Address::from_bytes(&[
        0, 0x73, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
    ])
    .unwrap();
    let chain: Arc<dyn Chain> = epoch_history_chain(&mock.chain(), STAKE_CONTRACT, user, "p", 9);
    let params = mock.params();

    let result =
        get_frontier_reward_by_page(&chain, &params, STAKE_CONTRACT, user, 4_194_304, 1024)
            .unwrap();
    assert!(result.list.is_empty());

    let result = get_frontier_reward_by_page(&chain, &params, STAKE_CONTRACT, user, 1, 4).unwrap();
    assert_eq!(result.list.len(), 4);
    assert_eq!(result.list[0].epoch, 5);
    assert_eq!(result.list[3].epoch, 2);

    let result = get_frontier_reward_by_page(&chain, &params, STAKE_CONTRACT, user, 2, 4).unwrap();
    assert_eq!(result.list.len(), 2);
    assert_eq!(result.list[0].epoch, 1);

    let result = get_frontier_reward_by_page(&chain, &params, STAKE_CONTRACT, user, 3, 4).unwrap();
    assert!(result.list.is_empty());
    mock.stop_panic();
}

#[test]
fn test_pillar_epoch_history_page_large_index_does_not_wrap() {
    let mock = new_mock_zenon();
    let user = Address::from_bytes(&[
        0, 0x73, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
    ])
    .unwrap();
    let chain = epoch_history_chain(&mock.chain(), PILLAR_CONTRACT, user, "p", 9);
    let pillar_api = PillarApi::from_chain(chain, mock.params());

    let result = pillar_api
        .get_pillar_epoch_history("p", 4_194_304, 1024)
        .unwrap();
    assert!(result.list.is_empty());

    let result = pillar_api.get_pillar_epoch_history("p", 1, 4).unwrap();
    assert_eq!(result.list.len(), 4);
    assert_eq!(result.list[0].epoch, 5);
    assert_eq!(result.list[3].epoch, 2);

    let result = pillar_api.get_pillar_epoch_history("p", 2, 4).unwrap();
    assert_eq!(result.list.len(), 2);
    assert_eq!(result.list[0].epoch, 1);
    assert_eq!(result.list[1].epoch, 0);

    let result = pillar_api.get_pillar_epoch_history("p", 3, 4).unwrap();
    assert!(result.list.is_empty());
    assert_eq!(result.count, 10);
    mock.stop_panic();
}

#[test]
fn test_history_pages_complete_sequence_and_count() {
    let mock = new_mock_zenon();
    let user = Address::from_bytes(&[
        0, 0x73, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
    ])
    .unwrap();
    let params = mock.params();

    let stake_chain: Arc<dyn Chain> =
        epoch_history_chain(&mock.chain(), STAKE_CONTRACT, user, "p", 9);
    let mut reward_epochs = Vec::new();
    for page in 0u32.. {
        let res = get_frontier_reward_by_page(&stake_chain, &params, STAKE_CONTRACT, user, page, 3)
            .unwrap();
        assert_eq!(res.count, 10);
        if res.list.is_empty() {
            break;
        }
        reward_epochs.extend(res.list.iter().map(|e| e.epoch));
    }
    assert_eq!(reward_epochs, vec![9, 8, 7, 6, 5, 4, 3, 2, 1, 0]);

    let pillar_chain = epoch_history_chain(&mock.chain(), PILLAR_CONTRACT, user, "p", 9);
    let pillar_api = PillarApi::from_chain(pillar_chain, params);
    let mut pillar_epochs = Vec::new();
    for page in 0u32.. {
        let res = pillar_api.get_pillar_epoch_history("p", page, 3).unwrap();
        if res.list.is_empty() {
            break;
        }
        pillar_epochs.extend(res.list.iter().map(|e| e.epoch));
    }
    assert_eq!(pillar_epochs, vec![9, 8, 7, 6, 5, 4, 3, 2, 1, 0]);
    mock.stop_panic();
}

#[test]
fn test_pillar_epoch_history_rejects_oversized_name_before_reading_state() {
    let mock = new_mock_zenon();
    let user = Address::from_bytes(&[
        0, 0x73, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
    ])
    .unwrap();
    let chain = epoch_history_chain(&mock.chain(), PILLAR_CONTRACT, user, "p", 9);
    let pillar_api = PillarApi::from_chain(Arc::clone(&chain) as Arc<dyn Chain>, mock.params());

    let too_long = "n".repeat(PILLAR_NAME_LENGTH_MAX + 1);
    let err = pillar_api
        .get_pillar_epoch_history(&too_long, 0, RPC_MAX_PAGE_SIZE)
        .unwrap_err();
    assert_eq!(err.message(), err_name_param_too_long().message());
    assert_eq!(chain.store_lookups(), 0);

    let longest = "n".repeat(PILLAR_NAME_LENGTH_MAX);
    let res = pillar_api.get_pillar_epoch_history(&longest, 0, 4).unwrap();
    assert_eq!(res.list.len(), 4);
    assert_eq!(res.list[0].name.to_string_lossy(), longest);
    assert_eq!(res.list[0].epoch, 9);
    assert!(chain.store_lookups() > 0);
    mock.stop_panic();
}

#[test]
fn test_pillar_votes_rejects_oversized_name_and_list_before_reading_state() {
    let mock = new_mock_zenon();
    let id = Hash::new(&[7]);
    let acc_store = new_account_store(ACCELERATOR_CONTRACT, new_mem_db());
    PillarVote {
        id,
        name: GoString::from("p"),
        vote: VOTE_YES,
    }
    .save(&*acc_store.storage());
    let chain = Arc::new(
        OverlayChain {
            inner: mock.chain(),
            frontier_override: Some(Momentum {
                height: 1,
                ..Default::default()
            }),
            replaced_storage: Mutex::new(HashMap::new()),
            replaced_account: Mutex::new(HashMap::new()),
            cache_for_frontier: None,
            cache_at_frontier: None,
            store_handle_lookups: AtomicUsize::new(0),
            storage_lookups: Arc::new(Mutex::new(HashMap::new())),
        }
        .with_account(ACCELERATOR_CONTRACT, acc_store),
    );
    let accel_api = AcceleratorApi::from_chain(Arc::clone(&chain) as Arc<dyn Chain>, mock.params());

    let too_long = "n".repeat(PILLAR_NAME_LENGTH_MAX + 1);
    let err = accel_api.get_pillar_votes(&too_long, &[id]).unwrap_err();
    assert_eq!(err.message(), err_name_param_too_long().message());
    assert_eq!(chain.store_lookups(), 0);

    let too_many = vec![Hash::ZERO; (RPC_MAX_PAGE_SIZE + 1) as usize];
    let err = accel_api.get_pillar_votes("p", &too_many).unwrap_err();
    assert_eq!(err.message(), err_list_param_too_big().message());
    assert_eq!(chain.store_lookups(), 0);

    let mut fullest = vec![Hash::ZERO; RPC_MAX_PAGE_SIZE as usize];
    fullest[7] = id;
    let res = accel_api.get_pillar_votes("p", &fullest).unwrap();
    assert_eq!(res.len(), RPC_MAX_PAGE_SIZE as usize);
    let v7 = res[7].as_ref().expect("vote at index 7");
    assert_eq!(v7.name.to_string_lossy(), "p");
    assert_eq!(v7.id, id);
    assert_eq!(v7.vote, VOTE_YES);
    assert!(res[0].is_none());
    assert!(res[res.len() - 1].is_none());
    assert!(chain.store_lookups() > 0);

    let longest = "n".repeat(PILLAR_NAME_LENGTH_MAX);
    let res = accel_api.get_pillar_votes(&longest, &[id]).unwrap();
    assert_eq!(res.len(), 1);
    assert!(res[0].is_none());

    let empty = accel_api.get_pillar_votes("p", &[]).unwrap();
    assert!(empty.is_empty());
    mock.stop_panic();
}

#[test]
fn test_pillar_name_bound_counts_bytes() {
    let two_bytes = "é";
    assert_eq!(two_bytes.len(), 2);
    let within = two_bytes.repeat(PILLAR_NAME_LENGTH_MAX / 2);
    assert!(check_pillar_name(&within).is_ok());
    let past = format!("{within}n");
    assert_eq!(
        check_pillar_name(&past).unwrap_err().message(),
        err_name_param_too_long().message()
    );
    assert!(check_pillar_name("").is_ok());
}

#[test]
fn test_bridge_countdowns_do_not_underflow_when_momentum_is_behind_request() {
    let cases = [
        (
            "momentum one behind the request",
            10u64,
            11u64,
            20u32,
            21u64,
        ),
        ("momentum far behind the request", 1, 11, 20, 30),
        ("momentum behind, zero threshold", 10, 11, 0, 1),
        ("same height", 10, 10, 20, 20),
        ("partway", 15, 10, 20, 15),
        ("one short of final", 29, 10, 20, 1),
        ("exactly final", 30, 10, 20, 0),
        ("past final", 100, 10, 20, 0),
        ("zero threshold at creation", 10, 10, 0, 0),
        ("request at top of range", u64::MAX, u64::MAX, 5, 5),
        ("momentum at top of range", u64::MAX, 10, 20, 0),
        ("remainder saturates", 1, u64::MAX, 2, u64::MAX),
    ];
    for (name, height, creation, threshold, want) in cases {
        assert_eq!(countdown_from(creation, threshold, height), want, "{name}");
    }
}

// ---------------------------------------------------------------------------
// 5. plasma_test.go (5 tests)
// ---------------------------------------------------------------------------

#[allow(clippy::too_many_arguments)]
fn required_pow_quote(
    base: &Arc<dyn Chain>,
    params: &Arc<ProtocolParams>,
    active: bool,
    version: u64,
    fusion_price: u64,
    work_price: u64,
    units: u64,
    data: Vec<u8>,
) -> (GetRequiredResult, Momentum) {
    let self_addr = Address::from_bytes(&[
        0, 0x71, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
    ])
    .unwrap();
    let recipient = Address::from_bytes(&[
        0, 0x72, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
    ])
    .unwrap();
    let frontier = Momentum {
        version,
        height: 100,
        next_fusion_price: fusion_price,
        next_work_price: work_price,
        ..Default::default()
    };
    let fused = BigInt::from(units) * BigInt::from(COST_PER_FUSION_UNIT);
    let dp_id = params.spork_ids.dynamic_plasma.spork_id;
    let cache: Arc<dyn Cache> = Arc::new(QuoteCache {
        id: frontier.identifier(),
        active,
        fused,
        dp_spork_id: dp_id,
    });
    // Cache frontier disagrees on both spork state and fusion to verify handler pins to captured frontier.
    let disagreeing_cache: Arc<dyn Cache> = Arc::new(QuoteCache {
        id: frontier.identifier(),
        active: !active,
        fused: BigInt::ZERO,
        dp_spork_id: dp_id,
    });
    let acc_store = new_account_store(self_addr, new_mem_db());
    let overlay = Arc::new(
        OverlayChain {
            inner: Arc::clone(base),
            frontier_override: None,
            replaced_storage: Mutex::new(HashMap::new()),
            replaced_account: Mutex::new(HashMap::new()),
            cache_for_frontier: None,
            cache_at_frontier: None,
            store_handle_lookups: AtomicUsize::new(0),
            storage_lookups: Arc::new(Mutex::new(HashMap::new())),
        }
        .with_frontier(frontier.clone())
        .with_account(self_addr, acc_store)
        .with_cache(Some(cache), disagreeing_cache),
    );
    let api = PlasmaApi::from_chain(overlay, Arc::clone(params));
    let res = api
        .get_required_pow_for_account_block(GetRequiredParam {
            self_addr,
            block_type: BLOCK_TYPE_USER_SEND,
            to_addr: Some(recipient),
            data,
        })
        .expect("quote must succeed");
    (res, frontier)
}

fn required_fused_plasma_from_json(result: &GetRequiredResult) -> u64 {
    let raw = serde_json::to_vec(result).unwrap();
    let fields: HashMap<String, serde_json::Value> = serde_json::from_slice(&raw).unwrap();
    assert_eq!(fields.len(), 4);
    assert!(fields.contains_key("availablePlasma"));
    assert!(fields.contains_key("basePlasma"));
    assert!(fields.contains_key("requiredDifficulty"));
    let fused = fields["requiredFusedPlasma"]
        .as_u64()
        .expect("requiredFusedPlasma u64");
    let decoded: GetRequiredResult = serde_json::from_slice(&raw).unwrap();
    assert_eq!(&decoded, result);
    fused
}

#[test]
fn test_get_required_pow_fused_plasma_target() {
    let mock = new_mock_zenon();
    let cases = [
        (
            "dynamic-floor",
            true,
            2,
            1000,
            1000,
            12,
            vec![],
            25200,
            21000,
            0,
            21000,
        ),
        (
            "dynamic-fused-only",
            true,
            2,
            1050,
            1100,
            12,
            vec![],
            25200,
            21000,
            0,
            22050,
        ),
        (
            "dynamic-one-byte",
            true,
            2,
            1050,
            1100,
            12,
            vec![1],
            25200,
            21068,
            0,
            22122,
        ),
        (
            "dynamic-partial-fusion",
            true,
            2,
            1050,
            1100,
            9,
            vec![],
            18900,
            21000,
            4950000,
            22050,
        ),
        (
            "dynamic-no-fusion",
            true,
            2,
            1050,
            1100,
            0,
            vec![],
            0,
            21000,
            34650000,
            22050,
        ),
        (
            "before-first-v2",
            true,
            1,
            0,
            0,
            12,
            vec![],
            25200,
            21000,
            0,
            21000,
        ),
        (
            "before-first-v2-partial",
            true,
            1,
            0,
            0,
            9,
            vec![],
            18900,
            21000,
            3150000,
            21000,
        ),
        (
            "before-first-v2-above-legacy-pow-cap",
            true,
            1,
            0,
            0,
            0,
            vec![0u8; 1100],
            0,
            95800,
            143700000,
            95800,
        ),
        (
            "before-first-v2-above-legacy-fusion-cap",
            true,
            1,
            0,
            0,
            6000,
            vec![],
            12600000,
            21000,
            0,
            21000,
        ),
        (
            "before-enforcement",
            false,
            1,
            0,
            0,
            12,
            vec![],
            25200,
            21000,
            0,
            21000,
        ),
        (
            "before-enforcement-partial",
            false,
            1,
            0,
            0,
            9,
            vec![],
            18900,
            21000,
            3150000,
            21000,
        ),
    ];
    for (
        name,
        active,
        version,
        fusion,
        work,
        units,
        data,
        want_avail,
        want_base,
        want_diff,
        want_fused,
    ) in cases
    {
        let (res, _) = required_pow_quote(
            &mock.chain(),
            &mock.params(),
            active,
            version,
            fusion,
            work,
            units,
            data,
        );
        assert_eq!(res.available_plasma, want_avail, "{name}: available");
        assert_eq!(res.base_plasma, want_base, "{name}: base");
        assert_eq!(res.required_difficulty, want_diff, "{name}: difficulty");
        assert_eq!(
            required_fused_plasma_from_json(&res),
            want_fused,
            "{name}: requiredFusedPlasma"
        );
    }
    mock.stop_panic();
}

#[test]
fn test_get_required_pow_fused_only_target_meets_price() {
    let mock = new_mock_zenon();
    for (name, data, want) in [
        ("plain-send", vec![], 22050u64),
        ("ceil-not-floor", vec![1u8], 22122u64),
    ] {
        let (res, momentum) =
            required_pow_quote(&mock.chain(), &mock.params(), true, 2, 1050, 1100, 12, data);
        let fused = required_fused_plasma_from_json(&res);
        assert_eq!(res.required_difficulty, 0, "{name}");
        assert_eq!(fused, want, "{name}");
        let checker = DynamicPlasma::new(&momentum, PlasmaVariables::defaults());
        let mut block = AccountBlock {
            address: Address::from_bytes(&[
                0, 0x71, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
            ])
            .unwrap(),
            base_plasma: res.base_plasma,
            fused_plasma: fused,
            ..Default::default()
        };
        assert!(
            checker.valid_price(&block),
            "{name}: target must meet price"
        );
        block.fused_plasma -= 1;
        assert!(
            !checker.valid_price(&block),
            "{name}: one below target must fail price"
        );
    }
    mock.stop_panic();
}

#[test]
fn test_get_required_result_json_includes_zero_fused_target() {
    assert_eq!(
        required_fused_plasma_from_json(&GetRequiredResult::default()),
        0
    );
}

#[test]
fn test_fusion_entry_list_unmarshal_fresh_receiver() {
    let original = FusionEntryList {
        qsr_amount: BigInt::from(5000),
        count: 1,
        fusions: vec![FusionEntry {
            qsr_amount: BigInt::from(5000),
            beneficiary: PLASMA_CONTRACT,
            expiration_height: 42,
            id: Hash::new(&[1]),
            is_revocable: true,
        }],
    };
    let data = serde_json::to_vec(&original).unwrap();
    let decoded: FusionEntryList = serde_json::from_slice(&data).unwrap();
    assert_eq!(decoded.fusions.len(), 1);
    let reencoded = serde_json::to_vec(&decoded).unwrap();
    assert_eq!(reencoded, data);
}

#[test]
fn test_get_required_pow_missing_captured_frontier_cache() {
    let mock = new_mock_zenon();
    let self_addr = Address::from_bytes(&[
        0, 0x71, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
    ])
    .unwrap();
    let recipient = Address::from_bytes(&[
        0, 0x72, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
    ])
    .unwrap();
    let frontier = Momentum {
        version: 2,
        height: 100,
        ..Default::default()
    };
    let disagreeing_cache: Arc<dyn Cache> = Arc::new(QuoteCache {
        id: frontier.identifier(),
        active: true,
        fused: BigInt::ZERO,
        dp_spork_id: mock.params().spork_ids.dynamic_plasma.spork_id,
    });
    let overlay = Arc::new(
        OverlayChain {
            inner: mock.chain(),
            frontier_override: None,
            replaced_storage: Mutex::new(HashMap::new()),
            replaced_account: Mutex::new(HashMap::new()),
            cache_for_frontier: None,
            cache_at_frontier: None,
            store_handle_lookups: AtomicUsize::new(0),
            storage_lookups: Arc::new(Mutex::new(HashMap::new())),
        }
        .with_frontier(frontier)
        .with_account(self_addr, new_account_store(self_addr, new_mem_db()))
        .with_cache(None, disagreeing_cache),
    );
    let api = PlasmaApi::from_chain(overlay, mock.params());
    let err = api
        .get_required_pow_for_account_block(GetRequiredParam {
            self_addr,
            block_type: BLOCK_TYPE_USER_SEND,
            to_addr: Some(recipient),
            data: Vec::new(),
        })
        .unwrap_err();
    assert!(err.message().contains("cache store"));
    mock.stop_panic();
}

// ---------------------------------------------------------------------------
// 6. collection_work_test.go (3 tests) & bridge_request_paging_test.go (3 tests)
// ---------------------------------------------------------------------------

const PAGING_EVM_ADDRESSES: [&str; 3] = [
    "0xb794f5ea0ba39494ce839613fffba74279579268",
    "0x5fbdb2315678afecb367f032d93f642f64180aa3",
    "0xe7f1725e7734ce288f8367e1bb143e90bb3f0512",
];
const PAGING_TOKEN_ADDRESS: &str = "0x9fe46736679d2d9a65f0992f2272de9f3c7fa6e0";
const PAGING_NETWORKS: [(u32, u32); 3] = [(2, 123), (2, 456), (3, 7)];

fn stage_wrap_requests(storage: &dyn Db, n: usize) -> Vec<Hash> {
    OrchestratorInfo {
        window_size: 10,
        key_gen_threshold: 1,
        confirmations_to_finality: 20,
        estimated_momentum_time: 10,
        allow_key_gen_height: 0,
    }
    .save(storage)
    .unwrap();
    let mut unsigned = Vec::new();
    for i in 0..n {
        let id = Hash::new(&[i as u8]);
        let sig = if i % 3 == 0 {
            GoString::from("signed")
        } else {
            unsigned.push(id);
            GoString::default()
        };
        DefWrapTokenRequest {
            network_class: 2,
            chain_id: 123,
            id,
            to_address: GoString::from("0xb794f5ea0ba39494ce839613fffba74279579268"),
            token_standard: ZNN_TOKEN_STANDARD,
            token_address: GoString::from("0x5fbdb2315678afecb367f032d93f642f64180aa3"),
            amount: BigInt::from(i + 1),
            fee: BigInt::ZERO,
            signature: sig,
            creation_momentum_height: (3 * i + 1) as u64,
        }
        .save(storage)
        .unwrap();
    }
    unsigned
}

#[test]
fn test_unsigned_wrap_requests_are_oldest_first() {
    let storage = new_mem_db();
    let unsigned = stage_wrap_requests(&*storage, 10);
    let requests = get_wrap_token_requests(&*storage).unwrap();
    assert_eq!(requests.len(), 10);
    for i in 1..requests.len() {
        assert!(requests[i - 1].creation_momentum_height > requests[i].creation_momentum_height);
    }

    let legacy = |page_index: u32, page_size: u32| -> (Vec<Hash>, usize) {
        let mut ids: Vec<Hash> = requests
            .iter()
            .filter(|r| r.signature.is_empty())
            .map(|r| r.id)
            .collect();
        ids.reverse();
        let (start, end) = get_range(page_index, page_size, ids.len() as u32);
        (ids[start..end].to_vec(), ids.len())
    };

    let (full, count) = select_unsigned_wrap_requests(&requests, 0, 10);
    assert_eq!(count, unsigned.len());
    assert_eq!(full.iter().map(|r| r.id).collect::<Vec<_>>(), unsigned);

    for page_size in 0..=8u32 {
        for page_index in 0..=8u32 {
            let (page, count) = select_unsigned_wrap_requests(&requests, page_index, page_size);
            let (want_ids, want_count) = legacy(page_index, page_size);
            assert_eq!(count, want_count);
            assert_eq!(page.iter().map(|r| r.id).collect::<Vec<_>>(), want_ids);
        }
    }
}

#[test]
fn test_bridge_unsigned_wrap_requests_enrich_only_the_page() {
    let mock = new_mock_zenon_with_custom_epoch_duration(Duration::from_secs(3600));
    mock.insert_momentums_to(40);

    let storage = new_mem_db();
    let unsigned = stage_wrap_requests(&*storage, 10);
    let overlay = OverlayChain::new(mock.chain());
    overlay.replace_storage(BRIDGE_CONTRACT, storage);
    let b = BridgeApi::from_chain(Arc::clone(&overlay) as Arc<dyn Chain>, mock.params());

    let get = |page_index: u32, page_size: u32| -> (WrapTokenRequestList, usize) {
        overlay.reset_lookups();
        let list = b
            .get_all_unsigned_wrap_token_requests(page_index, page_size)
            .unwrap();
        assert_eq!(list.count, unsigned.len());
        (list, overlay.storage_lookups_on(TOKEN_CONTRACT))
    };

    let (list, token_lookups) = get(0, 2);
    assert_eq!(
        list.list.iter().map(|r| r.inner.id).collect::<Vec<_>>(),
        unsigned[..2]
    );
    assert_eq!(token_lookups, 2);
    assert_eq!(list.list[0].confirmations_to_finality, 0);
    assert_eq!(
        list.list[0]
            .token_info
            .as_ref()
            .unwrap()
            .zenon_token_standard,
        ZNN_TOKEN_STANDARD
    );

    let (empty_list, empty_lookups) = get(10, 2);
    assert!(empty_list.list.is_empty());
    assert_eq!(empty_lookups, 0);
    let encoded = serde_json::to_string(&empty_list).unwrap();
    assert!(encoded.contains("\"list\":[]"));
    mock.stop_panic();
}

#[test]
fn test_accelerator_get_all_enriches_only_the_page() {
    // Derive the deterministic spork ID using a throwaway probe, then instantiate MockZenon
    // with per-instance ProtocolParams overriding AcceleratorSpork (zero global mutation).
    let accel_spork_id = {
        let probe = new_mock_zenon_with_custom_epoch_duration(Duration::from_secs(3600));
        let create = probe
            .insert_send_block(
                AccountBlock {
                    address: g::SPORK.address,
                    to_address: SPORK_CONTRACT,
                    data: ABI_SPORK
                        .pack_method(
                            SPORK_CREATE_METHOD_NAME,
                            &[
                                AbiValue::String("spork-accelerator".to_owned()),
                                AbiValue::String("activate spork for accelerator".to_owned()),
                            ],
                        )
                        .unwrap(),
                    ..Default::default()
                },
                None,
                SKIP_VM_CHANGES,
            )
            .unwrap();
        let id = create.hash;
        probe.stop_panic();
        id
    };

    let mut params =
        ProtocolParams::alphanet().with_spork_override(SporkKind::Accelerator, accel_spork_id);
    params.epoch_duration = Duration::from_secs(3600);
    let mock = new_mock_zenon_with_params(params);
    let z: Arc<dyn Zenon> = mock.clone();
    let spork_api = SporkApi::new(&z);

    // Create & activate Accelerator spork via per-instance MockZenon (zero global mutation).
    mock.insert_send_block(
        AccountBlock {
            address: g::SPORK.address,
            to_address: SPORK_CONTRACT,
            data: ABI_SPORK
                .pack_method(
                    SPORK_CREATE_METHOD_NAME,
                    &[
                        AbiValue::String("spork-accelerator".to_owned()),
                        AbiValue::String("activate spork for accelerator".to_owned()),
                    ],
                )
                .unwrap(),
            ..Default::default()
        },
        None,
        SKIP_VM_CHANGES,
    );
    mock.insert_new_momentum();
    let spork_list = spork_api.get_all(0, 10).unwrap();
    assert!(!spork_list.list.is_empty());
    let spork_id = spork_list.list[0].id;
    mock.insert_send_block(
        AccountBlock {
            address: g::SPORK.address,
            to_address: SPORK_CONTRACT,
            data: ABI_SPORK
                .pack_method(SPORK_ACTIVATE_METHOD_NAME, &[AbiValue::Hash(spork_id)])
                .unwrap(),
            ..Default::default()
        },
        None,
        SKIP_VM_CHANGES,
    );
    mock.insert_new_momentum();
    mock.insert_momentums_to(20);

    // Create 6 projects on-chain
    let call_and_cement = |block: AccountBlock| {
        let exp = mock.call_contract(block);
        mock.insert_new_momentum();
        mock.insert_new_momentum();
        exp.expect_error(None);
    };

    const PROJECTS: usize = 6;
    for i in 0..PROJECTS {
        call_and_cement(AccountBlock {
            address: g::USER1.address,
            to_address: ACCELERATOR_CONTRACT,
            token_standard: ZNN_TOKEN_STANDARD,
            amount: PROJECT_CREATION_AMOUNT.clone(),
            data: ABI_ACCELERATOR
                .pack_method(
                    CREATE_PROJECT_METHOD_NAME,
                    &[
                        AbiValue::String(format!("Project {i}")),
                        AbiValue::String("description".to_owned()),
                        AbiValue::String("test.com".to_owned()),
                        AbiValue::BigInt(BigInt::from(100)),
                        AbiValue::BigInt(BigInt::from(1000)),
                    ],
                )
                .unwrap(),
            ..Default::default()
        });
    }

    let overlay = OverlayChain::new(mock.chain());
    let accel_api =
        AcceleratorApi::from_chain(Arc::clone(&overlay) as Arc<dyn Chain>, mock.params());

    let get_all = |page_index: u32, page_size: u32| -> ProjectList {
        let list = accel_api.get_all(page_index, page_size).unwrap();
        assert_eq!(list.count, PROJECTS);
        list
    };
    let project_ids =
        |list: &ProjectList| -> Vec<Hash> { list.list.iter().map(|p| p.id).collect() };

    let created = project_ids(&get_all(0, PROJECTS as u32));
    assert_eq!(created.len(), PROJECTS);

    // Two pillars accept project[3]; advance past update window and add a phase.
    let accepted = created[3];
    for pillar_addr in [g::PILLAR1.address, g::PILLAR2.address] {
        call_and_cement(AccountBlock {
            address: pillar_addr,
            to_address: ACCELERATOR_CONTRACT,
            data: ABI_ACCELERATOR
                .pack_method(
                    VOTE_BY_PROD_ADDRESS_METHOD_NAME,
                    &[AbiValue::Hash(accepted), AbiValue::Uint8(VOTE_YES)],
                )
                .unwrap(),
            ..Default::default()
        });
    }
    mock.insert_momentums_to(60 * 6 + 2);
    call_and_cement(AccountBlock {
        address: g::USER1.address,
        to_address: ACCELERATOR_CONTRACT,
        data: ABI_ACCELERATOR
            .pack_method(
                ADD_PHASE_METHOD_NAME,
                &[
                    AbiValue::Hash(accepted),
                    AbiValue::String("Phase 1".to_owned()),
                    AbiValue::String("description".to_owned()),
                    AbiValue::String("phase.com".to_owned()),
                    AbiValue::BigInt(BigInt::from(10)),
                    AbiValue::BigInt(BigInt::from(10)),
                ],
            )
            .unwrap(),
        ..Default::default()
    });

    let mut want = vec![accepted];
    want.extend_from_slice(&created[..3]);
    want.extend_from_slice(&created[4..]);

    let full = get_all(0, PROJECTS as u32);
    assert_eq!(project_ids(&full), want);
    assert_eq!(full.list[0].status, ACTIVE_STATUS);
    assert_eq!(full.list[0].votes.yes, 2);
    assert_eq!(full.list[0].votes.total, 2);
    assert_eq!(full.list[0].phases.len(), 1);
    assert_eq!(
        full.list[0].phases[0]
            .as_ref()
            .unwrap()
            .phase
            .name
            .to_string_lossy(),
        "Phase 1"
    );

    assert_eq!(project_ids(&get_all(0, 4)), want[..4]);
    assert_eq!(project_ids(&get_all(1, 4)), want[4..]);
    assert!(project_ids(&get_all(2, 4)).is_empty());

    let lookups = |page_index: u32, page_size: u32| -> usize {
        overlay.reset_lookups();
        get_all(page_index, page_size);
        overlay.storage_lookups_on(ACCELERATOR_CONTRACT)
    };
    let full_cost = lookups(0, PROJECTS as u32);
    let one = lookups((PROJECTS - 1) as u32, 1);
    let empty = lookups(PROJECTS as u32, 1);
    assert!(
        empty < one && one < full_cost,
        "empty={empty} one={one} full={full_cost}"
    );
    assert!(one - empty <= (full_cost - empty) / PROJECTS);
    mock.stop_panic();
}

fn stage_paging_fixture(storage: &dyn Db, n_wrap: usize, n_unwrap: usize) {
    OrchestratorInfo {
        window_size: 10,
        key_gen_threshold: 1,
        confirmations_to_finality: 20,
        estimated_momentum_time: 10,
        allow_key_gen_height: 0,
    }
    .save(storage)
    .unwrap();

    for (i, &(net_class, chain_id)) in PAGING_NETWORKS[..2].iter().enumerate() {
        let encoded = encode_network_info(&NetworkInfo {
            network_class: net_class,
            id: chain_id,
            name: GoString::from(format!("network {i}")),
            contract_address: GoString::from("0x0000000000000000000000000000000000000001"),
            metadata: GoString::from("{}"),
            token_pairs: Some(vec![TokenPair {
                token_standard: ZNN_TOKEN_STANDARD,
                token_address: GoString::from(PAGING_TOKEN_ADDRESS),
                bridgeable: true,
                redeemable: true,
                owned: false,
                min_amount: BigInt::from(1),
                fee_percentage: 0,
                redeem_delay: (5 + 10 * i) as u32,
                metadata: GoString::from("{}"),
            }]),
        })
        .unwrap();
        encoded.save(storage).unwrap();
    }

    let nom_addrs = [g::USER1.address, g::USER2.address, g::USER3.address];
    let unknown_zts = ZenonTokenStandard::from_bytes(&[1, 2, 3, 0, 0, 0, 0, 0, 0, 0]).unwrap();
    let tokens = [ZNN_TOKEN_STANDARD, QSR_TOKEN_STANDARD, unknown_zts];

    for i in 0..n_wrap {
        let (net_class, chain_id) = PAGING_NETWORKS[i % PAGING_NETWORKS.len()];
        let mut r = DefWrapTokenRequest {
            network_class: net_class,
            chain_id,
            id: Hash::new(format!("wrap {i}").as_bytes()),
            to_address: GoString::from(PAGING_EVM_ADDRESSES[(i / 2) % PAGING_EVM_ADDRESSES.len()]),
            token_standard: tokens[i % tokens.len()],
            token_address: GoString::from(PAGING_TOKEN_ADDRESS),
            amount: BigInt::from(1000 + i),
            fee: BigInt::from(i),
            signature: GoString::default(),
            creation_momentum_height: (1 + i / 4) as u64,
        };
        if i % 5 == 0 {
            r.token_address =
                GoString::from(PAGING_EVM_ADDRESSES[(i / 2 + 1) % PAGING_EVM_ADDRESSES.len()]);
        }
        if i % 3 != 1 {
            r.signature = GoString::from(format!("signature {i}"));
        }
        r.save(storage).unwrap();
    }

    for i in 0..n_unwrap {
        let (net_class, chain_id) = PAGING_NETWORKS[i % PAGING_NETWORKS.len()];
        let mut r = DefUnwrapTokenRequest {
            registration_momentum_height: ((i * 7) % 13) as u64,
            network_class: net_class,
            chain_id,
            transaction_hash: Hash::new(format!("unwrap {}", i / 2).as_bytes()),
            log_index: (i % 2) as u32,
            to_address: nom_addrs[(i / 3) % nom_addrs.len()],
            token_address: GoString::from(PAGING_TOKEN_ADDRESS),
            token_standard: tokens[i % tokens.len()],
            amount: BigInt::from(2000 + i),
            signature: GoString::default(),
            redeemed: (i % 2) as u8,
            revoked: ((i / 2) % 2) as u8,
        };
        if i % 7 == 3 {
            r.token_address = GoString::from(PAGING_EVM_ADDRESSES[0]);
        }
        if i % 4 == 0 {
            r.signature = GoString::from(nom_addrs[(i / 3 + 1) % nom_addrs.len()].bytes().to_vec());
        }
        r.save(storage).unwrap();
    }
}

fn paging_pages(n: usize) -> Vec<(u32, u32)> {
    let mut pages = Vec::new();
    for size in [0u32, 1, 2, 3, 7, 10, 16, n as u32, RPC_MAX_PAGE_SIZE] {
        let last = (n as u32).checked_div(size).map_or(2, |q| q + 2);
        for index in 0..=last {
            pages.push((index, size));
        }
        pages.push((u32::MAX, size));
    }
    pages
}

fn legacy_wrap_oracle(
    chain: &Arc<dyn Chain>,
    params: &Arc<ProtocolParams>,
    filter: impl Fn(&DefWrapTokenRequest) -> bool,
    reverse_before_slice: bool,
    page_index: u32,
    page_size: u32,
) -> Result<WrapTokenRequestList, RpcCallError> {
    if page_size > RPC_MAX_PAGE_SIZE {
        return Err(err_page_size_param_too_big().into());
    }
    let (_, ctx) = get_frontier_context(chain, params, BRIDGE_CONTRACT)?;
    let all = get_wrap_token_requests(&*ctx.storage()).map_err(RpcCallError::from_display)?;
    let mut filtered: Vec<DefWrapTokenRequest> = all.into_iter().filter(filter).collect();
    if reverse_before_slice {
        filtered.reverse();
    }
    let count = filtered.len();
    let (start, end) = get_range(page_index, page_size, count as u32);
    let momentum = ctx
        .get_frontier_momentum()
        .map_err(RpcCallError::from_display)?
        .ok_or_else(|| RpcCallError::default_code("frontier momentum not found"))?;
    let orch =
        get_orchestrator_info_variable(&*ctx.storage()).map_err(RpcCallError::from_display)?;
    let (_, token_ctx) = get_frontier_context(chain, params, TOKEN_CONTRACT)?;
    let mut list = Vec::with_capacity(end - start);
    for req in &filtered[start..end] {
        let token_info =
            zenon_abi::definition::get_token_info(&*token_ctx.storage(), req.token_standard)
                .ok()
                .map(|t| ledger_token_info_to_rpc(&t));
        let conf = countdown_from(
            req.creation_momentum_height,
            orch.confirmations_to_finality,
            momentum.height,
        );
        list.push(WrapTokenRequest {
            inner: req.clone(),
            token_info,
            confirmations_to_finality: conf,
        });
    }
    Ok(WrapTokenRequestList { count, list })
}

fn legacy_unwrap_oracle(
    chain: &Arc<dyn Chain>,
    params: &Arc<ProtocolParams>,
    to_address: Option<&str>,
    page_index: u32,
    page_size: u32,
) -> Result<UnwrapTokenRequestList, RpcCallError> {
    if page_size > RPC_MAX_PAGE_SIZE {
        return Err(err_page_size_param_too_big().into());
    }
    let (_, ctx) = get_frontier_context(chain, params, BRIDGE_CONTRACT)?;
    let all = get_unwrap_token_requests(&*ctx.storage()).map_err(RpcCallError::from_display)?;
    let mut filtered = Vec::new();
    for req in all {
        if let Some(target) = to_address {
            if !target.is_empty() && req.to_address.to_string() != target {
                continue;
            }
        }
        let Ok(net) = zenon_abi::definition::get_network_info_variable(
            &*ctx.storage(),
            req.network_class,
            req.chain_id,
        ) else {
            continue;
        };
        let Some(pair) = net
            .token_pairs
            .as_deref()
            .unwrap_or(&[])
            .iter()
            .find(|p| p.token_address == req.token_address)
        else {
            continue;
        };
        filtered.push((req, pair.clone()));
    }
    filtered.sort_by(|a, b| {
        b.0.registration_momentum_height
            .cmp(&a.0.registration_momentum_height)
    });
    let count = filtered.len();
    let (start, end) = get_range(page_index, page_size, count as u32);
    let momentum = ctx
        .get_frontier_momentum()
        .map_err(RpcCallError::from_display)?
        .ok_or_else(|| RpcCallError::default_code("frontier momentum not found"))?;
    let (_, token_ctx) = get_frontier_context(chain, params, TOKEN_CONTRACT)?;
    let mut list = Vec::with_capacity(end - start);
    for (req, pair) in &filtered[start..end] {
        let token_info =
            zenon_abi::definition::get_token_info(&*token_ctx.storage(), req.token_standard)
                .ok()
                .map(|t| ledger_token_info_to_rpc(&t));
        let red = countdown_from(
            req.registration_momentum_height,
            pair.redeem_delay,
            momentum.height,
        );
        list.push(UnwrapTokenRequest {
            inner: req.clone(),
            token_info,
            redeemable_in: red,
        });
    }
    Ok(UnwrapTokenRequestList { count, list })
}

#[test]
fn test_bridge_request_pages_match_full_decode_oracle() {
    let mock = new_mock_zenon_with_custom_epoch_duration(Duration::from_secs(3600));
    mock.insert_momentums_to(40);
    const N_WRAP: usize = 45;
    const N_UNWRAP: usize = 50;

    let storage = new_account_store(BRIDGE_CONTRACT, new_mem_db()).storage();
    stage_paging_fixture(&*storage, N_WRAP, N_UNWRAP);
    let overlay = OverlayChain::new(mock.chain());
    overlay.replace_storage(BRIDGE_CONTRACT, storage);
    let chain_dyn: Arc<dyn Chain> = Arc::clone(&overlay) as Arc<dyn Chain>;
    let params = mock.params();
    let b = BridgeApi::from_chain(Arc::clone(&chain_dyn), Arc::clone(&params));

    let all_unwrap = legacy_unwrap_oracle(&chain_dyn, &params, None, 0, RPC_MAX_PAGE_SIZE).unwrap();
    assert!(all_unwrap.count < N_UNWRAP && all_unwrap.count >= 20);

    let wrap_addrs = [
        "".to_owned(),
        PAGING_EVM_ADDRESSES[1][2..].to_uppercase(),
        format!("0x{}", PAGING_EVM_ADDRESSES[2][2..].to_uppercase()),
        "0x".to_owned(),
        "0x0000000000000000000000000000000000000000".to_owned(),
        PAGING_TOKEN_ADDRESS.to_owned(),
        PAGING_EVM_ADDRESSES[0].to_owned(),
        PAGING_EVM_ADDRESSES[1].to_owned(),
    ];
    let unwrap_addrs = [
        "".to_owned(),
        "nope".to_owned(),
        g::USER1.address.to_string().to_uppercase(),
        ZERO_ADDRESS.to_string(),
        BRIDGE_CONTRACT.to_string(),
        g::USER4.address.to_string(),
        g::USER1.address.to_string(),
        g::USER2.address.to_string(),
    ];

    for (index, size) in paging_pages(N_WRAP) {
        let got = b.get_all_wrap_token_requests(index, size).unwrap();
        let want = legacy_wrap_oracle(&chain_dyn, &params, |_| true, false, index, size).unwrap();
        assert_eq!(
            serde_json::to_value(&got).unwrap(),
            serde_json::to_value(&want).unwrap()
        );

        let got = b.get_all_unsigned_wrap_token_requests(index, size).unwrap();
        let want = legacy_wrap_oracle(
            &chain_dyn,
            &params,
            |r| r.signature.is_empty(),
            true,
            index,
            size,
        )
        .unwrap();
        assert_eq!(
            serde_json::to_value(&got).unwrap(),
            serde_json::to_value(&want).unwrap()
        );

        for addr in &wrap_addrs {
            let lower = addr.to_lowercase();
            let got = b
                .get_all_wrap_token_requests_by_to_address(addr, index, size)
                .unwrap();
            let want = legacy_wrap_oracle(
                &chain_dyn,
                &params,
                |r| lower.is_empty() || r.to_address.as_bytes() == lower.as_bytes(),
                false,
                index,
                size,
            )
            .unwrap();
            assert_eq!(
                serde_json::to_value(&got).unwrap(),
                serde_json::to_value(&want).unwrap()
            );

            for &(nc, cid) in &[PAGING_NETWORKS[0], PAGING_NETWORKS[1], (9, 9)] {
                let got = b
                    .get_all_wrap_token_requests_by_to_address_network_class_and_chain_id(
                        addr, nc, cid, index, size,
                    )
                    .unwrap();
                let want = legacy_wrap_oracle(
                    &chain_dyn,
                    &params,
                    |r| {
                        r.network_class == nc
                            && r.chain_id == cid
                            && (lower.is_empty() || r.to_address.as_bytes() == lower.as_bytes())
                    },
                    false,
                    index,
                    size,
                )
                .unwrap();
                assert_eq!(
                    serde_json::to_value(&got).unwrap(),
                    serde_json::to_value(&want).unwrap()
                );
            }
        }
    }

    for (index, size) in paging_pages(N_UNWRAP) {
        let got = b.get_all_unwrap_token_requests(index, size).unwrap();
        let want = legacy_unwrap_oracle(&chain_dyn, &params, None, index, size).unwrap();
        assert_eq!(
            serde_json::to_value(&got).unwrap(),
            serde_json::to_value(&want).unwrap()
        );

        for addr in &unwrap_addrs {
            let got = b
                .get_all_unwrap_token_requests_by_to_address(addr, index, size)
                .unwrap();
            let want = legacy_unwrap_oracle(&chain_dyn, &params, Some(addr), index, size).unwrap();
            assert_eq!(
                serde_json::to_value(&got).unwrap(),
                serde_json::to_value(&want).unwrap()
            );
        }
    }
    mock.stop_panic();
}

#[test]
fn test_bridge_request_pages_decode_only_what_they_need() {
    let mock = new_mock_zenon_with_custom_epoch_duration(Duration::from_secs(3600));
    mock.insert_momentums_to(40);
    let storage = new_account_store(BRIDGE_CONTRACT, new_mem_db()).storage();
    stage_paging_fixture(&*storage, 20, 20);

    let undecodable_wrap_key = join_bytes(&[&[1u8], b"9999999999999999999", &[0u8; HASH_SIZE]]);
    let undecodable_unwrap_key = join_bytes(&[&[2u8], &[0u8; HASH_SIZE], &[0u8; 4]]);
    storage.put(&undecodable_wrap_key, &[0xff]).unwrap();
    storage.put(&undecodable_unwrap_key, &[0xff]).unwrap();

    let overlay = OverlayChain::new(mock.chain());
    overlay.replace_storage(BRIDGE_CONTRACT, storage);
    let b = BridgeApi::from_chain(Arc::clone(&overlay) as Arc<dyn Chain>, mock.params());

    // First page does NOT decode the undecodable oldest wrap entry.
    let list = b.get_all_wrap_token_requests(0, 1).unwrap();
    assert_eq!(list.count, 21);
    assert_eq!(list.list.len(), 1);
    // Page holding the undecodable entry fails.
    assert!(b.get_all_wrap_token_requests(20, 1).is_err());

    // Destination filters skip undecodable entries that lack the destination bytes.
    let wrap_list = b
        .get_all_wrap_token_requests_by_to_address(PAGING_EVM_ADDRESSES[0], 0, 1)
        .unwrap();
    assert!(wrap_list.count > 0);
    b.get_all_wrap_token_requests_by_to_address_network_class_and_chain_id(
        PAGING_EVM_ADDRESSES[0],
        2,
        123,
        0,
        1,
    )
    .unwrap();
    let unwrap_list = b
        .get_all_unwrap_token_requests_by_to_address(&g::USER1.address.to_string(), 0, 1)
        .unwrap();
    assert!(unwrap_list.count > 0);

    // Getters that must decode every entry still fail.
    assert!(b.get_all_unsigned_wrap_token_requests(0, 1).is_err());
    assert!(b
        .get_all_wrap_token_requests_by_to_address_network_class_and_chain_id("", 2, 123, 0, 1)
        .is_err());
    assert!(b.get_all_unwrap_token_requests(0, 1).is_err());
    mock.stop_panic();
}

#[test]
fn test_bridge_request_pages_reject_malformed_keys() {
    let mock = new_mock_zenon_with_custom_epoch_duration(Duration::from_secs(3600));
    mock.insert_momentums_to(40);
    let source = new_account_store(BRIDGE_CONTRACT, new_mem_db()).storage();
    stage_paging_fixture(&*source, 1, 1);

    let mut wrap_val = Vec::new();
    scan_wrap_token_requests(&*source, |_, v| {
        wrap_val = v.to_vec();
        Ok(())
    })
    .unwrap();
    let mut unwrap_val = Vec::new();
    scan_unwrap_token_requests(&*source, |_, v| {
        unwrap_val = v.to_vec();
        Ok(())
    })
    .unwrap();

    for short in [0usize, 5, HASH_SIZE - 1] {
        let storage = new_account_store(BRIDGE_CONTRACT, new_mem_db()).storage();
        stage_paging_fixture(&*storage, 20, 0);
        let full_key = join_bytes(&[&[1u8], b"9999999999999999999", &[0u8; HASH_SIZE - 1]]);
        storage.put(&full_key[..20 + short], &wrap_val).unwrap();
        let overlay = OverlayChain::new(mock.chain());
        overlay.replace_storage(BRIDGE_CONTRACT, storage);
        let b = BridgeApi::from_chain(Arc::clone(&overlay) as Arc<dyn Chain>, mock.params());
        assert!(b.get_all_wrap_token_requests(0, 1).is_err());
        assert!(b
            .get_all_wrap_token_requests_by_to_address(PAGING_EVM_ADDRESSES[0], 0, 1)
            .is_err());
    }

    for len in [1usize, 33, 36] {
        let storage = new_account_store(BRIDGE_CONTRACT, new_mem_db()).storage();
        stage_paging_fixture(&*storage, 0, 20);
        let full_key = join_bytes(&[&[2u8], &[0u8; 36]]);
        storage.put(&full_key[..len], &unwrap_val).unwrap();
        let overlay = OverlayChain::new(mock.chain());
        overlay.replace_storage(BRIDGE_CONTRACT, storage);
        let b = BridgeApi::from_chain(Arc::clone(&overlay) as Arc<dyn Chain>, mock.params());
        assert!(b
            .get_all_unwrap_token_requests_by_to_address(&g::USER5.address.to_string(), 0, 1)
            .is_err());
    }
    mock.stop_panic();
}
