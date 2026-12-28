//! Live differential parity between the formal Bend 2.0.40 `selector_rpc` model
//! (`test/bend/selector_rpc/{selector_rpc,trace}.bend`, Suite #11) and the real momentum content
//! selector of this crate:
//!
//! - `QContent`: [`MomentumContentSelector`] through all three production entry points
//!   (`content`, `content_owned`, `content_arcs`, which must agree block for block) against the
//!   model's `Sel.content` = `filterBlocksToCommit(sortBlocksByPriority(blocks))`.
//! - `QSort`: the selector's ordering alone, on inputs every budget admits whole (asserted), so
//!   the selection is exactly the priority order.
//! - `QFilter`: the budget cut alone, on inputs already in priority order (the model's `QSort` of
//!   the same input must print it unchanged, and the selector re-sorts it to itself).
//! - `QCmp`: the selector's cross-address priority (read off the emitted order of two single-block
//!   groups in both input orders: `gt`, `eq` (first-seen wins) or `lt`) against
//!   `compareBlockPriority`, and the `AccountPool` same-height replacement rule
//!   (`zenon_chain::account_pool::higher_priced_block`, the comparator `AccountPool` applies
//!   whenever Dynamic Plasma is active) against `Pool.replaces`: the selector breaks an exact
//!   price tie by the LARGER hash, the pool by the strictly SMALLER hash.
//!
//! The five consensus budgets are the real ones: RLP wire bytes against
//! `zenon_protocol::MAX_DETAILED_MOMENTUM_WIRE_SIZE` starting from
//! `worst_case_momentum_header_size() + LIST_PREFIX_ALLOWANCE`, protobuf content bytes against
//! `zenon_vm::verifier::MAX_MOMENTUM_CONTENT_BYTES`, `MaxBasePlasmaInMomentum`,
//! `MaxContractBlocksInMomentum` and `DynamicPlasma::valid_price`. Every size the model consumes
//! is measured from the real block (`account_block_rlp_length`, `AccountHeader::rlp_encoded_len`,
//! `AccountBlock::proto_encoded_len`, the raw-field lower bound), so each budget decision is the
//! model's own. User blocks always carry non-zero base plasma so the model's linear head scan
//! pops exactly what `container/heap` pops (`trace.bend`).
//!
//! Bend runs natively or in the pinned Docker image (`BEND_MODE=auto|native|docker`); a missing
//! Bend makes the tests fail, never skip.

#![forbid(unsafe_code)]

use std::collections::HashSet;
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use zenon_abi::definition::PlasmaVariables;
use zenon_chain::account_pool::higher_priced_block;
use zenon_common::math::WireInt;
use zenon_common::rand::WyRand;
use zenon_common::types::{
    is_embedded_address, Address, Hash, HashHeight, ACCELERATOR_CONTRACT, HTLC_CONTRACT,
    PILLAR_CONTRACT, PLASMA_CONTRACT, SENTINEL_CONTRACT, TOKEN_CONTRACT, ZNN_TOKEN_STANDARD,
};
use zenon_nom::{
    account_block_rlp_length, AccountBlock, DescendantBlocks, Nonce, BLOCK_TYPE_CONTRACT_RECEIVE,
    BLOCK_TYPE_CONTRACT_SEND, BLOCK_TYPE_USER_SEND,
};
use zenon_pillar::content_selector::{worst_case_momentum_header_size, LIST_PREFIX_ALLOWANCE};
use zenon_pillar::{new_momentum_content_selector, ContentSelector};
use zenon_pow::dp::difficulty_to_plasma;
use zenon_pow::DynamicPlasma;
use zenon_protocol::MAX_DETAILED_MOMENTUM_WIRE_SIZE;
use zenon_vm::verifier::MAX_MOMENTUM_CONTENT_BYTES;

const SELECTOR_RPC_BEND_HEADER: &str = "\
import Base
import ./selector_rpc/selector_rpc.bend as M
import ./selector_rpc/trace.bend as T

def main() -> IO(Unit):
  do IO<Unit>:
";

/// Queries per generated Bend program (keeps each program small enough to compile quickly).
const QUERIES_PER_PROGRAM: usize = 24;

/// `EMBEDDED_SIMPLE_PLASMA` (`MaxContractBlocksInMomentum = MaxBasePlasmaInMomentum / 52_500`).
const EMBEDDED_SIMPLE_PLASMA: u64 = 52_500;

/// A permissive base-plasma cap: no plasma or contract-count cut in sort/compare queries.
const PERMISSIVE_MAX_BASE: u64 = 52_500 * 1_000_000;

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

/// A per-run Bend directory under `BEND_SCRATCH` (default: the gitignored `test/bend/.scratch`,
/// like `crates/zenon-node/tests/bend_laws.rs`), so a Docker daemon that only shares the
/// workspace (e.g. Colima on macOS) can mount it in `BEND_MODE=docker`; removed on drop.
struct BendScratch(PathBuf);

impl BendScratch {
    fn new(name: &str) -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let base = env::var("BEND_SCRATCH")
            .ok()
            .filter(|s| !s.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| bend_dir().join(".scratch"));
        fs::create_dir_all(&base).expect("create BEND_SCRATCH");
        let dir = base.join(format!(
            "{name}-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        if dir.exists() {
            fs::remove_dir_all(&dir).expect("clear stale bend scratch dir");
        }
        fs::create_dir_all(&dir).expect("create bend scratch dir");
        Self(dir)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for BendScratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn run_bend_queries(name: &str, query_exprs: &[String]) -> Vec<String> {
    let here = bend_dir();
    let scratch = BendScratch::new(&format!("zenon_pillar_bend_selector_rpc_{name}"));
    let dst = scratch.path().join("selector_rpc");
    fs::create_dir_all(&dst).expect("create bend rule dir");
    for fname in ["selector_rpc.bend", "trace.bend"] {
        fs::copy(here.join("selector_rpc").join(fname), dst.join(fname)).expect("copy .bend file");
    }

    let mut program = String::from(SELECTOR_RPC_BEND_HEADER);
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
                "--network",
                "none",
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
        "bend {name} failed (status {:?})\nstdout:\n{}\nstderr:\n{}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr),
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

/// One differential query: the Bend `Query` expression and the line the Rust side produced.
struct Q {
    bend: String,
    rust: String,
}

fn assert_traces_match(suite: &str, queries: &[Q]) {
    assert!(!queries.is_empty(), "[{suite}] no queries");
    for (chunk_index, chunk) in queries.chunks(QUERIES_PER_PROGRAM).enumerate() {
        let exprs: Vec<String> = chunk.iter().map(|q| q.bend.clone()).collect();
        let bend_lines = run_bend_queries(&format!("{suite}_{chunk_index}"), &exprs);
        for (i, (q, bend_line)) in chunk.iter().zip(bend_lines.iter()).enumerate() {
            let n = chunk_index * QUERIES_PER_PROGRAM + i;
            assert_eq!(
                &q.rust, bend_line,
                "[{suite}] mismatch at query #{n}\n  rust : {}\n  bend : {bend_line}",
                q.rust
            );
        }
    }
}

// =============================================================================
// Bend Literal Rendering
// =============================================================================

/// A Bend `Nat` literal; values past `u32::MAX` (the literal limit) are built arithmetically.
fn nat(v: u128) -> String {
    if v <= u128::from(u32::MAX) {
        format!("{v}n")
    } else {
        format!(
            "Nat.add(Nat.mul({}, Nat.mul(65536n, 65536n)), {}n)",
            nat(v >> 32),
            v & 0xffff_ffff
        )
    }
}

fn bend_bool(b: bool) -> &'static str {
    if b {
        "True{}"
    } else {
        "False{}"
    }
}

/// The measured view of one block, exactly as `selector_rpc.bend`'s `Blk` consumes it.
#[derive(Clone, Debug)]
struct Measured {
    addr: u64,
    height: u64,
    hash: u32,
    contract: bool,
    send: bool,
    value: u128,
    base: u64,
    price_ok: bool,
    lower: u64,
    wire: u64,
    entry: u64,
    proto: u64,
    enc_ok: bool,
}

const CONTRACTS: [Address; 6] = [
    PILLAR_CONTRACT,
    SENTINEL_CONTRACT,
    PLASMA_CONTRACT,
    TOKEN_CONTRACT,
    ACCELERATOR_CONTRACT,
    HTLC_CONTRACT,
];

fn user_addr(i: u8) -> Address {
    let mut raw = [0u8; 20];
    raw[1] = 0x5a;
    raw[19] = i;
    Address(raw)
}

fn addr_id(a: &Address) -> u64 {
    if is_embedded_address(*a) {
        let pos = CONTRACTS
            .iter()
            .position(|c| c == a)
            .expect("test contract address");
        1_000 + pos as u64
    } else {
        assert_eq!(a.0[..19], user_addr(0).0[..19], "test user address");
        1 + u64::from(a.0[19])
    }
}

/// A block hash whose byte order equals the numeric order of `n` (big-endian in the last four
/// bytes, zero elsewhere), so `bytes.Compare` on hashes is `Nat.cmp` on their ids.
fn hid(n: u32) -> Hash {
    let mut raw = [0u8; 32];
    raw[28..].copy_from_slice(&n.to_be_bytes());
    Hash(raw)
}

fn hash_id(h: &Hash) -> u32 {
    assert!(h.0[..28].iter().all(|b| *b == 0), "test hash shape");
    u32::from_be_bytes(h.0[28..].try_into().expect("4 bytes"))
}

/// `dp.priceValue`: `fused * workPrice + difficultyToPlasma(difficulty) * fusionPrice`.
fn price_value(dp: &DynamicPlasma, b: &AccountBlock) -> u128 {
    u128::from(b.fused_plasma) * u128::from(dp.work_price())
        + u128::from(difficulty_to_plasma(b.difficulty)) * u128::from(dp.fusion_price())
}

/// The raw-field lower bound the selector tests before encoding (`len(Data) + len(PublicKey) +
/// len(Signature)` over the block and its direct descendants).
fn raw_lower_bound(b: &AccountBlock) -> u64 {
    let mut lower = b.data.len() + b.public_key.len() + b.signature.len();
    for d in b.descendant_blocks.iter() {
        lower += d.data.len() + d.public_key.len() + d.signature.len();
    }
    lower as u64
}

fn measure(dp: &DynamicPlasma, b: &AccountBlock) -> Measured {
    let wire = account_block_rlp_length(b);
    Measured {
        addr: addr_id(&b.address),
        height: b.height,
        hash: hash_id(&b.hash),
        contract: is_embedded_address(b.address),
        send: b.block_type == BLOCK_TYPE_CONTRACT_SEND,
        value: price_value(dp, b),
        base: b.base_plasma,
        price_ok: dp.valid_price(b),
        lower: raw_lower_bound(b),
        enc_ok: wire.is_ok(),
        wire: wire.map_or(0, |w| w as u64),
        entry: b.header().rlp_encoded_len() as u64,
        proto: b.proto_encoded_len() as u64,
    }
}

fn blk(m: &Measured) -> String {
    format!(
        "M.Blk{{{}, {}, {}, {}, {}, {}, {}, {}, {}, {}, {}, {}, {}}}",
        nat(u128::from(m.addr)),
        nat(u128::from(m.height)),
        nat(u128::from(m.hash)),
        bend_bool(m.contract),
        bend_bool(m.send),
        nat(m.value),
        nat(u128::from(m.base)),
        bend_bool(m.price_ok),
        nat(u128::from(m.lower)),
        nat(u128::from(m.wire)),
        nat(u128::from(m.entry)),
        nat(u128::from(m.proto)),
        bend_bool(m.enc_ok),
    )
}

fn blk_list(dp: &DynamicPlasma, blocks: &[AccountBlock]) -> String {
    let items: Vec<String> = blocks.iter().map(|b| blk(&measure(dp, b))).collect();
    format!("[{}]", items.join(", "))
}

fn budget_start() -> u64 {
    (worst_case_momentum_header_size() + LIST_PREFIX_ALLOWANCE) as u64
}

fn cfg(dp: &DynamicPlasma) -> String {
    format!(
        "M.Cfg{{{}, {}, {}, {}, {}}}",
        nat(u128::from(budget_start())),
        nat(MAX_DETAILED_MOMENTUM_WIRE_SIZE as u128),
        nat(MAX_MOMENTUM_CONTENT_BYTES as u128),
        nat(u128::from(dp.config().max_base_plasma_in_momentum)),
        nat(u128::from(dp.max_contract_blocks_in_momentum())),
    )
}

// =============================================================================
// Real Selector Drivers & Rust Trace Lines
// =============================================================================

fn plasma(fusion_price: u64, work_price: u64, max_base: u64) -> DynamicPlasma {
    DynamicPlasma::with_prices(
        fusion_price,
        work_price,
        PlasmaVariables {
            max_base_plasma_in_momentum: max_base,
            ..PlasmaVariables::defaults()
        },
    )
}

/// Runs the real selector through `content`, `content_owned` and `content_arcs`, asserting the
/// three entry points select the same blocks in the same order and that `content_arcs` hands
/// back the caller's own `Arc`s (zero block clones).
fn select_all(dp: DynamicPlasma, blocks: &[AccountBlock]) -> Vec<AccountBlock> {
    let by_ref = new_momentum_content_selector(dp).content(blocks);
    let owned = new_momentum_content_selector(dp).content_owned(blocks.to_vec(), |_| true);
    assert!(by_ref == owned, "content vs content_owned diverged");
    let arcs: Vec<Arc<AccountBlock>> = blocks.iter().cloned().map(Arc::new).collect();
    let shared = new_momentum_content_selector(dp).content_arcs(&arcs);
    assert_eq!(by_ref.len(), shared.len(), "content vs content_arcs length");
    for (a, s) in by_ref.iter().zip(shared.iter()) {
        assert!(a == &**s, "content vs content_arcs diverged");
        assert!(
            arcs.iter().any(|input| Arc::ptr_eq(input, s)),
            "content_arcs returned a block that is not one of the caller's Arcs"
        );
    }
    by_ref
}

fn hashes(blocks: &[AccountBlock]) -> String {
    if blocks.is_empty() {
        return "-".to_string();
    }
    blocks
        .iter()
        .map(|b| hash_id(&b.hash).to_string())
        .collect::<Vec<_>>()
        .join(",")
}

/// `Trace.selected`: the committed hashes plus the budgets accumulated over them, after
/// checking the consensus bounds the selector must never exceed.
fn selected_line(tag: &str, dp: &DynamicPlasma, selected: &[AccountBlock]) -> String {
    let ms: Vec<Measured> = selected.iter().map(|b| measure(dp, b)).collect();
    assert!(
        ms.iter().all(|m| m.enc_ok),
        "selector committed an unencodable block"
    );
    let wire: u64 = budget_start() + ms.iter().map(|m| m.wire + m.entry).sum::<u64>();
    let proto: u64 = ms.iter().map(|m| m.proto).sum();
    let plasma: u64 = ms.iter().filter(|m| !m.contract).map(|m| m.base).sum();
    let contracts = ms.iter().filter(|m| m.contract).count() as u64;
    assert!(
        wire <= MAX_DETAILED_MOMENTUM_WIRE_SIZE as u64,
        "wire budget"
    );
    assert!(
        proto <= MAX_MOMENTUM_CONTENT_BYTES as u64,
        "protobuf budget"
    );
    assert!(
        plasma <= dp.config().max_base_plasma_in_momentum,
        "base plasma budget"
    );
    assert!(
        contracts <= dp.max_contract_blocks_in_momentum(),
        "contract-block budget"
    );
    let mut seen = HashSet::new();
    for b in selected {
        assert!(
            seen.insert((b.address, b.height)),
            "selector committed a block twice"
        );
    }
    format!(
        "{tag} {} wire {wire} proto {proto} plasma {plasma} contracts {contracts}",
        hashes(selected)
    )
}

#[derive(Default)]
struct Trace {
    queries: Vec<Q>,
}

impl Trace {
    /// `QContent`: the full production selection.
    fn content(&mut self, dp: DynamicPlasma, blocks: &[AccountBlock]) -> Vec<AccountBlock> {
        let selected = select_all(dp, blocks);
        self.queries.push(Q {
            bend: format!("T.QContent{{{}, {}}}", cfg(&dp), blk_list(&dp, blocks)),
            rust: selected_line("content", &dp, &selected),
        });
        selected
    }

    /// `QSort`: the priority order, on an input every budget admits whole.
    fn sort(&mut self, dp: DynamicPlasma, blocks: &[AccountBlock]) -> Vec<AccountBlock> {
        let selected = select_all(dp, blocks);
        assert_eq!(
            selected.len(),
            blocks.len(),
            "QSort precondition: the selector must keep every block"
        );
        self.queries.push(Q {
            bend: format!("T.QSort{{{}}}", blk_list(&dp, blocks)),
            rust: format!("sort {}", hashes(&selected)),
        });
        selected
    }

    /// `QFilter`: the budget cut on an input already in priority order.
    fn filter(&mut self, dp: DynamicPlasma, sorted: &[AccountBlock]) -> Vec<AccountBlock> {
        let selected = select_all(dp, sorted);
        self.queries.push(Q {
            bend: format!("T.QFilter{{{}, {}}}", cfg(&dp), blk_list(&dp, sorted)),
            rust: selected_line("filter", &dp, &selected),
        });
        selected
    }

    /// `QCmp`: selector priority of `a` vs `b` and AccountPool replacement of `b` by `a`.
    fn cmp(&mut self, dp: DynamicPlasma, a: &AccountBlock, b: &AccountBlock) -> (String, bool) {
        let (sel, pool) = cmp_real(dp, a, b);
        self.queries.push(Q {
            bend: format!(
                "T.QCmp{{{}, {}}}",
                blk(&measure(&dp, a)),
                blk(&measure(&dp, b))
            ),
            rust: format!("cmp sel {sel} pool {pool}"),
        });
        (sel, pool)
    }
}

/// Reads the real selector's cross-address priority off its emitted order: with `a` and `b` as
/// the only blocks of two user addresses, `content([a, b])` emits `a` first iff `a` has priority
/// over `b` or ties with it (first-seen wins), and `content([b, a])` emits `a` first iff `a` has
/// strict priority.
fn cmp_real(dp: DynamicPlasma, a: &AccountBlock, b: &AccountBlock) -> (String, bool) {
    assert_ne!(
        a.address, b.address,
        "QCmp blocks must be on different addresses"
    );
    assert!(!is_embedded_address(a.address) && !is_embedded_address(b.address));
    let ab = select_all(dp, &[a.clone(), b.clone()]);
    let ba = select_all(dp, &[b.clone(), a.clone()]);
    assert_eq!(ab.len(), 2, "QCmp precondition: both blocks selected");
    assert_eq!(ba.len(), 2, "QCmp precondition: both blocks selected");
    let a_first_ab = ab[0].address == a.address;
    let a_first_ba = ba[0].address == a.address;
    let sel = match (a_first_ab, a_first_ba) {
        (true, true) => "gt",
        (true, false) => "eq",
        (false, false) => "lt",
        (false, true) => panic!("selector priority is not antisymmetric"),
    };
    let pool = higher_priced_block(dp, a, b).is_ok();
    (sel.to_string(), pool)
}

// =============================================================================
// Block Builders
// =============================================================================

/// A fully populated user send (non-empty public key and signature, acknowledged momentum,
/// 1-unit amount): the shape whose protobuf encoding exceeds its RLP encoding plus entry.
fn user_block(addr: Address, height: u64, hash: u32, base: u64, fused: u64) -> AccountBlock {
    AccountBlock {
        version: 1,
        chain_identifier: 1,
        block_type: BLOCK_TYPE_USER_SEND,
        hash: hid(hash),
        previous_hash: hid(hash.wrapping_add(0x0100_0000)),
        height,
        momentum_acknowledged: HashHeight {
            hash: hid(0x00ab_cdef),
            height: 1,
        },
        address: addr,
        to_address: addr,
        amount: WireInt::from(1u64),
        token_standard: ZNN_TOKEN_STANDARD,
        fused_plasma: fused,
        base_plasma: base,
        nonce: Nonce::new([1, 2, 3, 4, 5, 6, 7, 8]),
        public_key: vec![0x40; 32],
        signature: vec![0x20; 64],
        ..Default::default()
    }
}

fn user_with_data(addr: Address, height: u64, hash: u32, fused: u64, data: usize) -> AccountBlock {
    let mut b = user_block(addr, height, hash, 21_000, fused);
    b.data = vec![0x5c; data];
    b
}

/// An embedded-contract block (`ContractSend` or `ContractReceive`).
fn contract_block(addr: Address, height: u64, hash: u32, send: bool) -> AccountBlock {
    AccountBlock {
        version: 1,
        chain_identifier: 1,
        block_type: if send {
            BLOCK_TYPE_CONTRACT_SEND
        } else {
            BLOCK_TYPE_CONTRACT_RECEIVE
        },
        hash: hid(hash),
        previous_hash: hid(hash.wrapping_add(0x0200_0000)),
        height,
        momentum_acknowledged: HashHeight {
            hash: hid(0x00ab_cdef),
            height: 1,
        },
        address: addr,
        to_address: user_addr(200),
        amount: WireInt::from(1u64),
        token_standard: ZNN_TOKEN_STANDARD,
        from_block_hash: hid(hash.wrapping_add(0x0300_0000)),
        ..Default::default()
    }
}

/// A `ContractReceive` carrying `n` descendant embedded sends.
fn receive_with_descendants(addr: Address, height: u64, hash: u32, n: u32) -> AccountBlock {
    let mut b = contract_block(addr, height, hash, false);
    let children: Vec<AccountBlock> = (0..n)
        .map(|i| {
            let mut d = contract_block(addr, height, hash.wrapping_add(0x10 + i), true);
            d.data = vec![0x11; 4 + i as usize];
            d
        })
        .collect();
    b.descendant_blocks = DescendantBlocks(children);
    b
}

/// Populates every optional field (wide integers, every hash, key, signature and nonce), the
/// shape whose nested protobuf messages outgrow its RLP encoding.
fn dense(mut b: AccountBlock) -> AccountBlock {
    b.version = 1 << 62;
    b.chain_identifier = 1 << 62;
    b.total_plasma = 1 << 62;
    b.momentum_acknowledged.height = 1 << 62;
    b.changes_hash = hid(0x00cc_0001);
    b.from_block_hash = hid(0x00cc_0002);
    b.public_key = vec![0x40; 32];
    b.signature = vec![0x20; 64];
    b.nonce = Nonce::new([1, 2, 3, 4, 5, 6, 7, 8]);
    b.amount = WireInt::from(u64::MAX);
    b
}

/// A `ContractReceive` carrying `n` densely populated descendant sends.
fn receive_with_dense_descendants(addr: Address, height: u64, hash: u32, n: u32) -> AccountBlock {
    let mut b = contract_block(addr, height, hash, false);
    b.descendant_blocks = DescendantBlocks(
        (0..n)
            .map(|i| {
                dense(contract_block(
                    addr,
                    height,
                    hash.wrapping_add(0x10 + i),
                    true,
                ))
            })
            .collect(),
    );
    b
}

fn negative(mut b: AccountBlock) -> AccountBlock {
    b.amount = WireInt::from(-1i64);
    b
}

fn wire_entry(b: &AccountBlock) -> u64 {
    account_block_rlp_length(b).expect("encodable") as u64 + b.header().rlp_encoded_len() as u64
}

fn proto(b: &AccountBlock) -> u64 {
    b.proto_encoded_len() as u64
}

fn ids(blocks: &[AccountBlock]) -> Vec<u32> {
    blocks.iter().map(|b| hash_id(&b.hash)).collect()
}

const MW: u64 = MAX_DETAILED_MOMENTUM_WIRE_SIZE as u64;
const MP: u64 = MAX_MOMENTUM_CONTENT_BYTES as u64;

/// Resizes `make(data_len)` until `size(block)` equals `target` exactly.
fn fit_data<F, S>(make: F, size: S, target: u64, guess: usize) -> AccountBlock
where
    F: Fn(usize) -> AccountBlock,
    S: Fn(&AccountBlock) -> u64,
{
    let mut d = guess;
    for _ in 0..16 {
        let b = make(d);
        let got = size(&b);
        if got == target {
            return b;
        }
        let next = d as i64 + (target as i64 - got as i64);
        assert!(
            next > 0,
            "fit_data: no non-negative data length reaches {target}"
        );
        d = next as usize;
    }
    panic!("fit_data did not converge on {target}");
}

// =============================================================================
// S1: Ordering & Tie-Break Polarity (QSort, QContent, QCmp)
// =============================================================================

#[test]
fn bend_selector_rpc_s1_sort_merge_and_tiebreak_polarity() {
    let mut t = Trace::default();
    let dp = plasma(1_000, 1_000, PERMISSIVE_MAX_BASE);
    let (u1, u2, u3, u4) = (user_addr(1), user_addr(2), user_addr(3), user_addr(4));

    // Contract groups whole, first-seen, height-sorted, before every user block; user groups
    // merged by price (A's cheap head holds back its own expensive descendant).
    let blocks = vec![
        user_block(u1, 2, 11, 21_000, 84_000),
        contract_block(SENTINEL_CONTRACT, 2, 50, false),
        user_block(u2, 1, 21, 21_000, 42_000),
        contract_block(PILLAR_CONTRACT, 1, 60, false),
        user_block(u1, 1, 10, 21_000, 21_000),
        contract_block(SENTINEL_CONTRACT, 1, 51, false),
        user_block(u3, 1, 31, 42_000, 63_000),
        user_block(u2, 2, 22, 21_000, 21_000),
        contract_block(PILLAR_CONTRACT, 2, 61, false),
    ];
    let sorted = t.sort(dp, &blocks);
    // u1's cheap head (10) holds back its expensive descendant (11); 22 ties 10 on price
    // and wins on the larger hash.
    assert_eq!(
        ids(&sorted),
        vec![51, 50, 60, 61, 21, 31, 22, 10, 11],
        "22 wins the tie with 10, which holds back 11"
    );
    t.content(dp, &blocks);

    // Exact price ties across addresses: the LARGER hash goes first (bytes.Compare > 0).
    let ties = vec![
        user_block(u1, 1, 5, 21_000, 21_000),
        user_block(u2, 1, 9, 42_000, 42_000),
        user_block(u3, 1, 7, 21_000, 21_000),
        user_block(u4, 1, 7, 63_000, 63_000),
    ];
    let sorted = t.sort(dp, &ties);
    // u3 and u4 tie on price AND hash: first-seen (u3) wins.
    assert_eq!(
        sorted.iter().map(|b| b.address).collect::<Vec<_>>(),
        vec![u2, u3, u4, u1]
    );
    t.content(dp, &ties);

    // Idempotence: the priority order re-sorts to itself.
    let again = t.sort(dp, &sorted);
    assert_eq!(ids(&again), ids(&sorted));

    // Price wins over hash; proportional prices are an exact tie.
    let cases: Vec<(AccountBlock, AccountBlock)> = vec![
        // exact tie, a.hash > b.hash: selector prefers a, pool keeps b.
        (
            user_block(u1, 1, 200, 21_000, 21_000),
            user_block(u2, 1, 100, 21_000, 21_000),
        ),
        // exact tie, a.hash < b.hash: selector prefers b, pool replaces b by a.
        (
            user_block(u1, 1, 100, 21_000, 21_000),
            user_block(u2, 1, 200, 21_000, 21_000),
        ),
        // exact tie, equal hashes: selector eq, pool never replaces.
        (
            user_block(u1, 1, 150, 21_000, 21_000),
            user_block(u2, 1, 150, 21_000, 21_000),
        ),
        // proportional (2x value, 2x base) tie, smaller hash.
        (
            user_block(u1, 1, 3, 42_000, 84_000),
            user_block(u2, 1, 4, 21_000, 42_000),
        ),
        // strictly higher price, smaller hash: price decides for both.
        (
            user_block(u1, 1, 1, 21_000, 42_000),
            user_block(u2, 1, 999, 21_000, 21_000),
        ),
        // strictly lower price, larger hash.
        (
            user_block(u1, 1, 999, 21_000, 21_000),
            user_block(u2, 1, 1, 21_000, 42_000),
        ),
        // cheaper per base plasma despite a larger absolute value.
        (
            user_block(u1, 1, 8, 63_000, 84_000),
            user_block(u2, 1, 8, 21_000, 42_000),
        ),
    ];
    let mut polarity = Vec::new();
    for (a, b) in &cases {
        polarity.push(t.cmp(dp, a, b));
    }
    // Opposite polarities, pinned independently of the model.
    assert_eq!(polarity[0], ("gt".to_string(), false));
    assert_eq!(polarity[1], ("lt".to_string(), true));
    assert_eq!(polarity[2], ("eq".to_string(), false));
    assert_eq!(polarity[3], ("lt".to_string(), true));
    assert_eq!(polarity[4], ("gt".to_string(), true));
    assert_eq!(polarity[5], ("lt".to_string(), false));

    // PoW-priced blocks (difficulty contributes difficultyToPlasma * fusionPrice).
    let dp_pow = plasma(1_500, 2_000, PERMISSIVE_MAX_BASE);
    let mut pow_a = user_block(u1, 1, 40, 21_000, 21_000);
    pow_a.difficulty = 60_000_000;
    let mut pow_b = user_block(u2, 1, 41, 21_000, 63_000);
    pow_b.difficulty = 1_000_000;
    t.cmp(dp_pow, &pow_a, &pow_b);
    t.cmp(dp_pow, &pow_b, &pow_a);
    t.content(dp_pow, &[pow_a, pow_b]);

    assert_traces_match("s1", &t.queries);
}

// =============================================================================
// S2: Base-Plasma Cap, Dynamic Plasma Price Floor & skippedAddresses Contiguity
// =============================================================================

#[test]
fn bend_selector_rpc_s2_plasma_price_and_skipped_address_contiguity() {
    let mut t = Trace::default();
    let (u1, u2, u3) = (user_addr(1), user_addr(2), user_addr(3));

    // Base-plasma cap of 5 * 21_000: u1's 2nd block (52_500) overflows the remaining room,
    // poisoning u1 so its 3rd block (10_500, which would fit) is skipped while u2 and u3 keep
    // committing.
    let dp = plasma(1_000, 1_000, 21_000 * 5);
    let blocks = vec![
        user_block(u1, 1, 10, 63_000, 189_000),
        user_block(u1, 2, 11, 52_500, 157_500),
        user_block(u1, 3, 12, 10_500, 31_500),
        user_block(u2, 1, 20, 21_000, 42_000),
        user_block(u3, 1, 30, 10_500, 10_500),
    ];
    let selected = t.content(dp, &blocks);
    assert_eq!(
        ids(&selected),
        vec![10, 20, 30],
        "a block above a plasma-skipped block is skipped; other addresses keep committing"
    );

    // Exact cap boundary: basePlasma + block.BasePlasma == max is admitted.
    let exact = vec![
        user_block(u1, 1, 10, 52_500, 157_500),
        user_block(u2, 1, 20, 52_500, 105_000),
    ];
    let selected = t.content(plasma(1_000, 1_000, 105_000), &exact);
    assert_eq!(selected.len(), 2);
    let selected = t.content(plasma(1_000, 1_000, 104_999), &exact);
    assert_eq!(selected.len(), 1);

    // Dynamic Plasma floor at fusion/work price 1_500/2_000: fused must cover 1.5x base.
    let dp = plasma(1_500, 2_000, PERMISSIVE_MAX_BASE);
    let priced = vec![
        user_block(u1, 1, 10, 21_000, 31_500), // exactly the floor: valid
        user_block(u1, 2, 11, 21_000, 31_499), // one below the floor: invalid -> poison u1
        user_block(u1, 3, 12, 21_000, 99_000), // valid, but above the gap
        user_block(u2, 1, 20, 21_000, 30_000), // invalid at height 1
        user_block(u2, 2, 21, 21_000, 63_000), // valid, but above the gap
        user_block(u3, 1, 30, 21_000, 40_000), // valid
    ];
    assert!(dp.valid_price(&priced[0]) && !dp.valid_price(&priced[1]));
    let selected = t.content(dp, &priced);
    assert_eq!(ids(&selected), vec![30, 10]);

    // PoW plasma lifts an otherwise unfunded block over the floor.
    let mut pow = user_block(u2, 1, 40, 21_000, 0);
    pow.difficulty = 90_000_000;
    let no_pow = user_block(u3, 1, 41, 21_000, 0);
    assert!(dp.valid_price(&pow) && !dp.valid_price(&no_pow));
    let selected = t.content(dp, &[pow, no_pow]);
    assert_eq!(ids(&selected), vec![40]);

    // An unencodable user block (negative amount) is skipped and poisons its address.
    let dp = plasma(1_000, 1_000, PERMISSIVE_MAX_BASE);
    let enc = vec![
        negative(user_block(u1, 1, 10, 21_000, 42_000)),
        user_block(u1, 2, 11, 21_000, 42_000),
        user_block(u2, 1, 20, 21_000, 21_000),
    ];
    let selected = t.content(dp, &enc);
    assert_eq!(ids(&selected), vec![20]);

    assert_traces_match("s2", &t.queries);
}

// =============================================================================
// S3: Atomic Contract-Receive Batches (count cap, dangling sends, poisoning, encode failure)
// =============================================================================

#[test]
fn bend_selector_rpc_s3_atomic_contract_batches_and_poisoning() {
    let mut t = Trace::default();
    let u1 = user_addr(1);

    // MaxContractBlocksInMomentum = 3: the first batch [send, send, receive] fills it exactly
    // (len + count > max is false), the next one-block batch overflows and is dropped whole.
    let dp = plasma(1_000, 1_000, EMBEDDED_SIMPLE_PLASMA * 3);
    assert_eq!(dp.max_contract_blocks_in_momentum(), 3);
    let blocks = vec![
        contract_block(PILLAR_CONTRACT, 1, 60, true),
        contract_block(PILLAR_CONTRACT, 2, 61, true),
        contract_block(PILLAR_CONTRACT, 3, 62, false),
        contract_block(SENTINEL_CONTRACT, 1, 70, false),
        user_block(u1, 1, 10, 21_000, 21_000),
    ];
    let selected = t.content(dp, &blocks);
    assert_eq!(ids(&selected), vec![60, 61, 62, 10]);

    // A batch spanning two embedded addresses (PILLAR's trailing sends + SENTINEL's receive)
    // commits or drops as one unit; dropping it poisons both addresses, so SENTINEL's next
    // batch is skipped while TOKEN still commits; a dangling send suffix is never committed.
    let spanning = vec![
        contract_block(PILLAR_CONTRACT, 1, 60, true),
        contract_block(PILLAR_CONTRACT, 2, 61, true),
        contract_block(SENTINEL_CONTRACT, 1, 70, false),
        contract_block(SENTINEL_CONTRACT, 2, 71, true),
        contract_block(SENTINEL_CONTRACT, 3, 72, false),
        contract_block(TOKEN_CONTRACT, 1, 80, false),
        contract_block(PLASMA_CONTRACT, 1, 90, true),
        user_block(u1, 1, 10, 21_000, 21_000),
    ];
    let wide = t.content(plasma(1_000, 1_000, EMBEDDED_SIMPLE_PLASMA * 10), &spanning);
    assert_eq!(ids(&wide), vec![60, 61, 70, 71, 72, 80, 10]);
    let tight = t.content(plasma(1_000, 1_000, EMBEDDED_SIMPLE_PLASMA * 2), &spanning);
    assert_eq!(ids(&tight), vec![80, 10]);
    let three = t.content(plasma(1_000, 1_000, EMBEDDED_SIMPLE_PLASMA * 3), &spanning);
    assert_eq!(ids(&three), vec![60, 61, 70, 10]);

    // Receives with descendant sends count as one contract block each.
    let desc = vec![
        receive_with_descendants(PILLAR_CONTRACT, 1, 60, 3),
        receive_with_descendants(PILLAR_CONTRACT, 2, 61, 1),
        receive_with_descendants(SENTINEL_CONTRACT, 1, 70, 2),
    ];
    t.content(plasma(1_000, 1_000, EMBEDDED_SIMPLE_PLASMA * 2), &desc);
    t.content(plasma(1_000, 1_000, EMBEDDED_SIMPLE_PLASMA * 3), &desc);

    // An unencodable block anywhere in a batch drops the whole batch and poisons it.
    let enc = vec![
        contract_block(PILLAR_CONTRACT, 1, 60, true),
        negative(contract_block(PILLAR_CONTRACT, 2, 61, true)),
        contract_block(PILLAR_CONTRACT, 3, 62, false),
        contract_block(PILLAR_CONTRACT, 4, 63, false),
        contract_block(SENTINEL_CONTRACT, 1, 70, false),
    ];
    let selected = t.content(plasma(1_000, 1_000, EMBEDDED_SIMPLE_PLASMA * 10), &enc);
    assert_eq!(ids(&selected), vec![70]);

    // A negative-amount descendant also makes the receive unencodable.
    let mut bad_desc = receive_with_descendants(TOKEN_CONTRACT, 1, 80, 2);
    bad_desc.descendant_blocks.0[1].amount = WireInt::from(-5i64);
    t.content(
        plasma(1_000, 1_000, EMBEDDED_SIMPLE_PLASMA * 10),
        &[bad_desc, contract_block(HTLC_CONTRACT, 1, 95, false)],
    );

    assert_traces_match("s3", &t.queries);
}

// =============================================================================
// S4: RLP Wire Budget & Protobuf Content Budget (user blocks and contract batches)
// =============================================================================

#[test]
fn bend_selector_rpc_s4_wire_and_protobuf_budgets() {
    let mut t = Trace::default();
    let dp = plasma(1_000, 1_000, PERMISSIVE_MAX_BASE);
    let (u1, u2, u3) = (user_addr(1), user_addr(2), user_addr(3));
    let start = budget_start();

    // --- User wire budget: exact fit, one byte over, and the raw lower-bound skip. ---
    let exact = fit_data(
        |d| user_with_data(u1, 1, 10, 84_000, d),
        |b| start + wire_entry(b),
        MW,
        (MW - start - 300) as usize,
    );
    assert!(
        proto(&exact) <= MP,
        "exact-fit block stays under the protobuf bound"
    );
    let over = user_with_data(u1, 1, 10, 84_000, exact.data.len() + 1);
    assert_eq!(start + wire_entry(&over), MW + 1);
    let tail = user_block(u1, 2, 11, 21_000, 21_000);
    let other = user_block(u2, 1, 20, 21_000, 21_000);

    let fit = t.content(dp, &[exact.clone(), tail.clone(), other.clone()]);
    assert_eq!(ids(&fit), vec![10], "the exact fit fills the budget");
    let skipped = t.content(dp, &[over.clone(), tail.clone(), other.clone()]);
    assert_eq!(
        ids(&skipped),
        vec![20],
        "one byte over is skipped, poisoning its address while others commit"
    );
    let huge = user_with_data(u1, 1, 10, 84_000, MW as usize);
    let lower = t.content(dp, &[huge, tail.clone(), other.clone()]);
    assert_eq!(ids(&lower), vec![20], "raw lower-bound skip");

    // --- Contract-batch wire budget: the whole over-budget batch is dropped. ---
    let mut big_receive = contract_block(PILLAR_CONTRACT, 2, 61, false);
    big_receive.data = vec![0x33; (MW - start) as usize];
    let wire_batch = vec![
        contract_block(PILLAR_CONTRACT, 1, 60, true),
        big_receive,
        contract_block(PILLAR_CONTRACT, 3, 62, false),
        contract_block(SENTINEL_CONTRACT, 1, 70, false),
        user_block(u1, 1, 10, 21_000, 21_000),
    ];
    let selected = t.content(dp, &wire_batch);
    assert_eq!(ids(&selected), vec![70, 10]);

    // --- User protobuf budget. Embedded receives carrying descendant sends encode larger in
    // protobuf than in RLP (each descendant is a nested message), so a committed receive with
    // enough descendants leaves the protobuf budget tighter than the wire budget. u2's fat
    // block then fits the wire budget but not the protobuf budget: it is skipped, u2's next
    // block (which would fit) is skipped with it, and u3 still commits. ---
    let b1 = user_block(u2, 1, 20, 21_000, 42_000);
    let mut fat = user_block(u2, 2, 21, 21_000, 42_000);
    fat.data = vec![0x77; 160];
    let b3 = user_block(u2, 3, 22, 21_000, 42_000);
    let c1 = user_block(u3, 1, 30, 21_000, 21_000);
    let mut n = 40u32;
    let prefill = loop {
        assert!(n <= 400, "could not build a protobuf-binding user scenario");
        // Protobuf room after B1: exactly one more empty block (plus slack).
        let room = proto(&c1) + 8;
        let target = MP - proto(&b1) - room;
        let r1 = fit_data(
            |d| {
                let mut b = receive_with_dense_descendants(PILLAR_CONTRACT, 1, 60, n);
                b.data = vec![0x44; d];
                b
            },
            proto,
            target,
            target as usize - 200 * n as usize,
        );
        let w = start + wire_entry(&r1) + wire_entry(&b1);
        let p = proto(&r1) + proto(&b1);
        let ok = w + wire_entry(&fat) + wire_entry(&c1) <= MW
            && p + proto(&fat) > MP
            && p + proto(&b3) <= MP
            && p + proto(&c1) <= MP;
        if ok {
            break r1;
        }
        n += 8;
    };
    let scenario = vec![prefill.clone(), b1.clone(), fat, b3, c1.clone()];
    let selected = t.content(dp, &scenario);
    assert_eq!(
        ids(&selected),
        vec![60, 20, 30],
        "protobuf skip poisons u2 while u3 commits"
    );

    // --- Contract-batch protobuf budget: a [ContractSend, ContractReceive + descendants] batch
    // that fits the wire budget is committed when it fills the protobuf budget exactly and
    // dropped whole (poisoning SENTINEL) when it overflows it by one byte; TOKEN and the user
    // block commit whenever room remains. ---
    let mut n = 40u32;
    let (batch, base_p1) = loop {
        assert!(
            n <= 400,
            "could not build a protobuf-binding contract scenario"
        );
        let batch = vec![
            contract_block(SENTINEL_CONTRACT, 1, 70, true),
            receive_with_dense_descendants(SENTINEL_CONTRACT, 2, 71, n),
        ];
        let batch_w: u64 = batch.iter().map(wire_entry).sum();
        let batch_p: u64 = batch.iter().map(proto).sum();
        let target = MP - batch_p;
        let p1 = fit_data(
            |d| {
                let mut b = contract_block(PILLAR_CONTRACT, 1, 60, false);
                b.data = vec![0x45; d];
                b
            },
            proto,
            target,
            target as usize - 200,
        );
        if start + wire_entry(&p1) + 1 + batch_w <= MW {
            break (batch, p1);
        }
        n += 8;
    };
    let t1 = contract_block(TOKEN_CONTRACT, 1, 80, false);
    let u = user_block(u1, 1, 10, 21_000, 21_000);
    let mut over_p1 = base_p1.clone();
    over_p1.data.push(0x45);
    let batch_p: u64 = batch.iter().map(proto).sum();
    assert_eq!(proto(&base_p1) + batch_p, MP);
    assert_eq!(proto(&over_p1) + batch_p, MP + 1);
    assert!(proto(&over_p1) + proto(&t1) + proto(&u) <= MP);
    let cap = plasma(1_000, 1_000, EMBEDDED_SIMPLE_PLASMA * 16);

    let mut exact = vec![base_p1];
    exact.extend(batch.iter().cloned());
    exact.push(t1.clone());
    exact.push(u.clone());
    let selected = t.content(cap, &exact);
    assert_eq!(
        ids(&selected),
        vec![60, 70, 71],
        "exact protobuf fill commits the batch"
    );

    let mut over = vec![over_p1];
    over.extend(batch.iter().cloned());
    over.push(t1);
    over.push(u);
    let selected = t.content(cap, &over);
    assert_eq!(
        ids(&selected),
        vec![60, 80, 10],
        "one byte over drops the whole batch"
    );

    assert_traces_match("s4", &t.queries);
}

// =============================================================================
// S5: Seeded Random Scenarios (QContent, QSort, QFilter, QCmp)
// =============================================================================

fn random_user_block(
    rng: &mut WyRand,
    addr: Address,
    height: u64,
    hash_range: u64,
    allow_negative: bool,
) -> AccountBlock {
    let base = [21_000u64, 31_500, 42_000, 63_000][rng.next_usize(4)];
    let fused = base / 2 * [1u64, 2, 3, 4, 6][rng.next_usize(5)];
    let mut b = user_block(
        addr,
        height,
        rng.range_u64(1, hash_range) as u32,
        base,
        fused,
    );
    if rng.next_usize(5) == 0 {
        b.difficulty = [500_000u64, 2_000_000, 8_000_000][rng.next_usize(3)];
    }
    b.data = vec![0x61; rng.next_usize(48)];
    if allow_negative && rng.next_usize(25) == 0 {
        b = negative(b);
    }
    b
}

fn random_contract_group(
    rng: &mut WyRand,
    addr: Address,
    hash_range: u64,
    allow_dangling: bool,
) -> Vec<AccountBlock> {
    let k = rng.range_u64(1, 4);
    (1..=k)
        .map(|h| {
            let hash = rng.range_u64(1, hash_range) as u32;
            let send = if !allow_dangling && h == k {
                false
            } else {
                rng.next_usize(2) == 0
            };
            let mut b = if !send && rng.next_usize(3) == 0 {
                receive_with_descendants(addr, h, hash, rng.range_u64(1, 2) as u32)
            } else {
                contract_block(addr, h, hash, send)
            };
            b.data = vec![0x62; rng.next_usize(24)];
            if allow_dangling && rng.next_usize(30) == 0 {
                b = negative(b);
            }
            b
        })
        .collect()
}

/// A scenario: user and contract groups, heights shuffled into a random input order.
fn random_blocks(rng: &mut WyRand, sanitized: bool) -> Vec<AccountBlock> {
    let n_user = rng.range_u64(if sanitized { 2 } else { 0 }, 4);
    let n_contract = rng.range_u64(if n_user == 0 { 1 } else { 0 }, 3);
    let hash_range = if rng.next_usize(2) == 0 { 6 } else { 400 };
    let mut blocks = Vec::new();
    for u in 0..n_user {
        let k = rng.range_u64(1, 5);
        for h in 1..=k {
            blocks.push(random_user_block(
                rng,
                user_addr(u as u8 + 1),
                h,
                hash_range,
                !sanitized,
            ));
        }
    }
    let mut contracts: Vec<Address> = CONTRACTS.to_vec();
    rng.shuffle(&mut contracts);
    for addr in contracts.into_iter().take(n_contract as usize) {
        blocks.extend(random_contract_group(rng, addr, hash_range, !sanitized));
    }
    rng.shuffle(&mut blocks);
    blocks
}

/// Gives every block a distinct hash id (random order).
fn make_hashes_distinct(rng: &mut WyRand, blocks: &mut [AccountBlock]) {
    let mut pool: Vec<u32> = (1..=(blocks.len() as u32 * 4)).collect();
    rng.shuffle(&mut pool);
    for (b, id) in blocks.iter_mut().zip(pool) {
        b.hash = hid(id);
    }
}

/// Raises every user block's fused plasma until its price is valid under `dp`.
fn make_valid(dp: &DynamicPlasma, blocks: &mut [AccountBlock]) {
    for b in blocks.iter_mut() {
        if is_embedded_address(b.address) {
            continue;
        }
        if b.fused_plasma == 0 {
            b.fused_plasma = b.base_plasma;
        }
        while !dp.valid_price(b) {
            b.fused_plasma *= 2;
        }
    }
}

#[test]
fn bend_selector_rpc_s5_seeded_random_content_sort_filter_cmp() {
    let mut t = Trace::default();
    let mut rng = WyRand::from_seed(0x5e1e_c70e_2026_0011);
    let prices = [(1_000u64, 1_000u64), (1_500, 2_000), (2_500, 1_000)];
    let caps = [
        21_000u64 * 3,
        21_000 * 6,
        EMBEDDED_SIMPLE_PLASMA * 2,
        EMBEDDED_SIMPLE_PLASMA * 4,
        PERMISSIVE_MAX_BASE,
    ];
    let mut cut_somewhere = 0usize;
    let mut filter_cut = 0usize;

    for _ in 0..48 {
        let (fusion, work) = prices[rng.next_usize(prices.len())];
        let cap = caps[rng.next_usize(caps.len())];

        // Unsanitized: invalid prices, encode failures, dangling sends, tight caps.
        let blocks = random_blocks(&mut rng, false);
        let selected = t.content(plasma(fusion, work, cap), &blocks);
        if selected.len() < blocks.len() {
            cut_somewhere += 1;
        }

        // Sanitized: every budget admits the whole input, so the selection is the sort. Small
        // hash ranges create exact (price, hash) ties that first-seen order breaks; re-sorting
        // the emitted order may then legitimately reorder them (the emitted order changes
        // first-seen), so the re-sort is compared with the model, not assumed idempotent.
        let permissive = plasma(fusion, work, PERMISSIVE_MAX_BASE);
        let mut clean = random_blocks(&mut rng, true);
        make_valid(&permissive, &mut clean);
        let sorted = t.sort(permissive, &clean);
        t.content(permissive, &clean);
        t.sort(permissive, &sorted);

        // The budget cut alone over a priority order. With pairwise-distinct hashes the
        // priority is a strict total order, so the emitted order re-sorts to itself and the
        // selector's cut of it is exactly filterBlocksToCommit.
        let mut distinct = random_blocks(&mut rng, true);
        make_valid(&permissive, &mut distinct);
        make_hashes_distinct(&mut rng, &mut distinct);
        let order = t.sort(permissive, &distinct);
        let reorder = t.sort(permissive, &order);
        assert_eq!(
            ids(&reorder),
            ids(&order),
            "distinct hashes: sort is idempotent"
        );
        let tight = plasma(fusion, work, caps[rng.next_usize(caps.len() - 1)]);
        if t.filter(tight, &order).len() < order.len() {
            filter_cut += 1;
        }

        // Cross-address comparisons between user blocks of the clean scenario.
        let users: Vec<&AccountBlock> = clean
            .iter()
            .filter(|b| !is_embedded_address(b.address))
            .collect();
        for _ in 0..2 {
            let a = users[rng.next_usize(users.len())];
            let b = users[rng.next_usize(users.len())];
            if a.address != b.address {
                t.cmp(permissive, a, b);
            }
        }
    }
    assert!(
        cut_somewhere >= 12,
        "seeded scenarios must exercise the budget cuts (only {cut_somewhere} cut)"
    );
    assert!(
        filter_cut >= 8,
        "seeded QFilter queries must exercise the budget cuts (only {filter_cut} cut)"
    );

    assert_traces_match("s5", &t.queries);
}
