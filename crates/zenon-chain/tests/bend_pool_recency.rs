//! Live differential parity between the formal Bend 2.0.40 `pool_recency` model
//! (`test/bend/pool_recency/{pool_recency,trace}.bend`, 21 Lean-verified laws) and
//! the real Rust `zenon-chain` implementation:
//!
//! - `QPool` vs [`AccountPool`] (same-height `<` hash replacement, `Batch.head` vs `Batch.first`
//!   fork-point priority, atomic `ContractReceive`+descendant `batch_id` insert/pop/rebase,
//!   spend-once conservation, `force_add` identical no-op & byte-different keep-later `A <- B <- C`)
//! - `QAck`  vs [`AcknowledgementRequirement`] + real [`ChainCache`] / [`VersionedStore`]
//!   (pre-spork/genesis, embedded exemption, parent fast-path, above-parent, non-canonical hash,
//!   B5 height-1 cache rule, B2 delayed `cache_active_height` activation, and prefix-cut `filter`)
//! - `QIbd`  vs [`AccountPool`] `uncommitted_count == 0` IBD fast-path vs slow-path equivalence
//!   on commit success and failed-commit rollback + `RS-02` zero-allocation `StableAccountView`

#![forbid(unsafe_code)]

use std::collections::HashMap;
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex as StdMutex};

use zenon_abi::definition::Spork;
use zenon_common::bytes::u256_to_bytes;
use zenon_common::fs_lock::ScratchDir;
use zenon_common::math::{WireInt, U256};
use zenon_common::rand::WyRand;
use zenon_common::storage::{KvRead, MemKv};
use zenon_common::sync::{lock_rank, Mutex};
use zenon_common::types::{
    is_embedded_address, Address, Hash, HashHeight, ACCELERATOR_CONTRACT, BRIDGE_CONTRACT,
    HTLC_CONTRACT, LIQUIDITY_CONTRACT, PILLAR_CONTRACT, PLASMA_CONTRACT, SENTINEL_CONTRACT,
    SPORK_CONTRACT, STAKE_CONTRACT, SWAP_CONTRACT, TOKEN_CONTRACT, ZNN_TOKEN_STANDARD,
};
use zenon_nom::{
    AccountBlock, AccountBlockTransaction, DescendantBlocks, DetailedMomentum, Momentum,
    BLOCK_TYPE_CONTRACT_RECEIVE, BLOCK_TYPE_CONTRACT_SEND, BLOCK_TYPE_USER_SEND,
};
use zenon_store::{
    MomentumCommitInput, Patch, StoreConfig, VersionedStore, FRONTIER_IDENTIFIER_KEY,
};

use zenon_chain::account::{AccountStore, BALANCE_KEY_PREFIX, STORAGE_KEY_PREFIX};
use zenon_chain::account_pool::{AccountPool, Stable};
use zenon_chain::acknowledgement_recency::{
    check_opt_requirement, filter_opt_requirement, AcknowledgementRequirement, MomentumByHeightFn,
};
use zenon_chain::cache::{new_cache_store, CacheExtractor, SPORK_CACHE_KEY_PREFIX};
use zenon_chain::chain_cache::new_chain_cache;
use zenon_chain::error::ChainError;
use zenon_chain::interface::{InsertGuard, MomentumEventListener};
use zenon_chain::momentum::{MomentumStore, ACCOUNT_STORE_PREFIX};

const HEADER: &str = "\
import Base
import ./pool_recency/pool_recency.bend as M
import ./pool_recency/trace.bend as T

def main() -> IO(Unit):
  do IO<Unit>:
";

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

/// Runs one `IO.print(T.Trace.run([...]))` per batch against `test/bend/pool_recency/`
/// and returns one trace line per batch. Panics (never skips) if Bend 2.0.40 is unavailable.
fn run_pool_recency_queries(name: &str, batches: &[Vec<String>]) -> Vec<String> {
    let here = bend_dir();
    let scratch = ScratchDir::new(&format!("zenon_chain_bend_pool_recency_{name}"))
        .expect("create scratch dir");
    let dst_rule = scratch.path().join("pool_recency");
    fs::create_dir_all(&dst_rule).expect("create pool_recency dir in scratch");
    for fname in ["pool_recency.bend", "trace.bend"] {
        fs::copy(here.join("pool_recency").join(fname), dst_rule.join(fname))
            .expect("copy pool_recency .bend file");
    }

    let mut program = String::from(HEADER);
    for batch in batches {
        program.push_str("    IO.print(T.Trace.run([");
        program.push_str(&batch.join(", "));
        program.push_str("]))\n");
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
        batches.len(),
        "expected {} trace lines, got {}: stdout={stdout:?}",
        batches.len(),
        lines.len()
    );
    lines
}

fn bend_bool(b: bool) -> &'static str {
    if b {
        "True{}"
    } else {
        "False{}"
    }
}

fn bend_list(items: &[String]) -> String {
    format!("[{}]", items.join(", "))
}

/// Order-isomorphic mapping from `Nat` (`u64`) to `Hash`:
/// `nat_hash(a).bytes() < nat_hash(b).bytes() <=> a < b`, and `nat_hash(0) == Hash::ZERO`.
fn nat_hash(n: u64) -> Hash {
    let mut b = [0u8; 32];
    b[24..32].copy_from_slice(&n.to_be_bytes());
    Hash(b)
}

fn hash_to_nat(h: Hash) -> u64 {
    let mut arr = [0u8; 8];
    arr.copy_from_slice(&h.as_bytes()[24..32]);
    u64::from_be_bytes(arr)
}

/// Maps a non-embedded `Nat` address ID to a deterministic user [`Address`].
fn user_addr(n: u64) -> Address {
    let mut b = [0u8; 20];
    b[0] = 0xAA;
    b[12..20].copy_from_slice(&n.to_be_bytes());
    let addr = Address(b);
    assert!(!is_embedded_address(addr));
    addr
}

/// Maps an embedded `Nat` address ID to one of the real protocol embedded contract addresses.
fn embedded_addr(n: u64) -> Address {
    const EMBEDDED: [Address; 11] = [
        PLASMA_CONTRACT,
        PILLAR_CONTRACT,
        TOKEN_CONTRACT,
        SENTINEL_CONTRACT,
        SWAP_CONTRACT,
        STAKE_CONTRACT,
        SPORK_CONTRACT,
        ACCELERATOR_CONTRACT,
        BRIDGE_CONTRACT,
        LIQUIDITY_CONTRACT,
        HTLC_CONTRACT,
    ];
    let addr = EMBEDDED[(n as usize) % EMBEDDED.len()];
    assert!(is_embedded_address(addr));
    addr
}

fn znn_balance_key() -> [u8; 11] {
    let mut k = [0u8; 11];
    k[0] = BALANCE_KEY_PREFIX[0];
    k[1..11].copy_from_slice(ZNN_TOKEN_STANDARD.bytes());
    k
}

// ============================================================================
// Shared MockStable backing `AccountPool` with real confirmed `AccountStore` KV
// ============================================================================

struct MockStable {
    accounts: StdMutex<HashMap<Address, MemKv>>,
}

impl MockStable {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            accounts: StdMutex::new(HashMap::new()),
        })
    }

    /// Initializes confirmed state for `addr` with a synthetic chain `1..=height` whose tip has
    /// `tip_hash` (when `height > 0`) and ZNN balance `bal`.
    fn set_account_state(&self, addr: Address, height: u64, tip_hash: Hash, bal: u64) {
        let mut kv = MemKv::new();
        {
            let mut store = AccountStore::new(addr, &mut kv);
            if height > 0 {
                let mut prev = Hash::ZERO;
                for h in 1..=height {
                    let hash = if h == height {
                        tip_hash
                    } else {
                        nat_hash(100_000 + h)
                    };
                    let blk = AccountBlock {
                        version: 1,
                        chain_identifier: 1,
                        block_type: BLOCK_TYPE_USER_SEND,
                        hash,
                        previous_hash: prev,
                        height: h,
                        address: addr,
                        ..Default::default()
                    };
                    let raw = blk.serialize().expect("serialize stable block");
                    store
                        .set_frontier(blk.identifier(), &raw)
                        .expect("set stable frontier");
                    prev = hash;
                }
            }
            store
                .set_balance(ZNN_TOKEN_STANDARD, U256::from_u64(bal))
                .expect("set stable balance");
        }
        self.accounts.lock().unwrap().insert(addr, kv);
    }

    /// Advances confirmed state for `addr` to `new_height` and `new_bal`, preserving exact blocks
    /// already present in `frontier_store` up to `new_height` so surviving pool layers rebase
    /// contiguously onto the confirmed tip.
    fn advance_account_from_pool(
        &self,
        addr: Address,
        frontier_store: &AccountStore<zenon_chain::account_pool::AccountKvView>,
        new_height: u64,
        new_bal: u64,
    ) {
        let mut kv = self
            .accounts
            .lock()
            .unwrap()
            .get(&addr)
            .cloned()
            .unwrap_or_else(MemKv::new);
        {
            let mut store = AccountStore::new(addr, &mut kv);
            let cur_h = store.identifier().expect("cur stable id").height;
            let mut prev = if cur_h == 0 {
                Hash::ZERO
            } else {
                store.identifier().expect("cur stable id").hash
            };
            for h in (cur_h + 1)..=new_height {
                let blk = match frontier_store.by_height(h).expect("read frontier block") {
                    Some(b) => b,
                    None => AccountBlock {
                        version: 1,
                        chain_identifier: 1,
                        block_type: BLOCK_TYPE_USER_SEND,
                        hash: nat_hash(200_000 + h),
                        previous_hash: prev,
                        height: h,
                        address: addr,
                        ..Default::default()
                    },
                };
                let raw = blk.serialize().expect("serialize confirmed block");
                store
                    .set_frontier(blk.identifier(), &raw)
                    .expect("advance stable frontier");
                prev = blk.hash;
            }
            store
                .set_balance(ZNN_TOKEN_STANDARD, U256::from_u64(new_bal))
                .expect("update stable balance");
        }
        self.accounts.lock().unwrap().insert(addr, kv);
    }

    /// Applies an explicit confirmed tip block `(new_h, new_hash, new_bal)` to `addr`'s confirmed
    /// KV store (used by `QIbd`).
    fn commit_account_tip(
        &self,
        addr: Address,
        blocks: &[AccountBlock],
        new_h: u64,
        new_hash: Hash,
        new_bal: u64,
    ) {
        let mut kv = self
            .accounts
            .lock()
            .unwrap()
            .get(&addr)
            .cloned()
            .unwrap_or_else(MemKv::new);
        {
            let mut store = AccountStore::new(addr, &mut kv);
            let cur_h = store.identifier().expect("cur stable id").height;
            let mut by_h: HashMap<u64, &AccountBlock> = HashMap::new();
            for b in blocks {
                by_h.insert(b.height, b);
            }
            let mut prev = store.identifier().expect("cur stable id").hash;
            for h in (cur_h + 1)..=new_h {
                let blk = if let Some(b) = by_h.get(&h) {
                    let mut c = b.copy();
                    if h == new_h {
                        c.hash = new_hash;
                    }
                    c
                } else {
                    AccountBlock {
                        version: 1,
                        chain_identifier: 1,
                        block_type: BLOCK_TYPE_USER_SEND,
                        hash: if h == new_h {
                            new_hash
                        } else {
                            nat_hash(300_000 + h)
                        },
                        previous_hash: prev,
                        height: h,
                        address: addr,
                        ..Default::default()
                    }
                };
                let raw = blk.serialize().expect("serialize tip block");
                store
                    .set_frontier(blk.identifier(), &raw)
                    .expect("commit stable frontier");
                prev = blk.hash;
            }
            store
                .set_balance(ZNN_TOKEN_STANDARD, U256::from_u64(new_bal))
                .expect("commit stable balance");
        }
        self.accounts.lock().unwrap().insert(addr, kv);
    }
}

impl Stable for MockStable {
    fn get_stable_account_kv(&self, address: Address) -> Arc<dyn KvRead + Send + Sync> {
        let kv = self
            .accounts
            .lock()
            .unwrap()
            .get(&address)
            .cloned()
            .unwrap_or_else(MemKv::new);
        Arc::new(kv)
    }

    fn get_frontier_momentum_store(&self) -> Option<MomentumStore<Arc<dyn KvRead + Send + Sync>>> {
        None
    }
}

// ============================================================================
// 1. QPool: AccountPool Replacement, Atomic Batches, Rebase & force_add Parity
// ============================================================================

#[derive(Clone, Debug)]
struct PBlock {
    height: u64,
    hash: u64,
    total_plasma: u64,
    base_plasma: u64,
    spend: u64,
    batch_id: u64,
    ack_h: u64,
    /// As in the model: an odd number is the signature of a user's block, an even one the
    /// `ChangesHash` of an embedded contract's block, where 0 is the zero hash.
    sig_tag: u64,
}

impl PBlock {
    fn new(
        height: u64,
        hash: u64,
        tp: u64,
        bp: u64,
        spend: u64,
        batch_id: u64,
        ack_h: u64,
    ) -> Self {
        Self {
            height,
            hash,
            total_plasma: tp,
            base_plasma: bp,
            spend,
            batch_id,
            ack_h,
            sig_tag: 0,
        }
        .with_sig(1)
    }

    fn with_sig(mut self, signature: u64) -> Self {
        self.sig_tag = 2 * signature + 1;
        self
    }

    fn with_changes_hash(mut self, changes_hash: u64) -> Self {
        self.sig_tag = 2 * changes_hash;
        self
    }

    fn is_embedded(&self) -> bool {
        self.sig_tag.is_multiple_of(2)
    }

    fn signature(&self) -> Vec<u8> {
        if self.is_embedded() {
            Vec::new()
        } else {
            self.sig_tag.to_be_bytes().to_vec()
        }
    }

    fn changes_hash(&self) -> Hash {
        if self.is_embedded() {
            nat_hash(self.sig_tag)
        } else {
            Hash::ZERO
        }
    }

    fn to_bend(&self) -> String {
        format!(
            "M.PoolBlock{{{}n, {}n, {}n, {}n, {}n, {}n, {}n, {}n}}",
            self.height,
            self.hash,
            self.total_plasma,
            self.base_plasma,
            self.spend,
            self.batch_id,
            self.ack_h,
            self.sig_tag
        )
    }
}

#[derive(Clone, Debug)]
struct PBatch {
    batch_id: u64,
    prev_h: u64,
    blocks: Vec<PBlock>,
}

impl PBatch {
    fn well_formed(&self) -> bool {
        if self.blocks.is_empty() {
            return false;
        }
        for (i, b) in self.blocks.iter().enumerate() {
            if b.batch_id != self.batch_id || b.height != self.prev_h + 1 + i as u64 {
                return false;
            }
        }
        true
    }

    fn total_spend(&self) -> u64 {
        self.blocks.iter().map(|b| b.spend).sum()
    }

    fn to_bend(&self) -> String {
        let bs: Vec<String> = self.blocks.iter().map(PBlock::to_bend).collect();
        format!(
            "M.PoolBatch{{{}n, {}n, {}}}",
            self.batch_id,
            self.prev_h,
            bend_list(&bs)
        )
    }
}

#[derive(Clone, Debug)]
enum PAction {
    Insert {
        batch: PBatch,
        force: bool,
    },
    Pop,
    Rebase {
        new_stable_h: u64,
        new_stable_bal: u64,
        mom_frontier_h: u64,
    },
}

impl PAction {
    fn to_bend(&self) -> String {
        match self {
            Self::Insert { batch, force } => {
                format!("M.PAInsert{{{}, {}}}", batch.to_bend(), bend_bool(*force))
            }
            Self::Pop => "M.PAPop{}".to_string(),
            Self::Rebase {
                new_stable_h,
                new_stable_bal,
                mom_frontier_h,
            } => format!(
                "M.PARebase{{{}n, {}n, {}n}}",
                new_stable_h, new_stable_bal, mom_frontier_h
            ),
        }
    }
}

fn build_batch_block(addr: Address, prev_hash: Hash, batch: &PBatch) -> AccountBlock {
    assert!(!batch.blocks.is_empty());
    // `sig_tag` is encoded, the internal pool `batch_id` is not, matching Go
    // `AccountBlock.EqualBytes()` and Bend `PoolBlock.equal_bytes`.
    let embedded = is_embedded_address(addr);
    let n = batch.blocks.len();
    let mut descendants = Vec::with_capacity(n.saturating_sub(1));
    let mut cur_prev = prev_hash;

    for b in &batch.blocks[..n - 1] {
        // Use the same non-receive block_type as standalone single blocks so a byte-identical
        // duplicate copy of a pending descendant matches `AccountBlock::equal_bytes` 1:1 with
        // Bend's `PoolBlock.equal_bytes` (which has no separate block_type field).
        let desc = AccountBlock {
            version: 1,
            chain_identifier: 1,
            block_type: if embedded {
                BLOCK_TYPE_CONTRACT_SEND
            } else {
                BLOCK_TYPE_USER_SEND
            },
            hash: nat_hash(b.hash),
            previous_hash: cur_prev,
            height: b.height,
            momentum_acknowledged: HashHeight::new(nat_hash(b.ack_h), b.ack_h),
            address: addr,
            amount: WireInt::from_u64(b.spend),
            total_plasma: b.total_plasma,
            base_plasma: b.base_plasma,
            changes_hash: b.changes_hash(),
            signature: b.signature(),
            ..Default::default()
        };
        cur_prev = desc.hash;
        descendants.push(desc);
    }

    let head = &batch.blocks[n - 1];
    AccountBlock {
        version: 1,
        chain_identifier: 1,
        block_type: if n == 1 && !embedded {
            BLOCK_TYPE_USER_SEND
        } else {
            BLOCK_TYPE_CONTRACT_RECEIVE
        },
        hash: nat_hash(head.hash),
        previous_hash: cur_prev,
        height: head.height,
        momentum_acknowledged: HashHeight::new(nat_hash(head.ack_h), head.ack_h),
        address: addr,
        amount: WireInt::from_u64(head.spend),
        total_plasma: head.total_plasma,
        base_plasma: head.base_plasma,
        changes_hash: head.changes_hash(),
        signature: head.signature(),
        descendant_blocks: DescendantBlocks(descendants),
        ..Default::default()
    }
}

/// What became of a batch: the pool took it, or why it did not.
type Admitted = Result<(), &'static str>;

/// Attempts to insert `batch` into real [`AccountPool`], modeling the VM balance conservation
/// pre-check against `pool.get_account_store(addr, prev_id)` before delegating replacement,
/// priority, atomic batching, and keep-later logic directly to `AccountPool`.
fn insert_batch_into_pool(
    pool: &AccountPool,
    guard: &InsertGuard<'_>,
    addr: Address,
    batch: &PBatch,
    force: bool,
) -> Admitted {
    if !batch.well_formed() {
        return Err("malformed");
    }
    let frontier_store = pool.get_frontier_account_store(addr);
    let prev_id = if batch.prev_h == 0 {
        HashHeight::ZERO
    } else {
        match frontier_store.by_height(batch.prev_h).expect("by_height") {
            Some(b) => b.identifier(),
            None => HashHeight::new(nat_hash(0xFFFF_0000 + batch.prev_h), batch.prev_h),
        }
    };

    let mut patch = Patch::new();
    if let Some(prev_store) = pool.get_account_store(addr, prev_id) {
        let avail = prev_store
            .get_balance(ZNN_TOKEN_STANDARD)
            .expect("read balance");
        let spend = U256::from_u64(batch.total_spend());
        if spend > avail {
            // Spend-once conservation: VM rejects execution before pool insertion.
            return Err("overspend");
        }
        let new_bal = avail.checked_sub(spend).expect("spend <= avail");
        patch.put(&znn_balance_key(), &u256_to_bytes(new_bal));
    }

    let head = build_batch_block(addr, prev_id.hash, batch);
    let tx = AccountBlockTransaction::new(head, patch);
    let res = if force {
        pool.force_add_account_block_transaction(guard, tx)
    } else {
        pool.add_account_block_transaction(guard, tx)
    };
    res.map_err(|err| match err {
        ChainError::AccountHeightAlreadyConfirmed => "confirmed",
        ChainError::AccountBlockGap => "gap",
        ChainError::BlockAlreadyInPool => "already in pool",
        ChainError::EmbeddedBlockImmutable => "immutable",
        ChainError::BlockPriceWorse | ChainError::ForkLostTieBreak => "price",
        err => {
            eprintln!("not a refusal: {err}");
            "failed"
        }
    })
}

/// The account all blocks of `actions` are of, which their `sig_tag`s tell.
fn account_of(actions: &[PAction]) -> Address {
    let mut embedded = actions
        .iter()
        .filter_map(|act| match act {
            PAction::Insert { batch, .. } => Some(&batch.blocks),
            _ => None,
        })
        .flatten()
        .map(PBlock::is_embedded);
    let first = embedded.next().unwrap_or(false);
    assert!(embedded.all(|e| e == first), "blocks of two accounts");
    if first {
        embedded_addr(1)
    } else {
        user_addr(1)
    }
}

/// The trace of the real pool, and what became of every batch.
fn eval_pool_rust(stable_h: u64, stable_bal: u64, actions: &[PAction]) -> (String, Vec<Admitted>) {
    let addr = account_of(actions);
    let mut inserts = Vec::new();
    let stable = MockStable::new();
    stable.set_account_state(addr, stable_h, nat_hash(100_000 + stable_h), stable_bal);

    let pool = AccountPool::new(stable.clone());
    let insert_mu = Mutex::with_rank((), lock_rank::L1);

    for act in actions {
        match act {
            PAction::Insert { batch, force } => {
                let guard = InsertGuard::acquire(&insert_mu, "bend-qpool-insert");
                inserts.push(insert_batch_into_pool(&pool, &guard, addr, batch, *force));
            }
            PAction::Pop => {
                let guard = InsertGuard::acquire(&insert_mu, "bend-qpool-pop");
                let _ = pool.pop_address(&guard, addr);
            }
            PAction::Rebase {
                new_stable_h,
                new_stable_bal,
                mom_frontier_h,
            } => {
                let frontier_store = pool.get_frontier_account_store(addr);
                stable.advance_account_from_pool(
                    addr,
                    &frontier_store,
                    *new_stable_h,
                    *new_stable_bal,
                );
                let detailed = DetailedMomentum {
                    momentum: Momentum {
                        height: *mom_frontier_h,
                        hash: nat_hash(*mom_frontier_h),
                        ..Default::default()
                    },
                    account_blocks: Vec::new(),
                };
                pool.insert_momentum(&detailed);
            }
        }
    }

    let frontier_store = pool.get_frontier_account_store(addr);
    let frontier_h = frontier_store.identifier().expect("frontier id").height;
    let avail_bal = frontier_store
        .get_balance(ZNN_TOKEN_STANDARD)
        .expect("frontier bal")
        .low_u64();
    let cur_stable_bal = pool
        .get_stable_account_store(addr)
        .get_balance(ZNN_TOKEN_STANDARD)
        .expect("stable bal")
        .low_u64();
    let spend = cur_stable_bal
        .checked_sub(avail_bal)
        .expect("avail_bal <= cur_stable_bal");
    let cnt = pool.get_uncommitted_account_blocks_by_address(addr).len();
    let batches = pool.batch_count(addr);

    let outcomes: String = inserts
        .iter()
        .map(|res| match res {
            Ok(()) => " ok",
            Err("failed") => " failed",
            Err(_) => " refused",
        })
        .collect();
    let trace = format!(
        "pool h {frontier_h} bal {avail_bal} spend {spend} cnt {cnt} batches {batches} inserts{outcomes}"
    );
    (trace, inserts)
}

/// An embedded contract's receive after a send of 10, on top of height `prev_h`. The hash `h` of
/// the send stands for everything that is hashed, so blocks with one `h` differ in the plasma and
/// the `ChangesHash` of the receive only. `plasma` is its total and its base plasma.
fn contract_batch(prev_h: u64, h: u64, plasma: (u64, u64), changes_hash: u64) -> PBatch {
    let (total, base) = plasma;
    PBatch {
        batch_id: h,
        prev_h,
        blocks: vec![
            PBlock::new(prev_h + 1, h, 0, 0, 10, h, 2).with_changes_hash(0),
            PBlock::new(prev_h + 2, h + 1, total, base, 0, h, 2).with_changes_hash(changes_hash),
        ],
    }
}

/// What go-zenon-v1's pool answers to batches of an embedded contract
/// (`account_pool.go:1562-1614` and, for forced ones, `1748-1834`).
fn embedded_scenarios() -> Vec<(Vec<PAction>, Vec<Admitted>)> {
    let add = |batch| PAction::Insert {
        batch,
        force: false,
    };
    let force = |batch| PAction::Insert { batch, force: true };
    let next = || add(contract_batch(2, 40, (0, 0), 8));
    // The same two blocks on a user's account. The second one still has the type of a contract's.
    let user = |plasma| {
        let mut batch = contract_batch(0, 30, plasma, 0);
        batch.blocks = batch.blocks.into_iter().map(|b| b.with_sig(1)).collect();
        add(batch)
    };
    let forged_and_correct = |forged| {
        vec![
            add(contract_batch(0, 30, forged, 7)),
            next(),
            add(contract_batch(0, 30, (0, 0), 7)),
        ]
    };
    vec![
        // Without plasma on either side the smaller hash wins, but not against a ChangesHash.
        (
            vec![
                add(contract_batch(0, 30, (0, 0), 7)),
                next(),
                add(contract_batch(0, 10, (0, 0), 7)),
                add(contract_batch(0, 10, (90, 90), 7)),
            ],
            vec![Ok(()), Ok(()), Err("immutable"), Err("immutable")],
        ),
        // A momentum's block replaces it all the same.
        (
            vec![
                add(contract_batch(0, 30, (0, 0), 7)),
                next(),
                force(contract_batch(0, 50, (0, 0), 7)),
            ],
            vec![Ok(()); 3],
        ),
        // Without a ChangesHash the price and the hash decide.
        (
            vec![
                add(contract_batch(0, 30, (0, 0), 0)),
                next(),
                add(contract_batch(0, 50, (0, 0), 7)),
                add(contract_batch(0, 10, (0, 0), 7)),
            ],
            vec![Ok(()), Ok(()), Err("price"), Ok(())],
        ),
        // The receive without plasma takes the place of a copy with some and keeps what is above.
        // Neither of the two is accepted after that.
        (
            vec![
                add(contract_batch(0, 30, (5, 5), 7)),
                next(),
                add(contract_batch(0, 30, (0, 0), 7)),
                add(contract_batch(0, 30, (5, 5), 7)),
                add(contract_batch(0, 30, (0, 0), 7)),
            ],
            vec![
                Ok(()),
                Ok(()),
                Ok(()),
                Err("already in pool"),
                Err("already in pool"),
            ],
        ),
        // One of the two numbers is enough to be forged.
        (forged_and_correct((5, 0)), vec![Ok(()); 3]),
        (forged_and_correct((0, 5)), vec![Ok(()); 3]),
        // With any plasma left or another ChangesHash it is no correction.
        (
            vec![
                add(contract_batch(0, 30, (5, 5), 7)),
                next(),
                add(contract_batch(0, 30, (6, 6), 7)),
                add(contract_batch(0, 30, (0, 5), 7)),
                add(contract_batch(0, 30, (5, 0), 7)),
                add(contract_batch(0, 30, (0, 0), 8)),
            ],
            vec![
                Ok(()),
                Ok(()),
                Err("already in pool"),
                Err("already in pool"),
                Err("already in pool"),
                Err("already in pool"),
            ],
        ),
        // Nor is it one on a user's account.
        (
            vec![user((5, 5)), user((0, 0)), user((5, 5))],
            vec![Ok(()), Err("already in pool"), Err("already in pool")],
        ),
        // Forced, every copy takes the pending one's place.
        (
            vec![
                add(contract_batch(0, 30, (0, 0), 7)),
                next(),
                force(contract_batch(0, 30, (5, 5), 7)),
                add(contract_batch(0, 30, (0, 0), 7)),
            ],
            vec![Ok(()); 4],
        ),
    ]
}

/// Batches of an embedded contract, each on the confirmed frontier or on one of the earlier ones. A
/// hash stands for one height, length, spend and acknowledgement, as a real one does.
fn random_embedded_actions(rng: &mut WyRand, stable_h: u64) -> Vec<PAction> {
    let n_acts = rng.range_u64(4, 9);
    let mut tips = vec![stable_h];
    (0..n_acts)
        .map(|_| {
            if rng.range_u64(0, 7) == 0 {
                return PAction::Pop;
            }
            let prev_h = tips[rng.range_u64(0, tips.len() as u64 - 1) as usize];
            let (len, variant) = (rng.range_u64(1, 2), rng.range_u64(1, 2));
            tips.push(prev_h + len);
            let id = 20 * prev_h + 10 * (len - 1) + 2 * variant;
            let mut blocks = Vec::new();
            if len == 2 {
                let send = PBlock::new(prev_h + 1, id, 0, 0, 5 * variant, id, variant);
                blocks.push(send.with_changes_hash(0));
            }
            let (total, base) = (10 * rng.range_u64(0, 1), 10 * rng.range_u64(0, 1));
            let receive = PBlock::new(prev_h + len, id + 1, total, base, 0, id, variant);
            blocks.push(receive.with_changes_hash(rng.range_u64(0, 2)));
            PAction::Insert {
                batch: PBatch {
                    batch_id: id,
                    prev_h,
                    blocks,
                },
                force: rng.range_u64(0, 3) == 0,
            }
        })
        .collect()
}

#[test]
fn bend_pool_recency_pool_replacement_batch_and_force_add_parity() {
    // Direct `AccountPool::higher_priority` unit parity on ratio & `<` hash tie-break.
    {
        let stable = MockStable::new();
        let pool = AccountPool::new(stable);
        let mk = |h: u64, tp: u64, bp: u64| AccountBlock {
            hash: nat_hash(h),
            total_plasma: tp,
            base_plasma: bp,
            ..Default::default()
        };
        assert!(pool
            .higher_priority(&mk(10, 30, 10), &mk(5, 20, 10))
            .is_ok());
        assert!(pool
            .higher_priority(&mk(5, 20, 10), &mk(10, 30, 10))
            .is_err());
        assert!(pool
            .higher_priority(&mk(5, 20, 10), &mk(10, 20, 10))
            .is_ok());
        assert!(pool
            .higher_priority(&mk(10, 20, 10), &mk(10, 20, 10))
            .is_err());
        assert!(pool
            .higher_priority(&mk(15, 20, 10), &mk(10, 20, 10))
            .is_err());
    }

    let mut scenarios: Vec<(u64, u64, Vec<PAction>)> = vec![
        // 1. Same-height replacement: equal plasma ratio `<` hash wins, `>` hash refused.
        (
            0,
            100,
            vec![
                PAction::Insert {
                    batch: PBatch {
                        batch_id: 1,
                        prev_h: 0,
                        blocks: vec![PBlock::new(1, 50, 20, 10, 30, 1, 2)],
                    },
                    force: false,
                },
                // Larger hash at equal ratio -> refused (keeps spend=30, bal=70).
                PAction::Insert {
                    batch: PBatch {
                        batch_id: 2,
                        prev_h: 0,
                        blocks: vec![PBlock::new(1, 60, 20, 10, 40, 2, 2)],
                    },
                    force: false,
                },
                // Smaller hash at equal ratio -> replaces (spend=45, bal=55).
                PAction::Insert {
                    batch: PBatch {
                        batch_id: 3,
                        prev_h: 0,
                        blocks: vec![PBlock::new(1, 40, 20, 10, 45, 3, 2)],
                    },
                    force: false,
                },
            ],
        ),
        // 2. N35: Multi-block ContractReceive+descendant fork-point competition:
        //    Incoming batch compares `Batch.head` (highest height) vs existing `Batch.first` (prev_h + 1).
        (
            0,
            100,
            vec![
                // Existing 2-block batch at h=1..=2: first(h=1) has ratio 10/10, head(h=2) has ratio 99/10.
                PAction::Insert {
                    batch: PBatch {
                        batch_id: 1,
                        prev_h: 0,
                        blocks: vec![
                            PBlock::new(1, 50, 10, 10, 15, 1, 2),
                            PBlock::new(2, 51, 99, 10, 20, 1, 2),
                        ],
                    },
                    force: false,
                },
                // Incoming 2-block batch at h=1..=2: first(h=1) has low ratio 1/10, head(h=2) has ratio 25/10 > 10/10!
                // Because Go compares `Batch.head(cand)` (25/10) vs `Batch.first(comp)` (10/10), it REPLACES!
                PAction::Insert {
                    batch: PBatch {
                        batch_id: 2,
                        prev_h: 0,
                        blocks: vec![
                            PBlock::new(1, 90, 1, 10, 10, 2, 2),
                            PBlock::new(2, 91, 25, 10, 12, 2, 2),
                        ],
                    },
                    force: false,
                },
            ],
        ),
        // 3. Atomic ContractReceive+descendant pop removes ALL blocks of top batch atomically.
        (
            1,
            100,
            vec![
                PAction::Insert {
                    batch: PBatch {
                        batch_id: 1,
                        prev_h: 1,
                        blocks: vec![PBlock::new(2, 20, 10, 10, 15, 1, 2)],
                    },
                    force: false,
                },
                PAction::Insert {
                    batch: PBatch {
                        batch_id: 2,
                        prev_h: 2,
                        blocks: vec![
                            PBlock::new(3, 30, 10, 10, 10, 2, 2),
                            PBlock::new(4, 31, 10, 10, 25, 2, 2),
                        ],
                    },
                    force: false,
                },
                PAction::Pop,
            ],
        ),
        // 4. B3: `force_add` on chain A(h=1) <- B(h=2) <- C(h=3..=4):
        //    (a) identical bytes on B -> no-op preserving C;
        //    (b) byte-different (`sig_tag=99`) same-id on B -> replaces B AND keeps multi-block C!
        (
            0,
            100,
            vec![
                PAction::Insert {
                    batch: PBatch {
                        batch_id: 1,
                        prev_h: 0,
                        blocks: vec![PBlock::new(1, 10, 10, 10, 10, 1, 2)],
                    },
                    force: false,
                },
                PAction::Insert {
                    batch: PBatch {
                        batch_id: 2,
                        prev_h: 1,
                        blocks: vec![PBlock::new(2, 20, 10, 10, 15, 2, 2)],
                    },
                    force: false,
                },
                PAction::Insert {
                    batch: PBatch {
                        batch_id: 3,
                        prev_h: 2,
                        blocks: vec![
                            PBlock::new(3, 30, 10, 10, 12, 3, 2),
                            PBlock::new(4, 31, 10, 10, 8, 3, 2),
                        ],
                    },
                    force: false,
                },
                // Identical force_add on B -> keeps C.
                PAction::Insert {
                    batch: PBatch {
                        batch_id: 2,
                        prev_h: 1,
                        blocks: vec![PBlock::new(2, 20, 10, 10, 15, 2, 2)],
                    },
                    force: true,
                },
                // Byte-different same-id force_add on B (`sig_tag=99`) -> replaces B, keeps C!
                PAction::Insert {
                    batch: PBatch {
                        batch_id: 2,
                        prev_h: 1,
                        blocks: vec![PBlock::new(2, 20, 10, 10, 15, 2, 2).with_sig(99)],
                    },
                    force: true,
                },
            ],
        ),
        // 5. Rebase: confirms Batch 1 (h=1), preserves Batch 2 (h=2..=3, ack=5 <= 8),
        //    evicts Batch 3 (h=4, ack=12 > 8) atomically.
        (
            0,
            100,
            vec![
                PAction::Insert {
                    batch: PBatch {
                        batch_id: 1,
                        prev_h: 0,
                        blocks: vec![PBlock::new(1, 11, 10, 10, 25, 1, 4)],
                    },
                    force: false,
                },
                PAction::Insert {
                    batch: PBatch {
                        batch_id: 2,
                        prev_h: 1,
                        blocks: vec![
                            PBlock::new(2, 21, 10, 10, 10, 2, 5),
                            PBlock::new(3, 22, 10, 10, 20, 2, 5),
                        ],
                    },
                    force: false,
                },
                PAction::Insert {
                    batch: PBatch {
                        batch_id: 3,
                        prev_h: 3,
                        blocks: vec![PBlock::new(4, 31, 10, 10, 15, 3, 12)],
                    },
                    force: false,
                },
                PAction::Rebase {
                    new_stable_h: 1,
                    new_stable_bal: 75,
                    mom_frontier_h: 8,
                },
            ],
        ),
        // 6. Partial-batch split rebase (new_stable_h lands inside Batch 2 h=2..=3) drops
        //    Batch 2 atomically (zero partial-batch survival).
        (
            0,
            100,
            vec![
                PAction::Insert {
                    batch: PBatch {
                        batch_id: 1,
                        prev_h: 0,
                        blocks: vec![PBlock::new(1, 11, 10, 10, 20, 1, 3)],
                    },
                    force: false,
                },
                PAction::Insert {
                    batch: PBatch {
                        batch_id: 2,
                        prev_h: 1,
                        blocks: vec![
                            PBlock::new(2, 21, 10, 10, 10, 2, 3),
                            PBlock::new(3, 22, 10, 10, 15, 2, 3),
                        ],
                    },
                    force: false,
                },
                PAction::Rebase {
                    new_stable_h: 2,
                    new_stable_bal: 70,
                    mom_frontier_h: 10,
                },
            ],
        ),
        // 7. Overspend refusal + below-stable refusal preserve pool state cleanly.
        (
            2,
            50,
            vec![
                PAction::Insert {
                    batch: PBatch {
                        batch_id: 1,
                        prev_h: 2,
                        blocks: vec![PBlock::new(3, 31, 10, 10, 40, 1, 2)],
                    },
                    force: false,
                },
                // Exceeds remaining 10 -> refused.
                PAction::Insert {
                    batch: PBatch {
                        batch_id: 2,
                        prev_h: 3,
                        blocks: vec![PBlock::new(4, 41, 10, 10, 11, 2, 2)],
                    },
                    force: false,
                },
                // Below stable_h=2 -> refused.
                PAction::Insert {
                    batch: PBatch {
                        batch_id: 3,
                        prev_h: 1,
                        blocks: vec![PBlock::new(2, 21, 99, 1, 5, 3, 2)],
                    },
                    force: true,
                },
                // Exact remaining 10 -> accepted.
                PAction::Insert {
                    batch: PBatch {
                        batch_id: 4,
                        prev_h: 3,
                        blocks: vec![PBlock::new(4, 42, 10, 10, 10, 4, 2)],
                    },
                    force: false,
                },
            ],
        ),
        // 8. B1 duplicate pending-descendant no-op (`base(1)`, batch `[d2(2), H3(3)]`, `tip(4)`):
        //    a copy of pending descendant `d2` (distinct `batch_id`, same wire bytes) is refused if it
        //    is not forced and a clean no-op if it is. Both leave all 4 blocks & 3 batches intact!
        (
            0,
            100,
            vec![
                PAction::Insert {
                    batch: PBatch {
                        batch_id: 1,
                        prev_h: 0,
                        blocks: vec![PBlock::new(1, 10, 10, 10, 10, 1, 2)],
                    },
                    force: false,
                },
                PAction::Insert {
                    batch: PBatch {
                        batch_id: 2,
                        prev_h: 1,
                        blocks: vec![
                            PBlock::new(2, 20, 10, 10, 10, 2, 2),
                            PBlock::new(3, 30, 10, 10, 10, 2, 2),
                        ],
                    },
                    force: false,
                },
                PAction::Insert {
                    batch: PBatch {
                        batch_id: 3,
                        prev_h: 3,
                        blocks: vec![PBlock::new(4, 40, 10, 10, 10, 3, 2)],
                    },
                    force: false,
                },
                // Non-forced duplicate of pending descendant `d2` -> refused!
                PAction::Insert {
                    batch: PBatch {
                        batch_id: 4,
                        prev_h: 1,
                        blocks: vec![PBlock::new(2, 20, 10, 10, 10, 4, 2)],
                    },
                    force: false,
                },
                // Forced duplicate of pending descendant `d2` (identical wire bytes) -> clean no-op!
                PAction::Insert {
                    batch: PBatch {
                        batch_id: 5,
                        prev_h: 1,
                        blocks: vec![PBlock::new(2, 20, 10, 10, 10, 5, 2)],
                    },
                    force: true,
                },
            ],
        ),
    ];

    // 16 deterministic randomized traces mixing fast-forward, multi-block, replacement, force_add, pop.
    let mut rng = WyRand::from_seed(0x0B3D_0002_C4A1_1001);
    for _ in 0..16 {
        let stable_h = rng.range_u64(0, 2);
        let stable_bal = rng.range_u64(40, 120);
        let n_acts = rng.range_u64(3, 7) as usize;
        let mut acts = Vec::with_capacity(n_acts);
        let mut next_bid = 1u64;
        for _ in 0..n_acts {
            match rng.range_u64(0, 5) {
                0 => acts.push(PAction::Pop),
                _ => {
                    let prev_h = rng.range_u64(stable_h, stable_h + 3);
                    let len = rng.range_u64(1, 2);
                    let bid = next_bid;
                    next_bid += 1;
                    let mut blks = Vec::with_capacity(len as usize);
                    for i in 0..len {
                        blks.push(
                            PBlock::new(
                                prev_h + 1 + i,
                                rng.range_u64(1, 25),
                                rng.range_u64(1, 5) * 10,
                                10,
                                rng.range_u64(5, 35),
                                bid,
                                rng.range_u64(1, 6),
                            )
                            .with_sig(rng.range_u64(1, 3)),
                        );
                    }
                    acts.push(PAction::Insert {
                        batch: PBatch {
                            batch_id: bid,
                            prev_h,
                            blocks: blks,
                        },
                        force: rng.range_u64(0, 3) == 0,
                    });
                }
            }
        }
        scenarios.push((stable_h, stable_bal, acts));
    }

    let embedded = embedded_scenarios();
    let first_embedded = scenarios.len();
    scenarios.extend(embedded.iter().map(|(acts, _)| (0, 100, acts.clone())));
    for _ in 0..24 {
        let stable_h = rng.range_u64(0, 2);
        let acts = random_embedded_actions(&mut rng, stable_h);
        scenarios.push((stable_h, 100, acts));
    }

    let bend_queries: Vec<String> = scenarios
        .iter()
        .map(|(sh, sb, acts)| {
            let act_strs: Vec<String> = acts.iter().map(PAction::to_bend).collect();
            format!("M.QPool{{{}n, {}n, {}}}", sh, sb, bend_list(&act_strs))
        })
        .collect();

    let bend_lines = run_pool_recency_queries("qpool", &[bend_queries]);
    let bend_parts: Vec<&str> = bend_lines[0].split(" | ").collect();
    assert_eq!(bend_parts.len(), scenarios.len());

    for (idx, ((sh, sb, acts), &bend_trace)) in scenarios.iter().zip(bend_parts.iter()).enumerate()
    {
        let (rust_trace, inserts) = eval_pool_rust(*sh, *sb, acts);
        assert_eq!(
            rust_trace, bend_trace,
            "QPool mismatch at scenario #{idx}: stable_h={sh} stable_bal={sb} acts={acts:#?}"
        );
        if idx == 7 {
            assert_eq!(
                rust_trace, "pool h 4 bal 60 spend 40 cnt 4 batches 3 inserts ok ok ok refused ok",
                "duplicate pending-descendant scenario must preserve all 4 blocks & 3 batches"
            );
        }
        // The model has one refusal, so its reason is compared here.
        if let Some((_, expected)) = idx
            .checked_sub(first_embedded)
            .and_then(|i| embedded.get(i))
        {
            assert_eq!(&inserts, expected, "scenario #{idx}: acts={acts:#?}");
        }
    }
}

// ============================================================================
// 2. QAck: AcknowledgementRequirement Spork-Set + Delayed Activation + Filter
// ============================================================================

#[derive(Clone)]
struct SporkCfg {
    id: u64,
    activated: bool,
    enforcement_h: u64,
    cache_active_h: u64,
}

impl SporkCfg {
    fn to_bend(&self) -> String {
        format!(
            "M.SporkRec{{{}n, {}, {}n, {}n}}",
            self.id,
            bend_bool(self.activated),
            self.enforcement_h,
            self.cache_active_h
        )
    }
}

#[derive(Clone)]
struct AckCfg {
    parent_hash: u64,
    parent_h: u64,
    dp_spork_id: u64,
    sporks: Vec<SporkCfg>,
    chain: Vec<(u64, u64)>,
}

impl AckCfg {
    fn to_bend(&self) -> String {
        let ss: Vec<String> = self.sporks.iter().map(SporkCfg::to_bend).collect();
        let cs: Vec<String> = self
            .chain
            .iter()
            .map(|(h, hash)| format!("M.CanonEntry{{{}n, {}n}}", h, hash))
            .collect();
        format!(
            "M.AckConfig{{M.HashHeight{{{}n, {}n}}, {}n, {}, {}}}",
            self.parent_hash,
            self.parent_h,
            self.dp_spork_id,
            bend_list(&ss),
            bend_list(&cs)
        )
    }
}

#[derive(Clone)]
struct FBlock {
    addr: u64,
    height: u64,
    is_embedded: bool,
    ack_hash: u64,
    ack_h: u64,
}

impl FBlock {
    fn to_bend(&self) -> String {
        format!(
            "M.FilterBlock{{{}n, {}n, {}, M.HashHeight{{{}n, {}n}}}}",
            self.addr,
            self.height,
            bend_bool(self.is_embedded),
            self.ack_hash,
            self.ack_h
        )
    }
}

fn eval_ack_rust(cfg: &AckCfg, blocks: &[FBlock], use_redb: bool) -> String {
    let dir = ScratchDir::new("zenon_chain_bend_qack").expect("create scratch dir");
    let mut store = if use_redb {
        VersionedStore::open_redb(dir.path(), StoreConfig::default()).expect("open redb store")
    } else {
        VersionedStore::open_mem(dir.path(), StoreConfig::default()).expect("open mem store")
    };

    let chain_map: HashMap<u64, Hash> = cfg
        .chain
        .iter()
        .map(|&(h, hash)| (h, nat_hash(hash)))
        .collect();

    // Populate real `TableId::ChainCache` through `CacheExtractor` + `VersionedStore::commit_momentum`
    // for heights `1..=cfg.parent_h`, recording each activated spork at its exact `cache_active_h`.
    for h in 1..=cfg.parent_h {
        let m_hash = if h == cfg.parent_h {
            nat_hash(cfg.parent_hash)
        } else {
            chain_map
                .get(&h)
                .copied()
                .unwrap_or_else(|| nat_hash(500_000 + h))
        };
        let id = HashHeight::new(m_hash, h);

        let mut nom_patch = Patch::new();
        let mut direct_zero_cache_patch = Patch::new();
        for s in &cfg.sporks {
            if !s.activated {
                continue;
            }
            let spork = Spork {
                id: nat_hash(s.id),
                name: format!("spork-{}", s.id).into(),
                description: "bend-qack".into(),
                activated: true,
                enforcement_height: s.enforcement_h,
            };
            if s.cache_active_h == h {
                let mut nom_key = Vec::new();
                nom_key.extend_from_slice(ACCOUNT_STORE_PREFIX);
                nom_key.extend_from_slice(SPORK_CONTRACT.as_bytes());
                nom_key.extend_from_slice(STORAGE_KEY_PREFIX);
                nom_key.extend_from_slice(&spork.key());
                nom_patch.put(&nom_key, &spork.data());
            } else if h == 1 && s.cache_active_h == 0 {
                // Record a pre-height-1 (`0`) spork entry directly into `TableId::ChainCache`.
                let mut ck = Vec::with_capacity(2 + 32 + 8);
                ck.push(SPORK_CACHE_KEY_PREFIX[0]);
                ck.push(0);
                ck.extend_from_slice(spork.id.as_bytes());
                ck.extend_from_slice(&0u64.to_be_bytes());
                direct_zero_cache_patch.put(&ck, &spork.data());
            }
        }

        let mut cache_patch = if nom_patch.is_empty() {
            Patch::new()
        } else {
            let fv = store.frontier_view();
            let base_id = fv.frontier();
            let cs = new_cache_store(base_id, fv).expect("open base cache store");
            let mut ext = CacheExtractor::from_reader(&*cs, h);
            ext.extract_patch(&nom_patch).expect("extract spork patch");
            ext.patch
        };
        for (k, opt_v) in direct_zero_cache_patch.iter() {
            if let Some(v) = opt_v {
                cache_patch.put(k, v);
            }
        }
        cache_patch.put(FRONTIER_IDENTIFIER_KEY, &id.serialize());

        let m = Momentum {
            height: h,
            hash: m_hash,
            ..Default::default()
        };
        let m_bytes = m.serialize().expect("serialize momentum");
        store
            .stage_momentum(MomentumCommitInput {
                identifier: id,
                momentum_proto: m_bytes,
                nom_patch: Patch::new(),
                chain_cache_patch: cache_patch,
                consensus_ops: Vec::new(),
                meta_ops: Vec::new(),
            })
            .expect("stage momentum");
        store.drain().expect("drain momentum");
    }

    let chain_cache = new_chain_cache(store.shared_frontier_view());
    let cache_at = chain_cache.cache_store_at();

    let sporks_list: Vec<Spork> = cfg
        .sporks
        .iter()
        .map(|s| Spork {
            id: nat_hash(s.id),
            name: format!("spork-{}", s.id).into(),
            description: "bend-qack".into(),
            activated: s.activated,
            enforcement_height: s.enforcement_h,
        })
        .collect();

    let mom_by_height: MomentumByHeightFn = Box::new(move |h| {
        Ok(chain_map.get(&h).copied().map(|hash| Momentum {
            height: h,
            hash,
            ..Default::default()
        }))
    });

    let parent_id = HashHeight::new(nat_hash(cfg.parent_hash), cfg.parent_h);
    let mut req = AcknowledgementRequirement::build(
        parent_id,
        || Ok(sporks_list),
        mom_by_height,
        Some(cache_at),
        nat_hash(cfg.dp_spork_id),
    )
    .expect("build acknowledgement requirement");

    let mut addr_to_nat: HashMap<Address, u64> = HashMap::new();
    let mut rust_blocks: Vec<AccountBlock> = Vec::with_capacity(blocks.len());
    for fb in blocks {
        let addr = if fb.is_embedded {
            embedded_addr(fb.addr)
        } else {
            user_addr(fb.addr)
        };
        addr_to_nat.insert(addr, fb.addr);
        rust_blocks.push(AccountBlock {
            version: 1,
            chain_identifier: 1,
            block_type: BLOCK_TYPE_USER_SEND,
            address: addr,
            height: fb.height,
            momentum_acknowledged: HashHeight::new(nat_hash(fb.ack_hash), fb.ack_h),
            ..Default::default()
        });
    }

    let mut out = String::from("ack checks");
    for blk in &rust_blocks {
        let tag = match check_opt_requirement(req.as_mut(), blk) {
            Ok(()) => "ok",
            Err(err) => {
                let root = match &err {
                    ChainError::Shared(inner) => inner.as_ref(),
                    other => other,
                };
                match root {
                    ChainError::MomentumAcknowledgedNotCanonical(_) => "noncanon",
                    ChainError::StaleMomentumAcknowledged(_) => "stale",
                    other => panic!("unexpected acknowledgement error: {other}"),
                }
            }
        };
        out.push(' ');
        out.push_str(tag);
    }

    let kept = filter_opt_requirement(
        req.as_mut(),
        &rust_blocks,
        None::<fn(&AccountBlock, &ChainError)>,
    );
    out.push_str(" kept");
    for blk in &kept {
        let nat = addr_to_nat[&blk.address];
        out.push_str(&format!(" {nat}:{}", blk.height));
    }

    store.stop().expect("stop versioned store");
    out
}

#[test]
fn bend_pool_recency_acknowledgement_spork_set_parity() {
    let base_chain =
        |max_h: u64| -> Vec<(u64, u64)> { (1..=max_h).map(|h| (h, 100 + h)).collect() };

    let scenarios: Vec<(AckCfg, Vec<FBlock>, bool)> = vec![
        // 1. Pre-spork / genesis (parent_h == 1): rule inactive -> all blocks accepted.
        (
            AckCfg {
                parent_hash: 101,
                parent_h: 1,
                dp_spork_id: 1,
                sporks: vec![SporkCfg {
                    id: 1,
                    activated: true,
                    enforcement_h: 1,
                    cache_active_h: 1,
                }],
                chain: base_chain(1),
            },
            vec![
                FBlock {
                    addr: 1,
                    height: 1,
                    is_embedded: false,
                    ack_hash: 999,
                    ack_h: 1,
                },
                FBlock {
                    addr: 2,
                    height: 1,
                    is_embedded: true,
                    ack_hash: 999,
                    ack_h: 99,
                },
            ],
            false,
        ),
        // 2. DP not activated at parent -> rule inactive -> all blocks accepted.
        (
            AckCfg {
                parent_hash: 110,
                parent_h: 10,
                dp_spork_id: 1,
                sporks: vec![SporkCfg {
                    id: 1,
                    activated: false,
                    enforcement_h: 2,
                    cache_active_h: 2,
                }],
                chain: base_chain(10),
            },
            vec![FBlock {
                addr: 1,
                height: 1,
                is_embedded: false,
                ack_hash: 999,
                ack_h: 1,
            }],
            false,
        ),
        // 3. B5 height-1 cache rule + canonical/above-parent/embedded/parent fast-path:
        //    DP enforced at height 1, cache_active_h=1, parent_h=10:
        //    - ack_h=1 -> STALE (height-1 cache rule!)
        //    - ack_h=2 -> OK (NO max_age bound — even 8 momentums old is accepted!)
        //    - ack_h=10 (parent) -> OK (fast path)
        //    - ack_h=11 (above parent) -> noncanon
        //    - ack_h=5 wrong hash -> noncanon
        //    - embedded block with bogus ack -> OK (unconditionally exempt)
        (
            AckCfg {
                parent_hash: 110,
                parent_h: 10,
                dp_spork_id: 1,
                sporks: vec![SporkCfg {
                    id: 1,
                    activated: true,
                    enforcement_h: 1,
                    cache_active_h: 1,
                }],
                chain: base_chain(10),
            },
            vec![
                FBlock {
                    addr: 1,
                    height: 1,
                    is_embedded: false,
                    ack_hash: 102,
                    ack_h: 2,
                },
                FBlock {
                    addr: 1,
                    height: 2,
                    is_embedded: false,
                    ack_hash: 101,
                    ack_h: 1,
                },
                FBlock {
                    addr: 1,
                    height: 3,
                    is_embedded: false,
                    ack_hash: 110,
                    ack_h: 10,
                },
                FBlock {
                    addr: 2,
                    height: 1,
                    is_embedded: false,
                    ack_hash: 111,
                    ack_h: 11,
                },
                FBlock {
                    addr: 3,
                    height: 1,
                    is_embedded: false,
                    ack_hash: 777,
                    ack_h: 5,
                },
                FBlock {
                    addr: 4,
                    height: 1,
                    is_embedded: true,
                    ack_hash: 999,
                    ack_h: 1,
                },
            ],
            false,
        ),
        // 4. B2 delayed activation (`enforcement_h=8, cache_active_h=12`) on real RedbEngine!
        //    - ack_h=7  -> stale (before enforcement)
        //    - ack_h=10 -> stale (after enforcement 8, BEFORE cache_active_h 12!)
        //    - ack_h=12 -> ok (at cache_active_h 12!)
        //    - ack_h=15 -> ok (parent fast-path)
        //    Plus prefix-cut filter: account 10 fails at h=2 (ack=10), so h=1 kept, h=2 & h=3 dropped;
        //    account 11 succeeds on h=1 (ack=12) and h=2 (ack=15), both kept!
        (
            AckCfg {
                parent_hash: 115,
                parent_h: 15,
                dp_spork_id: 1,
                sporks: vec![
                    SporkCfg {
                        id: 1,
                        activated: true,
                        enforcement_h: 3,
                        cache_active_h: 3,
                    },
                    SporkCfg {
                        id: 2,
                        activated: true,
                        enforcement_h: 8,
                        cache_active_h: 12,
                    },
                    // Future spork (enforcement_h=20 > parent_h=15) MUST NOT block!
                    SporkCfg {
                        id: 3,
                        activated: true,
                        enforcement_h: 20,
                        cache_active_h: 20,
                    },
                ],
                chain: base_chain(15),
            },
            vec![
                FBlock {
                    addr: 10,
                    height: 1,
                    is_embedded: false,
                    ack_hash: 112,
                    ack_h: 12,
                },
                FBlock {
                    addr: 10,
                    height: 2,
                    is_embedded: false,
                    ack_hash: 110,
                    ack_h: 10,
                },
                FBlock {
                    addr: 10,
                    height: 3,
                    is_embedded: false,
                    ack_hash: 115,
                    ack_h: 15,
                },
                FBlock {
                    addr: 11,
                    height: 1,
                    is_embedded: false,
                    ack_hash: 112,
                    ack_h: 12,
                },
                FBlock {
                    addr: 11,
                    height: 2,
                    is_embedded: false,
                    ack_hash: 115,
                    ack_h: 15,
                },
                FBlock {
                    addr: 12,
                    height: 1,
                    is_embedded: false,
                    ack_hash: 107,
                    ack_h: 7,
                },
            ],
            true,
        ),
        // 5. Out-of-order prefix-cut filter: account 1 has h=4 (ok), h=3 (stale), h=2 (ok), h=1 (ok)
        //    -> cut at lowest failing height (3), so keeps h=2 and h=1 in original order, drops h=4 and h=3!
        (
            AckCfg {
                parent_hash: 110,
                parent_h: 10,
                dp_spork_id: 1,
                sporks: vec![SporkCfg {
                    id: 1,
                    activated: true,
                    enforcement_h: 5,
                    cache_active_h: 5,
                }],
                chain: base_chain(10),
            },
            vec![
                FBlock {
                    addr: 1,
                    height: 4,
                    is_embedded: false,
                    ack_hash: 110,
                    ack_h: 10,
                },
                FBlock {
                    addr: 1,
                    height: 3,
                    is_embedded: false,
                    ack_hash: 104,
                    ack_h: 4,
                },
                FBlock {
                    addr: 1,
                    height: 2,
                    is_embedded: false,
                    ack_hash: 105,
                    ack_h: 5,
                },
                FBlock {
                    addr: 1,
                    height: 1,
                    is_embedded: false,
                    ack_hash: 106,
                    ack_h: 6,
                },
                FBlock {
                    addr: 2,
                    height: 1,
                    is_embedded: true,
                    ack_hash: 101,
                    ack_h: 1,
                },
            ],
            false,
        ),
    ];

    let bend_queries: Vec<String> = scenarios
        .iter()
        .map(|(cfg, blks, _)| {
            let bs: Vec<String> = blks.iter().map(FBlock::to_bend).collect();
            format!("M.QAck{{{}, {}}}", cfg.to_bend(), bend_list(&bs))
        })
        .collect();

    let bend_lines = run_pool_recency_queries("qack", &[bend_queries]);
    let bend_parts: Vec<&str> = bend_lines[0].split(" | ").collect();
    assert_eq!(bend_parts.len(), scenarios.len());

    for (idx, ((cfg, blks, use_redb), &bend_trace)) in
        scenarios.iter().zip(bend_parts.iter()).enumerate()
    {
        let rust_trace = eval_ack_rust(cfg, blks, *use_redb);
        assert_eq!(rust_trace, bend_trace, "QAck mismatch at scenario #{idx}");
    }
}

// ============================================================================
// 3. QIbd: IBD Fast-Path (`uncommitted_count == 0`) & `StableAccountView`
// ============================================================================

#[derive(Clone)]
struct StableAcctCfg {
    addr: u64,
    height: u64,
    hash: u64,
    bal: u64,
}

impl StableAcctCfg {
    fn to_bend(&self) -> String {
        format!(
            "M.StableAcct{{{}n, {}n, {}n, {}n}}",
            self.addr, self.height, self.hash, self.bal
        )
    }
}

#[derive(Clone)]
struct MgrCfg {
    addr: u64,
    stable_h: u64,
    stable_bal: u64,
    /// Stored oldest-to-newest in Rust; reversed when emitted as Bend's newest-first stack.
    batches_asc: Vec<PBatch>,
}

impl MgrCfg {
    fn block_count(&self) -> usize {
        self.batches_asc.iter().map(|b| b.blocks.len()).sum()
    }

    fn to_bend(&self) -> String {
        let bs_desc: Vec<String> = self.batches_asc.iter().rev().map(PBatch::to_bend).collect();
        format!(
            "M.AcctMgrEntry{{{}n, M.AcctPool{{{}n, {}n, {}}}}}",
            self.addr,
            self.stable_h,
            self.stable_bal,
            bend_list(&bs_desc)
        )
    }
}

#[derive(Clone)]
struct MomUpdateCfg {
    addr: u64,
    new_h: u64,
    new_hash: u64,
    new_bal: u64,
    batch: PBatch,
}

impl MomUpdateCfg {
    fn to_bend(&self) -> String {
        format!(
            "M.MomUpdate{{{}n, {}n, {}n, {}n, {}}}",
            self.addr,
            self.new_h,
            self.new_hash,
            self.new_bal,
            self.batch.to_bend()
        )
    }
}

#[derive(Clone)]
struct IbdScenario {
    stable: Vec<StableAcctCfg>,
    managers: Vec<MgrCfg>,
    mom_frontier_h: u64,
    updates: Vec<MomUpdateCfg>,
    mom_h: u64,
    ok: bool,
    query_addrs: Vec<u64>,
}

impl IbdScenario {
    fn uncommitted_count(&self) -> usize {
        self.managers.iter().map(MgrCfg::block_count).sum()
    }

    fn to_bend(&self) -> String {
        let st: Vec<String> = self.stable.iter().map(StableAcctCfg::to_bend).collect();
        let ms: Vec<String> = self.managers.iter().map(MgrCfg::to_bend).collect();
        let ups: Vec<String> = self.updates.iter().map(MomUpdateCfg::to_bend).collect();
        let qs: Vec<String> = self.query_addrs.iter().map(|a| format!("{a}n")).collect();
        format!(
            "M.QIbd{{M.PoolSystem{{{}, {}, {}n, {}n}}, {}, {}n, {}, {}}}",
            bend_list(&st),
            bend_list(&ms),
            self.uncommitted_count(),
            self.mom_frontier_h,
            bend_list(&ups),
            self.mom_h,
            bend_bool(self.ok),
            bend_list(&qs)
        )
    }
}

fn init_ibd_pool(sc: &IbdScenario, insert_mu: &Mutex<()>) -> (Arc<MockStable>, Arc<AccountPool>) {
    let stable = MockStable::new();
    for sa in &sc.stable {
        stable.set_account_state(user_addr(sa.addr), sa.height, nat_hash(sa.hash), sa.bal);
    }
    let pool = AccountPool::new(stable.clone());
    let guard = InsertGuard::acquire(insert_mu, "bend-qibd-init");
    for mgr in &sc.managers {
        let addr = user_addr(mgr.addr);
        for batch in &mgr.batches_asc {
            insert_batch_into_pool(&pool, &guard, addr, batch, false).expect("pending batch");
        }
    }
    assert_eq!(pool.uncommitted_count(), sc.uncommitted_count());
    (stable, pool)
}

fn apply_stable_updates(stable: &MockStable, updates: &[MomUpdateCfg], pool: &AccountPool) {
    for u in updates {
        let addr = user_addr(u.addr);
        let frontier_store = pool.get_frontier_account_store(addr);
        let prev_hash = if u.batch.prev_h == 0 {
            Hash::ZERO
        } else {
            frontier_store
                .by_height(u.batch.prev_h)
                .expect("by_height")
                .map_or(nat_hash(100_000 + u.batch.prev_h), |b| b.hash)
        };
        let head = build_batch_block(addr, prev_hash, &u.batch);
        let mut all_blocks: Vec<AccountBlock> = head
            .descendant_blocks
            .iter()
            .map(AccountBlock::copy)
            .collect();
        all_blocks.push(head);
        stable.commit_account_tip(addr, &all_blocks, u.new_h, nat_hash(u.new_hash), u.new_bal);
    }
}

fn format_account_views(pool: &AccountPool, query_addrs: &[u64]) -> Vec<String> {
    let mgrs_before = pool.pooled_address_count();
    let mut views = Vec::with_capacity(query_addrs.len());
    for &addr_nat in query_addrs {
        let addr = user_addr(addr_nat);
        let store = pool.get_frontier_account_store(addr);
        let id = store.identifier().expect("view identifier");
        let bal = store
            .get_balance(ZNN_TOKEN_STANDARD)
            .expect("view balance")
            .low_u64();
        let cnt = pool.get_uncommitted_account_blocks_by_address(addr).len();
        if cnt == 0 {
            assert!(
                store.kv().is_stable(),
                "RS-02: read miss for addr {addr_nat} must return StableAccountView"
            );
            views.push(format!("s:{}:{}:{}", id.height, hash_to_nat(id.hash), bal));
        } else {
            assert!(
                store.kv().is_pooled(),
                "addr {addr_nat} with {cnt} uncommitted blocks must return PooledAccountView"
            );
            views.push(format!("p:{}:{}:{}", id.height, bal, cnt));
        }
    }
    // RS-02 zero-allocation read miss invariant: reading never allocates/inserts pool managers.
    assert_eq!(
        pool.pooled_address_count(),
        mgrs_before,
        "RS-02 violated: read queries allocated pool managers"
    );
    views
}

fn eval_ibd_rust(sc: &IbdScenario) -> String {
    let insert_mu = Mutex::with_rank((), lock_rank::L1);

    let (fast_stable, fast_pool) = init_ibd_pool(sc, &insert_mu);
    let (slow_stable, slow_pool) = init_ibd_pool(sc, &insert_mu);

    let detailed = DetailedMomentum {
        momentum: Momentum {
            height: sc.mom_h,
            hash: nat_hash(sc.mom_h),
            ..Default::default()
        },
        account_blocks: Vec::new(),
    };
    let update_addrs: Vec<Address> = sc.updates.iter().map(|u| user_addr(u.addr)).collect();

    // 1. Run FAST path on `fast_pool` (`uncommitted_count == 0` IBD fast-path skips snapshot & force_add).
    if fast_pool.uncommitted_count() == 0 {
        assert_eq!(fast_pool.pooled_address_count(), 0);
        if sc.ok {
            apply_stable_updates(&fast_stable, &sc.updates, &fast_pool);
            fast_pool.insert_momentum(&detailed);
        }
    } else {
        let guard = InsertGuard::acquire(&insert_mu, "bend-qibd-fast-fallback");
        let snap = fast_pool.snapshot_uncommitted(&guard, &update_addrs);
        for u in &sc.updates {
            insert_batch_into_pool(&fast_pool, &guard, user_addr(u.addr), &u.batch, true)
                .expect("batch of the momentum");
        }
        if sc.ok {
            apply_stable_updates(&fast_stable, &sc.updates, &fast_pool);
            drop(guard);
            fast_pool.insert_momentum(&detailed);
        } else {
            fast_pool
                .restore_uncommitted(&guard, Some(snap))
                .expect("restore fast fallback");
        }
    }

    // 2. Run SLOW path on `slow_pool` (always snapshot -> force_add -> commit or restore).
    {
        let guard = InsertGuard::acquire(&insert_mu, "bend-qibd-slow");
        let snap = slow_pool.snapshot_uncommitted(&guard, &update_addrs);
        for u in &sc.updates {
            insert_batch_into_pool(&slow_pool, &guard, user_addr(u.addr), &u.batch, true)
                .expect("batch of the momentum");
        }
        if sc.ok {
            apply_stable_updates(&slow_stable, &sc.updates, &slow_pool);
            drop(guard);
            slow_pool.insert_momentum(&detailed);
        } else {
            slow_pool
                .restore_uncommitted(&guard, Some(snap))
                .expect("restore slow");
        }
    }

    let fast_views = format_account_views(&fast_pool, &sc.query_addrs);
    let slow_views = format_account_views(&slow_pool, &sc.query_addrs);
    let eq =
        fast_pool.uncommitted_count() == slow_pool.uncommitted_count() && fast_views == slow_views;
    assert!(
        eq,
        "IBD fast-path diverged from slow-path!\nfast_unc={} views={fast_views:?}\nslow_unc={} views={slow_views:?}",
        fast_pool.uncommitted_count(),
        slow_pool.uncommitted_count()
    );

    let eq_str = if eq { "True" } else { "False" };
    let mut out = format!(
        "ibd eq {eq_str} unc {} views",
        fast_pool.uncommitted_count()
    );
    for v in &fast_views {
        out.push(' ');
        out.push_str(v);
    }
    out
}

#[test]
fn bend_pool_recency_ibd_fast_path_and_stable_view_parity() {
    let scenarios: Vec<IbdScenario> = vec![
        // 1. IBD fast-path (`uncommitted_count == 0`), commit succeeds (`ok = true`),
        //    updating addr 1 & addr 2 while leaving addr 3 untouched (all read via StableAccountView).
        IbdScenario {
            stable: vec![
                StableAcctCfg {
                    addr: 1,
                    height: 1,
                    hash: 11,
                    bal: 100,
                },
                StableAcctCfg {
                    addr: 2,
                    height: 0,
                    hash: 0,
                    bal: 50,
                },
                StableAcctCfg {
                    addr: 3,
                    height: 2,
                    hash: 32,
                    bal: 75,
                },
            ],
            managers: vec![],
            mom_frontier_h: 5,
            updates: vec![
                MomUpdateCfg {
                    addr: 1,
                    new_h: 2,
                    new_hash: 12,
                    new_bal: 80,
                    batch: PBatch {
                        batch_id: 1,
                        prev_h: 1,
                        blocks: vec![PBlock::new(2, 12, 10, 10, 20, 1, 5)],
                    },
                },
                MomUpdateCfg {
                    addr: 2,
                    new_h: 1,
                    new_hash: 21,
                    new_bal: 40,
                    batch: PBatch {
                        batch_id: 2,
                        prev_h: 0,
                        blocks: vec![PBlock::new(1, 21, 10, 10, 10, 2, 5)],
                    },
                },
            ],
            mom_h: 6,
            ok: true,
            query_addrs: vec![1, 2, 3, 99],
        },
        // 2. IBD fast-path (`uncommitted_count == 0`), commit FAILS (`ok = false`):
        //    fast path skips snapshot/force_add; slow path snapshots, force_adds, restores -> identical!
        IbdScenario {
            stable: vec![
                StableAcctCfg {
                    addr: 1,
                    height: 1,
                    hash: 11,
                    bal: 100,
                },
                StableAcctCfg {
                    addr: 2,
                    height: 0,
                    hash: 0,
                    bal: 60,
                },
            ],
            managers: vec![],
            mom_frontier_h: 5,
            updates: vec![MomUpdateCfg {
                addr: 1,
                new_h: 2,
                new_hash: 12,
                new_bal: 70,
                batch: PBatch {
                    batch_id: 1,
                    prev_h: 1,
                    blocks: vec![PBlock::new(2, 12, 10, 10, 30, 1, 5)],
                },
            }],
            mom_h: 6,
            ok: false,
            query_addrs: vec![1, 2],
        },
        // 3. Non-empty pool (`uncommitted_count > 0`), commit succeeds (`ok = true`):
        //    addr 1 has h=2 confirmed and h=3 remaining pooled; addr 2 stays fully pooled; addr 3 stable.
        IbdScenario {
            stable: vec![
                StableAcctCfg {
                    addr: 1,
                    height: 1,
                    hash: 11,
                    bal: 100,
                },
                StableAcctCfg {
                    addr: 2,
                    height: 1,
                    hash: 21,
                    bal: 80,
                },
                StableAcctCfg {
                    addr: 3,
                    height: 2,
                    hash: 32,
                    bal: 50,
                },
            ],
            managers: vec![
                MgrCfg {
                    addr: 1,
                    stable_h: 1,
                    stable_bal: 100,
                    batches_asc: vec![
                        PBatch {
                            batch_id: 1,
                            prev_h: 1,
                            blocks: vec![PBlock::new(2, 12, 10, 10, 20, 1, 4)],
                        },
                        PBatch {
                            batch_id: 2,
                            prev_h: 2,
                            blocks: vec![PBlock::new(3, 13, 10, 10, 15, 2, 5)],
                        },
                    ],
                },
                MgrCfg {
                    addr: 2,
                    stable_h: 1,
                    stable_bal: 80,
                    batches_asc: vec![PBatch {
                        batch_id: 3,
                        prev_h: 1,
                        blocks: vec![
                            PBlock::new(2, 22, 10, 10, 10, 3, 5),
                            PBlock::new(3, 23, 10, 10, 10, 3, 5),
                        ],
                    }],
                },
            ],
            mom_frontier_h: 5,
            updates: vec![MomUpdateCfg {
                addr: 1,
                new_h: 2,
                new_hash: 12,
                new_bal: 80,
                batch: PBatch {
                    batch_id: 1,
                    prev_h: 1,
                    blocks: vec![PBlock::new(2, 12, 10, 10, 20, 1, 4)],
                },
            }],
            mom_h: 6,
            ok: true,
            query_addrs: vec![1, 2, 3],
        },
        // 4. Non-empty pool (`uncommitted_count > 0`), commit FAILS (`ok = false`):
        //    failed momentum rolls back `force_add` via `restore_uncommitted`, preserving prior pending blocks!
        IbdScenario {
            stable: vec![StableAcctCfg {
                addr: 1,
                height: 1,
                hash: 11,
                bal: 100,
            }],
            managers: vec![MgrCfg {
                addr: 1,
                stable_h: 1,
                stable_bal: 100,
                batches_asc: vec![PBatch {
                    batch_id: 1,
                    prev_h: 1,
                    blocks: vec![PBlock::new(2, 12, 10, 10, 25, 1, 4)],
                }],
            }],
            mom_frontier_h: 5,
            updates: vec![MomUpdateCfg {
                addr: 1,
                new_h: 2,
                new_hash: 99,
                new_bal: 60,
                batch: PBatch {
                    batch_id: 2,
                    prev_h: 1,
                    blocks: vec![PBlock::new(2, 99, 50, 10, 40, 2, 5)],
                },
            }],
            mom_h: 6,
            ok: false,
            query_addrs: vec![1, 2],
        },
        // 5. Non-empty pool where momentum confirms ALL pending blocks on addr 1 (drops manager
        //    so addr 1 transitions cleanly back to `StableAccountView` with `unc = 0`)!
        IbdScenario {
            stable: vec![StableAcctCfg {
                addr: 1,
                height: 0,
                hash: 0,
                bal: 100,
            }],
            managers: vec![MgrCfg {
                addr: 1,
                stable_h: 0,
                stable_bal: 100,
                batches_asc: vec![PBatch {
                    batch_id: 1,
                    prev_h: 0,
                    blocks: vec![
                        PBlock::new(1, 11, 10, 10, 15, 1, 4),
                        PBlock::new(2, 12, 10, 10, 20, 1, 4),
                    ],
                }],
            }],
            mom_frontier_h: 5,
            updates: vec![MomUpdateCfg {
                addr: 1,
                new_h: 2,
                new_hash: 12,
                new_bal: 65,
                batch: PBatch {
                    batch_id: 1,
                    prev_h: 0,
                    blocks: vec![
                        PBlock::new(1, 11, 10, 10, 15, 1, 4),
                        PBlock::new(2, 12, 10, 10, 20, 1, 4),
                    ],
                },
            }],
            mom_h: 6,
            ok: true,
            query_addrs: vec![1],
        },
    ];

    let bend_queries: Vec<String> = scenarios.iter().map(IbdScenario::to_bend).collect();
    let bend_lines = run_pool_recency_queries("qibd", &[bend_queries]);
    let bend_parts: Vec<&str> = bend_lines[0].split(" | ").collect();
    assert_eq!(bend_parts.len(), scenarios.len());

    for (idx, (sc, &bend_trace)) in scenarios.iter().zip(bend_parts.iter()).enumerate() {
        let rust_trace = eval_ibd_rust(sc);
        assert_eq!(rust_trace, bend_trace, "QIbd mismatch at scenario #{idx}");
    }
}
