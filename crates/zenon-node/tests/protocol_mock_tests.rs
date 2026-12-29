//! Cross-layer protocol mock integration tests ported 1:1 from the 11 deferred Go
//! `protocol/*_test.go` suites:
//! 1. `chain_bridge_insert_test.go`
//! 2. `chain_bridge_bytes_test.go`
//! 3. `chain_bridge_restore_test.go`
//! 4. `chain_bridge_sidechain_test.go`
//! 5. `chain_bridge_rejection_test.go`
//! 6. `chain_bridge_extension_rejection_test.go`
//! 7. `chain_bridge_moved_test.go`
//! 8. `chain_bridge_batch_test.go`
//! 9. `chain_bridge_content_bound_test.go`
//! 10. `download_attribution_test.go`
//! 11. `zz_sec_descendant_gate_test.go`

use std::cell::Cell;
use std::collections::{BTreeMap, HashMap};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Weak};
use std::thread::{self, JoinHandle};
use std::time::{Duration, SystemTime};

use sha2::{Digest, Sha256};
use zenon_abi::abi::AbiValue;
use zenon_abi::constants::{ACCOUNT_BLOCK_BASE_PLASMA, PILLAR_QSR_STAKE_BASE_AMOUNT};
use zenon_abi::definition::{
    ABI_BRIDGE, ABI_PILLARS, ABI_PLASMA, ABI_SPORK, CANCEL_FUSE_METHOD_NAME,
    COLLECT_REWARD_METHOD_NAME, DELEGATE_METHOD_NAME, DEPOSIT_QSR_METHOD_NAME, FUSE_METHOD_NAME,
    MAX_BASE_PLASMA_IN_MOMENTUM_LOWER_LIMIT, REMOVE_TOKEN_PAIR_METHOD_NAME,
    SET_VARIABLES_METHOD_NAME, SPORK_ACTIVATE_METHOD_NAME, SPORK_CREATE_METHOD_NAME,
    UPDATE_WRAP_REQUEST_METHOD_NAME,
};
use zenon_chain::cache::ROLLBACK_CACHE_SIZE;
use zenon_chain::momentum::{MomentumStore, ACCOUNT_STORE_PREFIX};
use zenon_chain::store::{apply_patch, write_frontier_entry};
use zenon_chain::test_hooks::Moment;
use zenon_chain::{
    AdmissionWaitPolicy, Chain, ChainError, ChainTestHooks, Genesis as _, MomentumEventListener,
    PriceGrace,
};
use zenon_common::cancel::CancellationToken;
use zenon_common::errors::fail_if_err;
use zenon_common::logs::SaveLogs;
use zenon_common::math::{WireInt, U256};
use zenon_common::params::{ProtocolParams, SporkKind};
use zenon_common::storage::{KvError, KvIter, KvRead, MemKv};
use zenon_common::sync::Mutex;
use zenon_common::types::{
    Address, Hash, HashHeight, BRIDGE_CONTRACT, PILLAR_CONTRACT, PLASMA_CONTRACT,
    QSR_TOKEN_STANDARD, SPORK_CONTRACT, STAKE_CONTRACT, ZERO_TOKEN_STANDARD, ZNN_TOKEN_STANDARD,
};
use zenon_consensus::{Consensus, ConsensusVerifier};
use zenon_genesis::config::make_embedded_genesis_config;
use zenon_genesis::mock as g;
use zenon_genesis::mock::MockKeyPair as KeyPair;
use zenon_node::mock::{
    new_mock_zenon, new_mock_zenon_with_genesis, new_mock_zenon_with_params, MockZenon,
    MockZenonImpl, SKIP_VM_CHANGES,
};
use zenon_node::zenon::Zenon;
use zenon_nom::{
    AccountBlock, AccountBlockTransaction, DetailedMomentum, Momentum, MomentumContent,
    MomentumTransaction, Nonce, BLOCK_TYPE_CONTRACT_RECEIVE, BLOCK_TYPE_CONTRACT_SEND,
    BLOCK_TYPE_USER_RECEIVE, BLOCK_TYPE_USER_SEND, DYNAMIC_PLASMA_MOMENTUM_VERSION,
};
use zenon_p2p::BoxFuture;
use zenon_pow::dp::{max_contract_blocks, DynamicPlasma, MIN_RESOURCE_PRICE};
use zenon_pow::pow::{get_data_hash, get_pow_nonce};
use zenon_protocol::attribution::BatchAttribution;
use zenon_protocol::blocks_reply::{build_blocks_reply, read_served_momentum};
use zenon_protocol::downloader::{
    Downloader, DownloaderConfig, ImportFailure, ImportOutcome, SyncPeer,
};
use zenon_protocol::quarantine::{PeerQuarantine, PEER_QUARANTINE_CAP, PEER_QUARANTINE_PERIOD};
use zenon_protocol::{
    new_chain_bridge_with_clock, tokio_now, ChainBridge, ChainBridgeImpl, ChainManager,
    Error as ProtoError, FatalHandler, ProtocolManager, SteppedClock, TxPool,
};
use zenon_store::Patch;
use zenon_vm::verifier::{
    max_momentum_content_with_params, new_verifier_with_params, AccountBlockVerifier,
    CanonicalBasePlasmaFunc, MomentumVerifier, Verifier, VerifierError, MAINNET_CHAIN_IDENTIFIER,
};
use zenon_vm::{
    canonical_base_plasma_with_params, new_supervisor_with_params, SignFunc, Supervisor, VmError,
    VmExecError,
};

// =============================================================================
// Shared test fixtures & wrappers
// =============================================================================

fn panic_fatal_handler() -> FatalHandler {
    Arc::new(|msg, err| panic!("unexpected fatal handler invocation: {msg}: {err:?}"))
}

/// The handler for a bridge on the chain of `z`, which must not halt either.
fn panic_fatal_handler_of(z: &MockZenonImpl) -> FatalHandler {
    z.chain()
        .on_halt(|msg, err| panic!("the chain is halted: {msg}: {err:?}"));
    panic_fatal_handler()
}

fn kp_signer(kp: &KeyPair) -> Box<SignFunc> {
    let kp = kp.clone();
    Box::new(move |msg: &[u8]| {
        let sig = kp.sign(msg);
        Ok((sig.to_vec(), kp.address, kp.public.to_vec()))
    })
}

fn make_canonical_plasma_fn(params: Arc<ProtocolParams>) -> CanonicalBasePlasmaFunc {
    Arc::new(move |chain_opt, block| {
        let Some(ch) = chain_opt else {
            return Err(VerifierError::Other("chain missing".into()));
        };
        canonical_base_plasma_with_params(ch, block, Arc::clone(&params))
            .map_err(VmExecError::into_verifier_error)
    })
}

/// Attaches fresh [`ChainTestHooks`] to `chain`: the call counters and fault injectors of Go's
/// `rollbackCountingChain` / `snapshotCountingChain` / `extensionGuardChain` decorators.
fn chain_hooks(chain: &Arc<Chain>) -> Arc<ChainTestHooks> {
    let hooks = ChainTestHooks::new();
    chain.set_test_hooks(Arc::clone(&hooks));
    hooks
}

/// `SideChainRejected` view (v1 `side_chain_rejected(&err)`).
struct SideChainRejectedRef<'a> {
    momentum: HashHeight,
    #[allow(dead_code)]
    cause: &'a ProtoError,
}

fn side_chain_rejected(err: &ProtoError) -> Option<SideChainRejectedRef<'_>> {
    let mut cur = Some(err);
    while let Some(e) = cur {
        if let ProtoError::SideChainRejected { momentum, cause } = e {
            return Some(SideChainRejectedRef {
                momentum: *momentum,
                cause,
            });
        }
        cur = e.inner_proto();
    }
    None
}

/// v2 C3 anti-poisoning view of `err` (`docs/ARCHITECTURE_UPGRADE_PLAN.md` §6.1, Bend
/// `sync_reorg` law `stage4b_changes_hash_matches_serial`, Phase 6
/// `chain_bridge::tests` precedent): a candidate whose served body the signed momentum does not
/// commit to (an account block's hash, signature or public-key fields, an auto-receive
/// `ChangesHash`, or the `ChangesHash` of a momentum with content) is refused as
/// `UncommittedBody`: the serving peer is quarantined, but the candidate is not remembered, so
/// its bytes are verified again on the next delivery.
fn uncommitted_body(err: &ProtoError) -> Option<SideChainRejectedRef<'_>> {
    let mut cur = Some(err);
    while let Some(e) = cur {
        if let ProtoError::UncommittedBody { momentum, cause } = e {
            assert!(
                !err.poisons_candidate_hash() && !err.is_side_chain_known_invalid(),
                "UncommittedBody must never be remembered: {err:?}"
            );
            return Some(SideChainRejectedRef {
                momentum: *momentum,
                cause,
            });
        }
        cur = e.inner_proto();
    }
    None
}

struct CountingVerifier {
    inner: Arc<dyn Verifier>,
    momentums: AtomicUsize,
}

impl CountingVerifier {
    fn new(inner: Arc<dyn Verifier>) -> Arc<Self> {
        Arc::new(Self {
            inner,
            momentums: AtomicUsize::new(0),
        })
    }

    fn momentums(&self) -> usize {
        self.momentums.load(Ordering::SeqCst)
    }
}

impl AccountBlockVerifier for CountingVerifier {
    fn account_block(&self, block: &AccountBlock) -> Result<(), VerifierError> {
        self.inner.account_block(block)
    }
    fn account_block_in_momentum(&self, block: &AccountBlock) -> Result<(), VerifierError> {
        self.inner.account_block_in_momentum(block)
    }
    fn account_block_transaction(&self, tx: &AccountBlockTransaction) -> Result<(), VerifierError> {
        self.inner.account_block_transaction(tx)
    }
    fn account_block_transaction_in_momentum(
        &self,
        tx: &AccountBlockTransaction,
        momentum_height: u64,
    ) -> Result<(), VerifierError> {
        self.inner
            .account_block_transaction_in_momentum(tx, momentum_height)
    }
}

impl MomentumVerifier for CountingVerifier {
    fn momentum(&self, detailed: &DetailedMomentum) -> Result<(), VerifierError> {
        self.momentums.fetch_add(1, Ordering::SeqCst);
        self.inner.momentum(detailed)
    }
    fn momentum_transaction(&self, tx: &MomentumTransaction) -> Result<(), VerifierError> {
        self.inner.momentum_transaction(tx)
    }
}

impl Verifier for CountingVerifier {}

struct ConsensusVerifierAdapter(Arc<dyn Consensus>);

impl ConsensusVerifier for ConsensusVerifierAdapter {
    fn verify_momentum_producer(
        &self,
        momentum: &Momentum,
    ) -> Result<bool, zenon_consensus::ConsensusError> {
        self.0.verify_momentum_producer(momentum)
    }
    fn verify_momentum_producer_at(
        &self,
        frontier: HashHeight,
        momentum: &Momentum,
    ) -> Result<bool, zenon_consensus::ConsensusError> {
        self.0.verify_momentum_producer_at(frontier, momentum)
    }
}

fn bridge_on_with_plasma(
    z: &Arc<MockZenonImpl>,
    plasma_fn: CanonicalBasePlasmaFunc,
) -> (Arc<CountingVerifier>, Arc<ChainBridgeImpl>) {
    let params = z.params();
    let supervisor = Arc::new(new_supervisor_with_params(
        Some(z.chain()),
        Some(z.consensus()),
        Arc::clone(&params),
    ));
    let raw_verifier: Arc<dyn Verifier> = Arc::new(new_verifier_with_params(
        z.chain(),
        Some(z.consensus()),
        plasma_fn,
        params,
    ));
    let counting_verifier = CountingVerifier::new(raw_verifier);
    let bridge = Arc::new(new_chain_bridge_with_clock(
        z.chain(),
        Arc::new(ConsensusVerifierAdapter(z.consensus())),
        Arc::clone(&counting_verifier) as Arc<dyn Verifier>,
        supervisor,
        panic_fatal_handler_of(z),
        tokio_now(),
    ));
    (counting_verifier, bridge)
}

fn new_side_chain_bridge(
    z: &Arc<MockZenonImpl>,
) -> (
    Arc<ChainTestHooks>,
    Arc<CountingVerifier>,
    Arc<ChainBridgeImpl>,
) {
    let counting = chain_hooks(&z.chain());
    let (v, b) = bridge_on_with_plasma(z, make_canonical_plasma_fn(z.params()));
    (counting, v, b)
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct ChainSnapshot {
    frontier: HashHeight,
    cache_frontier: HashHeight,
    hashes: BTreeMap<u64, Hash>,
    balances: BTreeMap<Address, String>,
}

fn snapshot_chain(c: &Arc<Chain>) -> ChainSnapshot {
    let store = c.get_frontier_momentum_store().unwrap();
    let frontier = store.get_frontier_momentum().unwrap().unwrap();
    let cache_frontier = c.get_frontier_cache_store().unwrap().identifier();
    assert_eq!(cache_frontier, frontier.identifier());

    let mut hashes = BTreeMap::new();
    for h in 1..=frontier.height {
        let m = store.get_momentum_by_height(h).unwrap().unwrap();
        hashes.insert(h, m.hash);
    }
    let mut balances = BTreeMap::new();
    for addr in [
        g::USER1.address,
        g::USER2.address,
        g::PILLAR1.address,
        PILLAR_CONTRACT,
    ] {
        let bal = store
            .account_store(addr)
            .get_balance(ZNN_TOKEN_STANDARD)
            .unwrap();
        balances.insert(addr, bal.to_string());
    }
    ChainSnapshot {
        frontier: frontier.identifier(),
        cache_frontier,
        hashes,
        balances,
    }
}

fn expect_chain_equals(c: &Arc<Chain>, expected: &ChainSnapshot) {
    assert_eq!(snapshot_chain(c), *expected);
}

fn expect_frontier_at(c: &Arc<Chain>, m: &Momentum) {
    assert_eq!(
        c.get_frontier_momentum_store()
            .unwrap()
            .identifier()
            .unwrap(),
        m.identifier()
    );
    assert_eq!(
        c.get_frontier_cache_store().unwrap().identifier(),
        m.identifier()
    );
}

fn momentum_at(c: &Arc<Chain>, height: u64) -> Momentum {
    c.get_frontier_momentum_store()
        .unwrap()
        .get_momentum_by_height(height)
        .unwrap()
        .unwrap_or_else(|| panic!("no momentum at height {height}"))
}

fn unsigned_momentum(previous: &Momentum, height: u64) -> Momentum {
    let mut m = Momentum {
        version: previous.version,
        chain_identifier: previous.chain_identifier,
        previous_hash: previous.hash,
        height,
        timestamp_unix: previous.timestamp_unix + 10,
        content: MomentumContent::empty(),
        changes_hash: Hash::new(b"not the state this momentum produces"),
        ..Momentum::default()
    };
    m.hash = m.compute_hash();
    m
}

fn signed_by(mut m: Momentum, kp: &KeyPair) -> Momentum {
    m.hash = m.compute_hash();
    m.public_key = kp.public.to_vec();
    m.signature = kp.sign(m.hash.bytes()).to_vec();
    m
}

fn attacker_momentum(previous: &Momentum, height: u64) -> Momentum {
    signed_by(unsigned_momentum(previous, height), &g::USER1)
}

fn pillar_key(addr: Address) -> KeyPair {
    for kp in g::PILLAR_KEYS.iter() {
        if kp.address == addr {
            return kp.clone();
        }
    }
    panic!("no pillar key produces at {addr}")
}

fn elected_key(z: &Arc<MockZenonImpl>, ts: SystemTime) -> KeyPair {
    let prod = z.consensus().get_momentum_producer(ts).unwrap();
    pillar_key(prod)
}

fn producer_momentum(z: &Arc<MockZenonImpl>, previous: &Momentum, height: u64) -> Momentum {
    let m = unsigned_momentum(previous, height);
    let kp = elected_key(z, m.timestamp_time());
    signed_by(m, &kp)
}

/// Like [`attacker_momentum`], with data, which no momentum may have.
fn momentum_with_data(previous: &Momentum, height: u64) -> Momentum {
    let mut m = unsigned_momentum(previous, height);
    m.data = vec![1];
    signed_by(m, &g::USER1)
}

fn detailed_of(momentums: &[Momentum]) -> Vec<Arc<DetailedMomentum>> {
    momentums
        .iter()
        .map(|m| {
            Arc::new(DetailedMomentum {
                momentum: m.clone(),
                account_blocks: vec![],
            })
        })
        .collect()
}

fn invalid_tail(mut previous: Momentum, top: u64) -> Vec<Arc<DetailedMomentum>> {
    let mut out = Vec::new();
    for h in (previous.height + 1)..=top {
        previous = attacker_momentum(&previous, h);
        out.push(Arc::new(DetailedMomentum {
            momentum: previous.clone(),
            account_blocks: vec![],
        }));
    }
    out
}

fn prefetch_above(z: &Arc<MockZenonImpl>, from: u64, to: u64) -> Vec<Arc<DetailedMomentum>> {
    let store = z.chain().get_frontier_momentum_store().unwrap();
    let mut out = Vec::new();
    for h in (from + 1)..=to {
        let m = momentum_at(&z.chain(), h);
        let d = store.prefetch_momentum(&m).unwrap();
        out.push(Arc::new(d));
    }
    out
}

fn build_fork(
    z: &Arc<MockZenonImpl>,
    fork_base: u64,
    fork_top: u64,
    amount: i64,
) -> Vec<Arc<DetailedMomentum>> {
    let other = new_mock_zenon();
    other.insert_momentums_to(fork_base);
    assert_eq!(
        momentum_at(&other.chain(), fork_base).hash,
        momentum_at(&z.chain(), fork_base).hash
    );
    other.insert_send_block(
        AccountBlock {
            address: g::USER1.address,
            to_address: g::USER2.address,
            token_standard: ZNN_TOKEN_STANDARD,
            amount: WireInt::from(amount),
            ..AccountBlock::default()
        },
        None,
        SKIP_VM_CHANGES,
    );
    other.insert_momentums_to(fork_top);
    let branch = prefetch_above(&other, fork_base, fork_top);
    other.stop_panic();
    branch
}

struct ForkFixture {
    z: Arc<MockZenonImpl>,
    original: ChainSnapshot,
    removed: usize,
    fork: Vec<Arc<DetailedMomentum>>,
}

fn new_fork_fixture(original_top: u64, fork_top: u64) -> ForkFixture {
    const FORK_BASE: u64 = 5;
    let z = new_mock_zenon();
    z.insert_momentums_to(original_top);
    let fork = build_fork(&z, FORK_BASE, fork_top, 1);
    assert_ne!(
        fork[0].momentum.hash,
        momentum_at(&z.chain(), FORK_BASE + 1).hash
    );
    let original = snapshot_chain(&z.chain());
    ForkFixture {
        z,
        original,
        removed: (original_top - FORK_BASE) as usize,
        fork,
    }
}

fn byte_different_copy(block: &AccountBlock) -> AccountBlock {
    let mut copied = block.clone();
    copied.changes_hash = "1111111111111111111111111111111111111111111111111111111111111111"
        .parse()
        .unwrap();
    assert_ne!(copied.changes_hash, block.changes_hash);
    assert_eq!(copied.identifier(), block.identifier());
    assert!(!copied.equal_bytes(block));
    copied
}

struct RestoreFixture {
    z: Arc<MockZenonImpl>,
    supervisor: Arc<Supervisor>,
    counting: Arc<ChainTestHooks>,
    bridge: Arc<ChainBridgeImpl>,
    sends: [AccountBlock; 2],
    receive: AccountBlockTransaction,
    detailed: Arc<DetailedMomentum>,
    previous: HashHeight,
}

fn new_restore_fixture(two_blocks: bool) -> RestoreFixture {
    let z = new_mock_zenon();
    let (counting, _v, bridge) = new_side_chain_bridge(&z);
    let supervisor = z.supervisor();

    let send0 = z
        .insert_send_block(
            AccountBlock {
                address: g::USER1.address,
                to_address: g::USER2.address,
                token_standard: ZNN_TOKEN_STANDARD,
                amount: WireInt::from(1_i64),
                ..AccountBlock::default()
            },
            None,
            SKIP_VM_CHANGES,
        )
        .unwrap();
    let send1 = z
        .insert_send_block(
            AccountBlock {
                address: g::USER1.address,
                to_address: g::USER2.address,
                token_standard: ZNN_TOKEN_STANDARD,
                amount: WireInt::from(1_i64),
                ..AccountBlock::default()
            },
            None,
            SKIP_VM_CHANGES,
        )
        .unwrap();
    z.insert_new_momentum();

    let mut recv_tmpl = AccountBlock {
        block_type: BLOCK_TYPE_USER_RECEIVE,
        address: g::USER2.address,
        from_block_hash: send0.hash,
        ..AccountBlock::default()
    };
    let signer = kp_signer(&g::USER2);
    let receive = supervisor
        .generate_from_template(&mut recv_tmpl, Some(&*signer))
        .unwrap();
    let chain = z.chain();
    fail_if_err(
        z.broadcaster()
            .create_account_block(receive.clone(), &|receive| {
                let insert = chain.acquire_insert("receive");
                chain.add_account_block_transaction(&insert, receive)
            }),
    );

    let expected_blocks = if two_blocks {
        z.insert_send_block(
            AccountBlock {
                address: g::USER1.address,
                to_address: g::USER2.address,
                token_standard: ZNN_TOKEN_STANDARD,
                amount: WireInt::from(1_i64),
                ..AccountBlock::default()
            },
            None,
            SKIP_VM_CHANGES,
        );
        2
    } else {
        1
    };
    z.insert_new_momentum();

    let store = z.chain().get_frontier_momentum_store().unwrap();
    let momentum = store.get_frontier_momentum().unwrap().unwrap();
    let detailed = Arc::new(store.prefetch_momentum(&momentum).unwrap());
    assert_eq!(detailed.account_blocks.len(), expected_blocks);
    let previous = momentum.previous();

    let chain = z.chain();
    let insert = chain.acquire_insert("test rollback");
    fail_if_err(chain.rollback_to(&insert, previous));
    insert.unlock();
    counting.reset_counts();

    RestoreFixture {
        z,
        supervisor,
        counting,
        bridge,
        sends: [send0, send1],
        receive,
        detailed,
        previous,
    }
}

impl RestoreFixture {
    fn generate_receive(&self, send: &AccountBlock) -> AccountBlockTransaction {
        let mut tmpl = AccountBlock {
            block_type: BLOCK_TYPE_USER_RECEIVE,
            address: g::USER2.address,
            from_block_hash: send.hash,
            ..AccountBlock::default()
        };
        let signer = kp_signer(&g::USER2);
        self.supervisor
            .generate_from_template(&mut tmpl, Some(&*signer))
            .unwrap()
    }

    fn generate_send(&self) -> AccountBlockTransaction {
        self.generate_send_of(1)
    }

    fn generate_send_of(&self, amount: i64) -> AccountBlockTransaction {
        let mut tmpl = AccountBlock {
            block_type: BLOCK_TYPE_USER_SEND,
            address: g::USER1.address,
            to_address: g::USER2.address,
            token_standard: ZNN_TOKEN_STANDARD,
            amount: WireInt::from(amount),
            ..AccountBlock::default()
        };
        let signer = kp_signer(&g::USER1);
        self.supervisor
            .generate_from_template(&mut tmpl, Some(&*signer))
            .unwrap()
    }

    fn add_to_pool(&self, tx: AccountBlockTransaction) {
        let chain = self.z.chain();
        let insert = chain.acquire_insert("test add to pool");
        fail_if_err(chain.add_account_block_transaction(&insert, tx));
        insert.unlock();
    }

    fn tampered_momentum(&self) -> Arc<DetailedMomentum> {
        let mut block = self.detailed.account_blocks[0].clone();
        block.changes_hash = Hash::new(b"not the real changes hash");
        Arc::new(DetailedMomentum {
            momentum: self.detailed.momentum.clone(),
            account_blocks: vec![block],
        })
    }

    fn expect_pool_chain_for(&self, addr: Address, blocks: &[&AccountBlock]) {
        let frontier = self.z.chain().get_frontier_account_store(addr);
        assert_eq!(
            frontier.identifier().unwrap(),
            blocks.last().unwrap().identifier()
        );
        for expected in blocks {
            let stored = frontier.by_height(expected.height).unwrap().unwrap();
            assert!(stored.equal_bytes(expected));
        }
    }
}

async fn expect_quarantined_by(bridge: Arc<dyn ChainBridge>, err: &ProtoError, want: bool) {
    let pm = ProtocolManager::new_with_clock_and_fatal(
        1,
        1,
        bridge,
        tokio_now(),
        panic_fatal_handler(),
        None,
    );
    pm.report_import_failure("serving-peer", err);
    assert_eq!(
        pm.quarantined("serving-peer"),
        want,
        "expected quarantined={want} for {err}"
    );
    pm.stop().await;
}

// =============================================================================
// 1. chain_bridge_insert_test.go
// =============================================================================

#[test]
fn test_insert_chain_side_chain_above_frontier_does_not_panic() {
    let z = new_mock_zenon();
    z.insert_momentums_to(10);

    let frontier = momentum_at(&z.chain(), 10);
    let mut head = Momentum {
        chain_identifier: frontier.chain_identifier,
        height: frontier.height + 2,
        previous_hash: "ffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff"
            .parse()
            .unwrap(),
        timestamp_unix: frontier.timestamp_unix + 20,
        ..Momentum::default()
    };
    head.hash = head.compute_hash();

    let (_c, _v, bridge) = new_side_chain_bridge(&z);
    let (_, err) = bridge.insert_chain(&[Arc::new(DetailedMomentum {
        momentum: head,
        account_blocks: vec![],
    })]);
    assert!(err.is_some(), "expected error for unlinkable side-chain");
    z.stop_panic();
}

// =============================================================================
// 2. chain_bridge_bytes_test.go
// =============================================================================

#[test]
fn test_insert_chain_momentum_bytes_replace_pool_copy_of_same_block() {
    let f = new_restore_fixture(false);

    let pool_copy = byte_different_copy(&f.receive.block);
    f.bridge
        .add_account_blocks(&[pool_copy], &CancellationToken::new())
        .refusal
        .map_or(Ok(()), Err)
        .expect("add pool copy");

    let (_, err) = f.bridge.insert_chain(&[Arc::clone(&f.detailed)]);
    assert!(err.is_none(), "insert_chain failed: {err:?}");

    let frontier = f.z.chain().get_frontier_momentum_store().unwrap();
    assert_eq!(
        frontier.identifier().unwrap(),
        f.detailed.momentum.identifier()
    );
    let committed = frontier
        .get_account_block(f.receive.block.header())
        .unwrap()
        .unwrap();
    assert!(committed.equal_bytes(&f.receive.block));

    f.z.stop_panic();
}

/// A sync brings millions of momentums. As in go-zenon-v1, none of them writes a line at the level
/// info when it is imported.
#[test]
fn an_import_writes_nothing_per_momentum_to_the_info_log() {
    const TOP: u64 = 80;
    let source = new_mock_zenon();
    let fork = build_fork(&source, 1, TOP, 1);
    source.stop_panic();

    let z = new_mock_zenon();
    let (_, _, bridge) = new_side_chain_bridge(&z);
    let ((_, err), logs) = SaveLogs::of(|| bridge.insert_chain(&fork));
    assert!(err.is_none(), "insert_chain failed: {err:?}");
    expect_frontier_at(&z.chain(), &fork[fork.len() - 1].momentum);

    let info: Vec<_> = logs
        .lines()
        .filter(|l| !l.contains("level=debug"))
        .collect();
    assert_eq!(info, Vec::<&str>::new());
    let debug = |msg: &str| logs.matches(&format!("msg=\"{msg}\"")).count();
    assert_eq!(debug("inserting new momentum"), fork.len());
    assert_eq!(debug("start inserting chain"), 1);
    assert!(debug("computed producers") > 0, "{logs}");
    z.stop_panic();
}

#[test]
fn test_insert_chain_rejects_empty_and_nil_input() {
    let z = new_mock_zenon();
    let (_c, _v, bridge) = new_side_chain_bridge(&z);
    let frontier = z
        .chain()
        .get_frontier_momentum_store()
        .unwrap()
        .identifier()
        .unwrap();

    // Empty slice rejected before indexing.
    let (_, err) = bridge.insert_chain(&[]);
    let err = err.expect("empty slice must error");
    assert_eq!(err.to_string(), "no momentums to insert");
    assert_eq!(
        z.chain()
            .get_frontier_momentum_store()
            .unwrap()
            .identifier()
            .unwrap(),
        frontier
    );

    // Default/zero momentum rejected without moving frontier.
    let zero_dm = Arc::new(DetailedMomentum {
        momentum: Momentum::default(),
        account_blocks: vec![],
    });
    let (_, err) = bridge.insert_chain(&[Arc::clone(&zero_dm)]);
    assert!(err.is_some(), "zero momentum must error");
    assert_eq!(
        z.chain()
            .get_frontier_momentum_store()
            .unwrap()
            .identifier()
            .unwrap(),
        frontier
    );

    // Valid frontier momentum followed by a zero momentum rejected without moving frontier.
    let valid_m = z
        .chain()
        .get_frontier_momentum_store()
        .unwrap()
        .get_frontier_momentum()
        .unwrap()
        .unwrap();
    let valid_dm = Arc::new(
        z.chain()
            .get_frontier_momentum_store()
            .unwrap()
            .prefetch_momentum(&valid_m)
            .unwrap(),
    );
    let (_, err) = bridge.insert_chain(&[valid_dm, zero_dm]);
    assert!(err.is_some(), "trailing invalid momentum must error");
    assert_eq!(
        z.chain()
            .get_frontier_momentum_store()
            .unwrap()
            .identifier()
            .unwrap(),
        frontier
    );

    // Missing/empty account block inside a new rolled-back momentum is rejected cleanly.
    z.insert_send_block(
        AccountBlock {
            address: g::USER1.address,
            to_address: g::USER2.address,
            token_standard: ZNN_TOKEN_STANDARD,
            amount: WireInt::from(1_i64),
            ..AccountBlock::default()
        },
        None,
        SKIP_VM_CHANGES,
    );
    z.insert_new_momentum();
    let m = z
        .chain()
        .get_frontier_momentum_store()
        .unwrap()
        .get_frontier_momentum()
        .unwrap()
        .unwrap();
    let detailed = z
        .chain()
        .get_frontier_momentum_store()
        .unwrap()
        .prefetch_momentum(&m)
        .unwrap();
    assert_eq!(detailed.account_blocks.len(), 1);
    {
        let chain = z.chain();
        let insert = chain.acquire_insert("test rollback");
        fail_if_err(chain.rollback_to(&insert, detailed.momentum.previous()));
        insert.unlock();
    }
    let before = z
        .chain()
        .get_frontier_momentum_store()
        .unwrap()
        .identifier()
        .unwrap();

    let missing_block = Arc::new(DetailedMomentum {
        momentum: detailed.momentum.clone(),
        account_blocks: vec![],
    });
    let (_, err) = bridge.insert_chain(&[missing_block]);
    assert!(err.is_some(), "missing account block must error");
    assert_eq!(
        z.chain()
            .get_frontier_momentum_store()
            .unwrap()
            .identifier()
            .unwrap(),
        before
    );
    z.stop_panic();
}

// =============================================================================
// 3. chain_bridge_restore_test.go
// =============================================================================

#[test]
fn test_insert_chain_failed_momentum_keeps_pool_copy_and_descendant() {
    let f = new_restore_fixture(false);

    f.bridge
        .add_account_blocks(
            std::slice::from_ref(&f.receive.block),
            &CancellationToken::new(),
        )
        .refusal
        .map_or(Ok(()), Err)
        .unwrap();
    let descendant = f.generate_receive(&f.sends[1]);
    f.add_to_pool(descendant.clone());
    f.expect_pool_chain_for(g::USER2.address, &[&f.receive.block, &descendant.block]);

    let (_, err) = f.bridge.insert_chain(&[f.tampered_momentum()]);
    let err = err.expect("tampered must fail");
    assert!(err.to_string().contains("changes-hash"), "got {err}");

    assert_eq!(
        f.z.chain()
            .get_frontier_momentum_store()
            .unwrap()
            .identifier()
            .unwrap(),
        f.previous
    );
    f.expect_pool_chain_for(g::USER2.address, &[&f.receive.block, &descendant.block]);

    // Genuine momentum still inserts.
    let (_, err) = f.bridge.insert_chain(&[Arc::clone(&f.detailed)]);
    assert!(err.is_none(), "genuine failed: {err:?}");
    assert_eq!(
        f.z.chain()
            .get_frontier_momentum_store()
            .unwrap()
            .identifier()
            .unwrap(),
        f.detailed.momentum.identifier()
    );
    f.z.stop_panic();
}

#[test]
fn test_insert_chain_failed_momentum_keeps_competing_pool_chain() {
    let f = new_restore_fixture(false);

    let first = f.generate_receive(&f.sends[1]);
    f.add_to_pool(first.clone());
    let second = f.generate_receive(&f.sends[0]);
    f.add_to_pool(second.clone());
    assert_eq!(first.block.height, f.receive.block.height);
    assert_ne!(first.block.hash, f.receive.block.hash);
    f.expect_pool_chain_for(g::USER2.address, &[&first.block, &second.block]);

    let (_, err) = f.bridge.insert_chain(&[f.tampered_momentum()]);
    assert!(err.unwrap().to_string().contains("changes-hash"));

    assert_eq!(
        f.z.chain()
            .get_frontier_momentum_store()
            .unwrap()
            .identifier()
            .unwrap(),
        f.previous
    );
    f.expect_pool_chain_for(g::USER2.address, &[&first.block, &second.block]);
    f.z.stop_panic();
}

#[test]
fn test_insert_chain_failure_after_commit_does_not_restore_stale_pool() {
    let f = new_restore_fixture(false);

    let first = f.generate_receive(&f.sends[1]);
    f.add_to_pool(first);
    let second = f.generate_receive(&f.sends[0]);
    f.add_to_pool(second);

    f.counting
        .set_fail_after_commit_of(Some(f.detailed.momentum.hash));
    let (_, err) = f.bridge.insert_chain(&[Arc::clone(&f.detailed)]);
    assert!(err
        .unwrap()
        .to_string()
        .contains("injected failure after commit"),);

    assert_eq!(
        f.z.chain()
            .get_frontier_momentum_store()
            .unwrap()
            .identifier()
            .unwrap(),
        f.detailed.momentum.identifier()
    );
    let stored =
        f.z.chain()
            .get_frontier_account_store(g::USER2.address)
            .by_height(f.receive.block.height)
            .unwrap()
            .unwrap();
    assert!(stored.equal_bytes(&f.receive.block));
    f.z.stop_panic();
}

#[test]
fn test_insert_chain_second_block_failure_restores_first_block_replacement() {
    let f = new_restore_fixture(true);
    let first = f.detailed.account_blocks[0].clone();
    let second = f.detailed.account_blocks[1].clone();
    assert_eq!(first.address, g::USER1.address);
    assert_eq!(second.address, g::USER2.address);

    let pool_copy = byte_different_copy(&first);
    f.bridge
        .add_account_blocks(std::slice::from_ref(&pool_copy), &CancellationToken::new())
        .refusal
        .map_or(Ok(()), Err)
        .unwrap();
    let descendant = f.generate_send();
    f.add_to_pool(descendant.clone());
    f.expect_pool_chain_for(g::USER1.address, &[&pool_copy, &descendant.block]);
    let user2_before =
        f.z.chain()
            .get_frontier_account_store(g::USER2.address)
            .identifier()
            .unwrap();

    let mut broken = second.clone();
    broken.signature[0] ^= 0xff;
    let bad_detailed = Arc::new(DetailedMomentum {
        momentum: f.detailed.momentum.clone(),
        account_blocks: vec![first.clone(), broken],
    });
    f.counting.reset_counts();
    let (_, err) = f.bridge.insert_chain(&[bad_detailed]);
    let err = err.expect("broken signature must fail");
    assert!(
        err.to_string()
            .contains(&VerifierError::AbSignatureInvalid.to_string()),
        "got {err}"
    );
    assert_eq!(f.counting.force_added(), vec![first.identifier()]);
    // Nothing of it was in the pool, so there is nothing to bring back.
    assert_eq!((f.counting.snapshots(), f.counting.restores()), (0, 0));

    assert_eq!(
        f.z.chain()
            .get_frontier_momentum_store()
            .unwrap()
            .identifier()
            .unwrap(),
        f.previous
    );
    f.expect_pool_chain_for(g::USER1.address, &[&pool_copy, &descendant.block]);
    assert_eq!(
        f.z.chain()
            .get_frontier_account_store(g::USER2.address)
            .identifier()
            .unwrap(),
        user2_before
    );

    let (_, err) = f.bridge.insert_chain(&[Arc::clone(&f.detailed)]);
    assert!(err.is_none(), "genuine must succeed: {err:?}");
    f.z.stop_panic();
}

/// Calls `look` whenever somebody asks `hooks`' chain for its frontier, until the next
/// [`ChainTestHooks::interrupt_frontier_store`].
fn look_at_every_frontier_read(hooks: &Arc<ChainTestHooks>, look: &Arc<dyn Fn() + Send + Sync>) {
    let (again, look) = (Arc::clone(hooks), Arc::clone(look));
    hooks.interrupt_frontier_store(Moment::Before, move || {
        look();
        look_at_every_frontier_read(&again, &look);
    });
}

/// go-zenon-v1 executes a momentum on an overlay of its own (`MomentumVM.ApplyMomentum`), so
/// nobody sees anything of one that turns out to be invalid. A peer can alter what no hash covers,
/// so everybody can send such a momentum as soon as the real one is out.
#[test]
fn an_invalid_momentum_is_not_seen_in_the_pool_while_it_is_executed() {
    let f = new_restore_fixture(true);
    let [first, second] = &f.detailed.account_blocks[..] else {
        panic!("two blocks");
    };
    assert_eq!(
        [first.address, second.address],
        [g::USER1.address, g::USER2.address]
    );

    // USER1 has other blocks pending, and one more is about to be admitted. USER2 has none.
    let other = f.generate_send_of(2);
    f.add_to_pool(other.clone());
    let descendant = f.generate_send_of(3);
    f.add_to_pool(descendant.clone());
    let coming = f.generate_send_of(4).block;
    assert_eq!(other.block.height, first.height);

    let mut broken = second.clone();
    broken.signature[0] ^= 0xff;
    let altered = Arc::new(DetailedMomentum {
        momentum: f.detailed.momentum.clone(),
        account_blocks: vec![first.clone(), broken],
    });

    type Seen = (Vec<Hash>, Vec<Hash>, HashHeight, Option<String>);
    let look = {
        let (chain, supervisor) = (f.z.chain(), Arc::clone(&f.supervisor));
        move || -> Seen {
            let hashes = |blocks: Vec<AccountBlock>| blocks.iter().map(|b| b.hash).collect();
            let user1 = chain.get_account_store_for_readers(g::USER1.address);
            (
                hashes(chain.get_all_uncommitted_account_blocks()),
                hashes(chain.get_uncommitted_account_blocks_by_address(g::USER1.address)),
                user1.identifier().unwrap(),
                supervisor
                    .apply_block(&mut coming.clone())
                    .err()
                    .map(|err| err.to_string()),
            )
        }
    };
    let before = look();
    let pending = vec![other.block.hash, descendant.block.hash];
    let top = descendant.block.identifier();
    assert_eq!(before, (pending.clone(), pending, top, None));

    let seen = Arc::new(Mutex::new(Vec::new()));
    let record: Arc<dyn Fn() + Send + Sync> = {
        let seen = Arc::clone(&seen);
        Arc::new(move || {
            let now = look();
            seen.lock().push(now);
        })
    };
    look_at_every_frontier_read(&f.counting, &record);
    let (_, err) = f.bridge.insert_chain(&[altered]);
    f.counting.interrupt_frontier_store(Moment::Before, || {});
    let err = err.expect("broken signature must fail").to_string();
    assert!(
        err.contains(&VerifierError::AbSignatureInvalid.to_string()),
        "{err}"
    );
    assert_eq!(f.counting.force_added(), vec![first.identifier()]);

    let seen = std::mem::take(&mut *seen.lock());
    assert!(seen.len() > 5, "{}", seen.len());
    for (index, now) in seen.iter().enumerate() {
        assert_eq!(*now, before, "at read {index} of {}", seen.len());
    }
    f.z.stop_panic();
}

#[test]
fn test_insert_chain_rejects_malformed_prefetched_blocks_before_touching_pool() {
    let f = new_restore_fixture(false);

    // Pool holds a competing chain so any force-add would be visible.
    let first = f.generate_receive(&f.sends[1]);
    let first_block = first.block.clone();
    f.add_to_pool(first);
    let second = f.generate_receive(&f.sends[0]);
    let second_block = second.block.clone();
    f.add_to_pool(second);

    let genuine = f.detailed.account_blocks[0].clone();
    let max_blocks = f.z.params().max_account_blocks_in_momentum;
    let oversized = vec![genuine.clone(); max_blocks + 1];
    let size =
        |blocks| format!("detailed momentum content size mismatch: headers=1 blocks={blocks}");
    let cases: [(&str, Vec<AccountBlock>, String); 4] = [
        ("oversized list", oversized, size(max_blocks + 1)),
        (
            "length mismatch",
            vec![genuine, second_block.clone()],
            size(2),
        ),
        (
            "identifier mismatch",
            vec![second_block.clone()],
            "detailed momentum content mismatch at index 0: ".into(),
        ),
        ("empty list", vec![], size(0)),
    ];
    for (name, blocks, text) in cases {
        let detailed = Arc::new(DetailedMomentum {
            momentum: f.detailed.momentum.clone(),
            account_blocks: blocks,
        });
        let (_, err) = f.bridge.insert_chain(&[detailed]);
        let err = err.unwrap_or_else(|| panic!("{name}: expected an error"));
        assert!(err.is_uncommitted_body(), "{name}: {err}");
        assert!(err.to_string().contains(&text), "{name}: {err}");
        assert!(f.counting.force_added().is_empty(), "{name}: executed");
        assert_eq!(
            f.z.chain()
                .get_frontier_momentum_store()
                .unwrap()
                .identifier()
                .unwrap(),
            f.previous,
            "{name}: frontier"
        );
        f.expect_pool_chain_for(g::USER2.address, &[&first_block, &second_block]);
    }

    // The well-formed momentum still inserts through the same bridge.
    let (_, err) = f.bridge.insert_chain(&[Arc::clone(&f.detailed)]);
    assert!(err.is_none(), "genuine momentum failed: {err:?}");
    let genuine = f.detailed.account_blocks[0].identifier();
    assert_eq!(f.counting.force_added(), vec![genuine]);
    f.z.stop_panic();
}

#[test]
fn test_insert_chain_rejects_prefetched_blocks_out_of_content_order() {
    let f = new_restore_fixture(true);
    let blocks = &f.detailed.account_blocks;
    assert_ne!(blocks[0].address, blocks[1].address);

    let swapped = Arc::new(DetailedMomentum {
        momentum: f.detailed.momentum.clone(),
        account_blocks: vec![blocks[1].clone(), blocks[0].clone()],
    });
    let (_, err) = f.bridge.insert_chain(&[swapped]);
    let err = err.expect("blocks out of content order");
    assert!(err.is_uncommitted_body(), "{err}");
    let text = "detailed momentum content mismatch at index 0: ";
    assert!(err.to_string().contains(text), "{err}");
    assert!(f.counting.force_added().is_empty());
    assert_eq!(
        f.z.chain()
            .get_frontier_momentum_store()
            .unwrap()
            .identifier()
            .unwrap(),
        f.previous
    );

    // Genuine still succeeds
    let (_, err) = f.bridge.insert_chain(&[Arc::clone(&f.detailed)]);
    assert!(err.is_none());
    assert_eq!(
        f.z.chain()
            .get_frontier_momentum_store()
            .unwrap()
            .identifier()
            .unwrap(),
        f.detailed.momentum.identifier()
    );
    f.z.stop_panic();
}

#[test]
fn test_insert_chain_rejects_duplicate_prefetched_blocks() {
    let f = new_restore_fixture(true);
    let blocks = &f.detailed.account_blocks;
    let dup = Arc::new(DetailedMomentum {
        momentum: f.detailed.momentum.clone(),
        account_blocks: vec![blocks[0].clone(), blocks[0].clone()],
    });
    let (_, err) = f.bridge.insert_chain(&[dup]);
    assert!(
        err.is_some(),
        "expected duplicate prefetched blocks to fail"
    );
    assert!(f.counting.force_added().is_empty());
    assert_eq!(
        f.z.chain()
            .get_frontier_momentum_store()
            .unwrap()
            .identifier()
            .unwrap(),
        f.previous
    );

    // A momentum whose content lists the same header twice, with a matching block list, is
    // rejected before the pool is touched: the block does not extend itself.
    let mut dup_m = f.detailed.momentum.clone();
    dup_m.content = MomentumContent(vec![dup_m.content[0], dup_m.content[0]]);
    let dup_content = Arc::new(DetailedMomentum {
        momentum: dup_m,
        account_blocks: vec![blocks[0].clone(), blocks[0].clone()],
    });
    let (_, err) = f.bridge.insert_chain(&[dup_content]);
    let err = err.expect("a header listed twice");
    let text = "account-block previous block is missing";
    assert!(err.to_string().contains(text), "{err}");
    assert!(f.counting.force_added().is_empty());
    assert_eq!(
        f.z.chain()
            .get_frontier_momentum_store()
            .unwrap()
            .identifier()
            .unwrap(),
        f.previous
    );
    f.z.stop_panic();
}

// =============================================================================
// 4. chain_bridge_sidechain_test.go
// =============================================================================

#[test]
fn test_insert_chain_side_chain_restored_when_candidate_fails_after_rollback() {
    let z = new_mock_zenon();
    z.insert_momentums_to(6);
    let before = snapshot_chain(&z.chain());
    let target = momentum_at(&z.chain(), 5);

    let (counting, _v, bridge) = new_side_chain_bridge(&z);
    let head = producer_momentum(&z, &target, 6);
    let tail = attacker_momentum(&head, 7);
    let (_, err) = bridge.insert_chain(&detailed_of(&[head, tail]));
    assert!(err
        .unwrap()
        .to_string()
        .contains(&VerifierError::MChangesHashInvalid.to_string()));
    assert!(counting.rollbacks() > 0);
    expect_chain_equals(&z.chain(), &before);
    z.stop_panic();
}

#[test]
fn test_insert_chain_side_chain_from_non_producer_is_rejected_before_rollback() {
    let z = new_mock_zenon();
    z.insert_momentums_to(6);
    let before = snapshot_chain(&z.chain());
    let target = momentum_at(&z.chain(), 5);

    let (counting, _v, bridge) = new_side_chain_bridge(&z);
    let head = attacker_momentum(&target, 6);
    let tail = attacker_momentum(&head, 7);
    let (_, err) = bridge.insert_chain(&detailed_of(&[head, tail]));
    assert!(err
        .unwrap()
        .to_string()
        .contains(&VerifierError::MProducerInvalid.to_string()));
    assert_eq!(counting.rollbacks(), 0);
    expect_chain_equals(&z.chain(), &before);
    z.stop_panic();
}

#[test]
fn test_insert_chain_side_chain_head_failing_state_checks_is_rejected_before_rollback() {
    let z = new_mock_zenon();
    z.insert_momentums_to(6);
    let before = snapshot_chain(&z.chain());
    let target = momentum_at(&z.chain(), 5);

    let (counting, _v, bridge) = new_side_chain_bridge(&z);
    let mut head = unsigned_momentum(&target, 6);
    head.chain_identifier = target.chain_identifier + 1;
    let kp = elected_key(&z, head.timestamp_time());
    let head = signed_by(head, &kp);
    let tail = attacker_momentum(&head, 7);
    let (_, err) = bridge.insert_chain(&detailed_of(&[head, tail]));
    assert!(err.unwrap().to_string().contains("chain-identifier"));
    assert_eq!(counting.rollbacks(), 0);
    expect_chain_equals(&z.chain(), &before);
    z.stop_panic();
}

#[test]
fn test_insert_chain_side_chain_with_invalid_signature_is_rejected_before_rollback() {
    let z = new_mock_zenon();
    z.insert_momentums_to(6);
    let before = snapshot_chain(&z.chain());
    let target = momentum_at(&z.chain(), 5);

    let (counting, _v, bridge) = new_side_chain_bridge(&z);
    let mut head = attacker_momentum(&target, 6);
    head.signature[0] ^= 0xff;
    let tail = attacker_momentum(&head, 7);
    let (_, err) = bridge.insert_chain(&detailed_of(&[head, tail]));
    assert!(err.is_some());
    assert_eq!(counting.rollbacks(), 0);
    expect_chain_equals(&z.chain(), &before);
    z.stop_panic();
}

#[test]
fn test_insert_chain_side_chain_with_tampered_hash_is_rejected_before_rollback() {
    let z = new_mock_zenon();
    z.insert_momentums_to(6);
    let before = snapshot_chain(&z.chain());
    let target = momentum_at(&z.chain(), 5);

    let (counting, _v, bridge) = new_side_chain_bridge(&z);
    let mut head = producer_momentum(&z, &target, 6);
    head.hash = Hash::new(b"tampered-side-chain-hash");
    let tail = attacker_momentum(&head, 7);
    let (_, err) = bridge.insert_chain(&detailed_of(&[head, tail]));
    assert!(err
        .unwrap()
        .to_string()
        .contains(&VerifierError::MHashInvalid.to_string()));
    assert_eq!(counting.rollbacks(), 0);
    expect_chain_equals(&z.chain(), &before);
    z.stop_panic();
}

#[test]
fn test_insert_chain_valid_longer_side_chain_replaces_branch() {
    let f = new_fork_fixture(6, 7);
    let (counting, _v, bridge) = new_side_chain_bridge(&f.z);
    let (_, err) = bridge.insert_chain(&f.fork);
    assert!(err.is_none(), "valid longer side chain failed: {err:?}");
    assert_eq!(counting.rollbacks(), 1);
    expect_frontier_at(&f.z.chain(), &f.fork.last().unwrap().momentum);
    f.z.stop_panic();
}

#[test]
fn test_insert_chain_side_chain_restored_when_later_candidate_fails() {
    let f = new_fork_fixture(7, 9);
    assert_eq!(f.removed, 2);
    let (counting, _v, bridge) = new_side_chain_bridge(&f.z);

    let mut candidates = f.fork[..1].to_vec();
    candidates.extend(invalid_tail(f.fork[0].momentum.clone(), 10));

    let (idx, err) = bridge.insert_chain(&candidates);
    assert!(err.is_some());
    assert_eq!(idx, 1);
    assert_eq!(counting.rollbacks(), 2);
    expect_chain_equals(&f.z.chain(), &f.original);
    f.z.stop_panic();
}

/// Once an import is over and nobody reads, the store keeps nothing of what it rolled back,
/// whichever branch stays and whatever waits in the pool.
#[test]
fn an_import_makes_the_store_keep_nothing_of_a_branch() {
    let f = new_fork_fixture(6, 7);
    let chain = f.z.chain();
    let kept = || {
        let view = chain.momentum_pool().frontier_view();
        view.height_log().removed_bytes()
    };
    let mut refused = f.fork[..1].to_vec();
    refused.extend(invalid_tail(f.fork[0].momentum.clone(), 9));

    for sender in [&g::USER3, &g::USER4] {
        let pending = AccountBlock {
            address: sender.address,
            to_address: g::USER2.address,
            token_standard: ZNN_TOKEN_STANDARD,
            amount: WireInt::from(1_i64),
            ..AccountBlock::default()
        };
        f.z.insert_send_block(pending, None, SKIP_VM_CHANGES);
        // Only what is in the files has to be kept.
        chain.drain_storage().unwrap();
        let (counting, _v, bridge) = new_side_chain_bridge(&f.z);
        let (_, err) = bridge.insert_chain(&refused);
        assert!(err.is_some());
        assert_eq!(counting.rollbacks(), 2);
        expect_chain_equals(&chain, &f.original);
        assert!(chain.account_pool().has_uncommitted_blocks(sender.address));
        assert_eq!(kept(), 0);
    }

    chain.drain_storage().unwrap();
    let (_c, _v, bridge) = new_side_chain_bridge(&f.z);
    let reader = chain.get_frontier_momentum_store().unwrap();
    let (_, err) = bridge.insert_chain(&f.fork);
    assert!(err.is_none(), "{err:?}");
    expect_frontier_at(&chain, &f.fork.last().unwrap().momentum);
    assert!(kept() > 0);
    drop(reader);
    assert_eq!(kept(), 0);
    f.z.stop_panic();
}

/// With Dynamic Plasma active, how old a block's acknowledgement may be depends on the chain. The
/// pool reads that for the block it is asked about and is no reader afterwards (go-zenon-v1
/// `AccountPool.addAccountBlockTransaction` releases its view before it returns).
#[test]
fn under_dynamic_plasma_the_pool_is_no_reader_of_the_chain() {
    let (z, _) = setup_dynamic_plasma_chain();
    let chain = z.chain();
    let from = |sender: &KeyPair| AccountBlock {
        address: sender.address,
        to_address: g::USER2.address,
        token_standard: ZNN_TOKEN_STANDARD,
        amount: WireInt::from(1_i64),
        ..AccountBlock::default()
    };
    z.insert_send_block(from(&g::USER3), None, SKIP_VM_CHANGES);
    z.insert_new_momentum();
    let below = frontier_momentum(&z);
    let older = below.identifier();
    z.insert_new_momentum();

    // Checking this one takes a look at the momentum it acknowledges.
    let pending = AccountBlock {
        momentum_acknowledged: older,
        ..from(&g::USER3)
    };
    z.insert_send_block(pending, None, SKIP_VM_CHANGES);
    assert!(chain
        .account_pool()
        .has_uncommitted_blocks(g::USER3.address));

    // Nothing else holds what it was before the storage is written.
    let staged = chain.momentum_pool().shared_staged_view().load();
    chain.drain_storage().unwrap();
    assert_eq!(Arc::strong_count(&staged), 1);
    drop(staged);

    // A momentum that is taken back because an index refuses it is not announced to the pool.
    let frontier = frontier_momentum(&z).identifier();
    let insert = chain.acquire_insert("test");
    let removed = chain.capture_branch_above(&insert, older).unwrap();
    assert_eq!(removed[0].detailed.momentum.identifier(), frontier);
    chain.rollback_to(&insert, older).unwrap();
    let index = chain.timestamp_index();
    index.truncate_to_id(below.previous());
    index.push_with_hash(older, u32::MAX.into()).unwrap();
    let again = MomentumTransaction::new(
        removed[0].detailed.momentum.clone(),
        removed[0].changes.clone(),
    );
    let refused = chain.add_momentum_transaction(&insert, again);
    assert!(refused.is_err(), "the index has a later time already");
    assert_eq!(frontier_momentum(&z).identifier(), older);
    let view = chain.momentum_pool().frontier_view();
    assert_eq!(view.height_log().removed_bytes(), 0);
    drop(insert);
    z.stop_panic();
}

#[test]
fn test_insert_chain_restore_boundary_at_removed_branch_length() {
    for (name, committed, restored) in [
        ("shorter restored", 1usize, true),
        ("equal restored", 2usize, true),
        ("longer kept", 3usize, false),
    ] {
        let f = new_fork_fixture(7, 9);
        assert_eq!(f.removed, 2);
        let (counting, _v, bridge) = new_side_chain_bridge(&f.z);

        // Another state than its changes hash says, which shows once it is executed.
        let last = &f.fork[committed - 1].momentum;
        let bad = producer_momentum(&f.z, last, last.height + 1);
        let mut candidates = f.fork[..committed].to_vec();
        candidates.extend(detailed_of(std::slice::from_ref(&bad)));
        candidates.extend(invalid_tail(bad, 10));

        let (idx, err) = bridge.insert_chain(&candidates);
        let verdict = err.as_ref().and_then(ProtoError::verifier_error);
        assert_eq!(verdict, Some(&VerifierError::MChangesHashInvalid), "{name}");
        assert_eq!(idx, committed, "{name}: index");
        if restored {
            assert_eq!(counting.rollbacks(), 2, "{name}");
            expect_chain_equals(&f.z.chain(), &f.original);
        } else {
            assert_eq!(counting.rollbacks(), 1, "{name}");
            expect_frontier_at(&f.z.chain(), &f.fork[committed - 1].momentum);
        }

        // Retry refused as known invalid without additional rollback
        let rollbacks_before = counting.rollbacks();
        let (_, err) = bridge.insert_chain(&candidates);
        assert!(
            err.as_ref()
                .is_some_and(|e| e.is_side_chain_known_invalid()),
            "{name}: retry should be known invalid, got {err:?}"
        );
        assert_eq!(counting.rollbacks(), rollbacks_before);

        // Genuine fork still completes
        let (_, err) = bridge.insert_chain(&f.fork);
        assert!(err.is_none(), "{name}: genuine fork failed: {err:?}");
        expect_frontier_at(&f.z.chain(), &f.fork.last().unwrap().momentum);
        f.z.stop_panic();
    }
}

/// The peer `err`, met at `batch[index]`, is held against. `session` listed the batch, and every
/// momentum came from a peer named after its position.
fn blamed_for(batch: &[Arc<DetailedMomentum>], index: usize, err: &ProtoError) -> String {
    let attribution = BatchAttribution {
        session: "session".into(),
        deliverers: (0..batch.len()).map(|i| i.to_string().into()).collect(),
    };
    attribution
        .culprit(batch, index, err)
        .map_or_else(|| "nobody".to_owned(), ToString::to_string)
}

/// `d` with an account-block its momentum does not list.
fn with_unlisted_block(d: &Arc<DetailedMomentum>) -> Arc<DetailedMomentum> {
    clone_detailed_with(d, |d| {
        d.account_blocks.push(AccountBlock::default());
    })
}

/// go-zenon-v1 `TestReorgSideChainKeepsWinningPrefixOnLateFailure` and
/// `TestReorgSideChainCanonicalLeadPartialWinAttribution`.
#[test]
fn test_insert_chain_side_chain_keeps_a_winning_prefix_whatever_fails_behind_it() {
    type Spoil = fn(&Arc<MockZenonImpl>, &mut DetailedMomentum);
    let cases: [(&str, Spoil, &str); 4] = [
        (
            "future timestamp",
            |z, d| {
                let key = elected_key(z, d.momentum.timestamp_time());
                let now = z.params().clock.now();
                let now = now.duration_since(SystemTime::UNIX_EPOCH).unwrap();
                d.momentum.timestamp_unix = now.as_secs() + 600;
                d.momentum.timestamp = None;
                d.momentum = signed_by(d.momentum.clone(), &key);
            },
            "deliverer",
        ),
        (
            "changes hash",
            |z, d| {
                let key = elected_key(z, d.momentum.timestamp_time());
                d.momentum.changes_hash = Hash::new(b"another state");
                d.momentum = signed_by(d.momentum.clone(), &key);
            },
            "session",
        ),
        (
            "signature",
            |_, d| d.momentum.signature[0] ^= 0xff,
            "deliverer",
        ),
        (
            "body",
            |_, d| d.account_blocks.push(AccountBlock::default()),
            "deliverer",
        ),
    ];
    for canonical_lead in [0usize, 2] {
        for (name, spoil, blamed) in cases {
            let f = new_fork_fixture(7, 9);
            let (counting, _v, bridge) = new_side_chain_bridge(&f.z);
            let mut batch = prefetch_above(&f.z, 5 - canonical_lead as u64, 5);
            batch.extend(f.fork.iter().cloned());
            let last = batch.len() - 1;
            batch[last] = clone_detailed_with(&batch[last], |d| spoil(&f.z, d));

            let (idx, err) = bridge.insert_chain(&batch);
            let err = err.unwrap_or_else(|| panic!("{name}: must fail"));
            assert_eq!(idx, last, "{name}: {err:?}");
            assert!(err.quarantines_peer(), "{name}: {err:?}");
            let want = match blamed {
                "deliverer" => last.to_string(),
                other => other.to_owned(),
            };
            assert_eq!(blamed_for(&batch, idx, &err), want, "{name}: {err:?}");
            assert_eq!(counting.rollbacks(), 1, "{name}");
            expect_frontier_at(&f.z.chain(), &f.fork[2].momentum);

            let (_, err) = bridge.insert_chain(&f.fork);
            assert!(err.is_none(), "{name}: genuine tail failed: {err:?}");
            expect_frontier_at(&f.z.chain(), &f.fork[3].momentum);
            f.z.stop_panic();
        }
    }
}

/// go-zenon-v1 `TestReorgSideChainStaticFailureAtFrontierPlusOneRejectsBeforeRollback`: the
/// momentums before the bad one only reach the height of the current chain.
#[test]
fn test_insert_chain_side_chain_static_failure_without_a_winning_prefix_does_not_roll_back() {
    for at in 0..=2usize {
        let f = new_fork_fixture(7, 9);
        let (counting, _v, bridge) = new_side_chain_bridge(&f.z);
        let mut batch = f.fork.clone();
        batch[at] = clone_detailed_with(&batch[at], |d| d.momentum.signature[0] ^= 0xff);

        let (idx, err) = bridge.insert_chain(&batch);
        let err = err.expect("invalid signature");
        assert_eq!(idx, at, "{err:?}");
        assert!(side_chain_rejected(&err).is_some(), "{err:?}");
        assert_eq!(counting.rollbacks(), 0, "at {at}");
        expect_chain_equals(&f.z.chain(), &f.original);
        f.z.stop_panic();
    }
}

/// A momentum whose account-blocks are not the ones it lists says nothing about the ones before
/// it.
#[test]
fn test_insert_chain_malformed_body_only_fails_the_momentum_it_came_with() {
    let z = new_mock_zenon();
    z.insert_momentums_to(6);
    let extension = build_fork(&z, 6, 8, 1);
    let (counting, _v, bridge) = new_side_chain_bridge(&z);

    let batch = [extension[0].clone(), with_unlisted_block(&extension[1])];
    let (idx, err) = bridge.insert_chain(&batch);
    let err = err.expect("one block too many");
    assert_eq!(idx, 1);
    assert!(uncommitted_body(&err).is_some(), "{err:?}");
    assert_eq!(blamed_for(&batch, idx, &err), "1");
    expect_frontier_at(&z.chain(), &extension[0].momentum);

    // At the head of a side chain it is found before anything is rolled back.
    let mut fork = build_fork(&z, 6, 9, 2);
    let before = snapshot_chain(&z.chain());
    fork[0] = with_unlisted_block(&fork[0]);
    let (idx, err) = bridge.insert_chain(&fork);
    let err = err.expect("one block too many");
    assert_eq!(idx, 0);
    assert!(uncommitted_body(&err).is_some(), "{err:?}");
    assert_eq!(counting.rollbacks(), 0);
    expect_chain_equals(&z.chain(), &before);

    // Neither is it looked at in a batch that has no place on the chain.
    let (_, err) = bridge.insert_chain(&[with_unlisted_block(&fork[2])]);
    let err = err.expect("no parent");
    assert!(err.is_batch_misplaced(), "{err:?}");
    z.stop_panic();
}

/// go-zenon-v1 checks the header of a momentum before its account-blocks and its signature. The
/// peer that listed an invalid header answers for it, whatever another peer served with it.
#[test]
fn test_insert_chain_invalid_header_is_the_verdict_whatever_else_is_wrong() {
    type Spoil = fn(&mut DetailedMomentum);
    let body: [(&str, Spoil); 5] = [
        ("nothing", |_| {}),
        ("missing block", |d| d.account_blocks.clear()),
        ("unlisted block", |d| {
            d.account_blocks.push(AccountBlock::default());
        }),
        ("no signature", |d| d.momentum.signature.clear()),
        ("not the elected producer", |d| {
            d.momentum = signed_by(d.momentum.clone(), &g::USER1);
        }),
    ];
    for (name, spoil) in body {
        let z = new_mock_zenon();
        z.insert_momentums_to(6);
        let honest = build_fork(&z, 6, 7, 1).remove(0);
        assert_eq!(honest.account_blocks.len(), 1);
        let (_c, _v, bridge) = new_side_chain_bridge(&z);
        let before = snapshot_chain(&z.chain());

        let batch = [clone_detailed_with(&honest, |d| {
            let key = elected_key(&z, d.momentum.timestamp_time());
            d.momentum.data = b"a momentum has none".to_vec();
            d.momentum = signed_by(d.momentum.clone(), &key);
            spoil(d);
        })];
        let (idx, err) = bridge.insert_chain(&batch);
        let err = err.expect("data in a momentum");
        assert!(side_chain_rejected(&err).is_some(), "{name}: {err:?}");
        assert!(
            err.to_string()
                .contains(&VerifierError::MDataMustBeZero.to_string()),
            "{name}: {err}"
        );
        assert_eq!(blamed_for(&batch, idx, &err), "session", "{name}");
        expect_chain_equals(&z.chain(), &before);
        z.stop_panic();
    }

    // A block that can't be executed.
    let z = new_mock_zenon();
    z.insert_momentums_to(6);
    let honest = build_fork(&z, 6, 7, 1).remove(0);
    let (_c, _v, bridge) = new_side_chain_bridge(&z);
    let batch = [clone_detailed_with(&honest, |d| {
        let block = &mut d.account_blocks[0];
        block.amount = WireInt::from(i64::MAX);
        block.hash = block.compute_hash();
        block.signature = g::USER1.sign(block.hash.bytes()).to_vec();
        let mut momentum = d.momentum.clone();
        momentum.content = MomentumContent(vec![block.header()]);
        momentum.data = b"a momentum has none".to_vec();
        let key = elected_key(&z, momentum.timestamp_time());
        d.momentum = signed_by(momentum, &key);
    })];
    let (idx, err) = bridge.insert_chain(&batch);
    let err = err.expect("data in a momentum");
    assert!(side_chain_rejected(&err).is_some(), "{err:?}");
    assert_eq!(blamed_for(&batch, idx, &err), "session", "{err:?}");
    z.stop_panic();
}

/// What can be wrong with a momentum apart from its header fields and its account-blocks.
#[derive(Clone, Copy, Default)]
struct Faults {
    changes: bool,
    hash: bool,
    signature: bool,
    producer: bool,
}

/// `honest` with `faults`, signed by the elected pillar unless the producer is one of them.
fn with_faults(
    z: &Arc<MockZenonImpl>,
    honest: &Arc<DetailedMomentum>,
    faults: Faults,
) -> Arc<DetailedMomentum> {
    clone_detailed_with(honest, |d| {
        let mut m = d.momentum.clone();
        if faults.changes {
            m.changes_hash = Hash::new(b"not the state this momentum produces");
        }
        let key = if faults.producer {
            g::USER1.clone()
        } else {
            elected_key(z, m.timestamp_time())
        };
        d.momentum = signed_by(m, &key);
        if faults.signature {
            d.momentum.signature[0] ^= 1;
        }
        if faults.hash {
            d.momentum.hash = Hash::new(b"a hash no momentum has");
        }
    })
}

/// The momentums above `base` of a chain on which nothing happens.
fn empty_fork(z: &Arc<MockZenonImpl>, base: u64, top: u64) -> Vec<Arc<DetailedMomentum>> {
    let other = new_mock_zenon();
    other.insert_momentums_to(top);
    assert_eq!(
        momentum_at(&other.chain(), base).hash,
        momentum_at(&z.chain(), base).hash
    );
    let fork = prefetch_above(&other, base, top);
    assert!(fork.iter().all(|d| d.momentum.content.0.is_empty()));
    other.stop_panic();
    fork
}

/// go-zenon-v1 `ApplyMomentum`, `VerifyMomentumTransaction`, `BatchAttribution.culprit` and
/// `shouldBlacklistMomentumHash`: the changes hash of an empty momentum is a verdict on its hash,
/// which the peer that listed it answers for, and is looked at before the hash, the signature and
/// the producer. With account-blocks nothing of this is remembered and the deliverer answers for
/// it. Our node names the signature or the producer of those first, as it doesn't execute them.
#[test]
fn test_insert_chain_changes_hash_of_an_empty_momentum_is_the_verdict_before_its_seal() {
    let none = Faults::default();
    let changes = Faults {
        changes: true,
        ..none
    };
    let hash = VerifierError::MHashInvalid;
    let signature = VerifierError::MSignatureInvalid;
    let producer = VerifierError::MProducerInvalid;
    let state = VerifierError::MChangesHashInvalid;
    // The faults, the verdict on an empty momentum, who answers for it, whether its hash is
    // remembered, and the verdict on one with a block.
    let cases = [
        (Faults { hash: true, ..none }, &hash, "0", false, &hash),
        (
            Faults {
                signature: true,
                ..none
            },
            &signature,
            "0",
            false,
            &signature,
        ),
        (
            Faults {
                producer: true,
                ..none
            },
            &producer,
            "0",
            false,
            &producer,
        ),
        (changes, &state, "session", true, &state),
        // Whoever delivered it forged it.
        (
            Faults {
                hash: true,
                ..changes
            },
            &state,
            "0",
            false,
            &hash,
        ),
        (
            Faults {
                signature: true,
                ..changes
            },
            &state,
            "session",
            true,
            &signature,
        ),
        (
            Faults {
                producer: true,
                ..changes
            },
            &state,
            "session",
            true,
            &producer,
        ),
    ];

    let z = new_mock_zenon();
    z.insert_momentums_to(6);
    let empty = empty_fork(&z, 6, 7).remove(0);
    let full = build_fork(&z, 6, 7, 1).remove(0);
    assert_eq!(full.account_blocks.len(), 1);
    let before = snapshot_chain(&z.chain());
    for (at, (faults, of_empty, culprit, remembered, of_full)) in cases.into_iter().enumerate() {
        for (honest, verdict, culprit, remembered) in [
            (&empty, of_empty, culprit, remembered),
            (&full, of_full, "0", false),
        ] {
            let blocks = honest.account_blocks.len();
            let (counting, _v, bridge) = new_side_chain_bridge(&z);
            let batch = [with_faults(&z, honest, faults)];
            for delivery in 1..=2 {
                let what = format!("case {at}, {blocks} blocks, delivery {delivery}");
                let (index, err) = bridge.insert_chain(&batch);
                let err = err.unwrap_or_else(|| panic!("{what}: imported"));
                let known = remembered && delivery == 2;
                assert_eq!(err.is_side_chain_known_invalid(), known, "{what}: {err:?}");
                if !known {
                    assert_eq!(err.verifier_error(), Some(verdict), "{what}");
                }
                assert!(err.quarantines_peer(), "{what}: {err:?}");
                assert_eq!(blamed_for(&batch, index, &err), culprit, "{what}: {err:?}");
                let rejected = bridge.rejected_candidates();
                assert_eq!(rejected.len(), usize::from(remembered), "{what}");
                assert_eq!(rejected.has(batch[0].momentum.hash), remembered, "{what}");
            }
            assert_eq!(counting.rollbacks(), 0);
            expect_chain_equals(&z.chain(), &before);
        }
    }

    // What the faults were put into is fine without them.
    let (_c, _v, bridge) = new_side_chain_bridge(&z);
    let honest = with_faults(&z, &empty, none);
    assert!(bridge
        .insert_chain(std::slice::from_ref(&honest))
        .1
        .is_none());
    expect_frontier_at(&z.chain(), &honest.momentum);
    z.stop_panic();
}

/// go-zenon-v1 refuses a batch with a remembered hash before anything else (`applyBatchInternal`),
/// so a branch whose later momentum has a wrong changes hash and a wrong producer costs one
/// rollback, not one for each delivery.
#[test]
fn test_insert_chain_side_chain_with_both_faults_behind_its_head_is_rolled_back_to_once() {
    // The branch leaves after 5. It is longer than ours from the second momentum on.
    for bad in [1, 2] {
        let z = new_mock_zenon();
        z.insert_momentums_to(5);
        let mut branch = empty_fork(&z, 5, 7);
        branch.truncate(bad);
        z.insert_send_block(
            AccountBlock {
                address: g::USER1.address,
                to_address: g::USER2.address,
                token_standard: ZNN_TOKEN_STANDARD,
                amount: WireInt::from(1_i64),
                ..AccountBlock::default()
            },
            None,
            SKIP_VM_CHANGES,
        );
        z.insert_momentums_to(6);
        let ours = snapshot_chain(&z.chain());
        let (counting, _v, bridge) = new_side_chain_bridge(&z);
        let faulty = attacker_momentum(&branch[bad - 1].momentum, 6 + bad as u64);
        branch.extend(detailed_of(std::slice::from_ref(&faulty)));

        for delivery in 1..=2 {
            let what = format!("momentum {bad}, delivery {delivery}");
            let (index, err) = bridge.insert_chain(&branch);
            let err = err.unwrap_or_else(|| panic!("{what}: imported"));
            assert_eq!(index, bad, "{what}");
            assert_eq!(err.is_side_chain_known_invalid(), delivery == 2, "{what}");
            if delivery == 1 {
                let verdict = Some(&VerifierError::MChangesHashInvalid);
                assert_eq!(err.verifier_error(), verdict, "{what}");
            }
            assert!(err.quarantines_peer(), "{what}: {err:?}");
            assert_eq!(blamed_for(&branch, index, &err), "session", "{what}");
            assert!(bridge.rejected_candidates().has(faulty.hash), "{what}");
            // Going back to ours is a rollback, too. What outgrew it stays.
            let rollbacks = if bad == 1 { 2 } else { 1 };
            assert_eq!(counting.rollbacks(), rollbacks, "{what}");
            if bad == 1 {
                expect_chain_equals(&z.chain(), &ours);
            } else {
                expect_frontier_at(&z.chain(), &branch[1].momentum);
            }
        }
        z.stop_panic();
    }
}

/// A contract receive that can't be generated here says nothing about the peer that delivered it
/// (go-zenon-v1 `AutoReceiveFailedGenerationMismatchError`). Our node only gets to it in a
/// momentum that the elected pillar signed. go-zenon-v1 executes first and quarantines nobody in
/// the second case either.
#[test]
fn test_insert_chain_receive_that_fails_here_is_only_reached_behind_a_valid_seal() {
    let z = new_mock_zenon();
    z.hold_inserts_for(Some(PILLAR_CONTRACT));
    let send = z
        .insert_send_block(
            AccountBlock {
                address: g::USER1.address,
                to_address: PILLAR_CONTRACT,
                data: ABI_PILLARS
                    .pack_method(COLLECT_REWARD_METHOD_NAME, &[])
                    .unwrap(),
                ..AccountBlock::default()
            },
            None,
            SKIP_VM_CHANGES,
        )
        .unwrap();
    z.insert_new_momentum();
    let execution = z.supervisor().generate_auto_receive(&send).unwrap();
    assert!(execution.returned_error.is_some());
    let genuine = build_signed_extension_momentum(&z, vec![execution.transaction]);
    let before = snapshot_chain(&z.chain());

    let forged = clone_detailed_with(&genuine, |d| {
        let block = &mut d.account_blocks[0];
        block.changes_hash = Hash::new(b"not what the receive changes");
        block.hash = block.compute_hash();
        d.momentum.content = MomentumContent(vec![block.header()]);
    });
    for (producer, culprit) in [(false, "nobody"), (true, "0")] {
        let (_c, _v, bridge) = new_side_chain_bridge(&z);
        let faults = Faults {
            producer,
            ..Faults::default()
        };
        let batch = [with_faults(&z, &forged, faults)];
        for _ in 0..2 {
            let (index, err) = bridge.insert_chain(&batch);
            let err = err.expect("a forged receive");
            assert_eq!(
                err.verifier_error() == Some(&VerifierError::MProducerInvalid),
                producer,
                "{err:?}"
            );
            assert_eq!(blamed_for(&batch, index, &err), culprit, "{err:?}");
            assert_eq!(err.quarantines_peer(), producer, "{err:?}");
            assert!(bridge.rejected_candidates().is_empty());
            expect_chain_equals(&z.chain(), &before);
        }
    }

    let (_c, _v, bridge) = new_side_chain_bridge(&z);
    assert!(bridge.insert_chain(&[genuine]).1.is_none());
    z.stop_panic();
}

/// The prices of a momentum follow from its account-blocks, so go-zenon-v1 looks at them only once
/// these are the ones it lists (`verifyMomentumContent`). None listed is no exception.
#[test]
fn test_insert_chain_unlisted_block_is_the_verdict_before_the_prices() {
    let (z, _) = setup_dynamic_plasma_chain();
    let (_c, _v, bridge) = new_side_chain_bridge(&z);
    let mut momentum = build_signed_extension_momentum(&z, Vec::new())
        .momentum
        .clone();
    assert!(momentum.content.is_empty());
    momentum.next_fusion_price += 1;
    let key = elected_key(&z, momentum.timestamp_time());
    let alone = detailed_of(&[signed_by(momentum, &key)]);

    // Nothing but its presence is wrong with the block.
    let unlisted = [clone_detailed_with(&alone[0], |d| {
        let mut block = AccountBlock::default();
        block.hash = block.compute_hash();
        d.account_blocks.push(block);
    })];
    let (idx, err) = bridge.insert_chain(&unlisted);
    let err = err.expect("one block too many");
    assert!(uncommitted_body(&err).is_some(), "{err:?}");
    assert_eq!(blamed_for(&unlisted, idx, &err), "0", "{err:?}");

    let (idx, err) = bridge.insert_chain(&alone);
    let err = err.expect("a price that does not follow");
    assert!(side_chain_rejected(&err).is_some(), "{err:?}");
    assert_eq!(blamed_for(&alone, idx, &err), "session", "{err:?}");
    z.stop_panic();
}

/// The hash of a version 1 momentum leaves its prices out, so the peer that served them answers
/// for them and the hash stays usable (go-zenon-v1 `VerifyMomentum`, step 8).
#[test]
fn test_insert_chain_prices_in_a_version_1_momentum_are_blamed_on_the_deliverer() {
    let z = new_mock_zenon();
    z.insert_momentums_to(6);
    let honest = build_fork(&z, 6, 7, 1).remove(0);
    assert_eq!(honest.momentum.version, 1);
    let (_c, _v, bridge) = new_side_chain_bridge(&z);

    let batch = [altered(&honest, |m| m.next_work_price = 1)];
    assert_eq!(
        batch[0].momentum.compute_hash(),
        honest.momentum.compute_hash()
    );
    for _ in 0..2 {
        let (idx, err) = bridge.insert_chain(&batch);
        let err = err.expect("a price in a version 1 momentum");
        assert!(uncommitted_body(&err).is_some(), "{err:?}");
        assert_eq!(blamed_for(&batch, idx, &err), "0");
    }
    assert!(bridge.insert_chain(&[honest]).1.is_none());
    z.stop_panic();
}

#[test]
fn test_insert_chain_side_chain_depth_boundary() {
    // Depth boundary: 31 refused before rollback, 30 allowed & restored
    let z = new_mock_zenon();
    z.insert_momentums_to(40);
    let (counting, _v, bridge) = new_side_chain_bridge(&z);
    let before = snapshot_chain(&z.chain());

    let too_deep = momentum_at(&z.chain(), 9);
    let head = attacker_momentum(&too_deep, 10);
    let mut batch = detailed_of(std::slice::from_ref(&head));
    batch.extend(invalid_tail(head, 41));
    let (_, err) = bridge.insert_chain(&batch);
    assert!(err.is_some());
    assert_eq!(counting.rollbacks(), 0);
    expect_chain_equals(&z.chain(), &before);

    let deepest = momentum_at(&z.chain(), 10);
    let head = producer_momentum(&z, &deepest, 11);
    let mut batch = detailed_of(std::slice::from_ref(&head));
    batch.extend(invalid_tail(head, 41));
    let (_, err) = bridge.insert_chain(&batch);
    assert!(err.is_some());
    assert!(counting.rollbacks() > 0);
    expect_chain_equals(&z.chain(), &before);

    z.stop_panic();
}

struct RecordingListener {
    events: Mutex<Vec<(&'static str, HashHeight)>>,
}

impl MomentumEventListener for RecordingListener {
    fn insert_momentum(&self, detailed: &DetailedMomentum) {
        self.events
            .lock()
            .push(("insert", detailed.momentum.identifier()));
    }
    fn delete_momentum(&self, detailed: &DetailedMomentum) {
        self.events
            .lock()
            .push(("delete", detailed.momentum.identifier()));
    }
}

#[test]
fn test_insert_chain_listeners_see_delete_then_insert_on_restore() {
    let f = new_fork_fixture(7, 9);
    let (_c, _v, bridge) = new_side_chain_bridge(&f.z);
    let original6 = momentum_at(&f.z.chain(), 6).identifier();
    let original7 = momentum_at(&f.z.chain(), 7).identifier();

    let listener = Arc::new(RecordingListener {
        events: Mutex::new(Vec::new()),
    });
    let dyn_listener: Arc<dyn MomentumEventListener> =
        Arc::clone(&listener) as Arc<dyn MomentumEventListener>;
    f.z.chain().register(Arc::clone(&dyn_listener));

    let mut candidates = f.fork[..1].to_vec();
    candidates.extend(invalid_tail(f.fork[0].momentum.clone(), 8));
    let (_, err) = bridge.insert_chain(&candidates);
    assert!(err.is_some());
    f.z.chain().unregister(&dyn_listener);
    expect_chain_equals(&f.z.chain(), &f.original);

    assert_eq!(
        *listener.events.lock(),
        vec![
            ("delete", original7),
            ("delete", original6),
            ("insert", f.fork[0].momentum.identifier()),
            ("delete", f.fork[0].momentum.identifier()),
            ("insert", original6),
            ("insert", original7),
        ]
    );
    f.z.stop_panic();
}

#[test]
fn test_insert_chain_second_fork_at_same_fork_point_replaces_first() {
    let f2 = new_fork_fixture(6, 7);
    let second = build_fork(&f2.z, 5, 8, 2);
    assert_ne!(second[0].momentum.hash, f2.fork[0].momentum.hash);
    let (counting, _v, bridge) = new_side_chain_bridge(&f2.z);
    assert!(bridge.insert_chain(&f2.fork).1.is_none());
    assert_eq!(counting.rollbacks(), 1);
    assert!(bridge.insert_chain(&second).1.is_none());
    assert_eq!(counting.rollbacks(), 2);
    expect_frontier_at(&f2.z.chain(), &second.last().unwrap().momentum);
    f2.z.stop_panic();
}

#[test]
fn test_insert_chain_fork_head_is_judged_by_its_own_election() {
    let z = new_mock_zenon();
    z.insert_momentums_to(6);

    // Build a genuine fork after a gap where frontier election disagrees with fork-point election.
    let other = new_mock_zenon();
    other.insert_momentums_to(5);
    let base = momentum_at(&other.chain(), 5);
    let genesis_time = z.chain().get_genesis_momentum().timestamp_time();

    let mut chosen = None;
    for offset in (600u64..900).step_by(10) {
        let candidate = genesis_time + Duration::from_secs(offset);
        let ours = z.consensus().get_momentum_producer(candidate).unwrap();
        let theirs = other.consensus().get_momentum_producer(candidate).unwrap();
        if ours != theirs {
            chosen = Some((candidate, theirs));
            break;
        }
    }
    let (slot, producer) = chosen.expect("found slot with distinct elected producer");
    let ts_unix = slot
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let template = Momentum {
        version: base.version,
        chain_identifier: base.chain_identifier,
        previous_hash: base.hash,
        height: base.height + 1,
        timestamp_unix: ts_unix,
        content: MomentumContent::empty(),
        ..Momentum::default()
    };
    let mut detailed = DetailedMomentum {
        momentum: template,
        account_blocks: vec![],
    };
    let signer = kp_signer(&pillar_key(producer));
    let mut gen_params = (*other.params()).clone();
    gen_params.clock = Arc::new(zenon_common::time::RealClock);
    let gen_sup = new_supervisor_with_params(
        Some(other.chain()),
        Some(other.consensus()),
        Arc::new(gen_params),
    );
    let tx = gen_sup
        .generate_momentum(&mut detailed, Some(&*signer))
        .unwrap();
    other
        .broadcaster()
        .create_momentum(&|_| Some((tx.clone(), detailed.clone())));
    other.insert_momentums_to(7);
    let fork = prefetch_above(&other, 5, 7);
    other.stop_panic();

    assert!(
        !z.consensus()
            .verify_momentum_producer(&fork[0].momentum)
            .unwrap(),
        "frontier election should disagree with fork head"
    );

    let counting = chain_hooks(&z.chain());
    let mut z_params = (*z.params()).clone();
    z_params.clock = Arc::new(zenon_common::time::RealClock);
    let z_params = Arc::new(z_params);
    let z_sup = Arc::new(new_supervisor_with_params(
        Some(z.chain()),
        Some(z.consensus()),
        Arc::clone(&z_params),
    ));
    let z_ver: Arc<dyn Verifier> = Arc::new(new_verifier_with_params(
        z.chain(),
        Some(z.consensus()),
        make_canonical_plasma_fn(Arc::clone(&z_params)),
        z_params,
    ));
    let bridge = Arc::new(new_chain_bridge_with_clock(
        z.chain(),
        Arc::new(ConsensusVerifierAdapter(z.consensus())),
        z_ver,
        z_sup,
        panic_fatal_handler_of(&z),
        tokio_now(),
    ));
    let (_, err) = bridge.insert_chain(&fork);
    assert!(err.is_none(), "valid fork after gap failed: {err:?}");
    assert_eq!(counting.rollbacks(), 1);
    expect_frontier_at(&z.chain(), &fork.last().unwrap().momentum);
    z.stop_panic();
}

// =============================================================================
// 5 & 6. chain_bridge_rejection_test.go + chain_bridge_extension_rejection_test.go
// =============================================================================

// =============================================================================
// 5. chain_bridge_rejection_test.go (8 tests)
// =============================================================================

#[test]
fn test_insert_chain_rejected_side_chain_is_refused_before_rollback_on_retry() {
    let z = new_mock_zenon();
    z.insert_momentums_to(6);
    let (counting, _v, bridge) = new_side_chain_bridge(&z);
    let before = snapshot_chain(&z.chain());

    let target = momentum_at(&z.chain(), 5);
    let head = producer_momentum(&z, &target, 6);
    let tail = attacker_momentum(&head, 7);
    let batch = detailed_of(&[head.clone(), tail.clone()]);

    let (_, err) = bridge.insert_chain(&batch);
    let err = err.expect("expected SideChainRejected");
    let rejected = side_chain_rejected(&err).expect("SideChainRejected");
    assert!(err
        .to_string()
        .contains(&VerifierError::MChangesHashInvalid.to_string()));
    assert_eq!(rejected.momentum, head.identifier());
    assert!(counting.rollbacks() > 0);
    let rollbacks = counting.rollbacks();
    expect_chain_equals(&z.chain(), &before);

    let (_, err2) = bridge.insert_chain(&batch);
    assert!(err2.unwrap().is_side_chain_known_invalid());
    assert_eq!(counting.rollbacks(), rollbacks);
    expect_chain_equals(&z.chain(), &before);

    let descendant = detailed_of(&[head, tail.clone(), attacker_momentum(&tail, 8)]);
    let (_, err3) = bridge.insert_chain(&descendant);
    assert!(err3.unwrap().is_side_chain_known_invalid());
    assert_eq!(counting.rollbacks(), rollbacks);
    expect_chain_equals(&z.chain(), &before);
    z.stop_panic();
}

#[test]
fn test_insert_chain_rejection_memory_does_not_refuse_another_fork() {
    let z = new_mock_zenon();
    z.insert_momentums_to(6);
    let fork = build_fork(&z, 5, 7, 1);
    let (counting, _v, bridge) = new_side_chain_bridge(&z);

    let target = momentum_at(&z.chain(), 5);
    let head = producer_momentum(&z, &target, 6);
    let (_, err) = bridge.insert_chain(&detailed_of(&[head.clone(), attacker_momentum(&head, 7)]));
    assert!(side_chain_rejected(&err.unwrap()).is_some());
    let rollbacks = counting.rollbacks();

    assert!(bridge.insert_chain(&fork).1.is_none());
    assert_eq!(counting.rollbacks(), rollbacks + 1);
    expect_frontier_at(&z.chain(), &fork[1].momentum);
    z.stop_panic();
}

#[test]
fn test_insert_chain_pre_rollback_rejection_is_remembered_too() {
    let z = new_mock_zenon();
    z.insert_momentums_to(6);
    let (counting, _v, bridge) = new_side_chain_bridge(&z);
    let before = snapshot_chain(&z.chain());

    let target = momentum_at(&z.chain(), 5);
    let head = momentum_with_data(&target, 6);
    let batch = detailed_of(&[head.clone(), attacker_momentum(&head, 7)]);

    let (_, err) = bridge.insert_chain(&batch);
    let err = err.expect("expected SideChainRejected");
    assert_eq!(err.verifier_error(), Some(&VerifierError::MDataMustBeZero));
    assert!(side_chain_rejected(&err).is_some());
    assert!(!err.is_side_chain_known_invalid());
    assert_eq!(counting.rollbacks(), 0);

    let (_, err2) = bridge.insert_chain(&batch);
    assert!(err2.unwrap().is_side_chain_known_invalid());
    assert_eq!(counting.rollbacks(), 0);
    expect_chain_equals(&z.chain(), &before);
    z.stop_panic();
}

#[tokio::test]
async fn test_insert_chain_tampered_copy_does_not_poison_the_genuine_branch() {
    for mode in ["momentum signature", "block signature"] {
        let z = new_mock_zenon();
        z.insert_momentums_to(6);
        let fork = build_fork(&z, 5, 7, 1);
        assert!(!fork[0].account_blocks.is_empty());
        let (counting, _v, bridge) = new_side_chain_bridge(&z);

        let mut tampered = fork.clone();
        if mode == "momentum signature" {
            let mut bad_m = tampered[0].momentum.clone();
            bad_m.signature[0] ^= 0xff;
            tampered[0] = Arc::new(DetailedMomentum {
                momentum: bad_m,
                account_blocks: tampered[0].account_blocks.clone(),
            });
        } else {
            let mut blocks = tampered[0].account_blocks.clone();
            blocks[0].signature[0] ^= 0xff;
            tampered[0] = Arc::new(DetailedMomentum {
                momentum: tampered[0].momentum.clone(),
                account_blocks: blocks,
            });
        }
        assert_eq!(tampered[0].momentum.hash, fork[0].momentum.hash);

        // No hash fixes a signature, so neither copy is remembered and both are checked anew.
        let (find, verdict): (fn(&ProtoError) -> Option<SideChainRejectedRef<'_>>, _) =
            if mode == "momentum signature" {
                (side_chain_rejected, VerifierError::MSignatureInvalid)
            } else {
                (uncommitted_body, VerifierError::AbSignatureInvalid)
            };
        for delivery in 1..=2 {
            let (_, err) = bridge.insert_chain(&tampered);
            let err = err.expect("tampered must reject");
            let rejected = find(&err).unwrap_or_else(|| panic!("{mode}, {delivery}: {err:?}"));
            assert_eq!(rejected.momentum, fork[0].momentum.identifier(), "{mode}");
            assert_eq!(rejected.cause.verifier_error(), Some(&verdict), "{mode}");
            assert!(bridge.rejected_candidates().is_empty(), "{mode}");
            expect_quarantined_by(Arc::clone(&bridge) as Arc<dyn ChainBridge>, &err, true).await;
        }

        let rollbacks = counting.rollbacks();
        assert!(bridge.insert_chain(&fork).1.is_none(), "mode={mode}");
        assert_eq!(counting.rollbacks(), rollbacks + 1, "mode={mode}");
        expect_frontier_at(&z.chain(), &fork.last().unwrap().momentum);
        z.stop_panic();
    }
}

#[test]
fn test_insert_chain_mixed_batch_is_refused_before_rollback_and_does_not_poison_the_extension() {
    let z = new_mock_zenon();
    z.insert_momentums_to(6);
    let competing = build_fork(&z, 5, 6, 2);
    let extension = build_fork(&z, 6, 7, 1);
    let (counting, _v, bridge) = new_side_chain_bridge(&z);
    let before = snapshot_chain(&z.chain());

    let (_, err) = bridge.insert_chain(&[competing[0].clone(), extension[0].clone()]);
    let err = err.expect("mixed batch must be refused");
    assert!(side_chain_rejected(&err).is_none());
    assert!(!err.is_side_chain_known_invalid());
    assert_eq!(counting.rollbacks(), 0);
    expect_chain_equals(&z.chain(), &before);

    assert!(bridge.insert_chain(&extension).1.is_none());
    expect_frontier_at(&z.chain(), &extension[0].momentum);
    z.stop_panic();
}

#[test]
fn test_insert_chain_rejected_candidate_after_committed_prefix_is_refused_as_extension() {
    let z = new_mock_zenon();
    z.insert_momentums_to(6);
    let fork = build_fork(&z, 5, 7, 1);
    let (counting, _v, bridge) = new_side_chain_bridge(&z);

    let bad = momentum_with_data(&fork[1].momentum, 8);
    let mut batch = fork.clone();
    batch.extend(detailed_of(std::slice::from_ref(&bad)));

    let (_, err) = bridge.insert_chain(&batch);
    let err = err.expect("expected SideChainRejected");
    let rejected = side_chain_rejected(&err).expect("SideChainRejected");
    assert_eq!(rejected.momentum, bad.identifier());
    assert_eq!(counting.rollbacks(), 1);
    expect_frontier_at(&z.chain(), &fork[1].momentum);
    let with_prefix = snapshot_chain(&z.chain());

    let (_, err2) = bridge.insert_chain(&batch);
    let err2 = err2.expect("retry refused as known invalid");
    assert!(err2.is_side_chain_known_invalid());
    assert!(side_chain_rejected(&err2).is_some());
    assert_eq!(counting.rollbacks(), 1);
    expect_chain_equals(&z.chain(), &with_prefix);
    z.stop_panic();
}

#[test]
fn test_insert_chain_rejected_extension_is_remembered_and_attributed() {
    let z = new_mock_zenon();
    z.insert_momentums_to(6);
    let (counting, _v, bridge) = new_side_chain_bridge(&z);
    let before = snapshot_chain(&z.chain());

    let bad = momentum_with_data(&momentum_at(&z.chain(), 6), 7);
    let batch = detailed_of(std::slice::from_ref(&bad));

    let (_, err) = bridge.insert_chain(&batch);
    let err = err.expect("expected SideChainRejected");
    let rejected = side_chain_rejected(&err).expect("SideChainRejected");
    assert_eq!(err.verifier_error(), Some(&VerifierError::MDataMustBeZero));
    assert_eq!(rejected.momentum, bad.identifier());
    assert_eq!(counting.rollbacks(), 0);
    expect_chain_equals(&z.chain(), &before);

    let (_, err2) = bridge.insert_chain(&batch);
    let err2 = err2.expect("retry known invalid");
    assert!(err2.is_side_chain_known_invalid());
    assert!(side_chain_rejected(&err2).is_some());
    assert_eq!(counting.rollbacks(), 0);
    expect_chain_equals(&z.chain(), &before);

    let desc = detailed_of(&[bad.clone(), attacker_momentum(&bad, 8)]);
    let (_, err3) = bridge.insert_chain(&desc);
    assert!(err3.unwrap().is_side_chain_known_invalid());
    assert_eq!(counting.rollbacks(), 0);
    expect_chain_equals(&z.chain(), &before);
    z.stop_panic();
}

/// go-zenon-v1 `isPureHashCommittedHeaderVerdict`: whether the producer was elected is asked
/// again every time, on an extension and on a side chain. The peer is quarantined all the same.
#[tokio::test]
async fn test_insert_chain_verdict_on_the_producer_is_not_remembered() {
    let z = new_mock_zenon();
    z.insert_momentums_to(6);
    let (counting, _v, bridge) = new_side_chain_bridge(&z);
    let before = snapshot_chain(&z.chain());
    let producer = Faults {
        producer: true,
        ..Faults::default()
    };
    let extension = with_faults(&z, &empty_fork(&z, 6, 7)[0], producer);
    let head = attacker_momentum(&momentum_at(&z.chain(), 5), 6);
    let side = [head.clone(), attacker_momentum(&head, 7)];

    for batch in [vec![extension], detailed_of(&side)] {
        for _ in 0..2 {
            let (index, err) = bridge.insert_chain(&batch);
            let err = err.expect("not the elected producer");
            assert_eq!(index, 0);
            assert!(side_chain_rejected(&err).is_some(), "{err:?}");
            assert_eq!(err.verifier_error(), Some(&VerifierError::MProducerInvalid));
            assert!(bridge.rejected_candidates().is_empty());
            expect_quarantined_by(Arc::clone(&bridge) as Arc<dyn ChainBridge>, &err, true).await;
        }
    }
    assert_eq!(counting.rollbacks(), 0);
    expect_chain_equals(&z.chain(), &before);
    z.stop_panic();
}

/// `honest` with an account-block that spends more than its account has.
fn overspent(z: &Arc<MockZenonImpl>, honest: &Arc<DetailedMomentum>) -> Arc<DetailedMomentum> {
    clone_detailed_with(honest, |d| {
        let block = &mut d.account_blocks[0];
        block.amount = WireInt::from(i64::MAX);
        block.hash = block.compute_hash();
        block.signature = g::USER1.sign(block.hash.bytes()).to_vec();
        let mut momentum = d.momentum.clone();
        momentum.content = MomentumContent(vec![block.header()]);
        let key = elected_key(z, momentum.timestamp_time());
        d.momentum = signed_by(momentum, &key);
    })
}

/// go-zenon-v1 has no line of level error for an import, whatever a peer serves.
#[test]
fn test_insert_chain_what_a_peer_serves_is_no_error_of_this_node() {
    let z = new_mock_zenon();
    z.insert_momentums_to(6);
    let extension = build_fork(&z, 6, 9, 1);
    let fork = build_fork(&z, 4, 8, 2);
    let cases = [
        ("a gap", vec![extension[0].clone(), extension[2].clone()]),
        ("a parent that is not there", fork[1..].to_vec()),
        ("a refused block", vec![overspent(&z, &extension[0])]),
    ];
    for (what, batch) in cases {
        let (_c, _v, bridge) = new_side_chain_bridge(&z);
        let ((_, err), logs) = SaveLogs::of(|| bridge.insert_chain(&batch));
        assert!(err.is_some(), "{what}");
        assert!(logs.contains(" level=debug "), "{what}: {logs}");
        assert!(!logs.contains(" level=error "), "{what}: {logs}");
    }
    z.stop_panic();
}

/// go-zenon-v1 blames the peer for every account-block that fails to execute, and never holds it
/// against the hash of the momentum.
#[tokio::test]
async fn test_insert_chain_block_the_vm_refuses_is_a_body_failure() {
    let z = new_mock_zenon();
    z.insert_momentums_to(6);
    let honest = build_fork(&z, 6, 7, 1).remove(0);
    let overspent = overspent(&z, &honest);
    let (_c, _v, bridge) = new_side_chain_bridge(&z);
    let before = snapshot_chain(&z.chain());

    for delivery in 1..=2 {
        let (_, err) = bridge.insert_chain(&[Arc::clone(&overspent)]);
        let err = err.expect("more than the balance");
        assert!(err.is_vm_error(VmError::InsufficientBalance), "{err:?}");
        let failed =
            uncommitted_body(&err).unwrap_or_else(|| panic!("delivery {delivery}: {err:?}"));
        assert_eq!(failed.momentum, overspent.momentum.identifier());
        expect_quarantined_by(Arc::clone(&bridge) as Arc<dyn ChainBridge>, &err, true).await;
        expect_chain_equals(&z.chain(), &before);
    }
    assert!(bridge.insert_chain(&[honest]).1.is_none());
    z.stop_panic();
}

#[test]
fn test_insert_chain_pool_state_does_not_colour_a_remembered_verdict() {
    for mode in [
        "empty pool",
        "genuine copy and descendant",
        "competing chain",
    ] {
        let f = new_restore_fixture(false);
        let pool_blocks: Option<Vec<AccountBlock>> = match mode {
            "empty pool" => None,
            "genuine copy and descendant" => {
                assert!(f
                    .bridge
                    .add_account_blocks(
                        std::slice::from_ref(&f.receive.block),
                        &CancellationToken::new()
                    )
                    .refusal
                    .map_or(Ok(()), Err)
                    .is_ok());
                let desc = f.generate_receive(&f.sends[1]);
                let desc_block = desc.block.clone();
                f.add_to_pool(desc);
                Some(vec![f.receive.block.clone(), desc_block])
            }
            "competing chain" => {
                let first = f.generate_receive(&f.sends[1]);
                let first_block = first.block.clone();
                f.add_to_pool(first);
                let second = f.generate_receive(&f.sends[0]);
                let second_block = second.block.clone();
                f.add_to_pool(second);
                assert_ne!(first_block.hash, f.receive.block.hash);
                let send = f.generate_send();
                f.add_to_pool(send);
                Some(vec![first_block, second_block])
            }
            _ => unreachable!(),
        };

        let pool_before =
            f.z.chain()
                .get_frontier_account_store(g::USER2.address)
                .identifier()
                .unwrap();
        let tampered = f.tampered_momentum();

        // A non-empty momentum's ChangesHash mismatch is a C3 `UncommittedBody` (not
        // remembered), whatever the pool holds.
        let (_, err) = f.bridge.insert_chain(&[Arc::clone(&tampered)]);
        let err = err.expect("tampered must reject");
        let rejected = uncommitted_body(&err).unwrap_or_else(|| panic!("{mode}: {err:?}"));
        assert!(err
            .to_string()
            .contains(&VerifierError::MChangesHashInvalid.to_string()));
        assert_eq!(rejected.momentum, f.detailed.momentum.identifier());
        assert_eq!(
            f.z.chain()
                .get_frontier_momentum_store()
                .unwrap()
                .identifier()
                .unwrap(),
            f.previous
        );
        assert_eq!(
            f.z.chain()
                .get_frontier_account_store(g::USER2.address)
                .identifier()
                .unwrap(),
            pool_before
        );
        if let Some(ref expected) = pool_blocks {
            let refs: Vec<&AccountBlock> = expected.iter().collect();
            f.expect_pool_chain_for(g::USER2.address, &refs);
        }

        // Re-verified on retry (never remembered) and refused with the same verdict.
        let (_, err2) = f.bridge.insert_chain(&[tampered]);
        let err2 = err2.expect("tampered must be refused again");
        let again = uncommitted_body(&err2).unwrap_or_else(|| panic!("{mode}: {err2:?}"));
        assert_eq!(again.momentum, f.detailed.momentum.identifier());
        assert!(err2
            .to_string()
            .contains(&VerifierError::MChangesHashInvalid.to_string()));
        assert_eq!(
            f.z.chain()
                .get_frontier_account_store(g::USER2.address)
                .identifier()
                .unwrap(),
            pool_before
        );

        assert!(f
            .bridge
            .insert_chain(&[Arc::clone(&f.detailed)])
            .1
            .is_none());
        assert_eq!(
            f.z.chain()
                .get_frontier_momentum_store()
                .unwrap()
                .identifier()
                .unwrap(),
            f.detailed.momentum.identifier()
        );
        f.z.stop_panic();
    }
}

#[tokio::test]
async fn test_insert_chain_extension_rejection_is_remembered_and_quarantines_the_peer() {
    let z = new_mock_zenon();
    z.insert_momentums_to(6);
    let (_c, _v, bridge) = new_side_chain_bridge(&z);
    let frontier = momentum_at(&z.chain(), 6);
    let bad_ext = producer_momentum(&z, &frontier, 7);
    let ext_batch = detailed_of(&[bad_ext.clone(), attacker_momentum(&bad_ext, 8)]);
    let (_, err) = bridge.insert_chain(&ext_batch);
    let err = err.expect("bad extension rejected");
    assert!(side_chain_rejected(&err).is_some());
    expect_quarantined_by(Arc::clone(&bridge) as Arc<dyn ChainBridge>, &err, true).await;
    let (_, err2) = bridge.insert_chain(&ext_batch);
    assert!(err2.as_ref().unwrap().is_side_chain_known_invalid());
    z.stop_panic();
}

#[test]
fn test_add_account_blocks_refuses_stale_embedded_head_while_preserving_local_and_momentum_import()
{
    let z = new_mock_zenon();
    z.hold_inserts_for(Some(PILLAR_CONTRACT));

    let send = z
        .insert_send_block(
            AccountBlock {
                address: g::PILLAR4.address,
                to_address: PILLAR_CONTRACT,
                data: ABI_PILLARS
                    .pack_method(DEPOSIT_QSR_METHOD_NAME, &[])
                    .unwrap(),
                token_standard: QSR_TOKEN_STANDARD,
                amount: WireInt::from_u256(PILLAR_QSR_STAKE_BASE_AMOUNT),
                ..AccountBlock::default()
            },
            None,
            SKIP_VM_CHANGES,
        )
        .unwrap();
    z.insert_new_momentum();
    let confirm_height = z
        .chain()
        .get_frontier_momentum_store()
        .unwrap()
        .get_block_confirmation_height(send.hash)
        .unwrap();
    assert!(confirm_height > 0);
    let confirm_momentum = momentum_at(&z.chain(), confirm_height);

    z.insert_momentums_to(confirm_height + 360);
    let pillar_store = z.chain().get_frontier_account_store(PILLAR_CONTRACT);
    let mailbox = z.chain().get_frontier_momentum_store().unwrap();
    let mailbox = mailbox.account_mailbox(PILLAR_CONTRACT);
    let head = pillar_store.sequencer_front(&mailbox).unwrap();
    assert_eq!(
        head.as_ref().map(|b| b.hash_height.hash),
        Some(send.hash),
        "expected PillarContract queue head to be send"
    );

    let guarded = chain_hooks(&z.chain());
    let cs: Arc<dyn Consensus> = z.consensus();

    let supervisor = Arc::new(new_supervisor_with_params(
        Some(z.chain()),
        Some(Arc::clone(&cs)),
        z.params(),
    ));
    let verifier: Arc<dyn Verifier> = Arc::new(new_verifier_with_params(
        z.chain(),
        Some(Arc::clone(&cs)),
        make_canonical_plasma_fn(z.params()),
        z.params(),
    ));
    let bridge = Arc::new(new_chain_bridge_with_clock(
        z.chain(),
        Arc::new(ConsensusVerifierAdapter(Arc::clone(&cs))),
        verifier,
        Arc::clone(&supervisor),
        panic_fatal_handler_of(&z),
        tokio_now(),
    ));
    guarded.reset_counts();

    let frontier = momentum_at(&z.chain(), confirm_height + 360);
    let pillar_prev = pillar_store.identifier().unwrap();
    let mut crafted = AccountBlock {
        version: 1,
        chain_identifier: frontier.chain_identifier,
        block_type: BLOCK_TYPE_CONTRACT_RECEIVE,
        address: PILLAR_CONTRACT,
        height: pillar_prev.height + 1,
        previous_hash: pillar_prev.hash,
        momentum_acknowledged: confirm_momentum.identifier(),
        from_block_hash: send.hash,
        changes_hash: Hash::new(b"tampered"),
        ..AccountBlock::default()
    };
    crafted.hash = crafted.compute_hash();

    for i in 0..3 {
        let err =
            bridge.add_account_blocks(std::slice::from_ref(&crafted), &CancellationToken::new());
        assert!(
            err.refusal.is_some(),
            "attempt {i}: stale embedded gossip head must be refused"
        );
    }
    assert_eq!(
        guarded.get_momentum_store_calls(),
        0,
        "stale embedded gossip must not trigger historical rollback"
    );

    // Local GenerateAutoReceive must still succeed at any gap and open the
    // historical momentum store only once (reusing it for FixedPillarReaderForStore).
    let exec = supervisor.generate_auto_receive(&send).unwrap();
    assert!(exec.returned_error.is_none());
    assert_eq!(
        guarded.get_momentum_store_count(confirm_momentum.identifier()),
        1
    );
    assert_eq!(guarded.get_momentum_store_calls(), 1);

    // Even the valid receive block is refused on standalone peer gossip at gap >= 360,
    // and refusing it must NOT drop later valid user blocks in the same peer batch.
    guarded.reset_counts();
    assert!(bridge
        .add_account_blocks(
            std::slice::from_ref(&exec.transaction.block),
            &CancellationToken::new()
        )
        .refusal
        .is_some());
    assert_eq!(guarded.get_momentum_store_calls(), 0);

    let gen_supervisor =
        new_supervisor_with_params(Some(z.chain()), Some(z.consensus()), z.params());
    let mut user_tpl = AccountBlock {
        block_type: BLOCK_TYPE_USER_SEND,
        address: g::USER1.address,
        to_address: g::USER2.address,
        token_standard: ZNN_TOKEN_STANDARD,
        amount: WireInt::from(1_i64),
        ..AccountBlock::default()
    };
    let sign_user1 = kp_signer(&g::USER1);
    let user_tx = gen_supervisor
        .generate_from_template(&mut user_tpl, Some(&*sign_user1))
        .unwrap();

    let user_snap = {
        let chain = z.chain();
        let insert = chain.acquire_insert("snapshot user pool before mixed peer batch");
        let s = chain.snapshot_uncommitted(&insert, &[g::USER1.address]);
        insert.unlock();
        s
    };

    guarded.reset_counts();
    assert!(
        bridge
            .add_account_blocks(
                &[exec.transaction.block.clone(), user_tx.block.clone()],
                &CancellationToken::new()
            )
            .refusal
            .is_some(),
        "mixed batch containing stale embedded receive must report policy error"
    );
    assert_eq!(guarded.get_momentum_store_calls(), 0);
    assert!(
        z.chain()
            .get_patch(user_tx.block.address, user_tx.block.identifier())
            .is_some(),
        "stale embedded receive refusal dropped subsequent valid user tx from same batch"
    );

    {
        let chain = z.chain();
        let insert = chain.acquire_insert("restore user pool after mixed peer batch");
        fail_if_err(chain.restore_uncommitted(&insert, Some(user_snap)));
        insert.unlock();
    }

    // Build a genuine producer-signed extension momentum containing the receive
    // without leaving the receive in the local pool, then test tampered
    // deliveries followed by the genuine delivery via InsertChain.
    let genuine = build_signed_extension_momentum(&z, vec![exec.transaction.clone()]);

    // 1. Tampered body under signed header -> C3 UncommittedBody(ErrABHashInvalid), 0 lookups.
    let mut tampered_body = exec.transaction.block.clone();
    tampered_body.data = b"tampered-body".to_vec();
    guarded.reset_counts();
    let (_, err) = bridge.insert_chain(&[Arc::new(DetailedMomentum {
        momentum: genuine.momentum.clone(),
        account_blocks: vec![tampered_body],
    })]);
    let err = err.expect("tampered body must reject");
    let rejected = uncommitted_body(&err).unwrap_or_else(|| panic!("{err:?}"));
    assert_eq!(rejected.momentum, genuine.momentum.identifier());
    assert!(
        err.to_string()
            .contains(&VerifierError::AbHashInvalid.to_string()),
        "got {err}"
    );
    assert_eq!(
        guarded.get_momentum_store_count(confirm_momentum.identifier()),
        0
    );

    // 2. Tampered unhashed signature field -> C3 UncommittedBody(ErrABSignatureMustBeZero), 0 lookups.
    let mut tampered_sig = exec.transaction.block.clone();
    tampered_sig.signature = b"invalid-embedded-signature".to_vec();
    guarded.reset_counts();
    let (_, err) = bridge.insert_chain(&[Arc::new(DetailedMomentum {
        momentum: genuine.momentum.clone(),
        account_blocks: vec![tampered_sig],
    })]);
    let err = err.expect("tampered sig must reject");
    let rejected = uncommitted_body(&err).unwrap_or_else(|| panic!("{err:?}"));
    assert_eq!(rejected.momentum, genuine.momentum.identifier());
    assert!(
        err.to_string()
            .contains(&VerifierError::AbSignatureMustBeZero.to_string()),
        "got {err}"
    );
    assert_eq!(
        guarded.get_momentum_store_count(confirm_momentum.identifier()),
        0
    );

    // 3. Repeated distinct deliveries with tampered ChangesHash -> C3 UncommittedBody,
    //    reconstruct at most once.
    for i in 0..4u8 {
        let mut tampered_ch = exec.transaction.block.clone();
        tampered_ch.changes_hash = Hash::new(&[b'a' + i, b'b', b'a', b'd']);
        guarded.reset_counts();
        let (_, err) = bridge.insert_chain(&[Arc::new(DetailedMomentum {
            momentum: genuine.momentum.clone(),
            account_blocks: vec![tampered_ch],
        })]);
        let err = err.expect("tampered changes hash must reject");
        let rejected = uncommitted_body(&err).unwrap_or_else(|| panic!("attempt {i}: {err:?}"));
        assert_eq!(
            rejected.momentum,
            genuine.momentum.identifier(),
            "attempt {i}"
        );
        assert!(
            err.to_string().contains("auto-receive")
                || err.to_string().contains("changes-hash")
                || err.to_string().contains("changes hash"),
            "attempt {i}: expected ErrAutoReceiveChangesHashMismatch, got {err}"
        );
        let want_store_calls = if i == 0 { 1 } else { 0 };
        assert_eq!(
            guarded.get_momentum_store_count(confirm_momentum.identifier()),
            want_store_calls,
            "attempt {i}"
        );
    }

    // 4. Genuine delivery of the same signed momentum imports cleanly.
    guarded.reset_counts();
    let (_, err) = bridge.insert_chain(&[Arc::new(DetailedMomentum {
        momentum: genuine.momentum.clone(),
        account_blocks: vec![exec.transaction.block.clone()],
    })]);
    assert!(err.is_none(), "genuine delivery failed: {err:?}");
    expect_frontier_at(&z.chain(), &genuine.momentum);
    assert_eq!(
        guarded.get_momentum_store_count(confirm_momentum.identifier()),
        1
    );

    let recv = z
        .chain()
        .get_frontier_momentum_store()
        .unwrap()
        .get_block_which_receives(send.hash)
        .unwrap();
    assert_eq!(
        recv.as_ref().map(|b| b.hash),
        Some(exec.transaction.block.hash)
    );
    z.hold_inserts_for(None);
    z.stop_panic();
}

// =============================================================================
// 7. chain_bridge_moved_test.go
// =============================================================================

#[test]
fn test_insert_chain_moved_reports_only_retained_progress() {
    // 1. Valid extension
    {
        let f = new_restore_fixture(false);
        let (_, moved, err) = f.bridge.insert_chain_moved(&[Arc::clone(&f.detailed)]);
        assert!(err.is_none());
        assert!(moved);
        f.z.stop_panic();
    }
    // 2. Rejected extension
    {
        let f = new_restore_fixture(false);
        let (_, moved, err) = f.bridge.insert_chain_moved(&[f.tampered_momentum()]);
        assert!(err.is_some());
        assert!(!moved);
        f.z.stop_panic();
    }
    // 3. Batch already known
    {
        let z = new_mock_zenon();
        z.insert_momentums_to(6);
        let (_c, _v, bridge) = new_side_chain_bridge(&z);
        let (_, moved, err) = bridge.insert_chain_moved(&prefetch_above(&z, 4, 6));
        assert!(err.is_none());
        assert!(!moved);
        z.stop_panic();
    }
    // 4. Rejected replacement restored, served again, then chain advances
    {
        let z = new_mock_zenon();
        z.insert_momentums_to(6);
        let ext = build_fork(&z, 6, 7, 1);
        let (counting, _v, bridge) = new_side_chain_bridge(&z);
        let before = snapshot_chain(&z.chain());
        let target = momentum_at(&z.chain(), 5);
        let head = producer_momentum(&z, &target, 6);
        let side = detailed_of(&[head.clone(), attacker_momentum(&head, 7)]);

        let (_, moved, err) = bridge.insert_chain_moved(&side);
        assert!(side_chain_rejected(err.as_ref().unwrap()).is_some());
        assert!(!moved);
        let rollbacks = counting.rollbacks();
        assert!(rollbacks > 0);
        expect_chain_equals(&z.chain(), &before);

        for _ in 0..3 {
            let (_, moved, err) = bridge.insert_chain_moved(&side);
            assert!(err.as_ref().unwrap().is_side_chain_known_invalid());
            assert!(!moved);
            assert_eq!(counting.rollbacks(), rollbacks);
        }

        let (_, moved, err) = bridge.insert_chain_moved(&ext);
        assert!(err.is_none());
        assert!(moved);
        expect_frontier_at(&z.chain(), &ext[0].momentum);
        z.stop_panic();
    }
    // 5. Valid replacement
    {
        let f = new_fork_fixture(6, 7);
        let (_c, _v, bridge) = new_side_chain_bridge(&f.z);
        let (_, moved, err) = bridge.insert_chain_moved(&f.fork);
        assert!(err.is_none());
        assert!(moved);
        expect_frontier_at(&f.z.chain(), &f.fork[1].momentum);
        f.z.stop_panic();
    }
    // 6. Kept prefix before failure
    {
        let f = new_fork_fixture(7, 9);
        let (_c, _v, bridge) = new_side_chain_bridge(&f.z);
        let mut candidates = f.fork[..3].to_vec();
        candidates.extend(invalid_tail(f.fork[2].momentum.clone(), 10));
        let (_, moved, err) = bridge.insert_chain_moved(&candidates);
        assert!(err.is_some());
        assert!(moved);
        expect_frontier_at(&f.z.chain(), &f.fork[2].momentum);
        f.z.stop_panic();
    }
}

// =============================================================================
// 8. chain_bridge_batch_test.go
// =============================================================================

fn altered(d: &Arc<DetailedMomentum>, f: impl FnOnce(&mut Momentum)) -> Arc<DetailedMomentum> {
    let mut m = d.momentum.clone();
    f(&mut m);
    Arc::new(DetailedMomentum {
        momentum: m,
        account_blocks: d.account_blocks.clone(),
    })
}

#[test]
fn test_insert_chain_batch_that_does_not_chain_is_blamed_on_the_break() {
    let z = new_mock_zenon();
    z.insert_momentums_to(6);
    let genuine = build_fork(&z, 6, 8, 1);
    let (counting, _v, bridge) = new_side_chain_bridge(&z);

    // Case A: index 0 is not what its hash names. The batch does not chain either, and Go checks
    // that first -> index 1, BatchRejected
    let mut garbage = unsigned_momentum(&momentum_at(&z.chain(), 6), 7);
    garbage.hash = Hash::new(b"a hash no momentum has");
    let (idx, err) = bridge.insert_chain(&[detailed_of(&[garbage])[0].clone(), genuine[1].clone()]);
    let err = err.expect("must refuse");
    assert_eq!(idx, 1);
    assert!(err.is_batch_rejected());
    assert!(err.quarantines_peer());
    assert!(!err.poisons_candidate_hash());
    assert!(err.to_string().contains("do not chain"));
    assert_eq!(counting.rollbacks(), 0);

    // Case B: two valid hashes that don't link -> index 1, BatchRejected(ERR_BATCH_REJECTED)
    let own = attacker_momentum(&momentum_at(&z.chain(), 6), 7);
    let (idx, err) = bridge.insert_chain(&[detailed_of(&[own])[0].clone(), genuine[1].clone()]);
    let err = err.expect("must refuse");
    assert_eq!(idx, 1);
    assert!(err.is_batch_rejected());
    assert!(err.quarantines_peer());
    assert!(err.to_string().contains("do not chain"));

    // Genuine still inserts
    assert!(bridge.insert_chain(&genuine).1.is_none());
    z.stop_panic();
}

#[test]
fn test_insert_chain_shape_refusal_is_a_verdict_on_the_batch() {
    let z = new_mock_zenon();
    z.insert_momentums_to(6);
    let (_c, _v, bridge) = new_side_chain_bridge(&z);

    let mut not_longer = prefetch_above(&z, 4, 5);
    not_longer.extend(build_fork(&z, 5, 6, 2));
    let (idx, err) = bridge.insert_chain(&not_longer);
    let err = err.expect("not longer refused");
    assert_eq!(idx, 1);
    assert!(err.is_batch_inconclusive());
    assert!(!err.quarantines_peer());

    let fork = build_fork(&z, 4, 6, 2);
    let (idx, err) = bridge.insert_chain(&fork[1..]);
    let err = err.expect("unlinkable refused");
    assert_eq!(idx, 0);
    assert!(err.is_batch_misplaced());
    assert!(!err.quarantines_peer());
    z.stop_panic();
}

/// Go reports the shape of the batch and does not look for a momentum that is not its hash.
#[test]
fn test_insert_chain_shape_refusal_is_not_blamed_on_a_candidate_that_is_not_its_hash() {
    let z = new_mock_zenon();
    z.insert_momentums_to(6);
    let (_c, _v, bridge) = new_side_chain_bridge(&z);

    let mut not_longer = prefetch_above(&z, 4, 5);
    not_longer.extend(build_fork(&z, 5, 6, 2));

    let mut bad_known = not_longer.clone();
    bad_known[0] = altered(&bad_known[0], |m| {
        m.data = b"not the data this momentum was hashed with".to_vec();
    });
    let (idx, err) = bridge.insert_chain(&bad_known);
    let err = err.expect("altered refused");
    assert_eq!(idx, 1);
    assert!(err.is_batch_inconclusive());
    assert!(!err.quarantines_peer());
    z.stop_panic();
}

// =============================================================================
// 9. chain_bridge_content_bound_test.go
// =============================================================================

fn content_blocks(n: usize, acknowledged: HashHeight) -> (MomentumContent, Vec<AccountBlock>) {
    let mut blocks = Vec::with_capacity(n);
    for i in 0..n {
        let mut b = AccountBlock {
            version: 1,
            chain_identifier: 1,
            block_type: BLOCK_TYPE_USER_SEND,
            address: g::USER1.address,
            to_address: g::USER2.address,
            height: (i + 1) as u64,
            momentum_acknowledged: acknowledged,
            token_standard: ZNN_TOKEN_STANDARD,
            amount: WireInt::from(1_i64),
            base_plasma: ACCOUNT_BLOCK_BASE_PLASMA,
            ..AccountBlock::default()
        };
        b.hash = b.compute_hash();
        blocks.push(b);
    }
    let content = MomentumContent::new(&blocks);
    let by_id: HashMap<HashHeight, AccountBlock> =
        blocks.into_iter().map(|b| (b.identifier(), b)).collect();
    let ordered: Vec<AccountBlock> = content
        .0
        .iter()
        .map(|h| by_id[&h.identifier()].clone())
        .collect();
    (content, ordered)
}

fn setup_dynamic_plasma_chain() -> (Arc<MockZenonImpl>, u64) {
    let dp_spork_id = {
        let probe = new_mock_zenon();
        let create = probe
            .insert_send_block(
                AccountBlock {
                    address: g::SPORK.address,
                    to_address: SPORK_CONTRACT,
                    data: ABI_SPORK
                        .pack_method(
                            SPORK_CREATE_METHOD_NAME,
                            &[
                                AbiValue::String("dynamic-plasma".into()),
                                AbiValue::String("Activates Dynamic Plasma".into()),
                            ],
                        )
                        .unwrap(),
                    ..AccountBlock::default()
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
        ProtocolParams::alphanet().with_spork_override(SporkKind::DynamicPlasma, dp_spork_id);
    params.max_account_blocks_in_momentum = 2;
    let dp_spork = params.spork_ids.dynamic_plasma;
    let z = new_mock_zenon_with_params(params);

    let create = z
        .insert_send_block(
            AccountBlock {
                address: g::SPORK.address,
                to_address: SPORK_CONTRACT,
                data: ABI_SPORK
                    .pack_method(
                        SPORK_CREATE_METHOD_NAME,
                        &[
                            AbiValue::String("dynamic-plasma".into()),
                            AbiValue::String("Activates Dynamic Plasma".into()),
                        ],
                    )
                    .unwrap(),
                ..AccountBlock::default()
            },
            None,
            SKIP_VM_CHANGES,
        )
        .unwrap();
    assert_eq!(create.hash, dp_spork_id);
    z.insert_new_momentum();
    z.insert_send_block(
        AccountBlock {
            address: g::SPORK.address,
            to_address: SPORK_CONTRACT,
            data: ABI_SPORK
                .pack_method(SPORK_ACTIVATE_METHOD_NAME, &[AbiValue::Hash(create.hash)])
                .unwrap(),
            ..AccountBlock::default()
        },
        None,
        SKIP_VM_CHANGES,
    );
    z.insert_new_momentum();
    z.insert_momentums_to(30);

    assert!(z
        .chain()
        .get_frontier_momentum_store()
        .unwrap()
        .is_spork_active(&dp_spork)
        .unwrap());

    let enforced = (2..=30u64)
        .find(|&h| {
            let m = momentum_at(&z.chain(), h);
            z.chain()
                .get_momentum_store(m.identifier())
                .unwrap()
                .is_spork_active(&dp_spork)
                .unwrap()
        })
        .expect("dynamic plasma became active");
    (z, enforced)
}

#[test]
fn test_insert_chain_imports_momentum_above_legacy_count_under_dynamic_plasma() {
    let (z, _) = setup_dynamic_plasma_chain();
    for _ in 0..3 {
        z.insert_send_block(
            AccountBlock {
                address: g::USER1.address,
                to_address: g::USER2.address,
                token_standard: ZNN_TOKEN_STANDARD,
                amount: WireInt::from(1_i64),
                ..AccountBlock::default()
            },
            None,
            SKIP_VM_CHANGES,
        );
    }
    z.insert_new_momentum();
    let frontier_m = z
        .chain()
        .get_frontier_momentum_store()
        .unwrap()
        .get_frontier_momentum()
        .unwrap()
        .unwrap();
    let detailed = Arc::new(
        z.chain()
            .get_frontier_momentum_store()
            .unwrap()
            .prefetch_momentum(&frontier_m)
            .unwrap(),
    );
    assert_eq!(detailed.account_blocks.len(), 3);
    let produced = snapshot_chain(&z.chain());
    {
        let chain = z.chain();
        let insert = chain.acquire_insert("rollback");
        fail_if_err(chain.rollback_to(&insert, frontier_m.previous()));
        fail_if_err(chain.rollback_cache_to(&insert, frontier_m.previous()));
        insert.unlock();
    }
    let (counting, _v, bridge) = new_side_chain_bridge(&z);
    assert!(bridge.insert_chain(&[detailed]).1.is_none());
    assert_eq!(counting.force_added().len(), 3);
    expect_chain_equals(&z.chain(), &produced);
    z.stop_panic();
}

#[test]
fn test_insert_chain_content_count_follows_activation_of_the_chain_extended() {
    let (z, enforced) = setup_dynamic_plasma_chain();
    let pre_target = momentum_at(&z.chain(), enforced - 1);
    let (content, blocks) = content_blocks(3, pre_target.identifier());
    let mut head = unsigned_momentum(&pre_target, pre_target.height + 1);
    head.version = 1;
    head.content = content;
    let kp = elected_key(&z, head.timestamp_time());
    head = signed_by(head, &kp);
    let mut side = vec![Arc::new(DetailedMomentum {
        momentum: head.clone(),
        account_blocks: blocks,
    })];
    side.extend(invalid_tail(head, 32));
    let (counting, verifier, bridge) = new_side_chain_bridge(&z);
    let (_, err) = bridge.insert_chain(&side);
    assert!(err
        .unwrap()
        .to_string()
        .contains(&VerifierError::MContentTooBig.to_string()));
    assert_eq!(verifier.momentums(), 1);
    assert_eq!(counting.rollbacks(), 0);
    z.stop_panic();
}

#[test]
fn test_insert_chain_content_count_at_the_plasma_budget() {
    // Activate DynamicPlasma with default legacy max_account_blocks_in_momentum (200)
    // so ceiling < legacy limit isolates the dynamic-plasma rules, matching Go 1:1.
    let dp_spork_id = {
        let probe = new_mock_zenon();
        let create = probe
            .insert_send_block(
                AccountBlock {
                    address: g::SPORK.address,
                    to_address: SPORK_CONTRACT,
                    data: ABI_SPORK
                        .pack_method(
                            SPORK_CREATE_METHOD_NAME,
                            &[
                                AbiValue::String("dynamic-plasma".into()),
                                AbiValue::String("Activates Dynamic Plasma".into()),
                            ],
                        )
                        .unwrap(),
                    ..AccountBlock::default()
                },
                None,
                SKIP_VM_CHANGES,
            )
            .unwrap();
        let id = create.hash;
        probe.stop_panic();
        id
    };

    let params =
        ProtocolParams::alphanet().with_spork_override(SporkKind::DynamicPlasma, dp_spork_id);
    let legacy_limit = params.max_account_blocks_in_momentum;
    let z = new_mock_zenon_with_params(params);

    let create = z
        .insert_send_block(
            AccountBlock {
                address: g::SPORK.address,
                to_address: SPORK_CONTRACT,
                data: ABI_SPORK
                    .pack_method(
                        SPORK_CREATE_METHOD_NAME,
                        &[
                            AbiValue::String("dynamic-plasma".into()),
                            AbiValue::String("Activates Dynamic Plasma".into()),
                        ],
                    )
                    .unwrap(),
                ..AccountBlock::default()
            },
            None,
            SKIP_VM_CHANGES,
        )
        .unwrap();
    z.insert_new_momentum();
    z.insert_send_block(
        AccountBlock {
            address: g::SPORK.address,
            to_address: SPORK_CONTRACT,
            data: ABI_SPORK
                .pack_method(SPORK_ACTIVATE_METHOD_NAME, &[AbiValue::Hash(create.hash)])
                .unwrap(),
            ..AccountBlock::default()
        },
        None,
        SKIP_VM_CHANGES,
    );
    z.insert_new_momentum();
    z.insert_momentums_to(30);

    let call = z.call_contract(AccountBlock {
        address: g::SPORK.address,
        to_address: PLASMA_CONTRACT,
        token_standard: ZERO_TOKEN_STANDARD,
        amount: WireInt::from(0_i64),
        data: ABI_PLASMA
            .pack_method(
                SET_VARIABLES_METHOD_NAME,
                &[
                    AbiValue::Uint64(MAX_BASE_PLASMA_IN_MOMENTUM_LOWER_LIMIT),
                    AbiValue::Uint64(MAX_BASE_PLASMA_IN_MOMENTUM_LOWER_LIMIT / 2),
                    AbiValue::Uint64(MAX_BASE_PLASMA_IN_MOMENTUM_LOWER_LIMIT / 2),
                    AbiValue::Uint8(10),
                    AbiValue::Uint8(20),
                ],
            )
            .unwrap(),
        ..AccountBlock::default()
    });
    let h = z
        .chain()
        .get_frontier_momentum_store()
        .unwrap()
        .identifier()
        .unwrap()
        .height;
    z.insert_momentums_to(h + 2);
    call.expect_error(None);

    let mstore = z.chain().get_frontier_momentum_store().unwrap();
    let cfg = mstore.get_plasma_variables().unwrap();
    assert_eq!(
        cfg.max_base_plasma_in_momentum,
        MAX_BASE_PLASMA_IN_MOMENTUM_LOWER_LIMIT
    );
    let ceiling = (cfg.max_base_plasma_in_momentum / ACCOUNT_BLOCK_BASE_PLASMA
        + max_contract_blocks(&cfg)) as usize;
    let paid_blocks = (cfg.max_base_plasma_in_momentum / ACCOUNT_BLOCK_BASE_PLASMA) as usize;
    assert!(
        ceiling < legacy_limit && paid_blocks + 1 < ceiling,
        "ceiling {ceiling} and paid_blocks {paid_blocks} do not isolate plasma rules"
    );
    let max_content = max_momentum_content_with_params(&mstore, &z.params()).unwrap() as usize;
    assert_eq!(max_content, ceiling);

    // Advance two momentums so side-chain target carries the lowered budget.
    let frontier_h = z
        .chain()
        .get_frontier_momentum_store()
        .unwrap()
        .identifier()
        .unwrap()
        .height;
    z.insert_momentums_to(frontier_h + 2);
    let original = snapshot_chain(&z.chain());
    let target = momentum_at(&z.chain(), frontier_h);
    let at_target = z
        .chain()
        .get_momentum_store(target.identifier())
        .unwrap()
        .get_plasma_variables()
        .unwrap();
    assert_eq!(
        at_target.max_base_plasma_in_momentum,
        cfg.max_base_plasma_in_momentum
    );

    let make_side_listing = |n: usize| {
        let (content, blocks) = content_blocks(n, target.identifier());
        let mut head = unsigned_momentum(&target, target.height + 1);
        head.version = DYNAMIC_PLASMA_MOMENTUM_VERSION;
        head.next_fusion_price = MIN_RESOURCE_PRICE;
        head.next_work_price = MIN_RESOURCE_PRICE;
        head.content = content;
        let kp = elected_key(&z, head.timestamp_time());
        head = signed_by(head, &kp);
        let mut side = vec![Arc::new(DetailedMomentum {
            momentum: head.clone(),
            account_blocks: blocks,
        })];
        side.extend(invalid_tail(head, frontier_h + 3));
        side
    };

    // Subtest 1: side chain at the count ceiling passes the count rule (hits block price check).
    {
        let (counting, verifier, bridge) = new_side_chain_bridge(&z);
        let (_, err) = bridge.insert_chain(&make_side_listing(ceiling));
        let err = err.expect("expected block price refusal");
        assert!(side_chain_rejected(&err).is_some());
        assert!(
            err.to_string()
                .contains(&VerifierError::MBlockPriceTooSmall.to_string()),
            "got {err}"
        );
        assert_eq!(verifier.momentums(), 1);
        assert_eq!(counting.rollbacks(), 0);
        assert!(counting.force_added().is_empty());
        assert!(z.chain().get_all_uncommitted_account_blocks().is_empty());
        expect_chain_equals(&z.chain(), &original);
    }

    // Subtest 2: side chain one over the count ceiling is refused on count.
    {
        let (counting, verifier, bridge) = new_side_chain_bridge(&z);
        let (_, err) = bridge.insert_chain(&make_side_listing(ceiling + 1));
        let err = err.expect("expected count refusal");
        assert!(side_chain_rejected(&err).is_some());
        assert!(
            err.to_string()
                .contains(&VerifierError::MContentTooBig.to_string()),
            "got {err}"
        );
        assert_eq!(verifier.momentums(), 1);
        assert_eq!(counting.rollbacks(), 0);
        assert!(counting.force_added().is_empty());
        assert!(z.chain().get_all_uncommitted_account_blocks().is_empty());
        expect_chain_equals(&z.chain(), &original);
    }

    // Subtest 3: extending momentum one over the count ceiling is refused before pool work.
    // Deliberately unsigned (matching Go `extendingListing`) to pin count-before-signature precedence.
    {
        let cur_frontier = z
            .chain()
            .get_frontier_momentum_store()
            .unwrap()
            .get_frontier_momentum()
            .unwrap()
            .unwrap();
        let (content, blocks) = content_blocks(ceiling + 1, cur_frontier.identifier());
        let mut head = unsigned_momentum(&cur_frontier, cur_frontier.height + 1);
        head.version = DYNAMIC_PLASMA_MOMENTUM_VERSION;
        head.next_fusion_price = MIN_RESOURCE_PRICE;
        head.next_work_price = MIN_RESOURCE_PRICE;
        head.content = content;
        head.hash = head.compute_hash();

        let (counting, verifier, bridge) = new_side_chain_bridge(&z);
        let (_, err) = bridge.insert_chain(&[Arc::new(DetailedMomentum {
            momentum: head,
            account_blocks: blocks,
        })]);
        let err = err.expect("expected count refusal on extension");
        assert!(side_chain_rejected(&err).is_some());
        assert!(
            err.to_string()
                .contains(&VerifierError::MContentTooBig.to_string()),
            "got {err}"
        );
        assert_eq!(verifier.momentums(), 0);
        assert_eq!(counting.rollbacks(), 0);
        assert!(counting.force_added().is_empty());
        assert!(z.chain().get_all_uncommitted_account_blocks().is_empty());
        expect_chain_equals(&z.chain(), &original);
    }

    // Queue paid_blocks + 1 sends for Subtests 4 and 5.
    let mut sends = Vec::with_capacity(paid_blocks + 1);
    for _ in 0..(paid_blocks + 1) {
        let s = z
            .insert_send_block(
                AccountBlock {
                    address: g::USER1.address,
                    to_address: g::USER2.address,
                    token_standard: ZNN_TOKEN_STANDARD,
                    amount: WireInt::from(1_i64),
                    ..AccountBlock::default()
                },
                None,
                SKIP_VM_CHANGES,
            )
            .unwrap();
        sends.push(s);
    }

    // Subtest 4: momentum one paid send over the plasma budget is refused; pending sends survive.
    {
        let before = snapshot_chain(&z.chain());
        assert_eq!(
            z.chain().get_all_uncommitted_account_blocks().len(),
            sends.len()
        );
        let cur_frontier = z
            .chain()
            .get_frontier_momentum_store()
            .unwrap()
            .get_frontier_momentum()
            .unwrap()
            .unwrap();
        let content = MomentumContent::new(&sends);
        let by_id: HashMap<HashHeight, AccountBlock> =
            sends.iter().map(|b| (b.identifier(), b.clone())).collect();
        let ordered: Vec<AccountBlock> = content
            .0
            .iter()
            .map(|h| by_id[&h.identifier()].clone())
            .collect();
        let mut head = unsigned_momentum(&cur_frontier, cur_frontier.height + 1);
        head.version = DYNAMIC_PLASMA_MOMENTUM_VERSION;
        head.next_fusion_price = MIN_RESOURCE_PRICE;
        head.next_work_price = MIN_RESOURCE_PRICE;
        head.content = content;
        let kp = elected_key(&z, head.timestamp_time());
        head = signed_by(head, &kp);

        let (counting, _v, bridge) = new_side_chain_bridge(&z);
        let (_, err) = bridge.insert_chain(&[Arc::new(DetailedMomentum {
            momentum: head,
            account_blocks: ordered,
        })]);
        let err = err.expect("over-budget paid sends must be refused");
        assert!(side_chain_rejected(&err).is_some());
        assert!(
            err.to_string()
                .contains(&VerifierError::MContentTooBig.to_string()),
            "got {err}"
        );
        expect_chain_equals(&z.chain(), &before);
        assert_eq!(counting.rollbacks(), 0);
        assert_eq!(
            z.chain().get_all_uncommitted_account_blocks().len(),
            sends.len()
        );
        for send in &sends {
            let stored = z
                .chain()
                .get_frontier_account_store(send.address)
                .by_height(send.height)
                .unwrap();
            assert!(
                stored.as_ref().is_some_and(|b| b.equal_bytes(send)),
                "pending send lost or changed"
            );
        }
    }

    // Subtest 5: momentum spending exactly the plasma budget imports cleanly.
    {
        z.insert_new_momentum();
        let frontier_m = z
            .chain()
            .get_frontier_momentum_store()
            .unwrap()
            .get_frontier_momentum()
            .unwrap()
            .unwrap();
        let detailed = Arc::new(
            z.chain()
                .get_frontier_momentum_store()
                .unwrap()
                .prefetch_momentum(&frontier_m)
                .unwrap(),
        );
        assert_eq!(detailed.account_blocks.len(), paid_blocks);
        let spent: u64 = detailed.account_blocks.iter().map(|b| b.base_plasma).sum();
        assert_eq!(spent, cfg.max_base_plasma_in_momentum);
        let produced = snapshot_chain(&z.chain());
        {
            let chain = z.chain();
            let insert = chain.acquire_insert("rollback");
            fail_if_err(chain.rollback_to(&insert, frontier_m.previous()));
            fail_if_err(chain.rollback_cache_to(&insert, frontier_m.previous()));
            insert.unlock();
        }

        let (counting, _v, bridge) = new_side_chain_bridge(&z);
        let (_, err) = bridge.insert_chain(&[Arc::clone(&detailed)]);
        assert!(err.is_none(), "exact-budget momentum failed: {err:?}");
        assert_eq!(counting.force_added().len(), paid_blocks);
        expect_chain_equals(&z.chain(), &produced);
        // The remaining queued send (paid_blocks + 1 - paid_blocks == 1) was evicted by
        // rollback before re-import, so the pool is empty matching Go's expectImported.
        assert!(z.chain().get_all_uncommitted_account_blocks().is_empty());
        for block in &detailed.account_blocks {
            let stored = z
                .chain()
                .get_frontier_account_store(block.address)
                .by_height(block.height)
                .unwrap();
            assert!(stored.as_ref().is_some_and(|b| b.equal_bytes(block)));
        }
    }

    z.stop_panic();
}

#[test]
fn test_insert_chain_oversized_content_is_refused_before_pool_work() {
    let mut params = ProtocolParams::alphanet();
    params.max_account_blocks_in_momentum = 2;
    let z = new_mock_zenon_with_params(params);
    z.insert_momentums_to(4);
    let frontier = momentum_at(&z.chain(), 4);
    let (content, blocks) = content_blocks(3, frontier.identifier());
    let mut head = unsigned_momentum(&frontier, frontier.height + 1);
    head.content = content;
    let kp = elected_key(&z, head.timestamp_time());
    head = signed_by(head, &kp);
    let (counting, _v, bridge) = new_side_chain_bridge(&z);
    let (_, err) = bridge.insert_chain(&[Arc::new(DetailedMomentum {
        momentum: head,
        account_blocks: blocks,
    })]);
    assert!(err
        .unwrap()
        .to_string()
        .contains(&VerifierError::MContentTooBig.to_string()));
    assert!(counting.force_added().is_empty());
    z.stop_panic();
}

#[test]
fn test_insert_chain_oversized_side_chain_is_refused_before_rollback() {
    let mut params = ProtocolParams::alphanet();
    params.max_account_blocks_in_momentum = 2;
    let z = new_mock_zenon_with_params(params);
    z.insert_momentums_to(6);
    let target = momentum_at(&z.chain(), 5);
    let (content, blocks) = content_blocks(3, target.identifier());
    let mut head = unsigned_momentum(&target, target.height + 1);
    head.content = content;
    let kp = elected_key(&z, head.timestamp_time());
    head = signed_by(head, &kp);
    let mut side = vec![Arc::new(DetailedMomentum {
        momentum: head.clone(),
        account_blocks: blocks,
    })];
    side.extend(invalid_tail(head, 7));
    let (counting, _v, bridge) = new_side_chain_bridge(&z);
    let (_, err) = bridge.insert_chain(&side);
    assert!(err
        .unwrap()
        .to_string()
        .contains(&VerifierError::MContentTooBig.to_string()));
    assert_eq!(counting.rollbacks(), 0);
    z.stop_panic();
}

#[test]
fn test_insert_chain_remembered_verdict_refuses_retry() {
    let (z, enforced) = setup_dynamic_plasma_chain();
    let original = snapshot_chain(&z.chain());
    let post_target = momentum_at(&z.chain(), enforced);
    let mut head = unsigned_momentum(&post_target, post_target.height + 1);
    head.version = DYNAMIC_PLASMA_MOMENTUM_VERSION;
    head.next_fusion_price = 2 * MIN_RESOURCE_PRICE;
    head.next_work_price = MIN_RESOURCE_PRICE;
    let kp = elected_key(&z, head.timestamp_time());
    head = signed_by(head, &kp);
    let mut batch = detailed_of(std::slice::from_ref(&head));
    batch.extend(invalid_tail(head, 32));

    let (counting, verifier, bridge) = new_side_chain_bridge(&z);
    let (_, err) = bridge.insert_chain(&batch);
    let err = err.expect("expected dynamic-plasma verdict");
    assert!(side_chain_rejected(&err).is_some());
    assert!(matches!(
        err.verifier_error(),
        Some(VerifierError::MFusionPriceMismatch { .. })
    ));
    assert_eq!(verifier.momentums(), 1);
    assert_eq!(counting.rollbacks(), 0);
    expect_chain_equals(&z.chain(), &original);

    let (_, err2) = bridge.insert_chain(&batch);
    assert!(err2.unwrap().is_side_chain_known_invalid());
    assert_eq!(verifier.momentums(), 1);
    assert!(counting.force_added().is_empty());
    assert_eq!(counting.rollbacks(), 0);
    expect_chain_equals(&z.chain(), &original);
    z.stop_panic();
}

#[test]
fn test_insert_chain_store_error_inside_content_check_stays_unclassified() {
    let (z, enforced) = setup_dynamic_plasma_chain();
    let post_target = momentum_at(&z.chain(), enforced);
    let (content, blocks) = content_blocks(3, post_target.identifier());
    let mut head = unsigned_momentum(&post_target, post_target.height + 1);
    head.version = DYNAMIC_PLASMA_MOMENTUM_VERSION;
    head.next_fusion_price = MIN_RESOURCE_PRICE;
    head.next_work_price = MIN_RESOURCE_PRICE;
    head.content = content;
    let kp = elected_key(&z, head.timestamp_time());
    head = signed_by(head, &kp);
    let mut post_side = vec![Arc::new(DetailedMomentum {
        momentum: head.clone(),
        account_blocks: blocks,
    })];
    post_side.extend(invalid_tail(head, 32));

    let armed = Arc::new(AtomicBool::new(true));
    let armed_clone = Arc::clone(&armed);
    let params_for_plasma = z.params();
    let flaky_plasma: CanonicalBasePlasmaFunc = Arc::new(move |chain_opt, block| {
        if armed_clone.load(Ordering::SeqCst) {
            return Err(VerifierError::Other(
                "test: momentum store read failed".into(),
            ));
        }
        canonical_base_plasma_with_params(chain_opt.unwrap(), block, Arc::clone(&params_for_plasma))
            .map_err(VmExecError::into_verifier_error)
    });
    let (verifier, bridge) = bridge_on_with_plasma(&z, flaky_plasma);
    let (_, err) = bridge.insert_chain(&post_side);
    let err = err.expect("store error");
    assert!(err.to_string().contains("test: momentum store read failed"));
    assert!(side_chain_rejected(&err).is_none());
    assert_eq!(verifier.momentums(), 1);

    // Healthy read -> re-verifies and hits ErrMBlockPriceTooSmall
    armed.store(false, Ordering::SeqCst);
    let (_, err) = bridge.insert_chain(&post_side);
    assert!(err
        .unwrap()
        .to_string()
        .contains(&VerifierError::MBlockPriceTooSmall.to_string()));
    assert_eq!(verifier.momentums(), 2);
    z.stop_panic();
}

// =============================================================================
// 10. download_attribution_test.go
// =============================================================================

fn local_hashes(z: &Arc<MockZenonImpl>) -> Vec<Hash> {
    let h = z
        .chain()
        .get_frontier_momentum_store()
        .unwrap()
        .identifier()
        .unwrap()
        .height;
    (1..=h).map(|i| momentum_at(&z.chain(), i).hash).collect()
}

fn with_branch(chain: &[Hash], shared: usize, branch: &[Arc<DetailedMomentum>]) -> Vec<Hash> {
    let mut out = chain[..shared].to_vec();
    out.extend(branch.iter().map(|d| d.momentum.hash));
    out
}

fn advertise_hashes(chain: &[Hash], from: u64, count: usize) -> Vec<Hash> {
    let head = chain.len() as u64;
    if from > head || count == 0 {
        return vec![];
    }
    let last = (from + count as u64 - 1).min(head);
    let mut reply = Vec::new();
    let mut h = last;
    while h >= from && h >= 1 {
        reply.push(chain[(h - 1) as usize]);
        if h == 1 {
            break;
        }
        h -= 1;
    }
    reply
}

fn pick_blocks(hashes: &[Hash], have: &[Arc<DetailedMomentum>]) -> Vec<Arc<DetailedMomentum>> {
    let mut reply = Vec::new();
    for &hash in hashes {
        for d in have {
            if d.momentum.hash == hash {
                reply.push(Arc::clone(d));
            }
        }
    }
    reply
}

/// A downloader over a real chain, with the peers it held something against.
struct DownloadHarness {
    downloader: Arc<Downloader>,
    /// Disconnected for a failed import.
    dropped: Arc<Mutex<Vec<String>>>,
    /// Quarantined, for a forged delivery or a rejected momentum.
    quarantined: Arc<Mutex<Vec<String>>>,
}

type HashScript = Box<dyn Fn(u64, usize) -> Option<Vec<Hash>> + Send + Sync>;
type BlockScript = Box<dyn Fn(&[Hash]) -> Option<Vec<Arc<DetailedMomentum>>> + Send + Sync>;

/// A peer that answers from a script after a moment, `None` being no answer.
struct ScriptedPeer {
    id: String,
    height: u64,
    hashes: HashScript,
    blocks: BlockScript,
    downloader: Weak<Downloader>,
}

impl SyncPeer for ScriptedPeer {
    fn id(&self) -> &str {
        &self.id
    }
    fn height(&self) -> u64 {
        self.height
    }
    fn request_hashes(&self, from: u64, count: usize) -> BoxFuture<'_, Result<(), ProtoError>> {
        Box::pin(async move {
            tokio::time::sleep(Duration::from_millis(1)).await;
            if let Some(reply) = (self.hashes)(from, count) {
                let downloader = self.downloader.upgrade().expect("downloader");
                downloader.deliver_hashes(&self.id, &reply);
            }
            Ok(())
        })
    }
    fn request_blocks(&self, hashes: Vec<Hash>) -> BoxFuture<'_, Result<(), ProtoError>> {
        Box::pin(async move {
            tokio::time::sleep(Duration::from_millis(1)).await;
            if let Some(reply) = (self.blocks)(&hashes) {
                let downloader = self.downloader.upgrade().expect("downloader");
                downloader.deliver_blocks(&self.id, &reply);
            }
            Ok(())
        })
    }
}

impl DownloadHarness {
    /// Imports as the protocol manager does.
    fn new(bridge: Arc<dyn ChainBridge>) -> Self {
        let dropped = Arc::new(Mutex::new(Vec::new()));
        let quarantined = Arc::new(Mutex::new(Vec::new()));
        let quarantine = Arc::new(PeerQuarantine::new(
            PEER_QUARANTINE_PERIOD,
            PEER_QUARANTINE_CAP,
            tokio_now(),
        ));
        let (b1, b2, b3) = (Arc::clone(&bridge), Arc::clone(&bridge), bridge);
        let (d_drop, d_reject, d_import) = (
            Arc::clone(&dropped),
            Arc::clone(&quarantined),
            Arc::clone(&quarantined),
        );
        let downloader = Downloader::new(DownloaderConfig {
            height: Arc::new(move || b1.current_block().unwrap().height),
            has_momentum: Arc::new(move |h| b2.has_block(h)),
            import: Arc::new(move |attribution: &BatchAttribution, momentums| {
                let (index, imported, err) = b3.insert_chain_moved(momentums);
                let failure = err.map(|err| {
                    let culprit = attribution.culprit(momentums, index, &err).cloned();
                    if let Some(id) = culprit.as_ref().filter(|_| err.quarantines_peer()) {
                        d_import.lock().push(id.to_string());
                    }
                    ImportFailure {
                        err,
                        momentum: momentums[index].momentum.hash,
                        culprit,
                    }
                });
                ImportOutcome { imported, failure }
            }),
            quarantine,
            spill_dir: None,
            min_peers: 0,
            drop_peer: Arc::new(move |id| d_drop.lock().push(id.to_string())),
            reject_peer: Arc::new(move |id, _| d_reject.lock().push(id.to_string())),
            fatal: panic_fatal_handler(),
            now: tokio_now(),
        });
        Self {
            downloader,
            dropped,
            quarantined,
        }
    }

    fn add(
        &self,
        id: &str,
        height: usize,
        hashes: HashScript,
        blocks: BlockScript,
    ) -> Arc<ScriptedPeer> {
        let peer = Arc::new(ScriptedPeer {
            id: id.to_string(),
            height: height as u64,
            hashes,
            blocks,
            downloader: Arc::downgrade(&self.downloader),
        });
        self.downloader
            .register_peer(Arc::clone(&peer) as Arc<dyn SyncPeer>);
        peer
    }

    /// Adds a peer that lists `remote` and has `blocks`.
    fn add_serving(
        &self,
        id: &str,
        remote: &[Hash],
        blocks: &[Arc<DetailedMomentum>],
    ) -> Arc<ScriptedPeer> {
        self.add(id, remote.len(), lists(remote), serves(blocks))
    }

    async fn sync(&self, origin: &Arc<ScriptedPeer>) -> Result<(), ProtoError> {
        let origin = Arc::clone(origin) as Arc<dyn SyncPeer>;
        tokio::time::timeout(
            Duration::from_secs(60),
            self.downloader.synchronise_with(origin),
        )
        .await
        .expect("session did not end")
    }

    #[track_caller]
    fn expect_blamed(&self, dropped: &[&str], quarantined: &[&str]) {
        assert_eq!(*self.dropped.lock(), dropped, "dropped");
        assert_eq!(*self.quarantined.lock(), quarantined, "quarantined");
    }
}

fn lists(remote: &[Hash]) -> HashScript {
    let remote = remote.to_vec();
    Box::new(move |from, count| Some(advertise_hashes(&remote, from, count)))
}

fn serves(blocks: &[Arc<DetailedMomentum>]) -> BlockScript {
    let blocks = blocks.to_vec();
    Box::new(move |hashes| Some(pick_blocks(hashes, &blocks)))
}

#[tokio::test]
async fn test_download_genuine_extension_from_two_peers_drops_nobody() {
    let z = new_mock_zenon();
    z.insert_momentums_to(6);
    let genuine = build_fork(&z, 6, 8, 1);
    let (_c, _v, bridge) = new_side_chain_bridge(&z);
    let dl = DownloadHarness::new(bridge);
    let remote = with_branch(&local_hashes(&z), 6, &genuine);
    // The origin leaves the last momentum to the other peer.
    let origin = dl.add("origin", 8, lists(&remote), serves(&genuine[..1]));
    dl.add_serving("supplier", &remote, &genuine);

    dl.sync(&origin).await.expect("session");
    dl.expect_blamed(&[], &[]);
    expect_frontier_at(&z.chain(), &genuine[1].momentum);
    z.stop_panic();
}

/// The supplier is out as soon as its altered momentum arrives, before anything is imported. The
/// origin, whose list was sound, goes on.
#[tokio::test]
async fn test_download_altered_bytes_under_a_listed_hash_are_blamed_on_their_deliverer() {
    let z = new_mock_zenon();
    z.insert_momentums_to(6);
    let genuine = build_fork(&z, 6, 8, 1);
    let changed: Vec<Arc<DetailedMomentum>> = genuine
        .iter()
        .map(|d| {
            altered(d, |m| {
                m.previous_hash = Hash::new(b"not the previous momentum");
            })
        })
        .collect();
    let (_c, _v, bridge) = new_side_chain_bridge(&z);
    let dl = DownloadHarness::new(bridge);
    let remote = with_branch(&local_hashes(&z), 6, &genuine);

    // The origin serves the last momentum only once the supplier was asked for it.
    let supplier_asked = Arc::new(AtomicBool::new(false));
    let (asked, have) = (Arc::clone(&supplier_asked), genuine.clone());
    let origin_blocks: BlockScript = Box::new(move |hashes| {
        let all = asked.load(Ordering::SeqCst);
        Some(pick_blocks(hashes, if all { &have } else { &have[..1] }))
    });
    let asked = Arc::clone(&supplier_asked);
    let supplier_blocks: BlockScript = Box::new(move |hashes| {
        asked.store(true, Ordering::SeqCst);
        Some(pick_blocks(hashes, &changed))
    });
    let origin = dl.add("origin", 8, lists(&remote), origin_blocks);
    dl.add("supplier", 8, lists(&remote), supplier_blocks);

    dl.sync(&origin).await.expect("session");
    assert!(supplier_asked.load(Ordering::SeqCst));
    dl.expect_blamed(&[], &["supplier"]);
    expect_frontier_at(&z.chain(), &genuine[1].momentum);
    z.stop_panic();
}

/// The local chain grows while a fork 30 deep is downloaded, which makes it too deep. As in
/// go-zenon-v1 that is held against the origin like any fork that can't be followed: it is
/// disconnected, but not quarantined.
#[tokio::test]
async fn test_download_branch_too_deep_only_because_the_local_chain_grew_drops_the_origin() {
    let z = new_mock_zenon();
    z.insert_momentums_to(40);
    let branch = build_fork(&z, 10, 42, 2);
    let (_c, _v, bridge) = new_side_chain_bridge(&z);
    let dl = DownloadHarness::new(bridge);
    let remote = with_branch(&local_hashes(&z), 10, &branch);

    // The second request is for the whole fork: the first momentum above the head fitted nowhere.
    let requests = AtomicUsize::new(0);
    let (z_grow, have) = (Arc::clone(&z), branch.clone());
    let origin_blocks: BlockScript = Box::new(move |hashes| {
        if requests.fetch_add(1, Ordering::SeqCst) == 1 {
            z_grow.insert_momentums_to(41);
        }
        Some(pick_blocks(hashes, &have))
    });
    let origin = dl.add("origin", remote.len(), lists(&remote), origin_blocks);
    dl.add_serving("supplier", &remote, &branch);

    let err = dl.sync(&origin).await.expect_err("too deep");
    assert!(err.is_sync_origin_rejected(), "{err}");
    dl.expect_blamed(&["origin"], &[]);
    assert_ne!(momentum_at(&z.chain(), 41).hash, branch[30].momentum.hash);
    z.stop_panic();
}

// =============================================================================
// 11. zz_sec_descendant_gate_test.go
// =============================================================================

/// A bridge with its own supervisor for which the contract-receive rules start at `rule_height`.
fn bridge_with_rule_height(z: &Arc<MockZenonImpl>, rule_height: u64) -> Arc<ChainBridgeImpl> {
    let mut params = (*z.params()).clone();
    params.contract_receive_rules_enforcement_height = rule_height;
    let params = Arc::new(params);
    let supervisor = Arc::new(new_supervisor_with_params(
        Some(z.chain()),
        Some(z.consensus()),
        Arc::clone(&params),
    ));
    let verifier: Arc<dyn Verifier> = Arc::new(new_verifier_with_params(
        z.chain(),
        Some(z.consensus()),
        make_canonical_plasma_fn(Arc::clone(&params)),
        params,
    ));
    Arc::new(new_chain_bridge_with_clock(
        z.chain(),
        Arc::new(ConsensusVerifierAdapter(z.consensus())),
        verifier,
        supervisor,
        panic_fatal_handler_of(z),
        tokio_now(),
    ))
}

#[test]
fn test_sec_contract_receive_rules_across_rule_height() {
    let mut base_params = ProtocolParams::alphanet();
    base_params.epoch_duration = Duration::from_secs(3600);
    base_params.fuse_expiration = 10;
    base_params.contract_receive_rules_enforcement_height = 1u64 << 40;

    let z = new_mock_zenon_with_params(base_params.clone());
    let supervisor = z.supervisor();
    let (_c, _v, bridge) = new_side_chain_bridge(&z);

    let fuse_amount = WireInt::from(100 * g::ZEXP);
    let fuse_send = z
        .insert_send_block(
            AccountBlock {
                address: g::USER1.address,
                to_address: PLASMA_CONTRACT,
                data: ABI_PLASMA
                    .pack_method(FUSE_METHOD_NAME, &[AbiValue::Address(g::USER1.address)])
                    .unwrap(),
                token_standard: QSR_TOKEN_STANDARD,
                amount: fuse_amount,
                ..AccountBlock::default()
            },
            None,
            SKIP_VM_CHANGES,
        )
        .unwrap();
    z.insert_momentums_to(45);

    let cancel_send = z
        .insert_send_block(
            AccountBlock {
                address: g::USER1.address,
                to_address: PLASMA_CONTRACT,
                data: ABI_PLASMA
                    .pack_method(CANCEL_FUSE_METHOD_NAME, &[AbiValue::Hash(fuse_send.hash)])
                    .unwrap(),
                ..AccountBlock::default()
            },
            None,
            SKIP_VM_CHANGES,
        )
        .unwrap();
    z.insert_new_momentum();
    z.insert_new_momentum();

    let honest = z
        .chain()
        .get_frontier_account_store(PLASMA_CONTRACT)
        .frontier()
        .unwrap()
        .expect("plasma frontier");
    assert_eq!(honest.from_block_hash, cancel_send.hash);
    assert_eq!(honest.descendant_blocks.len(), 1);
    let honest_momentum = z
        .chain()
        .get_frontier_momentum_store()
        .unwrap()
        .get_frontier_momentum()
        .unwrap()
        .unwrap();
    assert!(honest_momentum.content.0.iter().any(|h| {
        h.address == honest.address
            && h.hash_height.height == honest.height
            && h.hash_height.hash == honest.hash
    }));

    // Tampered copy doubles refund while preserving parent hash.
    let mut tampered = honest.clone();
    let doubled = tampered.descendant_blocks[0]
        .amount
        .as_u256()
        .and_then(|a| a.checked_mul_u64(2))
        .expect("refund amount doubles within u256");
    tampered.descendant_blocks[0].amount = WireInt::from_u256(doubled);
    assert_eq!(tampered.hash, honest.hash);

    let rollback_to = |id: HashHeight| {
        let chain = z.chain();
        let insert = chain.acquire_insert("test rollback");
        fail_if_err(chain.rollback_to(&insert, id));
        insert.unlock();
    };
    let pool_holds = |block: &AccountBlock| -> bool {
        z.chain()
            .get_frontier_account_store(block.address)
            .by_height(block.height)
            .ok()
            .flatten()
            .is_some_and(|s| s.equal_bytes(block))
    };

    // 1. Pool admission always refuses tampered contract receive (even below rule height).
    rollback_to(honest_momentum.previous());
    assert!(bridge
        .add_account_blocks(&[tampered.clone()], &CancellationToken::new())
        .refusal
        .is_some());
    assert!(!pool_holds(&tampered));

    // go-zenon-v1 runs a receive on the predecessor of its first descendant, whatever an
    // unchecked descendant nests below itself.
    let mut nested = honest.clone();
    nested.descendant_blocks[0].descendant_blocks = vec![AccountBlock {
        height: 99,
        previous_hash: Hash::new(b"elsewhere"),
        ..AccountBlock::default()
    }]
    .into();
    supervisor
        .apply_block_in_momentum(&mut nested, honest_momentum.height)
        .expect("nested descendant below the rule height");

    // 2. Build the tampered momentum as a pre-rule producer would.
    let mut tampered_mut = tampered.clone();
    let tx = supervisor
        .apply_block_in_momentum(&mut tampered_mut, honest_momentum.height)
        .unwrap();
    {
        let chain = z.chain();
        let insert = chain.acquire_insert("force-add");
        fail_if_err(chain.force_add_account_block_transaction(&insert, tx));
        insert.unlock();
    }
    assert!(pool_holds(&tampered));
    z.insert_new_momentum();
    let store = z.chain().get_frontier_momentum_store().unwrap();
    let tampered_momentum = store.get_frontier_momentum().unwrap().unwrap();
    assert_eq!(tampered_momentum.height, honest_momentum.height);
    let detailed = Arc::new(store.prefetch_momentum(&tampered_momentum).unwrap());
    rollback_to(tampered_momentum.previous());

    // 3. Below rule height -> accepted!
    assert!(bridge.insert_chain(&[Arc::clone(&detailed)]).1.is_none());
    assert_eq!(
        z.chain()
            .get_frontier_momentum_store()
            .unwrap()
            .identifier()
            .unwrap(),
        tampered_momentum.identifier()
    );
    rollback_to(tampered_momentum.previous());

    // 4. At the rule height -> rejected!
    let at_rule = bridge_with_rule_height(&z, tampered_momentum.height);
    assert!(at_rule.insert_chain(&[Arc::clone(&detailed)]).1.is_some());
    assert_eq!(
        z.chain()
            .get_frontier_momentum_store()
            .unwrap()
            .identifier()
            .unwrap(),
        tampered_momentum.previous()
    );

    // 5. Offering tampered receive to pool first still fails and momentum is still rejected!
    assert!(at_rule
        .add_account_blocks(&[tampered.clone()], &CancellationToken::new())
        .refusal
        .is_some());
    assert!(!pool_holds(&tampered));
    let at_rule_fresh = bridge_with_rule_height(&z, tampered_momentum.height);
    assert!(at_rule_fresh
        .insert_chain(&[Arc::clone(&detailed)])
        .1
        .is_some());
    assert_eq!(
        z.chain()
            .get_frontier_momentum_store()
            .unwrap()
            .identifier()
            .unwrap(),
        tampered_momentum.previous()
    );

    // 6. One below the rule height -> accepted again!
    let below_rule = bridge_with_rule_height(&z, tampered_momentum.height + 1);
    assert!(below_rule.insert_chain(&[detailed]).1.is_none());
    assert_eq!(
        z.chain()
            .get_frontier_momentum_store()
            .unwrap()
            .identifier()
            .unwrap(),
        tampered_momentum.identifier()
    );

    z.stop_panic();
}

// =============================================================================
// 12. Full Go parity additions (chain_bridge_extension_rejection_test.go,
//     download_attribution_test.go, chain_bridge_restore_test.go,
//     chain_bridge_sidechain_test.go)
// =============================================================================

fn build_signed_extension_momentum(
    z: &Arc<MockZenonImpl>,
    txs: Vec<AccountBlockTransaction>,
) -> Arc<DetailedMomentum> {
    let chain = z.chain();
    let frontier = chain
        .get_frontier_momentum_store()
        .unwrap()
        .get_frontier_momentum()
        .unwrap()
        .unwrap();
    let addresses: Vec<Address> = txs.iter().map(|t| t.block.address).collect();
    let blocks: Vec<AccountBlock> = txs.iter().map(|t| t.block.clone()).collect();

    let insert = chain.acquire_insert("build signed extension momentum");
    let snap = chain.snapshot_uncommitted(&insert, &addresses);
    for tx in &txs {
        fail_if_err(
            chain.force_add_account_block_transaction(
                &insert,
                AccountBlockTransaction {
                    block: tx.block.clone(),
                    changes: tx
                        .changes
                        .as_ref()
                        .map(|p| Patch::from_dump(&p.dump()).unwrap()),
                },
            ),
        );
    }

    let next_ts_unix = frontier.timestamp_unix + 10;
    let next_ts = SystemTime::UNIX_EPOCH + Duration::from_secs(next_ts_unix);
    let content = MomentumContent::new(&blocks);
    let by_id: HashMap<HashHeight, AccountBlock> =
        blocks.into_iter().map(|b| (b.identifier(), b)).collect();
    let ordered: Vec<AccountBlock> = content
        .0
        .iter()
        .map(|h| by_id[&h.identifier()].clone())
        .collect();
    let mut template = Momentum {
        version: frontier.version,
        chain_identifier: frontier.chain_identifier,
        previous_hash: frontier.hash,
        height: frontier.height + 1,
        timestamp_unix: next_ts_unix,
        content,
        ..Momentum::default()
    };
    if frontier.version >= DYNAMIC_PLASMA_MOMENTUM_VERSION {
        let store = chain.get_frontier_momentum_store().unwrap();
        let plasma = DynamicPlasma::new(&frontier, store.get_plasma_variables().unwrap());
        let used = plasma.compute_total_base_plasma(&ordered);
        template.next_fusion_price = plasma.next_fusion_price(used.fusion);
        template.next_work_price = plasma.next_work_price(used.pow);
    }
    let gen_sup = new_supervisor_with_params(Some(z.chain()), Some(z.consensus()), z.params());
    let elected = elected_key(z, next_ts);
    let signer = kp_signer(&elected);
    let mut dm = DetailedMomentum {
        momentum: template,
        account_blocks: ordered.clone(),
    };
    let mom_tx = gen_sup.generate_momentum(&mut dm, Some(&*signer)).unwrap();
    fail_if_err(chain.restore_uncommitted(&insert, Some(snap)));
    insert.unlock();

    Arc::new(DetailedMomentum {
        momentum: mom_tx.momentum,
        account_blocks: ordered,
    })
}

fn bridge_on(z: &Arc<MockZenonImpl>) -> (Arc<CountingVerifier>, Arc<ChainBridgeImpl>) {
    bridge_on_with_plasma(z, make_canonical_plasma_fn(z.params()))
}

fn clone_detailed_with(
    d: &Arc<DetailedMomentum>,
    f: impl FnOnce(&mut DetailedMomentum),
) -> Arc<DetailedMomentum> {
    let mut copy = (**d).clone();
    f(&mut copy);
    Arc::new(copy)
}

/// Also with momentums in front that the chain already has (go-zenon-v1
/// `TestReorgCanonicalLeadFrontierExtensionKeepsValidPrefix`).
#[tokio::test]
async fn test_insert_chain_extension_rejection_after_valid_prefix_keeps_the_prefix() {
    for known in [0, 2] {
        let z = new_mock_zenon();
        z.insert_momentums_to(6);
        let extension = build_fork(&z, 6, 7, 1);
        let (counting, _v, bridge) = new_side_chain_bridge(&z);

        let invalid = producer_momentum(&z, &extension[0].momentum, 8);
        let mut batch = prefetch_above(&z, 6 - known, 6);
        assert_eq!(batch.len() as u64, known);
        batch.extend(extension.iter().cloned());
        batch.extend(detailed_of(std::slice::from_ref(&invalid)));

        let (idx, err) = bridge.insert_chain(&batch);
        let err = err.expect("expected SideChainRejected");
        let rejected = side_chain_rejected(&err).expect("SideChainRejected");
        assert_eq!(idx as u64, known + 1);
        assert_eq!(rejected.momentum, invalid.identifier());
        assert_eq!(counting.rollbacks(), 0);
        expect_frontier_at(&z.chain(), &extension[0].momentum);
        expect_quarantined_by(Arc::clone(&bridge) as Arc<dyn ChainBridge>, &err, true).await;
        z.stop_panic();
    }
}

#[tokio::test]
async fn test_insert_chain_extension_transient_failure_is_not_classified() {
    {
        let z = new_mock_zenon();
        z.insert_momentums_to(6);
        let extension = build_fork(&z, 6, 7, 1);
        let (counting, _v, bridge) = new_side_chain_bridge(&z);
        let before = snapshot_chain(&z.chain());

        counting.set_fail_commit_of(Some(extension[0].momentum.hash));
        let (_, err) = bridge.insert_chain(&extension);
        let err = err.expect("injected commit failure");
        assert!(side_chain_rejected(&err).is_none());
        expect_quarantined_by(Arc::clone(&bridge) as Arc<dyn ChainBridge>, &err, false).await;
        expect_chain_equals(&z.chain(), &before);

        counting.set_fail_commit_of(None);
        assert!(bridge.insert_chain(&extension).1.is_none());
        expect_frontier_at(&z.chain(), &extension[0].momentum);
        z.stop_panic();
    }
    {
        let z = new_mock_zenon();
        z.insert_momentums_to(6);
        let extension = build_fork(&z, 6, 8, 1);
        let (counting, _v, bridge) = new_side_chain_bridge(&z);
        let before = snapshot_chain(&z.chain());

        let (_, err) = bridge.insert_chain(&extension[1..]);
        let err = err.expect("unknown parent refused");
        assert!(side_chain_rejected(&err).is_none());
        expect_quarantined_by(Arc::clone(&bridge) as Arc<dyn ChainBridge>, &err, false).await;
        assert_eq!(counting.rollbacks(), 0);
        expect_chain_equals(&z.chain(), &before);

        assert!(bridge.insert_chain(&extension).1.is_none());
        expect_frontier_at(&z.chain(), &extension[1].momentum);
        z.stop_panic();
    }
}

#[tokio::test]
async fn test_insert_chain_extension_rejected_branch_is_refused_on_reconnect_without_rollback() {
    let z = new_mock_zenon();
    z.insert_momentums_to(6);
    let (counting, _v, bridge) = new_side_chain_bridge(&z);

    let frontier = momentum_at(&z.chain(), 6);
    let head = producer_momentum(&z, &frontier, 7);
    let (_, err) = bridge.insert_chain(&detailed_of(std::slice::from_ref(&head)));
    assert!(side_chain_rejected(&err.unwrap()).is_some());

    z.insert_momentums_to(7);
    assert_ne!(momentum_at(&z.chain(), 7).hash, head.hash);
    let before = snapshot_chain(&z.chain());

    let second = attacker_momentum(&head, 8);
    let third = attacker_momentum(&second, 9);
    let longer = detailed_of(&[head.clone(), second, third]);
    let (_, err) = bridge.insert_chain(&longer);
    let err = err.expect("known invalid side-chain");
    assert!(err.is_side_chain_known_invalid());
    expect_quarantined_by(Arc::clone(&bridge) as Arc<dyn ChainBridge>, &err, true).await;
    assert_eq!(counting.rollbacks(), 0);
    expect_chain_equals(&z.chain(), &before);

    let (_, err) = bridge.insert_chain(&detailed_of(std::slice::from_ref(&head)));
    let err = err.expect("known invalid not-longer batch");
    assert!(err.is_side_chain_known_invalid());
    expect_quarantined_by(Arc::clone(&bridge) as Arc<dyn ChainBridge>, &err, true).await;
    assert_eq!(counting.rollbacks(), 0);
    expect_chain_equals(&z.chain(), &before);
    z.stop_panic();
}

#[test]
fn test_insert_chain_extension_refuses_unsigned_or_non_producer_before_applying_blocks() {
    for (sign, want_cause) in [
        (false, VerifierError::MSignatureMissing.to_string()),
        (true, VerifierError::MProducerInvalid.to_string()),
    ] {
        let z = new_mock_zenon();
        z.insert_momentums_to(6);
        let old_m = momentum_at(&z.chain(), 1);
        let frontier = momentum_at(&z.chain(), 6);
        let before = snapshot_chain(&z.chain());

        let mut crafted = AccountBlock {
            version: 1,
            chain_identifier: frontier.chain_identifier,
            block_type: BLOCK_TYPE_CONTRACT_RECEIVE,
            address: STAKE_CONTRACT,
            height: 1,
            momentum_acknowledged: old_m.identifier(),
            token_standard: ZNN_TOKEN_STANDARD,
            from_block_hash: Hash::new(b"garbage"),
            ..AccountBlock::default()
        };
        crafted.hash = crafted.compute_hash();

        let mut m = unsigned_momentum(&frontier, frontier.height + 1);
        m.content = MomentumContent::new(std::slice::from_ref(&crafted));
        if sign {
            m = signed_by(m, &g::USER1);
        } else {
            m.hash = m.compute_hash();
        }

        let (guarded, _v, bridge) = new_side_chain_bridge(&z);
        guarded.reset_counts();
        let (_, err) = bridge.insert_chain(&[Arc::new(DetailedMomentum {
            momentum: m,
            account_blocks: vec![crafted],
        })]);
        let err = err.expect("must reject unsigned/non-producer extension");
        assert!(side_chain_rejected(&err).is_some());
        assert!(err.to_string().contains(&want_cause), "got {err}");
        // Only the momentum it extends is looked up, to check the header.
        assert_eq!(guarded.get_momentum_store_calls(), 1);
        assert_eq!(guarded.get_momentum_store_count(frontier.identifier()), 1);
        assert!(guarded.force_added().is_empty());
        expect_chain_equals(&z.chain(), &before);
        z.stop_panic();
    }
}

/// go-zenon-v1 `LegacyDposV1.VerifyMomentumProducer`: nobody is elected between two slots, so a
/// momentum claiming such a time is invalid and counts against the peer that served it, also when
/// the elected pillar signed it.
#[tokio::test]
async fn test_insert_chain_momentum_between_two_slots_is_held_against_the_peer() {
    let z = new_mock_zenon();
    z.insert_momentums_to(6);
    let before = snapshot_chain(&z.chain());
    let between_slots = |on_slot: Momentum| {
        let producer = elected_key(&z, on_slot.timestamp_time());
        let early = Momentum {
            timestamp_unix: on_slot.timestamp_unix - 5,
            timestamp: None,
            ..on_slot
        };
        signed_by(early, &producer)
    };

    let extension = vec![between_slots(empty_fork(&z, 6, 7)[0].momentum.clone())];
    let head = between_slots(unsigned_momentum(&momentum_at(&z.chain(), 5), 6));
    let tail = attacker_momentum(&head, 7);
    for batch in [extension, vec![head, tail]] {
        let (counting, _v, bridge) = new_side_chain_bridge(&z);
        let (_, err) = bridge.insert_chain(&detailed_of(&batch));
        let err = err.expect("nobody is elected between two slots");
        let rejected = side_chain_rejected(&err).unwrap_or_else(|| panic!("{err:?}"));
        assert_eq!(rejected.momentum, batch[0].identifier());
        assert!(
            err.to_string()
                .contains(&VerifierError::MProducerInvalid.to_string()),
            "{err}"
        );
        expect_quarantined_by(Arc::clone(&bridge) as Arc<dyn ChainBridge>, &err, true).await;
        assert_eq!(counting.rollbacks(), 0);
        expect_chain_equals(&z.chain(), &before);
    }
    z.stop_panic();
}

/// go-zenon-v1 `verifyDetailedAccountBlockCommitments`: a ContractSend that no
/// ContractReceive of the same momentum emits is refused before any block runs.
#[tokio::test]
async fn test_insert_chain_refuses_stray_contract_send_before_applying_blocks() {
    let z = new_mock_zenon();
    z.insert_momentums_to(6);
    let frontier = momentum_at(&z.chain(), 6);
    let before = snapshot_chain(&z.chain());

    // A block that would run (and enter the pool) if execution came first.
    let gen_sup = new_supervisor_with_params(Some(z.chain()), Some(z.consensus()), z.params());
    let mut template = AccountBlock {
        block_type: BLOCK_TYPE_USER_SEND,
        address: g::USER1.address,
        to_address: g::USER2.address,
        token_standard: ZNN_TOKEN_STANDARD,
        amount: WireInt::from(7_i64),
        ..AccountBlock::default()
    };
    let user_send = gen_sup
        .generate_from_template(&mut template, Some(&*kp_signer(&g::USER1)))
        .unwrap()
        .block;

    for address in [STAKE_CONTRACT, g::USER3.address] {
        // At a user address the send must extend the account's chain to pass the contiguity check.
        let previous = z
            .chain()
            .get_frontier_momentum_store()
            .unwrap()
            .account_store(address)
            .identifier()
            .unwrap();
        let mut stray = AccountBlock {
            version: 1,
            chain_identifier: frontier.chain_identifier,
            block_type: BLOCK_TYPE_CONTRACT_SEND,
            address,
            to_address: g::USER2.address,
            height: previous.height + 1,
            previous_hash: previous.hash,
            token_standard: ZNN_TOKEN_STANDARD,
            ..AccountBlock::default()
        };
        stray.hash = stray.compute_hash();

        let mut m = unsigned_momentum(&frontier, frontier.height + 1);
        m.content = MomentumContent::new(&[user_send.clone(), stray.clone()]);
        let by_id = HashMap::from([
            (user_send.identifier(), user_send.clone()),
            (stray.identifier(), stray),
        ]);
        let account_blocks = m
            .content
            .0
            .iter()
            .map(|h| by_id[&h.identifier()].clone())
            .collect();
        let producer = elected_key(&z, m.timestamp_time());
        let m = signed_by(m, &producer);

        let (guarded, _v, bridge) = new_side_chain_bridge(&z);
        let candidate = Arc::new(DetailedMomentum {
            momentum: m,
            account_blocks,
        });
        // The verdict is not remembered, so a second delivery gets the same one.
        for _ in 0..2 {
            let (idx, err) = bridge.insert_chain(&[Arc::clone(&candidate)]);
            let err = err.expect("stray contract send must be refused");
            assert_eq!(idx, 0);
            let rejected = uncommitted_body(&err).unwrap_or_else(|| panic!("{err:?}"));
            assert_eq!(rejected.momentum, candidate.momentum.identifier());
            assert!(
                err.to_string()
                    .contains(&VerifierError::AbTypeInvalidExternal.to_string()),
                "{err:?}"
            );
            assert!(guarded.force_added().is_empty());
            expect_quarantined_by(Arc::clone(&bridge) as Arc<dyn ChainBridge>, &err, true).await;
            expect_chain_equals(&z.chain(), &before);
        }
    }
    z.stop_panic();
}

/// No hash covers a descendant's `changes_hash`, plasma, public key or signature, and a served
/// descendant need not match its own hash. go-zenon-v1 blames the peer for such a body and never
/// remembers it.
#[tokio::test]
async fn test_insert_chain_altered_descendant_under_its_hash_is_an_uncommitted_body() {
    let mut params = ProtocolParams::alphanet();
    params.epoch_duration = Duration::from_secs(3600);
    params.fuse_expiration = 10;
    params.contract_receive_rules_enforcement_height = 1;
    let z = new_mock_zenon_with_params(params);
    let fuse_send = z
        .insert_send_block(
            AccountBlock {
                address: g::USER1.address,
                to_address: PLASMA_CONTRACT,
                data: ABI_PLASMA
                    .pack_method(FUSE_METHOD_NAME, &[AbiValue::Address(g::USER1.address)])
                    .unwrap(),
                token_standard: QSR_TOKEN_STANDARD,
                amount: WireInt::from(100 * g::ZEXP),
                ..AccountBlock::default()
            },
            None,
            SKIP_VM_CHANGES,
        )
        .unwrap();
    z.insert_momentums_to(45);
    z.insert_send_block(
        AccountBlock {
            address: g::USER1.address,
            to_address: PLASMA_CONTRACT,
            data: ABI_PLASMA
                .pack_method(CANCEL_FUSE_METHOD_NAME, &[AbiValue::Hash(fuse_send.hash)])
                .unwrap(),
            ..AccountBlock::default()
        },
        None,
        SKIP_VM_CHANGES,
    )
    .unwrap();
    z.insert_new_momentum();
    z.insert_new_momentum();

    let store = z.chain().get_frontier_momentum_store().unwrap();
    let momentum = store.get_frontier_momentum().unwrap().unwrap();
    let honest = Arc::new(store.prefetch_momentum(&momentum).unwrap());
    let receive = honest
        .account_blocks
        .iter()
        .position(|b| b.block_type == BLOCK_TYPE_CONTRACT_RECEIVE)
        .expect("contract receive");
    assert_eq!(
        honest.account_blocks[receive].descendant_blocks.len(),
        1,
        "the cancelled fusion is refunded"
    );
    {
        let chain = z.chain();
        let insert = chain.acquire_insert("test rollback");
        fail_if_err(chain.rollback_to(&insert, momentum.previous()));
        insert.unlock();
    }
    let before = snapshot_chain(&z.chain());

    type Alter = fn(&mut AccountBlock);
    let wrapped = |err| VerifierError::descendant_verify(err).to_string();
    let cases: Vec<(&str, Alter, String)> = vec![
        (
            "changes hash",
            |d| d.changes_hash = Hash::new(b"changes"),
            wrapped(VerifierError::Other(
                "account-block changes-hash must be zero".into(),
            )),
        ),
        (
            "base plasma",
            |d| d.base_plasma = 1,
            wrapped(VerifierError::AbPlasmaMustBeZero),
        ),
        (
            "total plasma",
            |d| d.total_plasma = 1,
            wrapped(VerifierError::AbPlasmaMustBeZero),
        ),
        (
            "public key",
            |d| d.public_key = vec![1],
            wrapped(VerifierError::AbPublicKeyMustBeZero),
        ),
        (
            "signature",
            |d| d.signature = vec![1],
            wrapped(VerifierError::AbSignatureMustBeZero),
        ),
        (
            "amount",
            |d| d.amount = WireInt::from(1_i64),
            wrapped(VerifierError::AbHashInvalid),
        ),
        (
            "version",
            |d| d.version = 99,
            wrapped(VerifierError::AbVersionInvalid),
        ),
        (
            "block type",
            |d| d.block_type = BLOCK_TYPE_USER_SEND,
            VerifierError::AbTypeInvalidExternal.to_string(),
        ),
        (
            "momentum acknowledged",
            |d| d.momentum_acknowledged.height += 1,
            VerifierError::AbMaMustBeTheSame.to_string(),
        ),
    ];
    let (_c, _v, bridge) = new_side_chain_bridge(&z);
    let mut wrong = Vec::new();
    for (name, alter, want) in cases {
        let altered = clone_detailed_with(&honest, |d| {
            alter(&mut d.account_blocks[receive].descendant_blocks[0])
        });
        for delivery in 1..=2 {
            let (_, err) = bridge.insert_chain(&[Arc::clone(&altered)]);
            let err = err.unwrap_or_else(|| panic!("{name}: imported"));
            if uncommitted_body(&err).is_none() || !err.to_string().contains(&want) {
                wrong.push(format!("{name}, delivery {delivery}: {err:?}"));
            } else {
                expect_quarantined_by(Arc::clone(&bridge) as Arc<dyn ChainBridge>, &err, true)
                    .await;
            }
            expect_chain_equals(&z.chain(), &before);
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));

    // A descendant that does not link keeps its own verdict and is not remembered either.
    let unlinked = clone_detailed_with(&honest, |d| {
        d.account_blocks[receive].descendant_blocks[0].previous_hash = Hash::new(b"elsewhere");
    });
    let (_, err) = bridge.insert_chain(&[unlinked]);
    let err = err.expect("unlinked descendant");
    assert!(
        err.to_string()
            .contains(&VerifierError::AbPreviousMissing.to_string()),
        "{err:?}"
    );
    assert!(!err.poisons_candidate_hash(), "{err:?}");

    let (_, err) = bridge.insert_chain(&[Arc::clone(&honest)]);
    assert!(err.is_none(), "honest momentum refused: {err:?}");
    expect_frontier_at(&z.chain(), &honest.momentum);
    z.stop_panic();
}

/// `m` extending `previous` with `blocks` as its content, signed by the elected producer.
fn producer_candidate(
    z: &Arc<MockZenonImpl>,
    previous: &Momentum,
    blocks: &[AccountBlock],
) -> Arc<DetailedMomentum> {
    let mut m = unsigned_momentum(previous, previous.height + 1);
    m.content = MomentumContent::new(blocks);
    let by_id: HashMap<HashHeight, &AccountBlock> =
        blocks.iter().map(|b| (b.identifier(), b)).collect();
    let account_blocks = m
        .content
        .0
        .iter()
        .map(|h| by_id[&h.identifier()].clone())
        .collect();
    let producer = elected_key(z, m.timestamp_time());
    Arc::new(DetailedMomentum {
        momentum: signed_by(m, &producer),
        account_blocks,
    })
}

/// go-zenon-v1 checks per-address contiguity before any block runs. Two blocks of one height must
/// not make the node rebuild an old contract receive and then defer an honest peer's copy of it.
#[test]
fn test_insert_chain_refuses_height_conflict_before_rebuilding_a_far_receive() {
    let z = new_mock_zenon();
    z.hold_inserts_for(Some(PILLAR_CONTRACT));
    let send = z
        .insert_send_block(
            AccountBlock {
                address: g::PILLAR4.address,
                to_address: PILLAR_CONTRACT,
                data: ABI_PILLARS
                    .pack_method(DEPOSIT_QSR_METHOD_NAME, &[])
                    .unwrap(),
                token_standard: QSR_TOKEN_STANDARD,
                amount: WireInt::from_u256(PILLAR_QSR_STAKE_BASE_AMOUNT),
                ..AccountBlock::default()
            },
            None,
            SKIP_VM_CHANGES,
        )
        .unwrap();
    z.insert_new_momentum();
    let confirm_h = z
        .chain()
        .get_frontier_momentum_store()
        .unwrap()
        .get_block_confirmation_height(send.hash)
        .unwrap();
    let confirm_m = momentum_at(&z.chain(), confirm_h);
    z.insert_momentums_to(confirm_h + 360);
    let frontier = momentum_at(&z.chain(), confirm_h + 360);

    let gen_sup = new_supervisor_with_params(Some(z.chain()), Some(z.consensus()), z.params());
    let receive = gen_sup.generate_auto_receive(&send).unwrap().transaction;
    let user_send = |amount: i64| {
        let mut template = AccountBlock {
            block_type: BLOCK_TYPE_USER_SEND,
            address: g::USER1.address,
            to_address: g::USER2.address,
            token_standard: ZNN_TOKEN_STANDARD,
            amount: WireInt::from(amount),
            ..AccountBlock::default()
        };
        gen_sup
            .generate_from_template(&mut template, Some(&*kp_signer(&g::USER1)))
            .unwrap()
            .block
    };
    let conflict = producer_candidate(
        &z,
        &frontier,
        &[receive.block.clone(), user_send(3), user_send(4)],
    );
    let honest = build_signed_extension_momentum(&z, vec![receive]);
    let before = snapshot_chain(&z.chain());

    let (guarded, _v, bridge) = new_side_chain_bridge(&z);
    bridge.configure_embedded_receive_cache_for_test(1, Duration::from_secs(30), tokio_now());

    guarded.reset_counts();
    let (idx, err) = bridge.insert_chain(&[conflict]);
    let err = err.expect("two blocks of one height must be refused");
    assert_eq!(idx, 0);
    assert!(
        err.to_string()
            .contains(&VerifierError::AbPreviousMissing.to_string()),
        "{err:?}"
    );
    assert_eq!(guarded.get_momentum_store_count(confirm_m.identifier()), 0);
    assert!(guarded.force_added().is_empty());
    expect_chain_equals(&z.chain(), &before);
    assert!(!err.poisons_candidate_hash(), "{err:?}");

    let (_, err) = bridge.insert_chain(&[Arc::clone(&honest)]);
    assert!(err.is_none(), "honest momentum refused: {err:?}");
    expect_frontier_at(&z.chain(), &honest.momentum);
    z.stop_panic();
}

/// go-zenon-v1 refuses descendants on anything but a contract receive while checking the head of
/// a side chain, so such a head never costs a rollback.
#[tokio::test]
async fn test_insert_chain_side_chain_head_with_user_send_descendant_is_rejected_before_rollback() {
    let z = new_mock_zenon();
    z.insert_momentums_to(6);
    let before = snapshot_chain(&z.chain());
    let target = momentum_at(&z.chain(), 5);
    let account = g::ALL_KEY_PAIRS
        .iter()
        .find(|kp| {
            z.chain()
                .get_frontier_momentum_store()
                .unwrap()
                .get_frontier_account_block(kp.address)
                .unwrap()
                .is_none()
        })
        .expect("a key without account blocks");

    let sign = |mut block: AccountBlock| {
        block.hash = block.compute_hash();
        block.public_key = account.public.to_vec();
        block.signature = account.sign(block.hash.bytes()).to_vec();
        block
    };
    let descendant = sign(AccountBlock {
        version: 1,
        chain_identifier: target.chain_identifier,
        block_type: BLOCK_TYPE_USER_SEND,
        address: account.address,
        to_address: g::USER2.address,
        height: 1,
        momentum_acknowledged: target.identifier(),
        fused_plasma: ACCOUNT_BLOCK_BASE_PLASMA,
        ..AccountBlock::default()
    });
    let block = sign(AccountBlock {
        height: 2,
        previous_hash: descendant.hash,
        descendant_blocks: vec![descendant.clone()].into(),
        public_key: Vec::new(),
        signature: Vec::new(),
        ..descendant
    });
    let head = producer_candidate(&z, &target, &[block]);
    let tail = attacker_momentum(&head.momentum, 7);
    let mut batch = vec![head];
    batch.extend(detailed_of(&[tail]));

    let (counting, _v, bridge) = new_side_chain_bridge(&z);
    let (idx, err) = bridge.insert_chain(&batch);
    let err = err.expect("descendant on a user send must be refused");
    assert_eq!(idx, 0);
    assert!(
        err.to_string()
            .contains(&VerifierError::AbDescendantMustBeZero.to_string()),
        "{err:?}"
    );
    assert_eq!(counting.rollbacks(), 0);
    expect_chain_equals(&z.chain(), &before);
    expect_quarantined_by(Arc::clone(&bridge) as Arc<dyn ChainBridge>, &err, true).await;
    z.stop_panic();
}

#[test]
fn test_insert_chain_extension_with_nil_cached_timestamp_imports_cleanly() {
    let z = new_mock_zenon();
    z.insert_momentums_to(6);
    let extension = build_fork(&z, 6, 7, 1);
    let orig_ts = extension[0].momentum.timestamp_unix;
    let (_c, _v, bridge) = new_side_chain_bridge(&z);
    assert!(bridge.insert_chain(&extension).1.is_none());
    expect_frontier_at(&z.chain(), &extension[0].momentum);
    assert_eq!(extension[0].momentum.timestamp_unix, orig_ts);
    z.stop_panic();
}

#[test]
fn test_insert_chain_nil_descendant_rejected_before_serialization() {
    // Rust's `descendant_blocks: Vec<AccountBlock>` cannot hold a Go nil pointer, so we
    // verify that a prefetched contract-receive block carrying a malformed/empty descendant
    // is rejected cleanly before commit without panicking.
    let z = new_mock_zenon();
    z.insert_momentums_to(4);
    let frontier = momentum_at(&z.chain(), 4);
    let block = AccountBlock {
        version: 1,
        chain_identifier: frontier.chain_identifier,
        block_type: BLOCK_TYPE_CONTRACT_RECEIVE,
        address: STAKE_CONTRACT,
        height: 1,
        hash: Hash::new(b"nil-descendant"),
        descendant_blocks: vec![AccountBlock::default()].into(),
        ..AccountBlock::default()
    };
    let mut m = unsigned_momentum(&frontier, frontier.height + 1);
    m.content = MomentumContent::new(std::slice::from_ref(&block));
    m.hash = m.compute_hash();

    let (_c, _v, bridge) = new_side_chain_bridge(&z);
    let (_, err) = bridge.insert_chain(&[Arc::new(DetailedMomentum {
        momentum: m,
        account_blocks: vec![block],
    })]);
    assert!(
        err.is_some(),
        "expected malformed descendant block to be rejected"
    );
    z.stop_panic();
}

#[test]
fn test_insert_chain_far_embedded_patch_reuse_mislabeled_sibling_and_panic() {
    let z = new_mock_zenon();
    z.hold_inserts_for(Some(PILLAR_CONTRACT));

    let send1 = z
        .insert_send_block(
            AccountBlock {
                address: g::PILLAR4.address,
                to_address: PILLAR_CONTRACT,
                data: ABI_PILLARS
                    .pack_method(DEPOSIT_QSR_METHOD_NAME, &[])
                    .unwrap(),
                token_standard: QSR_TOKEN_STANDARD,
                amount: WireInt::from(10 * g::ZEXP),
                ..AccountBlock::default()
            },
            None,
            SKIP_VM_CHANGES,
        )
        .unwrap();
    let send2 = z
        .insert_send_block(
            AccountBlock {
                address: g::PILLAR4.address,
                to_address: PILLAR_CONTRACT,
                data: ABI_PILLARS
                    .pack_method(DEPOSIT_QSR_METHOD_NAME, &[])
                    .unwrap(),
                token_standard: QSR_TOKEN_STANDARD,
                amount: WireInt::from(10 * g::ZEXP),
                ..AccountBlock::default()
            },
            None,
            SKIP_VM_CHANGES,
        )
        .unwrap();

    z.insert_new_momentum();
    let confirm_height = z
        .chain()
        .get_frontier_momentum_store()
        .unwrap()
        .get_block_confirmation_height(send1.hash)
        .unwrap();
    let confirm_m = momentum_at(&z.chain(), confirm_height);
    z.insert_momentums_to(confirm_height + 360);

    let gen_sup = new_supervisor_with_params(Some(z.chain()), Some(z.consensus()), z.params());
    let (exec1, recv1_dump, exec2, recv2_dump) = {
        let chain = z.chain();
        let insert = chain.acquire_insert("generate sequential stalled receives");
        let snap = chain.snapshot_uncommitted(&insert, &[PILLAR_CONTRACT]);
        let exec1 = gen_sup.generate_auto_receive(&send1).unwrap();
        let d1 = exec1.transaction.changes.as_ref().unwrap().dump().to_vec();
        fail_if_err(chain.force_add_account_block_transaction(&insert, exec1.transaction.clone()));
        let exec2 = gen_sup.generate_auto_receive(&send2).unwrap();
        let d2 = exec2.transaction.changes.as_ref().unwrap().dump().to_vec();
        fail_if_err(chain.restore_uncommitted(&insert, Some(snap)));
        insert.unlock();
        (exec1, d1, exec2, d2)
    };

    let mut user_tmpl = AccountBlock {
        block_type: BLOCK_TYPE_USER_SEND,
        address: g::USER1.address,
        to_address: g::USER2.address,
        token_standard: ZNN_TOKEN_STANDARD,
        amount: WireInt::from(7_i64),
        ..AccountBlock::default()
    };
    let u1_signer = kp_signer(&g::USER1);
    let user_tx = gen_sup
        .generate_from_template(&mut user_tmpl, Some(&*u1_signer))
        .unwrap();

    let genuine = build_signed_extension_momentum(
        &z,
        vec![
            AccountBlockTransaction {
                block: exec1.transaction.block.clone(),
                changes: Some(Patch::from_dump(&recv1_dump).unwrap()),
            },
            AccountBlockTransaction {
                block: exec2.transaction.block.clone(),
                changes: Some(Patch::from_dump(&recv2_dump).unwrap()),
            },
            user_tx,
        ],
    );
    let user_idx = genuine
        .account_blocks
        .iter()
        .position(|b| b.address == g::USER1.address)
        .expect("user send in extension");

    let guarded = chain_hooks(&z.chain());
    let cs: Arc<dyn Consensus> = z.consensus();
    let sup = Arc::new(new_supervisor_with_params(
        Some(z.chain()),
        Some(Arc::clone(&cs) as Arc<dyn Consensus>),
        z.params(),
    ));
    let ver: Arc<dyn Verifier> = Arc::new(new_verifier_with_params(
        z.chain(),
        Some(Arc::clone(&cs) as Arc<dyn Consensus>),
        make_canonical_plasma_fn(z.params()),
        z.params(),
    ));
    let bridge = Arc::new(new_chain_bridge_with_clock(
        z.chain(),
        cs.clone() as Arc<dyn ConsensusVerifier>,
        ver,
        sup,
        panic_fatal_handler_of(&z),
        tokio_now(),
    ));

    // 1. Mislabeled ContractSend sibling -> C3 UncommittedBody(ErrABHashInvalid) with 0
    //    historical reconstructions (tampered siblings below are C3 UncommittedBody too).
    let mislabeled = clone_detailed_with(&genuine, |d| {
        d.account_blocks[user_idx].block_type = BLOCK_TYPE_CONTRACT_SEND;
    });
    guarded.reset_counts();
    let (_, err) = bridge.insert_chain(&[mislabeled]);
    let err = err.expect("mislabeled rejected");
    let rejected = uncommitted_body(&err).unwrap_or_else(|| panic!("{err:?}"));
    assert_eq!(rejected.momentum, genuine.momentum.identifier());
    assert!(err
        .to_string()
        .contains(&VerifierError::AbHashInvalid.to_string()));
    assert_eq!(guarded.get_momentum_store_count(confirm_m.identifier()), 0);

    // 2. First tampered sibling populates patchDump (2 lookups); second hits cache (0 lookups).
    let bad1 = clone_detailed_with(&genuine, |d| {
        d.account_blocks[user_idx].changes_hash = Hash::new(b"bad-sibling-1");
    });
    guarded.reset_counts();
    let (_, err) = bridge.insert_chain(&[bad1]);
    let err = err.expect("bad sibling 1");
    let rejected = uncommitted_body(&err).unwrap_or_else(|| panic!("{err:?}"));
    assert_eq!(rejected.momentum, genuine.momentum.identifier());
    assert!(err
        .to_string()
        .contains(&VerifierError::MChangesHashInvalid.to_string()));
    assert_eq!(guarded.get_momentum_store_count(confirm_m.identifier()), 2);

    let bad2 = clone_detailed_with(&genuine, |d| {
        d.account_blocks[user_idx].changes_hash = Hash::new(b"bad-sibling-2");
    });
    guarded.reset_counts();
    let (_, err) = bridge.insert_chain(&[bad2]);
    let err = err.expect("bad sibling 2");
    let rejected = uncommitted_body(&err).unwrap_or_else(|| panic!("{err:?}"));
    assert_eq!(rejected.momentum, genuine.momentum.identifier());
    assert!(err
        .to_string()
        .contains(&VerifierError::MChangesHashInvalid.to_string()));
    assert_eq!(guarded.get_momentum_store_count(confirm_m.identifier()), 0);

    // 3. Storage panic in the check of recv2, a cache hit: it goes through the import, which ends
    //    the node (go-zenon-v1 recovers a panic of the VM only). Nothing of the momentum stays.
    guarded.set_panic_account_store_at(Some(exec2.transaction.block.previous()));
    guarded.reset_counts();
    let import = catch_unwind(AssertUnwindSafe(|| {
        bridge.insert_chain(&[Arc::clone(&genuine)])
    }));
    guarded.set_panic_account_store_at(None);
    let panic = import.expect_err("a panic");
    assert_eq!(
        panic.downcast_ref::<&str>(),
        Some(&"injected storage read failure")
    );
    assert_eq!(guarded.get_momentum_store_count(confirm_m.identifier()), 0);
    assert!(z.chain().check_not_halted().is_ok());
    let store = z.chain().get_frontier_momentum_store().unwrap();
    assert_eq!(store.identifier().unwrap(), genuine.momentum.previous());
    assert!(z
        .chain()
        .get_patch(
            exec1.transaction.block.address,
            exec1.transaction.block.identifier()
        )
        .is_none());

    // 4. Genuine delivery reuses patchDump (0 lookups) and commits state.
    let before_bal = z
        .chain()
        .get_frontier_momentum_store()
        .unwrap()
        .account_store(g::USER1.address)
        .get_balance(ZNN_TOKEN_STANDARD)
        .unwrap();
    guarded.reset_counts();
    assert!(bridge.insert_chain(&[Arc::clone(&genuine)]).1.is_none());
    assert_eq!(guarded.get_momentum_store_count(confirm_m.identifier()), 0);
    expect_frontier_at(&z.chain(), &genuine.momentum);
    let after_bal = z
        .chain()
        .get_frontier_momentum_store()
        .unwrap()
        .account_store(g::USER1.address)
        .get_balance(ZNN_TOKEN_STANDARD)
        .unwrap();
    assert_eq!(before_bal.checked_sub(after_bal), Some(U256::from(7u64)));
    for s in [&send1, &send2] {
        assert!(z
            .chain()
            .get_frontier_momentum_store()
            .unwrap()
            .get_block_which_receives(s.hash)
            .unwrap()
            .is_some());
    }
    z.stop_panic();
}

/// A chain on which the two embedded receives of `carrier`, the momentum after the frontier, are
/// cooling down for `bridge`, but not for `other`.
struct CoolingReceive {
    z: Arc<MockZenonImpl>,
    clock: Arc<SteppedClock>,
    hooks: Arc<ChainTestHooks>,
    bridge: ChainBridgeImpl,
    other: ChainBridgeImpl,
    carrier: Arc<DetailedMomentum>,
}

/// Patches of up to `limit` bytes are kept, which spares executing a receive again. It is given
/// the sizes of both.
fn new_cooling_receive(limit: impl FnOnce([usize; 2]) -> usize) -> CoolingReceive {
    let z = new_mock_zenon();
    z.hold_inserts_for(Some(PILLAR_CONTRACT));
    // The second one changes more.
    let calls = [
        (DEPOSIT_QSR_METHOD_NAME, vec![], 10 * g::ZEXP),
        (
            DELEGATE_METHOD_NAME,
            vec![AbiValue::String(g::PILLAR1_NAME.into())],
            0,
        ),
    ];
    let sends = calls.map(|(method, arguments, amount)| {
        z.insert_send_block(
            AccountBlock {
                address: g::PILLAR4.address,
                to_address: PILLAR_CONTRACT,
                data: ABI_PILLARS.pack_method(method, &arguments).unwrap(),
                token_standard: QSR_TOKEN_STANDARD,
                amount: WireInt::from(amount),
                ..AccountBlock::default()
            },
            None,
            SKIP_VM_CHANGES,
        )
        .unwrap()
    });
    z.insert_new_momentum();
    let confirmed_at = z
        .chain()
        .get_frontier_momentum_store()
        .unwrap()
        .get_block_confirmation_height(sends[1].hash)
        .unwrap();
    z.insert_momentums_to(confirmed_at + 360);

    let supervisor = Arc::new(new_supervisor_with_params(
        Some(z.chain()),
        Some(z.consensus()),
        z.params(),
    ));
    let ([first, second], sizes) = {
        let chain = z.chain();
        let insert = chain.acquire_insert("generate the receives");
        let pool = chain.snapshot_uncommitted(&insert, &[PILLAR_CONTRACT]);
        let receives = sends.map(|send| {
            let receive = supervisor.generate_auto_receive(&send).unwrap().transaction;
            fail_if_err(chain.force_add_account_block_transaction(&insert, receive.clone()));
            receive
        });
        fail_if_err(chain.restore_uncommitted(&insert, Some(pool)));
        insert.unlock();
        let size = |r: &AccountBlockTransaction| r.changes.as_ref().unwrap().dump().len();
        let sizes = [size(&receives[0]), size(&receives[1])];
        (receives, sizes)
    };
    let patch_bytes = limit(sizes);
    let mut template = AccountBlock {
        block_type: BLOCK_TYPE_USER_SEND,
        address: g::USER1.address,
        to_address: g::USER2.address,
        token_standard: ZNN_TOKEN_STANDARD,
        amount: WireInt::from(3_i64),
        ..AccountBlock::default()
    };
    let signer = kp_signer(&g::USER1);
    let user_send = supervisor
        .generate_from_template(&mut template, Some(&*signer))
        .unwrap();
    let carrier = build_signed_extension_momentum(&z, vec![first, second, user_send]);

    let hooks = chain_hooks(&z.chain());
    let clock = SteppedClock::new();
    let new_bridge = || {
        let bridge = new_chain_bridge_with_clock(
            z.chain(),
            z.consensus() as Arc<dyn ConsensusVerifier>,
            Arc::new(new_verifier_with_params(
                z.chain(),
                Some(z.consensus()),
                make_canonical_plasma_fn(z.params()),
                z.params(),
            )),
            Arc::clone(&supervisor),
            panic_fatal_handler_of(&z),
            clock.now_fn(),
        );
        bridge.configure_embedded_receive_cache_for_test(
            patch_bytes,
            Duration::from_secs(30),
            clock.now_fn(),
        );
        bridge
    };
    let bridge = new_bridge();
    let other = new_bridge();

    let spoiled = clone_detailed_with(&carrier, |d| {
        let user = g::USER1.address;
        for block in d.account_blocks.iter_mut().filter(|b| b.address == user) {
            block.changes_hash = Hash::new(b"not what the send changes");
        }
    });
    let (_, err) = bridge.insert_chain(&[spoiled]);
    assert!(uncommitted_body(&err.unwrap()).is_some());

    CoolingReceive {
        z,
        clock,
        hooks,
        bridge,
        other,
        carrier,
    }
}

impl CoolingReceive {
    /// `carrier` with a momentum behind it that claims a state it does not lead to.
    fn side_chain(&self) -> Vec<Arc<DetailedMomentum>> {
        let head = &self.carrier.momentum;
        let tail = producer_momentum(&self.z, head, head.height + 1);
        let mut side = vec![Arc::clone(&self.carrier)];
        side.extend(detailed_of(&[tail]));
        side
    }
}

/// go-zenon-v1 `TestReorgDeferredCooldownSideChainRejectedBeforeRollback`: neither a signature nor
/// the current branch is touched for a side chain that has to wait.
#[test]
fn test_insert_chain_side_chain_that_has_to_wait_does_not_roll_back() {
    let f = new_cooling_receive(|_| 1);
    let height = f.carrier.momentum.height;
    f.z.insert_momentums_to(height);
    assert_ne!(
        momentum_at(&f.z.chain(), height).hash,
        f.carrier.momentum.hash
    );
    let before = snapshot_chain(&f.z.chain());
    let side = f.side_chain();
    let mut unsigned_tail = side.clone();
    unsigned_tail[1] = altered(&side[1], |m| m.signature[0] ^= 0xff);

    f.hooks.reset_counts();
    for side in [&side, &unsigned_tail] {
        let (idx, err) = f.bridge.insert_chain(side);
        let err = err.expect("the receives are cooling down");
        assert_eq!(idx, 0);
        assert!(err.is_import_deferred(), "{err:?}");
        assert_eq!(blamed_for(side, idx, &err), "nobody");
        assert_eq!(f.hooks.rollbacks(), 0);
        expect_chain_equals(&f.z.chain(), &before);
    }

    // A receive known to have another result has nothing to wait for.
    let mut wrong = side.clone();
    wrong[0] = clone_detailed_with(&f.carrier, |d| {
        let receives = d
            .account_blocks
            .iter_mut()
            .filter(|b| b.address == PILLAR_CONTRACT);
        for block in receives {
            block.changes_hash = Hash::new(b"not what the receive changes");
        }
    });
    let (idx, err) = f.bridge.insert_chain(&wrong);
    let err = err.expect("another result");
    assert!(uncommitted_body(&err).is_some(), "{err:?}");
    assert_eq!(blamed_for(&wrong, idx, &err), "0");
    expect_chain_equals(&f.z.chain(), &before);

    // The branch is tried once the receives may be executed again.
    f.clock.advance(Duration::from_secs(31));
    f.hooks.reset_counts();
    let (idx, err) = f.bridge.insert_chain(&side);
    let err = err.expect("the tail claims another state");
    assert_eq!(idx, 1, "{err:?}");
    assert!(side_chain_rejected(&err).is_some(), "{err:?}");
    assert_eq!(f.hooks.rollbacks(), 2);
    expect_chain_equals(&f.z.chain(), &before);
    f.z.stop_panic();
}

/// Receives whose results are at hand are not executed again, so their branch need not wait.
#[test]
fn test_insert_chain_side_chain_with_the_patches_at_hand_does_not_wait() {
    let f = new_cooling_receive(|_| 64 * 1024);
    f.z.insert_momentums_to(f.carrier.momentum.height);
    let (idx, err) = f.bridge.insert_chain(&f.side_chain());
    let err = err.expect("the tail claims another state");
    assert_eq!(idx, 1, "{err:?}");
    assert!(side_chain_rejected(&err).is_some(), "{err:?}");
    f.z.stop_panic();
}

/// The result of the first receive does not spare executing the one behind it.
#[test]
fn test_insert_chain_side_chain_with_one_patch_at_hand_waits() {
    let f = new_cooling_receive(|[first, second]| {
        assert!(first < second, "{first} {second}");
        first
    });
    f.z.insert_momentums_to(f.carrier.momentum.height);
    let before = snapshot_chain(&f.z.chain());
    f.hooks.reset_counts();
    let (idx, err) = f.bridge.insert_chain(&f.side_chain());
    let err = err.expect("the second receive is cooling down");
    assert_eq!(idx, 0);
    assert!(err.is_import_deferred(), "{err:?}");
    assert_eq!(f.hooks.rollbacks(), 0);
    expect_chain_equals(&f.z.chain(), &before);
    f.z.stop_panic();
}

/// go-zenon-v1 `TestReorgDeferredCooldownOnCanonicalLeadDoesNotBlockReorg`: what is on the chain
/// already is not executed again.
#[test]
fn test_insert_chain_cooldown_on_the_canonical_lead_does_not_hold_back_a_side_chain() {
    let f = new_cooling_receive(|_| 1);
    let height = f.carrier.momentum.height;
    assert!(f.other.insert_chain(&[Arc::clone(&f.carrier)]).1.is_none());
    f.z.insert_momentums_to(height + 1);
    let before = snapshot_chain(&f.z.chain());

    let mut batch = f.side_chain();
    let head = batch[1].momentum.clone();
    let tail = producer_momentum(&f.z, &head, height + 2);
    batch.extend(detailed_of(&[tail]));
    let (idx, err) = f.bridge.insert_chain(&batch);
    let err = err.expect("the head claims another state");
    assert_eq!(idx, 1, "{err:?}");
    assert!(side_chain_rejected(&err).is_some(), "{err:?}");
    expect_chain_equals(&f.z.chain(), &before);
    f.z.stop_panic();
}

#[test]
fn test_insert_chain_far_embedded_oversized_patch_and_failure_receipt_retry_bounds() {
    // Subtest 1: oversized patch cooldown -> ImportDeferredError during cooldown, commits after expiry.
    {
        let z = new_mock_zenon();
        z.hold_inserts_for(Some(PILLAR_CONTRACT));
        let send = z
            .insert_send_block(
                AccountBlock {
                    address: g::PILLAR4.address,
                    to_address: PILLAR_CONTRACT,
                    data: ABI_PILLARS
                        .pack_method(DEPOSIT_QSR_METHOD_NAME, &[])
                        .unwrap(),
                    token_standard: QSR_TOKEN_STANDARD,
                    amount: WireInt::from_u256(PILLAR_QSR_STAKE_BASE_AMOUNT),
                    ..AccountBlock::default()
                },
                None,
                SKIP_VM_CHANGES,
            )
            .unwrap();
        z.insert_new_momentum();
        let confirm_h = z
            .chain()
            .get_frontier_momentum_store()
            .unwrap()
            .get_block_confirmation_height(send.hash)
            .unwrap();
        let confirm_m = momentum_at(&z.chain(), confirm_h);
        z.insert_momentums_to(confirm_h + 360);

        let gen_sup = new_supervisor_with_params(Some(z.chain()), Some(z.consensus()), z.params());
        let exec = gen_sup.generate_auto_receive(&send).unwrap();
        let mut user_tmpl = AccountBlock {
            block_type: BLOCK_TYPE_USER_SEND,
            address: g::USER1.address,
            to_address: g::USER2.address,
            token_standard: ZNN_TOKEN_STANDARD,
            amount: WireInt::from(3_i64),
            ..AccountBlock::default()
        };
        let u1_signer = kp_signer(&g::USER1);
        let user_tx = gen_sup
            .generate_from_template(&mut user_tmpl, Some(&*u1_signer))
            .unwrap();
        let genuine = build_signed_extension_momentum(&z, vec![exec.transaction, user_tx]);
        let user_idx = genuine
            .account_blocks
            .iter()
            .position(|b| b.address == g::USER1.address)
            .unwrap();

        let guarded = chain_hooks(&z.chain());
        let cs: Arc<dyn Consensus> = z.consensus();
        let sup = Arc::new(new_supervisor_with_params(
            Some(z.chain()),
            Some(Arc::clone(&cs) as Arc<dyn Consensus>),
            z.params(),
        ));
        let ver: Arc<dyn Verifier> = Arc::new(new_verifier_with_params(
            z.chain(),
            Some(Arc::clone(&cs) as Arc<dyn Consensus>),
            make_canonical_plasma_fn(z.params()),
            z.params(),
        ));
        let clock = SteppedClock::new();
        let bridge = new_chain_bridge_with_clock(
            z.chain(),
            cs.clone() as Arc<dyn ConsensusVerifier>,
            ver,
            sup,
            panic_fatal_handler_of(&z),
            clock.now_fn(),
        );
        bridge.configure_embedded_receive_cache_for_test(
            1,
            Duration::from_secs(30),
            clock.now_fn(),
        );

        let bad1 = clone_detailed_with(&genuine, |d| {
            d.account_blocks[user_idx].changes_hash = Hash::new(b"oversized-bad-1");
        });
        guarded.reset_counts();
        let (_, err) = bridge.insert_chain(&[bad1]);
        let err = err.expect("bad1 rejected");
        let rejected = uncommitted_body(&err).unwrap_or_else(|| panic!("{err:?}"));
        assert_eq!(rejected.momentum, genuine.momentum.identifier());
        assert_eq!(guarded.get_momentum_store_count(confirm_m.identifier()), 1);

        for i in 2..=4u8 {
            let bad = clone_detailed_with(&genuine, |d| {
                d.account_blocks[user_idx].changes_hash = Hash::new(&[b'0' + i, b'b', b'a', b'd']);
            });
            guarded.reset_counts();
            let (_, err) = bridge.insert_chain(&[bad]);
            let err = err.expect("deferred during cooldown");
            assert!(err.is_import_deferred());
            assert!(err.is_import_deferred());
            assert!(side_chain_rejected(&err).is_none());
            assert_eq!(guarded.get_momentum_store_count(confirm_m.identifier()), 0);
        }

        // Genuine during cooldown is also deferred (0 lookups).
        guarded.reset_counts();
        let (_, err) = bridge.insert_chain(&[Arc::clone(&genuine)]);
        let err = err.expect("genuine deferred during cooldown");
        assert!(err.is_import_deferred());
        assert_eq!(guarded.get_momentum_store_count(confirm_m.identifier()), 0);

        // After cooldown elapses -> genuine commits with 1 lookup.
        clock.advance(Duration::from_secs(31));
        guarded.reset_counts();
        assert!(bridge.insert_chain(&[Arc::clone(&genuine)]).1.is_none());
        assert_eq!(guarded.get_momentum_store_count(confirm_m.identifier()), 1);
        expect_frontier_at(&z.chain(), &genuine.momentum);
        z.stop_panic();
    }

    // Subtest 2: failed contract receipt (ErrNothingToWithdraw) cooldown & immediate genuine import.
    {
        let z = new_mock_zenon();
        z.hold_inserts_for(Some(PILLAR_CONTRACT));
        let send = z
            .insert_send_block(
                AccountBlock {
                    address: g::USER1.address,
                    to_address: PILLAR_CONTRACT,
                    data: ABI_PILLARS
                        .pack_method(COLLECT_REWARD_METHOD_NAME, &[])
                        .unwrap(),
                    ..AccountBlock::default()
                },
                None,
                SKIP_VM_CHANGES,
            )
            .unwrap();
        z.insert_new_momentum();
        let confirm_h = z
            .chain()
            .get_frontier_momentum_store()
            .unwrap()
            .get_block_confirmation_height(send.hash)
            .unwrap();
        let confirm_m = momentum_at(&z.chain(), confirm_h);
        z.insert_momentums_to(confirm_h + 360);

        let gen_sup = new_supervisor_with_params(Some(z.chain()), Some(z.consensus()), z.params());
        let exec = gen_sup.generate_auto_receive(&send).unwrap();
        assert!(exec.returned_error.is_some());
        let genuine = build_signed_extension_momentum(&z, vec![exec.transaction]);

        let guarded = chain_hooks(&z.chain());
        let cs: Arc<dyn Consensus> = z.consensus();
        let sup = Arc::new(new_supervisor_with_params(
            Some(z.chain()),
            Some(Arc::clone(&cs) as Arc<dyn Consensus>),
            z.params(),
        ));
        let ver: Arc<dyn Verifier> = Arc::new(new_verifier_with_params(
            z.chain(),
            Some(Arc::clone(&cs) as Arc<dyn Consensus>),
            make_canonical_plasma_fn(z.params()),
            z.params(),
        ));
        let clock = SteppedClock::new();
        let bridge = new_chain_bridge_with_clock(
            z.chain(),
            cs.clone() as Arc<dyn ConsensusVerifier>,
            ver,
            sup,
            panic_fatal_handler_of(&z),
            clock.now_fn(),
        );
        bridge.configure_embedded_receive_cache_for_test(
            64 * 1024,
            Duration::from_secs(30),
            clock.now_fn(),
        );

        let bad1 = clone_detailed_with(&genuine, |d| {
            d.account_blocks[0].changes_hash = Hash::new(b"fail-receipt-bad-1");
        });
        guarded.reset_counts();
        let (_, err) = bridge.insert_chain(&[bad1]);
        let err = err.expect("unclassified error on failed receipt mismatch");
        assert!(side_chain_rejected(&err).is_none());
        assert_eq!(guarded.get_momentum_store_count(confirm_m.identifier()), 1);

        for i in 2..=4u8 {
            let bad = clone_detailed_with(&genuine, |d| {
                d.account_blocks[0].changes_hash = Hash::new(&[b'a' + i, b'f', b'a', b'i', b'l']);
            });
            guarded.reset_counts();
            let (_, err) = bridge.insert_chain(&[bad]);
            let err = err.expect("deferred during cooldown");
            assert!(side_chain_rejected(&err).is_none());
            assert_eq!(guarded.get_momentum_store_count(confirm_m.identifier()), 0);
        }

        // After cooldown elapses -> eligible again (1 lookup), then renewed cooldown (0 lookups).
        clock.advance(Duration::from_secs(31));
        let bad5 = clone_detailed_with(&genuine, |d| {
            d.account_blocks[0].changes_hash = Hash::new(b"fail-receipt-bad-5");
        });
        guarded.reset_counts();
        let (_, err) = bridge.insert_chain(&[bad5]);
        assert!(side_chain_rejected(&err.unwrap()).is_none());
        assert_eq!(guarded.get_momentum_store_count(confirm_m.identifier()), 1);

        // Even while cooldown is active, genuine matching failure receipt bypasses cooldown & commits!
        guarded.reset_counts();
        assert!(bridge.insert_chain(&[Arc::clone(&genuine)]).1.is_none());
        assert_eq!(guarded.get_momentum_store_count(confirm_m.identifier()), 1);
        expect_frontier_at(&z.chain(), &genuine.momentum);
        z.stop_panic();
    }
}

/// An origin that lists momentums which do not chain is quarantined for it, not the peer that
/// serves them. So is one that lists a hash and serves other bytes under it.
#[tokio::test]
async fn test_download_batch_that_does_not_chain_is_not_blamed_on_the_honest_supplier() {
    for use_own_momentum in [false, true] {
        let z = new_mock_zenon();
        z.insert_momentums_to(6);
        let genuine = build_fork(&z, 6, 8, 1);
        let f6 = momentum_at(&z.chain(), 6);
        let garbage_m = if use_own_momentum {
            attacker_momentum(&f6, 7)
        } else {
            let mut g_m = unsigned_momentum(&f6, 7);
            g_m.hash = Hash::new(b"a hash no momentum has");
            g_m
        };
        let garbage = detailed_of(std::slice::from_ref(&garbage_m))[0].clone();
        let (_c, _v, bridge) = new_side_chain_bridge(&z);
        let before = snapshot_chain(&z.chain());
        let dl = DownloadHarness::new(bridge);

        let mut listed = local_hashes(&z);
        listed.extend([garbage.momentum.hash, genuine[1].momentum.hash]);
        let served = [garbage, Arc::clone(&genuine[1])];
        let origin = dl.add_serving("origin", &listed, &served);
        let remote = with_branch(&local_hashes(&z), 6, &genuine);
        dl.add_serving("supplier", &remote, &genuine);

        let err = dl.sync(&origin).await.expect_err("does not chain");
        assert!(err.is_sync_origin_rejected(), "{err}");
        // Other bytes than the listed ones are refused on delivery, before any import can fail.
        let dropped: &[&str] = if use_own_momentum { &["origin"] } else { &[] };
        dl.expect_blamed(dropped, &["origin"]);
        expect_chain_equals(&z.chain(), &before);
        z.stop_panic();
    }
}

/// The start of a fork is not longer than the local branch before the rest of it arrived. It
/// waits for that instead of being refused, and the fork is adopted in the same session.
#[tokio::test]
async fn test_download_prefix_that_is_not_yet_longer_drops_nobody() {
    let z = new_mock_zenon();
    z.insert_momentums_to(6);
    let branch = build_fork(&z, 5, 7, 2);
    let (_c, _v, bridge) = new_side_chain_bridge(&z);
    let before = snapshot_chain(&z.chain());
    let dl = DownloadHarness::new(bridge);
    let remote = with_branch(&local_hashes(&z), 5, &branch);

    // The peers serve the last momentum on its own at first, which makes the session look for the
    // fork, and then hold it back.
    let requests = Arc::new(Mutex::new(Vec::new()));
    let held_back = Arc::new(AtomicBool::new(true));
    let script = || -> BlockScript {
        let (requests, held_back) = (Arc::clone(&requests), Arc::clone(&held_back));
        let have = branch.clone();
        Box::new(move |hashes| {
            requests.lock().push(hashes.to_vec());
            let first = requests.lock().len() == 1;
            let all = first || !held_back.load(Ordering::SeqCst);
            Some(pick_blocks(hashes, if all { &have } else { &have[..1] }))
        })
    };
    let origin = dl.add("origin", 7, lists(&remote), script());
    dl.add("supplier", 7, lists(&remote), script());

    let session = {
        let downloader = Arc::clone(&dl.downloader);
        let origin = Arc::clone(&origin) as Arc<dyn SyncPeer>;
        tokio::spawn(async move { downloader.synchronise_with(origin).await })
    };
    // Asked for the last one again and again: the start of the fork has arrived and waits.
    let last = vec![branch[1].momentum.hash];
    let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
    while requests.lock().iter().filter(|r| **r == last).count() < 3 {
        assert!(!session.is_finished(), "session ended early");
        assert!(tokio::time::Instant::now() < deadline, "fork not requested");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    expect_chain_equals(&z.chain(), &before);
    held_back.store(false, Ordering::SeqCst);
    session.await.expect("session task").expect("session");
    dl.expect_blamed(&[], &[]);
    expect_frontier_at(&z.chain(), &branch[1].momentum);
    z.stop_panic();
}

#[tokio::test]
async fn test_download_branch_too_deep_is_blamed_on_the_origin() {
    let z = new_mock_zenon();
    z.insert_momentums_to(40);
    let branch = build_fork(&z, 5, 41, 2);
    let (_c, _v, bridge) = new_side_chain_bridge(&z);
    let before = snapshot_chain(&z.chain());
    let dl = DownloadHarness::new(bridge);
    let remote = with_branch(&local_hashes(&z), 5, &branch);
    let origin = dl.add_serving("origin", &remote, &branch);
    dl.add_serving("supplier", &remote, &branch);

    let err = dl.sync(&origin).await.expect_err("too deep");
    assert!(err.is_sync_origin_rejected(), "{err}");
    dl.expect_blamed(&["origin"], &[]);
    expect_chain_equals(&z.chain(), &before);
    z.stop_panic();
}

#[test]
fn test_insert_chain_malformed_side_chain_does_not_roll_back() {
    let f = new_restore_fixture(false);
    assert!(f
        .bridge
        .insert_chain(&[Arc::clone(&f.detailed)])
        .1
        .is_none());
    let frontier =
        f.z.chain()
            .get_frontier_momentum_store()
            .unwrap()
            .identifier()
            .unwrap();
    assert_eq!(frontier, f.detailed.momentum.identifier());

    let max_blocks = f.z.params().max_account_blocks_in_momentum;
    let oversized = vec![f.detailed.account_blocks[0].clone(); max_blocks + 1];
    let head = Momentum {
        version: 1,
        chain_identifier: 1,
        height: frontier.height,
        previous_hash: f.previous.hash,
        hash: Hash::new(b"side-chain head"),
        ..Momentum::default()
    };
    let tail = Momentum {
        version: 1,
        chain_identifier: 1,
        height: frontier.height + 1,
        previous_hash: head.hash,
        hash: Hash::new(b"side-chain tail"),
        ..Momentum::default()
    };
    let side = vec![
        Arc::new(DetailedMomentum {
            momentum: head,
            account_blocks: oversized,
        }),
        Arc::new(DetailedMomentum {
            momentum: tail,
            account_blocks: vec![],
        }),
    ];
    assert!(f.bridge.insert_chain(&side).1.is_some());
    assert_eq!(
        f.z.chain()
            .get_frontier_momentum_store()
            .unwrap()
            .identifier()
            .unwrap(),
        frontier
    );
    f.z.stop_panic();
}

#[test]
fn test_insert_chain_does_not_mutate_caller_detailed_momentum() {
    let f = new_restore_fixture(false);
    let pool_copy = byte_different_copy(&f.receive.block);
    f.bridge
        .add_account_blocks(std::slice::from_ref(&pool_copy), &CancellationToken::new())
        .refusal
        .map_or(Ok(()), Err)
        .unwrap();

    let supplied = Arc::new(DetailedMomentum {
        momentum: f.detailed.momentum.clone(),
        account_blocks: f.detailed.account_blocks.clone(),
    });
    let before_hash = supplied.momentum.hash;
    let before_blocks = supplied.account_blocks.clone();

    assert!(f.bridge.insert_chain(&[Arc::clone(&supplied)]).1.is_none());
    assert_eq!(supplied.momentum.hash, before_hash);
    assert_eq!(supplied.account_blocks.len(), before_blocks.len());
    assert!(supplied.account_blocks[0].equal_bytes(&before_blocks[0]));
    f.z.stop_panic();
}

#[test]
fn test_insert_chain_does_not_write_to_caller_account_blocks() {
    let f = new_restore_fixture(false);
    let pool_copy = byte_different_copy(&f.receive.block);
    f.bridge
        .add_account_blocks(std::slice::from_ref(&pool_copy), &CancellationToken::new())
        .refusal
        .map_or(Ok(()), Err)
        .unwrap();

    let mut supplied_block = f.detailed.account_blocks[0].clone();
    const SENTINEL: u64 = 12345;
    supplied_block.base_plasma = SENTINEL;
    supplied_block.total_plasma = SENTINEL;
    let supplied = Arc::new(DetailedMomentum {
        momentum: f.detailed.momentum.clone(),
        account_blocks: vec![supplied_block],
    });

    // Concurrent reader models fetcher broadcast reading caller's Arc<DetailedMomentum>.
    let reader_ref = Arc::clone(&supplied);
    let reader = std::thread::spawn(move || {
        let mut acc = 0u64;
        for _ in 0..5000 {
            for b in &reader_ref.account_blocks {
                acc = acc.wrapping_add(b.base_plasma).wrapping_add(b.total_plasma);
            }
        }
        acc
    });
    assert!(f.bridge.insert_chain(&[Arc::clone(&supplied)]).1.is_none());
    let _ = reader.join().unwrap();

    assert_eq!(supplied.account_blocks[0].base_plasma, SENTINEL);
    assert_eq!(supplied.account_blocks[0].total_plasma, SENTINEL);
    let committed =
        f.z.chain()
            .get_frontier_momentum_store()
            .unwrap()
            .get_account_block(f.receive.block.header())
            .unwrap()
            .unwrap();
    assert!(committed.equal_bytes(&f.receive.block));
    f.z.stop_panic();
}

#[test]
fn test_insert_chain_replacement_prefix_beyond_cache_window_is_kept() {
    let committed = ROLLBACK_CACHE_SIZE + 1;
    let f = new_fork_fixture(6, (5 + committed + 1) as u64);
    let (counting, _v, bridge) = new_side_chain_bridge(&f.z);

    let mut candidates = f.fork[..committed].to_vec();
    let last = f.fork[committed - 1].momentum.clone();
    candidates.extend(invalid_tail(last.clone(), last.height + 1));

    let (idx, err) = bridge.insert_chain(&candidates);
    assert!(err.is_some());
    assert_eq!(idx, committed);
    assert_eq!(counting.rollbacks(), 1);
    expect_frontier_at(&f.z.chain(), &last);

    assert!(bridge.insert_chain(&f.fork[committed..]).1.is_none());
    expect_frontier_at(&f.z.chain(), &f.fork.last().unwrap().momentum);
    f.z.stop_panic();
}

#[test]
fn test_insert_chain_repeated_restores_keep_stored_patches_identical() {
    let z = new_mock_zenon();
    z.insert_momentums_to(6);
    let (counting, _v, _) = new_side_chain_bridge(&z);
    let before = snapshot_chain(&z.chain());
    let target = momentum_at(&z.chain(), 4).identifier();
    let capture_dumps = |c: &Arc<Chain>| -> Vec<Vec<u8>> {
        let insert = c.acquire_insert("capture patches");
        let removed = c.capture_branch_above(&insert, target).unwrap();
        insert.unlock();
        removed
            .into_iter()
            .map(|r| r.changes.dump().to_vec())
            .collect()
    };
    let patches_before = capture_dumps(&z.chain());

    for attempt in 0..3 {
        let (_v, bridge) = bridge_on(&z);
        let head = producer_momentum(&z, &momentum_at(&z.chain(), 4), 5);
        let mut batch = detailed_of(std::slice::from_ref(&head));
        batch.extend(invalid_tail(head, 7));
        assert!(bridge.insert_chain(&batch).1.is_some());
        assert_eq!(counting.rollbacks(), 2 * (attempt + 1));
        expect_chain_equals(&z.chain(), &before);
        assert_eq!(capture_dumps(&z.chain()), patches_before);
    }
    z.stop_panic();
}

#[test]
fn test_insert_chain_restore_boundary_at_depth_limit() {
    for (committed, restored) in [(30usize, true), (31usize, false)] {
        let f = new_fork_fixture(35, 37);
        assert_eq!(f.removed, 30);
        let (counting, _v, bridge) = new_side_chain_bridge(&f.z);

        let mut candidates = f.fork[..committed].to_vec();
        let last = f.fork[committed - 1].momentum.clone();
        candidates.extend(invalid_tail(last.clone(), last.height + 1));

        let (idx, err) = bridge.insert_chain(&candidates);
        assert!(err.is_some());
        assert_eq!(idx, committed);
        if restored {
            assert_eq!(counting.rollbacks(), 2);
            expect_chain_equals(&f.z.chain(), &f.original);
        } else {
            assert_eq!(counting.rollbacks(), 1);
            expect_frontier_at(&f.z.chain(), &last);
        }
        assert!(bridge.insert_chain(&f.fork).1.is_none());
        expect_frontier_at(&f.z.chain(), &f.fork.last().unwrap().momentum);
        f.z.stop_panic();
    }
}

#[test]
fn test_insert_chain_known_prefix_offsets_returned_index() {
    let f = new_fork_fixture(7, 9);
    let (counting, _v, bridge) = new_side_chain_bridge(&f.z);
    let known = prefetch_above(&f.z, 3, 5);
    assert_eq!(known.len(), 2);

    let mut candidates = known.clone();
    candidates.extend(f.fork[..2].iter().cloned());
    candidates.extend(invalid_tail(f.fork[1].momentum.clone(), 10));

    let (idx, err) = bridge.insert_chain(&candidates);
    assert!(err.is_some());
    assert_eq!(idx, known.len() + 2);
    assert_eq!(counting.rollbacks(), 2);
    expect_chain_equals(&f.z.chain(), &f.original);

    let mut full = known;
    full.extend(f.fork.iter().cloned());
    assert!(bridge.insert_chain(&full).1.is_none());
    expect_frontier_at(&f.z.chain(), &f.fork.last().unwrap().momentum);
    f.z.stop_panic();
}

#[test]
fn test_insert_chain_restore_after_commit_fails_past_cache_update() {
    let f = new_fork_fixture(7, 9);
    let (counting, _v, bridge) = new_side_chain_bridge(&f.z);
    counting.set_fail_commit_of(Some(f.fork[1].momentum.hash));
    let (idx, err) = bridge.insert_chain(&f.fork);
    assert!(err.is_some());
    assert_eq!(idx, 1);
    assert_eq!(counting.rollbacks(), 2);
    expect_chain_equals(&f.z.chain(), &f.original);

    counting.set_fail_commit_of(None);
    assert!(bridge.insert_chain(&f.fork).1.is_none());
    expect_frontier_at(&f.z.chain(), &f.fork.last().unwrap().momentum);
    f.z.stop_panic();
}

#[test]
fn test_insert_chain_pending_pool_after_restore() {
    for account_kind in ["recent-acknowledgement", "touched-account"] {
        for stage in ["head", "later"] {
            let (z, original, fork, address, recipient) = if account_kind == "touched-account" {
                let z = new_mock_zenon();
                z.insert_momentums_to(5);
                z.insert_send_block(
                    AccountBlock {
                        address: g::USER1.address,
                        to_address: g::USER2.address,
                        token_standard: ZNN_TOKEN_STANDARD,
                        amount: WireInt::from(2_i64),
                        ..AccountBlock::default()
                    },
                    None,
                    SKIP_VM_CHANGES,
                );
                z.insert_momentums_to(6);
                let orig = snapshot_chain(&z.chain());
                let fk = build_fork(&z, 5, 7, 1);
                (z, orig, fk, g::USER1.address, g::USER2.address)
            } else {
                let ff = new_fork_fixture(6, 7);
                (
                    ff.z,
                    ff.original,
                    ff.fork,
                    g::USER2.address,
                    g::USER1.address,
                )
            };

            let ma = if account_kind == "touched-account" {
                momentum_at(&z.chain(), 5).identifier()
            } else {
                z.chain()
                    .get_frontier_momentum_store()
                    .unwrap()
                    .identifier()
                    .unwrap()
            };

            let mut pending: HashMap<Hash, AccountBlock> = HashMap::new();
            let mut patches: HashMap<Hash, Vec<u8>> = HashMap::new();
            for amount in [3i64, 4] {
                let blk = z
                    .insert_send_block(
                        AccountBlock {
                            address,
                            to_address: recipient,
                            momentum_acknowledged: ma,
                            token_standard: ZNN_TOKEN_STANDARD,
                            amount: WireInt::from(amount),
                            ..AccountBlock::default()
                        },
                        None,
                        SKIP_VM_CHANGES,
                    )
                    .unwrap();
                assert_eq!(blk.momentum_acknowledged, ma);
                let p = z.chain().get_patch(blk.address, blk.identifier()).unwrap();
                patches.insert(blk.hash, p.dump().to_vec());
                pending.insert(blk.hash, blk);
            }
            assert_eq!(
                z.chain().get_all_uncommitted_account_blocks().len(),
                pending.len()
            );
            let pool_frontier = z
                .chain()
                .get_frontier_account_store(address)
                .identifier()
                .unwrap();
            let bal_before = z
                .chain()
                .get_frontier_account_store(address)
                .get_balance(ZNN_TOKEN_STANDARD)
                .unwrap();

            let (counting, _v, _) = new_side_chain_bridge(&z);
            let carried = fork[0].account_blocks.clone();
            assert!(!carried.is_empty());
            let (candidates, want_failed) = if stage == "head" {
                let mut head = unsigned_momentum(&momentum_at(&z.chain(), 5), 6);
                head.content = fork[0].momentum.content.clone();
                let ts = SystemTime::UNIX_EPOCH + Duration::from_secs(head.timestamp_unix);
                head = signed_by(head, &elected_key(&z, ts));
                let tail = attacker_momentum(&head, 7);
                (
                    vec![
                        Arc::new(DetailedMomentum {
                            momentum: head,
                            account_blocks: carried.clone(),
                        }),
                        detailed_of(&[tail])[0].clone(),
                    ],
                    0usize,
                )
            } else {
                let bad = producer_momentum(&z, &fork[0].momentum, 7);
                (
                    vec![Arc::clone(&fork[0]), detailed_of(&[bad])[0].clone()],
                    1usize,
                )
            };

            for attempt in 0..2 {
                let (_v, bridge) = bridge_on(&z);
                let (failed, err) = bridge.insert_chain(&candidates);
                assert!(err.is_some());
                assert_eq!(failed, want_failed);
                assert_eq!(counting.rollbacks(), 2 * (attempt + 1));
                expect_chain_equals(&z.chain(), &original);

                let pool = z.chain().get_all_uncommitted_account_blocks();
                assert_eq!(pool.len(), pending.len());
                for blk in &pool {
                    let prev = pending.get(&blk.hash).expect("pending block preserved");
                    assert!(blk.equal_bytes(prev));
                    let p = z.chain().get_patch(blk.address, blk.identifier()).unwrap();
                    assert_eq!(p.dump(), patches[&blk.hash]);
                    for rej in &carried {
                        assert_ne!(blk.hash, rej.hash);
                    }
                }
                assert_eq!(
                    z.chain()
                        .get_frontier_account_store(address)
                        .identifier()
                        .unwrap(),
                    pool_frontier
                );
                assert_eq!(
                    z.chain()
                        .get_frontier_account_store(address)
                        .get_balance(ZNN_TOKEN_STANDARD)
                        .unwrap(),
                    bal_before
                );
            }
            z.stop_panic();
        }
    }
}

/// The branch that wins confirms the same block of USER1, so what USER1 has pending on top of it
/// stays, up to the first block that rests on the branch that lost (go-zenon-v1
/// `AccountPool.planPruneAfterRollbackLocked`).
#[test]
fn test_insert_chain_side_chain_cuts_pending_blocks_only_where_they_became_invalid() {
    let z = new_mock_zenon();
    z.insert_momentums_to(5);
    let fork_point = momentum_at(&z.chain(), 5).identifier();
    let send = |from: Address, amount: i64, acknowledged: HashHeight| {
        z.insert_send_block(
            AccountBlock {
                address: from,
                to_address: g::USER2.address,
                momentum_acknowledged: acknowledged,
                token_standard: ZNN_TOKEN_STANDARD,
                amount: WireInt::from(amount),
                ..AccountBlock::default()
            },
            None,
            SKIP_VM_CHANGES,
        )
        .unwrap()
    };
    let shared = send(g::USER1.address, 1, fork_point);
    send(g::USER3.address, 1, fork_point);
    z.insert_momentums_to(6);
    let fork = build_fork(&z, 5, 7, 1);
    assert_eq!(fork[0].account_blocks[0].hash, shared.hash);

    let replaced = momentum_at(&z.chain(), 6).identifier();
    let kept = send(g::USER1.address, 2, fork_point);
    send(g::USER1.address, 3, replaced);
    let bystander = send(g::USER4.address, 4, fork_point);

    let (counting, _v, bridge) = new_side_chain_bridge(&z);
    let (_, err) = bridge.insert_chain(&fork);
    assert!(err.is_none(), "{err:?}");
    assert_eq!(counting.rollbacks(), 1);
    expect_frontier_at(&z.chain(), &fork[1].momentum);

    let pending = |address| -> Vec<Hash> {
        let blocks = z.chain().get_uncommitted_account_blocks_by_address(address);
        blocks.iter().map(|block| block.hash).collect()
    };
    assert_eq!(pending(g::USER1.address), [kept.hash]);
    assert_eq!(pending(g::USER4.address), [bystander.hash]);
    z.stop_panic();
}

#[test]
fn test_insert_chain_kept_prefix_does_not_resurrect_pending() {
    let f = new_fork_fixture(6, 8);
    let ma =
        f.z.chain()
            .get_frontier_momentum_store()
            .unwrap()
            .identifier()
            .unwrap();
    let pending =
        f.z.insert_send_block(
            AccountBlock {
                address: g::USER2.address,
                to_address: g::USER1.address,
                momentum_acknowledged: ma,
                token_standard: ZNN_TOKEN_STANDARD,
                amount: WireInt::from(1_i64),
                ..AccountBlock::default()
            },
            None,
            SKIP_VM_CHANGES,
        )
        .unwrap();
    let (counting, _v, bridge) = new_side_chain_bridge(&f.z);
    let bad = attacker_momentum(&f.fork[1].momentum, 8);
    let candidates = vec![
        Arc::clone(&f.fork[0]),
        Arc::clone(&f.fork[1]),
        detailed_of(&[bad])[0].clone(),
    ];
    let (failed, err) = bridge.insert_chain(&candidates);
    assert!(err.is_some());
    assert_eq!(failed, 2);
    assert_eq!(counting.rollbacks(), 1);
    expect_frontier_at(&f.z.chain(), &f.fork[1].momentum);
    assert_ne!(
        momentum_at(&f.z.chain(), pending.momentum_acknowledged.height).hash,
        pending.momentum_acknowledged.hash
    );
    for blk in f.z.chain().get_all_uncommitted_account_blocks() {
        assert_ne!(blk.hash, pending.hash);
    }
    f.z.stop_panic();
}

#[test]
fn test_insert_chain_post_commit_failure_counts_committed_prefix() {
    for (failing, restored) in [(1usize, true), (2usize, false)] {
        let f = new_fork_fixture(7, 9);
        assert_eq!(f.removed, 2);
        let (counting, _v, bridge) = new_side_chain_bridge(&f.z);
        counting.set_fail_after_commit_of(Some(f.fork[failing].momentum.hash));
        let (idx, err) = bridge.insert_chain(&f.fork);
        assert!(err.is_some());
        assert_eq!(idx, failing);
        if restored {
            assert_eq!(counting.rollbacks(), 2);
            expect_chain_equals(&f.z.chain(), &f.original);
        } else {
            assert_eq!(counting.rollbacks(), 1);
            expect_frontier_at(&f.z.chain(), &f.fork[failing].momentum);
        }
        counting.set_fail_after_commit_of(None);
        assert!(bridge.insert_chain(&f.fork).1.is_none());
        expect_frontier_at(&f.z.chain(), &f.fork.last().unwrap().momentum);
        f.z.stop_panic();
    }
}

// =============================================================================
// 13. The pending pool and the import of a peer's momentums together
//     (go-zenon-v1 #101, #107, #151, #156)
// =============================================================================

/// The sends of the spork address that create a spork and activate it.
fn create_spork(z: &MockZenonImpl, name: &str) -> Hash {
    spork_call(
        z,
        SPORK_CREATE_METHOD_NAME,
        &[name.into(), "a description".into()],
    )
}

fn activate_spork(z: &MockZenonImpl, id: Hash) {
    spork_call(z, SPORK_ACTIVATE_METHOD_NAME, &[id.into()]);
}

fn spork_call(z: &MockZenonImpl, method: &str, args: &[AbiValue]) -> Hash {
    let call = AccountBlock {
        address: g::SPORK.address,
        to_address: SPORK_CONTRACT,
        data: ABI_SPORK.pack_method(method, args).unwrap(),
        ..AccountBlock::default()
    };
    z.insert_send_block(call, None, SKIP_VM_CHANGES)
        .unwrap()
        .hash
}

fn frontier_momentum(z: &MockZenonImpl) -> Momentum {
    let store = z.chain().get_frontier_momentum_store().unwrap();
    store.get_frontier_momentum().unwrap().unwrap()
}

/// A chain under dynamic plasma with the least room in a momentum. `fused_target` and
/// `work_target` are what a momentum may use before prices rise, up to twofold each time. One that
/// uses nothing brings them back to the minimum.
fn setup_volatile_prices(fused_target: u64, work_target: u64) -> Arc<MockZenonImpl> {
    let (z, _) = setup_dynamic_plasma_chain();
    let call = z.call_contract(AccountBlock {
        address: g::SPORK.address,
        to_address: PLASMA_CONTRACT,
        data: ABI_PLASMA
            .pack_method(
                SET_VARIABLES_METHOD_NAME,
                &[
                    AbiValue::Uint64(MAX_BASE_PLASMA_IN_MOMENTUM_LOWER_LIMIT),
                    AbiValue::Uint64(fused_target),
                    AbiValue::Uint64(work_target),
                    AbiValue::Uint8(100),
                    AbiValue::Uint8(1),
                ],
            )
            .unwrap(),
        ..AccountBlock::default()
    });
    for _ in 0..4 {
        z.insert_new_momentum();
    }
    call.expect_error(None);
    let frontier = frontier_momentum(&z);
    assert_eq!(
        (frontier.next_fusion_price, frontier.next_work_price),
        (MIN_RESOURCE_PRICE, MIN_RESOURCE_PRICE)
    );
    z
}

/// A transfer of one ZNN unit to USER2.
fn transfer(from: &KeyPair) -> AccountBlock {
    AccountBlock {
        block_type: BLOCK_TYPE_USER_SEND,
        address: from.address,
        to_address: g::USER2.address,
        token_standard: ZNN_TOKEN_STANDARD,
        amount: WireInt::from(1_i64),
        ..AccountBlock::default()
    }
}

fn generate(
    z: &MockZenonImpl,
    from: &KeyPair,
    mut template: AccountBlock,
) -> Result<AccountBlockTransaction, VmExecError> {
    z.supervisor()
        .generate_from_template(&mut template, Some(&*kp_signer(from)))
}

fn insert_pending(z: &MockZenonImpl, tx: AccountBlockTransaction) -> Result<(), ChainError> {
    let chain = z.chain();
    let insert = chain.acquire_insert("test pending block");
    chain.add_account_block_transaction(&insert, tx)
}

/// The pool holds exactly `blocks`, with these bytes.
fn expect_pending(z: &MockZenonImpl, blocks: &[&AccountBlock]) {
    let pending = z.chain().get_all_uncommitted_account_blocks();
    assert_eq!(pending.len(), blocks.len());
    for block in blocks {
        assert!(
            pending.iter().any(|pending| pending.equal_bytes(block)),
            "{block:?} is not among {pending:?}"
        );
    }
}

fn confirmed(z: &MockZenonImpl, block: &AccountBlock) -> AccountBlock {
    assert_eq!(
        z.chain()
            .get_patch(block.address, block.identifier())
            .map(|_| "pending"),
        None
    );
    let store = z.chain().get_frontier_account_store(block.address);
    store.by_height(block.height).unwrap().expect("confirmed")
}

fn roll_back_to(z: &MockZenonImpl, id: HashHeight) {
    let chain = z.chain();
    let insert = chain.acquire_insert("test rollback");
    chain.rollback_to(&insert, id).unwrap();
    chain.rollback_cache_to(&insert, id).unwrap();
}

/// The elected producer's momentum on top of the frontier with one block it was never executed
/// with, which is all a check before execution needs.
fn momentum_listing(z: &Arc<MockZenonImpl>, block: &AccountBlock) -> Arc<DetailedMomentum> {
    let previous = frontier_momentum(z);
    let mut momentum = unsigned_momentum(&previous, previous.height + 1);
    momentum.version = DYNAMIC_PLASMA_MOMENTUM_VERSION;
    momentum.next_fusion_price = MIN_RESOURCE_PRICE;
    momentum.next_work_price = MIN_RESOURCE_PRICE;
    momentum.content = MomentumContent::new(std::slice::from_ref(block));
    let producer = elected_key(z, momentum.timestamp_time());
    Arc::new(DetailedMomentum {
        momentum: signed_by(momentum, &producer),
        account_blocks: vec![block.clone()],
    })
}

/// The pool may keep a block that does not pay the current price, because the price rose or
/// because the block was made one momentum ago. A momentum may not list it all the same.
#[test]
fn test_insert_chain_refuses_an_underpriced_block_the_pool_holds() {
    let too_cheap = VerifierError::MBlockPriceTooSmall.to_string();
    for price_grace in [false, true] {
        let z = setup_volatile_prices(1, MAX_BASE_PLASMA_IN_MOMENTUM_LOWER_LIMIT - 1);
        let cheap = generate(&z, &g::USER3, transfer(&g::USER3)).unwrap();
        let block = cheap.block.clone();
        if price_grace {
            z.insert_send_block(transfer(&g::USER1), None, SKIP_VM_CHANGES);
            z.insert_new_momentum();
            insert_pending(&z, cheap).unwrap();
        } else {
            // Better paid blocks fill the momentum.
            insert_pending(&z, cheap).unwrap();
            for _ in 0..MAX_BASE_PLASMA_IN_MOMENTUM_LOWER_LIMIT / ACCOUNT_BLOCK_BASE_PLASMA {
                let well_paid = AccountBlock {
                    fused_plasma: 2 * ACCOUNT_BLOCK_BASE_PLASMA,
                    ..transfer(&g::USER1)
                };
                z.insert_send_block(well_paid, None, SKIP_VM_CHANGES);
            }
            z.insert_new_momentum();
        }
        assert_eq!(
            frontier_momentum(&z).next_fusion_price,
            2 * MIN_RESOURCE_PRICE
        );
        expect_pending(&z, &[&block]);
        let before = snapshot_chain(&z.chain());

        let detailed = momentum_listing(&z, &block);
        let altered = clone_detailed_with(&detailed, |d| {
            d.account_blocks[0].amount = WireInt::from(2_i64);
        });
        let (counting, _, bridge) = new_side_chain_bridge(&z);
        let insert = |d: &Arc<DetailedMomentum>| {
            let (_, err) = bridge.insert_chain(&[Arc::clone(d)]);
            assert_eq!(counting.rollbacks(), 0);
            assert!(counting.force_added().is_empty());
            expect_chain_equals(&z.chain(), &before);
            expect_pending(&z, &[&block]);
            let err = err.expect("an underpriced block");
            assert!(err.quarantines_peer(), "got {err}");
            err
        };

        // It is a verdict on a block and not on the header, so it is given anew every time.
        for _ in 0..2 {
            let err = insert(&altered);
            assert!(uncommitted_body(&err).is_some(), "got {err}");
            assert!(err.to_string().contains(&too_cheap), "got {err}");
            let err = insert(&detailed);
            assert!(side_chain_rejected(&err).is_some(), "got {err}");
            assert!(err.to_string().contains(&too_cheap), "got {err}");
            assert!(bridge.rejected_candidates().is_empty());
        }
        z.stop_panic();
    }
}

/// No hash covers the plasma fields of a block, so a peer can put anything there. What is stored
/// is what the block used, whether the pool holds the block or not.
#[test]
fn test_insert_chain_stores_the_real_plasma_of_a_block_served_with_forged_plasma() {
    for z in [new_mock_zenon(), setup_dynamic_plasma_chain().0] {
        let parent = frontier_momentum(&z).identifier();
        let sends = [&*g::USER1, &*g::USER3]
            .map(|from| generate(&z, from, transfer(from)).expect("generate a transfer"));
        let detailed = build_signed_extension_momentum(&z, sends.to_vec());
        let (_, _, bridge) = new_side_chain_bridge(&z);
        for held_by_the_pool in [true, false] {
            for forged in [0, 1, u64::MAX] {
                expect_pending(&z, &[]);
                if held_by_the_pool {
                    for send in &sends {
                        insert_pending(&z, send.clone()).unwrap();
                    }
                }
                let served = clone_detailed_with(&detailed, |d| {
                    for block in &mut d.account_blocks {
                        (block.base_plasma, block.total_plasma) = (forged, forged);
                    }
                });
                let (_, err) = bridge.insert_chain(&[served]);
                assert!(err.is_none(), "{err:?}");
                expect_frontier_at(&z.chain(), &detailed.momentum);
                for AccountBlockTransaction { block, .. } in &sends {
                    assert_eq!(block.base_plasma, ACCOUNT_BLOCK_BASE_PLASMA);
                    assert!(confirmed(&z, block).equal_bytes(block));
                }
                roll_back_to(&z, parent);
            }
        }
        z.stop_panic();
    }
}

/// `SetVariables` accepts parameters under which blocks that pay in fused plasma and carry a little
/// work double the price of work up to `u64::MAX` (`zenon_pow::dp`). The chain goes on there.
#[test]
fn test_insert_chain_work_price_at_its_limit() {
    // Two units of plasma, twice of what a momentum may use.
    const WORK: u64 = 3_000;
    let z = setup_volatile_prices(MAX_BASE_PLASMA_IN_MOMENTUM_LOWER_LIMIT - 1, 1);
    let send = |from: &KeyPair, fused_plasma: u64, difficulty: u64| {
        let store = z.chain().get_frontier_account_store(from.address);
        let previous = store.identifier().unwrap();
        let nonce = match difficulty {
            0 => Nonce::ZERO,
            _ => get_pow_nonce(difficulty, get_data_hash(from.address, previous.hash)),
        };
        let template = AccountBlock {
            fused_plasma,
            difficulty,
            nonce,
            ..transfer(from)
        };
        generate(&z, from, template).unwrap()
    };
    let base = ACCOUNT_BLOCK_BASE_PLASMA;
    let work_price = || frontier_momentum(&z).next_work_price;
    let produce = || {
        for from in [&*g::USER1, &*g::USER2] {
            insert_pending(&z, send(from, base, WORK)).unwrap();
        }
        z.insert_new_momentum();
    };
    let start = frontier_momentum(&z).height;
    while work_price() < u64::MAX {
        let before = work_price();
        produce();
        assert_eq!(work_price(), before.saturating_mul(2));
    }
    produce();
    assert_eq!(work_price(), u64::MAX);
    let at_limit = frontier_momentum(&z);
    assert_eq!(at_limit.next_fusion_price, MIN_RESOURCE_PRICE);

    // The pool: work is worth next to nothing, so it can't stand in for one unit of fused plasma.
    let cheap = send(&g::USER3, base - 1, WORK);
    let listing_cheap = momentum_listing(&z, &cheap.block);
    let err = insert_pending(&z, cheap).unwrap_err();
    assert!(matches!(err, ChainError::BlockPriceTooSmall), "got {err}");
    let paid = [&*g::USER3, &*g::USER4, &*g::USER5].map(|from| send(from, base, 0));
    for transaction in &paid {
        insert_pending(&z, transaction.clone()).unwrap();
    }

    // The selector takes them, and without work the price falls again.
    z.insert_new_momentum();
    let after = frontier_momentum(&z);
    assert_eq!(after.content.len(), paid.len());
    assert_eq!(after.next_work_price, MIN_RESOURCE_PRICE);

    // The verifier: the same momentums again, as a peer serves them.
    let produced = snapshot_chain(&z.chain());
    let branch = prefetch_above(&z, start, after.height);
    roll_back_to(&z, momentum_at(&z.chain(), start).identifier());
    let (_, _, bridge) = new_side_chain_bridge(&z);
    let import = |detailed: &[Arc<DetailedMomentum>]| {
        let (_, err) = bridge.insert_chain(detailed);
        assert!(err.is_none(), "{err:?}");
    };
    let refused = |detailed: Arc<DetailedMomentum>, verdict: VerifierError| {
        let err = bridge.insert_chain(&[detailed]).1.expect("refusal");
        assert!(side_chain_rejected(&err).is_some(), "got {err}");
        assert!(err.to_string().contains(&verdict.to_string()), "got {err}");
    };
    let [below_limit @ .., last_at_limit, after] = &branch[..] else {
        panic!("got {} momentums", branch.len());
    };
    import(below_limit);
    let mut one_less = at_limit.clone();
    one_less.next_work_price -= 1;
    let one_less = signed_by(one_less, &pillar_key(at_limit.producer()));
    refused(
        clone_detailed_with(last_at_limit, |d| d.momentum = one_less),
        VerifierError::MWorkPriceMismatch {
            have: u64::MAX,
            want: u64::MAX - 1,
        },
    );
    import(std::slice::from_ref(last_at_limit));
    refused(listing_cheap, VerifierError::MBlockPriceTooSmall);
    import(std::slice::from_ref(after));
    expect_chain_equals(&z.chain(), &produced);
    z.stop_panic();
}

/// Starts publishes in the middle of the next reorg and holds the reorg up until all of them wait
/// for it to end.
struct PublishDuringReorg {
    chain: Weak<Chain>,
    publishes: Mutex<Vec<Publish>>,
    publishers: Mutex<Vec<JoinHandle<PublishResult>>>,
}

type Publish = Box<dyn FnOnce() -> PublishResult + Send>;
type PublishResult = Result<AccountBlock, VmExecError>;

impl PublishDuringReorg {
    fn attach(z: &MockZenonImpl, publishes: Vec<Publish>) -> Arc<Self> {
        let listener = Arc::new(Self {
            chain: Arc::downgrade(&z.chain()),
            publishes: Mutex::new(publishes),
            publishers: Mutex::new(Vec::new()),
        });
        let registered: Arc<dyn MomentumEventListener> = listener.clone();
        z.chain().register(registered);
        listener
    }

    fn results(&self) -> Vec<PublishResult> {
        let publishers = std::mem::take(&mut *self.publishers.lock());
        assert!(!publishers.is_empty(), "no reorg took place");
        let join = |publisher: JoinHandle<_>| publisher.join().expect("publisher");
        publishers.into_iter().map(join).collect()
    }
}

impl MomentumEventListener for PublishDuringReorg {
    fn insert_momentum(&self, _detailed: &DetailedMomentum) {}

    fn delete_momentum(&self, _detailed: &DetailedMomentum) {
        let publishes = std::mem::take(&mut *self.publishes.lock());
        if publishes.is_empty() {
            return;
        }
        let publishers: Vec<_> = publishes.into_iter().map(thread::spawn).collect();
        let pool = self.chain.upgrade().expect("chain").account_pool();
        while pool.admissions_waiting_on_reorg() < publishers.len() {
            let early = publishers.iter().any(JoinHandle::is_finished);
            assert!(!early, "a publish did not wait for the reorg");
            thread::yield_now();
        }
        self.publishers.lock().extend(publishers);
    }
}

/// Admits the block `make` returns, as `ledger.publishRawTransaction` does: everything it is
/// checked against is read again in each attempt.
fn publish(
    z: &Arc<MockZenonImpl>,
    make: impl Fn(&MockZenonImpl) -> Result<AccountBlockTransaction, VmExecError> + Send + 'static,
) -> Publish {
    let z = Arc::clone(z);
    let policy = AdmissionWaitPolicy {
        max_wait: Duration::from_secs(60),
        ..AdmissionWaitPolicy::default()
    };
    Box::new(move || {
        z.chain().admit_account_block(policy, |attempt| {
            let transaction = make(&z)?;
            let block = transaction.block.clone();
            attempt.insert("test publish", transaction, PriceGrace::Strict)?;
            Ok(block)
        })
    })
}

/// A side chain that fails half-way leaves the pool as it was, and a publish that came in meanwhile
/// succeeds. The pool is full, so the publish takes the place of the account that came first.
#[test]
fn test_insert_chain_publish_waits_for_a_failing_side_chain_and_succeeds() {
    let z = new_mock_zenon_with_params(
        ProtocolParams::alphanet().with_uncommitted_pool_limits(3, 100, 0),
    );
    z.insert_momentums_to(7);
    let original = snapshot_chain(&z.chain());
    let fork = build_fork(&z, 5, 6, 1);
    let pending = [&*g::USER4, &*g::USER3, &*g::USER4, &*g::USER1, &*g::USER3]
        .map(|from| z.insert_send_block(transfer(from), None, SKIP_VM_CHANGES));
    let pending = pending.map(Option::unwrap);
    let sent = generate(&z, &g::USER5, transfer(&g::USER5)).unwrap().block;

    // Fails on its second momentum, when the first one is on the chain already.
    let mut candidates = fork.clone();
    candidates.extend(invalid_tail(fork[0].momentum.clone(), 8));
    let (counting, _, bridge) = new_side_chain_bridge(&z);
    let block = sent.clone();
    let publish = publish(&z, move |z| z.supervisor().apply_block(&mut block.clone()));
    let publisher = PublishDuringReorg::attach(&z, vec![publish]);
    let (failed, err) = bridge.insert_chain(&candidates);
    assert!(err.is_some());
    assert_eq!((failed, counting.rollbacks()), (1, 2));
    expect_chain_equals(&z.chain(), &original);

    let [published] = &publisher.results()[..] else {
        panic!("one publish");
    };
    assert_eq!(published.as_ref().unwrap().hash, sent.hash);
    expect_pending(&z, &[&pending[1], &pending[3], &pending[4], &sent]);
    let of_user3 = z
        .chain()
        .get_uncommitted_account_blocks_by_address(g::USER3.address);
    assert_eq!(of_user3[1].hash, pending[4].hash);
    z.stop_panic();
}

/// The side chain that wins puts dynamic plasma in force. Sends its stricter rules forbid are not
/// left over from before, and a publish that waited is checked under those rules.
#[test]
fn test_insert_chain_side_chain_that_activates_dynamic_plasma_applies_its_send_rules() {
    const FORK_POINT: u64 = 12;
    let create_both = |z: &MockZenonImpl| {
        let ids = ["bridge", "dynamic-plasma"].map(|name| create_spork(z, name));
        z.insert_new_momentum();
        ids
    };
    let (bridge_id, dynamic_plasma_id) = {
        let probe = new_mock_zenon();
        let [bridge, dynamic_plasma] = create_both(&probe);
        probe.stop_panic();
        (bridge, dynamic_plasma)
    };
    let params = ProtocolParams::alphanet()
        .with_spork_override(SporkKind::BridgeAndLiquidity, bridge_id)
        .with_spork_override(SporkKind::DynamicPlasma, dynamic_plasma_id);
    let dynamic_plasma = params.spork_ids.dynamic_plasma;
    let [z, other] = [(); 2].map(|()| {
        let z = new_mock_zenon_with_params(params.clone());
        assert_eq!(create_both(&z), [bridge_id, dynamic_plasma_id]);
        activate_spork(&z, bridge_id);
        z.insert_momentums_to(FORK_POINT);
        z
    });
    let fork_point = frontier_momentum(&z).identifier();
    assert_eq!(frontier_momentum(&other).identifier(), fork_point);
    activate_spork(&other, dynamic_plasma_id);
    other.insert_momentums_to(FORK_POINT + 10);
    let fork = prefetch_above(&other, FORK_POINT, FORK_POINT + 10);
    other.stop_panic();
    z.insert_momentums_to(FORK_POINT + 2);

    let to_bridge = |from: &KeyPair, method, args: &[AbiValue]| AccountBlock {
        block_type: BLOCK_TYPE_USER_SEND,
        address: from.address,
        to_address: BRIDGE_CONTRACT,
        data: ABI_BRIDGE.pack_method(method, args).unwrap(),
        ..AccountBlock::default()
    };
    let remove_zero_token = |from: &KeyPair| {
        let token_address = "0x1111111111111111111111111111111111111111";
        let args = [
            1u32.into(),
            1u32.into(),
            ZERO_TOKEN_STANDARD.into(),
            token_address.into(),
        ];
        to_bridge(from, REMOVE_TOKEN_PAIR_METHOD_NAME, &args)
    };
    // 65 zero bytes in base64, and line feeds that decoding skips.
    let long_signature = format!("{}={}", "A".repeat(87), "\n".repeat(8));
    let oversized_signature = |from: &KeyPair| {
        let args = [Hash::new(b"request").into(), long_signature.as_str().into()];
        to_bridge(from, UPDATE_WRAP_REQUEST_METHOD_NAME, &args)
    };

    // All of them are fine so far, whichever momentum they acknowledge.
    for acknowledged in [fork_point, frontier_momentum(&z).identifier()] {
        for (from, send) in [
            (&*g::USER1, remove_zero_token(&g::USER1)),
            (&*g::USER3, oversized_signature(&g::USER3)),
        ] {
            let send = AccountBlock {
                momentum_acknowledged: acknowledged,
                ..send
            };
            let transaction = generate(&z, from, send).unwrap();
            insert_pending(&z, transaction).unwrap();
        }
    }
    assert_eq!(z.chain().get_all_uncommitted_account_blocks().len(), 4);
    let signed_before = |momentum_acknowledged| {
        let send = AccountBlock {
            momentum_acknowledged,
            ..transfer(&g::USER4)
        };
        let block = generate(&z, &g::USER4, send).unwrap().block;
        publish(&z, move |z| z.supervisor().apply_block(&mut block.clone()))
    };
    let new_send = |from: &'static KeyPair, send: AccountBlock| {
        generate(&z, from, send.clone()).expect("allowed so far");
        publish(&z, move |z| generate(z, from, send.clone()))
    };
    let publishes = vec![
        new_send(&g::USER4, remove_zero_token(&g::USER4)),
        new_send(&g::USER4, oversized_signature(&g::USER4)),
        signed_before(fork_point),
        signed_before(frontier_momentum(&z).identifier()),
        new_send(&g::USER5, transfer(&g::USER5)),
    ];

    let (counting, _, bridge) = new_side_chain_bridge(&z);
    let publisher = PublishDuringReorg::attach(&z, publishes);
    let (_, err) = bridge.insert_chain(&fork);
    assert!(err.is_none(), "{err:?}");
    assert_eq!(counting.rollbacks(), 1);
    expect_frontier_at(&z.chain(), &fork.last().unwrap().momentum);
    let store = z.chain().get_frontier_momentum_store().unwrap();
    assert!(store.is_spork_active(&dynamic_plasma).unwrap());

    let [zero_token, signature, stale, replaced, allowed] = &publisher.results()[..] else {
        panic!("five publishes");
    };
    let refusal = |res: &PublishResult| res.as_ref().unwrap_err().to_string();
    assert_eq!(refusal(zero_token), VmError::ForbiddenParam.to_string());
    assert_eq!(
        refusal(signature),
        VmError::InvalidEcdsaSignature.to_string()
    );
    let verdict = |res: &PublishResult| match res {
        Err(VmExecError::Verifier(verdict)) => verdict.clone(),
        res => panic!("got {res:?}"),
    };
    assert!(matches!(verdict(stale), VerifierError::AbMaStale));
    assert_eq!(verdict(replaced), VerifierError::AbMaMissing);
    expect_pending(&z, &[allowed.as_ref().unwrap()]);
    z.stop_panic();
}

/// Below the rule height a contract receive may carry plasma, and is stored as it was served, if
/// the momentum was made with it (go-zenon-v1 `ApplyBlock`). The copy in the pool has none.
#[test]
fn test_insert_chain_contract_receive_with_plasma_of_which_the_pool_holds_the_real_one() {
    let mut params = ProtocolParams::alphanet();
    params.contract_receive_rules_enforcement_height = 1 << 40;
    let z = new_mock_zenon_with_params(params);
    let fuse = AccountBlock {
        address: g::USER1.address,
        to_address: PLASMA_CONTRACT,
        data: ABI_PLASMA
            .pack_method(FUSE_METHOD_NAME, &[AbiValue::Address(g::USER1.address)])
            .unwrap(),
        token_standard: QSR_TOKEN_STANDARD,
        amount: WireInt::from(100 * g::ZEXP),
        ..AccountBlock::default()
    };
    z.insert_send_block(fuse, None, SKIP_VM_CHANGES);
    z.insert_new_momentum();
    z.insert_receives();
    let pending = z.chain().get_all_uncommitted_account_blocks();
    let [receive] = &pending[..] else {
        panic!("the receive is pending, got {pending:?}");
    };
    assert_eq!(receive.address, PLASMA_CONTRACT);
    let changes = z.chain().get_patch(receive.address, receive.identifier());
    let real = AccountBlockTransaction::new(receive.clone(), changes.unwrap());
    let mut with_plasma = real.clone();
    with_plasma.block.base_plasma = 1;
    with_plasma.block.total_plasma = 1;
    let with_plasma = with_plasma;

    let honest = build_signed_extension_momentum(&z, vec![real.clone()]);
    let forged_on_the_way = clone_detailed_with(&honest, |d| {
        d.account_blocks = vec![with_plasma.block.clone()];
    });
    let made_with_plasma = build_signed_extension_momentum(&z, vec![with_plasma.clone()]);
    assert_ne!(honest.momentum.hash, made_with_plasma.momentum.hash);
    expect_pending(&z, &[receive]);
    let before = snapshot_chain(&z.chain());
    let height = honest.momentum.height;

    let below_rule = bridge_with_rule_height(&z, height + 1);
    let at_rule = bridge_with_rule_height(&z, height);
    let must_be_zero = VerifierError::AbPlasmaMustBeZero;
    for (bridge, served, refusal) in [
        (
            &below_rule,
            &forged_on_the_way,
            VerifierError::MChangesHashInvalid,
        ),
        (&at_rule, &forged_on_the_way, must_be_zero.clone()),
        (&at_rule, &made_with_plasma, must_be_zero),
    ] {
        // Never remembered, so the reason stays the same.
        for _ in 0..2 {
            let (_, err) = bridge.insert_chain(std::slice::from_ref(served));
            let err = err.expect("plasma on a contract receive");
            assert!(uncommitted_body(&err).is_some(), "got {err}");
            assert!(err.to_string().contains(&refusal.to_string()), "got {err}");
            expect_chain_equals(&z.chain(), &before);
            expect_pending(&z, &[receive]);
        }
    }

    for (bridge, served, stored) in [
        (&below_rule, &made_with_plasma, &with_plasma.block),
        (&below_rule, &honest, receive),
        (&at_rule, &honest, receive),
    ] {
        let (_, err) = bridge.insert_chain(std::slice::from_ref(served));
        assert!(err.is_none(), "{err:?}");
        expect_frontier_at(&z.chain(), &served.momentum);
        assert!(confirmed(&z, stored).equal_bytes(stored));
        roll_back_to(&z, served.momentum.previous());
        insert_pending(&z, real.clone()).unwrap();
        expect_chain_equals(&z.chain(), &before);
    }
    z.stop_panic();
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum PlasmaReceive {
    /// Its momentum is refused by a node that has the real receive in its pool.
    RefusedWithOwnCopy,
    /// Its momentum is refused by a node without the receive.
    Refused,
    /// Its momentum is accepted, and replaced by a longer branch.
    Replaced,
}

/// Below the rule height a momentum may bring a contract receive with plasma. A node that puts one
/// into a momentum of its own above that height makes a momentum that others refuse.
#[test]
fn test_no_own_momentum_has_a_contract_receive_that_came_with_plasma() {
    for case in [
        PlasmaReceive::RefusedWithOwnCopy,
        PlasmaReceive::Refused,
        PlasmaReceive::Replaced,
    ] {
        let mut params = ProtocolParams::alphanet();
        params.contract_receive_rules_enforcement_height = 4;
        let [maker, other, observer] = [(); 3].map(|()| new_mock_zenon_with_params(params.clone()));
        let fuse = AccountBlock {
            address: g::USER1.address,
            to_address: PLASMA_CONTRACT,
            data: ABI_PLASMA
                .pack_method(FUSE_METHOD_NAME, &[AbiValue::Address(g::USER1.address)])
                .unwrap(),
            token_standard: QSR_TOKEN_STANDARD,
            amount: WireInt::from(100 * g::ZEXP),
            ..AccountBlock::default()
        };
        maker.insert_send_block(fuse, None, SKIP_VM_CHANGES);
        let found = (0..5).find_map(|_| {
            maker.insert_new_momentum();
            maker.insert_receives();
            let pending = maker.chain().get_all_uncommitted_account_blocks();
            pending.into_iter().find_map(|block| {
                let changes = maker.chain().get_patch(block.address, block.identifier());
                (block.address == PLASMA_CONTRACT).then_some((block, changes))
            })
        });
        let (receive, changes) = found.expect("a pending receive within five momentums");
        let shared = frontier_momentum(&maker).height;
        assert_eq!(shared, 2, "the next momentum is the last below the rule");
        assert!(bridge_on(&other)
            .1
            .insert_chain(&prefetch_above(&maker, 1, shared))
            .1
            .is_none());

        let mut with_plasma = AccountBlockTransaction::new(receive.clone(), changes.unwrap());
        with_plasma.block.base_plasma = 1;
        with_plasma.block.total_plasma = 1;
        let made = build_signed_extension_momentum(&maker, vec![with_plasma]);
        let node = match case {
            PlasmaReceive::RefusedWithOwnCopy => &maker,
            PlasmaReceive::Refused | PlasmaReceive::Replaced => &other,
        };
        let (counting, _, bridge) = new_side_chain_bridge(node);
        if case == PlasmaReceive::Replaced {
            assert!(bridge.insert_chain(&[made]).1.is_none());
            let maker_bridge = bridge_on(&maker).1;
            for _ in 0..2 {
                let empty = build_signed_extension_momentum(&maker, vec![]);
                assert!(maker_bridge.insert_chain(&[empty]).1.is_none());
            }
            let branch = prefetch_above(&maker, shared, shared + 2);
            let (_, err) = bridge.insert_chain(&branch);
            assert!(err.is_none(), "{err:?}");
            assert_eq!(counting.rollbacks(), 1);
            expect_frontier_at(&node.chain(), &branch[1].momentum);
        } else {
            let refused = clone_detailed_with(&made, |d| {
                d.momentum.changes_hash = Hash::new(b"another state");
                let producer = elected_key(&maker, d.momentum.timestamp_time());
                d.momentum = signed_by(d.momentum.clone(), &producer);
            });
            assert!(bridge.insert_chain(&[refused]).1.is_some());
            let empty = build_signed_extension_momentum(&maker, vec![]);
            assert!(bridge.insert_chain(&[empty]).1.is_none());
        }
        assert_eq!(
            counting.force_added().len(),
            1,
            "{case:?}: it was in the pool"
        );

        let (_, observing) = bridge_on(&observer);
        for _ in 0..4 {
            node.insert_new_momentum();
        }
        let top = frontier_momentum(node).height;
        let (_, err) = observing.insert_chain(&prefetch_above(node, 1, top));
        assert!(err.is_none(), "{case:?}: {err:?}");
        let stored = confirmed(node, &receive);
        assert_eq!((stored.base_plasma, stored.total_plasma), (0, 0));
        for z in [maker, other, observer] {
            z.stop_panic();
        }
    }
}

/// go-zenon-v1 `MomentumVM.ApplyMomentum` executes every block of a momentum, whatever the own pool
/// has: a pending block may have become invalid. So a node with the block in its pool refuses the
/// momentum like one without it.
#[test]
fn test_insert_chain_checks_a_block_that_is_in_the_pool_again() {
    let mut params = ProtocolParams::alphanet();
    params.receiver_mismatch_enforcement_height = 4;
    let mut mainnet = g::EMBEDDED_GENESIS.clone();
    mainnet.chain_identifier = MAINNET_CHAIN_IDENTIFIER;
    let [with_it, without_it] =
        [(); 2].map(|()| new_mock_zenon_with_genesis(&mainnet, params.clone()));
    let send = AccountBlock {
        address: g::USER1.address,
        to_address: g::USER2.address,
        token_standard: ZNN_TOKEN_STANDARD,
        amount: WireInt::from(1_i64),
        ..AccountBlock::default()
    };
    let send = with_it.insert_send_block(send, None, SKIP_VM_CHANGES);
    with_it.insert_momentums_to(3);
    let by_another = AccountBlock {
        address: g::USER3.address,
        ..AccountBlock::default()
    };
    let receive = with_it
        .insert_receive_block(
            send.unwrap().header(),
            Some(by_another),
            None,
            SKIP_VM_CHANGES,
        )
        .unwrap();
    let [(_, importing), (_, observing)] = [&with_it, &without_it].map(bridge_on);
    assert!(observing
        .insert_chain(&prefetch_above(&with_it, 1, 3))
        .1
        .is_none());
    let next = build_signed_extension_momentum(&without_it, vec![]);
    for bridge in [&importing, &observing] {
        assert!(bridge.insert_chain(&[Arc::clone(&next)]).1.is_none());
    }

    let changes = with_it
        .chain()
        .get_patch(receive.address, receive.identifier());
    let changes = changes.expect("the receive is still pending");
    let transaction = AccountBlockTransaction::new(receive.clone(), changes);
    let made = build_signed_extension_momentum(&with_it, vec![transaction]);
    for (z, bridge) in [(&without_it, &observing), (&with_it, &importing)] {
        let before = snapshot_chain(&z.chain());
        let (_, err) = bridge.insert_chain(&[Arc::clone(&made)]);
        let err = err.expect("the momentum is invalid");
        let refused = uncommitted_body(&err).unwrap_or_else(|| panic!("{err:?}"));
        let cause = refused.cause.to_string();
        assert!(
            cause.contains(&VerifierError::AbFromBlockReceiverMismatch.to_string()),
            "{cause}"
        );
        expect_chain_equals(&z.chain(), &before);
    }
    for z in [with_it, without_it] {
        z.stop_panic();
    }
}

// =============================================================================
// Serving the mainnet genesis
// =============================================================================

/// Counts the reads that reach an in-memory store.
struct CountedKv {
    inner: MemKv,
    account_reads: Cell<usize>,
}

impl KvRead for CountedKv {
    fn get(&self, key: &[u8]) -> Result<Option<Vec<u8>>, KvError> {
        if key.starts_with(ACCOUNT_STORE_PREFIX) {
            self.account_reads.set(self.account_reads.get() + 1);
        }
        self.inner.get(key)
    }

    fn iter_prefix<'a>(&'a self, _prefix: &[u8]) -> Result<KvIter<'a>, KvError> {
        panic!("serving genesis needs no iterator")
    }
}

/// Port of go-zenon-v1 `test/protocolgenesis` `TestBuildBlocksResponseMainnetGenesis`, which has
/// the length and SHA-256 of the reply: none of the 14,094 genesis account-blocks is read for it.
#[test]
fn test_mainnet_genesis_is_served_without_its_blocks() {
    let genesis = make_embedded_genesis_config();
    let transaction = genesis.get_genesis_transaction();
    let momentum = &transaction.momentum;
    assert_eq!(momentum.content.len(), 14_094);
    let mut inner = MemKv::new();
    apply_patch(&mut inner, transaction.changes.as_ref().expect("changes")).unwrap();
    let entry = momentum.serialize().unwrap();
    write_frontier_entry(&mut inner, momentum.identifier(), &entry).unwrap();
    let store = MomentumStore::new(
        None,
        CountedKv {
            inner,
            account_reads: Cell::new(0),
        },
    );
    let account_reads = || store.kv().account_reads.replace(0);

    store
        .prefetch_momentum(momentum)
        .expect("every block is there");
    assert_eq!(account_reads(), 14_094, "the counter sees account-blocks");

    let get_block = |hash| Ok(read_served_momentum(&store, hash)?.map(Arc::new));
    let reply = build_blocks_reply(&[momentum.hash], get_block).expect("genesis reply");
    assert_eq!((reply.momentums, reply.lookups, reply.misses), (1, 1, 0));
    assert_eq!(account_reads(), 0);
    assert_eq!(reply.payload.len(), 222);
    let sha256: String = Sha256::digest(&reply.payload)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    assert_eq!(
        sha256,
        "2d3914ee317094e6b594ee2435629eb76b94298b86861e55cf50cd7f79c081c3"
    );
}
