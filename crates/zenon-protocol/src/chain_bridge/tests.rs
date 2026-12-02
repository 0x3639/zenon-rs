use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration as StdDuration, SystemTime};

use num_bigint::BigInt;
use parking_lot::Mutex;
use tempfile::TempDir;
use zenon_chain::cache::storage::new_cache_db_manager;
use zenon_chain::store::{Account, Cache, Genesis, Momentum as MomentumStore};
use zenon_chain::{
    new_chain_with_params, AccountPool, Chain, ChainCache, ChainDb, ChainError, InsertGuard,
    MomentumEventListener, MomentumEventManager, MomentumPool, RemovedMomentum,
    UncommittedSnapshot,
};
use zenon_common::db::{new_mem_db, new_mem_db_manager, Patch};
use zenon_common::params::{ProtocolParams, DEFAULT_MAX_ACCOUNT_BLOCKS_IN_MOMENTUM};
use zenon_common::ticker::{FixedTicker, Ticker};
use zenon_common::time::{Clock, MockClock};
use zenon_common::types::{
    Address, Hash, HashHeight, PillarDelegationDetail, PLASMA_CONTRACT, ZNN_TOKEN_STANDARD,
};
use zenon_consensus::{
    Consensus, ConsensusError, ConsensusVerifier, EpochStats, EventListener, EventManager,
    PillarReader,
};
use zenon_genesis::mock::{embedded_genesis, USER1, USER2};
use zenon_genesis::new_genesis_with_params;
use zenon_nom::{
    new_momentum_content, AccountBlock, AccountBlockTransaction, DetailedMomentum, Momentum,
    MomentumContent, MomentumTransaction, BLOCK_TYPE_USER_SEND,
};
use zenon_vm::verifier::{
    new_verifier_with_params, CanonicalBasePlasmaFunc, Verifier, VerifierError,
};
use zenon_vm::{canonical_base_plasma_with_params, new_supervisor_with_params, SignFunc};

use super::*;
use crate::clock::SteppedClock;
use crate::error::Sentinel;

// ---------------------------------------------------------------------------
// Test doubles: AcceptAllConsensus, WrapperChain, RecordingFatalHandler
// ---------------------------------------------------------------------------

struct NoopPillarReader;

impl PillarReader for NoopPillarReader {
    fn get_pillar_weights(&self) -> Result<HashMap<String, BigInt>, ConsensusError> {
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

struct AcceptAllConsensus;

impl ConsensusVerifier for AcceptAllConsensus {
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

impl EventManager for AcceptAllConsensus {
    fn register(&self, _callback: Arc<dyn EventListener>) {}
    fn unregister(&self, _callback: &Arc<dyn EventListener>) {}
}

impl Consensus for AcceptAllConsensus {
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

    fn frontier_pillar_reader(&self) -> Arc<dyn PillarReader> {
        Arc::new(NoopPillarReader)
    }

    fn fixed_pillar_reader(&self, _identifier: HashHeight) -> Arc<dyn PillarReader> {
        Arc::new(NoopPillarReader)
    }

    fn fixed_pillar_reader_for_store(
        &self,
        _momentum_store: Option<Arc<dyn MomentumStore>>,
    ) -> Arc<dyn PillarReader> {
        Arc::new(NoopPillarReader)
    }
}

#[derive(Default)]
struct ChainHooks {
    rollback_err: Option<String>,
    cache_rollback_err: Option<String>,
    add_momentum_err: Option<ChainErrorKind>,
    update_cache_err: Option<String>,
    rollback_calls: usize,
    cache_rollback_calls: usize,
    update_cache_calls: usize,
    add_momentum_calls: usize,
    call_order: Vec<&'static str>,
}

#[derive(Clone)]
enum ChainErrorKind {
    Other(String),
    Uncertain,
}

impl ChainErrorKind {
    fn to_err(&self) -> ChainError {
        match self {
            Self::Other(msg) => ChainError::Other(msg.clone()),
            Self::Uncertain => ChainError::CanonicalStateUncertain {
                cause: Box::new(ChainError::Other("commit failed".into())),
                rollback_err: Box::new(ChainError::Other("undo failed".into())),
            },
        }
    }
}

/// Delegating `Chain` wrapper for counting rollbacks and injecting errors.
struct WrapperChain {
    inner: Arc<dyn Chain>,
    hooks: Mutex<ChainHooks>,
}

impl WrapperChain {
    fn new(inner: Arc<dyn Chain>) -> Arc<Self> {
        Arc::new(Self {
            inner,
            hooks: Mutex::new(ChainHooks::default()),
        })
    }

    fn rollback_calls(&self) -> usize {
        self.hooks.lock().rollback_calls
    }

    fn cache_rollback_calls(&self) -> usize {
        self.hooks.lock().cache_rollback_calls
    }

    fn call_order(&self) -> Vec<&'static str> {
        self.hooks.lock().call_order.clone()
    }
}

impl Genesis for WrapperChain {
    fn chain_identifier(&self) -> u64 {
        self.inner.chain_identifier()
    }
    fn is_genesis_momentum(&self, hash: Hash) -> bool {
        self.inner.is_genesis_momentum(hash)
    }
    fn get_genesis_momentum(&self) -> Momentum {
        self.inner.get_genesis_momentum()
    }
    fn get_genesis_transaction(&self) -> MomentumTransaction {
        self.inner.get_genesis_transaction()
    }
    fn get_spork_address(&self) -> Option<Address> {
        self.inner.get_spork_address()
    }
}

impl AccountPool for WrapperChain {
    fn add_account_block_transaction(
        &self,
        insert_guard: &InsertGuard<'_>,
        transaction: AccountBlockTransaction,
    ) -> Result<(), ChainError> {
        self.inner
            .add_account_block_transaction(insert_guard, transaction)
    }
    fn force_add_account_block_transaction(
        &self,
        insert_guard: &InsertGuard<'_>,
        transaction: AccountBlockTransaction,
    ) -> Result<(), ChainError> {
        self.inner
            .force_add_account_block_transaction(insert_guard, transaction)
    }
    fn get_patch(&self, address: Address, identifier: HashHeight) -> Option<Patch> {
        self.inner.get_patch(address, identifier)
    }
    fn get_account_store(
        &self,
        address: Address,
        identifier: HashHeight,
    ) -> Option<Arc<dyn Account>> {
        self.inner.get_account_store(address, identifier)
    }
    fn get_frontier_account_store(&self, address: Address) -> Arc<dyn Account> {
        self.inner.get_frontier_account_store(address)
    }
    fn get_new_momentum_content(&self) -> Vec<AccountBlock> {
        self.inner.get_new_momentum_content()
    }
    fn get_all_uncommitted_account_blocks(&self) -> Vec<AccountBlock> {
        self.inner.get_all_uncommitted_account_blocks()
    }
    fn get_uncommitted_account_blocks_by_address(&self, address: Address) -> Vec<AccountBlock> {
        self.inner
            .get_uncommitted_account_blocks_by_address(address)
    }
    fn snapshot_uncommitted(
        &self,
        insert_guard: &InsertGuard<'_>,
        addresses: &[Address],
    ) -> UncommittedSnapshot {
        self.inner.snapshot_uncommitted(insert_guard, addresses)
    }
    fn restore_uncommitted(
        &self,
        insert_guard: &InsertGuard<'_>,
        snapshot: Option<UncommittedSnapshot>,
    ) -> Result<(), ChainError> {
        self.inner.restore_uncommitted(insert_guard, snapshot)
    }
}

impl MomentumPool for WrapperChain {
    fn capture_branch_above(
        &self,
        insert_guard: &InsertGuard<'_>,
        identifier: HashHeight,
    ) -> Result<Vec<RemovedMomentum>, ChainError> {
        self.inner.capture_branch_above(insert_guard, identifier)
    }

    fn add_momentum_transaction(
        &self,
        insert_guard: &InsertGuard<'_>,
        transaction: MomentumTransaction,
    ) -> Result<(), ChainError> {
        let injected = {
            let mut h = self.hooks.lock();
            h.add_momentum_calls += 1;
            h.call_order.push("add_momentum_transaction");
            h.add_momentum_err.clone()
        };
        if let Some(kind) = injected {
            return Err(kind.to_err());
        }
        self.inner
            .add_momentum_transaction(insert_guard, transaction)
    }

    fn rollback_to(
        &self,
        insert_guard: &InsertGuard<'_>,
        identifier: HashHeight,
    ) -> Result<(), ChainError> {
        let injected = {
            let mut h = self.hooks.lock();
            h.rollback_calls += 1;
            h.call_order.push("rollback_to");
            h.rollback_err.clone()
        };
        if let Some(msg) = injected {
            return Err(ChainError::Other(msg));
        }
        self.inner.rollback_to(insert_guard, identifier)
    }

    fn get_frontier_momentum_store(&self) -> Option<Arc<dyn MomentumStore>> {
        self.inner.get_frontier_momentum_store()
    }

    fn get_momentum_store(&self, identifier: HashHeight) -> Option<Arc<dyn MomentumStore>> {
        self.inner.get_momentum_store(identifier)
    }
}

impl MomentumEventManager for WrapperChain {
    fn register(&self, listener: Arc<dyn MomentumEventListener>) {
        self.inner.register(listener);
    }
    fn unregister(&self, listener: &Arc<dyn MomentumEventListener>) {
        self.inner.unregister(listener);
    }
}

impl ChainCache for WrapperChain {
    fn update_cache(
        &self,
        insert_guard: &InsertGuard<'_>,
        detailed: &DetailedMomentum,
        changes: Option<&Patch>,
    ) -> Result<(), ChainError> {
        let injected = {
            let mut h = self.hooks.lock();
            h.update_cache_calls += 1;
            h.call_order.push("update_cache");
            h.update_cache_err.clone()
        };
        if let Some(msg) = injected {
            return Err(ChainError::Other(msg));
        }
        self.inner.update_cache(insert_guard, detailed, changes)
    }

    fn rollback_cache_to(
        &self,
        insert_guard: &InsertGuard<'_>,
        identifier: HashHeight,
    ) -> Result<(), ChainError> {
        let injected = {
            let mut h = self.hooks.lock();
            h.cache_rollback_calls += 1;
            h.call_order.push("rollback_cache_to");
            h.cache_rollback_err.clone()
        };
        if let Some(msg) = injected {
            return Err(ChainError::Other(msg));
        }
        self.inner.rollback_cache_to(insert_guard, identifier)
    }

    fn get_cache_store(&self, identifier: HashHeight) -> Option<Arc<dyn Cache>> {
        self.inner.get_cache_store(identifier)
    }

    fn get_frontier_cache_store(&self) -> Option<Arc<dyn Cache>> {
        self.inner.get_frontier_cache_store()
    }
}

impl Chain for WrapperChain {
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

type FatalLog = Arc<Mutex<Vec<(String, String)>>>;

fn recording_fatal() -> (FatalLog, FatalHandler) {
    let calls: FatalLog = Arc::new(Mutex::new(Vec::new()));
    let c = Arc::clone(&calls);
    let handler: FatalHandler = Arc::new(move |msg: &str, err: &Error| {
        c.lock().push((msg.to_string(), err.to_string()));
    });
    (calls, handler)
}

/// Real in-memory chain + fjall cache + verifier + supervisor fixture for
/// chain-bridge tests (no `zenon/mock` dependency).
struct BridgeFixture {
    _dir: TempDir,
    clock: Arc<MockClock>,
    raw_chain: Arc<dyn Chain>,
    wrapper: Arc<WrapperChain>,
    supervisor: Arc<Supervisor>,
    bridge: ChainBridgeImpl,
    fatal_calls: Arc<Mutex<Vec<(String, String)>>>,
}

impl BridgeFixture {
    fn new() -> Self {
        let dir = TempDir::new().expect("tempdir");
        let genesis_cfg = embedded_genesis();
        // Start mock wall-clock well after genesis timestamp so generated momentums
        // are always <= wall clock + 10s.
        let base_unix = genesis_cfg.genesis_timestamp_sec + 10_000;
        let clock = Arc::new(MockClock::from_unix(base_unix as i64));
        let params = Arc::new(
            ProtocolParams::default()
                .with_clock(Arc::clone(&clock) as _)
                .with_spork_address(genesis_cfg.spork_address),
        );

        let genesis = new_genesis_with_params(genesis_cfg, Arc::clone(&params));
        let chain_db = ChainDb::from_mem(new_mem_db_manager(new_mem_db()));
        let cache_mgr =
            new_cache_db_manager(dir.path().join("cache")).expect("open cache db manager");
        let raw_chain: Arc<dyn Chain> =
            new_chain_with_params(chain_db, cache_mgr, Some(genesis), Arc::clone(&params));
        raw_chain.init().expect("chain init");
        raw_chain.start().expect("chain start");

        let wrapper = WrapperChain::new(Arc::clone(&raw_chain));
        let chain_for_bridge: Arc<dyn Chain> = Arc::clone(&wrapper) as Arc<dyn Chain>;
        let consensus: Arc<dyn Consensus> = Arc::new(AcceptAllConsensus);

        let params_for_plasma = Arc::clone(&params);
        let canonical_fn: CanonicalBasePlasmaFunc = Arc::new(move |chain_opt, block| {
            let Some(ch) = chain_opt else {
                return Err(VerifierError::Other("chain missing".into()));
            };
            canonical_base_plasma_with_params(ch, block, Arc::clone(&params_for_plasma))
                .map_err(|e| VerifierError::Other(e.to_string()))
        });
        let verifier_impl: Arc<dyn Verifier> = Arc::new(new_verifier_with_params(
            Arc::clone(&chain_for_bridge),
            Some(Arc::clone(&consensus)),
            canonical_fn,
            Arc::clone(&params),
        ));
        let supervisor = Arc::new(new_supervisor_with_params(
            Some(Arc::clone(&chain_for_bridge)),
            Some(Arc::clone(&consensus)),
            Arc::clone(&params),
        ));
        let (fatal_calls, fatal) = recording_fatal();
        let stepped = SteppedClock::new();
        let bridge = new_chain_bridge_with_clock(
            chain_for_bridge,
            consensus as Arc<dyn ConsensusVerifier>,
            verifier_impl,
            Arc::clone(&supervisor),
            fatal,
            stepped.now_fn(),
        );

        Self {
            _dir: dir,
            clock,
            raw_chain,
            wrapper,
            supervisor,
            bridge,
            fatal_calls,
        }
    }

    /// Generates and commits empty momentums on `raw_chain` until frontier
    /// height reaches `target_height`, advancing the timestamp by `step_secs`
    /// per momentum.
    fn insert_momentums_to(&self, target_height: u64, step_secs: u64) {
        let sign_fn: Box<SignFunc> = Box::new(|msg: &[u8]| {
            let sig = USER1.sign(msg);
            Ok((sig.to_vec(), USER1.address, USER1.public.to_vec()))
        });
        loop {
            let frontier = self
                .raw_chain
                .get_frontier_momentum_store()
                .unwrap()
                .get_frontier_momentum()
                .unwrap()
                .unwrap();
            if frontier.height >= target_height {
                break;
            }
            let next_ts = frontier.timestamp_unix + step_secs;
            let now_unix = self.clock.now_unix() as u64;
            if next_ts > now_unix {
                self.clock.set_unix(next_ts as i64);
            }
            let mut m = Momentum {
                version: 1,
                chain_identifier: self.raw_chain.chain_identifier(),
                previous_hash: frontier.hash,
                height: frontier.height + 1,
                timestamp_unix: next_ts,
                ..Momentum::default()
            };
            m.ensure_cache();
            let mut detailed = DetailedMomentum::new(m, Vec::new());
            let insert = self.raw_chain.acquire_insert("test generate momentum");
            let tx = self
                .supervisor
                .generate_momentum(&mut detailed, Some(sign_fn.as_ref()))
                .expect("generate_momentum");
            self.raw_chain
                .update_cache(&insert, &detailed, tx.changes.as_ref())
                .expect("update_cache");
            self.raw_chain
                .add_momentum_transaction(&insert, tx)
                .expect("add_momentum_transaction");
            drop(insert);
        }
    }

    fn momentum_at(&self, height: u64) -> Momentum {
        self.raw_chain
            .get_frontier_momentum_store()
            .unwrap()
            .get_momentum_by_height(height)
            .unwrap()
            .expect("momentum must exist at height")
    }

    fn snapshot_hashes(&self) -> Vec<HashHeight> {
        let store = self.raw_chain.get_frontier_momentum_store().unwrap();
        let top = store.identifier().height;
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
/// (height 5) with different timestamps (`+13s` vs `+10s`), returning the fork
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
    let store = f.raw_chain.get_frontier_momentum_store().unwrap();
    ((fork_base + 1)..=fork_top)
        .map(|h| {
            let m = store.get_momentum_by_height(h).unwrap().unwrap();
            Arc::new(DetailedMomentum::new(m, Vec::new()))
        })
        .collect()
}

fn expect_batch_verdict(err: Option<Error>, text: &str, verdict: &'static Sentinel) {
    let err = err.expect("expected an error");
    assert!(
        err.to_string().contains(text),
        "expected error containing {text:?}, got {err}"
    );
    assert!(
        err.find::<SideChainRejected>().is_none(),
        "batch refusal must not be SideChainRejected: {err}"
    );
    assert!(
        err.find::<BatchRejected>().is_some(),
        "batch refusal must be BatchRejected: {err}"
    );
    assert!(err.is(verdict), "expected verdict {verdict}, got {err}");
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
    f.wrapper.hooks.lock().cache_rollback_err = Some("cache rollback failed".into());

    let insert = f.wrapper.acquire_insert("test");
    let err = f
        .bridge
        .rollback_side_chain(&insert, target)
        .expect_err("expected CanonicalStateUncertain");
    drop(insert);

    assert!(
        err.is_canonical_state_uncertain(),
        "expected CanonicalStateUncertain, got {err}"
    );
    assert_eq!(f.wrapper.rollback_calls(), 1);
    assert_eq!(f.wrapper.cache_rollback_calls(), 1);
}

/// Port of Go `chain_bridge_test.go::TestRollbackSideChainCanonicalFailureSkipsCache`.
#[test]
fn rollback_side_chain_canonical_failure_skips_cache() {
    let f = BridgeFixture::new();
    f.insert_momentums_to(2, 10);
    let target = f.momentum_at(1).identifier();
    f.wrapper.hooks.lock().rollback_err = Some("canonical rollback failed".into());

    let insert = f.wrapper.acquire_insert("test");
    let err = f
        .bridge
        .rollback_side_chain(&insert, target)
        .expect_err("expected canonical rollback failure");
    drop(insert);

    assert!(
        err.to_string().contains("canonical rollback failed"),
        "unexpected error: {err}"
    );
    assert!(!err.is_canonical_state_uncertain());
    assert_eq!(f.wrapper.rollback_calls(), 1);
    assert_eq!(f.wrapper.cache_rollback_calls(), 0);
}

/// Port of Go `chain_bridge_test.go::TestRollbackSideChainSuccess`.
#[test]
fn rollback_side_chain_success() {
    let f = BridgeFixture::new();
    f.insert_momentums_to(2, 10);
    let target = f.momentum_at(1).identifier();

    let insert = f.wrapper.acquire_insert("test");
    f.bridge
        .rollback_side_chain(&insert, target)
        .expect("rollback_side_chain should succeed");
    drop(insert);

    assert_eq!(f.wrapper.rollback_calls(), 1);
    assert_eq!(f.wrapper.cache_rollback_calls(), 1);
}

// ---------------------------------------------------------------------------
// Port of `chain_bridge_preflight_test.go` (2 tests)
// ---------------------------------------------------------------------------

/// Returns `n` distinct user blocks and a momentum whose content lists them,
/// with the blocks in content order (`contentOrderedBlocks`).
fn content_ordered_blocks(n: usize) -> (Momentum, Vec<AccountBlock>) {
    let mut blocks = Vec::with_capacity(n);
    for i in 0..n {
        let mut b = AccountBlock {
            version: 1,
            chain_identifier: 1,
            block_type: BLOCK_TYPE_USER_SEND,
            address: USER1.address,
            to_address: USER2.address,
            height: (i + 1) as u64,
            token_standard: ZNN_TOKEN_STANDARD,
            amount: BigInt::from(1u64),
            ..AccountBlock::default()
        };
        b.hash = b.compute_hash();
        blocks.push(b);
    }
    let content = new_momentum_content(&blocks);
    let by_id: HashMap<HashHeight, AccountBlock> =
        blocks.into_iter().map(|b| (b.identifier(), b)).collect();
    let ordered: Vec<AccountBlock> = content
        .0
        .iter()
        .map(|h| by_id[&h.identifier()].clone())
        .collect();
    let momentum = Momentum {
        version: 1,
        chain_identifier: 1,
        height: 2,
        content,
        ..Momentum::default()
    };
    (momentum, ordered)
}

/// Port of Go `chain_bridge_preflight_test.go::TestValidatePrefetchedBlocks_CountIsTheVerifiersRule`.
#[test]
fn validate_prefetched_blocks_count_is_the_verifiers_rule() {
    let (momentum, blocks) = content_ordered_blocks(DEFAULT_MAX_ACCOUNT_BLOCKS_IN_MOMENTUM + 1);
    validate_prefetched_blocks(&DetailedMomentum::new(momentum, blocks))
        .expect("preflight must not enforce legacy block count cap");
}

/// Port of Go `chain_bridge_preflight_test.go::TestValidatePrefetchedBlocks_StructuralChecksStillApply`.
#[test]
fn validate_prefetched_blocks_structural_checks_still_apply() {
    let (momentum, blocks) = content_ordered_blocks(3);

    let expect_error = |name: &str, detailed: &DetailedMomentum, want: &str| {
        let err = validate_prefetched_blocks(detailed)
            .expect_err(&format!("{name}: expected error containing {want:?}"));
        assert!(
            err.to_string().contains(want),
            "{name}: expected an error containing {want:?}, got {err}"
        );
    };

    expect_error(
        "length mismatch",
        &DetailedMomentum::new(momentum.clone(), blocks[..2].to_vec()),
        "do not match momentum content",
    );

    let mut swapped = blocks.clone();
    swapped.swap(0, 1);
    expect_error(
        "out of content order",
        &DetailedMomentum::new(momentum.clone(), swapped),
        "does not match momentum content header",
    );

    let mut dup_content = momentum.content.0.clone();
    dup_content.push(momentum.content.0[0]);
    let duplicated = Momentum {
        version: 1,
        chain_identifier: 1,
        height: 2,
        content: MomentumContent(dup_content),
        ..Momentum::default()
    };
    let mut dup_blocks = blocks.clone();
    dup_blocks.push(blocks[0].clone());
    expect_error(
        "duplicate header",
        &DetailedMomentum::new(duplicated, dup_blocks),
        "duplicate momentum content header",
    );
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
    // Keep wall-clock ahead of fork timestamps.
    f.clock
        .set_unix((fork.last().unwrap().momentum.timestamp_unix + 100) as i64);

    assert_eq!(36 - FORK_BASE, 31);

    let (_, err) = f.bridge.insert_chain(&fork);
    expect_batch_verdict(err, "Too far", &ERR_BATCH_MISPLACED);
    assert_eq!(f.wrapper.rollback_calls(), 0);
    assert_eq!(f.snapshot_hashes(), original);

    // Service resumes on the stale tip: two more locally produced momentums (depth 33).
    f.insert_momentums_to(38, 10);
    assert_eq!(f.bridge.current_block().height, 38);
    let grown = f.snapshot_hashes();
    let (_, err) = f.bridge.insert_chain(&fork);
    expect_batch_verdict(err, "Too far", &ERR_BATCH_MISPLACED);
    assert_eq!(f.wrapper.rollback_calls(), 0);
    assert_eq!(f.snapshot_hashes(), grown);

    // Recovery control: explicit rollback of canonical chain + cache to height 35
    // (depth 30 above fork base 5) admits the same branch on the same bridge.
    let at35 = f.momentum_at(35);
    let insert = f.raw_chain.acquire_insert("test rollback");
    f.raw_chain
        .rollback_to(&insert, at35.identifier())
        .expect("rollback_to 35");
    f.raw_chain
        .rollback_cache_to(&insert, at35.identifier())
        .expect("rollback_cache_to 35");
    drop(insert);
    assert_eq!(f.bridge.current_block().identifier(), at35.identifier());

    let (_, err) = f.bridge.insert_chain(&fork);
    assert!(err.is_none(), "expected fork to succeed, got {err:?}");
    assert_eq!(f.wrapper.rollback_calls(), 1);
    assert_eq!(
        f.bridge.current_block().identifier(),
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
    assert_eq!(f.wrapper.rollback_calls(), 1);
    assert_eq!(
        f.bridge.current_block().identifier(),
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
    expect_batch_verdict(err, "do not chain", &ERR_BATCH_REJECTED);

    // Now tamper m1's hash so it does not match ComputeHash(): refuseBatch
    // must blame index 0 with VerifierError::MHashInvalid (untyped).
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
    assert_eq!(idx, 0);
    assert!(!moved);
    let err = err.expect("expected hash mismatch");
    assert!(err.find::<BatchRejected>().is_none());
    assert!(err.find::<SideChainRejected>().is_none());
    assert_eq!(
        err.find::<VerifierError>(),
        Some(&VerifierError::MHashInvalid)
    );
}

#[test]
fn insert_chain_moved_reports_frontier_change_and_cache_ordering() {
    let f = BridgeFixture::new();
    let branch = build_fork_branch(1, 3, 10, 10);
    f.clock
        .set_unix((branch.last().unwrap().momentum.timestamp_unix + 100) as i64);

    // Extending from height 1 to 3 moves the frontier and updates cache BEFORE add_momentum.
    let (idx, moved, err) = f.bridge.insert_chain_moved(&branch);
    assert_eq!(idx, 0);
    assert!(moved);
    assert!(err.is_none(), "got {err:?}");
    assert_eq!(
        f.wrapper.call_order(),
        vec![
            "update_cache",
            "add_momentum_transaction",
            "update_cache",
            "add_momentum_transaction",
        ]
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

    // Case 1: AddMomentumTransaction fails with non-uncertain error -> RollbackCacheTo runs,
    // fatal is NOT called.
    f.wrapper.hooks.lock().add_momentum_err = Some(ChainErrorKind::Other("disk full".into()));
    let (idx, moved, err) = f.bridge.insert_chain_moved(&branch);
    assert_eq!(idx, 0);
    assert!(!moved);
    assert!(err.unwrap().to_string().contains("disk full"));
    assert_eq!(f.wrapper.cache_rollback_calls(), 1);
    assert!(f.fatal_calls.lock().is_empty());

    // Case 2: AddMomentumTransaction fails AND RollbackCacheTo fails -> fatal IS called.
    f.wrapper.hooks.lock().cache_rollback_err = Some("cache undo failed".into());
    let (_, _, err) = f.bridge.insert_chain_moved(&branch);
    assert!(err.is_some());
    assert_eq!(f.fatal_calls.lock().len(), 1);
    assert!(f.fatal_calls.lock()[0].0.contains("cache rollback failed"));

    // Case 3: AddMomentumTransaction returns CanonicalStateUncertain -> fatal IS called
    // without attempting RollbackCacheTo.
    f.fatal_calls.lock().clear();
    let prev_cache_rb = f.wrapper.cache_rollback_calls();
    f.wrapper.hooks.lock().cache_rollback_err = None;
    f.wrapper.hooks.lock().add_momentum_err = Some(ChainErrorKind::Uncertain);
    let (_, _, err) = f.bridge.insert_chain_moved(&branch);
    assert!(err.is_some());
    assert_eq!(f.fatal_calls.lock().len(), 1);
    assert!(f.fatal_calls.lock()[0]
        .0
        .contains("canonical chain state uncertain"));
    assert_eq!(f.wrapper.cache_rollback_calls(), prev_cache_rb);
}

#[test]
fn add_account_blocks_refuses_stale_embedded_ack_gap() {
    let f = BridgeFixture::new();
    // Advance chain to height 362 so ack height 1 has gap 361 >= 360.
    f.insert_momentums_to(362, 10);

    let stale_embedded = AccountBlock {
        version: 1,
        chain_identifier: f.raw_chain.chain_identifier(),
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
        .add_account_blocks(&[stale_embedded])
        .expect_err("stale embedded account block must return policy error");
    assert!(
        err.to_string()
            .contains("refusing peer embedded account-block with stale momentum-acknowledged"),
        "unexpected error: {err}"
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

    // 1. Not longer than local frontier -> ERR_BATCH_INCONCLUSIVE (not remembered).
    let short_fork = build_fork_branch(3, 5, 10, 13);
    f.clock
        .set_unix((short_fork.last().unwrap().momentum.timestamp_unix + 100) as i64);
    let (idx, moved, err) = f.bridge.insert_chain_moved(&short_fork);
    assert_eq!(idx, 0);
    assert!(!moved);
    expect_batch_verdict(err, "not longer", &ERR_BATCH_INCONCLUSIVE);
    assert_eq!(f.wrapper.rollback_calls(), 0);
    assert_eq!(f.snapshot_hashes(), original);

    // 2. Head height > frontier + 1 (missing parent at height 6) -> ERR_BATCH_MISPLACED.
    let gap_fork = build_fork_branch(3, 8, 10, 13);
    let (idx, moved, err) = f.bridge.insert_chain_moved(&gap_fork[3..]);
    assert_eq!(idx, 0);
    assert!(!moved);
    expect_batch_verdict(err, "No momentum at height", &ERR_BATCH_MISPLACED);
    assert_eq!(f.wrapper.rollback_calls(), 0);

    // 3. Consensus failure on second momentum of a longer side-chain:
    //    rolls back to fork base, applies momentum[0], fails on momentum[1]
    //    (committed=1 <= removed=2), restores original branch, and remembers
    //    momentum[1] so a second offer is refused BEFORE any rollback with
    //    ERR_SIDE_CHAIN_KNOWN_INVALID.
    let mut bad_fork = build_fork_branch(3, 6, 10, 13);
    // Corrupt the second momentum's changes_hash (recompute hash + resign so
    // static verification passes, but ApplyMomentum rejects MChangesHashInvalid).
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
        err.find::<SideChainRejected>().is_some(),
        "expected SideChainRejected, got {err}"
    );
    assert_eq!(
        err.find::<VerifierError>(),
        Some(&VerifierError::MChangesHashInvalid)
    );
    // 1 rollback to target + 1 rollback inside restore_branch.
    assert_eq!(f.wrapper.rollback_calls(), 2);
    assert_eq!(f.snapshot_hashes(), original);

    // Retry the exact same fork: refused immediately before any rollback with
    // SideChainRejected(ERR_SIDE_CHAIN_KNOWN_INVALID).
    let (idx, moved, err) = f.bridge.insert_chain_moved(&bad_fork);
    assert_eq!(idx, 1);
    assert!(!moved);
    let err = err.expect("expected known-invalid rejection");
    assert!(err.find::<SideChainRejected>().is_some());
    assert!(err.is(&ERR_SIDE_CHAIN_KNOWN_INVALID));
    assert_eq!(
        f.wrapper.rollback_calls(),
        2,
        "remembered rejection must not roll back again"
    );
    assert_eq!(f.snapshot_hashes(), original);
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
    assert!(err.find::<SideChainRejected>().is_some());
    assert_eq!(
        err.find::<VerifierError>(),
        Some(&VerifierError::MChangesHashInvalid)
    );
    // Only the initial rollback to target; NO restore rollback!
    assert_eq!(f.wrapper.rollback_calls(), 1);
    assert_eq!(
        f.bridge.current_block().identifier(),
        fork[1].momentum.identifier()
    );
}

#[test]
fn bad_pubkey_length_momentum_rejected_and_remembered_on_side_chain_and_extension() {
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

    let (idx, moved, err) = f.bridge.insert_chain_moved(&fork);
    assert_eq!(idx, 0);
    assert!(!moved);
    let err = err.expect("side-chain bad pubkey len must reject");
    assert!(
        err.find::<SideChainRejected>().is_some(),
        "side-chain bad pubkey len must return SideChainRejected, got {err}"
    );
    assert_eq!(
        err.find::<VerifierError>(),
        Some(&VerifierError::MSignatureInvalid)
    );
    assert_eq!(
        f.wrapper.rollback_calls(),
        0,
        "pre-rollback static check must not roll back"
    );
    assert_eq!(f.snapshot_hashes(), original);

    // Re-offering the same bad-key side-chain returns ERR_SIDE_CHAIN_KNOWN_INVALID.
    let (idx, moved, err) = f.bridge.insert_chain_moved(&fork);
    assert_eq!(idx, 0);
    assert!(!moved);
    let err = err.expect("re-offered side-chain must reject");
    assert!(err.find::<SideChainRejected>().is_some());
    assert!(err.is(&ERR_SIDE_CHAIN_KNOWN_INVALID));
    assert_eq!(f.wrapper.rollback_calls(), 0);

    // 2. Extension path: child of current frontier (height 5) with bad 33-byte pubkey.
    let frontier = f.bridge.current_block();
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
        err.find::<SideChainRejected>().is_some(),
        "extension bad pubkey len must return SideChainRejected, got {err}"
    );
    assert_eq!(
        err.find::<VerifierError>(),
        Some(&VerifierError::MSignatureInvalid)
    );
    assert_eq!(f.snapshot_hashes(), original);

    // Re-offering the exact same bad-key extension returns ERR_SIDE_CHAIN_KNOWN_INVALID.
    let (idx, moved, err) = f.bridge.insert_chain_moved(&ext_batch);
    assert_eq!(idx, 0);
    assert!(!moved);
    let err = err.expect("re-offered extension must reject");
    assert!(err.find::<SideChainRejected>().is_some());
    assert!(err.is(&ERR_SIDE_CHAIN_KNOWN_INVALID));
}
