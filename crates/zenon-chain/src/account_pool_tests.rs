use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::Instant;

use zenon_abi::definition::{PlasmaVariables, Spork};
use zenon_common::logs::SaveLogs;
use zenon_common::math::WireInt;
use zenon_common::params::{ProtocolParams, SporkKind, DEFAULT_MAX_UNCOMMITTED_BLOCKS_PER_ACCOUNT};
use zenon_common::storage::{KvEntries, KvError, KvIter, KvRead, KvWrite, MemKv};
use zenon_common::sync::Mutex;
use zenon_common::types::{
    Address, Hash, HashHeight, PILLAR_CONTRACT, PLASMA_CONTRACT, SPORK_CONTRACT,
};
use zenon_nom::{
    AccountBlock, AccountBlockTransaction, DescendantBlocks, DetailedMomentum, Momentum,
    BLOCK_TYPE_CONTRACT_RECEIVE, BLOCK_TYPE_CONTRACT_SEND, BLOCK_TYPE_USER_RECEIVE,
    BLOCK_TYPE_USER_SEND, DYNAMIC_PLASMA_MOMENTUM_VERSION,
};
use zenon_pow::dp::{get_difficulty_for_plasma, DynamicPlasma};
use zenon_store::{parse_entry_by_height_key, Patch, FRONTIER_IDENTIFIER_KEY};

use crate::acknowledgement_recency::CacheStoreAt;
use crate::error::{is_acknowledgement_rejection, ChainError};
use crate::interface::{InsertGuard, MomentumEventListener};
use crate::momentum::{get_account_storage_prefix, MomentumStore};
use crate::store::{apply_patch, write_frontier_entry, CacheReader};

use super::*;

const TEST_APP_KEY_K1: &str = "testapp/k1";
const TEST_APP_KEY_K2: &str = "testapp/k2";
const TEST_APP_KEY_SHARED: &str = "testapp/shared";

struct FakeStable;

impl Stable for FakeStable {
    fn get_stable_account_kv(&self, _: Address) -> Arc<dyn KvRead + Send + Sync> {
        Arc::new(MemKv::new())
    }

    fn get_frontier_momentum_store(&self) -> Option<MomentumStore<Arc<dyn KvRead + Send + Sync>>> {
        None
    }
}

struct SharedMemKv(Mutex<MemKv>);

impl SharedMemKv {
    fn new() -> Arc<Self> {
        Arc::new(Self(Mutex::new(MemKv::new())))
    }

    fn apply_patch(&self, patch: &Patch) -> Result<(), ChainError> {
        let mut kv = self.0.lock();
        apply_patch(&mut *kv, patch)
    }

    fn set_frontier(&self, id: HashHeight, data: &[u8]) -> Result<(), ChainError> {
        let mut kv = self.0.lock();
        write_frontier_entry(&mut *kv, id, data)
    }
}

impl KvRead for SharedMemKv {
    fn get(&self, key: &[u8]) -> Result<Option<Vec<u8>>, KvError> {
        self.0.lock().get(key)
    }

    fn has(&self, key: &[u8]) -> Result<bool, KvError> {
        self.0.lock().has(key)
    }

    fn iter_prefix<'a>(&'a self, prefix: &[u8]) -> Result<KvIter<'a>, KvError> {
        let items: Vec<KvItem> = self.0.lock().iter_prefix(prefix)?.collect();
        Ok(Box::new(items.into_iter()))
    }
}

struct MemStable {
    dbs: Mutex<HashMap<Address, Arc<SharedMemKv>>>,
}

impl MemStable {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            dbs: Mutex::new(HashMap::new()),
        })
    }

    fn account_kv(&self, address: Address) -> Arc<SharedMemKv> {
        let mut dbs = self.dbs.lock();
        Arc::clone(dbs.entry(address).or_insert_with(SharedMemKv::new))
    }
}

impl Stable for MemStable {
    fn get_stable_account_kv(&self, address: Address) -> Arc<dyn KvRead + Send + Sync> {
        self.account_kv(address)
    }

    fn get_frontier_momentum_store(&self) -> Option<MomentumStore<Arc<dyn KvRead + Send + Sync>>> {
        None
    }
}

fn addr_u8(b0: u8, b1: u8) -> Address {
    let mut a = [0u8; 20];
    a[0] = b0;
    a[1] = b1;
    Address(a)
}

fn hash_b(b0: u8) -> Hash {
    let mut h = [0u8; 32];
    h[0] = b0;
    Hash(h)
}

fn pool_tx(block: &AccountBlock) -> AccountBlockTransaction {
    AccountBlockTransaction::new(block.copy(), Patch::new())
}

impl AccountPool {
    /// The manager of `address` as a block would find it, for tests that fill it themselves.
    fn get_account_manager_locked<'a>(
        &self,
        state: &'a mut PoolState,
        address: Address,
    ) -> Result<&'a mut AccountManager, ChainError> {
        let confirmed = self.confirmed_identifier(address)?;
        Ok(state.manager_or_new(address, confirmed))
    }
}

fn read_value(ap: &AccountPool, state: &PoolState, address: Address, key: &str) -> String {
    let stable = ap.stable.get_stable_account_kv(address);
    let batches = listed_batches(state.layers(address));
    // On a thread that does not hold the pool's lock.
    let read = || view_with(stable, &batches).unwrap().get(key.as_bytes());
    let value = thread::scope(|scope| scope.spawn(read).join().unwrap()).unwrap();
    String::from_utf8(value.unwrap_or_default()).unwrap()
}

fn apply_state(manager: &mut AccountManager, block: &AccountBlock, writes: &[(&str, &str)]) {
    let mut patch = Patch::new();
    for &(k, v) in writes {
        patch.put(k.as_bytes(), v.as_bytes());
    }
    let mut tx = AccountBlockTransaction::new(block.copy(), patch);
    manager
        .add(&mut tx)
        .unwrap_or_else(|e| panic!("failed to add block {:?}: {e}", block.header()));
}

fn pool_block_chain() -> (AccountBlock, AccountBlock, AccountBlock, AccountBlock) {
    let address: Address = "z1qqjfammypam0sjhzst0jfjth60vy9g8w0g5lhg".parse().unwrap();
    let mut base = AccountBlock {
        version: 1,
        chain_identifier: 1,
        block_type: BLOCK_TYPE_USER_RECEIVE,
        address,
        height: 1,
        amount: WireInt::ZERO,
        signature: vec![0x11; 64],
        ..Default::default()
    };
    base.hash = base.compute_hash();

    let mut a = AccountBlock {
        version: 1,
        chain_identifier: 1,
        block_type: BLOCK_TYPE_USER_RECEIVE,
        address,
        height: 2,
        previous_hash: base.hash,
        amount: WireInt::ZERO,
        signature: vec![0xaa; 64],
        ..Default::default()
    };
    a.hash = a.compute_hash();

    let mut b = a.copy();
    b.signature = vec![0xbb; 64];

    let mut descendant = AccountBlock {
        version: 1,
        chain_identifier: 1,
        block_type: BLOCK_TYPE_USER_SEND,
        address,
        height: 3,
        previous_hash: a.hash,
        amount: WireInt::ZERO,
        signature: vec![0x33; 64],
        ..Default::default()
    };
    descendant.hash = descendant.compute_hash();

    (base, a, b, descendant)
}

fn embedded_receive_chain() -> (AccountBlock, AccountBlock) {
    let address = PILLAR_CONTRACT;
    let mut base = AccountBlock {
        version: 1,
        chain_identifier: 1,
        block_type: BLOCK_TYPE_CONTRACT_RECEIVE,
        address,
        height: 1,
        amount: WireInt::ZERO,
        ..Default::default()
    };
    base.hash = base.compute_hash();

    let mut previous = base.hash;
    let mut descendants = Vec::new();
    for height in 2..=3 {
        let mut d = AccountBlock {
            version: 1,
            chain_identifier: 1,
            block_type: BLOCK_TYPE_CONTRACT_SEND,
            address,
            height,
            previous_hash: previous,
            amount: WireInt::ZERO,
            ..Default::default()
        };
        d.hash = d.compute_hash();
        previous = d.hash;
        descendants.push(d);
    }

    let mut receive = AccountBlock {
        version: 1,
        chain_identifier: 1,
        block_type: BLOCK_TYPE_CONTRACT_RECEIVE,
        address,
        height: 4,
        previous_hash: previous,
        amount: WireInt::ZERO,
        descendant_blocks: DescendantBlocks(descendants),
        ..Default::default()
    };
    receive.hash = receive.compute_hash();
    (base, receive)
}

fn batched_receive_on(prev: &AccountBlock, first_height: u64) -> AccountBlock {
    let mut previous = prev.hash;
    let mut descendants = Vec::new();
    for height in first_height..(first_height + 2) {
        let mut d = AccountBlock {
            version: 1,
            chain_identifier: 1,
            block_type: BLOCK_TYPE_CONTRACT_SEND,
            address: prev.address,
            height,
            previous_hash: previous,
            amount: WireInt::ZERO,
            ..Default::default()
        };
        d.hash = d.compute_hash();
        previous = d.hash;
        descendants.push(d);
    }
    let mut receive = AccountBlock {
        version: 1,
        chain_identifier: 1,
        block_type: BLOCK_TYPE_CONTRACT_RECEIVE,
        address: prev.address,
        height: first_height + 2,
        previous_hash: previous,
        amount: WireInt::ZERO,
        descendant_blocks: DescendantBlocks(descendants),
        ..Default::default()
    };
    receive.hash = receive.compute_hash();
    receive
}

fn plasma_block(prev: &AccountBlock, height: u64, total_plasma: u64) -> AccountBlock {
    let mut block = AccountBlock {
        version: 1,
        chain_identifier: 1,
        block_type: BLOCK_TYPE_CONTRACT_RECEIVE,
        address: prev.address,
        height,
        previous_hash: prev.hash,
        amount: WireInt::ZERO,
        fused_plasma: total_plasma,
        base_plasma: 1,
        total_plasma,
        ..Default::default()
    };
    block.hash = block.compute_hash();
    block
}

fn pool_patch_dumps(
    ap: &AccountPool,
    address: Address,
    blocks: &[&AccountBlock],
) -> Vec<Option<Vec<u8>>> {
    blocks
        .iter()
        .map(|b| {
            ap.get_patch(address, b.identifier())
                .map(|p| p.dump().to_vec())
        })
        .collect()
}

fn patch_state(dump: &[u8]) -> MemKv {
    let patch = Patch::from_dump(dump).unwrap();
    let mut store = MemKv::new();
    apply_patch(&mut store, &patch).unwrap();
    store
}

// ============================================================================
// Tests from account_pool_test.go
// ============================================================================

#[test]
fn check_uncommitted_blocks_count_fresh_account() {
    let address = addr_u8(1, 0);
    let ap = new_account_pool(Arc::new(FakeStable));
    let mut state = ap.ap_mu.lock();
    let mut previous_hash = Hash::ZERO;
    for height in 1..=(DEFAULT_MAX_UNCOMMITTED_BLOCKS_PER_ACCOUNT + 1) {
        let mut block = AccountBlock {
            address,
            block_type: BLOCK_TYPE_USER_SEND,
            height,
            previous_hash,
            ..Default::default()
        };
        block.hash = block.compute_hash();
        let mut tx = pool_tx(&block);
        ap.get_account_manager_locked(&mut state, address)
            .unwrap()
            .add(&mut tx)
            .unwrap();
        previous_hash = block.hash;
    }
    ap.sync_uncommitted_count(&state);
    assert!(ap
        .check_uncommitted_blocks_count_locked(&state, address)
        .is_err());
}

#[test]
fn replacement_and_duplicate_accepted_at_cap() {
    let address = addr_u8(0, 1);
    let ap = new_account_pool(Arc::new(FakeStable));
    let mut state = ap.ap_mu.lock();

    let mut previous_hash = Hash::ZERO;
    let mut block500 = AccountBlock::default();
    for height in 1..=DEFAULT_MAX_UNCOMMITTED_BLOCKS_PER_ACCOUNT {
        let mut block = AccountBlock {
            address,
            block_type: BLOCK_TYPE_USER_SEND,
            height,
            previous_hash,
            total_plasma: 100,
            base_plasma: 100,
            ..Default::default()
        };
        block.hash = block.compute_hash();
        let mut tx = pool_tx(&block);
        ap.get_account_manager_locked(&mut state, address)
            .unwrap()
            .add(&mut tx)
            .unwrap();
        previous_hash = block.hash;
        block500 = block;
    }
    ap.sync_uncommitted_count(&state);

    assert!(ap
        .check_uncommitted_blocks_count_locked(&state, address)
        .is_err());

    // Resubmitting the frontier block is recognised as such, not refused for lack of room.
    assert!(matches!(
        ap.add_account_block_transaction_locked(
            &mut state,
            pool_tx(&block500),
            Admission::Checked {
                grace: PriceGrace::Strict,
                ticket: None,
            },
        ),
        Err(ChainError::BlockAlreadyInPool)
    ));

    // Higher-priced replacement at cap succeeds via rollback path.
    let mut replacement = AccountBlock {
        address,
        block_type: BLOCK_TYPE_USER_SEND,
        height: DEFAULT_MAX_UNCOMMITTED_BLOCKS_PER_ACCOUNT,
        previous_hash: block500.previous_hash,
        data: vec![1],
        total_plasma: 200,
        base_plasma: 100,
        ..Default::default()
    };
    replacement.hash = replacement.compute_hash();
    ap.add_account_block_transaction_locked(
        &mut state,
        pool_tx(&replacement),
        Admission::Checked {
            grace: PriceGrace::Strict,
            ticket: None,
        },
    )
    .unwrap();

    ap.sync_uncommitted_count(&state);
    drop(state);
    let frontier = ap
        .get_frontier_account_store(address)
        .frontier()
        .unwrap()
        .unwrap();
    assert_eq!(frontier.identifier(), replacement.identifier());
}

#[test]
fn account_manager_pop_deletes_rolled_back_block_range() {
    let (base, receive) = embedded_receive_chain();
    let mut account = AccountManager::new(HashHeight::ZERO);
    account.add(&mut pool_tx(&base)).unwrap();
    account.add(&mut pool_tx(&receive)).unwrap();
    for height in [1u64, 2, 3, 4] {
        assert!(account.blocks.contains_key(&height));
    }

    account.pop().unwrap();
    assert!(account.blocks.contains_key(&1));
    for height in [2u64, 3, 4] {
        assert!(!account.blocks.contains_key(&height));
    }
    assert_eq!(account.frontier_identifier(), base.identifier());
}

#[test]
fn higher_priced_block_tie_breaks_on_smallest_hash() {
    let plasma = DynamicPlasma::new(
        &Momentum {
            version: 2,
            next_fusion_price: 1000,
            next_work_price: 1000,
            ..Default::default()
        },
        PlasmaVariables::default(),
    );

    let smaller = AccountBlock {
        base_plasma: 21000,
        fused_plasma: 21000,
        hash: hash_b(0),
        ..Default::default()
    };
    let larger = AccountBlock {
        base_plasma: 21000,
        fused_plasma: 21000,
        hash: hash_b(1),
        ..Default::default()
    };

    higher_priced_block(plasma, &smaller, &larger).unwrap();
    assert!(matches!(
        higher_priced_block(plasma, &larger, &smaller),
        Err(ChainError::ForkLostTieBreak)
    ));

    let cheaper = AccountBlock {
        base_plasma: 21000,
        fused_plasma: 100,
        ..Default::default()
    };
    assert!(matches!(
        higher_priced_block(plasma, &cheaper, &larger),
        Err(ChainError::BlockPriceWorse)
    ));
}

#[test]
fn higher_priority_uses_cached_dynamic_plasma() {
    let ap = new_account_pool(Arc::new(FakeStable));
    ap.ap_mu.lock().dynamic_plasma = Some(DynamicPlasma::new(
        &Momentum {
            version: 2,
            next_fusion_price: 1000,
            next_work_price: 1000,
            ..Default::default()
        },
        PlasmaVariables::default(),
    ));

    let cheap = AccountBlock {
        base_plasma: 21000,
        fused_plasma: 100,
        hash: hash_b(1),
        ..Default::default()
    };
    let rich = AccountBlock {
        base_plasma: 21000,
        fused_plasma: 21000,
        hash: hash_b(0),
        ..Default::default()
    };

    assert!(matches!(
        ap.higher_priority(&cheap, &rich),
        Err(ChainError::BlockPriceWorse)
    ));

    ap.ap_mu.lock().dynamic_plasma = None;
    assert!(matches!(
        ap.higher_priority(&cheap, &rich),
        Err(ChainError::ForkLostTieBreak)
    ));
}

#[test]
fn momentum_events_refresh_dynamic_plasma() {
    let ap = new_account_pool(Arc::new(FakeStable));
    let stale = DynamicPlasma::new(
        &Momentum {
            version: 2,
            next_fusion_price: 1000,
            next_work_price: 1000,
            ..Default::default()
        },
        PlasmaVariables::default(),
    );

    ap.ap_mu.lock().dynamic_plasma = Some(stale);
    ap.insert_momentum(&DetailedMomentum::new(Momentum::default(), Vec::new()));
    assert!(ap.ap_mu.lock().dynamic_plasma.is_none());

    ap.ap_mu.lock().dynamic_plasma = Some(stale);
    ap.delete_momentum_opt(None);
    assert!(ap.ap_mu.lock().dynamic_plasma.is_none());
}

#[test]
fn delete_momentum_only_evicts_touched_addresses() {
    let ap = new_account_pool(Arc::new(FakeStable));
    let addr_a = addr_u8(0, 1);
    let addr_b = addr_u8(0, 2);
    let addr_c = addr_u8(0, 3);

    {
        let mut state = ap.ap_mu.lock();
        for addr in [addr_a, addr_b, addr_c] {
            let mut block = AccountBlock {
                address: addr,
                block_type: BLOCK_TYPE_USER_SEND,
                height: 1,
                previous_hash: Hash::ZERO,
                ..Default::default()
            };
            block.hash = block.compute_hash();
            let mut tx = pool_tx(&block);
            ap.get_account_manager_locked(&mut state, addr)
                .unwrap()
                .add(&mut tx)
                .unwrap();
        }
        ap.sync_uncommitted_count(&state);
        assert_eq!(state.managers.len(), 3);
    }

    ap.delete_momentum(&DetailedMomentum::new(
        Momentum::default(),
        vec![
            AccountBlock {
                address: addr_a,
                ..Default::default()
            },
            AccountBlock {
                address: addr_c,
                ..Default::default()
            },
        ],
    ));

    let state = ap.ap_mu.lock();
    assert_eq!(state.managers.len(), 1);
    assert!(state.managers.contains_key(&addr_b));
}

#[test]
fn delete_momentum_empty_momentum_keeps_all() {
    let ap = new_account_pool(Arc::new(FakeStable));
    let addr_a = addr_u8(0, 1);
    {
        let mut state = ap.ap_mu.lock();
        let mut block = AccountBlock {
            address: addr_a,
            block_type: BLOCK_TYPE_USER_SEND,
            height: 1,
            ..Default::default()
        };
        block.hash = block.compute_hash();
        let mut tx = pool_tx(&block);
        ap.get_account_manager_locked(&mut state, addr_a)
            .unwrap()
            .add(&mut tx)
            .unwrap();
        ap.sync_uncommitted_count(&state);
    }
    ap.delete_momentum(&DetailedMomentum::new(Momentum::default(), Vec::new()));
    assert_eq!(ap.ap_mu.lock().managers.len(), 1);
}

#[test]
fn delete_momentum_nil_detailed_keeps_all() {
    let ap = new_account_pool(Arc::new(FakeStable));
    let addr_a = addr_u8(0, 1);
    {
        let mut state = ap.ap_mu.lock();
        let _ = ap.get_account_manager_locked(&mut state, addr_a).unwrap();
    }
    ap.delete_momentum_opt(None);
    assert_eq!(ap.ap_mu.lock().managers.len(), 1);
}

#[test]
fn delete_momentum_evicts_orphaned_receives() {
    let ap = new_account_pool(Arc::new(FakeStable));
    let sender = addr_u8(0, 1);
    let receiver = addr_u8(0, 2);
    let bystander = addr_u8(0, 3);

    let mut send_block = AccountBlock {
        address: sender,
        block_type: BLOCK_TYPE_USER_SEND,
        height: 1,
        to_address: receiver,
        ..Default::default()
    };
    send_block.hash = send_block.compute_hash();

    let mut receive_block = AccountBlock {
        address: receiver,
        block_type: BLOCK_TYPE_USER_RECEIVE,
        height: 1,
        from_block_hash: send_block.hash,
        ..Default::default()
    };
    receive_block.hash = receive_block.compute_hash();

    let mut bystander_block = AccountBlock {
        address: bystander,
        block_type: BLOCK_TYPE_USER_SEND,
        height: 1,
        ..Default::default()
    };
    bystander_block.hash = bystander_block.compute_hash();

    {
        let mut state = ap.ap_mu.lock();
        ap.get_account_manager_locked(&mut state, sender)
            .unwrap()
            .add(&mut pool_tx(&send_block))
            .unwrap();
        ap.get_account_manager_locked(&mut state, receiver)
            .unwrap()
            .add(&mut pool_tx(&receive_block))
            .unwrap();
        ap.get_account_manager_locked(&mut state, bystander)
            .unwrap()
            .add(&mut pool_tx(&bystander_block))
            .unwrap();
        ap.sync_uncommitted_count(&state);
        assert_eq!(state.managers.len(), 3);
    }

    ap.delete_momentum(&DetailedMomentum::new(
        Momentum::default(),
        vec![send_block],
    ));

    let state = ap.ap_mu.lock();
    assert_eq!(state.managers.len(), 1);
    assert!(state.managers.contains_key(&bystander));
    assert!(!state.managers.contains_key(&receiver));
}

#[test]
fn delete_momentum_keeps_valid_receives() {
    let ap = new_account_pool(Arc::new(FakeStable));
    let sender = addr_u8(0, 1);
    let receiver = addr_u8(0, 2);

    let mut send_block = AccountBlock {
        address: sender,
        block_type: BLOCK_TYPE_USER_SEND,
        height: 1,
        to_address: receiver,
        ..Default::default()
    };
    send_block.hash = send_block.compute_hash();

    let mut receive_block = AccountBlock {
        address: receiver,
        block_type: BLOCK_TYPE_USER_RECEIVE,
        height: 1,
        from_block_hash: send_block.hash,
        ..Default::default()
    };
    receive_block.hash = receive_block.compute_hash();

    {
        let mut state = ap.ap_mu.lock();
        ap.get_account_manager_locked(&mut state, sender)
            .unwrap()
            .add(&mut pool_tx(&send_block))
            .unwrap();
        ap.get_account_manager_locked(&mut state, receiver)
            .unwrap()
            .add(&mut pool_tx(&receive_block))
            .unwrap();
        ap.sync_uncommitted_count(&state);
    }

    ap.delete_momentum(&DetailedMomentum::new(
        Momentum::default(),
        vec![AccountBlock {
            address: addr_u8(0, 9),
            block_type: BLOCK_TYPE_USER_SEND,
            hash: hash_b(9),
            ..Default::default()
        }],
    ));

    let state = ap.ap_mu.lock();
    assert_eq!(state.managers.len(), 2);
    assert!(state.managers.contains_key(&receiver));
}

#[test]
fn rebuild_drops_blocks_above_frontier() {
    let ap = new_account_pool(Arc::new(FakeStable));
    let addr = addr_u8(0, 1);

    let mut block1 = AccountBlock {
        address: addr,
        block_type: BLOCK_TYPE_USER_SEND,
        height: 1,
        momentum_acknowledged: HashHeight::new(hash_b(1), 5),
        ..Default::default()
    };
    block1.hash = block1.compute_hash();

    let mut block2 = AccountBlock {
        address: addr,
        block_type: BLOCK_TYPE_USER_SEND,
        height: 2,
        previous_hash: block1.hash,
        momentum_acknowledged: HashHeight::new(hash_b(2), 10),
        ..Default::default()
    };
    block2.hash = block2.compute_hash();

    let mut block3 = AccountBlock {
        address: addr,
        block_type: BLOCK_TYPE_USER_SEND,
        height: 3,
        previous_hash: block2.hash,
        momentum_acknowledged: HashHeight::new(hash_b(3), 10),
        ..Default::default()
    };
    block3.hash = block3.compute_hash();

    {
        let mut state = ap.ap_mu.lock();
        let mgr = ap.get_account_manager_locked(&mut state, addr).unwrap();
        apply_state(mgr, &block1, &[(TEST_APP_KEY_K1, "v1")]);
        apply_state(mgr, &block2, &[(TEST_APP_KEY_K2, "v2")]);
        apply_state(mgr, &block3, &[(TEST_APP_KEY_SHARED, "v3")]);
        ap.sync_uncommitted_count(&state);
    }

    ap.insert_momentum(&DetailedMomentum::new(
        Momentum {
            height: 7,
            hash: hash_b(7),
            ..Default::default()
        },
        Vec::new(),
    ));

    let mut state = ap.ap_mu.lock();
    assert_eq!(state.managers.len(), 1);
    let surviving = state.managers.get_mut(&addr).unwrap();
    surviving.block_by_height(1).unwrap();
    assert!(surviving.block_by_height(2).is_err());
    assert!(surviving.block_by_height(3).is_err());

    assert_eq!(surviving.frontier_identifier().height, 1);
    assert_eq!(read_value(&ap, &state, addr, TEST_APP_KEY_K2), "");
    assert_eq!(read_value(&ap, &state, addr, TEST_APP_KEY_SHARED), "");
    assert_eq!(read_value(&ap, &state, addr, TEST_APP_KEY_K1), "v1");

    let mut replacement = AccountBlock {
        address: addr,
        block_type: BLOCK_TYPE_USER_SEND,
        height: 2,
        previous_hash: block1.hash,
        momentum_acknowledged: HashHeight::new(hash_b(4), 6),
        ..Default::default()
    };
    replacement.hash = replacement.compute_hash();
    let surviving = state.managers.get_mut(&addr).unwrap();
    apply_state(surviving, &replacement, &[(TEST_APP_KEY_K2, "v2-new")]);
    assert_eq!(read_value(&ap, &state, addr, TEST_APP_KEY_K2), "v2-new");
    assert_eq!(read_value(&ap, &state, addr, TEST_APP_KEY_K1), "v1");
}

// ============================================================================
// Tests from account_pool_plasma_cache_test.go
// ============================================================================

struct ScriptedStable {
    frontier: Mutex<Momentum>,
    params: Arc<ProtocolParams>,
}

impl Stable for ScriptedStable {
    fn get_stable_account_kv(&self, _: Address) -> Arc<dyn KvRead + Send + Sync> {
        Arc::new(MemKv::new())
    }

    fn get_frontier_momentum_store(&self) -> Option<MomentumStore<Arc<dyn KvRead + Send + Sync>>> {
        let mut ms = MomentumStore::with_params(None, MemKv::new(), Arc::clone(&self.params));
        let m = self.frontier.lock().clone();
        ms.set_frontier(m.identifier(), &m.serialize().unwrap())
            .unwrap();
        {
            let mut spork_storage = ms.account_storage_mut(SPORK_CONTRACT);
            let spork = Spork {
                id: self.params.spork_ids.dynamic_plasma.spork_id,
                name: "dp".into(),
                description: "dp".into(),
                activated: true,
                enforcement_height: 0,
            };
            spork.save(&mut spork_storage).unwrap();
        }
        let kv: Arc<dyn KvRead + Send + Sync> = Arc::new(ms.into_inner());
        Some(MomentumStore::with_params(
            None,
            kv,
            Arc::clone(&self.params),
        ))
    }
}

fn priced_momentum(height: u64, fusion_price: u64, work_price: u64) -> Momentum {
    Momentum {
        version: DYNAMIC_PLASMA_MOMENTUM_VERSION,
        height,
        next_fusion_price: fusion_price,
        next_work_price: work_price,
        ..Default::default()
    }
}

fn pricing_matches_frontier(ap: &AccountPool, frontier: &Momentum) -> bool {
    let cached = ap
        .ap_mu
        .lock()
        .dynamic_plasma
        .expect("pricing context empty with spork active");
    let fresh = DynamicPlasma::new(frontier, *cached.config());
    let user = addr_u8(0x00, 0x25);
    for fused in [21000, 22050, 23100, 24150] {
        let probe = AccountBlock {
            address: user,
            base_plasma: 21000,
            fused_plasma: fused,
            ..Default::default()
        };
        if cached.valid_price(&probe) != fresh.valid_price(&probe) {
            return false;
        }
    }
    for work_plasma in [21000, 25200, 29400, 33600] {
        let difficulty = get_difficulty_for_plasma(work_plasma).unwrap();
        let probe = AccountBlock {
            address: user,
            base_plasma: 21000,
            difficulty,
            ..Default::default()
        };
        if cached.valid_price(&probe) != fresh.valid_price(&probe) {
            return false;
        }
    }
    let fused_only = AccountBlock {
        address: user,
        base_plasma: 21000,
        fused_plasma: 25200,
        ..Default::default()
    };
    let pow_difficulty = get_difficulty_for_plasma(29400).unwrap();
    let pow_only = AccountBlock {
        address: user,
        base_plasma: 21000,
        difficulty: pow_difficulty,
        ..Default::default()
    };
    cached.higher_price(&fused_only, &pow_only) == fresh.higher_price(&fused_only, &pow_only)
}

#[test]
fn pricing_context_tracks_frontier_across_bursts() {
    let params = Arc::new(ProtocolParams::default());
    let stable = Arc::new(ScriptedStable {
        frontier: Mutex::new(priced_momentum(10, 1000, 1000)),
        params: Arc::clone(&params),
    });
    let ap = new_account_pool_with_params(Arc::clone(&stable) as Arc<dyn Stable>, params);
    ap.refresh_dynamic_plasma();
    assert!(pricing_matches_frontier(&ap, &stable.frontier.lock()));

    for m in [
        priced_momentum(11, 1050, 1000),
        priced_momentum(12, 1100, 1200),
        priced_momentum(13, 1150, 1600),
    ] {
        *stable.frontier.lock() = m.clone();
        ap.insert_momentum(&DetailedMomentum::new(m.clone(), Vec::new()));
        assert!(pricing_matches_frontier(&ap, &m));
    }

    let deleted = [
        priced_momentum(13, 1150, 1600),
        priced_momentum(12, 1100, 1200),
        priced_momentum(11, 1050, 1000),
    ];
    let after = [
        priced_momentum(12, 1100, 1200),
        priced_momentum(11, 1050, 1000),
        priced_momentum(10, 1000, 1000),
    ];
    for i in 0..deleted.len() {
        *stable.frontier.lock() = after[i].clone();
        ap.delete_momentum(&DetailedMomentum::new(deleted[i].clone(), Vec::new()));
        assert!(pricing_matches_frontier(&ap, &after[i]));
    }

    {
        let mut guard = ap.ap_mu.lock();
        let cfg = *guard.dynamic_plasma.unwrap().config();
        guard.dynamic_plasma = Some(DynamicPlasma::new(&priced_momentum(99, 1500, 1500), cfg));
    }
    let cur = stable.frontier.lock().clone();
    assert!(!pricing_matches_frontier(&ap, &cur));
    ap.insert_momentum(&DetailedMomentum::new(cur.clone(), Vec::new()));
    assert!(pricing_matches_frontier(&ap, &cur));
}

// ============================================================================
// Tests from account_pool_rebase_caller_test.go
// ============================================================================

struct AdvancingStable {
    stable_kv: Mutex<Arc<dyn KvRead + Send + Sync>>,
}

impl Stable for AdvancingStable {
    fn get_stable_account_kv(&self, _: Address) -> Arc<dyn KvRead + Send + Sync> {
        Arc::clone(&self.stable_kv.lock())
    }

    fn get_frontier_momentum_store(&self) -> Option<MomentumStore<Arc<dyn KvRead + Send + Sync>>> {
        None
    }
}

fn build_stable_kv(
    blocks: &[AccountBlock],
    patches: &[&[(&str, &str)]],
    up_to_height: u64,
) -> Arc<dyn KvRead + Send + Sync> {
    let mut stable_kv = MemKv::new();
    for h in 1..=up_to_height {
        let mut patch = Patch::new();
        for &(k, v) in patches[(h - 1) as usize] {
            patch.put(k.as_bytes(), v.as_bytes());
        }
        apply_patch(&mut stable_kv, &patch).unwrap();
    }
    let id = HashHeight::new(blocks[(up_to_height - 1) as usize].hash, up_to_height);
    write_frontier_entry(&mut stable_kv, id, &id.serialize()).unwrap();
    Arc::new(stable_kv)
}

#[test]
fn rebuild_rebases_manager_in_place() {
    let addr = addr_u8(0, 42);
    let ap = new_account_pool(Arc::new(FakeStable));

    let patch_before = {
        let mut state = ap.ap_mu.lock();
        let mgr = ap.get_account_manager_locked(&mut state, addr).unwrap();
        let mut block = AccountBlock {
            address: addr,
            block_type: BLOCK_TYPE_USER_SEND,
            height: 1,
            total_plasma: 100,
            base_plasma: 100,
            ..Default::default()
        };
        block.hash = block.compute_hash();
        apply_state(mgr, &block, &[(TEST_APP_KEY_K1, "v1")]);
        let p = Arc::clone(&mgr.layers[0].patch);
        ap.sync_uncommitted_count(&state);
        p
    };

    ap.insert_momentum(&DetailedMomentum::new(
        Momentum {
            height: 1,
            hash: hash_b(1),
            ..Default::default()
        },
        Vec::new(),
    ));

    let state = ap.ap_mu.lock();
    let rebuilt = state.managers.get(&addr).unwrap();
    assert!(Arc::ptr_eq(&rebuilt.layers[0].patch, &patch_before));
    assert_eq!(rebuilt.layers.len(), 1);
    rebuilt.block_by_height(1).unwrap();
    assert_eq!(rebuilt.frontier_identifier().height, 1);
    assert_eq!(read_value(&ap, &state, addr, TEST_APP_KEY_K1), "v1");
}

#[test]
fn rebuild_advancing_stable_overlay_reconstruction() {
    let addr = addr_u8(0, 43);
    let stable = Arc::new(AdvancingStable {
        stable_kv: Mutex::new(Arc::new(MemKv::new())),
    });
    let ap = new_account_pool(Arc::clone(&stable) as Arc<dyn Stable>);

    let keys = [
        TEST_APP_KEY_K1,
        TEST_APP_KEY_K2,
        TEST_APP_KEY_SHARED,
        "testapp/k4",
    ];
    let vals = ["v1", "v2", "v3", "v4"];
    let mut blocks: Vec<AccountBlock> = Vec::new();
    let pair_storage: Vec<[(&str, &str); 1]> = keys
        .iter()
        .zip(vals.iter())
        .map(|(&k, &v)| [(k, v)])
        .collect();
    let patches: Vec<&[(&str, &str)]> = pair_storage.iter().map(|a| a.as_slice()).collect();

    {
        let mut state = ap.ap_mu.lock();
        let mgr = ap.get_account_manager_locked(&mut state, addr).unwrap();
        for i in 0..4 {
            let mut b = AccountBlock {
                address: addr,
                block_type: BLOCK_TYPE_USER_SEND,
                height: (i + 1) as u64,
                total_plasma: 100,
                base_plasma: 100,
                previous_hash: if i > 0 {
                    blocks[i - 1].hash
                } else {
                    Hash::ZERO
                },
                ..Default::default()
            };
            b.hash = b.compute_hash();
            apply_state(mgr, &b, patches[i]);
            blocks.push(b);
        }
        ap.sync_uncommitted_count(&state);
    }

    for cycle in 1..=3u64 {
        *stable.stable_kv.lock() = build_stable_kv(&blocks, &patches, cycle);
        ap.insert_momentum(&DetailedMomentum::new(
            Momentum {
                height: cycle,
                hash: hash_b(cycle as u8),
                ..Default::default()
            },
            Vec::new(),
        ));

        let state = ap.ap_mu.lock();
        let rebuilt = state.managers.get(&addr).unwrap();
        for h in 1..=cycle {
            assert!(rebuilt.block_by_height(h).is_err());
        }
        for h in (cycle + 1)..=4 {
            rebuilt.block_by_height(h).unwrap();
        }
        assert_eq!(rebuilt.frontier_identifier().height, 4);
        for h in 1..=4 {
            assert_eq!(
                read_value(&ap, &state, addr, keys[(h - 1) as usize]),
                vals[(h - 1) as usize]
            );
        }
        drop(state);
        let pending = 4 - cycle;
        let accessible = blocks
            .iter()
            .filter(|b| ap.get_account_store(addr, b.identifier()).is_some())
            .count() as u64;
        assert_eq!(accessible, pending + 1);
    }

    let mut state = ap.ap_mu.lock();
    let rebuilt = state.managers.get_mut(&addr).unwrap();
    rebuilt.pop().unwrap();
    assert_eq!(read_value(&ap, &state, addr, keys[3]), "");
    for h in 1..=3 {
        assert_eq!(read_value(&ap, &state, addr, keys[h - 1]), vals[h - 1]);
    }

    let mut replacement = AccountBlock {
        address: addr,
        block_type: BLOCK_TYPE_USER_SEND,
        height: 4,
        previous_hash: blocks[2].hash,
        total_plasma: 100,
        base_plasma: 100,
        ..Default::default()
    };
    replacement.hash = replacement.compute_hash();
    let rebuilt = state.managers.get_mut(&addr).unwrap();
    apply_state(rebuilt, &replacement, &[(keys[3], "v4-new")]);
    assert_eq!(read_value(&ap, &state, addr, keys[3]), "v4-new");
    assert_eq!(read_value(&ap, &state, addr, keys[0]), "v1");
}

#[test]
fn rebuild_no_uncommitted_changes() {
    // (a) all pending committed
    {
        let addr = addr_u8(0, 44);
        let stable = Arc::new(AdvancingStable {
            stable_kv: Mutex::new(Arc::new(MemKv::new())),
        });
        let ap = new_account_pool(Arc::clone(&stable) as Arc<dyn Stable>);
        let mut block = AccountBlock {
            address: addr,
            block_type: BLOCK_TYPE_USER_SEND,
            height: 1,
            total_plasma: 100,
            base_plasma: 100,
            ..Default::default()
        };
        block.hash = block.compute_hash();
        {
            let mut state = ap.ap_mu.lock();
            apply_state(
                ap.get_account_manager_locked(&mut state, addr).unwrap(),
                &block,
                &[(TEST_APP_KEY_K1, "v1")],
            );
            ap.sync_uncommitted_count(&state);
        }
        *stable.stable_kv.lock() = build_stable_kv(&[block], &[&[(TEST_APP_KEY_K1, "v1")]], 1);
        let mut state = ap.ap_mu.lock();
        ap.rebuild_locked(
            &mut state,
            &DetailedMomentum::new(
                Momentum {
                    height: 1,
                    hash: hash_b(1),
                    ..Default::default()
                },
                Vec::new(),
            ),
        )
        .unwrap();
        assert!(!state.managers.contains_key(&addr));
    }

    // (b) stable above frontier
    {
        let addr = addr_u8(0, 46);
        let stable = Arc::new(AdvancingStable {
            stable_kv: Mutex::new(Arc::new(MemKv::new())),
        });
        let ap = new_account_pool(Arc::clone(&stable) as Arc<dyn Stable>);
        let mut block = AccountBlock {
            address: addr,
            block_type: BLOCK_TYPE_USER_SEND,
            height: 1,
            total_plasma: 100,
            base_plasma: 100,
            ..Default::default()
        };
        block.hash = block.compute_hash();
        {
            let mut state = ap.ap_mu.lock();
            apply_state(
                ap.get_account_manager_locked(&mut state, addr).unwrap(),
                &block,
                &[(TEST_APP_KEY_K1, "v1")],
            );
            ap.sync_uncommitted_count(&state);
        }
        let mut next = AccountBlock {
            address: addr,
            block_type: BLOCK_TYPE_USER_SEND,
            height: 2,
            total_plasma: 100,
            base_plasma: 100,
            previous_hash: block.hash,
            ..Default::default()
        };
        next.hash = next.compute_hash();
        *stable.stable_kv.lock() = build_stable_kv(
            &[block, next],
            &[&[(TEST_APP_KEY_K1, "v1")], &[(TEST_APP_KEY_K2, "next")]],
            2,
        );
        let mut state = ap.ap_mu.lock();
        ap.rebuild_locked(
            &mut state,
            &DetailedMomentum::new(
                Momentum {
                    height: 2,
                    hash: hash_b(2),
                    ..Default::default()
                },
                Vec::new(),
            ),
        )
        .unwrap();
        assert!(!state.managers.contains_key(&addr));
    }

    // (c) fork at same height
    {
        let addr = addr_u8(0, 45);
        let stable = Arc::new(AdvancingStable {
            stable_kv: Mutex::new(Arc::new(MemKv::new())),
        });
        let ap = new_account_pool(Arc::clone(&stable) as Arc<dyn Stable>);
        let mut block = AccountBlock {
            address: addr,
            block_type: BLOCK_TYPE_USER_SEND,
            height: 1,
            total_plasma: 100,
            base_plasma: 100,
            ..Default::default()
        };
        block.hash = block.compute_hash();
        {
            let mut state = ap.ap_mu.lock();
            apply_state(
                ap.get_account_manager_locked(&mut state, addr).unwrap(),
                &block,
                &[(TEST_APP_KEY_K1, "v1")],
            );
            ap.sync_uncommitted_count(&state);
        }
        let mut other = AccountBlock {
            address: addr,
            block_type: BLOCK_TYPE_USER_SEND,
            height: 1,
            total_plasma: 200,
            base_plasma: 200,
            data: b"fork".to_vec(),
            ..Default::default()
        };
        other.hash = other.compute_hash();
        assert_ne!(other.hash, block.hash);
        *stable.stable_kv.lock() = build_stable_kv(&[other], &[&[(TEST_APP_KEY_K2, "other")]], 1);
        let mut state = ap.ap_mu.lock();
        ap.rebuild_locked(
            &mut state,
            &DetailedMomentum::new(
                Momentum {
                    height: 1,
                    hash: hash_b(1),
                    ..Default::default()
                },
                Vec::new(),
            ),
        )
        .unwrap();
        assert!(!state.managers.contains_key(&addr));
    }
}

#[test]
fn rebuild_preserves_embedded_blocks() {
    let addr = addr_u8(0, 47);
    let stable = Arc::new(AdvancingStable {
        stable_kv: Mutex::new(Arc::new(MemKv::new())),
    });
    let ap = new_account_pool(stable as Arc<dyn Stable>);

    let mut h2 = AccountBlock {
        address: addr,
        block_type: BLOCK_TYPE_USER_RECEIVE,
        height: 1,
        total_plasma: 100,
        base_plasma: 100,
        ..Default::default()
    };
    h2.hash = h2.compute_hash();

    let mut h1 = AccountBlock {
        address: addr,
        block_type: BLOCK_TYPE_USER_SEND,
        height: 2,
        total_plasma: 100,
        base_plasma: 100,
        previous_hash: h2.hash,
        descendant_blocks: DescendantBlocks(vec![h2.clone()]),
        ..Default::default()
    };
    h1.hash = h1.compute_hash();

    {
        let mut state = ap.ap_mu.lock();
        apply_state(
            ap.get_account_manager_locked(&mut state, addr).unwrap(),
            &h1,
            &[(TEST_APP_KEY_K1, "h1")],
        );
        ap.sync_uncommitted_count(&state);
    }

    for _ in 0..3 {
        let mut state = ap.ap_mu.lock();
        ap.rebuild_locked(
            &mut state,
            &DetailedMomentum::new(
                Momentum {
                    height: 1,
                    hash: hash_b(1),
                    ..Default::default()
                },
                Vec::new(),
            ),
        )
        .unwrap();
    }

    let state = ap.ap_mu.lock();
    let mgr = state.managers.get(&addr).unwrap();
    assert_eq!(read_value(&ap, &state, addr, TEST_APP_KEY_K1), "h1");
    let block = mgr.block_by_height(2).unwrap();
    assert_eq!(block.descendant_blocks.len(), 1);
    assert_eq!(block.descendant_blocks[0].hash, h2.hash);
    let block2 = mgr.block_by_height(1).unwrap();
    assert_eq!(block2.hash, h2.hash);
}

// ============================================================================
// Tests from account_pool_replacement_guard_test.go
// ============================================================================

fn add_block_at_height(
    mgr: &mut AccountManager,
    address: Address,
    height: u64,
    previous_hash: Hash,
) -> AccountBlock {
    let mut block = AccountBlock {
        address,
        block_type: BLOCK_TYPE_USER_SEND,
        height,
        previous_hash,
        ..Default::default()
    };
    block.hash = block.compute_hash();
    mgr.add(&mut pool_tx(&block)).unwrap();
    block
}

fn add_malformed_batch_head(
    mgr: &mut AccountManager,
    address: Address,
    batch_height: u64,
    descendant_height: u64,
    descendant_prev_hash: Hash,
) {
    let mut descendant = AccountBlock {
        address,
        block_type: BLOCK_TYPE_USER_SEND,
        height: descendant_height,
        previous_hash: descendant_prev_hash,
        ..Default::default()
    };
    descendant.hash = descendant.compute_hash();

    let mut batch_head = AccountBlock {
        address,
        block_type: BLOCK_TYPE_USER_SEND,
        height: batch_height,
        previous_hash: descendant_prev_hash,
        descendant_blocks: DescendantBlocks(vec![descendant]),
        ..Default::default()
    };
    batch_head.hash = batch_head.compute_hash();
    mgr.add(&mut pool_tx(&batch_head)).unwrap();
}

/// Exchanges the first of three batches, of which the last one links to nothing below itself. The
/// later ones are not even looked at.
fn assert_only_the_first_batch_changes(ap: &AccountPool, address: Address, block1: &AccountBlock) {
    let later = |ap: &AccountPool| {
        let frontier = ap.get_frontier_account_store(address);
        let identifier = frontier.identifier().unwrap();
        let blocks: Vec<_> = (2..=4).map(|h| frontier.by_height(h).unwrap()).collect();
        (identifier, format!("{blocks:?}"))
    };
    let before = later(ap);
    let replacement = AccountBlock {
        address,
        block_type: BLOCK_TYPE_USER_SEND,
        height: 1,
        previous_hash: Hash::ZERO,
        base_plasma: 999,
        hash: block1.hash,
        ..Default::default()
    };
    let guard = InsertGuard::standalone("test-guard");
    ap.force_add_account_block_transaction(&guard, pool_tx(&replacement))
        .unwrap();
    assert_eq!(later(ap), before);
    let frontier = ap.get_frontier_account_store(address);
    let first = frontier.by_height(1).unwrap().unwrap();
    assert!(first.equal_bytes(&replacement));
}

#[test]
fn replacement_ignores_a_later_batch_at_its_previous_height() {
    let address = addr_u8(0, 1);
    let ap = new_account_pool(Arc::new(FakeStable));
    let block1 = {
        let mut state = ap.ap_mu.lock();
        let mgr = ap.get_account_manager_locked(&mut state, address).unwrap();
        let b1 = add_block_at_height(mgr, address, 1, Hash::ZERO);
        let b2 = add_block_at_height(mgr, address, 2, b1.hash);
        add_malformed_batch_head(mgr, address, 2, 3, b2.hash);
        ap.sync_uncommitted_count(&state);
        b1
    };
    assert_only_the_first_batch_changes(&ap, address, &block1);
}

#[test]
fn replacement_ignores_a_later_batch_below_its_previous_height() {
    let address = addr_u8(0, 1);
    let ap = new_account_pool(Arc::new(FakeStable));
    let block1 = {
        let mut state = ap.ap_mu.lock();
        let mgr = ap.get_account_manager_locked(&mut state, address).unwrap();
        let b1 = add_block_at_height(mgr, address, 1, Hash::ZERO);
        let b2 = add_block_at_height(mgr, address, 2, b1.hash);
        let b3 = add_block_at_height(mgr, address, 3, b2.hash);
        add_malformed_batch_head(mgr, address, 2, 4, b3.hash);
        ap.sync_uncommitted_count(&state);
        b1
    };
    assert_only_the_first_batch_changes(&ap, address, &block1);
}

// ============================================================================
// Tests from account_pool_replacement_test.go
// ============================================================================

#[test]
fn force_add_replaces_same_identifier_with_different_bytes() {
    let (base, a, b, descendant) = pool_block_chain();
    assert_eq!(a.identifier(), b.identifier());

    let ap = new_account_pool(MemStable::new());
    let guard = InsertGuard::standalone("test");
    ap.add_account_block_transaction(&guard, pool_tx(&base))
        .unwrap();
    ap.add_account_block_transaction(&guard, pool_tx(&a))
        .unwrap();
    ap.add_account_block_transaction(&guard, pool_tx(&descendant))
        .unwrap();
    ap.force_add_account_block_transaction(&guard, pool_tx(&b))
        .unwrap();

    let frontier = ap.get_frontier_account_store(a.address);
    assert_eq!(frontier.identifier().unwrap(), descendant.identifier());
    let stored = frontier.by_height(2).unwrap().unwrap();
    assert_eq!(stored.signature, b.signature);
}

#[test]
fn add_keeps_first_variant_of_same_identifier() {
    let (base, a, b, _) = pool_block_chain();
    let ap = new_account_pool(MemStable::new());
    let guard = InsertGuard::standalone("test");
    ap.add_account_block_transaction(&guard, pool_tx(&base))
        .unwrap();
    ap.add_account_block_transaction(&guard, pool_tx(&a))
        .unwrap();
    assert!(matches!(
        ap.add_account_block_transaction(&guard, pool_tx(&b)),
        Err(ChainError::BlockAlreadyInPool)
    ));

    let stored = ap
        .get_frontier_account_store(a.address)
        .by_height(2)
        .unwrap()
        .unwrap();
    assert_eq!(stored.signature, a.signature);
}

#[test]
fn restore_uncommitted_reverts_forced_replacement() {
    let (base, a, b, descendant) = pool_block_chain();
    let ap = new_account_pool(MemStable::new());
    let guard = InsertGuard::standalone("test");
    ap.add_account_block_transaction(&guard, pool_tx(&base))
        .unwrap();
    ap.add_account_block_transaction(&guard, pool_tx(&a))
        .unwrap();
    ap.add_account_block_transaction(&guard, pool_tx(&descendant))
        .unwrap();

    let patches_before = pool_patch_dumps(&ap, a.address, &[&base, &a, &descendant]);
    let snapshot = ap.snapshot_uncommitted(&guard, &[a.address]);

    ap.force_add_account_block_transaction(&guard, pool_tx(&b))
        .unwrap();
    let replaced = ap
        .get_frontier_account_store(a.address)
        .by_height(2)
        .unwrap()
        .unwrap();
    assert_eq!(replaced.signature, b.signature);

    ap.restore_uncommitted(&guard, Some(snapshot)).unwrap();

    let frontier = ap.get_frontier_account_store(a.address);
    assert_eq!(frontier.identifier().unwrap(), descendant.identifier());
    let stored = frontier.by_height(2).unwrap().unwrap();
    assert_eq!(stored.signature, a.signature);
    assert_eq!(
        ap.get_uncommitted_account_blocks_by_address(a.address)
            .len(),
        3
    );
    assert_eq!(
        patches_before,
        pool_patch_dumps(&ap, a.address, &[&base, &a, &descendant])
    );
}

#[test]
fn patch_dump_baselines_are_independent_copies() {
    let (base, a, _, _) = pool_block_chain();
    let ap = new_account_pool(MemStable::new());
    let guard = InsertGuard::standalone("test");
    ap.add_account_block_transaction(&guard, pool_tx(&base))
        .unwrap();
    ap.add_account_block_transaction(&guard, pool_tx(&a))
        .unwrap();

    let baseline = pool_patch_dumps(&ap, a.address, &[&a])[0].clone().unwrap();
    assert!(!baseline.is_empty());
    let mut mutated = ap.get_patch(a.address, a.identifier()).unwrap();
    mutated.put(b"extra", b"val");
    assert_ne!(baseline, mutated.dump());
    assert_eq!(
        baseline,
        pool_patch_dumps(&ap, a.address, &[&a])[0].clone().unwrap()
    );
}

#[test]
fn restore_uncommitted_keeps_batched_embedded_transaction() {
    let (base, receive) = embedded_receive_chain();
    let ap = new_account_pool(MemStable::new());
    let guard = InsertGuard::standalone("test");
    ap.add_account_block_transaction(&guard, pool_tx(&base))
        .unwrap();
    ap.add_account_block_transaction(&guard, pool_tx(&receive))
        .unwrap();

    let mut all: Vec<AccountBlock> = vec![base.clone()];
    all.extend(receive.descendant_blocks.iter().cloned());
    all.push(receive.clone());
    let all_refs: Vec<&AccountBlock> = all.iter().collect();

    assert_eq!(
        ap.get_frontier_account_store(receive.address)
            .identifier()
            .unwrap(),
        receive.identifier()
    );
    let patches_before = pool_patch_dumps(&ap, receive.address, &all_refs);

    let snapshot = ap.snapshot_uncommitted(&guard, &[receive.address]);
    let mut replacement = base.copy();
    replacement.height = 2;
    replacement.previous_hash = base.hash;
    replacement.hash = replacement.compute_hash();
    ap.force_add_account_block_transaction(&guard, pool_tx(&replacement))
        .unwrap();
    assert_eq!(
        ap.get_frontier_account_store(receive.address)
            .identifier()
            .unwrap(),
        replacement.identifier()
    );

    ap.restore_uncommitted(&guard, Some(snapshot)).unwrap();
    let frontier = ap.get_frontier_account_store(receive.address);
    assert_eq!(frontier.identifier().unwrap(), receive.identifier());
    for block in &all {
        let stored = frontier.by_height(block.height).unwrap().unwrap();
        assert!(stored.equal_bytes(block));
    }
    assert_eq!(
        patches_before,
        pool_patch_dumps(&ap, receive.address, &all_refs)
    );
}

#[test]
fn restore_uncommitted_empty_snapshot_clears_address() {
    let (base, a, _, _) = pool_block_chain();
    let ap = new_account_pool(MemStable::new());
    let guard = InsertGuard::standalone("test");
    let snapshot = ap.snapshot_uncommitted(&guard, &[a.address, a.address]);
    ap.add_account_block_transaction(&guard, pool_tx(&base))
        .unwrap();
    ap.add_account_block_transaction(&guard, pool_tx(&a))
        .unwrap();

    ap.restore_uncommitted(&guard, Some(snapshot)).unwrap();
    assert_eq!(
        ap.get_frontier_account_store(a.address)
            .identifier()
            .unwrap(),
        HashHeight::ZERO
    );
    assert_eq!(ap.get_all_uncommitted_account_blocks().len(), 0);
    assert_eq!(ap.uncommitted_count(), 0);
    ap.restore_uncommitted(&guard, None).unwrap();
}

#[test]
fn account_block_copy_preserves_bytes() {
    let (base, receive) = embedded_receive_chain();
    for block in [base, receive] {
        assert!(block.copy().equal_bytes(&block));
    }
}

#[test]
fn force_add_replacement_keeps_later_pending_blocks() {
    let (base, a, b, descendant) = pool_block_chain();
    let ap = new_account_pool(MemStable::new());
    let guard = InsertGuard::standalone("test");
    ap.add_account_block_transaction(&guard, pool_tx(&base))
        .unwrap();
    ap.add_account_block_transaction(&guard, pool_tx(&a))
        .unwrap();
    ap.add_account_block_transaction(&guard, pool_tx(&descendant))
        .unwrap();
    let patches_before = pool_patch_dumps(&ap, a.address, &[&descendant]);

    ap.force_add_account_block_transaction(&guard, pool_tx(&b))
        .unwrap();

    let frontier = ap.get_frontier_account_store(a.address);
    assert_eq!(frontier.identifier().unwrap(), descendant.identifier());
    assert!(frontier.by_height(2).unwrap().unwrap().equal_bytes(&b));
    assert!(frontier
        .by_height(3)
        .unwrap()
        .unwrap()
        .equal_bytes(&descendant));
    assert_eq!(
        ap.get_uncommitted_account_blocks_by_address(a.address)
            .len(),
        3
    );

    let patches_after = pool_patch_dumps(&ap, a.address, &[&descendant]);
    assert_eq!(
        patch_state(patches_after[0].as_deref().unwrap()),
        patch_state(patches_before[0].as_deref().unwrap())
    );
}

#[test]
fn force_add_replaces_batched_embedded_receive() {
    let (base, receive) = embedded_receive_chain();
    let ap = new_account_pool(MemStable::new());
    let guard = InsertGuard::standalone("test");
    ap.add_account_block_transaction(&guard, pool_tx(&base))
        .unwrap();
    ap.add_account_block_transaction(&guard, pool_tx(&receive))
        .unwrap();

    let mut variant = receive.copy();
    variant.changes_hash = Hash::new(b"same identifier, different bytes");
    assert_eq!(variant.identifier(), receive.identifier());
    ap.force_add_account_block_transaction(&guard, pool_tx(&variant))
        .unwrap();

    let frontier = ap.get_frontier_account_store(receive.address);
    assert_eq!(frontier.identifier().unwrap(), receive.identifier());
    assert!(frontier
        .by_height(receive.height)
        .unwrap()
        .unwrap()
        .equal_bytes(&variant));
    for d in receive.descendant_blocks.iter() {
        assert!(frontier
            .by_height(d.height)
            .unwrap()
            .unwrap()
            .equal_bytes(d));
    }
}

#[test]
fn force_add_replaces_batched_embedded_receive_as_first_transaction() {
    let address = PILLAR_CONTRACT;
    let mut previous = Hash::ZERO;
    let mut descendants = Vec::new();
    for height in 1..=2 {
        let mut d = AccountBlock {
            version: 1,
            chain_identifier: 1,
            block_type: BLOCK_TYPE_CONTRACT_SEND,
            address,
            height,
            previous_hash: previous,
            amount: WireInt::ZERO,
            ..Default::default()
        };
        d.hash = d.compute_hash();
        previous = d.hash;
        descendants.push(d);
    }
    let mut receive = AccountBlock {
        version: 1,
        chain_identifier: 1,
        block_type: BLOCK_TYPE_CONTRACT_RECEIVE,
        address,
        height: 3,
        previous_hash: previous,
        amount: WireInt::ZERO,
        descendant_blocks: DescendantBlocks(descendants),
        ..Default::default()
    };
    receive.hash = receive.compute_hash();
    assert_eq!(receive.previous(), HashHeight::ZERO);

    let ap = new_account_pool(MemStable::new());
    let guard = InsertGuard::standalone("test");
    ap.add_account_block_transaction(&guard, pool_tx(&receive))
        .unwrap();

    let mut variant = receive.copy();
    variant.changes_hash = Hash::new(b"same identifier, different bytes");
    ap.force_add_account_block_transaction(&guard, pool_tx(&variant))
        .unwrap();

    let frontier = ap.get_frontier_account_store(address);
    assert_eq!(frontier.identifier().unwrap(), receive.identifier());
    assert!(frontier
        .by_height(receive.height)
        .unwrap()
        .unwrap()
        .equal_bytes(&variant));
}

#[test]
fn force_add_replacement_keeps_later_batched_receive() {
    let (base, receive_a) = embedded_receive_chain();
    let receive_b = batched_receive_on(&receive_a, 5);

    let ap = new_account_pool(MemStable::new());
    let guard = InsertGuard::standalone("test");
    ap.add_account_block_transaction(&guard, pool_tx(&base))
        .unwrap();
    ap.add_account_block_transaction(&guard, pool_tx(&receive_a))
        .unwrap();
    ap.add_account_block_transaction(&guard, pool_tx(&receive_b))
        .unwrap();
    let patches_before = pool_patch_dumps(&ap, base.address, &[&receive_b]);

    let mut variant = receive_a.copy();
    variant.changes_hash = Hash::new(b"same identifier, different bytes");
    ap.force_add_account_block_transaction(&guard, pool_tx(&variant))
        .unwrap();

    let frontier = ap.get_frontier_account_store(base.address);
    assert_eq!(frontier.identifier().unwrap(), receive_b.identifier());
    for d in receive_b.descendant_blocks.iter() {
        assert!(frontier
            .by_height(d.height)
            .unwrap()
            .unwrap()
            .equal_bytes(d));
    }
    assert!(frontier
        .by_height(receive_b.height)
        .unwrap()
        .unwrap()
        .equal_bytes(&receive_b));
    let patches_after = pool_patch_dumps(&ap, base.address, &[&receive_b]);
    assert_eq!(
        patch_state(patches_after[0].as_deref().unwrap()),
        patch_state(patches_before[0].as_deref().unwrap())
    );
}

#[test]
fn batched_receive_against_competing_chain() {
    let (base, receive) = embedded_receive_chain();
    let mut competitor = AccountBlock {
        version: 1,
        chain_identifier: 1,
        block_type: BLOCK_TYPE_CONTRACT_RECEIVE,
        address: base.address,
        height: 2,
        previous_hash: base.hash,
        amount: WireInt::ZERO,
        changes_hash: Hash::new(b"competitor"),
        ..Default::default()
    };
    competitor.hash = competitor.compute_hash();

    // forced
    {
        let ap = new_account_pool(MemStable::new());
        let guard = InsertGuard::standalone("test");
        ap.add_account_block_transaction(&guard, pool_tx(&base))
            .unwrap();
        ap.add_account_block_transaction(&guard, pool_tx(&competitor))
            .unwrap();
        ap.force_add_account_block_transaction(&guard, pool_tx(&receive))
            .unwrap();
        assert_eq!(
            ap.get_frontier_account_store(base.address)
                .identifier()
                .unwrap(),
            receive.identifier()
        );
    }

    // not forced
    {
        let ap = new_account_pool(MemStable::new());
        ap.higher_priority(&competitor, &receive).unwrap();
        assert!(matches!(
            ap.higher_priority(&receive, &competitor),
            Err(ChainError::ForkLostTieBreak)
        ));

        let guard = InsertGuard::standalone("test");
        ap.add_account_block_transaction(&guard, pool_tx(&base))
            .unwrap();
        ap.add_account_block_transaction(&guard, pool_tx(&competitor))
            .unwrap();
        // The pending contract block has a changes hash, so priority is never compared.
        assert!(matches!(
            ap.add_account_block_transaction(&guard, pool_tx(&receive)),
            Err(ChainError::EmbeddedBlockImmutable)
        ));
        assert_eq!(
            ap.get_frontier_account_store(base.address)
                .identifier()
                .unwrap(),
            competitor.identifier()
        );
    }
}

fn committed_pool(base: &AccountBlock, a: &AccountBlock) -> Arc<AccountPool> {
    let stable = MemStable::new();
    let staging = new_account_pool(Arc::clone(&stable) as Arc<dyn Stable>);
    let guard = InsertGuard::standalone("test");
    staging
        .add_account_block_transaction(&guard, pool_tx(base))
        .unwrap();
    staging
        .add_account_block_transaction(&guard, pool_tx(a))
        .unwrap();
    let store = stable.account_kv(base.address);
    for block in [base, a] {
        let patch = staging.get_patch(base.address, block.identifier()).unwrap();
        store.apply_patch(&patch).unwrap();
    }
    let ap = new_account_pool(stable as Arc<dyn Stable>);
    assert_eq!(
        ap.get_stable_account_store(base.address)
            .identifier()
            .unwrap(),
        a.identifier()
    );
    ap
}

#[test]
fn rejects_batch_below_stable_frontier() {
    let (base, a, _, descendant) = pool_block_chain();
    let ap = committed_pool(&base, &a);
    let guard = InsertGuard::standalone("test");
    ap.add_account_block_transaction(&guard, pool_tx(&descendant))
        .unwrap();
    assert_eq!(
        ap.get_uncommitted_account_blocks_by_address(base.address)
            .len(),
        1
    );

    let zero = AccountBlock {
        address: base.address,
        hash: Hash::ZERO,
        ..Default::default()
    };
    let batch = batched_receive_on(&zero, 1);
    assert_eq!(batch.previous(), HashHeight::ZERO);
    assert_eq!(batch.height, 3);

    assert!(ap
        .force_add_account_block_transaction(&guard, pool_tx(&batch))
        .is_err());
    assert_eq!(
        ap.get_uncommitted_account_blocks_by_address(base.address)
            .len(),
        1
    );
    assert_eq!(
        ap.get_frontier_account_store(base.address)
            .identifier()
            .unwrap(),
        descendant.identifier()
    );
}

/// The later ones link to an identifier that is still there, so they stay (go-zenon-v1
/// `ForceAddAccountBlockTransaction`).
#[test]
fn replacement_copies_no_later_batch() {
    let (base, a, b, descendant) = pool_block_chain();
    let ap = new_account_pool(MemStable::new());
    let guard = InsertGuard::standalone("test");
    for block in [&base, &a, &descendant] {
        ap.add_account_block_transaction(&guard, pool_tx(block))
            .unwrap();
    }
    let patches = || -> Vec<_> {
        let state = ap.ap_mu.lock();
        let layers = state.managers[&a.address].layers.iter();
        layers.map(|layer| Arc::clone(&layer.patch)).collect()
    };
    let before = patches();
    ap.force_add_account_block_transaction(&guard, pool_tx(&b))
        .unwrap();
    let kept = before
        .iter()
        .zip(&patches())
        .map(|(x, y)| Arc::ptr_eq(x, y))
        .collect::<Vec<_>>();
    assert_eq!(kept, [true, false, true]);
    let frontier = ap.get_frontier_account_store(a.address);
    assert_eq!(frontier.identifier().unwrap(), descendant.identifier());
    assert!(frontier.by_height(2).unwrap().unwrap().equal_bytes(&b));
}

#[test]
fn batch_competes_at_its_fork_point() {
    let (base, mut receive) = embedded_receive_chain();
    receive.base_plasma = 1;
    receive.total_plasma = 2;
    receive.hash = receive.compute_hash();

    for length in [2usize, 4] {
        let ap = new_account_pool(MemStable::new());
        let guard = InsertGuard::standalone("test");
        ap.add_account_block_transaction(&guard, pool_tx(&base))
            .unwrap();
        let mut prev = base.clone();
        for i in 0..length {
            let total = if i == 0 { 1 } else { 3 };
            prev = plasma_block(&prev, (2 + i) as u64, total);
            ap.add_account_block_transaction(&guard, pool_tx(&prev))
                .unwrap();
        }
        ap.add_account_block_transaction(&guard, pool_tx(&receive))
            .unwrap();
        assert_eq!(
            ap.get_frontier_account_store(base.address)
                .identifier()
                .unwrap(),
            receive.identifier()
        );
    }
}

#[test]
fn height_one_blocks_compete_on_plasma() {
    let zero = AccountBlock {
        address: PILLAR_CONTRACT,
        hash: Hash::ZERO,
        ..Default::default()
    };
    let pending = plasma_block(&zero, 1, 2);
    let child = plasma_block(&pending, 2, 2);

    for (total_plasma, wins) in [(3u64, true), (1u64, false)] {
        let ap = new_account_pool(MemStable::new());
        let guard = InsertGuard::standalone("test");
        ap.add_account_block_transaction(&guard, pool_tx(&pending))
            .unwrap();
        ap.add_account_block_transaction(&guard, pool_tx(&child))
            .unwrap();
        let competing = plasma_block(&zero, 1, total_plasma);
        assert_eq!(competing.previous(), HashHeight::ZERO);

        let res = ap.add_account_block_transaction(&guard, pool_tx(&competing));
        let frontier = ap
            .get_frontier_account_store(zero.address)
            .identifier()
            .unwrap();
        if wins {
            res.unwrap();
            assert_eq!(frontier, competing.identifier());
        } else {
            assert!(matches!(res, Err(ChainError::BlockPriceWorse)));
            assert_eq!(frontier, child.identifier());
        }
    }
}

#[test]
fn restore_uncommitted_restores_block_index() {
    let (base, a, b, descendant) = pool_block_chain();
    let ap = new_account_pool(MemStable::new());
    let guard = InsertGuard::standalone("test");
    ap.add_account_block_transaction(&guard, pool_tx(&base))
        .unwrap();
    ap.add_account_block_transaction(&guard, pool_tx(&a))
        .unwrap();
    ap.add_account_block_transaction(&guard, pool_tx(&descendant))
        .unwrap();

    let snapshot = ap.snapshot_uncommitted(&guard, &[a.address]);
    ap.force_add_account_block_transaction(&guard, pool_tx(&b))
        .unwrap();
    {
        let state = ap.ap_mu.lock();
        let indexed = state.managers[&a.address].block_by_height(2).unwrap();
        assert!(indexed.equal_bytes(&b));
    }

    ap.restore_uncommitted(&guard, Some(snapshot)).unwrap();
    {
        let state = ap.ap_mu.lock();
        let mgr = &state.managers[&a.address];
        assert_eq!(mgr.blocks.len(), 3);
        assert!(mgr.block_by_height(2).unwrap().equal_bytes(&a));
    }
    let frontier = ap.get_frontier_account_store(a.address);
    for block in [&base, &a, &descendant] {
        let indexed = ap.ap_mu.lock().managers[&a.address]
            .block_by_height(block.height)
            .unwrap();
        let stored = frontier.by_height(block.height).unwrap().unwrap();
        assert!(indexed.equal_bytes(&stored));
    }
}

// ============================================================================
// Tests from account_pool_rollback_regression_test.go
// ============================================================================

#[test]
fn delete_momentum_keeps_prefix_application_state() {
    let address = addr_u8(0, 1);
    let ap = new_account_pool(Arc::new(FakeStable));

    let mut b1 = AccountBlock {
        address,
        block_type: BLOCK_TYPE_USER_SEND,
        height: 1,
        total_plasma: 100,
        base_plasma: 100,
        momentum_acknowledged: HashHeight::new(hash_b(1), 5),
        ..Default::default()
    };
    b1.hash = b1.compute_hash();

    let mut b2 = AccountBlock {
        address,
        block_type: BLOCK_TYPE_USER_SEND,
        height: 2,
        previous_hash: b1.hash,
        total_plasma: 100,
        base_plasma: 100,
        momentum_acknowledged: HashHeight::new(hash_b(2), 10),
        ..Default::default()
    };
    b2.hash = b2.compute_hash();

    {
        let mut state = ap.ap_mu.lock();
        let mgr = ap.get_account_manager_locked(&mut state, address).unwrap();
        apply_state(
            mgr,
            &b1,
            &[(TEST_APP_KEY_K1, "v1"), (TEST_APP_KEY_SHARED, "b1")],
        );
        apply_state(
            mgr,
            &b2,
            &[(TEST_APP_KEY_K2, "v2"), (TEST_APP_KEY_SHARED, "b2")],
        );
        ap.sync_uncommitted_count(&state);
    }

    ap.delete_momentum(&DetailedMomentum::new(
        Momentum {
            height: 10,
            hash: hash_b(10),
            ..Default::default()
        },
        Vec::new(),
    ));

    let assert_prefix = |stage: &str| {
        let state = ap.ap_mu.lock();
        let m = state.managers.get(&address).expect(stage);
        assert_eq!(m.frontier_identifier(), b1.identifier(), "{stage}");
        assert_eq!(
            read_value(&ap, &state, address, TEST_APP_KEY_K1),
            "v1",
            "{stage}"
        );
        assert_eq!(
            read_value(&ap, &state, address, TEST_APP_KEY_SHARED),
            "b1",
            "{stage}"
        );
        assert_eq!(
            read_value(&ap, &state, address, TEST_APP_KEY_K2),
            "",
            "{stage}"
        );
    };

    assert_prefix("after DeleteMomentum");
    {
        let mut state = ap.ap_mu.lock();
        ap.rebuild_locked(
            &mut state,
            &DetailedMomentum::new(
                Momentum {
                    height: 9,
                    hash: hash_b(9),
                    ..Default::default()
                },
                Vec::new(),
            ),
        )
        .unwrap();
    }
    assert_prefix("after rebuild");
}

#[test]
fn rebuild_failure_isolates_failing_address() {
    const ADDRESS_COUNT: usize = 21;
    const FAILING_INDEX: usize = 7;
    const REPEAT_RUNS: usize = 50;
    const ROLLBACK_HEIGHT: u64 = 10;

    for _run in 0..REPEAT_RUNS {
        let stable = MemStable::new();
        let ap = new_account_pool(Arc::clone(&stable) as Arc<dyn Stable>);

        let failing_address = Address::ZERO;
        let mut addresses: Vec<Address> = (0..ADDRESS_COUNT)
            .map(|i| addr_u8((i + 1) as u8, 0))
            .collect();
        addresses[FAILING_INDEX] = failing_address;

        let mut pre_rebuild_gen: HashMap<Address, u64> = HashMap::new();
        {
            let mut state = ap.ap_mu.lock();
            for &address in &addresses {
                let mgr = ap.get_account_manager_locked(&mut state, address).unwrap();
                pre_rebuild_gen.insert(address, mgr.generation);

                let mut first = AccountBlock {
                    address,
                    block_type: BLOCK_TYPE_USER_SEND,
                    height: 1,
                    total_plasma: 100,
                    base_plasma: 100,
                    ..Default::default()
                };
                first.hash = first.compute_hash();
                apply_state(mgr, &first, &[(TEST_APP_KEY_K1, "v1")]);

                let mut second = AccountBlock {
                    address,
                    block_type: BLOCK_TYPE_USER_SEND,
                    height: 2,
                    previous_hash: first.hash,
                    total_plasma: 100,
                    base_plasma: 100,
                    ..Default::default()
                };
                second.hash = second.compute_hash();
                apply_state(mgr, &second, &[(TEST_APP_KEY_K2, "v2")]);
            }
            ap.sync_uncommitted_count(&state);
        }

        let mut foreign = AccountBlock {
            address: failing_address,
            block_type: BLOCK_TYPE_USER_SEND,
            height: 1,
            total_plasma: 100,
            base_plasma: 100,
            data: b"foreign".to_vec(),
            ..Default::default()
        };
        foreign.hash = foreign.compute_hash();
        let foreign_data = foreign.serialize().unwrap();
        stable
            .account_kv(failing_address)
            .set_frontier(foreign.identifier(), &foreign_data)
            .unwrap();

        let mut state = ap.ap_mu.lock();
        let err = ap.rebuild_locked(
            &mut state,
            &DetailedMomentum::new(
                Momentum {
                    height: ROLLBACK_HEIGHT,
                    hash: hash_b(ROLLBACK_HEIGHT as u8),
                    ..Default::default()
                },
                Vec::new(),
            ),
        );
        assert!(err.is_err());
        assert!(!state.managers.contains_key(&failing_address));

        for &address in &addresses {
            if address == failing_address {
                continue;
            }
            let m = state
                .managers
                .get(&address)
                .expect("unaffected address dropped");
            assert_ne!(
                m.generation, pre_rebuild_gen[&address],
                "unaffected address {address} was not rebuilt"
            );
            assert_eq!(m.blocks.len(), 2);
            assert_eq!(m.frontier_identifier().height, 2);
            assert_eq!(read_value(&ap, &state, address, TEST_APP_KEY_K2), "v2");
        }
    }
}

/// Whoever signs two blocks of one height decides which one a momentum confirms. That the pool had
/// the other one is no error of this node, and go-zenon-v1 does not mention it.
#[test]
fn a_confirmed_block_other_than_the_pending_one_is_no_error() {
    let stable = MemStable::new();
    let ap = new_account_pool(Arc::clone(&stable) as Arc<dyn Stable>);
    let block = |previous: HashHeight, data: &[u8]| {
        let mut block = AccountBlock {
            address: addr_u8(0, 9),
            block_type: BLOCK_TYPE_USER_SEND,
            previous_hash: previous.hash,
            height: previous.height + 1,
            data: data.to_vec(),
            ..Default::default()
        };
        block.hash = block.compute_hash();
        block
    };
    let first = block(HashHeight::ZERO, b"pending");
    let second = block(first.identifier(), b"pending");
    let confirmed = block(HashHeight::ZERO, b"confirmed");
    {
        let mut state = ap.ap_mu.lock();
        let manager = ap.get_account_manager_locked(&mut state, first.address);
        let manager = manager.unwrap();
        apply_state(manager, &first, &[]);
        apply_state(manager, &second, &[]);
        ap.sync_uncommitted_count(&state);
    }
    stable
        .account_kv(confirmed.address)
        .set_frontier(confirmed.identifier(), &confirmed.serialize().unwrap())
        .unwrap();

    let momentum = Momentum {
        height: 2,
        ..Default::default()
    };
    let detailed = DetailedMomentum::new(momentum, vec![confirmed]);
    let ((), logs) = SaveLogs::of(|| ap.insert_momentum(&detailed));
    assert!(ap.ap_mu.lock().managers.is_empty());
    assert!(logs.contains("dropping pending blocks"), "{logs}");
    assert!(!logs.contains(" level=error "), "{logs}");
}

#[test]
fn delete_momentum_shared_key_assertion_is_meaningful() {
    let address = addr_u8(0, 9);
    let ap = new_account_pool(Arc::new(FakeStable));
    let mut state = ap.ap_mu.lock();
    let mgr = ap.get_account_manager_locked(&mut state, address).unwrap();

    let mut block = AccountBlock {
        address,
        block_type: BLOCK_TYPE_USER_SEND,
        height: 1,
        total_plasma: 100,
        base_plasma: 100,
        ..Default::default()
    };
    block.hash = block.compute_hash();
    apply_state(mgr, &block, &[(TEST_APP_KEY_SHARED, "expected")]);

    assert_eq!(
        read_value(&ap, &state, address, TEST_APP_KEY_SHARED),
        "expected"
    );
    assert_eq!(read_value(&ap, &state, address, "testapp/absent"), "");
}

// ============================================================================
// Tests from account_pool_uncommitted_listing_test.go
// ============================================================================

struct ListingState {
    current: Arc<dyn KvRead + Send + Sync>,
    queued: VecDeque<Arc<dyn KvRead + Send + Sync>>,
}

struct ListingStable {
    state: Mutex<ListingState>,
}

impl ListingStable {
    fn new(
        current: Arc<dyn KvRead + Send + Sync>,
        queued: Vec<Arc<dyn KvRead + Send + Sync>>,
    ) -> Arc<Self> {
        Arc::new(Self {
            state: Mutex::new(ListingState {
                current,
                queued: queued.into(),
            }),
        })
    }

    fn set_current(&self, kv: Arc<dyn KvRead + Send + Sync>) {
        self.state.lock().current = kv;
    }
}

impl Stable for ListingStable {
    fn get_stable_account_kv(&self, _: Address) -> Arc<dyn KvRead + Send + Sync> {
        let mut st = self.state.lock();
        let result = Arc::clone(&st.current);
        if let Some(next) = st.queued.pop_front() {
            st.current = next;
        }
        result
    }

    fn get_frontier_momentum_store(&self) -> Option<MomentumStore<Arc<dyn KvRead + Send + Sync>>> {
        None
    }
}

fn listing_chain(length: usize) -> Vec<AccountBlock> {
    let address: Address = "z1qqjfammypam0sjhzst0jfjth60vy9g8w0g5lhg".parse().unwrap();
    let mut blocks: Vec<AccountBlock> = Vec::with_capacity(length);
    for i in 0..length {
        let mut block = AccountBlock {
            version: 1,
            chain_identifier: 1,
            block_type: BLOCK_TYPE_USER_SEND,
            address,
            height: (i + 1) as u64,
            amount: WireInt::ZERO,
            signature: vec![(i + 1) as u8; 64],
            previous_hash: if i > 0 {
                blocks[i - 1].hash
            } else {
                Hash::ZERO
            },
            ..Default::default()
        };
        block.hash = block.compute_hash();
        blocks.push(block);
    }
    blocks
}

fn committed_states(blocks: &[AccountBlock]) -> Vec<Arc<dyn KvRead + Send + Sync>> {
    let staging = new_account_pool(MemStable::new());
    let guard = InsertGuard::standalone("test");
    for block in blocks {
        staging
            .add_account_block_transaction(&guard, pool_tx(block))
            .unwrap();
    }
    let mut states: Vec<Arc<dyn KvRead + Send + Sync>> = Vec::with_capacity(blocks.len() + 1);
    for height in 0..=blocks.len() {
        let mut state = MemKv::new();
        for block in &blocks[..height] {
            let patch = staging
                .get_patch(block.address, block.identifier())
                .unwrap();
            apply_patch(&mut state, &patch).unwrap();
        }
        states.push(Arc::new(state));
    }
    states
}

fn expect_listing(got: &[AccountBlock], want: &[&AccountBlock]) {
    assert_eq!(got.len(), want.len());
    for (g, w) in got.iter().zip(want.iter()) {
        assert_eq!(g.identifier(), w.identifier());
    }
}

#[test]
fn uncommitted_listing_committed_state_below_manager() {
    let blocks = listing_chain(2);
    let address = blocks[0].address;
    let states = committed_states(&blocks);

    let stable = ListingStable::new(Arc::clone(&states[2]), Vec::new());
    let ap = new_account_pool(Arc::clone(&stable) as Arc<dyn Stable>);
    assert_eq!(
        ap.get_frontier_account_store(address).identifier().unwrap(),
        blocks[1].identifier()
    );

    stable.set_current(Arc::clone(&states[1]));
    expect_listing(&ap.get_all_uncommitted_account_blocks(), &[]);
    expect_listing(&ap.get_uncommitted_account_blocks_by_address(address), &[]);
}

#[test]
fn uncommitted_listing_committed_state_below_manager_with_pending() {
    let blocks = listing_chain(4);
    let address = blocks[0].address;
    let states = committed_states(&blocks);

    let stable = ListingStable::new(Arc::clone(&states[2]), Vec::new());
    let ap = new_account_pool(Arc::clone(&stable) as Arc<dyn Stable>);
    let guard = InsertGuard::standalone("test");
    ap.add_account_block_transaction(&guard, pool_tx(&blocks[2]))
        .unwrap();
    ap.add_account_block_transaction(&guard, pool_tx(&blocks[3]))
        .unwrap();
    expect_listing(
        &ap.get_uncommitted_account_blocks_by_address(address),
        &[&blocks[2], &blocks[3]],
    );

    stable.set_current(Arc::clone(&states[1]));
    expect_listing(
        &ap.get_all_uncommitted_account_blocks(),
        &[&blocks[2], &blocks[3]],
    );
    expect_listing(
        &ap.get_uncommitted_account_blocks_by_address(address),
        &[&blocks[2], &blocks[3]],
    );
    // They don't follow what is confirmed now, so that is the state of the account.
    assert_eq!(
        ap.get_frontier_account_store(address).identifier().unwrap(),
        blocks[0].identifier()
    );
    assert!(ap
        .get_account_store(address, blocks[3].identifier())
        .is_none());

    stable.set_current(Arc::clone(&states[0]));
    expect_listing(
        &ap.get_all_uncommitted_account_blocks(),
        &[&blocks[2], &blocks[3]],
    );
    expect_listing(
        &ap.get_uncommitted_account_blocks_by_address(address),
        &[&blocks[2], &blocks[3]],
    );
}

#[test]
fn uncommitted_listing_committed_state_advances_before_manager_is_created() {
    let blocks = listing_chain(2);
    let address = blocks[0].address;
    let states = committed_states(&blocks);

    let stable = ListingStable::new(Arc::clone(&states[1]), vec![Arc::clone(&states[2])]);
    let ap = new_account_pool(stable as Arc<dyn Stable>);
    expect_listing(&ap.get_uncommitted_account_blocks_by_address(address), &[]);
    assert!(ap.ap_mu.lock().managers.is_empty());

    assert_eq!(
        ap.get_frontier_account_store(address).identifier().unwrap(),
        blocks[0].identifier()
    );
    assert_eq!(
        ap.get_frontier_account_store(address).identifier().unwrap(),
        blocks[1].identifier()
    );
    assert!(ap.ap_mu.lock().managers.is_empty());
}

#[test]
fn uncommitted_listing_committed_state_above_manager() {
    let blocks = listing_chain(4);
    let address = blocks[0].address;
    let states = committed_states(&blocks);

    let stable = ListingStable::new(Arc::clone(&states[1]), Vec::new());
    let ap = new_account_pool(Arc::clone(&stable) as Arc<dyn Stable>);
    let guard = InsertGuard::standalone("test");
    for block in &blocks[1..] {
        ap.add_account_block_transaction(&guard, pool_tx(block))
            .unwrap();
    }
    expect_listing(
        &ap.get_uncommitted_account_blocks_by_address(address),
        &[&blocks[1], &blocks[2], &blocks[3]],
    );

    stable.set_current(Arc::clone(&states[2]));
    expect_listing(
        &ap.get_uncommitted_account_blocks_by_address(address),
        &[&blocks[2], &blocks[3]],
    );

    stable.set_current(Arc::clone(&states[4]));
    expect_listing(&ap.get_all_uncommitted_account_blocks(), &[]);
}

/// A reader that comes between a momentum and the pool's answer to it gets a batch that the
/// momentum confirmed out of the confirmed state, with the others on top
/// (`AccountPool.GetFrontierAccountStore`, `AccountPool.GetAccountStore`).
#[test]
fn a_batch_that_was_just_confirmed_is_read_as_it_was_confirmed() {
    let blocks = listing_chain(3);
    let address = blocks[0].address;
    let stable = ListingStable::new(Arc::new(MemKv::new()), Vec::new());
    let ap = new_account_pool(Arc::clone(&stable) as Arc<dyn Stable>);
    let guard = InsertGuard::standalone("test");
    for block in &blocks {
        ap.add_account_block_transaction(&guard, pool_tx(block))
            .unwrap();
    }

    // The hash does not cover the signature, so this is the same block.
    let mut confirmed = blocks[0].copy();
    confirmed.signature = vec![9; 64];
    stable.set_current(Arc::clone(&committed_states(&[confirmed])[1]));

    let of_second = ap.get_account_store(address, blocks[1].identifier());
    let stores = [ap.get_frontier_account_store(address), of_second.unwrap()];
    for (store, last) in stores.iter().zip([&blocks[2], &blocks[1]]) {
        assert_eq!(store.identifier().unwrap(), last.identifier());
        let first = store.by_height(1).unwrap().unwrap();
        assert_eq!(first.signature, vec![9; 64]);
    }
}

#[test]
fn uncommitted_listing_at_u64_max_does_not_overflow() {
    let address = addr_u8(0, 77);
    let mut max_kv = MemKv::new();
    let mut max_block = AccountBlock {
        address,
        block_type: BLOCK_TYPE_USER_SEND,
        height: u64::MAX,
        ..Default::default()
    };
    max_block.hash = max_block.compute_hash();
    write_frontier_entry(
        &mut max_kv,
        max_block.identifier(),
        &max_block.serialize().unwrap(),
    )
    .unwrap();
    let stable = ListingStable::new(Arc::new(max_kv), Vec::new());
    let ap = new_account_pool(stable as Arc<dyn Stable>);
    {
        let mut state = ap.ap_mu.lock();
        let _ = ap.get_account_manager_locked(&mut state, address).unwrap();
    }
    expect_listing(&ap.get_uncommitted_account_blocks_by_address(address), &[]);
}

// ============================================================================
// Tests from test_suffix_fix_test.go
// ============================================================================

#[test]
fn delete_momentum_suffix_truncation() {
    let ap = new_account_pool(Arc::new(FakeStable));
    let addr = addr_u8(0, 1);

    let mut b1 = AccountBlock {
        address: addr,
        block_type: BLOCK_TYPE_USER_SEND,
        height: 1,
        momentum_acknowledged: HashHeight::new(hash_b(1), 5),
        ..Default::default()
    };
    b1.hash = b1.compute_hash();
    let mut b2 = AccountBlock {
        address: addr,
        block_type: BLOCK_TYPE_USER_SEND,
        height: 2,
        previous_hash: b1.hash,
        momentum_acknowledged: HashHeight::new(hash_b(2), 10),
        ..Default::default()
    };
    b2.hash = b2.compute_hash();

    {
        let mut state = ap.ap_mu.lock();
        let mgr = ap.get_account_manager_locked(&mut state, addr).unwrap();
        mgr.add(&mut pool_tx(&b1)).unwrap();
        mgr.add(&mut pool_tx(&b2)).unwrap();
        ap.sync_uncommitted_count(&state);
    }

    ap.delete_momentum(&DetailedMomentum::new(
        Momentum {
            height: 10,
            hash: hash_b(10),
            ..Default::default()
        },
        Vec::new(),
    ));

    let state = ap.ap_mu.lock();
    let m = state.managers.get(&addr).expect("b1 must survive");
    assert_eq!(m.blocks.len(), 1);
    assert!(m.blocks.contains_key(&1));
    assert!(!m.blocks.contains_key(&2));
}

#[test]
fn delete_momentum_all_stale() {
    let ap = new_account_pool(Arc::new(FakeStable));
    let addr = addr_u8(0, 2);
    let mut b1 = AccountBlock {
        address: addr,
        block_type: BLOCK_TYPE_USER_SEND,
        height: 1,
        momentum_acknowledged: HashHeight::new(hash_b(1), 10),
        ..Default::default()
    };
    b1.hash = b1.compute_hash();
    {
        let mut state = ap.ap_mu.lock();
        ap.get_account_manager_locked(&mut state, addr)
            .unwrap()
            .add(&mut pool_tx(&b1))
            .unwrap();
        ap.sync_uncommitted_count(&state);
    }
    ap.delete_momentum(&DetailedMomentum::new(
        Momentum {
            height: 10,
            hash: hash_b(10),
            ..Default::default()
        },
        Vec::new(),
    ));
    assert!(!ap.ap_mu.lock().managers.contains_key(&addr));
}

// ============================================================================
// Tests from acknowledgement_recency_test.go (lines 352-549)
// ============================================================================

fn ack_hash(height: u64) -> Hash {
    let mut b = [0u8; 32];
    b[0] = 0xac;
    b[1] = (height >> 8) as u8;
    b[2] = height as u8;
    Hash(b)
}

fn ack_at(height: u64) -> HashHeight {
    HashHeight::new(ack_hash(height), height)
}

struct RecencyParentKv {
    identifier: HashHeight,
    spork_storage: Arc<MemKv>,
    spork_store_missing: bool,
}

impl KvRead for RecencyParentKv {
    fn get(&self, key: &[u8]) -> Result<Option<Vec<u8>>, KvError> {
        if key == FRONTIER_IDENTIFIER_KEY {
            return Ok(Some(self.identifier.serialize()));
        }
        if let Some(h) = parse_entry_by_height_key(key) {
            let m = Momentum {
                hash: ack_hash(h),
                height: h,
                ..Default::default()
            };
            return Ok(Some(m.serialize().unwrap()));
        }
        let spork_prefix = get_account_storage_prefix(SPORK_CONTRACT);
        if let Some(rest) = key.strip_prefix(spork_prefix.as_slice()) {
            if self.spork_store_missing {
                return Err(KvError::Other("no spork contract store".into()));
            }
            return self.spork_storage.get(rest);
        }
        Ok(None)
    }

    fn iter_prefix<'a>(&'a self, prefix: &[u8]) -> Result<KvIter<'a>, KvError> {
        let spork_prefix = get_account_storage_prefix(SPORK_CONTRACT);
        if let Some(rest) = prefix.strip_prefix(spork_prefix.as_slice()) {
            if self.spork_store_missing {
                return Err(KvError::Other("no spork contract store".into()));
            }
            let items: Vec<KvItem> = self
                .spork_storage
                .iter_prefix(rest)?
                .map(|item| {
                    item.map(|(k, v)| {
                        let mut full = Vec::with_capacity(spork_prefix.len() + k.len());
                        full.extend_from_slice(&spork_prefix);
                        full.extend_from_slice(&k);
                        (full, v)
                    })
                })
                .collect();
            return Ok(Box::new(items.into_iter()));
        }
        Ok(Box::new(std::iter::empty()))
    }
}

struct RecencyStable {
    frontier: Mutex<Arc<RecencyParentKv>>,
}

impl Stable for RecencyStable {
    fn get_stable_account_kv(&self, _: Address) -> Arc<dyn KvRead + Send + Sync> {
        Arc::new(MemKv::new())
    }

    fn get_frontier_momentum_store(&self) -> Option<MomentumStore<Arc<dyn KvRead + Send + Sync>>> {
        let kv: Arc<dyn KvRead + Send + Sync> =
            Arc::clone(&*self.frontier.lock()) as Arc<dyn KvRead + Send + Sync>;
        Some(MomentumStore::new(None, kv))
    }
}

struct ScriptedCache {
    identifier: HashHeight,
    active_from: HashMap<Hash, u64>,
}

impl CacheReader for ScriptedCache {
    fn identifier(&self) -> HashHeight {
        self.identifier
    }
    fn get_stake_beneficial_amount(
        &self,
        _: Address,
    ) -> Result<zenon_common::math::U256, ChainError> {
        Ok(zenon_common::math::U256::ZERO)
    }
    fn get_chain_plasma(&self, _: Address) -> Result<zenon_common::math::U256, ChainError> {
        Ok(zenon_common::math::U256::ZERO)
    }
    fn is_spork_active(
        &self,
        spork: &zenon_common::types::ImplementedSpork,
    ) -> Result<bool, ChainError> {
        if self.identifier.height <= 1 {
            return Ok(false);
        }
        Ok(self
            .active_from
            .get(&spork.spork_id)
            .is_some_and(|&from| from <= self.identifier.height))
    }
}

fn scripted_cache_at(active_from: HashMap<Hash, u64>) -> CacheStoreAt {
    Arc::new(move |identifier| {
        Some(Arc::new(ScriptedCache {
            identifier,
            active_from: active_from.clone(),
        }) as Arc<dyn CacheReader>)
    })
}

fn params_with_gate(gate: Hash) -> Arc<ProtocolParams> {
    Arc::new(ProtocolParams::default().with_spork_override(SporkKind::DynamicPlasma, gate))
}

fn save_enforced_spork(storage: &mut MemKv, id: Hash, enforcement_height: u64) {
    let spork = Spork {
        id,
        name: "s".into(),
        description: "d".into(),
        activated: true,
        enforcement_height,
    };
    spork.save(storage).unwrap();
}

fn seed_ack_chain(ap: &AccountPool, address: Address, acknowledged: &[u64]) {
    let mut state = ap.ap_mu.lock();
    let mgr = ap.get_account_manager_locked(&mut state, address).unwrap();
    let mut previous = Hash::ZERO;
    for (i, &h) in acknowledged.iter().enumerate() {
        let mut block = AccountBlock {
            address,
            block_type: BLOCK_TYPE_USER_SEND,
            height: (i + 1) as u64,
            previous_hash: previous,
            momentum_acknowledged: ack_at(h),
            ..Default::default()
        };
        block.hash = block.compute_hash();
        mgr.add(&mut pool_tx(&block)).unwrap();
        previous = block.hash;
    }
    ap.sync_uncommitted_count(&state);
}

#[test]
fn stale_acknowledgement_evicted_with_suffix() {
    let gate = hash_b(0x0a);
    let params = params_with_gate(gate);
    const H: u64 = 100;
    let mut storage = MemKv::new();
    save_enforced_spork(&mut storage, gate, H);
    let storage = Arc::new(storage);
    let cache_at = scripted_cache_at(HashMap::from([(gate, H)]));
    let ack_user = addr_u8(0, 0xa1);
    let ack_other = addr_u8(0, 0xa2);

    let new_pool = |frontier: u64, cache: Option<CacheStoreAt>| {
        let stable = Arc::new(RecencyStable {
            frontier: Mutex::new(Arc::new(RecencyParentKv {
                identifier: ack_at(frontier),
                spork_storage: Arc::clone(&storage),
                spork_store_missing: false,
            })),
        });
        let ap = new_account_pool_with_params(stable as Arc<dyn Stable>, Arc::clone(&params));
        ap.set_cache_at(cache);
        ap
    };
    let insert = |ap: &AccountPool, frontier: u64| {
        ap.insert_momentum(&DetailedMomentum::new(
            Momentum {
                hash: ack_hash(frontier),
                height: frontier,
                ..Default::default()
            },
            Vec::new(),
        ));
    };

    let before = new_pool(H - 1, Some(Arc::clone(&cache_at)));
    seed_ack_chain(&before, ack_user, &[90, H - 1]);
    insert(&before, H - 1);
    assert_eq!(
        before
            .get_uncommitted_account_blocks_by_address(ack_user)
            .len(),
        2
    );

    let at = new_pool(H, Some(Arc::clone(&cache_at)));
    seed_ack_chain(&at, ack_user, &[90, H]);
    seed_ack_chain(&at, ack_other, &[H]);
    insert(&at, H);
    assert!(!at.ap_mu.lock().managers.contains_key(&ack_user));
    assert_eq!(
        at.get_uncommitted_account_blocks_by_address(ack_user).len(),
        0
    );
    assert_eq!(
        at.get_uncommitted_account_blocks_by_address(ack_other)
            .len(),
        1
    );

    let partial = new_pool(H, Some(Arc::clone(&cache_at)));
    seed_ack_chain(&partial, ack_user, &[H, H]);
    partial
        .ap_mu
        .lock()
        .managers
        .get_mut(&ack_user)
        .unwrap()
        .blocks
        .get_mut(&2)
        .unwrap()
        .momentum_acknowledged = ack_at(90);
    insert(&partial, H);
    assert_eq!(
        partial
            .get_uncommitted_account_blocks_by_address(ack_user)
            .len(),
        1
    );

    let disabled = new_pool(H, None);
    seed_ack_chain(&disabled, ack_user, &[90, H]);
    insert(&disabled, H);
    assert_eq!(
        disabled
            .get_uncommitted_account_blocks_by_address(ack_user)
            .len(),
        2
    );
}

#[test]
fn unreadable_acknowledgement_kept() {
    let gate = hash_b(0x0a);
    let params = params_with_gate(gate);
    let mut storage = MemKv::new();
    save_enforced_spork(&mut storage, gate, 100);
    let storage = Arc::new(storage);
    let stable = Arc::new(RecencyStable {
        frontier: Mutex::new(Arc::new(RecencyParentKv {
            identifier: ack_at(150),
            spork_storage: Arc::clone(&storage),
            spork_store_missing: false,
        })),
    });
    let ap = new_account_pool_with_params(stable as Arc<dyn Stable>, params);
    ap.set_cache_at(Some(Arc::new(|_| None)));
    let ack_user = addr_u8(0, 0xa1);
    seed_ack_chain(&ap, ack_user, &[120]);
    ap.insert_momentum(&DetailedMomentum::new(
        Momentum {
            hash: ack_hash(150),
            height: 150,
            ..Default::default()
        },
        Vec::new(),
    ));
    assert_eq!(
        ap.get_uncommitted_account_blocks_by_address(ack_user).len(),
        1
    );
}

#[test]
fn stale_acknowledgement_rejected_at_admission() {
    let gate = hash_b(0x0a);
    let params = params_with_gate(gate);
    const H: u64 = 100;
    let mut storage = MemKv::new();
    save_enforced_spork(&mut storage, gate, H);
    let storage = Arc::new(storage);
    let stable = Arc::new(RecencyStable {
        frontier: Mutex::new(Arc::new(RecencyParentKv {
            identifier: ack_at(H - 1),
            spork_storage: Arc::clone(&storage),
            spork_store_missing: false,
        })),
    });
    let ap = new_account_pool_with_params(Arc::clone(&stable) as Arc<dyn Stable>, params);
    ap.set_cache_at(Some(scripted_cache_at(HashMap::from([(gate, H)]))));

    let guard = InsertGuard::standalone("test");
    let make_tx = |addr: Address, acknowledged: u64| {
        let mut block = AccountBlock {
            address: addr,
            block_type: BLOCK_TYPE_USER_SEND,
            height: 1,
            momentum_acknowledged: ack_at(acknowledged),
            ..Default::default()
        };
        block.hash = block.compute_hash();
        pool_tx(&block)
    };

    ap.add_account_block_transaction(&guard, make_tx(addr_u8(0, 1), 90))
        .unwrap();

    *stable.frontier.lock() = Arc::new(RecencyParentKv {
        identifier: ack_at(H),
        spork_storage: Arc::clone(&storage),
        spork_store_missing: false,
    });
    ap.insert_momentum(&DetailedMomentum::new(
        Momentum {
            hash: ack_hash(H),
            height: H,
            ..Default::default()
        },
        Vec::new(),
    ));

    let err = ap
        .add_account_block_transaction(&guard, make_tx(addr_u8(0, 2), 90))
        .unwrap_err();
    assert!(err.is_stale_momentum_acknowledged(), "got {err}");
    ap.add_account_block_transaction(&guard, make_tx(addr_u8(0, 3), H))
        .unwrap();
    ap.force_add_account_block_transaction(&guard, make_tx(addr_u8(0, 4), 90))
        .unwrap();

    *stable.frontier.lock() = Arc::new(RecencyParentKv {
        identifier: ack_at(H - 1),
        spork_storage: Arc::clone(&storage),
        spork_store_missing: false,
    });
    ap.delete_momentum(&DetailedMomentum::new(
        Momentum {
            hash: ack_hash(H),
            height: H,
            ..Default::default()
        },
        Vec::new(),
    ));
    ap.add_account_block_transaction(&guard, make_tx(addr_u8(0, 5), 90))
        .unwrap();
}

#[test]
fn unreadable_requirement_refuses_admission() {
    let gate = hash_b(0x0a);
    let params = params_with_gate(gate);
    const H: u64 = 100;
    let mut storage = MemKv::new();
    save_enforced_spork(&mut storage, gate, H);
    let storage = Arc::new(storage);
    let stable = Arc::new(RecencyStable {
        frontier: Mutex::new(Arc::new(RecencyParentKv {
            identifier: ack_at(H),
            spork_storage: Arc::clone(&storage),
            spork_store_missing: true,
        })),
    });
    let ap = new_account_pool_with_params(Arc::clone(&stable) as Arc<dyn Stable>, params);
    ap.set_cache_at(Some(scripted_cache_at(HashMap::from([(gate, H)]))));

    let guard = InsertGuard::standalone("test");
    let make_tx = |mut block: AccountBlock| {
        block.hash = block.compute_hash();
        pool_tx(&block)
    };

    let err = ap
        .add_account_block_transaction(
            &guard,
            make_tx(AccountBlock {
                address: addr_u8(0, 1),
                block_type: BLOCK_TYPE_USER_SEND,
                height: 1,
                momentum_acknowledged: ack_at(H),
                ..Default::default()
            }),
        )
        .unwrap_err();
    assert!(!is_acknowledgement_rejection(&err), "got {err}");

    ap.force_add_account_block_transaction(
        &guard,
        make_tx(AccountBlock {
            address: addr_u8(0, 2),
            block_type: BLOCK_TYPE_USER_SEND,
            height: 1,
            momentum_acknowledged: ack_at(H),
            ..Default::default()
        }),
    )
    .unwrap();

    ap.add_account_block_transaction(
        &guard,
        make_tx(AccountBlock {
            address: PLASMA_CONTRACT,
            block_type: BLOCK_TYPE_CONTRACT_SEND,
            height: 1,
            momentum_acknowledged: ack_at(50),
            ..Default::default()
        }),
    )
    .unwrap();

    *stable.frontier.lock() = Arc::new(RecencyParentKv {
        identifier: ack_at(H + 1),
        spork_storage: Arc::clone(&storage),
        spork_store_missing: false,
    });
    ap.insert_momentum(&DetailedMomentum::new(
        Momentum {
            hash: ack_hash(H + 1),
            height: H + 1,
            ..Default::default()
        },
        Vec::new(),
    ));
    ap.add_account_block_transaction(
        &guard,
        make_tx(AccountBlock {
            address: addr_u8(0, 3),
            block_type: BLOCK_TYPE_USER_SEND,
            height: 1,
            momentum_acknowledged: ack_at(H + 1),
            ..Default::default()
        }),
    )
    .unwrap();
}

/// A block is judged on the chain it is put on, not on the one the pool last heard of
/// (`AccountPool.addAccountBlockTransaction`).
#[test]
fn the_recency_rule_is_that_of_the_frontier_when_a_block_comes() {
    const H: u64 = 100;
    let gate = hash_b(0x0a);
    let mut storage = MemKv::new();
    save_enforced_spork(&mut storage, gate, H);
    let storage = Arc::new(storage);
    let frontier = |height, spork_store_missing| {
        Arc::new(RecencyParentKv {
            identifier: ack_at(height),
            spork_storage: Arc::clone(&storage),
            spork_store_missing,
        })
    };
    let stable = Arc::new(RecencyStable {
        frontier: Mutex::new(frontier(H - 1, false)),
    });
    let ap = new_account_pool_with_params(
        Arc::clone(&stable) as Arc<dyn Stable>,
        params_with_gate(gate),
    );
    ap.set_cache_at(Some(scripted_cache_at(HashMap::from([(gate, H)]))));
    let guard = InsertGuard::standalone("test");
    let add = |tag: u8| {
        let mut block = AccountBlock {
            address: addr_u8(0, tag),
            block_type: BLOCK_TYPE_USER_SEND,
            height: 1,
            momentum_acknowledged: ack_at(90),
            ..Default::default()
        };
        block.hash = block.compute_hash();
        ap.add_account_block_transaction(&guard, pool_tx(&block))
    };

    add(1).unwrap();
    *stable.frontier.lock() = frontier(H, false);
    assert!(add(2).unwrap_err().is_stale_momentum_acknowledged());
    *stable.frontier.lock() = frontier(H, true);
    assert!(!is_acknowledgement_rejection(&add(3).unwrap_err()));
    *stable.frontier.lock() = frontier(H - 1, false);
    add(4).unwrap();
}

/// A chain that is stopped after `views` more views of it were taken.
struct StoppingStable {
    chain: RecencyStable,
    views: Mutex<usize>,
}

impl StoppingStable {
    fn take_view(&self) -> bool {
        let mut left = self.views.lock();
        let taken = *left > 0;
        *left = left.saturating_sub(1);
        taken
    }
}

impl Stable for StoppingStable {
    fn get_stable_account_kv(&self, address: Address) -> Arc<dyn KvRead + Send + Sync> {
        struct Stopped;

        impl KvRead for Stopped {
            fn get(&self, _: &[u8]) -> Result<Option<Vec<u8>>, KvError> {
                Err(KvError::Closed)
            }

            fn iter_prefix<'a>(&'a self, _: &[u8]) -> Result<KvIter<'a>, KvError> {
                Err(KvError::Closed)
            }
        }

        if self.take_view() {
            self.chain.get_stable_account_kv(address)
        } else {
            Arc::new(Stopped)
        }
    }

    fn get_frontier_momentum_store(&self) -> Option<MomentumStore<Arc<dyn KvRead + Send + Sync>>> {
        let store = || self.chain.get_frontier_momentum_store();
        self.take_view().then(store).flatten()
    }
}

/// The state after momentum `height`, with Dynamic Plasma enforced from momentum 100.
fn dynamic_plasma_from_100(height: u64) -> Arc<RecencyParentKv> {
    let mut storage = MemKv::new();
    save_enforced_spork(&mut storage, hash_b(0x0a), 100);
    Arc::new(RecencyParentKv {
        identifier: ack_at(height),
        spork_storage: Arc::new(storage),
        spork_store_missing: false,
    })
}

/// A pool on a chain of 100 momentums, the last of which enforces Dynamic Plasma.
fn pool_on_a_stopping_chain() -> (Arc<StoppingStable>, Arc<AccountPool>) {
    let gate = hash_b(0x0a);
    let stable = Arc::new(StoppingStable {
        chain: RecencyStable {
            frontier: Mutex::new(dynamic_plasma_from_100(100)),
        },
        views: Mutex::new(usize::MAX),
    });
    let ap = new_account_pool_with_params(
        Arc::clone(&stable) as Arc<dyn Stable>,
        params_with_gate(gate),
    );
    ap.set_cache_at(Some(scripted_cache_at(HashMap::from([(gate, 100)]))));
    (stable, ap)
}

fn first_send_acknowledging(address: Address, acknowledged: u64) -> AccountBlockTransaction {
    let mut block = AccountBlock {
        address,
        block_type: BLOCK_TYPE_USER_SEND,
        height: 1,
        momentum_acknowledged: ack_at(acknowledged),
        ..Default::default()
    };
    block.hash = block.compute_hash();
    pool_tx(&block)
}

/// What is confirmed and what a block has to acknowledge come from one view of the chain. So a
/// block that comes while the chain is stopped is checked in full or not taken
/// (`AccountPool.addAccountBlockTransaction`).
#[test]
fn a_block_is_checked_on_one_view_of_the_chain() {
    let guard = InsertGuard::standalone("test");
    let user = addr_u8(0, 1);
    for views in 0..=2 {
        let (stable, ap) = pool_on_a_stopping_chain();
        let add = |acknowledged| {
            *stable.views.lock() = views;
            ap.add_account_block_transaction(&guard, first_send_acknowledging(user, acknowledged))
        };
        let refused = add(90).expect_err("acknowledges a momentum from before the spork");
        assert_eq!(refused.is_stale_momentum_acknowledged(), views > 0);
        assert_eq!(ap.batch_count(user), 0);

        let added = add(100);
        assert_eq!(added.is_ok(), views > 0, "{added:?}");
        if views > 0 {
            assert_eq!(ap.ap_mu.lock().managers[&user].head_since, 100);
        }
    }
}

/// The identifier of the frontier is read before the sporks (`NewAcknowledgementRequirement`), so
/// a frontier that can't be read is an error whether or not Dynamic Plasma is active.
#[test]
fn an_unreadable_frontier_refuses_a_block_without_dynamic_plasma_too() {
    struct BrokenFrontier;

    impl Stable for BrokenFrontier {
        fn get_stable_account_kv(&self, _: Address) -> Arc<dyn KvRead + Send + Sync> {
            Arc::new(MemKv::new())
        }

        fn get_frontier_momentum_store(
            &self,
        ) -> Option<MomentumStore<Arc<dyn KvRead + Send + Sync>>> {
            let mut kv = MemKv::new();
            kv.put(FRONTIER_IDENTIFIER_KEY, b"broken").unwrap();
            Some(MomentumStore::new(None, Arc::new(kv)))
        }
    }

    let ap = new_account_pool(Arc::new(BrokenFrontier));
    ap.set_cache_at(Some(scripted_cache_at(HashMap::new())));
    ap.set_spork_index(Some(Arc::new(SporkIndex::new(Arc::default()))));
    let block = first_send_acknowledging(addr_u8(0, 1), 100);
    let refused = ap
        .add_account_block_transaction(&InsertGuard::standalone("test"), block)
        .expect_err("the frontier can't be read");
    assert!(!is_acknowledgement_rejection(&refused), "{refused}");
    assert_eq!(ap.uncommitted_count(), 0);
}

/// The end of a reorg looks at every pending account on the frontier it has read
/// (`AccountPool.planPruneAfterRollbackLocked`).
#[test]
fn the_cleanup_after_a_reorg_reads_every_account_from_one_view() {
    let guard = InsertGuard::standalone("test");
    let taken = [1, 3].map(|accounts: usize| {
        let (stable, ap) = pool_on_a_stopping_chain();
        for tag in 0..accounts {
            let block = first_send_acknowledging(addr_u8(0, tag as u8 + 1), 100);
            ap.add_account_block_transaction(&guard, block).unwrap();
        }
        ap.begin_reorg_window();
        *stable.chain.frontier.lock() = dynamic_plasma_from_100(101);
        *stable.views.lock() = 1000;
        ap.end_reorg_window();
        assert_eq!(ap.uncommitted_count(), accounts);
        let left = *stable.views.lock();
        1000 - left
    });
    assert_eq!(taken[0], taken[1]);
}

/// A reorg that ends while that rule can't be read takes nothing out of the pool; the next momentum
/// does (`AccountPool.pruneAfterRollbackAtLiveFrontierDeferred`).
#[test]
fn an_unreadable_recency_rule_postpones_the_cleanup_after_a_reorg() {
    const H: u64 = 100;
    let gate = hash_b(0x0a);
    let mut storage = MemKv::new();
    save_enforced_spork(&mut storage, gate, H);
    let storage = Arc::new(storage);
    let frontier = |height, spork_store_missing| {
        Arc::new(RecencyParentKv {
            identifier: ack_at(height),
            spork_storage: Arc::clone(&storage),
            spork_store_missing,
        })
    };
    let stable = Arc::new(RecencyStable {
        frontier: Mutex::new(frontier(H, false)),
    });
    let ap = new_account_pool_with_params(
        Arc::clone(&stable) as Arc<dyn Stable>,
        params_with_gate(gate),
    );
    ap.set_cache_at(Some(scripted_cache_at(HashMap::from([(gate, H)]))));
    let user = addr_u8(0, 1);
    let pending = || ap.get_uncommitted_account_blocks_by_address(user).len();

    // It acknowledges a momentum of another branch.
    let mut block = AccountBlock {
        address: user,
        block_type: BLOCK_TYPE_USER_SEND,
        height: 1,
        momentum_acknowledged: HashHeight::new(hash_b(1), 90),
        ..Default::default()
    };
    block.hash = block.compute_hash();
    ap.force_add_account_block_transaction(&InsertGuard::standalone("test"), pool_tx(&block))
        .unwrap();
    ap.begin_reorg_window();
    *stable.frontier.lock() = frontier(H - 2, true);
    ap.end_reorg_window();
    assert_eq!(pending(), 1);

    *stable.frontier.lock() = frontier(H - 1, false);
    ap.insert_momentum(&DetailedMomentum::new(
        Momentum {
            hash: ack_hash(H - 1),
            height: H - 1,
            ..Default::default()
        },
        Vec::new(),
    ));
    assert_eq!(pending(), 0);
}

// ============================================================================
// Upstream PRs #351, #355, #357 & v2 RS-02: read paths must not allocate managers
// ============================================================================

struct CountingStable {
    inner: Arc<dyn Stable>,
    account_db_opens: AtomicUsize,
}

impl CountingStable {
    fn new(inner: Arc<dyn Stable>) -> Arc<Self> {
        Arc::new(Self {
            inner,
            account_db_opens: AtomicUsize::new(0),
        })
    }

    fn opens(&self) -> usize {
        self.account_db_opens.load(Ordering::SeqCst)
    }

    fn reset_opens(&self) {
        self.account_db_opens.store(0, Ordering::SeqCst);
    }
}

impl Stable for CountingStable {
    fn get_stable_account_kv(&self, address: Address) -> Arc<dyn KvRead + Send + Sync> {
        self.account_db_opens.fetch_add(1, Ordering::SeqCst);
        self.inner.get_stable_account_kv(address)
    }

    fn get_frontier_momentum_store(&self) -> Option<MomentumStore<Arc<dyn KvRead + Send + Sync>>> {
        self.inner.get_frontier_momentum_store()
    }
}

#[test]
fn account_pool_read_paths_do_not_allocate_manager_on_miss() {
    let blocks = listing_chain(2);
    let known = blocks[0].address;
    let unseen = addr_u8(0, 200);
    let states = committed_states(&blocks);

    let base_stable = ListingStable::new(Arc::clone(&states[1]), Vec::new());
    let counting = CountingStable::new(base_stable as Arc<dyn Stable>);
    let ap = new_account_pool(Arc::clone(&counting) as Arc<dyn Stable>);

    // 1. PR #351: get_patch on an unseen address returns None, opens 0 DBs, allocates 0 managers.
    counting.reset_opens();
    assert!(ap.get_patch(unseen, blocks[1].identifier()).is_none());
    assert_eq!(counting.opens(), 0);
    assert!(ap.ap_mu.lock().managers.is_empty());

    // 2. PR #355: get_account_store on an unseen address for an unknown identifier returns None,
    //    opens the stable account KV exactly ONCE, and allocates 0 managers.
    counting.reset_opens();
    assert!(ap
        .get_account_store(unseen, blocks[1].identifier())
        .is_none());
    assert_eq!(counting.opens(), 1);
    assert!(ap.ap_mu.lock().managers.is_empty());

    // Control: stable-frontier hit still succeeds in 1 open and returns RS-02 StableAccountView.
    counting.reset_opens();
    let stable_hit = ap
        .get_account_store(known, blocks[0].identifier())
        .expect("stable frontier hit");
    assert!(stable_hit.kv().is_stable());
    assert_eq!(stable_hit.identifier().unwrap(), blocks[0].identifier());
    assert_eq!(counting.opens(), 1);
    assert!(ap.ap_mu.lock().managers.is_empty());

    // 3. PR #357 / RS-02: get_frontier_account_store on an unseen address returns StableAccountView
    //    in 1 open and allocates 0 managers.
    counting.reset_opens();
    let frontier = ap.get_frontier_account_store(unseen);
    assert!(frontier.kv().is_stable());
    assert_eq!(frontier.identifier().unwrap(), blocks[0].identifier());
    assert_eq!(counting.opens(), 1);
    assert!(ap.ap_mu.lock().managers.is_empty());

    // 4. PR #357: get_uncommitted_account_blocks_by_address on an unseen address returns empty
    //    with 0 DB opens and allocates 0 managers.
    counting.reset_opens();
    assert!(ap
        .get_uncommitted_account_blocks_by_address(unseen)
        .is_empty());
    assert_eq!(counting.opens(), 0);
    assert!(ap.ap_mu.lock().managers.is_empty());

    // 5. Control: once a write creates a pooled manager for `known`, all 4 read paths return the
    //    pooled state, and asking for an unknown identifier on `known` does not grow the pool.
    let guard = InsertGuard::standalone("test");
    ap.add_account_block_transaction(&guard, pool_tx(&blocks[1]))
        .unwrap();
    assert_eq!(ap.ap_mu.lock().managers.len(), 1);
    assert_eq!(ap.uncommitted_count(), 1);
    assert!(ap.get_patch(known, blocks[1].identifier()).is_some());
    assert!(ap
        .get_account_store(known, blocks[1].identifier())
        .is_some_and(|s| s.kv().is_pooled()));
    assert!(ap
        .get_account_store(
            known,
            HashHeight {
                hash: Hash::new(b"unknown"),
                height: 99,
            }
        )
        .is_none());
    let known_frontier = ap.get_frontier_account_store(known);
    assert!(known_frontier.kv().is_pooled());
    assert_eq!(known_frontier.identifier().unwrap(), blocks[1].identifier());
    expect_listing(
        &ap.get_uncommitted_account_blocks_by_address(known),
        &[&blocks[1]],
    );
    assert_eq!(ap.ap_mu.lock().managers.len(), 1);
}

// ============================================================================
// v2 Tests: IBD fast-path, batch atomicity, StableAccountView
// ============================================================================

#[test]
fn ibd_fast_path_uncommitted_count_zero_skips_rebuild_and_tracks_dp() {
    let params = Arc::new(ProtocolParams::default());
    let stable = Arc::new(ScriptedStable {
        frontier: Mutex::new(priced_momentum(10, 1000, 1000)),
        params: Arc::clone(&params),
    });
    let counting = CountingStable::new(Arc::clone(&stable) as Arc<dyn Stable>);
    let ap = new_account_pool_with_params(Arc::clone(&counting) as Arc<dyn Stable>, params);

    assert_eq!(ap.uncommitted_count(), 0);
    assert_eq!(ap.pooled_address_count(), 0);

    // Committing momentums with uncommitted_count == 0 opens 0 stable account KVs while
    // refreshing Dynamic Plasma identically to the slow path.
    let m11 = priced_momentum(11, 1050, 1100);
    *stable.frontier.lock() = m11.clone();
    ap.insert_momentum(&DetailedMomentum::new(m11.clone(), Vec::new()));
    assert_eq!(counting.opens(), 0);
    assert_eq!(ap.uncommitted_count(), 0);
    assert!(pricing_matches_frontier(&ap, &m11));

    // Empty-pool snapshot/restore keeps uncommitted_count == 0 with 0 manager clones.
    let guard = InsertGuard::standalone("ibd");
    let snap = ap.snapshot_uncommitted(&guard, &[addr_u8(0, 1)]);
    ap.restore_uncommitted(&guard, Some(snap)).unwrap();
    assert_eq!(ap.uncommitted_count(), 0);
    assert_eq!(ap.pooled_address_count(), 0);
}

#[test]
fn atomic_batch_id_groups_contract_receive_and_descendants_on_pop_and_rebase() {
    let (base, receive) = embedded_receive_chain();
    let ap = new_account_pool(MemStable::new());
    let guard = InsertGuard::standalone("batch");

    ap.add_account_block_transaction(&guard, pool_tx(&base))
        .unwrap();
    ap.add_account_block_transaction(&guard, pool_tx(&receive))
        .unwrap();

    assert_eq!(ap.batch_count(base.address), 2);
    assert_eq!(ap.uncommitted_count(), 4);
    {
        let state = ap.ap_mu.lock();
        let mgr = &state.managers[&base.address];
        assert_eq!(mgr.layers[0].identifier, base.identifier());
        assert_eq!(mgr.layers[1].identifier, receive.identifier());
        assert_eq!(mgr.layers[1].descendant_ids.len(), 2);
        assert_eq!(mgr.layers[1].heights, vec![2, 3, 4]);
    }

    // Popping the top batch removes ContractReceive + both descendants atomically!
    ap.pop_address(&guard, base.address).unwrap();
    assert_eq!(ap.batch_count(base.address), 1);
    assert_eq!(ap.uncommitted_count(), 1);
    assert_eq!(
        ap.get_frontier_account_store(base.address)
            .identifier()
            .unwrap(),
        base.identifier()
    );

    // Popping the final batch removes the manager and reverts frontier to StableAccountView.
    ap.pop_address(&guard, base.address).unwrap();
    assert_eq!(ap.batch_count(base.address), 0);
    assert_eq!(ap.uncommitted_count(), 0);
    assert_eq!(ap.pooled_address_count(), 0);
    assert!(ap.get_frontier_account_store(base.address).kv().is_stable());
}

/// The sends of a contract receive are applied with it, so there is no state between them. Only
/// the block of a batch is looked for (`AccountPool.GetAccountStore`).
#[test]
fn there_is_no_state_inside_a_batch() {
    let (base, receive) = embedded_receive_chain();
    let ap = new_account_pool(MemStable::new());
    let guard = InsertGuard::standalone("batch");
    for block in [&base, &receive] {
        ap.add_account_block_transaction(&guard, pool_tx(block))
            .unwrap();
    }
    let at = |id| ap.get_account_store(base.address, id);
    for block in [&base, &receive] {
        let store = at(block.identifier()).unwrap();
        assert_eq!(store.identifier().unwrap(), block.identifier());
    }
    for sent in receive.descendant_blocks.iter() {
        assert!(at(sent.identifier()).is_none(), "after {}", sent.height);
    }
}

#[test]
fn pooled_overlay_bidirectional_prefix_iterator_merges_puts_and_tombstones() {
    let mut base = MemKv::new();
    base.put(b"p/a", b"base-a").unwrap();
    base.put(b"p/b", b"base-b").unwrap();
    base.put(b"p/c", b"base-c").unwrap();
    base.put(b"p/d", b"base-d").unwrap();
    base.put(b"q/x", b"outside").unwrap();

    let mut ov = OverlayMap::new();
    ov.insert(b"p/b".to_vec(), None); // tombstone suppresses base-b
    ov.insert(b"p/c".to_vec(), Some(b"ov-c".to_vec())); // shadows base-c
    ov.insert(b"p/e".to_vec(), Some(b"ov-e".to_vec())); // new key above base

    let view = AccountKvView::Pooled(PooledAccountView::new(Arc::new(base), Arc::new(ov)));
    assert!(view.is_pooled());
    assert!(!view.has(b"p/b").unwrap());
    assert_eq!(view.get(b"p/c").unwrap(), Some(b"ov-c".to_vec()));

    let fwd: Vec<_> = view
        .iter_prefix(b"p/")
        .unwrap()
        .collect::<Result<Vec<_>, _>>()
        .unwrap();
    assert_eq!(
        fwd,
        vec![
            (b"p/a".to_vec(), b"base-a".to_vec()),
            (b"p/c".to_vec(), b"ov-c".to_vec()),
            (b"p/d".to_vec(), b"base-d".to_vec()),
            (b"p/e".to_vec(), b"ov-e".to_vec()),
        ]
    );
    let mut rev: Vec<_> = view
        .iter_prefix(b"p/")
        .unwrap()
        .rev()
        .collect::<Result<Vec<_>, _>>()
        .unwrap();
    rev.reverse();
    assert_eq!(rev, fwd);
}

/// A query for a few blocks reads as many of the confirmed state, however many there are.
#[test]
fn a_range_read_of_a_pooled_account_takes_few_entries_of_the_confirmed_state() {
    struct Counted(MemKv, Arc<AtomicUsize>);

    impl KvRead for Counted {
        fn get(&self, key: &[u8]) -> Result<Option<Vec<u8>>, KvError> {
            self.0.get(key)
        }

        fn iter_prefix<'a>(&'a self, prefix: &[u8]) -> Result<KvIter<'a>, KvError> {
            panic!("reads all of {prefix:02x?}")
        }

        fn read_range(&self, start: &[u8], end: &[u8], limit: usize) -> Result<KvEntries, KvError> {
            let entries = self.0.read_range(start, end, limit)?;
            self.1.fetch_add(entries.len(), Ordering::Relaxed);
            Ok(entries)
        }
    }

    let mut confirmed = MemKv::new();
    for n in 0..200u8 {
        confirmed.put(&[2, n], &[n]).unwrap();
    }
    let read = Arc::new(AtomicUsize::new(0));
    let confirmed = Arc::new(Counted(confirmed, Arc::clone(&read)));
    let stable = AccountKvView::Stable(StableAccountView::new(Arc::clone(&confirmed) as _));
    let changes = [(1, None), (3, Some(vec![0])), (200, Some(vec![1]))];
    let changes = changes.map(|(n, value)| (vec![2, n], value));
    let pooled = PooledAccountView::new(confirmed, Arc::new(OverlayMap::from(changes)));
    let pooled = AccountKvView::Pooled(pooled);

    let entry = |n: u8, value: u8| (vec![2, n], vec![value]);
    let first = |view: &AccountKvView, from: u8, limit: usize| {
        let found = view.read_range(&[2, from], &[3], limit).unwrap();
        (found, read.swap(0, Ordering::Relaxed))
    };
    assert_eq!(first(&stable, 1, 2), (vec![entry(1, 1), entry(2, 2)], 2));
    let expected = vec![entry(0, 0), entry(2, 2), entry(3, 0)];
    let (found, few) = first(&pooled, 0, 3);
    assert_eq!(found, expected);
    assert!(few <= 6, "{few} confirmed entries were read for 3");
    let expected = vec![entry(199, 199), entry(200, 1)];
    assert_eq!(first(&pooled, 199, 9), (expected, 1));

    let unreadable = AccountKvView::Unreadable(KvError::Closed);
    assert_eq!(unreadable.read_range(&[], &[], 1), Err(KvError::Closed));
}

#[test]
fn refuses_insert_forking_inside_atomic_batch_without_mutating_pool() {
    let (base, receive) = embedded_receive_chain();
    let ap = new_account_pool(MemStable::new());
    let guard = InsertGuard::standalone("atomic-boundary");

    // Layer 1: base (h=1); Layer 2: receive batch h=2..=4 (desc 2,3 + head 4); Layer 3: h=5.
    ap.add_account_block_transaction(&guard, pool_tx(&base))
        .unwrap();
    ap.add_account_block_transaction(&guard, pool_tx(&receive))
        .unwrap();
    let tip = plasma_block(&receive, 5, 1);
    ap.add_account_block_transaction(&guard, pool_tx(&tip))
        .unwrap();
    assert_eq!(ap.batch_count(base.address), 3);
    assert_eq!(ap.uncommitted_count(), 5);

    // Incoming block forking off descendant h=2 (strictly inside Layer 2) MUST be refused
    // BEFORE mutating the pool, even with higher plasma or force_add = true!
    let desc_h2 = &receive.descendant_blocks[0];
    let mut mid_fork = plasma_block(desc_h2, 3, 1_000_000);
    mid_fork.data = b"mid-batch-fork".to_vec();
    mid_fork.hash = mid_fork.compute_hash();

    let err = ap
        .add_account_block_transaction(&guard, pool_tx(&mid_fork))
        .unwrap_err();
    assert!(matches!(err, ChainError::AccountBlockGap), "got: {err}");
    let err_forced = ap
        .force_add_account_block_transaction(&guard, pool_tx(&mid_fork))
        .unwrap_err();
    assert!(
        matches!(err_forced, ChainError::AccountBlockGap),
        "got: {err_forced}"
    );

    // Pool MUST remain completely untouched (all 3 batches, 5 blocks, frontier = tip@5).
    assert_eq!(ap.batch_count(base.address), 3);
    assert_eq!(ap.uncommitted_count(), 5);
    assert_eq!(
        ap.get_frontier_account_store(base.address)
            .identifier()
            .unwrap(),
        tip.identifier()
    );
}

/// The pillar takes its blocks from here. A momentum may bring a receive whose sends are linked to
/// something else while the rules for contract receives don't hold, but the pool never does
/// (`chain.blockLinkInfo`).
#[test]
fn a_receive_whose_sends_are_not_linked_is_refused_at_every_height() {
    type Change = fn(&mut AccountBlock);
    let changes: [(Change, ChainError); 5] = [
        (|b| b.previous_hash.0[0] ^= 1, ChainError::AccountBlockGap),
        (|b| b.height += 10, ChainError::AccountBlockGap),
        (|b| b.height = 1, ChainError::AccountBlockGap),
        (|b| b.hash.0[0] ^= 1, ChainError::AccountBlockGap),
        (
            |b| b.address = SPORK_CONTRACT,
            ChainError::AccountAddressMismatch,
        ),
    ];
    let (base, receive) = embedded_receive_chain();
    let ap = new_account_pool(MemStable::new());
    let guard = InsertGuard::standalone("sends of a receive");
    ap.add_account_block_transaction(&guard, pool_tx(&base))
        .unwrap();
    for (n, (change, expected)) in changes.into_iter().enumerate() {
        let mut other = receive.clone();
        change(&mut other.descendant_blocks[1]);
        for refused in [
            ap.add_account_block_transaction(&guard, pool_tx(&other)),
            ap.force_add_account_block_transaction(&guard, pool_tx(&other)),
        ] {
            let refused = refused.expect_err("another send");
            assert_eq!(refused.to_string(), expected.to_string(), "change {n}");
        }
    }
    assert_eq!(ap.batch_count(base.address), 1);
    ap.add_account_block_transaction(&guard, pool_tx(&receive))
        .unwrap();
}

#[test]
fn duplicate_pending_descendant_is_noop_in_forced_and_non_forced_add() {
    let (base, receive) = embedded_receive_chain();
    let ap = new_account_pool(MemStable::new());
    let guard = InsertGuard::standalone("dup-descendant");

    // Layer 1: base(1); Layer 2: batch [d2(2), d3(3), H4(4)]; Layer 3: tip(5).
    ap.add_account_block_transaction(&guard, pool_tx(&base))
        .unwrap();
    ap.add_account_block_transaction(&guard, pool_tx(&receive))
        .unwrap();
    let tip = plasma_block(&receive, 5, 1);
    ap.add_account_block_transaction(&guard, pool_tx(&tip))
        .unwrap();
    assert_eq!(ap.batch_count(base.address), 3);
    assert_eq!(ap.uncommitted_count(), 5);

    // Re-adding an identical copy of a pending descendant (d2 or d3) MUST leave all 5 blocks and
    // 3 batches intact: reported as a duplicate when not forced, accepted silently when forced.
    for desc in receive.descendant_blocks.iter() {
        assert!(matches!(
            ap.add_account_block_transaction(&guard, pool_tx(desc)),
            Err(ChainError::BlockAlreadyInPool)
        ));
        assert_eq!(ap.uncommitted_count(), 5);
        assert_eq!(ap.batch_count(base.address), 3);

        ap.force_add_account_block_transaction(&guard, pool_tx(desc))
            .unwrap();
        assert_eq!(ap.uncommitted_count(), 5);
        assert_eq!(ap.batch_count(base.address), 3);
    }

    let frontier = ap.get_frontier_account_store(base.address);
    assert_eq!(frontier.identifier().unwrap(), tip.identifier());
    for h in 1..=5 {
        assert!(
            frontier.by_height(h).unwrap().is_some(),
            "missing height {h}"
        );
    }
}

#[test]
fn forced_readd_batch_with_modified_descendant_replaces_batch_and_keeps_tip() {
    let (base, receive) = embedded_receive_chain();
    let ap = new_account_pool(MemStable::new());
    let guard = InsertGuard::standalone("modified-descendant-batch");

    // Layer 1: base(1); Layer 2: atomic receive batch [d2(2), d3(3), H4(4)]; Layer 3: tip(5).
    ap.add_account_block_transaction(&guard, pool_tx(&base))
        .unwrap();
    ap.add_account_block_transaction(&guard, pool_tx(&receive))
        .unwrap();
    let tip = plasma_block(&receive, 5, 1);
    ap.add_account_block_transaction(&guard, pool_tx(&tip))
        .unwrap();
    assert_eq!(ap.batch_count(base.address), 3);
    assert_eq!(ap.uncommitted_count(), 5);

    // Construct [d2'(2), d3(3), H4(4)] where H4 and d3 are byte-identical to the pooled batch,
    // while d2' keeps the exact same identifier/hash but differs in non-hashed stored fields.
    let mut modified_receive = receive.copy();
    modified_receive.descendant_blocks[0].signature = vec![0x99; 64];
    modified_receive.descendant_blocks[0].total_plasma = 777;
    assert_eq!(modified_receive.identifier(), receive.identifier());
    assert_eq!(
        modified_receive.descendant_blocks[0].identifier(),
        receive.descendant_blocks[0].identifier()
    );
    assert!(!modified_receive.equal_bytes(&receive));

    // Forced re-add MUST replace the batch (NOT no-op on head-only fields) and preserve tip(5).
    ap.force_add_account_block_transaction(&guard, pool_tx(&modified_receive))
        .unwrap();

    assert_eq!(ap.uncommitted_count(), 5);
    assert_eq!(ap.batch_count(base.address), 3);

    let frontier = ap.get_frontier_account_store(base.address);
    assert_eq!(frontier.identifier().unwrap(), tip.identifier());
    let stored_d2 = frontier.by_height(2).unwrap().unwrap();
    assert_eq!(stored_d2.signature, vec![0x99; 64]);
    assert_eq!(stored_d2.total_plasma, 777);
    assert!(frontier
        .by_height(4)
        .unwrap()
        .unwrap()
        .equal_bytes(&modified_receive));
    assert!(frontier.by_height(5).unwrap().unwrap().equal_bytes(&tip));
}

/// The blocks of `address`, each with `data` bytes of data and one write.
fn data_chain(address: Address, length: u64, data: usize) -> Vec<AccountBlockTransaction> {
    let mut previous = Hash::ZERO;
    let blocks = (1..=length).map(|height| {
        let mut block = AccountBlock {
            block_type: BLOCK_TYPE_USER_SEND,
            address,
            height,
            previous_hash: previous,
            data: vec![7; data],
            ..Default::default()
        };
        block.hash = block.compute_hash();
        previous = block.hash;
        let mut changes = Patch::new();
        changes.put(b"balance", &height.to_be_bytes());
        AccountBlockTransaction::new(block, changes)
    });
    blocks.collect()
}

/// An account may have 500 blocks pending. They take memory by what is in them, not by the square
/// of their number.
#[test]
fn pending_blocks_are_kept_once() {
    let address = addr_u8(1, 1);
    let ap = new_account_pool(MemStable::new());
    let guard = InsertGuard::standalone("test");
    let mut sent = 0;
    for transaction in data_chain(address, 200, 1024) {
        sent += transaction.block.serialize().unwrap().len();
        ap.add_account_block_transaction(&guard, transaction)
            .unwrap();
    }
    let state = ap.ap_mu.lock();
    let layers = state.managers[&address].layers.iter();
    let kept: usize = layers.map(|layer| layer.patch.dump().len()).sum();
    assert!(kept > 200 * 1024, "the blocks are there: {kept}");
    assert!(kept < 2 * sent, "kept {kept} bytes of {sent}");
}

/// While a block is put into the pool no momentum gets in and no pillar produces, and a stranger
/// can send many small ones that each take the place of the last of 500. So none of them may copy
/// the state of the account, or put it together, which takes a reader as long as it takes here.
#[test]
fn an_insert_does_not_go_through_the_pending_blocks() {
    const RUNS: usize = 20;
    let address = addr_u8(1, 1);
    let ap = new_account_pool(MemStable::new());
    let guard = InsertGuard::standalone("test");
    let mut chain = data_chain(address, 500, 1024);
    let last = chain.split_off(500 - RUNS);
    for transaction in chain {
        ap.add_account_block_transaction(&guard, transaction)
            .unwrap();
    }
    let previous = last[RUNS - 1].block.previous();
    let rivals: Vec<_> = (1..=RUNS)
        .map(|run| {
            let rival = AccountBlock {
                block_type: BLOCK_TYPE_USER_SEND,
                address,
                height: 500,
                previous_hash: previous.hash,
                // Each wins against the one before.
                hash: hash_b((RUNS - run) as u8),
                ..Default::default()
            };
            pool_tx(&rival)
        })
        .collect();

    let fastest = |blocks: Vec<AccountBlockTransaction>| {
        let took = blocks.into_iter().map(|transaction| {
            let start = Instant::now();
            ap.add_account_block_transaction(&guard, transaction)
                .unwrap();
            start.elapsed()
        });
        took.min().unwrap()
    };
    let (appended, replaced) = (fastest(last), fastest(rivals));
    let read = (0..RUNS).map(|_| {
        let start = Instant::now();
        let store = ap.get_frontier_account_store(address);
        let took = start.elapsed();
        assert_eq!(store.identifier().unwrap().height, 500);
        took
    });
    let read = read.min().unwrap();
    for took in [appended, replaced] {
        assert!(
            4 * took < read,
            "{took:?} for a block, {read:?} for the state"
        );
    }
}

/// The state after any pending block can be read, also after later ones were taken out again, and
/// whoever reads one keeps it.
#[test]
fn the_state_after_each_pending_block_can_be_read() {
    let address = addr_u8(1, 1);
    let ap = new_account_pool(MemStable::new());
    let guard = InsertGuard::standalone("test");
    let chain = data_chain(address, 6, 1);
    let ids: Vec<HashHeight> = chain.iter().map(|tx| tx.block.identifier()).collect();
    for transaction in chain {
        ap.add_account_block_transaction(&guard, transaction)
            .unwrap();
    }
    let at = |id: HashHeight| ap.get_account_store(address, id);
    let balance = |store: &PoolAccountStore| {
        let value = store.kv().get(b"balance").unwrap().unwrap();
        u64::from_be_bytes(value.try_into().unwrap())
    };
    let check = |pending: &[HashHeight]| {
        for &id in pending {
            let store = at(id).unwrap();
            assert_eq!(store.identifier().unwrap(), id);
            assert_eq!(balance(&store), id.height);
            let next = store.by_height(id.height + 1).unwrap();
            assert!(next.is_none(), "after {id:?}");
        }
    };
    check(&ids);
    let (fourth, last) = (at(ids[3]).unwrap(), at(ids[5]).unwrap());
    for left in [5, 4] {
        ap.pop_address(&guard, address).unwrap();
        check(&ids[..left]);
        assert!(at(ids[left]).is_none());
        let frontier = ap.get_frontier_account_store(address);
        assert_eq!(balance(&frontier), left as u64);
    }
    assert_eq!((balance(&fourth), balance(&last)), (4, 6));
}

/// Neither what was confirmed nor what was taken out stays in the state.
#[test]
fn the_state_holds_only_the_batches_that_are_left() {
    let mut manager = AccountManager::new(HashHeight::ZERO);
    for mut transaction in data_chain(addr_u8(1, 1), 5, 1) {
        manager.add(&mut transaction).unwrap();
    }
    let ids: Vec<HashHeight> = manager.layers.iter().map(|l| l.identifier).collect();
    let confirmed = SharedMemKv::new();
    confirmed.apply_patch(&manager.layers[0].patch).unwrap();
    manager.retain_batches(1..3, ids[0]);

    let view = view_with(confirmed, &listed_batches(&manager.layers)).unwrap();
    let store = AccountStore::new(addr_u8(1, 1), view);
    assert_eq!(store.identifier().unwrap(), ids[2]);
    let balance = store.kv().get(b"balance").unwrap().unwrap();
    assert_eq!(balance, 3u64.to_be_bytes());
    let AccountKvView::Pooled(pooled) = store.kv() else {
        panic!("two batches are pending");
    };
    let entries = pooled.overlay.keys();
    let entries = entries.filter_map(|key| parse_entry_by_height_key(key));
    assert_eq!(entries.collect::<Vec<_>>(), [2, 3]);
}
