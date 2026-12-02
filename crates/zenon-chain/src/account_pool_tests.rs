use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{mpsc, Arc};
use std::time::{Duration, SystemTime};

use num_bigint::BigInt;
use parking_lot::Mutex;
use zenon_abi::definition::{PillarInfo, PlasmaVariables, Spork, TokenInfo};
use zenon_common::bytes::uint64_to_bytes;
use zenon_common::db::{
    apply_patch, debug_db, get_frontier_identifier, new_mem_db, set_frontier, Db, DbError, Manager,
    Patch, StorageIterator, Transaction,
};
use zenon_common::params::{ProtocolParams, DEFAULT_MAX_UNCOMMITTED_BLOCKS_PER_ACCOUNT};
use zenon_common::types::{
    AccountHeader, Address, Hash, HashHeight, ImplementedSpork, PillarDelegationDetail,
    ZenonTokenStandard, PILLAR_CONTRACT, PLASMA_CONTRACT,
};
use zenon_nom::{
    AccountBlock, AccountBlockTransaction, DescendantBlocks, DetailedMomentum, Momentum,
    MomentumTransaction, BLOCK_TYPE_CONTRACT_RECEIVE, BLOCK_TYPE_CONTRACT_SEND,
    BLOCK_TYPE_USER_RECEIVE, BLOCK_TYPE_USER_SEND, DYNAMIC_PLASMA_MOMENTUM_VERSION,
};
use zenon_pow::dp::{get_difficulty_for_plasma, DynamicPlasma};

use crate::account::new_account_store;
use crate::acknowledgement_recency::CacheStoreAt;
use crate::error::{is_acknowledgement_rejection, ChainError};
use crate::interface::{AccountPool, InsertGuard, MomentumEventListener};
use crate::store::{
    Account as AccountStoreTrait, AccountMailbox, Cache, Genesis, Momentum as MomentumStoreTrait,
};

use super::*;

const TEST_APP_KEY_K1: &str = "testapp/k1";
const TEST_APP_KEY_K2: &str = "testapp/k2";
const TEST_APP_KEY_SHARED: &str = "testapp/shared";

struct FakeStable;

impl Stable for FakeStable {
    fn get_stable_account_db(&self, _: Address) -> Arc<dyn Db> {
        new_mem_db()
    }

    fn get_frontier_momentum_store(&self) -> Option<Arc<dyn MomentumStoreTrait>> {
        None
    }
}

struct MemStable {
    dbs: Mutex<HashMap<Address, Arc<dyn Db>>>,
}

impl MemStable {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            dbs: Mutex::new(HashMap::new()),
        })
    }
}

impl Stable for MemStable {
    fn get_stable_account_db(&self, address: Address) -> Arc<dyn Db> {
        let mut dbs = self.dbs.lock();
        Arc::clone(dbs.entry(address).or_insert_with(new_mem_db))
    }

    fn get_frontier_momentum_store(&self) -> Option<Arc<dyn MomentumStoreTrait>> {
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

fn test_hash_height(height: u64) -> HashHeight {
    HashHeight::new(Hash::new(&uint64_to_bytes(height)), height)
}

fn pool_tx(block: &AccountBlock) -> AccountBlockTransaction {
    AccountBlockTransaction::new(block.copy(), Patch::new())
}

fn read_value(manager: Option<&AccountManager>, key: &str) -> String {
    let Some(manager) = manager else {
        return String::new();
    };
    let Some(frontier) = manager.db.frontier() else {
        return String::new();
    };
    match frontier.get(key.as_bytes()) {
        Ok(v) => String::from_utf8_lossy(&v).into_owned(),
        Err(_) => String::new(),
    }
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

fn params_with_max_blocks(limit: usize) -> Arc<ProtocolParams> {
    Arc::new(ProtocolParams {
        max_account_blocks_in_momentum: limit,
        ..Default::default()
    })
}

fn start_capturing_warnings(ap: &AccountPoolImpl) {
    *ap.warning_sink.lock() = Some(Vec::new());
}

fn captured_warnings(ap: &AccountPoolImpl) -> Vec<String> {
    ap.warning_sink.lock().clone().unwrap_or_default()
}

fn pending_block(address: Address, height: u64, block_type: u64, data_len: usize) -> AccountBlock {
    let mut block = AccountBlock {
        address,
        block_type,
        height,
        data: vec![0u8; data_len],
        ..Default::default()
    };
    block.hash = block.compute_hash();
    block
}

fn expect_same_blocks(got: &[AccountBlock], want: &[AccountBlock]) {
    assert_eq!(
        got.len(),
        want.len(),
        "selected {} blocks, want {}",
        got.len(),
        want.len()
    );
    for (i, (g, w)) in got.iter().zip(want.iter()).enumerate() {
        assert_eq!(
            g.hash, w.hash,
            "block {i}: selected {}@{}, want {}@{}",
            g.address, g.height, w.address, w.height
        );
    }
}

fn pool_block_chain() -> (AccountBlock, AccountBlock, AccountBlock, AccountBlock) {
    let address: Address = "z1qqjfammypam0sjhzst0jfjth60vy9g8w0g5lhg".parse().unwrap();
    let mut base = AccountBlock {
        version: 1,
        chain_identifier: 1,
        block_type: BLOCK_TYPE_USER_RECEIVE,
        address,
        height: 1,
        amount: BigInt::ZERO,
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
        amount: BigInt::ZERO,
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
        amount: BigInt::ZERO,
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
        amount: BigInt::ZERO,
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
            amount: BigInt::ZERO,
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
        amount: BigInt::ZERO,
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
            amount: BigInt::ZERO,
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
        amount: BigInt::ZERO,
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
        amount: BigInt::ZERO,
        fused_plasma: total_plasma,
        base_plasma: 1,
        total_plasma,
        ..Default::default()
    };
    block.hash = block.compute_hash();
    block
}

fn pool_patch_dumps(
    ap: &AccountPoolImpl,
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

fn patch_state(dump: &[u8]) -> String {
    let patch = Patch::from_dump(dump).unwrap();
    let store = new_mem_db();
    apply_patch(&*store, &patch).unwrap();
    debug_db(&*store)
}

// ============================================================================
// Tests from account_pool_test.go
// ============================================================================

#[test]
fn check_uncommitted_blocks_count_fresh_account() {
    let address = addr_u8(1, 0);
    let ap = new_account_pool(Arc::new(FakeStable));
    let mut inner = ap.changes.lock();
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
        ap.get_account_manager_locked(&mut inner, address)
            .add(&mut tx)
            .unwrap();
        previous_hash = block.hash;
    }
    assert!(ap
        .check_uncommitted_blocks_count_locked(&mut inner, address)
        .is_err());
}

#[test]
fn replacement_and_duplicate_accepted_at_cap() {
    let address = addr_u8(0, 1);
    let ap = new_account_pool(Arc::new(FakeStable));
    let mut inner = ap.changes.lock();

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
        ap.get_account_manager_locked(&mut inner, address)
            .add(&mut tx)
            .unwrap();
        previous_hash = block.hash;
        block500 = block;
    }

    assert!(ap
        .check_uncommitted_blocks_count_locked(&mut inner, address)
        .is_err());

    // Resubmitting frontier block stays idempotent.
    ap.add_account_block_transaction_locked(&mut inner, pool_tx(&block500), false)
        .unwrap();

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
    ap.add_account_block_transaction_locked(&mut inner, pool_tx(&replacement), false)
        .unwrap();

    let frontier = ap
        .get_frontier_account_store_locked(&inner, address)
        .frontier()
        .unwrap()
        .unwrap();
    assert_eq!(frontier.identifier(), replacement.identifier());
}

#[test]
fn filter_blocks_to_commit_cap() {
    let ap = new_account_pool_with_params(Arc::new(FakeStable), params_with_max_blocks(2));
    assert_eq!(
        ap.filter_blocks_to_commit(&[
            AccountBlock {
                height: 1,
                block_type: BLOCK_TYPE_USER_SEND,
                ..Default::default()
            },
            AccountBlock {
                height: 2,
                block_type: BLOCK_TYPE_USER_SEND,
                ..Default::default()
            },
            AccountBlock {
                height: 3,
                block_type: BLOCK_TYPE_USER_SEND,
                ..Default::default()
            },
        ])
        .len(),
        2
    );

    assert_eq!(
        ap.filter_blocks_to_commit(&[
            AccountBlock {
                height: 1,
                block_type: BLOCK_TYPE_CONTRACT_SEND,
                ..Default::default()
            },
            AccountBlock {
                height: 2,
                block_type: BLOCK_TYPE_CONTRACT_SEND,
                ..Default::default()
            },
            AccountBlock {
                height: 3,
                block_type: BLOCK_TYPE_USER_RECEIVE,
                ..Default::default()
            },
        ])
        .len(),
        0
    );
}

struct FakeAccountManagerDb {
    frontier: Mutex<HashHeight>,
    after_pop: HashHeight,
}

impl Manager for FakeAccountManagerDb {
    fn frontier(&self) -> Option<Arc<dyn Db>> {
        let mem = new_mem_db();
        set_frontier(&*mem, *self.frontier.lock(), &[1]).unwrap();
        Some(mem)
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
        *self.frontier.lock() = self.after_pop;
        Ok(())
    }
    fn rebase(&self, _: Arc<dyn Db>) -> Result<(), DbError> {
        Ok(())
    }
    fn stop(&self) -> Result<(), DbError> {
        Ok(())
    }
    fn location(&self) -> &str {
        "fake"
    }
}

impl AccountDbManager for FakeAccountManagerDb {
    fn clone_account_db(&self) -> Option<Arc<dyn AccountDbManager>> {
        None
    }
}

#[test]
fn account_manager_pop_deletes_rolled_back_block_range() {
    let db = Arc::new(FakeAccountManagerDb {
        frontier: Mutex::new(test_hash_height(4)),
        after_pop: test_hash_height(1),
    });
    let mut account = AccountManager {
        db,
        blocks: HashMap::from([
            (
                1,
                AccountBlock {
                    height: 1,
                    ..Default::default()
                },
            ),
            (
                2,
                AccountBlock {
                    height: 2,
                    ..Default::default()
                },
            ),
            (
                3,
                AccountBlock {
                    height: 3,
                    ..Default::default()
                },
            ),
            (
                4,
                AccountBlock {
                    height: 4,
                    ..Default::default()
                },
            ),
        ]),
        generation: 0,
    };

    account.pop().unwrap();
    assert!(account.blocks.contains_key(&1));
    for height in [2, 3, 4] {
        assert!(!account.blocks.contains_key(&height));
    }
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
        Err(ChainError::HashTieBreak)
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
    *ap.plasma.lock() = Some(DynamicPlasma::new(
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

    *ap.plasma.lock() = None;
    assert!(matches!(
        ap.higher_priority(&cheap, &rich),
        Err(ChainError::HashTieBreak)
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

    *ap.plasma.lock() = Some(stale);
    ap.insert_momentum(&DetailedMomentum::new(Momentum::default(), Vec::new()));
    assert!(ap.plasma.lock().is_none());

    *ap.plasma.lock() = Some(stale);
    ap.delete_momentum_opt(None);
    assert!(ap.plasma.lock().is_none());
}

#[test]
fn delete_momentum_only_evicts_touched_addresses() {
    let ap = new_account_pool(Arc::new(FakeStable));
    let addr_a = addr_u8(0, 1);
    let addr_b = addr_u8(0, 2);
    let addr_c = addr_u8(0, 3);

    {
        let mut inner = ap.changes.lock();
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
            ap.get_account_manager_locked(&mut inner, addr)
                .add(&mut tx)
                .unwrap();
        }
        assert_eq!(inner.managers.len(), 3);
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

    let inner = ap.changes.lock();
    assert_eq!(inner.managers.len(), 1);
    assert!(inner.managers.contains_key(&addr_b));
}

#[test]
fn delete_momentum_empty_momentum_keeps_all() {
    let ap = new_account_pool(Arc::new(FakeStable));
    let addr_a = addr_u8(0, 1);
    {
        let mut inner = ap.changes.lock();
        let mut block = AccountBlock {
            address: addr_a,
            block_type: BLOCK_TYPE_USER_SEND,
            height: 1,
            ..Default::default()
        };
        block.hash = block.compute_hash();
        let mut tx = pool_tx(&block);
        ap.get_account_manager_locked(&mut inner, addr_a)
            .add(&mut tx)
            .unwrap();
    }
    ap.delete_momentum(&DetailedMomentum::new(Momentum::default(), Vec::new()));
    assert_eq!(ap.changes.lock().managers.len(), 1);
}

#[test]
fn delete_momentum_nil_detailed_keeps_all() {
    let ap = new_account_pool(Arc::new(FakeStable));
    let addr_a = addr_u8(0, 1);
    {
        let mut inner = ap.changes.lock();
        let _ = ap.get_account_manager_locked(&mut inner, addr_a);
    }
    ap.delete_momentum_opt(None);
    assert_eq!(ap.changes.lock().managers.len(), 1);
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
        let mut inner = ap.changes.lock();
        ap.get_account_manager_locked(&mut inner, sender)
            .add(&mut pool_tx(&send_block))
            .unwrap();
        ap.get_account_manager_locked(&mut inner, receiver)
            .add(&mut pool_tx(&receive_block))
            .unwrap();
        ap.get_account_manager_locked(&mut inner, bystander)
            .add(&mut pool_tx(&bystander_block))
            .unwrap();
        assert_eq!(inner.managers.len(), 3);
    }

    ap.delete_momentum(&DetailedMomentum::new(
        Momentum::default(),
        vec![send_block],
    ));

    let inner = ap.changes.lock();
    assert_eq!(inner.managers.len(), 1);
    assert!(inner.managers.contains_key(&bystander));
    assert!(!inner.managers.contains_key(&receiver));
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
        let mut inner = ap.changes.lock();
        ap.get_account_manager_locked(&mut inner, sender)
            .add(&mut pool_tx(&send_block))
            .unwrap();
        ap.get_account_manager_locked(&mut inner, receiver)
            .add(&mut pool_tx(&receive_block))
            .unwrap();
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

    let inner = ap.changes.lock();
    assert_eq!(inner.managers.len(), 2);
    assert!(inner.managers.contains_key(&receiver));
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
        let mut inner = ap.changes.lock();
        let mgr = ap.get_account_manager_locked(&mut inner, addr);
        apply_state(mgr, &block1, &[(TEST_APP_KEY_K1, "v1")]);
        apply_state(mgr, &block2, &[(TEST_APP_KEY_K2, "v2")]);
        apply_state(mgr, &block3, &[(TEST_APP_KEY_SHARED, "v3")]);
    }

    ap.insert_momentum(&DetailedMomentum::new(
        Momentum {
            height: 7,
            hash: hash_b(7),
            ..Default::default()
        },
        Vec::new(),
    ));

    let mut inner = ap.changes.lock();
    assert_eq!(inner.managers.len(), 1);
    let surviving = inner.managers.get_mut(&addr).unwrap();
    surviving.block_by_height(1).unwrap();
    assert!(surviving.block_by_height(2).is_err());
    assert!(surviving.block_by_height(3).is_err());

    let frontier_id = get_frontier_identifier(&*surviving.db.frontier().unwrap());
    assert_eq!(frontier_id.height, 1);
    assert_eq!(read_value(Some(surviving), TEST_APP_KEY_K2), "");
    assert_eq!(read_value(Some(surviving), TEST_APP_KEY_SHARED), "");
    assert_eq!(read_value(Some(surviving), TEST_APP_KEY_K1), "v1");

    let mut replacement = AccountBlock {
        address: addr,
        block_type: BLOCK_TYPE_USER_SEND,
        height: 2,
        previous_hash: block1.hash,
        momentum_acknowledged: HashHeight::new(hash_b(4), 6),
        ..Default::default()
    };
    replacement.hash = replacement.compute_hash();
    apply_state(surviving, &replacement, &[(TEST_APP_KEY_K2, "v2-new")]);
    assert_eq!(read_value(Some(surviving), TEST_APP_KEY_K2), "v2-new");
    assert_eq!(read_value(Some(surviving), TEST_APP_KEY_K1), "v1");
}

#[test]
fn filter_blocks_to_commit_skips_oversized_block() {
    let ap = new_account_pool_with_params(Arc::new(FakeStable), params_with_max_blocks(100));
    let a = addr_u8(0, 1);
    let b = addr_u8(0, 2);
    let c = addr_u8(0, 3);
    let oversized = pending_block(
        a,
        1,
        BLOCK_TYPE_USER_RECEIVE,
        MAX_DETAILED_MOMENTUM_WIRE_SIZE,
    );
    let b1 = pending_block(b, 1, BLOCK_TYPE_USER_SEND, 16);
    let b2 = pending_block(b, 2, BLOCK_TYPE_USER_RECEIVE, 16);
    let c1 = pending_block(c, 1, BLOCK_TYPE_USER_SEND, 16);

    let cases = [
        (
            "oversized first",
            vec![oversized.clone(), b1.clone(), b2.clone(), c1.clone()],
            vec![b1.clone(), b2.clone(), c1.clone()],
        ),
        (
            "oversized between",
            vec![b1.clone(), b2.clone(), oversized.clone(), c1.clone()],
            vec![b1.clone(), b2.clone(), c1.clone()],
        ),
        (
            "oversized last",
            vec![b1.clone(), b2.clone(), c1.clone(), oversized.clone()],
            vec![b1, b2, c1],
        ),
        ("only oversized", vec![oversized], vec![]),
    ];

    for (_name, input, want) in cases {
        expect_same_blocks(&ap.filter_blocks_to_commit(&input), &want);
    }
}

#[test]
fn filter_blocks_to_commit_skips_rest_of_oversized_account() {
    let ap = new_account_pool_with_params(Arc::new(FakeStable), params_with_max_blocks(100));
    let a = addr_u8(0, 1);
    let b = addr_u8(0, 2);
    let a1 = pending_block(a, 1, BLOCK_TYPE_USER_SEND, 16);
    let a2 = pending_block(
        a,
        2,
        BLOCK_TYPE_USER_RECEIVE,
        MAX_DETAILED_MOMENTUM_WIRE_SIZE,
    );
    let a3 = pending_block(a, 3, BLOCK_TYPE_USER_SEND, 16);
    let b1 = pending_block(b, 1, BLOCK_TYPE_USER_SEND, 16);

    expect_same_blocks(
        &ap.filter_blocks_to_commit(&[a1.clone(), a2.clone(), a3.clone(), b1.clone()]),
        &[a1.clone(), b1.clone()],
    );
    expect_same_blocks(
        &ap.filter_blocks_to_commit(&[a1.clone(), a2, b1.clone(), a3]),
        &[a1, b1],
    );
}

#[test]
fn filter_blocks_to_commit_skips_oversized_contract_batch() {
    let ap = new_account_pool_with_params(Arc::new(FakeStable), params_with_max_blocks(100));
    let embedded = PLASMA_CONTRACT;
    let user = addr_u8(0, 2);
    let send1 = pending_block(
        embedded,
        1,
        BLOCK_TYPE_CONTRACT_SEND,
        MAX_DETAILED_MOMENTUM_WIRE_SIZE,
    );
    let send2 = pending_block(embedded, 2, BLOCK_TYPE_CONTRACT_SEND, 16);
    let mut receive = pending_block(embedded, 3, BLOCK_TYPE_CONTRACT_RECEIVE, 8);
    receive.descendant_blocks = DescendantBlocks(vec![send1.clone(), send2.clone()]);
    receive.hash = receive.compute_hash();
    let u1 = pending_block(user, 1, BLOCK_TYPE_USER_SEND, 16);

    expect_same_blocks(
        &ap.filter_blocks_to_commit(&[send1, send2, receive, u1.clone()]),
        &[u1],
    );
}

#[test]
fn filter_blocks_to_commit_budget_boundary() {
    let ap = new_account_pool_with_params(Arc::new(FakeStable), params_with_max_blocks(100));
    start_capturing_warnings(&ap);

    let a = addr_u8(0, 1);
    let probe = pending_block(a, 1, BLOCK_TYPE_USER_RECEIVE, 8 * 1000 * 1000);
    let total = |block: &AccountBlock| -> usize {
        worst_case_momentum_header_size()
            + block_wire_size(block).unwrap()
            + content_entry_size(block).unwrap()
    };
    let exact_len = probe.data.len() + MAX_DETAILED_MOMENTUM_WIRE_SIZE - total(&probe);
    let exact = pending_block(a, 1, BLOCK_TYPE_USER_RECEIVE, exact_len);
    assert_eq!(total(&exact), MAX_DETAILED_MOMENTUM_WIRE_SIZE);
    expect_same_blocks(
        &ap.filter_blocks_to_commit(std::slice::from_ref(&exact)),
        std::slice::from_ref(&exact),
    );
    assert_eq!(captured_warnings(&ap).len(), 0);

    let over = pending_block(a, 1, BLOCK_TYPE_USER_RECEIVE, exact.data.len() + 1);
    assert_eq!(total(&over), MAX_DETAILED_MOMENTUM_WIRE_SIZE + 1);
    expect_same_blocks(
        &ap.filter_blocks_to_commit(std::slice::from_ref(&over)),
        &[],
    );
    assert_eq!(captured_warnings(&ap).len(), 1);

    let ap2 = new_account_pool_with_params(Arc::new(FakeStable), params_with_max_blocks(100));
    start_capturing_warnings(&ap2);
    let prefix = pending_block(addr_u8(0, 2), 1, BLOCK_TYPE_USER_SEND, 1024);
    for _ in 0..2 {
        expect_same_blocks(
            &ap2.filter_blocks_to_commit(&[prefix.clone(), over.clone()]),
            std::slice::from_ref(&prefix),
        );
    }
    assert_eq!(captured_warnings(&ap2).len(), 1);
}

#[test]
fn filter_blocks_to_commit_descendant_and_unencodable() {
    let ap = new_account_pool_with_params(Arc::new(FakeStable), params_with_max_blocks(100));
    start_capturing_warnings(&ap);

    // Rust `DescendantBlocks(Vec<AccountBlock>)` makes nil entries unrepresentable at compile
    // time; verify a receive carrying a default descendant block encodes and is selected, while
    // an unencodable negative-amount block is skipped with a single warning.
    let mut receive = pending_block(PLASMA_CONTRACT, 1, BLOCK_TYPE_CONTRACT_RECEIVE, 8);
    receive.descendant_blocks = DescendantBlocks(vec![AccountBlock::default()]);
    expect_same_blocks(&ap.filter_blocks_to_commit(&[receive.clone()]), &[receive]);
    assert_eq!(captured_warnings(&ap).len(), 0);

    let mut bad = pending_block(addr_u8(0, 1), 1, BLOCK_TYPE_USER_SEND, 8);
    bad.amount = BigInt::from(-1);
    let good = pending_block(addr_u8(0, 2), 1, BLOCK_TYPE_USER_SEND, 8);
    expect_same_blocks(
        &ap.filter_blocks_to_commit(&[bad.clone(), good.clone()]),
        std::slice::from_ref(&good),
    );
    expect_same_blocks(
        &ap.filter_blocks_to_commit(&[bad, good.clone()]),
        std::slice::from_ref(&good),
    );
    let warnings = captured_warnings(&ap);
    assert_eq!(warnings.len(), 1);
    assert!(warnings[0].contains("can't be encoded"));
}

#[test]
fn filter_blocks_to_commit_full_momentum_packs_later_batches() {
    let ap = new_account_pool_with_params(Arc::new(FakeStable), params_with_max_blocks(100));
    start_capturing_warnings(&ap);

    let a1 = pending_block(addr_u8(0, 1), 1, BLOCK_TYPE_USER_RECEIVE, 5 * 1024 * 1024);
    let b1 = pending_block(addr_u8(0, 2), 1, BLOCK_TYPE_USER_RECEIVE, 4 * 1024 * 1024);
    let c1 = pending_block(addr_u8(0, 3), 1, BLOCK_TYPE_USER_SEND, 16);

    expect_same_blocks(
        &ap.filter_blocks_to_commit(&[a1.clone(), b1, c1.clone()]),
        &[a1, c1],
    );
    assert_eq!(captured_warnings(&ap).len(), 0);
}

#[test]
fn filter_blocks_to_commit_unchanged_without_oversized_block() {
    let ap = new_account_pool_with_params(Arc::new(FakeStable), params_with_max_blocks(100));
    start_capturing_warnings(&ap);

    let embedded = addr_u8(0, 1);
    let a = addr_u8(0, 2);
    let b = addr_u8(0, 3);
    let offered = vec![
        pending_block(embedded, 1, BLOCK_TYPE_CONTRACT_SEND, 16),
        pending_block(embedded, 2, BLOCK_TYPE_CONTRACT_RECEIVE, 1024),
        pending_block(a, 1, BLOCK_TYPE_USER_SEND, 16),
        pending_block(a, 2, BLOCK_TYPE_USER_SEND, 16 * 1024),
        pending_block(b, 1, BLOCK_TYPE_USER_RECEIVE, 0),
    ];
    expect_same_blocks(&ap.filter_blocks_to_commit(&offered), &offered);
    assert_eq!(captured_warnings(&ap).len(), 0);

    let ap3 = new_account_pool_with_params(Arc::new(FakeStable), params_with_max_blocks(3));
    start_capturing_warnings(&ap3);
    expect_same_blocks(&ap3.filter_blocks_to_commit(&offered), &offered[..3]);
    assert_eq!(captured_warnings(&ap3).len(), 0);
}

#[test]
fn filter_blocks_to_commit_logs_oversized_block_once() {
    let ap = new_account_pool_with_params(Arc::new(FakeStable), params_with_max_blocks(100));
    start_capturing_warnings(&ap);

    let a = addr_u8(0, 1);
    let b = addr_u8(0, 2);
    let first = pending_block(
        a,
        1,
        BLOCK_TYPE_USER_RECEIVE,
        MAX_DETAILED_MOMENTUM_WIRE_SIZE,
    );
    let second = pending_block(
        b,
        1,
        BLOCK_TYPE_USER_RECEIVE,
        MAX_DETAILED_MOMENTUM_WIRE_SIZE + 1,
    );

    for _ in 0..3 {
        expect_same_blocks(
            &ap.filter_blocks_to_commit(&[first.clone(), second.clone()]),
            &[],
        );
    }
    let warnings = captured_warnings(&ap);
    assert_eq!(warnings.len(), 2);
    for msg in warnings {
        assert!(msg.contains("wire budget"), "unexpected warning {msg:?}");
    }
}

#[test]
fn get_new_momentum_content_skips_oversized_receive() {
    let ap = new_account_pool_with_params(Arc::new(FakeStable), params_with_max_blocks(100));
    let oversized = pending_block(
        addr_u8(0, 1),
        1,
        BLOCK_TYPE_USER_RECEIVE,
        MAX_DETAILED_MOMENTUM_WIRE_SIZE,
    );
    let mut expected: HashMap<Hash, AccountBlock> = HashMap::new();
    {
        let mut inner = ap.changes.lock();
        ap.get_account_manager_locked(&mut inner, oversized.address)
            .add(&mut pool_tx(&oversized))
            .unwrap();
        for i in 2u8..8 {
            let mut previous = Hash::ZERO;
            for height in 1..=2 {
                let mut block = pending_block(addr_u8(0, i), height, BLOCK_TYPE_USER_SEND, 16);
                block.previous_hash = previous;
                block.hash = block.compute_hash();
                previous = block.hash;
                expected.insert(block.hash, block.clone());
                ap.get_account_manager_locked(&mut inner, block.address)
                    .add(&mut pool_tx(&block))
                    .unwrap();
            }
        }
    }

    let content = ap.get_new_momentum_content();
    assert_eq!(content.len(), expected.len());
    let mut last_height: HashMap<Address, u64> = HashMap::new();
    for block in content {
        assert_ne!(block.hash, oversized.hash);
        assert!(expected.contains_key(&block.hash));
        let prev = last_height.get(&block.address).copied().unwrap_or(0);
        assert_eq!(block.height, prev + 1);
        last_height.insert(block.address, block.height);
    }
}

// ============================================================================
// Tests from account_pool_plasma_cache_test.go
// ============================================================================

struct ScriptedMomentumStore {
    frontier: Momentum,
}

impl Genesis for ScriptedMomentumStore {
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

impl MomentumStoreTrait for ScriptedMomentumStore {
    fn identifier(&self) -> HashHeight {
        self.frontier.identifier()
    }
    fn get_frontier_momentum(&self) -> Result<Option<Momentum>, ChainError> {
        Ok(Some(self.frontier.clone()))
    }
    fn get_momentum_by_hash(&self, _: Hash) -> Result<Option<Momentum>, ChainError> {
        Ok(None)
    }
    fn get_momentum_by_height(&self, _: u64) -> Result<Option<Momentum>, ChainError> {
        Ok(None)
    }
    fn get_account_block(&self, _: AccountHeader) -> Result<Option<AccountBlock>, ChainError> {
        Ok(None)
    }
    fn get_frontier_account_block(&self, _: Address) -> Result<Option<AccountBlock>, ChainError> {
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
    fn get_momentums_by_hash(&self, _: Hash, _: bool, _: u64) -> Result<Vec<Momentum>, ChainError> {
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
        Ok(DetailedMomentum::new(m.clone(), Vec::new()))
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
        Ok(true)
    }
    fn get_stake_beneficial_amount(&self, _: Address) -> Result<BigInt, ChainError> {
        Ok(BigInt::ZERO)
    }
    fn get_plasma_variables(&self) -> Result<PlasmaVariables, ChainError> {
        Ok(PlasmaVariables::defaults_from_params(
            &ProtocolParams::default(),
        ))
    }
    fn get_token_info_by_ts(&self, _: ZenonTokenStandard) -> Result<TokenInfo, ChainError> {
        Err(ChainError::Other("not implemented".into()))
    }
    fn compute_pillar_delegations(&self) -> Result<Vec<PillarDelegationDetail>, ChainError> {
        Ok(Vec::new())
    }
    fn get_account_db(&self, _: Address) -> Arc<dyn Db> {
        new_mem_db()
    }
    fn get_account_store(&self, address: Address) -> Arc<dyn AccountStoreTrait> {
        new_account_store(address, new_mem_db())
    }
    fn get_account_mailbox(&self, address: Address) -> Arc<dyn AccountMailbox> {
        crate::account::mailbox::new_account_mailbox(address, new_mem_db())
    }
    fn snapshot(&self) -> Arc<dyn MomentumStoreTrait> {
        Arc::new(ScriptedMomentumStore {
            frontier: self.frontier.clone(),
        })
    }
    fn add_account_block_transaction(
        &self,
        _: AccountHeader,
        _: Option<&Patch>,
    ) -> Result<(), ChainError> {
        Ok(())
    }
    fn changes(&self) -> Result<Patch, ChainError> {
        Ok(Patch::new())
    }
}

struct ScriptedStable {
    frontier: Mutex<Momentum>,
}

impl Stable for ScriptedStable {
    fn get_stable_account_db(&self, _: Address) -> Arc<dyn Db> {
        new_mem_db()
    }
    fn get_frontier_momentum_store(&self) -> Option<Arc<dyn MomentumStoreTrait>> {
        Some(Arc::new(ScriptedMomentumStore {
            frontier: self.frontier.lock().clone(),
        }))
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

fn pricing_matches_frontier(ap: &AccountPoolImpl, frontier: &Momentum) -> bool {
    let cached = ap
        .plasma
        .lock()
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
    let stable = Arc::new(ScriptedStable {
        frontier: Mutex::new(priced_momentum(10, 1000, 1000)),
    });
    let ap = new_account_pool(Arc::clone(&stable) as Arc<dyn Stable>);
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
        let mut guard = ap.plasma.lock();
        let cfg = *guard.unwrap().config();
        *guard = Some(DynamicPlasma::new(&priced_momentum(99, 1500, 1500), cfg));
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
    stable_db: Mutex<Arc<dyn Db>>,
}

impl Stable for AdvancingStable {
    fn get_stable_account_db(&self, _: Address) -> Arc<dyn Db> {
        Arc::clone(&self.stable_db.lock())
    }
    fn get_frontier_momentum_store(&self) -> Option<Arc<dyn MomentumStoreTrait>> {
        None
    }
}

fn build_stable_db(
    blocks: &[AccountBlock],
    patches: &[&[(&str, &str)]],
    up_to_height: u64,
) -> Arc<dyn Db> {
    let stable_db = new_mem_db();
    for h in 1..=up_to_height {
        let mut patch = Patch::new();
        for &(k, v) in patches[(h - 1) as usize] {
            patch.put(k.as_bytes(), v.as_bytes());
        }
        apply_patch(&*stable_db, &patch).unwrap();
    }
    let id = HashHeight::new(blocks[(up_to_height - 1) as usize].hash, up_to_height);
    set_frontier(&*stable_db, id, &id.serialize()).unwrap();
    stable_db
}

#[test]
fn rebuild_rebases_manager_in_place() {
    let addr = addr_u8(0, 42);
    let ap = new_account_pool(Arc::new(FakeStable));

    let db_before = {
        let mut inner = ap.changes.lock();
        let mgr = ap.get_account_manager_locked(&mut inner, addr);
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
        Arc::clone(&mgr.db)
    };

    ap.insert_momentum(&DetailedMomentum::new(
        Momentum {
            height: 1,
            hash: hash_b(1),
            ..Default::default()
        },
        Vec::new(),
    ));

    let inner = ap.changes.lock();
    let rebuilt = inner.managers.get(&addr).unwrap();
    assert!(Arc::ptr_eq(&rebuilt.db, &db_before));
    rebuilt.block_by_height(1).unwrap();
    assert_eq!(
        get_frontier_identifier(&*rebuilt.db.frontier().unwrap()).height,
        1
    );
    assert_eq!(read_value(Some(rebuilt), TEST_APP_KEY_K1), "v1");
}

#[test]
fn rebuild_advancing_stable_overlay_reconstruction() {
    let addr = addr_u8(0, 43);
    let stable = Arc::new(AdvancingStable {
        stable_db: Mutex::new(new_mem_db()),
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
        let mut inner = ap.changes.lock();
        let mgr = ap.get_account_manager_locked(&mut inner, addr);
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
    }

    for cycle in 1..=3u64 {
        *stable.stable_db.lock() = build_stable_db(&blocks, &patches, cycle);
        ap.insert_momentum(&DetailedMomentum::new(
            Momentum {
                height: cycle,
                hash: hash_b(cycle as u8),
                ..Default::default()
            },
            Vec::new(),
        ));

        let inner = ap.changes.lock();
        let rebuilt = inner.managers.get(&addr).unwrap();
        for h in 1..=cycle {
            assert!(rebuilt.block_by_height(h).is_err());
        }
        for h in (cycle + 1)..=4 {
            rebuilt.block_by_height(h).unwrap();
        }
        assert_eq!(
            get_frontier_identifier(&*rebuilt.db.frontier().unwrap()).height,
            4
        );
        for h in 1..=4 {
            assert_eq!(
                read_value(Some(rebuilt), keys[(h - 1) as usize]),
                vals[(h - 1) as usize]
            );
        }
        let pending = 4 - cycle;
        let accessible = blocks
            .iter()
            .filter(|b| rebuilt.db.get(b.identifier()).is_some())
            .count() as u64;
        assert_eq!(accessible, pending + 1);
    }

    let mut inner = ap.changes.lock();
    let rebuilt = inner.managers.get_mut(&addr).unwrap();
    rebuilt.pop().unwrap();
    assert_eq!(read_value(Some(rebuilt), keys[3]), "");
    for h in 1..=3 {
        assert_eq!(read_value(Some(rebuilt), keys[h - 1]), vals[h - 1]);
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
    apply_state(rebuilt, &replacement, &[(keys[3], "v4-new")]);
    assert_eq!(read_value(Some(rebuilt), keys[3]), "v4-new");
    assert_eq!(read_value(Some(rebuilt), keys[0]), "v1");
}

#[test]
fn rebuild_no_uncommitted_changes() {
    // (a) all pending committed
    {
        let addr = addr_u8(0, 44);
        let stable = Arc::new(AdvancingStable {
            stable_db: Mutex::new(new_mem_db()),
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
            let mut inner = ap.changes.lock();
            apply_state(
                ap.get_account_manager_locked(&mut inner, addr),
                &block,
                &[(TEST_APP_KEY_K1, "v1")],
            );
        }
        *stable.stable_db.lock() = build_stable_db(&[block], &[&[(TEST_APP_KEY_K1, "v1")]], 1);
        let mut inner = ap.changes.lock();
        ap.rebuild_locked(
            &mut inner,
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
        assert!(!inner.managers.contains_key(&addr));
    }

    // (b) stable above frontier
    {
        let addr = addr_u8(0, 46);
        let stable = Arc::new(AdvancingStable {
            stable_db: Mutex::new(new_mem_db()),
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
            let mut inner = ap.changes.lock();
            apply_state(
                ap.get_account_manager_locked(&mut inner, addr),
                &block,
                &[(TEST_APP_KEY_K1, "v1")],
            );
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
        *stable.stable_db.lock() = build_stable_db(
            &[block, next],
            &[&[(TEST_APP_KEY_K1, "v1")], &[(TEST_APP_KEY_K2, "next")]],
            2,
        );
        let mut inner = ap.changes.lock();
        ap.rebuild_locked(
            &mut inner,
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
        assert!(!inner.managers.contains_key(&addr));
    }

    // (c) fork at same height
    {
        let addr = addr_u8(0, 45);
        let stable = Arc::new(AdvancingStable {
            stable_db: Mutex::new(new_mem_db()),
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
            let mut inner = ap.changes.lock();
            apply_state(
                ap.get_account_manager_locked(&mut inner, addr),
                &block,
                &[(TEST_APP_KEY_K1, "v1")],
            );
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
        *stable.stable_db.lock() = build_stable_db(&[other], &[&[(TEST_APP_KEY_K2, "other")]], 1);
        let mut inner = ap.changes.lock();
        ap.rebuild_locked(
            &mut inner,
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
        assert!(!inner.managers.contains_key(&addr));
    }
}

#[test]
fn rebuild_preserves_embedded_blocks() {
    let addr = addr_u8(0, 47);
    let stable = Arc::new(AdvancingStable {
        stable_db: Mutex::new(new_mem_db()),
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
        let mut inner = ap.changes.lock();
        apply_state(
            ap.get_account_manager_locked(&mut inner, addr),
            &h1,
            &[(TEST_APP_KEY_K1, "h1")],
        );
    }

    for _ in 0..3 {
        let mut inner = ap.changes.lock();
        ap.rebuild_locked(
            &mut inner,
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

    let inner = ap.changes.lock();
    let mgr = inner.managers.get(&addr).unwrap();
    assert_eq!(read_value(Some(mgr), TEST_APP_KEY_K1), "h1");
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

fn assert_replacement_walk_rejects(
    ap: Arc<AccountPoolImpl>,
    address: Address,
    block1: AccountBlock,
) {
    {
        let mut inner = ap.changes.lock();
        let mgr = inner.managers.get_mut(&address).unwrap();
        mgr.db = Arc::new(NilPatchManager {
            inner: Arc::clone(&mgr.db),
        });
    }

    let frontier_before = ap.get_frontier_account_store(address);
    let frontier_id_before = frontier_before.identifier();
    let stored2_before = frontier_before.by_height(2).unwrap().unwrap();

    let replacement = AccountBlock {
        address,
        block_type: BLOCK_TYPE_USER_SEND,
        height: 1,
        previous_hash: Hash::ZERO,
        base_plasma: 999,
        hash: block1.hash,
        ..Default::default()
    };

    let (tx, rx) = mpsc::channel();
    let ap_clone = Arc::clone(&ap);
    std::thread::spawn(move || {
        let guard = InsertGuard::standalone("test-guard");
        let res = ap_clone.force_add_account_block_transaction(&guard, pool_tx(&replacement));
        let _ = tx.send(res);
    });

    let err = rx
        .recv_timeout(Duration::from_secs(5))
        .expect("replacement walk hung — non-descending previous guard is missing")
        .unwrap_err();
    assert!(
        err.is_failed_to_add_account_block_transaction(),
        "got {err}"
    );
    assert!(
        err.to_string().contains("non-descending previous height"),
        "got {err}"
    );

    let frontier_after = ap.get_frontier_account_store(address);
    assert_eq!(frontier_after.identifier(), frontier_id_before);
    let stored2_after = frontier_after.by_height(2).unwrap().unwrap();
    assert!(stored2_after.equal_bytes(&stored2_before));
}

#[test]
fn replacement_walk_rejects_non_descending_previous_equal() {
    let address = addr_u8(0, 1);
    let ap = new_account_pool(Arc::new(FakeStable));
    let block1 = {
        let mut inner = ap.changes.lock();
        let mgr = ap.get_account_manager_locked(&mut inner, address);
        let b1 = add_block_at_height(mgr, address, 1, Hash::ZERO);
        let b2 = add_block_at_height(mgr, address, 2, b1.hash);
        add_malformed_batch_head(mgr, address, 2, 3, b2.hash);
        b1
    };
    assert_replacement_walk_rejects(ap, address, block1);
}

#[test]
fn replacement_walk_rejects_non_descending_previous_greater() {
    let address = addr_u8(0, 1);
    let ap = new_account_pool(Arc::new(FakeStable));
    let block1 = {
        let mut inner = ap.changes.lock();
        let mgr = ap.get_account_manager_locked(&mut inner, address);
        let b1 = add_block_at_height(mgr, address, 1, Hash::ZERO);
        let b2 = add_block_at_height(mgr, address, 2, b1.hash);
        let b3 = add_block_at_height(mgr, address, 3, b2.hash);
        add_malformed_batch_head(mgr, address, 2, 4, b3.hash);
        b1
    };
    assert_replacement_walk_rejects(ap, address, block1);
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
    assert_eq!(frontier.identifier(), descendant.identifier());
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
    ap.add_account_block_transaction(&guard, pool_tx(&b))
        .unwrap();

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
    assert_eq!(frontier.identifier(), descendant.identifier());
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
        ap.get_frontier_account_store(receive.address).identifier(),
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
        ap.get_frontier_account_store(receive.address).identifier(),
        replacement.identifier()
    );

    ap.restore_uncommitted(&guard, Some(snapshot)).unwrap();
    let frontier = ap.get_frontier_account_store(receive.address);
    assert_eq!(frontier.identifier(), receive.identifier());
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
        ap.get_frontier_account_store(a.address).identifier(),
        HashHeight::ZERO
    );
    assert_eq!(ap.get_all_uncommitted_account_blocks().len(), 0);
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
    assert_eq!(frontier.identifier(), descendant.identifier());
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
    assert_eq!(frontier.identifier(), receive.identifier());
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
            amount: BigInt::ZERO,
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
        amount: BigInt::ZERO,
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
    assert_eq!(frontier.identifier(), receive.identifier());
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
    assert_eq!(frontier.identifier(), receive_b.identifier());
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
        amount: BigInt::ZERO,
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
            ap.get_frontier_account_store(base.address).identifier(),
            receive.identifier()
        );
    }

    // not forced
    {
        let ap = new_account_pool(MemStable::new());
        ap.higher_priority(&competitor, &receive).unwrap();
        assert!(matches!(
            ap.higher_priority(&receive, &competitor),
            Err(ChainError::HashTieBreak)
        ));

        let guard = InsertGuard::standalone("test");
        ap.add_account_block_transaction(&guard, pool_tx(&base))
            .unwrap();
        ap.add_account_block_transaction(&guard, pool_tx(&competitor))
            .unwrap();
        assert!(matches!(
            ap.add_account_block_transaction(&guard, pool_tx(&receive)),
            Err(ChainError::HashTieBreak)
        ));
        assert_eq!(
            ap.get_frontier_account_store(base.address).identifier(),
            competitor.identifier()
        );
    }
}

fn committed_pool(base: &AccountBlock, a: &AccountBlock) -> Arc<AccountPoolImpl> {
    let stable = MemStable::new();
    let staging = new_account_pool(Arc::clone(&stable) as Arc<dyn Stable>);
    let guard = InsertGuard::standalone("test");
    staging
        .add_account_block_transaction(&guard, pool_tx(base))
        .unwrap();
    staging
        .add_account_block_transaction(&guard, pool_tx(a))
        .unwrap();
    let store = stable.get_stable_account_db(base.address);
    for block in [base, a] {
        let patch = staging.get_patch(base.address, block.identifier()).unwrap();
        apply_patch(&*store, &patch).unwrap();
    }
    let ap = new_account_pool(stable as Arc<dyn Stable>);
    assert_eq!(
        ap.get_stable_account_store(base.address).identifier(),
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
        ap.get_frontier_account_store(base.address).identifier(),
        descendant.identifier()
    );
}

#[test]
fn replacement_fails_without_later_patch() {
    let (base, a, b, descendant) = pool_block_chain();
    let ap = new_account_pool(MemStable::new());
    let guard = InsertGuard::standalone("test");
    ap.add_account_block_transaction(&guard, pool_tx(&base))
        .unwrap();
    ap.add_account_block_transaction(&guard, pool_tx(&a))
        .unwrap();
    ap.add_account_block_transaction(&guard, pool_tx(&descendant))
        .unwrap();
    {
        let mut inner = ap.changes.lock();
        let mgr = inner.managers.get_mut(&a.address).unwrap();
        mgr.db = Arc::new(NilPatchManager {
            inner: Arc::clone(&mgr.db),
        });
    }

    assert!(ap
        .force_add_account_block_transaction(&guard, pool_tx(&b))
        .is_err());
    let frontier = ap.get_frontier_account_store(a.address);
    assert_eq!(frontier.identifier(), descendant.identifier());
    assert!(frontier.by_height(2).unwrap().unwrap().equal_bytes(&a));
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
            ap.get_frontier_account_store(base.address).identifier(),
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
        let frontier = ap.get_frontier_account_store(zero.address).identifier();
        if wins {
            res.unwrap();
            assert_eq!(frontier, competing.identifier());
        } else {
            assert!(matches!(res, Err(ChainError::PlasmaRatioIsWorse)));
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
        let inner = ap.changes.lock();
        let indexed = inner.managers[&a.address].block_by_height(2).unwrap();
        assert!(indexed.equal_bytes(&b));
    }

    ap.restore_uncommitted(&guard, Some(snapshot)).unwrap();
    {
        let inner = ap.changes.lock();
        let mgr = &inner.managers[&a.address];
        assert_eq!(mgr.blocks.len(), 3);
        assert!(mgr.block_by_height(2).unwrap().equal_bytes(&a));
    }
    let frontier = ap.get_frontier_account_store(a.address);
    for block in [&base, &a, &descendant] {
        let indexed = ap.changes.lock().managers[&a.address]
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
        let mut inner = ap.changes.lock();
        let mgr = ap.get_account_manager_locked(&mut inner, address);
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
        let inner = ap.changes.lock();
        let m = inner.managers.get(&address).expect(stage);
        assert_eq!(
            get_frontier_identifier(&*m.db.frontier().unwrap()),
            b1.identifier(),
            "{stage}"
        );
        assert_eq!(read_value(Some(m), TEST_APP_KEY_K1), "v1", "{stage}");
        assert_eq!(read_value(Some(m), TEST_APP_KEY_SHARED), "b1", "{stage}");
        assert_eq!(read_value(Some(m), TEST_APP_KEY_K2), "", "{stage}");
    };

    assert_prefix("after DeleteMomentum");
    {
        let mut inner = ap.changes.lock();
        ap.rebuild_locked(
            &mut inner,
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
            let mut inner = ap.changes.lock();
            for &address in &addresses {
                let mgr = ap.get_account_manager_locked(&mut inner, address);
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
        set_frontier(
            &*stable.get_stable_account_db(failing_address),
            foreign.identifier(),
            &foreign_data,
        )
        .unwrap();

        let mut inner = ap.changes.lock();
        let err = ap.rebuild_locked(
            &mut inner,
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
        assert!(!inner.managers.contains_key(&failing_address));

        for &address in &addresses {
            if address == failing_address {
                continue;
            }
            let m = inner
                .managers
                .get(&address)
                .expect("unaffected address dropped");
            assert_ne!(
                m.generation, pre_rebuild_gen[&address],
                "unaffected address {address} was not rebuilt"
            );
            assert_eq!(m.blocks.len(), 2);
            assert_eq!(
                get_frontier_identifier(&*m.db.frontier().unwrap()).height,
                2
            );
            assert_eq!(read_value(Some(m), TEST_APP_KEY_K2), "v2");
        }
    }
}

#[test]
fn delete_momentum_shared_key_assertion_is_meaningful() {
    let address = addr_u8(0, 9);
    let ap = new_account_pool(Arc::new(FakeStable));
    let mut inner = ap.changes.lock();
    let mgr = ap.get_account_manager_locked(&mut inner, address);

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

    assert_eq!(read_value(Some(mgr), TEST_APP_KEY_SHARED), "expected");
    assert_eq!(read_value(Some(mgr), "testapp/absent"), "");
}

// ============================================================================
// Tests from account_pool_uncommitted_listing_test.go
// ============================================================================

struct ListingState {
    current: Arc<dyn Db>,
    queued: VecDeque<Arc<dyn Db>>,
}

struct ListingStable {
    state: Mutex<ListingState>,
}

impl ListingStable {
    fn new(current: Arc<dyn Db>, queued: Vec<Arc<dyn Db>>) -> Arc<Self> {
        Arc::new(Self {
            state: Mutex::new(ListingState {
                current,
                queued: queued.into(),
            }),
        })
    }

    fn set_current(&self, db: Arc<dyn Db>) {
        self.state.lock().current = db;
    }
}

impl Stable for ListingStable {
    fn get_stable_account_db(&self, _: Address) -> Arc<dyn Db> {
        let mut st = self.state.lock();
        let result = Arc::clone(&st.current);
        if let Some(next) = st.queued.pop_front() {
            st.current = next;
        }
        result
    }
    fn get_frontier_momentum_store(&self) -> Option<Arc<dyn MomentumStoreTrait>> {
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
            amount: BigInt::ZERO,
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

fn committed_states(blocks: &[AccountBlock]) -> Vec<Arc<dyn Db>> {
    let staging = new_account_pool(MemStable::new());
    let guard = InsertGuard::standalone("test");
    for block in blocks {
        staging
            .add_account_block_transaction(&guard, pool_tx(block))
            .unwrap();
    }
    let mut states = Vec::with_capacity(blocks.len() + 1);
    for height in 0..=blocks.len() {
        let state = new_mem_db();
        for block in &blocks[..height] {
            let patch = staging
                .get_patch(block.address, block.identifier())
                .unwrap();
            apply_patch(&*state, &patch).unwrap();
        }
        states.push(state);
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
        ap.get_frontier_account_store(address).identifier(),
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
    assert_eq!(
        ap.get_frontier_account_store(address).identifier(),
        blocks[3].identifier()
    );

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
    // With no manager pooled, uncommitted listing returns empty without reading stable DB
    // or allocating an empty manager (upstream PR #357).
    expect_listing(&ap.get_uncommitted_account_blocks_by_address(address), &[]);
    assert!(ap.changes.lock().managers.is_empty());

    // Subsequent frontier reads observe advancing stable state directly (still no manager pooled).
    assert_eq!(
        ap.get_frontier_account_store(address).identifier(),
        blocks[0].identifier()
    );
    assert_eq!(
        ap.get_frontier_account_store(address).identifier(),
        blocks[1].identifier()
    );
    assert!(ap.changes.lock().managers.is_empty());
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

#[test]
fn uncommitted_listing_at_u64_max_does_not_overflow() {
    let address = addr_u8(0, 77);
    let max_db = new_mem_db();
    let mut max_block = AccountBlock {
        address,
        block_type: BLOCK_TYPE_USER_SEND,
        height: u64::MAX,
        ..Default::default()
    };
    max_block.hash = max_block.compute_hash();
    set_frontier(
        &*max_db,
        max_block.identifier(),
        &max_block.serialize().unwrap(),
    )
    .unwrap();
    let stable = ListingStable::new(Arc::clone(&max_db), Vec::new());
    let ap = new_account_pool(stable as Arc<dyn Stable>);
    // Create the manager explicitly (as a writer would) so the listing walk reaches the
    // `frontier_height == u64::MAX` overflow guard rather than short-circuiting on a miss.
    {
        let mut inner = ap.changes.lock();
        let _ = ap.get_account_manager_locked(&mut inner, address);
    }

    // Frontier == stable == u64::MAX -> empty without overflow.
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
        let mut inner = ap.changes.lock();
        let mgr = ap.get_account_manager_locked(&mut inner, addr);
        mgr.add(&mut pool_tx(&b1)).unwrap();
        mgr.add(&mut pool_tx(&b2)).unwrap();
    }

    ap.delete_momentum(&DetailedMomentum::new(
        Momentum {
            height: 10,
            hash: hash_b(10),
            ..Default::default()
        },
        Vec::new(),
    ));

    let inner = ap.changes.lock();
    let m = inner.managers.get(&addr).expect("b1 must survive");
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
        let mut inner = ap.changes.lock();
        ap.get_account_manager_locked(&mut inner, addr)
            .add(&mut pool_tx(&b1))
            .unwrap();
    }
    ap.delete_momentum(&DetailedMomentum::new(
        Momentum {
            height: 10,
            hash: hash_b(10),
            ..Default::default()
        },
        Vec::new(),
    ));
    assert!(!ap.changes.lock().managers.contains_key(&addr));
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

struct FailingStorageDb;

struct FailingIter {
    err: DbError,
}

impl StorageIterator for FailingIter {
    fn next(&mut self) -> bool {
        false
    }
    fn prev(&mut self) -> bool {
        false
    }
    fn last(&mut self) -> bool {
        false
    }
    fn key(&self) -> Option<&[u8]> {
        None
    }
    fn value(&self) -> Option<&[u8]> {
        None
    }
    fn release(&mut self) {}
    fn error(&self) -> Option<&DbError> {
        Some(&self.err)
    }
}

impl Db for FailingStorageDb {
    fn get(&self, _: &[u8]) -> Result<Vec<u8>, DbError> {
        Err(DbError::Other("no spork contract store".into()))
    }
    fn has(&self, _: &[u8]) -> Result<bool, DbError> {
        Err(DbError::Other("no spork contract store".into()))
    }
    fn put(&self, _: &[u8], _: &[u8]) -> Result<(), DbError> {
        Err(DbError::Other("no spork contract store".into()))
    }
    fn delete(&self, _: &[u8]) -> Result<(), DbError> {
        Err(DbError::Other("no spork contract store".into()))
    }
    fn new_iterator(&self, _: &[u8]) -> Box<dyn StorageIterator> {
        Box::new(FailingIter {
            err: DbError::Other("no spork contract store".into()),
        })
    }
    fn subset(&self, _: &[u8]) -> Arc<dyn Db> {
        Arc::new(FailingStorageDb)
    }
    fn snapshot(&self) -> Arc<dyn Db> {
        Arc::new(FailingStorageDb)
    }
    fn changes(&self) -> Result<Patch, DbError> {
        Ok(Patch::new())
    }
    fn apply(&self, _: &Patch) -> Result<(), DbError> {
        Err(DbError::Other("no spork contract store".into()))
    }
}

struct RecencyParentStore {
    identifier: HashHeight,
    storage: Arc<dyn Db>,
    spork_store_missing: bool,
}

impl Genesis for RecencyParentStore {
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

impl MomentumStoreTrait for RecencyParentStore {
    fn identifier(&self) -> HashHeight {
        self.identifier
    }
    fn get_frontier_momentum(&self) -> Result<Option<Momentum>, ChainError> {
        Ok(None)
    }
    fn get_momentum_by_hash(&self, _: Hash) -> Result<Option<Momentum>, ChainError> {
        Ok(None)
    }
    fn get_momentum_by_height(&self, height: u64) -> Result<Option<Momentum>, ChainError> {
        Ok(Some(Momentum {
            hash: ack_hash(height),
            height,
            ..Default::default()
        }))
    }
    fn get_account_block(&self, _: AccountHeader) -> Result<Option<AccountBlock>, ChainError> {
        Ok(None)
    }
    fn get_frontier_account_block(&self, _: Address) -> Result<Option<AccountBlock>, ChainError> {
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
    fn get_momentums_by_hash(&self, _: Hash, _: bool, _: u64) -> Result<Vec<Momentum>, ChainError> {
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
        Ok(DetailedMomentum::new(m.clone(), Vec::new()))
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
        Err(ChainError::Other("not implemented".into()))
    }
    fn compute_pillar_delegations(&self) -> Result<Vec<PillarDelegationDetail>, ChainError> {
        Ok(Vec::new())
    }
    fn get_account_db(&self, _: Address) -> Arc<dyn Db> {
        new_mem_db()
    }
    fn get_account_store(&self, address: Address) -> Arc<dyn AccountStoreTrait> {
        if self.spork_store_missing {
            return new_account_store(address, Arc::new(FailingStorageDb));
        }
        // Build an account DB whose `storage()` subdb returns `self.storage`.
        let account_db = new_mem_db();
        let mut iter = self.storage.new_iterator(&[]);
        while iter.next() {
            let mut key = crate::account::STORAGE_KEY_PREFIX.to_vec();
            key.extend_from_slice(iter.key().unwrap());
            account_db.put(&key, iter.value().unwrap()).unwrap();
        }
        new_account_store(address, account_db)
    }
    fn get_account_mailbox(&self, address: Address) -> Arc<dyn AccountMailbox> {
        crate::account::mailbox::new_account_mailbox(address, new_mem_db())
    }
    fn snapshot(&self) -> Arc<dyn MomentumStoreTrait> {
        Arc::new(RecencyParentStore {
            identifier: self.identifier,
            storage: self.storage.snapshot(),
            spork_store_missing: self.spork_store_missing,
        })
    }
    fn add_account_block_transaction(
        &self,
        _: AccountHeader,
        _: Option<&Patch>,
    ) -> Result<(), ChainError> {
        Ok(())
    }
    fn changes(&self) -> Result<Patch, ChainError> {
        Ok(Patch::new())
    }
}

struct RecencyStable {
    frontier: Mutex<Arc<RecencyParentStore>>,
}

impl Stable for RecencyStable {
    fn get_stable_account_db(&self, _: Address) -> Arc<dyn Db> {
        new_mem_db()
    }
    fn get_frontier_momentum_store(&self) -> Option<Arc<dyn MomentumStoreTrait>> {
        Some(Arc::clone(&self.frontier.lock()) as Arc<dyn MomentumStoreTrait>)
    }
}

struct ScriptedCache {
    identifier: HashHeight,
    active_from: HashMap<Hash, u64>,
}

impl Cache for ScriptedCache {
    fn identifier(&self) -> HashHeight {
        self.identifier
    }
    fn get_stake_beneficial_amount(&self, _: Address) -> Result<BigInt, ChainError> {
        Ok(BigInt::ZERO)
    }
    fn get_chain_plasma(&self, _: Address) -> Result<BigInt, ChainError> {
        Ok(BigInt::ZERO)
    }
    fn is_spork_active(&self, spork: &ImplementedSpork) -> Result<bool, ChainError> {
        Ok(self
            .active_from
            .get(&spork.spork_id)
            .is_some_and(|&from| from <= self.identifier.height))
    }
    fn apply_momentum(&self, _: &DetailedMomentum, _: &Patch) -> Result<(), ChainError> {
        Ok(())
    }
    fn changes(&self) -> Result<Patch, ChainError> {
        Ok(Patch::new())
    }
}

fn scripted_cache_at(active_from: HashMap<Hash, u64>) -> CacheStoreAt {
    Arc::new(move |identifier| {
        Some(Arc::new(ScriptedCache {
            identifier,
            active_from: active_from.clone(),
        }) as Arc<dyn Cache>)
    })
}

fn params_with_gate(gate: Hash) -> Arc<ProtocolParams> {
    Arc::new(
        ProtocolParams::default()
            .with_spork_override(zenon_common::params::SporkKind::DynamicPlasma, gate),
    )
}

fn save_enforced_spork(storage: &dyn Db, id: Hash, enforcement_height: u64) {
    let spork = Spork {
        id,
        name: "s".into(),
        description: "d".into(),
        activated: true,
        enforcement_height,
    };
    spork.save(storage);
}

fn seed_ack_chain(ap: &AccountPoolImpl, address: Address, acknowledged: &[u64]) {
    let mut inner = ap.changes.lock();
    let mgr = ap.get_account_manager_locked(&mut inner, address);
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
}

#[test]
fn stale_acknowledgement_evicted_with_suffix() {
    let gate = hash_b(0x0a);
    let params = params_with_gate(gate);
    const H: u64 = 100;
    let storage = new_mem_db();
    save_enforced_spork(&*storage, gate, H);
    let cache_at = scripted_cache_at(HashMap::from([(gate, H)]));
    let ack_user = addr_u8(0, 0xa1);
    let ack_other = addr_u8(0, 0xa2);

    let new_pool = |frontier: u64, cache: Option<CacheStoreAt>| {
        let stable = Arc::new(RecencyStable {
            frontier: Mutex::new(Arc::new(RecencyParentStore {
                identifier: ack_at(frontier),
                storage: Arc::clone(&storage),
                spork_store_missing: false,
            })),
        });
        let ap = new_account_pool_with_params(stable as Arc<dyn Stable>, Arc::clone(&params));
        ap.set_cache_at(cache);
        ap
    };
    let insert = |ap: &AccountPoolImpl, frontier: u64| {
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
    assert!(!at.changes.lock().managers.contains_key(&ack_user));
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
        .changes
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
    let storage = new_mem_db();
    save_enforced_spork(&*storage, gate, 100);
    let stable = Arc::new(RecencyStable {
        frontier: Mutex::new(Arc::new(RecencyParentStore {
            identifier: ack_at(100),
            storage: Arc::clone(&storage),
            spork_store_missing: false,
        })),
    });
    let ap = new_account_pool_with_params(stable as Arc<dyn Stable>, params);
    ap.set_cache_at(Some(Arc::new(|_| None)));
    let ack_user = addr_u8(0, 0xa1);
    seed_ack_chain(&ap, ack_user, &[90]);
    ap.insert_momentum(&DetailedMomentum::new(
        Momentum {
            hash: ack_hash(100),
            height: 100,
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
    let storage = new_mem_db();
    save_enforced_spork(&*storage, gate, H);
    let stable = Arc::new(RecencyStable {
        frontier: Mutex::new(Arc::new(RecencyParentStore {
            identifier: ack_at(H - 1),
            storage: Arc::clone(&storage),
            spork_store_missing: false,
        })),
    });
    let ap = new_account_pool_with_params(Arc::clone(&stable) as Arc<dyn Stable>, params);
    ap.set_cache_at(Some(scripted_cache_at(HashMap::from([(gate, H)]))));
    ap.prime_acknowledgement();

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

    *stable.frontier.lock() = Arc::new(RecencyParentStore {
        identifier: ack_at(H),
        storage: Arc::clone(&storage),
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

    *stable.frontier.lock() = Arc::new(RecencyParentStore {
        identifier: ack_at(H - 1),
        storage: Arc::clone(&storage),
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
    let storage = new_mem_db();
    save_enforced_spork(&*storage, gate, H);
    let stable = Arc::new(RecencyStable {
        frontier: Mutex::new(Arc::new(RecencyParentStore {
            identifier: ack_at(H),
            storage: Arc::clone(&storage),
            spork_store_missing: true,
        })),
    });
    let ap = new_account_pool_with_params(Arc::clone(&stable) as Arc<dyn Stable>, params);
    ap.set_cache_at(Some(scripted_cache_at(HashMap::from([(gate, H)]))));
    ap.prime_acknowledgement();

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

    *stable.frontier.lock() = Arc::new(RecencyParentStore {
        identifier: ack_at(H + 1),
        storage: Arc::clone(&storage),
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

// ============================================================================
// Upstream PRs #351, #355, #357: read paths must not allocate managers on miss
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
    fn get_stable_account_db(&self, address: Address) -> Arc<dyn Db> {
        self.account_db_opens.fetch_add(1, Ordering::SeqCst);
        self.inner.get_stable_account_db(address)
    }

    fn get_frontier_momentum_store(&self) -> Option<Arc<dyn MomentumStoreTrait>> {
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
    assert!(ap.changes.lock().managers.is_empty());

    // 2. PR #355: get_account_store on an unseen address for an unknown identifier returns None,
    //    opens the stable account DB exactly ONCE, and allocates 0 managers.
    counting.reset_opens();
    assert!(ap
        .get_account_store(unseen, blocks[1].identifier())
        .is_none());
    assert_eq!(counting.opens(), 1);
    assert!(ap.changes.lock().managers.is_empty());

    // Control: stable-frontier hit still succeeds in 1 open and allocates 0 managers.
    counting.reset_opens();
    let stable_hit = ap
        .get_account_store(known, blocks[0].identifier())
        .expect("stable frontier hit");
    assert_eq!(stable_hit.identifier(), blocks[0].identifier());
    assert_eq!(counting.opens(), 1);
    assert!(ap.changes.lock().managers.is_empty());

    // 3. PR #357: get_frontier_account_store on an unseen address falls back to stable in 1 open
    //    and allocates 0 managers.
    counting.reset_opens();
    let frontier = ap.get_frontier_account_store(unseen);
    assert_eq!(frontier.identifier(), blocks[0].identifier());
    assert_eq!(counting.opens(), 1);
    assert!(ap.changes.lock().managers.is_empty());

    // 4. PR #357: get_uncommitted_account_blocks_by_address on an unseen address returns empty
    //    with 0 DB opens and allocates 0 managers.
    counting.reset_opens();
    assert!(ap
        .get_uncommitted_account_blocks_by_address(unseen)
        .is_empty());
    assert_eq!(counting.opens(), 0);
    assert!(ap.changes.lock().managers.is_empty());

    // 5. Control: once a write creates a pooled manager for `known`, all 4 read paths return the
    //    pooled state, and asking for an unknown identifier on `known` does not grow the pool.
    let guard = InsertGuard::standalone("test");
    ap.add_account_block_transaction(&guard, pool_tx(&blocks[1]))
        .unwrap();
    assert_eq!(ap.changes.lock().managers.len(), 1);
    assert!(ap.get_patch(known, blocks[1].identifier()).is_some());
    assert!(ap
        .get_account_store(known, blocks[1].identifier())
        .is_some());
    assert!(ap
        .get_account_store(
            known,
            HashHeight {
                hash: Hash::new(b"unknown"),
                height: 99,
            }
        )
        .is_none());
    assert_eq!(
        ap.get_frontier_account_store(known).identifier(),
        blocks[1].identifier()
    );
    expect_listing(
        &ap.get_uncommitted_account_blocks_by_address(known),
        &[&blocks[1]],
    );
    assert_eq!(ap.changes.lock().managers.len(), 1);
}
