//! Live differential parity between the formal Bend 2.0.40 `elections_index` model
//! (`test/bend/elections_index/{elections_index,trace}.bend`, 22 Lean-verified laws) and
//! the real Rust `zenon-chain` + `zenon-consensus` + `zenon-store` implementations:
//!
//! - `QDeleg`     vs [`DelegationIndex`] (`apply_patch_id`, `unwind_to_id`,
//!   `compute_pillar_delegations_if_frontier`) & [`MomentumStore::compute_pillar_delegations`] on
//!   [`VersionedStore`] (`MemEngine` + `RedbEngine`).
//! - `QElect`     vs [`DefaultElectionAlgorithm`], [`sort_pd_by_weight`], and [`GoRandV1`]
//!   (primary/reserve `ga`/`gb` partition, small-group sort-invariance & per-round re-seed,
//!   empty error, exact slot count, uniqueness, PRNG draw count including `i = 0` tap).
//! - `QPoints`    vs real [`Point::left_append`], real [`PointsImpl`] (`PeriodPoints::get_point_at`,
//!   `CompoundPoints::get_point_at` stale-`EndHash` rejection, `PointsImpl::delete_momentum`
//!   reorg cursor/entry invalidation), and real [`ElectionManager::epoch_delegations_at`]
//!   (`epoch_proof_cache` non-canonical rejection, 0-loop canonical hit, and fork-hash safety).
//! - `QWatermark` vs real [`FinalityWatermark`] + [`VersionedStore::pop_to`] (monotonic
//!   advancement, default-`0` preserving Go's exact `> 30` reorg cap, and nonzero floor clamping).

#![forbid(unsafe_code)]

use std::collections::{HashMap, HashSet};
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use zenon_abi::abi::{AbiValue, GoString};
use zenon_abi::definition::pillars::{
    get_delegation_info_key, get_pillar_info_key, PillarInfo, ABI_PILLARS,
    DELEGATION_INFO_VARIABLE_NAME, PILLAR_INFO_VARIABLE_NAME,
};
use zenon_chain::indexes::DelegationIndex;
use zenon_chain::momentum::MomentumStore;
use zenon_chain::{ChainError, MomentumEventListener};
use zenon_common::bytes::u256_to_bytes;
use zenon_common::fs_lock::ScratchDir;
use zenon_common::math::{I512, U256};
use zenon_common::params::{ConsensusConfig, ProtocolParams};
use zenon_common::rand::WyRand;
use zenon_common::sync::{lock_rank, RwLock};
use zenon_common::ticker::new_ticker;
use zenon_common::time::unix_secs_to_system_time;
use zenon_common::types::{
    pub_key_to_address, sort_pd_by_weight, Address, Hash, HashHeight, PillarDelegation,
    PillarDelegationDetail, ADDRESS_SIZE, PILLAR_CONTRACT, ZNN_TOKEN_STANDARD,
};
use zenon_consensus::chain_ticker::{ConsensusChain, ConsensusMomentumStore};
use zenon_consensus::storage::{
    new_in_memory_consensus_db, Point, ProducerDetail, PREFIX_EPOCH_POINT, PREFIX_PERIOD_POINT,
};
use zenon_consensus::{
    new_algorithm_context, new_election_algorithm, ConsensusError, Context, ElectionAlgorithm,
    ElectionManager, ElectionReader, Points, PointsImpl,
};
use zenon_nom::{DetailedMomentum, Momentum};
use zenon_store::{
    FinalityWatermark, MomentumCommitInput, Patch, StateView, StoreConfig, StoreError,
    VersionedStore,
};

const HEADER: &str = "\
import Base
import ./elections_index/elections_index.bend as M
import ./elections_index/trace.bend as T

def main() -> IO(Unit):
  do IO<Unit>:
";

const GENESIS_UNIX: u64 = 1_700_000_000;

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

/// Runs one `IO.print(T.Trace.run([...]))` per batch against `test/bend/elections_index/`
/// and returns one trace line per batch. Panics (never skips) if Bend 2.0.40 is unavailable.
fn run_elections_index_queries(name: &str, batches: &[Vec<String>]) -> Vec<String> {
    let here = bend_dir();
    let scratch = ScratchDir::new(&format!("zenon_consensus_bend_elections_index_{name}"))
        .expect("create scratch dir");
    let dst_rule = scratch.path().join("elections_index");
    fs::create_dir_all(&dst_rule).expect("create elections_index dir in scratch");
    for fname in ["elections_index.bend", "trace.bend"] {
        fs::copy(
            here.join("elections_index").join(fname),
            dst_rule.join(fname),
        )
        .expect("copy elections_index .bend file");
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

/// Zero-padded ASCII pillar name so string comparison matches Bend `Nat` order (`p0001 < p0002`).
fn pillar_name(id: u64) -> String {
    format!("p{id:04}")
}

fn parse_pillar_id(name: &str) -> u64 {
    name.strip_prefix('p')
        .expect("pillar name prefix")
        .parse::<u64>()
        .expect("pillar id u64")
}

fn nat_addr(id: u64) -> Address {
    let mut b = [0u8; ADDRESS_SIZE];
    b[0] = 0xAA;
    b[12..20].copy_from_slice(&id.to_be_bytes());
    Address(b)
}

fn addr_to_nat(addr: Address) -> u64 {
    let mut arr = [0u8; 8];
    arr.copy_from_slice(&addr.0[12..20]);
    u64::from_be_bytes(arr)
}

fn nat_pubkey(id: u64) -> Vec<u8> {
    let mut pk = vec![0u8; 32];
    pk[0] = 0x77;
    pk[24..32].copy_from_slice(&id.to_be_bytes());
    pk
}

fn nat_hash(id: u64) -> Hash {
    let mut b = [0u8; 32];
    b[24..32].copy_from_slice(&id.to_be_bytes());
    Hash(b)
}

fn hash_to_nat(h: Hash) -> u64 {
    let mut arr = [0u8; 8];
    arr.copy_from_slice(&h.0[24..32]);
    u64::from_be_bytes(arr)
}

fn znn_balance_key(addr: Address) -> [u8; 1 + ADDRESS_SIZE] {
    let mut buf = [0u8; 1 + ADDRESS_SIZE];
    buf[0] = 8;
    buf[1..].copy_from_slice(addr.bytes());
    buf
}

fn nom_pillar_key(name: &GoString) -> Vec<u8> {
    let mut k = vec![3];
    k.extend_from_slice(PILLAR_CONTRACT.bytes());
    k.push(4);
    k.extend_from_slice(&get_pillar_info_key(name));
    k
}

fn nom_delegation_key(backer: Address) -> Vec<u8> {
    let mut k = vec![3];
    k.extend_from_slice(PILLAR_CONTRACT.bytes());
    k.push(4);
    k.extend_from_slice(&get_delegation_info_key(backer));
    k
}

fn encode_pillar_info(name: &str, producer: Address, revoke_time: i64) -> Vec<u8> {
    let info = PillarInfo {
        name: GoString::from(name),
        block_producing_address: producer,
        reward_withdraw_address: producer,
        stake_address: producer,
        amount: I512::from_u64(15_000),
        registration_time: 100,
        revoke_time,
        give_block_reward_percentage: 0,
        give_delegate_reward_percentage: 50,
        pillar_type: 1,
    };
    ABI_PILLARS
        .pack_variable(
            PILLAR_INFO_VARIABLE_NAME,
            &[
                AbiValue::from(info.name),
                AbiValue::from(info.block_producing_address),
                AbiValue::from(info.reward_withdraw_address),
                AbiValue::from(info.stake_address),
                AbiValue::from(info.amount),
                AbiValue::from(info.registration_time),
                AbiValue::from(info.revoke_time),
                AbiValue::from(info.give_block_reward_percentage),
                AbiValue::from(info.give_delegate_reward_percentage),
                AbiValue::from(info.pillar_type),
            ],
        )
        .expect("pack PillarInfo")
}

fn encode_delegation(name: &GoString) -> Vec<u8> {
    ABI_PILLARS
        .pack_variable(
            DELEGATION_INFO_VARIABLE_NAME,
            &[AbiValue::from(name.clone())],
        )
        .expect("pack DelegationInfo")
}

// ============================================================================
// 1. QDeleg: Incremental `DelegationIndex` vs Full-Scan + Unwind + ABA Guard
// ============================================================================

#[derive(Clone, Debug)]
enum MDelta {
    PillarPut { name: u64, prod: u64, rev: u64 },
    PillarDel { name: u64 },
    DelegPut { backer: u64, pillar: u64 },
    DelegDel { backer: u64 },
    ZnnSet { addr: u64, bal: u64 },
}

impl MDelta {
    fn to_bend(&self) -> String {
        match self {
            Self::PillarPut { name, prod, rev } => {
                format!("M.DPillarPut{{{}n, {}n, {}n}}", name, prod, rev)
            }
            Self::PillarDel { name } => format!("M.DPillarDel{{{}n}}", name),
            Self::DelegPut { backer, pillar } => {
                format!("M.DDelegPut{{{}n, {}n}}", backer, pillar)
            }
            Self::DelegDel { backer } => format!("M.DDelegDel{{{}n}}", backer),
            Self::ZnnSet { addr, bal } => format!("M.DZnnSet{{{}n, {}n}}", addr, bal),
        }
    }
}

#[derive(Clone, Debug)]
struct MBatch {
    height: u64,
    deltas: Vec<MDelta>,
}

impl MBatch {
    fn to_bend(&self) -> String {
        let ds: Vec<String> = self.deltas.iter().map(MDelta::to_bend).collect();
        format!("M.MomBatch{{{}n, {}}}", self.height, bend_list(&ds))
    }
}

fn format_deleg_details(details: &[PillarDelegationDetail]) -> String {
    let mut out = String::new();
    for d in details {
        let name = parse_pillar_id(&d.delegation.name);
        let prod = addr_to_nat(d.delegation.producing);
        let w = d.delegation.weight.to_dec_string();
        out.push_str(&format!(" {name}:{prod}:{w}"));
    }
    out
}

fn eval_deleg_rust(
    moms: &[MBatch],
    unwind_steps: u64,
    query_pillars: &[u64],
    use_redb: bool,
) -> String {
    let dir = ScratchDir::new("zenon_consensus_bend_qdeleg").expect("scratch dir");
    let mut store = if use_redb {
        VersionedStore::open_redb(dir.path(), StoreConfig::default()).expect("open redb")
    } else {
        VersionedStore::open_mem(dir.path(), StoreConfig::default()).expect("open mem")
    };
    let params = Arc::new(ProtocolParams::default());
    let idx = DelegationIndex::new();

    for mb in moms {
        let mut patch = Patch::new();
        for d in &mb.deltas {
            match *d {
                MDelta::PillarPut { name, prod, rev } => {
                    let pname = pillar_name(name);
                    let gs = GoString::from(pname.as_str());
                    patch.put(
                        &nom_pillar_key(&gs),
                        &encode_pillar_info(&pname, nat_addr(prod), rev as i64),
                    );
                }
                MDelta::PillarDel { name } => {
                    let gs = GoString::from(pillar_name(name).as_str());
                    patch.delete(&nom_pillar_key(&gs));
                }
                MDelta::DelegPut { backer, pillar } => {
                    let gs = GoString::from(pillar_name(pillar).as_str());
                    patch.put(
                        &nom_delegation_key(nat_addr(backer)),
                        &encode_delegation(&gs),
                    );
                }
                MDelta::DelegDel { backer } => {
                    patch.delete(&nom_delegation_key(nat_addr(backer)));
                }
                MDelta::ZnnSet { addr, bal } => {
                    patch.put(
                        &znn_balance_key(nat_addr(addr)),
                        &u256_to_bytes(U256::from_u64(bal)),
                    );
                }
            }
        }

        let m = Momentum {
            height: mb.height,
            hash: nat_hash(mb.height),
            ..Default::default()
        };
        let pre_fv = store.frontier_view();
        idx.apply_patch_id(m.identifier(), &patch, StateView::Frontier(&pre_fv))
            .expect("apply_patch_id to DelegationIndex");
        drop(pre_fv);

        store
            .stage_momentum(MomentumCommitInput {
                identifier: m.identifier(),
                momentum_proto: m.serialize().expect("serialize momentum"),
                nom_patch: patch,
                chain_cache_patch: Patch::new(),
                consensus_ops: Vec::new(),
                meta_ops: Vec::new(),
            })
            .expect("stage momentum");
        store.drain().expect("drain momentum");
    }

    let fv = store.frontier_view();
    let tip_id = fv.frontier();
    let full_store = MomentumStore::with_params(None, Arc::clone(&fv), Arc::clone(&params));
    let full_delegs = full_store
        .compute_pillar_delegations()
        .expect("full scan compute_pillar_delegations");
    let idx_delegs = idx
        .compute_pillar_delegations_if_frontier(tip_id)
        .expect("canonical frontier_id must match DelegationIndex");
    // ABA sibling-reorg guard: same height with different hash MUST return None!
    let sibling_id = HashHeight::new(nat_hash(tip_id.height.wrapping_add(900_000)), tip_id.height);
    assert!(
        idx.compute_pillar_delegations_if_frontier(sibling_id)
            .is_none(),
        "sibling hash at height {} must not hit DelegationIndex",
        tip_id.height
    );

    let eq = idx_delegs == full_delegs;
    assert!(
        eq,
        "DelegationIndex diverged from full scan!\nidx={idx_delegs:?}\nfull={full_delegs:?}"
    );
    let fh = idx.frontier_height();

    let weight_map: HashMap<u64, String> = idx_delegs
        .iter()
        .map(|d| {
            (
                parse_pillar_id(&d.delegation.name),
                d.delegation.weight.to_dec_string(),
            )
        })
        .collect();
    let mut ws_str = String::new();
    for &p in query_pillars {
        let w = weight_map.get(&p).map_or("0", String::as_str);
        ws_str.push_str(&format!(" {p}:{w}"));
    }

    let target_h = fh.saturating_sub(unwind_steps);
    if unwind_steps > 0 {
        drop(fv);
        store.pop_to(target_h).expect("store pop_to");
        let uw_fv = store.frontier_view();
        let target_id = uw_fv.frontier();
        idx.unwind_to_id(target_id, &uw_fv)
            .expect("DelegationIndex unwind_to_id");
        let uw_full_store =
            MomentumStore::with_params(None, Arc::clone(&uw_fv), Arc::clone(&params));
        let uw_full = uw_full_store
            .compute_pillar_delegations()
            .expect("full scan after unwind");
        let uw_idx = idx
            .compute_pillar_delegations_if_frontier(target_id)
            .expect("frontier_id after unwind_to_id must match target_id");
        assert_eq!(
            uw_idx, uw_full,
            "DelegationIndex diverged from full scan after unwind_to_id({target_id:?})"
        );
    }
    let uw_fh = idx.frontier_height();
    let uw_delegs = idx.compute_pillar_delegations();

    store.stop().expect("stop store");

    let eq_str = if eq { "True" } else { "False" };
    format!(
        "deleg eq {eq_str} fh {fh} sorted{} ws{ws_str} uw_fh {uw_fh} uw_sorted{}",
        format_deleg_details(&idx_delegs),
        format_deleg_details(&uw_delegs),
    )
}

#[test]
fn bend_elections_index_delegation_index_parity() {
    let mut scenarios: Vec<(Vec<MBatch>, u64, Vec<u64>, bool)> = vec![
        // 1. Register 2 pillars, delegate, re-delegate, undelegate, non-delegating ZNN change, unwind 2 steps (RedbEngine).
        (
            vec![
                MBatch {
                    height: 1,
                    deltas: vec![
                        MDelta::PillarPut {
                            name: 1,
                            prod: 11,
                            rev: 0,
                        },
                        MDelta::PillarPut {
                            name: 2,
                            prod: 22,
                            rev: 0,
                        },
                        MDelta::ZnnSet {
                            addr: 100,
                            bal: 500,
                        },
                        MDelta::ZnnSet {
                            addr: 101,
                            bal: 300,
                        },
                        MDelta::ZnnSet {
                            addr: 102,
                            bal: 999,
                        },
                    ],
                },
                MBatch {
                    height: 2,
                    deltas: vec![
                        MDelta::DelegPut {
                            backer: 100,
                            pillar: 1,
                        },
                        MDelta::DelegPut {
                            backer: 101,
                            pillar: 2,
                        },
                        MDelta::ZnnSet {
                            addr: 102,
                            bal: 1234,
                        },
                    ],
                },
                MBatch {
                    height: 3,
                    deltas: vec![
                        MDelta::DelegPut {
                            backer: 100,
                            pillar: 2,
                        },
                        MDelta::ZnnSet {
                            addr: 101,
                            bal: 450,
                        },
                    ],
                },
                MBatch {
                    height: 4,
                    deltas: vec![MDelta::DelegDel { backer: 101 }],
                },
            ],
            2,
            vec![1, 2],
            true,
        ),
        // 2. Same-momentum ZNN + delegate in BOTH orders.
        (
            vec![MBatch {
                height: 1,
                deltas: vec![
                    MDelta::PillarPut {
                        name: 1,
                        prod: 10,
                        rev: 0,
                    },
                    MDelta::PillarPut {
                        name: 2,
                        prod: 20,
                        rev: 0,
                    },
                    MDelta::ZnnSet { addr: 50, bal: 250 },
                    MDelta::DelegPut {
                        backer: 50,
                        pillar: 1,
                    },
                    MDelta::DelegPut {
                        backer: 51,
                        pillar: 2,
                    },
                    MDelta::ZnnSet { addr: 51, bal: 250 },
                ],
            }],
            0,
            vec![1, 2],
            false,
        ),
        // 3. Pillar revocation & deletion exclude from active list, then unwind restores!
        (
            vec![
                MBatch {
                    height: 1,
                    deltas: vec![
                        MDelta::PillarPut {
                            name: 1,
                            prod: 10,
                            rev: 0,
                        },
                        MDelta::PillarPut {
                            name: 2,
                            prod: 20,
                            rev: 0,
                        },
                        MDelta::ZnnSet { addr: 60, bal: 400 },
                        MDelta::DelegPut {
                            backer: 60,
                            pillar: 1,
                        },
                    ],
                },
                MBatch {
                    height: 2,
                    deltas: vec![
                        MDelta::PillarPut {
                            name: 1,
                            prod: 10,
                            rev: 999,
                        },
                        MDelta::PillarDel { name: 2 },
                    ],
                },
            ],
            1,
            vec![2],
            false,
        ),
    ];

    // 10 deterministic randomized multi-momentum + unwind traces.
    let mut rng = WyRand::from_seed(0x0B3D_0003_E1EC_D001);
    for _ in 0..10 {
        let n_moms = rng.range_u64(2, 5);
        let mut moms = Vec::with_capacity(n_moms as usize);
        for h in 1..=n_moms {
            let mut deltas = Vec::new();
            let p_id = rng.range_u64(1, 3);
            let rev = if h > 1 && rng.range_u64(0, 4) == 0 {
                500
            } else {
                0
            };
            deltas.push(MDelta::PillarPut {
                name: p_id,
                prod: 10 + p_id,
                rev,
            });
            let b1 = rng.range_u64(1, 3);
            deltas.push(MDelta::ZnnSet {
                addr: b1,
                bal: rng.range_u64(0, 500),
            });
            let b2 = rng.range_u64(1, 3);
            if rng.range_u64(0, 3) == 0 {
                deltas.push(MDelta::DelegDel { backer: b2 });
            } else {
                deltas.push(MDelta::DelegPut {
                    backer: b2,
                    pillar: rng.range_u64(1, 3),
                });
            }
            moms.push(MBatch { height: h, deltas });
        }
        let uw = rng.range_u64(0, n_moms);
        scenarios.push((moms, uw, vec![], false));
    }

    let bend_queries: Vec<String> = scenarios
        .iter()
        .map(|(moms, uw, qp, _)| {
            let ms: Vec<String> = moms.iter().map(MBatch::to_bend).collect();
            let qps: Vec<String> = qp.iter().map(|p| format!("{p}n")).collect();
            format!(
                "M.QDeleg{{{}, {}n, {}}}",
                bend_list(&ms),
                uw,
                bend_list(&qps)
            )
        })
        .collect();

    let bend_lines = run_elections_index_queries("qdeleg", &[bend_queries]);
    let bend_parts: Vec<&str> = bend_lines[0].split(" | ").collect();
    assert_eq!(bend_parts.len(), scenarios.len());

    for (idx, ((moms, uw, qp, use_redb), &bend_trace)) in
        scenarios.iter().zip(bend_parts.iter()).enumerate()
    {
        let rust_trace = eval_deleg_rust(moms, *uw, qp, *use_redb);
        assert_eq!(rust_trace, bend_trace, "QDeleg mismatch at scenario #{idx}");
    }
}

// ============================================================================
// 2. QElect: `DefaultElectionAlgorithm` + `sort_pd_by_weight` + Small-Group Parity
// ============================================================================

#[derive(Clone)]
struct ElectCase {
    delegs: Vec<(u64, u64, u64)>,
    node_count: u8,
    rand_count: u8,
    seed: u64,
}

impl ElectCase {
    fn to_bend(&self) -> String {
        let ds: Vec<String> = self
            .delegs
            .iter()
            .map(|&(n, p, w)| format!("M.PillarDeleg{{{}n, {}n, {}n}}", n, p, w))
            .collect();
        format!(
            "M.QElect{{{}, {}n, {}n, {}n}}",
            bend_list(&ds),
            self.node_count,
            self.rand_count,
            self.seed
        )
    }
}

fn expected_rust_perm_draws(
    ga_len: usize,
    gb_len: usize,
    node_count: usize,
    rand_count: usize,
) -> usize {
    if ga_len == 0 {
        return 0;
    }
    let selection_draws = if ga_len < node_count {
        let rounds = node_count.div_ceil(ga_len);
        rounds * ga_len
    } else {
        let top_total = node_count - rand_count;
        let ga_unselected = ga_len - top_total;
        let gb_ext = gb_len + ga_unselected;
        node_count + gb_ext
    };
    selection_draws + node_count
}

#[test]
fn bend_elections_index_election_algorithm_parity() {
    let cases = [
        // 1. Empty delegations -> ErrNoActivePillars
        ElectCase {
            delegs: vec![],
            node_count: 4,
            rand_count: 2,
            seed: 7,
        },
        // 2. Small unsorted group (`[2:100, 1:300]` filling 5 slots): exercises Finding 2
        //    `group_a` sorting & per-round re-seed parity!
        ElectCase {
            delegs: vec![(2, 20, 100), (1, 10, 300)],
            node_count: 5,
            rand_count: 2,
            seed: 13,
        },
        // 3. Small unsorted 3-pillar group filling 9 slots (exact 3 full repeated fill rounds).
        ElectCase {
            delegs: vec![(3, 30, 100), (1, 10, 400), (2, 20, 400)],
            node_count: 9,
            rand_count: 3,
            seed: 21,
        },
        // 4. Exact node_count (gb empty): all unique, sort-invariant, deterministic.
        ElectCase {
            delegs: vec![(3, 30, 100), (1, 10, 300), (2, 20, 300), (4, 40, 200)],
            node_count: 4,
            rand_count: 2,
            seed: 42,
        },
        // 5. Full primary + reserve split (`ga = 4, gb = 3`): top-N + reserve selection, unique.
        ElectCase {
            delegs: vec![
                (5, 50, 100),
                (2, 20, 500),
                (7, 70, 50),
                (1, 10, 500),
                (4, 40, 300),
                (6, 60, 100),
                (3, 30, 400),
            ],
            node_count: 4,
            rand_count: 2,
            seed: 99,
        },
    ];

    let bend_queries: Vec<String> = cases.iter().map(ElectCase::to_bend).collect();
    let bend_lines = run_elections_index_queries("qelect", &[bend_queries]);
    let bend_parts: Vec<&str> = bend_lines[0].split(" | ").collect();
    assert_eq!(bend_parts.len(), cases.len());

    for (idx, (c, &bend_trace)) in cases.iter().zip(bend_parts.iter()).enumerate() {
        let delegs: Vec<PillarDelegation> = c
            .delegs
            .iter()
            .map(|&(n, p, w)| PillarDelegation::new(pillar_name(n), nat_addr(p), I512::from_u64(w)))
            .collect();

        let mut sorted = delegs.clone();
        sort_pd_by_weight(&mut sorted);
        let nc = c.node_count as usize;
        let (ga_len, gb_len) = if sorted.len() <= nc {
            (sorted.len(), 0)
        } else {
            (nc, sorted.len() - nc)
        };

        let cfg = ConsensusConfig {
            block_time: 10,
            node_count: c.node_count,
            rand_count: c.rand_count,
            counting_zts: ZNN_TOKEN_STANDARD,
        };
        let algo = new_election_algorithm(Context::with_config(
            unix_secs_to_system_time(GENESIS_UNIX as i64),
            cfg,
        ));
        let proof = HashHeight::new(nat_hash(c.seed), c.seed);
        let res1 = algo.select_producers(&new_algorithm_context(delegs.clone(), proof));
        // Input-order invariance (Finding 2 Law 13 — holds for ALL non-empty lists, incl. small groups!).
        let mut reversed = delegs.clone();
        reversed.reverse();
        let res_rev = algo.select_producers(&new_algorithm_context(reversed, proof));

        let tokens: Vec<&str> = bend_trace.split_whitespace().collect();
        assert_eq!(tokens[0], "elect");
        assert_eq!(tokens[1], "ga");
        assert_eq!(
            tokens[2].parse::<usize>().unwrap(),
            ga_len,
            "QElect #{idx} ga mismatch"
        );
        assert_eq!(tokens[3], "gb");
        assert_eq!(
            tokens[4].parse::<usize>().unwrap(),
            gb_len,
            "QElect #{idx} gb mismatch"
        );

        match (tokens[5], res1, res_rev) {
            ("err", Err(ConsensusError::NoActivePillars), Err(ConsensusError::NoActivePillars)) => {
            }
            ("ok", Ok(prods1), Ok(prods_rev)) => {
                // Sort-invariance across input permutations (both small & full groups!).
                assert_eq!(
                    prods1, prods_rev,
                    "QElect #{idx} small/full group not invariant to input ordering"
                );
                assert_eq!(prods1.len(), nc, "QElect #{idx} slot count");
                assert_eq!(tokens[6], "draws");
                let bend_draws: usize = tokens[7].parse().unwrap();
                let rust_draws =
                    expected_rust_perm_draws(ga_len, gb_len, nc, c.rand_count as usize);
                assert_eq!(
                    rust_draws, bend_draws,
                    "QElect #{idx} PRNG draw count mismatch"
                );
                assert_eq!(tokens[8], "uniq");
                let bend_uniq = tokens[9] == "True";
                let unique_names: HashSet<&str> = prods1.iter().map(|p| p.name.as_str()).collect();
                let rust_uniq = unique_names.len() == prods1.len();
                assert_eq!(rust_uniq, bend_uniq, "QElect #{idx} uniqueness mismatch");

                // For small groups (`delegs.len() < node_count`), verify exact multi-round
                // multiplicity parity (each pillar appears `nc / k` or `nc / k + 1` times due to
                // per-round re-seed fill of sorted `group_a`).
                if delegs.len() < nc {
                    let full_rounds = nc / delegs.len();
                    let mut counts: HashMap<&str, usize> = HashMap::new();
                    for p in &prods1 {
                        *counts.entry(p.name.as_str()).or_insert(0) += 1;
                    }
                    for d in &delegs {
                        let cnt = counts.get(d.name.as_str()).copied().unwrap_or(0);
                        assert!(
                            cnt == full_rounds || cnt == full_rounds + 1,
                            "QElect #{idx} unexpected small-group multiplicity {cnt} for {}",
                            d.name
                        );
                    }
                }

                let input_map: HashMap<&str, I512> =
                    delegs.iter().map(|d| (d.name.as_str(), d.weight)).collect();
                for p in &prods1 {
                    assert_eq!(
                        input_map.get(p.name.as_str()),
                        Some(&p.weight),
                        "QElect #{idx} unknown producer {}",
                        p.name
                    );
                }
            }
            (tag, r1, _) => panic!("QElect #{idx} outcome mismatch: bend={tag} rust={r1:?}"),
        }
    }
}

// ============================================================================
// 3. QPoints: Real `Point::left_append`, `PointsImpl` & `ElectionManager`
// ============================================================================

struct CountingSnapshotStore {
    momentums: Vec<Momentum>,
    delegations: Vec<PillarDelegationDetail>,
    compute_calls: Arc<AtomicUsize>,
}

impl ConsensusMomentumStore for CountingSnapshotStore {
    fn get_frontier_momentum(&self) -> Result<Option<Momentum>, ChainError> {
        Ok(self.momentums.last().cloned())
    }

    fn get_momentums_by_height(
        &self,
        height: u64,
        higher: bool,
        count: u64,
    ) -> Result<Vec<Momentum>, ChainError> {
        if !higher {
            let mut out: Vec<Momentum> = self
                .momentums
                .iter()
                .filter(|m| m.height <= height)
                .rev()
                .take(count as usize)
                .cloned()
                .collect();
            out.reverse();
            return Ok(out);
        }
        let mut out = Vec::new();
        for h in height..height.saturating_add(count) {
            if let Some(m) = self.momentums.iter().find(|m| m.height == h) {
                out.push(m.clone());
            }
        }
        Ok(out)
    }

    fn get_momentum_before_time(
        &self,
        timestamp: SystemTime,
    ) -> Result<Option<Momentum>, ChainError> {
        Ok(self
            .momentums
            .iter()
            .rev()
            .find(|m| m.timestamp_time() < timestamp)
            .cloned())
    }

    fn compute_pillar_delegations(&self) -> Result<Vec<PillarDelegationDetail>, ChainError> {
        self.compute_calls.fetch_add(1, Ordering::SeqCst);
        Ok(self.delegations.clone())
    }
}

struct QPointsChain {
    genesis: Momentum,
    live: RwLock<Option<Arc<dyn ConsensusMomentumStore>>>,
    stores: RwLock<HashMap<HashHeight, Arc<dyn ConsensusMomentumStore>>>,
}

impl QPointsChain {
    fn new(genesis: Momentum, live: Arc<dyn ConsensusMomentumStore>) -> Arc<Self> {
        Arc::new(Self {
            genesis,
            live: RwLock::with_rank(Some(live), lock_rank::L6),
            stores: RwLock::with_rank(HashMap::new(), lock_rank::L6),
        })
    }

    fn set_live(&self, store: Arc<dyn ConsensusMomentumStore>) {
        *self.live.write() = Some(store);
    }

    fn put_store(&self, id: HashHeight, store: Arc<dyn ConsensusMomentumStore>) {
        self.stores.write().insert(id, store);
    }

    fn remove_store(&self, id: &HashHeight) {
        self.stores.write().remove(id);
    }
}

impl ConsensusChain for QPointsChain {
    fn get_genesis_momentum(&self) -> Momentum {
        self.genesis.clone()
    }

    fn get_frontier_momentum_store(&self) -> Option<Arc<dyn ConsensusMomentumStore>> {
        self.live.read().clone()
    }

    fn get_momentum_store(
        &self,
        identifier: HashHeight,
    ) -> Option<Arc<dyn ConsensusMomentumStore>> {
        self.stores.read().get(&identifier).cloned()
    }

    fn register(&self, _listener: Arc<dyn MomentumEventListener>) {}
    fn unregister(&self, _listener: &Arc<dyn MomentumEventListener>) {}
}

#[derive(Clone)]
struct PtSpec {
    prev: u64,
    end: u64,
    weight: u64,
    expected: u32,
    factual: u32,
}

impl PtSpec {
    fn to_bend(&self) -> String {
        format!(
            "M.Point{{{}n, {}n, {}n, {}n, {}n}}",
            self.prev, self.end, self.weight, self.expected, self.factual
        )
    }

    fn to_rust(&self) -> Point {
        let mut pillars = HashMap::new();
        pillars.insert(
            pillar_name(1),
            ProducerDetail::new(self.expected, self.factual, I512::from_u64(self.weight)),
        );
        Point {
            prev_hash: nat_hash(self.prev),
            end_hash: nat_hash(self.end),
            pillars,
            total_weight: I512::from_u64(self.weight),
        }
    }
}

#[derive(Clone)]
struct PointsCase {
    left: PtSpec,
    right: PtSpec,
    cache: Vec<(u64, PtSpec)>,
    /// Last completed period tick before `delete_momentum` (chosen so `tick + 1` finishes an epoch
    /// boundary `mult * k`, matching `PointsState{Some{tick}, Some{tick / mult}}` in `trace.bend`).
    tick: u64,
    is_finished: bool,
    canon_end_hash: u64,
    fresh: PtSpec,
    del_tick: u64,
    frontier_tick: u64,
    mult: u64,
    proof_hash: u64,
    fork_hash: u64,
    /// Per-tick pillar delegations `(name_id, prod_id, weight)` for epoch 0 (`len == 4` or `1`,
    /// where ticks `0` & `1` share genesis proof block per Go `genProofTime`).
    epoch_ticks: Vec<Vec<(u64, u64, u64)>>,
}

impl PointsCase {
    fn to_bend(&self) -> String {
        let cs: Vec<String> = self
            .cache
            .iter()
            .map(|(tk, pt)| format!("M.PointEntry{{{}n, {}}}", tk, pt.to_bend()))
            .collect();
        let ets: Vec<String> = self
            .epoch_ticks
            .iter()
            .map(|tick_delegs| {
                let ds: Vec<String> = tick_delegs
                    .iter()
                    .map(|&(n, p, w)| format!("M.PillarDeleg{{{}n, {}n, {}n}}", n, p, w))
                    .collect();
                bend_list(&ds)
            })
            .collect();
        format!(
            "M.QPoints{{{}, {}, {}, {}n, {}, {}n, {}, {}n, Some{{{}n}}, {}n, {}n, {}n, {}}}",
            self.left.to_bend(),
            self.right.to_bend(),
            bend_list(&cs),
            self.tick,
            bend_bool(self.is_finished),
            self.canon_end_hash,
            self.fresh.to_bend(),
            self.del_tick,
            self.frontier_tick,
            self.mult,
            self.proof_hash,
            self.fork_hash,
            bend_list(&ets)
        )
    }
}

fn make_tick_momentum(height: u64, ts_unix: u64, hash: Hash, prev: Hash, prod_id: u64) -> Momentum {
    Momentum {
        version: 1,
        chain_identifier: 1,
        height,
        hash,
        previous_hash: prev,
        timestamp_unix: ts_unix,
        timestamp: Some(unix_secs_to_system_time(ts_unix as i64)),
        public_key: nat_pubkey(prod_id),
        ..Default::default()
    }
}

fn delegs_from_tuples(entries: &[(u64, u64, u64)]) -> Vec<PillarDelegationDetail> {
    entries
        .iter()
        .map(|&(name, prod, w)| {
            let addr = pub_key_to_address(&nat_pubkey(prod));
            let mut backers = HashMap::new();
            backers.insert(addr, I512::from_u64(w));
            PillarDelegationDetail::new(pillar_name(name), addr, I512::from_u64(w), backers)
        })
        .collect()
}

fn eval_points_rust(c: &PointsCase) -> String {
    // ------------------------------------------------------------------------
    // 1. REAL `Point::left_append` (B11 #6 strict EndHash continuity)
    // ------------------------------------------------------------------------
    let mut r_pt = c.right.to_rust();
    let l_pt = c.left.to_rust();
    let la_str = match r_pt.left_append(&l_pt) {
        Err(ConsensusError::PointMergeMismatch(_)) => "err".to_string(),
        Err(other) => panic!("unexpected left_append error: {other}"),
        Ok(()) => {
            let d = &r_pt.pillars[&pillar_name(1)];
            format!(
                "ok:{}:{}:{}:{}:{}",
                hash_to_nat(r_pt.prev_hash),
                hash_to_nat(r_pt.end_hash),
                r_pt.total_weight.to_dec_string(),
                d.expected_num,
                d.factual_num
            )
        }
    };

    // ------------------------------------------------------------------------
    // 2. REAL `PointsImpl::get_period_points().get_point_at(...)` AND
    //    REAL `PointsImpl::get_epoch_points().get_point_at(...)` (B11 #6 EndHash!)
    // ------------------------------------------------------------------------
    // Period tick = 4s (`block_time=2, node_count=2, rand_count=1`), epoch = 4s * mult.
    const PERIOD_SECS: u64 = 4;
    let cfg = ConsensusConfig {
        block_time: 2,
        node_count: 2,
        rand_count: 1,
        counting_zts: ZNN_TOKEN_STANDARD,
    };
    let res_calls = Arc::new(AtomicUsize::new(0));
    let base_delegs = delegs_from_tuples(&[(1, 10, 777)]);

    // Build contiguous chain through `c.tick` (plus `c.tick + 1` when `c.is_finished`) whose
    // momentum in tick `c.tick` has `hash == nat_hash(c.canon_end_hash)` (when finished) or
    // `nat_hash(c.fresh.end)` (when unfinished).
    let max_res_tick = if c.is_finished { c.tick + 1 } else { c.tick };
    let mut res_moms = Vec::new();
    let mut prev_h = Hash::ZERO;
    for t in 0..=max_res_tick {
        let h = t + 1;
        let ts = if t == 0 {
            GENESIS_UNIX
        } else {
            GENESIS_UNIX + t * PERIOD_SECS + 1
        };
        let hash = if t == c.tick {
            if c.is_finished {
                nat_hash(c.canon_end_hash)
            } else {
                nat_hash(c.fresh.end)
            }
        } else {
            nat_hash(50_000 + t)
        };
        let m = make_tick_momentum(h, ts, hash, prev_h, 10);
        prev_h = m.hash;
        res_moms.push(m);
    }
    let res_genesis = res_moms[0].clone();
    let res_store = Arc::new(CountingSnapshotStore {
        momentums: res_moms.clone(),
        delegations: base_delegs.clone(),
        compute_calls: Arc::clone(&res_calls),
    });
    let res_chain = QPointsChain::new(res_genesis.clone(), Arc::clone(&res_store) as Arc<_>);
    for m in &res_moms {
        res_chain.put_store(m.identifier(), Arc::clone(&res_store) as Arc<_>);
    }

    let res_db = new_in_memory_consensus_db(32, 32);
    for (tk, pt) in &c.cache {
        res_db
            .store_point_by_height(PREFIX_PERIOD_POINT, *tk, &pt.to_rust())
            .expect("seed period cache");
    }
    let res_em = ElectionManager::new_with_config(
        Arc::clone(&res_chain) as Arc<dyn ConsensusChain>,
        Arc::clone(&res_db),
        cfg,
    );
    let res_epoch_ticker = Arc::new(new_ticker(
        res_genesis.timestamp_time(),
        Duration::from_secs(PERIOD_SECS * c.mult),
    ));
    let res_pts = PointsImpl::new(
        Arc::clone(&res_em) as Arc<dyn ElectionReader>,
        res_epoch_ticker,
        Arc::clone(&res_chain) as Arc<dyn ConsensusChain>,
        Arc::clone(&res_db),
    );

    // Call REAL `PeriodPoints::get_point_at`!
    let calls_before = res_calls.load(Ordering::SeqCst);
    let resolved_pt = res_pts
        .get_period_points()
        .get_point_at(Some(res_store.as_ref()), c.tick)
        .expect("PeriodPoints::get_point_at")
        .expect("point must exist");
    let calls_after = res_calls.load(Ordering::SeqCst);
    let res_hit = calls_after == calls_before;
    let res_end = hash_to_nat(resolved_pt.end_hash);

    // Also bind REAL `CompoundPoints::get_point_at` stale-`EndHash` check (`points.rs:416`):
    // whenever epoch 0 is finished on `res_store`, seed a stale cached epoch 0 point with a bogus
    // `EndHash` and assert `get_epoch_points().get_point_at` REJECTS it and recomputes!
    if max_res_tick >= c.mult {
        let stale_end = nat_hash(888_888);
        let mut stale_ep = Point {
            prev_hash: Hash::ZERO,
            end_hash: stale_end,
            pillars: HashMap::new(),
            total_weight: I512::from_u64(999_999),
        };
        stale_ep.pillars.insert(
            pillar_name(1),
            ProducerDetail::new(99, 99, I512::from_u64(999_999)),
        );
        res_db
            .store_point_by_height(PREFIX_EPOCH_POINT, 0, &stale_ep)
            .expect("seed stale epoch 0 point");
        let fresh_ep = res_pts
            .get_epoch_points()
            .get_point_at(Some(res_store.as_ref()), 0)
            .expect("CompoundPoints::get_point_at(0)")
            .expect("epoch 0 finished");
        assert_ne!(
            fresh_ep.end_hash, stale_end,
            "CompoundPoints::get_point_at served stale cached EndHash!"
        );
        assert_eq!(
            fresh_ep.end_hash,
            res_moms[(c.mult - 1) as usize].hash,
            "CompoundPoints::get_point_at must match canonical epoch 0 end_hash"
        );
    }

    // ------------------------------------------------------------------------
    // 3. REAL `PointsImpl::delete_momentum` (reorg cursor rewind & DB invalidation)
    // ------------------------------------------------------------------------
    // Build a chain up to `c.tick + 1`, seed `c.cache` in `del_db`, run real `insert_momentum`
    // at `c.tick + 1` so `PointsImpl` holds exact `last_completed_period == c.tick` and
    // `last_completed_epoch == c.tick / c.mult`, then move live frontier to `c.frontier_tick`
    // and invoke REAL `PointsImpl::delete_momentum` at `c.del_tick`!
    let del_calls = Arc::new(AtomicUsize::new(0));
    let max_del_tick = c.tick.max(c.del_tick).max(c.frontier_tick) + 1;
    let mut del_moms = Vec::new();
    let mut prev_h = Hash::ZERO;
    for t in 0..=max_del_tick {
        let h = t + 1;
        let ts = if t == 0 {
            GENESIS_UNIX
        } else {
            GENESIS_UNIX + t * PERIOD_SECS + 1
        };
        // Match cached end_hash for ticks present in `c.cache` so `insert_momentum` hits cache.
        let hash = c
            .cache
            .iter()
            .find(|(tk, _)| *tk == t)
            .map_or_else(|| nat_hash(60_000 + t), |(_, pt)| nat_hash(pt.end));
        let m = make_tick_momentum(h, ts, hash, prev_h, 10);
        prev_h = m.hash;
        del_moms.push(m);
    }
    let del_genesis = del_moms[0].clone();
    let full_del_store = Arc::new(CountingSnapshotStore {
        momentums: del_moms.clone(),
        delegations: base_delegs.clone(),
        compute_calls: Arc::clone(&del_calls),
    });
    let del_chain = QPointsChain::new(del_genesis.clone(), Arc::clone(&full_del_store) as Arc<_>);
    for m in &del_moms {
        del_chain.put_store(m.identifier(), Arc::clone(&full_del_store) as Arc<_>);
    }

    let del_db = new_in_memory_consensus_db(32, 32);
    let del_em = ElectionManager::new_with_config(
        Arc::clone(&del_chain) as Arc<dyn ConsensusChain>,
        Arc::clone(&del_db),
        cfg,
    );
    let del_epoch_ticker = Arc::new(new_ticker(
        del_genesis.timestamp_time(),
        Duration::from_secs(PERIOD_SECS * c.mult),
    ));
    let del_pts = PointsImpl::new(
        Arc::clone(&del_em) as Arc<dyn ElectionReader>,
        del_epoch_ticker,
        Arc::clone(&del_chain) as Arc<dyn ConsensusChain>,
        Arc::clone(&del_db),
    );
    // Prime `last_completed_period == c.tick` & `last_completed_epoch == c.tick / c.mult` via
    // REAL `PointsImpl::insert_momentum` on tick `c.tick + 1` (then seed exact `c.cache` keys!).
    for (tk, pt) in &c.cache {
        del_db
            .store_point_by_height(PREFIX_PERIOD_POINT, *tk, &pt.to_rust())
            .expect("seed del period cache");
        del_db
            .store_point_by_height(PREFIX_EPOCH_POINT, *tk, &pt.to_rust())
            .expect("seed del epoch cache");
    }
    let prime_dm = DetailedMomentum::new(del_moms[(c.tick + 1) as usize].clone(), Vec::new());
    del_pts.insert_momentum(&prime_dm);
    // Re-seed exact `c.cache` keys (removing any non-cache ticks materialized during priming)
    // so `del_db` contains ONLY `c.cache` before invoking REAL `PointsImpl::delete_momentum`!
    let cache_keys: HashSet<u64> = c.cache.iter().map(|(tk, _)| *tk).collect();
    for tk in 0..=max_del_tick {
        if !cache_keys.contains(&tk) {
            del_db
                .delete_point_by_height(PREFIX_PERIOD_POINT, tk)
                .expect("clean non-cache period");
            del_db
                .delete_point_by_height(PREFIX_EPOCH_POINT, tk)
                .expect("clean non-cache epoch");
        }
    }
    assert_eq!(del_pts.last_completed_period(), c.tick as i64);
    assert_eq!(del_pts.last_completed_epoch(), (c.tick / c.mult) as i64);

    // Move live frontier to `c.frontier_tick` and call REAL `PointsImpl::delete_momentum`!
    let frontier_store = Arc::new(CountingSnapshotStore {
        momentums: del_moms[..=(c.frontier_tick as usize)].to_vec(),
        delegations: base_delegs,
        compute_calls: Arc::clone(&del_calls),
    });
    del_chain.set_live(frontier_store);
    let del_dm = DetailedMomentum::new(del_moms[c.del_tick as usize].clone(), Vec::new());
    del_pts.delete_momentum(&del_dm);

    let lp_val = del_pts.last_completed_period();
    let le_val = del_pts.last_completed_epoch();
    let fmt_cursor = |v: i64| {
        if v < 0 {
            "none".to_string()
        } else {
            v.to_string()
        }
    };
    let kept = c
        .cache
        .iter()
        .filter(|(tk, _)| {
            del_db
                .get_point_by_height(PREFIX_PERIOD_POINT, *tk)
                .expect("check kept period")
                .is_some()
        })
        .count();

    // ------------------------------------------------------------------------
    // 4. REAL `ElectionManager::epoch_delegations_at` (0-loop `epoch_proof_cache`)
    // ------------------------------------------------------------------------
    // Multiplier `ep_mult = c.epoch_ticks.len()`; ticks 0 & 1 use genesis (`g`), tick 2 uses
    // `m2` (at `g+2s`), tick 3 uses `m3` (at `g+6s`), followed by finalizing frontier `m_fin`.
    let ep_mult = c.epoch_ticks.len() as u64;
    assert!(
        ep_mult == 1 || ep_mult == 2 || ep_mult == 4,
        "epoch_ticks length must be 1, 2, or 4"
    );
    let ep_calls = Arc::new(AtomicUsize::new(0));
    let mut canon_moms = Vec::new();
    let mut canon_per_id: Vec<(HashHeight, Vec<PillarDelegationDetail>)> = Vec::new();

    let g_hash = if ep_mult <= 2 {
        nat_hash(c.proof_hash)
    } else {
        nat_hash(70_000)
    };
    let g_mom = make_tick_momentum(1, GENESIS_UNIX, g_hash, Hash::ZERO, 10);
    canon_moms.push(g_mom.clone());
    canon_per_id.push((g_mom.identifier(), delegs_from_tuples(&c.epoch_ticks[0])));

    let mut last_canon_proof_mom = g_mom.clone();
    if ep_mult == 4 {
        let m2 = make_tick_momentum(2, GENESIS_UNIX + 2, nat_hash(70_002), g_mom.hash, 10);
        let m3 = make_tick_momentum(3, GENESIS_UNIX + 6, nat_hash(c.proof_hash), m2.hash, 10);
        canon_moms.push(m2.clone());
        canon_moms.push(m3.clone());
        canon_per_id.push((m2.identifier(), delegs_from_tuples(&c.epoch_ticks[2])));
        canon_per_id.push((m3.identifier(), delegs_from_tuples(&c.epoch_ticks[3])));
        last_canon_proof_mom = m3;
    }
    let m_fin = make_tick_momentum(
        canon_moms.len() as u64 + 1,
        GENESIS_UNIX + ep_mult * PERIOD_SECS + 4,
        nat_hash(70_999),
        last_canon_proof_mom.hash,
        10,
    );
    canon_moms.push(m_fin.clone());
    canon_per_id.push((
        m_fin.identifier(),
        delegs_from_tuples(&c.epoch_ticks[c.epoch_ticks.len() - 1]),
    ));

    let canon_frontier = Arc::new(CountingSnapshotStore {
        momentums: canon_moms.clone(),
        delegations: delegs_from_tuples(&c.epoch_ticks[c.epoch_ticks.len() - 1]),
        compute_calls: Arc::clone(&ep_calls),
    });
    let ep_chain = QPointsChain::new(g_mom.clone(), Arc::clone(&canon_frontier) as Arc<_>);
    for (idx_i, (id, delegs)) in canon_per_id.iter().enumerate() {
        let s = Arc::new(CountingSnapshotStore {
            momentums: canon_moms[..=idx_i].to_vec(),
            delegations: delegs.clone(),
            compute_calls: Arc::clone(&ep_calls),
        });
        ep_chain.put_store(*id, s);
    }

    // Build forked chain whose final proof momentum hash is `nat_hash(c.fork_hash) != nat_hash(c.proof_hash)`.
    let mut fork_moms = canon_moms.clone();
    let fork_proof_idx = fork_moms.len() - 2;
    fork_moms[fork_proof_idx].hash = nat_hash(c.fork_hash);
    fork_moms[fork_proof_idx + 1].previous_hash = nat_hash(c.fork_hash);
    fork_moms[fork_proof_idx + 1].hash = nat_hash(80_999);
    let fork_proof_id = fork_moms[fork_proof_idx].identifier();
    let fork_proof_store = Arc::new(CountingSnapshotStore {
        momentums: fork_moms[..=fork_proof_idx].to_vec(),
        delegations: delegs_from_tuples(&c.epoch_ticks[c.epoch_ticks.len() - 1]),
        compute_calls: Arc::clone(&ep_calls),
    });
    let fork_store = Arc::new(CountingSnapshotStore {
        momentums: fork_moms.clone(),
        delegations: delegs_from_tuples(&c.epoch_ticks[c.epoch_ticks.len() - 1]),
        compute_calls: Arc::clone(&ep_calls),
    });

    let ep_db = new_in_memory_consensus_db(32, 32);
    let ep_em = ElectionManager::new_with_config(
        Arc::clone(&ep_chain) as Arc<dyn ConsensusChain>,
        Arc::clone(&ep_db),
        cfg,
    );

    // Step 4a (`r_nc`): Non-canonical forked epoch proof MUST NOT populate `epoch_proof_cache`.
    // Warm `delegation_details_cache` for the forked proof block while temporarily visible, then
    // orphan it from `ep_chain` and clear `epoch_proof_cache` via `delete_momentum`.
    ep_chain.put_store(fork_proof_id, Arc::clone(&fork_proof_store) as Arc<_>);
    let _ = ep_em
        .delegations_by_tick_at(Some(fork_store.as_ref()), ep_mult - 1)
        .expect("warm fork delegation_details_cache");
    ep_chain.remove_store(&fork_proof_id);
    ep_em.delete_momentum(&DetailedMomentum::new(m_fin.clone(), Vec::new()));
    assert!(!ep_em.has_cached_epoch_delegations(0));

    let nc_hit = ep_em.has_cached_epoch_delegations(0);
    let _r_nc = ep_em
        .epoch_delegations_at(Some(fork_store.as_ref()), 0, ep_mult)
        .expect("non-canonical epoch lookup succeeds from hash-keyed details cache")
        .expect("some delegations");
    assert!(
        !ep_em.has_cached_epoch_delegations(0),
        "non-canonical epoch proof MUST NOT be stored in epoch_proof_cache!"
    );

    // Step 4b (`r1`): Canonical cold lookup computes from store and populates `epoch_proof_cache`.
    ep_em.clear_delegation_details_cache();
    ep_calls.store(0, Ordering::SeqCst);
    let r1 = ep_em
        .epoch_delegations_at(Some(canon_frontier.as_ref()), 0, ep_mult)
        .expect("canonical cold epoch lookup")
        .expect("some delegations");
    let hit1 = ep_calls.load(Ordering::SeqCst) == 0;
    assert!(
        ep_em.has_cached_epoch_delegations(0),
        "canonical finalized epoch MUST populate epoch_proof_cache"
    );

    // Step 4c (`r2`): Clear `delegation_details_cache` and query canonical again -> TRUE 0-loop hit!
    ep_em.clear_delegation_details_cache();
    ep_calls.store(0, Ordering::SeqCst);
    let r2 = ep_em
        .epoch_delegations_at(Some(canon_frontier.as_ref()), 0, ep_mult)
        .expect("canonical warm epoch lookup")
        .expect("some delegations");
    let hit2 = ep_calls.load(Ordering::SeqCst) == 0;
    assert_eq!(r2, r1);
    assert!(
        hit2,
        "second canonical epoch lookup MUST be a 0-loop epoch_proof_cache hit"
    );

    // Step 4d (`r_fk`): Forked proof hash while canonical is cached MUST miss (never serve canonical)!
    ep_em.clear_delegation_details_cache();
    ep_calls.store(0, Ordering::SeqCst);
    let fk_res = ep_em.epoch_delegations_at(Some(fork_store.as_ref()), 0, ep_mult);
    let fk_hit = match fk_res {
        Err(ConsensusError::MissingProofMomentumStoreForTick { .. }) => false,
        Ok(_) => ep_calls.load(Ordering::SeqCst) == 0,
        Err(other) => panic!("unexpected fork epoch lookup error: {other}"),
    };
    assert!(
        !fk_hit,
        "forked proof hash MUST NOT hit canonical epoch_proof_cache"
    );

    let mut sorted_pds: Vec<PillarDelegation> = r2.values().map(|d| d.delegation.clone()).collect();
    sort_pd_by_weight(&mut sorted_pds);
    let mut ep_str = String::new();
    for pd in &sorted_pds {
        let name = parse_pillar_id(&pd.name);
        let w = pd.weight.to_dec_string();
        ep_str.push_str(&format!(" {name}:{w}"));
    }

    let b_str = |b: bool| if b { "True" } else { "False" };
    format!(
        "points la {la_str} res hit {} end {res_end} del lp {} le {} kept {kept} ep {}:{}:{}:{}{ep_str}",
        b_str(res_hit),
        fmt_cursor(lp_val),
        fmt_cursor(le_val),
        b_str(nc_hit),
        b_str(hit1),
        b_str(hit2),
        b_str(fk_hit),
    )
}

#[test]
fn bend_elections_index_points_endhash_and_epoch_cache_parity() {
    let cases = [
        // 1. Valid EndHash continuity, finished period cache HIT + compound stale-EndHash rejection,
        //    delete_momentum at del_tick=3/frontier_tick=2 rewinds lp=1, le=0, kept=2, 4-tick epoch avg!
        PointsCase {
            left: PtSpec {
                prev: 10,
                end: 20,
                weight: 300,
                expected: 2,
                factual: 2,
            },
            right: PtSpec {
                prev: 20,
                end: 30,
                weight: 500,
                expected: 3,
                factual: 2,
            },
            cache: vec![
                (
                    0,
                    PtSpec {
                        prev: 0,
                        end: 10,
                        weight: 100,
                        expected: 1,
                        factual: 1,
                    },
                ),
                (
                    1,
                    PtSpec {
                        prev: 10,
                        end: 20,
                        weight: 200,
                        expected: 1,
                        factual: 1,
                    },
                ),
                (
                    2,
                    PtSpec {
                        prev: 20,
                        end: 30,
                        weight: 300,
                        expected: 1,
                        factual: 1,
                    },
                ),
                (
                    3,
                    PtSpec {
                        prev: 30,
                        end: 40,
                        weight: 400,
                        expected: 1,
                        factual: 1,
                    },
                ),
            ],
            tick: 3,
            is_finished: true,
            canon_end_hash: 40,
            fresh: PtSpec {
                prev: 30,
                end: 99,
                weight: 999,
                expected: 1,
                factual: 1,
            },
            del_tick: 3,
            frontier_tick: 2,
            mult: 2,
            proof_hash: 777,
            fork_hash: 888,
            epoch_ticks: vec![
                vec![(1, 10, 100), (2, 20, 300)],
                vec![(1, 10, 100), (2, 20, 300)],
                vec![(1, 10, 300), (2, 20, 100)],
                vec![(1, 10, 500), (2, 20, 100)],
            ],
        },
        // 2. B11 #6 EndHash mismatch on left_append, STALE cached EndHash invalidated & recomputed,
        //    delete_momentum at del_tick=0 rewinds lp=none, le=none, kept=0!
        PointsCase {
            left: PtSpec {
                prev: 10,
                end: 21,
                weight: 300,
                expected: 2,
                factual: 2,
            },
            right: PtSpec {
                prev: 20,
                end: 30,
                weight: 500,
                expected: 3,
                factual: 2,
            },
            cache: vec![
                (
                    0,
                    PtSpec {
                        prev: 0,
                        end: 10,
                        weight: 100,
                        expected: 1,
                        factual: 1,
                    },
                ),
                (
                    1,
                    PtSpec {
                        prev: 10,
                        end: 40,
                        weight: 200,
                        expected: 1,
                        factual: 1,
                    },
                ),
            ],
            tick: 1,
            is_finished: true,
            canon_end_hash: 41,
            fresh: PtSpec {
                prev: 10,
                end: 41,
                weight: 250,
                expected: 1,
                factual: 1,
            },
            del_tick: 0,
            frontier_tick: 0,
            mult: 2,
            proof_hash: 501,
            fork_hash: 502,
            epoch_ticks: vec![
                vec![(1, 10, 50), (2, 20, 50), (3, 30, 100)],
                vec![(1, 10, 50), (2, 20, 50), (3, 30, 100)],
                vec![(1, 10, 50), (2, 20, 50), (3, 30, 200)],
                vec![(1, 10, 50), (2, 20, 50), (3, 30, 400)],
            ],
        },
        // 3. Unfinished view (`is_finished = false`) MUST NOT hit finished cache even on matching EndHash,
        //    and `del_tick = 1` with `frontier_tick = 1` keeps tick 0 (`lp=0, le=none, kept=1`)!
        PointsCase {
            left: PtSpec {
                prev: 1,
                end: 2,
                weight: 10,
                expected: 1,
                factual: 1,
            },
            right: PtSpec {
                prev: 2,
                end: 3,
                weight: 20,
                expected: 1,
                factual: 1,
            },
            cache: vec![
                (
                    0,
                    PtSpec {
                        prev: 0,
                        end: 10,
                        weight: 100,
                        expected: 1,
                        factual: 1,
                    },
                ),
                (
                    1,
                    PtSpec {
                        prev: 10,
                        end: 50,
                        weight: 100,
                        expected: 1,
                        factual: 1,
                    },
                ),
            ],
            tick: 1,
            is_finished: false,
            canon_end_hash: 50,
            fresh: PtSpec {
                prev: 10,
                end: 49,
                weight: 70,
                expected: 1,
                factual: 1,
            },
            del_tick: 1,
            frontier_tick: 1,
            mult: 2,
            proof_hash: 601,
            fork_hash: 602,
            epoch_ticks: vec![vec![(2, 20, 400), (1, 10, 400)]],
        },
    ];

    let bend_queries: Vec<String> = cases.iter().map(PointsCase::to_bend).collect();
    let bend_lines = run_elections_index_queries("qpoints", &[bend_queries]);
    let bend_parts: Vec<&str> = bend_lines[0].split(" | ").collect();
    assert_eq!(bend_parts.len(), cases.len());

    for (idx, (c, &bend_trace)) in cases.iter().zip(bend_parts.iter()).enumerate() {
        let rust_trace = eval_points_rust(c);
        assert_eq!(
            rust_trace, bend_trace,
            "QPoints mismatch at scenario #{idx}"
        );
    }
}

// ============================================================================
// 4. QWatermark: `FinalityWatermark` + Go `> 30` Reorg Cap + `VersionedStore`
// ============================================================================

fn check_reorg_rust(frontier: u64, target: u64, watermark: &FinalityWatermark) -> &'static str {
    if watermark.check_pop(target).is_err() {
        return "fin";
    }
    if target > frontier {
        return "above";
    }
    if frontier - target > 30 {
        return "deep";
    }
    "ok"
}

fn eval_watermark_rust(advances: &[u64], frontier: u64, target: u64, verify_store: bool) -> String {
    let wm_zero = FinalityWatermark::new();
    let wm_v2 = FinalityWatermark::new();
    for &h in advances {
        wm_v2.advance(h);
    }
    let fin = wm_v2.get();

    let go_o = if target > frontier {
        "above"
    } else if frontier - target > 30 {
        "deep"
    } else {
        "ok"
    };
    let zero_o = check_reorg_rust(frontier, target, &wm_zero);
    let v2_o = check_reorg_rust(frontier, target, &wm_v2);

    if verify_store && frontier <= 45 {
        let dir = ScratchDir::new("zenon_consensus_bend_qwatermark").expect("scratch dir");
        let mut store =
            VersionedStore::open_mem(dir.path(), StoreConfig::default()).expect("open mem store");
        for h in 1..=frontier {
            let m = Momentum {
                height: h,
                hash: nat_hash(h),
                ..Default::default()
            };
            store
                .stage_momentum(MomentumCommitInput {
                    identifier: m.identifier(),
                    momentum_proto: m.serialize().expect("serialize"),
                    nom_patch: Patch::new(),
                    chain_cache_patch: Patch::new(),
                    consensus_ops: Vec::new(),
                    meta_ops: Vec::new(),
                })
                .expect("stage");
        }
        store.drain().expect("drain");
        let store_wm = store.finality();
        for &h in advances {
            store_wm.advance(h);
        }
        assert_eq!(store_wm.get(), fin);

        match v2_o {
            "fin" => {
                let err = store
                    .pop_to(target)
                    .expect_err("expected StoreError::Finalized");
                assert!(matches!(
                    err,
                    StoreError::Finalized {
                        requested,
                        finalized
                    } if requested == target && finalized == fin
                ));
            }
            "ok" => {
                store.pop_to(target).expect("expected pop_to to succeed");
                assert_eq!(store.frontier_view().frontier().height, target);
            }
            "above" => {
                assert!(store.pop_to(target).is_err());
            }
            "deep" => {
                // Depth > 30 is enforced by protocol/chain_bridge above `VersionedStore`.
                assert!(store_wm.check_pop(target).is_ok());
            }
            _ => unreachable!(),
        }
        store.stop().expect("stop store");
    }

    format!("watermark fin {fin} go {go_o} zero {zero_o} v2 {v2_o}")
}

#[test]
fn bend_elections_index_finality_watermark_parity() {
    let scenarios: Vec<(Vec<u64>, u64, u64, bool)> = vec![
        // 1. Default finalized=0, depth == 30 (40 -> 10) ALLOWED!
        (vec![], 40, 10, true),
        // 2. Default finalized=0, depth == 31 (40 -> 9) REJECTED (`deep`)!
        (vec![], 40, 9, true),
        // 3. Monotonic advances [25, 20, 10] stay at 25; target=24 < 25 -> `fin`!
        (vec![25, 20, 10], 40, 24, true),
        // 4. Monotonic advances [15, 25, 20] -> fin=25; target=25 == fin -> `ok`!
        (vec![15, 25, 20], 40, 25, true),
        // 5. Target above frontier (target=41 > frontier=40) -> `above`!
        (vec![20], 40, 41, true),
        // 6. Both below finalized AND > 30 deep -> `fin` takes precedence!
        (vec![25], 40, 5, true),
        // 7. Monotonic climb [5, 12, 8, 30] -> fin=30; frontier=40, target=35 -> `ok`!
        (vec![5, 12, 8, 30], 40, 35, false),
    ];

    let bend_queries: Vec<String> = scenarios
        .iter()
        .map(|(advs, fr, tgt, _)| {
            let as_str: Vec<String> = advs.iter().map(|h| format!("{h}n")).collect();
            format!("M.QWatermark{{{}, {}n, {}n}}", bend_list(&as_str), fr, tgt)
        })
        .collect();

    let bend_lines = run_elections_index_queries("qwatermark", &[bend_queries]);
    let bend_parts: Vec<&str> = bend_lines[0].split(" | ").collect();
    assert_eq!(bend_parts.len(), scenarios.len());

    for (idx, ((advs, fr, tgt, verify_store), &bend_trace)) in
        scenarios.iter().zip(bend_parts.iter()).enumerate()
    {
        let rust_trace = eval_watermark_rust(advs, *fr, *tgt, *verify_store);
        assert_eq!(
            rust_trace, bend_trace,
            "QWatermark mismatch at scenario #{idx}"
        );
    }
}
