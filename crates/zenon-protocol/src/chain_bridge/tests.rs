use std::collections::HashMap;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{mpsc, Arc, Barrier, Weak};
use std::thread;
use std::time::{Duration as StdDuration, Instant, SystemTime};

use zenon_abi::definition::Spork;
use zenon_chain::{AdmissionWaitPolicy, Chain, ChainError, Genesis, MomentumEventListener};
use zenon_common::cancel::CancellationToken;
use zenon_common::go_fmt::go_quote;
use zenon_common::logs::SaveLogs;
use zenon_common::math::{WireInt, I512};
use zenon_common::params::ProtocolParams;
use zenon_common::sync::{lock_rank, Mutex};
use zenon_common::ticker::{FixedTicker, Ticker};
use zenon_common::time::{Clock, MockClock};
use zenon_common::types::{
    Address, Hash, HashHeight, PillarDelegationDetail, PLASMA_CONTRACT, SPORK_CONTRACT,
    TOKEN_CONTRACT, ZNN_TOKEN_STANDARD,
};
use zenon_consensus::chain_ticker::ConsensusMomentumStore;
use zenon_consensus::{
    Consensus, ConsensusError, ConsensusImpl, ConsensusVerifier, EpochStats, PillarReader,
    ProducerEvent,
};
use zenon_genesis::mock::{
    embedded_genesis, MockKeyPair, PILLAR1, PILLAR2, PILLAR3, USER1, USER2, USER3,
};
use zenon_genesis::{new_genesis_with_params, GenesisConfig};
use zenon_nom::{
    AccountBlock, DetailedMomentum, Momentum, MomentumContent, MomentumTransaction,
    BLOCK_TYPE_CONTRACT_RECEIVE, BLOCK_TYPE_CONTRACT_SEND, BLOCK_TYPE_USER_SEND,
};
use zenon_p2p::{msg_pipe, send_raw, DiscReason, Msg, MsgReader, MsgWriter};
use zenon_store::{
    FlushPolicy, HeightLog, HeightLogConfig, MemEngine, Patch, StateBackend, StateSnapshot,
    StoreConfig, StoreError, VersionedStore, WriteBatch,
};
use zenon_vm::verifier::{
    new_verifier_with_params, CanonicalBasePlasmaFunc, Verifier, VerifierError,
};
use zenon_vm::{
    canonical_base_plasma_with_params, new_supervisor_with_params, SignFunc, VmExecError,
};

use super::*;
use crate::attribution::BatchAttribution;
use crate::broadcaster::{new_broadcaster_with_fatal, BroadcasterImpl};
use crate::clock::SteppedClock;
use crate::error::ProtocolError;
use crate::handler::ProtocolManager;
use crate::interfaces::Broadcaster;
use crate::peer::Peer;
use crate::protocol::{
    decode_hash_list, GetBlockHashesData, GetBlockHashesFromNumberData, BLOCK_HASHES_MSG,
    GET_BLOCK_HASHES_FROM_NUMBER_MSG, GET_BLOCK_HASHES_MSG, TX_MSG,
};
use crate::tests::{new_stub_peer, StubP2pPeer};

mod relay_network;
mod relayed_momentum;

// ---------------------------------------------------------------------------
// Test doubles: StubConsensus, RecordingFatalHandler
// ---------------------------------------------------------------------------

struct NoopPillarReader;

impl PillarReader for NoopPillarReader {
    fn get_pillar_weights(&self) -> Result<HashMap<String, I512>, ConsensusError> {
        Ok(HashMap::new())
    }

    fn epoch_ticker(&self) -> Arc<dyn Ticker> {
        Arc::new(FixedTicker::new(
            SystemTime::UNIX_EPOCH,
            StdDuration::from_secs(86_400),
        ))
    }

    fn epoch_stats(&self, _epoch: u64) -> Result<Option<EpochStats>, ConsensusError> {
        Ok(None)
    }

    fn get_pillar_delegations_by_epoch(
        &self,
        _epoch: u64,
    ) -> Result<HashMap<String, PillarDelegationDetail>, ConsensusError> {
        Ok(HashMap::new())
    }
}

/// Accepts every producer unless it is told otherwise, and panics instead when it is asked for the
/// `panics_at`-th time.
#[derive(Default)]
struct StubConsensus {
    asked: AtomicUsize,
    panics_at: AtomicUsize,
    /// Only [`USER1`] is elected.
    elects_user1: AtomicBool,
    /// It can't tell who is elected.
    down: AtomicBool,
    /// Gives the next answer, whoever that is about.
    next_answer: std::sync::Mutex<Option<NextAnswer>>,
    /// Holds up the next answer about somebody who is not elected.
    gate: std::sync::Mutex<Option<Gate>>,
}

type NextAnswer = Box<dyn FnOnce() -> Result<bool, ConsensusError> + Send>;

/// Tells that the answer is held up, and waits until the other end is used or gone.
struct Gate {
    reached: mpsc::Sender<()>,
    open: mpsc::Receiver<()>,
}

impl StubConsensus {
    fn answer(&self, momentum: &Momentum) -> Result<bool, ConsensusError> {
        let asked = self.asked.fetch_add(1, Ordering::SeqCst) + 1;
        if asked == self.panics_at.load(Ordering::SeqCst) {
            panic!("asked {asked} times");
        }
        let next = self.next_answer.lock().unwrap().take();
        if let Some(next) = next {
            return next();
        }
        if self.down.load(Ordering::SeqCst) {
            return Err(ConsensusError::NoMomentumStore);
        }
        if !self.elects_user1.load(Ordering::SeqCst) || momentum.public_key == USER1.public {
            return Ok(true);
        }
        let gate = self.gate.lock().unwrap().take();
        if let Some(gate) = gate {
            gate.reached.send(()).unwrap();
            let _ = gate.open.recv();
        }
        Ok(false)
    }

    fn panic_at(&self, question: usize) {
        self.asked.store(0, Ordering::SeqCst);
        self.panics_at.store(question, Ordering::SeqCst);
    }
}

impl ConsensusVerifier for StubConsensus {
    fn verify_momentum_producer(&self, momentum: &Momentum) -> Result<bool, ConsensusError> {
        self.answer(momentum)
    }

    fn verify_momentum_producer_at(
        &self,
        _frontier: HashHeight,
        momentum: &Momentum,
    ) -> Result<bool, ConsensusError> {
        self.answer(momentum)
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
        Ok(USER1.address)
    }

    fn slot_at(&self, _time: SystemTime) -> Result<Option<ProducerEvent>, ConsensusError> {
        Ok(None)
    }

    fn frontier_pillar_reader(&self) -> Arc<dyn PillarReader> {
        Arc::new(NoopPillarReader)
    }

    fn fixed_pillar_reader(&self, _identifier: HashHeight) -> Arc<dyn PillarReader> {
        Arc::new(NoopPillarReader)
    }

    fn fixed_pillar_reader_for_store(
        &self,
        _momentum_store: Option<Arc<dyn ConsensusMomentumStore>>,
    ) -> Arc<dyn PillarReader> {
        Arc::new(NoopPillarReader)
    }
}

/// What the node was told, each time with why `chain` took no more blocks by then.
type FatalLog = Arc<Mutex<Vec<(String, String, Option<String>)>>>;

/// Who tells the node about a failure for good, as `ZenonImpl` puts them together: the chain when it
/// is halted, and the bridge. Neither may hold a lock of the pool or of what is below it then.
fn recording_fatal(chain: &Arc<Chain>) -> (FatalLog, FatalHandler) {
    let calls: FatalLog = Arc::new(Mutex::with_rank(Vec::new(), lock_rank::L6));
    let (c, halted) = (Arc::clone(&calls), Arc::downgrade(chain));
    let handler: FatalHandler = Arc::new(move |msg: &str, err: &ProtocolError| {
        let pool = halted.upgrade().expect("chain").account_pool();
        // Takes the lock of the pool, which fails under any of those.
        pool.pooled_address_count();
        let halted = pool.admission_halted_error().map(|err| err.to_string());
        c.lock().push((msg.to_string(), err.to_string(), halted));
    });
    let told = Arc::clone(&handler);
    chain.on_halt(move |msg, err| told(msg, &ProtocolError::from(err)));
    (calls, handler)
}

/// What the chain says when it is halted: because of the store, and because of anything else.
const NOT_STORED: &str = "the chain could not be stored, can't continue";
const UNKNOWN_STATE: &str = "the chain is in an unknown state, can't continue";

/// The call that tells the node of `err` with `msg`, on a chain that `err` has halted.
fn told(msg: &str, err: &impl std::fmt::Display) -> (String, String, Option<String>) {
    let halted = ChainError::AdmissionHalted(err.to_string());
    (msg.into(), err.to_string(), Some(halted.to_string()))
}

struct TestDir(PathBuf);

impl TestDir {
    fn new(tag: &str) -> Self {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let id = SEQ.fetch_add(1, Ordering::Relaxed);
        let dir =
            std::env::temp_dir().join(format!("zenon-proto-{tag}-{}-{id}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create test temp dir");
        Self(dir)
    }
}

impl Drop for TestDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

struct RecordingChainListener {
    insert_calls: AtomicUsize,
    delete_calls: AtomicUsize,
}

impl RecordingChainListener {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            insert_calls: AtomicUsize::new(0),
            delete_calls: AtomicUsize::new(0),
        })
    }

    fn delete_calls(&self) -> usize {
        self.delete_calls.load(Ordering::SeqCst)
    }

    fn reset(&self) {
        self.insert_calls.store(0, Ordering::SeqCst);
        self.delete_calls.store(0, Ordering::SeqCst);
    }
}

impl MomentumEventListener for RecordingChainListener {
    fn insert_momentum(&self, _detailed: &DetailedMomentum) {
        self.insert_calls.fetch_add(1, Ordering::SeqCst);
    }

    fn delete_momentum(&self, _detailed: &DetailedMomentum) {
        self.delete_calls.fetch_add(1, Ordering::SeqCst);
    }
}

struct FaultBackend {
    inner: MemEngine,
    commit_calls: AtomicUsize,
    fail_on_call: AtomicUsize,
    err_msg: Mutex<String>,
}

impl FaultBackend {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            inner: MemEngine::new(),
            commit_calls: AtomicUsize::new(0),
            fail_on_call: AtomicUsize::new(0),
            err_msg: Mutex::with_rank("injected backend failure".into(), lock_rank::L6),
        })
    }

    fn arm_fail_after(&self, ok_commits: usize, msg: &str) {
        let cur = self.commit_calls.load(Ordering::SeqCst);
        *self.err_msg.lock() = msg.to_string();
        self.fail_on_call
            .store(cur + ok_commits + 1, Ordering::SeqCst);
    }
}

impl StateBackend for FaultBackend {
    fn snapshot(&self) -> Result<Arc<dyn StateSnapshot>, StoreError> {
        self.inner.snapshot()
    }

    fn commit_batch(&self, batch: WriteBatch) -> Result<u64, StoreError> {
        let call = self.commit_calls.fetch_add(1, Ordering::SeqCst) + 1;
        let fail_at = self.fail_on_call.load(Ordering::SeqCst);
        if fail_at != 0 && call == fail_at {
            return Err(StoreError::Io(std::io::Error::other(
                self.err_msg.lock().clone(),
            )));
        }
        self.inner.commit_batch(batch)
    }
}

/// Real in-memory v2 `Chain` + `VersionedStore::open_mem` + verifier + supervisor fixture
/// for chain-bridge tests (no `zenon/mock` dependency).
pub(crate) struct BridgeFixture {
    _dir: TestDir,
    pub(crate) clock: Arc<MockClock>,
    pub(crate) chain: Arc<Chain>,
    pub(crate) supervisor: Arc<Supervisor>,
    consensus: Arc<StubConsensus>,
    pub(crate) bridge: ChainBridgeImpl,
    /// What the memories of the bridge go by.
    stepped: Arc<SteppedClock>,
    fatal_calls: FatalLog,
    listener: Arc<RecordingChainListener>,
}

impl BridgeFixture {
    fn new() -> Self {
        Self::with_genesis(embedded_genesis())
    }

    pub(crate) fn with_genesis(genesis: &GenesisConfig) -> Self {
        let dir = TestDir::new("bridge");
        let store = VersionedStore::open_mem(&dir.0, StoreConfig::default()).expect("open_mem");
        Self::with_store(dir, store, genesis)
    }

    fn with_fault_store() -> (Self, Arc<FaultBackend>) {
        let dir = TestDir::new("bridge_fault");
        let backend = FaultBackend::new();
        let hlog = Arc::new(HeightLog::open_with(&dir.0, HeightLogConfig::default()).unwrap());
        let cfg = StoreConfig {
            hot_cache_bytes: 64 * 1024,
            flush_policy: FlushPolicy {
                max_count: 1,
                ..FlushPolicy::default()
            },
            ..StoreConfig::default()
        };
        let store = VersionedStore::from_parts_in_dir(
            Arc::clone(&backend) as Arc<dyn StateBackend>,
            hlog,
            None,
            cfg,
        )
        .expect("fault store");
        (Self::with_store(dir, store, embedded_genesis()), backend)
    }

    fn with_store(dir: TestDir, store: VersionedStore, genesis_cfg: &GenesisConfig) -> Self {
        // Start mock wall-clock well after genesis timestamp so generated momentums
        // are always <= wall clock + 10s.
        let base_unix = genesis_cfg.genesis_timestamp_sec + 10_000;
        let clock = Arc::new(MockClock::from_unix(base_unix));
        let params = Arc::new(
            ProtocolParams::default()
                .with_clock(Arc::clone(&clock) as _)
                .with_spork_address(genesis_cfg.spork_address),
        );

        let genesis = new_genesis_with_params(genesis_cfg, Arc::clone(&params));
        let chain = Chain::with_params(store, "mem", false, Some(genesis), Arc::clone(&params));
        chain.init().expect("chain init");
        chain.start().expect("chain start");
        let listener = RecordingChainListener::new();
        chain.register(Arc::clone(&listener) as Arc<dyn MomentumEventListener>);

        let stub_consensus = Arc::new(StubConsensus::default());
        let consensus: Arc<dyn Consensus> = stub_consensus.clone();

        let params_for_plasma = Arc::clone(&params);
        let canonical_fn: CanonicalBasePlasmaFunc = Arc::new(move |chain_opt, block| {
            let Some(ch) = chain_opt else {
                return Err(VerifierError::Other("chain missing".into()));
            };
            canonical_base_plasma_with_params(ch, block, Arc::clone(&params_for_plasma))
                .map_err(VmExecError::into_verifier_error)
        });
        let verifier_impl: Arc<dyn Verifier> = Arc::new(new_verifier_with_params(
            Arc::clone(&chain),
            Some(Arc::clone(&consensus)),
            canonical_fn,
            Arc::clone(&params),
        ));
        let supervisor = Arc::new(new_supervisor_with_params(
            Some(Arc::clone(&chain)),
            Some(Arc::clone(&consensus)),
            Arc::clone(&params),
        ));
        let (fatal_calls, fatal) = recording_fatal(&chain);
        let stepped = SteppedClock::new();
        let bridge = new_chain_bridge_with_clock(
            Arc::clone(&chain),
            consensus as Arc<dyn ConsensusVerifier>,
            verifier_impl,
            Arc::clone(&supervisor),
            fatal,
            stepped.now_fn(),
        );

        Self {
            _dir: dir,
            clock,
            chain,
            supervisor,
            consensus: stub_consensus,
            bridge,
            stepped,
            fatal_calls,
            listener,
        }
    }

    fn delete_calls(&self) -> usize {
        self.listener.delete_calls()
    }

    fn reset_listener_counts(&self) {
        self.listener.reset();
    }

    /// Generates and commits empty momentums on `chain` until frontier
    /// height reaches `target_height`, advancing the timestamp by `step_secs`
    /// per momentum.
    fn insert_momentums_to(&self, target_height: u64, step_secs: u64) {
        let store = || self.chain.get_frontier_momentum_store().unwrap();
        while store().identifier().unwrap().height < target_height {
            self.insert_momentum(step_secs, Vec::new());
        }
    }

    /// Generates and commits the next momentum, `step_secs` after the frontier, with `blocks`, which
    /// go through the pool.
    fn insert_momentum(&self, step_secs: u64, blocks: Vec<AccountBlock>) -> DetailedMomentum {
        let sign_fn: Box<SignFunc> = Box::new(|msg: &[u8]| {
            let sig = USER1.sign(msg);
            Ok((sig.to_vec(), USER1.address, USER1.public.to_vec()))
        });
        let frontier = self
            .chain
            .get_frontier_momentum_store()
            .unwrap()
            .get_frontier_momentum()
            .unwrap()
            .unwrap();
        let next_ts = frontier.timestamp_unix + step_secs;
        let now_unix = self.clock.now_unix() as u64;
        if next_ts > now_unix {
            self.clock.set_unix(next_ts as i64);
        }
        let pooled = self
            .bridge
            .add_account_blocks(&blocks, &CancellationToken::new());
        assert_eq!(pooled.admitted.len(), blocks.len());
        let mut m = Momentum {
            version: 1,
            chain_identifier: self.chain.chain_identifier(),
            previous_hash: frontier.hash,
            height: frontier.height + 1,
            timestamp_unix: next_ts,
            content: MomentumContent::new(&blocks),
            ..Momentum::default()
        };
        m.ensure_cache();
        let mut detailed = DetailedMomentum::new(m, blocks);
        let insert = self.chain.acquire_insert("test generate momentum");
        let tx = self
            .supervisor
            .generate_momentum(&mut detailed, Some(sign_fn.as_ref()))
            .expect("generate_momentum");
        let changes_for_cache = tx.changes.clone();
        self.chain
            .add_momentum_transaction(&insert, tx)
            .expect("add_momentum_transaction");
        self.chain
            .update_cache(&insert, &detailed, changes_for_cache.as_ref())
            .expect("update_cache");
        drop(insert);
        detailed
    }

    /// A signed, plasma-paid ZNN send of `amount` from `from`, generated on the
    /// frontier and not inserted anywhere.
    fn user_send(&self, from: &'static MockKeyPair, amount: u64) -> AccountBlock {
        let sign = |msg: &[u8]| Ok((from.sign(msg).to_vec(), from.address, from.public.to_vec()));
        let mut template = AccountBlock {
            block_type: BLOCK_TYPE_USER_SEND,
            address: from.address,
            to_address: USER2.address,
            token_standard: ZNN_TOKEN_STANDARD,
            amount: WireInt::from_u64(amount),
            ..AccountBlock::default()
        };
        self.supervisor
            .generate_from_template(&mut template, Some(&sign))
            .expect("generate user send")
            .block
            .clone()
    }

    fn in_pool(&self, block: &AccountBlock) -> bool {
        self.chain
            .get_patch(block.address, block.identifier())
            .is_some()
    }

    pub(crate) fn momentum_at(&self, height: u64) -> Momentum {
        self.chain
            .get_frontier_momentum_store()
            .unwrap()
            .get_momentum_by_height(height)
            .unwrap()
            .expect("momentum must exist at height")
    }

    fn snapshot_hashes(&self) -> Vec<HashHeight> {
        let store = self.chain.get_frontier_momentum_store().unwrap();
        let top = store.identifier().unwrap().height;
        (1..=top)
            .map(|h| {
                store
                    .get_momentum_by_height(h)
                    .unwrap()
                    .unwrap()
                    .identifier()
            })
            .collect()
    }
}

/// Builds a separate fixture for the fork branch that diverges at `fork_base`
/// with different timestamps (`fork_step` vs `shared_step`), returning the fork
/// momentums strictly above `fork_base` up to `fork_top`.
fn build_fork_branch(
    fork_base: u64,
    fork_top: u64,
    shared_step: u64,
    fork_step: u64,
) -> Vec<Arc<DetailedMomentum>> {
    let f = BridgeFixture::new();
    f.insert_momentums_to(fork_base, shared_step);
    f.insert_momentums_to(fork_top, fork_step);
    let store = f.chain.get_frontier_momentum_store().unwrap();
    ((fork_base + 1)..=fork_top)
        .map(|h| {
            let m = store.get_momentum_by_height(h).unwrap().unwrap();
            Arc::new(DetailedMomentum::new(m, Vec::new()))
        })
        .collect()
}

fn expect_batch_verdict(
    err: Option<ProtocolError>,
    text: &str,
    is_kind: fn(&ProtocolError) -> bool,
) {
    let err = err.expect("expected an error");
    assert!(
        err.to_string().contains(text),
        "expected error containing {text:?}, got {err}"
    );
    assert!(
        !err.is_side_chain_rejected(),
        "batch refusal must not be SideChainRejected: {err}"
    );
    assert!(is_kind(&err), "unexpected batch verdict {err:?}");
}

// ---------------------------------------------------------------------------
// Port of `chain_bridge_test.go` (3 tests)
// ---------------------------------------------------------------------------

/// Port of Go `chain_bridge_test.go::TestRollbackSideChainCacheFailureIsUnrecoverable`.
#[test]
fn rollback_side_chain_cache_failure_is_unrecoverable() {
    let f = BridgeFixture::new();
    f.insert_momentums_to(2, 10);
    let target = f.momentum_at(1).identifier();
    // Stop the coalesced cache verifier so `rollback_to` succeeds while
    // `rollback_cache_to` returns an error -> CanonicalStateUncertain.
    f.chain.chain_cache().stop();

    let insert = f.chain.acquire_insert("test");
    let err = f
        .bridge
        .rollback_side_chain(&insert, target)
        .expect_err("expected CanonicalStateUncertain");
    drop(insert);

    assert!(
        err.is_canonical_state_uncertain(),
        "expected CanonicalStateUncertain, got {err}"
    );
}

/// Port of Go `chain_bridge_test.go::TestRollbackSideChainCanonicalFailureSkipsCache`.
#[test]
fn rollback_side_chain_canonical_failure_skips_cache() {
    let f = BridgeFixture::new();
    f.insert_momentums_to(2, 10);
    // Request rollback to a nonexistent future identifier so `rollback_to` fails
    // before `rollback_cache_to` runs -> non-uncertain error.
    let bad_target = HashHeight {
        hash: Hash::new(&[0xee]),
        height: 99,
    };

    let insert = f.chain.acquire_insert("test");
    let err = f
        .bridge
        .rollback_side_chain(&insert, bad_target)
        .expect_err("expected canonical rollback failure");
    drop(insert);

    assert!(
        !err.is_canonical_state_uncertain(),
        "canonical rollback error before cache step must not be CanonicalStateUncertain: {err}"
    );
    assert_eq!(
        f.delete_calls(),
        0,
        "failed rollback must delete 0 momentums"
    );
    // Canonical height remains untouched at 2.
    assert_eq!(f.bridge.current_block().unwrap().height, 2);
}

/// A chain that is closed already answers that the node is shutting down (`DiscQuitting`), to a
/// peer that connects as well.
#[tokio::test]
async fn closed_chain_is_shutting_down() {
    let f = BridgeFixture::new();
    let _ = f.chain.stop();
    let quits = |result: Result<(), ProtocolError>, what: &str| {
        let err = result.expect_err(what);
        assert_eq!(err.disc_reason(), DiscReason::QUITTING, "{what}: {err}");
    };
    quits(f.bridge.current_block().map(drop), "current_block");
    quits(f.bridge.status().map(drop), "status");

    let pm = ProtocolManager::new(1, 1, Arc::new(f.bridge.clone()));
    quits(pm.handle(new_stub_peer(1)).await, "handle");
    pm.stop().await;
}

/// Port of Go `chain_bridge_test.go::TestRollbackSideChainSuccess`.
#[test]
fn rollback_side_chain_success() {
    let f = BridgeFixture::new();
    f.insert_momentums_to(2, 10);
    let target = f.momentum_at(1).identifier();
    f.reset_listener_counts();

    let insert = f.chain.acquire_insert("test");
    f.bridge
        .rollback_side_chain(&insert, target)
        .expect("rollback_side_chain should succeed");
    drop(insert);

    assert_eq!(
        f.delete_calls(),
        1,
        "rollback 2 -> 1 must delete exactly 1 momentum"
    );
    assert_eq!(f.bridge.current_block().unwrap().identifier(), target);
}

/// Every verdict below was printed by go-zenon-v1's own
/// `verifyDetailedAccountBlockCommitments` for the same blocks; it covers the cases of its
/// `supervisor_test.go` and `phase4_phase5_regression_test.go`.
#[test]
fn account_block_commitments_match_go_zenon_v1() {
    let block = |block_type: u64, address: Address, height: u64, ds: Vec<AccountBlock>| {
        let mut b = AccountBlock {
            version: 1,
            chain_identifier: 1,
            block_type,
            address,
            height,
            token_standard: ZNN_TOKEN_STANDARD,
            amount: WireInt::from_u64(10),
            descendant_blocks: ds.into(),
            ..AccountBlock::default()
        };
        b.hash = b.compute_hash();
        b
    };
    let edit = |b: &AccountBlock, f: fn(&mut AccountBlock)| {
        let mut b = b.clone();
        f(&mut b);
        b
    };
    let tamper = |b: &AccountBlock| edit(b, |b| b.amount = WireInt::from_u64(11));
    let zero_hash = |b: &AccountBlock| edit(b, |b| b.hash = Hash::ZERO);

    let user = USER1.address;
    let send = block(BLOCK_TYPE_CONTRACT_SEND, TOKEN_CONTRACT, 1, vec![]);
    let parent = |address| block(BLOCK_TYPE_CONTRACT_RECEIVE, address, 2, vec![send.clone()]);
    let user_send = block(BLOCK_TYPE_USER_SEND, user, 1, vec![]);
    let stray = block(BLOCK_TYPE_CONTRACT_SEND, user, 1, vec![]);
    let stray_parent = block(BLOCK_TYPE_CONTRACT_RECEIVE, user, 2, vec![stray.clone()]);

    const MISSING: Result<(), VerifierError> = Err(VerifierError::AbHashMissing);
    const INVALID: Result<(), VerifierError> = Err(VerifierError::AbHashInvalid);
    const EXTERNAL: Result<(), VerifierError> = Err(VerifierError::AbTypeInvalidExternal);
    let in_token = parent(TOKEN_CONTRACT);
    // (name, blocks, verdict below the contract-receive rule height, verdict at it)
    let cases = [
        (
            "batched",
            vec![send.clone(), in_token.clone()],
            Ok(()),
            Ok(()),
        ),
        ("parent alone", vec![in_token.clone()], Ok(()), Ok(())),
        (
            "parent first",
            vec![in_token.clone(), send.clone()],
            Ok(()),
            Ok(()),
        ),
        (
            "duplicate",
            vec![send.clone(), send.clone(), in_token.clone()],
            EXTERNAL,
            EXTERNAL,
        ),
        ("orphan", vec![send.clone()], EXTERNAL, EXTERNAL),
        (
            "other height",
            vec![
                block(BLOCK_TYPE_CONTRACT_SEND, TOKEN_CONTRACT, 3, vec![]),
                in_token.clone(),
            ],
            EXTERNAL,
            EXTERNAL,
        ),
        (
            "tampered batched",
            vec![tamper(&send), in_token.clone()],
            Ok(()),
            INVALID,
        ),
        ("tampered orphan", vec![tamper(&send)], INVALID, INVALID),
        (
            "missing hash",
            vec![zero_hash(&send), in_token.clone()],
            MISSING,
            MISSING,
        ),
        ("user address", vec![stray.clone()], EXTERNAL, EXTERNAL),
        (
            "user address in a user receive",
            vec![stray, stray_parent],
            EXTERNAL,
            EXTERNAL,
        ),
        (
            "relabelled user send",
            vec![edit(&user_send, |b| {
                b.block_type = BLOCK_TYPE_CONTRACT_SEND
            })],
            INVALID,
            INVALID,
        ),
        (
            "parent at another contract",
            vec![send.clone(), parent(PLASMA_CONTRACT)],
            EXTERNAL,
            EXTERNAL,
        ),
        (
            "orphan before tampered block",
            vec![send.clone(), tamper(&user_send)],
            INVALID,
            INVALID,
        ),
        (
            "orphan before missing hash",
            vec![send.clone(), zero_hash(&user_send)],
            MISSING,
            MISSING,
        ),
    ];
    let mut wrong = Vec::new();
    for (name, blocks, below, at) in cases {
        for (rules, want) in [(false, below), (true, at)] {
            let got = verify_account_block_commitments(&blocks, rules, None);
            if got != want {
                wrong.push(format!("{name}, rules {rules}: {got:?}, want {want:?}"));
            }
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

// ---------------------------------------------------------------------------
// Serving momentums
// ---------------------------------------------------------------------------

#[test]
fn served_genesis_carries_no_content() {
    let f = BridgeFixture::new();
    f.insert_momentums_to(2, 10);
    let genesis = f.momentum_at(1);
    assert!(!genesis.content.is_empty());
    let served = f.bridge.get_block(genesis.hash).unwrap().expect("genesis");
    assert_eq!(served.momentum.hash, genesis.hash);
    assert!(served.momentum.content.is_empty() && served.account_blocks.is_empty());

    let second = f.momentum_at(2);
    let served = f
        .bridge
        .get_block(second.hash)
        .unwrap()
        .expect("momentum 2");
    assert_eq!(served.momentum, second);

    let unknown = Hash::new(b"unknown");
    assert!(f.bridge.get_block(unknown).unwrap().is_none());
    assert!(f.bridge.has_block(second.hash) && !f.bridge.has_block(unknown));
}

/// What `pm` answers to `request` of a peer that has asked for nothing before.
async fn hashes_answered(pm: &Arc<ProtocolManager>, code: u64, request: Vec<u8>) -> Vec<Hash> {
    let (app, net) = msg_pipe();
    let peer = Arc::new(Peer::new(61, 1, StubP2pPeer::new(1), net));
    let asked_and_read = async {
        send_raw(&*app, code, request).await.expect("send");
        let mut reply = app.read_msg().await.expect("reply");
        assert_eq!(reply.code, BLOCK_HASHES_MSG);
        decode_hash_list(&reply.read_all(), MAX_HASH_FETCH).expect("hashes")
    };
    let (served, hashes) = tokio::join!(pm.handle_msg(&peer), asked_and_read);
    served.expect("serve");
    hashes
}

/// Recorded from go-zenon-v1 (`CollectBlockHashesFromNumber`, `CollectBlockHashesBackward`):
/// `tests/vectors/zz_block_hashes_vectors_test.go.txt`.
#[tokio::test]
async fn block_hashes_are_those_go_zenon_v1_sends() {
    let f = BridgeFixture::new();
    let pm = ProtocolManager::new(1, 1, Arc::new(f.bridge.clone()));
    let mut chain = Vec::new();
    for line in include_str!("../../tests/vectors/block_hashes.txt").lines() {
        let fields: Vec<&str> = line.split(' ').collect();
        let [kind, frontier, from, amount, heights] = fields[..] else {
            panic!("{line}");
        };
        let [frontier, from, amount] =
            [frontier, from, amount].map(|n| n.parse::<u64>().expect(line));
        if chain.len() as u64 != frontier {
            f.insert_momentums_to(frontier, 10);
            chain = f.snapshot_hashes();
        }
        let (code, request) = if kind == "number" {
            let request = GetBlockHashesFromNumberData {
                number: from,
                amount,
            };
            (
                GET_BLOCK_HASHES_FROM_NUMBER_MSG,
                request.rlp_encode_to_vec(),
            )
        } else {
            let hash = match from {
                0 => Hash::new(b"unknown"),
                height => chain[height as usize - 1].hash,
            };
            let request = GetBlockHashesData { hash, amount };
            (GET_BLOCK_HASHES_MSG, request.rlp_encode_to_vec())
        };
        let want: Vec<u64> = match heights.split_once("..") {
            None => Vec::new(),
            Some((first, last)) => {
                let [first, last] = [first, last].map(|n| n.parse::<u64>().expect(line));
                if first <= last {
                    (first..=last).collect()
                } else {
                    (last..=first).rev().collect()
                }
            }
        };
        let want: Vec<Hash> = want.iter().map(|h| chain[*h as usize - 1].hash).collect();
        assert_eq!(hashes_answered(&pm, code, request).await, want, "{line}");
    }
    assert_eq!(chain.len(), 600);
    pm.stop().await;
}

/// Blocks that wait for a momentum change no answer about momentums.
#[test]
fn pending_blocks_change_no_answer_about_momentums() {
    let f = BridgeFixture::new();
    f.insert_momentums_to(3, 10);
    let answers = || {
        let hashes = f.bridge.get_block_hashes_from_number(0, 1).unwrap();
        let served: Vec<_> = hashes
            .iter()
            .map(|hash| f.bridge.get_block(*hash).unwrap().expect("canonical"))
            .collect();
        (hashes, served, f.bridge.status().unwrap())
    };
    let before = answers();
    let block = f.user_send(&USER1, 1);
    let outcome = f
        .bridge
        .add_account_blocks(std::slice::from_ref(&block), &CancellationToken::new());
    assert_eq!(outcome.admitted, [0]);
    assert!(f.in_pool(&block));

    assert_eq!(answers(), before);
    assert!(!f.bridge.has_block(block.hash));
    assert!(f.bridge.get_block(block.hash).unwrap().is_none());
    let hashes = f.bridge.get_block_hashes_from_hash(block.hash, 5).unwrap();
    assert!(hashes.is_empty());
}

// ---------------------------------------------------------------------------
// Reads during a rollback
// ---------------------------------------------------------------------------

/// The protocol layer reads the chain while an import rolls it back. go-zenon-v1 reads database
/// snapshots, which a rollback leaves alone. Ours must do the same: no momentum may be missing in
/// between, and no request of a peer may fail.
#[test]
fn chain_reads_survive_a_concurrent_rollback() {
    let f = BridgeFixture::new();
    f.insert_momentums_to(6, 10);
    let kept = f.momentum_at(3);
    let done = AtomicBool::new(false);
    let (started, reading) = std::sync::mpsc::channel();
    std::thread::scope(|scope| {
        let reader = scope.spawn(|| {
            let mut reads = 0u64;
            let started = started;
            while !done.load(Ordering::SeqCst) {
                let (height, _, _) = f.bridge.status().unwrap();
                assert!((3..=6).contains(&height), "height {height}");
                assert!((3..=6).contains(&f.bridge.current_block().unwrap().height));
                assert!(f.bridge.has_block(kept.hash), "momentum 3 is canonical");
                let served = f.bridge.get_block(kept.hash).expect("read momentum 3");
                assert!(served.is_some());
                let hashes = f.bridge.get_block_hashes_from_hash(kept.hash, 3);
                assert_eq!(hashes.expect("read hashes").len(), 3);
                let from_number = f.bridge.get_block_hashes_from_number(1, 3);
                assert_eq!(from_number.expect("read hashes")[0], kept.hash);
                // These are the heights that the rollback takes away.
                let newest = f.bridge.get_block_hashes_from_number(0, 1);
                let newest = newest.expect("read the newest hashes");
                assert!((3..=6).contains(&newest.len()), "{} hashes", newest.len());
                assert_eq!(newest[newest.len() - 3], kept.hash);
                reads += 1;
                if reads == 1 {
                    started.send(()).expect("the writer waits");
                }
            }
            reads
        });
        // An error means the reader failed; joining it below says how.
        let _ = reading.recv();
        for round in 0..40 {
            if reader.is_finished() {
                break;
            }
            // Momentums that are on disk and ones that are not are read from different places.
            if round % 2 == 0 {
                f.chain.drain_storage().expect("drain");
            }
            let insert = f.chain.acquire_insert("test rollback");
            f.chain
                .rollback_to(&insert, kept.identifier())
                .expect("rollback_to 3");
            f.chain
                .rollback_cache_to(&insert, kept.identifier())
                .expect("rollback_cache_to 3");
            drop(insert);
            f.insert_momentums_to(6, 10);
        }
        done.store(true, Ordering::SeqCst);
        assert!(reader.join().expect("reader") > 0);
    });
}

// ---------------------------------------------------------------------------
// Port of `chain_bridge_rollback_cap_test.go` (2 tests)
// ---------------------------------------------------------------------------

/// Port of Go `chain_bridge_rollback_cap_test.go::TestInsertChain_StaleProductionDepthThirtyOne`.
#[test]
fn insert_chain_stale_production_depth_thirty_one() {
    const FORK_BASE: u64 = 5;
    let f = BridgeFixture::new();
    f.insert_momentums_to(36, 10);
    let original = f.snapshot_hashes();
    let fork = build_fork_branch(FORK_BASE, 39, 10, 13);
    f.clock
        .set_unix((fork.last().unwrap().momentum.timestamp_unix + 100) as i64);

    assert_eq!(36 - FORK_BASE, 31);

    let (_, err) = f.bridge.insert_chain(&fork);
    expect_batch_verdict(err, "Too far", ProtocolError::is_batch_misplaced);
    assert_eq!(f.snapshot_hashes(), original);

    // Service resumes on the stale tip: two more locally produced momentums (depth 33).
    f.insert_momentums_to(38, 10);
    assert_eq!(f.bridge.current_block().unwrap().height, 38);
    let grown = f.snapshot_hashes();
    let (_, err) = f.bridge.insert_chain(&fork);
    expect_batch_verdict(err, "Too far", ProtocolError::is_batch_misplaced);
    assert_eq!(f.snapshot_hashes(), grown);

    // Recovery control: explicit rollback of canonical chain + cache to height 35
    // (depth 30 above fork base 5) admits the same branch on the same bridge.
    let at35 = f.momentum_at(35);
    let insert = f.chain.acquire_insert("test rollback");
    f.chain
        .rollback_to(&insert, at35.identifier())
        .expect("rollback_to 35");
    f.chain
        .rollback_cache_to(&insert, at35.identifier())
        .expect("rollback_cache_to 35");
    drop(insert);
    assert_eq!(
        f.bridge.current_block().unwrap().identifier(),
        at35.identifier()
    );

    let (_, err) = f.bridge.insert_chain(&fork);
    assert!(err.is_none(), "expected fork to succeed, got {err:?}");
    assert_eq!(
        f.bridge.current_block().unwrap().identifier(),
        fork.last().unwrap().momentum.identifier()
    );
}

/// Port of Go `chain_bridge_rollback_cap_test.go::TestInsertChain_StaleProductionDepthThirty`.
#[test]
fn insert_chain_stale_production_depth_thirty() {
    const FORK_BASE: u64 = 5;
    let f = BridgeFixture::new();
    f.insert_momentums_to(35, 10);
    let fork = build_fork_branch(FORK_BASE, 39, 10, 13);
    f.clock
        .set_unix((fork.last().unwrap().momentum.timestamp_unix + 100) as i64);

    assert_eq!(35 - FORK_BASE, 30);

    let (_, err) = f.bridge.insert_chain(&fork);
    assert!(err.is_none(), "depth 30 must be admitted, got {err:?}");
    assert_eq!(
        f.bridge.current_block().unwrap().identifier(),
        fork.last().unwrap().momentum.identifier()
    );
}

// ---------------------------------------------------------------------------
// Additional behavioral parity tests
// ---------------------------------------------------------------------------

#[test]
fn insert_chain_empty_and_non_chaining_batches() {
    let f = BridgeFixture::new();
    let (idx, moved, err) = f.bridge.insert_chain_moved(&[]);
    assert_eq!(idx, 0);
    assert!(!moved);
    assert!(err.unwrap().to_string().contains("no momentums to insert"));

    // Build two valid-hashed momentums that do NOT chain.
    let mut m1 = Momentum {
        version: 1,
        chain_identifier: 1,
        height: 2,
        ..Momentum::default()
    };
    m1.hash = m1.compute_hash();
    let mut m2 = Momentum {
        version: 1,
        chain_identifier: 1,
        height: 3,
        previous_hash: Hash::new(&[0xaa]),
        ..Momentum::default()
    };
    m2.hash = m2.compute_hash();

    let batch = vec![
        Arc::new(DetailedMomentum::new(m1.clone(), Vec::new())),
        Arc::new(DetailedMomentum::new(m2, Vec::new())),
    ];
    let (idx, moved, err) = f.bridge.insert_chain_moved(&batch);
    assert_eq!(idx, 1);
    assert!(!moved);
    expect_batch_verdict(err, "do not chain", ProtocolError::is_batch_rejected);

    // A momentum that is not what its hash names changes nothing: the batch does not chain, and
    // that is what is reported (go-zenon-v1 checks contiguity first).
    let mut bad_m1 = m1;
    bad_m1.hash = Hash::new(&[0xff]);
    let mut m2_ok = Momentum {
        version: 1,
        chain_identifier: 1,
        height: 3,
        previous_hash: Hash::new(&[0xbb]),
        ..Momentum::default()
    };
    m2_ok.hash = m2_ok.compute_hash();
    let tampered_batch = vec![
        Arc::new(DetailedMomentum::new(bad_m1, Vec::new())),
        Arc::new(DetailedMomentum::new(m2_ok, Vec::new())),
    ];
    let (idx, moved, err) = f.bridge.insert_chain_moved(&tampered_batch);
    assert_eq!(idx, 1);
    assert!(!moved);
    expect_batch_verdict(err, "do not chain", ProtocolError::is_batch_rejected);
}

/// No momentum has height 0, so a batch with one does not chain, wherever it is
/// (go-zenon-v1 `validateBatchContiguity`).
#[test]
fn insert_chain_height_zero_does_not_chain() {
    let f = BridgeFixture::new();
    let at = |height, previous_hash| {
        let mut m = Momentum {
            version: 1,
            chain_identifier: 1,
            height,
            previous_hash,
            ..Momentum::default()
        };
        m.hash = m.compute_hash();
        m
    };
    let zero = at(0, Hash::ZERO);
    let last = at(u64::MAX, Hash::new(&[0xaa]));
    let batches = [
        (0, vec![zero.clone()]),
        (0, vec![zero.clone(), at(1, zero.hash)]),
        (1, vec![last.clone(), at(0, last.hash)]),
    ];
    for (at, batch) in batches {
        let batch: Vec<_> = batch
            .into_iter()
            .map(|m| Arc::new(DetailedMomentum::new(m, Vec::new())))
            .collect();
        let (idx, moved, err) = f.bridge.insert_chain_moved(&batch);
        assert_eq!((idx, moved), (at, false), "{err:?}");
        let err = err.expect("height 0");
        assert!(err.is_batch_rejected() && err.quarantines_peer(), "{err:?}");
    }
}

#[test]
fn insert_chain_moved_reports_frontier_change_and_cache_ordering() {
    let f = BridgeFixture::new();
    let branch = build_fork_branch(1, 3, 10, 10);
    f.clock
        .set_unix((branch.last().unwrap().momentum.timestamp_unix + 100) as i64);

    // Extending from height 1 to 3 moves the frontier and commits atomically + aligns ChainCache.
    let (idx, moved, err) = f.bridge.insert_chain_moved(&branch);
    assert_eq!(idx, 0);
    assert!(moved);
    assert!(err.is_none(), "got {err:?}");
    assert_eq!(f.bridge.current_block().unwrap().height, 3);
    assert_eq!(
        f.chain.get_frontier_cache_store().unwrap().identifier(),
        branch.last().unwrap().momentum.identifier()
    );

    // Re-inserting already-known momentums reports moved=false and Ok.
    let (idx, moved, err) = f.bridge.insert_chain_moved(&branch);
    assert_eq!(idx, 0);
    assert!(!moved);
    assert!(err.is_none());
}

#[test]
fn insert_momentum_rolls_back_cache_on_commit_error_and_calls_fatal_when_uncertain() {
    let f = BridgeFixture::new();
    let branch = build_fork_branch(1, 2, 10, 10);
    f.clock
        .set_unix((branch.last().unwrap().momentum.timestamp_unix + 100) as i64);

    // Case 1: Stopped ChainCache makes `update_cache` return an error cleanly without
    // calling `fatal` (atomic commit already wrote NomState + ChainCache coherently).
    f.chain.chain_cache().stop();
    let (idx, _moved, err) = f.bridge.insert_chain_moved(&branch);
    assert_eq!(idx, 0);
    assert!(err.is_some());
    assert!(f.fatal_calls.lock().is_empty());

    // Case 2: Stopped store makes `add_momentum_transaction` fail cleanly without calling `fatal`.
    let f2 = BridgeFixture::new();
    f2.clock
        .set_unix((branch.last().unwrap().momentum.timestamp_unix + 100) as i64);
    let _ = f2.chain.stop();
    let (idx, moved, err) = f2.bridge.insert_chain_moved(&branch);
    assert_eq!(idx, 0);
    assert!(!moved);
    assert!(err.is_some());
    assert!(f2.fatal_calls.lock().is_empty());
}

#[test]
fn add_account_blocks_refuses_stale_embedded_ack_gap() {
    let f = BridgeFixture::new();
    // Advance chain to height 362 so ack height 1 has gap 361 >= 360.
    f.insert_momentums_to(362, 10);

    let stale_embedded = AccountBlock {
        version: 1,
        chain_identifier: f.chain.chain_identifier(),
        block_type: BLOCK_TYPE_CONTRACT_RECEIVE,
        address: PLASMA_CONTRACT,
        height: 2,
        momentum_acknowledged: HashHeight {
            hash: f.momentum_at(1).hash,
            height: 1,
        },
        ..AccountBlock::default()
    };

    let err = f
        .bridge
        .add_account_blocks(&[stale_embedded], &CancellationToken::new())
        .refusal
        .expect("stale embedded account block must return policy error");
    assert!(
        err.to_string()
            .contains("refusing peer embedded account-block with stale momentum-acknowledged"),
        "unexpected error: {err}"
    );
}

/// Port of Go `handleTxMsg` (go-zenon-v1 #147): a block that fails verification
/// says nothing about the other accounts in the same gossip message.
#[test]
fn add_account_blocks_continues_past_a_block_that_fails_verification() {
    let f = BridgeFixture::new();
    f.insert_momentums_to(3, 10);
    let before = f.user_send(&USER1, 1);
    let mut forged = f.user_send(&USER2, 1);
    forged.signature[0] ^= 1;
    let after = f.user_send(&USER3, 1);

    let outcome = f.bridge.add_account_blocks(
        &[before.clone(), forged.clone(), after.clone()],
        &CancellationToken::new(),
    );
    assert_eq!(outcome.admitted, [0, 2]);
    let err = outcome
        .refusal
        .expect("the forged block's error is still reported");
    assert!(
        err.to_string()
            .contains(&VerifierError::AbSignatureInvalid.to_string()),
        "unexpected error: {err}"
    );
    assert!(f.in_pool(&before));
    assert!(!f.in_pool(&forged));
    assert!(
        f.in_pool(&after),
        "the block behind the forged one was dropped"
    );
}

/// The same when the block verifies but the pool refuses it, and the error
/// reported is the first one of the message.
#[test]
fn add_account_blocks_continues_past_a_block_the_pool_refuses() {
    let f = BridgeFixture::new();
    f.insert_momentums_to(3, 10);
    let pooled = f.user_send(&USER1, 1);
    let rival = f.user_send(&USER1, 2);
    let mut forged = f.user_send(&USER2, 1);
    forged.signature[0] ^= 1;
    let after = f.user_send(&USER3, 1);
    let (pooled, rival) = if pooled.hash < rival.hash {
        (pooled, rival)
    } else {
        (rival, pooled)
    };
    f.bridge
        .add_account_blocks(std::slice::from_ref(&pooled), &CancellationToken::new())
        .refusal
        .map_or(Ok(()), Err)
        .expect("first block");

    let outcome = f.bridge.add_account_blocks(
        &[rival.clone(), forged, after.clone()],
        &CancellationToken::new(),
    );
    assert_eq!(outcome.admitted, [2]);
    let err = outcome.refusal.expect("the refusal is still reported");
    assert!(
        !err.to_string()
            .contains(&VerifierError::AbSignatureInvalid.to_string()),
        "expected the first error of the message, got: {err}"
    );
    assert!(f.in_pool(&pooled));
    assert!(!f.in_pool(&rival));
    assert!(
        f.in_pool(&after),
        "the block behind the refused one was dropped"
    );
}

/// A block that is waiting already is not admitted again, or two nodes would pass it to each other
/// for as long as it waits.
#[test]
fn add_account_blocks_admits_a_block_once() {
    let f = BridgeFixture::new();
    f.insert_momentums_to(3, 10);
    let block = f.user_send(&USER1, 1);
    let twice = [block.clone(), block.clone()];
    let outcome = f
        .bridge
        .add_account_blocks(&twice, &CancellationToken::new());
    assert_eq!(outcome.admitted, [0]);
    let is_known = |refusal: &Option<ProtocolError>| {
        let known = ProtocolError::from(ChainError::BlockAlreadyInPool);
        refusal.as_ref().map(ToString::to_string) == Some(known.to_string())
    };
    assert!(is_known(&outcome.refusal), "{:?}", outcome.refusal);

    let outcome = f
        .bridge
        .add_account_blocks(&twice, &CancellationToken::new());
    assert_eq!(outcome.admitted, [0; 0]);
    assert!(is_known(&outcome.refusal), "{:?}", outcome.refusal);
    assert!(f.in_pool(&block));
}

/// A message of 10 MiB holds about 50,000 blocks. The checks of blocks that never get into the pool
/// must not keep momentums, production and publishes from the insert lock.
#[test]
fn add_account_blocks_leaves_the_insert_lock_to_others() {
    let f = BridgeFixture::new();
    f.insert_momentums_to(3, 10);
    let first = f.user_send(&USER1, 1);
    let mut forged = f.user_send(&USER2, 1);
    forged.signature[0] ^= 1;
    let last = f.user_send(&USER3, 1);
    let mut message = vec![first.clone()];
    message.extend(std::iter::repeat_n(forged, 1_000));
    message.push(last.clone());

    thread::scope(|scope| {
        scope.spawn(|| {
            f.bridge
                .add_account_blocks(&message, &CancellationToken::new())
                .refusal
                .expect("forged")
        });
        // The lock that is free after the first block came in was so before the last one did.
        loop {
            let insert = f.chain.acquire_insert("a momentum arrives");
            if f.in_pool(&first) {
                assert!(!f.in_pool(&last), "waited for the whole message");
                break;
            }
            drop(insert);
            thread::sleep(StdDuration::from_micros(100));
        }
    });
    assert!(f.in_pool(&last));
}

/// A message that meets a reorg waits for its end, once, and is checked against the chain that
/// comes out of it.
#[test]
fn add_account_blocks_waits_for_a_reorg() {
    let f = BridgeFixture::new();
    f.insert_momentums_to(2, 10);
    let (first, last) = (f.user_send(&USER1, 1), f.user_send(&USER3, 1));
    f.insert_momentums_to(3, 10);
    let on_removed = f.user_send(&USER2, 1);
    let message = [first.clone(), on_removed.clone(), last.clone()];

    let insert = f.chain.acquire_insert("a side chain wins");
    f.bridge
        .rollback_side_chain(&insert, f.momentum_at(2).identifier())
        .expect("rollback");
    let refused = thread::scope(|scope| {
        let gossip = scope.spawn(|| {
            f.bridge
                .add_account_blocks(&message, &CancellationToken::new())
        });
        while f.chain.account_pool().admissions_waiting_on_reorg() == 0 {
            assert!(!gossip.is_finished(), "did not wait for the reorg");
            thread::sleep(StdDuration::from_millis(1));
        }
        assert!(!f.in_pool(&first));
        drop(insert);
        gossip
            .join()
            .unwrap()
            .refusal
            .expect("its momentum is gone")
    });
    assert!(
        refused
            .to_string()
            .contains(&VerifierError::AbMaMissing.to_string()),
        "unexpected error: {refused}"
    );
    assert!(f.in_pool(&first) && f.in_pool(&last) && !f.in_pool(&on_removed));
}

/// A message whose peer goes during a reorg is dropped. That is no verdict on its blocks, which
/// another peer can still bring.
#[test]
fn add_account_blocks_ends_when_the_peer_goes_during_a_reorg() {
    let f = BridgeFixture::new();
    f.insert_momentums_to(2, 10);
    let message = [f.user_send(&USER1, 1), f.user_send(&USER2, 1)];
    f.insert_momentums_to(3, 10);

    let insert = f.chain.acquire_insert("a side chain wins");
    f.bridge
        .rollback_side_chain(&insert, f.momentum_at(2).identifier())
        .expect("rollback");
    let gone = CancellationToken::new();
    let ended = thread::scope(|scope| {
        let gossip = scope.spawn(|| f.bridge.add_account_blocks(&message, &gone));
        while f.chain.account_pool().admissions_waiting_on_reorg() == 0 {
            assert!(!gossip.is_finished(), "did not wait for the reorg");
            thread::sleep(StdDuration::from_millis(1));
        }
        gone.cancel();
        gossip.join().unwrap().refusal.expect("the peer is gone")
    });
    assert!(
        matches!(
            ended.chain_error(),
            Some(ChainError::AdmissionCancelledDuringReorg)
        ),
        "unexpected error: {ended}"
    );
    assert!(!ended.quarantines_peer() && !ended.poisons_candidate_hash());
    drop(insert);

    f.bridge
        .add_account_blocks(&message, &CancellationToken::new())
        .refusal
        .map_or(Ok(()), Err)
        .expect("another peer brings them");
    assert!(message.iter().all(|block| f.in_pool(block)));
}

/// The same holds for the insert lock. Once the time is spent, every further block takes that lock
/// only if it is free.
#[test]
fn a_gossip_message_waits_for_the_insert_lock_only_once() {
    let f = BridgeFixture::new();
    f.insert_momentums_to(3, 10);
    let message = [&USER1, &USER2, &USER3].map(|user| f.user_send(user, 1));
    let max_wait = StdDuration::from_millis(200);

    let insert = f.chain.acquire_insert("a long import");
    let started = Instant::now();
    let refused = f
        .bridge
        .admit_gossip(&message, max_wait, &CancellationToken::new());
    let waited = started.elapsed();
    drop(insert);

    refused.refusal.expect("the insert lock is taken");
    assert!(waited >= max_wait, "did not wait: {waited:?}");
    assert!(
        waited < MAX_ADMISSION_REORG_WAIT,
        "waited again for a further block: {waited:?}"
    );
    assert!(message.iter().all(|block| !f.in_pool(block)));

    // Without any time to wait, a free lock is still taken.
    f.bridge
        .admit_gossip(&message, StdDuration::ZERO, &CancellationToken::new())
        .refusal
        .map_or(Ok(()), Err)
        .expect("nobody holds the insert lock");
    assert!(message.iter().all(|block| f.in_pool(block)));
}

/// Starts to serve a gossip message with `blocks`, lets `peer_leaves` or the stop of the manager
/// follow once `begun`, and returns after the work on the message has ended.
async fn end_gossip_early(
    f: &BridgeFixture,
    blocks: &[AccountBlock],
    peer_leaves: bool,
    begun: impl Fn() -> bool,
) {
    let pm = ProtocolManager::new(1, 1, Arc::new(f.bridge.clone()));
    let (remote, local) = zenon_p2p::msg_pipe();
    let peer = Arc::new(Peer::new(1, 1, StubP2pPeer::new(1), local));
    let payload = zenon_nom::encode_account_blocks(blocks).expect("encode");
    let message = Msg::with_declared_size(TX_MSG, payload.len() as u32, payload);
    let served = {
        let pm = Arc::clone(&pm);
        tokio::spawn(async move { pm.handle_msg(&peer).await })
    };
    remote.write_msg(message).await.expect("send");
    while !begun() {
        assert!(!served.is_finished(), "the message is done already");
        tokio::time::sleep(Duration::from_millis(1)).await;
    }
    if peer_leaves {
        remote.close();
        served.await.unwrap().expect("no fault of the peer");
    }
    // Waits for all work on the message.
    pm.stop().await;
}

/// The reader of a peer that is gone, and a node that stops, do not check the blocks that are left
/// in the message (`handleTxMsg`, whose context ends with the peer).
#[tokio::test]
async fn a_gossip_message_ends_between_two_blocks_with_the_peer_and_with_the_manager() {
    for peer_leaves in [true, false] {
        let f = BridgeFixture::new();
        f.insert_momentums_to(3, 10);
        let first = f.user_send(&USER1, 1);
        let mut forged = f.user_send(&USER2, 1);
        forged.signature[0] ^= 1;
        let last = f.user_send(&USER3, 1);
        let mut blocks = vec![first.clone()];
        blocks.extend(std::iter::repeat_n(forged, 5_000));
        blocks.push(last.clone());

        end_gossip_early(&f, &blocks, peer_leaves, || f.in_pool(&first)).await;
        assert!(
            !f.in_pool(&last),
            "peer leaves: {peer_leaves}, but its whole message was checked"
        );
    }
}

/// What a peer sends that this node refuses is no error of the node.
#[test]
fn add_account_blocks_logs_a_refused_block_at_debug() {
    let f = BridgeFixture::new();
    f.insert_momentums_to(362, 10);
    let mut forged = f.user_send(&USER1, 1);
    forged.signature[0] ^= 1;
    let stale = AccountBlock {
        version: 1,
        chain_identifier: f.chain.chain_identifier(),
        block_type: BLOCK_TYPE_CONTRACT_RECEIVE,
        address: PLASMA_CONTRACT,
        height: 2,
        momentum_acknowledged: f.momentum_at(1).identifier(),
        ..AccountBlock::default()
    };
    let (res, logs) = SaveLogs::of(|| {
        f.bridge
            .add_account_blocks(&[forged, stale], &CancellationToken::new())
    });
    res.refusal.expect("both refused");
    let refused: Vec<&str> = logs
        .lines()
        .filter(|line| line.contains("account_block_header"))
        .collect();
    assert_eq!(refused.len(), 2, "{logs}");
    assert!(
        refused.iter().all(|line| line.contains(" level=debug ")),
        "{logs}"
    );
}

#[test]
fn embedded_receive_cache_cooldown_and_configure_for_test() {
    let f = BridgeFixture::new();
    let clock = SteppedClock::new();
    let called = Arc::new(AtomicUsize::new(0));
    let c = Arc::clone(&called);
    let clk = Arc::clone(&clock);
    let custom_now: NowFn = Arc::new(move || {
        c.fetch_add(1, Ordering::SeqCst);
        clk.now()
    });
    f.bridge
        .configure_embedded_receive_cache_for_test(128, Duration::from_secs(5), custom_now);

    let (max_bytes, cooldown, _) = f.bridge.embedded_receives.limits();
    assert_eq!(max_bytes, 128);
    assert_eq!(cooldown, Duration::from_secs(5));
    assert_eq!(called.load(Ordering::SeqCst), 1);
}

#[test]
fn side_chain_shape_refusals_and_known_invalid_memory() {
    let f = BridgeFixture::new();
    f.insert_momentums_to(5, 10);
    let original = f.snapshot_hashes();

    // 1. Not longer than local frontier -> BatchInconclusive (not remembered, 0 rollbacks).
    f.reset_listener_counts();
    let short_fork = build_fork_branch(3, 5, 10, 13);
    f.clock
        .set_unix((short_fork.last().unwrap().momentum.timestamp_unix + 100) as i64);
    let (idx, moved, err) = f.bridge.insert_chain_moved(&short_fork);
    assert_eq!(idx, 0);
    assert!(!moved);
    expect_batch_verdict(err, "not longer", ProtocolError::is_batch_inconclusive);
    assert_eq!(
        f.delete_calls(),
        0,
        "not-longer side-chain must not roll back"
    );
    assert_eq!(f.snapshot_hashes(), original);

    // 2. Head height > frontier + 1 (missing parent at height 6) -> BatchMisplaced (0 rollbacks).
    let gap_fork = build_fork_branch(3, 8, 10, 13);
    let (idx, moved, err) = f.bridge.insert_chain_moved(&gap_fork[3..]);
    assert_eq!(idx, 0);
    assert!(!moved);
    expect_batch_verdict(
        err,
        "No momentum at height",
        ProtocolError::is_batch_misplaced,
    );
    assert_eq!(
        f.delete_calls(),
        0,
        "misplaced side-chain must not roll back"
    );

    // 3. Consensus failure on second momentum of a longer side-chain (empty Content ->
    //    MChangesHashInvalid IS poisoning SideChainRejected!):
    //    rolls back to fork base, applies momentum[0], fails on momentum[1]
    //    (committed=1 <= removed=2), restores original branch, and remembers
    //    momentum[1] so a second offer is refused BEFORE any rollback with
    //    SideChainKnownInvalid.
    let mut bad_fork = build_fork_branch(3, 6, 10, 13);
    let mut bad_m = bad_fork[1].momentum.clone();
    bad_m.changes_hash = Hash::new(&[0xde, 0xad]);
    bad_m.hash = bad_m.compute_hash();
    bad_m.signature = USER1.sign(bad_m.hash.bytes()).to_vec();
    bad_m.public_key = USER1.public.to_vec();
    let mut tail_m = bad_fork[2].momentum.clone();
    tail_m.previous_hash = bad_m.hash;
    tail_m.hash = tail_m.compute_hash();
    tail_m.signature = USER1.sign(tail_m.hash.bytes()).to_vec();
    tail_m.public_key = USER1.public.to_vec();
    bad_fork[1] = Arc::new(DetailedMomentum::new(bad_m, Vec::new()));
    bad_fork[2] = Arc::new(DetailedMomentum::new(tail_m, Vec::new()));
    f.clock
        .set_unix((bad_fork.last().unwrap().momentum.timestamp_unix + 100) as i64);

    let (idx, moved, err) = f.bridge.insert_chain_moved(&bad_fork);
    assert_eq!(idx, 1);
    assert!(!moved, "restored branch must report moved=false");
    let err = err.expect("expected SideChainRejected");
    assert!(
        err.is_side_chain_rejected(),
        "expected SideChainRejected, got {err}"
    );
    assert!(err.poisons_candidate_hash());
    assert_eq!(
        err.verifier_error(),
        Some(&VerifierError::MChangesHashInvalid)
    );
    assert_eq!(f.snapshot_hashes(), original);
    assert_eq!(
        f.delete_calls(),
        3,
        "initial failed side-chain must roll back 2 canonical + 1 applied fork momentum"
    );

    // Retry the exact same fork: refused immediately BEFORE any rollback with
    // SideChainRejected(SideChainKnownInvalid) (`delete_calls == 0`).
    f.reset_listener_counts();
    let (idx, moved, err) = f.bridge.insert_chain_moved(&bad_fork);
    assert_eq!(idx, 1);
    assert!(!moved);
    let err = err.expect("expected known-invalid rejection");
    assert!(err.is_side_chain_rejected());
    assert!(err.is_side_chain_known_invalid());
    assert_eq!(
        f.delete_calls(),
        0,
        "remembered rejection must refuse BEFORE rolling back canonical chain"
    );
    assert_eq!(f.snapshot_hashes(), original);
}

/// `m` as the producer USER1 signs it.
fn signed_again(mut m: Momentum) -> Arc<DetailedMomentum> {
    m.hash = m.compute_hash();
    m.signature = USER1.sign(m.hash.bytes()).to_vec();
    m.public_key = USER1.public.to_vec();
    Arc::new(DetailedMomentum::new(m, Vec::new()))
}

/// Port of `TestPhase4_P4_04_Residual2_MomentumTamperBatchShapeAndTTLNonRefresh`, part (c) and
/// (d): what the hash of a momentum decides is remembered for that hash, whatever else is served
/// with it, and for an hour from the verdict, however often the momentum comes again.
#[test]
fn a_refused_momentum_is_remembered_by_its_hash_for_an_hour() {
    let f = BridgeFixture::new();
    f.insert_momentums_to(4, 10);
    let mut bad = build_fork_branch(4, 5, 10, 10)[0].momentum.clone();
    bad.data = vec![1];
    let bad = signed_again(bad);
    let mut copy = bad.momentum.clone();
    copy.signature[0] ^= 0xff;
    let copy = Arc::new(DetailedMomentum::new(copy, Vec::new()));
    let deliver = |detailed: &Arc<DetailedMomentum>| {
        let (index, err) = f.bridge.insert_chain(std::slice::from_ref(detailed));
        let err = err.expect("refused");
        assert_eq!(index, 0);
        assert!(err.is_side_chain_rejected() && err.quarantines_peer());
        err
    };

    let err = deliver(&bad);
    assert_eq!(err.verifier_error(), Some(&VerifierError::MDataMustBeZero));
    f.stepped.advance(StdDuration::from_secs(50 * 60));
    assert!(deliver(&bad).is_side_chain_known_invalid());
    assert!(deliver(&copy).is_side_chain_known_invalid());

    f.stepped.advance(StdDuration::from_secs(11 * 60));
    let err = deliver(&bad);
    assert_eq!(err.verifier_error(), Some(&VerifierError::MDataMustBeZero));
}

/// Port of the same test, part (a), and of
/// `TestPhase4_P4_04_StrictAllowList_V1PriceAndFutureTimestampNotBlacklisted`: a verdict on
/// anything the hash does not decide, for ever and for everybody, is not remembered.
#[test]
fn what_the_hash_does_not_decide_is_not_remembered() {
    let f = BridgeFixture::new();
    f.insert_momentums_to(4, 10);
    let honest = Arc::clone(&build_fork_branch(4, 5, 10, 10)[0]);
    type Alter = fn(&mut Momentum);
    let altered: [(&str, Alter); 9] = [
        ("signature", |m| m.signature[0] ^= 0xff),
        ("no signature", |m| m.signature.clear()),
        ("no public key", |m| m.public_key.clear()),
        ("timestamp under the hash", |m| m.timestamp_unix += 9_999),
        ("data under the hash", |m| m.data = vec![0x42]),
        ("version under the hash", |m| m.version = 99),
        ("changes hash under the hash", |m| {
            m.changes_hash = Hash::new(b"other");
        }),
        ("fusion price a V1 hash leaves out", |m| {
            m.next_fusion_price = 1
        }),
        ("work price a V1 hash leaves out", |m| m.next_work_price = 1),
    ];
    for (name, alter) in altered {
        let mut m = honest.momentum.clone();
        alter(&mut m);
        let copy = [Arc::new(DetailedMomentum::new(m, Vec::new()))];
        for delivery in 1..=2 {
            let (_, err) = f.bridge.insert_chain(&copy);
            let err = err.unwrap_or_else(|| panic!("{name}: imported"));
            assert!(err.quarantines_peer(), "{name}, {delivery}: {err}");
            assert!(
                !err.is_side_chain_known_invalid(),
                "{name}, {delivery}: {err}"
            );
            assert!(f.bridge.rejected_candidates().is_empty(), "{name}: {err}");
        }
    }

    // Too early, and in time a while later. Nobody pays for that.
    let now = f.clock.now_unix();
    f.clock.set_unix(honest.momentum.timestamp_unix as i64 - 20);
    let (_, err) = f.bridge.insert_chain(std::slice::from_ref(&honest));
    let err = err.expect("too early");
    assert!(err.is_momentum_early() && !err.quarantines_peer(), "{err}");
    assert!(f.bridge.rejected_candidates().is_empty());

    f.clock.set_unix(now);
    assert!(f.bridge.insert_chain(&[honest]).1.is_none());
}

#[test]
fn side_chain_keeps_applied_prefix_when_failure_exceeds_removed_branch() {
    let f = BridgeFixture::new();
    // Local frontier at height 4; fork diverges at height 3 (removed = 1).
    f.insert_momentums_to(4, 10);
    let mut fork = build_fork_branch(3, 6, 10, 13);
    // Keep fork[0] (h=4) and fork[1] (h=5) valid so committed=2 > removed=1,
    // and corrupt fork[2] (h=6) changes_hash (re-signed so static check passes).
    let mut bad_m = fork[2].momentum.clone();
    bad_m.changes_hash = Hash::new(&[0xbe, 0xef]);
    bad_m.hash = bad_m.compute_hash();
    bad_m.signature = USER1.sign(bad_m.hash.bytes()).to_vec();
    bad_m.public_key = USER1.public.to_vec();
    fork[2] = Arc::new(DetailedMomentum::new(bad_m, Vec::new()));
    f.clock
        .set_unix((fork.last().unwrap().momentum.timestamp_unix + 100) as i64);

    let (idx, moved, err) = f.bridge.insert_chain_moved(&fork);
    assert_eq!(idx, 2);
    assert!(moved, "kept longer prefix must report moved=true");
    let err = err.expect("expected SideChainRejected on index 2");
    assert!(err.is_side_chain_rejected());
    assert_eq!(
        err.verifier_error(),
        Some(&VerifierError::MChangesHashInvalid)
    );
    assert_eq!(
        f.bridge.current_block().unwrap().identifier(),
        fork[1].momentum.identifier()
    );
}

#[test]
fn bad_pubkey_length_momentum_rejected_on_side_chain_and_extension() {
    let f = BridgeFixture::new();
    // Canonical chain at height 4.
    f.insert_momentums_to(4, 10);
    let original = f.snapshot_hashes();

    // 1. Side-chain path: fork from height 3 to height 5, with bad 31-byte pubkey on fork[0].
    let mut fork = build_fork_branch(3, 5, 10, 13);
    let mut bad_side = fork[0].momentum.clone();
    bad_side.public_key = vec![0xab; 31];
    bad_side.hash = bad_side.compute_hash();
    let mut side_tail = fork[1].momentum.clone();
    side_tail.previous_hash = bad_side.hash;
    side_tail.hash = side_tail.compute_hash();
    side_tail.signature = USER1.sign(side_tail.hash.bytes()).to_vec();
    side_tail.public_key = USER1.public.to_vec();
    fork[0] = Arc::new(DetailedMomentum::new(bad_side, Vec::new()));
    fork[1] = Arc::new(DetailedMomentum::new(side_tail, Vec::new()));
    f.clock
        .set_unix((fork.last().unwrap().momentum.timestamp_unix + 100) as i64);

    f.reset_listener_counts();
    let (idx, moved, err) = f.bridge.insert_chain_moved(&fork);
    assert_eq!(idx, 0);
    assert!(!moved);
    let err = err.expect("side-chain bad pubkey len must reject");
    assert!(
        err.is_side_chain_rejected(),
        "side-chain bad pubkey len must return SideChainRejected, got {err}"
    );
    assert_eq!(
        err.verifier_error(),
        Some(&VerifierError::MSignatureInvalid)
    );
    assert_eq!(
        f.delete_calls(),
        0,
        "pre-rollback static check failure must NEVER roll back canonical chain"
    );
    assert_eq!(f.snapshot_hashes(), original);

    // No hash fixes the key, so the side chain is checked again, with 0 rollbacks.
    let (idx, moved, err) = f.bridge.insert_chain_moved(&fork);
    assert_eq!(idx, 0);
    assert!(!moved);
    let err = err.expect("re-offered side-chain must reject");
    assert!(err.is_side_chain_rejected());
    assert_eq!(
        err.verifier_error(),
        Some(&VerifierError::MSignatureInvalid)
    );
    assert_eq!(f.delete_calls(), 0);

    // 2. Extension path: child of current frontier (height 5) with bad 33-byte pubkey.
    let frontier = f.bridge.current_block().unwrap();
    let mut bad_ext = frontier.clone();
    bad_ext.height = frontier.height + 1;
    bad_ext.previous_hash = frontier.hash;
    bad_ext.timestamp_unix = frontier.timestamp_unix + 10;
    bad_ext.public_key = vec![0xcd; 33];
    bad_ext.signature = vec![0xee; 64];
    bad_ext.hash = bad_ext.compute_hash();
    let ext_batch = vec![Arc::new(DetailedMomentum::new(bad_ext, Vec::new()))];
    f.clock
        .set_unix((ext_batch[0].momentum.timestamp_unix + 100) as i64);

    let (idx, moved, err) = f.bridge.insert_chain_moved(&ext_batch);
    assert_eq!(idx, 0);
    assert!(!moved);
    let err = err.expect("extension bad pubkey len must reject");
    assert!(
        err.is_side_chain_rejected(),
        "extension bad pubkey len must return SideChainRejected, got {err}"
    );
    assert_eq!(
        err.verifier_error(),
        Some(&VerifierError::MSignatureInvalid)
    );
    assert_eq!(f.delete_calls(), 0);
    assert_eq!(f.snapshot_hashes(), original);

    // And so is the extension.
    let (idx, moved, err) = f.bridge.insert_chain_moved(&ext_batch);
    assert_eq!(idx, 0);
    assert!(!moved);
    let err = err.expect("re-offered extension must reject");
    assert!(err.is_side_chain_rejected());
    assert_eq!(
        err.verifier_error(),
        Some(&VerifierError::MSignatureInvalid)
    );
    assert!(f.bridge.rejected_candidates().is_empty());
    assert_eq!(f.delete_calls(), 0);
}

// ---------------------------------------------------------------------------
// What tells the node to stop
// ---------------------------------------------------------------------------

struct StopCacheOnDeleteListener {
    chain: Arc<Chain>,
}

impl MomentumEventListener for StopCacheOnDeleteListener {
    fn insert_momentum(&self, _detailed: &DetailedMomentum) {}
    fn delete_momentum(&self, _detailed: &DetailedMomentum) {
        self.chain.chain_cache().stop();
    }
}

/// `rollback_side_chain` -> `CanonicalStateUncertain`.
#[test]
fn insert_chain_calls_fatal_when_side_chain_rollback_cache_fails() {
    let f = BridgeFixture::new();
    f.insert_momentums_to(5, 10);
    let fork = build_fork_branch(3, 6, 10, 13);
    f.clock
        .set_unix((fork.last().unwrap().momentum.timestamp_unix + 100) as i64);

    // Stop ChainCache as soon as canonical `rollback_to` pops a momentum so
    // `rollback_cache_to` fails -> CanonicalStateUncertain -> fatal handler MUST fire!
    f.chain.register(Arc::new(StopCacheOnDeleteListener {
        chain: Arc::clone(&f.chain),
    }));

    let (_idx, _moved, err) = f.bridge.insert_chain_moved(&fork);
    let err = err.expect("expected CanonicalStateUncertain");
    assert!(
        err.is_canonical_state_uncertain(),
        "expected CanonicalStateUncertain, got {err}"
    );
    // No account block may be admitted on a chain that its cache does not match.
    assert_eq!(*f.fatal_calls.lock(), [told(UNKNOWN_STATE, &err)]);
}

struct StopCacheOnInsertHashListener {
    chain: Arc<Chain>,
    trigger_hash: Hash,
}

impl MomentumEventListener for StopCacheOnInsertHashListener {
    fn insert_momentum(&self, detailed: &DetailedMomentum) {
        if detailed.momentum.hash == self.trigger_hash {
            self.chain.chain_cache().stop();
        }
    }
    fn delete_momentum(&self, _detailed: &DetailedMomentum) {}
}

/// Gives the timestamp index a later time for the momentum before the one with `trigger_hash`, once
/// that is taken back. Whatever is put in its place fails its index update.
struct SpoilIndexOnDelete {
    chain: Weak<Chain>,
    trigger_hash: Hash,
}

impl MomentumEventListener for SpoilIndexOnDelete {
    fn insert_momentum(&self, _detailed: &DetailedMomentum) {}

    fn delete_momentum(&self, detailed: &DetailedMomentum) {
        if detailed.momentum.hash != self.trigger_hash {
            return;
        }
        let chain = self.chain.upgrade().expect("chain");
        let store = chain.get_frontier_momentum_store().unwrap();
        let id_at = |height| {
            let momentum = store.get_momentum_by_height(height).unwrap();
            momentum.expect("momentum").identifier()
        };
        let before = detailed.momentum.height - 1;
        let index = chain.timestamp_index();
        index.truncate_to_id(id_at(before - 1));
        index
            .push_with_hash(id_at(before), u32::MAX.into())
            .unwrap();
    }
}

/// `restore_branch` fails after a mid-batch error.
///
/// The log, the node, the caller and whoever wants a block admitted are told the same: that the
/// state is uncertain, why the branch is not back, and what had been wrong with the other one
/// (go-zenon-v1 `applyLocked`, `errors.Join(ErrCanonicalStateUncertain, restoreErr, importErr)`).
/// If the rollback had halted the chain already, that is the cause for everybody, and the log has
/// the other one before it.
#[test]
fn insert_chain_calls_fatal_when_side_chain_restore_fails() {
    for (what, why) in [
        // The first momentum of the fork fails after it was inserted, so it is taken back.
        ("cache rollback", "but cache rollback failed"),
        // The third one is refused, and the own branch can't be put back.
        ("momentum", "unable to restore momentum "),
        ("cache", "unable to restore cache for "),
    ] {
        let f = BridgeFixture::new();
        f.insert_momentums_to(5, 10);
        let mut fork = build_fork_branch(3, 6, 10, 13);
        let mut import_err = "cache manager is stopped".to_string();
        let first = fork[0].momentum.hash;
        let stop_cache_on = |trigger_hash| {
            f.chain.register(Arc::new(StopCacheOnInsertHashListener {
                chain: Arc::clone(&f.chain),
                trigger_hash,
            }));
        };
        match what {
            "cache rollback" => stop_cache_on(first),
            "cache" => stop_cache_on(f.momentum_at(4).hash),
            _ => f.chain.register(Arc::new(SpoilIndexOnDelete {
                chain: Arc::downgrade(&f.chain),
                trigger_hash: first,
            })),
        }
        if what != "cache rollback" {
            let mut refused = fork[2].momentum.clone();
            refused.changes_hash = Hash::new(&[0xbe, 0xef]);
            refused.hash = refused.compute_hash();
            refused.signature = USER1.sign(refused.hash.bytes()).to_vec();
            fork[2] = Arc::new(DetailedMomentum::new(refused, Vec::new()));
            import_err = VerifierError::MChangesHashInvalid.to_string();
        }
        f.clock
            .set_unix((fork.last().unwrap().momentum.timestamp_unix + 100) as i64);

        let ((_idx, _moved, err), logs) = SaveLogs::of(|| f.bridge.insert_chain_moved(&fork));
        let err = err.unwrap_or_else(|| panic!("{what}: expected restore failure error"));
        assert!(err.is_canonical_state_uncertain(), "{what}: {err}");
        assert!(!err.quarantines_peer(), "{what}: {err}");
        let text = err.to_string();
        assert!(starts_as_uncertain(&text), "{what}: {text}");
        assert_eq!(
            text.matches("canonical state uncertain").count(),
            1,
            "{text}"
        );
        assert!(text.contains(why), "{what}: {text}");
        if what == "cache rollback" {
            let failed = "side-chain replacement failed, restoring original branch";
            let line = logs.lines().find(|line| line.contains(failed));
            let reason = format!("reason={}", go_quote(&import_err));
            assert!(line.is_some_and(|line| line.contains(&reason)), "{logs}");
        } else {
            assert!(text.ends_with(&import_err), "{what}: {text}");
        }

        let fatals = f.fatal_calls.lock().clone();
        assert_eq!(fatals, [told(UNKNOWN_STATE, &err)], "{what}");
        let line = logs
            .lines()
            .find(|line| line.contains("uncertain after failed side-chain restore"))
            .unwrap_or_else(|| panic!("{what}: {logs}"));
        assert!(line.contains(" level=error "), "{what}: {line}");
        assert!(line.contains(&go_quote(&text)), "{what}: {line}");

        let halted = f.chain.check_not_halted().unwrap_err().to_string();
        assert_eq!(halted, text, "{what}");
    }
}

/// go-zenon-v1 recovers no panic in the check or the application of a momentum, so that one goes
/// through the import and ends the node. Until it has, nobody may go on with a chain of which a
/// branch is missing (`ReorgManager.applyLocked`).
///
/// Each momentum asks for its producer in its application, one with blocks also in the check before
/// they are executed. A side chain asks once before, when the own branch is still there.
#[test]
fn a_panic_of_a_momentum_goes_through_the_import() {
    let uncertain = "chain: canonical state uncertain after failed rollback: \
                     panic inside momentum reorg window";
    for (base, asked_before) in [(5, 0), (3, 1)] {
        let made = BridgeFixture::new();
        made.insert_momentums_to(base, 10);
        let batch = [false, true, false].map(|with_a_block| {
            let send = with_a_block.then(|| made.user_send(&USER1, 1));
            Arc::new(made.insert_momentum(13, Vec::from_iter(send)))
        });
        // The last question of each of them.
        let answered = [1, 3, 4].map(|n| asked_before + n);
        let import = |question| {
            let f = BridgeFixture::new();
            f.insert_momentums_to(5, 10);
            let mut chain = f.snapshot_hashes();
            let last = batch[2].momentum.timestamp_unix;
            f.clock.set_unix((last + 100) as i64);
            f.consensus.panic_at(question);
            let imported = catch_unwind(AssertUnwindSafe(|| f.bridge.insert_chain_moved(&batch)));
            if question > asked_before {
                chain.truncate(base as usize);
                let applied = answered.iter().filter(|last| **last < question).count();
                chain.extend(batch[..applied].iter().map(|d| d.momentum.identifier()));
            }
            assert_eq!(f.snapshot_hashes(), chain, "{base}: {question}");
            (f, imported)
        };
        let questions = answered[2];
        for question in 1..=questions {
            let (f, imported) = import(question);
            let panic = imported.expect_err("a panic").downcast::<String>().unwrap();
            assert_eq!(*panic, format!("asked {question} times"));
            let in_a_reorg = base < 5 && question > asked_before;
            let halted = in_a_reorg.then(|| told(UNKNOWN_STATE, &uncertain));
            assert_eq!(f.fatal_calls.lock().as_slice(), halted.as_slice());
            assert_eq!(f.chain.check_not_halted().is_err(), in_a_reorg);
            // The insert lock is free for whoever stops the node.
            drop(f.chain.acquire_insert("test after a panic"));
        }
        let (f, imported) = import(questions + 1);
        assert!(imported.expect("no panic").2.is_none());
        assert_eq!(*f.fatal_calls.lock(), []);
    }
}

/// A momentum counts as imported because it was added, not because the frontier says so: the store
/// may be closed by the time anybody asks (go-zenon-v1 `importContiguousLocked`). A branch longer
/// than ours stays then. Nothing is put back, and the node is not told to stop.
#[test]
fn insert_chain_keeps_a_longer_side_chain_when_the_store_closes() {
    let f = BridgeFixture::new();
    f.insert_momentums_to(5, 10);
    let fork = build_fork_branch(3, 8, 10, 13);
    let longer = &fork[2].momentum;
    assert_eq!(longer.height, 6);
    f.chain.register(Arc::new(StopOnInsert(
        Arc::downgrade(&f.chain),
        longer.hash,
    )));
    f.clock
        .set_unix((fork.last().unwrap().momentum.timestamp_unix + 100) as i64);
    f.reset_listener_counts();

    let ((index, _moved, err), logs) = SaveLogs::of(|| f.bridge.insert_chain_moved(&fork));

    let err = err.expect("the import goes on in a closed store");
    assert_eq!(*f.fatal_calls.lock(), []);
    assert!(f.chain.check_not_halted().is_ok());
    assert!(!err.is_canonical_state_uncertain(), "{err}");
    assert!(!err.quarantines_peer(), "{err}");
    assert_eq!(err.to_string(), "cache manager is stopped");
    assert_eq!(index, 2);
    let changes = |calls: &AtomicUsize| calls.load(Ordering::SeqCst);
    assert_eq!(changes(&f.listener.delete_calls), 2);
    assert_eq!(changes(&f.listener.insert_calls), 3);
    assert!(logs.contains("keeping the applied prefix"), "{logs}");
}

/// The changes of a momentum that activates an unimplemented spork.
fn unimplemented_spork_patch(enforcement_height: u64) -> Patch {
    let spork = Spork {
        id: Hash::new(b"unimplemented-fatal-test-spork"),
        name: "unimpl".into(),
        description: "unimpl".into(),
        activated: true,
        enforcement_height,
    };
    let mut spork_kv = zenon_common::storage::MemKv::new();
    let mut spork_acc = zenon_chain::account::AccountStore::new(SPORK_CONTRACT, &mut spork_kv);
    {
        let mut s = spork_acc.storage_mut();
        spork.save(&mut s).unwrap();
    }
    let mut spork_prefix = Vec::with_capacity(21);
    spork_prefix.push(0x03);
    spork_prefix.extend_from_slice(SPORK_CONTRACT.bytes());
    let mut patch = Patch::new();
    for item in zenon_common::storage::KvRead::iter_prefix(&spork_kv, &[]).unwrap() {
        let (k, v) = item.unwrap();
        let mut full_k = spork_prefix.clone();
        full_k.extend_from_slice(&k);
        patch.put(&full_k, &v);
    }
    patch
}

/// Commits height 2 with the changes `patch2` and returns the batch for height 3.
fn batch_past_height_two(f: &BridgeFixture, patch2: Patch) -> Vec<Arc<DetailedMomentum>> {
    let frontier1 = f.momentum_at(1);
    let mut m2 = Momentum {
        version: 1,
        chain_identifier: f.chain.chain_identifier(),
        previous_hash: frontier1.hash,
        height: 2,
        timestamp_unix: frontier1.timestamp_unix + 10,
        changes_hash: patch2.hash(),
        ..Momentum::default()
    };
    m2.hash = m2.compute_hash();
    m2.signature = USER1.sign(m2.hash.bytes()).to_vec();
    m2.public_key = USER1.public.to_vec();
    let d2 = DetailedMomentum::new(m2.clone(), Vec::new());
    let insert = f.chain.acquire_insert("seed h=2");
    f.chain
        .add_momentum_transaction(
            &insert,
            MomentumTransaction::new(m2.clone(), patch2.clone()),
        )
        .expect("height 2");
    f.chain
        .update_cache(&insert, &d2, Some(&patch2))
        .expect("update_cache h=2");
    drop(insert);
    f.chain.drain_storage().unwrap();

    let mut m3 = Momentum {
        version: 1,
        chain_identifier: f.chain.chain_identifier(),
        previous_hash: m2.hash,
        height: 3,
        timestamp_unix: m2.timestamp_unix + 10,
        changes_hash: Patch::new().hash(),
        ..Momentum::default()
    };
    m3.hash = m3.compute_hash();
    m3.signature = USER1.sign(m3.hash.bytes()).to_vec();
    m3.public_key = USER1.public.to_vec();
    f.clock.set_unix((m3.timestamp_unix + 100) as i64);
    vec![Arc::new(DetailedMomentum::new(m3, Vec::new()))]
}

/// `add_momentum_transaction` -> `CanonicalStateUncertain`. The pool takes no more blocks by then,
/// also without a reorg.
#[test]
fn insert_chain_calls_fatal_when_add_momentum_returns_canonical_state_uncertain() {
    let (f, backend) = BridgeFixture::with_fault_store();
    let batch = batch_past_height_two(&f, Patch::new());

    // Give the timestamp index a later time for h=2 than the momentum itself carries, so h=3
    // passes the verifier and is staged, then fails its index update.
    let index = f.chain.timestamp_index();
    index.truncate_to_id(f.momentum_at(1).identifier());
    index
        .push_with_hash(f.momentum_at(2).identifier(), u32::MAX.into())
        .unwrap();

    // 1st commit_batch (staging h=3 with max_count=1) succeeds; the 2nd one, from
    // `rollback_failed_insert -> pop_to(2)`, FAILS -> `CanonicalStateUncertain` -> fatal handler
    // MUST fire!
    backend.arm_fail_after(1, "injected pop_to failure");

    let (_idx, _moved, err) = f.bridge.insert_chain_moved(&batch);
    let err = err.expect("expected CanonicalStateUncertain");
    assert!(
        err.is_canonical_state_uncertain(),
        "expected CanonicalStateUncertain, got {err}"
    );
    assert!(starts_as_uncertain(&err.to_string()), "{err}");
    assert_eq!(*f.fatal_calls.lock(), [told(NOT_STORED, &err)]);
}

/// A branch to replace height 3 of `f` with. As above, its first momentum is staged, fails its index
/// update, and can't be removed again.
fn fork_that_ends_uncertain(
    f: &BridgeFixture,
    backend: &FaultBackend,
) -> Vec<Arc<DetailedMomentum>> {
    let fork = build_fork_branch(2, 4, 10, 20);
    f.clock
        .set_unix((fork.last().unwrap().momentum.timestamp_unix + 100) as i64);
    let index = f.chain.timestamp_index();
    index.truncate_to_id(f.momentum_at(1).identifier());
    index
        .push_with_hash(f.momentum_at(2).identifier(), u32::MAX.into())
        .unwrap();
    backend.arm_fail_after(2, "injected pop_to failure");
    fork
}

/// Once an import leaves the chain in an unknown state nothing is written any more, not even to put
/// the replaced branch back (go-zenon-v1 `applyLocked`). It matters where the fatal handler returns.
#[test]
fn insert_chain_writes_nothing_after_canonical_state_uncertain() {
    let (f, backend) = BridgeFixture::with_fault_store();
    f.insert_momentums_to(3, 10);
    f.chain.drain_storage().unwrap();
    let fork = fork_that_ends_uncertain(&f, &backend);

    let (failed, _moved, err) = f.bridge.insert_chain_moved(&fork);
    let err = err.expect("expected CanonicalStateUncertain");
    assert!(err.is_canonical_state_uncertain(), "got {err}");
    assert!(!err.quarantines_peer());
    assert_eq!(failed, 0);
    assert_eq!(
        backend.commit_calls.load(Ordering::SeqCst),
        backend.fail_on_call.load(Ordering::SeqCst),
        "the store was written to after the failed rollback"
    );
    assert_eq!(f.bridge.rejected_candidates().len(), 0);
    assert_eq!(*f.fatal_calls.lock(), [told(NOT_STORED, &err)]);
}

/// Starts a publish when the branch is being replaced and goes on once it waits for the end of
/// that.
struct PublishOnDelete {
    chain: Weak<Chain>,
    publisher: Mutex<Option<thread::JoinHandle<Result<(), ChainError>>>>,
}

impl MomentumEventListener for PublishOnDelete {
    fn insert_momentum(&self, _detailed: &DetailedMomentum) {}

    fn delete_momentum(&self, _detailed: &DetailedMomentum) {
        let chain = self.chain.upgrade().expect("chain");
        let pool = chain.account_pool();
        let policy = AdmissionWaitPolicy {
            max_wait: StdDuration::from_secs(60),
            ..AdmissionWaitPolicy::default()
        };
        let publisher = thread::spawn(move || {
            chain.admit_account_block(policy, |_| panic!("checked against an unknown state"))
        });
        while pool.admissions_waiting_on_reorg() == 0 {
            assert!(!publisher.is_finished(), "did not wait for the reorg");
            thread::yield_now();
        }
        *self.publisher.lock() = Some(publisher);
    }
}

/// Nothing is admitted any more by the time the node is told to stop, and a publish that waits for
/// the reorg to end is told so (go-zenon-v1 `AccountPool.FailReorgWindow`).
#[test]
fn insert_chain_halts_admission_before_fatal_on_canonical_state_uncertain() {
    let (f, backend) = BridgeFixture::with_fault_store();
    f.insert_momentums_to(3, 10);
    f.chain.drain_storage().unwrap();
    let fork = fork_that_ends_uncertain(&f, &backend);
    let listener = Arc::new(PublishOnDelete {
        chain: Arc::downgrade(&f.chain),
        publisher: Mutex::new(None),
    });
    f.chain
        .register(Arc::clone(&listener) as Arc<dyn MomentumEventListener>);

    let err = f.bridge.insert_chain(&fork).1.expect("uncertain state");
    assert!(err.is_canonical_state_uncertain(), "got {err}");
    assert_eq!(*f.fatal_calls.lock(), [told(NOT_STORED, &err)]);
    let publisher = listener.publisher.lock().take().expect("a branch replaced");
    let published = publisher.join().expect("publisher");
    assert!(
        matches!(published, Err(ChainError::AdmissionHalted(_))),
        "got {published:?}"
    );
}

/// go-zenon-v1 joins the errors behind `ErrCanonicalStateUncertain`.
fn starts_as_uncertain(cause: &str) -> bool {
    cause.starts_with("chain: canonical state uncertain after failed rollback\n")
}

fn halt(f: &BridgeFixture) {
    let insert = f.chain.acquire_insert("a failed import");
    f.chain
        .halt(&insert, &ChainError::Other("half a rollback".into()));
}

/// Nor is anything else imported, also if it has no blocks for the pool to refuse. No peer is
/// held responsible for what looks wrong on such a chain.
#[test]
fn nothing_is_imported_into_a_halted_chain() {
    let extension = build_fork_branch(3, 4, 10, 10);
    let mut forged = (*extension[0]).clone();
    forged.momentum.signature[0] ^= 1;
    let imports = [
        ("an empty momentum", extension, true),
        ("an empty side chain", build_fork_branch(2, 4, 10, 13), true),
        ("a forged momentum", vec![Arc::new(forged)], false),
    ];
    for (what, batch, valid) in imports {
        let f = BridgeFixture::new();
        f.insert_momentums_to(3, 10);
        f.clock.set_unix(f.clock.now_unix() + 1_000);
        let before = f.snapshot_hashes();
        halt(&f);

        let (_, moved, err) = f.bridge.insert_chain_moved(&batch);
        let err = err.unwrap_or_else(|| panic!("{what} was imported"));
        assert!(err.is_canonical_state_uncertain(), "{what}: {err}");
        assert_eq!(
            err.to_string(),
            "chain: canonical state uncertain after failed rollback\nhalf a rollback"
        );
        assert!(!moved, "{what}");
        assert_eq!(f.snapshot_hashes(), before, "{what}");
        assert_eq!(f.delete_calls(), 0, "{what}");
        assert_eq!(f.bridge.rejected_candidates().len(), 0, "{what}");
        let origin: Arc<str> = Arc::from("origin");
        let attribution = BatchAttribution {
            deliverers: vec![Arc::clone(&origin); batch.len()],
            session: origin,
        };
        assert_eq!(attribution.culprit(&batch, 0, &err), None, "{what}: {err}");

        // The chain is all that is wrong with it.
        let healthy = BridgeFixture::new();
        healthy.insert_momentums_to(3, 10);
        healthy.clock.set_unix(healthy.clock.now_unix() + 1_000);
        assert_eq!(healthy.bridge.insert_chain_moved(&batch).1, valid, "{what}");
    }
}

/// The part of a node that makes momentums, with the one peer that gets them.
fn new_producer(f: &BridgeFixture) -> (Arc<ProtocolManager>, Arc<Peer>, BroadcasterImpl) {
    let pm = ProtocolManager::new(1, 1, Arc::new(f.bridge.clone()));
    let peer = new_stub_peer(1);
    pm.peers.register(Arc::clone(&peer)).expect("register");
    let broadcaster = new_broadcaster_with_fatal(
        Arc::clone(&f.chain),
        Arc::clone(&pm),
        Arc::clone(&f.bridge.fatal),
    );
    (pm, peer, broadcaster)
}

/// A producer builds once it has the insert lock. If the import it waited for failed for good, it
/// signs nothing, and the node is told to stop.
#[tokio::test]
async fn a_producer_that_waited_writes_nothing_on_a_halted_chain() {
    for halted in [true, false] {
        let f = BridgeFixture::new();
        f.insert_momentums_to(3, 10);
        let own = (*build_fork_branch(3, 4, 10, 10)[0]).clone();
        let id = own.momentum.identifier();
        let (pm, peer, broadcaster) = new_producer(&f);

        let insert = f.chain.acquire_insert("an import");
        let (imported, built) = (AtomicBool::new(false), AtomicBool::new(false));
        thread::scope(|scope| {
            scope.spawn(|| {
                broadcaster.create_momentum(&|_| {
                    assert!(imported.load(Ordering::SeqCst), "built too early");
                    built.store(true, Ordering::SeqCst);
                    let transaction = MomentumTransaction::new(own.momentum.clone(), Patch::new());
                    Some((transaction, own.clone()))
                });
            });
            if halted {
                f.chain
                    .halt(&insert, &ChainError::Other("half a rollback".into()));
            }
            thread::sleep(StdDuration::from_millis(50));
            imported.store(true, Ordering::SeqCst);
            drop(insert);
        });
        assert_eq!(built.load(Ordering::SeqCst), !halted, "built");
        assert_eq!(f.snapshot_hashes().contains(&id), !halted);
        assert_eq!(peer.knows_block(&id.hash), !halted, "sent out");
        assert_eq!(f.fatal_calls.lock().len(), usize::from(halted));
        pm.stop().await;
    }
}

/// Stops the chain once the momentum with this hash is in it.
struct StopOnInsert(Weak<Chain>, Hash);

impl MomentumEventListener for StopOnInsert {
    fn insert_momentum(&self, detailed: &DetailedMomentum) {
        if detailed.momentum.hash == self.1 {
            self.0.upgrade().expect("chain").stop().expect("stop");
        }
    }

    fn delete_momentum(&self, _detailed: &DetailedMomentum) {}
}

/// An own momentum only goes out once it is stored for good. If that fails after it got into the
/// chain, nothing is built on it and the node is told to stop, unless it stops already.
#[tokio::test]
async fn an_own_momentum_that_can_not_be_stored_stops_the_node() {
    for (case, sent, fatals) in [
        ("stored", true, 0),
        ("a drain that fails", false, 1),
        ("a cache at another momentum", false, 1),
        ("a node that stops", false, 0),
    ] {
        let (f, backend) = BridgeFixture::with_fault_store();
        f.insert_momentums_to(3, 10);
        f.chain.drain_storage().unwrap();
        let branch = build_fork_branch(3, 5, 10, 10);
        let own = branch[0].momentum.clone();
        let mut detailed = (*branch[0]).clone();
        let listener = Arc::new(StopOnInsert(Arc::downgrade(&f.chain), own.hash));
        match case {
            "a drain that fails" => backend.arm_fail_after(0, "injected disk failure"),
            "a cache at another momentum" => detailed = (*branch[1]).clone(),
            "a node that stops" => f.chain.register(listener),
            _ => {}
        }
        let (pm, peer, broadcaster) = new_producer(&f);
        f.reset_listener_counts();
        let ((), logs) = SaveLogs::of(|| {
            broadcaster.create_momentum(&|_| {
                let transaction = MomentumTransaction::new(own.clone(), Patch::new());
                Some((transaction, detailed.clone()))
            });
        });

        let inserted = f.listener.insert_calls.load(Ordering::SeqCst);
        assert_eq!(inserted, 1, "{case}");
        let known = peer.knows_block(&detailed.momentum.hash);
        assert_eq!(known, sent, "{case}: sent out");
        let fatal_calls = f.fatal_calls.lock().clone();
        assert_eq!(fatal_calls.len(), fatals, "{case}");
        let line = logs
            .lines()
            .find(|line| line.contains("failed to store own momentum"));
        assert_eq!(line.is_some(), !sent, "{case}: {logs}");
        let halted = f.chain.check_not_halted().err().map(|err| err.to_string());
        assert_eq!(halted.is_some(), fatals == 1, "{case}: halted");
        if let Some(cause) = halted {
            assert!(starts_as_uncertain(&cause), "{case}: {cause}");
            let msg = if case == "a drain that fails" {
                assert!(cause.contains("injected disk failure"), "{cause}");
                NOT_STORED
            } else {
                UNKNOWN_STATE
            };
            assert_eq!(fatal_calls, [told(msg, &cause)], "{case}");
            assert!(line.unwrap().contains(&go_quote(&cause)), "{case}: {logs}");
        }
        pm.stop().await;
    }
}

/// Notices for the pool of the chain that its store has ended, which the chain itself has yet to
/// find out.
struct NoticeOnInsert(Weak<Chain>);

impl MomentumEventListener for NoticeOnInsert {
    fn insert_momentum(&self, _detailed: &DetailedMomentum) {
        let _ = self.0.upgrade().expect("chain").momentum_pool().drain();
    }

    fn delete_momentum(&self, _detailed: &DetailedMomentum) {}
}

/// Lets the next write of a store fail once the momentum with this hash is taken back.
struct FailAfterDelete(Arc<FaultBackend>, Hash);

impl MomentumEventListener for FailAfterDelete {
    fn insert_momentum(&self, _detailed: &DetailedMomentum) {}

    fn delete_momentum(&self, detailed: &DetailedMomentum) {
        if detailed.momentum.hash == self.1 {
            self.0.arm_fail_after(0, "injected disk failure");
        }
    }
}

fn elections_of(f: &BridgeFixture) -> Arc<ConsensusImpl> {
    ConsensusImpl::from_chain_with_params(Arc::clone(&f.chain), Arc::clone(f.chain.params()))
}

/// A momentum gets into the chain before it is on disk. If it can't be written, all that this node
/// has from then on is lost with it. So whoever finds out tells the node to stop: the import of a
/// later momentum, the end of a sync, the pillar, the consensus, or the end of the node. It is told
/// once, whoever comes to find it out later, and everybody hears the same.
#[tokio::test(start_paused = true)]
async fn an_imported_momentum_that_can_not_be_stored_stops_the_node() {
    let branch = build_fork_branch(3, 6, 10, 10);
    let next_period = build_fork_branch(3, 6, 10, 400);
    let side_chain = build_fork_branch(3, 6, 10, 13);
    let refused_side_chain = {
        let mut refused = side_chain[2].momentum.clone();
        refused.changes_hash = Hash::new(&[0xbe, 0xef]);
        refused.hash = refused.compute_hash();
        refused.signature = USER1.sign(refused.hash.bytes()).to_vec();
        let refused = Arc::new(DetailedMomentum::new(refused, Vec::new()));
        [&side_chain[..2], &[refused]].concat()
    };
    for finder in [
        "import",
        "rollback",
        "side chain",
        "restore of a branch",
        "election",
        "election of a side chain",
        "point",
        "drain",
        "idle drain",
        "pillar",
        "stop of the protocol",
        "stop of the chain",
    ] {
        let (mut f, backend) = BridgeFixture::with_fault_store();
        f.insert_momentums_to(3, 10);
        f.chain.drain_storage().unwrap();
        f.clock
            .set_unix((next_period[2].momentum.timestamp_unix + 100) as i64);
        let elections = elections_of(&f);
        let pm = ProtocolManager::new_with_clock_and_fatal(
            1,
            1,
            Arc::new(f.bridge.clone()),
            f.stepped.now_fn(),
            Arc::clone(&f.bridge.fatal),
            None,
        );
        let imported = if matches!(finder, "side chain" | "restore of a branch") {
            // The branch that goes first: the one that is replaced, or the one that replaced it.
            let gone = match finder {
                "side chain" => &branch,
                _ => &refused_side_chain,
            };
            let first = gone[0].momentum.hash;
            assert!(f.bridge.insert_chain(&branch[..2]).1.is_none());
            f.chain.drain_storage().unwrap();
            f.chain
                .register(Arc::new(FailAfterDelete(Arc::clone(&backend), first)));
            None
        } else if finder == "point" {
            backend.arm_fail_after(0, "injected disk failure");
            f.chain
                .register(Arc::new(NoticeOnInsert(Arc::downgrade(&f.chain))));
            elections.start().unwrap();
            None
        } else {
            backend.arm_fail_after(0, "injected disk failure");
            Some(f.bridge.insert_chain(&branch[..1]))
        };
        if let Some((_, err)) = imported {
            assert!(err.is_none(), "{finder}: {err:?}");
        }
        assert_eq!(f.fatal_calls.lock().len(), 0, "{finder}: too early");

        // An error of an import is about this node, not about whoever sent the momentums.
        let origin: Arc<str> = Arc::from("origin");
        let refuse = |bridge: &ChainBridgeImpl, batch: &[Arc<DetailedMomentum>]| {
            let ((index, err), logs) = SaveLogs::of(|| bridge.insert_chain(batch));
            let err = err.unwrap_or_else(|| panic!("{finder}: imported"));
            // Nobody tries to put a branch back on a chain that is lost.
            let restores = logs.contains("restoring original branch");
            assert!(!restores || finder == "restore of a branch", "{logs}");
            let attribution = BatchAttribution {
                deliverers: vec![Arc::clone(&origin); batch.len()],
                session: Arc::clone(&origin),
            };
            assert_eq!(attribution.culprit(batch, index, &err), None, "{finder}");
            assert_eq!(bridge.rejected_candidates().len(), 0, "{finder}");
            err.to_string()
        };
        let said = match finder {
            "import" => Some(refuse(&f.bridge, &branch[1..])),
            "rollback" | "side chain" => Some(refuse(&f.bridge, &side_chain)),
            "restore of a branch" => Some(refuse(&f.bridge, &refused_side_chain)),
            "election" | "election of a side chain" => {
                f.chain.momentum_pool().drain().unwrap_err();
                f.bridge.consensus = elections;
                let is_side_chain = finder != "election";
                let batch = if is_side_chain { &side_chain } else { &branch };
                Some(refuse(&f.bridge, batch))
            }
            "point" => {
                // The momentum itself is in the chain by then.
                assert!(f.bridge.insert_chain(&next_period[..1]).1.is_none());
                None
            }
            "drain" => {
                assert!(!pm.drain_storage().await);
                None
            }
            "idle drain" => {
                pm.start();
                tokio::time::sleep(StdDuration::from_secs(60)).await;
                None
            }
            "pillar" => {
                let broadcaster = new_broadcaster_with_fatal(
                    Arc::clone(&f.chain),
                    Arc::clone(&pm),
                    Arc::clone(&f.bridge.fatal),
                );
                let own = (*branch[1]).clone();
                broadcaster.create_momentum(&|_| {
                    let transaction = MomentumTransaction::new(own.momentum.clone(), Patch::new());
                    Some((transaction, own.clone()))
                });
                None
            }
            "stop of the protocol" => {
                pm.stop().await;
                None
            }
            _ => Some(f.chain.stop().expect_err("not stored").to_string()),
        };

        let fatals = f.fatal_calls.lock().clone();
        assert_eq!(fatals.len(), 1, "{finder}: {fatals:?}");
        let cause = fatals[0].1.clone();
        assert_eq!(fatals[0], told(NOT_STORED, &cause), "{finder}");
        assert_eq!(
            cause,
            "chain: canonical state uncertain after failed rollback\n\
             stage-5 flush failed: store i/o failure: injected disk failure",
            "{finder}"
        );
        assert_eq!(said.unwrap_or_else(|| cause.clone()), cause, "{finder}");
        let halted = f.chain.check_not_halted().unwrap_err();
        assert_eq!(halted.to_string(), cause, "{finder}");

        // Nobody finds another cause later, or tells the node again.
        if finder != "stop of the chain" {
            assert_eq!(refuse(&f.bridge, &branch[1..]), cause, "{finder}");
            assert_eq!(refuse(&f.bridge, &side_chain), cause, "{finder}");
        }
        assert!(!pm.drain_storage().await, "{finder}");
        for refused in [
            f.chain.put_consensus(b"key", b"value"),
            f.chain.stop(),
            f.chain.stop(),
        ] {
            assert_eq!(refused.unwrap_err().to_string(), cause, "{finder}");
        }
        pm.stop().await;
        assert_eq!(f.fatal_calls.lock().len(), 1, "{finder}: told again");
        let commits = backend.commit_calls.load(Ordering::SeqCst);
        assert_eq!(
            commits,
            backend.fail_on_call.load(Ordering::SeqCst),
            "{finder}: written on top"
        );
    }
}

/// Lets a write of `f` fail in the background. Its pool knows, but nobody told the chain.
fn lose_a_write(f: &BridgeFixture, backend: &FaultBackend) {
    backend.arm_fail_after(0, "injected disk failure");
    let pool = f.chain.momentum_pool();
    pool.put_consensus(b"key", b"value").unwrap();
    pool.drain().unwrap_err();
}

/// The failed write is the cause then, not what else goes wrong on such a chain. A spork that this
/// node does not know is told as well, whichever of the two comes first.
#[test]
fn a_failed_write_is_the_cause_whatever_fails_next() {
    let disk = "stage-5 flush failed: store i/o failure: injected disk failure";
    for next in [
        "a rollback",
        "the cache",
        "a halt",
        "a spork",
        "a spork before",
    ] {
        let (f, backend) = BridgeFixture::with_fault_store();
        let batch = batch_past_height_two(&f, unimplemented_spork_patch(3));
        let insert = |what| f.chain.acquire_insert(what);
        if next != "a spork before" {
            lose_a_write(&f, &backend);
        }
        let said = match next {
            "a rollback" => {
                let nowhere = HashHeight::new(Hash::ZERO, 99);
                let refused = f.chain.rollback_to(&insert(next), nowhere);
                refused.unwrap_err().to_string()
            }
            "the cache" => {
                f.chain.chain_cache().stop();
                f.bridge.insert_chain(&batch).1.unwrap().to_string()
            }
            "a halt" => {
                let cause = ChainError::Other("half a rollback".into());
                f.chain.halt(&insert(next), &cause).to_string()
            }
            _ => {
                let err = f.bridge.insert_chain(&batch).1.expect("a spork");
                assert!(err.is_unimplemented_spork(), "{next}: {err}");
                if next == "a spork before" {
                    f.chain.check_not_halted().unwrap();
                    lose_a_write(&f, &backend);
                    f.chain.drain_storage().unwrap_err();
                }
                f.chain.check_not_halted().unwrap_err().to_string()
            }
        };
        assert!(starts_as_uncertain(&said), "{next}: {said}");
        assert!(said.ends_with(disk), "{next}: {said}");
        let mut fatals = f.fatal_calls.lock().clone();
        if next.starts_with("a spork") {
            let first = next == "a spork before";
            let spork = fatals.remove(usize::from(!first));
            assert_eq!(spork.0, UNIMPLEMENTED_SPORK_MSG, "{next}");
        }
        assert_eq!(fatals, [told(NOT_STORED, &said)], "{next}");
    }
}

/// The idle drain takes no insert lock, so it can find out at the same time as an import.
#[test]
fn two_that_find_a_failed_write_at_once_tell_the_node_once() {
    let branch = build_fork_branch(3, 5, 10, 10);
    for _ in 0..16 {
        let (f, backend) = BridgeFixture::with_fault_store();
        f.insert_momentums_to(3, 10);
        f.chain.drain_storage().unwrap();
        f.clock
            .set_unix((branch[1].momentum.timestamp_unix + 100) as i64);
        lose_a_write(&f, &backend);
        let at_once = Barrier::new(3);
        let said = thread::scope(|scope| {
            let drains = [(); 2].map(|()| {
                scope.spawn(|| {
                    at_once.wait();
                    f.chain.drain_storage().unwrap_err().to_string()
                })
            });
            at_once.wait();
            let import = f.bridge.insert_chain(&branch).1.expect("imported");
            let mut said = vec![import.to_string()];
            said.extend(drains.map(|drain| drain.join().unwrap()));
            said
        });
        let fatals = f.fatal_calls.lock().clone();
        assert_eq!(fatals, [told(NOT_STORED, &said[0])]);
        assert!(said.iter().all(|text| *text == said[0]), "{said:?}");
    }
}

/// Neither is a failure: momentums that are not on disk yet when the node stops, nor a sync that
/// the stop cuts off.
#[tokio::test]
async fn a_node_that_stops_is_not_told_to() {
    let branch = build_fork_branch(1, 40, 10, 10);
    let f = BridgeFixture::new();
    f.clock
        .set_unix((branch[38].momentum.timestamp_unix + 100) as i64);
    let pm = ProtocolManager::new(1, 1, Arc::new(f.bridge.clone()));
    pm.start();
    let (bridge, importing) = (f.bridge.clone(), AtomicBool::new(false));
    thread::scope(|scope| {
        let imports = scope.spawn(|| {
            branch.iter().find_map(|momentum| {
                let err = bridge.insert_chain(std::slice::from_ref(momentum)).1;
                importing.store(true, Ordering::SeqCst);
                err
            })
        });
        while !importing.load(Ordering::SeqCst) {
            thread::yield_now();
        }
        f.chain.stop().expect("the staged momentums are stored");
        let cut_off = imports.join().unwrap();
        assert!(cut_off.is_none_or(|err| !err.is_canonical_state_uncertain()));
    });
    pm.stop().await;
    assert_eq!(*f.fatal_calls.lock(), []);
}

/// A momentum enforcing a spork this node does not implement stops the node. The momentum is
/// valid, so it is neither remembered as rejected nor held against anyone.
#[test]
fn insert_chain_calls_fatal_on_unimplemented_active_spork() {
    let (f, _backend) = BridgeFixture::with_fault_store();
    let batch = batch_past_height_two(&f, unimplemented_spork_patch(3));

    let (_idx, moved, err) = f.bridge.insert_chain_moved(&batch);
    let err = err.expect("expected UnimplementedSporks");
    assert!(err.is_unimplemented_spork(), "got {err}");
    assert!(!err.quarantines_peer());
    assert!(!moved);
    assert_eq!(f.bridge.rejected_candidates().len(), 0);
    let fatals = f.fatal_calls.lock();
    assert_eq!(fatals.len(), 1, "the node must stop");
    assert!(fatals[0].0.contains("unimplemented spork"));
}

/// As in go-zenon-v1 `importBatch`, the own branch is back when the node is told to stop.
#[test]
fn insert_chain_restores_the_own_branch_before_an_unimplemented_spork_stops_the_node() {
    let mut f = BridgeFixture::new();
    let own = batch_past_height_two(&f, unimplemented_spork_patch(4));
    assert!(f.bridge.insert_chain(&own).1.is_none());
    let before = f.snapshot_hashes();
    f.reset_listener_counts();

    let mut previous = f.momentum_at(2);
    let fork: Vec<_> = (3..=4)
        .map(|height| {
            let mut m = Momentum {
                version: 1,
                chain_identifier: previous.chain_identifier,
                previous_hash: previous.hash,
                height,
                timestamp_unix: previous.timestamp_unix + 13,
                changes_hash: Patch::new().hash(),
                ..Momentum::default()
            };
            m.hash = m.compute_hash();
            m.signature = USER1.sign(m.hash.bytes()).to_vec();
            m.public_key = USER1.public.to_vec();
            previous = m.clone();
            Arc::new(DetailedMomentum::new(m, Vec::new()))
        })
        .collect();
    f.clock.set_unix((previous.timestamp_unix + 100) as i64);

    let at_fatal = Arc::new(Mutex::new(Vec::new()));
    let (chain, seen) = (Arc::downgrade(&f.chain), Arc::clone(&at_fatal));
    f.bridge.fatal = Arc::new(move |_: &str, _: &ProtocolError| {
        let store = chain.upgrade().unwrap().get_frontier_momentum_store();
        seen.lock().push(store.unwrap().identifier().unwrap());
    });
    let (index, err) = f.bridge.insert_chain(&fork);
    let err = err.expect("height 4 enforces the spork");
    assert!(err.is_unimplemented_spork(), "got {err}");
    assert_eq!(index, 1);
    assert_eq!(f.delete_calls(), 2, "the own branch and then the other one");
    assert_eq!(f.snapshot_hashes(), before);
    assert_eq!(*at_fatal.lock(), [own[0].momentum.identifier()]);
}

/// End-to-end live pipeline test: verifies `ProtocolManager::import_from_download` executes
/// Stage-3 `PrefetchPool` -> Stage-2 `PreverifyPool` -> Stage-4 `ChainBridgeImpl::insert_preverified_chain`
/// -> Stage-5 `drain_storage()` on a real concrete `Chain`.
#[tokio::test]
async fn protocol_manager_download_path_runs_live_stages_2_to_5() {
    let f = BridgeFixture::new();
    let branch = build_fork_branch(1, 5, 10, 10);
    f.clock
        .set_unix((branch.last().unwrap().momentum.timestamp_unix + 100) as i64);

    let pm = ProtocolManager::new(1, 1, Arc::new(f.bridge.clone()));
    let origin: Arc<str> = Arc::from("origin");
    let attribution = BatchAttribution {
        session: Arc::clone(&origin),
        deliverers: vec![origin; branch.len()],
    };
    let outcome = pm.import_from_download(&attribution, &branch);
    assert!(outcome.imported);
    let failure = outcome.failure;
    assert!(
        failure.is_none(),
        "live download pipeline failed: {failure:?}"
    );
    assert_eq!(f.bridge.current_block().unwrap().height, 5);
    // Stage-2 PreverifyPool must have been initialized and exercised on the live path!
    assert!(
        pm.preverify_pool.lock().is_some(),
        "ProtocolManager must exercise live Stage-2 PreverifyPool"
    );
    // Stage-3 PrefetchPool must have been initialized on ChainBridgeImpl!
    assert!(
        f.bridge.prefetch.get().is_some(),
        "ChainBridgeImpl must exercise live Stage-3 PrefetchPool"
    );
    pm.stop().await;
    // Stage-2 pool shut down cleanly and Stage-5 storage drained durably!
    assert!(pm.preverify_pool.lock().is_none());
    assert_eq!(f.chain.momentum_pool().frontier_view().frontier().height, 5);
}
