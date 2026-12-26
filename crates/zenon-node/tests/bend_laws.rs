//! Differential verification harness comparing the formal Bend 2.0.40 protocol models
//! (`test/bend/{ledger,escrow,plasma,rewards}/`) against the real Rust `zenon-node`
//! (`MockZenonImpl`, `Chain`, `Consensus`, `Supervisor`, `Verifier`, `Vm`, embedded contracts).
//!
//! Driven by `test/bend/run.sh` (Steps 4, 5, and 6) and `test/bend/node_faults.py`, whose
//! transient source-overlay faults mutate a hardlinked mirror of the workspace (never this tree).
//! See `docs/BEND_LAWS.md` for the exact test-name, trace, stdout, and fault-injection contract.

#![forbid(unsafe_code)]

use std::collections::{BTreeSet, HashMap, HashSet};
use std::env;
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, OnceLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use sha2::{Digest, Sha256};

use zenon_abi::abi::AbiValue;
use zenon_abi::constants::{
    pillar_reward_per_momentum, sentinel_reward_for_epoch, stake_qsr_reward_per_epoch, VmError,
    ACCOUNT_BLOCK_BASE_PLASMA, MAX_FUSION_PLASMA_FOR_ACCOUNT, SENTINEL_QSR_DEPOSIT_AMOUNT,
    SENTINEL_ZNN_REGISTER_AMOUNT, SPORK_MIN_HEIGHT_DELAY,
};
use zenon_abi::definition::{
    get_fusion_info, get_last_epoch_update, get_ptlc_unlock_message, get_stake_info, ABI_COMMON,
    ABI_HTLC, ABI_PILLARS, ABI_PLASMA, ABI_PTLC, ABI_SENTINEL, ABI_SPORK, ABI_STAKE,
    CANCEL_FUSE_METHOD_NAME, CANCEL_STAKE_METHOD_NAME, COLLECT_REWARD_METHOD_NAME,
    CREATE_HTLC_METHOD_NAME, CREATE_PTLC_METHOD_NAME,
    DEFAULT_FUSED_TARGET as DEFAULT_FUSED_PLASMA_TARGET,
    DEFAULT_MAX_BASE_PLASMA as DEFAULT_MAX_BASE_PLASMA_IN_MOMENTUM,
    DEFAULT_MAX_PRICE_CHANGE_PCT as DEFAULT_MAX_PRICE_CHANGE_PERCENT,
    DEFAULT_POW_TARGET as DEFAULT_POW_PLASMA_TARGET,
    DEFAULT_PRICE_CHANGE_DENOM as DEFAULT_MAX_PRICE_CHANGE_DENOMINATOR, DELEGATE_METHOD_NAME,
    DEPOSIT_QSR_METHOD_NAME, FUSE_METHOD_NAME, HASH_TYPE_SHA3, POINT_TYPE_ED25519,
    RECLAIM_HTLC_METHOD_NAME, RECLAIM_PTLC_METHOD_NAME, REGISTER_SENTINEL_METHOD_NAME,
    REVOKE_SENTINEL_METHOD_NAME, SET_VARIABLES_METHOD_NAME, SPORK_ACTIVATE_METHOD_NAME,
    SPORK_CREATE_METHOD_NAME, STAKE_METHOD_NAME, UNDELEGATE_METHOD_NAME, UNLOCK_HTLC_METHOD_NAME,
    UNLOCK_PTLC_METHOD_NAME, UPDATE_METHOD_NAME, UPDATE_PILLAR_METHOD_NAME,
};
use zenon_chain::{ChainError, Genesis as _};
use zenon_common::crypto::hash_bytes as hash_sha3;
use zenon_common::encoding::hex::encode_hex;
use zenon_common::math::{WireInt, I512, U256};
use zenon_common::params::{ProtocolParams, SporkKind};
use zenon_common::rand::WyRand;
use zenon_common::types::{
    Address, Hash, ZenonTokenStandard, HTLC_CONTRACT, PILLAR_CONTRACT, PLASMA_CONTRACT,
    PTLC_CONTRACT, QSR_TOKEN_STANDARD, SENTINEL_CONTRACT, SPORK_CONTRACT, STAKE_CONTRACT,
    ZERO_ADDRESS, ZERO_HASH, ZNN_TOKEN_STANDARD,
};
use zenon_genesis::mock as g;
use zenon_genesis::mock::MockKeyPair as KeyPair;
use zenon_node::mock::{new_mock_zenon_with_params, MockZenon, MockZenonImpl, SKIP_VM_CHANGES};
use zenon_node::rpc::api::embedded::{
    HtlcApi, PillarApi, PtlcApi, SentinelApi, SporkApi, StakeApi,
};
use zenon_node::rpc::api::{get_frontier_context, AccountBlock as RpcAccountBlock, LedgerApi};
use zenon_node::zenon::Zenon;
use zenon_nom::{
    AccountBlock, DetailedMomentum, Momentum, MomentumContent, Nonce, BLOCK_TYPE_CONTRACT_RECEIVE,
    BLOCK_TYPE_USER_RECEIVE, BLOCK_TYPE_USER_SEND, DYNAMIC_PLASMA_MOMENTUM_VERSION,
};
use zenon_pow::dp::{
    DynamicPlasma, MAX_DIFFICULTY_FOR_ACCOUNT_BLOCK,
    MAX_FUSION_PLASMA_FOR_ACCOUNT as DP_MAX_FUSION_PLASMA_FOR_ACCOUNT, MIN_RESOURCE_PRICE,
};
use zenon_pow::pow::{check_pow_nonce, check_pow_nonce_legacy, get_account_block_hash};
use zenon_vm::verifier::{
    new_verifier_with_params, CanonicalBasePlasmaFunc, Verifier, VerifierError,
};
use zenon_vm::{
    canonical_base_plasma_with_params, new_supervisor_with_params, SignFunc, Supervisor,
    VmExecError,
};

// =============================================================================
// Shared Infrastructure: Fault Guard, Bend Runner, Env & Exhaustive Utilities
// =============================================================================

/// Append-only marker file that the transient source-overlay faults of
/// `test/bend/node_faults.py` write `bend-fault-armed: <name>` lines into, from whichever
/// thread runs the mutated code. Unset outside `node_faults.py`, and no production crate reads it.
const OVERLAY_ARMED_FILE_ENV: &str = "ZENON_OVERLAY_ARMED_FILE";

/// Prefix of every armed-fault marker line (`docs/BEND_LAWS.md`).
const ARMED_MARKER_PREFIX: &str = "bend-fault-armed: ";

/// Main-thread RAII guard that, on drop (even on panic), copies every armed-fault marker
/// appended to `$ZENON_OVERLAY_ARMED_FILE` while the test ran onto the test's own stdout,
/// once per fault, so libtest `--show-output` prints `bend-fault-armed: <name>` inside
/// `---- <test> stdout ----` even when the overlay-injected fault ran on a worker thread.
struct ArmedMarkerGuard {
    path: Option<PathBuf>,
    start: usize,
}

impl ArmedMarkerGuard {
    fn new() -> Self {
        let path = env::var_os(OVERLAY_ARMED_FILE_ENV).map(PathBuf::from);
        let start = path
            .as_deref()
            .and_then(|p| fs::read(p).ok())
            .map_or(0, |bytes| bytes.len());
        Self { path, start }
    }
}

impl Drop for ArmedMarkerGuard {
    fn drop(&mut self) {
        let Some(path) = self.path.as_deref() else {
            return;
        };
        let Ok(bytes) = fs::read(path) else {
            return;
        };
        let tail = bytes.get(self.start..).unwrap_or_default();
        let mut seen = BTreeSet::new();
        for line in String::from_utf8_lossy(tail).lines() {
            if let Some(name) = line.strip_prefix(ARMED_MARKER_PREFIX) {
                if seen.insert(name.to_owned()) {
                    println!("{ARMED_MARKER_PREFIX}{name}");
                }
            }
        }
    }
}

fn bend_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .join("test/bend")
        .canonicalize()
        .expect("test/bend directory exists")
}

fn resolve_native_bend() -> Option<PathBuf> {
    if let Ok(bin) = env::var("BEND_BIN") {
        if !bin.is_empty() {
            let p = PathBuf::from(bin);
            if p.is_file() {
                return Some(p);
            }
        }
    }
    if let Ok(home) = env::var("BEND_HOME") {
        let p = PathBuf::from(home).join("bin/bend");
        if p.is_file() {
            return Some(p);
        }
    }
    if let Ok(home) = env::var("HOME") {
        let p = PathBuf::from(home).join(".bend/bin/bend");
        if p.is_file() {
            return Some(p);
        }
    }
    None
}

fn copy_bend_models(src_root: &Path, dst_root: &Path) {
    for rule in ["ledger", "escrow", "plasma", "rewards"] {
        let src_dir = src_root.join(rule);
        let dst_dir = dst_root.join(rule);
        fs::create_dir_all(&dst_dir).expect("create rule dir in scratch");
        for entry in fs::read_dir(&src_dir).expect("read rule dir") {
            let entry = entry.expect("dir entry");
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) == Some("bend") {
                let dst = dst_dir.join(entry.file_name());
                fs::copy(&path, &dst).expect("copy .bend file");
            }
        }
    }
}

/// Executes a generated Bend program against the models in `test/bend/` and returns
/// the printed lines, requiring exact line count `want`.
fn run_bend(name: &str, program: &str, want: usize) -> Vec<String> {
    let here = bend_dir();
    let scratch_base = env::var("BEND_SCRATCH")
        .ok()
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| here.join(".scratch"));
    fs::create_dir_all(&scratch_base).expect("create BEND_SCRATCH");

    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let dir = scratch_base.join(format!("conformance-{name}-{}-{nanos}", std::process::id()));
    fs::create_dir_all(&dir).expect("create temp bend dir");

    struct Cleanup(PathBuf);
    impl Drop for Cleanup {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
    let _cleanup = Cleanup(dir.clone());

    copy_bend_models(&here, &dir);
    fs::write(dir.join("run.bend"), program).expect("write run.bend");

    let mode = env::var("BEND_MODE").unwrap_or_else(|_| "auto".to_string());
    let native_bin = resolve_native_bend();
    let use_native = match mode.as_str() {
        "native" => {
            assert!(
                native_bin.is_some(),
                "running the model: BEND_MODE=native requested but no native bend binary found"
            );
            true
        }
        "docker" => false,
        _ => native_bin.is_some(),
    };

    let output = if use_native {
        let bin = native_bin.expect("native bend binary");
        Command::new(bin)
            .arg("run.bend")
            .current_dir(&dir)
            .env("BEND_NO_TELEMETRY", "1")
            .output()
            .expect("running the model: failed to spawn native bend")
    } else {
        let image = env::var("BEND_IMAGE")
            .ok()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "go-zenon-bend:2.0.40".to_string());
        let mount = format!("{}:/work:ro", dir.display());
        Command::new("docker")
            .args([
                "run",
                "--rm",
                "--network",
                "none",
                "-v",
                &mount,
                &image,
                "run.bend",
            ])
            .output()
            .expect("running the model: failed to spawn docker")
    };

    let stdout = String::from_utf8_lossy(&output.stdout).replace('\r', "");
    let stderr = String::from_utf8_lossy(&output.stderr).replace('\r', "");
    if !output.status.success() {
        panic!(
            "running the model: status={}\nstdout:\n{stdout}\nstderr:\n{stderr}",
            output.status
        );
    }

    let lines: Vec<String> = stdout.lines().map(|l| l.to_string()).collect();
    if lines.len() != want {
        panic!(
            "the model printed {} lines for {want} scenarios:\n{stdout}",
            lines.len()
        );
    }
    lines
}

fn bend_nat(v: u64) -> String {
    if v < (1u64 << 32) {
        format!("{v}n")
    } else {
        format!(
            "Nat.add(Nat.mul({}n, 1000000000n), {}n)",
            v / 1_000_000_000,
            v % 1_000_000_000
        )
    }
}

fn bend_nat_list(vs: &[u64]) -> String {
    let parts: Vec<String> = vs.iter().map(|&v| bend_nat(v)).collect();
    format!("[{}]", parts.join(", "))
}

fn env_count(name: &str, def: i64, min: i64) -> i64 {
    match env::var(name) {
        Ok(v) if !v.is_empty() => {
            let n = v
                .parse::<i64>()
                .unwrap_or_else(|_| panic!("{name}={v:?}: want a whole number, at least {min}"));
            assert!(
                n >= min,
                "{name}={v:?}: want a whole number, at least {min}"
            );
            n
        }
        _ => def,
    }
}

fn depth_or_none(extra: usize) -> Option<usize> {
    let d = env_count("BEND_DEPTH", 0, 0) as usize;
    if d == 0 {
        None
    } else {
        Some(d + extra)
    }
}

fn shard_of() -> (usize, usize) {
    match env::var("BEND_SHARD") {
        Ok(v) if !v.is_empty() => {
            let mut it = v.split('/');
            let shard = it
                .next()
                .and_then(|s| s.parse::<usize>().ok())
                .unwrap_or_else(|| panic!("BEND_SHARD={v:?}: want i/n with 0 <= i < n"));
            let of = it
                .next()
                .and_then(|s| s.parse::<usize>().ok())
                .unwrap_or_else(|| panic!("BEND_SHARD={v:?}: want i/n with 0 <= i < n"));
            assert!(
                it.next().is_none() && of >= 1 && shard < of,
                "BEND_SHARD={v:?}: want i/n with 0 <= i < n"
            );
            (shard, of)
        }
        _ => (0, 1),
    }
}

fn sequences(n: usize, depth: usize) -> Vec<Vec<usize>> {
    let (shard, of) = shard_of();
    let mut out = Vec::new();
    let mut count = 0usize;
    for length in 1..=depth {
        let mut seq = vec![0usize; length];
        loop {
            if count % of == shard {
                out.push(seq.clone());
            }
            count += 1;
            let mut i = length;
            while i > 0 {
                i -= 1;
                seq[i] += 1;
                if seq[i] < n {
                    break;
                }
                seq[i] = 0;
                if i == 0 {
                    i = usize::MAX;
                    break;
                }
            }
            if i == usize::MAX {
                break;
            }
        }
    }
    out
}

fn seq_name(tag: &str, seq: &[usize]) -> String {
    let parts: Vec<String> = seq.iter().map(|v| v.to_string()).collect();
    format!("{tag}-{}", parts.join("."))
}

fn report_exhaustive(
    test_name: &str,
    depth: usize,
    steps: usize,
    names: &[String],
    different: usize,
) {
    let (shard, of) = shard_of();
    let mut hasher = Sha256::new();
    hasher.update(names.join("\n").as_bytes());
    let digest = encode_hex(&hasher.finalize());
    println!(
        "exhaustive: test={test_name} shard={shard}/{of} depth={depth} steps={steps} compared={} names={digest} different={different}",
        names.len()
    );
}

const CHUNK: usize = 400;

fn signer_for(kp: &KeyPair) -> Box<SignFunc> {
    let kp = kp.clone();
    Box::new(move |msg: &[u8]| {
        let sig = kp.sign(msg);
        Ok((sig.to_vec(), kp.address, kp.public.to_vec()))
    })
}

fn users() -> [&'static KeyPair; 4] {
    [&*g::USER1, &*g::USER2, &*g::USER3, &*g::USER4]
}

/// Seeded deterministic scenario generator (`BEND_SEED`-driven; every generated trace is
/// replayed against the Bend model, so only per-seed determinism matters).
struct StdRng(WyRand);

impl StdRng {
    fn seed_from_u64(seed: u64) -> Self {
        Self(WyRand::from_seed(seed))
    }

    fn gen_range<T: RangeSample>(&mut self, range: std::ops::Range<T>) -> T {
        T::sample(&mut self.0, range)
    }
}

trait RangeSample: Sized {
    fn sample(rng: &mut WyRand, range: std::ops::Range<Self>) -> Self;
}

macro_rules! range_sample_unsigned {
    ($($t:ty),*) => {$(
        impl RangeSample for $t {
            fn sample(rng: &mut WyRand, range: std::ops::Range<Self>) -> Self {
                assert!(range.start < range.end, "empty gen_range");
                rng.range_u64(range.start as u64, range.end as u64 - 1) as $t
            }
        }
    )*};
}
range_sample_unsigned!(u32, u64, usize);

macro_rules! range_sample_signed {
    ($($t:ty),*) => {$(
        impl RangeSample for $t {
            fn sample(rng: &mut WyRand, range: std::ops::Range<Self>) -> Self {
                assert!(range.start < range.end, "empty gen_range");
                let span = (range.end as i128 - range.start as i128) as u64;
                (range.start as i128 + rng.range_u64(0, span - 1) as i128) as $t
            }
        }
    )*};
}
range_sample_signed!(i32, i64);

/// Checked narrowing of protocol amounts to `u64` (`(*big.Int).IsUint64` + `Uint64`).
trait ToU64 {
    fn to_u64(&self) -> Option<u64>;
}

impl ToU64 for U256 {
    fn to_u64(&self) -> Option<u64> {
        (self.bit_len() <= 64).then(|| self.low_u64())
    }
}

impl ToU64 for I512 {
    fn to_u64(&self) -> Option<u64> {
        (!self.is_negative() && *self <= I512::from(u64::MAX)).then(|| self.low_u64())
    }
}

impl ToU64 for WireInt {
    fn to_u64(&self) -> Option<u64> {
        self.as_u256().and_then(|u| u.to_u64())
    }
}

fn bigint_to_u64_checked<T: ToU64 + fmt::Display>(v: &T, label: &str) -> u64 {
    let u = v
        .to_u64()
        .unwrap_or_else(|| panic!("{label}: balance {v} does not fit u64"));
    assert!(
        u < (1u64 << 47),
        "{label}: balance {u} is outside Bend Nat (< 2^48)"
    );
    u
}

const STATUS_SUCCESS: u64 = 1;
const STATUS_FAIL: u64 = 2;

/// Reads the contract's `ContractReceive` block for `send` via `LedgerApi`, mirroring Go's `answered`.
fn answered(ledger: &LedgerApi, what: &str, send: Hash, checks: &mut Vec<String>) -> (bool, bool) {
    let block = match ledger.get_account_block_by_hash(send) {
        Ok(Some(b)) => b,
        Ok(None) => {
            let msg =
                format!("{what}: the call could not be read back: the send is not on the ledger");
            println!("bend-unreadable: {msg}");
            panic!("bend-unreadable: {msg}");
        }
        Err(err) => {
            let msg = format!("{what}: the call could not be read back: {err}");
            println!("bend-unreadable: {msg}");
            panic!("bend-unreadable: {msg}");
        }
    };
    if block.block.hash != send {
        let msg = format!(
            "{what}: the call could not be read back: asked for {send} and was given {}",
            block.block.hash
        );
        println!("bend-unreadable: {msg}");
        panic!("bend-unreadable: {msg}");
    }
    let Some(paired) = block.paired_account_block.as_ref() else {
        let msg = format!("{what}: the contract has not answered the call");
        println!("bend-check: {msg}");
        checks.push(msg);
        return (false, false);
    };
    if paired.block.from_block_hash != send
        || paired.block.address != block.block.to_address
        || paired.block.block_type != BLOCK_TYPE_CONTRACT_RECEIVE
    {
        let msg = format!(
            "{what}: the block paired with the call is not the contract's receive of it (type {}, by {}, of {})",
            paired.block.block_type, paired.block.address, paired.block.from_block_hash
        );
        println!("bend-check: {msg}");
        checks.push(msg);
        return (false, false);
    }
    if paired.block.compute_hash() != paired.block.hash {
        let msg = format!(
            "{what}: the call could not be read back: the contract's receive of it does not hash to its own hash {}",
            paired.block.hash
        );
        println!("bend-unreadable: {msg}");
        panic!("bend-unreadable: {msg}");
    }
    let data = &paired.block.data;
    if data.len() != 8 {
        let msg = format!(
            "{what}: the contract's receive block carries {} bytes, want the 8 of a status",
            data.len()
        );
        println!("bend-check: {msg}");
        checks.push(msg);
        return (false, false);
    }
    let status = u64::from_be_bytes(data[..8].try_into().expect("8 bytes"));
    match status {
        STATUS_SUCCESS => (true, true),
        STATUS_FAIL => (false, true),
        other => {
            let msg = format!("{what}: the contract's receive block carries status {other}");
            println!("bend-check: {msg}");
            checks.push(msg);
            (false, false)
        }
    }
}

fn mark_byte(ok: bool, unknown: &mut bool) -> char {
    if *unknown {
        *unknown = false;
        '?'
    } else if ok {
        'A'
    } else {
        'R'
    }
}

/// Computes the deterministic spork creation hash for `g::SPORK` at `start_height`
/// (cached per call site in a `OnceLock` so exhaustive runs pay the probe cost once).
fn probe_spork_id(base_params: ProtocolParams, start_height: u64, name: &str, desc: &str) -> Hash {
    let probe = new_mock_zenon_with_params(base_params);
    if start_height > 1 {
        probe.insert_momentums_to(start_height);
    }
    let create = probe
        .insert_send_block(
            AccountBlock {
                address: g::SPORK.address,
                to_address: SPORK_CONTRACT,
                data: ABI_SPORK
                    .pack_method(
                        SPORK_CREATE_METHOD_NAME,
                        &[
                            AbiValue::String(name.to_string()),
                            AbiValue::String(desc.to_string()),
                        ],
                    )
                    .expect("pack Spork.Create"),
                ..AccountBlock::default()
            },
            None,
            SKIP_VM_CHANGES,
        )
        .expect("probe Spork.Create");
    let id = create.hash;
    probe.stop_panic();
    id
}

/// Thin wrapper allowing `Arc<dyn Zenon>` to be constructed from an `Arc<MockZenonImpl>`.
fn as_zenon(z: &Arc<MockZenonImpl>) -> Arc<dyn Zenon> {
    Arc::clone(z) as Arc<dyn Zenon>
}

fn activate_spork_arc(
    z: &Arc<MockZenonImpl>,
    expected_id: Hash,
    name: &str,
    desc: &str,
    advance_to_height: Option<u64>,
) -> (Hash, u64) {
    let create = z
        .insert_send_block(
            AccountBlock {
                address: g::SPORK.address,
                to_address: SPORK_CONTRACT,
                data: ABI_SPORK
                    .pack_method(
                        SPORK_CREATE_METHOD_NAME,
                        &[
                            AbiValue::String(name.to_string()),
                            AbiValue::String(desc.to_string()),
                        ],
                    )
                    .expect("pack Spork.Create"),
                ..AccountBlock::default()
            },
            None,
            SKIP_VM_CHANGES,
        )
        .expect("Spork.Create");
    assert_eq!(create.hash, expected_id, "deterministic spork id mismatch");
    z.insert_new_momentum();
    z.insert_send_block(
        AccountBlock {
            address: g::SPORK.address,
            to_address: SPORK_CONTRACT,
            data: ABI_SPORK
                .pack_method(SPORK_ACTIVATE_METHOD_NAME, &[AbiValue::Hash(create.hash)])
                .expect("pack Spork.Activate"),
            ..AccountBlock::default()
        },
        None,
        SKIP_VM_CHANGES,
    )
    .expect("Spork.Activate");
    z.insert_new_momentum();
    z.insert_new_momentum();

    let spork_api = SporkApi::new(&as_zenon(z));
    let list = spork_api.get_all(0, 20).expect("spork get_all");
    let sp = list
        .list
        .iter()
        .find(|s| s.id == create.hash)
        .expect("created spork found");
    let enf = sp.enforcement_height;
    if let Some(target_h) = advance_to_height {
        z.insert_momentums_to(target_h);
    } else {
        z.insert_momentums_to(enf + 1);
    }
    (create.hash, enf)
}

// =============================================================================
// Rule 1: Ledger Double-Spend & Value Conservation (`test/bend/ledger/`)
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
    if err.is_vm_error(VmError::InsufficientBalance) {
        return true;
    }
    match err {
        VmExecError::Verifier(
            VerifierError::AbFromBlockMissing
            | VerifierError::AbFromBlockAlreadyReceived
            | VerifierError::AbFromBlockReceiverMismatch
            | VerifierError::AbPreviousMissing
            | VerifierError::AbPrevHasCementedOnTop
            | VerifierError::AbPrevHeightExists,
        ) => true,
        other => {
            let s = other.to_string();
            s.contains("insufficient balance")
                || s.contains("from-block missing")
                || s.contains("already received")
                || s.contains("receiver mismatch")
                || s.contains("previous missing")
                || s.contains("cemented")
                || s.contains("height exists")
        }
    }
}

struct LedgerNode {
    z: Arc<MockZenonImpl>,
    sup: Supervisor,
    token: ZenonTokenStandard,
    sends: Vec<Hash>,
    unknown: bool,
}

impl LedgerNode {
    fn new_with_params(params: ProtocolParams) -> Self {
        let z = new_mock_zenon_with_params(params);
        let sup = new_supervisor_with_params(Some(z.chain()), Some(z.consensus()), z.params());
        z.insert_momentums_to(3);
        Self {
            z,
            sup,
            token: ZNN_TOKEN_STANDARD,
            sends: Vec::new(),
            unknown: false,
        }
    }

    fn new() -> Self {
        Self::new_with_params(ProtocolParams::alphanet())
    }

    fn balance(&self, i: usize) -> u64 {
        let store = self
            .z
            .chain()
            .get_frontier_account_store(users()[i].address);
        let amount = store.get_balance(self.token).expect("get_balance");
        bigint_to_u64_checked(&amount, &format!("account {i}"))
    }

    fn balances(&self) -> Vec<u64> {
        (0..users().len()).map(|i| self.balance(i)).collect()
    }

    fn height(&self, i: usize) -> u64 {
        self.z
            .chain()
            .get_frontier_account_store(users()[i].address)
            .identifier()
            .expect("account identifier")
            .height
    }

    fn heights(&self) -> Vec<u64> {
        (0..users().len()).map(|i| self.height(i)).collect()
    }

    fn build_block(&self, op: LedgerOp) -> AccountBlock {
        let (acc, height) = match op {
            LedgerOp::Send { acc, height, .. } | LedgerOp::Receive { acc, height, .. } => {
                (acc, height)
            }
            LedgerOp::Tick => unreachable!("tick is not a block"),
        };
        let kp = users()[acc];
        let store = self.z.chain().get_frontier_account_store(kp.address);
        let mom_ack = self
            .z
            .chain()
            .get_frontier_momentum_store()
            .expect("frontier momentum store")
            .identifier()
            .expect("frontier identifier");
        let mut b = AccountBlock {
            version: 1,
            chain_identifier: self.z.chain().chain_identifier(),
            address: kp.address,
            height,
            momentum_acknowledged: mom_ack,
            fused_plasma: ACCOUNT_BLOCK_BASE_PLASMA,
            amount: WireInt::zero(),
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
                b.to_address = users()[to].address;
                b.token_standard = ZNN_TOKEN_STANDARD;
                b.amount = WireInt::from(amount);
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
        let chain = self.z.chain();
        let insert = chain.acquire_insert("bend ledger rule");
        let res = chain.add_account_block_transaction(&insert, tx);
        drop(insert);
        res.map_err(VmExecError::Chain)
    }

    fn do_op(&mut self, op: LedgerOp, unexpected: &mut Vec<String>) -> (bool, Option<String>) {
        if matches!(op, LedgerOp::Tick) {
            self.z.insert_new_momentum();
            return (true, None);
        }
        let mut b = self.build_block(op);
        match self.submit(&mut b) {
            Ok(()) => {
                if matches!(op, LedgerOp::Send { .. }) {
                    self.sends.push(b.hash);
                }
                (true, None)
            }
            Err(err) => {
                if !is_known_ledger_refusal(&err) {
                    unexpected.push(format!(
                        "{op}: refused for a reason outside the rule: {err}"
                    ));
                }
                (false, Some(err.to_string()))
            }
        }
    }
}

impl Drop for LedgerNode {
    fn drop(&mut self) {
        self.z.stop_panic();
    }
}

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
    let mut n = LedgerNode::new();
    let bals = n.balances();
    let heights = n.heights();
    let mut ops = Vec::with_capacity(steps.len());
    let mut unexpected = Vec::new();
    let mut marks = String::new();
    let mut dirty: HashSet<usize> = HashSet::new();

    for s in steps {
        let op = s(&n, &dirty);
        let (ok, _err) = n.do_op(op, &mut unexpected);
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
    (12_000 * g::ZEXP as u64) / 10 * 6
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
    let mut rng = StdRng::seed_from_u64(seed);
    let mut steps = Vec::with_capacity(length + 1);
    let mut since_tick = 0usize;
    for _ in 0..length {
        if since_tick >= 4 || rng.gen_range(0..5) == 0 {
            steps.push(l_tick());
            since_tick = 0;
            continue;
        }
        since_tick += 1;
        let acc = rng.gen_range(0..4);
        let to = rng.gen_range(0..4);
        let pick = rng.gen_range(0..6);
        let id = rng.gen_range(0..6);
        let delta = rng.gen_range(0..8);
        let small_amt = 1 + rng.gen_range(0..1000u64);
        let extra_amt = rng.gen_range(0..1_000_000u64);
        let is_send = rng.gen_range(0..2) == 0;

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
    let mut src = String::from(
        "import Base\nimport ./ledger/ledger.bend as L\nimport ./ledger/trace.bend as T\n\ndef main() -> IO(Unit):\n  do IO<Unit>:\n",
    );
    for r in results {
        let blocks: Vec<String> = r.ops.iter().map(|o| o.bend()).collect();
        src.push_str(&format!(
            "    IO.print(T.Trace.run([{}], L.State{{{}, {}, [], 0n}}))\n",
            blocks.join(", "),
            bend_nat_list(&r.bals),
            bend_nat_list(&r.heights)
        ));
    }
    run_bend("ledger", &src, results.len())
}

#[test]
fn ledger_model_matches_node() {
    let _fault_guard = ArmedMarkerGuard::new();
    let mut results = Vec::new();
    for (name, steps) in ledger_scripted() {
        results.push(run_ledger_scenario(name, &steps));
    }
    let seed = env_count("BEND_SEED", 1, 0) as u64;
    let count = env_count("BEND_RANDOM", 40, 0) as usize;
    for i in 0..count {
        let steps = ledger_random(seed + i as u64, 16);
        results.push(run_ledger_scenario(
            &format!("random-{}", seed + i as u64),
            &steps,
        ));
    }

    let model_lines = run_ledger_model(&results);
    let mut failures = 0usize;
    for (r, model_line) in results.iter().zip(model_lines.iter()) {
        for msg in &r.unexpected {
            println!("bend-check: {}: {msg}", r.name);
            failures += 1;
        }
        if r.node_line != *model_line {
            failures += 1;
            println!("bend-diff: {}: the node and the model disagree", r.name);
            println!("  node:  {}", r.node_line);
            println!("  model: {model_line}");
        }
    }
    assert_eq!(
        failures, 0,
        "ledger model and node disagreed ({failures} failures)"
    );
}

#[test]
fn replacement_spends_once() {
    let _fault_guard = ArmedMarkerGuard::new();
    for round in 0..12u64 {
        let mut n = LedgerNode::new();
        let before = n.balance(0);
        let h = n.height(0) + 1;
        let mut first = n.build_block(LedgerOp::Send {
            acc: 0,
            to: 1,
            amount: 1000 + round,
            height: h,
        });
        n.submit(&mut first).expect("first send");
        let mut second = n.build_block(LedgerOp::Send {
            acc: 0,
            to: 2,
            amount: 5000 + round,
            height: h,
        });
        let (winner, loser, winner_to) = match n.submit(&mut second) {
            Ok(()) => (second, first, 2usize),
            Err(_) => (first, second, 1usize),
        };
        let winner_amt = winner.amount.to_u64().expect("u64");
        assert_eq!(
            n.balance(0),
            before - winner_amt,
            "round {round}: sender balance mismatch"
        );
        assert_eq!(n.height(0), h, "round {round}: sender height mismatch");
        n.z.insert_new_momentum();
        let store =
            n.z.chain()
                .get_frontier_momentum_store()
                .expect("frontier store");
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
    }
}

#[test]
fn rollback_keeps_total() {
    let _fault_guard = ArmedMarkerGuard::new();
    let mut n = LedgerNode::new();
    let start =
        n.z.chain()
            .get_frontier_momentum_store()
            .expect("frontier store")
            .identifier()
            .expect("frontier identifier");
    let total = n.balance(0) + n.balance(1);
    const AMOUNT: u64 = 123_456;

    let mut send = n.build_block(LedgerOp::Send {
        acc: 0,
        to: 1,
        amount: AMOUNT,
        height: n.height(0) + 1,
    });
    n.submit(&mut send).expect("send");
    n.z.insert_new_momentum();
    n.sends = vec![send.hash];
    let mut recv = n.build_block(LedgerOp::Receive {
        acc: 1,
        id: 0,
        height: n.height(1) + 1,
    });
    n.submit(&mut recv).expect("recv");
    n.z.insert_new_momentum();
    assert_eq!(n.balance(0) + n.balance(1), total);

    let chain = n.z.chain();
    let insert = chain.acquire_insert("bend ledger rule rollback");
    chain.rollback_to(&insert, start).expect("rollback_to");
    drop(insert);

    let check = |n: &LedgerNode, when: &str| {
        let sent =
            n.z.chain()
                .get_frontier_account_store(users()[0].address)
                .by_hash(send.hash)
                .expect("by_hash");
        let received =
            n.z.chain()
                .get_frontier_account_store(users()[1].address)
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
    n.z.insert_new_momentum();
    check(&n, "one momentum later");
    if n.z
        .chain()
        .get_frontier_account_store(users()[1].address)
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
    n.z.insert_new_momentum();
    check(&n, "two momentums later");
}

// =============================================================================
// Rule 2: Contract Escrow & Lock Payouts (`test/bend/escrow/`)
// =============================================================================

#[derive(Clone, Debug)]
struct EscrowCall {
    at: String,
    kind: char, // 'C' create, 'U' unlock, 'X' reclaim, 'F' failed call, 'T' tick
    claim: bool,
    lock: bool,
    cancel: bool,
    from: usize,
    payee: usize,
    amount: u64,
    expiry: i64,
    id: usize,
    key: bool,
}

impl EscrowCall {
    fn bend(&self) -> String {
        match self.kind {
            'C' => {
                let payee = if self.lock { self.from } else { self.payee };
                format!(
                    "E.Create{{{}, {}, {}, {}}}",
                    bend_nat(self.from as u64),
                    bend_nat(payee as u64),
                    bend_nat(self.amount),
                    bend_nat(self.expiry as u64)
                )
            }
            'U' => {
                let key = if self.key { "True{}" } else { "False{}" };
                if self.claim {
                    format!(
                        "E.Claim{{{}, {key}, {}}}",
                        bend_nat(self.id as u64),
                        bend_nat(self.from as u64)
                    )
                } else {
                    format!("E.Unlock{{{}, {key}}}", bend_nat(self.id as u64))
                }
            }
            'F' => format!(
                "E.Failed{{{}, {}}}",
                bend_nat(self.from as u64),
                bend_nat(self.amount)
            ),
            'X' => {
                if self.cancel {
                    format!(
                        "E.Cancel{{{}, {}}}",
                        bend_nat(self.from as u64),
                        bend_nat(self.id as u64)
                    )
                } else {
                    format!(
                        "E.Reclaim{{{}, {}}}",
                        bend_nat(self.from as u64),
                        bend_nat(self.id as u64)
                    )
                }
            }
            _ => "E.Tick{}".to_string(),
        }
    }

    fn describe(&self) -> String {
        let body = match self.kind {
            'C' => format!(
                "create by {} for {} amount {} expiry {}",
                self.from, self.payee, self.amount, self.expiry
            ),
            'U' => format!(
                "unlock entry {} by {}, right preimage or signature: {}",
                self.id, self.from, self.key
            ),
            'F' => format!(
                "sentinel registration without the deposit by {} amount {}",
                self.from, self.amount
            ),
            'X' => format!("reclaim or cancel entry {} by {}", self.id, self.from),
            _ => "momentum".to_string(),
        };
        if self.at.is_empty() {
            body
        } else {
            format!("{}: {body}", self.at)
        }
    }
}

fn preimage(id: usize) -> Vec<u8> {
    hash_sha3(format!("bend escrow rule preimage {id}").as_bytes()).to_vec()
}

fn htlc_spork_id() -> Hash {
    static ID: OnceLock<Hash> = OnceLock::new();
    *ID.get_or_init(|| {
        probe_spork_id(
            ProtocolParams::alphanet(),
            3,
            "spork-htlc",
            "activate spork-htlc",
        )
    })
}

fn ptlc_spork_id() -> Hash {
    static ID: OnceLock<Hash> = OnceLock::new();
    *ID.get_or_init(|| {
        probe_spork_id(
            ProtocolParams::alphanet(),
            3,
            "spork-ptlc",
            "activate spork-ptlc",
        )
    })
}

struct HtlcNode {
    base: LedgerNode,
    ptlc: bool,
    contract: Address,
    htlc: HtlcApi,
    ptlc_api: PtlcApi,
    ledger: LedgerApi,
    entries: Vec<Hash>,
    holders: Vec<usize>,
}

impl HtlcNode {
    fn new(ptlc: bool) -> Self {
        let (kind, name, desc, id, contract) = if ptlc {
            (
                SporkKind::Ptlc,
                "spork-ptlc",
                "activate spork-ptlc",
                ptlc_spork_id(),
                PTLC_CONTRACT,
            )
        } else {
            (
                SporkKind::Htlc,
                "spork-htlc",
                "activate spork-htlc",
                htlc_spork_id(),
                HTLC_CONTRACT,
            )
        };
        let params = ProtocolParams::alphanet().with_spork_override(kind, id);
        let base = LedgerNode::new_with_params(params);
        activate_spork_arc(&base.z, id, name, desc, Some(20));
        let z_dyn = as_zenon(&base.z);
        let htlc = HtlcApi::new(&z_dyn);
        let ptlc_api = PtlcApi::new(&z_dyn);
        let ledger = LedgerApi::new(z_dyn);
        Self {
            base,
            ptlc,
            contract,
            htlc,
            ptlc_api,
            ledger,
            entries: Vec::new(),
            holders: Vec::new(),
        }
    }

    fn now(&self) -> i64 {
        self.base
            .z
            .chain()
            .get_frontier_momentum_store()
            .expect("frontier store")
            .get_frontier_momentum()
            .expect("fm")
            .expect("fm some")
            .timestamp_unix as i64
    }

    fn holds(&self) -> U256 {
        self.base
            .z
            .chain()
            .get_frontier_account_store(self.contract)
            .get_balance(ZNN_TOKEN_STANDARD)
            .expect("contract balance")
    }

    fn held(&self, hash: Hash) -> bool {
        let res = if self.ptlc {
            self.ptlc_api.get_by_id(hash).map(|_| ())
        } else {
            self.htlc.get_by_id(hash).map(|_| ())
        };
        match res {
            Ok(()) => true,
            Err(err) if err.message().contains("data non existent") => false,
            Err(err) => panic!("held({hash}) unexpected error: {err}"),
        }
    }

    fn exists(&self, id: usize) -> bool {
        if id >= self.entries.len() {
            false
        } else {
            self.held(self.entries[id])
        }
    }

    fn maker(&self, id: usize) -> Option<usize> {
        if id >= self.entries.len() {
            return None;
        }
        let who = if self.ptlc {
            self.ptlc_api.get_by_id(self.entries[id]).ok()?.time_locked
        } else {
            self.htlc.get_by_id(self.entries[id]).ok()?.time_locked
        };
        users().iter().position(|kp| kp.address == who)
    }

    fn entry_hash(&self, id: usize) -> Hash {
        if id < self.entries.len() {
            self.entries[id]
        } else {
            Hash::new(format!("no entry {id}").as_bytes())
        }
    }

    fn send_to(
        &self,
        kp: &KeyPair,
        to: Address,
        data: Vec<u8>,
        amount: u64,
    ) -> Result<AccountBlock, VmExecError> {
        let signer = signer_for(kp);
        let mut template = AccountBlock {
            block_type: BLOCK_TYPE_USER_SEND,
            address: kp.address,
            to_address: to,
            token_standard: ZNN_TOKEN_STANDARD,
            amount: WireInt::from(amount),
            data,
            ..AccountBlock::default()
        };
        let tx = self
            .base
            .sup
            .generate_from_template(&mut template, Some(&*signer))?;
        let blk = tx.block.clone();
        let chain = self.base.z.chain();
        let insert = chain.acquire_insert("bend escrow rule");
        let res = chain.add_account_block_transaction(&insert, tx);
        drop(insert);
        res.map_err(VmExecError::Chain)?;
        Ok(blk)
    }

    fn settle(&self) -> Vec<Vec<RpcAccountBlock>> {
        self.base.z.insert_new_momentum();
        self.base.z.insert_new_momentum();
        let mut got = vec![Vec::new(); users().len()];
        for (i, kp) in users().iter().enumerate() {
            let unr = self
                .ledger
                .get_unreceived_blocks_by_address(kp.address, 0, 50)
                .expect("get_unreceived_blocks_by_address");
            for b in unr.list {
                let hdr = b.block.header();
                self.base
                    .z
                    .insert_receive_block(hdr, None, None, SKIP_VM_CHANGES);
                got[i].push(b);
            }
        }
        got
    }

    fn fail_call(&mut self, c: &EscrowCall, checks: &mut Vec<String>) -> (bool, bool) {
        let what = c.describe();
        let held = || {
            self.base
                .z
                .chain()
                .get_frontier_account_store(SENTINEL_CONTRACT)
                .get_balance(ZNN_TOKEN_STANDARD)
                .expect("sentinel balance")
        };
        let before = held();
        let data = ABI_SENTINEL
            .pack_method(REGISTER_SENTINEL_METHOD_NAME, &[])
            .expect("pack RegisterSentinel");
        let b = match self.send_to(users()[c.from], SENTINEL_CONTRACT, data, c.amount) {
            Ok(b) => b,
            Err(err) => {
                if !err.is_vm_error(VmError::InsufficientBalance) {
                    let msg = format!("{what}: refused for a reason outside the rule: {err}");
                    println!("bend-check: {msg}");
                    checks.push(msg);
                }
                return (false, false);
            }
        };
        let all = self.settle();
        let (ok, there) = answered(&self.ledger, &what, b.hash, checks);
        if !there {
            self.base.unknown = true;
            return (false, true);
        }
        if ok {
            let msg = format!("{what}: the contract accepted a registration without the deposit");
            println!("bend-check: {msg}");
            checks.push(msg);
            return (false, true);
        }
        let got = &all[c.from];
        let after = held();
        if got.is_empty() && after.checked_sub(before) == Some(U256::from(c.amount)) {
            let msg = format!(
                "{what}: refused, and the amount was not given back: the contract held {before} before and {after} after, and no block came back"
            );
            println!("bend-check: {msg}");
            checks.push(msg);
            return (false, true);
        }
        for (i, blocks) in all.iter().enumerate() {
            if i != c.from && !blocks.is_empty() {
                let msg = format!(
                    "{what}: {} block(s) went to account {i}, which made no call",
                    blocks.len()
                );
                println!("bend-check: {msg}");
                checks.push(msg);
            }
        }
        if after != before {
            let msg = format!("{what}: the contract held {before} before and {after} after");
            println!("bend-check: {msg}");
            checks.push(msg);
        }
        if got.len() != 1 || got[0].block.amount != WireInt::from(c.amount) {
            let msg = format!(
                "{what}: {} block(s) came back, want one carrying the amount",
                got.len()
            );
            println!("bend-check: {msg}");
            checks.push(msg);
            return (false, true);
        }
        if got[0].block.address != SENTINEL_CONTRACT
            || got[0].block.token_standard != ZNN_TOKEN_STANDARD
        {
            let msg = format!(
                "{what}: the block that came back is from {} in {}, want the Sentinel contract in ZNN",
                got[0].block.address, got[0].block.token_standard
            );
            println!("bend-check: {msg}");
            checks.push(msg);
            return (false, true);
        }
        self.base.sends = vec![got[0].block.hash];
        let mut r = self.base.build_block(LedgerOp::Receive {
            acc: c.from,
            id: 0,
            height: self.base.height(c.from) + 1,
        });
        match self.base.submit(&mut r) {
            Err(VmExecError::Verifier(VerifierError::AbFromBlockAlreadyReceived)) => {}
            other => {
                let msg = format!("{what}: receiving the refund a second time: {other:?}");
                println!("bend-check: {msg}");
                checks.push(msg);
            }
        }
        (true, true)
    }

    fn do_call(&mut self, c: &EscrowCall, checks: &mut Vec<String>) -> (bool, bool) {
        let what = c.describe();
        match c.kind {
            'T' => {
                self.base.z.insert_new_momentum();
                return (true, true);
            }
            'F' => return self.fail_call(c, checks),
            'C' => {
                let data = if self.ptlc {
                    ABI_PTLC
                        .pack_method(
                            CREATE_PTLC_METHOD_NAME,
                            &[
                                AbiValue::Int64(c.expiry),
                                AbiValue::Uint8(POINT_TYPE_ED25519),
                                AbiValue::Bytes(users()[c.payee].public.to_vec()),
                                AbiValue::Address(ZERO_ADDRESS),
                            ],
                        )
                        .expect("pack CreatePtlc")
                } else {
                    let hash_lock = hash_sha3(&preimage(self.entries.len())).to_vec();
                    ABI_HTLC
                        .pack_method(
                            CREATE_HTLC_METHOD_NAME,
                            &[
                                AbiValue::Address(users()[c.payee].address),
                                AbiValue::Int64(c.expiry),
                                AbiValue::Uint8(HASH_TYPE_SHA3),
                                AbiValue::Uint8(32),
                                AbiValue::Bytes(hash_lock),
                            ],
                        )
                        .expect("pack CreateHtlc")
                };
                let before = self.holds();
                let b = match self.send_to(users()[c.from], self.contract, data, c.amount) {
                    Ok(b) => b,
                    Err(err) => {
                        if !err.is_vm_error(VmError::InsufficientBalance)
                            && !err.is_vm_error(VmError::InvalidTokenOrAmount)
                        {
                            let msg =
                                format!("{what}: refused for a reason outside the rule: {err}");
                            println!("bend-check: {msg}");
                            checks.push(msg);
                        }
                        return (false, false);
                    }
                };
                let all = self.settle();
                let (ok, there) = answered(&self.ledger, &what, b.hash, checks);
                if !there {
                    self.base.unknown = true;
                    return (false, true);
                }
                let held = self.held(b.hash);
                if held != ok {
                    let msg = format!(
                        "{what}: the contract's status says accepted={ok}, but it holds the entry: {held}"
                    );
                    println!("bend-check: {msg}");
                    checks.push(msg);
                }
                if !ok {
                    let mut back = U256::ZERO;
                    for blk in &all[c.from] {
                        let amount = blk
                            .block
                            .amount
                            .as_u256()
                            .expect("returned amount is a non-negative u256");
                        back = back.checked_add(amount).expect("returned amounts fit u256");
                    }
                    let after = self.holds();
                    let amt = U256::from(c.amount);
                    if all[c.from].is_empty() && after.checked_sub(before) == Some(amt) {
                        let msg = format!(
                            "{what}: refused, and the amount was not given back: the contract held {before} before and {after} after, and no block came back"
                        );
                        println!("bend-check: {msg}");
                        checks.push(msg);
                    } else if all[c.from].len() != 1 || back != amt || after != before {
                        let msg = format!(
                            "{what}: refused, and {} block(s) came back carrying {back}, want one carrying {}; the contract held {before} before and {after} after",
                            all[c.from].len(),
                            c.amount
                        );
                        println!("bend-check: {msg}");
                        checks.push(msg);
                    }
                    return (false, true);
                }
                self.entries.push(b.hash);
                self.holders.push(c.payee);
                return (true, true);
            }
            _ => {}
        }

        let before = self.exists(c.id);
        let data = if c.kind == 'U' && self.ptlc {
            let holder = if c.id < self.holders.len() {
                users()[self.holders[c.id]]
            } else {
                users()[0]
            };
            let mut msg = get_ptlc_unlock_message(
                self.base.z.chain().chain_identifier(),
                POINT_TYPE_ED25519,
                self.entry_hash(c.id),
                users()[c.from].address,
            );
            if !c.key {
                msg[0] ^= 1;
            }
            let sig = holder.sign(&msg).to_vec();
            ABI_PTLC
                .pack_method(
                    UNLOCK_PTLC_METHOD_NAME,
                    &[AbiValue::Hash(self.entry_hash(c.id)), AbiValue::Bytes(sig)],
                )
                .expect("pack UnlockPtlc")
        } else if c.kind == 'U' {
            let key = if c.key {
                preimage(c.id)
            } else {
                preimage(c.id + 1000)
            };
            ABI_HTLC
                .pack_method(
                    UNLOCK_HTLC_METHOD_NAME,
                    &[AbiValue::Hash(self.entry_hash(c.id)), AbiValue::Bytes(key)],
                )
                .expect("pack UnlockHtlc")
        } else if self.ptlc {
            ABI_PTLC
                .pack_method(
                    RECLAIM_PTLC_METHOD_NAME,
                    &[AbiValue::Hash(self.entry_hash(c.id))],
                )
                .expect("pack ReclaimPtlc")
        } else {
            ABI_HTLC
                .pack_method(
                    RECLAIM_HTLC_METHOD_NAME,
                    &[AbiValue::Hash(self.entry_hash(c.id))],
                )
                .expect("pack ReclaimHtlc")
        };

        let b = match self.send_to(users()[c.from], self.contract, data, 0) {
            Ok(b) => b,
            Err(err) => {
                let msg = format!("{what}: refused for a reason outside the rule: {err}");
                println!("bend-check: {msg}");
                checks.push(msg);
                return (false, false);
            }
        };
        self.settle();
        let (ok, there) = answered(&self.ledger, &what, b.hash, checks);
        if !there {
            self.base.unknown = true;
            return (false, true);
        }
        let after = self.exists(c.id);
        if (ok && !(before && !after)) || (!ok && after != before) {
            let msg = format!(
                "{what}: the contract's status says accepted={ok}, but the entry was held before: {before}, after: {after}"
            );
            println!("bend-check: {msg}");
            checks.push(msg);
        }
        (ok, true)
    }
}

type EscrowStep = Box<dyn Fn(&HtlcNode) -> EscrowCall>;

struct EscrowResult {
    name: String,
    bals: Vec<u64>,
    now: i64,
    calls: Vec<EscrowCall>,
    node_line: String,
    checks: Vec<String>,
}

fn e_create<F>(from: usize, payee: usize, amount_fn: F, in_sec: i64) -> EscrowStep
where
    F: Fn(u64) -> u64 + 'static,
{
    Box::new(move |n| EscrowCall {
        at: String::new(),
        kind: 'C',
        claim: false,
        lock: false,
        cancel: false,
        from,
        payee,
        amount: amount_fn(n.base.balance(from)),
        expiry: n.now() + in_sec,
        id: 0,
        key: false,
    })
}

fn e_unlock(by: usize, id: usize, key: bool) -> EscrowStep {
    Box::new(move |_| EscrowCall {
        at: String::new(),
        kind: 'U',
        claim: false,
        lock: false,
        cancel: false,
        from: by,
        payee: 0,
        amount: 0,
        expiry: 0,
        id,
        key,
    })
}

fn e_reclaim(by: usize, id: usize) -> EscrowStep {
    Box::new(move |_| EscrowCall {
        at: String::new(),
        kind: 'X',
        claim: false,
        lock: false,
        cancel: false,
        from: by,
        payee: 0,
        amount: 0,
        expiry: 0,
        id,
        key: false,
    })
}

fn e_refused(by: usize) -> EscrowStep {
    let amt = SENTINEL_ZNN_REGISTER_AMOUNT.to_u64().expect("u64");
    Box::new(move |_| EscrowCall {
        at: String::new(),
        kind: 'F',
        claim: false,
        lock: false,
        cancel: false,
        from: by,
        payee: 0,
        amount: amt,
        expiry: 0,
        id: 0,
        key: false,
    })
}

fn e_wait() -> EscrowStep {
    Box::new(|_| EscrowCall {
        at: String::new(),
        kind: 'T',
        claim: false,
        lock: false,
        cancel: false,
        from: 0,
        payee: 0,
        amount: 0,
        expiry: 0,
        id: 0,
        key: false,
    })
}

fn e_tick_call() -> EscrowCall {
    EscrowCall {
        at: String::new(),
        kind: 'T',
        claim: false,
        lock: false,
        cancel: false,
        from: 0,
        payee: 0,
        amount: 0,
        expiry: 0,
        id: 0,
        key: false,
    }
}

fn run_escrow(ptlc: bool, name: &str, steps: &[EscrowStep]) -> EscrowResult {
    let mut n = HtlcNode::new(ptlc);
    let bals = n.base.balances();
    let now = n.now();
    let mut calls = Vec::new();
    let mut checks = Vec::new();
    let mut marks = String::new();
    for (i, s) in steps.iter().enumerate() {
        let mut c = s(&n);
        c.claim = ptlc && c.kind == 'U';
        c.at = format!("{name} step {i}");
        let (ok, settled) = n.do_call(&c, &mut checks);
        c.at.clear();
        if c.kind == 'T' {
            calls.push(c);
            continue;
        }
        if settled {
            calls.push(e_tick_call());
            calls.push(c);
            calls.push(e_tick_call());
        } else {
            calls.push(c);
        }
        marks.push(mark_byte(ok, &mut n.base.unknown));
    }
    for b in n.base.balances() {
        marks.push_str(&format!(" {b}"));
    }
    let left = (0..n.entries.len()).filter(|&id| n.exists(id)).count();
    marks.push_str(&format!(" entries {left}"));
    EscrowResult {
        name: name.to_string(),
        bals,
        now,
        calls,
        node_line: marks,
        checks,
    }
}

fn escrow_scripted() -> Vec<(&'static str, Vec<EscrowStep>)> {
    vec![
        (
            "unlock-twice",
            vec![
                e_create(0, 1, |_| 500, 100),
                e_unlock(1, 0, true),
                e_unlock(1, 0, true),
                e_unlock(2, 0, true),
                e_reclaim(0, 0),
            ],
        ),
        (
            "unlock-then-reclaim",
            vec![
                e_create(0, 1, |_| 500, 60),
                e_unlock(2, 0, true),
                e_wait(),
                e_wait(),
                e_wait(),
                e_reclaim(0, 0),
                e_reclaim(1, 0),
            ],
        ),
        (
            "reclaim-twice",
            vec![
                e_create(0, 1, |_| 500, 30),
                e_reclaim(2, 0),
                e_reclaim(1, 0),
                e_reclaim(0, 0),
                e_reclaim(0, 0),
                e_reclaim(2, 0),
            ],
        ),
        (
            "reclaim-then-unlock",
            vec![
                e_create(0, 1, |_| 500, 30),
                e_wait(),
                e_reclaim(0, 0),
                e_unlock(1, 0, true),
                e_unlock(0, 0, true),
            ],
        ),
        (
            "wrong-preimage",
            vec![
                e_create(0, 1, |_| 500, 100),
                e_unlock(1, 0, false),
                e_unlock(0, 0, false),
                e_unlock(1, 3, true),
                e_unlock(1, 0, true),
                e_unlock(1, 0, false),
            ],
        ),
        (
            "expiry-edge-unlock",
            vec![
                e_create(0, 1, |_| 500, 40),
                e_unlock(1, 0, true),
                e_reclaim(0, 0),
            ],
        ),
        (
            "expiry-edge-reclaim",
            vec![
                e_create(0, 1, |_| 500, 30),
                e_unlock(1, 0, true),
                e_reclaim(0, 0),
                e_create(0, 1, |_| 700, 40),
                e_reclaim(0, 1),
                e_reclaim(0, 1),
            ],
        ),
        (
            "create-expired",
            vec![
                e_create(0, 1, |_| 500, 10),
                e_create(0, 1, |_| 500, 0),
                e_create(0, 1, |_| 500, 20),
                e_unlock(1, 0, true),
            ],
        ),
        (
            "refund-from-funds",
            vec![e_create(0, 1, |_| 500, 100), e_create(0, 1, |_| 200, 0)],
        ),
        (
            "create-overspend",
            vec![
                e_create(0, 1, |b| b + 1, 100),
                e_create(0, 1, |_| 0, 100),
                e_create(0, 1, |b| b, 100),
                e_create(0, 1, |_| 1, 100),
                e_create(0, 1, |b| b, 100),
                e_unlock(3, 0, true),
                e_unlock(3, 0, true),
            ],
        ),
        (
            "failed-call",
            vec![
                e_refused(0),
                e_refused(0),
                e_refused(2),
                e_create(0, 1, |_| 500, 100),
                e_refused(1),
                e_refused(0),
                e_unlock(1, 0, true),
                e_create(0, 1, |b| b, 100),
                e_refused(0),
                e_refused(3),
            ],
        ),
        (
            "two-entries",
            vec![
                e_create(0, 1, |_| 500, 200),
                e_create(2, 3, |_| 900, 60),
                e_unlock(0, 1, true),
                e_unlock(0, 1, true),
                e_reclaim(0, 0),
                e_unlock(0, 0, true),
                e_reclaim(2, 1),
                e_wait(),
                e_reclaim(0, 0),
            ],
        ),
    ]
}

fn escrow_random(seed: u64, length: usize) -> Vec<EscrowStep> {
    let mut rng = StdRng::seed_from_u64(seed);
    let mut steps = Vec::with_capacity(length);
    for _ in 0..length {
        let by = rng.gen_range(0..4);
        let other = rng.gen_range(0..4);
        let id = rng.gen_range(0..5);
        let pick = rng.gen_range(0..4);
        let in_sec = if rng.gen_range(0..2) == 0 {
            10 * (10 + rng.gen_range(0..50i64))
        } else {
            10 * rng.gen_range(0..10i64)
        };
        let right = rng.gen_range(0..10) < 7;
        if rng.gen_range(0..7) == 0 {
            steps.push(e_refused(by));
            continue;
        }
        let amt_val = 1 + rng.gen_range(0..100_000u64);
        match rng.gen_range(0..8) {
            0 => steps.push(e_wait()),
            1..=3 => {
                let s = match pick {
                    0 | 1 => e_create(by, other, move |_| amt_val, in_sec),
                    2 => e_create(by, other, |b| b, in_sec),
                    _ => e_create(by, other, |b| b + 1, in_sec),
                };
                steps.push(s);
            }
            4 | 5 => steps.push(e_unlock(by, id, right)),
            _ => steps.push(Box::new(move |n| {
                let from = if pick != 0 {
                    n.maker(id).unwrap_or(by)
                } else {
                    by
                };
                EscrowCall {
                    at: String::new(),
                    kind: 'X',
                    claim: false,
                    lock: false,
                    cancel: false,
                    from,
                    payee: 0,
                    amount: 0,
                    expiry: 0,
                    id,
                    key: false,
                }
            })),
        }
    }
    steps
}

const ESCROW_HEADER: &str = "import Base\nimport ./escrow/escrow.bend as E\nimport ./escrow/trace.bend as T\n\ndef main() -> IO(Unit):\n  do IO<Unit>:\n";

fn run_escrow_model(tag: &str, results: &[EscrowResult]) -> Vec<String> {
    let mut src = String::from(ESCROW_HEADER);
    for r in results {
        let calls: Vec<String> = r.calls.iter().map(|c| c.bend()).collect();
        src.push_str(&format!(
            "    IO.print(T.Trace.run([{}], E.Vault{{{}, [], {}, 0n}}))\n",
            calls.join(", "),
            bend_nat_list(&r.bals),
            bend_nat(r.now as u64)
        ));
    }
    run_bend(&format!("escrow-{tag}"), &src, results.len())
}

fn compare_escrow(ptlc: bool, id: &str) {
    let mut results = Vec::new();
    for (name, steps) in escrow_scripted() {
        results.push(run_escrow(ptlc, name, &steps));
    }
    let seed = env_count("BEND_SEED", 1, 0) as u64;
    let count = env_count("BEND_RANDOM", 40, 0) as usize;
    for i in 0..count {
        let steps = escrow_random(seed + i as u64, 14);
        results.push(run_escrow(
            ptlc,
            &format!("random-{}", seed + i as u64),
            &steps,
        ));
    }

    let model_lines = run_escrow_model(id, &results);
    let mut failures = 0usize;
    for (r, model_line) in results.iter().zip(model_lines.iter()) {
        failures += r.checks.len();
        if r.node_line != *model_line {
            failures += 1;
            println!("bend-diff: {}: the node and the model disagree", r.name);
            println!("  node:  {}", r.node_line);
            println!("  model: {model_line}");
        }
    }
    assert_eq!(
        failures, 0,
        "escrow {id} model and node disagreed ({failures} failures)"
    );
}

#[test]
fn escrow_model_matches_htlc() {
    let _fault_guard = ArmedMarkerGuard::new();
    compare_escrow(false, "BE-1");
}

#[test]
fn escrow_model_matches_ptlc() {
    let _fault_guard = ArmedMarkerGuard::new();
    compare_escrow(true, "BE-2");
}

// --- Stake & Fusion Locks (`lock_test.go`) ---

const STAKE_UNIT_SEC: i64 = 10;
const FUSE_MOMENTUMS: u64 = 4;
const COIN_UNIT: u64 = 100_000_000;

fn lock_dp_spork_id() -> Hash {
    static ID: OnceLock<Hash> = OnceLock::new();
    *ID.get_or_init(|| {
        let params = ProtocolParams::alphanet()
            .with_stake_durations(STAKE_UNIT_SEC, STAKE_UNIT_SEC, 12 * STAKE_UNIT_SEC)
            .with_fuse_expiration(FUSE_MOMENTUMS);
        probe_spork_id(params, 3, "dynamic-plasma", "activate dynamic-plasma")
    })
}

struct LockNode {
    base: LedgerNode,
    stake: bool,
    after_spork: bool,
    contract: Address,
    ledger: LedgerApi,
    entries: Vec<Hash>,
    owners: Vec<usize>,
    revoke_times: HashMap<Hash, i64>,
}

impl LockNode {
    fn new(stake: bool, after_spork: bool) -> Self {
        let mut params = ProtocolParams::alphanet()
            .with_stake_durations(STAKE_UNIT_SEC, STAKE_UNIT_SEC, 12 * STAKE_UNIT_SEC)
            .with_fuse_expiration(FUSE_MOMENTUMS);
        if after_spork {
            params = params.with_spork_override(SporkKind::DynamicPlasma, lock_dp_spork_id());
        }
        let mut base = LedgerNode::new_with_params(params);
        if after_spork {
            activate_spork_arc(
                &base.z,
                lock_dp_spork_id(),
                "dynamic-plasma",
                "activate dynamic-plasma",
                Some(20),
            );
            let active = base
                .z
                .chain()
                .get_frontier_momentum_store()
                .expect("frontier store")
                .is_spork_active(&base.z.params().spork_ids.dynamic_plasma)
                .expect("is_spork_active");
            assert!(active, "dynamic plasma spork not active after setup");
        }
        let contract = if stake {
            STAKE_CONTRACT
        } else {
            base.token = QSR_TOKEN_STANDARD;
            PLASMA_CONTRACT
        };
        let ledger = LedgerApi::new(as_zenon(&base.z));
        Self {
            base,
            stake,
            after_spork,
            contract,
            ledger,
            entries: Vec::new(),
            owners: Vec::new(),
            revoke_times: HashMap::new(),
        }
    }

    fn now(&self) -> i64 {
        self.base
            .z
            .chain()
            .get_frontier_momentum_store()
            .expect("frontier store")
            .get_frontier_momentum()
            .expect("fm")
            .expect("fm some")
            .timestamp_unix as i64
    }

    fn held(&self, hash: Hash, owner: usize) -> bool {
        let (_, ctx) =
            get_frontier_context(&self.base.z.chain(), &self.base.z.params(), self.contract)
                .expect("get_frontier_context");
        let res = if self.stake {
            get_stake_info(&*ctx.storage(), hash, users()[owner].address).map(|_| ())
        } else {
            get_fusion_info(&*ctx.storage(), users()[owner].address, hash).map(|_| ())
        };
        match res {
            Ok(()) => true,
            Err(err) if err.to_string().contains("data non existent") => false,
            Err(err) => panic!("lock held({hash}): {err}"),
        }
    }

    fn left(&self, hash: Hash, owner: usize) -> (I512, bool) {
        let (_, ctx) =
            get_frontier_context(&self.base.z.chain(), &self.base.z.params(), self.contract)
                .expect("get_frontier_context");
        if self.stake {
            match get_stake_info(&*ctx.storage(), hash, users()[owner].address) {
                Ok(info) => (info.amount, true),
                Err(err) if err.to_string().contains("data non existent") => (I512::ZERO, false),
                Err(err) => panic!("left stake: {err}"),
            }
        } else {
            match get_fusion_info(&*ctx.storage(), users()[owner].address, hash) {
                Ok(info) => (info.amount, true),
                Err(err) if err.to_string().contains("data non existent") => (I512::ZERO, false),
                Err(err) => panic!("left fusion: {err}"),
            }
        }
    }

    fn stake_state(&self, hash: Hash, owner: usize) -> (I512, i64, bool) {
        let (_, ctx) =
            get_frontier_context(&self.base.z.chain(), &self.base.z.params(), self.contract)
                .expect("get_frontier_context");
        match get_stake_info(&*ctx.storage(), hash, users()[owner].address) {
            Ok(info) => (info.amount, info.revoke_time, true),
            Err(err) if err.to_string().contains("data non existent") => (I512::ZERO, 0, false),
            Err(err) => panic!("stake_state: {err}"),
        }
    }

    fn send(&self, kp: &KeyPair, data: Vec<u8>, amount: u64) -> Result<AccountBlock, VmExecError> {
        let signer = signer_for(kp);
        let mut template = AccountBlock {
            block_type: BLOCK_TYPE_USER_SEND,
            address: kp.address,
            to_address: self.contract,
            token_standard: self.base.token,
            amount: WireInt::from(amount),
            data,
            ..AccountBlock::default()
        };
        let tx = self
            .base
            .sup
            .generate_from_template(&mut template, Some(&*signer))?;
        let blk = tx.block.clone();
        let chain = self.base.z.chain();
        let insert = chain.acquire_insert("bend escrow rule");
        let res = chain.add_account_block_transaction(&insert, tx);
        drop(insert);
        res.map_err(VmExecError::Chain)?;
        Ok(blk)
    }

    fn settle(&self) -> (Vec<usize>, Vec<u64>) {
        self.base.z.insert_new_momentum();
        self.base.z.insert_new_momentum();
        let mut blocks = vec![0usize; users().len()];
        let mut paid = vec![0u64; users().len()];
        for (i, kp) in users().iter().enumerate() {
            let unr = self
                .ledger
                .get_unreceived_blocks_by_address(kp.address, 0, 50)
                .expect("get_unreceived");
            for b in unr.list {
                let hdr = b.block.header();
                self.base
                    .z
                    .insert_receive_block(hdr, None, None, SKIP_VM_CHANGES);
                blocks[i] += 1;
                paid[i] += b.block.amount.to_u64().unwrap_or(0);
            }
        }
        (blocks, paid)
    }

    fn do_call(&mut self, c: &EscrowCall, checks: &mut Vec<String>) -> (bool, bool) {
        let what = c.describe();
        match c.kind {
            'T' => {
                self.base.z.insert_new_momentum();
                return (true, true);
            }
            'C' => {
                let data = if self.stake {
                    ABI_STAKE
                        .pack_method(STAKE_METHOD_NAME, &[AbiValue::Int64(c.expiry)])
                        .expect("pack Stake")
                } else {
                    ABI_PLASMA
                        .pack_method(
                            FUSE_METHOD_NAME,
                            &[AbiValue::Address(users()[c.payee].address)],
                        )
                        .expect("pack Fuse")
                };
                let b = match self.send(users()[c.from], data, c.amount) {
                    Ok(b) => b,
                    Err(err) => {
                        if !err.is_vm_error(VmError::InsufficientBalance) {
                            let msg =
                                format!("{what}: refused for a reason outside the rule: {err}");
                            println!("bend-check: {msg}");
                            checks.push(msg);
                        }
                        return (false, false);
                    }
                };
                self.settle();
                let (ok, there) = answered(&self.ledger, &what, b.hash, checks);
                if !there {
                    self.base.unknown = true;
                    return (false, true);
                }
                let held = self.held(b.hash, c.from);
                if held != ok {
                    let msg = format!(
                        "{what}: the contract's status says accepted={ok}, but it holds the entry: {held}"
                    );
                    println!("bend-check: {msg}");
                    checks.push(msg);
                }
                if !ok {
                    return (false, true);
                }
                self.entries.push(b.hash);
                self.owners.push(c.from);
                return (true, true);
            }
            _ => {}
        }

        let hash = if c.id < self.entries.len() {
            self.entries[c.id]
        } else {
            Hash::new(format!("no entry {}", c.id).as_bytes())
        };
        let data = if self.stake {
            ABI_STAKE
                .pack_method(CANCEL_STAKE_METHOD_NAME, &[AbiValue::Hash(hash)])
                .expect("pack CancelStake")
        } else {
            ABI_PLASMA
                .pack_method(CANCEL_FUSE_METHOD_NAME, &[AbiValue::Hash(hash)])
                .expect("pack CancelFuse")
        };
        let b = match self.send(users()[c.from], data, 0) {
            Ok(b) => b,
            Err(err) => {
                let msg = format!("{what}: refused for a reason outside the rule: {err}");
                println!("bend-check: {msg}");
                checks.push(msg);
                return (false, false);
            }
        };
        let (blocks, _paid) = self.settle();
        let (ok, there) = answered(&self.ledger, &what, b.hash, checks);
        if !there {
            self.base.unknown = true;
            return (false, true);
        }

        if self.stake && self.after_spork {
            let send_block = self
                .ledger
                .get_account_block_by_hash(b.hash)
                .ok()
                .flatten()
                .and_then(|sb| sb.paired_account_block);
            let Some(paired) = send_block else {
                let msg = format!("{what}: the call could not be read back: descendant check");
                println!("bend-unreadable: {msg}");
                panic!("bend-unreadable: {msg}");
            };
            let want_desc = usize::from(ok);
            if paired.block.descendant_blocks.len() != want_desc {
                let msg = format!(
                    "{what}: the contract's status says accepted={ok}, and its receive emitted {} descendant block(s), want {want_desc}",
                    paired.block.descendant_blocks.len()
                );
                println!("bend-check: {msg}");
                checks.push(msg);
            }
            if c.id < self.entries.len() {
                let (amount, revoke_time, still) = self.stake_state(hash, self.owners[c.id]);
                if ok {
                    if !still || !amount.is_zero() || revoke_time == 0 {
                        let msg = format!(
                            "{what}: accepted, and the stake is there: {still}, holding {amount}, revokeTime {revoke_time}, want it there, empty and revoked"
                        );
                        println!("bend-check: {msg}");
                        checks.push(msg);
                    }
                    if let Some(&prev) = self.revoke_times.get(&hash) {
                        let msg = format!(
                            "{what}: accepted a second cancel of an already-revoked stake (revoke time {prev} -> {revoke_time})"
                        );
                        println!("bend-check: {msg}");
                        checks.push(msg);
                    } else {
                        self.revoke_times.insert(hash, revoke_time);
                    }
                } else if let Some(&prev) = self.revoke_times.get(&hash) {
                    if !still || !amount.is_zero() || revoke_time != prev {
                        let msg = format!(
                            "{what}: refused repeat cancel altered the stored stake: there={still} amount={amount} revokeTime={revoke_time}, want true, 0, {prev}"
                        );
                        println!("bend-check: {msg}");
                        checks.push(msg);
                    }
                }
            }
        } else if ok && c.id < self.entries.len() {
            let (left, still) = self.left(hash, self.owners[c.id]);
            if self.stake && (!still || !left.is_zero()) {
                let msg = format!(
                    "{what}: accepted, and the stake is there: {still}, holding {left}, want it there and empty"
                );
                println!("bend-check: {msg}");
                checks.push(msg);
            } else if !self.stake && still {
                let msg =
                    format!("{what}: accepted, and the fusion is still there, holding {left}");
                println!("bend-check: {msg}");
                checks.push(msg);
            }
        }

        for (i, &count) in blocks.iter().enumerate() {
            let want = usize::from(ok && i == c.from);
            if count != want {
                let msg = format!(
                    "{what}: the contract's status says accepted={ok}, and account {i} received {count} block(s), want {want}"
                );
                println!("bend-check: {msg}");
                checks.push(msg);
            }
        }
        (ok, true)
    }
}

type LockStep = Box<dyn Fn(&LockNode) -> EscrowCall>;

fn k_lock<F>(from: usize, units_fn: F, periods: i64) -> LockStep
where
    F: Fn(u64) -> u64 + 'static,
{
    Box::new(move |n| {
        let amt = units_fn(n.base.balance(from) / COIN_UNIT) * COIN_UNIT;
        let expiry = if n.stake {
            periods * STAKE_UNIT_SEC
        } else {
            n.now() + 10 + 10 * FUSE_MOMENTUMS as i64
        };
        EscrowCall {
            at: String::new(),
            kind: 'C',
            claim: false,
            lock: true,
            cancel: false,
            from,
            payee: from,
            amount: amt,
            expiry,
            id: 0,
            key: false,
        }
    })
}

fn k_cancel(by: usize, id: usize) -> LockStep {
    Box::new(move |_| EscrowCall {
        at: String::new(),
        kind: 'X',
        claim: false,
        lock: false,
        cancel: false,
        from: by,
        payee: 0,
        amount: 0,
        expiry: 0,
        id,
        key: false,
    })
}

fn k_pause() -> LockStep {
    Box::new(|_| e_tick_call())
}

fn run_lock(stake: bool, after_spork: bool, name: &str, steps: &[LockStep]) -> EscrowResult {
    let mut n = LockNode::new(stake, after_spork);
    let bals = n.base.balances();
    let now = n.now();
    let mut calls = Vec::new();
    let mut checks = Vec::new();
    let mut marks = String::new();
    for (i, s) in steps.iter().enumerate() {
        let mut c = s(&n);
        c.cancel = stake && !after_spork && c.kind == 'X';
        let before = n.now();
        c.at = format!("{name} step {i}");
        let (ok, settled) = n.do_call(&c, &mut checks);
        c.at.clear();
        if c.kind == 'C' && stake {
            c.expiry += before + 10;
        }
        if c.kind == 'T' {
            calls.push(c);
            continue;
        }
        if settled {
            calls.push(e_tick_call());
            calls.push(c);
            calls.push(e_tick_call());
        } else {
            calls.push(c);
        }
        marks.push(mark_byte(ok, &mut n.base.unknown));
    }
    for b in n.base.balances() {
        marks.push_str(&format!(" {b}"));
    }
    let mut left = 0usize;
    for (id, &hash) in n.entries.iter().enumerate() {
        if stake && after_spork {
            let (_, revoke_time, still) = n.stake_state(hash, n.owners[id]);
            if still && revoke_time == 0 {
                left += 1;
            }
        } else if n.held(hash, n.owners[id]) {
            left += 1;
        }
    }
    marks.push_str(&format!(" entries {left}"));
    EscrowResult {
        name: name.to_string(),
        bals,
        now,
        calls,
        node_line: marks,
        checks,
    }
}

fn lock_scripted() -> Vec<(&'static str, Vec<LockStep>)> {
    vec![
        (
            "cancel-twice",
            vec![
                k_lock(0, |_| 50, 1),
                k_pause(),
                k_pause(),
                k_pause(),
                k_cancel(0, 0),
                k_cancel(0, 0),
                k_cancel(0, 0),
            ],
        ),
        (
            "cancel-early",
            vec![
                k_lock(0, |_| 50, 6),
                k_cancel(0, 0),
                k_cancel(0, 0),
                k_pause(),
                k_pause(),
                k_pause(),
                k_cancel(0, 0),
                k_cancel(0, 0),
            ],
        ),
        (
            "cancel-by-another",
            vec![
                k_lock(0, |_| 50, 1),
                k_pause(),
                k_pause(),
                k_pause(),
                k_cancel(1, 0),
                k_cancel(2, 0),
                k_cancel(0, 0),
                k_cancel(1, 0),
            ],
        ),
        (
            "cancel-unknown",
            vec![
                k_cancel(0, 0),
                k_lock(1, |_| 20, 1),
                k_cancel(1, 3),
                k_pause(),
                k_pause(),
                k_cancel(1, 0),
            ],
        ),
        (
            "two-locks",
            vec![
                k_lock(0, |_| 50, 1),
                k_lock(1, |_| 70, 2),
                k_lock(0, |_| 30, 1),
                k_cancel(0, 0),
                k_cancel(1, 1),
                k_cancel(0, 2),
                k_cancel(0, 0),
                k_cancel(0, 2),
                k_cancel(1, 0),
                k_cancel(1, 1),
            ],
        ),
        (
            "lock-overspend",
            vec![
                k_lock(0, |b| b + 1, 1),
                k_lock(0, |b| b, 1),
                k_lock(0, |_| 10, 1),
                k_pause(),
                k_pause(),
                k_cancel(0, 0),
                k_lock(0, |b| b, 1),
            ],
        ),
    ]
}

fn lock_random(seed: u64, length: usize) -> Vec<LockStep> {
    let mut rng = StdRng::seed_from_u64(seed);
    let mut steps = Vec::with_capacity(length);
    for _ in 0..length {
        let by = rng.gen_range(0..4);
        let id = rng.gen_range(0..4);
        let periods = 1 + rng.gen_range(0..6i64);
        let amt_pick = rng.gen_range(0..3);
        let amt_val = 10 + rng.gen_range(0..90u64);
        let owner = rng.gen_range(0..4) != 0;
        match rng.gen_range(0..8) {
            0 | 1 => steps.push(k_pause()),
            2..=4 => {
                let s = match amt_pick {
                    0 | 1 => k_lock(by, move |_| amt_val, periods),
                    _ => k_lock(by, |b| b + 1, periods),
                };
                steps.push(s);
            }
            _ => steps.push(Box::new(move |n| {
                let from = if owner && id < n.owners.len() {
                    n.owners[id]
                } else {
                    by
                };
                EscrowCall {
                    at: String::new(),
                    kind: 'X',
                    claim: false,
                    lock: false,
                    cancel: false,
                    from,
                    payee: 0,
                    amount: 0,
                    expiry: 0,
                    id,
                    key: false,
                }
            })),
        }
    }
    steps
}

fn compare_lock(stake: bool, after_spork: bool, id: &str) {
    let mut results = Vec::new();
    for (name, steps) in lock_scripted() {
        results.push(run_lock(stake, after_spork, name, &steps));
    }
    let seed = env_count("BEND_SEED", 1, 0) as u64;
    let count = env_count("BEND_RANDOM", 40, 0) as usize;
    for i in 0..count {
        let steps = lock_random(seed + i as u64, 14);
        results.push(run_lock(
            stake,
            after_spork,
            &format!("random-{}", seed + i as u64),
            &steps,
        ));
    }

    let model_lines = run_escrow_model(id, &results);
    let mut failures = 0usize;
    for (r, model_line) in results.iter().zip(model_lines.iter()) {
        failures += r.checks.len();
        if r.node_line != *model_line {
            failures += 1;
            println!("bend-diff: {}: the node and the model disagree", r.name);
            println!("  node:  {}", r.node_line);
            println!("  model: {model_line}");
        }
    }
    assert_eq!(
        failures, 0,
        "escrow {id} model and node disagreed ({failures} failures)"
    );
}

#[test]
fn escrow_model_matches_stake() {
    let _fault_guard = ArmedMarkerGuard::new();
    compare_lock(true, false, "BE-3");
}

#[test]
fn escrow_model_matches_stake_after_spork() {
    let _fault_guard = ArmedMarkerGuard::new();
    compare_lock(true, true, "BE-5");
}

#[test]
fn escrow_model_matches_fusion() {
    let _fault_guard = ArmedMarkerGuard::new();
    compare_lock(false, false, "BE-4");
}

// =============================================================================
// Rule 3: Plasma, PoW (PR #346), Dynamic Plasma & Spork Gating (`test/bend/plasma/`)
// =============================================================================

const PLASMA_MODEL_SCALE: u64 = 1_050; // 21,000 base plasma = 20 model units
const DIFF_MODEL_SCALE: u64 = 1_575_000; // 1500 * 1050 so pow_rate = 1
const PLASMA_POW_SPACE: u64 = 11_712_218_459_498; // floor(2^64 / 1_575_000)
const PLASMA_HALF_SPACE: u64 = 5_856_109_229_749; // floor(2^63 / 1_575_000)

fn qsr_big_to_model(qsr: &U256) -> u64 {
    let scaled = qsr.checked_mul_u64(2).expect("QSR amount fits u256");
    let unit = U256::from(g::ZEXP as u64);
    let (q, rem) = scaled.div_rem(unit);
    assert!(
        rem.is_zero(),
        "QSR amount {qsr} is not a multiple of 0.5 QSR"
    );
    q.to_u64().expect("QSR model fits u64")
}

fn model_to_qsr_big(m: u64) -> U256 {
    U256::from(m)
        .checked_mul_u64((g::ZEXP / 2) as u64)
        .expect("QSR amount fits u256")
}

fn snap_contract_receive_status(ledger: &LedgerApi, send_hash: Hash) -> Option<u64> {
    let blk = ledger.get_account_block_by_hash(send_hash).ok()??;
    let paired = blk.paired_account_block?;
    if paired.block.data.len() != 8 {
        return None;
    }
    Some(u64::from_be_bytes(
        paired.block.data[..8].try_into().expect("8 bytes"),
    ))
}

fn pow_digest64(ab: &AccountBlock) -> u64 {
    let data_hash = get_account_block_hash(ab);
    let mut joined = Vec::with_capacity(8 + 32);
    joined.extend_from_slice(&ab.nonce.data);
    joined.extend_from_slice(data_hash.as_bytes());
    let h = Hash::new(&joined);
    u64::from_le_bytes(h.as_bytes()[..8].try_into().expect("8 bytes"))
}

fn mine_nonce_meeting(ab: &mut AccountBlock, legacy: bool) -> (Nonce, u64) {
    let data_hash = get_account_block_hash(ab);
    for i in 0..50_000_000u64 {
        let mut n = Nonce::default();
        n.data.copy_from_slice(&i.to_le_bytes());
        ab.nonce = n;
        let ok = if legacy {
            check_pow_nonce_legacy(ab)
        } else {
            check_pow_nonce(ab)
        };
        if ok {
            let mut joined = Vec::with_capacity(8 + 32);
            joined.extend_from_slice(&n.data);
            joined.extend_from_slice(data_hash.as_bytes());
            let h = Hash::new(&joined);
            let d64 = u64::from_le_bytes(h.as_bytes()[..8].try_into().expect("8 bytes"));
            return (n, d64);
        }
    }
    panic!(
        "failed to mine deterministic PoW nonce for diff={} legacy={legacy}",
        ab.difficulty
    );
}

#[derive(Clone)]
struct PlasmaParamsSpec {
    max_fused_acc: u64,
    fuse_expiry: u64,
    max_base_in_mom: u64,
    fused_target: u64,
    pow_target: u64,
    max_pct: u64,
    price_denom: u64,
    spork_admin: u64,
    spork_delay: u64,
}

impl PlasmaParamsSpec {
    fn bend(&self) -> String {
        format!(
            "P.Params{{{}, {}, {}, 1n, 90n, 10000n, {}, {}, 20n, 2n, {}, {}, {}, {}, {}, {}, {}, {}}}",
            bend_nat(PLASMA_POW_SPACE),
            bend_nat(PLASMA_HALF_SPACE),
            bend_nat(MAX_DIFFICULTY_FOR_ACCOUNT_BLOCK / DIFF_MODEL_SCALE),
            bend_nat(MAX_DIFFICULTY_FOR_ACCOUNT_BLOCK / DIFF_MODEL_SCALE),
            bend_nat(self.max_fused_acc),
            bend_nat(self.fuse_expiry),
            bend_nat(self.max_base_in_mom),
            bend_nat(self.fused_target),
            bend_nat(self.pow_target),
            bend_nat(self.max_pct),
            bend_nat(self.price_denom),
            bend_nat(self.spork_admin),
            bend_nat(self.spork_delay),
        )
    }
}

fn plasma_dp_spork_id() -> Hash {
    static ID: OnceLock<Hash> = OnceLock::new();
    *ID.get_or_init(|| {
        let params = ProtocolParams::alphanet().with_fuse_expiration(4);
        probe_spork_id(params, 1, "dynamic-plasma", "Enable Dynamic Plasma")
    })
}

struct PlasmaHarness {
    z: Arc<MockZenonImpl>,
    sup: Supervisor,
    ver: Arc<dyn Verifier>,
    ledger: LedgerApi,
    accounts: [&'static KeyPair; 3],
    fusions: Vec<Hash>,
    spork_id: Hash,
    marks: String,
    actions: Vec<String>,
    checks: Vec<String>,
}

impl PlasmaHarness {
    fn new(with_dp_spork_override: bool) -> Self {
        let mut params = ProtocolParams::alphanet().with_fuse_expiration(4);
        if with_dp_spork_override {
            params = params.with_spork_override(SporkKind::DynamicPlasma, plasma_dp_spork_id());
        }
        let z = new_mock_zenon_with_params(params);
        let z_params = z.params();
        let sup =
            new_supervisor_with_params(Some(z.chain()), Some(z.consensus()), Arc::clone(&z_params));
        let params_for_plasma = Arc::clone(&z_params);
        let canonical_fn: CanonicalBasePlasmaFunc = Arc::new(move |chain_opt, block| {
            let ch = chain_opt.ok_or_else(|| VerifierError::Other("chain missing".into()))?;
            canonical_base_plasma_with_params(ch, block, Arc::clone(&params_for_plasma)).map_err(
                |err| match err {
                    VmExecError::Verifier(v) => v,
                    other => VerifierError::Other(other.to_string()),
                },
            )
        });
        let ver: Arc<dyn Verifier> = Arc::new(new_verifier_with_params(
            z.chain(),
            Some(z.consensus()),
            canonical_fn,
            z_params,
        ));
        let ledger = LedgerApi::new(as_zenon(&z));
        Self {
            z,
            sup,
            ver,
            ledger,
            accounts: [&*g::SPORK, &*g::USER6, &*g::USER7],
            fusions: Vec::new(),
            spork_id: ZERO_HASH,
            marks: String::new(),
            actions: Vec::new(),
            checks: Vec::new(),
        }
    }

    fn frontier_height(&self) -> u64 {
        self.z
            .chain()
            .get_frontier_momentum_store()
            .expect("frontier store")
            .get_frontier_momentum()
            .expect("fm")
            .expect("fm some")
            .height
    }

    fn frontier_prices(&self) -> (u64, u64) {
        let fm = self
            .z
            .chain()
            .get_frontier_momentum_store()
            .expect("frontier store")
            .get_frontier_momentum()
            .expect("fm")
            .expect("fm some");
        if fm.version >= DYNAMIC_PLASMA_MOMENTUM_VERSION {
            (fm.next_fusion_price, fm.next_work_price)
        } else {
            (MIN_RESOURCE_PRICE, MIN_RESOURCE_PRICE)
        }
    }

    fn spork_enforced(&self) -> bool {
        self.z
            .chain()
            .get_frontier_momentum_store()
            .expect("frontier store")
            .is_spork_active(&self.z.params().spork_ids.dynamic_plasma)
            .expect("is_spork_active")
    }

    fn qsr_balances_model(&self) -> Vec<u64> {
        self.accounts
            .iter()
            .map(|kp| {
                let bal = self
                    .z
                    .chain()
                    .get_frontier_account_store(kp.address)
                    .get_balance(QSR_TOKEN_STANDARD)
                    .expect("get_balance");
                qsr_big_to_model(&bal)
            })
            .collect()
    }

    fn fused_model(&self) -> Vec<u64> {
        let cache = self
            .z
            .chain()
            .get_frontier_cache_store()
            .expect("frontier cache store");
        self.accounts
            .iter()
            .map(|kp| {
                let amt = cache
                    .get_stake_beneficial_amount(kp.address)
                    .expect("get_stake_beneficial_amount");
                qsr_big_to_model(&amt)
            })
            .collect()
    }

    fn used_model(&self) -> Vec<u64> {
        let cache = self
            .z
            .chain()
            .get_frontier_cache_store()
            .expect("frontier cache store");
        self.accounts
            .iter()
            .enumerate()
            .map(|(i, kp)| {
                let committed = cache.get_chain_plasma(kp.address).expect("cache plasma");
                let uncommitted = self
                    .z
                    .chain()
                    .get_frontier_account_store(kp.address)
                    .get_chain_plasma()
                    .expect("account chain plasma");
                let diff = uncommitted.checked_sub(committed);
                assert!(
                    diff.is_some(),
                    "negative used plasma for acc {i}: {uncommitted} - {committed}"
                );
                let diff = diff.expect("checked above");
                let (q, rem) = diff.div_rem(U256::from(PLASMA_MODEL_SCALE));
                assert!(
                    rem.is_zero(),
                    "used plasma {diff} not multiple of {PLASMA_MODEL_SCALE}"
                );
                q.to_u64().expect("u64")
            })
            .collect()
    }

    fn active_fusions_count(&self) -> u64 {
        let (_, ctx) = get_frontier_context(&self.z.chain(), &self.z.params(), PLASMA_CONTRACT)
            .expect("plasma frontier ctx");
        let mut count = 0u64;
        for &f_hash in &self.fusions {
            for kp in &self.accounts {
                if get_fusion_info(&*ctx.storage(), kp.address, f_hash).is_ok() {
                    count += 1;
                    break;
                }
            }
        }
        count
    }

    fn pending_count(&self) -> u64 {
        self.accounts
            .iter()
            .map(|kp| {
                self.z
                    .chain()
                    .get_uncommitted_account_blocks_by_address(kp.address)
                    .len() as u64
            })
            .sum()
    }

    fn node_line(&self) -> String {
        let mut out = self.marks.clone();
        for v in self.qsr_balances_model() {
            out.push_str(&format!(" {v}"));
        }
        out.push_str(" fused");
        for v in self.fused_model() {
            out.push_str(&format!(" {v}"));
        }
        out.push_str(" used");
        for v in self.used_model() {
            out.push_str(&format!(" {v}"));
        }
        let sp_bit = u8::from(self.spork_enforced());
        let (fp, wp) = self.frontier_prices();
        out.push_str(&format!(
            " fusions {} pending {} h {} spork {} prices {} {}",
            self.active_fusions_count(),
            self.pending_count(),
            self.frontier_height(),
            sp_bit,
            fp,
            wp
        ));
        out
    }

    fn tick(&mut self) {
        self.z.insert_new_momentum();
        self.actions.push("P.Tick{}".to_string());
    }

    fn build_signed_plain_send(
        &self,
        from_idx: usize,
        to_idx: usize,
        fused_real: u64,
        diff_real: u64,
        nonce: Nonce,
    ) -> AccountBlock {
        let kp = self.accounts[from_idx];
        let to = self.accounts[to_idx].address;
        let fm = self
            .z
            .chain()
            .get_frontier_momentum_store()
            .expect("frontier store")
            .get_frontier_momentum()
            .expect("fm")
            .expect("fm some");
        let st = self.z.chain().get_frontier_account_store(kp.address);
        let (prev_hash, height) = match st.frontier().expect("frontier") {
            Some(fr) => (fr.hash, fr.height + 1),
            None => (ZERO_HASH, 1),
        };
        let mut ab = AccountBlock {
            version: 1,
            chain_identifier: self.z.chain().chain_identifier(),
            block_type: BLOCK_TYPE_USER_SEND,
            previous_hash: prev_hash,
            height,
            momentum_acknowledged: fm.identifier(),
            address: kp.address,
            to_address: to,
            amount: WireInt::zero(),
            token_standard: ZNN_TOKEN_STANDARD,
            data: Vec::new(),
            fused_plasma: fused_real,
            difficulty: diff_real,
            nonce,
            ..AccountBlock::default()
        };
        ab.hash = ab.compute_hash();
        ab.public_key = kp.public.to_vec();
        ab.signature = kp.sign(ab.hash.as_bytes()).to_vec();
        ab
    }

    fn prepare_pow_digest(
        &self,
        from_idx: usize,
        ab: &mut AccountBlock,
        diff_model: u64,
        nonce_mode: &str,
    ) -> u64 {
        if ab.difficulty == 0 {
            return 0;
        }
        let kp = self.accounts[from_idx];
        let resign = |ab: &mut AccountBlock, n: Nonce| {
            ab.nonce = n;
            ab.hash = ab.compute_hash();
            ab.public_key = kp.public.to_vec();
            ab.signature = kp.sign(ab.hash.as_bytes()).to_vec();
        };
        match nonce_mode {
            "valid_unsigned" => {
                let (n, d64) = mine_nonce_meeting(ab, false);
                resign(ab, n);
                d64 / DIFF_MODEL_SCALE
            }
            "valid_legacy" => {
                let (n, d64) = mine_nonce_meeting(ab, true);
                resign(ab, n);
                let dm = d64 / DIFF_MODEL_SCALE;
                assert!(
                    dm >= 2,
                    "mined legacy nonce produced scaled digest {dm} < 2"
                );
                dm
            }
            "bad_nonce" => {
                let bend_target = PLASMA_POW_SPACE - PLASMA_POW_SPACE / diff_model;
                for i in 0..10_000u64 {
                    let mut n = Nonce::default();
                    n.data.copy_from_slice(&i.to_le_bytes());
                    resign(ab, n);
                    if !check_pow_nonce(ab) {
                        let d64 = pow_digest64(ab);
                        let dm = d64 / DIFF_MODEL_SCALE;
                        if dm < bend_target {
                            return dm;
                        }
                    }
                }
                panic!("failed to find bad_nonce for diff={}", ab.difficulty);
            }
            other => panic!("unknown nonce_mode: {other}"),
        }
    }

    fn do_fuse(&mut self, from_idx: usize, ben_idx: usize, amount_model: u64) -> bool {
        let kp = self.accounts[from_idx];
        let ben = self.accounts[ben_idx].address;
        let qsr_amt = model_to_qsr_big(amount_model);
        let data = ABI_PLASMA
            .pack_method(FUSE_METHOD_NAME, &[AbiValue::Address(ben)])
            .expect("pack Fuse");
        let signer = signer_for(kp);
        let action = format!(
            "P.Fuse{{{}n, {}n, {}}}",
            from_idx,
            ben_idx,
            bend_nat(amount_model)
        );
        let mut template = AccountBlock {
            block_type: BLOCK_TYPE_USER_SEND,
            address: kp.address,
            to_address: PLASMA_CONTRACT,
            token_standard: QSR_TOKEN_STANDARD,
            amount: WireInt::from_u256(qsr_amt),
            data,
            ..AccountBlock::default()
        };
        let tx = match self
            .sup
            .generate_from_template(&mut template, Some(&*signer))
        {
            Ok(tx) => tx,
            Err(_) => {
                self.marks.push('R');
                self.actions.push(action);
                return false;
            }
        };
        let hash = tx.block.hash;
        let chain = self.z.chain();
        let insert = chain.acquire_insert("bend-plasma-fuse");
        let add_res = chain.add_account_block_transaction(&insert, tx);
        drop(insert);
        if add_res.is_err() {
            self.marks.push('R');
            self.actions.push(action);
            return false;
        }
        self.z.insert_new_momentum();
        self.z.insert_new_momentum();
        let ok = snap_contract_receive_status(&self.ledger, hash) == Some(STATUS_SUCCESS);
        if ok {
            self.fusions.push(hash);
            self.marks.push('A');
        } else {
            self.marks.push('R');
        }
        self.actions.push("P.Tick{}".to_string());
        self.actions.push(action);
        self.actions.push("P.Tick{}".to_string());
        ok
    }

    fn do_cancel_fuse(
        &mut self,
        from_idx: usize,
        fusion_id: usize,
        scenario_name: &str,
        step_idx: usize,
        expect_fused_after: Option<&[u64]>,
    ) -> bool {
        let kp = self.accounts[from_idx];
        let f_hash = if fusion_id < self.fusions.len() {
            self.fusions[fusion_id]
        } else {
            Hash::new(format!("nonexistent-fusion-{fusion_id}").as_bytes())
        };
        let data = ABI_PLASMA
            .pack_method(CANCEL_FUSE_METHOD_NAME, &[AbiValue::Hash(f_hash)])
            .expect("pack CancelFuse");
        let signer = signer_for(kp);
        let action = format!("P.CancelFuse{{{}n, {}n}}", from_idx, fusion_id);
        let mut template = AccountBlock {
            block_type: BLOCK_TYPE_USER_SEND,
            address: kp.address,
            to_address: PLASMA_CONTRACT,
            token_standard: ZNN_TOKEN_STANDARD,
            amount: WireInt::zero(),
            data,
            ..AccountBlock::default()
        };
        let tx = match self
            .sup
            .generate_from_template(&mut template, Some(&*signer))
        {
            Ok(tx) => tx,
            Err(_) => {
                self.marks.push('R');
                self.actions.push(action);
                return false;
            }
        };
        let hash = tx.block.hash;
        let chain = self.z.chain();
        let insert = chain.acquire_insert("bend-plasma-cancel");
        let add_res = chain.add_account_block_transaction(&insert, tx);
        drop(insert);
        if add_res.is_err() {
            self.marks.push('R');
            self.actions.push(action);
            return false;
        }
        self.z.insert_new_momentum();
        self.z.insert_new_momentum();
        let ok = snap_contract_receive_status(&self.ledger, hash) == Some(STATUS_SUCCESS);
        if ok {
            let unr = self
                .ledger
                .get_unreceived_blocks_by_address(kp.address, 0, 10)
                .expect("unreceived refund");
            assert_eq!(unr.list.len(), 1, "expected 1 QSR refund block on cancel");
            let b = &unr.list[0];
            let hdr = b.block.header();
            self.z
                .insert_receive_block(hdr, None, None, SKIP_VM_CHANGES);
            self.z.insert_new_momentum();
            self.marks.push('A');
            self.actions.push("P.Tick{}".to_string());
            self.actions.push(action);
            self.actions.push("P.Tick{}".to_string());
            self.actions.push("P.Tick{}".to_string());
            if let Some(want) = expect_fused_after {
                let got = self.fused_model();
                if got != want {
                    let fmt_vec = |vs: &[u64]| -> String {
                        format!(
                            "[{}]",
                            vs.iter()
                                .map(|v| v.to_string())
                                .collect::<Vec<_>>()
                                .join(" ")
                        )
                    };
                    let msg = format!(
                        "{scenario_name} step {step_idx}: beneficiary fused plasma after cancel = {}, want {}",
                        fmt_vec(&got),
                        fmt_vec(want)
                    );
                    println!("bend-check: {msg}");
                    self.checks.push(msg);
                }
            }
        } else {
            self.marks.push('R');
            self.actions.push("P.Tick{}".to_string());
            self.actions.push(action);
            self.actions.push("P.Tick{}".to_string());
        }
        ok
    }

    fn do_submit(
        &mut self,
        from_idx: usize,
        to_idx: usize,
        fused_model: u64,
        diff_model: u64,
        diff_real_override: u64,
        nonce_mode: &str,
    ) -> bool {
        let fused_real = fused_model * PLASMA_MODEL_SCALE;
        let diff_real = if diff_real_override != 0 {
            diff_real_override
        } else {
            diff_model * DIFF_MODEL_SCALE
        };
        let mut ab =
            self.build_signed_plain_send(from_idx, to_idx, fused_real, diff_real, Nonce::default());
        let digest_model = self.prepare_pow_digest(from_idx, &mut ab, diff_model, nonce_mode);
        self.actions.push(format!(
            "P.Submit{{{}n, 20n, {}, {}, {}}}",
            from_idx,
            bend_nat(fused_model),
            bend_nat(diff_model),
            bend_nat(digest_model)
        ));
        if self.ver.account_block(&ab).is_err() {
            self.marks.push('R');
            return false;
        }
        let tx = match self.sup.apply_block(&mut ab) {
            Ok(tx) => tx,
            Err(_) => {
                self.marks.push('R');
                return false;
            }
        };
        let chain = self.z.chain();
        let insert = chain.acquire_insert("bend-plasma-submit");
        let forced_tx = tx.clone();
        let mut add_res = chain.add_account_block_transaction(&insert, tx);
        if matches!(add_res, Err(ChainError::BlockPriceTooSmall)) {
            // The model's Submit means "is pending" and leaves the price to Confirm and Tick. A
            // pending block may be underpriced because the price rose after it came in, but the
            // pool takes no new one, so put it there the way a momentum does.
            let block = &forced_tx.block;
            assert_eq!(block.difficulty, 0);
            assert!(
                block.fused_plasma * MIN_RESOURCE_PRICE
                    < block.base_plasma * self.frontier_prices().0
            );
            add_res = chain.force_add_account_block_transaction(&insert, forced_tx);
        }
        drop(insert);
        if add_res.is_err() {
            self.marks.push('R');
            return false;
        }
        self.marks.push('A');
        true
    }

    fn do_confirm(
        &mut self,
        from_idx: usize,
        to_idx: usize,
        fused_model: u64,
        diff_model: u64,
        diff_real_override: u64,
        nonce_mode: &str,
    ) -> bool {
        let fused_real = fused_model * PLASMA_MODEL_SCALE;
        let diff_real = if diff_real_override != 0 {
            diff_real_override
        } else {
            diff_model * DIFF_MODEL_SCALE
        };
        let mut ab =
            self.build_signed_plain_send(from_idx, to_idx, fused_real, diff_real, Nonce::default());
        let digest_model = self.prepare_pow_digest(from_idx, &mut ab, diff_model, nonce_mode);
        self.actions.push(format!(
            "P.Confirm{{{}n, 20n, {}, {}, {}}}",
            from_idx,
            bend_nat(fused_model),
            bend_nat(diff_model),
            bend_nat(digest_model)
        ));
        let tx = match self
            .sup
            .apply_block_in_momentum(&mut ab, self.frontier_height() + 1)
        {
            Ok(tx) => tx,
            Err(_) => {
                self.marks.push('R');
                return false;
            }
        };
        if self.spork_enforced() {
            let ms = self
                .z
                .chain()
                .get_frontier_momentum_store()
                .expect("frontier store");
            let fm = ms.get_frontier_momentum().expect("fm").expect("fm some");
            let cfg = ms.get_plasma_variables().expect("plasma vars");
            let dpp = DynamicPlasma::new(&fm, cfg);
            let bp = dpp.compute_base_plasma(&tx.block);
            let hdr = tx.block.header();
            let mut cand_mom = Momentum {
                version: DYNAMIC_PLASMA_MOMENTUM_VERSION,
                chain_identifier: self.z.chain().chain_identifier(),
                height: fm.height + 1,
                previous_hash: fm.hash,
                timestamp_unix: fm.timestamp_unix + 10,
                content: MomentumContent(vec![hdr]),
                next_fusion_price: dpp.next_fusion_price(bp.fusion),
                next_work_price: dpp.next_work_price(bp.pow),
                ..Momentum::default()
            };
            cand_mom.ensure_cache();
            let detailed = DetailedMomentum {
                momentum: cand_mom,
                account_blocks: vec![tx.block],
            };
            if self.ver.momentum(&detailed).is_err() {
                self.marks.push('R');
                return false;
            }
        }
        self.marks.push('A');
        true
    }

    fn do_activate_spork(&mut self, caller_idx: usize) -> bool {
        let kp = self.accounts[caller_idx];
        let data = ABI_SPORK
            .pack_method(SPORK_ACTIVATE_METHOD_NAME, &[AbiValue::Hash(self.spork_id)])
            .expect("pack Spork.Activate");
        let action = format!("P.ActivateSpork{{{}n}}", caller_idx);
        let signer = signer_for(kp);
        let mut template = AccountBlock {
            block_type: BLOCK_TYPE_USER_SEND,
            address: kp.address,
            to_address: SPORK_CONTRACT,
            token_standard: ZNN_TOKEN_STANDARD,
            amount: WireInt::zero(),
            data,
            ..AccountBlock::default()
        };
        let tx = match self
            .sup
            .generate_from_template(&mut template, Some(&*signer))
        {
            Ok(tx) => tx,
            Err(_) => {
                self.marks.push('R');
                self.actions.push(action);
                return false;
            }
        };
        let hash = tx.block.hash;
        let chain = self.z.chain();
        let insert = chain.acquire_insert("bend-plasma-spork");
        let add_res = chain.add_account_block_transaction(&insert, tx);
        drop(insert);
        if add_res.is_err() {
            self.marks.push('R');
            self.actions.push(action);
            return false;
        }
        self.z.insert_new_momentum();
        self.z.insert_new_momentum();
        let ok = snap_contract_receive_status(&self.ledger, hash) == Some(STATUS_SUCCESS);
        if ok {
            self.marks.push('A');
        } else {
            self.marks.push('R');
        }
        self.actions.push("P.Tick{}".to_string());
        self.actions.push(action);
        self.actions.push("P.Tick{}".to_string());
        ok
    }
}

impl Drop for PlasmaHarness {
    fn drop(&mut self) {
        self.z.stop_panic();
    }
}

struct TraceScenarioResult {
    name: String,
    bend_state: String,
    bend_actions: Vec<String>,
    node_line: String,
    checks: Vec<String>,
}

fn default_plasma_params() -> PlasmaParamsSpec {
    PlasmaParamsSpec {
        max_fused_acc: MAX_FUSION_PLASMA_FOR_ACCOUNT / PLASMA_MODEL_SCALE,
        fuse_expiry: 4,
        max_base_in_mom: DEFAULT_MAX_BASE_PLASMA_IN_MOMENTUM / PLASMA_MODEL_SCALE,
        fused_target: DEFAULT_FUSED_PLASMA_TARGET / PLASMA_MODEL_SCALE,
        pow_target: DEFAULT_POW_PLASMA_TARGET / PLASMA_MODEL_SCALE,
        max_pct: u64::from(DEFAULT_MAX_PRICE_CHANGE_PERCENT),
        price_denom: u64::from(DEFAULT_MAX_PRICE_CHANGE_DENOMINATOR),
        spork_admin: 0,
        spork_delay: SPORK_MIN_HEIGHT_DELAY,
    }
}

fn setup_post_dp_plasma() -> (PlasmaHarness, String) {
    let h = PlasmaHarness::new(true);
    let (_, enf) = activate_spork_arc(
        &h.z,
        plasma_dp_spork_id(),
        "dynamic-plasma",
        "Enable Dynamic Plasma",
        None,
    );
    for ben in [g::USER6.address, g::USER7.address] {
        h.z.insert_send_block(
            AccountBlock {
                address: g::SPORK.address,
                to_address: PLASMA_CONTRACT,
                token_standard: QSR_TOKEN_STANDARD,
                amount: WireInt::from(50 * g::ZEXP),
                data: ABI_PLASMA
                    .pack_method(FUSE_METHOD_NAME, &[AbiValue::Address(ben)])
                    .expect("pack Fuse"),
                ..AccountBlock::default()
            },
            None,
            SKIP_VM_CHANGES,
        )
        .expect("fuse setup");
    }
    h.z.insert_send_block(
        AccountBlock {
            address: g::SPORK.address,
            to_address: PLASMA_CONTRACT,
            data: ABI_PLASMA
                .pack_method(
                    SET_VARIABLES_METHOD_NAME,
                    &[
                        AbiValue::Uint64(210_000),
                        AbiValue::Uint64(10_500),
                        AbiValue::Uint64(10_500),
                        AbiValue::Uint8(50),
                        AbiValue::Uint8(1),
                    ],
                )
                .expect("pack SetVariables"),
            ..AccountBlock::default()
        },
        None,
        SKIP_VM_CHANGES,
    )
    .expect("set variables");
    h.z.insert_new_momentum();
    h.z.insert_new_momentum();
    h.z.insert_new_momentum();
    h.z.insert_new_momentum();
    let (fp0, wp0) = h.frontier_prices();
    assert_eq!((fp0, wp0), (1000, 1000), "expected clean 1000/1000 prices");
    let params = PlasmaParamsSpec {
        max_fused_acc: DP_MAX_FUSION_PLASMA_FOR_ACCOUNT / PLASMA_MODEL_SCALE,
        fuse_expiry: 4,
        max_base_in_mom: 210_000 / PLASMA_MODEL_SCALE,
        fused_target: 10_500 / PLASMA_MODEL_SCALE,
        pow_target: 10_500 / PLASMA_MODEL_SCALE,
        max_pct: 50,
        price_denom: 1,
        spork_admin: 0,
        spork_delay: SPORK_MIN_HEIGHT_DELAY,
    };
    let init_state = format!(
        "P.State{{{}, {}, [0n, 0n, 0n], Nil{{}}, Nil{{}}, {}, 0n, P.Spork{{True{{}}, {}}}, P.Prices{{1000n, 1000n, 1000n}}, 0n, 0n, {}}}",
        bend_nat_list(&h.qsr_balances_model()),
        bend_nat_list(&h.fused_model()),
        bend_nat(h.frontier_height()),
        bend_nat(enf),
        params.bend()
    );
    (h, init_state)
}

fn run_plasma_zero_plasma() -> TraceScenarioResult {
    let mut h = PlasmaHarness::new(false);
    let params = default_plasma_params();
    let init_state = format!(
        "P.State{{{}, {}, [0n, 0n, 0n], Nil{{}}, Nil{{}}, {}, 0n, P.Spork{{False{{}}, 0n}}, P.Prices{{1000n, 1000n, 1000n}}, 0n, 0n, {}}}",
        bend_nat_list(&h.qsr_balances_model()),
        bend_nat_list(&h.fused_model()),
        bend_nat(h.frontier_height()),
        params.bend()
    );
    h.do_submit(1, 2, 0, 0, 0, "");
    h.do_submit(1, 2, 20, 0, 0, "");
    h.do_fuse(0, 1, 20);
    h.do_submit(1, 2, 20, 0, 0, "");
    h.do_submit(1, 2, 20, 0, 0, "");
    h.tick();
    h.do_submit(1, 2, 20, 0, 0, "");
    h.tick();
    TraceScenarioResult {
        name: "zero-plasma".to_string(),
        bend_state: init_state,
        bend_actions: h.actions.clone(),
        node_line: h.node_line(),
        checks: h.checks.clone(),
    }
}

fn run_plasma_cancel_no_amplification() -> TraceScenarioResult {
    let mut h = PlasmaHarness::new(false);
    let params = default_plasma_params();
    let init_state = format!(
        "P.State{{{}, {}, [0n, 0n, 0n], Nil{{}}, Nil{{}}, {}, 0n, P.Spork{{False{{}}, 0n}}, P.Prices{{1000n, 1000n, 1000n}}, 0n, 0n, {}}}",
        bend_nat_list(&h.qsr_balances_model()),
        bend_nat_list(&h.fused_model()),
        bend_nat(h.frontier_height()),
        params.bend()
    );
    h.do_fuse(0, 1, 18);
    h.do_fuse(0, 1, 21);
    h.do_fuse(0, 1, 100);
    h.do_cancel_fuse(0, 0, "cancel-refuse-no-amplification", 3, None);
    h.tick();
    h.do_cancel_fuse(1, 0, "cancel-refuse-no-amplification", 5, None);
    h.do_cancel_fuse(
        0,
        0,
        "cancel-refuse-no-amplification",
        6,
        Some(&[20_000, 0, 0]),
    );
    h.do_cancel_fuse(0, 0, "cancel-refuse-no-amplification", 7, None);
    h.do_submit(1, 2, 20, 0, 0, "");
    TraceScenarioResult {
        name: "cancel-refuse-no-amplification".to_string(),
        bend_state: init_state,
        bend_actions: h.actions.clone(),
        node_line: h.node_line(),
        checks: h.checks.clone(),
    }
}

fn run_plasma_post_spork_pow_cap() -> TraceScenarioResult {
    let mut h = PlasmaHarness::new(true);
    let create =
        h.z.insert_send_block(
            AccountBlock {
                address: g::SPORK.address,
                to_address: SPORK_CONTRACT,
                data: ABI_SPORK
                    .pack_method(
                        SPORK_CREATE_METHOD_NAME,
                        &[
                            AbiValue::String("dynamic-plasma".into()),
                            AbiValue::String("Enable Dynamic Plasma".into()),
                        ],
                    )
                    .expect("pack Spork.Create"),
                ..AccountBlock::default()
            },
            None,
            SKIP_VM_CHANGES,
        )
        .expect("Spork.Create");
    h.z.insert_send_block(
        AccountBlock {
            address: g::SPORK.address,
            to_address: PLASMA_CONTRACT,
            token_standard: QSR_TOKEN_STANDARD,
            amount: WireInt::from(10 * g::ZEXP),
            data: ABI_PLASMA
                .pack_method(FUSE_METHOD_NAME, &[AbiValue::Address(g::USER7.address)])
                .expect("pack Fuse"),
            ..AccountBlock::default()
        },
        None,
        SKIP_VM_CHANGES,
    )
    .expect("Fuse User7");
    h.z.insert_new_momentum();
    h.z.insert_new_momentum();
    assert_eq!(create.hash, plasma_dp_spork_id());
    h.spork_id = create.hash;

    let params = default_plasma_params();
    let init_state = format!(
        "P.State{{{}, {}, [0n, 0n, 0n], Nil{{}}, Nil{{}}, {}, 0n, P.Spork{{False{{}}, 0n}}, P.Prices{{1000n, 1000n, 1000n}}, 0n, 0n, {}}}",
        bend_nat_list(&h.qsr_balances_model()),
        bend_nat_list(&h.fused_model()),
        bend_nat(h.frontier_height()),
        params.bend()
    );

    h.do_activate_spork(1);
    h.do_submit(1, 2, 0, PLASMA_HALF_SPACE, 1u64 << 63, "valid_legacy");
    h.do_confirm(2, 1, 0, PLASMA_HALF_SPACE, 1u64 << 63, "valid_legacy");
    h.do_activate_spork(0);
    h.do_confirm(2, 1, 0, PLASMA_HALF_SPACE, 1u64 << 63, "valid_legacy");
    for _ in 0..6 {
        h.tick();
    }
    h.do_confirm(2, 1, 0, PLASMA_HALF_SPACE, 1u64 << 63, "valid_legacy");
    h.do_confirm(
        2,
        1,
        0,
        MAX_DIFFICULTY_FOR_ACCOUNT_BLOCK / DIFF_MODEL_SCALE + 1,
        MAX_DIFFICULTY_FOR_ACCOUNT_BLOCK + DIFF_MODEL_SCALE,
        "bad_nonce",
    );
    h.do_confirm(2, 1, 18, 2, 0, "bad_nonce");
    h.do_confirm(2, 1, 18, 2, 0, "valid_unsigned");
    h.do_activate_spork(0);

    TraceScenarioResult {
        name: "post-spork-pow-cap".to_string(),
        bend_state: init_state,
        bend_actions: h.actions.clone(),
        node_line: h.node_line(),
        checks: h.checks.clone(),
    }
}

fn run_plasma_dp_multiplier() -> TraceScenarioResult {
    let (mut h, init_state) = setup_post_dp_plasma();
    h.do_submit(2, 1, 20, 0, 0, "");
    h.tick();
    h.do_submit(2, 1, 40, 0, 0, "");
    h.tick();
    h.do_submit(1, 2, 20, 0, 0, "");
    h.tick();
    h.do_confirm(2, 1, 20, 0, 0, "");
    h.do_submit(2, 1, 40, 0, 0, "");
    h.tick();
    TraceScenarioResult {
        name: "dp-multiplier".to_string(),
        bend_state: init_state,
        bend_actions: h.actions.clone(),
        node_line: h.node_line(),
        checks: h.checks.clone(),
    }
}

fn run_plasma_same_account_skip() -> TraceScenarioResult {
    let (mut h, init_state) = setup_post_dp_plasma();
    h.do_submit(2, 1, 20, 0, 0, "");
    h.tick();
    h.do_submit(2, 1, 40, 0, 0, "");
    h.tick();
    h.do_submit(1, 2, 20, 0, 0, "");
    h.do_submit(1, 2, 60, 0, 0, "");
    h.do_submit(2, 1, 60, 0, 0, "");
    h.tick();
    TraceScenarioResult {
        name: "same-account-skip".to_string(),
        bend_state: init_state,
        bend_actions: h.actions.clone(),
        node_line: h.node_line(),
        checks: h.checks.clone(),
    }
}

fn run_plasma_confirm_then_tick() -> TraceScenarioResult {
    let (mut h, init_state) = setup_post_dp_plasma();
    h.do_confirm(2, 1, 20, 0, 0, "");
    h.tick();
    h.do_submit(1, 2, 20, 0, 0, "");
    h.tick();
    h.do_confirm(2, 1, 40, 0, 0, "");
    h.tick();
    TraceScenarioResult {
        name: "confirm-then-tick".to_string(),
        bend_state: init_state,
        bend_actions: h.actions.clone(),
        node_line: h.node_line(),
        checks: h.checks.clone(),
    }
}

fn run_plasma_model(tag: &str, results: &[TraceScenarioResult]) -> Vec<String> {
    let mut src = String::from(
        "import Base\nimport ./plasma/plasma.bend as P\nimport ./plasma/trace.bend as T\n\n",
    );
    for (i, r) in results.iter().enumerate() {
        src.push_str(&format!("def s{i}() -> P.State:\n  {}\n\n", r.bend_state));
        src.push_str(&format!(
            "def a{i}() -> +List<P.Action>:\n  [{}]\n\n",
            r.bend_actions.join(", ")
        ));
    }
    src.push_str("def main() -> IO(Unit):\n  do IO<Unit>:\n");
    for i in 0..results.len() {
        src.push_str(&format!("    IO.print(T.Trace.run(a{i}(), s{i}()))\n"));
    }
    run_bend(&format!("plasma-{tag}"), &src, results.len())
}

#[test]
fn plasma_model_matches_node() {
    let _fault_guard = ArmedMarkerGuard::new();
    let results = vec![
        run_plasma_zero_plasma(),
        run_plasma_cancel_no_amplification(),
        run_plasma_post_spork_pow_cap(),
        run_plasma_dp_multiplier(),
        run_plasma_same_account_skip(),
        run_plasma_confirm_then_tick(),
    ];
    let model_lines = run_plasma_model("BP-1", &results);
    let mut failures = 0usize;
    for (r, model_line) in results.iter().zip(model_lines.iter()) {
        failures += r.checks.len();
        if r.node_line != *model_line {
            failures += 1;
            println!("bend-diff: {}: the node and the model disagree", r.name);
            println!("  node:  {}", r.node_line);
            println!("  model: {model_line}");
        }
    }
    assert_eq!(
        failures, 0,
        "plasma model and node disagreed ({failures} failures)"
    );
}

// =============================================================================
// Rule 4: Epoch Rewards & Delegation Accounting (`test/bend/rewards/`)
// =============================================================================

const ZNN_MODEL_UNIT: i64 = 500 * g::ZEXP;

fn znn_big_to_model(znn: &U256) -> u64 {
    let (q, rem) = znn.div_rem(U256::from(ZNN_MODEL_UNIT as u64));
    assert!(rem.is_zero(), "ZNN balance {znn} not a multiple of 500 ZNN");
    q.to_u64().expect("ZNN model fits u64")
}

fn rewards_base_params() -> ProtocolParams {
    ProtocolParams::alphanet()
        .with_epoch_duration(Duration::from_secs(3600))
        .with_reward_time_limit(0)
        .with_update_min_num_momentums(1)
        .with_embedded_w_update(Vec::new())
}

fn rewards_terms_spork_id() -> Hash {
    static ID: OnceLock<Hash> = OnceLock::new();
    *ID.get_or_init(|| {
        let params = rewards_base_params().with_sentinel_lock_windows(40, 40);
        probe_spork_id(
            params,
            1,
            "epoch-reward-terms",
            "Schedule Pillar split changes for next epoch",
        )
    })
}

fn rewards_dp_spork_id() -> Hash {
    static ID: OnceLock<Hash> = OnceLock::new();
    *ID.get_or_init(|| {
        let mut params = rewards_base_params().with_stake_durations(3600, 3600, 36_000);
        params.max_reward_epochs_per_call = 2;
        probe_spork_id(params, 1, "dynamic-plasma", "Enable Dynamic Plasma")
    })
}

struct RewardsHarness {
    z: Arc<MockZenonImpl>,
    sup: Supervisor,
    ledger: LedgerApi,
    pillar_api: PillarApi,
    sentinel_api: SentinelApi,
    stake_api: StakeApi,
    accounts: Vec<&'static KeyPair>,
    pillar_names: Vec<&'static str>,
    payouts: Vec<u64>,
    cur_epoch: u64,
    marks: String,
    actions: Vec<String>,
    checks: Vec<String>,
}

impl RewardsHarness {
    fn new(params: ProtocolParams, accounts: Vec<&'static KeyPair>) -> Self {
        let z = new_mock_zenon_with_params(params);
        let sup = new_supervisor_with_params(Some(z.chain()), Some(z.consensus()), z.params());
        let z_dyn = as_zenon(&z);
        let ledger = LedgerApi::new(Arc::clone(&z_dyn));
        let pillar_api = PillarApi::new(&z_dyn, true);
        let sentinel_api = SentinelApi::new(&z_dyn);
        let stake_api = StakeApi::new(&z_dyn);
        let payouts = vec![0u64; accounts.len()];
        Self {
            z,
            sup,
            ledger,
            pillar_api,
            sentinel_api,
            stake_api,
            accounts,
            pillar_names: vec![g::PILLAR1_NAME, g::PILLAR2_NAME, g::PILLAR3_NAME],
            payouts,
            cur_epoch: 0,
            marks: String::new(),
            actions: Vec::new(),
            checks: Vec::new(),
        }
    }

    fn znn_model(&self) -> Vec<u64> {
        self.accounts
            .iter()
            .map(|kp| {
                let bal = self
                    .z
                    .chain()
                    .get_frontier_account_store(kp.address)
                    .get_balance(ZNN_TOKEN_STANDARD)
                    .expect("get_balance");
                znn_big_to_model(&bal)
            })
            .collect()
    }

    fn total_delegated_model(&self) -> u64 {
        let znns = self.znn_model();
        let mut total = 0u64;
        for (i, kp) in self.accounts.iter().enumerate() {
            if let Ok(Some(del)) = self.pillar_api.get_delegated_pillar(kp.address) {
                if !del.name.is_empty() {
                    total += znns[i];
                }
            }
        }
        total
    }

    fn contract_settled_epoch_count(&self, contract: Address) -> u64 {
        let (_, ctx) =
            get_frontier_context(&self.z.chain(), &self.z.params(), contract).expect("ctx");
        let le = get_last_epoch_update(&*ctx.storage()).expect("get_last_epoch_update");
        (le.last_epoch + 1) as u64
    }

    fn pillar_deps(&self) -> Vec<u64> {
        self.accounts
            .iter()
            .map(|kp| {
                self.pillar_api
                    .get_uncollected_reward(kp.address)
                    .expect("pillar uncollected")
                    .znn
                    .to_u64()
                    .expect("u64")
            })
            .collect()
    }

    fn sentinel_deps(&self) -> Vec<u64> {
        self.accounts
            .iter()
            .map(|kp| {
                self.sentinel_api
                    .get_uncollected_reward(kp.address)
                    .expect("sentinel uncollected")
                    .znn
                    .to_u64()
                    .expect("u64")
            })
            .collect()
    }

    fn stake_deps(&self) -> Vec<u64> {
        self.accounts
            .iter()
            .map(|kp| {
                self.stake_api
                    .get_uncollected_reward(kp.address)
                    .expect("stake uncollected")
                    .qsr
                    .to_u64()
                    .expect("u64")
            })
            .collect()
    }

    fn node_line(&self) -> String {
        let mut out = self.marks.clone();
        for v in self.znn_model() {
            out.push_str(&format!(" {v}"));
        }
        out.push_str(&format!(
            " del {} epochs {} {} {} {}",
            self.total_delegated_model(),
            self.cur_epoch,
            self.contract_settled_epoch_count(PILLAR_CONTRACT),
            self.contract_settled_epoch_count(SENTINEL_CONTRACT),
            self.contract_settled_epoch_count(STAKE_CONTRACT),
        ));
        out.push_str(" pdeps");
        for v in self.pillar_deps() {
            out.push_str(&format!(" {v}"));
        }
        out.push_str(" sdeps");
        for v in self.sentinel_deps() {
            out.push_str(&format!(" {v}"));
        }
        out.push_str(" stdeps");
        for v in self.stake_deps() {
            out.push_str(&format!(" {v}"));
        }
        out.push_str(" payouts");
        for &v in &self.payouts {
            out.push_str(&format!(" {v}"));
        }
        out
    }

    fn call_contract(&self, caller_idx: usize, contract: Address, data: Vec<u8>) -> bool {
        let kp = self.accounts[caller_idx];
        let signer = signer_for(kp);
        let mut template = AccountBlock {
            block_type: BLOCK_TYPE_USER_SEND,
            address: kp.address,
            to_address: contract,
            token_standard: ZNN_TOKEN_STANDARD,
            amount: WireInt::zero(),
            data,
            ..AccountBlock::default()
        };
        let tx = match self
            .sup
            .generate_from_template(&mut template, Some(&*signer))
        {
            Ok(tx) => tx,
            Err(_) => return false,
        };
        let hash = tx.block.hash;
        let chain = self.z.chain();
        let insert = chain.acquire_insert("bend-rewards");
        let res = chain.add_account_block_transaction(&insert, tx);
        drop(insert);
        if res.is_err() {
            return false;
        }
        self.z.insert_new_momentum();
        self.z.insert_new_momentum();
        snap_contract_receive_status(&self.ledger, hash) == Some(STATUS_SUCCESS)
    }

    fn do_delegate(&mut self, backer_idx: usize, pillar_id: usize) {
        let p_name = if pillar_id < self.pillar_names.len() {
            self.pillar_names[pillar_id].to_string()
        } else {
            format!("nonexistent-pillar-{pillar_id}")
        };
        let data = ABI_PILLARS
            .pack_method(DELEGATE_METHOD_NAME, &[AbiValue::String(p_name)])
            .expect("pack Delegate");
        let ok = self.call_contract(backer_idx, PILLAR_CONTRACT, data);
        self.marks.push(if ok { 'A' } else { 'R' });
        self.actions
            .push(format!("R.Delegate{{{}n, {}n}}", backer_idx, pillar_id));
    }

    fn do_undelegate(&mut self, backer_idx: usize) {
        let data = ABI_PILLARS
            .pack_method(UNDELEGATE_METHOD_NAME, &[])
            .expect("pack Undelegate");
        let ok = self.call_contract(backer_idx, PILLAR_CONTRACT, data);
        self.marks.push(if ok { 'A' } else { 'R' });
        self.actions
            .push(format!("R.Undelegate{{{}n}}", backer_idx));
    }

    fn do_update_pillar(
        &mut self,
        pillar_id: usize,
        caller_idx: usize,
        give_block: u8,
        give_del: u8,
    ) {
        let p_name = self.pillar_names[pillar_id];
        let info = self
            .pillar_api
            .get_by_name(p_name)
            .expect("get_by_name")
            .expect("pillar exists");
        let data = ABI_PILLARS
            .pack_method(
                UPDATE_PILLAR_METHOD_NAME,
                &[
                    AbiValue::String(p_name.to_string()),
                    AbiValue::Address(info.block_producing_address),
                    AbiValue::Address(info.reward_withdraw_address),
                    AbiValue::Uint8(give_block),
                    AbiValue::Uint8(give_del),
                ],
            )
            .expect("pack UpdatePillar");
        let ok = self.call_contract(caller_idx, PILLAR_CONTRACT, data);
        self.marks.push(if ok { 'A' } else { 'R' });
        self.actions.push(format!(
            "R.UpdatePillar{{{}n, {}n, {}n, {}n}}",
            pillar_id, caller_idx, give_block, give_del
        ));
    }

    fn do_revoke_sentinel(&mut self, entity_id: usize, caller_idx: usize) {
        let data = ABI_SENTINEL
            .pack_method(REVOKE_SENTINEL_METHOD_NAME, &[])
            .expect("pack RevokeSentinel");
        let ok = self.call_contract(caller_idx, SENTINEL_CONTRACT, data);
        self.marks.push(if ok { 'A' } else { 'R' });
        self.actions
            .push(format!("R.Revoke{{{}n, {}n}}", entity_id, caller_idx));
    }

    fn do_advance_epoch(&mut self) {
        self.cur_epoch += 1;
        let target_height = self.cur_epoch * 360 + 2;
        self.z.insert_momentums_to(target_height);
        self.marks.push('A');
        self.actions.push("R.AdvanceEpoch{}".to_string());
    }

    fn do_settle_pillar(&mut self, block_budget: u64, del_budget: u64) {
        let data = ABI_PILLARS
            .pack_method(UPDATE_METHOD_NAME, &[])
            .expect("pack Pillar.Update");
        let ok = self.call_contract(3, PILLAR_CONTRACT, data);
        self.marks.push(if ok { 'A' } else { 'R' });
        self.actions.push(format!(
            "R.SettlePillar{{{}, {}}}",
            bend_nat(block_budget),
            bend_nat(del_budget)
        ));
    }

    fn do_settle_sentinel(&mut self, budget: u64) {
        let data = ABI_SENTINEL
            .pack_method(UPDATE_METHOD_NAME, &[])
            .expect("pack Sentinel.Update");
        let ok = self.call_contract(3, SENTINEL_CONTRACT, data);
        self.marks.push(if ok { 'A' } else { 'R' });
        self.actions
            .push(format!("R.SettleSentinel{{{}}}", bend_nat(budget)));
    }

    fn do_settle_stake(&mut self, budget: u64) {
        let data = ABI_STAKE
            .pack_method(UPDATE_METHOD_NAME, &[])
            .expect("pack Stake.Update");
        let ok = self.call_contract(3, STAKE_CONTRACT, data);
        self.marks.push(if ok { 'A' } else { 'R' });
        self.actions
            .push(format!("R.SettleStake{{{}}}", bend_nat(budget)));
    }

    fn do_collect(&mut self, role: &str, acc_idx: usize) {
        let (contract, before) = match role {
            "Pillar" => (PILLAR_CONTRACT, self.pillar_deps()[acc_idx]),
            "Sentinel" => (SENTINEL_CONTRACT, self.sentinel_deps()[acc_idx]),
            "Stake" => (STAKE_CONTRACT, self.stake_deps()[acc_idx]),
            _ => panic!("unknown role {role}"),
        };
        let data = ABI_COMMON
            .pack_method(COLLECT_REWARD_METHOD_NAME, &[])
            .expect("pack CollectReward");
        let ok = self.call_contract(acc_idx, contract, data);
        if ok {
            self.z.insert_new_momentum();
            self.z.insert_new_momentum();
            self.payouts[acc_idx] += before;
            self.marks.push('A');
        } else {
            self.marks.push('R');
        }
        self.actions
            .push(format!("R.Collect{{R.{role}{{}}, {}n}}", acc_idx));
    }
}

impl Drop for RewardsHarness {
    fn drop(&mut self) {
        self.z.stop_panic();
    }
}

fn default_mock_dels_bend() -> &'static str {
    "[R.Delegation{0n, 0n}, R.Delegation{1n, 1n}, R.Delegation{2n, 2n}, R.Delegation{3n, 0n}, R.Delegation{4n, 0n}, R.Delegation{5n, 1n}, R.Delegation{6n, 2n}, R.Delegation{7n, 2n}]"
}

fn mock_pillar_entities_bend(p0_prod: u64, p0_exp: u64) -> String {
    format!(
        "R.Entity{{0n, R.Pillar{{}}, 0n, True{{}}, None{{}}, True{{}}, {}n, {}n, 0n, 0n, 0n, 100n}}, R.Entity{{1n, R.Pillar{{}}, 1n, True{{}}, None{{}}, True{{}}, 120n, 120n, 0n, 0n, 0n, 100n}}, R.Entity{{2n, R.Pillar{{}}, 2n, True{{}}, None{{}}, True{{}}, 120n, 120n, 0n, 0n, 0n, 100n}}",
        p0_prod, p0_exp
    )
}

fn pillar_budgets_for_total_blocks(total_produced: u64, total_expected: u64) -> (u64, u64) {
    let (del_per_mom, prod_per_mom) = pillar_reward_per_momentum(0);
    (
        prod_per_mom.to_u64().expect("u64") * total_produced,
        del_per_mom.to_u64().expect("u64") * total_expected,
    )
}

fn run_rewards_delegation_conservation() -> TraceScenarioResult {
    let accounts = vec![
        &*g::PILLAR1,
        &*g::PILLAR2,
        &*g::PILLAR3,
        &*g::USER1,
        &*g::USER2,
        &*g::USER3,
        &*g::USER4,
        &*g::USER5,
    ];
    let mut r = RewardsHarness::new(rewards_base_params(), accounts);
    let (bb0, db0) = pillar_budgets_for_total_blocks(359, 360);
    let init_state = format!(
        "R.State{{{}, {}, Nil{{}}, [{}], Nil{{}}, 0n, 0n, 0n, 0n, R.Deposits{{Nil{{}}, Nil{{}}, Nil{{}}}}, Nil{{}}, 0n, False{{}}, False{{}}, 50n}}",
        bend_nat_list(&r.znn_model()),
        default_mock_dels_bend(),
        mock_pillar_entities_bend(119, 120)
    );
    r.do_advance_epoch();
    r.do_undelegate(3);
    r.do_undelegate(3);
    r.do_settle_pillar(bb0, db0);
    r.do_delegate(3, 1);
    r.do_delegate(3, 99);
    TraceScenarioResult {
        name: "delegation-conservation".to_string(),
        bend_state: init_state,
        bend_actions: r.actions.clone(),
        node_line: r.node_line(),
        checks: r.checks.clone(),
    }
}

fn run_rewards_double_claim() -> TraceScenarioResult {
    let params = rewards_base_params().with_stake_durations(600, 600, 7200);
    let accounts = vec![
        &*g::PILLAR1,
        &*g::PILLAR2,
        &*g::PILLAR3,
        &*g::USER1,
        &*g::USER2,
        &*g::USER3,
        &*g::USER4,
        &*g::USER5,
        &*g::PILLAR4,
    ];
    let mut r = RewardsHarness::new(params, accounts);
    let stake_send =
        r.z.insert_send_block(
            AccountBlock {
                address: g::USER1.address,
                to_address: STAKE_CONTRACT,
                token_standard: ZNN_TOKEN_STANDARD,
                amount: WireInt::from(ZNN_MODEL_UNIT),
                data: ABI_STAKE
                    .pack_method(STAKE_METHOD_NAME, &[AbiValue::Int64(7200)])
                    .expect("pack Stake"),
                ..AccountBlock::default()
            },
            None,
            SKIP_VM_CHANGES,
        )
        .expect("stake setup");
    r.z.insert_new_momentum();
    r.z.insert_new_momentum();
    assert_eq!(
        snap_contract_receive_status(&r.ledger, stake_send.hash),
        Some(STATUS_SUCCESS)
    );
    r.z.insert_momentums_to(362);
    r.call_contract(
        3,
        PILLAR_CONTRACT,
        ABI_PILLARS
            .pack_method(UPDATE_METHOD_NAME, &[])
            .expect("pack"),
    );
    r.call_contract(
        3,
        SENTINEL_CONTRACT,
        ABI_SENTINEL
            .pack_method(UPDATE_METHOD_NAME, &[])
            .expect("pack"),
    );
    r.call_contract(
        3,
        STAKE_CONTRACT,
        ABI_STAKE
            .pack_method(UPDATE_METHOD_NAME, &[])
            .expect("pack"),
    );
    r.cur_epoch = 1;

    let (bb, db) = pillar_budgets_for_total_blocks(360, 360);
    let stake_budget = stake_qsr_reward_per_epoch(1).to_u64().expect("u64");
    let entities = format!(
        "[{}, R.Entity{{3n, R.Stake{{}}, 3n, True{{}}, None{{}}, True{{}}, 1n, 0n, 0n, 0n, 0n, 0n}}]",
        mock_pillar_entities_bend(120, 120)
    );
    let init_state = format!(
        "R.State{{{}, {}, Nil{{}}, {}, Nil{{}}, 1n, 1n, 1n, 1n, R.Deposits{{{}, Nil{{}}, {}}}, Nil{{}}, 0n, False{{}}, False{{}}, 50n}}",
        bend_nat_list(&r.znn_model()),
        default_mock_dels_bend(),
        entities,
        bend_nat_list(&r.pillar_deps()),
        bend_nat_list(&r.stake_deps())
    );

    r.do_collect("Pillar", 8);
    r.do_advance_epoch();
    r.do_settle_pillar(bb, db);
    r.do_settle_stake(stake_budget);
    r.do_collect("Pillar", 3);
    r.do_collect("Pillar", 3);
    r.do_collect("Stake", 3);
    r.do_collect("Stake", 3);

    TraceScenarioResult {
        name: "double-claim".to_string(),
        bend_state: init_state,
        bend_actions: r.actions.clone(),
        node_line: r.node_line(),
        checks: r.checks.clone(),
    }
}

fn run_rewards_revoked_gets_zero() -> TraceScenarioResult {
    let spork_id = rewards_terms_spork_id();
    let params = rewards_base_params()
        .with_sentinel_lock_windows(40, 40)
        .with_spork_override(SporkKind::EpochRewardTerms, spork_id);
    let accounts = vec![
        &*g::PILLAR1,
        &*g::PILLAR2,
        &*g::PILLAR3,
        &*g::USER1,
        &*g::USER2,
        &*g::USER3,
        &*g::USER4,
        &*g::USER5,
        &*g::PILLAR4,
        &*g::PILLAR5,
    ];
    let mut r = RewardsHarness::new(params, accounts);
    activate_spork_arc(
        &r.z,
        spork_id,
        "epoch-reward-terms",
        "Schedule Pillar split changes for next epoch",
        None,
    );
    for kp in [&*g::PILLAR4, &*g::PILLAR5] {
        r.z.insert_send_block(
            AccountBlock {
                address: kp.address,
                to_address: SENTINEL_CONTRACT,
                token_standard: QSR_TOKEN_STANDARD,
                amount: WireInt::from_u256(SENTINEL_QSR_DEPOSIT_AMOUNT),
                data: ABI_SENTINEL
                    .pack_method(DEPOSIT_QSR_METHOD_NAME, &[])
                    .expect("pack DepositQsr"),
                ..AccountBlock::default()
            },
            None,
            SKIP_VM_CHANGES,
        )
        .expect("deposit qsr");
    }
    r.z.insert_new_momentum();
    r.z.insert_new_momentum();
    r.z.insert_momentums_to(362);
    r.call_contract(
        3,
        PILLAR_CONTRACT,
        ABI_PILLARS
            .pack_method(UPDATE_METHOD_NAME, &[])
            .expect("pack"),
    );
    r.call_contract(
        3,
        SENTINEL_CONTRACT,
        ABI_SENTINEL
            .pack_method(UPDATE_METHOD_NAME, &[])
            .expect("pack"),
    );
    r.call_contract(
        3,
        STAKE_CONTRACT,
        ABI_STAKE
            .pack_method(UPDATE_METHOD_NAME, &[])
            .expect("pack"),
    );
    r.cur_epoch = 1;

    let reg4 =
        r.z.insert_send_block(
            AccountBlock {
                address: g::PILLAR4.address,
                to_address: SENTINEL_CONTRACT,
                token_standard: ZNN_TOKEN_STANDARD,
                amount: WireInt::from_u256(SENTINEL_ZNN_REGISTER_AMOUNT),
                data: ABI_SENTINEL
                    .pack_method(REGISTER_SENTINEL_METHOD_NAME, &[])
                    .expect("pack RegisterSentinel"),
                ..AccountBlock::default()
            },
            None,
            SKIP_VM_CHANGES,
        )
        .expect("reg4");
    r.z.insert_new_momentum();
    r.z.insert_new_momentum();
    assert_eq!(
        snap_contract_receive_status(&r.ledger, reg4.hash),
        Some(STATUS_SUCCESS)
    );

    r.z.insert_momentums_to(396);
    let reg5 =
        r.z.insert_send_block(
            AccountBlock {
                address: g::PILLAR5.address,
                to_address: SENTINEL_CONTRACT,
                token_standard: ZNN_TOKEN_STANDARD,
                amount: WireInt::from_u256(SENTINEL_ZNN_REGISTER_AMOUNT),
                data: ABI_SENTINEL
                    .pack_method(REGISTER_SENTINEL_METHOD_NAME, &[])
                    .expect("pack RegisterSentinel"),
                ..AccountBlock::default()
            },
            None,
            SKIP_VM_CHANGES,
        )
        .expect("reg5");
    r.z.insert_new_momentum();
    r.z.insert_new_momentum();
    assert_eq!(
        snap_contract_receive_status(&r.ledger, reg5.hash),
        Some(STATUS_SUCCESS)
    );
    let s5 = r
        .sentinel_api
        .get_by_owner(g::PILLAR5.address)
        .expect("s5")
        .expect("s5 some");
    assert_eq!(s5.registration_timestamp, 1_000_003_960);
    let s4 = r
        .sentinel_api
        .get_by_owner(g::PILLAR4.address)
        .expect("s4")
        .expect("s4 some");

    let rev4_delta: i64 = 3480;
    let rev4_ts = s4.registration_timestamp + rev4_delta;
    let rev4_recv_height = ((rev4_ts - g::GENESIS_TIMESTAMP) / 10) as u64 + 1;
    r.z.insert_momentums_to(rev4_recv_height - 1);

    let (bb, db) = pillar_budgets_for_total_blocks(360, 360);
    let (sent_znn, _) = sentinel_reward_for_epoch(1);
    let sent_budget = sent_znn.to_u64().expect("u64");

    let entities = format!(
        "[{}, R.Entity{{3n, R.Sentinel{{}}, 8n, True{{}}, None{{}}, True{{}}, 1n, 0n, {}n, 3600n, 0n, 0n}}, R.Entity{{4n, R.Sentinel{{}}, 9n, True{{}}, None{{}}, True{{}}, 1n, 0n, 3240n, 3600n, 0n, 0n}}]",
        mock_pillar_entities_bend(120, 120),
        rev4_delta
    );
    let init_state = format!(
        "R.State{{{}, {}, Nil{{}}, {}, Nil{{}}, 1n, 1n, 1n, 1n, R.Deposits{{{}, Nil{{}}, Nil{{}}}}, Nil{{}}, 0n, False{{}}, True{{}}, 50n}}",
        bend_nat_list(&r.znn_model()),
        default_mock_dels_bend(),
        entities,
        bend_nat_list(&r.pillar_deps())
    );

    r.do_revoke_sentinel(3, 3);
    r.do_revoke_sentinel(3, 8);
    r.do_revoke_sentinel(3, 8);
    r.do_advance_epoch();
    r.do_revoke_sentinel(4, 9);
    r.do_update_pillar(0, 3, 0, 0);
    r.do_update_pillar(0, 0, 101, 0);
    r.do_update_pillar(0, 0, 0, 0);
    r.do_settle_pillar(bb, db);
    r.do_settle_sentinel(sent_budget);
    r.do_advance_epoch();
    r.do_advance_epoch();
    r.do_settle_pillar(bb, db);
    r.do_settle_sentinel(sent_budget);

    TraceScenarioResult {
        name: "revoked-gets-zero".to_string(),
        bend_state: init_state,
        bend_actions: r.actions.clone(),
        node_line: r.node_line(),
        checks: r.checks.clone(),
    }
}

fn run_rewards_epoch_ratchet() -> TraceScenarioResult {
    let spork_id = rewards_dp_spork_id();
    let mut params = rewards_base_params()
        .with_stake_durations(3600, 3600, 36_000)
        .with_spork_override(SporkKind::DynamicPlasma, spork_id);
    params.max_reward_epochs_per_call = 2;
    let accounts = vec![
        &*g::PILLAR1,
        &*g::PILLAR2,
        &*g::PILLAR3,
        &*g::USER1,
        &*g::USER2,
        &*g::USER3,
        &*g::USER4,
        &*g::USER5,
    ];
    let mut r = RewardsHarness::new(params, accounts);
    activate_spork_arc(
        &r.z,
        spork_id,
        "dynamic-plasma",
        "Enable Dynamic Plasma",
        None,
    );
    let stake_send =
        r.z.insert_send_block(
            AccountBlock {
                address: g::USER1.address,
                to_address: STAKE_CONTRACT,
                token_standard: ZNN_TOKEN_STANDARD,
                amount: WireInt::from(ZNN_MODEL_UNIT),
                data: ABI_STAKE
                    .pack_method(STAKE_METHOD_NAME, &[AbiValue::Int64(36_000)])
                    .expect("pack Stake"),
                ..AccountBlock::default()
            },
            None,
            SKIP_VM_CHANGES,
        )
        .expect("stake setup");
    r.z.insert_new_momentum();
    r.z.insert_new_momentum();
    assert_eq!(
        snap_contract_receive_status(&r.ledger, stake_send.hash),
        Some(STATUS_SUCCESS)
    );

    let stake_budget = stake_qsr_reward_per_epoch(0).to_u64().expect("u64");
    let entities = format!(
        "[{}, R.Entity{{3n, R.Stake{{}}, 3n, True{{}}, None{{}}, True{{}}, 1n, 0n, 0n, 0n, 0n, 0n}}]",
        mock_pillar_entities_bend(119, 120)
    );
    let init_state = format!(
        "R.State{{{}, {}, Nil{{}}, {}, Nil{{}}, 0n, 0n, 0n, 0n, R.Deposits{{Nil{{}}, Nil{{}}, Nil{{}}}}, Nil{{}}, 0n, True{{}}, False{{}}, 2n}}",
        bend_nat_list(&r.znn_model()),
        default_mock_dels_bend(),
        entities
    );

    r.do_settle_stake(stake_budget);
    r.do_advance_epoch();
    r.do_advance_epoch();
    r.do_advance_epoch();
    r.do_settle_stake(stake_budget);
    r.do_settle_stake(stake_budget);
    r.do_settle_stake(stake_budget);

    TraceScenarioResult {
        name: "epoch-ratchet".to_string(),
        bend_state: init_state,
        bend_actions: r.actions.clone(),
        node_line: r.node_line(),
        checks: r.checks.clone(),
    }
}

fn run_rewards_model(tag: &str, results: &[TraceScenarioResult]) -> Vec<String> {
    let mut src = String::from(
        "import Base\nimport ./rewards/rewards.bend as R\nimport ./rewards/trace.bend as T\n\n",
    );
    for (i, r) in results.iter().enumerate() {
        src.push_str(&format!("def s{i}() -> R.State:\n  {}\n\n", r.bend_state));
        src.push_str(&format!(
            "def a{i}() -> +List<R.Action>:\n  [{}]\n\n",
            r.bend_actions.join(", ")
        ));
    }
    src.push_str("def main() -> IO(Unit):\n  do IO<Unit>:\n");
    for i in 0..results.len() {
        src.push_str(&format!("    IO.print(T.Trace.run(a{i}(), s{i}()))\n"));
    }
    run_bend(&format!("rewards-{tag}"), &src, results.len())
}

#[test]
fn rewards_model_matches_node() {
    let _fault_guard = ArmedMarkerGuard::new();
    let results = vec![
        run_rewards_delegation_conservation(),
        run_rewards_double_claim(),
        run_rewards_revoked_gets_zero(),
        run_rewards_epoch_ratchet(),
    ];
    let model_lines = run_rewards_model("BR-1", &results);
    let mut failures = 0usize;
    for (r, model_line) in results.iter().zip(model_lines.iter()) {
        failures += r.checks.len();
        if r.node_line != *model_line {
            failures += 1;
            println!("bend-diff: {}: the node and the model disagree", r.name);
            println!("  node:  {}", r.node_line);
            println!("  model: {model_line}");
        }
    }
    assert_eq!(
        failures, 0,
        "rewards model and node disagreed ({failures} failures)"
    );
}

// =============================================================================
// Step 6: Exhaustive Bounded Sequences (all 8 tests in `EXHAUSTIVE_TESTS`)
// =============================================================================

fn run_exhaustive_ledger(test_name: &str, before_send: bool, tag: &str) {
    let Some(d) = depth_or_none(0) else {
        return;
    };
    let make_step = |idx: usize| -> LedgerStep {
        match idx {
            0 => l_send(0, 1, |_| 7),
            1 => l_send(0, 1, |b| b),
            2 => l_send(0, 1, |b| b + 1),
            3 => l_send(1, 0, |b| b),
            4 => l_recv(1, 0),
            5 => l_recv(1, 1),
            6 => l_recv(0, 0),
            7 => l_recv(0, 1),
            8 => l_recv(2, 0),
            9 => l_tick(),
            10 => Box::new(|n, dirty| {
                let mut op = l_send(0, 1, |_| 7)(n, dirty);
                if let LedgerOp::Send { height, .. } = &mut op {
                    if !dirty.contains(&0) && *height > 1 {
                        *height -= 1;
                    } else {
                        *height += 1;
                    }
                }
                op
            }),
            _ => unreachable!(),
        }
    };
    let alphabet_len = 11usize;
    let seqs = sequences(alphabet_len, d);
    let mut different = 0usize;
    let mut compared = Vec::with_capacity(seqs.len());
    for chunk in seqs.chunks(CHUNK) {
        let mut results = Vec::with_capacity(chunk.len());
        for seq in chunk {
            let mut steps = Vec::new();
            if before_send {
                steps.push(l_send(0, 1, |_| 7));
                steps.push(l_tick());
            }
            for &idx in seq {
                steps.push(make_step(idx));
            }
            results.push(run_ledger_scenario(&seq_name(tag, seq), &steps));
        }
        let lines = run_ledger_model(&results);
        for (r, model_line) in results.iter().zip(lines.iter()) {
            compared.push(r.name.clone());
            if r.node_line != *model_line || !r.unexpected.is_empty() {
                different += 1;
                println!("bend-diff: {}: the node and the model disagree", r.name);
                println!("  node:  {}", r.node_line);
                println!("  model: {model_line}");
            }
        }
    }
    report_exhaustive(test_name, d, alphabet_len, &compared, different);
    assert_eq!(different, 0, "{test_name}: {different} sequences disagreed");
}

#[test]
fn exhaustive_ledger() {
    let _fault_guard = ArmedMarkerGuard::new();
    run_exhaustive_ledger("exhaustive_ledger", false, "x");
}

#[test]
fn exhaustive_ledger_after_send() {
    let _fault_guard = ArmedMarkerGuard::new();
    run_exhaustive_ledger("exhaustive_ledger_after_send", true, "y");
}

fn run_exhaustive_escrow(test_name: &str, ptlc: bool, id: &str) {
    let Some(d) = depth_or_none(0) else {
        return;
    };
    let make_step = |idx: usize| -> EscrowStep {
        match idx {
            0 => e_create(0, 1, |_| 500, 100),
            1 => e_create(0, 1, |_| 500, 30),
            2 => e_unlock(1, 0, true),
            3 => e_unlock(2, 0, false),
            4 => e_unlock(1, 1, true),
            5 => e_reclaim(0, 0),
            6 => e_reclaim(2, 0),
            7 => e_wait(),
            8 => e_refused(0),
            _ => unreachable!(),
        }
    };
    let alphabet_len = 9usize;
    let seqs = sequences(alphabet_len, d);
    let mut different = 0usize;
    let mut compared = Vec::with_capacity(seqs.len());
    for chunk in seqs.chunks(CHUNK) {
        let mut results = Vec::with_capacity(chunk.len());
        for seq in chunk {
            let steps: Vec<EscrowStep> = seq.iter().map(|&idx| make_step(idx)).collect();
            results.push(run_escrow(ptlc, &seq_name("x", seq), &steps));
        }
        let lines = run_escrow_model(id, &results);
        for (r, model_line) in results.iter().zip(lines.iter()) {
            compared.push(r.name.clone());
            if r.node_line != *model_line || !r.checks.is_empty() {
                different += 1;
                println!("bend-diff: {}: the node and the model disagree", r.name);
                println!("  node:  {}", r.node_line);
                println!("  model: {model_line}");
            }
        }
    }
    report_exhaustive(test_name, d, alphabet_len, &compared, different);
    assert_eq!(different, 0, "{test_name}: {different} sequences disagreed");
}

#[test]
fn exhaustive_htlc() {
    let _fault_guard = ArmedMarkerGuard::new();
    run_exhaustive_escrow("exhaustive_htlc", false, "BX-2");
}

#[test]
fn exhaustive_ptlc() {
    let _fault_guard = ArmedMarkerGuard::new();
    run_exhaustive_escrow("exhaustive_ptlc", true, "BX-3");
}

fn run_exhaustive_lock(test_name: &str, stake: bool, id: &str) {
    let Some(d) = depth_or_none(1) else {
        return;
    };
    let make_step = |idx: usize| -> LockStep {
        match idx {
            0 => k_lock(0, |_| 50, 1),
            1 => k_lock(1, |_| 50, 3),
            2 => k_cancel(0, 0),
            3 => k_cancel(1, 0),
            4 => k_cancel(1, 1),
            5 => k_pause(),
            _ => unreachable!(),
        }
    };
    let alphabet_len = 6usize;
    let seqs = sequences(alphabet_len, d);
    let mut different = 0usize;
    let mut compared = Vec::with_capacity(seqs.len());
    for chunk in seqs.chunks(CHUNK) {
        let mut results = Vec::with_capacity(chunk.len());
        for seq in chunk {
            let steps: Vec<LockStep> = seq.iter().map(|&idx| make_step(idx)).collect();
            results.push(run_lock(stake, false, &seq_name("x", seq), &steps));
        }
        let lines = run_escrow_model(id, &results);
        for (r, model_line) in results.iter().zip(lines.iter()) {
            compared.push(r.name.clone());
            if r.node_line != *model_line || !r.checks.is_empty() {
                different += 1;
                println!("bend-diff: {}: the node and the model disagree", r.name);
                println!("  node:  {}", r.node_line);
                println!("  model: {model_line}");
            }
        }
    }
    report_exhaustive(test_name, d, alphabet_len, &compared, different);
    assert_eq!(different, 0, "{test_name}: {different} sequences disagreed");
}

#[test]
fn exhaustive_stake() {
    let _fault_guard = ArmedMarkerGuard::new();
    run_exhaustive_lock("exhaustive_stake", true, "BX-4");
}

#[test]
fn exhaustive_fusion() {
    let _fault_guard = ArmedMarkerGuard::new();
    run_exhaustive_lock("exhaustive_fusion", false, "BX-5");
}

#[test]
fn exhaustive_plasma() {
    let _fault_guard = ArmedMarkerGuard::new();
    let Some(d) = depth_or_none(0) else {
        return;
    };
    let alphabet_len = 8usize;
    let seqs = sequences(alphabet_len, d);
    let mut different = 0usize;
    let mut compared = Vec::with_capacity(seqs.len());
    for chunk in seqs.chunks(CHUNK) {
        let mut results = Vec::with_capacity(chunk.len());
        for seq in chunk {
            let (mut h, init_state) = setup_post_dp_plasma();
            for &op in seq {
                match op {
                    0 => {
                        h.do_submit(1, 2, 0, 0, 0, "");
                    }
                    1 => {
                        h.do_submit(1, 2, 20, 0, 0, "");
                    }
                    2 => {
                        h.do_submit(1, 2, 40, 0, 0, "");
                    }
                    3 => {
                        h.do_submit(1, 2, 0, 20, 0, "bad_nonce");
                    }
                    4 => {
                        h.do_submit(1, 2, 120, 0, 0, "");
                    }
                    5 => {
                        h.do_confirm(2, 1, 20, 0, 0, "");
                    }
                    6 => {
                        h.do_confirm(2, 1, 40, 0, 0, "");
                    }
                    7 => {
                        h.tick();
                    }
                    _ => unreachable!(),
                }
            }
            results.push(TraceScenarioResult {
                name: seq_name("x", seq),
                bend_state: init_state,
                bend_actions: h.actions.clone(),
                node_line: h.node_line(),
                checks: h.checks.clone(),
            });
        }
        let lines = run_plasma_model("BX-7", &results);
        for (r, model_line) in results.iter().zip(lines.iter()) {
            compared.push(r.name.clone());
            if r.node_line != *model_line || !r.checks.is_empty() {
                different += 1;
                println!("bend-diff: {}: the node and the model disagree", r.name);
                println!("  node:  {}", r.node_line);
                println!("  model: {model_line}");
            }
        }
    }
    report_exhaustive("exhaustive_plasma", d, alphabet_len, &compared, different);
    assert_eq!(
        different, 0,
        "exhaustive_plasma: {different} sequences disagreed"
    );
}

#[test]
fn exhaustive_rewards() {
    let _fault_guard = ArmedMarkerGuard::new();
    let Some(d) = depth_or_none(0) else {
        return;
    };
    let alphabet_len = 8usize;
    let seqs = sequences(alphabet_len, d);
    let (bb, db) = pillar_budgets_for_total_blocks(360, 360);
    let mut different = 0usize;
    let mut compared = Vec::with_capacity(seqs.len());
    for chunk in seqs.chunks(CHUNK) {
        let mut results = Vec::with_capacity(chunk.len());
        for seq in chunk {
            let accounts = vec![
                &*g::PILLAR1,
                &*g::PILLAR2,
                &*g::PILLAR3,
                &*g::USER1,
                &*g::USER2,
                &*g::USER3,
                &*g::USER4,
                &*g::USER5,
                &*g::PILLAR4,
            ];
            let mut r = RewardsHarness::new(rewards_base_params(), accounts);
            // Advance cleanly past epoch 0 and settle epoch 0 so every subsequent epoch >= 1
            // has exact 120/120 produced/expected across all 3 genesis pillars.
            r.z.insert_momentums_to(362);
            r.call_contract(
                3,
                PILLAR_CONTRACT,
                ABI_PILLARS
                    .pack_method(UPDATE_METHOD_NAME, &[])
                    .expect("pack"),
            );
            r.cur_epoch = 1;
            let init_state = format!(
                "R.State{{{}, {}, Nil{{}}, [{}], Nil{{}}, 1n, 1n, 0n, 0n, R.Deposits{{{}, Nil{{}}, Nil{{}}}}, Nil{{}}, 0n, False{{}}, False{{}}, 50n}}",
                bend_nat_list(&r.znn_model()),
                default_mock_dels_bend(),
                mock_pillar_entities_bend(120, 120),
                bend_nat_list(&r.pillar_deps())
            );
            for &op in seq {
                match op {
                    0 => r.do_delegate(3, 1),
                    1 => r.do_delegate(3, 0),
                    2 => r.do_delegate(3, 99),
                    3 => r.do_undelegate(3),
                    4 => r.do_advance_epoch(),
                    5 => r.do_settle_pillar(bb, db),
                    6 => r.do_collect("Pillar", 3),
                    7 => r.do_collect("Pillar", 8),
                    _ => unreachable!(),
                }
            }
            results.push(TraceScenarioResult {
                name: seq_name("x", seq),
                bend_state: init_state,
                bend_actions: r.actions.clone(),
                node_line: r.node_line(),
                checks: r.checks.clone(),
            });
        }
        let lines = run_rewards_model("BX-8", &results);
        for (r, model_line) in results.iter().zip(lines.iter()) {
            compared.push(r.name.clone());
            if r.node_line != *model_line || !r.checks.is_empty() {
                different += 1;
                println!("bend-diff: {}: the node and the model disagree", r.name);
                println!("  node:  {}", r.node_line);
                println!("  model: {model_line}");
            }
        }
    }
    report_exhaustive("exhaustive_rewards", d, alphabet_len, &compared, different);
    assert_eq!(
        different, 0,
        "exhaustive_rewards: {different} sequences disagreed"
    );
}
