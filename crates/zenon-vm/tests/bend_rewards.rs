//! Live differential parity between the formal Bend 2.0.40 `rewards` model
//! (`test/bend/rewards/{rewards,trace}.bend`, 53 Lean-verified laws) and the real Rust
//! `zenon-vm` + `zenon-chain` + `zenon-consensus` + `zenon-store` reward & delegation contracts
//! (`Pillar`, `Sentinel`, `Stake`, `Common::CollectReward`, `EpochRewardTermsSpork`,
//! `DynamicPlasmaSpork` epoch-ratchet cap) with zero `zenon-genesis` or `zenon-node` deps:
//!
//! 1. `bend_rewards_delegation_conservation`: epoch delegation snapshot isolation (`AdvanceEpoch`
//!    -> `Undelegate` -> duplicate `Undelegate` refused -> `SettlePillar` uses epoch-0 snapshot ->
//!    `Delegate` to Pillar 1 -> `Delegate` to unknown Pillar refused).
//! 2. `bend_rewards_double_claim_and_contract_isolation`: real `Stake` + `Pillar` per-contract
//!    `RewardDeposit` isolation (zero-deposit `Collect` refused -> settle both -> `Collect(Pillar)`
//!    accepted, repeat refused -> `Collect(Stake)` still accepted, repeat refused).
//! 3. `bend_rewards_revoked_sentinel_uptime_and_epoch_terms`: real `EpochRewardTermsSpork` +
//!    two real `Sentinel`s (`280s/300s > 90%` revoked mid-epoch vs exact `270s/300s == 90%`
//!    ineligible), non-owner/repeat revoke refusals, `UpdatePillar` non-owner & `>100` refusals,
//!    and scheduled `eff_epoch = cur_epoch + 1` split changes with revoked sentinels earning 0 in
//!    later epochs.
//! 4. `bend_rewards_epoch_ratchet_dp_cap`: real `DynamicPlasmaSpork` (`max_reward_epochs_per_call
//!    = 2`) capping multi-epoch `Stake` catch-up at 2 epochs per call and accepting 0-due no-ops.

#![forbid(unsafe_code)]

use std::collections::{HashMap, HashSet};
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::Duration;

use zenon_abi::abi::{AbiValue, GoString};
use zenon_abi::constants::{
    pillar_reward_per_momentum_for_params, sentinel_reward_for_epoch, stake_qsr_reward_per_epoch,
    VmError, SENTINEL_QSR_DEPOSIT_AMOUNT, SENTINEL_ZNN_REGISTER_AMOUNT,
};
use zenon_abi::definition::{
    self, DefinitionError, DelegationInfo, FusedAmount, PillarInfo, Spork, ABI_COMMON, ABI_PILLARS,
    ABI_SENTINEL, ABI_STAKE, COLLECT_REWARD_METHOD_NAME, DELEGATE_METHOD_NAME,
    DEPOSIT_QSR_METHOD_NAME, NORMAL_PILLAR_TYPE, REGISTER_SENTINEL_METHOD_NAME,
    REVOKE_SENTINEL_METHOD_NAME, STAKE_METHOD_NAME, UNDELEGATE_METHOD_NAME, UPDATE_METHOD_NAME,
    UPDATE_PILLAR_METHOD_NAME,
};
use zenon_chain::momentum::MomentumStore;
use zenon_chain::{Chain, Genesis};
use zenon_common::bytes::bytes_to_uint64;
use zenon_common::crypto::{ed25519_pubkey_to_address, ed25519_public_key, ed25519_sign};
use zenon_common::fs_lock::ScratchDir;
use zenon_common::math::{WireInt, I512, U256};
use zenon_common::params::{ProtocolParams, SporkKind};
use zenon_common::time::{unix_secs_to_system_time, Clock, MockClock};
use zenon_common::types::{
    AccountHeader, Address, Hash, ZenonTokenStandard, EMBEDDED_CONTRACTS, PILLAR_CONTRACT,
    PLASMA_CONTRACT, QSR_TOKEN_STANDARD, SENTINEL_CONTRACT, SPORK_CONTRACT, STAKE_CONTRACT,
    ZNN_TOKEN_STANDARD,
};
use zenon_consensus::{Consensus, ConsensusImpl};
use zenon_nom::{
    AccountBlock, DetailedMomentum, Momentum, MomentumContent, MomentumTransaction,
    BLOCK_TYPE_GENESIS_RECEIVE, BLOCK_TYPE_USER_SEND, DYNAMIC_PLASMA_MOMENTUM_VERSION,
};
use zenon_pow::dp;
use zenon_store::{Patch, StateView, StoreConfig, VersionedStore};
use zenon_vm::{new_supervisor_with_params, GenesisVmCtx, SignFunc, Supervisor};

const CHAIN_ID: u64 = 100;
const GENESIS_UNIX: u64 = 1_600_000_200;
const BLOCK_TIME_SEC: u64 = 10;
/// 90 momentums (900s) per epoch == 3 full 30-slot consensus election ticks == 30 slots/pillar.
const MOMENTUMS_PER_EPOCH: u64 = 90;
const EPOCH_DURATION_SECS: u64 = MOMENTUMS_PER_EPOCH * BLOCK_TIME_SEC;
/// `500 ZNN` in smallest units (`10^8`); all genesis balances & stake amounts are multiples of this.
const ZNN_MODEL_UNIT: u64 = 500 * 100_000_000;
const INITIAL_FUSED_QSR: u64 = 1_000 * 100_000_000;
const STATUS_SUCCESS: u64 = 1;

const PILLAR_NAMES: [&str; 3] = ["Pillar1", "Pillar2", "Pillar3"];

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

fn run_bend_rewards(name: &str, program: &str, expected_lines: usize) -> Vec<String> {
    let here = bend_dir();
    let scratch =
        ScratchDir::new(&format!("zenon_vm_bend_rewards_{name}")).expect("create scratch dir");
    for (dir, files) in [
        ("ledger", ["ledger.bend", "trace.bend"]),
        ("rewards", ["rewards.bend", "trace.bend"]),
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

fn znn_to_model(znn: U256) -> u64 {
    let (q, rem) = znn.div_rem_u64(ZNN_MODEL_UNIT);
    assert_eq!(rem, 0, "ZNN balance {znn} must be a multiple of 500 ZNN");
    q.low_u64()
}

fn i512_to_u64(v: I512) -> u64 {
    assert!(!v.is_negative(), "negative reward deposit {v}");
    v.abs().try_narrow::<4>().expect("fits U256").low_u64()
}

// =============================================================================
// Deterministic Keys & Real Multi-Pillar Genesis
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
            *b = tag.wrapping_mul(41).wrapping_add(i as u8);
        }
        let public = ed25519_public_key(&seed);
        let address = ed25519_pubkey_to_address(&public);
        Self {
            seed,
            public,
            address,
        }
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

struct RewardsGenesis {
    chain_id: u64,
    tx: MomentumTransaction,
}

impl Genesis for RewardsGenesis {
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

/// Account layout (indices 0..n):
/// - `0..=2`: `Pillar1`, `Pillar2`, `Pillar3` (`30` units = `15,000 ZNN`, self-delegated)
/// - `3..=7`: `User1..User5` (`4, 2, 6, 2, 4` units; delegated to Pillars `0, 0, 1, 2, 2`)
/// - `8..`: extra undelegated accounts (`20` units = `10,000 ZNN` + `100,000 QSR` for sentinel setup)
const DEFAULT_DELS: [(usize, usize); 8] = [
    (0, 0),
    (1, 1),
    (2, 2),
    (3, 0),
    (4, 0),
    (5, 1),
    (6, 2),
    (7, 2),
];

fn default_dels_bend() -> &'static str {
    "[R.Delegation{0n, 0n}, R.Delegation{1n, 1n}, R.Delegation{2n, 2n}, R.Delegation{3n, 0n}, R.Delegation{4n, 0n}, R.Delegation{5n, 1n}, R.Delegation{6n, 2n}, R.Delegation{7n, 2n}]"
}

fn default_znn_units(idx: usize) -> u64 {
    match idx {
        0..=2 => 30, // 15,000 ZNN per pillar
        3 => 4,      // 2,000 ZNN
        4 => 2,      // 1,000 ZNN
        5 => 6,      // 3,000 ZNN
        6 => 2,      // 1,000 ZNN
        7 => 4,      // 2,000 ZNN
        _ => 20,     // 10,000 ZNN for extra sentinel owners
    }
}

impl RewardsGenesis {
    fn build(
        accounts: &[TestKey],
        active_sporks: &[(Hash, &str)],
        params: &Arc<ProtocolParams>,
    ) -> Arc<Self> {
        let mut entries = Vec::new();
        for (idx, kp) in accounts.iter().enumerate() {
            let znn = U256::from_u64(default_znn_units(idx) * ZNN_MODEL_UNIT);
            let qsr = if idx >= 8 {
                SENTINEL_QSR_DEPOSIT_AMOUNT
                    .checked_mul_u64(2)
                    .expect("qsr mul")
            } else {
                U256::ZERO
            };
            entries.push(build_genesis_account_block(
                kp.address,
                CHAIN_ID,
                params,
                |ctx| {
                    ctx.set_balance(ZNN_TOKEN_STANDARD, znn)
                        .expect("seed account ZNN");
                    if !qsr.is_zero() {
                        ctx.set_balance(QSR_TOKEN_STANDARD, qsr)
                            .expect("seed account QSR");
                    }
                },
            ));
        }

        entries.push(build_genesis_account_block(
            PLASMA_CONTRACT,
            CHAIN_ID,
            params,
            |ctx| {
                let mut storage = ctx.storage_mut();
                for kp in accounts {
                    FusedAmount {
                        beneficiary: kp.address,
                        amount: I512::from_u64(INITIAL_FUSED_QSR),
                    }
                    .save(&mut storage)
                    .expect("seed fused plasma");
                }
            },
        ));

        entries.push(build_genesis_account_block(
            PILLAR_CONTRACT,
            CHAIN_ID,
            params,
            |ctx| {
                let mut storage = ctx.storage_mut();
                for (pid, &pname) in PILLAR_NAMES.iter().enumerate() {
                    let owner = accounts[pid].address;
                    PillarInfo {
                        name: GoString::from(pname),
                        block_producing_address: owner,
                        reward_withdraw_address: owner,
                        stake_address: owner,
                        amount: I512::from_u64(30 * ZNN_MODEL_UNIT),
                        registration_time: GENESIS_UNIX as i64,
                        revoke_time: 0,
                        give_block_reward_percentage: 0,
                        give_delegate_reward_percentage: 100,
                        pillar_type: NORMAL_PILLAR_TYPE,
                    }
                    .save(&mut storage)
                    .expect("seed PillarInfo");
                }
                for &(backer_idx, pid) in &DEFAULT_DELS {
                    DelegationInfo {
                        backer: accounts[backer_idx].address,
                        name: GoString::from(PILLAR_NAMES[pid]),
                    }
                    .save(&mut storage)
                    .expect("seed DelegationInfo");
                }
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
                        .expect("seed active spork");
                    }
                },
            ));
        }

        let mut mom_store = MomentumStore::new_overlay(None, StateView::Empty, Arc::clone(params));
        let mut headers = Vec::with_capacity(entries.len());
        for (header, patch) in entries {
            mom_store
                .add_account_block_transaction(header, Some(&patch))
                .expect("apply genesis block");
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
// Real Rewards Chain + Consensus + Supervisor Harness
// =============================================================================

struct RewardsHarness {
    _scratch: ScratchDir,
    accounts: Vec<TestKey>,
    keys_by_addr: HashMap<Address, usize>,
    clock: Arc<MockClock>,
    params: Arc<ProtocolParams>,
    chain: Arc<Chain>,
    consensus: Arc<ConsensusImpl>,
    sup: Supervisor,
    payouts: Vec<u64>,
    cur_epoch: u64,
    marks: String,
    actions: Vec<String>,
}

fn rewards_base_params() -> ProtocolParams {
    ProtocolParams::alphanet()
        .with_epoch_duration(Duration::from_secs(EPOCH_DURATION_SECS))
        .with_reward_time_limit(0)
        .with_update_min_num_momentums(1)
        .with_embedded_w_update(Vec::new())
        .with_receiver_mismatch_enforcement_height(0)
}

impl RewardsHarness {
    fn new(
        tag: &str,
        num_accounts: usize,
        active_sporks: &[(SporkKind, Hash, &str)],
        mutate_params: impl FnOnce(ProtocolParams) -> ProtocolParams,
    ) -> Self {
        let scratch =
            ScratchDir::new(&format!("zenon_vm_rewards_node_{tag}")).expect("create node scratch");
        let accounts: Vec<TestKey> = (0..num_accounts)
            .map(|i| TestKey::from_tag((i + 1) as u8))
            .collect();
        let keys_by_addr: HashMap<Address, usize> = accounts
            .iter()
            .enumerate()
            .map(|(i, kp)| (kp.address, i))
            .collect();
        let clock = Arc::new(MockClock::from_unix(GENESIS_UNIX as i64));

        let mut base = rewards_base_params().with_clock(Arc::clone(&clock) as Arc<dyn Clock>);
        for &(kind, id, _) in active_sporks {
            base = base.with_spork_override(kind, id);
        }
        let params = Arc::new(mutate_params(base));

        let spork_records: Vec<(Hash, &str)> = active_sporks
            .iter()
            .map(|&(_, id, name)| (id, name))
            .collect();
        let genesis = RewardsGenesis::build(&accounts, &spork_records, &params);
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

        let mut h = Self {
            _scratch: scratch,
            accounts,
            keys_by_addr,
            clock,
            params,
            chain,
            consensus,
            sup,
            payouts: vec![0u64; num_accounts],
            cur_epoch: 0,
            marks: String::new(),
            actions: Vec::new(),
        };
        // Advance to height 2 so all genesis sporks are active in ChainCache.
        h.tick();
        if !active_sporks.is_empty() {
            let cache = h
                .chain
                .get_frontier_cache_store()
                .expect("frontier cache store");
            for &(kind, _, name) in active_sporks {
                let spork = match kind {
                    SporkKind::DynamicPlasma => h.params.spork_ids.dynamic_plasma,
                    SporkKind::EpochRewardTerms => h.params.spork_ids.epoch_reward_terms,
                    _ => continue,
                };
                assert!(
                    cache.is_spork_active(&spork).expect("spork active check"),
                    "spork {name} must be enforced at height 2"
                );
            }
        }
        h
    }

    fn frontier_height(&self) -> u64 {
        self.chain
            .get_frontier_momentum_store()
            .expect("frontier momentum store")
            .identifier()
            .expect("frontier id")
            .height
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
        let next_ts = prev.timestamp_unix + BLOCK_TIME_SEC;
        let next_time = unix_secs_to_system_time(next_ts as i64);
        self.clock.set(next_time);

        let producer_addr = self
            .consensus
            .get_momentum_producer(next_time)
            .expect("elected producer");
        let producer_idx = self.keys_by_addr[&producer_addr];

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
                timestamp: Some(next_time),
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
                timestamp: Some(next_time),
                content,
                ..Momentum::default()
            }
        };
        momentum.ensure_cache();
        let mut detailed = DetailedMomentum {
            momentum,
            account_blocks: blocks,
        };
        let signer = self.accounts[producer_idx].signer();
        let tx = self
            .sup
            .generate_momentum(&mut detailed, Some(&*signer))
            .expect("generate_momentum");
        {
            let guard = self.chain.acquire_insert("bend rewards tick");
            self.chain
                .add_momentum_transaction(&guard, tx)
                .expect("add_momentum_transaction");
            self.chain
                .update_cache(&guard, &detailed, None)
                .expect("update_cache");
        }

        // Auto-generate embedded ContractReceive blocks.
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
                    let _guard = self.chain.acquire_insert("bend rewards auto-receive");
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
                                .expect("send exists");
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
                        let guard = self.chain.acquire_insert("bend rewards insert auto");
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

    fn tick_to_height(&mut self, target_height: u64) {
        while self.frontier_height() < target_height {
            self.tick();
        }
    }

    fn send_contract_call(
        &mut self,
        caller_idx: usize,
        contract: Address,
        token: ZenonTokenStandard,
        amount: U256,
        data: Vec<u8>,
    ) -> bool {
        let kp = &self.accounts[caller_idx];
        let mut template = AccountBlock {
            block_type: BLOCK_TYPE_USER_SEND,
            address: kp.address,
            to_address: contract,
            token_standard: token,
            amount: WireInt::from_u256(amount),
            data,
            ..AccountBlock::default()
        };
        let signer = kp.signer();
        let tx = match self
            .sup
            .generate_from_template(&mut template, Some(&*signer))
        {
            Ok(tx) => tx,
            Err(_) => return false,
        };
        let hash = tx.block.hash;
        {
            let guard = self.chain.acquire_insert("bend rewards send");
            if self
                .chain
                .add_account_block_transaction(&guard, tx)
                .is_err()
            {
                return false;
            }
        }
        self.tick();
        self.tick();
        let mom_store = self
            .chain
            .get_frontier_momentum_store()
            .expect("frontier momentum store");
        let Some(recv) = mom_store
            .get_block_which_receives(hash)
            .expect("get_block_which_receives")
        else {
            return false;
        };
        bytes_to_uint64(&recv.data) == STATUS_SUCCESS
    }

    fn call_contract(&mut self, caller_idx: usize, contract: Address, data: Vec<u8>) -> bool {
        self.send_contract_call(caller_idx, contract, ZNN_TOKEN_STANDARD, U256::ZERO, data)
    }

    fn znn_model(&self) -> Vec<u64> {
        self.accounts
            .iter()
            .map(|kp| {
                let bal = self
                    .chain
                    .get_frontier_account_store(kp.address)
                    .get_balance(ZNN_TOKEN_STANDARD)
                    .expect("get_balance");
                znn_to_model(bal)
            })
            .collect()
    }

    fn total_delegated_model(&self) -> u64 {
        let znns = self.znn_model();
        let store = self.chain.get_frontier_account_store(PILLAR_CONTRACT);
        let storage = store.storage();
        let mut total = 0u64;
        for (i, kp) in self.accounts.iter().enumerate() {
            if let Ok(info) = definition::get_delegation_info(&storage, kp.address) {
                if !info.name.is_empty() {
                    total += znns[i];
                }
            }
        }
        total
    }

    fn contract_settled_epoch_count(&self, contract: Address) -> u64 {
        let store = self.chain.get_frontier_account_store(contract);
        let le =
            definition::get_last_epoch_update(&store.storage()).expect("get_last_epoch_update");
        (le.last_epoch + 1) as u64
    }

    fn reward_deposits(&self, contract: Address, use_qsr: bool) -> Vec<u64> {
        let store = self.chain.get_frontier_account_store(contract);
        let storage = store.storage();
        self.accounts
            .iter()
            .map(
                |kp| match definition::get_reward_deposit(&storage, &kp.address) {
                    Ok(dep) => i512_to_u64(if use_qsr { dep.qsr } else { dep.znn }),
                    Err(DefinitionError::Vm(VmError::DataNonExistent)) => 0,
                    Err(err) => panic!("get_reward_deposit failed: {err}"),
                },
            )
            .collect()
    }

    fn pillar_deps(&self) -> Vec<u64> {
        self.reward_deposits(PILLAR_CONTRACT, false)
    }

    fn sentinel_deps(&self) -> Vec<u64> {
        self.reward_deposits(SENTINEL_CONTRACT, false)
    }

    fn stake_deps(&self) -> Vec<u64> {
        self.reward_deposits(STAKE_CONTRACT, true)
    }

    /// Reads exact `(produced, expected)` per pillar (`0..3`) for `epoch` directly from consensus.
    fn pillar_epoch_stats(&self, epoch: u64) -> [(u64, u64); 3] {
        let stats = self
            .consensus
            .frontier_pillar_reader()
            .epoch_stats(epoch)
            .expect("epoch_stats")
            .expect("epoch_stats present");
        let mut out = [(0u64, 0u64); 3];
        for (pid, &pname) in PILLAR_NAMES.iter().enumerate() {
            if let Some(d) = stats.pillars.get(pname) {
                out[pid] = (d.block_num, d.expected_block_num);
            }
        }
        out
    }

    fn pillar_entities_bend(&self, stats: [(u64, u64); 3]) -> String {
        let items: Vec<String> = stats
            .iter()
            .enumerate()
            .map(|(pid, &(prod, exp))| {
                format!(
                    "R.Entity{{{}n, R.Pillar{{}}, {}n, True{{}}, None{{}}, True{{}}, {}n, {}n, 0n, 0n, 0n, 100n}}",
                    pid, pid, prod, exp
                )
            })
            .collect();
        items.join(", ")
    }

    fn pillar_budgets(&self, epoch: u64, stats: [(u64, u64); 3]) -> (u64, u64) {
        let total_prod: u64 = stats.iter().map(|&(p, _)| p).sum();
        let total_exp: u64 = stats.iter().map(|&(_, e)| e).sum();
        let (del_per_mom, prod_per_mom) =
            pillar_reward_per_momentum_for_params(epoch, &self.params);
        (
            prod_per_mom.low_u64() * total_prod,
            del_per_mom.low_u64() * total_exp,
        )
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

    fn do_delegate(&mut self, backer_idx: usize, pillar_id: usize) {
        let p_name = if pillar_id < PILLAR_NAMES.len() {
            PILLAR_NAMES[pillar_id].to_string()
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

    fn do_update_pillar(&mut self, pillar_id: usize, caller_idx: usize, gb: u8, gd: u8) {
        let p_name = PILLAR_NAMES[pillar_id];
        let owner = self.accounts[pillar_id].address;
        let data = ABI_PILLARS
            .pack_method(
                UPDATE_PILLAR_METHOD_NAME,
                &[
                    AbiValue::String(p_name.to_string()),
                    AbiValue::Address(owner),
                    AbiValue::Address(owner),
                    AbiValue::Uint8(gb),
                    AbiValue::Uint8(gd),
                ],
            )
            .expect("pack UpdatePillar");
        let ok = self.call_contract(caller_idx, PILLAR_CONTRACT, data);
        self.marks.push(if ok { 'A' } else { 'R' });
        self.actions.push(format!(
            "R.UpdatePillar{{{}n, {}n, {}n, {}n}}",
            pillar_id, caller_idx, gb, gd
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
        let target_height = self.cur_epoch * MOMENTUMS_PER_EPOCH + 2;
        self.tick_to_height(target_height);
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
            self.payouts[acc_idx] += before;
            self.marks.push('A');
        } else {
            self.marks.push('R');
        }
        self.actions
            .push(format!("R.Collect{{R.{role}{{}}, {}n}}", acc_idx));
    }

    fn verify_against_bend(&self, tag: &str, init_state: &str) {
        let program = format!(
            "import Base\nimport ./rewards/rewards.bend as R\nimport ./rewards/trace.bend as T\n\ndef s0() -> R.State:\n  {init_state}\n\ndef a0() -> +List<R.Action>:\n  [{}]\n\ndef main() -> IO(Unit):\n  do IO<Unit>:\n    IO.print(T.Trace.run(a0(), s0()))\n",
            self.actions.join(", ")
        );
        let model_lines = run_bend_rewards(tag, &program, 1);
        let node_line = self.node_line();
        assert_eq!(
            node_line, model_lines[0],
            "[{tag}] rewards scenario diverged from Bend model:\n  node : {node_line}\n  model: {}",
            model_lines[0]
        );
    }
}

impl Drop for RewardsHarness {
    fn drop(&mut self) {
        let _ = self.consensus.stop();
        let _ = self.chain.stop();
    }
}

// =============================================================================
// Tests
// =============================================================================

#[test]
fn bend_rewards_delegation_conservation() {
    let mut r = RewardsHarness::new("del_cons", 8, &[], |p| p);
    let initial_znn = r.znn_model();

    r.do_advance_epoch();
    let stats0 = r.pillar_epoch_stats(0);
    let (bb0, db0) = r.pillar_budgets(0, stats0);
    let init_state = format!(
        "R.State{{{}, {}, Nil{{}}, [{}], Nil{{}}, 0n, 0n, 0n, 0n, R.Deposits{{Nil{{}}, Nil{{}}, Nil{{}}}}, Nil{{}}, 0n, False{{}}, False{{}}, 50n}}",
        bend_nat_list(&initial_znn),
        default_dels_bend(),
        r.pillar_entities_bend(stats0),
    );

    r.do_undelegate(3);
    r.do_undelegate(3);
    r.do_settle_pillar(bb0, db0);
    r.do_delegate(3, 1);
    r.do_delegate(3, 99);

    r.verify_against_bend("delegation-conservation", &init_state);
}

#[test]
fn bend_rewards_double_claim_and_contract_isolation() {
    let mut r = RewardsHarness::new("double_claim", 9, &[], |p| {
        p.with_stake_durations(300, 300, 3_600)
    });

    // User 3 stakes 500 ZNN for 3,600s during epoch 0, then advance & settle epoch 0 cleanly.
    let stake_data = ABI_STAKE
        .pack_method(STAKE_METHOD_NAME, &[AbiValue::Int64(3_600)])
        .expect("pack Stake");
    assert!(r.send_contract_call(
        3,
        STAKE_CONTRACT,
        ZNN_TOKEN_STANDARD,
        U256::from_u64(ZNN_MODEL_UNIT),
        stake_data,
    ));
    r.tick_to_height(MOMENTUMS_PER_EPOCH + 2);
    assert!(r.call_contract(
        3,
        PILLAR_CONTRACT,
        ABI_PILLARS.pack_method(UPDATE_METHOD_NAME, &[]).unwrap(),
    ));
    assert!(r.call_contract(
        3,
        SENTINEL_CONTRACT,
        ABI_SENTINEL.pack_method(UPDATE_METHOD_NAME, &[]).unwrap(),
    ));
    assert!(r.call_contract(
        3,
        STAKE_CONTRACT,
        ABI_STAKE.pack_method(UPDATE_METHOD_NAME, &[]).unwrap(),
    ));
    r.cur_epoch = 1;

    let initial_znn = r.znn_model();
    let initial_pdeps = r.pillar_deps();
    let initial_stdeps = r.stake_deps();

    r.do_collect("Pillar", 8);
    r.do_advance_epoch();
    let stats1 = r.pillar_epoch_stats(1);
    let (bb1, db1) = r.pillar_budgets(1, stats1);
    let stake_budget = stake_qsr_reward_per_epoch(1).low_u64();
    let entities = format!(
        "[{}, R.Entity{{3n, R.Stake{{}}, 3n, True{{}}, None{{}}, True{{}}, 1n, 0n, 0n, 0n, 0n, 0n}}]",
        r.pillar_entities_bend(stats1)
    );
    let init_state = format!(
        "R.State{{{}, {}, Nil{{}}, {}, Nil{{}}, 1n, 1n, 1n, 1n, R.Deposits{{{}, Nil{{}}, {}}}, Nil{{}}, 0n, False{{}}, False{{}}, 50n}}",
        bend_nat_list(&initial_znn),
        default_dels_bend(),
        entities,
        bend_nat_list(&initial_pdeps),
        bend_nat_list(&initial_stdeps),
    );

    r.do_settle_pillar(bb1, db1);
    r.do_settle_stake(stake_budget);
    r.do_collect("Pillar", 3);
    r.do_collect("Pillar", 3);
    r.do_collect("Stake", 3);
    r.do_collect("Stake", 3);

    r.verify_against_bend("double-claim", &init_state);
}

#[test]
fn bend_rewards_revoked_sentinel_uptime_and_epoch_terms() {
    let terms_spork_id = Hash::new(b"rewards-epoch-terms-spork");
    let mut r = RewardsHarness::new(
        "revoked_terms",
        10,
        &[(
            SporkKind::EpochRewardTerms,
            terms_spork_id,
            "epoch-reward-terms",
        )],
        |p| p.with_sentinel_lock_windows(20, 20),
    );

    // Deposit QSR for accounts 8 and 9 during epoch 0, then advance to epoch 1 start and settle
    // epoch 0 cleanly in a single momentum batch (takes only 2 ticks = 20s).
    for acc in [8usize, 9usize] {
        let dep_data = ABI_SENTINEL
            .pack_method(DEPOSIT_QSR_METHOD_NAME, &[])
            .expect("pack DepositQsr");
        assert!(r.send_contract_call(
            acc,
            SENTINEL_CONTRACT,
            QSR_TOKEN_STANDARD,
            SENTINEL_QSR_DEPOSIT_AMOUNT,
            dep_data,
        ));
    }
    r.tick_to_height(MOMENTUMS_PER_EPOCH + 1);
    for (acc, contract, data) in [
        (
            3usize,
            PILLAR_CONTRACT,
            ABI_PILLARS.pack_method(UPDATE_METHOD_NAME, &[]).unwrap(),
        ),
        (
            4usize,
            SENTINEL_CONTRACT,
            ABI_SENTINEL.pack_method(UPDATE_METHOD_NAME, &[]).unwrap(),
        ),
        (
            5usize,
            STAKE_CONTRACT,
            ABI_STAKE.pack_method(UPDATE_METHOD_NAME, &[]).unwrap(),
        ),
    ] {
        let kp = &r.accounts[acc];
        let mut tmpl = AccountBlock {
            block_type: BLOCK_TYPE_USER_SEND,
            address: kp.address,
            to_address: contract,
            token_standard: ZNN_TOKEN_STANDARD,
            amount: WireInt::ZERO,
            data,
            ..AccountBlock::default()
        };
        let signer = kp.signer();
        let tx = r
            .sup
            .generate_from_template(&mut tmpl, Some(&*signer))
            .expect("epoch 0 settle template");
        let guard = r.chain.acquire_insert("epoch 0 settle");
        r.chain
            .add_account_block_transaction(&guard, tx)
            .expect("add epoch 0 settle");
    }
    r.tick();
    r.tick();
    assert_eq!(r.contract_settled_epoch_count(PILLAR_CONTRACT), 1);
    assert_eq!(r.contract_settled_epoch_count(SENTINEL_CONTRACT), 1);
    assert_eq!(r.contract_settled_epoch_count(STAKE_CONTRACT), 1);
    r.cur_epoch = 1;

    // Register Sentinel s4 (account 8) right at epoch1_start + 30s (`870s` left in 900s epoch).
    let reg_data = ABI_SENTINEL
        .pack_method(REGISTER_SENTINEL_METHOD_NAME, &[])
        .expect("pack RegisterSentinel");
    assert!(r.send_contract_call(
        8,
        SENTINEL_CONTRACT,
        ZNN_TOKEN_STANDARD,
        SENTINEL_ZNN_REGISTER_AMOUNT,
        reg_data.clone(),
    ));

    // Register Sentinel s5 (account 9) so registration_timestamp == epoch1_start + 90s
    // -> active for EXACT 810s / 900s == 90.0% (strict `> 90%` rejects it!).
    let epoch1_start = GENESIS_UNIX as i64 + EPOCH_DURATION_SECS as i64;
    let s5_target_reg_ts = epoch1_start + 90;
    let s5_send_height = ((s5_target_reg_ts - GENESIS_UNIX as i64) / BLOCK_TIME_SEC as i64) as u64;
    r.tick_to_height(s5_send_height);
    assert!(r.send_contract_call(
        9,
        SENTINEL_CONTRACT,
        ZNN_TOKEN_STANDARD,
        SENTINEL_ZNN_REGISTER_AMOUNT,
        reg_data,
    ));

    let s4 = {
        let store = r.chain.get_frontier_account_store(SENTINEL_CONTRACT);
        definition::get_sentinel_info_by_owner(&store.storage(), r.accounts[8].address)
            .expect("s4 info")
            .expect("s4 exists")
    };
    let s5 = {
        let store = r.chain.get_frontier_account_store(SENTINEL_CONTRACT);
        definition::get_sentinel_info_by_owner(&store.storage(), r.accounts[9].address)
            .expect("s5 info")
            .expect("s5 exists")
    };
    assert_eq!(s5.registration_timestamp, s5_target_reg_ts);

    // Position frontier so `do_revoke_sentinel(3, 8)` (the 2nd call, after non-owner refusal takes
    // 2 ticks = 20s) executes at `s4.registration_timestamp + 820s`:
    //   - `820s / 900s = 91.1% > 90%` (strictly eligible in epoch 1!)
    //   - `820 % 40 == 20 >= 20` (inside revocable window `[20, 40) mod 40`!)
    let rev4_delta: i64 = 820;
    let rev4_ts = s4.registration_timestamp + rev4_delta;
    let rev4_target_height = ((rev4_ts - GENESIS_UNIX as i64) / BLOCK_TIME_SEC as i64) as u64 - 2;
    r.tick_to_height(rev4_target_height);

    let initial_znn = r.znn_model();
    let initial_pdeps = r.pillar_deps();

    r.do_revoke_sentinel(3, 3);
    r.do_revoke_sentinel(3, 8);
    r.do_revoke_sentinel(3, 8);
    let s4_after = {
        let store = r.chain.get_frontier_account_store(SENTINEL_CONTRACT);
        definition::get_sentinel_info_by_owner(&store.storage(), r.accounts[8].address)
            .expect("s4 after revoke")
            .expect("s4 still exists")
    };
    assert_eq!(
        s4_after.revoke_timestamp - s4_after.registration_timestamp,
        rev4_delta,
        "s4 must revoke at exact rev4_delta={rev4_delta}s (>90% of 900s)"
    );
    let s4_active_secs = rev4_delta as u64;

    r.do_advance_epoch();
    r.do_revoke_sentinel(4, 9);
    r.do_update_pillar(0, 3, 0, 0);
    r.do_update_pillar(0, 0, 101, 0);
    r.do_update_pillar(0, 0, 0, 0);

    let stats1 = r.pillar_epoch_stats(1);
    let (bb, db) = r.pillar_budgets(1, stats1);
    let (sent_znn, _) = sentinel_reward_for_epoch(1);
    let sent_budget = sent_znn.low_u64();

    r.do_settle_pillar(bb, db);
    r.do_settle_sentinel(sent_budget);
    r.do_advance_epoch();
    r.do_advance_epoch();
    r.do_settle_pillar(bb, db);
    r.do_settle_sentinel(sent_budget);

    let epoch2_start = epoch1_start + EPOCH_DURATION_SECS as i64;
    let s5_active_secs = (epoch2_start - s5.registration_timestamp) as u64;
    assert_eq!(
        s5_active_secs, 810,
        "s5 must have exact 90.0% uptime (810/900s)"
    );
    let entities = format!(
        "[{}, R.Entity{{3n, R.Sentinel{{}}, 8n, True{{}}, None{{}}, True{{}}, 1n, 0n, {}n, {}n, 0n, 0n}}, R.Entity{{4n, R.Sentinel{{}}, 9n, True{{}}, None{{}}, True{{}}, 1n, 0n, {}n, {}n, 0n, 0n}}]",
        r.pillar_entities_bend(stats1),
        s4_active_secs,
        EPOCH_DURATION_SECS,
        s5_active_secs,
        EPOCH_DURATION_SECS,
    );
    let init_state = format!(
        "R.State{{{}, {}, Nil{{}}, {}, Nil{{}}, 1n, 1n, 1n, 1n, R.Deposits{{{}, Nil{{}}, Nil{{}}}}, Nil{{}}, 0n, False{{}}, True{{}}, 50n}}",
        bend_nat_list(&initial_znn),
        default_dels_bend(),
        entities,
        bend_nat_list(&initial_pdeps),
    );
    r.verify_against_bend("revoked-gets-zero", &init_state);
}

#[test]
fn bend_rewards_epoch_ratchet_dp_cap() {
    let dp_spork_id = Hash::new(b"rewards-dp-ratchet-spork");
    let mut r = RewardsHarness::new(
        "epoch_ratchet",
        8,
        &[(SporkKind::DynamicPlasma, dp_spork_id, "dynamic-plasma")],
        |mut p| {
            p = p.with_stake_durations(300, 300, 3_600);
            p.max_reward_epochs_per_call = 2;
            p
        },
    );

    // User 3 stakes 500 ZNN during epoch 0.
    let stake_data = ABI_STAKE
        .pack_method(STAKE_METHOD_NAME, &[AbiValue::Int64(3_600)])
        .expect("pack Stake");
    assert!(r.send_contract_call(
        3,
        STAKE_CONTRACT,
        ZNN_TOKEN_STANDARD,
        U256::from_u64(ZNN_MODEL_UNIT),
        stake_data,
    ));

    let initial_znn = r.znn_model();
    let stake_budget = stake_qsr_reward_per_epoch(0).low_u64();

    // 0 epochs due -> accepted no-op; then advance 3 epochs -> settle caps at 2, then 1, then 0.
    r.do_settle_stake(stake_budget);
    r.do_advance_epoch();
    r.do_advance_epoch();
    r.do_advance_epoch();
    r.do_settle_stake(stake_budget);
    r.do_settle_stake(stake_budget);
    r.do_settle_stake(stake_budget);

    let stats0 = r.pillar_epoch_stats(0);
    let entities = format!(
        "[{}, R.Entity{{3n, R.Stake{{}}, 3n, True{{}}, None{{}}, True{{}}, 1n, 0n, 0n, 0n, 0n, 0n}}]",
        r.pillar_entities_bend(stats0)
    );
    let init_state = format!(
        "R.State{{{}, {}, Nil{{}}, {}, Nil{{}}, 0n, 0n, 0n, 0n, R.Deposits{{Nil{{}}, Nil{{}}, Nil{{}}}}, Nil{{}}, 0n, True{{}}, False{{}}, 2n}}",
        bend_nat_list(&initial_znn),
        default_dels_bend(),
        entities,
    );
    r.verify_against_bend("epoch-ratchet", &init_state);
}
