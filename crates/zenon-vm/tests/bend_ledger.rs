//! Live differential parity between the formal Bend 2.0.40 `ledger` model
//! (`test/bend/ledger/{ledger,trace}.bend`, 20 Lean-verified laws) and the real Rust
//! `zenon-vm` + `zenon-chain` + `zenon-consensus` + `zenon-store` execution pipeline:
//!
//! 1. `bend_ledger_scripted_and_random_parity`: all 6 scripted ledger scenarios (`overspend`,
//!    `overspend-unconfirmed`, `double-receive`, `two-receivers`, `receive-unconfirmed`,
//!    `fork-confirmed`) plus 24 deterministic `WyRand`-seeded 16-step random sequences verified
//!    line-for-line against live `test/bend/ledger/trace.bend` (native or Docker via `BEND_MODE`).
//! 2. `bend_ledger_replacement_spends_once`: 12 rounds of same-height competing sends in real
//!    `AccountPool` proving spend-once conservation (loser rejected with `AbFromBlockMissing`,
//!    winner receivable exactly once, second receive rejected with `AbFromBlockAlreadyReceived`).
//! 3. `bend_ledger_rollback_keeps_total`: send -> tick -> receive -> `Chain::rollback_to` ->
//!    verify total value conservation (accounts + in-transit) across rollback and subsequent ticks.
//! 4. `bend_ledger_exec_error_3way_separation`: proves the C2 3-way `ExecError` boundary:
//!    ledger/contract rejections -> `ExecError::Revert` / `VerifierError` (never `VmRunPanic` or
//!    `FatalStore`); `UserVmCtx` balance underflow/overflow -> `ExecError::VmRunPanic`; non-fatal
//!    `StoreError`/`KvError` -> `ExecError::Internal`; `KvError::Io`/`Corrupt` through
//!    `KvStateSnapshot` + `FlatOverlay` + `UserVmCtx` -> `ExecError::FatalStore`.

#![forbid(unsafe_code)]

use std::collections::HashSet;
use std::env;
use std::fmt;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;

use zenon_abi::abi::GoString;
use zenon_abi::constants::{VmError, ACCOUNT_BLOCK_BASE_PLASMA};
use zenon_abi::definition::{DelegationInfo, FusedAmount, PillarInfo, NORMAL_PILLAR_TYPE};
use zenon_chain::momentum::MomentumStore;
use zenon_chain::{Chain, Genesis};
use zenon_common::crypto::{ed25519_pubkey_to_address, ed25519_public_key, ed25519_sign};
use zenon_common::fs_lock::ScratchDir;
use zenon_common::math::{WireInt, I512, U256};
use zenon_common::params::ProtocolParams;
use zenon_common::rand::WyRand;
use zenon_common::storage::{KvError, KvIter, KvRead};
use zenon_common::time::{unix_secs_to_system_time, Clock, MockClock};
use zenon_common::types::{
    AccountHeader, Address, Hash, HashHeight, ZenonTokenStandard, PILLAR_CONTRACT, PLASMA_CONTRACT,
    ZNN_TOKEN_STANDARD,
};
use zenon_consensus::{Consensus, ConsensusImpl};
use zenon_nom::{
    AccountBlock, DetailedMomentum, Momentum, MomentumContent, MomentumTransaction,
    BLOCK_TYPE_GENESIS_RECEIVE, BLOCK_TYPE_USER_RECEIVE, BLOCK_TYPE_USER_SEND,
};
use zenon_store::{FlatOverlay, Patch, StateView, StoreConfig, StoreError, VersionedStore};
use zenon_vm::{
    new_supervisor_with_params, ExecError, GenesisVmCtx, KvStateSnapshot, SignFunc, Supervisor,
    UserVmCtx, VerifierError, VmExecError,
};

const CHAIN_ID: u64 = 100;
const GENESIS_UNIX: u64 = 1_600_000_000;
const INITIAL_BALANCE: u64 = 12_000;
/// 1,000 QSR in smallest units -> saturates `MAX_FUSION_PLASMA_FOR_ACCOUNT` so user sends/receives
/// execute with fused plasma without needing PoW.
const INITIAL_FUSED_QSR: u64 = 1_000 * 100_000_000;
/// Producer delegation weight for the single genesis pillar (`15,000 ZNN`, disjoint from users).
const GENESIS_PILLAR_ZNN: u64 = 15_000 * 100_000_000;

const BEND_HEADER: &str = "\
import Base
import ./ledger/ledger.bend as L
import ./ledger/trace.bend as T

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
                "BEND_IMAGE={explicit} is not present in local Docker image cache (build via test/bend/Dockerfile)"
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
        "Bend 2.0.40 unavailable: install native bend (`BEND_BIN`/`BEND_HOME`) or build local Docker image `zenon-rs-bend:2.0.40` / `go-zenon-bend:2.0.40`"
    );
}

fn run_bend_ledger(name: &str, program: &str, expected_lines: usize) -> Vec<String> {
    let here = bend_dir();
    let scratch =
        ScratchDir::new(&format!("zenon_vm_bend_ledger_{name}")).expect("create scratch dir");
    let dst_rule = scratch.path().join("ledger");
    fs::create_dir_all(&dst_rule).expect("create ledger dir in scratch");
    for fname in ["ledger.bend", "trace.bend"] {
        fs::copy(here.join("ledger").join(fname), dst_rule.join(fname))
            .expect("copy ledger .bend file");
    }
    fs::write(scratch.path().join("run.bend"), program).expect("write run.bend");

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
        let mount = format!("{}:/work:ro", scratch.path().display());
        Command::new("docker")
            .args([
                "run",
                "--rm",
                "--network",
                "none",
                "--entrypoint",
                "bend",
                "-v",
                &mount,
                "-w",
                "/work",
                &image,
                "run.bend",
            ])
            .output()
            .expect("spawn docker bend")
    };

    assert!(
        output.status.success(),
        "bend run.bend failed (status {:?}):\nstdout:\n{}\nstderr:\n{}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );

    let stdout = String::from_utf8(output.stdout).expect("bend stdout is UTF-8");
    let lines: Vec<String> = stdout.lines().map(ToString::to_string).collect();
    assert_eq!(
        lines.len(),
        expected_lines,
        "expected {expected_lines} trace lines, got {}: stdout={stdout:?}",
        lines.len()
    );
    lines
}

fn bend_nat(n: u64) -> String {
    format!("{n}n")
}

fn bend_nat_list(xs: &[u64]) -> String {
    let items: Vec<String> = xs.iter().map(|&x| bend_nat(x)).collect();
    format!("[{}]", items.join(", "))
}

fn env_u64(var: &str, default: u64) -> u64 {
    env::var(var)
        .ok()
        .and_then(|s| s.parse::<u64>().ok())
        .unwrap_or(default)
}

fn u256_to_bend_u64(v: U256, label: &str) -> u64 {
    let limit = U256::from_u64((1u64 << 47) - 1);
    assert!(
        v <= limit,
        "{label}: balance {v} exceeds Bend Nat limit (< 2^47)"
    );
    v.low_u64()
}

// =============================================================================
// Deterministic Ed25519 Keys & Minimal Real Genesis (zero zenon-wallet/genesis)
// =============================================================================

#[derive(Clone)]
struct TestKey {
    seed: [u8; 32],
    public: [u8; 32],
    address: Address,
}

impl TestKey {
    fn from_tag(tag: u8) -> Self {
        let mut seed = [0u8; 32];
        for (i, b) in seed.iter_mut().enumerate() {
            *b = tag.wrapping_mul(31).wrapping_add(i as u8);
        }
        let public = ed25519_public_key(&seed);
        let address = ed25519_pubkey_to_address(&public);
        Self {
            seed,
            public,
            address,
        }
    }

    fn sign(&self, msg: &[u8]) -> [u8; 64] {
        ed25519_sign(&self.seed, msg)
    }

    fn signer(&self) -> Box<SignFunc> {
        let seed = self.seed;
        let public = self.public;
        let address = self.address;
        Box::new(move |msg: &[u8]| {
            let sig = ed25519_sign(&seed, msg);
            Ok((sig.to_vec(), address, public.to_vec()))
        })
    }
}

struct LedgerGenesis {
    chain_id: u64,
    tx: MomentumTransaction,
}

impl Genesis for LedgerGenesis {
    fn chain_identifier(&self) -> u64 {
        self.chain_id
    }

    fn is_genesis_momentum(&self, hash: Hash) -> bool {
        self.tx.momentum.hash == hash
    }

    fn get_genesis_momentum(&self) -> Momentum {
        self.tx.momentum.clone()
    }

    fn get_genesis_transaction(&self) -> MomentumTransaction {
        self.tx.clone()
    }

    fn get_spork_address(&self) -> Option<Address> {
        None
    }
}

fn build_genesis_account_block(
    address: Address,
    chain_id: u64,
    params: &Arc<ProtocolParams>,
    init_state: impl FnOnce(&mut GenesisVmCtx<'static>),
) -> (AccountHeader, Patch) {
    let mut ctx = GenesisVmCtx::with_params(address, Arc::clone(params));
    init_state(&mut ctx);
    let mut block = AccountBlock {
        version: 1,
        chain_identifier: chain_id,
        block_type: BLOCK_TYPE_GENESIS_RECEIVE,
        address,
        height: 1,
        amount: WireInt::ZERO,
        ..AccountBlock::default()
    };
    block.changes_hash = ctx.changes_hash();
    block.hash = block.compute_hash();
    let encoded = block.serialize().expect("serialize genesis account block");
    ctx.account_store_mut()
        .set_frontier(block.identifier(), &encoded)
        .expect("set_frontier genesis account block");
    let patch = ctx.changes();
    (block.header(), patch)
}

impl LedgerGenesis {
    fn build(users: &[TestKey; 4], producer: &TestKey, params: &Arc<ProtocolParams>) -> Arc<Self> {
        let user0_entry = build_genesis_account_block(users[0].address, CHAIN_ID, params, |ctx| {
            ctx.set_balance(ZNN_TOKEN_STANDARD, U256::from_u64(INITIAL_BALANCE))
                .expect("seed user0 ZNN balance");
        });

        let producer_entry =
            build_genesis_account_block(producer.address, CHAIN_ID, params, |ctx| {
                ctx.set_balance(ZNN_TOKEN_STANDARD, U256::from_u64(GENESIS_PILLAR_ZNN))
                    .expect("seed producer ZNN balance");
            });

        let plasma_entry = build_genesis_account_block(PLASMA_CONTRACT, CHAIN_ID, params, |ctx| {
            let mut storage = ctx.storage_mut();
            for u in users {
                let fused = FusedAmount {
                    beneficiary: u.address,
                    amount: I512::from_u64(INITIAL_FUSED_QSR),
                };
                fused.save(&mut storage).expect("seed user fused plasma");
            }
        });

        let pillar_entry = build_genesis_account_block(PILLAR_CONTRACT, CHAIN_ID, params, |ctx| {
            let mut storage = ctx.storage_mut();
            let name = GoString::from("genesis-pillar");
            let pillar = PillarInfo {
                name: name.clone(),
                block_producing_address: producer.address,
                reward_withdraw_address: producer.address,
                stake_address: producer.address,
                amount: I512::from_u64(GENESIS_PILLAR_ZNN),
                registration_time: GENESIS_UNIX as i64,
                revoke_time: 0,
                give_block_reward_percentage: 0,
                give_delegate_reward_percentage: 100,
                pillar_type: NORMAL_PILLAR_TYPE,
            };
            pillar.save(&mut storage).expect("seed genesis PillarInfo");
            let delegation = DelegationInfo {
                backer: producer.address,
                name,
            };
            delegation
                .save(&mut storage)
                .expect("seed genesis DelegationInfo");
        });

        let entries = [user0_entry, producer_entry, plasma_entry, pillar_entry];
        let mut mom_store = MomentumStore::new_overlay(None, StateView::Empty, Arc::clone(params));
        let mut headers = Vec::with_capacity(entries.len());
        for (header, patch) in entries {
            mom_store
                .add_account_block_transaction(header, Some(&patch))
                .expect("apply genesis account block to momentum store");
            headers.push(header);
        }
        let changes_hash = mom_store.changes_hash();
        let changes = mom_store.into_sorted_patch();
        let mut momentum = Momentum {
            version: 1,
            chain_identifier: CHAIN_ID,
            height: 1,
            timestamp_unix: GENESIS_UNIX,
            timestamp: Some(unix_secs_to_system_time(GENESIS_UNIX as i64)),
            content: MomentumContent(headers),
            changes_hash,
            ..Momentum::default()
        };
        momentum.hash = momentum.compute_hash();

        Arc::new(Self {
            chain_id: CHAIN_ID,
            tx: MomentumTransaction::new(momentum, changes),
        })
    }
}

// =============================================================================
// Ledger Operations & Real `Chain` + `Consensus` + `Supervisor` Harness
// =============================================================================

#[derive(Clone, Copy, Debug)]
enum LedgerOp {
    Send {
        acc: usize,
        to: usize,
        amount: u64,
        height: u64,
    },
    Receive {
        acc: usize,
        id: usize,
        height: u64,
    },
    Tick,
}

impl LedgerOp {
    fn bend(&self) -> String {
        match *self {
            LedgerOp::Send {
                acc,
                to,
                amount,
                height,
            } => format!(
                "L.Snd{{{}, {}, {}, {}}}",
                bend_nat(acc as u64),
                bend_nat(height),
                bend_nat(to as u64),
                bend_nat(amount)
            ),
            LedgerOp::Receive { acc, id, height } => format!(
                "L.Rcv{{{}, {}, {}}}",
                bend_nat(acc as u64),
                bend_nat(height),
                bend_nat(id as u64)
            ),
            LedgerOp::Tick => "L.Tick{}".to_string(),
        }
    }
}

impl fmt::Display for LedgerOp {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match *self {
            LedgerOp::Send {
                acc,
                to,
                amount,
                height,
            } => write!(
                f,
                "send account {acc} height {height} to {to} amount {amount}"
            ),
            LedgerOp::Receive { acc, id, height } => {
                write!(f, "receive account {acc} height {height} send {id}")
            }
            LedgerOp::Tick => write!(f, "momentum"),
        }
    }
}

fn is_known_ledger_refusal(err: &VmExecError) -> bool {
    if err.is_vm_run_panic() || err.is_local_fault() {
        return false;
    }
    if err.is_revert() && err.is_vm_error(VmError::InsufficientBalance) {
        return true;
    }
    matches!(
        err,
        VmExecError::Verifier(
            VerifierError::AbFromBlockMissing
                | VerifierError::AbFromBlockAlreadyReceived
                | VerifierError::AbFromBlockReceiverMismatch
                | VerifierError::AbPreviousMissing
                | VerifierError::AbPrevHasCementedOnTop
                | VerifierError::AbPrevHeightExists
        )
    )
}

struct LedgerNode {
    _scratch: ScratchDir,
    users: [TestKey; 4],
    producer: TestKey,
    clock: Arc<MockClock>,
    params: Arc<ProtocolParams>,
    chain: Arc<Chain>,
    consensus: Arc<ConsensusImpl>,
    sup: Supervisor,
    token: ZenonTokenStandard,
    sends: Vec<Hash>,
}

impl LedgerNode {
    fn new(tag: &str) -> Self {
        let scratch =
            ScratchDir::new(&format!("zenon_vm_ledger_node_{tag}")).expect("create node scratch");
        let users = [
            TestKey::from_tag(1),
            TestKey::from_tag(2),
            TestKey::from_tag(3),
            TestKey::from_tag(4),
        ];
        let producer = TestKey::from_tag(9);
        let clock = Arc::new(MockClock::from_unix(GENESIS_UNIX as i64));
        let params = Arc::new(
            ProtocolParams::alphanet()
                .with_clock(Arc::clone(&clock) as Arc<dyn Clock>)
                .with_receiver_mismatch_enforcement_height(0),
        );
        let genesis = LedgerGenesis::build(&users, &producer, &params);
        let store =
            VersionedStore::open_mem(scratch.path(), StoreConfig::default()).expect("open_mem");
        let chain = Chain::with_params(
            store,
            scratch.path().display().to_string(),
            false,
            Some(genesis as Arc<dyn Genesis>),
            Arc::clone(&params),
        );
        chain.init().expect("Chain::init");
        chain.start().expect("Chain::start");

        let consensus =
            ConsensusImpl::from_chain_with_params(Arc::clone(&chain), Arc::clone(&params), true);
        consensus.init().expect("Consensus::init");
        consensus.start().expect("Consensus::start");

        let sup = new_supervisor_with_params(
            Some(Arc::clone(&chain)),
            Some(Arc::clone(&consensus) as Arc<dyn Consensus>),
            Arc::clone(&params),
        );

        let mut node = Self {
            _scratch: scratch,
            users,
            producer,
            clock,
            params,
            chain,
            consensus,
            sup,
            token: ZNN_TOKEN_STANDARD,
            sends: Vec::new(),
        };
        // Advance to height 3 (matching Go / v1 `bend_laws.rs` ledger harness).
        node.tick();
        node.tick();
        node
    }

    fn balance(&self, i: usize) -> u64 {
        let store = self.chain.get_frontier_account_store(self.users[i].address);
        let amount = store.get_balance(self.token).expect("get_balance");
        u256_to_bend_u64(amount, &format!("account {i}"))
    }

    fn balances(&self) -> Vec<u64> {
        (0..self.users.len()).map(|i| self.balance(i)).collect()
    }

    fn height(&self, i: usize) -> u64 {
        self.chain
            .get_frontier_account_store(self.users[i].address)
            .identifier()
            .expect("account identifier")
            .height
    }

    fn heights(&self) -> Vec<u64> {
        (0..self.users.len()).map(|i| self.height(i)).collect()
    }

    fn frontier_momentum_id(&self) -> HashHeight {
        self.chain
            .get_frontier_momentum_store()
            .expect("frontier momentum store")
            .identifier()
            .expect("frontier momentum identifier")
    }

    fn tick(&mut self) {
        let blocks = self.chain.get_all_uncommitted_account_blocks();
        let frontier_store = self
            .chain
            .get_frontier_momentum_store()
            .expect("frontier momentum store");
        let prev = frontier_store
            .get_frontier_momentum()
            .expect("get_frontier_momentum")
            .expect("frontier momentum exists");
        let next_ts = prev.timestamp_unix + (self.params.consensus_config.block_time as u64);
        self.clock.set_unix(next_ts as i64);

        let content = MomentumContent(blocks.iter().map(AccountBlock::header).collect());
        let momentum = Momentum {
            version: 1,
            chain_identifier: self.chain.chain_identifier(),
            previous_hash: prev.hash,
            height: prev.height + 1,
            timestamp_unix: next_ts,
            timestamp: Some(unix_secs_to_system_time(next_ts as i64)),
            content,
            ..Momentum::default()
        };
        let mut detailed = DetailedMomentum {
            momentum,
            account_blocks: blocks,
        };
        let signer = self.producer.signer();
        let tx = self
            .sup
            .generate_momentum(&mut detailed, Some(&*signer))
            .expect("Supervisor::generate_momentum");
        let insert = self.chain.acquire_insert("bend ledger tick");
        self.chain
            .add_momentum_transaction(&insert, tx)
            .expect("Chain::add_momentum_transaction");
    }

    fn build_block(&self, op: LedgerOp) -> AccountBlock {
        let (acc, height) = match op {
            LedgerOp::Send { acc, height, .. } | LedgerOp::Receive { acc, height, .. } => {
                (acc, height)
            }
            LedgerOp::Tick => unreachable!("tick is not a block"),
        };
        let kp = &self.users[acc];
        let store = self.chain.get_frontier_account_store(kp.address);
        let mom_ack = self.frontier_momentum_id();
        let mut b = AccountBlock {
            version: 1,
            chain_identifier: self.chain.chain_identifier(),
            address: kp.address,
            height,
            momentum_acknowledged: mom_ack,
            fused_plasma: ACCOUNT_BLOCK_BASE_PLASMA,
            amount: WireInt::ZERO,
            ..AccountBlock::default()
        };
        if height > 1 {
            if let Some(prev) = store.by_height(height - 1).expect("by_height") {
                b.previous_hash = prev.hash;
            } else {
                b.previous_hash = Hash::new(format!("gap below {height}").as_bytes());
            }
        }
        match op {
            LedgerOp::Send { to, amount, .. } => {
                b.block_type = BLOCK_TYPE_USER_SEND;
                b.to_address = self.users[to].address;
                b.token_standard = ZNN_TOKEN_STANDARD;
                b.amount = WireInt::from_u64(amount);
            }
            LedgerOp::Receive { id, .. } => {
                b.block_type = BLOCK_TYPE_USER_RECEIVE;
                if id < self.sends.len() {
                    b.from_block_hash = self.sends[id];
                } else {
                    b.from_block_hash = Hash::new(format!("no send {id}").as_bytes());
                }
            }
            LedgerOp::Tick => unreachable!(),
        }
        b.hash = b.compute_hash();
        b.public_key = kp.public.to_vec();
        b.signature = kp.sign(b.hash.as_bytes()).to_vec();
        b
    }

    fn submit(&self, block: &mut AccountBlock) -> Result<(), VmExecError> {
        let tx = self.sup.apply_block(block)?;
        let insert = self.chain.acquire_insert("bend ledger rule");
        let res = self.chain.add_account_block_transaction(&insert, tx);
        drop(insert);
        res.map_err(VmExecError::Chain)
    }

    fn do_op(&mut self, op: LedgerOp, unexpected: &mut Vec<String>) -> bool {
        if matches!(op, LedgerOp::Tick) {
            self.tick();
            return true;
        }
        let mut b = self.build_block(op);
        match self.submit(&mut b) {
            Ok(()) => {
                if matches!(op, LedgerOp::Send { .. }) {
                    self.sends.push(b.hash);
                }
                true
            }
            Err(err) => {
                if !is_known_ledger_refusal(&err) {
                    unexpected.push(format!(
                        "{op}: refused for a reason outside the ledger rule: {err}"
                    ));
                }
                false
            }
        }
    }
}

impl Drop for LedgerNode {
    fn drop(&mut self) {
        let _ = self.consensus.stop();
        let _ = self.chain.stop();
    }
}

// =============================================================================
// Scripted & WyRand Random Scenarios
// =============================================================================

type LedgerStep = Box<dyn Fn(&LedgerNode, &HashSet<usize>) -> LedgerOp>;

struct LedgerResult {
    name: String,
    bals: Vec<u64>,
    heights: Vec<u64>,
    ops: Vec<LedgerOp>,
    node_line: String,
    unexpected: Vec<String>,
}

fn run_ledger_scenario(name: &str, steps: &[LedgerStep]) -> LedgerResult {
    let mut n = LedgerNode::new(name);
    let bals = n.balances();
    let heights = n.heights();
    let mut ops = Vec::with_capacity(steps.len());
    let mut unexpected = Vec::new();
    let mut marks = String::new();
    let mut dirty: HashSet<usize> = HashSet::new();

    for s in steps {
        let op = s(&n, &dirty);
        let ok = n.do_op(op, &mut unexpected);
        ops.push(op);
        if ok {
            marks.push('A');
            match op {
                LedgerOp::Tick => dirty.clear(),
                LedgerOp::Send { acc, .. } | LedgerOp::Receive { acc, .. } => {
                    dirty.insert(acc);
                }
            }
        } else {
            marks.push('R');
        }
    }
    for b in n.balances() {
        marks.push_str(&format!(" {b}"));
    }
    LedgerResult {
        name: name.to_string(),
        bals,
        heights,
        ops,
        node_line: marks,
        unexpected,
    }
}

fn l_tick() -> LedgerStep {
    Box::new(|_, _| LedgerOp::Tick)
}

fn l_send<F>(from: usize, to: usize, amount_fn: F) -> LedgerStep
where
    F: Fn(u64) -> u64 + 'static,
{
    Box::new(move |n, _| LedgerOp::Send {
        acc: from,
        to,
        amount: amount_fn(n.balance(from)),
        height: n.height(from) + 1,
    })
}

fn l_recv(acc: usize, id: usize) -> LedgerStep {
    Box::new(move |n, _| LedgerOp::Receive {
        acc,
        id,
        height: n.height(acc) + 1,
    })
}

fn l_at(delta: i64, inner: LedgerStep) -> LedgerStep {
    Box::new(move |n, d| {
        let mut op = inner(n, d);
        match &mut op {
            LedgerOp::Send { height, .. } | LedgerOp::Receive { height, .. } => {
                *height = (*height as i64 + delta) as u64;
            }
            LedgerOp::Tick => {}
        }
        op
    })
}

fn six_tenths(_: u64) -> u64 {
    (INITIAL_BALANCE / 10) * 6
}

fn ledger_scripted() -> Vec<(&'static str, Vec<LedgerStep>)> {
    vec![
        (
            "overspend",
            vec![
                l_send(0, 1, |b| b + 1),
                l_send(0, 1, |b| b),
                l_send(0, 1, |_| 1),
                l_tick(),
                l_send(0, 1, |_| 1),
            ],
        ),
        (
            "overspend-unconfirmed",
            vec![
                l_send(0, 1, six_tenths),
                l_send(0, 2, six_tenths),
                l_send(0, 2, |_| 0),
                l_tick(),
                l_send(0, 2, six_tenths),
                l_send(0, 2, |b| b),
                l_send(0, 2, |_| 1),
            ],
        ),
        (
            "double-receive",
            vec![
                l_send(0, 1, |_| 700),
                l_tick(),
                l_recv(1, 0),
                l_recv(1, 0),
                l_tick(),
                l_recv(1, 0),
                l_send(1, 0, |b| b),
                l_tick(),
                l_recv(0, 1),
                l_recv(1, 0),
            ],
        ),
        (
            "two-receivers",
            vec![
                l_send(0, 1, |_| 500),
                l_tick(),
                l_recv(2, 0),
                l_recv(0, 0),
                l_recv(1, 0),
                l_recv(2, 0),
                l_tick(),
                l_recv(3, 0),
                l_recv(1, 0),
            ],
        ),
        (
            "receive-unconfirmed",
            vec![
                l_send(0, 1, |_| 9),
                l_recv(1, 0),
                l_tick(),
                l_recv(1, 0),
                l_recv(1, 1),
                l_recv(1, 7),
            ],
        ),
        (
            "fork-confirmed",
            vec![
                l_send(0, 1, |_| 40),
                l_tick(),
                l_at(-1, l_send(0, 2, |_| 40)),
                l_at(-1, l_send(0, 1, |b| b)),
                l_at(1, l_send(0, 1, |_| 1)),
                l_recv(1, 0),
                l_tick(),
                l_at(-1, l_recv(1, 0)),
                l_send(0, 3, |_| 1),
            ],
        ),
    ]
}

fn ledger_random(seed: u64, length: usize) -> Vec<LedgerStep> {
    let mut rng = WyRand::from_seed(seed);
    let mut steps = Vec::with_capacity(length + 1);
    let mut since_tick = 0usize;
    for _ in 0..length {
        if since_tick >= 4 || rng.next_usize(5) == 0 {
            steps.push(l_tick());
            since_tick = 0;
            continue;
        }
        since_tick += 1;
        let acc = rng.next_usize(4);
        let to = rng.next_usize(4);
        let pick = rng.next_usize(6);
        let id = rng.next_usize(6);
        let delta = rng.next_usize(8);
        let small_amt = rng.range_u64(1, 1_000);
        let extra_amt = rng.range_u64(1, 5_000);
        let is_send = rng.next_usize(2) == 0;

        let inner: LedgerStep = if is_send {
            match pick {
                0 => l_send(acc, to, |_| 0),
                1 => l_send(acc, to, move |_| small_amt),
                2 => l_send(acc, to, |b| b / 2 + 1),
                3 => l_send(acc, to, |b| b),
                4 => l_send(acc, to, |b| b + 1),
                _ => l_send(acc, to, move |b| b + extra_amt),
            }
        } else {
            Box::new(move |n, d| {
                let want = if !n.sends.is_empty() && id < 5 {
                    id % n.sends.len()
                } else {
                    n.sends.len() + id
                };
                l_recv(acc, want)(n, d)
            })
        };
        steps.push(Box::new(move |n, d| {
            let mut op = inner(n, d);
            match &mut op {
                LedgerOp::Send { acc, height, .. } | LedgerOp::Receive { acc, height, .. } => {
                    if delta == 0 && !d.contains(acc) && *height > 1 {
                        *height -= 1;
                    } else if delta == 1 {
                        *height += 1;
                    }
                }
                LedgerOp::Tick => {}
            }
            op
        }));
    }
    steps.push(l_tick());
    steps
}

fn run_ledger_model(results: &[LedgerResult]) -> Vec<String> {
    let mut src = String::from(BEND_HEADER);
    for r in results {
        let blocks: Vec<String> = r.ops.iter().map(|o| o.bend()).collect();
        src.push_str(&format!(
            "    IO.print(T.Trace.run([{}], L.State{{{}, {}, [], 0n}}))\n",
            blocks.join(", "),
            bend_nat_list(&r.bals),
            bend_nat_list(&r.heights)
        ));
    }
    run_bend_ledger("scripted_random", &src, results.len())
}

// =============================================================================
// Test 1: Scripted + Deterministic Random Live Parity Against `test/bend/ledger/`
// =============================================================================

#[test]
fn bend_ledger_scripted_and_random_parity() {
    let mut results = Vec::new();
    for (name, steps) in ledger_scripted() {
        results.push(run_ledger_scenario(name, &steps));
    }
    let seed = env_u64("BEND_SEED", 1);
    let count = env_u64("BEND_RANDOM", 24) as usize;
    for i in 0..count {
        let s = seed + i as u64;
        let steps = ledger_random(s, 16);
        results.push(run_ledger_scenario(&format!("random-{s}"), &steps));
    }

    let model_lines = run_ledger_model(&results);
    let mut failures = Vec::new();
    for (r, model_line) in results.iter().zip(model_lines.iter()) {
        for msg in &r.unexpected {
            failures.push(format!("{}: {msg}", r.name));
        }
        if r.node_line != *model_line {
            failures.push(format!(
                "{}: node vs Bend model mismatch\n  node:  {}\n  model: {}",
                r.name, r.node_line, model_line
            ));
        }
    }
    assert!(
        failures.is_empty(),
        "ledger model and real zenon-vm/chain disagreed ({} failures):\n{}",
        failures.len(),
        failures.join("\n")
    );
}

// =============================================================================
// Test 2: Same-Height Unconfirmed Replacement Spends Once
// =============================================================================

#[test]
fn bend_ledger_replacement_spends_once() {
    for round in 0..12u64 {
        let mut n = LedgerNode::new(&format!("replace_{round}"));
        let before = n.balance(0);
        let h = n.height(0) + 1;
        let mut first = n.build_block(LedgerOp::Send {
            acc: 0,
            to: 1,
            amount: 1_000 + round,
            height: h,
        });
        n.submit(&mut first).expect("first send");

        let mut second = n.build_block(LedgerOp::Send {
            acc: 0,
            to: 2,
            amount: 5_000 + round,
            height: h,
        });
        let (winner, loser, winner_to) = match n.submit(&mut second) {
            Ok(()) => (second, first, 2usize),
            Err(_) => (first, second, 1usize),
        };
        let winner_amt = winner.amount.low_u64();
        assert_eq!(
            n.balance(0),
            before - winner_amt,
            "round {round}: sender balance mismatch"
        );
        assert_eq!(n.height(0), h, "round {round}: sender height mismatch");

        n.tick();
        let store = n
            .chain
            .get_frontier_momentum_store()
            .expect("frontier momentum store");
        assert!(
            store
                .get_account_block_by_hash(winner.hash)
                .expect("winner lookup")
                .is_some(),
            "round {round}: winner missing from ledger"
        );
        assert!(
            store
                .get_account_block_by_hash(loser.hash)
                .expect("loser lookup")
                .is_none(),
            "round {round}: loser present in ledger"
        );

        n.sends = vec![loser.hash, winner.hash];
        for acc in [1usize, 2usize] {
            let mut blk = n.build_block(LedgerOp::Receive {
                acc,
                id: 0,
                height: n.height(acc) + 1,
            });
            let err = n
                .submit(&mut blk)
                .expect_err("loser must not be receivable");
            assert!(
                matches!(
                    err,
                    VmExecError::Verifier(VerifierError::AbFromBlockMissing)
                ),
                "round {round}: acc {acc} receiving loser: {err}"
            );
        }

        let to_before = n.balance(winner_to);
        let mut win_recv = n.build_block(LedgerOp::Receive {
            acc: winner_to,
            id: 1,
            height: n.height(winner_to) + 1,
        });
        n.submit(&mut win_recv).expect("receive winner");

        let mut win_recv2 = n.build_block(LedgerOp::Receive {
            acc: winner_to,
            id: 1,
            height: n.height(winner_to) + 1,
        });
        let err = n
            .submit(&mut win_recv2)
            .expect_err("second receive of winner must fail");
        assert!(
            matches!(
                err,
                VmExecError::Verifier(VerifierError::AbFromBlockAlreadyReceived)
            ),
            "round {round}: second receive of winner: {err}"
        );
        assert_eq!(
            n.balance(winner_to),
            to_before + winner_amt,
            "round {round}: receiver balance mismatch"
        );
        assert_eq!(
            n.balance(0) + n.balance(1) + n.balance(2) + n.balance(3),
            before,
            "round {round}: total supply not conserved"
        );
    }
}

// =============================================================================
// Test 3: Momentum Rollback Keeps Total Value Conserved
// =============================================================================

#[test]
fn bend_ledger_rollback_keeps_total() {
    let mut n = LedgerNode::new("rollback");
    let start = n.frontier_momentum_id();
    let total = n.balance(0) + n.balance(1);
    const AMOUNT: u64 = 1_234;

    let mut send = n.build_block(LedgerOp::Send {
        acc: 0,
        to: 1,
        amount: AMOUNT,
        height: n.height(0) + 1,
    });
    n.submit(&mut send).expect("send");
    n.tick();
    n.sends = vec![send.hash];

    let mut recv = n.build_block(LedgerOp::Receive {
        acc: 1,
        id: 0,
        height: n.height(1) + 1,
    });
    n.submit(&mut recv).expect("recv");
    n.tick();
    assert_eq!(n.balance(0) + n.balance(1), total);

    let insert = n.chain.acquire_insert("bend ledger rollback");
    n.chain.rollback_to(&insert, start).expect("rollback_to");
    drop(insert);

    let check = |n: &LedgerNode, when: &str| {
        let sent = n
            .chain
            .get_frontier_account_store(n.users[0].address)
            .by_hash(send.hash)
            .expect("by_hash");
        let received = n
            .chain
            .get_frontier_account_store(n.users[1].address)
            .is_received(send.hash)
            .expect("is_received");
        let in_transit = if sent.is_some() && !received {
            AMOUNT
        } else {
            0
        };
        let got = n.balance(0) + n.balance(1) + in_transit;
        assert_eq!(got, total, "{when}: accounts plus transit mismatch");
        assert!(
            !(received && sent.is_none()),
            "{when}: the receive is kept while its send is gone"
        );
    };

    check(&n, "after the rollback");
    n.tick();
    check(&n, "one momentum later");
    if n.chain
        .get_frontier_account_store(n.users[1].address)
        .is_received(send.hash)
        .expect("is_received")
    {
        let mut r2 = n.build_block(LedgerOp::Receive {
            acc: 1,
            id: 0,
            height: n.height(1) + 1,
        });
        let err = n
            .submit(&mut r2)
            .expect_err("second receive after rollback must fail");
        assert!(
            matches!(
                err,
                VmExecError::Verifier(VerifierError::AbFromBlockAlreadyReceived)
            ),
            "second receive after rollback: {err}"
        );
    }
    n.tick();
    check(&n, "two momentums later");
}

// =============================================================================
// Test 4: C2 3-Way `ExecError` Separation (`Revert` / `VmRunPanic` / `FatalStore`)
// =============================================================================

struct FailingKv {
    kind: FailingKind,
}

#[derive(Clone, Copy)]
enum FailingKind {
    Io,
    Corrupt,
    Closed,
}

impl KvRead for FailingKv {
    fn get(&self, _key: &[u8]) -> Result<Option<Vec<u8>>, KvError> {
        Err(match self.kind {
            FailingKind::Io => KvError::Io("simulated disk EIO".into()),
            FailingKind::Corrupt => KvError::Corrupt("simulated CRC-32C mismatch".into()),
            FailingKind::Closed => KvError::Closed,
        })
    }

    fn iter_prefix<'a>(&'a self, _prefix: &[u8]) -> Result<KvIter<'a>, KvError> {
        Err(match self.kind {
            FailingKind::Io => KvError::Io("simulated disk EIO".into()),
            FailingKind::Corrupt => KvError::Corrupt("simulated CRC-32C mismatch".into()),
            FailingKind::Closed => KvError::Closed,
        })
    }
}

#[test]
fn bend_ledger_exec_error_3way_separation() {
    let mut n = LedgerNode::new("exec_err_3way");

    // 1. Deterministic ledger/contract rejection -> `ExecError::Revert` (NEVER `VmRunPanic` / `FatalStore`).
    let mut overspend = n.build_block(LedgerOp::Send {
        acc: 0,
        to: 1,
        amount: INITIAL_BALANCE + 1,
        height: n.height(0) + 1,
    });
    let rev_err = n
        .submit(&mut overspend)
        .expect_err("overspend must be rejected");
    assert!(
        rev_err.is_revert(),
        "overspend must map to ExecError::Revert, got {rev_err:?}"
    );
    assert!(rev_err.is_vm_error(VmError::InsufficientBalance));
    assert!(!rev_err.is_vm_run_panic());
    assert!(!rev_err.is_fatal_store());

    // Verifier ledger rejection (wrong recipient) -> `VerifierError` validation verdict (NEVER `VmRunPanic` / `FatalStore`).
    let mut send = n.build_block(LedgerOp::Send {
        acc: 0,
        to: 1,
        amount: 100,
        height: n.height(0) + 1,
    });
    n.submit(&mut send).expect("valid send");
    n.tick();
    n.sends = vec![send.hash];
    let mut wrong_recv = n.build_block(LedgerOp::Receive {
        acc: 2,
        id: 0,
        height: n.height(2) + 1,
    });
    let ver_err = n
        .submit(&mut wrong_recv)
        .expect_err("wrong-recipient receive must be rejected");
    assert!(matches!(
        ver_err,
        VmExecError::Verifier(VerifierError::AbFromBlockReceiverMismatch)
    ));
    assert!(ver_err
        .as_verifier_error()
        .is_some_and(VerifierError::is_validation_error));
    assert!(!ver_err.is_vm_run_panic());
    assert!(!ver_err.is_fatal_store());

    // 2. Deterministic VM invariant abort -> `ExecError::VmRunPanic` (NEVER `Revert`, NEVER `FatalStore`).
    let cache = n
        .chain
        .get_frontier_cache_store()
        .expect("frontier cache store");
    {
        let mut ctx = UserVmCtx::new(
            n.users[0].address,
            FlatOverlay::for_nom(StateView::Empty),
            Arc::clone(&cache),
            Arc::clone(&n.params),
        );
        ctx.add_balance(&ZNN_TOKEN_STANDARD, U256::from_u64(50))
            .expect("credit 50");
        let underflow = ctx
            .sub_balance(&ZNN_TOKEN_STANDARD, U256::from_u64(51))
            .expect_err("sub_balance underflow must abort");
        assert!(
            underflow.is_vm_run_panic(),
            "underflow must map to VmRunPanic, got {underflow:?}"
        );
        assert!(underflow.is_vm_error(VmError::VmRunPanic));
        assert!(!underflow.is_revert());
        assert!(!underflow.is_fatal_store());

        ctx.set_balance(ZNN_TOKEN_STANDARD, U256::MAX)
            .expect("set U256::MAX");
        let overflow = ctx
            .add_balance(&ZNN_TOKEN_STANDARD, U256::ONE)
            .expect_err("add_balance overflow must abort");
        assert!(
            overflow.is_vm_run_panic(),
            "overflow must map to VmRunPanic, got {overflow:?}"
        );
        assert!(!overflow.is_revert());
        assert!(!overflow.is_fatal_store());
    }

    // Non-fatal store error (`KvError::Closed`) through real `KvStateSnapshot` + `FlatOverlay` +
    // `UserVmCtx` -> `ExecError::Internal` (NOT `FatalStore`, and not the fault of the block).
    {
        let snap = KvStateSnapshot::new(FailingKv {
            kind: FailingKind::Closed,
        });
        let ctx = UserVmCtx::new(
            n.users[0].address,
            FlatOverlay::for_nom(StateView::Snapshot(&snap)),
            Arc::clone(&cache),
            Arc::clone(&n.params),
        );
        let closed_err = ctx
            .get_balance(ZNN_TOKEN_STANDARD)
            .expect_err("closed KV read must fail");
        assert!(
            matches!(closed_err, ExecError::Internal(_)),
            "KvError::Closed must map to Internal, got {closed_err:?}"
        );
        assert!(!closed_err.is_vm_run_panic());
        assert!(!closed_err.is_fatal_store());
        assert!(!closed_err.is_revert());
    }

    // 3. Fatal local storage error (`KvError::Io` / `KvError::Corrupt`) through real
    // `KvStateSnapshot` + `FlatOverlay` + `UserVmCtx` -> `ExecError::FatalStore` ONLY.
    for kind in [FailingKind::Io, FailingKind::Corrupt] {
        let snap = KvStateSnapshot::new(FailingKv { kind });
        let mut ctx = UserVmCtx::new(
            n.users[0].address,
            FlatOverlay::for_nom(StateView::Snapshot(&snap)),
            Arc::clone(&cache),
            Arc::clone(&n.params),
        );
        let read_err = ctx
            .get_balance(ZNN_TOKEN_STANDARD)
            .expect_err("fatal KV read must fail");
        assert!(
            read_err.is_fatal_store(),
            "fatal KV read must map to FatalStore, got {read_err:?}"
        );
        assert!(!read_err.is_revert());
        assert!(!read_err.is_vm_run_panic());
        assert!(!read_err.is_vm_error(VmError::VmRunPanic));

        let sub_err = ctx
            .sub_balance(&ZNN_TOKEN_STANDARD, U256::from_u64(1))
            .expect_err("fatal KV sub_balance must fail");
        assert!(
            sub_err.is_fatal_store(),
            "fatal KV sub_balance must map to FatalStore, got {sub_err:?}"
        );
        assert!(!sub_err.is_revert());
        assert!(!sub_err.is_vm_run_panic());
    }

    // Direct StoreError::Io / Corrupt classification check (matching `DEAL_WITH_ERR_LEDGER.md`).
    assert!(ExecError::from_dwe_store(StoreError::Io(io::Error::other("eio"))).is_fatal_store());
    assert!(ExecError::from_dwe_store(StoreError::Corrupt("bad crc".into())).is_fatal_store());
    assert!(matches!(
        ExecError::from_dwe_store(StoreError::NotFound),
        ExecError::Internal(_)
    ));
}
