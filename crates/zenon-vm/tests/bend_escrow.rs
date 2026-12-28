//! Live differential parity between the formal Bend 2.0.40 `escrow` model
//! (`test/bend/escrow/{escrow,trace}.bend`, 33 Lean-verified laws) and the real Rust
//! `zenon-vm` embedded escrow/lock contracts (`HTLC`, `PTLC`, `Stake` pre/post-`DynamicPlasmaSpork`,
//! `Plasma` fusion, and `Sentinel` failed-call refund via `Vm::rollback_embedded`) running on
//! `Chain` + `ConsensusImpl` + `Supervisor` with zero `zenon-genesis` or `zenon-node` deps:
//!
//! 1. `bend_escrow_htlc_parity`: all 12 scripted HTLC scenarios + 8 deterministic `WyRand`-seeded
//!    14-step random sequences verified line-for-line against `test/bend/escrow/trace.bend`.
//! 2. `bend_escrow_ptlc_parity`: all 12 scripted PTLC scenarios (real Ed25519 point locks &
//!    `Unlock`/`ProxyUnlock` witnesses) + 6 deterministic `WyRand`-seeded random sequences.
//! 3. `bend_escrow_stake_pre_and_post_dp_parity`: `STAKE_CONTRACT` (`Stake`/`Cancel`) verified in
//!    BOTH pre-`DynamicPlasmaSpork` (`E.Cancel`: idempotent zero-payout repeat cancel) and
//!    post-`DynamicPlasmaSpork` (`E.Reclaim`: repeat cancel rejected) modes across scripted + random
//!    sequences.
//! 4. `bend_escrow_fusion_parity`: `PLASMA_CONTRACT` (`Fuse`/`CancelFuse` in `QSR_TOKEN_STANDARD`)
//!    verified across scripted + random sequences.

#![forbid(unsafe_code)]

use std::collections::{HashMap, HashSet};
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;

use zenon_abi::abi::{AbiValue, GoString};
use zenon_abi::constants::{VmError, SENTINEL_ZNN_REGISTER_AMOUNT};
use zenon_abi::definition::{
    self, DefinitionError, DelegationInfo, FusedAmount, PillarInfo, Spork, ABI_HTLC, ABI_PLASMA,
    ABI_PTLC, ABI_SENTINEL, ABI_STAKE, CANCEL_FUSE_METHOD_NAME, CANCEL_STAKE_METHOD_NAME,
    CREATE_HTLC_METHOD_NAME, CREATE_PTLC_METHOD_NAME, FUSE_METHOD_NAME, HASH_TYPE_SHA3,
    NORMAL_PILLAR_TYPE, POINT_TYPE_ED25519, PROXY_UNLOCK_PTLC_METHOD_NAME,
    RECLAIM_HTLC_METHOD_NAME, RECLAIM_PTLC_METHOD_NAME, REGISTER_SENTINEL_METHOD_NAME,
    STAKE_METHOD_NAME, UNLOCK_HTLC_METHOD_NAME, UNLOCK_PTLC_METHOD_NAME,
};
use zenon_chain::momentum::MomentumStore;
use zenon_chain::{Chain, Genesis};
use zenon_common::bytes::bytes_to_uint64;
use zenon_common::crypto::{
    ed25519_pubkey_to_address, ed25519_public_key, ed25519_sign, hash_bytes,
};
use zenon_common::fs_lock::ScratchDir;
use zenon_common::math::{WireInt, I512, U256};
use zenon_common::params::{ProtocolParams, SporkKind};
use zenon_common::rand::WyRand;
use zenon_common::time::{unix_secs_to_system_time, Clock, MockClock};
use zenon_common::types::{
    AccountHeader, Address, Hash, HashHeight, ZenonTokenStandard, EMBEDDED_CONTRACTS,
    HTLC_CONTRACT, PILLAR_CONTRACT, PLASMA_CONTRACT, PTLC_CONTRACT, QSR_TOKEN_STANDARD,
    SENTINEL_CONTRACT, SPORK_CONTRACT, STAKE_CONTRACT, ZNN_TOKEN_STANDARD,
};
use zenon_consensus::{Consensus, ConsensusImpl};
use zenon_nom::{
    AccountBlock, DetailedMomentum, Momentum, MomentumContent, MomentumTransaction,
    BLOCK_TYPE_GENESIS_RECEIVE, BLOCK_TYPE_USER_RECEIVE, BLOCK_TYPE_USER_SEND,
    DYNAMIC_PLASMA_MOMENTUM_VERSION,
};
use zenon_pow::dp;
use zenon_store::{Patch, StateView, StoreConfig, VersionedStore};
use zenon_vm::{
    new_supervisor_with_params, GenesisVmCtx, SignFunc, Supervisor, VerifierError, VmExecError,
};

const CHAIN_ID: u64 = 100;
const GENESIS_UNIX: u64 = 1_600_000_000;
const BLOCK_TIME_SEC: i64 = 10;
/// `12,000 ZNN` (> `SENTINEL_ZNN_REGISTER_AMOUNT` = `5,000 ZNN`, < `2^47` Bend Nat limit).
const INITIAL_ESCROW_ZNN: u64 = 1_200_000_000_000;
/// 10 ZNN / 10 QSR unit (satisfies both `STAKE_MIN_ZNN = 1 ZNN` and `FUSE_MIN_QSR = 10 QSR`).
const LOCK_COIN_UNIT: u64 = 1_000_000_000;
const INITIAL_LOCK_UNITS: u64 = 20;
const INITIAL_FUSED_QSR: u64 = 1_000 * 100_000_000;
const GENESIS_PILLAR_ZNN: u64 = 15_000 * 100_000_000;
const STAKE_UNIT_SEC: i64 = 20;
const FUSE_EXPIRATION_BLOCKS: u64 = 2;
const STATUS_SUCCESS: u64 = 1;

const ESCROW_BEND_HEADER: &str = "\
import Base
import ./escrow/escrow.bend as E
import ./escrow/trace.bend as T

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

fn run_bend_escrow(name: &str, program: &str, expected_lines: usize) -> Vec<String> {
    let here = bend_dir();
    let scratch =
        ScratchDir::new(&format!("zenon_vm_bend_escrow_{name}")).expect("create scratch dir");
    for (dir, files) in [
        ("ledger", ["ledger.bend", "trace.bend"]),
        ("escrow", ["escrow.bend", "trace.bend"]),
    ] {
        let dst = scratch.path().join(dir);
        fs::create_dir_all(&dst).expect("create bend rule dir");
        for fname in files {
            fs::copy(here.join(dir).join(fname), dst.join(fname)).expect("copy .bend file");
        }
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

    let stdout = String::from_utf8(output.stdout).expect("bend stdout UTF-8");
    let lines: Vec<String> = stdout.lines().map(ToString::to_string).collect();
    assert_eq!(
        lines.len(),
        expected_lines,
        "expected {expected_lines} lines, got {}: stdout={stdout:?}",
        lines.len()
    );
    lines
}

fn bend_nat(n: u64) -> String {
    const CHUNK: u64 = 1_000_000_000;
    if n <= u64::from(u32::MAX) {
        format!("{n}n")
    } else {
        format!(
            "Nat.add(Nat.mul({}, {CHUNK}n), {}n)",
            bend_nat(n / CHUNK),
            n % CHUNK
        )
    }
}

fn bend_nat_list(xs: &[u64]) -> String {
    let items: Vec<String> = xs.iter().map(|&x| bend_nat(x)).collect();
    format!("[{}]", items.join(", "))
}

fn u256_to_bend_u64(v: U256, label: &str) -> u64 {
    let limit = U256::from_u64((1u64 << 47) - 1);
    assert!(v <= limit, "{label}: {v} exceeds Bend Nat limit (< 2^47)");
    v.low_u64()
}

// =============================================================================
// Deterministic Keys & Real Minimal Chain + Consensus + Supervisor Harness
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
            *b = tag.wrapping_mul(37).wrapping_add(i as u8);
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

struct EscrowGenesis {
    chain_id: u64,
    tx: MomentumTransaction,
}

impl Genesis for EscrowGenesis {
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

impl EscrowGenesis {
    fn build(
        users: &[TestKey; 4],
        producer: &TestKey,
        token: ZenonTokenStandard,
        initial_balances: [u64; 4],
        active_sporks: &[(Hash, &str)],
        params: &Arc<ProtocolParams>,
    ) -> Arc<Self> {
        let mut entries = Vec::new();
        for (idx, u) in users.iter().enumerate() {
            if initial_balances[idx] > 0 {
                let bal = initial_balances[idx];
                entries.push(build_genesis_account_block(
                    u.address,
                    CHAIN_ID,
                    params,
                    |ctx| {
                        ctx.set_balance(token, U256::from_u64(bal))
                            .expect("seed user balance");
                    },
                ));
            }
        }

        entries.push(build_genesis_account_block(
            producer.address,
            CHAIN_ID,
            params,
            |ctx| {
                ctx.set_balance(ZNN_TOKEN_STANDARD, U256::from_u64(GENESIS_PILLAR_ZNN))
                    .expect("seed producer ZNN balance");
            },
        ));

        entries.push(build_genesis_account_block(
            PLASMA_CONTRACT,
            CHAIN_ID,
            params,
            |ctx| {
                let mut storage = ctx.storage_mut();
                for u in users {
                    FusedAmount {
                        beneficiary: u.address,
                        amount: I512::from_u64(INITIAL_FUSED_QSR),
                    }
                    .save(&mut storage)
                    .expect("seed user fused plasma");
                }
            },
        ));

        entries.push(build_genesis_account_block(
            PILLAR_CONTRACT,
            CHAIN_ID,
            params,
            |ctx| {
                let mut storage = ctx.storage_mut();
                let name = GoString::from("genesis-pillar");
                PillarInfo {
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
                }
                .save(&mut storage)
                .expect("seed PillarInfo");
                DelegationInfo {
                    backer: producer.address,
                    name,
                }
                .save(&mut storage)
                .expect("seed DelegationInfo");
            },
        ));

        if !active_sporks.is_empty() {
            entries.push(build_genesis_account_block(
                SPORK_CONTRACT,
                CHAIN_ID,
                params,
                |ctx| {
                    let mut storage = ctx.storage_mut();
                    for &(id, name) in active_sporks {
                        Spork {
                            id,
                            name: GoString::from(name),
                            description: GoString::from(name),
                            activated: true,
                            enforcement_height: 2,
                        }
                        .save(&mut storage)
                        .expect("seed active Spork");
                    }
                },
            ));
        }

        let mut mom_store = MomentumStore::new_overlay(None, StateView::Empty, Arc::clone(params));
        let mut headers = Vec::with_capacity(entries.len());
        for (header, patch) in entries {
            mom_store
                .add_account_block_transaction(header, Some(&patch))
                .expect("apply genesis account block");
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

struct BaseNode {
    _scratch: ScratchDir,
    users: [TestKey; 4],
    producer: TestKey,
    clock: Arc<MockClock>,
    params: Arc<ProtocolParams>,
    chain: Arc<Chain>,
    consensus: Arc<ConsensusImpl>,
    sup: Supervisor,
    token: ZenonTokenStandard,
}

impl BaseNode {
    fn new(
        tag: &str,
        token: ZenonTokenStandard,
        initial_balances: [u64; 4],
        active_sporks: &[(SporkKind, Hash, &str)],
        mutate_params: impl FnOnce(ProtocolParams) -> ProtocolParams,
    ) -> Self {
        let scratch =
            ScratchDir::new(&format!("zenon_vm_escrow_node_{tag}")).expect("create node scratch");
        let users = [
            TestKey::from_tag(1),
            TestKey::from_tag(2),
            TestKey::from_tag(3),
            TestKey::from_tag(4),
        ];
        let producer = TestKey::from_tag(9);
        let clock = Arc::new(MockClock::from_unix(GENESIS_UNIX as i64));

        let mut base_params = ProtocolParams::alphanet()
            .with_clock(Arc::clone(&clock) as Arc<dyn Clock>)
            .with_receiver_mismatch_enforcement_height(0);
        for &(kind, id, _) in active_sporks {
            base_params = base_params.with_spork_override(kind, id);
        }
        let params = Arc::new(mutate_params(base_params));

        let spork_records: Vec<(Hash, &str)> = active_sporks
            .iter()
            .map(|&(_, id, name)| (id, name))
            .collect();
        let genesis = EscrowGenesis::build(
            &users,
            &producer,
            token,
            initial_balances,
            &spork_records,
            &params,
        );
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
            token,
        };
        // Advance to height 3 so height > 1 and all genesis sporks are active in ChainCache.
        node.tick();
        node.tick();
        let cache = node
            .chain
            .get_frontier_cache_store()
            .expect("frontier cache store");
        for &(kind, _, name) in active_sporks {
            let spork = match kind {
                SporkKind::Htlc => node.params.spork_ids.htlc,
                SporkKind::Ptlc => node.params.spork_ids.ptlc,
                SporkKind::DynamicPlasma => node.params.spork_ids.dynamic_plasma,
                SporkKind::EmbeddedRefund => node.params.spork_ids.embedded_refund,
                SporkKind::EpochRewardTerms => node.params.spork_ids.epoch_reward_terms,
                _ => continue,
            };
            let enforced = cache.is_spork_active(&spork).expect("check spork active");
            assert!(enforced, "spork {name} should be enforced at height 3");
        }
        node
    }

    fn now(&self) -> i64 {
        self.chain
            .get_frontier_momentum_store()
            .expect("frontier momentum store")
            .get_frontier_momentum()
            .expect("get_frontier_momentum")
            .expect("frontier exists")
            .timestamp_unix as i64
    }

    fn balance(&self, acc: usize) -> u64 {
        let bal = self
            .chain
            .get_frontier_account_store(self.users[acc].address)
            .get_balance(self.token)
            .expect("get_balance");
        u256_to_bend_u64(bal, &format!("account {acc}"))
    }

    fn balances(&self) -> Vec<u64> {
        (0..self.users.len()).map(|i| self.balance(i)).collect()
    }

    fn contract_balance(&self, contract: Address) -> U256 {
        self.chain
            .get_frontier_account_store(contract)
            .get_balance(self.token)
            .expect("contract get_balance")
    }

    fn account_frontier(&self, addr: Address) -> HashHeight {
        self.chain
            .get_frontier_account_store(addr)
            .identifier()
            .expect("account identifier")
    }

    fn momentum_frontier_id(&self) -> HashHeight {
        self.chain
            .get_frontier_momentum_store()
            .expect("frontier momentum store")
            .identifier()
            .expect("frontier momentum identifier")
    }

    fn tick(&mut self) {
        let blocks = self.chain.get_all_uncommitted_account_blocks();
        let m_store = self
            .chain
            .get_frontier_momentum_store()
            .expect("frontier momentum store");
        let prev = m_store
            .get_frontier_momentum()
            .expect("get_frontier_momentum")
            .expect("frontier exists");
        let is_dp = m_store
            .is_spork_active(&self.params.spork_ids.dynamic_plasma)
            .expect("is_spork_active");
        let next_ts = prev.timestamp_unix + (self.params.consensus_config.block_time as u64);
        self.clock.set_unix(next_ts as i64);

        let content = MomentumContent(blocks.iter().map(AccountBlock::header).collect());
        let mut momentum = if is_dp {
            let config = m_store
                .get_plasma_variables()
                .expect("get_plasma_variables");
            let plasma = dp::DynamicPlasma::new(&prev, config);
            let base = plasma.compute_total_base_plasma(&blocks);
            Momentum {
                version: DYNAMIC_PLASMA_MOMENTUM_VERSION,
                chain_identifier: self.chain.chain_identifier(),
                previous_hash: prev.hash,
                height: prev.height + 1,
                timestamp_unix: next_ts,
                timestamp: Some(unix_secs_to_system_time(next_ts as i64)),
                content,
                next_fusion_price: plasma.next_fusion_price(base.fusion),
                next_work_price: plasma.next_work_price(base.pow),
                ..Momentum::default()
            }
        } else {
            Momentum {
                version: 1,
                chain_identifier: self.chain.chain_identifier(),
                previous_hash: prev.hash,
                height: prev.height + 1,
                timestamp_unix: next_ts,
                timestamp: Some(unix_secs_to_system_time(next_ts as i64)),
                content,
                ..Momentum::default()
            }
        };
        momentum.ensure_cache();
        let mut detailed = DetailedMomentum {
            momentum,
            account_blocks: blocks,
        };
        let signer = self.producer.signer();
        let tx = self
            .sup
            .generate_momentum(&mut detailed, Some(&*signer))
            .expect("Supervisor::generate_momentum");
        {
            let insert = self.chain.acquire_insert("bend escrow tick");
            self.chain
                .add_momentum_transaction(&insert, tx)
                .expect("Chain::add_momentum_transaction");
            self.chain
                .update_cache(&insert, &detailed, None)
                .expect("Chain::update_cache");
        }

        // Auto-generate embedded ContractReceive blocks (matching `pillar/worker.go`).
        let frontier_store = self
            .chain
            .get_frontier_momentum_store()
            .expect("frontier momentum store");
        let mut failed: HashSet<Address> = HashSet::new();
        loop {
            let mut generated_any = false;
            for contract in EMBEDDED_CONTRACTS {
                if failed.contains(&contract) {
                    continue;
                }
                let maybe_tx = {
                    let _guard = self.chain.acquire_insert("bend escrow auto-receive");
                    let acc = self.chain.get_frontier_account_store(contract);
                    let next_hdr = acc
                        .sequencer_front(&frontier_store.account_mailbox(contract))
                        .expect("sequencer_front");
                    match next_hdr {
                        None => Ok(None),
                        Some(hdr) => {
                            let send = frontier_store
                                .get_account_block(hdr)
                                .expect("get_account_block")
                                .expect("sequencer send exists");
                            self.sup
                                .generate_auto_receive(&send)
                                .map(|ce| Some(ce.transaction))
                        }
                    }
                };
                match maybe_tx {
                    Ok(None) => {}
                    Err(_) => {
                        failed.insert(contract);
                    }
                    Ok(Some(auto_tx)) => {
                        let guard = self.chain.acquire_insert("bend escrow insert auto-receive");
                        if self
                            .chain
                            .add_account_block_transaction(&guard, auto_tx)
                            .is_ok()
                        {
                            generated_any = true;
                        }
                    }
                }
            }
            if !generated_any {
                break;
            }
        }
    }

    fn submit_send(
        &self,
        from: usize,
        to: Address,
        data: Vec<u8>,
        amount: u64,
    ) -> Result<AccountBlock, VmExecError> {
        let kp = &self.users[from];
        let prev = self.account_frontier(kp.address);
        let mut block = AccountBlock {
            version: 1,
            chain_identifier: CHAIN_ID,
            block_type: BLOCK_TYPE_USER_SEND,
            address: kp.address,
            to_address: to,
            height: prev.height + 1,
            previous_hash: prev.hash,
            momentum_acknowledged: self.momentum_frontier_id(),
            token_standard: self.token,
            amount: WireInt::from_u64(amount),
            data,
            fused_plasma: 0,
            public_key: kp.public.to_vec(),
            ..AccountBlock::default()
        };
        // Use Supervisor::generate_from_template so embedded send validation, plasma accounting,
        // and signing follow the exact production path.
        let signer = kp.signer();
        let tx = self
            .sup
            .generate_from_template(&mut block, Some(&*signer))?;
        let insert = self.chain.acquire_insert("bend escrow send");
        self.chain
            .add_account_block_transaction(&insert, tx)
            .map_err(VmExecError::from)?;
        Ok(block)
    }

    fn submit_receive(&self, acc: usize, from_hash: Hash) -> Result<AccountBlock, VmExecError> {
        let kp = &self.users[acc];
        let prev = self.account_frontier(kp.address);
        let mut block = AccountBlock {
            version: 1,
            chain_identifier: CHAIN_ID,
            block_type: BLOCK_TYPE_USER_RECEIVE,
            address: kp.address,
            height: prev.height + 1,
            previous_hash: prev.hash,
            momentum_acknowledged: self.momentum_frontier_id(),
            from_block_hash: from_hash,
            fused_plasma: 0,
            public_key: kp.public.to_vec(),
            ..AccountBlock::default()
        };
        let signer = kp.signer();
        let tx = self
            .sup
            .generate_from_template(&mut block, Some(&*signer))?;
        let insert = self.chain.acquire_insert("bend escrow receive");
        self.chain
            .add_account_block_transaction(&insert, tx)
            .map_err(VmExecError::from)?;
        Ok(block)
    }

    /// Confirms the pending send (`tick` #1, timestamp `before + 10`) and the auto-generated
    /// embedded `ContractReceive` (`tick` #2, executing at `before + 10` and committing at
    /// `before + 20`), then submits user receive blocks for every newly created payout/refund.
    fn settle(&mut self) -> [Vec<AccountBlock>; 4] {
        self.tick();
        self.tick();
        let mut received: [Vec<AccountBlock>; 4] = Default::default();
        let mom_store = self
            .chain
            .get_frontier_momentum_store()
            .expect("frontier momentum store");
        for (i, kp) in self.users.iter().enumerate() {
            let unreceived = mom_store
                .account_mailbox(kp.address)
                .get_unreceived_account_block_hashes(64)
                .expect("unreceived hashes");
            for hash in unreceived {
                let send = mom_store
                    .get_account_block_by_hash(hash)
                    .expect("get_account_block_by_hash")
                    .expect("unreceived block exists");
                self.submit_receive(i, hash)
                    .expect("receive payout/refund block");
                received[i].push(send);
            }
        }
        received
    }

    /// Returns `(accepted, descendants_count)` for the paired `ContractReceive` of `send_hash`.
    fn contract_receive_outcome(&self, send_hash: Hash) -> (bool, usize) {
        let mom_store = self
            .chain
            .get_frontier_momentum_store()
            .expect("frontier momentum store");
        let recv = mom_store
            .get_block_which_receives(send_hash)
            .expect("get_block_which_receives")
            .expect("embedded ContractReceive exists");
        let status = bytes_to_uint64(&recv.data);
        (status == STATUS_SUCCESS, recv.descendant_blocks.len())
    }
}

impl Drop for BaseNode {
    fn drop(&mut self) {
        let _ = self.consensus.stop();
        let _ = self.chain.stop();
    }
}

// =============================================================================
// Bend `escrow` Call & Trace Formatting
// =============================================================================

#[derive(Clone, Debug)]
struct EscrowCall {
    kind: char, // 'C' create, 'U' unlock/claim, 'X' reclaim/cancel, 'F' failed call, 'T' tick
    claim: bool,
    cancel: bool,
    from: usize,
    payee: usize,
    amount: u64,
    expiry: i64,
    id: usize,
    key: bool,
}

impl EscrowCall {
    fn tick() -> Self {
        Self {
            kind: 'T',
            claim: false,
            cancel: false,
            from: 0,
            payee: 0,
            amount: 0,
            expiry: 0,
            id: 0,
            key: false,
        }
    }

    fn bend(&self) -> String {
        let b_bool = |b: bool| if b { "True{}" } else { "False{}" };
        match self.kind {
            'T' => "E.Tick{}".to_string(),
            'C' => format!(
                "E.Create{{{}, {}, {}, {}}}",
                bend_nat(self.from as u64),
                bend_nat(self.payee as u64),
                bend_nat(self.amount),
                bend_nat(self.expiry.max(0) as u64),
            ),
            'U' if self.claim => format!(
                "E.Claim{{{}, {}, {}}}",
                bend_nat(self.id as u64),
                b_bool(self.key),
                bend_nat(self.from as u64),
            ),
            'U' => format!(
                "E.Unlock{{{}, {}}}",
                bend_nat(self.id as u64),
                b_bool(self.key),
            ),
            'X' if self.cancel => format!(
                "E.Cancel{{{}, {}}}",
                bend_nat(self.from as u64),
                bend_nat(self.id as u64),
            ),
            'X' => format!(
                "E.Reclaim{{{}, {}}}",
                bend_nat(self.from as u64),
                bend_nat(self.id as u64),
            ),
            'F' => format!(
                "E.Failed{{{}, {}}}",
                bend_nat(self.from as u64),
                bend_nat(self.amount),
            ),
            other => panic!("unknown escrow call kind {other}"),
        }
    }
}

struct EscrowResult {
    name: String,
    bals: Vec<u64>,
    now: i64,
    calls: Vec<EscrowCall>,
    node_line: String,
}

fn verify_escrow_results(tag: &str, results: &[EscrowResult]) {
    let mut src = String::from(ESCROW_BEND_HEADER);
    for r in results {
        let calls: Vec<String> = r.calls.iter().map(EscrowCall::bend).collect();
        src.push_str(&format!(
            "    IO.print(T.Trace.run([{}], E.Vault{{{}, Nil{{}}, {}, 0n}}))\n",
            calls.join(", "),
            bend_nat_list(&r.bals),
            bend_nat(r.now.max(0) as u64),
        ));
    }
    let model_lines = run_bend_escrow(tag, &src, results.len());
    for (r, model_line) in results.iter().zip(model_lines.iter()) {
        assert_eq!(
            &r.node_line, model_line,
            "[{tag}] scenario `{}` diverged from Bend escrow model:\n  node : {}\n  model: {}",
            r.name, r.node_line, model_line
        );
    }
}

// =============================================================================
// HTLC / PTLC Node Harness
// =============================================================================

fn preimage(id: usize) -> Vec<u8> {
    format!("htlc-preimage-{id:04}").into_bytes()
}

struct HtlcPtlcNode {
    base: BaseNode,
    ptlc: bool,
    contract: Address,
    entries: Vec<Hash>,
    makers: Vec<usize>,
    payees: Vec<usize>,
}

impl HtlcPtlcNode {
    fn new(tag: &str, ptlc: bool) -> Self {
        let (spork_kind, spork_name, contract) = if ptlc {
            (SporkKind::Ptlc, "ptlc-spork", PTLC_CONTRACT)
        } else {
            (SporkKind::Htlc, "htlc-spork", HTLC_CONTRACT)
        };
        let spork_id = Hash::new(spork_name.as_bytes());
        let base = BaseNode::new(
            tag,
            ZNN_TOKEN_STANDARD,
            [INITIAL_ESCROW_ZNN, 0, 0, 0],
            &[(spork_kind, spork_id, spork_name)],
            |p| p,
        );
        Self {
            base,
            ptlc,
            contract,
            entries: Vec::new(),
            makers: Vec::new(),
            payees: Vec::new(),
        }
    }

    fn held(&self, id: Hash) -> bool {
        let store = self.base.chain.get_frontier_account_store(self.contract);
        let storage = store.storage();
        if self.ptlc {
            definition::get_ptlc_info(&storage, id).is_ok()
        } else {
            definition::get_htlc_info(&storage, id).is_ok()
        }
    }

    fn fail_call(&mut self, c: &EscrowCall) -> (bool, bool) {
        let before = self.base.contract_balance(SENTINEL_CONTRACT);
        let data = ABI_SENTINEL
            .pack_method(REGISTER_SENTINEL_METHOD_NAME, &[])
            .expect("pack RegisterSentinel");
        let send = match self
            .base
            .submit_send(c.from, SENTINEL_CONTRACT, data, c.amount)
        {
            Ok(b) => b,
            Err(err) => {
                assert!(
                    err.is_vm_error(VmError::InsufficientBalance),
                    "unexpected RegisterSentinel send error: {err}"
                );
                return (false, false);
            }
        };
        let received = self.base.settle();
        let (ok, _) = self.base.contract_receive_outcome(send.hash);
        assert!(
            !ok,
            "RegisterSentinel without QSR deposit must revert and refund"
        );
        let after = self.base.contract_balance(SENTINEL_CONTRACT);
        assert_eq!(after, before, "Sentinel balance must be restored by refund");
        assert_eq!(
            received[c.from].len(),
            1,
            "caller must receive exactly 1 refund block"
        );
        assert_eq!(
            received[c.from][0].amount,
            WireInt::from_u64(c.amount),
            "refund must match exact sent amount"
        );
        // Receiving the same refund block a second time must be rejected.
        let dup = self
            .base
            .submit_receive(c.from, received[c.from][0].hash)
            .unwrap_err();
        assert!(
            matches!(
                dup,
                VmExecError::Verifier(VerifierError::AbFromBlockAlreadyReceived)
            ),
            "duplicate refund receive must fail with AbFromBlockAlreadyReceived, got {dup:?}"
        );
        (true, true)
    }

    fn do_call(&mut self, c: &EscrowCall) -> (bool, bool) {
        match c.kind {
            'T' => {
                self.base.tick();
                (true, true)
            }
            'F' => self.fail_call(c),
            'C' => {
                let data = if self.ptlc {
                    ABI_PTLC
                        .pack_method(
                            CREATE_PTLC_METHOD_NAME,
                            &[
                                AbiValue::Int64(c.expiry),
                                AbiValue::Uint8(POINT_TYPE_ED25519),
                                AbiValue::Bytes(self.base.users[c.payee].public.to_vec()),
                                AbiValue::Address(Address::ZERO),
                            ],
                        )
                        .expect("pack CreatePtlc")
                } else {
                    let hash_lock = hash_bytes(&preimage(self.entries.len())).to_vec();
                    ABI_HTLC
                        .pack_method(
                            CREATE_HTLC_METHOD_NAME,
                            &[
                                AbiValue::Address(self.base.users[c.payee].address),
                                AbiValue::Int64(c.expiry),
                                AbiValue::Uint8(HASH_TYPE_SHA3),
                                AbiValue::Uint8(32),
                                AbiValue::Bytes(hash_lock),
                            ],
                        )
                        .expect("pack CreateHtlc")
                };
                let send = match self.base.submit_send(c.from, self.contract, data, c.amount) {
                    Ok(b) => b,
                    Err(err) => {
                        assert!(
                            err.is_vm_error(VmError::InsufficientBalance)
                                || err.is_vm_error(VmError::InvalidTokenOrAmount),
                            "unexpected Create send error: {err}"
                        );
                        return (false, false);
                    }
                };
                let _received = self.base.settle();
                let (ok, _) = self.base.contract_receive_outcome(send.hash);
                assert_eq!(
                    self.held(send.hash),
                    ok,
                    "contract entry existence must match ContractReceive status"
                );
                if ok {
                    self.entries.push(send.hash);
                    self.makers.push(c.from);
                    self.payees.push(c.payee);
                }
                (ok, true)
            }
            'U' => {
                let hash = self
                    .entries
                    .get(c.id)
                    .copied()
                    .unwrap_or_else(|| Hash::new(format!("missing-entry-{}", c.id).as_bytes()));
                let data = if self.ptlc {
                    let destination = self.base.users[c.from].address;
                    let witness = if c.key && c.id < self.payees.len() {
                        let msg = definition::get_ptlc_unlock_message(
                            CHAIN_ID,
                            POINT_TYPE_ED25519,
                            hash,
                            destination,
                        );
                        self.base.users[self.payees[c.id]].sign(&msg).to_vec()
                    } else {
                        vec![0x55u8; 64]
                    };
                    if c.id < self.payees.len() && c.from == self.payees[c.id] {
                        ABI_PTLC
                            .pack_method(
                                UNLOCK_PTLC_METHOD_NAME,
                                &[AbiValue::Hash(hash), AbiValue::Bytes(witness)],
                            )
                            .expect("pack UnlockPtlc")
                    } else {
                        ABI_PTLC
                            .pack_method(
                                PROXY_UNLOCK_PTLC_METHOD_NAME,
                                &[
                                    AbiValue::Hash(hash),
                                    AbiValue::Address(destination),
                                    AbiValue::Bytes(witness),
                                ],
                            )
                            .expect("pack ProxyUnlockPtlc")
                    }
                } else {
                    let secret = if c.key {
                        preimage(c.id)
                    } else {
                        b"wrong-preimage-bytes".to_vec()
                    };
                    ABI_HTLC
                        .pack_method(
                            UNLOCK_HTLC_METHOD_NAME,
                            &[AbiValue::Hash(hash), AbiValue::Bytes(secret)],
                        )
                        .expect("pack UnlockHtlc")
                };
                let send = self
                    .base
                    .submit_send(c.from, self.contract, data, 0)
                    .expect("Unlock send must pass static send validation");
                let _received = self.base.settle();
                let (ok, _) = self.base.contract_receive_outcome(send.hash);
                if ok {
                    assert!(
                        !self.held(hash),
                        "unlocked entry must be deleted from storage"
                    );
                }
                (ok, true)
            }
            'X' => {
                let hash = self
                    .entries
                    .get(c.id)
                    .copied()
                    .unwrap_or_else(|| Hash::new(format!("missing-entry-{}", c.id).as_bytes()));
                let data = if self.ptlc {
                    ABI_PTLC
                        .pack_method(RECLAIM_PTLC_METHOD_NAME, &[AbiValue::Hash(hash)])
                        .expect("pack ReclaimPtlc")
                } else {
                    ABI_HTLC
                        .pack_method(RECLAIM_HTLC_METHOD_NAME, &[AbiValue::Hash(hash)])
                        .expect("pack ReclaimHtlc")
                };
                let send = self
                    .base
                    .submit_send(c.from, self.contract, data, 0)
                    .expect("Reclaim send must pass static send validation");
                let _received = self.base.settle();
                let (ok, _) = self.base.contract_receive_outcome(send.hash);
                if ok {
                    assert!(
                        !self.held(hash),
                        "reclaimed entry must be deleted from storage"
                    );
                }
                (ok, true)
            }
            other => panic!("unexpected call kind {other}"),
        }
    }
}

type EscrowStep = Box<dyn Fn(&HtlcPtlcNode) -> EscrowCall>;

fn e_create<F>(from: usize, payee: usize, amount_fn: F, in_sec: i64) -> EscrowStep
where
    F: Fn(u64) -> u64 + 'static,
{
    Box::new(move |n| EscrowCall {
        kind: 'C',
        claim: false,
        cancel: false,
        from,
        payee,
        amount: amount_fn(n.base.balance(from)),
        expiry: n.base.now() + in_sec,
        id: 0,
        key: false,
    })
}

fn e_unlock(by: usize, id: usize, key: bool) -> EscrowStep {
    Box::new(move |n| EscrowCall {
        kind: 'U',
        claim: n.ptlc,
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
        kind: 'X',
        claim: false,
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
    Box::new(move |_| EscrowCall {
        kind: 'F',
        claim: false,
        cancel: false,
        from: by,
        payee: 0,
        amount: SENTINEL_ZNN_REGISTER_AMOUNT.low_u64(),
        expiry: 0,
        id: 0,
        key: false,
    })
}

fn e_wait() -> EscrowStep {
    Box::new(|_| EscrowCall::tick())
}

fn run_htlc_ptlc_scenario(ptlc: bool, name: &str, steps: &[EscrowStep]) -> EscrowResult {
    let mut n = HtlcPtlcNode::new(
        &format!("{}_{name}", if ptlc { "ptlc" } else { "htlc" }),
        ptlc,
    );
    let bals = n.base.balances();
    let now = n.base.now();
    let mut calls = Vec::new();
    let mut marks = String::new();
    for s in steps {
        let c = s(&n);
        let (ok, settled) = n.do_call(&c);
        if c.kind == 'T' {
            calls.push(c);
            continue;
        }
        if settled {
            calls.push(EscrowCall::tick());
            calls.push(c);
            calls.push(EscrowCall::tick());
        } else {
            calls.push(c);
        }
        marks.push(if ok { 'A' } else { 'R' });
    }
    for b in n.base.balances() {
        marks.push_str(&format!(" {b}"));
    }
    let left = n.entries.iter().filter(|&&h| n.held(h)).count();
    marks.push_str(&format!(" entries {left}"));
    EscrowResult {
        name: name.to_string(),
        bals,
        now,
        calls,
        node_line: marks,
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
    let mut rng = WyRand::from_seed(seed);
    let mut steps = Vec::with_capacity(length);
    for _ in 0..length {
        let by = rng.range_u64(0, 3) as usize;
        let other = rng.range_u64(0, 3) as usize;
        let id = rng.range_u64(0, 3) as usize;
        let pick = rng.range_u64(0, 3);
        let in_sec = if rng.range_u64(0, 1) == 0 {
            10 * (10 + rng.range_u64(0, 19) as i64)
        } else {
            10 * rng.range_u64(0, 7) as i64
        };
        let right = rng.range_u64(0, 9) < 7;
        if rng.range_u64(0, 6) == 0 {
            steps.push(e_refused(by));
            continue;
        }
        let amt = 1 + rng.range_u64(0, 3_999);
        match rng.range_u64(0, 7) {
            0 => steps.push(e_wait()),
            1..=3 => {
                let s = match pick {
                    0 | 1 => e_create(by, other, move |_| amt, in_sec),
                    2 => e_create(by, other, |b| b, in_sec),
                    _ => e_create(by, other, |b| b + 1, in_sec),
                };
                steps.push(s);
            }
            4 | 5 => steps.push(e_unlock(by, id, right)),
            _ => steps.push(Box::new(move |n| {
                let from = if pick != 0 {
                    n.makers.get(id).copied().unwrap_or(by)
                } else {
                    by
                };
                EscrowCall {
                    kind: 'X',
                    claim: false,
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

// =============================================================================
// Stake (pre/post-DynamicPlasmaSpork) & Plasma Fusion Lock Harness
// =============================================================================

struct LockNode {
    base: BaseNode,
    stake: bool,
    after_spork: bool,
    contract: Address,
    entries: Vec<Hash>,
    owners: Vec<usize>,
    revoke_times: HashMap<Hash, i64>,
}

impl LockNode {
    fn new(tag: &str, stake: bool, after_spork: bool) -> Self {
        let token = if stake {
            ZNN_TOKEN_STANDARD
        } else {
            QSR_TOKEN_STANDARD
        };
        let contract = if stake {
            STAKE_CONTRACT
        } else {
            PLASMA_CONTRACT
        };
        let mut sporks = Vec::new();
        if stake && after_spork {
            sporks.push((
                SporkKind::DynamicPlasma,
                Hash::new(b"escrow-stake-dp-spork"),
                "dynamic-plasma",
            ));
        }
        let initial_bal = INITIAL_LOCK_UNITS * LOCK_COIN_UNIT;
        let base = BaseNode::new(
            tag,
            token,
            [initial_bal, initial_bal, initial_bal, initial_bal],
            &sporks,
            |p| {
                p.with_stake_durations(STAKE_UNIT_SEC, STAKE_UNIT_SEC, STAKE_UNIT_SEC * 12)
                    .with_fuse_expiration(FUSE_EXPIRATION_BLOCKS)
            },
        );
        Self {
            base,
            stake,
            after_spork,
            contract,
            entries: Vec::new(),
            owners: Vec::new(),
            revoke_times: HashMap::new(),
        }
    }

    fn stake_state(&self, id: Hash, owner: usize) -> (I512, i64, bool) {
        let store = self.base.chain.get_frontier_account_store(STAKE_CONTRACT);
        let storage = store.storage();
        match definition::get_stake_info(&storage, id, self.base.users[owner].address) {
            Ok(info) => (info.amount, info.revoke_time, true),
            Err(DefinitionError::Vm(VmError::DataNonExistent)) => (I512::ZERO, 0, false),
            Err(err) => panic!("get_stake_info failed: {err}"),
        }
    }

    fn fusion_state(&self, id: Hash, owner: usize) -> (I512, bool) {
        let store = self.base.chain.get_frontier_account_store(PLASMA_CONTRACT);
        let storage = store.storage();
        match definition::get_fusion_info(&storage, self.base.users[owner].address, id) {
            Ok(info) => (info.amount, true),
            Err(DefinitionError::Vm(VmError::DataNonExistent)) => (I512::ZERO, false),
            Err(err) => panic!("get_fusion_info failed: {err}"),
        }
    }

    fn held(&self, id: Hash, owner: usize) -> bool {
        if self.stake {
            let (_, revoke_time, still) = self.stake_state(id, owner);
            if self.after_spork {
                still && revoke_time == 0
            } else {
                still
            }
        } else {
            self.fusion_state(id, owner).1
        }
    }

    fn do_call(&mut self, c: &EscrowCall) -> (bool, bool) {
        match c.kind {
            'T' => {
                self.base.tick();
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
                            &[AbiValue::Address(self.base.users[c.from].address)],
                        )
                        .expect("pack Fuse")
                };
                let send = match self.base.submit_send(c.from, self.contract, data, c.amount) {
                    Ok(b) => b,
                    Err(err) => {
                        assert!(
                            err.is_vm_error(VmError::InsufficientBalance)
                                || err.is_vm_error(VmError::InvalidTokenOrAmount),
                            "unexpected lock Create send error: {err}"
                        );
                        return (false, false);
                    }
                };
                let _received = self.base.settle();
                let (ok, _) = self.base.contract_receive_outcome(send.hash);
                assert_eq!(self.held(send.hash, c.from), ok);
                if ok {
                    self.entries.push(send.hash);
                    self.owners.push(c.from);
                }
                return (ok, true);
            }
            'X' => {}
            other => panic!("unexpected lock call kind {other}"),
        }

        let hash = self
            .entries
            .get(c.id)
            .copied()
            .unwrap_or_else(|| Hash::new(format!("missing-lock-{}", c.id).as_bytes()));
        let data = if self.stake {
            ABI_STAKE
                .pack_method(CANCEL_STAKE_METHOD_NAME, &[AbiValue::Hash(hash)])
                .expect("pack CancelStake")
        } else {
            ABI_PLASMA
                .pack_method(CANCEL_FUSE_METHOD_NAME, &[AbiValue::Hash(hash)])
                .expect("pack CancelFuse")
        };
        let send = self
            .base
            .submit_send(c.from, self.contract, data, 0)
            .expect("Cancel send must pass static send validation");
        let received = self.base.settle();
        let (ok, desc_count) = self.base.contract_receive_outcome(send.hash);

        if self.stake && self.after_spork {
            assert_eq!(
                desc_count,
                usize::from(ok),
                "post-DP CancelStake descendant count must equal accepted"
            );
            if c.id < self.entries.len() {
                let (amount, revoke_time, still) = self.stake_state(hash, self.owners[c.id]);
                if ok {
                    assert!(still && amount.is_zero() && revoke_time != 0);
                    assert!(
                        self.revoke_times.insert(hash, revoke_time).is_none(),
                        "post-DP CancelStake must never accept a second cancel"
                    );
                } else if let Some(&prev) = self.revoke_times.get(&hash) {
                    assert!(still && amount.is_zero() && revoke_time == prev);
                }
            }
        } else if ok && c.id < self.entries.len() {
            if self.stake {
                let (amount, _, still) = self.stake_state(hash, self.owners[c.id]);
                assert!(still && amount.is_zero());
            } else {
                let (_, still) = self.fusion_state(hash, self.owners[c.id]);
                assert!(!still, "CancelFuse must delete the fusion entry");
            }
        }

        for (i, blocks) in received.iter().enumerate() {
            let want = usize::from(ok && i == c.from);
            assert_eq!(
                blocks.len(),
                want,
                "account {i} payout block count must match cancel outcome"
            );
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
        let amt = units_fn(n.base.balance(from) / LOCK_COIN_UNIT) * LOCK_COIN_UNIT;
        let expiry = if n.stake {
            periods * STAKE_UNIT_SEC
        } else {
            n.base.now() + BLOCK_TIME_SEC + BLOCK_TIME_SEC * FUSE_EXPIRATION_BLOCKS as i64
        };
        EscrowCall {
            kind: 'C',
            claim: false,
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
        kind: 'X',
        claim: false,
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
    Box::new(|_| EscrowCall::tick())
}

fn run_lock_scenario(
    stake: bool,
    after_spork: bool,
    name: &str,
    steps: &[LockStep],
) -> EscrowResult {
    let tag = format!(
        "{}_{}_{name}",
        if stake { "stake" } else { "fusion" },
        if after_spork { "post" } else { "pre" }
    );
    let mut n = LockNode::new(&tag, stake, after_spork);
    let bals = n.base.balances();
    let now = n.base.now();
    let mut calls = Vec::new();
    let mut marks = String::new();
    for s in steps {
        let mut c = s(&n);
        c.cancel = stake && !after_spork && c.kind == 'X';
        let before = n.base.now();
        let (ok, settled) = n.do_call(&c);
        if c.kind == 'C' && stake {
            c.expiry += before + BLOCK_TIME_SEC;
        }
        if c.kind == 'T' {
            calls.push(c);
            continue;
        }
        if settled {
            calls.push(EscrowCall::tick());
            calls.push(c);
            calls.push(EscrowCall::tick());
        } else {
            calls.push(c);
        }
        marks.push(if ok { 'A' } else { 'R' });
    }
    for b in n.base.balances() {
        marks.push_str(&format!(" {b}"));
    }
    let left = n
        .entries
        .iter()
        .enumerate()
        .filter(|&(id, &h)| n.held(h, n.owners[id]))
        .count();
    marks.push_str(&format!(" entries {left}"));
    EscrowResult {
        name: name.to_string(),
        bals,
        now,
        calls,
        node_line: marks,
    }
}

fn lock_scripted() -> Vec<(&'static str, Vec<LockStep>)> {
    vec![
        (
            "cancel-early-then-on-time",
            vec![
                k_lock(0, |_| 2, 1),
                k_cancel(0, 0),
                k_pause(),
                k_cancel(0, 0),
                k_cancel(0, 0),
            ],
        ),
        (
            "cancel-by-other",
            vec![
                k_lock(0, |_| 3, 1),
                k_pause(),
                k_cancel(1, 0),
                k_cancel(2, 0),
                k_cancel(0, 0),
                k_cancel(1, 0),
            ],
        ),
        (
            "overspend-and-zero",
            vec![
                k_lock(0, |u| u + 1, 1),
                k_lock(0, |_| 0, 1),
                k_lock(0, |u| u, 1),
                k_lock(0, |_| 1, 1),
                k_pause(),
                k_cancel(0, 0),
                k_lock(0, |_| 1, 1),
            ],
        ),
        (
            "two-locks-staggered",
            vec![
                k_lock(0, |_| 4, 2),
                k_lock(1, |_| 5, 1),
                k_cancel(0, 0),
                k_cancel(1, 1),
                k_pause(),
                k_cancel(0, 0),
                k_cancel(1, 1),
                k_cancel(0, 0),
            ],
        ),
        (
            "cancel-missing",
            vec![
                k_cancel(0, 0),
                k_cancel(2, 3),
                k_lock(2, |_| 1, 1),
                k_cancel(2, 1),
            ],
        ),
    ]
}

fn lock_random(seed: u64, length: usize) -> Vec<LockStep> {
    let mut rng = WyRand::from_seed(seed);
    let mut steps = Vec::with_capacity(length);
    for _ in 0..length {
        let by = rng.range_u64(0, 3) as usize;
        let id = rng.range_u64(0, 3) as usize;
        let periods = 1 + rng.range_u64(0, 2) as i64;
        let units = 1 + rng.range_u64(0, 4);
        match rng.range_u64(0, 5) {
            0 => steps.push(k_pause()),
            1 | 2 => steps.push(k_lock(by, move |_| units, periods)),
            3 => steps.push(k_lock(by, |u| u + 1, periods)),
            _ => {
                let use_owner = rng.range_u64(0, 2) != 0;
                steps.push(Box::new(move |n| {
                    let caller = if use_owner {
                        n.owners.get(id).copied().unwrap_or(by)
                    } else {
                        by
                    };
                    EscrowCall {
                        kind: 'X',
                        claim: false,
                        cancel: false,
                        from: caller,
                        payee: 0,
                        amount: 0,
                        expiry: 0,
                        id,
                        key: false,
                    }
                }));
            }
        }
    }
    steps
}

// =============================================================================
// Tests
// =============================================================================

#[test]
fn bend_escrow_htlc_parity() {
    let mut results: Vec<EscrowResult> = escrow_scripted()
        .into_iter()
        .map(|(name, steps)| run_htlc_ptlc_scenario(false, name, &steps))
        .collect();
    for seed in 1u64..=8 {
        let steps = escrow_random(10_000 + seed, 14);
        results.push(run_htlc_ptlc_scenario(
            false,
            &format!("rand-{seed}"),
            &steps,
        ));
    }
    verify_escrow_results("htlc", &results);
}

#[test]
fn bend_escrow_ptlc_parity() {
    let mut results: Vec<EscrowResult> = escrow_scripted()
        .into_iter()
        .map(|(name, steps)| run_htlc_ptlc_scenario(true, name, &steps))
        .collect();
    for seed in 1u64..=6 {
        let steps = escrow_random(20_000 + seed, 14);
        results.push(run_htlc_ptlc_scenario(
            true,
            &format!("rand-{seed}"),
            &steps,
        ));
    }
    verify_escrow_results("ptlc", &results);
}

#[test]
fn bend_escrow_stake_pre_and_post_dp_parity() {
    let mut pre_results: Vec<EscrowResult> = lock_scripted()
        .into_iter()
        .map(|(name, steps)| run_lock_scenario(true, false, name, &steps))
        .collect();
    let mut post_results: Vec<EscrowResult> = lock_scripted()
        .into_iter()
        .map(|(name, steps)| run_lock_scenario(true, true, name, &steps))
        .collect();
    for seed in 1u64..=6 {
        let pre_steps = lock_random(30_000 + seed, 12);
        let post_steps = lock_random(30_000 + seed, 12);
        pre_results.push(run_lock_scenario(
            true,
            false,
            &format!("rand-{seed}"),
            &pre_steps,
        ));
        post_results.push(run_lock_scenario(
            true,
            true,
            &format!("rand-{seed}"),
            &post_steps,
        ));
    }
    verify_escrow_results("stake-pre-dp", &pre_results);
    verify_escrow_results("stake-post-dp", &post_results);
}

#[test]
fn bend_escrow_fusion_parity() {
    let mut results: Vec<EscrowResult> = lock_scripted()
        .into_iter()
        .map(|(name, steps)| run_lock_scenario(false, false, name, &steps))
        .collect();
    for seed in 1u64..=6 {
        let steps = lock_random(40_000 + seed, 12);
        results.push(run_lock_scenario(
            false,
            false,
            &format!("rand-{seed}"),
            &steps,
        ));
    }
    verify_escrow_results("fusion", &results);
}
