//! Real `SIGKILL` (`kill -9`) crash-recovery chaos test for `VersionedStore` (`RedbEngine` +
//! `HeightLog` + Stage-5 double-buffered FIFO flusher).
//!
//! Spawns real child subprocesses invoking `sigkill_chaos_worker_entrypoint` that continuously
//! commit batches touching `NomState`, `ChainCache` (including `[0x01]` empty zero-shadows),
//! `ChainCacheRb`, `Consensus`, and `NomMeta` across tiny 4 KiB rolling `HeightLog` segments,
//! terminates each child mid-flight with hard `SIGKILL` (`Child::kill()`), re-opens the store,
//! and verifies:
//! - zero corrupt superblocks or `HeightLog` CRC errors,
//! - exact `HeightLog::reconcile_to(btree_frontier)` truncation of any uncommitted log tail,
//! - 100% byte-for-byte state equivalence across all 5 tables + `HeightLog` records + `HistoricalView`,
//! - clean `pop_to(h - k)` and reopen after repeated hard kills.

#![forbid(unsafe_code)]

use std::collections::BTreeMap;
use std::env;
use std::fs;
use std::path::Path;
use std::process::Command;
use std::time::{Duration, Instant};

use zenon_common::fs_lock::ScratchDir;
use zenon_common::rand::WyRand;
use zenon_common::types::{Hash, HashHeight};
use zenon_store::{
    entry_by_height_key, height_by_hash_key, FlushPolicy, HeightLog, HeightLogConfig,
    HeightRecordRef, MomentumCommitInput, Patch, StoreConfig, StoreError, TableId, TableWrite,
    VersionedStore, FRONTIER_IDENTIFIER_KEY, WRITE_ONCE_DIR_NAME,
};

const ENV_STORE_DIR: &str = "ZENON_SIGKILL_CHAOS_DIR";
const ENV_READY_FILE: &str = "ZENON_SIGKILL_READY_FILE";

fn chaos_store_config() -> StoreConfig {
    StoreConfig {
        hot_cache_bytes: 512 * 1024,
        redb_cache_bytes: 4 * 1024 * 1024,
        // Small 4 KiB segments exercise frequent segment rollovers and trailing-segment unlink.
        height_log: HeightLogConfig {
            segment_max_bytes: 4096,
        },
        // Small batch size + short age trigger frequent Stage-5 flushes while still keeping
        // overlapping B_staging + B_frozen windows live for mid-flush SIGKILL hits.
        flush_policy: FlushPolicy {
            max_count: 3,
            max_staged_bytes: 64 * 1024,
            max_age: Duration::from_millis(5),
        },
    }
}

fn deterministic_hash(height: u64) -> Hash {
    let mut b = [0u8; 32];
    let h_be = height.to_be_bytes();
    b[0..8].copy_from_slice(&h_be);
    b[8..16].copy_from_slice(&height.wrapping_mul(0x9E37_79B9_7F4A_7C15).to_be_bytes());
    b[16..24].copy_from_slice(&(!height).to_be_bytes());
    b[24..32].copy_from_slice(&(height ^ 0xA5A5_5A5A_5A5A_A5A5).to_be_bytes());
    Hash(b)
}

fn deterministic_identifier(height: u64) -> HashHeight {
    if height == 0 {
        HashHeight::ZERO
    } else {
        HashHeight::new(deterministic_hash(height), height)
    }
}

fn deterministic_momentum_proto(height: u64) -> Vec<u8> {
    let mut out = Vec::with_capacity(96);
    out.extend_from_slice(b"zenon-sigkill-mom-v2:");
    out.extend_from_slice(&height.to_be_bytes());
    // Deterministic variable-length filler (~160..320 bytes) to roll 4 KiB HeightLog segments quickly.
    let extra = 128 + ((height as usize * 29) % 160);
    for i in 0..extra {
        out.push(((height as usize + i * 7) & 0xff) as u8);
    }
    out
}

fn account_bal_key(slot: u8) -> Vec<u8> {
    let mut k = vec![0x03];
    k.extend_from_slice(&[slot; 20]);
    k.push(0x04); // mutable sibling under 0x03 (stays in redb)
    k.extend_from_slice(b"bal");
    k
}

fn contract_mut_key(slot: u8) -> Vec<u8> {
    let mut k = vec![0x04];
    k.extend_from_slice(&[slot; 20]);
    k.push(0x05); // mutable sibling under 0x04 (stays in redb)
    k.extend_from_slice(b"st");
    k
}

fn wo_prefix_key(kind: u8, slot: u8, height: u64) -> Vec<u8> {
    let hb = height.to_be_bytes();
    match kind {
        0 => {
            let mut k = vec![0x05];
            k.extend_from_slice(&[slot; 24]);
            k.extend_from_slice(&hb);
            k
        }
        1 => {
            let mut k = vec![0x09];
            k.extend_from_slice(&[slot; 24]);
            k.extend_from_slice(&hb);
            k
        }
        2 => {
            let mut k = vec![0x03];
            k.extend_from_slice(&[slot; 20]);
            k.push(0x01);
            k.extend_from_slice(&hb);
            k
        }
        3 => {
            let mut k = vec![0x03];
            k.extend_from_slice(&[slot; 20]);
            k.push(0x02);
            k.extend_from_slice(&hb);
            k
        }
        4 => {
            let mut k = vec![0x03];
            k.extend_from_slice(&[slot; 20]);
            k.push(0x06);
            k.extend_from_slice(&hb);
            k
        }
        5 => {
            let mut k = vec![0x04];
            k.extend_from_slice(&[slot; 20]);
            k.push(0x04);
            k.extend_from_slice(&hb);
            k
        }
        _ => {
            let mut k = vec![0x04];
            k.extend_from_slice(&[slot; 20]);
            k.push(0x06);
            k.extend_from_slice(&hb);
            k
        }
    }
}

fn height_item_key(height: u64) -> Vec<u8> {
    let mut k = vec![0x03, 0xFE];
    k.extend_from_slice(&height.to_be_bytes());
    k
}

fn cache_key(slot: u8, height: u64) -> Vec<u8> {
    let mut k = vec![0x10, slot];
    k.extend_from_slice(&height.to_be_bytes());
    k
}

fn consensus_key(period: u64) -> Vec<u8> {
    let mut k = vec![0x00];
    k.extend_from_slice(&period.to_be_bytes());
    k
}

fn deterministic_input(height: u64) -> MomentumCommitInput {
    let id = deterministic_identifier(height);
    let momentum_proto = deterministic_momentum_proto(height);

    let mut nom_patch = Patch::new();
    let slot = (height % 16) as u8;
    let bal_val = height.wrapping_mul(1000).wrapping_add(u64::from(slot));
    nom_patch.put(&account_bal_key(slot), &bal_val.to_be_bytes());
    nom_patch.put(&contract_mut_key(slot), &height.to_be_bytes());
    nom_patch.put(
        &height_item_key(height),
        &format!("item-at-{height}").into_bytes(),
    );
    // Exercise all 7 remaining write-once prefixes (0x01 is written automatically by height_by_hash_key).
    for kind in 0u8..7 {
        nom_patch.put(
            &wo_prefix_key(kind, slot, height),
            format!("wo-{kind}-h-{height}").as_bytes(),
        );
    }
    if height.is_multiple_of(3) {
        let del_slot = ((height + 7) % 16) as u8;
        nom_patch.delete(&account_bal_key(del_slot));
    }

    let mut chain_cache_patch = Patch::new();
    let c_slot = (height % 8) as u8;
    if height.is_multiple_of(2) {
        // Empty value -> stored on disk as 1-byte `[0x01]` zero-shadow.
        chain_cache_patch.put(&cache_key(c_slot, height), &[]);
    } else {
        chain_cache_patch.put(
            &cache_key(c_slot, height),
            &height.wrapping_mul(17).to_be_bytes(),
        );
    }

    let consensus_ops = vec![TableWrite::Put(
        consensus_key(height / 4),
        format!("period-{}-h-{height}", height / 4).into_bytes(),
    )];
    let meta_ops = vec![TableWrite::Put(
        b"chaos-last-h".to_vec(),
        height.to_be_bytes().to_vec(),
    )];

    MomentumCommitInput {
        identifier: id,
        momentum_proto,
        nom_patch,
        chain_cache_patch,
        consensus_ops,
        meta_ops,
    }
}

#[derive(Default)]
struct ExpectedState {
    nom: BTreeMap<Vec<u8>, Vec<u8>>,
    cache: BTreeMap<Vec<u8>, Vec<u8>>,
    consensus: BTreeMap<Vec<u8>, Vec<u8>>,
    meta: BTreeMap<Vec<u8>, Vec<u8>>,
}

fn compute_expected_state(up_to_height: u64) -> ExpectedState {
    let mut st = ExpectedState::default();
    for h in 1..=up_to_height {
        let inp = deterministic_input(h);
        for (k, opt_v) in inp.nom_patch.iter() {
            match opt_v {
                Some(v) => {
                    st.nom.insert(k.to_vec(), v.to_vec());
                }
                None => {
                    st.nom.remove(k);
                }
            }
        }
        st.nom
            .insert(FRONTIER_IDENTIFIER_KEY.to_vec(), inp.identifier.serialize());
        st.nom.insert(
            height_by_hash_key(inp.identifier.hash).to_vec(),
            h.to_be_bytes().to_vec(),
        );

        for (k, opt_v) in inp.chain_cache_patch.iter() {
            match opt_v {
                Some(v) => {
                    st.cache.insert(k.to_vec(), v.to_vec());
                }
                None => {
                    st.cache.remove(k);
                }
            }
        }
        st.cache
            .insert(FRONTIER_IDENTIFIER_KEY.to_vec(), inp.identifier.serialize());
        for op in inp.consensus_ops {
            match op {
                TableWrite::Put(k, v) => {
                    st.consensus.insert(k, v);
                }
                TableWrite::Delete(k) => {
                    st.consensus.remove(&k);
                }
            }
        }
        for op in inp.meta_ops {
            match op {
                TableWrite::Put(k, v) => {
                    st.meta.insert(k, v);
                }
                TableWrite::Delete(k) => {
                    st.meta.remove(&k);
                }
            }
        }
    }
    st
}

fn verify_recovered_store(
    store: &VersionedStore,
    expected_h: u64,
    expected_aux_h: u64,
    context: &str,
) {
    let fv = store.frontier_view();
    assert_eq!(
        fv.frontier(),
        deterministic_identifier(expected_h),
        "{context}: durable frontier mismatch"
    );
    assert_eq!(
        store.height_log().tip_height(),
        expected_h,
        "{context}: HeightLog must reconcile exactly to durable frontier"
    );

    let expected = compute_expected_state(expected_h);
    let expected_aux = if expected_aux_h == expected_h {
        None
    } else {
        Some(compute_expected_state(expected_aux_h))
    };
    let aux = expected_aux.as_ref().unwrap_or(&expected);

    // 1. Verify every NomState key (excluding [0x02]||h which is checked individually below)
    //    across BOTH forward and reverse scans (merging redb + WriteOnceStore + HeightLog).
    let actual_nom_fwd: Vec<(Vec<u8>, Vec<u8>)> = fv
        .range(TableId::NomState, &[], &[])
        .expect("range NomState")
        .map(|r| r.expect("iter NomState"))
        .filter(|(k, _)| !(k.len() == 9 && k[0] == 0x02))
        .collect();
    let mut actual_nom_rev: Vec<(Vec<u8>, Vec<u8>)> = fv
        .range(TableId::NomState, &[], &[])
        .expect("range NomState rev")
        .rev()
        .map(|r| r.expect("iter NomState rev"))
        .filter(|(k, _)| !(k.len() == 9 && k[0] == 0x02))
        .collect();
    actual_nom_rev.reverse();
    assert_eq!(
        actual_nom_fwd, actual_nom_rev,
        "{context}: NomState forward vs reverse range mismatch"
    );
    let actual_nom: BTreeMap<Vec<u8>, Vec<u8>> = actual_nom_fwd.into_iter().collect();
    assert_eq!(actual_nom, expected.nom, "{context}: NomState mismatch");

    // 2. Verify every HeightLog record (MomentumProto via [0x02]||h + forward Patch + RollbackPatch).
    for h in 1..=expected_h {
        let expected_mom = deterministic_momentum_proto(h);
        assert_eq!(
            fv.get(TableId::NomState, &entry_by_height_key(h))
                .expect("get [0x02]||h"),
            Some(expected_mom.clone()),
            "{context}: [0x02]||{h} momentum mismatch"
        );
        assert_eq!(
            store
                .height_log()
                .read_momentum(h)
                .expect("HeightLog read_momentum"),
            expected_mom,
            "{context}: HeightLog read_momentum({h}) mismatch"
        );
        let fwd_bytes = store
            .height_log()
            .read_patch(h)
            .expect("HeightLog read_patch");
        let fwd = Patch::from_dump(&fwd_bytes).expect("valid forward Patch dump");
        assert!(!fwd.is_empty(), "{context}: empty forward patch at h={h}");

        let rb_bytes = store
            .height_log()
            .read_rollback(h)
            .expect("HeightLog read_rollback");
        let rb = Patch::from_dump(&rb_bytes).expect("valid rollback Patch dump");
        assert!(!rb.is_empty(), "{context}: empty rollback patch at h={h}");
    }
    assert!(matches!(
        store.height_log().read_momentum(expected_h + 1),
        Err(StoreError::NotFound)
    ));

    // 3. Verify ChainCache (including 1-byte `[0x01]` empty zero-shadows decoded as `vec![]`).
    let actual_cache: BTreeMap<Vec<u8>, Vec<u8>> = fv
        .range(TableId::ChainCache, &[], &[])
        .expect("range ChainCache")
        .map(|r| r.expect("iter ChainCache"))
        .collect();
    assert_eq!(
        actual_cache, expected.cache,
        "{context}: ChainCache mismatch"
    );

    // 4. Verify Consensus table (non-versioned auxiliary table; reflects highest committed height).
    let actual_consensus: BTreeMap<Vec<u8>, Vec<u8>> = fv
        .range(TableId::Consensus, &[], &[])
        .expect("range Consensus")
        .map(|r| r.expect("iter Consensus"))
        .collect();
    assert_eq!(
        actual_consensus, aux.consensus,
        "{context}: Consensus mismatch"
    );

    // 5. Verify NomMeta user key (non-versioned auxiliary metadata).
    assert_eq!(
        store.get_metadata(b"chaos-last-h").expect("get_metadata"),
        aux.meta.get(b"chaos-last-h".as_slice()).cloned(),
        "{context}: NomMeta mismatch"
    );

    // 6. Verify HistoricalView at midpoint matches exact ancestor NomState.
    if expected_h >= 2 {
        let mid = expected_h / 2;
        let expected_mid = compute_expected_state(mid);
        let hist = store.historical_view(mid).expect("historical_view(mid)");
        for slot in 0u8..16 {
            let k = account_bal_key(slot);
            assert_eq!(
                hist.get(TableId::NomState, &k).expect("hist get"),
                expected_mid.nom.get(&k).cloned(),
                "{context}: HistoricalView({mid}) slot {slot} mismatch"
            );
        }
        assert_eq!(
            hist.get(TableId::NomState, &entry_by_height_key(mid))
                .expect("hist get mom"),
            Some(deterministic_momentum_proto(mid)),
            "{context}: HistoricalView({mid}) momentum mismatch"
        );
        assert_eq!(
            hist.get(TableId::NomState, &entry_by_height_key(expected_h))
                .expect("hist get future mom"),
            None,
            "{context}: HistoricalView({mid}) leaked future momentum {expected_h}"
        );
        // Also verify WriteOnceStore keys at `mid` vs future `expected_h`.
        let mid_slot = (mid % 16) as u8;
        let tip_slot = (expected_h % 16) as u8;
        for kind in 0u8..7 {
            let k_mid = wo_prefix_key(kind, mid_slot, mid);
            assert_eq!(
                hist.get(TableId::NomState, &k_mid)
                    .expect("hist get wo mid"),
                expected_mid.nom.get(&k_mid).cloned(),
                "{context}: HistoricalView({mid}) write-once kind={kind} mismatch"
            );
            let k_future = wo_prefix_key(kind, tip_slot, expected_h);
            assert_eq!(
                hist.get(TableId::NomState, &k_future)
                    .expect("hist get wo future"),
                None,
                "{context}: HistoricalView({mid}) leaked future write-once kind={kind}"
            );
        }
    }
}

/// Child subprocess entrypoint invoked via `Command::new(current_exe())` by
/// [`sigkill_chaos_crash_recovery_preserves_durable_frontier_and_rollback`].
///
/// When `ZENON_SIGKILL_CHAOS_DIR` is unset (normal test run), returns immediately.
#[test]
fn sigkill_chaos_worker_entrypoint() {
    let Ok(dir) = env::var(ENV_STORE_DIR) else {
        return;
    };
    let ready_file = env::var(ENV_READY_FILE).expect("ZENON_SIGKILL_READY_FILE set");

    let mut store =
        VersionedStore::open_redb(Path::new(&dir), chaos_store_config()).expect("child open_redb");
    let start_h = store.staged_frontier().height + 1;
    let mut signaled_ready = false;

    // Continuously commit momentums until hard-terminated by parent's SIGKILL.
    for next_h in start_h..(start_h + 50_000) {
        store
            .stage_momentum(deterministic_input(next_h))
            .expect("child stage_momentum");
        if next_h.is_multiple_of(5) {
            store.flush_if_idle().expect("child flush_if_idle");
        }
        if !signaled_ready && store.durable_frontier().height >= next_h.saturating_sub(4).max(1) {
            fs::write(&ready_file, format!("{next_h}")).expect("write ready marker");
            signaled_ready = true;
        }
    }
}

#[test]
fn sigkill_chaos_crash_recovery_preserves_durable_frontier_and_rollback() {
    let scratch = ScratchDir::new("zenon_store_sigkill_chaos").expect("create chaos scratch dir");
    let store_dir = scratch.path().join("store");
    let exe = env::current_exe().expect("resolve current test executable");
    let mut rng = WyRand::from_seed(0x51C1_11C4_A051_2026);
    let mut last_durable_h = 0u64;

    const ROUNDS: usize = 6;
    for round in 0..ROUNDS {
        let ready_file = scratch.path().join(format!("ready_{round}"));
        let _ = fs::remove_file(&ready_file);

        let mut child = Command::new(&exe)
            .args([
                "--exact",
                "sigkill_chaos_worker_entrypoint",
                "--nocapture",
                "--test-threads=1",
            ])
            .env(ENV_STORE_DIR, &store_dir)
            .env(ENV_READY_FILE, &ready_file)
            .spawn()
            .expect("spawn sigkill chaos child");

        // Wait until the child has opened the store and started flushing (bounded wait).
        let start = Instant::now();
        while !ready_file.exists() && start.elapsed() < Duration::from_secs(10) {
            if let Some(status) = child.try_wait().expect("poll child") {
                panic!("chaos child exited unexpectedly before ready in round {round}: {status}");
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        assert!(
            ready_file.exists(),
            "chaos child did not reach ready state in round {round}"
        );

        // Randomized mid-flight delay (3..=45 ms) to catch mid-HeightLog, mid-redb, and idle states.
        let delay_ms = rng.range_u64(3, 45);
        std::thread::sleep(Duration::from_millis(delay_ms));

        // Hard uncatchable SIGKILL (`kill -9` on Unix, `TerminateProcess` on Windows).
        let _ = child.kill();
        let _ = child.wait();

        // Re-open store after SIGKILL and assert complete crash-recovery invariants.
        let mut store = VersionedStore::open_redb(&store_dir, chaos_store_config())
            .unwrap_or_else(|e| panic!("round {round}: reopen after SIGKILL failed: {e}"));
        let durable_h = store.durable_frontier().height;
        assert!(
            durable_h >= last_durable_h,
            "round {round}: durable frontier regressed ({durable_h} < {last_durable_h})"
        );
        verify_recovered_store(
            &store,
            durable_h,
            durable_h,
            &format!("after SIGKILL round {round}"),
        );
        last_durable_h = durable_h;
        store.stop().expect("stop reopened store");
    }

    assert!(
        last_durable_h >= 6,
        "expected >= 6 durable heights across {ROUNDS} SIGKILL rounds, got {last_durable_h}"
    );

    // Final recovery check: perform a real multi-height `pop_to(h - k)` after repeated SIGKILLs,
    // verify exact rollback across NomState + ChainCache + HeightLog, then reopen again from disk!
    let pop_delta = (last_durable_h / 3).clamp(2, 20);
    let target_h = last_durable_h - pop_delta;
    let tx_after_pop = {
        let mut store =
            VersionedStore::open_redb(&store_dir, chaos_store_config()).expect("reopen before pop");
        let tx_before = store.frontier_view().commit_tx_id();
        store.pop_to(target_h).expect("pop_to after SIGKILL chaos");
        let tx_after = store.frontier_view().commit_tx_id();
        assert!(
            tx_after > tx_before,
            "commit_tx_id must advance monotonically on pop_to ({tx_after} <= {tx_before})"
        );
        verify_recovered_store(&store, target_h, last_durable_h, "immediately after pop_to");
        store.stop().expect("stop after pop_to");
        tx_after
    };

    // Reopen from disk one more time after pop_to to confirm durability of the rewind!
    let mut reopened =
        VersionedStore::open_redb(&store_dir, chaos_store_config()).expect("reopen after pop_to");
    assert_eq!(reopened.frontier_view().commit_tx_id(), tx_after_pop);
    verify_recovered_store(
        &reopened,
        target_h,
        last_durable_h,
        "reopened from disk after pop_to",
    );
    reopened.stop().expect("final stop");
}

#[test]
fn sigkill_chaos_reconciles_uncommitted_height_log_tail_across_segments() {
    // Deterministically exercises the exact Step A -> Step B crash window:
    // HeightLog durably flushed heights 7..=24 (rolling multiple 4 KiB segments),
    // then SIGKILL struck BEFORE `redb` committed its atomic WriteBatch!
    let scratch =
        ScratchDir::new("zenon_store_sigkill_tail_reconcile").expect("create scratch dir");
    let store_dir = scratch.path().join("store");
    let cfg = chaos_store_config();

    {
        let mut store = VersionedStore::open_redb(&store_dir, cfg).expect("open store");
        for h in 1..=6u64 {
            store
                .stage_momentum(deterministic_input(h))
                .expect("stage h");
        }
        store.drain().expect("drain 1..=6");
        store.stop().expect("stop at h=6");
    }

    // Verify N2 canonical disk layout: `<dir>/state.db` + `<dir>/history/heights.idx` (no nested history/history).
    assert!(store_dir.join("state.db").is_file());
    assert!(store_dir.join("history").join("heights.idx").is_file());
    assert!(!store_dir.join("history").join("history").exists());

    // Append uncommitted HeightLog tail 7..=24 directly (rolling across multiple 4 KiB segments).
    {
        let hlog = HeightLog::open_with(&store_dir, cfg.height_log).expect("open hlog");
        assert_eq!(hlog.tip_height(), 6);
        let mut moms = Vec::new();
        for h in 7..=24u64 {
            moms.push((h, deterministic_momentum_proto(h)));
        }
        let refs: Vec<HeightRecordRef<'_>> = moms
            .iter()
            .map(|(h, mom)| HeightRecordRef {
                height: *h,
                momentum: mom,
                patch: &[],
                rollback: &[],
            })
            .collect();
        hlog.append_batch(&refs)
            .expect("append uncommitted tail 7..=24");
        assert_eq!(hlog.tip_height(), 24);
    }

    // Reopen VersionedStore: MUST reconcile HeightLog cleanly back to redb frontier (6),
    // unlink trailing segments, and continue committing heights 7..=12 cleanly!
    let mut store = VersionedStore::open_redb(&store_dir, cfg).expect("reopen and reconcile");
    assert_eq!(store.durable_frontier().height, 6);
    assert_eq!(store.height_log().tip_height(), 6);
    verify_recovered_store(&store, 6, 6, "after uncommitted HeightLog tail reconcile");

    for h in 7..=12u64 {
        store
            .stage_momentum(deterministic_input(h))
            .expect("stage post-reconcile h");
    }
    store.drain().expect("drain 7..=12");
    verify_recovered_store(&store, 12, 12, "after post-reconcile commits 7..=12");
    store.stop().expect("stop post-reconcile");
}

#[test]
fn sigkill_chaos_cleans_orphan_write_once_runs_on_reopen() {
    // Deterministically exercises a hard SIGKILL between Step A1 (`WriteOnceStore::prepare_commit`
    // fsyncing a new run file / temp file) and Step B (`redb` committing `NomMeta[wo-manifest]`):
    // orphan `run_*.dat` and `run_*.tmp` files MUST be removed on reopen while committed runs and
    // full state remain 100% intact.
    let scratch =
        ScratchDir::new("zenon_store_sigkill_wo_orphans").expect("create wo orphan scratch dir");
    let store_dir = scratch.path().join("store");
    let cfg = chaos_store_config();

    {
        let mut store = VersionedStore::open_redb(&store_dir, cfg).expect("open store");
        for h in 1..=6u64 {
            store
                .stage_momentum(deterministic_input(h))
                .expect("stage h");
        }
        store.drain().expect("drain 1..=6");
        assert!(store.write_once_run_count() > 0);
        store.stop().expect("stop at h=6");
    }

    let wo_dir = store_dir.join(WRITE_ONCE_DIR_NAME);
    assert!(wo_dir.is_dir(), "expected <store>/write_once/ directory");

    let orphan_dat = wo_dir.join("run_000099.dat");
    let orphan_tmp = wo_dir.join("run_000100.tmp");
    fs::write(&orphan_dat, b"uncommitted-orphan-run-bytes").expect("write orphan .dat");
    fs::write(&orphan_tmp, b"partial-tmp-run-bytes").expect("write orphan .tmp");
    assert!(orphan_dat.is_file());
    assert!(orphan_tmp.is_file());

    // Reopen MUST validate committed manifest runs first and then unlink BOTH orphan files!
    let mut store = VersionedStore::open_redb(&store_dir, cfg).expect("reopen cleans orphans");
    assert!(
        !orphan_dat.exists(),
        "reopen must unlink uncommitted orphan run_*.dat"
    );
    assert!(
        !orphan_tmp.exists(),
        "reopen must unlink uncommitted orphan run_*.tmp"
    );
    verify_recovered_store(&store, 6, 6, "after orphan write_once cleanup");

    // Subsequent commits after orphan cleanup succeed cleanly.
    for h in 7..=12u64 {
        store
            .stage_momentum(deterministic_input(h))
            .expect("stage post-orphan h");
    }
    store.drain().expect("drain 7..=12");
    verify_recovered_store(&store, 12, 12, "after post-orphan commits 7..=12");
    store.stop().expect("stop post-orphan");
}
