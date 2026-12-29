//! 1:1 port of Go `rpc/api/embedded/*_test.go` (all 22 tests across 8 files):
//! - `accelerator_test.go` (1)
//! - `bridge_unmarshal_test.go` (2)
//! - `bridge_countdown_getter_test.go` (1)
//! - `bridge_request_paging_test.go` (3)
//! - `collection_work_test.go` (3)
//! - `input_bounds_test.go` (4)
//! - `page_offset_test.go` (3)
//! - `plasma_test.go` (5)

use std::cmp::Reverse;
use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use zenon_abi::abi::AbiValue;
use zenon_abi::constants::{COST_PER_FUSION_UNIT, PILLAR_NAME_LENGTH_MAX, PROJECT_CREATION_AMOUNT};
use zenon_abi::definition::{
    encode_network_info, get_orchestrator_info_variable, get_pillar_epoch_history_entry_key,
    get_unwrap_token_requests, get_wrap_token_request_by_id, get_wrap_token_requests,
    scan_unwrap_token_requests, scan_wrap_token_requests, DefinitionError, FusionInfo,
    LastEpochUpdate, NetworkInfo, OrchestratorInfo, Phase as DefPhase, PillarEpochHistory,
    PillarVote, PlasmaVariables, RewardDepositHistory, TokenPair,
    UnwrapTokenRequest as DefUnwrapTokenRequest, VoteBreakdown,
    WrapTokenRequest as DefWrapTokenRequest, ABI_ACCELERATOR, ABI_SPORK, ACTIVE_STATUS,
    ADD_PHASE_METHOD_NAME, CREATE_PROJECT_METHOD_NAME, SPORK_ACTIVATE_METHOD_NAME,
    SPORK_CREATE_METHOD_NAME, VOTE_BY_PROD_ADDRESS_METHOD_NAME, VOTE_YES, VOTING_STATUS,
};
use zenon_abi::GoString;
use zenon_chain::account::{AccountStore, STORAGE_KEY_PREFIX};
use zenon_chain::{CacheReader, Chain, ChainError};
use zenon_common::bytes::join_bytes;
use zenon_common::math::{WireInt, I512, U256};
use zenon_common::params::{ProtocolParams, SporkKind};
use zenon_common::storage::{KvError, KvIter, KvRead, KvWrite, MemKv};
use zenon_common::sync::Mutex;
use zenon_common::types::{
    Address, Hash, HashHeight, ImplementedSpork, ZenonTokenStandard, ACCELERATOR_CONTRACT,
    BRIDGE_CONTRACT, HASH_SIZE, PILLAR_CONTRACT, PLASMA_CONTRACT, QSR_TOKEN_STANDARD,
    SPORK_CONTRACT, STAKE_CONTRACT, TOKEN_CONTRACT, ZERO_ADDRESS, ZNN_TOKEN_STANDARD,
};
use zenon_consensus::chain_ticker::{ConsensusChain, ConsensusMomentumStore};
use zenon_genesis::mock as g;
use zenon_nom::{AccountBlock, Momentum, BLOCK_TYPE_USER_RECEIVE, BLOCK_TYPE_USER_SEND};
use zenon_pow::dp::DynamicPlasma;

use crate::rpc::api::embedded::accelerator::{AcceleratorApi, Phase, Project, ProjectList};
use crate::rpc::api::embedded::bridge::{
    countdown_from, select_unsigned_wrap_requests, select_unwrap_requests, BridgeApi,
    UnwrapTokenRequest, UnwrapTokenRequestList, WrapTokenRequest, WrapTokenRequestList,
};
use crate::rpc::api::embedded::pillar::PillarApi;
use crate::rpc::api::embedded::plasma::{
    FusionEntry, FusionEntryList, GetRequiredParam, GetRequiredResult, PlasmaApi,
};
use crate::rpc::api::embedded::shared::{check_pillar_name, get_frontier_reward_by_page};
use crate::rpc::api::embedded::sorted_page::{PageWindow, MAX_HELD};
use crate::rpc::api::embedded::spork::SporkApi;
use crate::rpc::api::errors::{check_page_size, err_name_param_too_long};
use crate::rpc::api::ledger_types::ledger_token_info_to_rpc;
use crate::rpc::api::utils::{
    get_range, DynKv, Frontier, FrontierContext, FrontierSource, PinnedFrontier, RPC_MAX_PAGE_SIZE,
};
use crate::rpc::server::{Params, RpcCallError, RpcContext, ServiceRegistry};
use crate::zenon::mock::{
    new_mock_zenon, new_mock_zenon_with_custom_epoch_duration, new_mock_zenon_with_params,
    MockZenon, SKIP_VM_CHANGES,
};
use crate::zenon::Zenon;

// ---------------------------------------------------------------------------
// Synthetic frontier overlays (mirrors Go requiredPoWQuoteChain & countingChain)
// ---------------------------------------------------------------------------

/// Account key-value view serving contract storage (`[0x04] || key`) from `storage` (when the
/// account's storage is replaced) and everything else from `rest`, counting every storage read
/// and iteration (Go `countingDB`).
struct CountingAccountKv {
    address: Address,
    storage: Option<MemKv>,
    rest: DynKv,
    lookups: Arc<Mutex<HashMap<Address, usize>>>,
    on_read: Option<ReadHook>,
}

/// Called for every value and every listed entry that is read from a contract's storage, and at
/// the end of every list.
type ReadHook = Arc<dyn Fn() + Send + Sync>;

impl CountingAccountKv {
    fn count(&self, key: &[u8]) {
        if key.starts_with(STORAGE_KEY_PREFIX) {
            *self.lookups.lock().entry(self.address).or_insert(0) += 1;
        }
    }
}

impl KvRead for CountingAccountKv {
    fn get(&self, key: &[u8]) -> Result<Option<Vec<u8>>, KvError> {
        self.count(key);
        self.on_read.iter().for_each(|read| read());
        match (&self.storage, key.strip_prefix(STORAGE_KEY_PREFIX)) {
            (Some(storage), Some(inner)) => storage.get(inner),
            _ => self.rest.get(key),
        }
    }

    fn has(&self, key: &[u8]) -> Result<bool, KvError> {
        match (&self.storage, key.strip_prefix(STORAGE_KEY_PREFIX)) {
            (Some(storage), Some(inner)) => storage.has(inner),
            _ => self.rest.has(key),
        }
    }

    fn iter_prefix<'a>(&'a self, prefix: &[u8]) -> Result<KvIter<'a>, KvError> {
        self.count(prefix);
        match (&self.storage, prefix.strip_prefix(STORAGE_KEY_PREFIX)) {
            (Some(storage), Some(inner)) => {
                let items: Vec<_> = storage
                    .iter_prefix(inner)?
                    .map(|item| item.map(|(k, v)| (join_bytes(&[STORAGE_KEY_PREFIX, &k]), v)))
                    .collect();
                let (on_item, on_end) = (self.on_read.clone(), self.on_read.clone());
                let end = std::iter::once(()).filter_map(move |()| {
                    on_end.iter().for_each(|read| read());
                    None
                });
                let items = items.into_iter().inspect(move |_| {
                    on_item.iter().for_each(|read| read());
                });
                Ok(Box::new(items.chain(end)))
            }
            _ => self.rest.iter_prefix(prefix),
        }
    }
}

/// Cache store pinned to one momentum with fixed fusion and dynamic-plasma spork state.
struct QuoteCache {
    id: HashHeight,
    active: bool,
    fused: U256,
    dp_spork_id: Hash,
}

impl CacheReader for QuoteCache {
    fn identifier(&self) -> HashHeight {
        self.id
    }
    fn get_stake_beneficial_amount(&self, _address: Address) -> Result<U256, ChainError> {
        Ok(self.fused)
    }
    fn get_chain_plasma(&self, _address: Address) -> Result<U256, ChainError> {
        Ok(U256::ZERO)
    }
    fn is_spork_active(&self, implemented: &ImplementedSpork) -> Result<bool, ChainError> {
        Ok(self.active && implemented.spork_id == self.dp_spork_id)
    }
}

/// Delegating frontier overlay used by embedded RPC unit tests to substitute the frontier
/// momentum, contract storage and cache stores, and to count store/storage lookups.
struct OverlayFrontier {
    params: Arc<ProtocolParams>,
    frontier_override: Option<Momentum>,
    state: OverlayState,
    store_handle_lookups: AtomicUsize,
}

/// What an [`OverlayFrontier`] has at every frontier.
#[derive(Clone)]
struct OverlayState {
    chain: Arc<Chain>,
    replaced_storage: Arc<Mutex<HashMap<Address, MemKv>>>,
    cache: Option<Option<Arc<dyn CacheReader>>>,
    storage_lookups: Arc<Mutex<HashMap<Address, usize>>>,
    on_read: Option<ReadHook>,
    /// The accounts that were laid over the frontier.
    accounts: Arc<Mutex<Vec<Address>>>,
    cache_lookups: Arc<AtomicUsize>,
}

impl OverlayFrontier {
    fn builder(chain: Arc<Chain>, params: Arc<ProtocolParams>) -> Self {
        Self {
            params,
            frontier_override: None,
            state: OverlayState {
                chain,
                replaced_storage: Arc::default(),
                cache: None,
                storage_lookups: Arc::default(),
                on_read: None,
                accounts: Arc::default(),
                cache_lookups: Arc::default(),
            },
            store_handle_lookups: AtomicUsize::new(0),
        }
    }

    fn new(chain: Arc<Chain>, params: Arc<ProtocolParams>) -> Arc<Self> {
        Arc::new(Self::builder(chain, params))
    }

    fn with_frontier(mut self, frontier: Momentum) -> Self {
        self.frontier_override = Some(frontier);
        self
    }

    /// Replaces `addr`'s account with a fresh one whose contract storage is `storage`.
    fn with_storage(self, addr: Address, storage: MemKv) -> Self {
        self.replace_storage(addr, storage);
        self
    }

    fn with_cache(mut self, cache: Option<Arc<dyn CacheReader>>) -> Self {
        self.state.cache = Some(cache);
        self
    }

    fn with_read_hook(mut self, on_read: ReadHook) -> Self {
        self.state.on_read = Some(on_read);
        self
    }

    fn replace_storage(&self, addr: Address, storage: MemKv) {
        self.state.replaced_storage.lock().insert(addr, storage);
    }

    fn store_lookups(&self) -> usize {
        self.store_handle_lookups.load(Ordering::Acquire)
    }

    fn storage_lookups_on(&self, addr: Address) -> usize {
        *self.state.storage_lookups.lock().get(&addr).unwrap_or(&0)
    }

    fn reset_lookups(&self) {
        self.store_handle_lookups.store(0, Ordering::Release);
        self.state.storage_lookups.lock().clear();
    }
}

impl FrontierSource for OverlayFrontier {
    fn frontier(&self) -> Result<Frontier, RpcCallError> {
        self.store_handle_lookups.fetch_add(1, Ordering::AcqRel);
        let momentum = match self.frontier_override {
            Some(ref m) => m.clone(),
            None => self
                .state
                .chain
                .get_frontier_momentum_store()
                .ok_or_else(|| RpcCallError::default_code("momentum pool closed"))?
                .get_frontier_momentum()
                .map_err(RpcCallError::from_display)?
                .ok_or_else(|| RpcCallError::default_code("frontier momentum is missing"))?,
        };
        Ok(Frontier::new(
            momentum,
            Arc::new(self.state.clone()),
            Arc::clone(&self.params),
        ))
    }

    fn committed_context(
        &self,
        _: Address,
    ) -> Result<Option<(Momentum, FrontierContext)>, RpcCallError> {
        Ok(None)
    }
}

impl PinnedFrontier for OverlayState {
    fn account(&self, address: Address) -> Result<AccountStore<DynKv>, RpcCallError> {
        self.accounts.lock().push(address);
        Ok(self.latest_account(address))
    }

    fn confirmed_account(&self, address: Address) -> AccountStore<DynKv> {
        self.latest_account(address)
    }

    fn latest_account(&self, address: Address) -> AccountStore<DynKv> {
        let storage = self.replaced_storage.lock().get(&address).cloned();
        let rest: DynKv = if storage.is_some() {
            Arc::new(MemKv::new())
        } else {
            Arc::new(self.chain.get_frontier_account_store(address).into_inner())
        };
        let kv = CountingAccountKv {
            address,
            storage,
            rest,
            lookups: Arc::clone(&self.storage_lookups),
            on_read: self.on_read.clone(),
        };
        AccountStore::new(address, Arc::new(kv))
    }

    fn cache_store(&self) -> Result<Option<Arc<dyn CacheReader>>, RpcCallError> {
        self.cache_lookups.fetch_add(1, Ordering::AcqRel);
        Ok(match self.cache {
            Some(ref cache) => cache.clone(),
            None => self.chain.get_frontier_cache_store(),
        })
    }

    fn consensus_store(&self) -> Arc<dyn ConsensusMomentumStore> {
        ConsensusChain::get_frontier_momentum_store(&*self.chain).expect("the pool is open")
    }
}

/// Writes contract-storage entries through `f` into a fresh in-memory store.
fn storage_with(f: impl FnOnce(&mut dyn KvWrite)) -> MemKv {
    let mut kv = MemKv::new();
    f(&mut kv);
    kv
}

// ---------------------------------------------------------------------------
// 1. accelerator_test.go (1 test)
// ---------------------------------------------------------------------------

#[test]
fn test_project_unmarshal_fresh_receiver() {
    let original = Project {
        id: Hash::new(&[1]),
        owner: ACCELERATOR_CONTRACT,
        name: GoString::from("project"),
        description: GoString::new(),
        url: GoString::new(),
        znn_funds_needed: WireInt::from(100_i64),
        qsr_funds_needed: WireInt::from(200_i64),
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
        phases: vec![Phase {
            phase: DefPhase {
                id: Hash::new(&[2]),
                project_id: Hash::new(&[1]),
                name: GoString::from("phase"),
                description: GoString::default(),
                url: GoString::default(),
                znn_funds_needed: I512::from(10_i64),
                qsr_funds_needed: I512::from(20_i64),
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
        }],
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
        assert_eq!(w.inner.amount, I512::ZERO);
        assert_eq!(w.inner.fee, I512::ZERO);
        assert_eq!(w.confirmations_to_finality, 0);
        assert!(w.token_info.is_none());
    }
}

#[test]
fn test_unwrap_token_request_unmarshal_empty() {
    for input in ["{}", "null"] {
        let u: UnwrapTokenRequest =
            serde_json::from_str(input).unwrap_or_else(|e| panic!("input {input}: {e}"));
        assert_eq!(u.inner.amount, I512::ZERO);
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
    base: &Arc<Chain>,
    params: &Arc<ProtocolParams>,
    height: u64,
    creation: u64,
) -> (Arc<OverlayFrontier>, Hash, Hash) {
    let wrap_id = Hash::new(b"wrap");
    let unwrap_tx = Hash::new(b"unwrap");
    let mut storage = MemKv::new();

    OrchestratorInfo {
        window_size: 10,
        key_gen_threshold: 1,
        confirmations_to_finality: BRIDGE_COUNTDOWN_DELAY,
        estimated_momentum_time: 10,
        allow_key_gen_height: 0,
    }
    .save(&mut storage)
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
            min_amount: I512::from(1_i64),
            fee_percentage: 0,
            redeem_delay: BRIDGE_COUNTDOWN_DELAY,
            metadata: GoString::from("{}"),
        }]),
    })
    .unwrap();
    net_var.save(&mut storage).unwrap();

    DefWrapTokenRequest {
        network_class: BRIDGE_COUNTDOWN_NETWORK_CLASS,
        chain_id: BRIDGE_COUNTDOWN_CHAIN_ID,
        id: wrap_id,
        to_address: GoString::from("0xb794f5ea0ba39494ce839613fffba74279579268"),
        token_standard: ZNN_TOKEN_STANDARD,
        token_address: GoString::from("0x5fbdb2315678afecb367f032d93f642f64180aa3"),
        amount: I512::from(100_i64),
        fee: I512::ZERO,
        signature: GoString::default(),
        creation_momentum_height: creation,
    }
    .save(&mut storage)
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
        amount: I512::from(100_i64),
        signature: GoString::default(),
        redeemed: 0,
        revoked: 0,
    }
    .save(&mut storage)
    .unwrap();

    let overlay = Arc::new(
        OverlayFrontier::builder(Arc::clone(base), Arc::clone(params))
            .with_frontier(Momentum {
                height,
                ..Default::default()
            })
            .with_storage(BRIDGE_CONTRACT, storage),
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
        let (overlay, wrap_id, unwrap_tx) =
            bridge_countdown_chain(&mock.chain(), &mock.params(), height, creation);
        let bridge_api = BridgeApi::from_source(mock.params(), overlay);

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
    base: &Arc<Chain>,
    params: &Arc<ProtocolParams>,
    contract: Address,
    user: Address,
    pillar_name: &str,
    last_epoch: i64,
) -> Arc<OverlayFrontier> {
    let mut storage = MemKv::new();
    LastEpochUpdate { last_epoch }.save(&mut storage).unwrap();
    for e in 0..=(last_epoch as u64) {
        RewardDepositHistory {
            epoch: e,
            address: user,
            znn: I512::from((e + 1) as i64),
            qsr: I512::ZERO,
        }
        .save(&mut storage)
        .unwrap();
        PillarEpochHistory {
            name: GoString::from(pillar_name),
            epoch: e,
            give_block_reward_percentage: 0,
            give_delegate_reward_percentage: 0,
            produced_block_num: (e + 1) as i32,
            expected_block_num: 0,
            weight: I512::ZERO,
        }
        .save(&mut storage)
        .unwrap();
    }
    Arc::new(
        OverlayFrontier::builder(Arc::clone(base), Arc::clone(params))
            .with_frontier(Momentum {
                height: 1,
                ..Default::default()
            })
            .with_storage(contract, storage),
    )
}

#[test]
fn test_reward_history_page_large_index_does_not_wrap() {
    let mock = new_mock_zenon();
    let user = Address::from_bytes(&[
        0, 0x73, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
    ])
    .unwrap();
    let chain = epoch_history_chain(&mock.chain(), &mock.params(), STAKE_CONTRACT, user, "p", 9);

    let result = get_frontier_reward_by_page(
        &RpcContext::default(),
        &*chain,
        STAKE_CONTRACT,
        user,
        4_194_304,
        1024,
    )
    .unwrap();
    assert!(result.list.is_empty());

    let result =
        get_frontier_reward_by_page(&RpcContext::default(), &*chain, STAKE_CONTRACT, user, 1, 4)
            .unwrap();
    assert_eq!(result.list.len(), 4);
    assert_eq!(result.list[0].epoch, 5);
    assert_eq!(result.list[3].epoch, 2);

    let result =
        get_frontier_reward_by_page(&RpcContext::default(), &*chain, STAKE_CONTRACT, user, 2, 4)
            .unwrap();
    assert_eq!(result.list.len(), 2);
    assert_eq!(result.list[0].epoch, 1);

    let result =
        get_frontier_reward_by_page(&RpcContext::default(), &*chain, STAKE_CONTRACT, user, 3, 4)
            .unwrap();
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
    let chain = epoch_history_chain(&mock.chain(), &mock.params(), PILLAR_CONTRACT, user, "p", 9);
    let pillar_api = PillarApi::from_source(&(mock.clone() as Arc<dyn Zenon>), chain);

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

    let stake_chain = epoch_history_chain(&mock.chain(), &params, STAKE_CONTRACT, user, "p", 9);
    let mut reward_epochs = Vec::new();
    for page in 0u32.. {
        let res = get_frontier_reward_by_page(
            &RpcContext::default(),
            &*stake_chain,
            STAKE_CONTRACT,
            user,
            page,
            3,
        )
        .unwrap();
        assert_eq!(res.count, 10);
        if res.list.is_empty() {
            break;
        }
        reward_epochs.extend(res.list.iter().map(|e| e.epoch));
    }
    assert_eq!(reward_epochs, vec![9, 8, 7, 6, 5, 4, 3, 2, 1, 0]);

    let pillar_chain = epoch_history_chain(&mock.chain(), &params, PILLAR_CONTRACT, user, "p", 9);
    let pillar_api = PillarApi::from_source(&(mock.clone() as Arc<dyn Zenon>), pillar_chain);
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

/// Port of Go `TestPillarEpochHistory{GoZenonParityGrid,LastEpochEdges,BoundedReads}`: a page is
/// one entry for each of its epochs, made of the pillar's own record if there is one, and costs one
/// read for each, whatever else is stored.
#[test]
fn test_pillar_epoch_history_reads_only_the_records_of_its_page() {
    let mock = new_mock_zenon_with_custom_epoch_duration(Duration::from_secs(3600));
    let reads = Arc::new(AtomicUsize::new(0));
    let counted = Arc::clone(&reads);
    let overlay =
        OverlayFrontier::builder(mock.chain(), mock.params()).with_read_hook(Arc::new(move || {
            counted.fetch_add(1, Ordering::AcqRel);
        }));
    let overlay = Arc::new(overlay);
    let zenon = Arc::clone(&mock) as Arc<dyn Zenon>;
    let api = PillarApi::from_source(&zenon, Arc::clone(&overlay) as Arc<dyn FrontierSource>);

    let record = |name: &str, epoch: u64, seed: u8| PillarEpochHistory {
        name: GoString::from(name),
        epoch,
        give_block_reward_percentage: seed,
        give_delegate_reward_percentage: seed + 50,
        produced_block_num: i32::from(seed) * 10 + 1,
        expected_block_num: i32::from(seed) * 10 + 2,
        weight: I512::from(i64::from(seed) * 1_000_000 + 7),
    };
    // "Late" has been there since epoch 4 and has no records for two epochs since. Other names start
    // like it, and there is a record that comes after the last epoch.
    let mut records: Vec<_> = [4, 5, 7, 9, 12]
        .map(|epoch| record("Late", epoch, epoch as u8))
        .into();
    records.extend([
        record("LateX", 6, 20),
        record("LateX", 8, 21),
        record("Lat", 3, 22),
    ]);
    for epoch in 0..10 {
        records.push(record("Full", epoch, 30 + epoch as u8));
        records.extend((0..20).map(|i| record(&format!("Filler{i:02}"), epoch, 40 + i)));
    }
    let top = i64::MAX as u64;
    records.push(record("Late", top, 90));

    for last_epoch in [
        None,
        Some(0),
        Some(9),
        Some(i64::MAX),
        Some(-2),
        Some(i64::MIN),
    ] {
        let mut storage = MemKv::new();
        for record in &records {
            record.save(&mut storage).unwrap();
        }
        // A record of another pillar that cannot be read, and an empty one, which is none.
        let broken = get_pillar_epoch_history_entry_key(9, "Broken");
        storage.put(&broken, &[1, 2, 3]).unwrap();
        let empty = get_pillar_epoch_history_entry_key(9, "Empty");
        storage.put(&empty, &[]).unwrap();
        if let Some(last_epoch) = last_epoch {
            LastEpochUpdate { last_epoch }.save(&mut storage).unwrap();
        }
        overlay.replace_storage(PILLAR_CONTRACT, storage);

        let last = last_epoch.unwrap_or(-1);
        let of_broken = api.get_pillar_epoch_history("Broken", 0, 1);
        assert_eq!(of_broken.is_err(), last == 9, "only its own page");
        for name in [
            "Late", "LateX", "Lat", "Full", "Filler07", "Unknown", "", "Empty",
        ] {
            for (index, size) in [0, 1, 2, 3, 9, 10, 1 << 22, u32::MAX]
                .into_iter()
                .flat_map(|index| [0, 1, 3, 4, 10, 1024].map(|size| (index, size)))
            {
                if size == 1024 && last == i64::MAX && name != "Late" {
                    continue;
                }
                let newest = i128::from(last) - i128::from(index) * i128::from(size);
                let want: Vec<_> = (0..i128::from(size))
                    .map(|i| newest - i)
                    .take_while(|epoch| last >= 0 && *epoch >= 0)
                    .map(|epoch| {
                        let own = |r: &&PillarEpochHistory| {
                            r.name.as_bytes() == name.as_bytes() && i128::from(r.epoch) == epoch
                        };
                        records
                            .iter()
                            .find(own)
                            .cloned()
                            .unwrap_or(PillarEpochHistory {
                                give_block_reward_percentage: 0,
                                give_delegate_reward_percentage: 0,
                                produced_block_num: 0,
                                expected_block_num: 0,
                                weight: I512::ZERO,
                                ..record(name, epoch as u64, 0)
                            })
                    })
                    .collect();
                reads.store(0, Ordering::Release);
                let page = api.get_pillar_epoch_history(name, index, size).unwrap();
                let what = format!("{name}, page {index} of {size}, last epoch {last_epoch:?}");
                assert_eq!(page.count, last.wrapping_add(1), "{what}");
                assert!(page.list == want, "{what}: {:?}", page.list);
                assert_eq!(reads.load(Ordering::Acquire), 1 + want.len(), "{what}");
            }
        }
    }
    mock.stop_panic();
}

#[test]
fn test_pillar_epoch_history_rejects_oversized_name_before_reading_state() {
    let mock = new_mock_zenon();
    let user = Address::from_bytes(&[
        0, 0x73, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
    ])
    .unwrap();
    let chain = epoch_history_chain(&mock.chain(), &mock.params(), PILLAR_CONTRACT, user, "p", 9);
    let pillar_api = PillarApi::from_source(
        &(mock.clone() as Arc<dyn Zenon>),
        Arc::clone(&chain) as Arc<dyn FrontierSource>,
    );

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
    let storage = storage_with(|kv| {
        PillarVote {
            id,
            name: GoString::from("p"),
            vote: VOTE_YES,
        }
        .save(kv)
        .unwrap();
    });
    let chain = Arc::new(
        OverlayFrontier::builder(mock.chain(), mock.params())
            .with_frontier(Momentum {
                height: 1,
                ..Default::default()
            })
            .with_storage(ACCELERATOR_CONTRACT, storage),
    );
    let accel_api = AcceleratorApi::from_source(Arc::clone(&chain) as Arc<dyn FrontierSource>);

    let too_long = "n".repeat(PILLAR_NAME_LENGTH_MAX + 1);
    let err = accel_api.get_pillar_votes(&too_long, &[id]).unwrap_err();
    assert_eq!(err.message(), err_name_param_too_long().message());
    assert_eq!(chain.store_lookups(), 0);

    // The list is bounded where it is decoded, before the state is read.
    let registry = ServiceRegistry::new();
    registry.register_name("accelerator", &accel_api).unwrap();
    let votes = registry
        .callback("accelerator.getPillarVotes")
        .expect("getPillarVotes is registered");
    let too_many = vec![Hash::ZERO; (RPC_MAX_PAGE_SIZE + 1) as usize];
    let runtime = tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap();
    let err = runtime
        .block_on(votes.call_method(
            RpcContext::default(),
            "getPillarVotes",
            Params::from_values(vec!["p".into(), serde_json::json!(too_many)]),
        ))
        .unwrap_err();
    assert_eq!(err.message(), "hashes count 1025 exceeds max 1024");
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
    base: &Arc<Chain>,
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
    let fused = U256::from(units)
        .checked_mul_u64(COST_PER_FUSION_UNIT)
        .expect("fused amount fits U256");
    let dp_id = params.spork_ids.dynamic_plasma.spork_id;
    let cache: Arc<dyn CacheReader> = Arc::new(QuoteCache {
        id: frontier.identifier(),
        active,
        fused,
        dp_spork_id: dp_id,
    });
    let overlay = Arc::new(
        OverlayFrontier::builder(Arc::clone(base), Arc::clone(params))
            .with_frontier(frontier.clone())
            .with_storage(self_addr, MemKv::new())
            .with_cache(Some(cache)),
    );
    let api = PlasmaApi::from_source(Arc::clone(params), overlay);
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
        qsr_amount: WireInt::from(5000_i64),
        count: 1,
        fusions: vec![FusionEntry {
            qsr_amount: WireInt::from(5000_i64),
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
    let overlay = Arc::new(
        OverlayFrontier::builder(mock.chain(), mock.params())
            .with_frontier(frontier)
            .with_storage(self_addr, MemKv::new())
            .with_cache(None),
    );
    let api = PlasmaApi::from_source(mock.params(), overlay);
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

/// What an account has fused is in the cache, so the plasma contract is not opened (go-zenon-v1
/// `newRPCVmContext`, without the pool), and the cache only once.
/// A chain that has nothing to read.
struct NoFrontier;

impl FrontierSource for NoFrontier {
    fn frontier(&self) -> Result<Frontier, RpcCallError> {
        Err(RpcCallError::default_code("no frontier"))
    }
    fn committed_context(
        &self,
        _address: Address,
    ) -> Result<Option<(Momentum, FrontierContext)>, RpcCallError> {
        Err(RpcCallError::default_code("no frontier"))
    }
}

/// As `getRequiredPoWForAccountBlock` in `api_plasma.go`: what is wrong with the question is said
/// before the chain is asked.
#[test]
fn a_send_without_a_recipient_is_refused_before_the_chain_is_read() {
    let mock = new_mock_zenon();
    let api = PlasmaApi::from_source(mock.params(), Arc::new(NoFrontier));
    let refusal = |block_type, to_addr| {
        api.get_required_pow_for_account_block(GetRequiredParam {
            self_addr: g::USER1.address,
            block_type,
            to_addr,
            data: Vec::new(),
        })
        .unwrap_err()
        .message()
        .to_string()
    };
    assert_eq!(refusal(BLOCK_TYPE_USER_SEND, None), "toAddress is nil");
    let recipient = Some(g::USER2.address);
    assert_eq!(refusal(BLOCK_TYPE_USER_SEND, recipient), "no frontier");
    assert_eq!(refusal(BLOCK_TYPE_USER_RECEIVE, None), "no frontier");
    mock.stop_panic();
}

#[test]
fn the_plasma_of_an_account_takes_one_cache_and_no_contract() {
    let mock = new_mock_zenon();
    let overlay = OverlayFrontier::new(mock.chain(), mock.params());
    let api = PlasmaApi::from_source(
        mock.params(),
        Arc::clone(&overlay) as Arc<dyn FrontierSource>,
    );
    let user = g::USER1.address;
    api.get(user).unwrap();
    assert_eq!(overlay.state.cache_lookups.load(Ordering::Acquire), 1);
    api.get_required_pow_for_account_block(GetRequiredParam {
        self_addr: user,
        block_type: BLOCK_TYPE_USER_SEND,
        to_addr: Some(user),
        data: Vec::new(),
    })
    .unwrap();
    assert_eq!(overlay.state.cache_lookups.load(Ordering::Acquire), 2);
    assert_eq!(*overlay.state.accounts.lock(), []);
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

fn stage_wrap_requests(storage: &mut dyn KvWrite, n: usize) -> Vec<Hash> {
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
            amount: I512::from((i + 1) as i64),
            fee: I512::ZERO,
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
    let mut storage = MemKv::new();
    let mut unsigned = stage_wrap_requests(&mut storage, 10);
    // Of one height, the greatest id comes first (go-zenon-v1 `compareUnsignedWrapSortKeys`).
    let first = get_wrap_token_request_by_id(&storage, unsigned[0]).unwrap();
    let mut same_height = vec![first.id];
    for i in 100..103u8 {
        let id = Hash::new(&[i]);
        let request = DefWrapTokenRequest {
            id,
            ..first.clone()
        };
        request.save(&mut storage).unwrap();
        same_height.push(id);
    }
    same_height.sort_by(|a, b| b.cmp(a));
    unsigned.splice(..1, same_height);

    let requests = get_wrap_token_requests(&storage).unwrap();
    assert_eq!(requests.len(), 13);
    assert!(requests.is_sorted_by_key(|request| Reverse(request.creation_momentum_height)));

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

    let select = |page_index, page_size, max_held| {
        let page = PageWindow::new(page_index, page_size);
        let call = RpcContext::default();
        select_unsigned_wrap_requests(&call, &storage, page, max_held).unwrap()
    };
    let (full, count) = select(0, 20, MAX_HELD);
    assert_eq!(count, unsigned.len());
    assert_eq!(full.iter().map(|r| r.id).collect::<Vec<_>>(), unsigned);

    for max_held in [1, 2, 5, MAX_HELD] {
        for page_size in 0..=8u32 {
            for page_index in 0..=8u32 {
                let (page, count) = select(page_index, page_size, max_held);
                let (want_ids, want_count) = legacy(page_index, page_size);
                assert_eq!(count, want_count);
                assert_eq!(page.iter().map(|r| r.id).collect::<Vec<_>>(), want_ids);
            }
        }
    }
}

#[test]
fn test_bridge_unsigned_wrap_requests_enrich_only_the_page() {
    let mock = new_mock_zenon_with_custom_epoch_duration(Duration::from_secs(3600));
    mock.insert_momentums_to(40);

    let mut storage = MemKv::new();
    let unsigned = stage_wrap_requests(&mut storage, 10);
    let overlay = OverlayFrontier::new(mock.chain(), mock.params());
    overlay.replace_storage(BRIDGE_CONTRACT, storage);
    let b = BridgeApi::from_source(
        mock.params(),
        Arc::clone(&overlay) as Arc<dyn FrontierSource>,
    );

    let get = |page_index: u32, page_size: u32| -> (WrapTokenRequestList, usize) {
        overlay.reset_lookups();
        let list = b
            .get_all_unsigned_wrap_token_requests(page_index, page_size)
            .unwrap();
        assert_eq!(list.count, unsigned.len());
        assert_eq!(overlay.store_lookups(), 1, "one frontier for one answer");
        (list, overlay.storage_lookups_on(TOKEN_CONTRACT))
    };

    let (list, token_lookups) = get(0, 2);
    assert_eq!(
        list.list.iter().map(|r| r.inner.id).collect::<Vec<_>>(),
        unsigned[..2]
    );
    assert_eq!(token_lookups, 1, "one state of the tokens for one answer");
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
            amount: WireInt::from_u256(PROJECT_CREATION_AMOUNT),
            data: ABI_ACCELERATOR
                .pack_method(
                    CREATE_PROJECT_METHOD_NAME,
                    &[
                        AbiValue::String(format!("Project {i}")),
                        AbiValue::String("description".to_owned()),
                        AbiValue::String("test.com".to_owned()),
                        AbiValue::BigInt(I512::from(100_i64)),
                        AbiValue::BigInt(I512::from(1000_i64)),
                    ],
                )
                .unwrap(),
            ..Default::default()
        });
    }

    let overlay = OverlayFrontier::new(mock.chain(), mock.params());
    let accel_api = AcceleratorApi::from_source(Arc::clone(&overlay) as Arc<dyn FrontierSource>);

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
                    AbiValue::BigInt(I512::from(10_i64)),
                    AbiValue::BigInt(I512::from(10_i64)),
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
    assert_eq!(full.list[0].phases[0].phase.name, "Phase 1");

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

fn stage_paging_fixture(storage: &mut dyn KvWrite, n_wrap: usize, n_unwrap: usize) {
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
                min_amount: I512::from(1_i64),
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
            amount: I512::from((1000 + i) as i64),
            fee: I512::from((i) as i64),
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
            amount: I512::from((2000 + i) as i64),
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
    source: &dyn FrontierSource,
    filter: impl Fn(&DefWrapTokenRequest) -> bool,
    reverse_before_slice: bool,
    page_index: u32,
    page_size: u32,
) -> Result<WrapTokenRequestList, RpcCallError> {
    check_page_size(page_size, RPC_MAX_PAGE_SIZE)?;
    let (_, ctx) = source.frontier_context(BRIDGE_CONTRACT)?;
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
    let (_, token_ctx) = source.frontier_context(TOKEN_CONTRACT)?;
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
    source: &dyn FrontierSource,
    to_address: Option<&str>,
    page_index: u32,
    page_size: u32,
) -> Result<UnwrapTokenRequestList, RpcCallError> {
    check_page_size(page_size, RPC_MAX_PAGE_SIZE)?;
    let (_, ctx) = source.frontier_context(BRIDGE_CONTRACT)?;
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
    filtered.sort_by_key(|(req, _)| {
        (
            Reverse(req.registration_momentum_height),
            req.transaction_hash,
            req.log_index,
        )
    });
    let count = filtered.len();
    let (start, end) = get_range(page_index, page_size, count as u32);
    let momentum = ctx
        .get_frontier_momentum()
        .map_err(RpcCallError::from_display)?
        .ok_or_else(|| RpcCallError::default_code("frontier momentum not found"))?;
    let (_, token_ctx) = source.frontier_context(TOKEN_CONTRACT)?;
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

    let mut storage = MemKv::new();
    stage_paging_fixture(&mut storage, N_WRAP, N_UNWRAP);
    let overlay = OverlayFrontier::new(mock.chain(), mock.params());
    overlay.replace_storage(BRIDGE_CONTRACT, storage);
    let chain_dyn: &dyn FrontierSource = &*overlay;
    let b = BridgeApi::from_source(
        mock.params(),
        Arc::clone(&overlay) as Arc<dyn FrontierSource>,
    );

    let all_unwrap = legacy_unwrap_oracle(chain_dyn, None, 0, RPC_MAX_PAGE_SIZE).unwrap();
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
        let want = legacy_wrap_oracle(chain_dyn, |_| true, false, index, size).unwrap();
        assert_eq!(
            serde_json::to_value(&got).unwrap(),
            serde_json::to_value(&want).unwrap()
        );

        let got = b.get_all_unsigned_wrap_token_requests(index, size).unwrap();
        let want =
            legacy_wrap_oracle(chain_dyn, |r| r.signature.is_empty(), true, index, size).unwrap();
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
                chain_dyn,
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
                    chain_dyn,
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
        let want = legacy_unwrap_oracle(chain_dyn, None, index, size).unwrap();
        assert_eq!(
            serde_json::to_value(&got).unwrap(),
            serde_json::to_value(&want).unwrap()
        );

        for addr in &unwrap_addrs {
            let got = b
                .get_all_unwrap_token_requests_by_to_address(addr, index, size)
                .unwrap();
            let want = legacy_unwrap_oracle(chain_dyn, Some(addr), index, size).unwrap();
            assert_eq!(
                serde_json::to_value(&got).unwrap(),
                serde_json::to_value(&want).unwrap()
            );
        }
    }
    mock.stop_panic();
}

/// Pages behind more requests than are held at once (`TestLUP194BridgeListPaginationParity` with a
/// small window, `TestLUP194UnwrapLogIndexTieBreakAcrossPageBoundary`).
#[test]
fn test_bridge_requests_far_back_are_found_in_steps() {
    let mock = new_mock_zenon_with_custom_epoch_duration(Duration::from_secs(3600));
    mock.insert_momentums_to(40);
    let mut storage = MemKv::new();
    stage_paging_fixture(&mut storage, 45, 50);
    // Keys of such heights are not in the order of the heights.
    for (i, height) in [0, 1 << 62, u64::MAX].into_iter().enumerate() {
        DefWrapTokenRequest {
            network_class: 2,
            chain_id: 123,
            id: Hash::new(&[i as u8]),
            to_address: GoString::default(),
            token_standard: ZNN_TOKEN_STANDARD,
            token_address: GoString::default(),
            amount: I512::ZERO,
            fee: I512::ZERO,
            signature: GoString::default(),
            creation_momentum_height: height,
        }
        .save(&mut storage)
        .unwrap();
    }
    // The same transaction and height, told apart by the log index alone.
    for log_index in [256, 9, 1] {
        DefUnwrapTokenRequest {
            registration_momentum_height: 5,
            network_class: 2,
            chain_id: 123,
            transaction_hash: Hash::new(b"tie"),
            log_index,
            to_address: g::USER1.address,
            token_address: GoString::from(PAGING_TOKEN_ADDRESS),
            token_standard: ZNN_TOKEN_STANDARD,
            amount: I512::ZERO,
            signature: GoString::default(),
            redeemed: 0,
            revoked: 0,
        }
        .save(&mut storage)
        .unwrap();
    }
    let overlay = OverlayFrontier::new(mock.chain(), mock.params());
    overlay.replace_storage(BRIDGE_CONTRACT, storage.clone());
    let source: &dyn FrontierSource = &*overlay;
    let call = RpcContext::default();

    let mut wraps = get_wrap_token_requests(&storage).unwrap();
    wraps.retain(|wrap| wrap.signature.is_empty());
    wraps.sort_by_key(|wrap| (wrap.creation_momentum_height, Reverse(wrap.id)));
    let user = g::USER1.address;
    for (index, size) in paging_pages(50) {
        for max_held in [1, 2, 7, 16] {
            let window = PageWindow::new(index, size);
            let (page, count) =
                select_unsigned_wrap_requests(&call, &storage, window, max_held).unwrap();
            assert_eq!(count, wraps.len());
            let (start, end) = get_range(index, size, wraps.len() as u32);
            assert_eq!(page, wraps[start..end], "page {index} of {size}");

            for to in [None, Some(user)] {
                let to_text = to.map(|to| to.to_string());
                let want = legacy_unwrap_oracle(source, to_text.as_deref(), index, size).unwrap();
                let is_wanted = |address: &Address| to.is_none_or(|to| *address == to);
                let (page, count) =
                    select_unwrap_requests(&call, &storage, |_| true, is_wanted, window, max_held)
                        .unwrap();
                assert_eq!(count, want.count);
                assert_eq!(page.len(), want.list.len());
                for ((request, delay), want) in page.iter().zip(&want.list) {
                    assert_eq!(*request, want.inner);
                    let delays = [(123, 5), (456, 15)];
                    assert!(delays.contains(&(request.chain_id, *delay)), "{delay}");
                }
            }
        }
    }
    mock.stop_panic();
}

/// The steps to such a page stop where the call ends, too.
#[test]
fn test_steps_to_a_page_stop_where_the_call_ends() {
    let mock = new_mock_zenon_with_custom_epoch_duration(Duration::from_secs(3600));
    let mut storage = MemKv::new();
    stage_paging_fixture(&mut storage, 20, 20);
    let reads = Arc::new(AtomicUsize::new(0));
    let ends = Arc::new(Mutex::new((RpcContext::default(), usize::MAX)));
    let (counted, ending) = (Arc::clone(&reads), Arc::clone(&ends));
    let source = OverlayFrontier::builder(mock.chain(), mock.params())
        .with_storage(BRIDGE_CONTRACT, storage)
        .with_read_hook(Arc::new(move || {
            let (call, during) = &*ending.lock();
            if counted.fetch_add(1, Ordering::AcqRel) + 1 == *during {
                call.cancel.cancel();
            }
        }));
    let (_, ctx) = source.frontier_context(BRIDGE_CONTRACT).unwrap();
    let storage = ctx.storage();
    let page = PageWindow::new(2, 2);
    type Select<'a> = &'a dyn Fn(&RpcContext) -> Result<usize, RpcCallError>;
    // With the reads of the six token pairs that the requests name, all on the first walk. The call is
    // looked at next before the entry that follows.
    let selects: [(&[usize], Select<'_>); 2] = [
        (&[], &|call| {
            let (page, _) = select_unsigned_wrap_requests(call, &*storage, page, 2)?;
            Ok(page.len())
        }),
        (&[2, 4, 7, 11, 15, 24], &|call| {
            let (page, _) = select_unwrap_requests(call, &*storage, |_| true, |_| true, page, 2)?;
            Ok(page.len())
        }),
    ];
    for (pair_reads, select) in selects {
        let run = |during| {
            let call = RpcContext::default();
            reads.store(0, Ordering::Release);
            *ends.lock() = (call.clone(), during);
            let outcome = select(&call).map_err(|err| err.message());
            (outcome, reads.load(Ordering::Acquire))
        };
        let (outcome, all) = run(usize::MAX);
        assert_eq!(outcome, Ok(2));
        assert!(all >= 3 * 21, "{all} reads are no three walks");
        for during in 1..=all {
            let made = during + usize::from(pair_reads.contains(&during));
            let want = (Err("context canceled".to_owned()), made);
            assert_eq!(run(during), want, "read {during} of {all}");
        }
    }
    mock.stop_panic();
}

#[test]
fn test_bridge_request_pages_decode_only_what_they_need() {
    let mock = new_mock_zenon_with_custom_epoch_duration(Duration::from_secs(3600));
    mock.insert_momentums_to(40);
    let mut storage = MemKv::new();
    stage_paging_fixture(&mut storage, 20, 20);

    let undecodable_wrap_key = join_bytes(&[&[1u8], b"9999999999999999999", &[0u8; HASH_SIZE]]);
    let undecodable_unwrap_key = join_bytes(&[&[2u8], &[0u8; HASH_SIZE], &[0u8; 4]]);
    storage.put(&undecodable_wrap_key, &[0xff]).unwrap();
    storage.put(&undecodable_unwrap_key, &[0xff]).unwrap();

    let overlay = OverlayFrontier::new(mock.chain(), mock.params());
    overlay.replace_storage(BRIDGE_CONTRACT, storage);
    let b = BridgeApi::from_source(
        mock.params(),
        Arc::clone(&overlay) as Arc<dyn FrontierSource>,
    );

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
fn test_bridge_request_pages_skip_keys_too_short_for_an_id() {
    let mock = new_mock_zenon_with_custom_epoch_duration(Duration::from_secs(3600));
    mock.insert_momentums_to(40);
    let mut source = MemKv::new();
    stage_paging_fixture(&mut source, 1, 1);

    let mut wrap_val = Vec::new();
    scan_wrap_token_requests(
        &source,
        || Ok(()),
        |_, v| {
            wrap_val = v.to_vec();
            Ok::<_, DefinitionError>(())
        },
    )
    .unwrap();
    let mut unwrap_val = Vec::new();
    scan_unwrap_token_requests(
        &source,
        || Ok(()),
        |_, v| {
            unwrap_val = v.to_vec();
            Ok::<_, DefinitionError>(())
        },
    )
    .unwrap();

    // The id is the end of the key, so 31 of its bytes and the height still make an entry.
    for (short, listed) in [(0usize, 20), (5, 20), (HASH_SIZE - 1, 21)] {
        let mut storage = MemKv::new();
        stage_paging_fixture(&mut storage, 20, 0);
        let full_key = join_bytes(&[&[1u8], b"9999999999999999999", &[0u8; HASH_SIZE - 1]]);
        storage.put(&full_key[..20 + short], &wrap_val).unwrap();
        let overlay = OverlayFrontier::new(mock.chain(), mock.params());
        overlay.replace_storage(BRIDGE_CONTRACT, storage);
        let b = BridgeApi::from_source(
            mock.params(),
            Arc::clone(&overlay) as Arc<dyn FrontierSource>,
        );
        assert_eq!(
            b.get_all_wrap_token_requests(0, 1).unwrap().count,
            listed,
            "{short} bytes of the id"
        );
    }

    for len in [1usize, 33, 36] {
        let mut storage = MemKv::new();
        stage_paging_fixture(&mut storage, 0, 20);
        let full_key = join_bytes(&[&[2u8], &[0u8; 36]]);
        storage.put(&full_key[..len], &unwrap_val).unwrap();
        let overlay = OverlayFrontier::new(mock.chain(), mock.params());
        overlay.replace_storage(BRIDGE_CONTRACT, storage);
        let b = BridgeApi::from_source(
            mock.params(),
            Arc::clone(&overlay) as Arc<dyn FrontierSource>,
        );
        let got = b.get_all_unwrap_token_requests(0, 20).unwrap();
        let mut whole = MemKv::new();
        stage_paging_fixture(&mut whole, 0, 20);
        overlay.replace_storage(BRIDGE_CONTRACT, whole);
        let want = b.get_all_unwrap_token_requests(0, 20).unwrap();
        assert_eq!(got, want, "a {len}-byte key");
    }
    mock.stop_panic();
}

/// go-zenon-v1 looks at the context before every entry of these scans, so a call that ends reads
/// no further. This ends calls before and during every single read.
#[test]
fn test_scans_stop_where_the_call_ends() {
    let mock = new_mock_zenon_with_custom_epoch_duration(Duration::from_secs(3600));
    let zenon = mock.clone() as Arc<dyn Zenon>;
    let user = g::USER1.address;

    let mut pillars = MemKv::new();
    LastEpochUpdate { last_epoch: 9 }
        .save(&mut pillars)
        .unwrap();
    for i in 0..10u64 {
        RewardDepositHistory {
            epoch: i,
            address: user,
            znn: I512::ZERO,
            qsr: I512::ZERO,
        }
        .save(&mut pillars)
        .unwrap();
        for (name, epoch) in [("p".to_owned(), i), (format!("p{i}"), 100)] {
            PillarEpochHistory {
                name: GoString::from(name),
                epoch,
                give_block_reward_percentage: 0,
                give_delegate_reward_percentage: 0,
                produced_block_num: 0,
                expected_block_num: 0,
                weight: I512::ZERO,
            }
            .save(&mut pillars)
            .unwrap();
        }
    }
    let fusions = storage_with(|storage| {
        for i in 0..10 {
            FusionInfo {
                owner: user,
                id: Hash::new(&[i]),
                amount: I512::from(1_i64),
                expiration_height: 1,
                beneficiary: user,
            }
            .save(storage)
            .unwrap();
        }
    });
    let bridge = storage_with(|storage| {
        stage_paging_fixture(storage, 20, 20);
        let network = NetworkInfo {
            network_class: 7,
            id: 7,
            name: GoString::from("one more"),
            contract_address: GoString::default(),
            metadata: GoString::from("{}"),
            token_pairs: None,
        };
        encode_network_info(&network)
            .unwrap()
            .save(storage)
            .unwrap();
    });

    let reads = Arc::new(AtomicUsize::new(0));
    // The call that ends, and the read during which it does.
    let ends = Arc::new(Mutex::new((RpcContext::default(), usize::MAX)));
    let (counted, ending) = (Arc::clone(&reads), Arc::clone(&ends));
    let source: Arc<dyn FrontierSource> = Arc::new(
        OverlayFrontier::builder(mock.chain(), mock.params())
            .with_storage(PILLAR_CONTRACT, pillars)
            .with_storage(PLASMA_CONTRACT, fusions)
            .with_storage(BRIDGE_CONTRACT, bridge)
            .with_read_hook(Arc::new(move || {
                let (call, during) = &*ending.lock();
                if counted.fetch_add(1, Ordering::AcqRel) + 1 == *during {
                    call.cancel.cancel();
                }
            })),
    );
    let pillar = PillarApi::from_source(&zenon, Arc::clone(&source));
    let plasma = PlasmaApi::from_source(mock.params(), Arc::clone(&source));
    let bridge = BridgeApi::from_source(mock.params(), source);
    let pillar = |ctx| pillar.clone().with_context(ctx);
    let bridge = |ctx| bridge.clone().with_context(ctx);
    let (evm, nom) = (PAGING_EVM_ADDRESSES[0], user.to_string());
    let nobody = g::USER4.address.to_string();

    /// What a scan found does not matter here.
    fn done<T>(page: Result<T, RpcCallError>) -> Result<(), RpcCallError> {
        page.map(drop)
    }
    type Scan<'a> = &'a dyn Fn(RpcContext) -> Result<(), RpcCallError>;
    // How many reads a call makes that ends during the given one (0: before the first), and how many
    // come after go-zenon-v1 has looked at the context for the last time.
    type Made = fn(usize) -> usize;
    let no_more: Made = |during| during;
    let scans: [(&str, Made, usize, Scan<'_>); 11] = [
        // The reward of the last epoch.
        ("rewards", no_more, 1, &|ctx| {
            done(pillar(ctx).get_frontier_reward_by_page(user, 0, 9))
        }),
        // The record of the last epoch on the page.
        ("history of a pillar", no_more, 1, &|ctx| {
            done(pillar(ctx).get_pillar_epoch_history("p", 0, 9))
        }),
        // The end of the list, here and for the fusions.
        ("pillars of an epoch", no_more, 1, &|ctx| {
            done(pillar(ctx).get_pillars_history_by_epoch(100, 0, 1))
        }),
        ("fusions", |during| during.max(1), 1, &|ctx| {
            let plasma = plasma.clone().with_context(ctx);
            done(plasma.get_entries_by_address(user, 0, 1))
        }),
        ("networks", no_more, 0, &|ctx| {
            done(bridge(ctx).get_all_networks(0, 1))
        }),
        // What completes the requests on the page, here and below.
        ("wraps", no_more, 2, &|ctx| {
            done(bridge(ctx).get_all_wrap_token_requests(0, 1))
        }),
        ("wraps to an address", no_more, 2, &|ctx| {
            done(bridge(ctx).get_all_wrap_token_requests_by_to_address(evm, 0, 1))
        }),
        ("unsigned wraps", no_more, 2, &|ctx| {
            done(bridge(ctx).get_all_unsigned_wrap_token_requests(0, 1))
        }),
        // The six token pairs that the requests name are read when they come up first, four of them
        // for the address. The context is looked at next before the entry that follows.
        (
            "unwraps",
            |during| during + usize::from([2, 4, 7, 11, 15, 24].contains(&during)),
            1,
            &|ctx| done(bridge(ctx).get_all_unwrap_token_requests(0, 1)),
        ),
        (
            "unwraps to an address",
            |during| during + usize::from([8, 10, 15, 18].contains(&during)),
            1,
            &|ctx| done(bridge(ctx).get_all_unwrap_token_requests_by_to_address(&nom, 0, 1)),
        ),
        ("unwraps to an address that has none", no_more, 0, &|ctx| {
            done(bridge(ctx).get_all_unwrap_token_requests_by_to_address(&nobody, 0, 1))
        }),
    ];
    for (name, made, after, scan) in scans {
        let run = |during: usize| {
            let ctx = RpcContext::default();
            if during == 0 {
                ctx.cancel.cancel();
            }
            reads.store(0, Ordering::Release);
            *ends.lock() = (ctx.clone(), during);
            let outcome = scan(ctx).map_err(|err| err.message());
            (outcome, reads.load(Ordering::Acquire))
        };
        let (outcome, all) = run(usize::MAX);
        assert_eq!(outcome, Ok(()), "{name}");
        for during in 0..=all {
            let want = if during > all - after {
                (Ok(()), all)
            } else {
                (Err("context canceled".to_owned()), made(during))
            };
            assert_eq!(run(during), want, "{name}, read {during} of {all}");
        }
    }
    mock.stop_panic();
}
