//! Admission, capacity and expiry rules of [`AccountPool`] (go-zenon-v1 `internal/chain`:
//! `account_pool_dp_test.go`, `pools_test.go`), driven by real momentum commits.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;

use zenon_abi::definition::Spork;
use zenon_common::params::ProtocolParams;
use zenon_common::storage::{KvError, KvIter, KvRead, KvWrite, MemKv, PrefixedKv};
use zenon_common::sync::{current_lock_rank, Mutex};
use zenon_common::types::{
    Address, Hash, HashHeight, PILLAR_CONTRACT, PLASMA_CONTRACT, SPORK_CONTRACT, TOKEN_CONTRACT,
};
use zenon_nom::{
    AccountBlock, AccountBlockTransaction, DescendantBlocks, DetailedMomentum, Momentum,
    MomentumContent, BLOCK_TYPE_CONTRACT_RECEIVE, BLOCK_TYPE_CONTRACT_SEND, BLOCK_TYPE_USER_SEND,
    DYNAMIC_PLASMA_MOMENTUM_VERSION,
};
use zenon_pow::dp::get_difficulty_for_plasma;
use zenon_store::Patch;
use zenon_testkit::{check_prop_with, prop_assert_eq, PropConfig};

use crate::interface::{InsertGuard, MomentumEventListener};
use crate::momentum::{get_account_storage_prefix, MomentumStore, ACCOUNT_STORE_PREFIX};
use crate::store::write_frontier_entry;

use super::*;

/// Stable side of a pool under test: a list of committed momentums and, per account, an
/// immutable snapshot of its confirmed blocks that every commit replaces.
struct LedgerStable {
    params: Arc<ProtocolParams>,
    /// Height from which the Dynamic Plasma spork is enforced.
    dynamic_plasma_from: u64,
    momentums: Mutex<Vec<DetailedMomentum>>,
    accounts: Mutex<HashMap<Address, Arc<MemKv>>>,
    /// Sends that a contract received.
    received: Mutex<HashSet<(Address, Hash)>>,
    /// Whether the committed chain can be read at all.
    readable: Arc<AtomicBool>,
    /// Whether nothing but the identifier of the frontier can be read.
    only_the_frontier: AtomicBool,
    /// Whether reading the committed chain panics.
    panics: AtomicBool,
    /// How often a view of the committed chain was taken.
    views: AtomicUsize,
    account_reads: Arc<Mutex<Vec<Option<u8>>>>,
}

/// The confirmed state of an account, or of all of them. Each read leaves the highest lock that the reader held.
struct WatchedKv {
    kv: Arc<MemKv>,
    readable: Arc<AtomicBool>,
    reads: Arc<Mutex<Vec<Option<u8>>>>,
}

impl WatchedKv {
    fn check(&self) -> Result<(), KvError> {
        let readable = self.readable.load(Ordering::SeqCst);
        readable.then_some(()).ok_or(KvError::Closed)
    }
}

impl KvRead for WatchedKv {
    fn get(&self, key: &[u8]) -> Result<Option<Vec<u8>>, KvError> {
        self.reads.lock().push(current_lock_rank());
        self.check()?;
        self.kv.get(key)
    }

    fn iter_prefix<'a>(&'a self, prefix: &[u8]) -> Result<KvIter<'a>, KvError> {
        self.reads.lock().push(current_lock_rank());
        self.check()?;
        self.kv.iter_prefix(prefix)
    }
}

/// A chain with its accounts. Whatever is read of an account counts, except for the storage of
/// the spork contract, where the pool looks for its rules.
struct WatchedChain {
    kv: MemKv,
    reads: Arc<Mutex<Vec<Option<u8>>>>,
}

impl WatchedChain {
    fn note(&self, key: &[u8]) {
        let rules = get_account_storage_prefix(SPORK_CONTRACT);
        if key.starts_with(ACCOUNT_STORE_PREFIX) && !key.starts_with(&rules) {
            self.reads.lock().push(current_lock_rank());
        }
    }
}

impl KvRead for WatchedChain {
    fn get(&self, key: &[u8]) -> Result<Option<Vec<u8>>, KvError> {
        self.note(key);
        self.kv.get(key)
    }

    fn iter_prefix<'a>(&'a self, prefix: &[u8]) -> Result<KvIter<'a>, KvError> {
        self.note(prefix);
        self.kv.iter_prefix(prefix)
    }
}

/// What the tests of this fixture call a read of an account is one, and nothing else is.
#[test]
fn the_fixture_counts_what_is_read_of_an_account() {
    let alice = user(1);
    let chain = WatchedChain {
        kv: MemKv::new(),
        reads: Arc::default(),
    };
    let reads = Arc::clone(&chain.reads);
    let store = MomentumStore::new(None, Arc::new(chain));
    let count = |read: &dyn Fn()| {
        read();
        std::mem::take(&mut *reads.lock()).len()
    };
    // The key of this momentum ends like the one of an identifier.
    assert_eq!(count(&|| drop(store.get_momentum_by_height(256))), 0);
    assert_eq!(count(&|| drop(store.identifier())), 0);
    let spork = &ProtocolParams::default().spork_ids.dynamic_plasma;
    assert_eq!(count(&|| drop(store.is_spork_active(spork))), 0);

    let account = store.account_store(alice);
    assert_eq!(count(&|| drop(account.identifier())), 1);
    assert_eq!(count(&|| drop(account.by_height(1))), 1);
    assert_eq!(count(&|| drop(account.is_received(Hash::ZERO))), 1);
    assert_eq!(count(&|| drop(account.get_balance_map())), 1);
}

/// A chain of which only the identifier of the frontier can be read.
struct OnlyTheFrontier(MemKv);

impl KvRead for OnlyTheFrontier {
    fn get(&self, key: &[u8]) -> Result<Option<Vec<u8>>, KvError> {
        if key != FRONTIER_IDENTIFIER_KEY {
            return Err(KvError::Closed);
        }
        self.0.get(key)
    }

    fn iter_prefix<'a>(&'a self, _: &[u8]) -> Result<KvIter<'a>, KvError> {
        Err(KvError::Closed)
    }
}

impl LedgerStable {
    fn confirm(&self, block: &AccountBlock) {
        let mut accounts = self.accounts.lock();
        let mut kv = accounts
            .get(&block.address)
            .map_or_else(MemKv::new, |kv| kv.as_ref().clone());
        write_frontier_entry(&mut kv, block.identifier(), &block.serialize().unwrap()).unwrap();
        accounts.insert(block.address, Arc::new(kv));
    }

    fn copy_accounts_to(&self, chain: &mut MemKv) {
        for (&address, account) in self.accounts.lock().iter() {
            let mut copy = PrefixedKv::new(&mut *chain, get_account_store_prefix(address));
            for entry in account.iter_prefix(&[]).unwrap() {
                let (key, value) = entry.unwrap();
                copy.put(&key, &value).unwrap();
            }
        }
    }
}

impl Stable for LedgerStable {
    fn get_stable_account_kv(&self, address: Address) -> Arc<dyn KvRead + Send + Sync> {
        let kv = self.accounts.lock().get(&address).cloned();
        Arc::new(WatchedKv {
            kv: kv.unwrap_or_default(),
            readable: Arc::clone(&self.readable),
            reads: Arc::clone(&self.account_reads),
        })
    }

    fn get_frontier_momentum_store(&self) -> Option<MomentumStore<Arc<dyn KvRead + Send + Sync>>> {
        assert!(!self.panics.load(Ordering::SeqCst), "unreadable chain");
        self.views.fetch_add(1, Ordering::SeqCst);
        if !self.readable.load(Ordering::SeqCst) {
            return None;
        }
        let mut store = MomentumStore::with_params(None, MemKv::new(), Arc::clone(&self.params));
        for m in self.momentums.lock().iter() {
            store
                .set_frontier(m.momentum.identifier(), &m.momentum.serialize().unwrap())
                .unwrap();
            for header in m.momentum.content.iter() {
                store
                    .set_block_confirmation_height(header.hash_height.hash, m.momentum.height)
                    .unwrap();
            }
        }
        for &(address, hash) in self.received.lock().iter() {
            store
                .account_store_mut(address)
                .mark_as_received(hash)
                .unwrap();
        }
        let spork = Spork {
            id: self.params.spork_ids.dynamic_plasma.spork_id,
            name: "dp".into(),
            description: "dp".into(),
            activated: true,
            enforcement_height: self.dynamic_plasma_from,
        };
        spork
            .save(&mut store.account_storage_mut(SPORK_CONTRACT))
            .unwrap();
        let mut kv = store.into_inner();
        self.copy_accounts_to(&mut kv);
        let kv: Arc<dyn KvRead + Send + Sync> = if self.only_the_frontier.load(Ordering::SeqCst) {
            Arc::new(OnlyTheFrontier(kv))
        } else {
            let reads = Arc::clone(&self.account_reads);
            Arc::new(WatchedChain { kv, reads })
        };
        Some(MomentumStore::with_params(
            None,
            kv,
            Arc::clone(&self.params),
        ))
    }
}

pub(super) struct Fixture {
    stable: Arc<LedgerStable>,
    pub(super) pool: Arc<AccountPool>,
}

impl Fixture {
    /// A pool over a chain of one genesis momentum, with Dynamic Plasma enforced from
    /// `dynamic_plasma_from`.
    pub(super) fn new(params: ProtocolParams, dynamic_plasma_from: u64) -> Self {
        let params = Arc::new(params);
        let stable = Arc::new(LedgerStable {
            params: Arc::clone(&params),
            dynamic_plasma_from,
            momentums: Mutex::new(Vec::new()),
            accounts: Mutex::new(HashMap::new()),
            received: Mutex::new(HashSet::new()),
            readable: Arc::new(AtomicBool::new(true)),
            only_the_frontier: AtomicBool::new(false),
            panics: AtomicBool::new(false),
            views: AtomicUsize::new(0),
            account_reads: Arc::default(),
        });
        let pool = new_account_pool_with_params(Arc::clone(&stable) as Arc<dyn Stable>, params);
        let f = Self { stable, pool };
        f.commit(&[]);
        f
    }

    fn height(&self) -> u64 {
        self.stable.momentums.lock().len() as u64
    }

    pub(super) fn frontier(&self) -> HashHeight {
        let momentums = self.stable.momentums.lock();
        momentums.last().unwrap().momentum.identifier()
    }

    pub(super) fn set_readable(&self, readable: bool) {
        self.stable.readable.store(readable, Ordering::SeqCst);
    }

    pub(super) fn panic_on_read(&self) {
        self.stable.panics.store(true, Ordering::SeqCst);
    }

    /// The highest lock held by the reader at each read of an account's confirmed state since the
    /// last call.
    pub(super) fn take_account_reads(&self) -> Vec<Option<u8>> {
        std::mem::take(&mut *self.stable.account_reads.lock())
    }

    /// The confirmed accounts as they are now, for a reader that keeps them.
    pub(super) fn pin(&self) -> MomentumStore<Arc<dyn KvRead + Send + Sync>> {
        let mut pinned = MemKv::new();
        self.stable.copy_accounts_to(&mut pinned);
        let kv = Arc::new(WatchedKv {
            kv: Arc::new(pinned),
            readable: Arc::new(AtomicBool::new(true)),
            reads: Arc::clone(&self.stable.account_reads),
        });
        MomentumStore::with_params(None, kv, Arc::clone(&self.stable.params))
    }

    pub(super) fn mark_received(&self, contract: Address, send: Hash) {
        self.stable.received.lock().insert((contract, send));
    }

    /// Removes the momentums above `height`.
    pub(super) fn roll_back_to(&self, height: u64) {
        while self.height() > height {
            let removed = self.stable.momentums.lock().pop().unwrap();
            self.stable.accounts.lock().clear();
            for momentum in self.stable.momentums.lock().iter() {
                for block in &momentum.account_blocks {
                    self.stable.confirm(block);
                }
            }
            self.pool.delete_momentum(&removed);
        }
    }

    /// Commits the next momentum at the floor price (1000, 1000). A momentum's hash depends on
    /// its prices here, but not on its blocks.
    pub(super) fn commit(&self, blocks: &[&AccountBlock]) {
        self.commit_priced(blocks, 1000, 1000);
    }

    pub(super) fn commit_priced(
        &self,
        blocks: &[&AccountBlock],
        fusion_price: u64,
        work_price: u64,
    ) {
        let detailed = self.commit_unannounced(blocks, fusion_price, work_price);
        self.pool.insert_momentum(&detailed);
    }

    /// Commits `blocks`, and `lost` that lost their places to them: the momentum lists those too,
    /// but the store has no block of theirs any more.
    pub(super) fn commit_with_lost(&self, blocks: &[&AccountBlock], lost: &[&AccountBlock]) {
        let detailed = self.commit_listed(blocks, lost, 1000, 1000);
        self.pool.insert_momentum(&detailed);
    }

    /// Commits the next momentum, of which the pool is yet to hear.
    fn commit_unannounced(
        &self,
        blocks: &[&AccountBlock],
        fusion_price: u64,
        work_price: u64,
    ) -> DetailedMomentum {
        self.commit_listed(blocks, &[], fusion_price, work_price)
    }

    fn commit_listed(
        &self,
        blocks: &[&AccountBlock],
        lost: &[&AccountBlock],
        fusion_price: u64,
        work_price: u64,
    ) -> DetailedMomentum {
        let (height, previous_hash) = {
            let momentums = self.stable.momentums.lock();
            (
                momentums.len() as u64 + 1,
                momentums.last().map_or(Hash::ZERO, |m| m.momentum.hash),
            )
        };
        let mut momentum = Momentum {
            version: if height == 1 {
                1
            } else {
                DYNAMIC_PLASMA_MOMENTUM_VERSION
            },
            chain_identifier: 1,
            height,
            previous_hash,
            timestamp_unix: 1_700_000_000 + height * 10,
            next_fusion_price: fusion_price,
            next_work_price: work_price,
            ..Default::default()
        };
        momentum.hash = momentum.compute_hash();
        let listed = blocks.iter().chain(lost).map(|block| block.header());
        momentum.content = MomentumContent(listed.collect());
        for block in blocks {
            self.stable.confirm(block);
        }
        let detailed =
            DetailedMomentum::new(momentum, blocks.iter().map(|b| (*b).copy()).collect());
        self.stable.momentums.lock().push(detailed.clone());
        detailed
    }

    /// Confirms `block` in the store, where the pool doesn't hear of it.
    pub(super) fn confirm_unnoticed(&self, block: &AccountBlock) {
        self.stable.confirm(block);
    }

    pub(super) fn commit_empty_to(&self, height: u64) {
        while self.height() < height {
            self.commit(&[]);
        }
    }

    pub(super) fn add(&self, block: &AccountBlock) -> Result<(), String> {
        self.add_with(block, PriceGrace::Strict)
    }

    fn add_with(&self, block: &AccountBlock, grace: PriceGrace) -> Result<(), String> {
        let guard = InsertGuard::standalone("test");
        self.pool
            .add_account_block_transaction_with_grace(&guard, tx(block), grace)
            .map_err(|err| err.to_string())
    }

    fn store(&self) -> MomentumStore<Arc<dyn KvRead + Send + Sync>> {
        self.stable.get_frontier_momentum_store().unwrap()
    }

    fn screen(&self, block: &AccountBlock) -> Result<(), String> {
        self.screen_on(&self.store(), block)
    }

    /// Screens `block` as a sender that still reads the chain as in `store`.
    fn screen_on<S: KvRead>(
        &self,
        store: &MomentumStore<S>,
        block: &AccountBlock,
    ) -> Result<(), String> {
        let screened = self.pool.screen_gossiped(store, block);
        screened.map_err(|e| e.to_string())
    }

    pub(super) fn add_with_ticket(
        &self,
        block: &AccountBlock,
        ticket: AdmissionTicket,
    ) -> Result<(), String> {
        let guard = InsertGuard::standalone("test");
        self.pool
            .add_account_block_transaction_with_ticket(
                &guard,
                ticket,
                tx(block),
                PriceGrace::Strict,
            )
            .map_err(|err| err.to_string())
    }

    pub(super) fn force_add(&self, block: &AccountBlock) -> Result<(), String> {
        let guard = InsertGuard::standalone("test");
        self.pool
            .force_add_account_block_transaction(&guard, tx(block))
            .map_err(|err| err.to_string())
    }

    pub(super) fn pending(&self, address: Address) -> Vec<HashHeight> {
        self.pool
            .get_uncommitted_account_blocks_by_address(address)
            .iter()
            .map(AccountBlock::identifier)
            .collect()
    }
}

fn tx(block: &AccountBlock) -> AccountBlockTransaction {
    AccountBlockTransaction::new(block.copy(), Patch::new())
}

pub(super) fn user(n: u16) -> Address {
    let mut a = [0u8; 20];
    a[1] = 0x77;
    a[18..].copy_from_slice(&n.to_be_bytes());
    Address(a)
}

pub(super) fn hash_of(n: u64) -> Hash {
    let mut h = [0u8; 32];
    h[..8].copy_from_slice(&n.to_be_bytes());
    Hash(h)
}

fn after(previous: Option<&AccountBlock>) -> (u64, Hash) {
    previous.map_or((1, Hash::ZERO), |p| (p.height + 1, p.hash))
}

/// A user send of 21,000 base plasma paying `fused` plasma; `tag` tells equal sends apart.
pub(super) fn send(
    address: Address,
    previous: Option<&AccountBlock>,
    fused: u64,
    tag: u64,
) -> AccountBlock {
    priced_send(address, previous, fused, 0, tag)
}

fn priced_send(
    address: Address,
    previous: Option<&AccountBlock>,
    fused: u64,
    work: u64,
    tag: u64,
) -> AccountBlock {
    let (height, previous_hash) = after(previous);
    let mut block = AccountBlock {
        version: 1,
        chain_identifier: 1,
        block_type: BLOCK_TYPE_USER_SEND,
        address,
        height,
        previous_hash,
        data: tag.to_be_bytes().to_vec(),
        fused_plasma: fused,
        difficulty: get_difficulty_for_plasma(work).unwrap(),
        base_plasma: 21_000,
        total_plasma: fused + work,
        ..Default::default()
    };
    block.hash = block.compute_hash();
    block
}

/// An embedded-contract receive that changed state (`changes_hash != 0`).
pub(super) fn contract_receive(
    address: Address,
    previous: Option<&AccountBlock>,
    tag: u64,
) -> AccountBlock {
    let (height, previous_hash) = after(previous);
    let mut block = AccountBlock {
        version: 1,
        chain_identifier: 1,
        block_type: BLOCK_TYPE_CONTRACT_RECEIVE,
        address,
        height,
        previous_hash,
        from_block_hash: hash_of(tag),
        changes_hash: hash_of(tag ^ 0xaa00),
        ..Default::default()
    };
    block.hash = block.compute_hash();
    block
}

fn with_smaller_hash_first(a: AccountBlock, b: AccountBlock) -> (AccountBlock, AccountBlock) {
    if a.hash.bytes() < b.hash.bytes() {
        (a, b)
    } else {
        (b, a)
    }
}

const TOO_SMALL: &str = "block price is too small";
const WORSE: &str = "block has a worse price";
const LOST_TIE: &str = "chain: competing block lost uncommitted fork tie-break";
const FULL: &str = "chain: account uncommitted pool limit reached";
const DUPLICATE: &str = "chain: identical account block already in pool";
const GAP: &str = "chain: uncommitted block does not link to account chain";
const CONFIRMED: &str = "chain: block height is already confirmed";
const IMMUTABLE: &str = "chain: embedded block with non-zero changes hash cannot be replaced";

// Port of TestAccountPoolPriceGraceAdmissionAndForkPriority (cases 1, 2 and 4).
#[test]
fn append_below_the_frontier_price_needs_the_parent_grace() {
    let f = Fixture::new(ProtocolParams::default(), 0);
    f.commit_priced(&[], 1194, 1000);
    f.commit_priced(&[], 1240, 1000);
    let alice = user(101);

    // 25,074 fused plasma pays exactly the parent's 1194, not the frontier's 1240 (26,040).
    let at_parent_price = send(alice, None, 25_074, 1);
    assert_eq!(f.add(&at_parent_price), Err(TOO_SMALL.into()));
    assert_eq!(f.pool.pooled_address_count(), 0);

    let below_both = send(alice, None, 25_073, 2);
    assert_eq!(
        f.add_with(&below_both, PriceGrace::ParentMomentum),
        Err(TOO_SMALL.into())
    );
    assert_eq!(f.pool.pooled_address_count(), 0);

    f.add_with(&at_parent_price, PriceGrace::ParentMomentum)
        .unwrap();
    assert_eq!(f.pending(alice), vec![at_parent_price.identifier()]);

    // A block of a momentum is never refused for its price.
    f.force_add(&send(user(102), None, 1, 3)).unwrap();
}

// Port of TestAccountPoolPriceGraceAdmissionAndForkPriority (case 3): the two price pairs are
// checked as pairs, never component by component.
#[test]
fn parent_grace_does_not_mix_prices_of_two_momentums() {
    let f = Fixture::new(ProtocolParams::default(), 0);
    f.commit_priced(&[], 1194, 1100);
    f.commit_priced(&[], 1240, 1000);

    let mixed = priced_send(user(1), None, 12_537, 10_500, 3);
    assert_eq!(
        f.add_with(&mixed, PriceGrace::ParentMomentum),
        Err(TOO_SMALL.into())
    );
}

// Port of TestAccountPoolPriceGraceAdmissionAndForkPriority (case 5).
#[test]
fn competing_block_is_priced_at_the_frontier_even_with_grace() {
    let f = Fixture::new(ProtocolParams::default(), 0);
    f.commit_priced(&[], 1000, 2000);
    f.commit_priced(&[], 2000, 1000);
    let carol = user(103);

    f.add(&priced_send(carol, None, 0, 30_000, 10)).unwrap();
    // Worth 90M against 30M at the parent's prices, but 45M against 60M at the frontier's.
    let fused = send(carol, None, 45_000, 11);
    assert_eq!(
        f.add_with(&fused, PriceGrace::ParentMomentum),
        Err(WORSE.into())
    );
}

// Port of TestAccountPoolAdmissionFrontierBindsGraceAndCase2TTLReset (part 1).
#[test]
fn parent_grace_reaches_back_one_momentum_only() {
    let f = Fixture::new(ProtocolParams::default(), 0);
    f.commit_priced(&[], 1000, 1000);
    f.commit_priced(&[], 1100, 1000);
    f.commit_priced(&[], 1210, 1000);

    assert_eq!(
        f.add_with(&send(user(1), None, 21_000, 1), PriceGrace::ParentMomentum),
        Err(TOO_SMALL.into())
    );
    f.add_with(&send(user(1), None, 23_100, 2), PriceGrace::ParentMomentum)
        .unwrap();
}

/// go-zenon-v1 `admitAccountBlockWithPreverified`: a gossiped block that cannot pay the price is
/// refused without a look at anything else of it.
#[test]
fn gossip_is_refused_for_its_price_before_it_is_checked() {
    let f = Fixture::new(ProtocolParams::default(), 0);
    f.commit_priced(&[], 1194, 1000);
    f.commit_priced(&[], 1240, 1000);
    let of = |address, fused| AccountBlock {
        // What the sender claims here is not what counts.
        base_plasma: 1,
        data: Vec::new(),
        ..send(address, None, fused, 1)
    };
    let (alice, bob) = (user(1), user(2));

    assert_eq!(f.screen(&of(alice, 25_073)), Err(TOO_SMALL.into()));
    f.screen(&of(alice, 25_074)).unwrap();
    let with_data = AccountBlock {
        data: vec![0; 10],
        ..of(alice, 25_074)
    };
    assert_eq!(f.screen(&with_data), Err(TOO_SMALL.into()));

    // It may take the place of a pending block, and the price says nothing about contracts.
    f.add(&send(alice, None, 30_000, 2)).unwrap();
    f.screen(&of(alice, 0)).unwrap();
    assert_eq!(f.screen(&of(bob, 0)), Err(TOO_SMALL.into()));
    f.screen(&of(TOKEN_CONTRACT, 0)).unwrap();
}

#[test]
fn gossip_is_not_screened_by_price_before_dynamic_plasma() {
    let f = Fixture::new(ProtocolParams::default(), 100);
    f.commit(&[]);
    f.screen(&send(user(1), None, 0, 1)).unwrap();
}

#[test]
fn gossip_that_is_pending_already_is_refused() {
    let f = Fixture::new(ProtocolParams::default(), 0);
    let pending = send(user(1), None, 30_000, 1);
    let rival = send(user(1), None, 30_000, 2);
    f.add(&pending).unwrap();
    assert_eq!(f.screen(&pending), Err(DUPLICATE.into()));
    f.screen(&rival).unwrap();

    // A copy of a contract's block without the forged plasma takes the forged one's place.
    let canonical = contract_receive(TOKEN_CONTRACT, None, 0x61);
    let mut forged = canonical.copy();
    forged.base_plasma = 21_000;
    f.add(&forged).unwrap();
    assert_eq!(f.screen(&forged), Err(DUPLICATE.into()));
    f.screen(&canonical).unwrap();
    f.add(&canonical).unwrap();
    assert_eq!(f.screen(&canonical), Err(DUPLICATE.into()));
}

/// A new momentum can be read before the pool hears of it, and a block may still be checked on the
/// one before. The price and that of the parent are those of the frontier it is checked on.
#[test]
fn gossip_is_priced_at_the_frontier_it_is_checked_on() {
    let f = Fixture::new(ProtocolParams::default(), 0);
    f.commit_priced(&[], 1000, 1000);
    f.commit_priced(&[], 1200, 1000);
    let paying = |price: u64| AccountBlock {
        data: Vec::new(),
        ..send(user(1), None, 21 * price, 1)
    };
    let before = f.store();
    let announced = f.commit_unannounced(&[], 1140, 1000);
    let after = f.store();
    let check = || {
        f.screen_on(&before, &paying(1000)).unwrap();
        assert_eq!(f.screen_on(&before, &paying(999)), Err(TOO_SMALL.into()));
        f.screen_on(&after, &paying(1140)).unwrap();
        assert_eq!(f.screen_on(&after, &paying(1139)), Err(TOO_SMALL.into()));
    };
    check();
    f.pool.insert_momentum(&announced);
    check();
}

/// Blocks that pay too little cost their sender nothing, so they must not make this node read two
/// momentums each.
#[test]
fn prices_of_the_parent_are_read_once_per_momentum() {
    let f = Fixture::new(ProtocolParams::default(), 0);
    f.commit_priced(&[], 1000, 1000);
    f.commit_priced(&[], 1194, 1000);
    let too_cheap = send(user(1), None, 1, 1);
    let views = || f.stable.views.load(Ordering::SeqCst);

    // A store that knows its frontier, but has no momentums to read.
    let mut frontier = MemKv::new();
    write_frontier_entry(&mut frontier, f.frontier(), &[]).unwrap();
    let frontier = MomentumStore::with_params(None, frontier, Arc::default());
    let before = views();
    for _ in 0..5 {
        let screened = f.screen_on(&frontier, &too_cheap);
        assert_eq!(screened, Err(TOO_SMALL.into()));
    }
    assert_eq!(views(), before);

    // Pays 1000, which is too little for the parent of the next momentum.
    let at_1000 = AccountBlock {
        data: Vec::new(),
        ..send(user(1), None, 21_000, 1)
    };
    f.screen(&at_1000).unwrap();
    f.commit_priced(&[], 1300, 1000);
    assert_eq!(f.screen(&at_1000), Err(TOO_SMALL.into()));
    f.roll_back_to(3);
    f.screen(&at_1000).unwrap();
}

/// Prices that could not be read are not those of that momentum: they are read again for the next
/// block, instead of taking every block until the next momentum.
#[test]
fn prices_that_could_not_be_read_are_read_again() {
    let f = Fixture::new(ProtocolParams::default(), 0);
    f.commit_priced(&[], 1000, 1000);
    f.stable.only_the_frontier.store(true, Ordering::SeqCst);
    f.commit_priced(&[], 1000, 1000);
    f.stable.only_the_frontier.store(false, Ordering::SeqCst);
    let too_cheap = send(user(1), None, 1, 1);
    assert_eq!(f.screen(&too_cheap), Err(TOO_SMALL.into()));
}

#[test]
fn price_is_not_checked_before_dynamic_plasma() {
    let f = Fixture::new(ProtocolParams::default(), 100);
    f.commit_priced(&[], 5000, 5000);
    f.add(&send(user(1), None, 1, 1)).unwrap();
}

// Port of TestAccountPoolUncommittedUserBlockTTLEvictionAndProgress.
#[test]
fn stalled_user_chain_expires_and_progress_rearms_the_clock() {
    let params = ProtocolParams::default().with_uncommitted_pool_limits(100, 100, 10);
    let f = Fixture::new(params, 0);
    f.commit_empty_to(5);
    let (alice, carol) = (user(201), user(202));
    let a1 = send(alice, None, 21_000, 1);
    let a2 = send(alice, Some(&a1), 21_000, 2);
    let c1 = send(carol, None, 21_000, 3);
    let c2 = send(carol, Some(&c1), 21_000, 4);
    let embedded = contract_receive(PLASMA_CONTRACT, None, 0xaa);
    for block in [&a1, &a2, &c1, &c2, &embedded] {
        f.add(block).unwrap();
    }

    // Height 10 confirms carol's first block, so her clock restarts there.
    f.commit_empty_to(9);
    f.commit(&[&c1]);
    f.commit_empty_to(14);
    assert_eq!(f.pending(alice), vec![a1.identifier(), a2.identifier()]);

    // Admitted at 5, never confirmed: gone at 5 + 10.
    f.commit_empty_to(15);
    assert_eq!(f.pending(alice), vec![]);
    assert_eq!(f.pending(carol), vec![c2.identifier()]);

    f.commit_empty_to(19);
    assert_eq!(f.pending(carol), vec![c2.identifier()]);
    f.commit_empty_to(20);
    assert_eq!(f.pending(carol), vec![]);

    f.commit_empty_to(60);
    assert_eq!(f.pending(PLASMA_CONTRACT), vec![embedded.identifier()]);
    assert_eq!(f.pool.uncommitted_count(), 1);
}

// Port of TestMomentumPoolAutomaticUncommittedTTLEviction (phases 1 and 2).
#[test]
fn expiry_starts_with_dynamic_plasma() {
    let params = ProtocolParams::default().with_uncommitted_pool_limits(100, 100, 4);
    let f = Fixture::new(params, 10);
    f.commit_empty_to(2);
    let a1 = send(user(211), None, 21_000, 1);
    f.add(&a1).unwrap();
    f.commit_empty_to(9);
    assert_eq!(f.pending(user(211)), vec![a1.identifier()]);
    f.commit_empty_to(10);
    assert_eq!(f.pending(user(211)), vec![]);
}

#[test]
fn zero_ttl_disables_expiry() {
    let params = ProtocolParams::default().with_uncommitted_pool_limits(100, 100, 0);
    let f = Fixture::new(params, 0);
    let a1 = send(user(1), None, 21_000, 1);
    f.add(&a1).unwrap();
    f.commit_empty_to(500);
    assert_eq!(f.pending(user(1)), vec![a1.identifier()]);
}

// Port of TestAccountPoolCase2UnderpricedHeadReplacementDoesNotExtendTTL.
#[test]
fn underpriced_head_replacement_does_not_extend_the_ttl() {
    let params = ProtocolParams::default().with_uncommitted_pool_limits(100, 100, 10);
    let f = Fixture::new(params, 0);
    f.commit_empty_to(5);
    let (alice, carol) = (user(221), user(222));
    let (smaller, larger) =
        with_smaller_hash_first(send(alice, None, 21_000, 1), send(alice, None, 21_000, 2));
    f.add(&larger).unwrap();
    f.add(&send(carol, None, 21_000, 1)).unwrap();

    while f.height() < 10 {
        f.commit_priced(&[], 1200, 1000);
    }
    // Wins by the smaller hash but does not pay the frontier price: the clock keeps running.
    f.add(&smaller).unwrap();
    assert_eq!(f.pending(alice), vec![smaller.identifier()]);
    // Pays the frontier price: the clock restarts at 10.
    let valid = send(carol, None, 25_200, 2);
    f.add(&valid).unwrap();

    while f.height() < 15 {
        f.commit_priced(&[], 1200, 1000);
    }
    assert_eq!(f.pending(alice), vec![]);
    assert_eq!(f.pending(carol), vec![valid.identifier()]);
    while f.height() < 20 {
        assert_eq!(f.pending(carol), vec![valid.identifier()]);
        f.commit_priced(&[], 1200, 1000);
    }
    assert_eq!(f.pending(carol), vec![]);
}

// Port of TestAccountPoolGlobalBoundsDynamicPlasmaPriceGateAndEmbeddedCanonicalize (part 1).
#[test]
fn full_pool_drops_the_oldest_user_account() {
    let params = ProtocolParams::default().with_uncommitted_pool_limits(3, 4, 0);
    let f = Fixture::new(params, 0);
    let embedded = contract_receive(PLASMA_CONTRACT, None, 0x11);
    let (u1, u2, u3) = (user(1), user(2), user(3));
    let u1b1 = send(u1, None, 21_000, 1);
    let u1b2 = send(u1, Some(&u1b1), 21_000, 2);
    let u2b1 = send(u2, None, 21_000, 3);
    for block in [&embedded, &u1b1, &u1b2, &u2b1] {
        f.add(block).unwrap();
    }

    let u3b1 = send(u3, None, 21_000, 4);
    f.add(&u3b1).unwrap();
    assert_eq!(f.pending(u1), vec![]);
    assert_eq!(f.pending(u2), vec![u2b1.identifier()]);
    assert_eq!(f.pending(u3), vec![u3b1.identifier()]);
    assert_eq!(f.pending(PLASMA_CONTRACT), vec![embedded.identifier()]);
    assert_eq!(f.pool.pooled_address_count(), 3);
    assert_eq!(f.pool.uncommitted_count(), 3);
}

/// The age of an account is when it entered the pool, whatever happened to it since.
#[test]
fn eviction_order_survives_commits_and_restores() {
    let params = ProtocolParams::default().with_uncommitted_pool_limits(3, 100, 0);
    let f = Fixture::new(params, 0);
    let (u1, u2, u3) = (user(1), user(2), user(3));
    let u1b1 = send(u1, None, 21_000, 1);
    let u1b2 = send(u1, Some(&u1b1), 21_000, 2);
    for block in [
        &u1b1,
        &send(u2, None, 21_000, 3),
        &send(u3, None, 21_000, 4),
        &u1b2,
    ] {
        f.add(block).unwrap();
    }
    f.commit(&[&u1b1]);
    let guard = InsertGuard::standalone("test");
    let snapshot = f.pool.snapshot_uncommitted(&guard, &[u1]);
    let mut other = u1b2.copy();
    other.signature = vec![1; 64];
    f.force_add(&other).unwrap();
    f.pool.restore_uncommitted(&guard, Some(snapshot)).unwrap();

    for (n, oldest) in [(4, u1), (5, u2), (6, u3)] {
        assert_ne!(f.pending(oldest), vec![]);
        f.add(&send(user(n), None, 21_000, 9)).unwrap();
        assert_eq!(f.pending(oldest), vec![]);
        assert_eq!(f.pool.pooled_address_count(), 3);
    }
}

/// What is confirmed by the time a block comes takes no room any more, also if the pool has not
/// heard of it, and the rest of the account waits from then on.
#[test]
fn blocks_that_were_just_confirmed_take_no_room() {
    let params = ProtocolParams::default().with_uncommitted_pool_limits(10, 3, 10);
    let f = Fixture::new(params, 0);
    f.commit_empty_to(5);
    let (alice, bob) = (user(1), user(2));
    let b1 = send(bob, None, 21_000, 1);
    let a1 = send(alice, None, 21_000, 2);
    let a2 = send(alice, Some(&a1), 21_000, 3);
    for block in [&b1, &a1, &a2] {
        f.add(block).unwrap();
    }
    f.commit_empty_to(8);

    f.confirm_unnoticed(&a1);
    let a3 = send(alice, Some(&a2), 21_000, 4);
    f.add(&a3).unwrap();
    assert_eq!(f.pending(bob), [b1.identifier()]);
    assert_eq!(f.pool.uncommitted_count(), 3);

    f.commit_empty_to(17);
    assert_eq!(f.pending(bob), []);
    assert_eq!(f.pending(alice), [a2.identifier(), a3.identifier()]);
    f.commit_empty_to(18);
    assert_eq!(f.pending(alice), []);
}

/// Appending to an account already in the pool never drops that account's own blocks, and a
/// refused block leaves the pool as it was.
#[test]
fn eviction_skips_the_incoming_account_and_is_all_or_nothing() {
    let params = ProtocolParams::default().with_uncommitted_pool_limits(10, 3, 0);
    let f = Fixture::new(params, 0);
    let contract_1 = contract_receive(PLASMA_CONTRACT, None, 1);
    let contract_2 = contract_receive(PILLAR_CONTRACT, None, 2);
    let u1b1 = send(user(1), None, 21_000, 1);
    let u1b2 = send(user(1), Some(&u1b1), 21_000, 2);
    for block in [&contract_1, &contract_2, &u1b1] {
        f.add(block).unwrap();
    }

    assert_eq!(f.add(&u1b2), Err(FULL.into()));
    assert_eq!(f.pending(user(1)), vec![u1b1.identifier()]);
    assert_eq!(f.pool.uncommitted_count(), 3);

    // Contract blocks and blocks of a momentum are never refused for lack of room.
    f.force_add(&u1b2).unwrap();
    f.add(&contract_receive(TOKEN_CONTRACT, None, 3)).unwrap();
    assert_eq!(f.pool.uncommitted_count(), 5);
}

// Port of TestAccountPoolDepthCap500AndExemptions.
#[test]
fn account_depth_cap_spares_momentum_and_contract_blocks() {
    let params = ProtocolParams::default().with_momentum_block_limits(100, 5);
    let f = Fixture::new(params, 0);
    let alice = user(1);
    let mut chain: Vec<AccountBlock> = Vec::new();
    for tag in 0..5 {
        let block = send(alice, chain.last(), 21_000, tag);
        f.add(&block).unwrap();
        chain.push(block);
    }
    let sixth = send(alice, chain.last(), 21_000, 6);
    assert_eq!(f.add(&sixth), Err(FULL.into()));
    f.force_add(&sixth).unwrap();
    assert_eq!(f.pending(alice).len(), 6);

    let mut contract: Option<AccountBlock> = None;
    for tag in 0..8 {
        let block = contract_receive(PLASMA_CONTRACT, contract.as_ref(), tag);
        f.add(&block).unwrap();
        contract = Some(block);
    }
    assert_eq!(f.pending(PLASMA_CONTRACT).len(), 8);
}

// Port of TestAccountPoolForkPriorityAndSmallerHashTieBreak (user part), under both regimes.
#[test]
fn fork_priority_errors_match_v1() {
    for dynamic_plasma_from in [0, 1_000] {
        let f = Fixture::new(ProtocolParams::default(), dynamic_plasma_from);
        f.commit(&[]);
        let alice = user(1);
        let b1 = send(alice, None, 21_000, 1);
        f.add(&b1).unwrap();
        f.add(&send(alice, Some(&b1), 21_000, 2)).unwrap();

        assert_eq!(f.add(&send(alice, None, 10_000, 3)), Err(WORSE.into()));

        let (smaller, larger) =
            with_smaller_hash_first(send(alice, None, 42_000, 10), send(alice, None, 42_000, 11));
        f.add(&larger).unwrap();
        assert_eq!(f.pending(alice), vec![larger.identifier()]);
        f.add(&smaller).unwrap();
        assert_eq!(f.pending(alice), vec![smaller.identifier()]);
        assert_eq!(f.add(&larger), Err(LOST_TIE.into()));
        assert_eq!(f.add(&smaller), Err(DUPLICATE.into()));
    }
}

// Port of TestAccountPoolForkPriorityAndSmallerHashTieBreak (embedded part).
#[test]
fn pending_contract_block_with_changes_is_never_replaced() {
    let f = Fixture::new(ProtocolParams::default(), 0);
    let pending = contract_receive(PLASMA_CONTRACT, None, 0x44);
    f.add(&pending).unwrap();
    for tag in 0..16 {
        let mut rival = contract_receive(PLASMA_CONTRACT, None, tag);
        rival.total_plasma = 999_999;
        rival.fused_plasma = 999_999;
        assert_eq!(f.add(&rival), Err(IMMUTABLE.into()));
    }
    assert_eq!(f.pending(PLASMA_CONTRACT), vec![pending.identifier()]);

    // The block a momentum confirms always wins.
    let confirmed = contract_receive(PLASMA_CONTRACT, None, 0x45);
    f.force_add(&confirmed).unwrap();
    assert_eq!(f.pending(PLASMA_CONTRACT), vec![confirmed.identifier()]);

    // Without a state change the ordinary fork rule applies.
    let unchanged = |tag| {
        let mut block = contract_receive(TOKEN_CONTRACT, None, tag);
        block.changes_hash = Hash::ZERO;
        block.hash = block.compute_hash();
        block
    };
    let (smaller, larger) = with_smaller_hash_first(unchanged(0x51), unchanged(0x52));
    f.add(&larger).unwrap();
    f.add(&smaller).unwrap();
    assert_eq!(f.pending(TOKEN_CONTRACT), vec![smaller.identifier()]);
}

// Port of TestAccountPoolGlobalBoundsDynamicPlasmaPriceGateAndEmbeddedCanonicalize (part 3).
#[test]
fn contract_receive_with_forged_plasma_is_corrected_in_place() {
    let f = Fixture::new(ProtocolParams::default(), 0);
    let canonical = contract_receive(TOKEN_CONTRACT, None, 0x61);
    // The plasma fields are not hashed, so the forged copy has the same identifier.
    let mut forged = canonical.copy();
    forged.base_plasma = 21_000;
    forged.total_plasma = 21_000;
    assert_eq!(forged.compute_hash(), canonical.hash);
    let next = contract_receive(TOKEN_CONTRACT, Some(&canonical), 0x62);

    f.add(&forged).unwrap();
    f.add(&next).unwrap();
    f.add(&canonical).unwrap();

    let pending = f
        .pool
        .get_uncommitted_account_blocks_by_address(TOKEN_CONTRACT);
    assert_eq!(pending.len(), 2);
    assert_eq!((pending[0].base_plasma, pending[0].total_plasma), (0, 0));
    assert_eq!(pending[1].hash, next.hash);
    let stored = f
        .pool
        .get_frontier_account_store(TOKEN_CONTRACT)
        .by_height(1)
        .unwrap()
        .unwrap();
    assert_eq!((stored.base_plasma, stored.total_plasma), (0, 0));

    assert_eq!(f.add(&canonical), Err(DUPLICATE.into()));
    assert_eq!(f.add(&forged), Err(DUPLICATE.into()));
}

/// go-zenon-v1 `account_pool.go:1587`: `incoming.BlockType == nom.BlockTypeContractReceive`.
#[test]
fn only_a_contract_receive_is_corrected() {
    let f = Fixture::new(ProtocolParams::default(), 0);
    let mut canonical = contract_receive(TOKEN_CONTRACT, None, 0x61);
    canonical.block_type = BLOCK_TYPE_CONTRACT_SEND;
    canonical.hash = canonical.compute_hash();
    let mut forged = canonical.copy();
    forged.base_plasma = 21_000;
    forged.total_plasma = 21_000;
    assert_eq!(forged.compute_hash(), canonical.hash);

    f.add(&forged).unwrap();
    assert_eq!(f.add(&canonical), Err(DUPLICATE.into()));
    let pending = f
        .pool
        .get_uncommitted_account_blocks_by_address(TOKEN_CONTRACT);
    assert_eq!(pending.len(), 1);
    assert!(pending[0].equal_bytes(&forged));
}

/// go-zenon-v1 `account_pool.go:1605`: `types.IsEmbeddedAddress(addr)`.
#[test]
fn a_changes_hash_does_not_protect_a_users_block() {
    let f = Fixture::new(ProtocolParams::default(), 0);
    let alice = user(1);
    let mut pending = send(alice, None, 21_000, 1);
    pending.changes_hash = hash_of(0xaa);
    let better = send(alice, None, 42_000, 2);
    f.add(&pending).unwrap();
    f.add(&better).unwrap();
    assert_eq!(f.pending(alice), vec![better.identifier()]);
}

/// A correction that comes without state changes leaves those of the block it corrects.
#[test]
fn contract_receive_corrected_without_changes_keeps_its_state() {
    let canonical = contract_receive(TOKEN_CONTRACT, None, 0x61);
    let mut forged = canonical.copy();
    forged.base_plasma = 21_000;
    forged.total_plasma = 21_000;
    let next = contract_receive(TOKEN_CONTRACT, Some(&canonical), 0x62);
    let changes = |key: &[u8]| {
        let mut patch = Patch::new();
        patch.put(key, b"written");
        patch.delete(b"\x04gone");
        Some(patch)
    };
    let pool_after = |transactions: Vec<(&AccountBlock, Option<Patch>)>| {
        let f = Fixture::new(ProtocolParams::default(), 0);
        for (block, changes) in transactions {
            let block = block.copy();
            f.pool
                .add_account_block_transaction(
                    &InsertGuard::standalone("test"),
                    AccountBlockTransaction { block, changes },
                )
                .unwrap();
        }
        f.pool
    };
    let corrected = pool_after(vec![
        (&forged, changes(b"\x03first")),
        (&next, changes(b"\x03next")),
        (&canonical, None),
    ]);
    let undisturbed = pool_after(vec![
        (&canonical, changes(b"\x03first")),
        (&next, changes(b"\x03next")),
    ]);

    // Those of the block above it neither.
    for block in [&canonical, &next] {
        let patch = |pool: &AccountPool| {
            let patch = pool.get_patch(TOKEN_CONTRACT, block.identifier());
            patch.unwrap().dump()
        };
        assert_eq!(patch(&corrected), patch(&undisturbed));
    }
    let store = corrected.get_frontier_account_store(TOKEN_CONTRACT);
    assert_eq!(store.identifier().unwrap(), next.identifier());
}

// Port of TestAccountPoolDuplicateWrongPrevHashAndDescendantAddressCheck, plus the refusals that
// come before it in the admission order.
#[test]
fn structural_refusals_match_v1() {
    let f = Fixture::new(ProtocolParams::default(), 0);
    let alice = user(1);
    let b1 = send(alice, None, 21_000, 1);
    f.add(&b1).unwrap();

    let mut wrong_previous = b1.copy();
    wrong_previous.previous_hash = hash_of(0xde);
    assert_eq!(f.add(&wrong_previous), Err(GAP.into()));
    assert_eq!(f.force_add(&wrong_previous), Err(GAP.into()));
    assert_eq!(f.add(&b1), Err(DUPLICATE.into()));

    let b2 = send(alice, Some(&b1), 21_000, 2);
    let b3 = send(alice, Some(&b2), 21_000, 3);
    assert_eq!(f.add(&b3), Err(GAP.into()));
    assert_eq!(f.force_add(&b3), Err(GAP.into()));

    let mut height_zero = b1.copy();
    height_zero.height = 0;
    assert_eq!(
        f.add(&height_zero),
        Err("chain: block height must be > 0".into())
    );

    let mut foreign = send(TOKEN_CONTRACT, None, 0, 1);
    foreign.block_type = BLOCK_TYPE_CONTRACT_SEND;
    let mut batch = contract_receive(PLASMA_CONTRACT, Some(&foreign), 0x55);
    batch.descendant_blocks = DescendantBlocks(vec![foreign]);
    for refused in [f.add(&batch), f.force_add(&batch)] {
        assert_eq!(
            refused,
            Err("chain: block address does not match account store".into())
        );
    }

    f.commit(&[&b1]);
    // A block at a confirmed height is refused as such, whether or not it is the confirmed one.
    for block in [&b1, &send(alice, None, 84_000, 9)] {
        assert_eq!(f.add(block), Err(CONFIRMED.into()));
        assert_eq!(f.force_add(block), Err(CONFIRMED.into()));
    }
}

fn head_of(block: &AccountBlock) -> UncommittedHeadRef {
    UncommittedHeadRef {
        address: block.address,
        hash: block.hash,
    }
}

// Port of TestAccountPoolRebroadcastAttemptsLifecycleAndSnapshot.
#[test]
fn rebroadcast_record_belongs_to_the_head_and_survives_a_restore() {
    let f = Fixture::new(ProtocolParams::default(), 0);
    f.commit_empty_to(5);
    let alice = user(1);
    let a1 = send(alice, None, 21_000, 1);
    let a2 = send(alice, Some(&a1), 21_000, 2);
    f.add(&a1).unwrap();
    f.commit_empty_to(6);
    f.add(&a2).unwrap();

    for height in [10, 15, 20, 25] {
        f.pool
            .record_uncommitted_head_rebroadcasts(&[head_of(&a1), head_of(&a2)], height, 3);
    }
    let sent = UncommittedHeadPeek {
        address: alice,
        hash: a1.hash,
        height: 1,
        momentum_acknowledged: HashHeight::ZERO,
        fused_plasma: 21_000,
        difficulty: 0,
        base_plasma: 21_000,
        admitted_at_height: 5,
        rebroadcast_last_sent: 25,
        rebroadcast_attempts: 3,
    };
    assert_eq!(f.pool.peek_uncommitted_user_head(alice), Some(sent));

    let guard = InsertGuard::standalone("test");
    let snapshot = f.pool.snapshot_uncommitted(&guard, &[alice]);
    let better = send(alice, None, 42_000, 3);
    f.add(&better).unwrap();
    assert_eq!(
        f.pool.peek_uncommitted_user_head(alice),
        Some(UncommittedHeadPeek {
            hash: better.hash,
            fused_plasma: 42_000,
            admitted_at_height: 6,
            rebroadcast_last_sent: 0,
            rebroadcast_attempts: 0,
            ..sent
        })
    );
    f.pool.restore_uncommitted(&guard, Some(snapshot)).unwrap();
    assert_eq!(f.pool.peek_uncommitted_user_head(alice), Some(sent));

    // The next block has a record of its own.
    f.commit(&[&a1]);
    let next = f.pool.peek_uncommitted_user_head(alice).unwrap();
    assert_eq!(
        (
            next.hash,
            next.admitted_at_height,
            next.rebroadcast_attempts
        ),
        (a2.hash, 6, 0)
    );
}

// Port of TestAccountPoolHasUncommittedBlockDirectOffsetAndGappedFallback, plus the listings.
#[test]
fn pending_blocks_are_found_by_their_batch_head() {
    let f = Fixture::new(ProtocolParams::default(), 0);
    let (alice, bob) = (user(2), user(1));
    let mut blocks: Vec<AccountBlock> = Vec::new();
    for tag in 1..=500 {
        let block = send(alice, blocks.last(), 21_000, tag);
        f.add(&block).unwrap();
        blocks.push(block);
    }
    let has = |address, hash, height| {
        f.pool
            .has_uncommitted_block(address, HashHeight::new(hash, height))
    };
    for block in [&blocks[0], &blocks[249], &blocks[499]] {
        assert!(has(alice, block.hash, block.height));
    }
    assert!(!has(alice, hash_of(0xfe), 500));
    assert!(!has(alice, blocks[499].hash, 501));
    assert!(!has(bob, blocks[0].hash, 1));

    // Contract batches end at heights 3, 5 and 6.
    let mut heads: Vec<AccountBlock> = Vec::new();
    for (descendants, tag) in [(2, 0xc3), (1, 0xc5), (0, 0xc6)] {
        let mut sends: Vec<AccountBlock> = Vec::new();
        for _ in 0..descendants {
            let mut block = contract_receive(PLASMA_CONTRACT, sends.last().or(heads.last()), 0);
            block.block_type = BLOCK_TYPE_CONTRACT_SEND;
            block.hash = block.compute_hash();
            sends.push(block);
        }
        let mut head = contract_receive(PLASMA_CONTRACT, sends.last().or(heads.last()), tag);
        head.descendant_blocks = DescendantBlocks(sends);
        head.hash = head.compute_hash();
        f.force_add(&head).unwrap();
        heads.push(head);
    }
    for head in &heads {
        assert!(has(PLASMA_CONTRACT, head.hash, head.height));
        for descendant in head.descendant_blocks.iter() {
            assert!(!has(PLASMA_CONTRACT, descendant.hash, descendant.height));
        }
    }
    assert!(!has(PLASMA_CONTRACT, heads[1].hash, 4));

    assert!(f.pool.has_uncommitted_blocks(PLASMA_CONTRACT));
    assert!(!f.pool.has_uncommitted_blocks(bob));
    f.add(&send(bob, None, 21_000, 1)).unwrap();
    assert_eq!(
        f.pool.get_all_uncommitted_user_addresses(),
        vec![bob, alice]
    );
    let mut everyone = vec![alice, bob, PLASMA_CONTRACT];
    everyone.sort_unstable();
    assert_eq!(f.pool.get_all_uncommitted_addresses(), everyone);

    let listed = f.pool.snapshot_uncommitted_user_blocks(alice, 2);
    assert_eq!(listed.len(), 2);
    assert_eq!(listed[1].block.identifier(), blocks[1].identifier());
    assert_eq!(listed[1].admitted_at_height, 1);
    // Contract blocks are not rebroadcast, so none of this is offered for them.
    assert!(f
        .pool
        .snapshot_uncommitted_user_blocks(PLASMA_CONTRACT, 2)
        .is_empty());
    assert_eq!(f.pool.peek_uncommitted_user_head(PLASMA_CONTRACT), None);
}

#[test]
fn user_block_presence_ignores_contract_blocks() {
    let f = Fixture::new(ProtocolParams::default(), 0);
    assert!(!f.pool.has_any_uncommitted());
    f.add(&contract_receive(PLASMA_CONTRACT, None, 1)).unwrap();
    assert!(f.pool.has_any_uncommitted());
    assert!(!f.pool.has_any_uncommitted_user_blocks());
    f.add(&send(user(1), None, 21_000, 1)).unwrap();
    assert!(f.pool.has_any_uncommitted_user_blocks());
}

// Whoever publishes a momentum asks this for the rebroadcaster, also while the pool is busy.
#[test]
fn user_block_presence_does_not_wait_for_the_pool() {
    let f = Fixture::new(ProtocolParams::default(), 0);
    f.add(&send(user(1), None, 21_000, 1)).unwrap();
    let busy = f.pool.ap_mu.lock();
    let (answer, answered) = std::sync::mpsc::channel();
    std::thread::scope(|scope| {
        let pool = &f.pool;
        scope.spawn(move || answer.send(pool.has_any_uncommitted_user_blocks()).unwrap());
        let first = answered.recv_timeout(std::time::Duration::from_secs(10));
        drop(busy);
        assert_eq!(first, Ok(true));
    });
}

/// What a random run expects of one account.
#[derive(Clone, Default)]
struct ExpectedAccount {
    blocks: Vec<AccountBlock>,
    head_since: u64,
}

// Port of TestAccountPoolEarliestExpiryAndCountsRandomizedProperty: whatever happens, the
// incremental counters equal a recount and exactly the stalled user accounts expire.
#[test]
fn counters_and_expiry_hold_under_random_operations() {
    const TTL: u64 = 6;
    const ACCOUNTS: usize = 5;
    let config = PropConfig {
        cases: 24,
        ..PropConfig::from_env()
    };
    check_prop_with("account_pool_counters_and_expiry", config, |g| {
        let params = ProtocolParams::default().with_uncommitted_pool_limits(100, 1000, TTL);
        let f = Fixture::new(params, 0);
        f.commit_empty_to(2);
        let address_of = |i: usize| match i {
            0 => PLASMA_CONTRACT,
            i => user(i as u16),
        };
        let mut confirmed: Vec<Option<AccountBlock>> = vec![None; ACCOUNTS];
        let mut expected: Vec<ExpectedAccount> = vec![ExpectedAccount::default(); ACCOUNTS];
        let guard = InsertGuard::standalone("test");
        let everyone: Vec<Address> = (0..ACCOUNTS).map(address_of).collect();

        for tag in 0..60u64 {
            let i = g.range_usize(0..=ACCOUNTS - 1);
            let address = address_of(i);
            let height = f.height();
            let account = &mut expected[i];
            match g.range_u64(0..=99) {
                0..=44 => {
                    let previous = account.blocks.last().or(confirmed[i].as_ref());
                    let block = if i == 0 {
                        contract_receive(address, previous, tag + 1)
                    } else {
                        send(address, previous, 21_000 + g.range_u64(0..=3) * 5_000, tag)
                    };
                    f.add(&block).unwrap();
                    if account.blocks.is_empty() {
                        account.head_since = height;
                    }
                    account.blocks.push(block);
                }
                45..=59 if i != 0 && !account.blocks.is_empty() => {
                    let fused = account.blocks[0].fused_plasma + 10_000;
                    let block = send(address, confirmed[i].as_ref(), fused, tag);
                    f.add(&block).unwrap();
                    *account = ExpectedAccount {
                        blocks: vec![block],
                        head_since: height,
                    };
                }
                60..=69 => {
                    // A failed reorg: anything goes, then the pool is put back.
                    let snapshot = f.pool.snapshot_uncommitted(&guard, &everyone);
                    let previous = account.blocks.last().or(confirmed[i].as_ref());
                    f.force_add(&send(address, previous, 1, tag)).unwrap();
                    f.pool.restore_uncommitted(&guard, Some(snapshot)).unwrap();
                }
                _ => {
                    let n = g.range_usize(0..=account.blocks.len());
                    let confirming: Vec<AccountBlock> = account.blocks.drain(..n).collect();
                    f.commit(&confirming.iter().collect::<Vec<_>>());
                    if let Some(last) = confirming.last() {
                        confirmed[i] = Some(last.copy());
                        account.head_since = height + 1;
                    }
                    for account in &mut expected[1..] {
                        if height + 1 - account.head_since >= TTL {
                            account.blocks.clear();
                        }
                    }
                }
            }

            for (i, account) in expected.iter().enumerate() {
                let want: Vec<HashHeight> = account
                    .blocks
                    .iter()
                    .map(AccountBlock::identifier)
                    .collect();
                prop_assert_eq!(f.pending(address_of(i)), want);
            }
            let total: usize = expected.iter().map(|a| a.blocks.len()).sum();
            prop_assert_eq!(f.pool.uncommitted_count(), total);
            prop_assert_eq!(f.pool.uncommitted_batches.load(Ordering::Acquire), total);
            let of_users = total - expected[0].blocks.len();
            prop_assert_eq!(
                f.pool.uncommitted_user_blocks.load(Ordering::Acquire),
                of_users
            );
            let users: Vec<Address> = (1..ACCOUNTS)
                .filter(|&i| !expected[i].blocks.is_empty())
                .map(address_of)
                .collect();
            prop_assert_eq!(f.pool.get_all_uncommitted_user_addresses(), users);
        }
        Ok(())
    });
}
