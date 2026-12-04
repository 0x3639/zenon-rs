//! Live differential parity between the formal Bend 2.0.40 `storage_overlay` model
//! (`test/bend/storage_overlay/{storage_overlay,trace}.bend`, 24 Lean-verified laws) and
//! the real Rust `zenon-store` implementation:
//!
//! - `QOverlay`    vs [`FlatOverlay`] (`save`/`reset`/`done`, untouched vs tombstone, sorted `Patch`, `stream_changes_hash`)
//! - `QBatch`      vs [`VersionedStore`] (`StagedBatchView`, `drain`, `pop`, both `MemEngine` and `RedbEngine`)
//! - `QHotCache`   vs 256-shard [`HotStateCache`] (C1 `committed_tx_id == T` prefetch discard, reader bypass, all-shard bump)
//! - `QChainCache` vs [`RedbEngine`] `TableId::ChainCache` 1-byte `[0x01]` empty-value shadow, reverse scan & baseline prune

#![forbid(unsafe_code)]

use std::collections::BTreeMap;
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use zenon_common::fs_lock::ScratchDir;
use zenon_common::rand::WyRand;
use zenon_common::types::{Hash, HashHeight};
use zenon_store::{
    decode_cache_value, encode_cache_value, CacheLookup, FlatOverlay, FlushPolicy, HeightLogConfig,
    HotStateCache, MemEngine, MomentumCommitInput, Patch, RedbEngine, StateBackend, StateView,
    StoreConfig, TableId, VersionedStore, WriteBatch,
};

const HEADER: &str = "\
import Base
import ./storage_overlay/storage_overlay.bend as M
import ./storage_overlay/trace.bend as T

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

/// Runs one `IO.print(T.Trace.run([...]))` per batch and returns one trace line per batch.
fn run_storage_overlay_queries(name: &str, batches: &[Vec<String>]) -> Vec<String> {
    let here = bend_dir();
    let scratch = ScratchDir::new(&format!("zenon_store_bend_storage_overlay_{name}"))
        .expect("create scratch dir");
    let dst_rule = scratch.path().join("storage_overlay");
    fs::create_dir_all(&dst_rule).expect("create storage_overlay dir in scratch");
    for fname in ["storage_overlay.bend", "trace.bend"] {
        fs::copy(
            here.join("storage_overlay").join(fname),
            dst_rule.join(fname),
        )
        .expect("copy storage_overlay .bend file");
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
                "-v",
                &mount,
                "-w",
                "/work",
                &image,
                "bend",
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
        "unexpected Bend trace line count (got {}, expected {}): {lines:?}",
        lines.len(),
        batches.len()
    );
    lines
}

fn enc_key(k: u32) -> [u8; 5] {
    let mut out = [0u8; 5];
    out[0] = 0x03; // AccountState prefix (never collides with [0x00]/[0x01]/[0x02] bookkeeping)
    out[1..5].copy_from_slice(&k.to_be_bytes());
    out
}

fn dec_key(bytes: &[u8]) -> u32 {
    assert_eq!(bytes.len(), 5);
    assert_eq!(bytes[0], 0x03);
    u32::from_be_bytes([bytes[1], bytes[2], bytes[3], bytes[4]])
}

fn enc_val(v: u32) -> [u8; 4] {
    v.to_be_bytes()
}

fn dec_val(bytes: &[u8]) -> u32 {
    assert_eq!(bytes.len(), 4);
    u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]])
}

fn bend_list(items: &[String]) -> String {
    format!("[{}]", items.join(", "))
}

fn bend_kvs(kvs: &[(u32, u32)]) -> String {
    let items: Vec<String> = kvs
        .iter()
        .map(|(k, v)| format!("M.Kv{{{k}n, {v}n}}"))
        .collect();
    bend_list(&items)
}

fn bend_nats(xs: &[u32]) -> String {
    let items: Vec<String> = xs.iter().map(|x| format!("{x}n")).collect();
    bend_list(&items)
}

// ---------------------------------------------------------------------------
// 1. QOverlay vs FlatOverlay
// ---------------------------------------------------------------------------

#[derive(Clone, Copy)]
enum OvAct {
    Put(u32, u32),
    Del(u32),
    Save,
    Reset,
    Done,
}

impl OvAct {
    fn to_bend(self) -> String {
        match self {
            Self::Put(k, v) => format!("M.ActPut{{{k}n, {v}n}}"),
            Self::Del(k) => format!("M.ActDel{{{k}n}}"),
            Self::Save => "M.ActSave{}".to_string(),
            Self::Reset => "M.ActReset{}".to_string(),
            Self::Done => "M.ActDone{}".to_string(),
        }
    }
}

fn eval_overlay_rust(base: &[(u32, u32)], actions: &[OvAct], queries: &[u32]) -> String {
    let mem = MemEngine::new();
    if !base.is_empty() {
        let mut wb = WriteBatch::new();
        for &(k, v) in base {
            wb.put(TableId::NomState, enc_key(k).to_vec(), enc_val(v).to_vec());
        }
        mem.commit_batch(wb).expect("commit base");
    }
    let snap = mem.snapshot().expect("snapshot");
    let mut ov = FlatOverlay::for_nom(StateView::Snapshot(&*snap));

    for &act in actions {
        match act {
            OvAct::Put(k, v) => ov.put(&enc_key(k), &enc_val(v)),
            OvAct::Del(k) => ov.delete(&enc_key(k)),
            OvAct::Save => ov.save(),
            OvAct::Reset => ov.reset(),
            OvAct::Done => ov.done(),
        }
    }

    let mut out = String::from("ov gets");
    for &q in queries {
        match ov.get(&enc_key(q)).expect("overlay get") {
            None => out.push_str(" none"),
            Some(v) => out.push_str(&format!(" {}", dec_val(&v))),
        }
    }

    let streamed = ov.stream_changes_hash();
    let patch = ov.into_sorted_patch();
    assert_eq!(
        streamed,
        patch.hash(),
        "FlatOverlay::stream_changes_hash must match Patch::hash()"
    );

    out.push_str(" patch");
    for (k, opt_v) in patch.iter() {
        let kn = dec_key(k);
        match opt_v {
            None => out.push_str(&format!(" {kn}:del")),
            Some(v) => out.push_str(&format!(" {kn}:put:{}", dec_val(v))),
        }
    }
    out
}

type OvScenario = (Vec<(u32, u32)>, Vec<OvAct>, Vec<u32>);

#[test]
fn bend_storage_overlay_flat_overlay_parity() {
    let mut scenarios: Vec<OvScenario> = vec![
        // Hand-crafted corner cases matching Laws 1–10:
        // 1. Rollback untouched key falls through to base AND omits key from Patch (NEVER Deleted!).
        (
            vec![(1, 10), (2, 20)],
            vec![
                OvAct::Save,
                OvAct::Put(1, 99),
                OvAct::Del(2),
                OvAct::Put(3, 30),
                OvAct::Reset,
            ],
            vec![1, 2, 3, 4],
        ),
        // 2. reset() before save() and double reset() are strict no-ops; done() keeps mutations.
        (
            vec![(1, 10)],
            vec![
                OvAct::Put(2, 20),
                OvAct::Reset,
                OvAct::Save,
                OvAct::Del(1),
                OvAct::Put(2, 200),
                OvAct::Done,
                OvAct::Reset,
            ],
            vec![1, 2, 3],
        ),
        // 3. Explicit delete on absent key emits PatchDel; pre-save overwrite restored on reset.
        (
            vec![(2, 20)],
            vec![
                OvAct::Put(2, 22),
                OvAct::Del(5),
                OvAct::Save,
                OvAct::Put(2, 222),
                OvAct::Put(5, 55),
                OvAct::Reset,
                OvAct::Reset,
            ],
            vec![1, 2, 5],
        ),
        // 4. Reverse insertion order produces identical strictly sorted Patch without duplicates.
        (
            vec![],
            vec![
                OvAct::Put(4, 40),
                OvAct::Put(1, 10),
                OvAct::Del(3),
                OvAct::Put(2, 20),
                OvAct::Put(4, 44),
            ],
            vec![1, 2, 3, 4],
        ),
    ];

    // 24 deterministic randomized action traces exercising save/reset/done/put/del interleavings.
    let mut rng = WyRand::from_seed(0x0B3D_0001_5704_E001);
    for _ in 0..24 {
        let mut base = Vec::new();
        for k in 0u32..5 {
            if rng.range_u64(0, 1) == 1 {
                base.push((k, rng.range_u64(1, 50) as u32));
            }
        }
        let n_acts = rng.range_u64(3, 10) as usize;
        let mut acts = Vec::with_capacity(n_acts);
        for _ in 0..n_acts {
            let act = match rng.range_u64(0, 6) {
                0..=2 => OvAct::Put(rng.range_u64(0, 5) as u32, rng.range_u64(1, 99) as u32),
                3 => OvAct::Del(rng.range_u64(0, 5) as u32),
                4 => OvAct::Save,
                5 => OvAct::Reset,
                _ => OvAct::Done,
            };
            acts.push(act);
        }
        scenarios.push((base, acts, vec![0, 1, 2, 3, 4, 5]));
    }

    let bend_queries: Vec<String> = scenarios
        .iter()
        .map(|(base, acts, qs)| {
            let act_strs: Vec<String> = acts.iter().map(|a| a.to_bend()).collect();
            format!(
                "M.QOverlay{{{}, {}, {}}}",
                bend_kvs(base),
                bend_list(&act_strs),
                bend_nats(qs)
            )
        })
        .collect();

    let bend_lines = run_storage_overlay_queries("overlay", &[bend_queries]);
    let bend_parts: Vec<&str> = bend_lines[0].split(" | ").collect();
    assert_eq!(bend_parts.len(), scenarios.len());

    for (idx, ((base, acts, qs), &bend_trace)) in
        scenarios.iter().zip(bend_parts.iter()).enumerate()
    {
        let rust_trace = eval_overlay_rust(base, acts, qs);
        assert_eq!(
            rust_trace, bend_trace,
            "QOverlay mismatch at scenario #{idx}"
        );
    }
}

// ---------------------------------------------------------------------------
// 2. QBatch vs VersionedStore (MemEngine & RedbEngine)
// ---------------------------------------------------------------------------

#[derive(Clone)]
enum BatchAct {
    Stage(Vec<(u32, Option<u32>)>),
    FreezeFlush,
    FlushFrozen,
    Drain,
    Pop,
}

impl BatchAct {
    fn to_bend(&self) -> String {
        match self {
            Self::Stage(items) => {
                let ps: Vec<String> = items
                    .iter()
                    .map(|(k, opt_v)| match opt_v {
                        Some(v) => format!("M.PatchItem{{{k}n, M.PatchPut{{{v}n}}}}"),
                        None => format!("M.PatchItem{{{k}n, M.PatchDel{{}}}}"),
                    })
                    .collect();
                format!("M.BAStage{{{}}}", bend_list(&ps))
            }
            Self::FreezeFlush => "M.BAFreezeFlush{}".to_string(),
            Self::FlushFrozen => "M.BAFlushFrozen{}".to_string(),
            Self::Drain => "M.BADrain{}".to_string(),
            Self::Pop => "M.BAPop{}".to_string(),
        }
    }
}

fn eval_batch_rust(
    base: &[(u32, u32)],
    actions: &[BatchAct],
    queries: &[u32],
    use_redb: bool,
) -> (String, usize, bool) {
    let scratch = ScratchDir::new("zenon_store_bend_batch").expect("scratch");
    let cfg = StoreConfig {
        hot_cache_bytes: 256 * 1024,
        redb_cache_bytes: 4 * 1024 * 1024,
        height_log: HeightLogConfig {
            segment_max_bytes: 64 * 1024,
        },
        // Disable automatic flushes so explicit Drain/FreezeFlush/Pop mirror Bend's actions 1:1.
        flush_policy: FlushPolicy {
            max_count: usize::MAX,
            max_staged_bytes: usize::MAX,
            max_age: Duration::from_secs(3600),
        },
    };
    let mut store = if use_redb {
        VersionedStore::open_redb(&scratch.path().join("redb"), cfg).expect("open_redb")
    } else {
        VersionedStore::open_mem(&scratch.path().join("mem_hist"), cfg).expect("open_mem")
    };

    // Height 1 establishes `base` (always kept as floor; BAPop never pops below height 1).
    let mut base_patch = Patch::new();
    for &(k, v) in base {
        base_patch.put(&enc_key(k), &enc_val(v));
    }
    let mut cur_h = 1u64;
    let mk_id = |h: u64| {
        let mut b = [0u8; 32];
        b[0..8].copy_from_slice(&h.to_be_bytes());
        HashHeight::new(Hash(b), h)
    };
    store
        .stage_momentum(MomentumCommitInput::nom_only(
            mk_id(cur_h),
            format!("base-{cur_h}").into_bytes(),
            base_patch,
        ))
        .expect("stage base");
    store.drain().expect("drain base");

    for act in actions {
        match act {
            BatchAct::Stage(items) => {
                cur_h += 1;
                let mut p = Patch::new();
                for &(k, opt_v) in items {
                    match opt_v {
                        Some(v) => p.put(&enc_key(k), &enc_val(v)),
                        None => p.delete(&enc_key(k)),
                    }
                }
                store
                    .stage_momentum(MomentumCommitInput::nom_only(
                        mk_id(cur_h),
                        format!("mom-{cur_h}").into_bytes(),
                        p,
                    ))
                    .expect("stage momentum");
            }
            BatchAct::FreezeFlush => {
                store.flush_if_idle().expect("flush_if_idle");
            }
            BatchAct::FlushFrozen | BatchAct::Drain => {
                store.drain().expect("drain");
            }
            BatchAct::Pop => {
                if cur_h > 1 {
                    store.pop().expect("pop");
                    cur_h -= 1;
                } else {
                    store.drain().expect("drain at base floor");
                }
            }
        }
    }

    let sv = store.staged_view();
    let mut gets = String::from("batch gets");
    for &q in queries {
        match sv.get(TableId::NomState, &enc_key(q)).expect("staged get") {
            None => gets.push_str(" none"),
            Some(v) => gets.push_str(&format!(" {}", dec_val(&v))),
        }
    }
    let staged_len = store.staging_len();
    let frozen_flag = store.has_frozen_in_flight();
    store.stop().expect("stop store");
    (gets, staged_len, frozen_flag)
}

type BatchScenario = (Vec<(u32, u32)>, Vec<BatchAct>, Vec<u32>, bool);

#[test]
fn bend_storage_overlay_batch_committer_parity() {
    let scenarios: Vec<BatchScenario> = vec![
        // 1. Multi-height stage + native physical delete + drain + pop back to exact ancestor.
        (
            vec![(1, 10), (2, 20)],
            vec![
                BatchAct::Stage(vec![(1, Some(11)), (3, Some(30))]),
                BatchAct::Stage(vec![(2, None), (3, Some(33))]),
                BatchAct::Drain,
                BatchAct::Pop,
            ],
            vec![1, 2, 3, 4],
            true, // ends drained -> exact staged=0 frozen=0 match
        ),
        // 2. Stage -> FreezeFlush -> Stage -> FlushFrozen -> Pop x2 restores base across native deletes.
        (
            vec![(1, 100), (2, 200)],
            vec![
                BatchAct::Stage(vec![(1, None), (4, Some(40))]),
                BatchAct::FreezeFlush,
                BatchAct::Stage(vec![(2, Some(222)), (4, None)]),
                BatchAct::FlushFrozen,
                BatchAct::Pop,
                BatchAct::Pop,
            ],
            vec![1, 2, 3, 4],
            true,
        ),
        // 3. Stage-4 visibility across B_staging -> B_frozen -> base BEFORE draining!
        (
            vec![(1, 10), (2, 20)],
            vec![
                BatchAct::Stage(vec![(1, Some(15)), (3, Some(30))]),
                BatchAct::FreezeFlush,
                BatchAct::Stage(vec![(2, None), (3, Some(35))]),
            ],
            vec![1, 2, 3, 4],
            false,
        ),
        // 4. Delete-over-absent followed by Pop leaves key absent; Put-over-absent followed by Pop deletes key.
        (
            vec![(1, 7)],
            vec![
                BatchAct::Stage(vec![(2, None), (3, Some(30))]),
                BatchAct::Stage(vec![(1, None), (2, Some(22))]),
                BatchAct::Pop,
                BatchAct::Pop,
            ],
            vec![1, 2, 3],
            true,
        ),
        // 5. Overwrite same key across 3 heights then pop 1, then stage new height and drain.
        (
            vec![(0, 5)],
            vec![
                BatchAct::Stage(vec![(0, Some(10)), (1, Some(11))]),
                BatchAct::Stage(vec![(0, Some(20)), (1, None)]),
                BatchAct::Stage(vec![(0, None), (2, Some(22))]),
                BatchAct::Pop,
                BatchAct::Stage(vec![(2, Some(99))]),
                BatchAct::Drain,
            ],
            vec![0, 1, 2, 3],
            true,
        ),
    ];

    let bend_queries: Vec<String> = scenarios
        .iter()
        .map(|(base, acts, qs, _)| {
            let act_strs: Vec<String> = acts.iter().map(BatchAct::to_bend).collect();
            format!(
                "M.QBatch{{{}, {}, {}}}",
                bend_kvs(base),
                bend_list(&act_strs),
                bend_nats(qs)
            )
        })
        .collect();

    let bend_lines = run_storage_overlay_queries("batch", &[bend_queries]);
    let bend_parts: Vec<&str> = bend_lines[0].split(" | ").collect();
    assert_eq!(bend_parts.len(), scenarios.len());

    for (idx, ((base, acts, qs, ends_drained), &bend_trace)) in
        scenarios.iter().zip(bend_parts.iter()).enumerate()
    {
        let bend_gets = bend_trace
            .split(" staged ")
            .next()
            .expect("bend batch trace has ' staged '");
        for (backend_name, use_redb) in [("MemEngine", false), ("RedbEngine", true)] {
            let (rust_gets, staged_len, frozen_flag) = eval_batch_rust(base, acts, qs, use_redb);
            assert_eq!(
                rust_gets, bend_gets,
                "QBatch {backend_name} gets mismatch at scenario #{idx}"
            );
            if *ends_drained {
                assert_eq!(
                    format!(
                        "{rust_gets} staged {staged_len} frozen {}",
                        usize::from(frozen_flag)
                    ),
                    bend_trace,
                    "QBatch {backend_name} full drained trace mismatch at scenario #{idx}"
                );
            }
        }
    }
}

// ---------------------------------------------------------------------------
// 3. QHotCache vs real 256-shard HotStateCache (C1 coherence)
// ---------------------------------------------------------------------------

type ShardMutSpec = (usize, Vec<(u32, Option<u32>)>);

#[derive(Clone)]
enum HotAct {
    Prefetch {
        shard_idx: usize,
        snap_tx_id: u64,
        key: u32,
        val: Option<u32>,
    },
    Commit {
        cur_tx: u64,
        is_pop: bool,
        muts: Vec<ShardMutSpec>,
    },
}

impl HotAct {
    fn to_bend(&self) -> String {
        match self {
            Self::Prefetch {
                shard_idx,
                snap_tx_id,
                key,
                val,
            } => {
                let cv = match val {
                    None => "M.CacheAbsent{}".to_string(),
                    Some(v) => format!("M.CachePresent{{{v}n}}"),
                };
                format!("M.HAPrefetch{{{shard_idx}n, {snap_tx_id}n, {key}n, {cv}}}")
            }
            Self::Commit {
                cur_tx,
                is_pop,
                muts,
            } => {
                let b = if *is_pop { "True{}" } else { "False{}" };
                let sms: Vec<String> = muts
                    .iter()
                    .map(|(si, items)| {
                        let ps: Vec<String> = items
                            .iter()
                            .map(|(k, opt_v)| match opt_v {
                                Some(v) => format!("M.PatchItem{{{k}n, M.PatchPut{{{v}n}}}}"),
                                None => format!("M.PatchItem{{{k}n, M.PatchDel{{}}}}"),
                            })
                            .collect();
                        format!("M.ShardMut{{{si}n, {}}}", bend_list(&ps))
                    })
                    .collect();
                format!("M.HACommit{{{cur_tx}n, {b}, {}}}", bend_list(&sms))
            }
        }
    }
}

/// Finds concrete distinct byte keys that route into two chosen shards of `cache`,
/// allowing 1:1 testing of the 2-shard Bend model against the real 256-shard `HotStateCache`.
fn find_keys_for_two_shards(
    cache: &HotStateCache,
    per_shard: usize,
) -> ([usize; 2], Vec<Vec<Vec<u8>>>) {
    let target_shards = [0usize, 1usize];
    let mut keys: Vec<Vec<Vec<u8>>> = vec![Vec::new(), Vec::new()];
    let mut nonce = 0u64;
    while keys[0].len() < per_shard || keys[1].len() < per_shard {
        let candidate = nonce.to_be_bytes().to_vec();
        let si = cache.shard_index_for_key(&candidate);
        if si == target_shards[0] && keys[0].len() < per_shard {
            keys[0].push(candidate);
        } else if si == target_shards[1] && keys[1].len() < per_shard {
            keys[1].push(candidate);
        }
        nonce += 1;
    }
    (target_shards, keys)
}

fn eval_hot_cache_rust(
    init_tx: u64,
    actions: &[HotAct],
    snap: &[(u32, u32)],
    reader_tx: u64,
    shard_idx: usize,
    queries: &[u32],
) -> String {
    let cache = HotStateCache::with_capacity_bytes(1024 * 1024, init_tx);
    let (real_shards, shard_keys) = find_keys_for_two_shards(&cache, 6);

    for act in actions {
        match act {
            HotAct::Prefetch {
                shard_idx: si,
                snap_tx_id,
                key,
                val,
            } => {
                let k = &shard_keys[*si][*key as usize];
                let v_bytes = val.map(enc_val);
                let _ = cache.try_prefetch_fill(*snap_tx_id, k, v_bytes.as_ref().map(|b| &b[..]));
            }
            HotAct::Commit {
                cur_tx,
                is_pop,
                muts,
            } => {
                let new_tx = cur_tx + 1;
                let mut owned: Vec<(Vec<u8>, Option<[u8; 4]>)> = Vec::new();
                for (si, items) in muts {
                    for &(k, opt_v) in items {
                        owned.push((shard_keys[*si][k as usize].clone(), opt_v.map(enc_val)));
                    }
                }
                let iter = owned
                    .iter()
                    .map(|(k, opt_v)| (k.as_slice(), opt_v.as_ref().map(|b| &b[..])));
                if *is_pop {
                    cache.apply_rollback(new_tx, iter);
                } else {
                    cache.apply_commit(new_tx, iter);
                }
                // C1 Rule 2: ALL 256 shards (even untouched shards!) MUST advance to new_tx.
                assert!(
                    cache.all_shards_at_tx(new_tx),
                    "HotStateCache must bump ALL 256 shards to tx_id={new_tx}"
                );
            }
        }
    }

    let snap_map: BTreeMap<u32, u32> = snap.iter().copied().collect();
    let tx0 = cache.shard_tx_id(real_shards[0]);
    let tx1 = cache.shard_tx_id(real_shards[1]);
    let mut out = format!("hc txids {tx0} {tx1} reads");

    for &q in queries {
        let k = &shard_keys[shard_idx][q as usize];
        let val = match cache.get_for_tx(reader_tx, k) {
            CacheLookup::Hit(opt) => opt.map(|b| dec_val(&b)),
            CacheLookup::Miss | CacheLookup::StaleTx => snap_map.get(&q).copied(),
        };
        match val {
            None => out.push_str(" none"),
            Some(v) => out.push_str(&format!(" {v}")),
        }
    }
    out
}

#[test]
fn bend_storage_overlay_hot_cache_c1_parity() {
    struct HcCase {
        init_tx: u64,
        actions: Vec<HotAct>,
        snap: Vec<(u32, u32)>,
        reader_tx: u64,
        shard_idx: usize,
        queries: Vec<u32>,
    }

    let cases = [
        // 1. Stale prefetcher fill (snap_tx=4 != committed_tx=5) MUST be discarded; matching fill accepted.
        HcCase {
            init_tx: 5,
            actions: vec![
                HotAct::Prefetch {
                    shard_idx: 0,
                    snap_tx_id: 4,
                    key: 1,
                    val: Some(999),
                },
                HotAct::Prefetch {
                    shard_idx: 0,
                    snap_tx_id: 5,
                    key: 2,
                    val: Some(22),
                },
            ],
            snap: vec![(1, 11), (2, 22)],
            reader_tx: 5,
            shard_idx: 0,
            queries: vec![1, 2, 3],
        },
        // 2. Commit bumps BOTH touched shard 0 and untouched shard 1 to tx=6; stale reader (tx=5)
        //    bypasses cache and reads pinned snapshot (zero torn reads!).
        HcCase {
            init_tx: 5,
            actions: vec![
                HotAct::Prefetch {
                    shard_idx: 0,
                    snap_tx_id: 5,
                    key: 1,
                    val: Some(11),
                },
                HotAct::Commit {
                    cur_tx: 5,
                    is_pop: false,
                    muts: vec![(0, vec![(1, Some(111)), (2, None)])],
                },
            ],
            snap: vec![(1, 11), (2, 22)],
            reader_tx: 5,
            shard_idx: 0,
            queries: vec![1, 2],
        },
        // 3. Current reader (tx=6) observes freshly committed values + cached Absent tombstone!
        HcCase {
            init_tx: 5,
            actions: vec![HotAct::Commit {
                cur_tx: 5,
                is_pop: false,
                muts: vec![(0, vec![(1, Some(111)), (2, None)])],
            }],
            snap: vec![(1, 11), (2, 22)],
            reader_tx: 6,
            shard_idx: 0,
            queries: vec![1, 2],
        },
        // 4. Commit then Pop advances tx_id monotonically (5 -> 6 -> 7, NEVER back to 5!),
        //    even on untouched shard 1; late prefetcher from tx=5 or tx=6 is discarded!
        HcCase {
            init_tx: 5,
            actions: vec![
                HotAct::Commit {
                    cur_tx: 5,
                    is_pop: false,
                    muts: vec![(0, vec![(1, Some(100))])],
                },
                HotAct::Commit {
                    cur_tx: 6,
                    is_pop: true,
                    muts: vec![(0, vec![(1, Some(10))])],
                },
                HotAct::Prefetch {
                    shard_idx: 0,
                    snap_tx_id: 5,
                    key: 1,
                    val: Some(777),
                },
                HotAct::Prefetch {
                    shard_idx: 0,
                    snap_tx_id: 6,
                    key: 2,
                    val: Some(888),
                },
                HotAct::Prefetch {
                    shard_idx: 1,
                    snap_tx_id: 7,
                    key: 3,
                    val: Some(33),
                },
            ],
            snap: vec![(1, 10), (2, 20), (3, 33)],
            reader_tx: 7,
            shard_idx: 0,
            queries: vec![1, 2],
        },
        // 5. Untouched shard 1 also bumped on commit -> reader on old tx=5 bypasses shard 1.
        HcCase {
            init_tx: 5,
            actions: vec![
                HotAct::Prefetch {
                    shard_idx: 1,
                    snap_tx_id: 5,
                    key: 1,
                    val: Some(999),
                },
                HotAct::Commit {
                    cur_tx: 5,
                    is_pop: false,
                    muts: vec![(0, vec![(0, Some(1))])],
                },
                HotAct::Prefetch {
                    shard_idx: 1,
                    snap_tx_id: 6,
                    key: 1,
                    val: Some(444),
                },
            ],
            snap: vec![(1, 55)],
            reader_tx: 5,
            shard_idx: 1,
            queries: vec![1],
        },
    ];

    let bend_queries: Vec<String> = cases
        .iter()
        .map(|c| {
            let shards = format!(
                "[M.Shard{{{}n, []}}, M.Shard{{{}n, []}}]",
                c.init_tx, c.init_tx
            );
            let acts: Vec<String> = c.actions.iter().map(HotAct::to_bend).collect();
            format!(
                "M.QHotCache{{{shards}, {}, {}, {}n, {}n, {}}}",
                bend_list(&acts),
                bend_kvs(&c.snap),
                c.reader_tx,
                c.shard_idx,
                bend_nats(&c.queries)
            )
        })
        .collect();

    let bend_lines = run_storage_overlay_queries("hot_cache", &[bend_queries]);
    let bend_parts: Vec<&str> = bend_lines[0].split(" | ").collect();
    assert_eq!(bend_parts.len(), cases.len());

    for (idx, (c, &bend_trace)) in cases.iter().zip(bend_parts.iter()).enumerate() {
        let rust_trace = eval_hot_cache_rust(
            c.init_tx,
            &c.actions,
            &c.snap,
            c.reader_tx,
            c.shard_idx,
            &c.queries,
        );
        assert_eq!(
            rust_trace, bend_trace,
            "QHotCache mismatch at scenario #{idx}"
        );
    }
}

// ---------------------------------------------------------------------------
// 4. QChainCache vs RedbEngine TableId::ChainCache [0x01] shadow & baseline prune
// ---------------------------------------------------------------------------

#[derive(Clone, Copy)]
enum CacheAct {
    Put(u64, u32),
    Empty(u64),
    PhysDel(u64),
    Prune(u64),
}

impl CacheAct {
    fn to_bend(self) -> String {
        match self {
            Self::Put(h, v) => format!("M.CAPut{{{h}n, {v}n}}"),
            Self::Empty(h) => format!("M.CAEmpty{{{h}n}}"),
            Self::PhysDel(h) => format!("M.CAPhysDel{{{h}n}}"),
            Self::Prune(ack_h) => format!("M.CAPrune{{{ack_h}n}}"),
        }
    }
}

const CC_PREFIX: [u8; 2] = [0x20, 0x01];

fn cc_key(height: u64) -> [u8; 10] {
    let mut k = [0u8; 10];
    k[0..2].copy_from_slice(&CC_PREFIX);
    k[2..10].copy_from_slice(&height.to_be_bytes());
    k
}

fn cc_height(key: &[u8]) -> u64 {
    assert_eq!(key.len(), 10);
    assert_eq!(&key[0..2], &CC_PREFIX);
    u64::from_be_bytes([
        key[2], key[3], key[4], key[5], key[6], key[7], key[8], key[9],
    ])
}

fn eval_chain_cache_rust(
    init_rows: &[(u64, Option<u32>)],
    actions: &[CacheAct],
    queries: &[u64],
) -> String {
    let scratch = ScratchDir::new("zenon_store_bend_chain_cache").expect("scratch");
    let engine = RedbEngine::open(&scratch.path().join("cc_redb"), 4 * 1024 * 1024)
        .expect("open RedbEngine");

    if !init_rows.is_empty() {
        let mut wb = WriteBatch::new();
        for &(h, opt_v) in init_rows {
            let encoded = match opt_v {
                Some(v) => encode_cache_value(&enc_val(v)),
                None => encode_cache_value(&[]), // 1-byte [0x01] empty zero-shadow
            };
            wb.put(TableId::ChainCache, cc_key(h).to_vec(), encoded);
        }
        engine.commit_batch(wb).expect("commit init rows");
    }

    for &act in actions {
        let mut wb = WriteBatch::new();
        match act {
            CacheAct::Put(h, v) => {
                wb.put(
                    TableId::ChainCache,
                    cc_key(h).to_vec(),
                    encode_cache_value(&enc_val(v)),
                );
            }
            CacheAct::Empty(h) => {
                // Logical CacheExtractor::delete writes 1-byte `[0x01]` shadowing earlier heights.
                wb.put(
                    TableId::ChainCache,
                    cc_key(h).to_vec(),
                    encode_cache_value(&[]),
                );
            }
            CacheAct::PhysDel(h) => {
                wb.delete(TableId::ChainCache, cc_key(h).to_vec());
            }
            CacheAct::Prune(ack_h) => {
                // Baseline-preserving prune: retain the single highest entry <= ack_h and all > ack_h,
                // physically deleting strictly expired entries < baseline_h.
                let snap = engine.snapshot().expect("snapshot for prune");
                let mut le_heights = Vec::new();
                for item in snap
                    .prefix_range(TableId::ChainCache, &CC_PREFIX)
                    .expect("prefix_range")
                {
                    let (k, _) = item.expect("iter item");
                    let h = cc_height(&k);
                    if h <= ack_h {
                        le_heights.push(h);
                    }
                }
                if le_heights.len() > 1 {
                    for &expired_h in &le_heights[..le_heights.len() - 1] {
                        wb.delete(TableId::ChainCache, cc_key(expired_h).to_vec());
                    }
                }
            }
        }
        if !wb.is_empty() {
            engine.commit_batch(wb).expect("commit chain_cache action");
        }
    }

    let snap = engine.snapshot().expect("final snapshot");
    let len = snap
        .prefix_range(TableId::ChainCache, &CC_PREFIX)
        .expect("prefix_range")
        .count();

    let mut out = format!("cc len {len} vals");
    for &q in queries {
        // Reverse range lookup in `[CC_PREFIX || 0, CC_PREFIX || (q + 1))` finds highest h <= q.
        let end = cc_key(q + 1);
        let found = snap
            .range(TableId::ChainCache, &CC_PREFIX, &end)
            .expect("range")
            .next_back()
            .transpose()
            .expect("rev item");
        let val = match found {
            None => 0u32,
            Some((_, raw)) => {
                let logical = decode_cache_value(&raw).expect("valid 0x01 tag");
                if logical.is_empty() {
                    0u32
                } else {
                    dec_val(logical)
                }
            }
        };
        out.push_str(&format!(" {val}"));
    }
    out
}

type CacheScenario = (Vec<(u64, Option<u32>)>, Vec<CacheAct>, Vec<u64>);

#[test]
fn bend_storage_overlay_chain_cache_parity() {
    let scenarios: Vec<CacheScenario> = vec![
        // 1. CAEmpty ([0x01]) shadows earlier heights >= h while preserving earlier heights < h.
        (
            vec![(2, Some(50))],
            vec![CacheAct::Empty(5)],
            vec![1, 2, 4, 5, 8],
        ),
        // 2. Physical delete removes [0x01] shadow and re-exposes height 2.
        (
            vec![(2, Some(50))],
            vec![CacheAct::Empty(5), CacheAct::PhysDel(5)],
            vec![1, 2, 4, 5, 8],
        ),
        // 3. Baseline-preserving prune(ack_h=6) drops heights 1 and 3, retains height 5 baseline & height 8.
        (
            vec![(1, Some(10)), (3, Some(30)), (5, Some(50)), (8, Some(80))],
            vec![CacheAct::Prune(6)],
            vec![1, 3, 5, 6, 7, 8, 9],
        ),
        // 4. Prune when highest entry <= ack_h is a [0x01] empty zero-shadow retains the zero-shadow baseline!
        (
            vec![(1, Some(10)), (4, None), (7, Some(70))],
            vec![CacheAct::Prune(5)],
            vec![1, 4, 5, 6, 7, 8],
        ),
        // 5. Interleaved puts, overwrites, empty zero-shadows, phys deletes, and two prunes.
        (
            vec![],
            vec![
                CacheAct::Put(1, 11),
                CacheAct::Put(3, 33),
                CacheAct::Empty(4),
                CacheAct::Put(6, 66),
                CacheAct::Put(3, 34),
                CacheAct::Prune(4),
                CacheAct::Put(9, 99),
                CacheAct::PhysDel(6),
                CacheAct::Prune(7),
            ],
            vec![1, 3, 4, 5, 6, 7, 8, 9, 10],
        ),
    ];

    let bend_queries: Vec<String> = scenarios
        .iter()
        .map(|(rows, acts, qs)| {
            let row_strs: Vec<String> = rows
                .iter()
                .map(|(h, opt_v)| match opt_v {
                    Some(v) => format!("M.CacheRow{{{h}n, M.CacheVal{{{v}n}}}}"),
                    None => format!("M.CacheRow{{{h}n, M.CacheEmpty{{}}}}"),
                })
                .collect();
            let act_strs: Vec<String> = acts.iter().map(|a| a.to_bend()).collect();
            let q_strs: Vec<String> = qs.iter().map(|q| format!("{q}n")).collect();
            format!(
                "M.QChainCache{{{}, {}, {}}}",
                bend_list(&row_strs),
                bend_list(&act_strs),
                bend_list(&q_strs)
            )
        })
        .collect();

    let bend_lines = run_storage_overlay_queries("chain_cache", &[bend_queries]);
    let bend_parts: Vec<&str> = bend_lines[0].split(" | ").collect();
    assert_eq!(bend_parts.len(), scenarios.len());

    for (idx, ((rows, acts, qs), &bend_trace)) in
        scenarios.iter().zip(bend_parts.iter()).enumerate()
    {
        let rust_trace = eval_chain_cache_rust(rows, acts, qs);
        assert_eq!(
            rust_trace, bend_trace,
            "QChainCache mismatch at scenario #{idx}"
        );
    }
}
