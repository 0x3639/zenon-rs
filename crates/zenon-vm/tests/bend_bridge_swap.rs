//! Live differential parity between the formal Bend 2.0.40 `bridge_swap` model
//! (`test/bend/bridge_swap/{bridge_swap,trace}.bend`, 22 Lean-verified laws, 15 witnessed mutants)
//! and the real Rust `zenon-vm` `Bridge` & `Swap` embedded contracts running over real
//! `EmbeddedVmCtx` + `FlatOverlay` + `MomentumStore` + `ProtocolParams` (ZERO `zenon-genesis` or
//! `zenon-node` deps, ZERO test-local re-implementations):
//!
//! 1. `bend_bridge_swap_d1_guardian_nomination_and_majority_parity`:
//!    `NominateGuardiansMethod` (pre/post-`DynamicPlasmaSpork` bounds & uniqueness),
//!    `ProposeAdministratorMethod` (emergency/guardian gates, first-slot update, election & vote
//!    reset), and exact majority threshold parity including pre-DP `uint8(len/2)` wraparound at
//!    `n = 512` vs post-DP exact `257`.
//! 2. `bend_bridge_swap_d2_time_challenge_halt_unhalt_emergency_parity`:
//!    `time_challenge` strict `now > start + delay` two-step completion & reset, `check_bridge_halted`
//!    (`halted || unhalted_at + unhalt_dur >= height`), `can_perform_action` 4-gate readiness,
//!    `HaltMethod` (admin vs TSS-signed `tss_nonce += 1`), `UnhaltMethod`, and `EmergencyMethod`.
//! 3. `bend_bridge_swap_d3_pr347_tss_rotation_and_sig_len_parity`:
//!    PR #347 `ChangeTssECDSAPubKeyMethod` (off-curve send spork-gating & unconditional receive
//!    rejection, pre-DP minimal vs post-DP 65-byte `LeftPad32` decompression on leading-zero
//!    secp256k1 coordinates, non-admin `allow_key_gen` + dual old/new signatures + `tss_nonce += 1`,
//!    admin soft-delay `TimeChallenge` even while halted) and post-DP 88-byte signature-string cap
//!    on `UpdateWrapRequestMethod` & `UnwrapTokenMethod`.
//! 4. `bend_bridge_swap_d4_wrap_unwrap_revoke_redeem_parity`:
//!    `SetTokenPairMethod` + `WrapTokenMethod` fee/burn/lock conservation (`Owned` vs non-`Owned`),
//!    `UnwrapTokenMethod` unique `(tx_hash, log_index)` registration, permanent
//!    `RevokeUnwrapRequestMethod`, and `RedeemMethod` claim-once, current-pair `>= redeem_delay`
//!    boundary, `redeemable` non-recheck, and non-`Owned` balance conservation.
//! 5. `bend_bridge_swap_d5_swap_decay_and_retrieve_parity`:
//!    `apply_decay` exact `(epoch - 90 + 1) / 30` schedule (`118 -> 100%`, `119 -> 90%`,
//!    `388 -> 10%`, `389 -> 0%`) and `SwapRetrieveAssetsMethod` real secp256k1 sender-bound
//!    signature verification, `amount == 0` guard, Mint descendant emission (`0`/`1`/`2`), and
//!    in-place zeroing replay protection.

#![forbid(unsafe_code)]

use std::collections::HashMap;
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, RwLock};
use std::time::Duration;

use zenon_abi::abi::{AbiValue, GoString};
use zenon_abi::constants::{VmError, COMPRESSED_ECDSA_PUB_KEY_LENGTH};
use zenon_abi::definition::{
    self, BridgeInfoVariable, NetworkInfo, OrchestratorInfo, SecurityInfoVariable, SwapAssets,
    TimeChallengeInfo, TokenPair, UnwrapTokenParam, UnwrapTokenRequest, ABI_BRIDGE, ABI_SWAP,
    ABI_TOKEN, CHANGE_TSS_ECDSA_PUB_KEY_METHOD_NAME, EMERGENCY_METHOD_NAME, EVM_CLASS,
    HALT_METHOD_NAME, MINT_METHOD_NAME, NOMINATE_GUARDIANS_METHOD_NAME, NOM_CLASS,
    PROPOSE_ADMINISTRATOR_METHOD_NAME, REDEEM_UNWRAP_METHOD_NAME, RETRIEVE_ASSETS_METHOD_NAME,
    REVOKE_UNWRAP_REQUEST_METHOD_NAME, SET_TOKEN_PAIR_METHOD, UNHALT_METHOD_NAME,
    UNWRAP_TOKEN_METHOD_NAME, UPDATE_WRAP_REQUEST_METHOD_NAME, WRAP_TOKEN_METHOD_NAME,
};
use zenon_chain::momentum::MomentumStore;
use zenon_chain::store::{CacheReader, Genesis};
use zenon_chain::ChainError;
use zenon_common::crypto::{
    decode_base64_go_std, encode_base64_std, hash_bytes, secp256k1_decompress_pubkey,
    secp256k1_decompress_pubkey_minimal_coords, secp256k1_pubkey_compressed,
    secp256k1_pubkey_uncompressed, secp256k1_sign_prehash_recoverable,
};
use zenon_common::fs_lock::ScratchDir;
use zenon_common::math::{WireInt, I512, U256};
use zenon_common::params::ProtocolParams;
use zenon_common::storage::{KvError, KvIter, KvRead, MemKv};
use zenon_common::ticker::{new_ticker, Ticker};
use zenon_common::time::unix_secs_to_system_time;
use zenon_common::types::{
    Address, Hash, HashHeight, ImplementedSpork, PillarDelegationDetail, ZenonTokenStandard,
    ADDRESS_SIZE, BRIDGE_CONTRACT, QSR_TOKEN_STANDARD, SWAP_CONTRACT, TOKEN_CONTRACT,
    USER_ADDR_BYTE, ZNN_TOKEN_STANDARD,
};
use zenon_consensus::{ConsensusError, EpochStats, PillarReader};
use zenon_nom::{AccountBlock, Momentum as NomMomentum, MomentumTransaction};
use zenon_store::{FlatOverlay, Patch, StateView};
use zenon_vm::embedded::implementation::common::time_challenge;
use zenon_vm::embedded::implementation::group_a::bridge::{
    can_perform_action, check_bridge_halted, get_basic_method_message, get_change_pub_key_message,
    get_unwrap_token_request_message, ChangeTssECDSAPubKeyMethod, EmergencyMethod, HaltMethod,
    NominateGuardiansMethod, ProposeAdministratorMethod, RedeemMethod, RevokeUnwrapRequestMethod,
    SetTokenPairMethod, UnhaltMethod, UnwrapTokenMethod, UpdateWrapRequestMethod, WrapTokenMethod,
};
use zenon_vm::embedded::implementation::group_a::swap::{
    apply_decay, pub_key_to_key_id_hash, sign_retrieve_assets_message, SwapRetrieveAssetsMethod,
};
use zenon_vm::embedded::EmbeddedMethod;
use zenon_vm::EmbeddedVmCtx;

const CHAIN_ID: u64 = 100;
const EVM_CHAIN_ID: u32 = 1;
const EVM_CONTRACT_HEX: &str = "0x1111111111111111111111111111111111111111";
const EVM_TOKEN_HEX: &str = "0x2222222222222222222222222222222222222222";
const EVM_DEST_HEX: &str = "0x3333333333333333333333333333333333333333";

const BRIDGE_SWAP_BEND_HEADER: &str = "\
import Base
import ./bridge_swap/bridge_swap.bend as M
import ./bridge_swap/trace.bend as T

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
    let scratch =
        ScratchDir::new(&format!("zenon_vm_bend_bridge_swap_{name}")).expect("create scratch dir");
    let dst = scratch.path().join("bridge_swap");
    fs::create_dir_all(&dst).expect("create bend rule dir");
    for fname in ["bridge_swap.bend", "trace.bend"] {
        fs::copy(here.join("bridge_swap").join(fname), dst.join(fname)).expect("copy .bend file");
    }

    let mut program = String::from(BRIDGE_SWAP_BEND_HEADER);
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

fn bend_bool(b: bool) -> &'static str {
    if b {
        "True{}"
    } else {
        "False{}"
    }
}

fn bend_nat_list(xs: &[u64]) -> String {
    let items: Vec<String> = xs.iter().map(|x| format!("{x}n")).collect();
    format!("[{}]", items.join(", "))
}

// =============================================================================
// Minimal Public-API EmbeddedVmCtx Test Harness (Zero External/Upper-Layer Deps)
// =============================================================================

struct SharedMemKv(Arc<RwLock<MemKv>>);

impl KvRead for SharedMemKv {
    fn get(&self, key: &[u8]) -> Result<Option<Vec<u8>>, KvError> {
        self.0.read().unwrap_or_else(|e| e.into_inner()).get(key)
    }

    fn iter_prefix(&self, prefix: &[u8]) -> Result<KvIter<'_>, KvError> {
        let guard = self.0.read().unwrap_or_else(|e| e.into_inner());
        let items: Vec<(Vec<u8>, Vec<u8>)> =
            guard.iter_prefix(prefix)?.collect::<Result<Vec<_>, _>>()?;
        Ok(Box::new(items.into_iter().map(Ok)))
    }
}

struct TestGenesis(NomMomentum);

impl Genesis for TestGenesis {
    fn chain_identifier(&self) -> u64 {
        self.0.chain_identifier
    }

    fn is_genesis_momentum(&self, hash: Hash) -> bool {
        hash == self.0.hash
    }

    fn get_genesis_momentum(&self) -> NomMomentum {
        self.0.clone()
    }

    fn get_genesis_transaction(&self) -> MomentumTransaction {
        MomentumTransaction::new(self.0.clone(), Patch::new())
    }

    fn get_spork_address(&self) -> Option<Address> {
        None
    }
}

struct TestMomentumStore {
    kv: Arc<RwLock<MemKv>>,
    frontier: RwLock<NomMomentum>,
    genesis: NomMomentum,
    params: Arc<ProtocolParams>,
}

impl TestMomentumStore {
    fn new(
        height: u64,
        frontier_unix: u64,
        genesis_unix: u64,
        params: Arc<ProtocolParams>,
    ) -> Self {
        let frontier = NomMomentum {
            version: 1,
            chain_identifier: CHAIN_ID,
            height,
            timestamp_unix: frontier_unix,
            ..Default::default()
        };
        let genesis = NomMomentum {
            version: 1,
            chain_identifier: CHAIN_ID,
            height: 1,
            timestamp_unix: genesis_unix,
            ..Default::default()
        };
        let mut kv = MemKv::new();
        {
            let mut ms = MomentumStore::with_params(None, &mut kv, Arc::clone(&params));
            ms.set_frontier(frontier.identifier(), &frontier.serialize().unwrap())
                .unwrap();
        }
        Self {
            kv: Arc::new(RwLock::new(kv)),
            frontier: RwLock::new(frontier),
            genesis,
            params,
        }
    }

    fn to_momentum_store(&self) -> MomentumStore<Arc<dyn KvRead + Send + Sync>> {
        let kv: Arc<dyn KvRead + Send + Sync> = Arc::new(SharedMemKv(Arc::clone(&self.kv)));
        let genesis: Arc<dyn Genesis> = Arc::new(TestGenesis(self.genesis.clone()));
        MomentumStore::with_params(Some(genesis), kv, Arc::clone(&self.params))
    }

    fn set_height_and_time(&self, height: u64, timestamp_unix: u64) {
        let mut frontier = self.frontier.write().unwrap_or_else(|e| e.into_inner());
        frontier.height = height;
        frontier.timestamp_unix = timestamp_unix;
        let bytes = frontier.serialize().unwrap();
        let id = frontier.identifier();
        let mut kv = self.kv.write().unwrap_or_else(|e| e.into_inner());
        let mut ms = MomentumStore::with_params(None, &mut *kv, Arc::clone(&self.params));
        ms.set_frontier(id, &bytes).unwrap();
    }
}

struct TestCacheStore {
    dynamic_plasma: bool,
    params: Arc<ProtocolParams>,
}

impl CacheReader for TestCacheStore {
    fn identifier(&self) -> HashHeight {
        HashHeight::ZERO
    }

    fn get_stake_beneficial_amount(&self, _: Address) -> Result<U256, ChainError> {
        Ok(U256::ZERO)
    }

    fn get_chain_plasma(&self, _: Address) -> Result<U256, ChainError> {
        Ok(U256::ZERO)
    }

    fn is_spork_active(&self, spork: &ImplementedSpork) -> Result<bool, ChainError> {
        let ids = &self.params.spork_ids;
        if spork.spork_id == ids.dynamic_plasma.spork_id {
            Ok(self.dynamic_plasma)
        } else if spork.spork_id == ids.bridge_and_liquidity.spork_id
            || spork.spork_id == ids.accelerator.spork_id
            || spork.spork_id == ids.htlc.spork_id
        {
            Ok(true)
        } else {
            Ok(false)
        }
    }
}

struct TestPillarReader {
    ticker: Arc<dyn Ticker>,
}

impl PillarReader for TestPillarReader {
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

fn make_ctx(
    contract: Address,
    height: u64,
    frontier_unix: u64,
    dynamic_plasma: bool,
    params: Arc<ProtocolParams>,
) -> (EmbeddedVmCtx<'static>, Arc<TestMomentumStore>) {
    let m_store = Arc::new(TestMomentumStore::new(
        height,
        frontier_unix,
        0,
        Arc::clone(&params),
    ));
    let cache: Arc<dyn CacheReader> = Arc::new(TestCacheStore {
        dynamic_plasma,
        params: Arc::clone(&params),
    });
    let reader: Arc<dyn PillarReader> = Arc::new(TestPillarReader {
        ticker: Arc::new(new_ticker(
            unix_secs_to_system_time(0),
            params.epoch_duration,
        )),
    });
    let ctx = EmbeddedVmCtx::new(
        contract,
        FlatOverlay::for_nom(StateView::Empty),
        m_store.to_momentum_store(),
        cache,
        reader,
        params,
    );
    (ctx, m_store)
}

fn addr_id(id: u64) -> Address {
    if id == 0 {
        return Address::ZERO;
    }
    let mut b = [0u8; ADDRESS_SIZE];
    b[0] = USER_ADDR_BYTE;
    b[ADDRESS_SIZE - 8..ADDRESS_SIZE].copy_from_slice(&id.to_be_bytes());
    Address(b)
}

fn id_from_addr(addr: Address) -> u64 {
    if addr.is_zero() {
        return 0;
    }
    let mut tail = [0u8; 8];
    tail.copy_from_slice(&addr.0[ADDRESS_SIZE - 8..ADDRESS_SIZE]);
    u64::from_be_bytes(tail)
}

fn hash_id(id: u64) -> Hash {
    if id == 0 {
        return Hash::ZERO;
    }
    Hash::new(&id.to_be_bytes())
}

fn owned_zts() -> ZenonTokenStandard {
    let mut b = [0u8; 10];
    b[0] = 0x55;
    b[9] = 0x77;
    ZenonTokenStandard(b)
}

fn sign_ecdsa_b64(prv: &[u8; 32], msg: &[u8; 32]) -> String {
    let raw = secp256k1_sign_prehash_recoverable(prv, msg).expect("sign secp256k1");
    encode_base64_std(&raw)
}

fn secp_keypair(seed: u64) -> ([u8; 32], String, String) {
    let mut prv = [0u8; 32];
    prv[24..32].copy_from_slice(&seed.to_be_bytes());
    let compressed = secp256k1_pubkey_compressed(&prv).expect("compressed pubkey");
    let uncompressed = secp256k1_pubkey_uncompressed(&prv).expect("uncompressed pubkey");
    (
        prv,
        encode_base64_std(&compressed),
        encode_base64_std(&uncompressed),
    )
}

/// Finds a deterministic secp256k1 keypair whose uncompressed X or Y coordinate has at least one
/// leading zero byte so pre-DP minimal decompression is strictly `< 65` bytes while post-DP
/// `LeftPad32` is exact `65` bytes.
fn find_leading_zero_keypair() -> ([u8; 32], String, String, u64) {
    for seed in 1u64..20_000 {
        let mut prv = [0u8; 32];
        prv[24..32].copy_from_slice(&seed.to_be_bytes());
        let uncompressed = secp256k1_pubkey_uncompressed(&prv).expect("uncompressed");
        if uncompressed[1] == 0 || uncompressed[33] == 0 {
            let compressed = secp256k1_pubkey_compressed(&prv).expect("compressed");
            let minimal = secp256k1_decompress_pubkey_minimal_coords(&compressed).expect("minimal");
            let lead_zeros = (65 - minimal.len()) as u64;
            assert!(lead_zeros >= 1);
            return (
                prv,
                encode_base64_std(&compressed),
                encode_base64_std(&uncompressed),
                lead_zeros,
            );
        }
    }
    panic!("failed to find secp256k1 key with leading-zero coordinate");
}

/// Finds a deterministic secp256k1 keypair whose uncompressed X and Y coordinates have NO leading
/// zero bytes (`lead_zeros == 0`).
fn find_full_width_keypair(start_seed: u64) -> ([u8; 32], String, String) {
    for seed in start_seed..start_seed + 10_000 {
        let mut prv = [0u8; 32];
        prv[24..32].copy_from_slice(&seed.to_be_bytes());
        let uncompressed = secp256k1_pubkey_uncompressed(&prv).expect("uncompressed");
        if uncompressed[1] != 0 && uncompressed[33] != 0 {
            let compressed = secp256k1_pubkey_compressed(&prv).expect("compressed");
            assert_eq!(
                secp256k1_decompress_pubkey_minimal_coords(&compressed)
                    .unwrap()
                    .len(),
                65
            );
            return (
                prv,
                encode_base64_std(&compressed),
                encode_base64_std(&uncompressed),
            );
        }
    }
    panic!("failed to find full-width secp256k1 key");
}

#[derive(Clone, Copy)]
struct SecSpec {
    admin: u64,
    guardians_ok: bool,
    halted: bool,
    unhalted_at: u64,
    unhalt_dur: u64,
    allow_keygen: bool,
    tss_set: bool,
    tss_nonce: u64,
    orch_ok: bool,
}

fn empty_bridge_info(administrator: Address) -> BridgeInfoVariable {
    BridgeInfoVariable {
        administrator,
        compressed_tss_ecdsa_pub_key: GoString::new(),
        decompressed_tss_ecdsa_pub_key: GoString::new(),
        allow_key_gen: false,
        halted: false,
        unhalted_at: 0,
        unhalt_duration_in_momentums: 0,
        tss_nonce: 0,
        metadata: GoString::new(),
    }
}

impl SecSpec {
    fn to_bend(self) -> String {
        format!(
            "M.BridgeSec{{{}n, {}, {}, {}n, {}n, {}, {}, {}n, {}}}",
            self.admin,
            bend_bool(self.guardians_ok),
            bend_bool(self.halted),
            self.unhalted_at,
            self.unhalt_dur,
            bend_bool(self.allow_keygen),
            bend_bool(self.tss_set),
            self.tss_nonce,
            bend_bool(self.orch_ok),
        )
    }

    fn seed_ctx(
        self,
        ctx: &mut EmbeddedVmCtx<'_>,
        tss_compressed_b64: &str,
        tss_decompressed_b64: &str,
        soft_delay: u64,
    ) {
        BridgeInfoVariable {
            administrator: addr_id(self.admin),
            compressed_tss_ecdsa_pub_key: if self.tss_set {
                GoString::from(tss_compressed_b64)
            } else {
                GoString::new()
            },
            decompressed_tss_ecdsa_pub_key: if self.tss_set {
                GoString::from(tss_decompressed_b64)
            } else {
                GoString::new()
            },
            allow_key_gen: self.allow_keygen,
            halted: self.halted,
            unhalted_at: self.unhalted_at,
            unhalt_duration_in_momentums: self.unhalt_dur,
            tss_nonce: self.tss_nonce,
            metadata: GoString::new(),
        }
        .save(&mut ctx.storage_mut())
        .unwrap();

        let g_count = if self.guardians_ok { 5 } else { 4 };
        let guardians: Vec<Address> = (100u64..100 + g_count).map(addr_id).collect();
        SecurityInfoVariable {
            guardians,
            guardians_votes: vec![Address::ZERO; g_count as usize],
            administrator_delay: 10,
            soft_delay,
        }
        .save(&mut ctx.storage_mut())
        .unwrap();

        let orch = if self.orch_ok {
            OrchestratorInfo {
                window_size: 10,
                key_gen_threshold: 5,
                confirmations_to_finality: 3,
                estimated_momentum_time: 10,
                allow_key_gen_height: 0,
            }
        } else {
            OrchestratorInfo::default()
        };
        orch.save(&mut ctx.storage_mut()).unwrap();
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
// D1: Guardian Nomination & Emergency Administrator Majority
// =============================================================================

#[test]
fn bend_bridge_swap_d1_guardian_nomination_and_majority_parity() {
    let params = Arc::new(ProtocolParams::alphanet());
    let mut bend_queries = Vec::new();
    let mut rust_lines = Vec::new();

    // --- 1a. NominateGuardiansMethod (pre-DP & post-DP) ---
    let nom_method = NominateGuardiansMethod {
        method_name: NOMINATE_GUARDIANS_METHOD_NAME,
    };
    let g5: Vec<u64> = vec![1, 2, 3, 4, 5];
    let g4: Vec<u64> = vec![1, 2, 3, 4];
    let g5_zero: Vec<u64> = vec![1, 2, 0, 4, 5];
    let g5_dup: Vec<u64> = vec![1, 2, 3, 4, 1];
    let g30: Vec<u64> = (1..=30).collect();
    let g31: Vec<u64> = (1..=31).collect();

    let nom_cases: Vec<(&[u64], bool)> = vec![
        (&g4, false),
        (&g4, true),
        (&g5_zero, false),
        (&g5_zero, true),
        (&g5, false),
        (&g5, true),
        (&g5_dup, false),
        (&g5_dup, true),
        (&g30, false),
        (&g30, true),
        (&g31, false),
        (&g31, true),
    ];

    let admin = addr_id(999);
    for (ids, dp_active) in nom_cases {
        bend_queries.push(format!(
            "T.QNominate{{{}, {}}}",
            bend_nat_list(ids),
            bend_bool(dp_active)
        ));

        let addrs: Vec<Address> = ids.iter().copied().map(addr_id).collect();
        let send_block = AccountBlock {
            address: admin,
            to_address: BRIDGE_CONTRACT,
            data: ABI_BRIDGE
                .pack_method_panic(NOMINATE_GUARDIANS_METHOD_NAME, &[addrs.as_slice().into()]),
            ..Default::default()
        };

        let send_ok = nom_method.validate_send_block(&send_block, &params).is_ok()
            && (!dp_active
                || nom_method
                    .validate_send_block_dynamic_plasma(&send_block, &params)
                    .is_ok());

        let (mut ctx, _) = make_ctx(BRIDGE_CONTRACT, 20, 1_000, dp_active, Arc::clone(&params));
        empty_bridge_info(admin)
            .save(&mut ctx.storage_mut())
            .unwrap();
        SecurityInfoVariable {
            guardians: (100..105).map(addr_id).collect(),
            guardians_votes: vec![Address::ZERO; 5],
            administrator_delay: 10,
            soft_delay: 10,
        }
        .save(&mut ctx.storage_mut())
        .unwrap();
        let recv_ok = nom_method.receive_block(&mut ctx, &send_block).is_ok();
        assert_eq!(
            send_ok, recv_ok,
            "send vs receive mismatch for dp={dp_active}"
        );

        rust_lines.push(format!("nom {}", if send_ok { "True" } else { "False" }));
    }

    // --- 1b. ProposeAdministratorMethod (emergency, guardian, first-slot, election & reset) ---
    let prop_method = ProposeAdministratorMethod {
        method_name: PROPOSE_ADMINISTRATOR_METHOD_NAME,
    };

    struct ProposeCase {
        admin: u64,
        slots: Vec<(u64, u64)>,
        sender: u64,
        proposed: u64,
        dp_active: bool,
    }

    let prop_cases = vec![
        // Non-emergency state (active admin) -> ErrNotEmergency.
        ProposeCase {
            admin: 7,
            slots: vec![(1, 0), (2, 0), (3, 0), (4, 0), (5, 0)],
            sender: 1,
            proposed: 9,
            dp_active: true,
        },
        // Proposed == 0 -> ErrForbiddenParam.
        ProposeCase {
            admin: 0,
            slots: vec![(1, 0), (2, 0), (3, 0), (4, 0), (5, 0)],
            sender: 1,
            proposed: 0,
            dp_active: true,
        },
        // Non-guardian sender -> ErrNotGuardian.
        ProposeCase {
            admin: 0,
            slots: vec![(1, 0), (2, 0), (3, 0), (4, 0), (5, 0)],
            sender: 42,
            proposed: 9,
            dp_active: true,
        },
        // Duplicate guardian slots [1, 1, 2, 3, 4]: guardian 1 updates ONLY first slot (still 2/5 < 3).
        ProposeCase {
            admin: 0,
            slots: vec![(1, 0), (1, 0), (2, 9), (3, 0), (4, 0)],
            sender: 1,
            proposed: 9,
            dp_active: false,
        },
        // 5 guardians: 2 votes recorded, not yet > 2.
        ProposeCase {
            admin: 0,
            slots: vec![(1, 9), (2, 0), (3, 0), (4, 0), (5, 0)],
            sender: 2,
            proposed: 9,
            dp_active: true,
        },
        // 5 guardians: 3rd vote strictly > 2 -> elects 9 and resets all votes to zero!
        ProposeCase {
            admin: 0,
            slots: vec![(1, 9), (2, 9), (3, 0), (4, 0), (5, 0)],
            sender: 3,
            proposed: 9,
            dp_active: true,
        },
        // 6 guardians: 3rd vote == 6/2 -> recorded, NOT elected.
        ProposeCase {
            admin: 0,
            slots: vec![(1, 9), (2, 9), (3, 0), (4, 0), (5, 0), (6, 0)],
            sender: 3,
            proposed: 9,
            dp_active: true,
        },
        // 6 guardians: 4th vote > 6/2 -> elects 9 and resets all votes to zero!
        ProposeCase {
            admin: 0,
            slots: vec![(1, 9), (2, 9), (3, 9), (4, 0), (5, 0), (6, 0)],
            sender: 4,
            proposed: 9,
            dp_active: true,
        },
    ];

    for case in prop_cases {
        let bend_slots: Vec<String> = case
            .slots
            .iter()
            .map(|(g, v)| format!("M.GuardianSlot{{{}n, {}n}}", g, v))
            .collect();
        bend_queries.push(format!(
            "T.QPropose{{M.GuardianState{{{}n, [{}]}}, {}n, {}n, {}}}",
            case.admin,
            bend_slots.join(", "),
            case.sender,
            case.proposed,
            bend_bool(case.dp_active),
        ));

        let (mut ctx, _) = make_ctx(
            BRIDGE_CONTRACT,
            20,
            1_000,
            case.dp_active,
            Arc::clone(&params),
        );
        empty_bridge_info(addr_id(case.admin))
            .save(&mut ctx.storage_mut())
            .unwrap();
        SecurityInfoVariable {
            guardians: case.slots.iter().map(|(g, _)| addr_id(*g)).collect(),
            guardians_votes: case.slots.iter().map(|(_, v)| addr_id(*v)).collect(),
            administrator_delay: 10,
            soft_delay: 10,
        }
        .save(&mut ctx.storage_mut())
        .unwrap();

        let send_block = AccountBlock {
            address: addr_id(case.sender),
            to_address: BRIDGE_CONTRACT,
            data: ABI_BRIDGE.pack_method_panic(
                PROPOSE_ADMINISTRATOR_METHOD_NAME,
                &[addr_id(case.proposed).into()],
            ),
            ..Default::default()
        };
        let out = match prop_method.receive_block(&mut ctx, &send_block) {
            Err(e) if e.is_vm_error(VmError::NotEmergency) => "err_not_emerg".to_string(),
            Err(e) if e.is_vm_error(VmError::ForbiddenParam) => "err_param".to_string(),
            Err(e) if e.is_vm_error(VmError::NotGuardian) => "err_not_guard".to_string(),
            Ok(_) => {
                let bi = definition::get_bridge_info_variable_with_params(&ctx.storage(), &params)
                    .unwrap();
                let si =
                    definition::get_security_info_variable_with_params(&ctx.storage(), &params)
                        .unwrap();
                let votes_zero = si.guardians_votes.iter().all(|v| v.is_zero());
                let z = if votes_zero { "True" } else { "False" };
                let a_id = id_from_addr(bi.administrator);
                if a_id > 0 {
                    format!("elect:{a_id}:{z}")
                } else {
                    format!("rec:0:{z}")
                }
            }
            Err(other) => panic!("unexpected ProposeAdministrator error: {other:?}"),
        };
        rust_lines.push(format!("prop {out}"));
    }

    // --- 1c. Empirical Majority Threshold via REAL ProposeAdministratorMethod (incl. n = 512!) ---
    let candidate = addr_id(777);
    let votes_elect_real = |votes: usize, n: usize, dp_active: bool| -> bool {
        if votes == 0 {
            return false;
        }
        let (mut ctx, _) = make_ctx(BRIDGE_CONTRACT, 20, 1_000, dp_active, Arc::clone(&params));
        empty_bridge_info(Address::ZERO)
            .save(&mut ctx.storage_mut())
            .unwrap();
        let guardians: Vec<Address> = (1..=n).map(|i| addr_id(i as u64)).collect();
        let mut g_votes = vec![Address::ZERO; n];
        for slot in g_votes.iter_mut().take(votes - 1) {
            *slot = candidate;
        }
        SecurityInfoVariable {
            guardians,
            guardians_votes: g_votes,
            administrator_delay: 10,
            soft_delay: 10,
        }
        .save(&mut ctx.storage_mut())
        .unwrap();
        let send_block = AccountBlock {
            address: addr_id(votes as u64),
            to_address: BRIDGE_CONTRACT,
            data: ABI_BRIDGE
                .pack_method_panic(PROPOSE_ADMINISTRATOR_METHOD_NAME, &[candidate.into()]),
            ..Default::default()
        };
        prop_method.receive_block(&mut ctx, &send_block).unwrap();
        let bi = definition::get_bridge_info_variable_with_params(&ctx.storage(), &params).unwrap();
        bi.administrator == candidate
    };

    // Binary-search exact empirical threshold `t` where `t` votes does NOT elect and `t + 1` DOES.
    let empirical_threshold = |n: usize, dp_active: bool| -> usize {
        let mut lo = 0usize;
        let mut hi = n;
        while lo < hi {
            let mid = lo + (hi - lo).div_ceil(2);
            if votes_elect_real(mid, n, dp_active) {
                hi = mid - 1;
            } else {
                lo = mid;
            }
        }
        lo
    };

    let thr_cases: Vec<(usize, usize, bool)> = vec![
        (2, 5, false),
        (3, 5, false),
        (2, 5, true),
        (3, 5, true),
        (15, 30, true),
        (16, 30, true),
        // Pre-DP uint8(512 / 2) == 0 -> 1 single vote elects!
        (1, 512, false),
        // Post-DP exact 512 / 2 == 256 -> 256 does NOT elect, 257 DOES!
        (1, 512, true),
        (256, 512, true),
        (257, 512, true),
    ];

    for (votes, n, dp_active) in thr_cases {
        bend_queries.push(format!(
            "T.QThreshold{{{}n, {}n, {}}}",
            votes,
            n,
            bend_bool(dp_active)
        ));
        let thr = empirical_threshold(n, dp_active);
        let maj = votes_elect_real(votes, n, dp_active);
        rust_lines.push(format!("thr {thr} {}", if maj { "True" } else { "False" }));
    }

    assert_traces_match("d1_guardians", &bend_queries, &rust_lines);
}

// =============================================================================
// D2: Two-Step TimeChallenge, Halt/Unhalt, Emergency & Readiness Gates
// =============================================================================

#[test]
fn bend_bridge_swap_d2_time_challenge_halt_unhalt_emergency_parity() {
    let params = Arc::new(ProtocolParams::alphanet());
    let (tss_prv, tss_comp, tss_decomp) = find_full_width_keypair(10);
    let (bad_prv, _, _) = find_full_width_keypair(200);

    let mut bend_queries = Vec::new();
    let mut rust_lines = Vec::new();

    // --- 2a. Two-step time_challenge ---
    struct TcCase {
        active: bool,
        start: u64,
        stored_hash: u64,
        now: u64,
        delay: u64,
        params_hash: u64,
    }

    let tc_cases = vec![
        // Inactive -> starts at now.
        TcCase {
            active: false,
            start: 0,
            stored_hash: 0,
            now: 100,
            delay: 5,
            params_hash: 7,
        },
        // Active, matching hash, now < start + delay -> not_due.
        TcCase {
            active: true,
            start: 100,
            stored_hash: 7,
            now: 104,
            delay: 5,
            params_hash: 7,
        },
        // Active, matching hash, exact now == start + delay -> not_due (strict >).
        TcCase {
            active: true,
            start: 100,
            stored_hash: 7,
            now: 105,
            delay: 5,
            params_hash: 7,
        },
        // Active, matching hash, now == start + delay + 1 -> ready & reset!
        TcCase {
            active: true,
            start: 100,
            stored_hash: 7,
            now: 106,
            delay: 5,
            params_hash: 7,
        },
        // Active, mismatched hash -> restarts challenge at now with new hash!
        TcCase {
            active: true,
            start: 100,
            stored_hash: 7,
            now: 120,
            delay: 5,
            params_hash: 9,
        },
    ];

    for case in tc_cases {
        bend_queries.push(format!(
            "T.QTc{{M.TimeChallenge{{{}, {}n, {}n}}, {}n, {}n, {}n}}",
            bend_bool(case.active),
            case.start,
            case.stored_hash,
            case.now,
            case.delay,
            case.params_hash,
        ));

        let (mut ctx, _) = make_ctx(BRIDGE_CONTRACT, case.now, 1_000, true, Arc::clone(&params));
        let method_name = CHANGE_TSS_ECDSA_PUB_KEY_METHOD_NAME;
        if case.active {
            TimeChallengeInfo {
                method_name: GoString::from(method_name),
                params_hash: hash_id(case.stored_hash),
                challenge_start_height: case.start,
            }
            .save(&mut ctx.storage_mut())
            .unwrap();
        }
        let target_hash = hash_id(case.params_hash);
        let tc_str = match time_challenge(&mut ctx, method_name, target_hash.as_bytes(), case.delay)
        {
            Err(e) if e.is_vm_error(VmError::TimeChallengeNotDue) => "not_due".to_string(),
            Ok(out) if out.params_hash.is_zero() => {
                // Verify storage was reset cleanly (`common.rs:716` zeroes `params_hash`).
                let stored =
                    definition::get_time_challenge_info_variable(&ctx.storage(), method_name)
                        .unwrap();
                assert!(stored.is_some_and(|t| t.params_hash.is_zero()));
                "ready".to_string()
            }
            Ok(out) => {
                assert_eq!(out.params_hash, target_hash);
                format!(
                    "started:{}:{}",
                    out.challenge_start_height, case.params_hash
                )
            }
            Err(other) => panic!("unexpected time_challenge error: {other:?}"),
        };
        rust_lines.push(format!("tc {tc_str}"));
    }

    // --- 2b. Bridge security gates: is_halted, can_perform_action, Halt, Unhalt, Emergency ---
    let base_ok = SecSpec {
        admin: 1,
        guardians_ok: true,
        halted: false,
        unhalted_at: 10,
        unhalt_dur: 5,
        allow_keygen: false,
        tss_set: true,
        tss_nonce: 3,
        orch_ok: true,
    };

    let sec_cases: Vec<(SecSpec, u64, u64, bool)> = vec![
        // Operational bridge: admin calls (now = 16 > 10 + 5).
        (base_ok, 16, 1, false),
        // Operational bridge: non-admin with valid TSS sig -> Halt bumps tss_nonce to 4!
        (base_ok, 16, 2, true),
        // Operational bridge: non-admin with bad sig -> Halt returns err_sig.
        (base_ok, 16, 2, false),
        // Cooldown boundary exact == (now = 15 == 10 + 5) -> is_halted=True, can_perform=False!
        (base_ok, 15, 1, false),
        // Already halted: admin unhalts -> unhalted_at = 25; double-halt -> err_already.
        (
            SecSpec {
                halted: true,
                ..base_ok
            },
            25,
            1,
            false,
        ),
        // Already halted: non-admin unhalt -> err_admin.
        (
            SecSpec {
                halted: true,
                ..base_ok
            },
            25,
            2,
            true,
        ),
        // Missing TSS key -> can_perform=False.
        (
            SecSpec {
                tss_set: false,
                ..base_ok
            },
            20,
            1,
            false,
        ),
        // Missing admin -> can_perform=False.
        (
            SecSpec {
                admin: 0,
                ..base_ok
            },
            20,
            2,
            true,
        ),
        // Missing security (< 5 guardians) -> can_perform=False, Emergency -> err_no_sec!
        (
            SecSpec {
                guardians_ok: false,
                ..base_ok
            },
            20,
            1,
            false,
        ),
        // Missing orchestrator info -> can_perform=False.
        (
            SecSpec {
                orch_ok: false,
                ..base_ok
            },
            20,
            1,
            false,
        ),
    ];

    let halt_m = HaltMethod {
        method_name: HALT_METHOD_NAME,
    };
    let unhalt_m = UnhaltMethod {
        method_name: UNHALT_METHOD_NAME,
    };
    let emerg_m = EmergencyMethod {
        method_name: EMERGENCY_METHOD_NAME,
    };

    for (sec, now, sender, sig_ok) in sec_cases {
        bend_queries.push(format!(
            "T.QSec{{{}, {}n, {}n, {}}}",
            sec.to_bend(),
            now,
            sender,
            bend_bool(sig_ok),
        ));

        // 1. Check is_halted & can_perform_action.
        let (mut ctx_check, _) = make_ctx(BRIDGE_CONTRACT, now, 1_000, true, Arc::clone(&params));
        sec.seed_ctx(&mut ctx_check, &tss_comp, &tss_decomp, 5);
        let bi_check =
            definition::get_bridge_info_variable_with_params(&ctx_check.storage(), &params)
                .unwrap();
        let is_halted = check_bridge_halted(&bi_check, &ctx_check).is_err();
        let can_perf = can_perform_action(&ctx_check).is_ok();

        // 2. Check HaltMethod on fresh ctx.
        let (mut ctx_halt, _) = make_ctx(BRIDGE_CONTRACT, now, 1_000, true, Arc::clone(&params));
        sec.seed_ctx(&mut ctx_halt, &tss_comp, &tss_decomp, 5);
        let halt_msg =
            get_basic_method_message(HALT_METHOD_NAME, sec.tss_nonce, NOM_CLASS, CHAIN_ID).unwrap();
        let halt_sig = if sig_ok {
            sign_ecdsa_b64(&tss_prv, &halt_msg)
        } else {
            sign_ecdsa_b64(&bad_prv, &halt_msg)
        };
        let halt_blk = AccountBlock {
            address: addr_id(sender),
            to_address: BRIDGE_CONTRACT,
            data: ABI_BRIDGE
                .pack_method_panic(HALT_METHOD_NAME, &[AbiValue::from(halt_sig.as_str())]),
            ..Default::default()
        };
        let halt_str = match halt_m.receive_block(&mut ctx_halt, &halt_blk) {
            Err(e) if e.is_vm_error(VmError::BridgeHalted) => "err_already".to_string(),
            Err(e) if e.is_vm_error(VmError::InvalidEcdsaSignature) => "err_sig".to_string(),
            Ok(_) => {
                let bi =
                    definition::get_bridge_info_variable_with_params(&ctx_halt.storage(), &params)
                        .unwrap();
                assert!(bi.halted);
                format!("ok:{}", bi.tss_nonce)
            }
            Err(other) => panic!("unexpected Halt error: {other:?}"),
        };

        // 3. Check UnhaltMethod on fresh ctx.
        let (mut ctx_unhalt, _) = make_ctx(BRIDGE_CONTRACT, now, 1_000, true, Arc::clone(&params));
        sec.seed_ctx(&mut ctx_unhalt, &tss_comp, &tss_decomp, 5);
        let unhalt_blk = AccountBlock {
            address: addr_id(sender),
            to_address: BRIDGE_CONTRACT,
            data: ABI_BRIDGE.pack_method_panic(UNHALT_METHOD_NAME, &[]),
            ..Default::default()
        };
        let unhalt_str = match unhalt_m.receive_block(&mut ctx_unhalt, &unhalt_blk) {
            Err(e) if e.is_vm_error(VmError::BridgeNotHalted) => "err_not_halted".to_string(),
            Err(e) if e.is_vm_error(VmError::PermissionDenied) => "err_admin".to_string(),
            Ok(_) => {
                let bi = definition::get_bridge_info_variable_with_params(
                    &ctx_unhalt.storage(),
                    &params,
                )
                .unwrap();
                assert!(!bi.halted);
                format!("ok:{}", bi.unhalted_at)
            }
            Err(other) => panic!("unexpected Unhalt error: {other:?}"),
        };

        // 4. Check EmergencyMethod on fresh ctx.
        let (mut ctx_emerg, _) = make_ctx(BRIDGE_CONTRACT, now, 1_000, true, Arc::clone(&params));
        sec.seed_ctx(&mut ctx_emerg, &tss_comp, &tss_decomp, 5);
        let emerg_blk = AccountBlock {
            address: addr_id(sender),
            to_address: BRIDGE_CONTRACT,
            data: ABI_BRIDGE.pack_method_panic(EMERGENCY_METHOD_NAME, &[]),
            ..Default::default()
        };
        let emerg_str = match emerg_m.receive_block(&mut ctx_emerg, &emerg_blk) {
            Err(e) if e.is_vm_error(VmError::SecurityNotInitialized) => "err_no_sec".to_string(),
            Err(e) if e.is_vm_error(VmError::PermissionDenied) => "err_admin".to_string(),
            Ok(_) => {
                let bi =
                    definition::get_bridge_info_variable_with_params(&ctx_emerg.storage(), &params)
                        .unwrap();
                let tss_set = !bi.compressed_tss_ecdsa_pub_key.is_empty()
                    || !bi.decompressed_tss_ecdsa_pub_key.is_empty();
                format!(
                    "ok:{}:{}:{}",
                    id_from_addr(bi.administrator),
                    if tss_set { "True" } else { "False" },
                    if bi.halted { "True" } else { "False" }
                )
            }
            Err(other) => panic!("unexpected Emergency error: {other:?}"),
        };

        rust_lines.push(format!(
            "sec halted {} can {} halt {} unhalt {} emerg {}",
            if is_halted { "True" } else { "False" },
            if can_perf { "True" } else { "False" },
            halt_str,
            unhalt_str,
            emerg_str,
        ));
    }

    assert_traces_match("d2_sec", &bend_queries, &rust_lines);
}

// =============================================================================
// D3: PR #347 TSS Key Rotation & Post-DP Signature String Length Cap
// =============================================================================

#[test]
fn bend_bridge_swap_d3_pr347_tss_rotation_and_sig_len_parity() {
    let params = Arc::new(ProtocolParams::alphanet());
    let (old_prv, old_comp, old_decomp) = find_full_width_keypair(50);
    let (new_full_prv, new_full_comp, _) = find_full_width_keypair(120);
    let (new_lz_prv, new_lz_comp, _, lz_bytes) = find_leading_zero_keypair();
    let (bad_prv, _, _) = find_full_width_keypair(999);

    let off_curve_33 = encode_base64_std(&[0u8; COMPRESSED_ECDSA_PUB_KEY_LENGTH]);
    let short_32 = encode_base64_std(&[0u8; 32]);

    let change_m = ChangeTssECDSAPubKeyMethod {
        method_name: CHANGE_TSS_ECDSA_PUB_KEY_METHOD_NAME,
    };
    let upd_wrap_m = UpdateWrapRequestMethod {
        method_name: UPDATE_WRAP_REQUEST_METHOD_NAME,
    };
    let unwrap_m = UnwrapTokenMethod {
        method_name: UNWRAP_TOKEN_METHOD_NAME,
    };

    struct TssCase {
        halted: bool,
        allow_keygen: bool,
        tss_nonce: u64,
        tc_active: bool,
        tc_start: u64,
        tc_same_hash: bool,
        sender: u64, // 1 = admin, 2 = non-admin
        len_ok: bool,
        on_curve: bool,
        use_lz_key: bool,
        old_sig_ok: bool,
        new_sig_ok: bool,
        now: u64,
        sd: u64,
        sig_len: usize,
        dp_active: bool,
    }

    let cases = vec![
        // 1. Off-curve 33B pre-DP: send allowed (True), receive rejects (err_curve)!
        TssCase {
            halted: false,
            allow_keygen: true,
            tss_nonce: 2,
            tc_active: false,
            tc_start: 0,
            tc_same_hash: false,
            sender: 2,
            len_ok: true,
            on_curve: false,
            use_lz_key: false,
            old_sig_ok: true,
            new_sig_ok: true,
            now: 50,
            sd: 5,
            sig_len: 89,
            dp_active: false,
        },
        // 2. Off-curve 33B post-DP: send rejected (False), receive rejects (err_curve), siglen 89 False!
        TssCase {
            halted: false,
            allow_keygen: true,
            tss_nonce: 2,
            tc_active: false,
            tc_start: 0,
            tc_same_hash: false,
            sender: 2,
            len_ok: true,
            on_curve: false,
            use_lz_key: false,
            old_sig_ok: true,
            new_sig_ok: true,
            now: 50,
            sd: 5,
            sig_len: 89,
            dp_active: true,
        },
        // 3. Wrong length 32B post-DP: send rejected (False), siglen 88 True.
        TssCase {
            halted: false,
            allow_keygen: true,
            tss_nonce: 2,
            tc_active: false,
            tc_start: 0,
            tc_same_hash: false,
            sender: 2,
            len_ok: false,
            on_curve: false,
            use_lz_key: false,
            old_sig_ok: true,
            new_sig_ok: true,
            now: 50,
            sd: 5,
            sig_len: 88,
            dp_active: true,
        },
        // 4. Non-admin with allow_keygen=false -> err_not_allowed.
        TssCase {
            halted: false,
            allow_keygen: false,
            tss_nonce: 4,
            tc_active: false,
            tc_start: 0,
            tc_same_hash: false,
            sender: 2,
            len_ok: true,
            on_curve: true,
            use_lz_key: false,
            old_sig_ok: true,
            new_sig_ok: true,
            now: 50,
            sd: 5,
            sig_len: 88,
            dp_active: true,
        },
        // 5. Non-admin missing old sig -> err_sig.
        TssCase {
            halted: false,
            allow_keygen: true,
            tss_nonce: 4,
            tc_active: false,
            tc_start: 0,
            tc_same_hash: false,
            sender: 2,
            len_ok: true,
            on_curve: true,
            use_lz_key: false,
            old_sig_ok: false,
            new_sig_ok: true,
            now: 50,
            sd: 5,
            sig_len: 88,
            dp_active: true,
        },
        // 6. Non-admin missing new sig -> err_sig.
        TssCase {
            halted: false,
            allow_keygen: true,
            tss_nonce: 4,
            tc_active: false,
            tc_start: 0,
            tc_same_hash: false,
            sender: 2,
            len_ok: true,
            on_curve: true,
            use_lz_key: false,
            old_sig_ok: true,
            new_sig_ok: false,
            now: 50,
            sd: 5,
            sig_len: 88,
            dp_active: true,
        },
        // 7. Non-admin valid dual sigs on leading-zero key POST-DP -> 65B, allow_keygen=False, nonce+1!
        TssCase {
            halted: false,
            allow_keygen: true,
            tss_nonce: 4,
            tc_active: false,
            tc_start: 0,
            tc_same_hash: false,
            sender: 2,
            len_ok: true,
            on_curve: true,
            use_lz_key: true,
            old_sig_ok: true,
            new_sig_ok: true,
            now: 50,
            sd: 5,
            sig_len: 88,
            dp_active: true,
        },
        // 8. Non-admin valid dual sigs on full-width key PRE-DP -> 65B, nonce+1, siglen 89 True!
        //    (Note: leading-zero key pre-DP has <65B decompressed key, which is tested in case 12
        //    for admin TimeChallenge rotation and explicitly fails check_ecdsa_signature pre-DP —
        //    the exact PR #347 bug fixed in post-DP case 7!)
        TssCase {
            halted: false,
            allow_keygen: true,
            tss_nonce: 4,
            tc_active: false,
            tc_start: 0,
            tc_same_hash: false,
            sender: 2,
            len_ok: true,
            on_curve: true,
            use_lz_key: false,
            old_sig_ok: true,
            new_sig_ok: true,
            now: 50,
            sd: 5,
            sig_len: 89,
            dp_active: false,
        },
        // 9. Admin while HALTED=true, step 1 -> starts soft-delay TimeChallenge (tc_started).
        TssCase {
            halted: true,
            allow_keygen: true,
            tss_nonce: 7,
            tc_active: false,
            tc_start: 0,
            tc_same_hash: false,
            sender: 1,
            len_ok: true,
            on_curve: true,
            use_lz_key: true,
            old_sig_ok: false,
            new_sig_ok: false,
            now: 50,
            sd: 5,
            sig_len: 88,
            dp_active: true,
        },
        // 10. Admin while HALTED=true, exact now == start + sd -> tc_not_due.
        TssCase {
            halted: true,
            allow_keygen: true,
            tss_nonce: 7,
            tc_active: true,
            tc_start: 50,
            tc_same_hash: true,
            sender: 1,
            len_ok: true,
            on_curve: true,
            use_lz_key: true,
            old_sig_ok: false,
            new_sig_ok: false,
            now: 55,
            sd: 5,
            sig_len: 88,
            dp_active: true,
        },
        // 11. Admin while HALTED=true, now == start + sd + 1, POST-DP leading-zero key -> ok, nonce unchanged, 65B!
        TssCase {
            halted: true,
            allow_keygen: true,
            tss_nonce: 7,
            tc_active: true,
            tc_start: 50,
            tc_same_hash: true,
            sender: 1,
            len_ok: true,
            on_curve: true,
            use_lz_key: true,
            old_sig_ok: false,
            new_sig_ok: false,
            now: 56,
            sd: 5,
            sig_len: 88,
            dp_active: true,
        },
        // 12. Admin while HALTED=true, now == start + sd + 1, PRE-DP leading-zero key -> ok, nonce unchanged, <65B!
        TssCase {
            halted: true,
            allow_keygen: true,
            tss_nonce: 7,
            tc_active: true,
            tc_start: 50,
            tc_same_hash: true,
            sender: 1,
            len_ok: true,
            on_curve: true,
            use_lz_key: true,
            old_sig_ok: false,
            new_sig_ok: false,
            now: 56,
            sd: 5,
            sig_len: 89,
            dp_active: false,
        },
    ];

    let mut bend_queries = Vec::new();
    let mut rust_lines = Vec::new();

    for c in cases {
        let lead_zeros = if c.use_lz_key { lz_bytes } else { 0 };
        let sec = SecSpec {
            admin: 1,
            guardians_ok: true,
            halted: c.halted,
            unhalted_at: 0,
            unhalt_dur: 0,
            allow_keygen: c.allow_keygen,
            tss_set: true,
            tss_nonce: c.tss_nonce,
            orch_ok: true,
        };
        let ph: u64 = 77;
        let tc_h: u64 = if c.tc_same_hash { ph } else { 11 };
        bend_queries.push(format!(
            "T.QTss{{{}, M.TimeChallenge{{{}, {}n, {}n}}, {}n, {}, {}, {}n, {}, {}, {}n, {}n, {}n, {}n, {}}}",
            sec.to_bend(),
            bend_bool(c.tc_active),
            c.tc_start,
            tc_h,
            c.sender,
            bend_bool(c.len_ok),
            bend_bool(c.on_curve),
            lead_zeros,
            bend_bool(c.old_sig_ok),
            bend_bool(c.new_sig_ok),
            c.now,
            c.sd,
            ph,
            c.sig_len,
            bend_bool(c.dp_active),
        ));

        let (new_prv, pk_b64) = if !c.len_ok {
            (&new_full_prv, short_32.as_str())
        } else if !c.on_curve {
            (&new_full_prv, off_curve_33.as_str())
        } else if c.use_lz_key {
            (&new_lz_prv, new_lz_comp.as_str())
        } else {
            (&new_full_prv, new_full_comp.as_str())
        };

        // Build real ChangeTssECDSAPubKey send block with real secp256k1 signatures.
        let (old_sig_str, new_sig_str) = if c.on_curve && c.len_ok {
            let msg = get_change_pub_key_message(
                CHANGE_TSS_ECDSA_PUB_KEY_METHOD_NAME,
                NOM_CLASS,
                CHAIN_ID,
                c.tss_nonce,
                pk_b64,
            )
            .unwrap();
            let os = if c.old_sig_ok {
                sign_ecdsa_b64(&old_prv, &msg)
            } else {
                sign_ecdsa_b64(&bad_prv, &msg)
            };
            let ns = if c.new_sig_ok {
                sign_ecdsa_b64(new_prv, &msg)
            } else {
                sign_ecdsa_b64(&bad_prv, &msg)
            };
            (os, ns)
        } else {
            (String::new(), String::new())
        };

        let send_block = AccountBlock {
            address: addr_id(c.sender),
            to_address: BRIDGE_CONTRACT,
            data: ABI_BRIDGE.pack_method_panic(
                CHANGE_TSS_ECDSA_PUB_KEY_METHOD_NAME,
                &[
                    AbiValue::from(pk_b64),
                    AbiValue::from(old_sig_str.as_str()),
                    AbiValue::from(new_sig_str.as_str()),
                ],
            ),
            ..Default::default()
        };

        // 1. Send validation (base + DP spork rule).
        let send_valid = change_m.validate_send_block(&send_block, &params).is_ok()
            && (!c.dp_active
                || change_m
                    .validate_send_block_dynamic_plasma(&send_block, &params)
                    .is_ok());

        // 2. Real decompression length for the key (using real secp256k1 helpers matching bridge.rs).
        let sample_comp = if c.use_lz_key {
            decode_base64_go_std(&new_lz_comp).unwrap()
        } else {
            decode_base64_go_std(&new_full_comp).unwrap()
        };
        let dlen = if c.dp_active {
            secp256k1_decompress_pubkey(&sample_comp).unwrap().len()
        } else {
            secp256k1_decompress_pubkey_minimal_coords(&sample_comp)
                .unwrap()
                .len()
        };

        // 3. Real signature-string length check via BOTH UpdateWrapRequestMethod & UnwrapTokenMethod.
        let sig_payload = "A".repeat(c.sig_len);
        let upd_blk = AccountBlock {
            address: addr_id(2),
            to_address: BRIDGE_CONTRACT,
            data: ABI_BRIDGE.pack_method_panic(
                UPDATE_WRAP_REQUEST_METHOD_NAME,
                &[hash_id(1).into(), AbiValue::from(sig_payload.as_str())],
            ),
            ..Default::default()
        };
        let unwr_blk = AccountBlock {
            address: addr_id(2),
            to_address: BRIDGE_CONTRACT,
            data: ABI_BRIDGE.pack_method_panic(
                UNWRAP_TOKEN_METHOD_NAME,
                &[
                    EVM_CLASS.into(),
                    EVM_CHAIN_ID.into(),
                    hash_id(1).into(),
                    0u32.into(),
                    addr_id(2).into(),
                    AbiValue::from(EVM_TOKEN_HEX),
                    AbiValue::from(I512::from_u64(100)),
                    AbiValue::from(sig_payload.as_str()),
                ],
            ),
            ..Default::default()
        };
        let siglen_upd = !c.dp_active
            || upd_wrap_m
                .validate_send_block_dynamic_plasma(&upd_blk, &params)
                .is_ok();
        let siglen_unwr = !c.dp_active
            || unwrap_m
                .validate_send_block_dynamic_plasma(&unwr_blk, &params)
                .is_ok();
        assert_eq!(siglen_upd, siglen_unwr);

        // 4. Real ChangeTssECDSAPubKeyMethod::receive_block execution!
        let (mut ctx, _) = make_ctx(
            BRIDGE_CONTRACT,
            c.now,
            1_000,
            c.dp_active,
            Arc::clone(&params),
        );
        sec.seed_ctx(&mut ctx, &old_comp, &old_decomp, c.sd);
        if c.tc_active && c.on_curve && c.len_ok {
            let expected_dbytes = if c.dp_active {
                secp256k1_decompress_pubkey(&sample_comp).unwrap().to_vec()
            } else {
                secp256k1_decompress_pubkey_minimal_coords(&sample_comp).unwrap()
            };
            let tc_params_hash = if c.tc_same_hash {
                Hash::from_bytes_panic(&hash_bytes(&expected_dbytes))
            } else {
                hash_id(999)
            };
            TimeChallengeInfo {
                method_name: GoString::from(CHANGE_TSS_ECDSA_PUB_KEY_METHOD_NAME),
                params_hash: tc_params_hash,
                challenge_start_height: c.tc_start,
            }
            .save(&mut ctx.storage_mut())
            .unwrap();
        }

        let rot_str = match change_m.receive_block(&mut ctx, &send_block) {
            Err(e)
                if e.is_vm_error(VmError::InvalidCompressedEcdsaPubKey)
                    || e.is_vm_error(VmError::InvalidCompressedEcdsaPubKeyLength) =>
            {
                "err_curve".to_string()
            }
            Err(e) if e.is_vm_error(VmError::NotAllowedToChangeTss) => {
                "err_not_allowed".to_string()
            }
            Err(e) if e.is_vm_error(VmError::InvalidEcdsaSignature) => "err_sig".to_string(),
            Err(e) if e.is_vm_error(VmError::TimeChallengeNotDue) => "tc_not_due".to_string(),
            Ok(_) => {
                let tc_after = definition::get_time_challenge_info_variable(
                    &ctx.storage(),
                    CHANGE_TSS_ECDSA_PUB_KEY_METHOD_NAME,
                )
                .unwrap();
                if tc_after.is_some_and(|t| !t.params_hash.is_zero()) {
                    "tc_started".to_string()
                } else {
                    let bi =
                        definition::get_bridge_info_variable_with_params(&ctx.storage(), &params)
                            .unwrap();
                    let stored_dlen =
                        decode_base64_go_std(bi.decompressed_tss_ecdsa_pub_key.as_str().unwrap())
                            .unwrap()
                            .len();
                    assert_eq!(stored_dlen, dlen);
                    format!(
                        "ok:{}:{}:{}:{}",
                        if bi.allow_key_gen { "True" } else { "False" },
                        if !bi.compressed_tss_ecdsa_pub_key.is_empty() {
                            "True"
                        } else {
                            "False"
                        },
                        bi.tss_nonce,
                        stored_dlen,
                    )
                }
            }
            Err(other) => panic!("unexpected ChangeTssECDSAPubKey error: {other:?}"),
        };

        rust_lines.push(format!(
            "tss send {} dlen {} siglen {} rot {}",
            if send_valid { "True" } else { "False" },
            dlen,
            if siglen_upd { "True" } else { "False" },
            rot_str,
        ));
    }

    assert_traces_match("d3_tss", &bend_queries, &rust_lines);
}

// =============================================================================
// D4: Wrap/Unwrap/Revoke/Redeem Conservation & Delay Boundaries
// =============================================================================

#[test]
fn bend_bridge_swap_d4_wrap_unwrap_revoke_redeem_parity() {
    let params = Arc::new(ProtocolParams::alphanet());
    let (tss_prv, tss_comp, tss_decomp) = find_full_width_keypair(77);
    let admin = addr_id(1);
    let user = addr_id(2);
    let sec_ok = SecSpec {
        admin: 1,
        guardians_ok: true,
        halted: false,
        unhalted_at: 0,
        unhalt_dur: 0,
        allow_keygen: false,
        tss_set: true,
        tss_nonce: 0,
        orch_ok: true,
    };

    let set_pair_m = SetTokenPairMethod {
        method_name: SET_TOKEN_PAIR_METHOD,
    };
    let wrap_m = WrapTokenMethod {
        method_name: WRAP_TOKEN_METHOD_NAME,
    };
    let unwrap_m = UnwrapTokenMethod {
        method_name: UNWRAP_TOKEN_METHOD_NAME,
    };
    let revoke_m = RevokeUnwrapRequestMethod {
        method_name: REVOKE_UNWRAP_REQUEST_METHOD_NAME,
    };
    let redeem_m = RedeemMethod {
        method_name: REDEEM_UNWRAP_METHOD_NAME,
    };

    let mut bend_queries = Vec::new();
    let mut rust_lines = Vec::new();

    // --- 4a. WrapToken fee/burn/lock conservation ---
    let wrap_cases: Vec<(u64, u32, bool)> = vec![
        (10_000, 10_001, false),
        (10_000, 10_001, true),
        (10_000, 0, false),
        (10_000, 0, true),
        (10_000, 100, false),
        (10_000, 100, true),
        (1_234, 333, true),
        (1_234, 333, false),
        (5_000, 10_000, true),
        (5_000, 10_000, false),
    ];

    for (i, &(amount, fee_pct, owned)) in wrap_cases.iter().enumerate() {
        bend_queries.push(format!(
            "T.QWrap{{{}n, {}n, {}}}",
            amount,
            fee_pct,
            bend_bool(owned)
        ));

        let zts = if owned {
            owned_zts()
        } else {
            ZNN_TOKEN_STANDARD
        };
        let pair_blk = AccountBlock {
            address: admin,
            to_address: BRIDGE_CONTRACT,
            data: ABI_BRIDGE.pack_method_panic(
                SET_TOKEN_PAIR_METHOD,
                &[
                    EVM_CLASS.into(),
                    EVM_CHAIN_ID.into(),
                    zts.into(),
                    AbiValue::from(EVM_TOKEN_HEX),
                    true.into(),
                    true.into(),
                    owned.into(),
                    AbiValue::from(I512::from_u64(1)),
                    fee_pct.into(),
                    5u32.into(),
                    AbiValue::from("{}"),
                ],
            ),
            ..Default::default()
        };

        if set_pair_m.validate_send_block(&pair_blk, &params).is_err() {
            rust_lines.push("wrap err".to_string());
            continue;
        }

        let (mut ctx, _) = make_ctx(BRIDGE_CONTRACT, 50, 1_000, true, Arc::clone(&params));
        sec_ok.seed_ctx(&mut ctx, &tss_comp, &tss_decomp, 5);
        let net = NetworkInfo {
            network_class: EVM_CLASS,
            id: EVM_CHAIN_ID,
            name: GoString::from("Ethereum"),
            contract_address: GoString::from(EVM_CONTRACT_HEX),
            metadata: GoString::from("{}"),
            token_pairs: Some(vec![TokenPair {
                token_standard: zts,
                token_address: GoString::from(EVM_TOKEN_HEX),
                bridgeable: true,
                redeemable: true,
                owned,
                min_amount: I512::from_u64(1),
                fee_percentage: fee_pct,
                redeem_delay: 5,
                metadata: GoString::from("{}"),
            }]),
        };
        definition::encode_network_info(&net)
            .unwrap()
            .save(&mut ctx.storage_mut())
            .unwrap();

        let wrap_id = hash_id(1000 + i as u64);
        let wrap_blk = AccountBlock {
            hash: wrap_id,
            address: user,
            to_address: BRIDGE_CONTRACT,
            token_standard: zts,
            amount: WireInt::from_u64(amount),
            data: ABI_BRIDGE.pack_method_panic(
                WRAP_TOKEN_METHOD_NAME,
                &[
                    EVM_CLASS.into(),
                    EVM_CHAIN_ID.into(),
                    AbiValue::from(EVM_DEST_HEX),
                ],
            ),
            ..Default::default()
        };
        let descendants = wrap_m.receive_block(&mut ctx, &wrap_blk).unwrap();
        let req = definition::get_wrap_token_request_by_id(&ctx.storage(), wrap_id).unwrap();
        let fees = definition::get_zts_fees_info_variable(&ctx.storage(), zts).unwrap();
        assert_eq!(fees.accumulated_fee, req.fee);

        let fee_u64 = req.fee.mag.low_u64();
        let burned_u64 = if owned {
            assert_eq!(descendants.len(), 1);
            assert_eq!(descendants[0].to_address, TOKEN_CONTRACT);
            descendants[0].amount.as_u256().unwrap().low_u64()
        } else {
            assert!(descendants.is_empty());
            0
        };
        let locked_u64 = amount - burned_u64;
        rust_lines.push(format!("wrap ok:{fee_u64}:{burned_u64}:{locked_u64}"));
    }

    // --- 4b. UnwrapToken + RevokeUnwrapRequest + Redeem (two-attempt claim-once & delay) ---
    struct UnwrapRedeemCase {
        pre_existing: Vec<(u64, u32, u64, u64, bool, bool)>, // (tx, log, amt, reg_h, redeemed, revoked)
        tx: u64,
        log: u32,
        amt: u64,
        reg_h: u64,
        do_revoke: bool,
        bridge_bal: u64,
        cur_delay: u32,
        redeemable_at_redeem: bool,
        owned: bool,
        now: u64,
    }

    let ur_cases = [
        // 1. Fresh owned unwrap, now = reg_h + cur_delay - 1 -> err_delay.
        UnwrapRedeemCase {
            pre_existing: vec![],
            tx: 1,
            log: 0,
            amt: 500,
            reg_h: 100,
            do_revoke: false,
            bridge_bal: 0,
            cur_delay: 5,
            redeemable_at_redeem: true,
            owned: true,
            now: 104,
        },
        // 2. Fresh owned unwrap, exact now == reg_h + cur_delay, redeemable flipped false -> r1 ok (mint), r2 err_already!
        //    Only before DynamicPlasmaSpork: afterwards both attempts are refused (go-zenon-v1 #154).
        UnwrapRedeemCase {
            pre_existing: vec![],
            tx: 1,
            log: 0,
            amt: 500,
            reg_h: 100,
            do_revoke: false,
            bridge_bal: 0,
            cur_delay: 5,
            redeemable_at_redeem: false,
            owned: true,
            now: 105,
        },
        // 3. Fresh non-owned unwrap, sufficient balance -> r1 ok (pays 500, bal 1000->500), r2 err_already!
        UnwrapRedeemCase {
            pre_existing: vec![],
            tx: 2,
            log: 1,
            amt: 500,
            reg_h: 100,
            do_revoke: false,
            bridge_bal: 1_000,
            cur_delay: 5,
            redeemable_at_redeem: true,
            owned: false,
            now: 105,
        },
        // 4. Fresh non-owned unwrap, insufficient balance -> r1 err_funds, r2 err_funds!
        UnwrapRedeemCase {
            pre_existing: vec![],
            tx: 2,
            log: 1,
            amt: 500,
            reg_h: 100,
            do_revoke: false,
            bridge_bal: 499,
            cur_delay: 5,
            redeemable_at_redeem: true,
            owned: false,
            now: 110,
        },
        // 5. Duplicate (tx, log) already registered -> reg dup, then redeem existing entry!
        UnwrapRedeemCase {
            pre_existing: vec![(3, 2, 300, 100, false, false)],
            tx: 3,
            log: 2,
            amt: 999,
            reg_h: 100,
            do_revoke: false,
            bridge_bal: 1_000,
            cur_delay: 5,
            redeemable_at_redeem: true,
            owned: false,
            now: 105,
        },
        // 6. Same tx, DIFFERENT log_index -> reg ok!
        UnwrapRedeemCase {
            pre_existing: vec![(3, 2, 300, 100, false, false)],
            tx: 3,
            log: 3,
            amt: 400,
            reg_h: 100,
            do_revoke: false,
            bridge_bal: 1_000,
            cur_delay: 5,
            redeemable_at_redeem: true,
            owned: false,
            now: 105,
        },
        // 7. Revoked before redeem -> permanent err_revoked even after delay!
        UnwrapRedeemCase {
            pre_existing: vec![],
            tx: 4,
            log: 0,
            amt: 250,
            reg_h: 100,
            do_revoke: true,
            bridge_bal: 1_000,
            cur_delay: 5,
            redeemable_at_redeem: true,
            owned: true,
            now: 200,
        },
        // 8. Pair redeem_delay increased to 20 between Unwrap and Redeem -> now=110 < 120 -> err_delay!
        UnwrapRedeemCase {
            pre_existing: vec![],
            tx: 5,
            log: 0,
            amt: 250,
            reg_h: 100,
            do_revoke: false,
            bridge_bal: 1_000,
            cur_delay: 20,
            redeemable_at_redeem: true,
            owned: true,
            now: 110,
        },
    ];

    for (c, dynamic_plasma) in ur_cases.iter().flat_map(|c| [(c, false), (c, true)]) {
        let bend_store: Vec<String> = c
            .pre_existing
            .iter()
            .map(|&(tx, log, amt, rh, red, rev)| {
                format!(
                    "M.UnwrapEntry{{{}n, {}n, {}n, {}n, {}, {}}}",
                    tx,
                    log,
                    amt,
                    rh,
                    bend_bool(red),
                    bend_bool(rev),
                )
            })
            .collect();
        let bend_query = format!(
            "T.QUnwrapRedeem{{[{}], {}n, {}n, {}n, {}n, {}, {}n, {}n, {}, {}n}}",
            bend_store.join(", "),
            c.tx,
            c.log,
            c.amt,
            c.reg_h,
            bend_bool(c.do_revoke),
            c.bridge_bal,
            c.cur_delay,
            bend_bool(c.owned),
            c.now,
        );

        let zts = if c.owned {
            owned_zts()
        } else {
            ZNN_TOKEN_STANDARD
        };
        let (mut ctx, m_store) = make_ctx(
            BRIDGE_CONTRACT,
            c.reg_h,
            1_000,
            dynamic_plasma,
            Arc::clone(&params),
        );
        sec_ok.seed_ctx(&mut ctx, &tss_comp, &tss_decomp, 5);
        ctx.set_balance(zts, U256::from_u64(c.bridge_bal)).unwrap();

        let save_net = |ctx: &mut EmbeddedVmCtx<'_>, delay: u32, redeemable: bool| {
            let net = NetworkInfo {
                network_class: EVM_CLASS,
                id: EVM_CHAIN_ID,
                name: GoString::from("Ethereum"),
                contract_address: GoString::from(EVM_CONTRACT_HEX),
                metadata: GoString::from("{}"),
                token_pairs: Some(vec![TokenPair {
                    token_standard: zts,
                    token_address: GoString::from(EVM_TOKEN_HEX),
                    bridgeable: true,
                    redeemable,
                    owned: c.owned,
                    min_amount: I512::from_u64(1),
                    fee_percentage: 0,
                    redeem_delay: delay,
                    metadata: GoString::from("{}"),
                }]),
            };
            definition::encode_network_info(&net)
                .unwrap()
                .save(&mut ctx.storage_mut())
                .unwrap();
        };
        // Register with initial delay=5 and redeemable=true, then update to cur_delay & redeemable_at_redeem before Redeem!
        save_net(&mut ctx, 5, true);

        for &(tx, log, amt, rh, red, rev) in &c.pre_existing {
            UnwrapTokenRequest {
                registration_momentum_height: rh,
                network_class: EVM_CLASS,
                chain_id: EVM_CHAIN_ID,
                transaction_hash: hash_id(tx),
                log_index: log,
                to_address: user,
                token_address: GoString::from(EVM_TOKEN_HEX),
                token_standard: zts,
                amount: I512::from_u64(amt),
                signature: GoString::new(),
                redeemed: u8::from(red),
                revoked: u8::from(rev),
            }
            .save(&mut ctx.storage_mut())
            .unwrap();
        }

        // Step 1: Real UnwrapTokenMethod::receive_block with real TSS signature.
        let unwrap_param = UnwrapTokenParam {
            network_class: EVM_CLASS,
            chain_id: EVM_CHAIN_ID,
            transaction_hash: hash_id(c.tx),
            log_index: c.log,
            to_address: user,
            token_address: GoString::from(EVM_TOKEN_HEX),
            amount: I512::from_u64(c.amt),
            signature: GoString::new(),
        };
        let unwrap_msg = get_unwrap_token_request_message(&unwrap_param).unwrap();
        let unwrap_sig = sign_ecdsa_b64(&tss_prv, &unwrap_msg);
        let unwrap_blk = AccountBlock {
            address: user,
            to_address: BRIDGE_CONTRACT,
            data: ABI_BRIDGE.pack_method_panic(
                UNWRAP_TOKEN_METHOD_NAME,
                &[
                    EVM_CLASS.into(),
                    EVM_CHAIN_ID.into(),
                    hash_id(c.tx).into(),
                    c.log.into(),
                    user.into(),
                    AbiValue::from(EVM_TOKEN_HEX),
                    AbiValue::from(I512::from_u64(c.amt)),
                    AbiValue::from(unwrap_sig.as_str()),
                ],
            ),
            ..Default::default()
        };
        let reg_str = match unwrap_m.receive_block(&mut ctx, &unwrap_blk) {
            Ok(_) => "ok",
            Err(e) if e.is_vm_error(VmError::InvalidTransactionHash) => "dup",
            Err(other) => panic!("unexpected UnwrapToken error: {other:?}"),
        };

        // Step 2: Optional real RevokeUnwrapRequestMethod::receive_block.
        if c.do_revoke {
            let rev_blk = AccountBlock {
                address: admin,
                to_address: BRIDGE_CONTRACT,
                data: ABI_BRIDGE.pack_method_panic(
                    REVOKE_UNWRAP_REQUEST_METHOD_NAME,
                    &[hash_id(c.tx).into(), c.log.into()],
                ),
                ..Default::default()
            };
            revoke_m.receive_block(&mut ctx, &rev_blk).unwrap();
        }

        // Step 3: Advance frontier to `now`, apply current pair settings, run two RedeemMethod calls.
        m_store.set_height_and_time(c.now, 2_000);
        save_net(&mut ctx, c.cur_delay, c.redeemable_at_redeem);

        let redeem_blk = AccountBlock {
            address: user,
            to_address: BRIDGE_CONTRACT,
            data: ABI_BRIDGE.pack_method_panic(
                REDEEM_UNWRAP_METHOD_NAME,
                &[hash_id(c.tx).into(), c.log.into()],
            ),
            ..Default::default()
        };

        let run_redeem = |ctx: &mut EmbeddedVmCtx<'_>| -> String {
            ctx.overlay_mut().save();
            let res = redeem_m.receive_block(ctx, &redeem_blk);
            if res.is_ok() {
                ctx.overlay_mut().done();
            } else {
                ctx.overlay_mut().reset();
            }
            match res {
                Err(e) if e.is_vm_error(VmError::DataNonExistent) => "err_missing".to_string(),
                Err(e) if e.is_vm_error(VmError::InvalidRedeemRequest) => {
                    let req = definition::get_unwrap_token_request_by_tx_hash_and_log(
                        &ctx.storage(),
                        hash_id(c.tx),
                        c.log,
                    )
                    .unwrap();
                    if req.revoked > 0 {
                        "err_revoked".to_string()
                    } else {
                        assert!(req.redeemed > 0);
                        "err_already".to_string()
                    }
                }
                Err(e) if e.is_vm_error(VmError::InvalidRedeemPeriod) => "err_delay".to_string(),
                Err(e) if e.is_vm_error(VmError::TokenNotRedeemable) => {
                    "err_not_redeemable".to_string()
                }
                Err(e) if e.is_vm_error(VmError::InsufficientBalance) => "err_funds".to_string(),
                Ok(desc) => {
                    assert_eq!(desc.len(), 1);
                    if c.owned {
                        assert_eq!(desc[0].to_address, TOKEN_CONTRACT);
                        let vals = ABI_TOKEN
                            .unpack_method(MINT_METHOD_NAME, &desc[0].data)
                            .unwrap();
                        let minted = vals[1].clone().into_i512().unwrap().mag.low_u64();
                        let bal = ctx.get_balance(zts).unwrap().low_u64();
                        format!("ok:{bal}:{minted}:{minted}")
                    } else {
                        assert_eq!(desc[0].to_address, user);
                        let paid = desc[0].amount.as_u256().unwrap().low_u64();
                        let prev_bal = ctx.get_balance(zts).unwrap();
                        let new_bal = prev_bal.checked_sub(U256::from_u64(paid)).unwrap();
                        ctx.set_balance(zts, new_bal).unwrap();
                        format!("ok:{}:0:{paid}", new_bal.low_u64())
                    }
                }
                Err(other) => panic!("unexpected Redeem error: {other:?}"),
            }
        };

        let r1 = run_redeem(&mut ctx);
        let r2 = run_redeem(&mut ctx);
        let rust_line = format!("ur reg {reg_str} r1 {r1} r2 {r2}");
        if dynamic_plasma && !c.redeemable_at_redeem {
            // The model has no spork gate and lets the current pair's `redeemable` flag lapse.
            assert_eq!(
                rust_line,
                "ur reg ok r1 err_not_redeemable r2 err_not_redeemable"
            );
            continue;
        }
        bend_queries.push(bend_query);
        rust_lines.push(rust_line);
    }

    assert_traces_match("d4_wrap_unwrap_redeem", &bend_queries, &rust_lines);
}

// =============================================================================
// D5: Swap Decay Schedule & Address-Bound Secp256k1 RetrieveAssets
// =============================================================================

#[test]
fn bend_bridge_swap_d5_swap_decay_and_retrieve_parity() {
    let mut params_val = ProtocolParams::alphanet();
    params_val.epoch_duration = Duration::from_secs(100);
    let params = Arc::new(params_val);

    let (swap_prv1, _, swap_uncomp1) = secp_keypair(42);
    let (swap_prv2, _, swap_uncomp2) = secp_keypair(84);
    let key1_bytes = decode_base64_go_std(&swap_uncomp1).unwrap();
    let key2_bytes = decode_base64_go_std(&swap_uncomp2).unwrap();
    let key1_hash = pub_key_to_key_id_hash(&key1_bytes);
    let key2_hash = pub_key_to_key_id_hash(&key2_bytes);

    let retrieve_m = SwapRetrieveAssetsMethod {
        method_name: RETRIEVE_ASSETS_METHOD_NAME,
    };

    struct SwapCase {
        entries: Vec<(u64, u64, u64)>, // (key_id: 1 or 2, znn, qsr)
        key_id: u64,
        sender: u64,
        sig_addr: u64,
        sig_valid: bool,
        send_amt: u64,
        epoch: u64,
    }

    let cases = vec![
        // Exact decay schedule boundaries + two-attempt replay protection:
        // epoch 0, 89, 90, 118 -> 100%.
        SwapCase {
            entries: vec![(1, 1_000, 500)],
            key_id: 1,
            sender: 10,
            sig_addr: 10,
            sig_valid: true,
            send_amt: 0,
            epoch: 0,
        },
        SwapCase {
            entries: vec![(1, 1_000, 500)],
            key_id: 1,
            sender: 10,
            sig_addr: 10,
            sig_valid: true,
            send_amt: 0,
            epoch: 89,
        },
        SwapCase {
            entries: vec![(1, 1_000, 500)],
            key_id: 1,
            sender: 10,
            sig_addr: 10,
            sig_valid: true,
            send_amt: 0,
            epoch: 90,
        },
        SwapCase {
            entries: vec![(1, 1_000, 500)],
            key_id: 1,
            sender: 10,
            sig_addr: 10,
            sig_valid: true,
            send_amt: 0,
            epoch: 118,
        },
        // epoch 119 -> 90% (exact +1 tick boundary!).
        SwapCase {
            entries: vec![(1, 1_000, 500)],
            key_id: 1,
            sender: 10,
            sig_addr: 10,
            sig_valid: true,
            send_amt: 0,
            epoch: 119,
        },
        // epoch 148 -> 90%, epoch 149 -> 80%.
        SwapCase {
            entries: vec![(1, 1_000, 500)],
            key_id: 1,
            sender: 10,
            sig_addr: 10,
            sig_valid: true,
            send_amt: 0,
            epoch: 148,
        },
        SwapCase {
            entries: vec![(1, 1_000, 500)],
            key_id: 1,
            sender: 10,
            sig_addr: 10,
            sig_valid: true,
            send_amt: 0,
            epoch: 149,
        },
        // epoch 388 -> 10% (last non-zero tick).
        SwapCase {
            entries: vec![(1, 1_000, 500)],
            key_id: 1,
            sender: 10,
            sig_addr: 10,
            sig_valid: true,
            send_amt: 0,
            epoch: 388,
        },
        // epoch 389 -> 0%: emits 0 descendants AND zeroes entry so r2 returns err_nonexistent!
        SwapCase {
            entries: vec![(1, 1_000, 500)],
            key_id: 1,
            sender: 10,
            sig_addr: 10,
            sig_valid: true,
            send_amt: 0,
            epoch: 389,
        },
        // epoch 420 -> 0% (clamped, no underflow).
        SwapCase {
            entries: vec![(1, 1_000, 500)],
            key_id: 1,
            sender: 10,
            sig_addr: 10,
            sig_valid: true,
            send_amt: 0,
            epoch: 420,
        },
        // ZNN-only entry -> 1 Mint descendant.
        SwapCase {
            entries: vec![(1, 1_000, 0)],
            key_id: 1,
            sender: 10,
            sig_addr: 10,
            sig_valid: true,
            send_amt: 0,
            epoch: 119,
        },
        // QSR-only entry -> 1 Mint descendant.
        SwapCase {
            entries: vec![(2, 0, 500)],
            key_id: 2,
            sender: 10,
            sig_addr: 10,
            sig_valid: true,
            send_amt: 0,
            epoch: 119,
        },
        // Non-zero send amount -> err_amt (even with valid signature).
        SwapCase {
            entries: vec![(1, 1_000, 500)],
            key_id: 1,
            sender: 10,
            sig_addr: 10,
            sig_valid: true,
            send_amt: 1,
            epoch: 10,
        },
        // Wrong-sender signature theft (signed for addr 11, submitted by addr 10) -> err_sig!
        SwapCase {
            entries: vec![(1, 1_000, 500)],
            key_id: 1,
            sender: 10,
            sig_addr: 11,
            sig_valid: true,
            send_amt: 0,
            epoch: 10,
        },
        // Invalid signature (signed with wrong private key) -> err_sig!
        SwapCase {
            entries: vec![(1, 1_000, 500)],
            key_id: 1,
            sender: 10,
            sig_addr: 10,
            sig_valid: false,
            send_amt: 0,
            epoch: 10,
        },
        // Missing key_id entry -> err_nonexistent!
        SwapCase {
            entries: vec![(2, 1_000, 500)],
            key_id: 1,
            sender: 10,
            sig_addr: 10,
            sig_valid: true,
            send_amt: 0,
            epoch: 10,
        },
    ];

    let mut bend_queries = Vec::new();
    let mut rust_lines = Vec::new();

    for c in cases {
        let bend_entries: Vec<String> = c
            .entries
            .iter()
            .map(|&(k, z, q)| format!("M.SwapEntry{{{}n, {}n, {}n}}", k, z, q))
            .collect();
        bend_queries.push(format!(
            "T.QSwap{{[{}], {}n, {}n, {}n, {}, {}n, {}n}}",
            bend_entries.join(", "),
            c.key_id,
            c.sender,
            c.sig_addr,
            bend_bool(c.sig_valid),
            c.send_amt,
            c.epoch,
        ));

        // 1. Observe exact decay percentage directly from real `apply_decay` (zero re-implementation).
        let mut probe = SwapAssets {
            key_id_hash: Hash::ZERO,
            znn: I512::from_u64(100),
            qsr: I512::ZERO,
        };
        apply_decay(&mut probe, c.epoch as i64).unwrap();
        let pct = probe.znn.mag.low_u64();

        // 2. Execute TWO consecutive real `SwapRetrieveAssetsMethod::receive_block` calls.
        let frontier_unix = c.epoch * 100 + 50;
        let (mut ctx, _) = make_ctx(SWAP_CONTRACT, 20, frontier_unix, true, Arc::clone(&params));

        for &(k, z, q) in &c.entries {
            let kh = if k == 1 { key1_hash } else { key2_hash };
            SwapAssets {
                key_id_hash: kh,
                znn: I512::from_u64(z),
                qsr: I512::from_u64(q),
            }
            .save(&mut ctx.storage_mut())
            .unwrap();
        }

        let (key_prv, other_prv, pub_b64, target_kh) = if c.key_id == 1 {
            (&swap_prv1, &swap_prv2, swap_uncomp1.as_str(), key1_hash)
        } else {
            (&swap_prv2, &swap_prv1, swap_uncomp2.as_str(), key2_hash)
        };
        let signer_prv = if c.sig_valid { key_prv } else { other_prv };
        let sig_b64 = sign_retrieve_assets_message(addr_id(c.sig_addr), signer_prv, pub_b64)
            .expect("sign swap retrieve");

        let send_blk = AccountBlock {
            address: addr_id(c.sender),
            to_address: SWAP_CONTRACT,
            token_standard: ZNN_TOKEN_STANDARD,
            amount: WireInt::from_u64(c.send_amt),
            data: ABI_SWAP.pack_method_panic(
                RETRIEVE_ASSETS_METHOD_NAME,
                &[AbiValue::from(pub_b64), AbiValue::from(sig_b64.as_str())],
            ),
            ..Default::default()
        };

        let run_once = |ctx: &mut EmbeddedVmCtx<'_>| -> String {
            match retrieve_m.receive_block(ctx, &send_blk) {
                Err(e) if e.is_vm_error(VmError::InvalidTokenOrAmount) => "err_amt".to_string(),
                Err(e) if e.is_vm_error(VmError::InvalidSignature) => "err_sig".to_string(),
                Err(e) if e.is_vm_error(VmError::DataNonExistent) => "err_nonexistent".to_string(),
                Ok(desc) => {
                    let mut minted_znn = 0u64;
                    let mut minted_qsr = 0u64;
                    for blk in &desc {
                        assert_eq!(blk.address, SWAP_CONTRACT);
                        assert_eq!(blk.to_address, TOKEN_CONTRACT);
                        let vals = ABI_TOKEN
                            .unpack_method(MINT_METHOD_NAME, &blk.data)
                            .unwrap();
                        let zts = vals[0].clone().into_token_standard().unwrap();
                        let amt = vals[1].clone().into_i512().unwrap().mag.low_u64();
                        let to = vals[2].clone().into_address().unwrap();
                        assert_eq!(to, addr_id(c.sender));
                        if zts == ZNN_TOKEN_STANDARD {
                            minted_znn += amt;
                        } else if zts == QSR_TOKEN_STANDARD {
                            minted_qsr += amt;
                        } else {
                            panic!("unexpected minted token standard {zts}");
                        }
                    }
                    // Verify entry was zeroed in-place (still exists in storage with (0, 0)).
                    let after =
                        definition::get_swap_assets_by_key_id_hash(&ctx.storage(), target_kh)
                            .unwrap();
                    assert!(after.znn.is_zero() && after.qsr.is_zero());
                    format!("ok:{minted_znn}:{minted_qsr}:{}", desc.len())
                }
                Err(other) => panic!("unexpected SwapRetrieveAssets error: {other:?}"),
            }
        };

        let r1 = run_once(&mut ctx);
        let r2 = run_once(&mut ctx);
        rust_lines.push(format!("swap pct {pct} r1 {r1} r2 {r2}"));
    }

    assert_traces_match("d5_swap", &bend_queries, &rust_lines);
}
