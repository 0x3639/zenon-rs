//! 6-node mixed-validator cluster manager (3 `go-zenon-v1` Pillars + 3 `zenon-rs` Pillars),
//! deterministic genesis/keyfile/P2P mesh setup, network partition/heal orchestration,
//! cold late-joiner launcher, and continuous chain-split / state-parity watchdog.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::time::{Duration, Instant};

use crate::shim::{Context, Result};
use k256::ecdsa::SigningKey as SecpSigningKey;
use serde::Serialize;
use serde_json::{json, Value};
use tokio::time::sleep;
use zenon_common::crypto::encode_base64_std;
use zenon_common::encoding::hex::encode_hex;
use zenon_common::math::I512;
use zenon_common::types::{
    Address, Hash, ACCELERATOR_CONTRACT, ACCELERATOR_SPORK, BRIDGE_AND_LIQUIDITY_SPORK,
    DYNAMIC_PLASMA_SPORK, EMBEDDED_REFUND_SPORK, EPOCH_REWARD_TERMS_SPORK, HTLC_SPORK,
    LIBP2P_SPORK, PILLAR_CONTRACT, PLASMA_CONTRACT, PTLC_SPORK, QSR_TOKEN_STANDARD,
    ZNN_TOKEN_STANDARD,
};
use zenon_p2p::modern::backend::peer_id_from_ecdsa;
use zenon_vm::embedded::implementation::group_a::swap::pub_key_to_key_id_hash;
use zenon_wallet::KeyStore;

use crate::compare::{now_ms, quiet_frontier, same_frontier};
use crate::nets::{end_all, spawn_node, NodeConfig};
use crate::phases_wire;
use crate::rpc_client::{
    add_amounts, coins, DiffPublishResult, RpcClient, RpcMomentum, TestAccount, ONE_COIN,
};
use crate::slots::Life;

/// Devnet-only mnemonic (never used on mainnet).
pub const TESTNET_MNEMONIC: &str = "abstract affair idle position alien fluid board ordinary exist afraid chapter wood wood guide sun walnut crew perfect place firm poverty model side million";
pub const KEYFILE_PASSWORD: &str = "adversarial-devnet";
pub const CHAIN_ID: u64 = 69;

/// The genesis lies this far back, less [`EPOCH_0_LEFT`]: the length of an epoch.
const EPOCH_SEC: i64 = 86_400;
/// Seconds of epoch 0 that are left when the net starts. Stakes, sentinels and delegations made in
/// this time earn rewards, and the first `Update()` after [`EPOCH_GRACE_SEC`] pays them.
const EPOCH_0_LEFT: i64 = 600;
/// `EpochUpdateGracePeriodSec` of go-zenon-v1.
const EPOCH_GRACE_SEC: i64 = 3_600;

const ALL_SIX: [usize; 6] = [0, 1, 2, 3, 4, 5];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum NodeImpl {
    Go,
    Rust,
}

impl std::fmt::Display for NodeImpl {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            NodeImpl::Go => f.write_str("go-zenon-v1"),
            NodeImpl::Rust => f.write_str("zenon-rs"),
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct Finding {
    pub severity: String, // "CRITICAL" | "HIGH" | "MEDIUM" | "INFO"
    pub phase: String,
    pub title: String,
    pub details: String,
}

#[derive(Debug, Clone)]
#[allow(dead_code)]
pub struct SwapKeyEntry {
    pub secp_priv: [u8; 32],
    pub pub_key_b64: String,
    pub key_id_hash: Hash,
    pub znn: I512,
    pub qsr: I512,
}

#[allow(dead_code)]
pub struct ValidatorNode {
    pub idx: usize,
    pub name: String,
    pub pillar_name: String,
    pub kind: NodeImpl,
    pub binary: PathBuf,
    pub data_dir: PathBuf,
    pub log_path: PathBuf,
    pub p2p_port: u16,
    pub http_port: u16,
    pub ws_port: u16,
    pub net_priv_hex: String,
    pub enode: String,
    pub multiaddr: String,
    pub peer_id: String,
    pub producer_addr: Address,
    pub producer_keyfile_name: String,
    pub owner_account: TestAccount,
    pub producer_account: TestAccount,
    pub rpc: RpcClient,
    pub child: Option<Child>,
    /// The processes of this run, the present one last.
    pub lives: Vec<Life>,
}

impl ValidatorNode {
    pub fn is_running(&mut self) -> bool {
        match &mut self.child {
            Some(c) => matches!(c.try_wait(), Ok(None)),
            None => false,
        }
    }

    /// How the process ended. `None`: it runs, was never started, or a signal ended it.
    pub fn exit_code(&mut self) -> Option<i32> {
        match self.child.as_mut()?.try_wait() {
            Ok(Some(status)) => status.code(),
            _ => None,
        }
    }

    pub fn pid(&self) -> Option<u32> {
        self.child.as_ref().map(Child::id)
    }

    /// Abrupt SIGKILL crash simulation.
    pub fn crash_kill9(&mut self) {
        if let Some(mut child) = self.child.take() {
            self.lives.iter_mut().for_each(Life::end);
            let _ = child.kill();
            let _ = child.wait();
        }
    }

    pub fn write_config(
        &self,
        genesis_path: &Path,
        seeders: &[String],
        bootstrap_peers: &[String],
        min_connected_peers: usize,
        p2p_backend: &str,
    ) -> Result<()> {
        NodeConfig {
            name: &self.name,
            data_dir: &self.data_dir,
            genesis: genesis_path,
            ports: [self.p2p_port, self.http_port, self.ws_port],
            seeders,
            bootstrap: bootstrap_peers,
            min_connected: min_connected_peers,
            backend: p2p_backend,
            producer: Some(&self.producer_keyfile_name),
            // Nodes say only at this level why they do not import what a peer passed on.
            log_level: if phases_wire::TARGETS.contains(&self.idx) {
                "debug"
            } else {
                "info"
            },
        }
        .write()
    }

    pub fn start(&mut self) -> Result<()> {
        if self.is_running() {
            return Ok(());
        }
        self.lives.iter_mut().for_each(Life::end);
        self.lives
            .push(Life::begin(&self.data_dir, ALL_SIX.len() - 1)?);
        self.child = Some(spawn_node(&self.binary, &self.data_dir, &self.log_path)?);
        Ok(())
    }

    pub fn clear_peerstore(&self) {
        let _ = fs::remove_dir_all(self.data_dir.join("network").join("libp2p-peerstore"));
        let _ = fs::remove_dir_all(self.data_dir.join("network").join("nodes"));
    }

    pub fn scan_log_for_panics(&self) -> Vec<String> {
        let Ok(txt) = fs::read_to_string(&self.log_path) else {
            return Vec::new();
        };
        panics(&txt)
    }
}

/// The lines of a log that tell of a panic or a fatal error.
fn panics(log: &str) -> Vec<String> {
    log.lines()
        .filter(|l| {
            let low = l.to_ascii_lowercase();
            low.contains("panic") || low.contains("fatal") || low.contains("thread '")
        })
        .map(ToOwned::to_owned)
        .collect()
}

/// The logs in `work_dir` with their length.
fn logs(work_dir: &Path) -> Result<HashMap<PathBuf, u64>> {
    let mut found = HashMap::new();
    for entry in fs::read_dir(work_dir)? {
        let path = entry?.path();
        if path.extension().is_some_and(|e| e == "log") {
            let len = fs::metadata(&path)?.len();
            found.insert(path, len);
        }
    }
    Ok(found)
}

pub struct MixedCluster {
    pub work_dir: PathBuf,
    pub genesis_path: PathBuf,
    pub genesis_hash: Hash,
    pub go_bin: PathBuf,
    pub rs_bin: PathBuf,
    /// `tools/go-v1-mixed-testnet/statedump`, which reads the database of a Go node.
    pub go_statedump: PathBuf,
    pub base_port: u16,
    genesis_time: i64,
    /// What an earlier run in the same directory had logged.
    old_logs: HashMap<PathBuf, u64>,
    /// Height of all validators since [`Self::stop_in_step`], as long as none was started.
    stopped_at: Option<u64>,
    /// The chain halts at an unknown spork, so nobody can make the slots after its last momentum.
    pub halts: bool,
    pub nodes: Vec<ValidatorNode>,
    pub spork_account: TestAccount,
    pub funder: TestAccount,
    pub users: Vec<TestAccount>,
    pub genesis_fusion_ids: Vec<(Address, Hash)>,
    pub swap_entries: Vec<SwapKeyEntry>,
    pub findings: Vec<Finding>,
    pub last_verified_height: u64,
    pub go_produced_heights: HashSet<u64>,
    pub rs_produced_heights: HashSet<u64>,
}

impl Drop for MixedCluster {
    fn drop(&mut self) {
        self.stop_all();
    }
}

pub fn deterministic_secp_key(tag: &str, idx: u8) -> SecpSigningKey {
    use sha3::{Digest, Sha3_256};
    let mut h = Sha3_256::new();
    h.update(b"zenon-mixed-testnet-netkey:");
    h.update(tag.as_bytes());
    h.update([idx]);
    let digest = h.finalize();
    SecpSigningKey::from_bytes((&digest[..]).into()).expect("valid deterministic secp256k1 key")
}

pub fn enode_pubkey_hex(sk: &SecpSigningKey) -> String {
    let encoded = sk.verifying_key().to_encoded_point(false);
    let bytes = encoded.as_bytes();
    assert_eq!(bytes.len(), 65);
    encode_hex(&bytes[1..65])
}

/// Writes an encrypted Zenon keystore JSON file for `ks` and returns the address of its key 0.
fn write_producer_keyfile(wallet_dir: &Path, ks: &KeyStore) -> Result<(Address, String)> {
    fs::create_dir_all(wallet_dir)?;
    let base_kp = ks
        .derive_for_index(0)
        .map_err(|e| anyhow!("derive producer key 0: {e}"))?;
    let addr = base_kp.address;
    let file_name = addr.to_string();
    let full_path = wallet_dir.join(&file_name);
    let mut kf = ks
        .encrypt(KEYFILE_PASSWORD)
        .map_err(|e| anyhow!("encrypt keyfile: {e}"))?;
    kf.write(&full_path.to_string_lossy())
        .map_err(|e| anyhow!("write keyfile: {e}"))?;
    Ok((addr, file_name))
}

impl MixedCluster {
    /// Creates a brand-new deterministic 6-node mixed testnet (3 Go + 3 Rust Pillars) under `work_dir`,
    /// or opens an existing one when `reuse_existing` is true (preserving existing chain DBs and `genesis.json`).
    pub fn create(
        work_dir: PathBuf,
        go_bin: PathBuf,
        rs_bin: PathBuf,
        go_statedump: PathBuf,
        base_port: u16,
    ) -> Result<Self> {
        Self::init(work_dir, go_bin, rs_bin, go_statedump, base_port, false)
    }

    pub fn open_existing(
        work_dir: PathBuf,
        go_bin: PathBuf,
        rs_bin: PathBuf,
        go_statedump: PathBuf,
        base_port: u16,
    ) -> Result<Self> {
        Self::init(work_dir, go_bin, rs_bin, go_statedump, base_port, true)
    }

    fn init(
        work_dir: PathBuf,
        go_bin: PathBuf,
        rs_bin: PathBuf,
        go_statedump: PathBuf,
        base_port: u16,
        reuse_existing: bool,
    ) -> Result<Self> {
        const WORKDIR_SENTINEL: &str = ".mixed_testnet_fuzzer_workdir";
        if !reuse_existing {
            if work_dir.exists() {
                let is_empty = fs::read_dir(&work_dir)
                    .with_context(|| format!("inspect workdir {:?}", work_dir))?
                    .next()
                    .is_none();
                let is_owned = work_dir.join(WORKDIR_SENTINEL).exists();
                if !is_empty && !is_owned {
                    bail!(
                        "refusing to delete non-empty --work-dir {:?} without {:?} marker; pass an empty/new directory or remove it manually",
                        work_dir,
                        WORKDIR_SENTINEL
                    );
                }
                fs::remove_dir_all(&work_dir)
                    .with_context(|| format!("clean previous workdir {:?}", work_dir))?;
            }
            fs::create_dir_all(&work_dir)?;
            fs::write(work_dir.join(WORKDIR_SENTINEL), "mixed_testnet_fuzzer\n")?;
        } else if !work_dir.join("genesis.json").exists() {
            bail!(
                "--start-phase > 1 requires existing {:?}",
                work_dir.join("genesis.json")
            );
        }

        let master_ks = KeyStore::from_mnemonic(TESTNET_MNEMONIC)
            .map_err(|e| anyhow!("load master mnemonic: {e}"))?;

        // Build 6 unique producer keystores (each gets its own deterministic entropy so index 0 is unique)
        // and owner/funder/spork/user accounts from master_ks.
        let mut nodes = Vec::with_capacity(6);
        let mut genesis_pillars = Vec::with_capacity(6);
        let mut genesis_balances: BTreeMap<Address, (I512, I512)> = BTreeMap::new();
        let mut genesis_fusions: Vec<Value> = Vec::new();
        let mut genesis_fusion_ids: Vec<(Address, Hash)> = Vec::new();

        // Add helper to accumulate balances cleanly.
        let add_bal = |map: &mut BTreeMap<Address, (I512, I512)>,
                       addr: Address,
                       znn_amt: I512,
                       qsr_amt: I512| {
            let entry = map.entry(addr).or_insert_with(|| (I512::ZERO, I512::ZERO));
            entry.0 = add_amounts(entry.0, znn_amt);
            entry.1 = add_amounts(entry.1, qsr_amt);
        };

        // Pre-fund Accelerator contract for proposal payouts.
        add_bal(
            &mut genesis_balances,
            ACCELERATOR_CONTRACT,
            coins(1_000_000),
            coins(10_000_000),
        );

        let mut total_fused_qsr = I512::ZERO;
        let mut add_genesis_fusion =
            |owner: Address, beneficiary: Address, qsr_coins: u64, tag: &str| {
                use sha3::{Digest, Sha3_256};
                let amt = coins(qsr_coins);
                let mut h = Sha3_256::new();
                h.update(b"genesis-fusion:");
                h.update(tag.as_bytes());
                let id = Hash::from_bytes_panic(&h.finalize());
                total_fused_qsr = add_amounts(total_fused_qsr, amt);
                genesis_fusion_ids.push((owner, id));
                genesis_fusions.push(json!({
                    "owner": owner.to_string(),
                    "id": id.to_string(),
                    "amount": amt.to_string().parse::<u64>().unwrap(),
                    "withdrawHeight": 1,
                    "beneficiaryAddress": beneficiary.to_string()
                }));
            };

        for i in 0..6usize {
            let kind = if i < 3 { NodeImpl::Go } else { NodeImpl::Rust };
            let short = if i < 3 {
                format!("go{}", i + 1)
            } else {
                format!("rs{}", i - 2)
            };
            let pillar_name = format!("{short}-pillar");
            let data_dir = work_dir.join(&short);
            let wallet_dir = data_dir.join("wallet");
            fs::create_dir_all(&wallet_dir)?;

            // Deterministic 16-byte entropy for this producer keystore so Go & Rust both decrypt index 0.
            let mut entropy = vec![0u8; 16];
            entropy[0] = 0xA0 + (i as u8);
            entropy[15] = 0x50 + (i as u8);
            let prod_ks = KeyStore::from_entropy(entropy)
                .map_err(|e| anyhow!("producer keystore {short}: {e}"))?;
            let producer_kp = prod_ks
                .derive_for_index(0)
                .map_err(|e| anyhow!("derive producer kp: {e}"))?;
            let (producer_addr, producer_keyfile_name) = if reuse_existing {
                let addr = producer_kp.address;
                (addr, addr.to_string())
            } else {
                write_producer_keyfile(&wallet_dir, &prod_ks)?
            };

            // Owner/stake/reward address from master mnemonic indices 10..16.
            let owner_kp = master_ks
                .derive_for_index(10 + i as u32)
                .map_err(|e| anyhow!("derive owner kp {i}: {e}"))?;
            let owner_addr = owner_kp.address;

            // Fund owner and fuse plasma for BOTH producer (for VoteByProdAddress) and owner!
            add_bal(
                &mut genesis_balances,
                owner_addr,
                coins(50_000),
                coins(500_000),
            );
            add_bal(
                &mut genesis_balances,
                producer_addr,
                coins(1_000),
                coins(50_000),
            );
            add_genesis_fusion(owner_addr, owner_addr, 20_000, &format!("owner-{i}"));
            add_genesis_fusion(owner_addr, producer_addr, 10_000, &format!("prod-{i}"));

            // Deterministic secp256k1 network key for BOTH legacy devp2p enode AND libp2p PeerID.
            let net_sk = deterministic_secp_key(&short, i as u8);
            let net_priv_hex = encode_hex(&net_sk.to_bytes());
            if !reuse_existing {
                fs::write(data_dir.join("network-private-key"), &net_priv_hex)?;
            }

            let p2p_port = base_port + (i as u16) * 10;
            let http_port = base_port + (i as u16) * 10 + 1;
            let ws_port = base_port + (i as u16) * 10 + 2;

            let enode_pk = enode_pubkey_hex(&net_sk);
            let enode = format!("enode://{enode_pk}@127.0.0.1:{p2p_port}");
            let peer_id = peer_id_from_ecdsa(&net_sk).to_string();
            let multiaddr = format!("/ip4/127.0.0.1/tcp/{p2p_port}/p2p/{peer_id}");

            genesis_pillars.push(json!({
                "Name": pillar_name,
                "BlockProducingAddress": producer_addr.to_string(),
                "RewardWithdrawAddress": owner_addr.to_string(),
                "StakeAddress": owner_addr.to_string(),
                "Amount": 1_500_000_000_000u64, // 15,000 ZNN
                "RegistrationTime": 0,
                "RevokeTime": 0,
                "GiveBlockRewardPercentage": 0,
                "GiveDelegateRewardPercentage": 100,
                "PillarType": 1
            }));

            let rpc = RpcClient::new(&short, http_port, ws_port);
            nodes.push(ValidatorNode {
                idx: i,
                name: short.clone(),
                pillar_name,
                kind,
                binary: match kind {
                    NodeImpl::Go => go_bin.clone(),
                    NodeImpl::Rust => rs_bin.clone(),
                },
                data_dir: data_dir.clone(),
                log_path: work_dir.join(format!("{short}.log")),
                p2p_port,
                http_port,
                ws_port,
                net_priv_hex,
                enode,
                multiaddr,
                peer_id,
                producer_addr,
                producer_keyfile_name,
                owner_account: TestAccount::new(format!("{short}-owner"), owner_kp, CHAIN_ID),
                producer_account: TestAccount::new(
                    format!("{short}-producer"),
                    producer_kp,
                    CHAIN_ID,
                ),
                rpc,
                child: None,
                lives: Vec::new(),
            });
        }

        // Pillar contract MUST hold exactly 6 * 15,000 ZNN = 90,000 ZNN.
        add_bal(
            &mut genesis_balances,
            PILLAR_CONTRACT,
            coins(6 * 15_000),
            I512::ZERO,
        );

        // Dedicated SporkAddress (index 20) + Funder (index 21) + 24 user accounts (indices 30..54).
        let spork_kp = master_ks
            .derive_for_index(20)
            .map_err(|e| anyhow!("derive spork kp: {e}"))?;
        let spork_account = TestAccount::new("spork-admin", spork_kp, CHAIN_ID);
        add_bal(
            &mut genesis_balances,
            spork_account.address,
            coins(50_000),
            coins(500_000),
        );
        add_genesis_fusion(
            spork_account.address,
            spork_account.address,
            20_000,
            "spork-admin",
        );

        let funder_kp = master_ks
            .derive_for_index(21)
            .map_err(|e| anyhow!("derive funder kp: {e}"))?;
        let funder = TestAccount::new("funder", funder_kp, CHAIN_ID);
        add_bal(
            &mut genesis_balances,
            funder.address,
            coins(500_000),
            coins(5_000_000),
        );
        add_genesis_fusion(funder.address, funder.address, 50_000, "funder");

        let mut users = Vec::new();
        for u in 0..24u32 {
            let kp = master_ks
                .derive_for_index(30 + u)
                .map_err(|e| anyhow!("derive user {u}: {e}"))?;
            let acct = TestAccount::new(format!("user-{u}"), kp, CHAIN_ID);
            // Leave user-18 and user-19 with ZERO fused plasma (PoW-only & stale-ack test accounts!).
            // Users 20 to 23 earn the rewards of epoch 0 (phase 1).
            if !(18..20).contains(&u) {
                add_bal(
                    &mut genesis_balances,
                    acct.address,
                    coins(50_000),
                    coins(500_000),
                );
                // Give user-0..15 generous genesis fusion (`withdrawHeight = 1`, cancellable immediately!)
                if !(16..20).contains(&u) {
                    add_genesis_fusion(acct.address, acct.address, 15_000, &format!("user-{u}"));
                }
            } else if u == 18 {
                // PoW-only funded user with 0 fused plasma!
                add_bal(
                    &mut genesis_balances,
                    acct.address,
                    coins(10_000),
                    coins(100_000),
                );
            }
            // user-19 stays completely unfunded/unseen at genesis (for S-7 fresh-account stale-ack test!).
            users.push(acct);
        }

        // Plasma contract MUST hold exact sum of genesis fusions!
        add_bal(
            &mut genesis_balances,
            PLASMA_CONTRACT,
            I512::ZERO,
            total_fused_qsr,
        );

        // Two deterministic SwapConfig entries so we can test live Swap.RetrieveAssets!
        let mut swap_entries = Vec::new();
        let mut swap_json_entries = Vec::new();
        for s_idx in 0..2u8 {
            let sk = deterministic_secp_key("swap-legacy", s_idx);
            let uncompressed = sk.verifying_key().to_encoded_point(false);
            let pub_bytes = uncompressed.as_bytes();
            let pub_key_b64 = encode_base64_std(pub_bytes);
            let key_id_hash = pub_key_to_key_id_hash(pub_bytes);
            let znn_amt = coins(500);
            let qsr_amt = coins(5_000);
            let mut priv_arr = [0u8; 32];
            priv_arr.copy_from_slice(&sk.to_bytes());
            swap_entries.push(SwapKeyEntry {
                secp_priv: priv_arr,
                pub_key_b64,
                key_id_hash,
                znn: znn_amt,
                qsr: qsr_amt,
            });
            swap_json_entries.push(json!({
                "keyIdHash": key_id_hash.to_string(),
                "znn": (500 * ONE_COIN),
                "qsr": (5_000 * ONE_COIN)
            }));
        }

        // Compute exact ZNN and QSR totalSupply = sum of all GenesisBlocks balances.
        let mut total_znn = I512::ZERO;
        let mut total_qsr = I512::ZERO;
        let mut genesis_blocks_json = Vec::new();
        for (addr, (z, q)) in &genesis_balances {
            let mut bl = serde_json::Map::new();
            if *z > I512::ZERO {
                total_znn = add_amounts(total_znn, *z);
                bl.insert(
                    ZNN_TOKEN_STANDARD.to_string(),
                    json!(z.to_string().parse::<u64>().unwrap()),
                );
            }
            if *q > I512::ZERO {
                total_qsr = add_amounts(total_qsr, *q);
                bl.insert(
                    QSR_TOKEN_STANDARD.to_string(),
                    json!(q.to_string().parse::<u64>().unwrap()),
                );
            }
            if !bl.is_empty() {
                genesis_blocks_json.push(json!({
                    "Address": addr.to_string(),
                    "BalanceList": Value::Object(bl)
                }));
            }
        }

        // The genesis lies almost one epoch back, so epoch 0 ends while the net runs. It is aligned
        // to the 10 s slots.
        let mut genesis_ts = now_ms() / 10_000 * 10 - EPOCH_SEC + EPOCH_0_LEFT;
        if reuse_existing {
            let text = fs::read_to_string(work_dir.join("genesis.json"))?;
            genesis_ts = serde_json::from_str::<Value>(&text)?
                .get("GenesisTimestampSec")
                .and_then(Value::as_i64)
                .ok_or_else(|| anyhow!("genesis.json without a time"))?;
        }

        // Start with AZ, HTLC, BridgeAndLiquidity active at 0, and the 5 upgrade sporks
        // (Libp2p, DynamicPlasma, PTLC, EmbeddedRefund, EpochRewardTerms) INACTIVE so Phase 2
        // activates them LIVE via signed Spork.ActivateSpork transactions!
        let sporks_json = json!([
            {
                "id": ACCELERATOR_SPORK.spork_id.to_string(),
                "name": "az",
                "description": "Accelerator-Z",
                "activated": true,
                "enforcementHeight": 0
            },
            {
                "id": HTLC_SPORK.spork_id.to_string(),
                "name": "htlc",
                "description": "HTLC",
                "activated": true,
                "enforcementHeight": 0
            },
            {
                "id": BRIDGE_AND_LIQUIDITY_SPORK.spork_id.to_string(),
                "name": "bridge-liq",
                "description": "Bridge and Liquidity",
                "activated": true,
                "enforcementHeight": 0
            },
            {
                "id": LIBP2P_SPORK.spork_id.to_string(),
                "name": "libp2p",
                "description": "Activates the libp2p networking stack",
                "activated": false,
                "enforcementHeight": 0
            },
            {
                "id": DYNAMIC_PLASMA_SPORK.spork_id.to_string(),
                "name": "dynamic-plasma",
                "description": "Activates Dynamic Plasma",
                "activated": false,
                "enforcementHeight": 0
            },
            {
                "id": PTLC_SPORK.spork_id.to_string(),
                "name": "ptlc",
                "description": "Activates PTLC",
                "activated": false,
                "enforcementHeight": 0
            },
            {
                "id": EMBEDDED_REFUND_SPORK.spork_id.to_string(),
                "name": "embedded-refund",
                "description": "Refund of failed contract-to-contract sends",
                "activated": false,
                "enforcementHeight": 0
            },
            {
                "id": EPOCH_REWARD_TERMS_SPORK.spork_id.to_string(),
                "name": "epoch-reward-terms",
                "description": "Per-epoch pillar reward terms",
                "activated": false,
                "enforcementHeight": 0
            }
        ]);

        let genesis = json!({
            "ChainIdentifier": CHAIN_ID,
            "ExtraData": "ZENON 6-NODE MIXED ADVERSARIAL TESTNET",
            "GenesisTimestampSec": genesis_ts,
            "SporkAddress": spork_account.address.to_string(),
            "PillarConfig": {
                "Pillars": genesis_pillars,
                "Delegations": [],
                "LegacyEntries": []
            },
            "TokenConfig": {
                "Tokens": [
                    {
                        "owner": "z1qxemdeddedxt0kenxxxxxxxxxxxxxxxxh9amk0",
                        "tokenName": "ZNN",
                        "tokenSymbol": "ZNN",
                        "tokenDomain": "zenon.devnet",
                        "totalSupply": total_znn.to_string().parse::<u64>().unwrap(),
                        "maxSupply": 9_007_199_254_740_991u64,
                        "decimals": 8,
                        "isMintable": true,
                        "isBurnable": true,
                        "isUtility": true,
                        "tokenStandard": ZNN_TOKEN_STANDARD.to_string()
                    },
                    {
                        "owner": "z1qxemdeddedxt0kenxxxxxxxxxxxxxxxxh9amk0",
                        "tokenName": "QSR",
                        "tokenSymbol": "QSR",
                        "tokenDomain": "zenon.devnet",
                        "totalSupply": total_qsr.to_string().parse::<u64>().unwrap(),
                        "maxSupply": 9_007_199_254_740_991u64,
                        "decimals": 8,
                        "isMintable": true,
                        "isBurnable": true,
                        "isUtility": true,
                        "tokenStandard": QSR_TOKEN_STANDARD.to_string()
                    }
                ]
            },
            "PlasmaConfig": {
                "Fusions": genesis_fusions
            },
            "SwapConfig": {
                "Entries": swap_json_entries
            },
            "SporkConfig": {
                "Sporks": sporks_json
            },
            "GenesisBlocks": {
                "Blocks": genesis_blocks_json
            }
        });

        let genesis_path = work_dir.join("genesis.json");
        if !reuse_existing {
            fs::write(&genesis_path, serde_json::to_string_pretty(&genesis)?)?;
        }

        // Validate genesis using zenon-genesis right away so we know it satisfies all checks!
        let parsed_genesis = zenon_genesis::read_genesis_config_from_file(&genesis_path)
            .map_err(|e| anyhow!("generated genesis failed zenon-genesis validation: {e}"))?;
        let genesis_hash = parsed_genesis.get_genesis_momentum().hash;

        let cluster = Self {
            old_logs: logs(&work_dir)?,
            work_dir,
            genesis_path,
            genesis_hash,
            go_bin,
            rs_bin,
            go_statedump,
            base_port,
            genesis_time: genesis_ts,
            stopped_at: None,
            halts: false,
            nodes,
            spork_account,
            funder,
            users,
            genesis_fusion_ids,
            swap_entries,
            findings: Vec::new(),
            last_verified_height: 0,
            go_produced_heights: HashSet::new(),
            rs_produced_heights: HashSet::new(),
        };
        if !reuse_existing {
            cluster.configure_full_mesh(3, "")?;
        }
        Ok(cluster)
    }

    pub fn record_finding(
        &mut self,
        severity: &str,
        phase: &str,
        title: impl Into<String>,
        details: impl Into<String>,
    ) {
        let f = Finding {
            severity: severity.to_owned(),
            phase: phase.to_owned(),
            title: title.into(),
            details: details.into(),
        };
        eprintln!(
            "  [FINDING][{}][{}] {}: {}",
            f.severity, f.phase, f.title, f.details
        );
        self.findings.push(f);
    }

    /// Records it when both nodes refused `what` with different codes or texts.
    pub fn note_refusal(&mut self, phase: &str, what: &str, res: &DiffPublishResult) {
        if res.other_words() {
            self.record_finding(
                "CRITICAL",
                phase,
                format!("Different refusals of {what}"),
                format!("go={:?} rs={:?}", res.go_res, res.rs_res),
            );
        }
    }

    /// Configures all 6 nodes in a full mesh (`Seeders` + `BootstrapPeers` of the other 5 nodes).
    pub fn configure_full_mesh(&self, min_connected_peers: usize, p2p_backend: &str) -> Result<()> {
        let all_enodes: Vec<String> = self.nodes.iter().map(|n| n.enode.clone()).collect();
        let all_multiaddrs: Vec<String> = self.nodes.iter().map(|n| n.multiaddr.clone()).collect();
        for (i, node) in self.nodes.iter().enumerate() {
            let seeders: Vec<String> = all_enodes
                .iter()
                .enumerate()
                .filter(|(j, _)| *j != i)
                .map(|(_, s)| s.clone())
                .collect();
            let bootstrap: Vec<String> = all_multiaddrs
                .iter()
                .enumerate()
                .filter(|(j, _)| *j != i)
                .map(|(_, s)| s.clone())
                .collect();
            node.write_config(
                &self.genesis_path,
                &seeders,
                &bootstrap,
                min_connected_peers,
                p2p_backend,
            )?;
        }
        Ok(())
    }

    /// Reconfigures the 6 nodes into TWO completely isolated 3-validator islands:
    /// Island A = `{go1, go2, go3}` vs Island B = `{rs1, rs2, rs3}`!
    pub fn configure_3v3_partition(&self, min_connected_peers: usize) -> Result<()> {
        let go_enodes: Vec<String> = self.nodes[0..3].iter().map(|n| n.enode.clone()).collect();
        let go_addrs: Vec<String> = self.nodes[0..3]
            .iter()
            .map(|n| n.multiaddr.clone())
            .collect();
        let rs_enodes: Vec<String> = self.nodes[3..6].iter().map(|n| n.enode.clone()).collect();
        let rs_addrs: Vec<String> = self.nodes[3..6]
            .iter()
            .map(|n| n.multiaddr.clone())
            .collect();

        for (i, node) in self.nodes.iter().enumerate() {
            node.clear_peerstore();
            let (seeders, bootstrap) = if i < 3 {
                (
                    go_enodes
                        .iter()
                        .enumerate()
                        .filter(|(j, _)| *j != i)
                        .map(|(_, s)| s.clone())
                        .collect::<Vec<_>>(),
                    go_addrs
                        .iter()
                        .enumerate()
                        .filter(|(j, _)| *j != i)
                        .map(|(_, s)| s.clone())
                        .collect::<Vec<_>>(),
                )
            } else {
                let local_i = i - 3;
                (
                    rs_enodes
                        .iter()
                        .enumerate()
                        .filter(|(j, _)| *j != local_i)
                        .map(|(_, s)| s.clone())
                        .collect::<Vec<_>>(),
                    rs_addrs
                        .iter()
                        .enumerate()
                        .filter(|(j, _)| *j != local_i)
                        .map(|(_, s)| s.clone())
                        .collect::<Vec<_>>(),
                )
            };
            node.write_config(
                &self.genesis_path,
                &seeders,
                &bootstrap,
                min_connected_peers,
                "",
            )?;
        }
        Ok(())
    }

    pub fn start_all(&mut self) -> Result<()> {
        self.stopped_at = None;
        for n in &mut self.nodes {
            n.start()?;
        }
        Ok(())
    }

    /// Asks all validators to end at the same time, and waits.
    pub fn stop_all(&mut self) {
        self.stop_some(&ALL_SIX);
    }

    /// [`Self::stop_all`] for the validators in `indices`.
    pub fn stop_some(&mut self, indices: &[usize]) {
        let mut children = Vec::new();
        for &i in indices {
            let n = &mut self.nodes[i];
            n.lives.iter_mut().for_each(Life::end);
            children.extend(n.child.take().map(|c| (n.name.clone(), c)));
        }
        let late = end_all(children);
        if !late.is_empty() {
            self.record_finding(
                "HIGH",
                "Stop",
                "Nodes did not end within 20 s after SIGTERM",
                late.join(", "),
            );
        }
    }

    pub fn clients(&self, indices: &[usize]) -> Vec<RpcClient> {
        indices.iter().map(|&i| self.nodes[i].rpc.clone()).collect()
    }

    /// In Unix seconds.
    pub fn genesis_time(&self) -> i64 {
        self.genesis_time
    }

    /// When the first `Update()` can pay the rewards of epoch 0, in Unix seconds.
    pub fn epoch_0_update_time(&self) -> i64 {
        self.genesis_time + EPOCH_SEC + EPOCH_GRACE_SEC
    }

    /// Waits until the contract has the spork `id`, activated or not, on `go1`. Returns the height
    /// from which on it counts.
    pub async fn wait_spork(&self, id: &str, activated: bool) -> Result<u64> {
        let until = Instant::now() + Duration::from_secs(120);
        while Instant::now() < until {
            for s in self.go1().sporks().await? {
                if s.get("id").and_then(Value::as_str) == Some(id)
                    && s.get("activated").and_then(Value::as_bool) == Some(activated)
                {
                    return s
                        .get("enforcementHeight")
                        .and_then(Value::as_u64)
                        .ok_or_else(|| anyhow!("spork without a height: {s}"));
                }
            }
            sleep(Duration::from_millis(250)).await;
        }
        bail!(
            "the spork {id} was not {} within 120 s",
            if activated { "activated" } else { "created" }
        )
    }

    /// Waits until all of `rpcs` have the same frontier and the momentum of the running slot, if
    /// there is one, is through: 3 to 6 s after the start of a slot.
    pub async fn wait_between_momentums(&self, rpcs: &[RpcClient]) -> Result<RpcMomentum> {
        let until = Instant::now() + Duration::from_secs(120);
        while Instant::now() < until {
            let m = quiet_frontier(rpcs, Duration::from_secs(120)).await?;
            if (3_000..=6_000).contains(&now_ms().rem_euclid(10_000)) {
                return Ok(m);
            }
            sleep(Duration::from_millis(200)).await;
        }
        bail!("no moment between two momentums within 120 s")
    }

    /// Ends all six validators between two momentums, so their chains end with the same one.
    /// Returns its height. Validators that were ended so before stay as they are.
    pub async fn stop_in_step(&mut self, phase: &str) -> Result<u64> {
        if let Some(h) = self.stopped_at {
            return Ok(h);
        }
        let m = self.wait_between_momentums(&self.clients(&ALL_SIX)).await?;
        self.stop_all();
        println!("  [{phase}] All six validators ended at h={}.", m.height);
        self.stopped_at = Some(m.height);
        Ok(m.height)
    }

    /// The whole state of the six validators, which do not run, is the same.
    pub fn assert_validators_same_state(&mut self, phase: &str, label: &str) -> Result<()> {
        let all: Vec<_> = self
            .nodes
            .iter()
            .map(|n| (n.name.clone(), n.kind, n.data_dir.clone()))
            .collect();
        self.assert_same_state(phase, label, &all)
    }

    /// Waits until all six validators know each other and have the same chain. From then on each of
    /// them has to make its slots ([`crate::slots`]).
    pub async fn wait_whole(&mut self) -> Result<()> {
        let started = Instant::now();
        let within = Duration::from_secs(180);
        self.wait_ready(&ALL_SIX, ALL_SIX.len() - 1, within).await?;
        let rpcs = self.clients(&ALL_SIX);
        while same_frontier(&rpcs).await.is_none() {
            if started.elapsed() > within {
                bail!("the six validators do not come to the same chain within {within:?}");
            }
            sleep(Duration::from_millis(200)).await;
        }
        for n in &mut self.nodes {
            n.lives.last_mut().map(Life::settle);
        }
        println!(
            "  All six validators know each other and have the same chain after {:.1}s.",
            started.elapsed().as_secs_f64()
        );
        Ok(())
    }

    /// Waits until all six validators have peers, are at `height` or above and agree on the whole
    /// chain, and compares everything that they answer.
    pub async fn converge(&mut self, phase: &str, height: u64) -> Result<u64> {
        self.wait_whole().await?;
        self.wait_all_height(&ALL_SIX, height, Duration::from_secs(300))
            .await?;
        self.check_all(phase).await
    }

    /// The comparison after a phase: every momentum from genesis on, every answer about the chain,
    /// and the `stats` answers of all six validators.
    pub async fn check_all(&mut self, phase: &str) -> Result<u64> {
        let h = self.assert_no_chain_split(phase, &ALL_SIX, Some(1)).await?;
        self.assert_differences_are_found().await?;
        self.assert_same_answers(phase, &ALL_SIX).await?;
        self.compare_stats(phase, &ALL_SIX).await?;
        Ok(h)
    }

    pub fn go1(&self) -> RpcClient {
        self.nodes[0].rpc.clone()
    }

    pub fn rs1(&self) -> RpcClient {
        self.nodes[3].rpc.clone()
    }

    /// Waits until all specified node indices respond to RPC and have at least `min_peers` peers.
    pub async fn wait_ready(
        &mut self,
        indices: &[usize],
        min_peers: usize,
        timeout: Duration,
    ) -> Result<()> {
        let start = Instant::now();
        while start.elapsed() < timeout {
            let mut all_ok = true;
            for &i in indices {
                if !self.nodes[i].is_running() {
                    bail!(
                        "node {} exited prematurely while waiting for readiness (check {:?})",
                        self.nodes[i].name,
                        self.nodes[i].log_path
                    );
                }
                match self.nodes[i].rpc.network_info().await {
                    Ok(ni) if ni.num_peers >= min_peers => {}
                    _ => {
                        all_ok = false;
                        break;
                    }
                }
            }
            if all_ok {
                return Ok(());
            }
            sleep(Duration::from_millis(500)).await;
        }
        let mut status = Vec::new();
        for &i in indices {
            let p = self.nodes[i]
                .rpc
                .network_info()
                .await
                .map(|ni| ni.num_peers as i64)
                .unwrap_or(-1);
            status.push(format!("{}:peers={p}", self.nodes[i].name));
        }
        bail!(
            "cluster not ready (need >={min_peers} peers) within {}s: {}",
            timeout.as_secs(),
            status.join(", ")
        )
    }

    /// Waits until all running nodes reach at least `min_height` and agree on tip within `max_skew`.
    pub async fn wait_all_height(
        &mut self,
        indices: &[usize],
        min_height: u64,
        timeout: Duration,
    ) -> Result<u64> {
        let start = Instant::now();
        while start.elapsed() < timeout {
            let mut min_h = u64::MAX;
            let mut ok = true;
            for &i in indices {
                match self.nodes[i].rpc.frontier_momentum().await {
                    Ok(fm) => {
                        min_h = min_h.min(fm.height);
                        if fm.height < min_height {
                            ok = false;
                        }
                    }
                    Err(_) => ok = false,
                }
            }
            if ok && min_h != u64::MAX {
                return Ok(min_h);
            }
            sleep(Duration::from_millis(500)).await;
        }
        let mut heights = Vec::new();
        for &i in indices {
            let h = self.nodes[i]
                .rpc
                .frontier_momentum()
                .await
                .map(|m| m.height.to_string())
                .unwrap_or_else(|_| "ERR".into());
            heights.push(format!("{}={h}", self.nodes[i].name));
        }
        bail!(
            "nodes did not all reach height {min_height} within {}s: {}",
            timeout.as_secs(),
            heights.join(", ")
        )
    }

    /// Strict Fork & Momentum Parity Check across `indices` from `from_height` to `min_height`.
    /// Checks EVERY field of every momentum (`hash`, `previousHash`, `version`, `timestamp`,
    /// `producer`, `changesHash`, `content`, `nextFusionPrice`, `nextWorkPrice`, `signature`,
    /// `publicKey`), tracks Go vs Rust Pillar production, and scans the logs for panics.
    pub async fn assert_no_chain_split(
        &mut self,
        phase: &str,
        indices: &[usize],
        from_height: Option<u64>,
    ) -> Result<u64> {
        // 1. Query frontier heights of all checked nodes.
        let mut frontiers = Vec::new();
        for &i in indices {
            let fm = self.nodes[i]
                .rpc
                .frontier_momentum()
                .await
                .with_context(|| format!("{phase}: frontier_momentum on {}", self.nodes[i].name))?;
            frontiers.push((i, fm));
        }
        let min_h = frontiers.iter().map(|(_, m)| m.height).min().unwrap_or(1);
        let max_h = frontiers.iter().map(|(_, m)| m.height).max().unwrap_or(1);
        if max_h.saturating_sub(min_h) > 4 {
            let summary: Vec<String> = frontiers
                .iter()
                .map(|(i, m)| format!("{}={} ({})", self.nodes[*i].name, m.height, &m.hash[..10]))
                .collect();
            self.record_finding(
                "HIGH",
                phase,
                "Large height skew across validators",
                summary.join(", "),
            );
        }

        let start_h =
            from_height.unwrap_or_else(|| self.last_verified_height.saturating_add(1).max(1));
        if start_h > min_h {
            return Ok(min_h);
        }

        let go_producers: HashSet<String> = self.nodes[0..3]
            .iter()
            .map(|n| n.producer_addr.to_string())
            .collect();
        let rs_producers: HashSet<String> = self.nodes[3..6]
            .iter()
            .map(|n| n.producer_addr.to_string())
            .collect();

        // Walk in chunks of 100 momentums across all checked nodes.
        let mut h = start_h;
        while h <= min_h {
            let count = (min_h - h + 1).min(100);
            let mut per_node: Vec<(usize, Vec<RpcMomentum>)> = Vec::with_capacity(indices.len());
            for &i in indices {
                let list = self.nodes[i].rpc.momentums_by_height(h, count).await?;
                if list.len() != count as usize {
                    bail!(
                        "{phase}: {} returned {} momentums for range {}..={} (expected {count})",
                        self.nodes[i].name,
                        list.len(),
                        h,
                        h + count - 1
                    );
                }
                for (offset, m) in list.iter().enumerate() {
                    let expected_h = h + offset as u64;
                    if m.height != expected_h {
                        bail!(
                            "{phase}: {} returned height {} at offset {offset} (expected {expected_h})",
                            self.nodes[i].name,
                            m.height
                        );
                    }
                }
                per_node.push((i, list));
            }
            let base_idx = per_node[0].0;
            let base_list = &per_node[0].1;
            for (offset, ref_m) in base_list.iter().enumerate() {
                if go_producers.contains(&ref_m.producer) {
                    self.go_produced_heights.insert(ref_m.height);
                } else if rs_producers.contains(&ref_m.producer) {
                    self.rs_produced_heights.insert(ref_m.height);
                }
                for (other_idx, other_list) in &per_node[1..] {
                    let other_m = other_list.get(offset).ok_or_else(|| {
                        anyhow!(
                            "{phase}: {} missing momentum at height {}",
                            self.nodes[*other_idx].name,
                            ref_m.height
                        )
                    })?;
                    if ref_m != other_m {
                        let dump_path = self
                            .work_dir
                            .join(format!("CHAIN_SPLIT_h{}.json", ref_m.height));
                        let dump = json!({
                            "phase": phase,
                            "height": ref_m.height,
                            "node_a": self.nodes[base_idx].name,
                            "momentum_a": ref_m,
                            "node_b": self.nodes[*other_idx].name,
                            "momentum_b": other_m,
                        });
                        let _ = fs::write(&dump_path, serde_json::to_string_pretty(&dump)?);
                        self.record_finding(
                            "CRITICAL",
                            phase,
                            format!("CHAIN SPLIT at height {}", ref_m.height),
                            format!(
                                "{} hash={} changes={} vs {} hash={} changes={} (dumped to {:?})",
                                self.nodes[base_idx].name,
                                ref_m.hash,
                                ref_m.changes_hash,
                                self.nodes[*other_idx].name,
                                other_m.hash,
                                other_m.changes_hash,
                                dump_path
                            ),
                        );
                        bail!(
                            "CHAIN SPLIT DETECTED at height {} in {phase} (dumped to {:?})",
                            ref_m.height,
                            dump_path
                        );
                    }
                }
            }
            h += count;
        }
        self.last_verified_height = self.last_verified_height.max(min_h);

        // No node may have panicked.
        for &i in indices {
            let bad = self.nodes[i].scan_log_for_panics();
            if !bad.is_empty() {
                self.record_finding(
                    "CRITICAL",
                    phase,
                    format!("Panic/fatal in {}.log", self.nodes[i].name),
                    bad.into_iter().take(5).collect::<Vec<_>>().join(" | "),
                );
            }
        }
        Ok(min_h)
    }

    /// Searches what the nodes of the side nets have logged in this run. The validators are searched
    /// after every phase, and phase 11 ends them on purpose.
    pub fn search_side_logs(&mut self) -> Result<()> {
        let mut found: Vec<_> = logs(&self.work_dir)?.into_keys().collect();
        found.sort();
        for path in found {
            let name = path.file_stem().unwrap_or_default().to_string_lossy();
            if self.nodes.iter().any(|n| n.name == name) {
                continue;
            }
            let all = fs::read(&path)?;
            let old = self.old_logs.get(&path).map_or(0, |&n| n as usize);
            let bad = panics(&String::from_utf8_lossy(all.get(old..).unwrap_or_default()));
            if !bad.is_empty() {
                let text = bad.into_iter().take(5).collect::<Vec<_>>().join(" | ");
                self.record_finding("CRITICAL", "Logs", format!("Panic in {name}.log"), text);
            }
        }
        Ok(())
    }

    /// Reads current resident set size (RSS in KiB) of a running node PID on macOS/Linux.
    pub fn node_rss_kib(&self, idx: usize) -> Option<u64> {
        let pid = self.nodes[idx].pid()?;
        let out = Command::new("ps")
            .args(["-o", "rss=", "-p", &pid.to_string()])
            .output()
            .ok()?;
        String::from_utf8_lossy(&out.stdout).trim().parse().ok()
    }

    pub fn production_summary(&self) -> HashMap<String, usize> {
        let mut m = HashMap::new();
        m.insert("go_momentums".into(), self.go_produced_heights.len());
        m.insert("rs_momentums".into(), self.rs_produced_heights.len());
        m
    }
}
