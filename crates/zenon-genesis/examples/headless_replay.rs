//! Headless v2 consensus + VM + storage offline archive replay benchmark (`L0..L6.5`, B8).
//!
//! Replays frozen `ZNNA0001` archives (`alphanet_archive.bin` heights `1..=30,000` and
//! `dense_stress_archive.bin` heights `1..=1,001`) through the full v2 `VersionedStore` (`redb` +
//! `HeightLog` + `WriteOnceStore` + `HotStateCache`) -> `Chain` -> `ConsensusImpl` -> `Supervisor`
//! pipeline, with optional multi-threaded Stage-2 [`PreverifiedMomentum::preverify`] pipelining.
//!
//! Enforces strict per-height parity: **0 `Momentum.Hash` mismatches and 0 `Momentum.ChangesHash`
//! mismatches** across every replayed momentum, plus exact manifest tip hashes, with wall-clock
//! timing honestly including `consensus.stop()` and `chain.stop()` (`fdatasync`).

#![forbid(unsafe_code)]

use std::collections::{BTreeMap, HashSet};
use std::fs::{self, File};
use std::io::{BufReader, Read};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{mpsc, Arc};
use std::thread;
use std::time::{Duration, Instant};

use zenon_chain::store::Genesis;
use zenon_chain::{Chain, InsertGuard};
use zenon_common::params::ProtocolParams;
use zenon_common::types::{AccountHeader, Hash};
use zenon_consensus::{Consensus, ConsensusImpl, ConsensusVerifier};
use zenon_genesis::{make_embedded_genesis_config_with_params, mock, new_genesis_with_params};
use zenon_nom::{
    deserialize_account_block, deserialize_momentum, DetailedMomentum, BLOCK_TYPE_CONTRACT_RECEIVE,
    BLOCK_TYPE_CONTRACT_SEND,
};
use zenon_store::{StoreConfig, VersionedStore};
use zenon_vm::verifier::{
    max_momentum_content_with_params, momentum_static, momentum_static_with_preverified,
    momentum_timestamp_at, PreverifiedFlags, PreverifiedMomentum,
};
use zenon_vm::{new_supervisor_with_params, Supervisor};

const ARCHIVE_MAGIC: &[u8; 8] = b"ZNNA0001";
const EXPECTED_ALPHANET_TIP: &str =
    "c38cb76d72335bfeb88efc838fb753bb0b4a1327b3a7aefca4654e52361317e5";
const EXPECTED_DENSE_TIP: &str = "aed06d33ecda1589dfb8c411e0fdcb9c24a70fa2a72381a179a27fad33c46e31";

static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

struct ReplayTempDir(PathBuf);

impl ReplayTempDir {
    fn new(label: &str) -> Self {
        let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "zenon_v2_replay_{label}_{}_{seq}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("create replay temp dir");
        Self(dir)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for ReplayTempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SuiteFilter {
    All,
    Alphanet,
    Dense,
}

struct CliArgs {
    data_dir: PathBuf,
    only: SuiteFilter,
    threads: usize,
    repeats: usize,
    batch_override: Option<usize>,
}

fn parse_args() -> CliArgs {
    let args: Vec<String> = std::env::args().collect();
    let default_threads = thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(4);
    let mut cli = CliArgs {
        data_dir: PathBuf::from("test/.scratch/v1-baseline"),
        only: SuiteFilter::All,
        threads: default_threads,
        repeats: 1,
        batch_override: None,
    };

    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "--data-dir" => {
                i += 1;
                cli.data_dir = PathBuf::from(args.get(i).expect("--data-dir requires a path"));
            }
            "--only" => {
                i += 1;
                cli.only = match args
                    .get(i)
                    .expect("--only requires all|alphanet|dense")
                    .as_str()
                {
                    "all" => SuiteFilter::All,
                    "alphanet" => SuiteFilter::Alphanet,
                    "dense" => SuiteFilter::Dense,
                    other => panic!("unknown --only value: {other} (expected all|alphanet|dense)"),
                };
            }
            "--threads" => {
                i += 1;
                let n: usize = args
                    .get(i)
                    .expect("--threads requires a positive integer")
                    .parse()
                    .expect("invalid --threads integer");
                cli.threads = n.max(1);
            }
            "--repeats" => {
                i += 1;
                let n: usize = args
                    .get(i)
                    .expect("--repeats requires a positive integer")
                    .parse()
                    .expect("invalid --repeats integer");
                cli.repeats = n.max(1);
            }
            "--batch" => {
                i += 1;
                let n: usize = args
                    .get(i)
                    .expect("--batch requires a positive integer")
                    .parse()
                    .expect("invalid --batch integer");
                cli.batch_override = Some(n.max(1));
            }
            "--help" | "-h" => {
                println!(
                    "Usage: headless_replay [--data-dir <dir>] [--only all|alphanet|dense] \
                     [--threads <N>] [--repeats <N>] [--batch <N>]"
                );
                std::process::exit(0);
            }
            other => panic!("unknown argument: {other}"),
        }
        i += 1;
    }
    cli
}

fn read_u64_le<R: Read>(r: &mut R) -> u64 {
    let mut b = [0u8; 8];
    r.read_exact(&mut b).expect("read u64");
    u64::from_le_bytes(b)
}

fn read_u32_le<R: Read>(r: &mut R) -> u32 {
    let mut b = [0u8; 4];
    r.read_exact(&mut b).expect("read u32");
    u32::from_le_bytes(b)
}

struct LoadedArchive {
    items: Vec<DetailedMomentum>,
    start_height: u64,
    end_height: u64,
    total_blocks: u64,
    load_elapsed: Duration,
}

fn load_archive(path: &Path) -> LoadedArchive {
    let t0 = Instant::now();
    let f = File::open(path).unwrap_or_else(|e| panic!("open {}: {e}", path.display()));
    let mut r = BufReader::with_capacity(4 * 1024 * 1024, f);
    let mut magic = [0u8; 8];
    r.read_exact(&mut magic).expect("read magic");
    assert_eq!(
        &magic,
        ARCHIVE_MAGIC,
        "invalid archive magic in {}",
        path.display()
    );
    let start_height = read_u64_le(&mut r);
    let end_height = read_u64_le(&mut r);
    let momentum_count = read_u64_le(&mut r) as usize;
    let total_blocks = read_u64_le(&mut r);

    let mut items = Vec::with_capacity(momentum_count);
    let mut buf = Vec::with_capacity(4096);
    let mut decoded_blocks: u64 = 0;

    for idx in 0..momentum_count {
        let mlen = read_u32_le(&mut r) as usize;
        buf.resize(mlen, 0);
        r.read_exact(&mut buf).expect("read momentum proto");
        let momentum = deserialize_momentum(&buf)
            .unwrap_or_else(|e| panic!("decode momentum #{idx} in {}: {e}", path.display()));

        let nblocks = read_u32_le(&mut r) as usize;
        let mut account_blocks = Vec::with_capacity(nblocks);
        for bidx in 0..nblocks {
            let blen = read_u32_le(&mut r) as usize;
            buf.resize(blen, 0);
            r.read_exact(&mut buf).expect("read account block proto");
            let block = deserialize_account_block(&buf).unwrap_or_else(|e| {
                panic!(
                    "decode account block #{bidx} in momentum #{idx} of {}: {e}",
                    path.display()
                )
            });
            account_blocks.push(block);
        }
        decoded_blocks += nblocks as u64;
        items.push(DetailedMomentum {
            momentum,
            account_blocks,
        });
    }

    assert_eq!(
        decoded_blocks,
        total_blocks,
        "archive block count mismatch in {}",
        path.display()
    );

    LoadedArchive {
        items,
        start_height,
        end_height,
        total_blocks,
        load_elapsed: t0.elapsed(),
    }
}

/// Validates prefetched block body commitments matching `ChainBridgeImpl::insert_momentum`
/// while consulting optional Stage-2 [`PreverifiedFlags`].
fn verify_prefetched_block_hashes(
    detailed: &DetailedMomentum,
    block_flags: Option<&[PreverifiedFlags]>,
    renewal_start: u64,
) -> Result<(), String> {
    let contract_receive_rules = detailed.momentum.height >= renewal_start;
    let mut historical_descendants: HashSet<AccountHeader> = HashSet::new();

    for (idx, block) in detailed.account_blocks.iter().enumerate() {
        if block.block_type == BLOCK_TYPE_CONTRACT_SEND {
            continue;
        }
        if block.hash.is_zero() {
            return Err(format!(
                "h={} blk[{idx}] {}: missing hash",
                detailed.momentum.height, block.address
            ));
        }
        let hash_ok = block_flags
            .and_then(|fs| fs.get(idx))
            .and_then(|f| f.hash_result())
            .unwrap_or_else(|| block.compute_hash() == block.hash);
        if !hash_ok {
            return Err(format!(
                "h={} blk[{idx}] {}: invalid hash (expected={}, computed={})",
                detailed.momentum.height,
                block.address,
                block.hash,
                block.compute_hash()
            ));
        }
        if !contract_receive_rules
            && block.block_type == BLOCK_TYPE_CONTRACT_RECEIVE
            && !block.descendant_blocks.is_empty()
        {
            for d in &block.descendant_blocks.0 {
                if d.block_type == BLOCK_TYPE_CONTRACT_SEND && d.address == block.address {
                    historical_descendants.insert(d.header());
                }
            }
        }
    }

    for (idx, block) in detailed.account_blocks.iter().enumerate() {
        if block.block_type != BLOCK_TYPE_CONTRACT_SEND {
            continue;
        }
        if block.hash.is_zero() {
            return Err(format!(
                "h={} contract-send blk[{idx}] {}: missing hash",
                detailed.momentum.height, block.address
            ));
        }
        if !contract_receive_rules && historical_descendants.contains(&block.header()) {
            continue;
        }
        let hash_ok = block_flags
            .and_then(|fs| fs.get(idx))
            .and_then(|f| f.hash_result())
            .unwrap_or_else(|| block.compute_hash() == block.hash);
        if !hash_ok {
            return Err(format!(
                "h={} contract-send blk[{idx}] {}: invalid hash (expected={}, computed={})",
                detailed.momentum.height,
                block.address,
                block.hash,
                block.compute_hash()
            ));
        }
    }
    Ok(())
}

/// Applies and commits one momentum through the full consensus + VM + storage path, asserting
/// zero `Momentum.Hash` and zero `Momentum.ChangesHash` divergence at every height.
#[allow(clippy::too_many_arguments)]
fn apply_and_commit_serial(
    label: &str,
    chain: &Chain,
    consensus: &dyn ConsensusVerifier,
    supervisor: &Supervisor,
    insert: &InsertGuard<'_>,
    detailed: &mut DetailedMomentum,
    hash_mismatches: &mut u64,
    changes_hash_mismatches: &mut u64,
) {
    let expected_height = detailed.momentum.height;
    let expected_hash = detailed.momentum.hash;
    let expected_changes_hash = detailed.momentum.changes_hash;

    let frontier_store = chain.get_frontier_momentum_store().unwrap_or_else(|| {
        panic!("[{label}] h={expected_height}: frontier momentum store missing")
    });
    let max_content = max_momentum_content_with_params(&frontier_store, supervisor.params())
        .unwrap_or_else(|e| panic!("[{label}] h={expected_height}: max_momentum_content: {e}"));
    assert!(
        (detailed.account_blocks.len() as u64) <= max_content,
        "[{label}] h={expected_height}: block count {} exceeds max_content {max_content}",
        detailed.account_blocks.len()
    );

    detailed.momentum.ensure_cache();
    momentum_static(Some(&detailed.momentum))
        .unwrap_or_else(|e| panic!("[{label}] h={expected_height}: momentum_static: {e}"));

    momentum_timestamp_at(
        &detailed.momentum,
        &frontier_store,
        supervisor.params().clock.now(),
    )
    .unwrap_or_else(|e| panic!("[{label}] h={expected_height}: momentum_timestamp_at: {e}"));

    let producer_ok = consensus
        .verify_momentum_producer(&detailed.momentum)
        .unwrap_or_else(|e| panic!("[{label}] h={expected_height}: verify_momentum_producer: {e}"));
    assert!(
        producer_ok,
        "[{label}] h={expected_height}: producer {} not elected",
        detailed.momentum.producer()
    );

    verify_prefetched_block_hashes(
        detailed,
        None,
        supervisor
            .params()
            .community_spork_address_renewal_start_height,
    )
    .unwrap_or_else(|e| panic!("[{label}] {e}"));

    for (idx, block) in detailed.account_blocks.iter_mut().enumerate() {
        if block.block_type == BLOCK_TYPE_CONTRACT_SEND {
            continue;
        }
        let tx = supervisor
            .apply_block_in_momentum(block, expected_height)
            .unwrap_or_else(|e| {
                panic!(
                    "[{label}] h={expected_height} blk[{idx}] {} h_blk={} hash={}: apply_block_in_momentum failed: {e}",
                    block.address, block.height, block.hash
                )
            });
        chain
            .force_add_account_block_transaction(insert, tx)
            .unwrap_or_else(|e| {
                panic!(
                    "[{label}] h={expected_height} blk[{idx}] {}: force_add_account_block_transaction failed: {e}",
                    block.address
                )
            });
    }

    let mom_tx = supervisor.apply_momentum(detailed).unwrap_or_else(|e| {
        panic!(
            "[{label}] h={expected_height} expected_hash={expected_hash} expected_changes={expected_changes_hash}: \
             apply_momentum failed: {e}"
        )
    });

    verify_and_commit_momentum_tx(
        label,
        chain,
        insert,
        mom_tx,
        expected_height,
        expected_hash,
        expected_changes_hash,
        hash_mismatches,
        changes_hash_mismatches,
    );
}

/// Zero-clone pipelined variant consulting Stage-2 [`PreverifiedMomentum`] bits directly.
#[allow(clippy::too_many_arguments)]
fn apply_and_commit_preverified(
    label: &str,
    chain: &Chain,
    consensus: &dyn ConsensusVerifier,
    supervisor: &Supervisor,
    insert: &InsertGuard<'_>,
    pv: &mut PreverifiedMomentum,
    hash_mismatches: &mut u64,
    changes_hash_mismatches: &mut u64,
) {
    let expected_height = pv.detailed.momentum.height;
    let expected_hash = pv.detailed.momentum.hash;
    let expected_changes_hash = pv.detailed.momentum.changes_hash;

    let frontier_store = chain.get_frontier_momentum_store().unwrap_or_else(|| {
        panic!("[{label}] h={expected_height}: frontier momentum store missing")
    });
    let max_content = max_momentum_content_with_params(&frontier_store, supervisor.params())
        .unwrap_or_else(|e| panic!("[{label}] h={expected_height}: max_momentum_content: {e}"));
    assert!(
        (pv.detailed.account_blocks.len() as u64) <= max_content,
        "[{label}] h={expected_height}: block count {} exceeds max_content {max_content}",
        pv.detailed.account_blocks.len()
    );

    momentum_static_with_preverified(Some(&pv.detailed.momentum), Some(pv)).unwrap_or_else(|e| {
        panic!("[{label}] h={expected_height}: momentum_static_with_preverified: {e}")
    });

    momentum_timestamp_at(
        &pv.detailed.momentum,
        &frontier_store,
        supervisor.params().clock.now(),
    )
    .unwrap_or_else(|e| panic!("[{label}] h={expected_height}: momentum_timestamp_at: {e}"));

    let producer_ok = consensus
        .verify_momentum_producer(&pv.detailed.momentum)
        .unwrap_or_else(|e| panic!("[{label}] h={expected_height}: verify_momentum_producer: {e}"));
    assert!(
        producer_ok,
        "[{label}] h={expected_height}: producer {} not elected",
        pv.detailed.momentum.producer()
    );

    verify_prefetched_block_hashes(
        &pv.detailed,
        Some(&pv.block_flags),
        supervisor
            .params()
            .community_spork_address_renewal_start_height,
    )
    .unwrap_or_else(|e| panic!("[{label}] {e}"));

    for (idx, block) in pv.detailed.account_blocks.iter_mut().enumerate() {
        if block.block_type == BLOCK_TYPE_CONTRACT_SEND {
            continue;
        }
        let flags = pv.block_flags.get(idx).copied();
        let tx = supervisor
            .apply_block_in_momentum_with_preverified(block, expected_height, flags)
            .unwrap_or_else(|e| {
                panic!(
                    "[{label}] h={expected_height} blk[{idx}] {} h_blk={} hash={}: apply_block_in_momentum_with_preverified failed: {e}",
                    block.address, block.height, block.hash
                )
            });
        chain
            .force_add_account_block_transaction(insert, tx)
            .unwrap_or_else(|e| {
                panic!(
                    "[{label}] h={expected_height} blk[{idx}] {}: force_add_account_block_transaction failed: {e}",
                    block.address
                )
            });
    }

    let mom_tx = supervisor
        .apply_momentum_with_preverified(pv)
        .unwrap_or_else(|e| {
            panic!(
                "[{label}] h={expected_height} expected_hash={expected_hash} expected_changes={expected_changes_hash}: \
                 apply_momentum_with_preverified failed: {e}"
            )
        });

    verify_and_commit_momentum_tx(
        label,
        chain,
        insert,
        mom_tx,
        expected_height,
        expected_hash,
        expected_changes_hash,
        hash_mismatches,
        changes_hash_mismatches,
    );
}

#[allow(clippy::too_many_arguments)]
fn verify_and_commit_momentum_tx(
    label: &str,
    chain: &Chain,
    insert: &InsertGuard<'_>,
    mom_tx: zenon_nom::MomentumTransaction,
    expected_height: u64,
    expected_hash: Hash,
    expected_changes_hash: Hash,
    hash_mismatches: &mut u64,
    changes_hash_mismatches: &mut u64,
) {
    if mom_tx.momentum.hash != expected_hash {
        *hash_mismatches += 1;
        panic!(
            "[{label}] CONSENSUS HASH MISMATCH at h={expected_height}: expected={} actual={}",
            expected_hash, mom_tx.momentum.hash
        );
    }
    if mom_tx.momentum.changes_hash != expected_changes_hash {
        *changes_hash_mismatches += 1;
        panic!(
            "[{label}] CONSENSUS CHANGES_HASH MISMATCH at h={expected_height}: expected={} actual={}",
            expected_changes_hash, mom_tx.momentum.changes_hash
        );
    }

    chain
        .add_momentum_transaction(insert, mom_tx)
        .unwrap_or_else(|e| {
            panic!("[{label}] h={expected_height}: add_momentum_transaction failed: {e}")
        });
}

struct RunMetrics {
    total: Duration,
    replay_only: Duration,
    stop_flush: Duration,
    seg1: Option<(u64, u64, Duration)>,
    seg2: Option<(u64, u64, Duration)>,
    moms: u64,
    blocks: u64,
    tip_hash: Hash,
    hash_mismatches: u64,
    changes_hash_mismatches: u64,
}

#[allow(clippy::too_many_arguments)]
fn run_once(
    label: &str,
    archive: &LoadedArchive,
    genesis: Arc<dyn Genesis>,
    params: Arc<ProtocolParams>,
    expected_tip_hex: &str,
    split_height: u64,
    threads: usize,
    batch_override: Option<usize>,
) -> RunMetrics {
    assert_eq!(archive.items[0].momentum.height, 1);
    assert_eq!(
        archive.items[0].momentum.hash,
        genesis.get_genesis_momentum().hash,
        "[{label}] height-1 genesis hash mismatch"
    );

    let tmp = ReplayTempDir::new(label);
    let mut cfg = StoreConfig::default();
    if let Some(batch) = batch_override {
        cfg.flush_policy.max_count = batch;
    }

    let nom_dir = tmp.path().join("nom");
    let store = VersionedStore::open_redb(&nom_dir, cfg).expect("open redb store");
    let chain = Chain::with_params(
        store,
        nom_dir.display().to_string(),
        true,
        Some(Arc::clone(&genesis)),
        Arc::clone(&params),
    );
    let consensus_impl =
        ConsensusImpl::from_chain_with_params(Arc::clone(&chain), Arc::clone(&params), false);
    let consensus: Arc<dyn Consensus> = Arc::clone(&consensus_impl) as Arc<dyn Consensus>;
    let consensus_verifier: Arc<dyn ConsensusVerifier> =
        Arc::clone(&consensus_impl) as Arc<dyn ConsensusVerifier>;
    let supervisor = new_supervisor_with_params(
        Some(Arc::clone(&chain)),
        Some(Arc::clone(&consensus)),
        Arc::clone(&params),
    );

    chain.init().expect("chain init");
    consensus.init().expect("consensus init");
    chain.start().expect("chain start");
    consensus.start().expect("consensus start");

    let to_replay = &archive.items[1..];
    let total_moms = to_replay.len() as u64;
    let total_blocks: u64 = to_replay
        .iter()
        .map(|dm| dm.account_blocks.len() as u64)
        .sum();

    let mut hash_mismatches = 0u64;
    let mut changes_hash_mismatches = 0u64;
    let mut t_split: Option<Instant> = None;
    let mut split_moms = 0u64;
    let mut split_blocks = 0u64;
    let mut done_moms = 0u64;
    let mut done_blocks = 0u64;

    let t_start = Instant::now();

    if threads <= 1 {
        let insert = chain.acquire_insert("headless_replay_serial");
        for dm in to_replay {
            let mut copy = dm.clone();
            apply_and_commit_serial(
                label,
                &chain,
                &*consensus_verifier,
                &supervisor,
                &insert,
                &mut copy,
                &mut hash_mismatches,
                &mut changes_hash_mismatches,
            );
            done_moms += 1;
            done_blocks += dm.account_blocks.len() as u64;
            if split_height > 0 && t_split.is_none() && dm.momentum.height >= split_height {
                t_split = Some(Instant::now());
                split_moms = done_moms;
                split_blocks = done_blocks;
            }
        }
        insert.unlock();
    } else {
        // Pipelined Stage-2 parallel pre-verification -> Stage-4 serial VM execution ->
        // Stage-5 background redb/HeightLog batch flusher.
        let worker_count = threads.saturating_sub(1).max(1);
        let chunk_size = (to_replay.len() / (worker_count * 4)).clamp(4, 64);
        let num_chunks = to_replay.len().div_ceil(chunk_size);
        let next_chunk = AtomicUsize::new(0);
        let (tx, rx) = mpsc::sync_channel::<(usize, Vec<PreverifiedMomentum>)>(worker_count * 2);

        thread::scope(|scope| {
            for _ in 0..worker_count {
                let tx_w = tx.clone();
                let next_ref = &next_chunk;
                scope.spawn(move || loop {
                    let c = next_ref.fetch_add(1, Ordering::Relaxed);
                    if c >= num_chunks {
                        break;
                    }
                    let start = c * chunk_size;
                    let end = (start + chunk_size).min(to_replay.len());
                    let mut out = Vec::with_capacity(end - start);
                    for dm in &to_replay[start..end] {
                        let mut owned = dm.clone();
                        owned.momentum.ensure_cache();
                        out.push(PreverifiedMomentum::preverify(owned));
                    }
                    if tx_w.send((c, out)).is_err() {
                        break;
                    }
                });
            }
            drop(tx);

            let insert = chain.acquire_insert("headless_replay_pipelined");
            let mut reorder: BTreeMap<usize, Vec<PreverifiedMomentum>> = BTreeMap::new();
            let mut expected_chunk = 0usize;

            while expected_chunk < num_chunks {
                let batch = if let Some(b) = reorder.remove(&expected_chunk) {
                    b
                } else {
                    let (cid, b) = rx.recv().expect("preverify worker channel closed early");
                    if cid == expected_chunk {
                        b
                    } else {
                        reorder.insert(cid, b);
                        continue;
                    }
                };
                expected_chunk += 1;

                for mut pv in batch {
                    let blk_count = pv.detailed.account_blocks.len() as u64;
                    let h = pv.detailed.momentum.height;
                    apply_and_commit_preverified(
                        label,
                        &chain,
                        &*consensus_verifier,
                        &supervisor,
                        &insert,
                        &mut pv,
                        &mut hash_mismatches,
                        &mut changes_hash_mismatches,
                    );
                    done_moms += 1;
                    done_blocks += blk_count;
                    if split_height > 0 && t_split.is_none() && h >= split_height {
                        t_split = Some(Instant::now());
                        split_moms = done_moms;
                        split_blocks = done_blocks;
                    }
                }
            }
            insert.unlock();
        });
    }

    let t_replay_done = Instant::now();

    let frontier = chain
        .get_frontier_momentum_store()
        .expect("frontier store before stop")
        .get_frontier_momentum()
        .expect("read frontier")
        .expect("frontier momentum present");

    // Stop consensus + chain INSIDE the timed region so all Stage-5 redb/HeightLog fdatasyncs
    // are honestly counted in total replay time.
    consensus.stop().expect("consensus stop");
    chain.stop().expect("chain stop");
    let t_total_done = Instant::now();

    let expected_tip: Hash = expected_tip_hex.parse().expect("valid expected tip hex");
    assert_eq!(
        frontier.height, archive.end_height,
        "[{label}] final frontier height mismatch"
    );
    assert_eq!(
        frontier.hash, expected_tip,
        "[{label}] final tip hash mismatch"
    );
    assert_eq!(
        archive.items.last().unwrap().momentum.hash,
        expected_tip,
        "[{label}] archive last momentum hash differs from manifest tip"
    );
    assert_eq!(done_moms, total_moms);
    assert_eq!(done_blocks, total_blocks);
    assert_eq!(hash_mismatches, 0);
    assert_eq!(changes_hash_mismatches, 0);

    let total = t_total_done.duration_since(t_start);
    let replay_only = t_replay_done.duration_since(t_start);
    let stop_flush = t_total_done.duration_since(t_replay_done);

    let (seg1, seg2) = if let Some(ts) = t_split {
        let d1 = ts.duration_since(t_start);
        let d2 = total.saturating_sub(d1);
        (
            Some((split_moms, split_blocks, d1)),
            Some((done_moms - split_moms, done_blocks - split_blocks, d2)),
        )
    } else {
        (None, None)
    };

    RunMetrics {
        total,
        replay_only,
        stop_flush,
        seg1,
        seg2,
        moms: done_moms,
        blocks: done_blocks,
        tip_hash: frontier.hash,
        hash_mismatches,
        changes_hash_mismatches,
    }
}

fn run_suite(
    label: &str,
    archive_path: &Path,
    genesis: Arc<dyn Genesis>,
    params: Arc<ProtocolParams>,
    expected_tip_hex: &str,
    split_height: u64,
    cli: &CliArgs,
) {
    let archive = load_archive(archive_path);
    println!(
        "LOADED   {label:<12} path={} heights={}..={} moms={} blocks={} load={:.3}s",
        archive_path.display(),
        archive.start_height,
        archive.end_height,
        archive.items.len() - 1,
        archive.total_blocks,
        archive.load_elapsed.as_secs_f64()
    );

    let mut totals: Vec<Duration> = Vec::with_capacity(cli.repeats);
    let mut seg1_rates: Vec<f64> = Vec::with_capacity(cli.repeats);
    let mut seg2_rates: Vec<f64> = Vec::with_capacity(cli.repeats);
    let mut last_tip = Hash::ZERO;
    let mut moms = 0u64;
    let mut blocks = 0u64;

    for run_idx in 1..=cli.repeats {
        let m = run_once(
            label,
            &archive,
            Arc::clone(&genesis),
            Arc::clone(&params),
            expected_tip_hex,
            split_height,
            cli.threads,
            cli.batch_override,
        );
        let rate = m.moms as f64 / m.total.as_secs_f64();
        let us_per_mom = (m.total.as_secs_f64() * 1e6) / m.moms as f64;
        let blk_per_sec = m.blocks as f64 / m.total.as_secs_f64();
        println!(
            "V2_REPLAY {label:<12} run={run_idx}/{} threads={} heights={}..={} moms={} blocks={} \
             total={:.3}s (exec={:.3}s stop_flush={:.1}ms) rate={:.1} mom/s latency={:.1} us/mom \
             blk_rate={:.1} blk/s hash_diffs={} changes_diffs={} tip={}",
            cli.repeats,
            cli.threads,
            archive.start_height + 1,
            archive.end_height,
            m.moms,
            m.blocks,
            m.total.as_secs_f64(),
            m.replay_only.as_secs_f64(),
            m.stop_flush.as_secs_f64() * 1e3,
            rate,
            us_per_mom,
            blk_per_sec,
            m.hash_mismatches,
            m.changes_hash_mismatches,
            m.tip_hash,
        );
        if let (Some((m1, b1, d1)), Some((m2, b2, d2))) = (m.seg1, m.seg2) {
            let r1 = m1 as f64 / d1.as_secs_f64();
            let r2 = m2 as f64 / d2.as_secs_f64();
            println!(
                "  SEG1   {label:<12} heights=2..={} moms={m1} blocks={b1} elapsed={:.3}s rate={r1:.1} mom/s latency={:.1} us/mom",
                split_height,
                d1.as_secs_f64(),
                (d1.as_secs_f64() * 1e6) / m1 as f64
            );
            println!(
                "  SEG2   {label:<12} heights={}..={} moms={m2} blocks={b2} elapsed={:.3}s rate={r2:.1} mom/s latency={:.1} us/mom (incl stop_flush)",
                split_height + 1,
                archive.end_height,
                d2.as_secs_f64(),
                (d2.as_secs_f64() * 1e6) / m2 as f64
            );
            seg1_rates.push(r1);
            seg2_rates.push(r2);
        }
        totals.push(m.total);
        last_tip = m.tip_hash;
        moms = m.moms;
        blocks = m.blocks;
    }

    if cli.repeats > 1 {
        totals.sort();
        let med = totals[totals.len() / 2];
        let med_rate = moms as f64 / med.as_secs_f64();
        let med_us = (med.as_secs_f64() * 1e6) / moms as f64;
        let med_blk = blocks as f64 / med.as_secs_f64();
        println!(
            "MEDIAN   {label:<12} runs={} threads={} total={:.3}s rate={med_rate:.1} mom/s \
             latency={med_us:.1} us/mom blk_rate={med_blk:.1} blk/s tip={last_tip}",
            cli.repeats,
            cli.threads,
            med.as_secs_f64()
        );
        if !seg1_rates.is_empty() {
            seg1_rates.sort_by(|a, b| a.total_cmp(b));
            seg2_rates.sort_by(|a, b| a.total_cmp(b));
            println!(
                "  MEDIAN_SEGS {label:<12} seg1={:.1} mom/s seg2={:.1} mom/s",
                seg1_rates[seg1_rates.len() / 2],
                seg2_rates[seg2_rates.len() / 2]
            );
        }
    }
}

fn main() {
    let cli = parse_args();

    if matches!(cli.only, SuiteFilter::All | SuiteFilter::Dense) {
        let mock_params = Arc::new(
            ProtocolParams::default().with_spork_address(mock::EMBEDDED_GENESIS.spork_address),
        );
        let mock_gen = new_genesis_with_params(&mock::EMBEDDED_GENESIS, Arc::clone(&mock_params));
        run_suite(
            "tier2b_dense",
            &cli.data_dir.join("dense_stress_archive.bin"),
            mock_gen,
            mock_params,
            EXPECTED_DENSE_TIP,
            0,
            &cli,
        );
    }

    if matches!(cli.only, SuiteFilter::All | SuiteFilter::Alphanet) {
        let base_params = Arc::new(ProtocolParams::default());
        let alpha_gen = make_embedded_genesis_config_with_params(Arc::clone(&base_params))
            .expect("embedded genesis");
        let alpha_params =
            Arc::new(ProtocolParams::default().with_spork_address(alpha_gen.get_spork_address()));
        run_suite(
            "tier2a_alpha",
            &cli.data_dir.join("alphanet_archive.bin"),
            alpha_gen,
            alpha_params,
            EXPECTED_ALPHANET_TIP,
            10_001,
            &cli,
        );
    }
}
