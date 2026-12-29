//! Live differential parity between the formal Bend 2.0.40 `sync_reorg` model
//! (`test/bend/sync_reorg/{sync_reorg,trace}.bend`, 24 Lean-verified laws, 49 witnessed mutants)
//! and the real Rust `zenon-protocol` + `zenon-vm` multi-core sync pipeline (Stages 1–5 + Stage 4b),
//! `ChainBridgeImpl`, `RejectedCandidates`, `PeerQuarantine`, and `RequestBudget`:
//!
//! 1. `bend_sync_reorg_s1_parallel_preverify_matches_serial`:
//!    Real `PreverifyPool` (OS worker threads + `VerifyingKeyCache` PR #350 length guard) +
//!    `momentum_static` vs `momentum_static_with_preverified` (all 16 truth-table rows) AND
//!    `preverify_account_block_cached` + `AccountBlockVerifierImpl::account_block_with_preverified`
//!    and `Supervisor::apply_block_in_momentum_with_preverified` (hash-zero precedence, empty-sig/pk
//!    precedence, invalid sig, PoW, PR #339 pre/post-DP trailing bytes & non-canonical padding).
//! 2. `bend_sync_reorg_s2_stage4b_changes_hash_matches_serial_and_alt_sig`:
//!    Real `Stage4bBatchTracker` + real `Stage4bVerifier` OS workers + real `Chain` (`rollback_to`
//!    unwinding `B_staging` + `TimestampIndex` / `SporkIndex` / `DelegationIndex`) + real
//!    `RejectedCandidates`: strict `< j` ordering, within-height wait before `PostProducerInvalid`,
//!    exact `>= i` rewind, explicit **alternate-valid-signature** `Content.len() > 0`
//!    `Momentum.ChangesHash` -> non-poisoning `UncommittedBody`, `Content.is_empty()` -> poisoning
//!    `SideChainRejected`, a panicking account-block -> `UncommittedBody`, a verdict on the header
//!    whose hash is remembered, a wrong signature or producer whose hash is not (the node's own
//!    verifier and election judge the spoilt momentums), an internal failure without a penalty,
//!    and `ImportDeferred` non-blocking commit.
//! 3. `bend_sync_reorg_s3_uncommitted_body_vm_run_panic_and_ttl_sets`:
//!    Real `account_block_failure`, `validation_failure`, `reject_if_validation_with`,
//!    `RejectedCandidates`, and `PeerQuarantine` (with `SteppedClock`) across every failure
//!    category (a missing parent under genuine and under forged bytes) and exact TTL
//!    expiry (`now + ttl - 1` active vs `now + ttl` expired).
//! 4. `bend_sync_reorg_s4_reorg_cap_restore_and_import_deferred`:
//!    Real `ChainBridgeImpl::insert_chain` verifying exact `depth == 30` allowed vs `depth == 31`
//!    `BatchMisplaced`, `tail <= frontier` `BatchInconclusive`, missing/mismatched target
//!    `BatchMisplaced`, mid-batch restore (`committed <= removed_len`) vs keep-longer-prefix
//!    (`committed > removed_len`), and non-blocking `ImportDeferred` via `Stage4bBatchTracker` +
//!    `DeferSyncSchedule`.
//! 5. `bend_sync_reorg_s5_request_budget_8x_miss_penalty`:
//!    Real `RequestBudget` on a stepped clock: `8x` miss cost, waits of up to 4 s to the
//!    nanosecond, service on debt beyond them, and refusals, which are charged as well and
//!    stop at the largest debt.
//! 6. `bend_sync_reorg_s6_relayed_momentums`:
//!    Real `ProtocolManager`, `Fetcher` and `ChainBridgeImpl` with a peer at the other end of a
//!    pipe, which passes a momentum on or serves it when asked: whom a forged, an early and an
//!    invalid momentum is held against, and whether its hash is remembered. And the real `Peer` and
//!    `Downloader`: what passed-on momentums say about the chain of a peer.

#![forbid(unsafe_code)]

use std::collections::HashMap;
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use zenon_abi::abi::AbiValue;
use zenon_abi::definition::{FusedAmount, Spork, ABI_PLASMA, CANCEL_FUSE_METHOD_NAME};
use zenon_chain::{Chain, Genesis};
use zenon_common::fs_lock::ScratchDir;
use zenon_common::math::{WireInt, I512};
use zenon_common::params::ProtocolParams;
use zenon_common::rand::WyRand;
use zenon_common::ticker::{new_ticker, Ticker};
use zenon_common::time::{unix_secs_to_system_time, MockClock};
use zenon_common::types::{
    AccountHeader, Address, Hash, HashHeight, PillarDelegationDetail, PLASMA_CONTRACT,
    SPORK_CONTRACT, ZNN_TOKEN_STANDARD,
};
use zenon_consensus::chain_ticker::ConsensusMomentumStore;
use zenon_consensus::{
    Consensus, ConsensusError, ConsensusImpl, ConsensusVerifier, EpochStats, PillarReader,
    ProducerEvent,
};
use zenon_genesis::mock::{embedded_genesis, MockKeyPair, PILLAR1, PILLAR2, PILLAR3, USER1, USER2};
use zenon_genesis::new_genesis_with_params;
use zenon_nom::{
    encode_detailed_momentum, encode_detailed_momentums, AccountBlock, DetailedMomentum, Momentum,
    MomentumContent, MomentumTransaction, Nonce, BLOCK_TYPE_CONTRACT_RECEIVE, BLOCK_TYPE_USER_SEND,
};
use zenon_p2p::discover::NodeId;
use zenon_p2p::{
    msg_pipe, Cap, DiscReason, Msg, MsgPipeRw, MsgReader, MsgWriter, Peer as P2pPeer, RemoteAddr,
};
use zenon_pow::pow;
use zenon_protocol::chain_bridge::{
    new_chain_bridge_with_clock, reject_if_validation_with, ChainBridgeImpl,
};
use zenon_protocol::clock::{tokio_now, FatalHandler, SteppedClock};
use zenon_protocol::downloader::{Downloader, DownloaderConfig, SyncPeer};
use zenon_protocol::error::ProtocolError;
use zenon_protocol::handler::ProtocolManager;
use zenon_protocol::interfaces::{ChainManager, SyncState};
use zenon_protocol::peer::Peer;
use zenon_protocol::pipeline::{
    preverify_account_block_cached, ChangesHashKind, ChangesHashTask, DeferSyncSchedule,
    PipelineControl, PreverifyPool, Stage4ItemOutcome, Stage4bBatchTracker, VerifyingKeyCache,
};
use zenon_protocol::protocol::{
    decode_hash_list, encode_hash_list, StatusData, BLOCKS_MSG, GET_BLOCKS_MSG,
    NEW_BLOCK_HASHES_MSG, NEW_BLOCK_MSG, PROTOCOL_VERSIONS, STATUS_MSG,
};
use zenon_protocol::quarantine::PeerQuarantine;
use zenon_protocol::request_budget::{
    BudgetConfig, RequestBudget, WaitFn, MAX_PACE_WAIT, REQUEST_LOOKUP_BURST,
    REQUEST_LOOKUP_MAX_DEBT, REQUEST_LOOKUP_RATE, REQUEST_MISS_COST,
};
use zenon_protocol::sidechain_rejection::{
    account_block_failure, validation_failure, RejectedCandidates,
};
use zenon_store::{Patch, StoreConfig, VersionedStore};
use zenon_vm::verifier::{
    momentum_static, momentum_static_with_preverified, new_account_block_verifier_with_params,
    new_verifier_with_params, AccountBlockVerifier, MomentumVerifier, PreverifiedFlags,
    VerifierError, VerifierImpl,
};
use zenon_vm::{
    canonical_base_plasma_with_params, new_supervisor_with_params, VmError, VmExecError,
};

const SYNC_REORG_BEND_HEADER: &str = "\
import Base
import ./sync_reorg/sync_reorg.bend as M
import ./sync_reorg/trace.bend as T

def main() -> IO(Unit):
  do IO<Unit>:
";

// =============================================================================
// Bend 2.0.40 Live Runner (`BEND_MODE=auto|native|docker`)
// =============================================================================

fn bend_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .join("test/bend")
        .canonicalize()
        .expect("test/bend directory exists")
}

fn resolve_native_bend() -> Option<PathBuf> {
    let candidates = [
        env::var("BEND_BIN")
            .ok()
            .filter(|s| !s.is_empty())
            .map(PathBuf::from),
        env::var("BEND_HOME")
            .ok()
            .map(|h| PathBuf::from(h).join("bin/bend")),
        env::var("HOME")
            .ok()
            .map(|h| PathBuf::from(h).join(".bend/bin/bend")),
    ];
    candidates.into_iter().flatten().find(|p| p.is_file())
}

fn docker_image_exists(image: &str) -> bool {
    Command::new("docker")
        .args(["image", "inspect", image])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

fn resolve_docker_bend_image() -> String {
    if let Ok(explicit) = env::var("BEND_IMAGE") {
        if !explicit.is_empty() {
            assert!(
                docker_image_exists(&explicit),
                "BEND_IMAGE={explicit} not present in local Docker cache"
            );
            return explicit;
        }
    }
    for candidate in ["zenon-rs-bend:2.0.40", "go-zenon-bend:2.0.40"] {
        if docker_image_exists(candidate) {
            return candidate.to_string();
        }
    }
    panic!(
        "Bend 2.0.40 unavailable: install native bend or local Docker image zenon-rs-bend:2.0.40"
    );
}

fn run_bend_queries(name: &str, query_exprs: &[String]) -> Vec<String> {
    let here = bend_dir();
    let scratch = ScratchDir::new(&format!("zenon_proto_bend_sync_reorg_{name}"))
        .expect("create scratch dir");
    let dst = scratch.path().join("sync_reorg");
    fs::create_dir_all(&dst).expect("create bend rule dir");
    for fname in ["sync_reorg.bend", "trace.bend"] {
        fs::copy(here.join("sync_reorg").join(fname), dst.join(fname)).expect("copy .bend file");
    }

    let mut program = String::from(SYNC_REORG_BEND_HEADER);
    for expr in query_exprs {
        program.push_str(&format!("    IO.print(T.Trace.run([{expr}]) ++ \"\\n\")\n"));
    }
    fs::write(scratch.path().join("run.bend"), &program).expect("write run.bend");

    let mode = env::var("BEND_MODE").unwrap_or_else(|_| "auto".to_string());
    let native_bin = resolve_native_bend();
    let use_native = match mode.as_str() {
        "native" => {
            assert!(
                native_bin.is_some(),
                "BEND_MODE=native requested but no native bend binary found"
            );
            true
        }
        "docker" => false,
        _ => native_bin.is_some(),
    };

    let output = if use_native {
        Command::new(native_bin.expect("native bend binary"))
            .arg("run.bend")
            .current_dir(scratch.path())
            .env("BEND_NO_TELEMETRY", "1")
            .output()
            .expect("spawn native bend")
    } else {
        let image = resolve_docker_bend_image();
        let mount = format!("{}:/work", scratch.path().display());
        Command::new("docker")
            .args([
                "run",
                "--rm",
                "-v",
                &mount,
                "-w",
                "/work",
                "-e",
                "BEND_NO_TELEMETRY=1",
                &image,
                "run.bend",
            ])
            .output()
            .expect("spawn docker bend")
    };

    assert!(
        output.status.success(),
        "bend {name} failed (status {:?})\nstdout:\n{}\nstderr:\n{}\nprogram:\n{}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr),
        program
    );

    let stdout = String::from_utf8(output.stdout).expect("bend stdout utf-8");
    let lines: Vec<String> = stdout
        .lines()
        .map(|l| l.trim_end_matches('\r').to_string())
        .filter(|l| !l.is_empty())
        .collect();
    assert_eq!(
        lines.len(),
        query_exprs.len(),
        "bend {name} line count mismatch\nstdout:\n{stdout}"
    );
    lines
}

/// As `Bool.show` prints it.
fn bend_show(b: bool) -> &'static str {
    if b {
        "True"
    } else {
        "False"
    }
}

fn bend_bool(b: bool) -> &'static str {
    if b {
        "True{}"
    } else {
        "False{}"
    }
}

fn assert_traces_match(suite: &str, bend_queries: &[String], rust_lines: &[String]) {
    let bend_lines = run_bend_queries(suite, bend_queries);
    assert_eq!(rust_lines.len(), bend_lines.len());
    for (i, (rust_line, bend_line)) in rust_lines.iter().zip(bend_lines.iter()).enumerate() {
        assert_eq!(
            rust_line, bend_line,
            "[{suite}] mismatch at query #{i}\n  query: {}\n  rust : {rust_line}\n  bend : {bend_line}",
            bend_queries[i]
        );
    }
}

// =============================================================================
// Shared Real Chain / Consensus / Supervisor / Bridge Helpers
// =============================================================================

struct Pillar1Consensus {
    ticker: Arc<dyn Ticker>,
    /// It can't tell who is elected.
    down: AtomicBool,
}

impl Pillar1Consensus {
    fn new(params: &ProtocolParams) -> Arc<Self> {
        Arc::new(Self {
            ticker: Arc::new(new_ticker(
                unix_secs_to_system_time(0),
                params.epoch_duration,
            )),
            down: AtomicBool::new(false),
        })
    }

    fn elected(&self, momentum: &Momentum) -> Result<bool, ConsensusError> {
        if self.down.load(Ordering::Relaxed) {
            return Err(ConsensusError::NoMomentumStore);
        }
        Ok(momentum.public_key == PILLAR1.public.as_slice())
    }
}

impl PillarReader for Pillar1Consensus {
    fn get_pillar_weights(&self) -> Result<HashMap<String, I512>, ConsensusError> {
        Ok(HashMap::new())
    }

    fn epoch_ticker(&self) -> Arc<dyn Ticker> {
        Arc::clone(&self.ticker)
    }

    fn epoch_stats(&self, _: u64) -> Result<Option<EpochStats>, ConsensusError> {
        Ok(Some(EpochStats::default()))
    }

    fn get_pillar_delegations_by_epoch(
        &self,
        _: u64,
    ) -> Result<HashMap<String, PillarDelegationDetail>, ConsensusError> {
        Ok(HashMap::new())
    }
}

impl ConsensusVerifier for Pillar1Consensus {
    fn verify_momentum_producer(&self, momentum: &Momentum) -> Result<bool, ConsensusError> {
        self.elected(momentum)
    }

    fn verify_momentum_producer_at(
        &self,
        _frontier: HashHeight,
        momentum: &Momentum,
    ) -> Result<bool, ConsensusError> {
        self.elected(momentum)
    }
}

impl Consensus for Pillar1Consensus {
    fn init(&self) -> Result<(), ConsensusError> {
        Ok(())
    }
    fn start(&self) -> Result<(), ConsensusError> {
        Ok(())
    }
    fn stop(&self) -> Result<(), ConsensusError> {
        Ok(())
    }
    fn get_momentum_producer(&self, _time: SystemTime) -> Result<Address, ConsensusError> {
        Ok(PILLAR1.address)
    }
    fn slot_at(&self, _time: SystemTime) -> Result<Option<ProducerEvent>, ConsensusError> {
        Ok(None)
    }
    fn frontier_pillar_reader(&self) -> Arc<dyn PillarReader> {
        Arc::new(Self {
            ticker: Arc::clone(&self.ticker),
            down: AtomicBool::new(self.down.load(Ordering::Relaxed)),
        })
    }
    fn fixed_pillar_reader(&self, _identifier: HashHeight) -> Arc<dyn PillarReader> {
        self.frontier_pillar_reader()
    }
    fn fixed_pillar_reader_for_store(
        &self,
        _store: Option<Arc<dyn ConsensusMomentumStore>>,
    ) -> Arc<dyn PillarReader> {
        self.frontier_pillar_reader()
    }
}

fn open_test_chain(
    tag: &str,
    target_height: u64,
    dp_active: bool,
) -> (ScratchDir, Arc<Chain>, Arc<ProtocolParams>) {
    let dir = ScratchDir::new(&format!("zenon_proto_bend_{tag}")).expect("scratch dir");
    let genesis_cfg = embedded_genesis();
    let clock = Arc::new(MockClock::from_unix(
        (genesis_cfg.genesis_timestamp_sec + 100_000) as i64,
    ));
    let params = Arc::new(
        ProtocolParams::default()
            .with_clock(clock)
            .with_spork_address(genesis_cfg.spork_address),
    );
    let genesis = new_genesis_with_params(genesis_cfg, Arc::clone(&params));
    let chain = Chain::with_params(
        VersionedStore::open_mem(dir.path(), StoreConfig::default()).expect("open_mem"),
        "mem",
        false,
        Some(genesis),
        Arc::clone(&params),
    );
    chain.init().expect("chain init");
    chain.start().expect("chain start");

    for h in 2..=target_height {
        let frontier = chain
            .get_frontier_momentum_store()
            .unwrap()
            .get_frontier_momentum()
            .unwrap()
            .unwrap();
        let mut patch = Patch::new();
        let mut content_headers = Vec::new();
        let mut content_blocks = Vec::new();
        if h == 2 {
            // Seed fused QSR for USER1 so valid account blocks pass plasma checks cleanly.
            let fused = FusedAmount {
                beneficiary: USER1.address,
                amount: I512::from_u64(1_000 * 100_000_000),
            };
            let mut p_kv = zenon_common::storage::MemKv::new();
            fused.save(&mut p_kv).unwrap();
            let p_prefix = zenon_chain::momentum::get_account_storage_prefix(PLASMA_CONTRACT);
            for item in zenon_common::storage::KvRead::iter_prefix(&p_kv, &[]).unwrap() {
                let (k, v) = item.unwrap();
                let mut full_key = p_prefix.clone();
                full_key.extend_from_slice(&k);
                patch.put(&full_key, &v);
            }
            if dp_active {
                // Activate DynamicPlasmaSpork in SPORK_CONTRACT storage with a SPORK_CONTRACT
                // content block so ChainCache::extract_momentum_patch & SporkIndex enforce it!
                let mut spork_kv = zenon_common::storage::MemKv::new();
                let mut spork_acc =
                    zenon_chain::account::AccountStore::new(SPORK_CONTRACT, &mut spork_kv);
                {
                    let mut spork_storage = spork_acc.storage_mut();
                    Spork {
                        id: params.spork_ids.dynamic_plasma.spork_id,
                        name: "dp".into(),
                        description: "dp".into(),
                        activated: true,
                        enforcement_height: 2,
                    }
                    .save(&mut spork_storage)
                    .unwrap();
                }
                let prev_spork = chain
                    .get_frontier_account_store(SPORK_CONTRACT)
                    .frontier()
                    .unwrap();
                let mut spork_blk = AccountBlock {
                    version: 1,
                    chain_identifier: chain.chain_identifier(),
                    block_type: zenon_nom::BLOCK_TYPE_GENESIS_RECEIVE,
                    address: SPORK_CONTRACT,
                    height: prev_spork.as_ref().map_or(1, |b| b.height + 1),
                    previous_hash: prev_spork.as_ref().map_or(Hash::ZERO, |b| b.hash),
                    ..Default::default()
                };
                spork_blk.hash = spork_blk.compute_hash();
                spork_acc
                    .set_frontier(spork_blk.identifier(), &spork_blk.serialize().unwrap())
                    .unwrap();
                let mut spork_acct_prefix = Vec::with_capacity(21);
                spork_acct_prefix.push(0x03);
                spork_acct_prefix.extend_from_slice(SPORK_CONTRACT.bytes());
                for item in zenon_common::storage::KvRead::iter_prefix(&spork_kv, &[]).unwrap() {
                    let (k, v) = item.unwrap();
                    let mut full_key = spork_acct_prefix.clone();
                    full_key.extend_from_slice(&k);
                    patch.put(&full_key, &v);
                }
                content_headers.push(spork_blk.header());
                content_blocks.push(spork_blk);
            }
        }
        let mut m = Momentum {
            version: 1,
            chain_identifier: chain.chain_identifier(),
            previous_hash: frontier.hash,
            height: h,
            timestamp_unix: frontier.timestamp_unix + 10,
            content: MomentumContent(content_headers),
            changes_hash: patch.hash(),
            ..Default::default()
        };
        m.hash = m.compute_hash();
        m.signature = PILLAR1.sign(m.hash.bytes()).to_vec();
        m.public_key = PILLAR1.public.to_vec();
        let insert = chain.acquire_insert("bend_sync_reorg seed");
        let tx = MomentumTransaction::new(m.clone(), patch.clone());
        let detailed = DetailedMomentum {
            momentum: m,
            account_blocks: content_blocks,
        };
        chain.add_momentum_transaction(&insert, tx).unwrap();
        chain
            .update_cache(&insert, &detailed, Some(&patch))
            .unwrap();
    }
    chain.drain_storage().unwrap();
    (dir, chain, params)
}

fn make_signed_momentum(
    chain_id: u64,
    height: u64,
    prev: Hash,
    timestamp_unix: u64,
    content: Vec<AccountHeader>,
    changes_hash: Hash,
) -> Momentum {
    let mut m = Momentum {
        version: 1,
        chain_identifier: chain_id,
        height,
        previous_hash: prev,
        timestamp_unix,
        content: MomentumContent(content),
        changes_hash,
        ..Default::default()
    };
    m.hash = m.compute_hash();
    m.signature = PILLAR1.sign(m.hash.bytes()).to_vec();
    m.public_key = PILLAR1.public.to_vec();
    m
}

fn node_verifier(
    chain: &Arc<Chain>,
    consensus: Arc<dyn Consensus>,
    params: &Arc<ProtocolParams>,
) -> VerifierImpl {
    let base_plasma_params = Arc::clone(params);
    new_verifier_with_params(
        Arc::clone(chain),
        Some(consensus),
        Arc::new(move |chain, block| {
            let params = Arc::clone(&base_plasma_params);
            canonical_base_plasma_with_params(chain.expect("chain present"), block, params)
                .map_err(VmExecError::into_verifier_error)
        }),
        Arc::clone(params),
    )
}

/// A bridge on a chain of `frontier_h` momentums. Its clock for what it remembers stands still.
fn open_test_bridge(
    tag: &str,
    frontier_h: u64,
) -> (
    ScratchDir,
    Arc<Chain>,
    Arc<Pillar1Consensus>,
    Arc<ChainBridgeImpl>,
) {
    let (dir, chain, params) = open_test_chain(tag, frontier_h, false);
    let consensus = Pillar1Consensus::new(&params);
    let consensus_dyn: Arc<dyn Consensus> = consensus.clone();
    let supervisor = new_supervisor_with_params(
        Some(Arc::clone(&chain)),
        Some(Arc::clone(&consensus_dyn)),
        Arc::clone(&params),
    );
    let verifier = node_verifier(&chain, consensus_dyn, &params);
    let fatal: FatalHandler =
        Arc::new(|code, msg| panic!("unexpected fatal handler ({code}): {msg}"));
    chain.on_halt(|msg, err| panic!("the chain is halted: {msg}: {err}"));
    let bridge = new_chain_bridge_with_clock(
        Arc::clone(&chain),
        consensus.clone(),
        Arc::new(verifier),
        Arc::new(supervisor),
        fatal,
        SteppedClock::new().now_fn(),
    );
    (dir, chain, consensus, Arc::new(bridge))
}

/// What the node says to the momentums that extend `chain`: its verifier and its election.
struct NodeVerdicts {
    verifier: VerifierImpl,
    consensus: Arc<ConsensusImpl>,
}

impl NodeVerdicts {
    fn new(chain: &Arc<Chain>, params: &Arc<ProtocolParams>) -> Self {
        let consensus =
            ConsensusImpl::from_chain_with_params(Arc::clone(chain), Arc::clone(params));
        Self {
            verifier: node_verifier(chain, consensus.clone(), params),
            consensus,
        }
    }

    /// The pillar that is elected for `timestamp_unix`, or one that is not.
    fn pillar(&self, timestamp_unix: u64, elected: bool) -> &'static MockKeyPair {
        let time = unix_secs_to_system_time(timestamp_unix as i64);
        let producer = self.consensus.get_momentum_producer(time).unwrap();
        [&*PILLAR1, &*PILLAR2, &*PILLAR3]
            .into_iter()
            .find(|pillar| (pillar.address == producer) == elected)
            .expect("a pillar of the genesis")
    }

    /// The verdict before any account-block is executed.
    fn before_execution(&self, detailed: &DetailedMomentum) -> Option<VerifierError> {
        self.verifier
            .momentum(detailed)
            .and_then(|()| momentum_static(Some(&detailed.momentum)))
            .err()
    }

    /// The verdict on who produced it.
    fn on_producer(&self, momentum: &Momentum) -> Option<VerifierError> {
        let elected = self
            .consensus
            .verify_momentum_producer_at(momentum.previous(), momentum)
            .unwrap();
        (!elected).then_some(VerifierError::MProducerInvalid)
    }
}

fn fmt_mom_static_res(res: Result<(), VerifierError>) -> &'static str {
    match res {
        Ok(()) => "ok",
        Err(VerifierError::MHashInvalid) => "err_hash",
        Err(VerifierError::MSignatureMissing) => "err_sig_missing",
        Err(VerifierError::MPublicKeyMissing) => "err_pk_missing",
        Err(VerifierError::MSignatureInvalid) => "err_sig_invalid",
        Err(other) => panic!("unexpected momentum_static error: {other:?}"),
    }
}

fn fmt_ab_verifier_err(err: &VerifierError) -> &'static str {
    match err {
        VerifierError::AbHashMissing => "err_hash_missing",
        VerifierError::AbHashInvalid => "err_hash_invalid",
        VerifierError::AbSignatureMissing => "err_sig_missing",
        VerifierError::AbPublicKeyMissing => "err_pk_missing",
        VerifierError::AbSignatureInvalid => "err_sig_invalid",
        VerifierError::AbPowInvalid => "err_pow_invalid",
        other => panic!("unexpected account_block verifier error: {other:?}"),
    }
}

fn fmt_ab_exec_err(err: &VmExecError) -> &'static str {
    match err {
        VmExecError::Verifier(v) => fmt_ab_verifier_err(v),
        VmExecError::Exec(e) if e.is_vm_error(VmError::AbDataTrailingBytes) => "err_trailing",
        other => panic!("unexpected supervisor apply error: {other:?}"),
    }
}

// =============================================================================
// S1: Stage-2 Parallel Pre-Verify Matches Serial Sentinel Precedence
// =============================================================================

#[test]
fn bend_sync_reorg_s1_parallel_preverify_matches_serial() {
    let mut bend_queries = Vec::new();
    let mut rust_lines = Vec::new();

    // --- 1a. All 16 (hash_ok, sig_empty, pk_empty, sig_valid) rows via real PreverifyPool ---
    let mut pool = PreverifyPool::spawn(2, 64, 128);
    let mut mom_cases = Vec::new();
    for hash_ok in [false, true] {
        for sig_empty in [false, true] {
            for pk_empty in [false, true] {
                for sig_valid in [false, true] {
                    mom_cases.push((hash_ok, sig_empty, pk_empty, sig_valid));
                }
            }
        }
    }

    for (idx, &(hash_ok, sig_empty, pk_empty, sig_valid)) in mom_cases.iter().enumerate() {
        bend_queries.push(format!(
            "T.QMomPreverify{{{}, {}, {}, {}}}",
            bend_bool(hash_ok),
            bend_bool(sig_empty),
            bend_bool(pk_empty),
            bend_bool(sig_valid),
        ));

        let mut m = make_signed_momentum(
            1,
            10 + idx as u64,
            Hash::new(&[idx as u8]),
            1_700_000_100 + idx as u64,
            Vec::new(),
            Patch::new().hash(),
        );
        if !hash_ok {
            m.hash = Hash::new(b"tampered-mom-hash");
        }
        if sig_empty {
            m.signature.clear();
        } else if !sig_valid {
            // Exercise PR #350: mix flipped-byte 64B sig and wrong-length 63B sig (never panic!).
            if idx % 2 == 0 {
                m.signature[0] ^= 0xff;
            } else {
                m.signature.pop();
            }
        }
        if pk_empty {
            m.public_key.clear();
        } else if !sig_valid && idx % 3 == 0 {
            // PR #350 short public key -> ErrMSignatureInvalid (never panic!).
            m.public_key.pop();
        }

        let detailed = DetailedMomentum {
            momentum: m.clone(),
            account_blocks: Vec::new(),
        };
        pool.submit("peer-1".to_string(), detailed).unwrap();
        let out = pool.recv_ordered().expect("Stage 2 output");
        let ser = fmt_mom_static_res(momentum_static(Some(&m)));
        let par = fmt_mom_static_res(momentum_static_with_preverified(
            Some(&out.preverified.detailed.momentum),
            Some(&out.preverified),
        ));
        rust_lines.push(format!("mpre ser {ser} par {par}"));
    }
    pool.shutdown();

    // --- 1b. Real AccountBlockVerifier + Supervisor serial vs preverified (incl. PR #339 pre/post DP) ---
    let (_dir_pre, chain_pre, params_pre) = open_test_chain("s1_pre", 3, false);
    let (_dir_post, chain_post, params_post) = open_test_chain("s1_post", 3, true);
    let cons_pre: Arc<dyn Consensus> = Pillar1Consensus::new(&params_pre);
    let cons_post: Arc<dyn Consensus> = Pillar1Consensus::new(&params_post);
    let verifier_pre = new_account_block_verifier_with_params(
        Arc::clone(&chain_pre),
        Some(Arc::clone(&cons_pre)),
        Arc::clone(&params_pre),
    );
    let verifier_post = new_account_block_verifier_with_params(
        Arc::clone(&chain_post),
        Some(Arc::clone(&cons_post)),
        Arc::clone(&params_post),
    );
    let sup_pre = new_supervisor_with_params(
        Some(Arc::clone(&chain_pre)),
        Some(cons_pre),
        Arc::clone(&params_pre),
    );
    let sup_post = new_supervisor_with_params(
        Some(Arc::clone(&chain_post)),
        Some(cons_post),
        Arc::clone(&params_post),
    );
    let mut vk_cache = VerifyingKeyCache::new(64);

    struct AbCase {
        hash_zero: bool,
        hash_ok: bool,
        sig_empty: bool,
        pk_empty: bool,
        sig_valid: bool,
        diff_ge_2_63: bool,
        pow_ok: bool,
        abi_trailing: bool,
        abi_noncanon: bool,
        dp_active: bool,
    }

    let ab_cases = vec![
        // 1. hash_zero beats hash_ok=false & sig_valid=false!
        AbCase {
            hash_zero: true,
            hash_ok: false,
            sig_empty: false,
            pk_empty: false,
            sig_valid: false,
            diff_ge_2_63: false,
            pow_ok: true,
            abi_trailing: false,
            abi_noncanon: false,
            dp_active: true,
        },
        // 2. hash_ok=false beats sig_empty=true!
        AbCase {
            hash_zero: false,
            hash_ok: false,
            sig_empty: true,
            pk_empty: false,
            sig_valid: false,
            diff_ge_2_63: false,
            pow_ok: true,
            abi_trailing: false,
            abi_noncanon: false,
            dp_active: true,
        },
        // 3. sig_empty=true beats sig_valid=false!
        AbCase {
            hash_zero: false,
            hash_ok: true,
            sig_empty: true,
            pk_empty: false,
            sig_valid: false,
            diff_ge_2_63: false,
            pow_ok: true,
            abi_trailing: false,
            abi_noncanon: false,
            dp_active: true,
        },
        // 4. pk_empty=true beats sig_valid=false!
        AbCase {
            hash_zero: false,
            hash_ok: true,
            sig_empty: false,
            pk_empty: true,
            sig_valid: false,
            diff_ge_2_63: false,
            pow_ok: true,
            abi_trailing: false,
            abi_noncanon: false,
            dp_active: true,
        },
        // 5. Invalid signature -> ErrAbSignatureInvalid!
        AbCase {
            hash_zero: false,
            hash_ok: true,
            sig_empty: false,
            pk_empty: false,
            sig_valid: false,
            diff_ge_2_63: false,
            pow_ok: true,
            abi_trailing: false,
            abi_noncanon: false,
            dp_active: true,
        },
        // 6. difficulty >= 2^63 -> ErrAbPowInvalid!
        AbCase {
            hash_zero: false,
            hash_ok: true,
            sig_empty: false,
            pk_empty: false,
            sig_valid: true,
            diff_ge_2_63: true,
            pow_ok: false,
            abi_trailing: false,
            abi_noncanon: false,
            dp_active: true,
        },
        // 7. Invalid PoW nonce with difficulty < 2^63 -> ErrAbPowInvalid!
        AbCase {
            hash_zero: false,
            hash_ok: true,
            sig_empty: false,
            pk_empty: false,
            sig_valid: true,
            diff_ge_2_63: false,
            pow_ok: false,
            abi_trailing: false,
            abi_noncanon: false,
            dp_active: true,
        },
        // 8. PR #339 POST-DP trailing bytes -> AbDataTrailingBytes!
        AbCase {
            hash_zero: false,
            hash_ok: true,
            sig_empty: false,
            pk_empty: false,
            sig_valid: true,
            diff_ge_2_63: false,
            pow_ok: true,
            abi_trailing: true,
            abi_noncanon: false,
            dp_active: true,
        },
        // 9. PR #339 PRE-DP trailing bytes -> AbHashInvalid!
        AbCase {
            hash_zero: false,
            hash_ok: true,
            sig_empty: false,
            pk_empty: false,
            sig_valid: true,
            diff_ge_2_63: false,
            pow_ok: true,
            abi_trailing: true,
            abi_noncanon: false,
            dp_active: false,
        },
        // 10. Clean valid block -> AbOk!
        AbCase {
            hash_zero: false,
            hash_ok: true,
            sig_empty: false,
            pk_empty: false,
            sig_valid: true,
            diff_ge_2_63: false,
            pow_ok: true,
            abi_trailing: false,
            abi_noncanon: false,
            dp_active: true,
        },
    ];

    for c in ab_cases {
        bend_queries.push(format!(
            "T.QAbPreverify{{{}, {}, {}, {}, {}, {}, {}, {}, {}, {}}}",
            bend_bool(c.hash_zero),
            bend_bool(c.hash_ok),
            bend_bool(c.sig_empty),
            bend_bool(c.pk_empty),
            bend_bool(c.sig_valid),
            bend_bool(c.diff_ge_2_63),
            bend_bool(c.pow_ok),
            bend_bool(c.abi_trailing),
            bend_bool(c.abi_noncanon),
            bend_bool(c.dp_active),
        ));

        let (chain, verifier, sup) = if c.dp_active {
            (&chain_post, &verifier_post, &sup_post)
        } else {
            (&chain_pre, &verifier_pre, &sup_pre)
        };
        let frontier = chain
            .get_frontier_momentum_store()
            .unwrap()
            .get_frontier_momentum()
            .unwrap()
            .unwrap();

        let (to_addr, data) = if c.abi_trailing {
            let mut packed = ABI_PLASMA
                .pack_method(CANCEL_FUSE_METHOD_NAME, &[AbiValue::from(Hash::new(b"id"))])
                .unwrap();
            packed.extend_from_slice(&[0xde, 0xad]);
            (PLASMA_CONTRACT, packed)
        } else {
            (USER2.address, Vec::new())
        };

        let user1_frontier = chain
            .get_frontier_account_store(USER1.address)
            .frontier()
            .unwrap()
            .unwrap();

        let mut blk = AccountBlock {
            version: 1,
            chain_identifier: chain.chain_identifier(),
            block_type: BLOCK_TYPE_USER_SEND,
            address: USER1.address,
            to_address: to_addr,
            height: user1_frontier.height + 1,
            previous_hash: user1_frontier.hash,
            momentum_acknowledged: frontier.identifier(),
            token_standard: ZNN_TOKEN_STANDARD,
            amount: WireInt::ZERO,
            data,
            fused_plasma: 100_000,
            difficulty: if c.diff_ge_2_63 {
                1u64 << 63
            } else if !c.pow_ok {
                1_000_000_000
            } else {
                0
            },
            ..Default::default()
        };
        if !c.diff_ge_2_63 && !c.pow_ok {
            blk.nonce = Nonce::from([0u8; 8]);
            if pow::check_pow_nonce(&blk) {
                blk.nonce = Nonce::from([1, 0, 0, 0, 0, 0, 0, 0]);
            }
        }
        if c.hash_zero {
            blk.hash = Hash::ZERO;
        } else if !c.hash_ok {
            blk.hash = Hash::new(b"wrong-ab-hash");
        } else {
            blk.hash = blk.compute_hash();
        }
        if !c.pk_empty {
            blk.public_key = USER1.public.to_vec();
        }
        if !c.sig_empty {
            let mut sig = USER1.sign(blk.hash.bytes()).to_vec();
            if !c.sig_valid {
                sig[0] ^= 0xff;
            }
            blk.signature = sig;
        }

        let eval_ab = |pre: Option<PreverifiedFlags>| -> &'static str {
            if let Err(err) = verifier.account_block_with_preverified(&blk, true, pre) {
                return fmt_ab_verifier_err(&err);
            }
            let mut b_copy = blk.clone();
            match sup.apply_block_in_momentum_with_preverified(
                &mut b_copy,
                frontier.height + 1,
                pre,
            ) {
                Ok(_) => "ok",
                Err(err) => fmt_ab_exec_err(&err),
            }
        };

        let flags = preverify_account_block_cached(&blk, &mut vk_cache);
        let ser = eval_ab(None);
        let par = eval_ab(Some(flags));
        rust_lines.push(format!("abpre ser {ser} par {par}"));
    }

    assert_traces_match("s1_preverify", &bend_queries, &rust_lines);
}

// =============================================================================
// S2: Stage-4b Off-Thread ChangesHash Equivalence, Ordering & Alt-Sig C3
// =============================================================================

#[test]
fn bend_sync_reorg_s2_stage4b_changes_hash_matches_serial_and_alt_sig() {
    #[derive(Clone, Copy)]
    enum SpecPre {
        None,
        /// Its timestamp is the one of its parent.
        HeaderInvalid,
        /// One byte of its signature is another.
        StaticInvalid,
        VmRunPanic,
        Internal,
        ImportDeferred(u64),
    }
    #[derive(Clone, Copy)]
    enum SpecPost {
        None,
        /// Signed by a pillar that is not elected for its time.
        ProducerInvalid,
    }
    #[derive(Clone, Copy)]
    struct SpecItem {
        content_len: u64,
        pre: SpecPre,
        ab_ch_ok: bool,
        mom_ch_ok: bool,
        post: SpecPost,
    }
    impl SpecItem {
        /// What the node has to refuse the momentum itself for, before and after its execution.
        fn verdicts(&self) -> [Option<VerifierError>; 2] {
            let before = match self.pre {
                SpecPre::HeaderInvalid => Some(VerifierError::MTimestampNotIncreasing),
                SpecPre::StaticInvalid => Some(VerifierError::MSignatureInvalid),
                _ => None,
            };
            let after = match self.post {
                SpecPost::ProducerInvalid => Some(VerifierError::MProducerInvalid),
                SpecPost::None => None,
            };
            [before, after]
        }
    }
    let new_memory = |clock: &Arc<SteppedClock>| {
        RejectedCandidates::new(Duration::from_secs(3600), 64, clock.now_fn())
    };
    // What the chain bridge makes of `verdict`. It remembers the hash in `memory` or not.
    let refuse = |memory: &RejectedCandidates, detailed: &DetailedMomentum, verdict| {
        let verdict = validation_failure(ProtocolError::from(verdict));
        reject_if_validation_with(memory, detailed, verdict)
    };

    // What stops the import of a momentum for something else than a verdict on it.
    let stopped = |id, pre, now| {
        let failed = |cause| Some(account_block_failure(id, BLOCK_TYPE_USER_SEND, cause));
        match pre {
            SpecPre::VmRunPanic => failed(ProtocolError::from(VmError::VmRunPanic)),
            SpecPre::Internal => failed(ProtocolError::from(VerifierError::Internal(
                "disk io".into(),
            ))),
            SpecPre::ImportDeferred(secs) => Some(ProtocolError::import_deferred(
                now + Duration::from_secs(secs),
                None,
            )),
            SpecPre::None | SpecPre::HeaderInvalid | SpecPre::StaticInvalid => None,
        }
    };

    let clean = SpecItem {
        content_len: 1,
        pre: SpecPre::None,
        ab_ch_ok: true,
        mom_ch_ok: true,
        post: SpecPost::None,
    };
    let batches: Vec<Vec<SpecItem>> = vec![
        // 1. Clean 3-momentum batch -> commits all 3!
        vec![
            SpecItem {
                content_len: 1,
                pre: SpecPre::None,
                ab_ch_ok: true,
                mom_ch_ok: true,
                post: SpecPost::None,
            },
            SpecItem {
                content_len: 0,
                pre: SpecPre::None,
                ab_ch_ok: true,
                mom_ch_ok: true,
                post: SpecPost::None,
            },
            SpecItem {
                content_len: 2,
                pre: SpecPre::None,
                ab_ch_ok: true,
                mom_ch_ok: true,
                post: SpecPost::None,
            },
        ],
        // 2. Lower-height (i=0) AB ChangesHash failure beats higher-height (j=1) PreStaticInvalid & unwinds!
        vec![
            SpecItem {
                content_len: 1,
                pre: SpecPre::None,
                ab_ch_ok: false,
                mom_ch_ok: true,
                post: SpecPost::None,
            },
            SpecItem {
                content_len: 0,
                pre: SpecPre::StaticInvalid,
                ab_ch_ok: true,
                mom_ch_ok: true,
                post: SpecPost::None,
            },
        ],
        // 3. Valid i=0, then i=1 AB ChangesHash failure beats j=2 PostProducerInvalid; prefix 0..1 kept & >=1 unwound!
        vec![
            SpecItem {
                content_len: 0,
                pre: SpecPre::None,
                ab_ch_ok: true,
                mom_ch_ok: true,
                post: SpecPost::None,
            },
            SpecItem {
                content_len: 1,
                pre: SpecPre::None,
                ab_ch_ok: false,
                mom_ch_ok: true,
                post: SpecPost::None,
            },
            SpecItem {
                content_len: 0,
                pre: SpecPre::None,
                ab_ch_ok: true,
                mom_ch_ok: true,
                post: SpecPost::ProducerInvalid,
            },
        ],
        // 4. Same-height (i=0) ChangesHash failure waits & beats PostProducerInvalid!
        vec![SpecItem {
            content_len: 1,
            pre: SpecPre::None,
            ab_ch_ok: true,
            mom_ch_ok: false,
            post: SpecPost::ProducerInvalid,
        }],
        // 5. EXPLICIT ALTERNATE-VALID-SIGNATURE ANTI-POISONING (C3):
        //    Content.len() == 1 (re-signed AccountBlock with valid alternate Ed25519 signature so
        //    all per-block checks pass while Momentum.ChangesHash differs) -> non-poisoning UncommittedBody!
        vec![SpecItem {
            content_len: 1,
            pre: SpecPre::None,
            ab_ch_ok: true,
            mom_ch_ok: false,
            post: SpecPost::None,
        }],
        // 6. Empty-content (Content.len() == 0) Momentum.ChangesHash mismatch -> poisoning SideChainRejected!
        vec![SpecItem {
            content_len: 0,
            pre: SpecPre::None,
            ab_ch_ok: true,
            mom_ch_ok: false,
            post: SpecPost::None,
        }],
        // 7. Mid-batch VmRunPanic at i=1 -> commits 0..1, UncommittedBody!
        vec![
            SpecItem {
                content_len: 0,
                pre: SpecPre::None,
                ab_ch_ok: true,
                mom_ch_ok: true,
                post: SpecPost::None,
            },
            SpecItem {
                content_len: 1,
                pre: SpecPre::VmRunPanic,
                ab_ch_ok: true,
                mom_ch_ok: true,
                post: SpecPost::None,
            },
        ],
        // 7b. Mid-batch internal failure at i=1 -> commits 0..1, no poison, no quarantine!
        vec![
            SpecItem {
                content_len: 0,
                pre: SpecPre::None,
                ab_ch_ok: true,
                mom_ch_ok: true,
                post: SpecPost::None,
            },
            SpecItem {
                content_len: 1,
                pre: SpecPre::Internal,
                ab_ch_ok: true,
                mom_ch_ok: true,
                post: SpecPost::None,
            },
        ],
        // 8. Mid-batch ImportDeferred at i=1 -> commits 0..1, DeferSync without blocking Stage 4!
        vec![
            SpecItem {
                content_len: 0,
                pre: SpecPre::None,
                ab_ch_ok: true,
                mom_ch_ok: true,
                post: SpecPost::None,
            },
            SpecItem {
                content_len: 1,
                pre: SpecPre::ImportDeferred(30),
                ab_ch_ok: true,
                mom_ch_ok: true,
                post: SpecPost::None,
            },
        ],
        // 9. A wrong producer at i=1 whose ChangesHash is right -> commits 0..1, the peer is
        //    quarantined, the hash is not remembered!
        vec![
            clean,
            SpecItem {
                post: SpecPost::ProducerInvalid,
                ..clean
            },
        ],
        // 10. A wrong signature at i=1 -> the same!
        vec![
            clean,
            SpecItem {
                pre: SpecPre::StaticInvalid,
                ..clean
            },
        ],
        // 11. A verdict on the header at i=1 -> commits 0..1, quarantined AND remembered!
        vec![
            clean,
            SpecItem {
                pre: SpecPre::HeaderInvalid,
                ..clean
            },
        ],
    ];

    let mut bend_queries = Vec::new();
    let mut rust_lines = Vec::new();

    for (b_idx, batch) in batches.iter().enumerate() {
        // The node judges every momentum of a batch in which it has to refuse one. These are of
        // version 1, which it takes only without dynamic plasma.
        let judged = batch.iter().any(|item| item.verdicts() != [None, None]);
        let (_dir, chain, params) = open_test_chain(&format!("s2_{b_idx}"), 3, !judged);
        let node = NodeVerdicts::new(&chain, &params);
        let clock = SteppedClock::new();
        let base_instant = clock.now();
        let rejected = new_memory(&clock);

        let base_frontier = chain
            .get_frontier_momentum_store()
            .unwrap()
            .get_frontier_momentum()
            .unwrap()
            .unwrap();
        let base_id = base_frontier.identifier();

        let mut bend_items = Vec::new();
        let mut tracker = Stage4bBatchTracker::new(2);
        let insert = chain.acquire_insert("bend_sync_reorg s2");

        let mut prev_hash = base_frontier.hash;
        let mut prev_ts = base_frontier.timestamp_unix;
        let mut staged_count = 0usize;
        let mut items_for_reconcile: Vec<(String, DetailedMomentum, Stage4ItemOutcome)> =
            Vec::new();
        let mut serial_inputs: Vec<(DetailedMomentum, Patch, Patch, Hash, Hash, SpecItem)> =
            Vec::new();
        let mut stop_staging = false;

        for (i, item) in batch.iter().enumerate() {
            let h = base_frontier.height + 1 + i as u64;
            let pre_b = match item.pre {
                SpecPre::None => "M.PreNone{}".to_string(),
                SpecPre::HeaderInvalid => "M.PreHeaderInvalid{}".to_string(),
                SpecPre::StaticInvalid => "M.PreStaticInvalid{}".to_string(),
                SpecPre::VmRunPanic => "M.PreVmRunPanic{}".to_string(),
                SpecPre::Internal => "M.PreInternal{}".to_string(),
                SpecPre::ImportDeferred(u) => format!("M.PreImportDeferred{{{u}n}}"),
            };
            let post_b = match item.post {
                SpecPost::None => "M.PostNone{}".to_string(),
                SpecPost::ProducerInvalid => "M.PostProducerInvalid{}".to_string(),
            };
            bend_items.push(format!(
                "M.BatchItem{{{}n, {}n, {}n, {}, {}, {}, {}}}",
                h,
                100 + i,
                item.content_len,
                pre_b,
                bend_bool(item.ab_ch_ok),
                bend_bool(item.mom_ch_ok),
                post_b,
            ));

            // Construct real AccountBlocks (including a genuinely valid Ed25519 signature!) so
            // content_len > 0 exercises the real alternate-valid-signature path AND writes real
            // account-store entries into `mom_patch` so `Chain::add_momentum_transaction` prefetches them!
            let mut blocks = Vec::new();
            let mut headers = Vec::new();
            let mut mom_patch = Patch::new();
            mom_patch.put(&[0x99, i as u8], &[1, 2, 3]);
            let base_acct_h = chain
                .get_frontier_account_store(USER1.address)
                .frontier()
                .unwrap()
                .map_or(0, |b| b.height);
            let mut cur_acct_prev = chain
                .get_frontier_account_store(USER1.address)
                .frontier()
                .unwrap()
                .map_or(Hash::ZERO, |b| b.hash);
            for bi in 0..item.content_len {
                let mut ab = AccountBlock {
                    version: 1,
                    chain_identifier: chain.chain_identifier(),
                    block_type: BLOCK_TYPE_USER_SEND,
                    address: USER1.address,
                    to_address: USER2.address,
                    height: base_acct_h + 1 + bi,
                    previous_hash: cur_acct_prev,
                    token_standard: ZNN_TOKEN_STANDARD,
                    amount: WireInt::from_u64(1),
                    ..Default::default()
                };
                ab.hash = ab.compute_hash();
                ab.signature = USER1.sign(ab.hash.bytes()).to_vec();
                ab.public_key = USER1.public.to_vec();
                cur_acct_prev = ab.hash;
                let mut acct_kv = zenon_common::storage::MemKv::new();
                let mut acct_store =
                    zenon_chain::account::AccountStore::new(ab.address, &mut acct_kv);
                acct_store
                    .set_frontier(ab.identifier(), &ab.serialize().unwrap())
                    .unwrap();
                let mut acct_prefix = Vec::with_capacity(21);
                acct_prefix.push(0x03);
                acct_prefix.extend_from_slice(ab.address.bytes());
                for kv_item in zenon_common::storage::KvRead::iter_prefix(&acct_kv, &[]).unwrap() {
                    let (k, v) = kv_item.unwrap();
                    let mut full_k = acct_prefix.clone();
                    full_k.extend_from_slice(&k);
                    mom_patch.put(&full_k, &v);
                }
                headers.push(ab.header());
                blocks.push(ab);
            }
            let expected_mom_ch = if item.mom_ch_ok {
                mom_patch.hash()
            } else {
                Hash::new(b"alt-sig-mismatched-mom-changes-hash")
            };
            let timestamp = match item.pre {
                SpecPre::HeaderInvalid => prev_ts,
                _ => prev_ts + 10,
            };
            let mut m = make_signed_momentum(
                chain.chain_identifier(),
                h,
                prev_hash,
                timestamp,
                headers,
                expected_mom_ch,
            );
            let elected = !matches!(item.post, SpecPost::ProducerInvalid);
            let pillar = node.pillar(timestamp, elected);
            m.signature = pillar.sign(m.hash.bytes()).to_vec();
            m.public_key = pillar.public.to_vec();
            if matches!(item.pre, SpecPre::StaticInvalid) {
                m.signature[0] ^= 1;
            }
            let detailed = DetailedMomentum {
                momentum: m.clone(),
                account_blocks: blocks,
            };
            let ab_patch = Patch::new();
            let expected_ab_ch = if item.ab_ch_ok {
                ab_patch.hash()
            } else {
                Hash::new(b"tampered-ab-changes-hash")
            };
            serial_inputs.push((
                detailed.clone(),
                ab_patch.clone(),
                mom_patch.clone(),
                expected_ab_ch,
                expected_mom_ch,
                *item,
            ));

            if stop_staging {
                prev_hash = m.hash;
                prev_ts = m.timestamp_unix;
                continue;
            }

            let verdicts = if judged {
                [node.before_execution(&detailed), node.on_producer(&m)]
            } else {
                [None, None]
            };
            assert_eq!(verdicts, item.verdicts(), "batch #{b_idx}, item #{i}");
            let [before, after] = verdicts;
            // The tracker has a memory of its own to fill.
            let refused = |verdict| refuse(&new_memory(&clock), &detailed, verdict);

            let stop = before
                .map(refused)
                .or_else(|| stopped(m.identifier(), item.pre, base_instant));
            let outcome = match stop {
                Some(err) => {
                    stop_staging = true;
                    Stage4ItemOutcome::PreChangesHashErr(err)
                }
                None => {
                    chain
                        .add_momentum_transaction(
                            &insert,
                            MomentumTransaction::new(m.clone(), mom_patch.clone()),
                        )
                        .unwrap();
                    chain
                        .update_cache(&insert, &detailed, Some(&mom_patch))
                        .unwrap();
                    staged_count += 1;

                    tracker
                        .submit_hash_check(ChangesHashTask {
                            batch_index: i,
                            momentum_id: m.identifier(),
                            kind: ChangesHashKind::AccountBlock { block_index: 0 },
                            expected_hash: expected_ab_ch,
                            patch: ab_patch,
                        })
                        .unwrap();
                    tracker
                        .submit_hash_check(ChangesHashTask {
                            batch_index: i,
                            momentum_id: m.identifier(),
                            kind: ChangesHashKind::Momentum {
                                has_content: !m.content.0.is_empty(),
                            },
                            expected_hash: expected_mom_ch,
                            patch: mom_patch,
                        })
                        .unwrap();

                    match after {
                        None => Stage4ItemOutcome::Staged,
                        Some(verdict) => {
                            stop_staging = true;
                            Stage4ItemOutcome::PostChangesHashErr(refused(verdict))
                        }
                    }
                }
            };

            prev_hash = m.hash;
            prev_ts = m.timestamp_unix;
            items_for_reconcile.push(("peer-a".to_string(), detailed, outcome));
        }

        let out = tracker
            .reconcile_and_commit(
                &chain,
                &insert,
                &rejected,
                base_id,
                &items_for_reconcile,
                staged_count,
                true,
            )
            .unwrap();
        drop(insert);
        tracker.shutdown();

        // Independent real serial reference execution on a fresh concrete `Chain`:
        // verifies pre -> synchronous AB ChangesHash -> synchronous Momentum ChangesHash ->
        // post -> commit in strict height order without speculative staging or Stage-4b offload.
        let (_ser_dir, ser_chain, ser_params) =
            open_test_chain(&format!("s2_ser_{b_idx}"), 3, !judged);
        let ser_node = NodeVerdicts::new(&ser_chain, &ser_params);
        let ser_rejected = new_memory(&clock);
        let ser_insert = ser_chain.acquire_insert("bend_sync_reorg s2 serial ref");
        let mut ser_committed = 0usize;
        let mut ser_failed: Option<(usize, ProtocolError)> = None;
        for (i, (detailed, ab_patch, mom_patch, exp_ab_ch, exp_mom_ch, spec)) in
            serial_inputs.iter().enumerate()
        {
            let id = detailed.momentum.identifier();
            let ser_refuse = |verdict| refuse(&ser_rejected, detailed, verdict);
            let refused = if judged {
                ser_node.before_execution(detailed).map(ser_refuse)
            } else {
                None
            };
            let failed = refused.or_else(|| stopped(id, spec.pre, base_instant));
            let failed = failed.or_else(|| {
                if ab_patch.hash() != *exp_ab_ch {
                    let cause = ProtocolError::from(VmError::AutoReceiveChangesHashMismatch);
                    Some(ProtocolError::uncommitted_body(id, cause))
                } else if mom_patch.hash() != *exp_mom_ch {
                    Some(ser_refuse(VerifierError::MChangesHashInvalid))
                } else if judged {
                    ser_node.on_producer(&detailed.momentum).map(ser_refuse)
                } else {
                    None
                }
            });
            if let Some(err) = failed {
                ser_failed = Some((i, err));
                break;
            }
            ser_chain
                .add_momentum_transaction(
                    &ser_insert,
                    MomentumTransaction::new(detailed.momentum.clone(), mom_patch.clone()),
                )
                .unwrap();
            ser_chain
                .update_cache(&ser_insert, detailed, Some(mom_patch))
                .unwrap();
            ser_committed += 1;
        }
        drop(ser_insert);
        let ser_final_h = ser_chain
            .get_frontier_momentum_store()
            .unwrap()
            .get_frontier_momentum()
            .unwrap()
            .unwrap()
            .height;
        let ser_indexes_len = (ser_final_h - base_frontier.height) as usize;
        assert_eq!(ser_indexes_len, ser_committed);
        // What a failure means for the memory of refused hashes and for the peer.
        let disposition = |err: &ProtocolError, remembered: bool, blamed: bool| {
            let name = if let Some(until) = err.import_deferred_until() {
                format!("defer:{}", until.duration_since(base_instant).as_secs())
            } else if err.verifier_error().is_some_and(VerifierError::is_internal) {
                "nopenalty".to_string()
            } else if err.is_uncommitted_body() {
                "uncommitted".to_string()
            } else if remembered {
                "poison".to_string()
            } else {
                "quarantine".to_string()
            };
            let (pois, quar) = (bend_show(remembered), bend_show(blamed));
            format!("{name} pois {pois} quar {quar}")
        };
        let no_failure = "False:0:ok pois False quar False";
        let ser_out = match &ser_failed {
            None => no_failure.to_string(),
            Some((fi, err)) => {
                let remembered = ser_rejected.has(serial_inputs[*fi].0.momentum.hash);
                let disp = disposition(err, remembered, err.quarantines_peer());
                format!("True:{fi}:{disp}")
            }
        };

        let final_h = chain
            .get_frontier_momentum_store()
            .unwrap()
            .get_frontier_momentum()
            .unwrap()
            .unwrap()
            .height;
        let indexes_len = (final_h - base_frontier.height) as usize;
        assert_eq!(
            indexes_len, out.committed_prefix,
            "batch #{b_idx}: what is left on the chain is not the committed prefix"
        );
        assert_eq!(
            final_h, ser_final_h,
            "Stage-4b final height must match independent serial Chain run on batch #{b_idx}"
        );

        let par_out = match (&out.error, out.failed_index) {
            (None, None) => {
                assert!(out.control.is_none());
                no_failure.to_string()
            }
            (Some(err), Some(fi)) => {
                let key = items_for_reconcile[fi].1.momentum.hash;
                let remembered = rejected.has(key);
                assert_eq!(err.poisons_candidate_hash(), remembered);
                assert_eq!(ser_rejected.has(key), remembered);
                let blamed = match &out.control {
                    Some(PipelineControl::QuarantinePeer {
                        poisons_candidate_hash,
                        ..
                    }) => {
                        assert_eq!(*poisons_candidate_hash, remembered);
                        true
                    }
                    Some(PipelineControl::DeferSync { .. }) | None => {
                        assert_eq!(out.control.is_some(), err.is_import_deferred());
                        false
                    }
                };
                assert_eq!(err.quarantines_peer(), blamed);
                format!("True:{fi}:{}", disposition(err, remembered, blamed))
            }
            (error, index) => panic!("batch #{b_idx}: {error:?} at {index:?}"),
        };
        let ser_str = format!("{ser_committed}:{ser_indexes_len}:{ser_out}");
        let par_str = format!("{}:{indexes_len}:{par_out}", out.committed_prefix);

        bend_queries.push(format!("T.QStage4b{{[{}]}}", bend_items.join(", ")));
        rust_lines.push(format!("s4b ser {ser_str} par {par_str}"));
    }

    assert_traces_match("s2_stage4b", &bend_queries, &rust_lines);
}

// =============================================================================
// S3: Who Is Penalised, What Is Remembered & TTL Expiry
// =============================================================================

#[test]
fn bend_sync_reorg_s3_uncommitted_body_vm_run_panic_and_ttl_sets() {
    let mut bend_queries = Vec::new();
    let mut rust_lines = Vec::new();

    let empty_mom = make_signed_momentum(1, 10, Hash::ZERO, 1_700_000_010, Vec::new(), Hash::ZERO);
    let detailed_empty = DetailedMomentum {
        momentum: empty_mom.clone(),
        account_blocks: Vec::new(),
    };
    let mut nonempty_mom = empty_mom;
    nonempty_mom.content = MomentumContent(vec![AccountHeader {
        address: USER1.address,
        hash_height: HashHeight::new(Hash::new(b"blk1"), 1),
    }]);
    nonempty_mom.hash = nonempty_mom.compute_hash();
    let detailed_nonempty = DetailedMomentum {
        momentum: nonempty_mom,
        account_blocks: Vec::new(),
    };
    let mut detailed_forged = detailed_empty.clone();
    detailed_forged.momentum.previous_hash = Hash::new(b"unknown");

    // An account-block that fails with `cause`, as the bridge reports it.
    let block_failed = |cause: ProtocolError| {
        let id = detailed_nonempty.momentum.identifier();
        account_block_failure(id, BLOCK_TYPE_USER_SEND, cause)
    };
    let tagged = |cause: VerifierError| validation_failure(ProtocolError::from(cause));
    let shape = || ProtocolError::msg("shape");
    let ttl_secs = 3600u64;
    let cases: Vec<(&str, &DetailedMomentum, ProtocolError, u64)> = vec![
        // 1. Committed consensus failure (empty MChangesHashInvalid) -> active at ttl-1, expired at ttl!
        (
            "M.FailCommittedConsensus{}",
            &detailed_empty,
            tagged(VerifierError::MChangesHashInvalid),
            3599,
        ),
        (
            "M.FailCommittedConsensus{}",
            &detailed_empty,
            tagged(VerifierError::MChangesHashInvalid),
            3600,
        ),
        // 2. UncommittedBody (non-empty MChangesHashInvalid: alt-sig!) -> quarantines peer, NEVER poisons!
        (
            "M.FailUncommittedBody{}",
            &detailed_nonempty,
            tagged(VerifierError::MChangesHashInvalid),
            3599,
        ),
        (
            "M.FailUncommittedBody{}",
            &detailed_nonempty,
            tagged(VerifierError::MChangesHashInvalid),
            3600,
        ),
        // 3. UncommittedBody (AccountBlock signature invalid, unhashed field!) -> quarantines, NEVER poisons!
        (
            "M.FailUncommittedBody{}",
            &detailed_nonempty,
            block_failed(VerifierError::AbSignatureInvalid.into()),
            100,
        ),
        // 4. An account-block panics the VM -> quarantines, NEVER poisons!
        (
            "M.FailVmRunPanic{}",
            &detailed_nonempty,
            block_failed(VmError::VmRunPanic.into()),
            3599,
        ),
        (
            "M.FailVmRunPanic{}",
            &detailed_nonempty,
            block_failed(VmError::VmRunPanic.into()),
            3600,
        ),
        // 5. Internal / store error -> NEVER poisons, NEVER quarantines!
        (
            "M.FailInternalOrStore{}",
            &detailed_empty,
            tagged(VerifierError::Internal("disk io".into())),
            100,
        ),
        (
            "M.FailInternalOrStore{}",
            &detailed_nonempty,
            block_failed(ProtocolError::msg("redb: closed")),
            100,
        ),
        // A contract receive is executed by this node, so its panic is one as well.
        (
            "M.FailInternalOrStore{}",
            &detailed_nonempty,
            account_block_failure(
                detailed_nonempty.momentum.identifier(),
                BLOCK_TYPE_CONTRACT_RECEIVE,
                VmError::VmRunPanic.into(),
            ),
            100,
        ),
        // 6. Clock-dependent (MTimestampInTheFuture) -> quarantines, NEVER poisons!
        (
            "M.FailClockDependent{}",
            &detailed_empty,
            tagged(VerifierError::MTimestampInTheFuture),
            100,
        ),
        // 7. Context verdicts on an account-block -> quarantine, NEVER poison!
        (
            "M.FailContextVerdict{}",
            &detailed_nonempty,
            block_failed(VerifierError::AbPreviousMissing.into()),
            100,
        ),
        (
            "M.FailContextVerdict{}",
            &detailed_nonempty,
            block_failed(VerifierError::AbMaMissing.into()),
            100,
        ),
        (
            "M.FailContextVerdict{}",
            &detailed_nonempty,
            block_failed(VerifierError::AbFromBlockMissing.into()),
            100,
        ),
        // 8. Missing parent -> quarantines, and poisons only a hash its bytes have!
        (
            "M.FailMissingParent{True{}}",
            &detailed_empty,
            tagged(VerifierError::MPreviousMissing),
            100,
        ),
        (
            "M.FailMissingParent{False{}}",
            &detailed_forged,
            tagged(VerifierError::MPreviousMissing),
            100,
        ),
        // 9. Batch shape verdicts -> NEVER poison, and only one that does not chain quarantines!
        (
            "M.FailBatchNonContiguous{}",
            &detailed_empty,
            ProtocolError::batch_rejected(shape()),
            100,
        ),
        (
            "M.FailBatchMisplaced{}",
            &detailed_empty,
            ProtocolError::batch_misplaced(shape()),
            100,
        ),
        (
            "M.FailBatchInconclusive{}",
            &detailed_empty,
            ProtocolError::batch_inconclusive(shape()),
            100,
        ),
        // 10. Signed by the elected producer, but ahead of the clock -> NEVER poisons, NEVER quarantines!
        (
            "M.FailMomentumEarly{}",
            &detailed_empty,
            ProtocolError::MomentumEarly,
            100,
        ),
        // 11. Deferred import -> NEVER poisons, NEVER quarantines!
        (
            "M.FailImportDeferred{30n}",
            &detailed_nonempty,
            ProtocolError::import_deferred(tokio::time::Instant::now(), None),
            100,
        ),
    ];

    for (bend_kind, detailed, err, probe_offset) in cases {
        bend_queries.push(format!(
            "T.QGuard{{{}, 42n, 7n, 100n, {}n, {}n}}",
            bend_kind,
            ttl_secs,
            100 + probe_offset,
        ));

        let clock = SteppedClock::new();
        let rejected = RejectedCandidates::new(Duration::from_secs(ttl_secs), 64, clock.now_fn());
        let quarantine = PeerQuarantine::new(Duration::from_secs(ttl_secs), 64, clock.now_fn());

        let final_err = reject_if_validation_with(&rejected, detailed, err);

        let key = detailed.momentum.hash;
        let poisons = rejected.has(key);
        // The error alone cannot tell forged bytes.
        let forged = detailed.momentum.compute_hash() != detailed.momentum.hash;
        assert_eq!(poisons, !forged && final_err.poisons_candidate_hash());
        let quarantines = final_err.quarantines_peer();
        if quarantines {
            quarantine.add("peer-7");
        }
        let rej_now = rejected.has(key);
        let quar_now = quarantine.active("peer-7");

        clock.advance(Duration::from_secs(probe_offset));
        let rej_probe = rejected.has(key);
        let quar_probe = quarantine.active("peer-7");

        let b = |v: bool| if v { "True" } else { "False" };
        rust_lines.push(format!(
            "guard pois {} quar {} rej_now {} quar_now {} rej_probe {} quar_probe {}",
            b(poisons),
            b(quarantines),
            b(rej_now),
            b(quar_now),
            b(rej_probe),
            b(quar_probe),
        ));
    }

    assert_traces_match("s3_guard", &bend_queries, &rust_lines);
}

// =============================================================================
// S4: Strict > 30-Block Reorg Cap, Restore vs Prefix Keep & ImportDeferred
// =============================================================================

#[test]
fn bend_sync_reorg_s4_reorg_cap_restore_and_import_deferred() {
    let mut bend_queries = Vec::new();
    let mut rust_lines = Vec::new();

    let build_side_chain = |chain: &Chain,
                            target_h: u64,
                            prev_override: Option<Hash>,
                            len: usize,
                            fail_at: Option<usize>|
     -> Vec<DetailedMomentum> {
        let store = chain.get_frontier_momentum_store().unwrap();
        let (mut prev_hash, mut prev_ts) = if let Some(h) = prev_override {
            (h, 1_700_000_000)
        } else {
            let target = store.get_momentum_by_height(target_h).unwrap().unwrap();
            (target.hash, target.timestamp_unix)
        };
        let mut out = Vec::with_capacity(len);
        for i in 0..len {
            let h = target_h + 1 + i as u64;
            let ts = prev_ts + 11;
            let ch = if fail_at == Some(i) {
                Hash::new(b"bad-sidechain-changes-hash")
            } else {
                Patch::new().hash()
            };
            let m =
                make_signed_momentum(chain.chain_identifier(), h, prev_hash, ts, Vec::new(), ch);
            prev_hash = m.hash;
            prev_ts = ts;
            out.push(DetailedMomentum {
                momentum: m,
                account_blocks: Vec::new(),
            });
        }
        out
    };

    struct ReorgCase {
        tag: &'static str,
        target_exists: bool,
        target_hash_eq: bool,
        frontier_h: u64,
        target_h: u64,
        side_len: usize,
        fail_at: Option<usize>,
    }

    let reorg_cases = vec![
        // 1. Exact depth == 30 (frontier=35, target=5), fails after 31 committed > 30 -> KEPT prefix at 36!
        ReorgCase {
            tag: "d30_ok",
            target_exists: true,
            target_hash_eq: true,
            frontier_h: 35,
            target_h: 5,
            side_len: 32,
            fail_at: Some(31),
        },
        // 2. Depth == 31 (frontier=36, target=5) -> BatchMisplaced (strict > 30)!
        ReorgCase {
            tag: "d31_too_deep",
            target_exists: true,
            target_hash_eq: true,
            frontier_h: 36,
            target_h: 5,
            side_len: 32,
            fail_at: None,
        },
        // 3. Equal-length side-chain (frontier=10, target=5, tail=10) -> BatchInconclusive!
        ReorgCase {
            tag: "eq_len",
            target_exists: true,
            target_hash_eq: true,
            frontier_h: 10,
            target_h: 5,
            side_len: 5,
            fail_at: None,
        },
        // 4. Shorter side-chain (frontier=10, target=5, tail=8) -> BatchInconclusive!
        ReorgCase {
            tag: "shorter",
            target_exists: true,
            target_hash_eq: true,
            frontier_h: 10,
            target_h: 5,
            side_len: 3,
            fail_at: None,
        },
        // 5. Missing target (head.height == 1 -> parent height 0 does not exist in store) -> BatchMisplaced!
        ReorgCase {
            tag: "missing_target",
            target_exists: false,
            target_hash_eq: false,
            frontier_h: 10,
            target_h: 0,
            side_len: 2,
            fail_at: None,
        },
        // 6. Mismatched target hash -> BatchMisplaced!
        ReorgCase {
            tag: "bad_target_hash",
            target_exists: true,
            target_hash_eq: false,
            frontier_h: 10,
            target_h: 5,
            side_len: 6,
            fail_at: None,
        },
        // 7. Depth == 5 (frontier=10, target=5), fails at index 5 (committed == 5 == removed_len) -> RESTORES to 10!
        ReorgCase {
            tag: "fail_restore_eq",
            target_exists: true,
            target_hash_eq: true,
            frontier_h: 10,
            target_h: 5,
            side_len: 7,
            fail_at: Some(5),
        },
        // 8. Depth == 5 (frontier=10, target=5), fails at index 6 (committed == 6 > 5 removed_len) -> KEEPS prefix at 11!
        ReorgCase {
            tag: "fail_keep_gt",
            target_exists: true,
            target_hash_eq: true,
            frontier_h: 10,
            target_h: 5,
            side_len: 7,
            fail_at: Some(6),
        },
    ];

    for c in reorg_cases {
        let tail_h = c.target_h + c.side_len as u64;
        let committed_probe = c.fail_at.unwrap_or(0) as u64;
        bend_queries.push(format!(
            "T.QReorg{{{}, {}, {}n, {}n, {}n, {}n}}",
            bend_bool(c.target_exists),
            bend_bool(c.target_hash_eq),
            c.frontier_h,
            c.target_h,
            tail_h,
            committed_probe,
        ));

        let (_dir, chain, _consensus, bridge) = open_test_bridge(c.tag, c.frontier_h);
        let prev_override = if !c.target_exists || !c.target_hash_eq {
            Some(Hash::new(b"non-matching-prev-hash"))
        } else {
            None
        };
        let side: Vec<Arc<DetailedMomentum>> =
            build_side_chain(&chain, c.target_h, prev_override, c.side_len, c.fail_at)
                .into_iter()
                .map(Arc::new)
                .collect();
        let res = bridge.insert_chain(&side);
        let final_h = chain
            .get_frontier_momentum_store()
            .unwrap()
            .get_frontier_momentum()
            .unwrap()
            .unwrap()
            .height;

        let depth = c.frontier_h.saturating_sub(c.target_h);
        let (chk_str, fail_str) = match res.1 {
            Some(ref err) if err.is_batch_misplaced() => {
                assert_eq!(final_h, c.frontier_h);
                (
                    "misplaced".to_string(),
                    format!("restored:{}", c.frontier_h),
                )
            }
            Some(ref err) if err.is_batch_inconclusive() => {
                assert_eq!(final_h, c.frontier_h);
                (
                    "inconclusive".to_string(),
                    format!("restored:{}", c.frontier_h),
                )
            }
            Some(_) => {
                let kept_or_restored = if final_h > c.frontier_h {
                    format!("kept:{final_h}")
                } else {
                    assert_eq!(final_h, c.frontier_h);
                    format!("restored:{final_h}")
                };
                (format!("ok:{depth}"), kept_or_restored)
            }
            None => {
                assert_eq!(final_h, tail_h);
                (format!("ok:{depth}"), format!("kept:{final_h}"))
            }
        };
        rust_lines.push(format!("reorg chk {chk_str} fail {fail_str}"));
    }

    // --- 4b. Non-blocking ImportDeferred via REAL Stage4bBatchTracker + DeferSyncSchedule ---
    for (prefix_len, until_secs) in [(0u64, 30u64), (3u64, 45u64)] {
        let base_h = 10u64;
        bend_queries.push(format!(
            "T.QDefer{{{}n, {}n, 7n, {}n}}",
            base_h, prefix_len, until_secs
        ));

        let (_dir, chain, _params) =
            open_test_chain(&format!("s4_defer_{prefix_len}"), base_h, true);
        let clock = SteppedClock::new();
        let t0 = clock.now();
        let rejected = RejectedCandidates::new(Duration::from_secs(3600), 64, clock.now_fn());
        let mut tracker = Stage4bBatchTracker::new(2);
        let insert = chain.acquire_insert("bend_sync_reorg defer");

        let base_m = chain
            .get_frontier_momentum_store()
            .unwrap()
            .get_frontier_momentum()
            .unwrap()
            .unwrap();
        let mut prev_hash = base_m.hash;
        let mut prev_ts = base_m.timestamp_unix;
        let mut items = Vec::new();
        for i in 0..prefix_len {
            let h = base_h + 1 + i;
            let patch = Patch::new();
            let m = make_signed_momentum(
                chain.chain_identifier(),
                h,
                prev_hash,
                prev_ts + 10,
                Vec::new(),
                patch.hash(),
            );
            let detailed = DetailedMomentum {
                momentum: m.clone(),
                account_blocks: Vec::new(),
            };
            chain
                .add_momentum_transaction(
                    &insert,
                    MomentumTransaction::new(m.clone(), patch.clone()),
                )
                .unwrap();
            chain
                .update_cache(&insert, &detailed, Some(&patch))
                .unwrap();
            prev_hash = m.hash;
            prev_ts = m.timestamp_unix;
            items.push(("peer-7".to_string(), detailed, Stage4ItemOutcome::Staged));
        }
        let def_h = base_h + 1 + prefix_len;
        let def_m = make_signed_momentum(
            chain.chain_identifier(),
            def_h,
            prev_hash,
            prev_ts + 10,
            Vec::new(),
            Patch::new().hash(),
        );
        let def_detailed = DetailedMomentum {
            momentum: def_m,
            account_blocks: Vec::new(),
        };
        items.push((
            "peer-7".to_string(),
            def_detailed.clone(),
            Stage4ItemOutcome::PreChangesHashErr(ProtocolError::import_deferred(
                t0 + Duration::from_secs(until_secs),
                None,
            )),
        ));

        let out = tracker
            .reconcile_and_commit(
                &chain,
                &insert,
                &rejected,
                base_m.identifier(),
                &items,
                prefix_len as usize,
                true,
            )
            .unwrap();
        drop(insert);
        tracker.shutdown();

        let nf = chain
            .get_frontier_momentum_store()
            .unwrap()
            .get_frontier_momentum()
            .unwrap()
            .unwrap()
            .height;
        let err = out.error.as_ref().unwrap();
        let pois = err.poisons_candidate_hash();
        let quar = err.quarantines_peer();
        let key = def_detailed.momentum.hash;
        assert!(!rejected.has(key));

        let sched = DeferSyncSchedule::new(clock.now_fn());
        let (peer_num, resume_secs, from_h) = match out.control {
            Some(PipelineControl::DeferSync {
                peer,
                resume_at,
                from_height,
            }) => {
                assert_eq!(peer, "peer-7");
                sched.defer(peer, resume_at, from_height);
                assert!(sched.is_deferred("peer-7"));
                clock.advance(Duration::from_secs(until_secs));
                assert!(!sched.is_deferred("peer-7"));
                (7u64, resume_at.duration_since(t0).as_secs(), from_height)
            }
            other => panic!("expected DeferSync control, got {other:?}"),
        };
        let b = |v: bool| if v { "True" } else { "False" };
        rust_lines.push(format!(
            "defer nf {nf} blk False pois {} quar {} peer {peer_num} at {resume_secs} from {from_h}",
            b(pois),
            b(quar),
        ));
    }

    assert_traces_match("s4_reorg_defer", &bend_queries, &rust_lines);
}

// =============================================================================
// S5: Inbound Per-Peer Token Bucket (8x DB-Miss Cost, 4 s Pacing, Bounded Debt)
// =============================================================================

/// `idle` nanoseconds after the step before.
#[derive(Clone, Copy)]
enum BudgetStep {
    /// A request for `cost` lookups. Its wait, if any, ends `late` nanoseconds after its time.
    Admit { idle: u64, cost: u64, late: u64 },
    /// `misses` hashes of an admitted request turned out to be unknown.
    Misses { idle: u64, misses: u64 },
}

/// Lookup rate, burst and largest debt.
type LookupLimits = (u64, u64, u64);

/// A Bend literal goes up to `u32::MAX`.
fn bend_big_nat(n: u64) -> String {
    let billion = 1_000_000_000;
    if n <= u64::from(u32::MAX) {
        return format!("{n}n");
    }
    format!(
        "Nat.add(Nat.mul({}n, {billion}n), {}n)",
        n / billion,
        n % billion
    )
}

fn budget_query((rate, burst, max_debt): LookupLimits, steps: &[BudgetStep]) -> String {
    let steps: Vec<String> = steps
        .iter()
        .map(|step| match *step {
            BudgetStep::Admit { idle, cost, late } => format!(
                "T.BudgetAdmit{{{}, {cost}n, {}}}",
                bend_big_nat(idle),
                bend_big_nat(late)
            ),
            BudgetStep::Misses { idle, misses } => {
                format!("T.BudgetMisses{{{}, {misses}n}}", bend_big_nat(idle))
            }
        })
        .collect();
    format!(
        "T.QBudget{{{rate}n, {burst}n, {max_debt}n, 1000000000n, [{}]}}",
        steps.join(", ")
    )
}

/// What the real budget makes of `steps`, starting full. The clock moves only between the steps
/// and by what a request waits.
async fn budget_trace((rate, burst, max_debt): LookupLimits, steps: &[BudgetStep]) -> String {
    let clock = SteppedClock::new();
    let waited = Arc::new(AtomicU64::new(0));
    let late = Arc::new(AtomicU64::new(0));
    let wait: WaitFn = {
        let (clock, waited, late) = (Arc::clone(&clock), Arc::clone(&waited), Arc::clone(&late));
        Arc::new(move |wait| {
            waited.fetch_add(wait.as_nanos() as u64, Ordering::Relaxed);
            clock.advance(wait + Duration::from_nanos(late.load(Ordering::Relaxed)));
            Box::pin(async { Ok(()) })
        })
    };
    let config = BudgetConfig {
        lookup_rate: rate,
        lookup_burst: burst,
        lookup_max_debt: max_debt,
        ..BudgetConfig::default()
    };
    let budget = RequestBudget::new("peer", config, Some(clock.now_fn()), wait);

    let mut trace = String::from("budget");
    for step in steps {
        waited.store(0, Ordering::Relaxed);
        let (result, done, failed) = match *step {
            BudgetStep::Admit {
                idle,
                cost,
                late: by,
            } => {
                clock.advance(Duration::from_nanos(idle));
                late.store(by, Ordering::Relaxed);
                let result = budget.admit_or_pace(cost, 0).await;
                let waited = waited.load(Ordering::Relaxed);
                (result, format!("served:{waited}"), "refused")
            }
            BudgetStep::Misses { idle, misses } => {
                clock.advance(Duration::from_nanos(idle));
                // As the handler does: the lookup itself is paid already.
                let more = (REQUEST_MISS_COST - 1) * misses;
                let result = budget.settle_post_work(more, 0).await;
                assert_eq!(waited.load(Ordering::Relaxed), 0, "misses never wait");
                (result, "settled".to_string(), "exceeded")
            }
        };
        let outcome = match result {
            Ok(()) => done,
            Err(err) => {
                assert!(err.is_request_budget_exceeded(), "{err}");
                failed.to_string()
            }
        };
        trace.push_str(&format!(" {outcome}:{}", budget.lookup_tokens()));
    }
    trace
}

/// `count` steps that visit every outcome often. The same ones each time.
fn random_budget_steps(seed: u64, (_, burst, _): LookupLimits, count: usize) -> Vec<BudgetStep> {
    let mut state = seed;
    let mut up_to = move |n: u64| {
        state = state
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        (state >> 33) % (n + 1)
    };
    (0..count)
        .map(|_| {
            let longest = [0, 0, 400_000, 2_500_000_000][up_to(3) as usize];
            let idle = up_to(longest);
            if up_to(3) == 0 {
                let misses = 1 + up_to(burst / 16);
                return BudgetStep::Misses { idle, misses };
            }
            let most = [burst / 8, burst / 2, burst, burst + 1][up_to(3) as usize];
            let cost = up_to(most);
            let late = up_to(1) * up_to(40_000_000);
            BudgetStep::Admit { idle, cost, late }
        })
        .collect()
}

#[tokio::test]
async fn bend_sync_reorg_s5_request_budget_8x_miss_penalty() {
    // The law has 8 and 4 seconds in it. go-zenon-v1 sets the others.
    assert_eq!(REQUEST_MISS_COST, 8);
    assert_eq!(MAX_PACE_WAIT, Duration::from_secs(4));
    assert_eq!(REQUEST_LOOKUP_RATE, 8192);
    assert_eq!(REQUEST_LOOKUP_BURST, 32_768);
    assert_eq!(REQUEST_LOOKUP_MAX_DEBT, 32_768);

    let admit = |cost| BudgetStep::Admit {
        idle: 0,
        cost,
        late: 0,
    };
    let after = |idle, cost, late| BudgetStep::Admit { idle, cost, late };
    let misses = |misses| BudgetStep::Misses { idle: 0, misses };
    let second = 1_000_000_000;

    let limits = (
        REQUEST_LOOKUP_RATE,
        REQUEST_LOOKUP_BURST,
        REQUEST_LOOKUP_MAX_DEBT,
    );
    let more_debt = (REQUEST_LOOKUP_RATE, REQUEST_LOOKUP_BURST, 65_536);
    let mut cases: Vec<(LookupLimits, Vec<BudgetStep>)> = vec![
        // A hit, and a miss with and without the tokens for it. The next request waits for them.
        (limits, vec![admit(32_761), admit(1)]),
        (limits, vec![admit(32_760), admit(1), misses(1)]),
        (limits, vec![admit(32_761), admit(1), misses(1), admit(1)]),
        (limits, vec![admit(32_768), admit(1), misses(1), admit(8)]),
        // The refill of one second, and of ten, which is more than the burst.
        (limits, vec![admit(32_768), after(second, 1, 0), misses(1)]),
        (limits, vec![admit(32_668), after(second, 8, 0)]),
        (limits, vec![admit(32_768), after(10 * second, 8, 0)]),
        // Half a token twice is one.
        (
            limits,
            vec![admit(32_768), after(61_036, 0, 0), after(61_036, 1, 0)],
        ),
        // Exactly four seconds, also when the wait ends late, and one token more.
        (limits, vec![admit(32_768), admit(32_768), admit(1)]),
        (
            limits,
            vec![admit(32_768), after(0, 32_768, 1_000_000), admit(1)],
        ),
        (
            limits,
            vec![admit(32_767), admit(2), misses(1), admit(32_762)],
        ),
        // Down to the largest debt and one below it. Both refusals leave the bucket there.
        (limits, vec![admit(32_768), misses(4_681), misses(1)]),
        (
            limits,
            vec![admit(32_767), misses(4_681), admit(1), admit(1)],
        ),
        // More than the bucket ever holds is refused, however little debt it makes.
        (limits, vec![admit(32_769), admit(1)]),
        // With more debt allowed than four seconds refill, a request runs into it.
        (
            more_debt,
            vec![admit(32_768), misses(1), admit(32_762), admit(32_767)],
        ),
        (more_debt, vec![admit(32_768), misses(4_682), admit(32_763)]),
        // A burst below the cost of a miss, and no refill at all.
        ((8192, 4, 4), vec![admit(8), admit(1)]),
        ((0, 32_768, 32_768), vec![admit(32_761), admit(8), admit(0)]),
    ];
    let small = [(3, 40, 25), (3, 40, 11), (0, 40, 25), (1_000, 40, 5_000)];
    for (seed, limits) in [limits, more_debt].into_iter().chain(small).enumerate() {
        for round in 0..4 {
            let steps = random_budget_steps(100 * seed as u64 + round, limits, 14);
            cases.push((limits, steps));
        }
    }

    let mut bend_queries = Vec::new();
    let mut rust_lines = Vec::new();
    for (limits, steps) in &cases {
        bend_queries.push(budget_query(*limits, steps));
        rust_lines.push(budget_trace(*limits, steps).await);
    }
    assert_traces_match("s5_budget", &bend_queries, &rust_lines);
    let seen = rust_lines.join(" ");
    for outcome in ["served:0:-", "served:4000000000:", "refused:", "exceeded:"] {
        assert!(seen.contains(outcome), "no step ends as {outcome}");
    }
}

// =============================================================================
// S6: Relayed Momentums & Momentums Ahead Of The Clock
// =============================================================================

#[derive(Debug)]
struct RemoteStub(NodeId);

impl std::fmt::Display for RemoteStub {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.0)
    }
}

impl P2pPeer for RemoteStub {
    fn id(&self) -> NodeId {
        self.0
    }
    fn name(&self) -> String {
        "stub".into()
    }
    fn caps(&self) -> Vec<Cap> {
        Vec::new()
    }
    fn remote_addr(&self) -> RemoteAddr {
        RemoteAddr::Custom {
            network: "tcp".into(),
            addr: "0.0.0.0:0".into(),
        }
    }
    fn disconnect(&self, _: DiscReason) {}
}

/// How the peer hands over the momentum.
#[derive(Clone, Copy, PartialEq)]
enum Arrival {
    OnRequest,
    PassedOn,
}

/// What is wrong with the momentum.
#[derive(Clone, Copy, PartialEq)]
enum Flaw {
    /// It is ahead of the clock, and signed by the elected producer or not. `Undecided`: the node
    /// can't tell who is elected.
    Early,
    EarlyBySomeoneElse,
    EarlyAndAltered,
    EarlyUndecided,
    /// It is due, but its changes hash is not that of an empty momentum.
    ChangesHash,
    /// Nothing, but the node can't tell who is elected.
    Undecided,
}

const FLAWS: [(Flaw, &str); 6] = [
    (Flaw::Early, "M.Early.failure(M.MadeByElected{})"),
    (Flaw::EarlyBySomeoneElse, "M.Early.failure(M.Forged{})"),
    (Flaw::EarlyAndAltered, "M.Early.failure(M.Forged{})"),
    (Flaw::EarlyUndecided, "M.Early.failure(M.Undecided{})"),
    (Flaw::ChangesHash, "M.FailCommittedConsensus{}"),
    (Flaw::Undecided, "M.FailInternalOrStore{}"),
];

/// The next momentum of `chain`, with the flaw.
fn flawed_momentum(chain: &Chain, flaw: Flaw) -> DetailedMomentum {
    let store = chain.get_frontier_momentum_store().unwrap();
    let head = store.get_frontier_momentum().unwrap().unwrap();
    let due = matches!(flaw, Flaw::ChangesHash | Flaw::Undecided);
    let timestamp = if due {
        head.timestamp_unix + 10
    } else {
        chain.params().clock.now_unix() as u64 + 30
    };
    let changes_hash = if flaw == Flaw::ChangesHash {
        Hash::new(b"other")
    } else {
        Patch::new().hash()
    };
    let mut momentum = make_signed_momentum(
        chain.chain_identifier(),
        head.height + 1,
        head.hash,
        timestamp,
        Vec::new(),
        changes_hash,
    );
    match flaw {
        Flaw::EarlyBySomeoneElse => {
            momentum.signature = PILLAR2.sign(momentum.hash.bytes()).to_vec();
            momentum.public_key = PILLAR2.public.to_vec();
        }
        Flaw::EarlyAndAltered => momentum.signature[0] ^= 1,
        _ => {}
    }
    DetailedMomentum {
        momentum,
        account_blocks: Vec::new(),
    }
}

/// The next message with this code.
async fn receive(remote: &MsgPipeRw, code: u64) -> Vec<u8> {
    loop {
        let mut msg = remote.read_msg().await.expect("the connection is open");
        let raw = msg.read_all();
        if msg.code == code {
            return raw;
        }
    }
}

/// Whether a real node remembers the hash of the momentum, and whether it quarantines the peer.
async fn receive_trace(tag: &str, how: Arrival, flaw: Flaw) -> String {
    let (_dir, chain, consensus, bridge) = open_test_bridge(tag, 5);
    let detailed = flawed_momentum(&chain, flaw);
    let undecided = matches!(flaw, Flaw::EarlyUndecided | Flaw::Undecided);
    consensus.down.store(undecided, Ordering::Relaxed);

    let pm = ProtocolManager::new(1, 1, bridge.clone());
    pm.fetcher().start();
    let (remote, net) = msg_pipe();
    let stub = Arc::new(RemoteStub(NodeId([7; 64])));
    let peer = pm.new_peer(u64::from(PROTOCOL_VERSIONS[0]), 1, stub, net);
    let handled = tokio::spawn({
        let (pm, peer) = (Arc::clone(&pm), Arc::clone(&peer));
        async move { pm.handle(peer).await }
    });
    let (td, current_block, genesis_block) = bridge.status().unwrap();
    let status = StatusData {
        protocol_version: PROTOCOL_VERSIONS[0],
        network_id: 1,
        td,
        current_block,
        genesis_block,
    };
    receive(&remote, STATUS_MSG).await;
    let send = |code, raw| remote.write_msg(Msg::from_bytes(code, raw));
    send(STATUS_MSG, status.rlp_encode()).await.unwrap();

    let hash = detailed.momentum.hash;
    if how == Arrival::OnRequest {
        let announced = encode_hash_list(&[hash]);
        send(NEW_BLOCK_HASHES_MSG, announced).await.unwrap();
        let asked = receive(&remote, GET_BLOCKS_MSG).await;
        assert_eq!(decode_hash_list(&asked, 1).unwrap(), [hash]);
        let reply = encode_detailed_momentums(std::slice::from_ref(&detailed)).unwrap();
        send(BLOCKS_MSG, reply).await.unwrap();
    } else {
        let raw = encode_detailed_momentum(&detailed).unwrap();
        send(NEW_BLOCK_MSG, raw).await.unwrap();
    }
    // The time of the runtime stands still as long as anything is left to do.
    tokio::time::sleep(Duration::from_secs(1)).await;
    let quarantined = pm.quarantined(&peer.id);
    let dropped = pm.peers().peer(&peer.id).is_none();
    assert_eq!(dropped, quarantined, "only then it is dropped");
    pm.stop().await;
    handled.abort();

    let (_, refused) = bridge.insert_chain(&[Arc::new(detailed)]);
    let refused = refused.expect("it is as bad as before");
    format!(
        "recv rej {} quar {}",
        bend_show(refused.is_side_chain_known_invalid()),
        bend_show(quarantined),
    )
}

#[derive(Clone, Copy)]
enum HeadStep {
    /// The peer passes on a momentum on top of one at this height.
    Relay(u64),
    /// A momentum of this height that it passed on was not imported.
    LeftOut(u64),
}

/// Local heights the head of a peer is looked at from.
const LOCAL_HEIGHTS: std::ops::Range<u64> = 0..8;

fn head_query(held: u64, steps: &[HeadStep]) -> String {
    let steps: Vec<String> = steps
        .iter()
        .map(|step| match step {
            HeadStep::Relay(parent) => format!("T.HeadRelay{{{parent}n}}"),
            HeadStep::LeftOut(height) => format!("T.HeadLeftOut{{{height}n}}"),
        })
        .collect();
    let locals: Vec<String> = LOCAL_HEIGHTS.map(|local| format!("{local}n")).collect();
    format!(
        "T.QHead{{{held}n, [{}], [{}]}}",
        locals.join(", "),
        steps.join(", ")
    )
}

/// What a real node that knows only this peer makes of it at each of the local heights.
fn head_trace(held: u64, steps: &[HeadStep]) -> String {
    let (_remote, net) = msg_pipe();
    let version = u64::from(PROTOCOL_VERSIONS[0]);
    let stub = Arc::new(RemoteStub(NodeId([7; 64])));
    let peer = Arc::new(Peer::new(version, 1, stub, net));
    peer.advance_head(Hash::new(b"held"), held);

    let local = Arc::new(AtomicU64::new(0));
    let height = Arc::clone(&local);
    let downloader = Downloader::new(DownloaderConfig {
        height: Arc::new(move || height.load(Ordering::Relaxed)),
        has_momentum: Arc::new(|_| false),
        import: Arc::new(|_, _| unreachable!("no session is started")),
        quarantine: Arc::new(PeerQuarantine::new(Duration::from_secs(1), 1, tokio_now())),
        spill_dir: None,
        min_peers: 1,
        drop_peer: Arc::new(|id| panic!("{id} is dropped")),
        reject_peer: Arc::new(|id, err| panic!("{id} is refused: {err}")),
        fatal: Arc::new(|code, msg| panic!("unexpected fatal handler ({code}): {msg}")),
        now: tokio_now(),
    });
    downloader.register_peer(Arc::clone(&peer) as Arc<dyn SyncPeer>);

    let mut trace = String::from("head");
    for step in steps {
        match *step {
            HeadStep::Relay(parent) => {
                let previous = Hash::new(&parent.to_be_bytes());
                let height = parent + 1;
                let relayed =
                    make_signed_momentum(1, height, previous, height, Vec::new(), Hash::ZERO);
                peer.set_relayed(&relayed);
            }
            HeadStep::LeftOut(height) => peer.set_relayed_unimported(height),
        }
        trace.push(' ');
        for height in LOCAL_HEIGHTS {
            local.store(height, Ordering::Relaxed);
            let behind = match downloader.sync_info().state {
                SyncState::Syncing => true,
                SyncState::SyncDone => false,
                other => panic!("unexpected state {other:?}"),
            };
            let has_goal = downloader.select_sync_peer().is_some();
            trace.push(match (behind, has_goal) {
                (true, true) => 'b',
                (false, true) => 's',
                (false, false) => '-',
                (true, false) => panic!("behind a peer that is not asked"),
            });
        }
    }
    trace
}

#[tokio::test(start_paused = true)]
async fn bend_sync_reorg_s6_relayed_momentums() {
    let mut bend_queries = Vec::new();
    let mut rust_lines = Vec::new();
    for (how, bend_how) in [
        (Arrival::OnRequest, "M.OnRequest{}"),
        (Arrival::PassedOn, "M.PassedOn{}"),
    ] {
        for (n, (flaw, bend_fail)) in FLAWS.into_iter().enumerate() {
            bend_queries.push(format!(
                "T.QReceive{{{bend_how}, {bend_fail}, 42n, 7n, 100n, 3600n}}"
            ));
            let tag = format!("s6_{}_{n}", u8::from(how == Arrival::PassedOn));
            rust_lines.push(receive_trace(&tag, how, flaw).await);
        }
    }
    assert_traces_match("s6_receive", &bend_queries, &rust_lines);

    let every_step = || (0..6).flat_map(|h| [HeadStep::Relay(h), HeadStep::LeftOut(h + 1)]);
    let mut cases = Vec::new();
    for first in every_step() {
        for second in every_step() {
            cases.push((0, vec![first, second, HeadStep::LeftOut(4)]));
            cases.push((3, vec![first, second, HeadStep::Relay(2)]));
        }
    }
    let mut rng = WyRand::from_seed(6);
    for _ in 0..40 {
        let steps: Vec<HeadStep> = (0..12)
            .map(|_| {
                let height = rng.range_u64(0, 5);
                if rng.range_u64(0, 1) == 0 {
                    HeadStep::Relay(height)
                } else {
                    HeadStep::LeftOut(height + 1)
                }
            })
            .collect();
        cases.push((rng.range_u64(0, 3), steps));
    }
    let bend_queries: Vec<String> = cases
        .iter()
        .map(|(held, steps)| head_query(*held, steps))
        .collect();
    let rust_lines: Vec<String> = cases
        .iter()
        .map(|(held, steps)| head_trace(*held, steps))
        .collect();
    assert_traces_match("s6_head", &bend_queries, &rust_lines);
    assert!(rust_lines.iter().any(|line| line.contains("bs-")));
}
