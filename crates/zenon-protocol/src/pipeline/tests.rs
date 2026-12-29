//! Comprehensive unit & integration tests for the v2 multi-core sync pipeline
//! (Stages 1–5 + Stage 4b, C1 MVCC prefetch coherence, C3 anti-poisoning, PR #350 length guard,
//! non-blocking `DeferSync`, `8x` miss budget, and `VmRunPanic` non-quarantine).

use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use zenon_chain::{Chain, Genesis, MomentumEventListener};
use zenon_common::math::WireInt;
use zenon_common::params::ProtocolParams;
use zenon_common::time::MockClock;
use zenon_common::types::{AccountHeader, Hash, HashHeight, ZNN_TOKEN_STANDARD};
use zenon_genesis::mock::{embedded_genesis, USER1, USER2};
use zenon_genesis::new_genesis_with_params;
use zenon_nom::{
    AccountBlock, DetailedMomentum, Momentum, MomentumContent, MomentumTransaction,
    BLOCK_TYPE_USER_SEND,
};
use zenon_store::{
    is_write_once_key, CacheLookup, MomentumCommitInput, Patch, StoreConfig, VersionedStore,
};
use zenon_vm::verifier::VerifierError;
use zenon_vm::VmError;

use crate::attribution::decided_by_hash;
use crate::clock::SteppedClock;
use crate::error::ProtocolError;
use crate::pipeline::{
    classify_stage4b_mismatch, collect_prefetch_keys, prefetch, preverify_momentum_cached,
    BodyAssemblyRing, ChangesHashKind, ChangesHashTask, ChangesHashVerdict, DeferSyncSchedule,
    FetchedMomentum, PeerScoreTable, PipelineConfig, PipelineControl, PrefetchPool, PreverifyPool,
    Stage4ItemOutcome, Stage4bBatchTracker, VerifyingKeyCache, WindowedFetcherCoordinator,
    BODY_RING_SLOTS, HEADER_WINDOW_COUNT, HEADER_WINDOW_SIZE,
};
use crate::request_budget::{
    MAX_PACE_WAIT, REQUEST_LOOKUP_BURST, REQUEST_LOOKUP_MAX_DEBT, REQUEST_LOOKUP_RATE,
    REQUEST_MISS_COST, REQUEST_REPLY_BYTE_BURST, REQUEST_REPLY_BYTE_MAX_DEBT,
    REQUEST_REPLY_BYTE_RATE,
};
use crate::sidechain_rejection::{
    account_block_failure, is_uncommitted_body_error, validation_failure, RejectedCandidates,
};

struct TempDirGuard(PathBuf);

impl TempDirGuard {
    fn new(tag: &str) -> Self {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let id = SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "zenon-proto-pipe-{tag}-{}-{id}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create temp dir");
        Self(dir)
    }
}

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn make_signed_momentum(height: u64, prev: Hash) -> Momentum {
    let mut m = Momentum {
        version: 1,
        chain_identifier: 1,
        height,
        previous_hash: prev,
        timestamp_unix: 1_700_000_000 + height * 10,
        ..Default::default()
    };
    m.hash = m.compute_hash();
    m.signature = USER1.sign(m.hash.bytes()).to_vec();
    m.public_key = USER1.public.to_vec();
    m
}

fn make_signed_user_block(height: u64) -> AccountBlock {
    let mut ab = AccountBlock {
        version: 1,
        chain_identifier: 1,
        block_type: BLOCK_TYPE_USER_SEND,
        address: USER1.address,
        to_address: USER2.address,
        height,
        token_standard: ZNN_TOKEN_STANDARD,
        amount: WireInt::from_u64(10),
        ..Default::default()
    };
    ab.hash = ab.compute_hash();
    ab.signature = USER1.sign(ab.hash.bytes()).to_vec();
    ab.public_key = USER1.public.to_vec();
    ab
}

/// A signed momentum that lists `blocks`, with the blocks.
fn make_signed_detailed(height: u64, blocks: Vec<AccountBlock>) -> DetailedMomentum {
    let mut m = make_signed_momentum(height, Hash::ZERO);
    m.content = MomentumContent(blocks.iter().map(AccountBlock::header).collect());
    m.hash = m.compute_hash();
    m.signature = USER1.sign(m.hash.bytes()).to_vec();
    DetailedMomentum::new(m, blocks)
}

fn test_chain_with_momentums(target_height: u64) -> (TempDirGuard, Arc<Chain>) {
    let dir = TempDirGuard::new("chain");
    let genesis_cfg = embedded_genesis();
    let clock = Arc::new(MockClock::from_unix(
        (genesis_cfg.genesis_timestamp_sec + 10_000) as i64,
    ));
    let params = Arc::new(
        ProtocolParams::default()
            .with_clock(clock)
            .with_spork_address(genesis_cfg.spork_address),
    );
    let genesis = new_genesis_with_params(genesis_cfg, Arc::clone(&params));
    let chain = Chain::with_params(
        VersionedStore::open_mem(&dir.0, StoreConfig::default()).expect("open_mem"),
        "mem",
        false,
        Some(genesis),
        Arc::clone(&params),
    );
    chain.init().expect("chain init");
    chain.start().expect("chain start");

    for h in 2..=target_height {
        let frontier = chain
            .get_frontier_momentum_store()
            .unwrap()
            .get_frontier_momentum()
            .unwrap()
            .unwrap();
        let mut m = Momentum {
            version: 1,
            chain_identifier: chain.chain_identifier(),
            previous_hash: frontier.hash,
            height: h,
            timestamp_unix: frontier.timestamp_unix + 10,
            ..Default::default()
        };
        m.hash = m.compute_hash();
        m.signature = USER1.sign(m.hash.bytes()).to_vec();
        m.public_key = USER1.public.to_vec();
        let insert = chain.acquire_insert("pipeline test seed");
        chain
            .add_momentum_transaction(&insert, MomentumTransaction::new(m, Patch::new()))
            .expect("add_momentum_transaction");
        drop(insert);
    }
    (dir, chain)
}

// ---------------------------------------------------------------------------
// Stage 1: Windowed fetcher (4 x 512), 4,096-slot body ring, Notify, DeferSync
// ---------------------------------------------------------------------------

#[tokio::test(start_paused = true)]
async fn stage1_windowed_fetcher_and_4096_body_ring_out_of_order_assembly() {
    assert_eq!(HEADER_WINDOW_COUNT, 4);
    assert_eq!(HEADER_WINDOW_SIZE, 512);
    assert_eq!(BODY_RING_SLOTS, 4096);

    let coord = WindowedFetcherCoordinator::new(2);
    for i in 0..HEADER_WINDOW_COUNT {
        coord.scores.register(format!("peer-{i}"));
    }
    assert_eq!(coord.active_window_count(), 0);

    // Schedule all 4 concurrent windows of 512 headers each (2..=2049).
    let windows = coord.schedule_header_windows(5_000, |_| true);
    assert_eq!(windows.len(), HEADER_WINDOW_COUNT);
    for (i, w) in windows.iter().enumerate() {
        assert_eq!(w.start_height, 2 + (i as u64) * (HEADER_WINDOW_SIZE as u64));
        assert_eq!(w.count, HEADER_WINDOW_SIZE);
    }
    assert_eq!(coord.active_window_count(), HEADER_WINDOW_COUNT);
    assert!(coord.schedule_header_windows(5_000, |_| true).is_empty());

    // Deliver bodies out-of-order into the 4,096-slot ring: 4, 3, then 2.
    let m2 = make_signed_momentum(2, Hash::ZERO);
    let m3 = make_signed_momentum(3, m2.hash);
    let m4 = make_signed_momentum(4, m3.hash);

    assert!(coord.ring.insert(FetchedMomentum {
        source_peer: "peer-0".into(),
        detailed: DetailedMomentum::new(m4.clone(), Vec::new()),
    }));
    assert!(
        coord.ring.drain_contiguous(16).is_empty(),
        "gap at height 2 blocks drain"
    );

    assert!(coord.ring.insert(FetchedMomentum {
        source_peer: "peer-1".into(),
        detailed: DetailedMomentum::new(m3.clone(), Vec::new()),
    }));
    assert!(
        coord.ring.drain_contiguous(16).is_empty(),
        "gap at height 2 still blocks drain"
    );

    // Wake a waiting consumer via Notify when height 2 arrives.
    let ring = Arc::new(BodyAssemblyRing::new(2, 64));
    assert!(ring.insert(FetchedMomentum {
        source_peer: "p".into(),
        detailed: DetailedMomentum::new(m3.clone(), Vec::new()),
    }));
    let ring_c = Arc::clone(&ring);
    let waiter = tokio::spawn(async move { ring_c.wait_ready().await });
    tokio::task::yield_now().await;
    assert!(ring.insert(FetchedMomentum {
        source_peer: "p".into(),
        detailed: DetailedMomentum::new(m2.clone(), Vec::new()),
    }));
    tokio::time::timeout(Duration::from_secs(1), waiter)
        .await
        .expect("Notify did not wake consumer")
        .unwrap();
    let drained = ring.drain_contiguous(8);
    assert_eq!(drained.len(), 2);
    assert_eq!(drained[0].detailed.momentum.height, 2);
    assert_eq!(drained[1].detailed.momentum.height, 3);

    // Complete height 2 on coordinator and verify contiguous drain 2, 3, 4.
    assert!(coord.ring.insert(FetchedMomentum {
        source_peer: "peer-0".into(),
        detailed: DetailedMomentum::new(m2, Vec::new()),
    }));
    let batch = coord.ring.drain_contiguous(16);
    assert_eq!(batch.len(), 3);
    assert_eq!(
        batch
            .iter()
            .map(|b| b.detailed.momentum.height)
            .collect::<Vec<_>>(),
        vec![2, 3, 4]
    );

    // Peer scoring favors low-RTT, high-throughput peers.
    let scores = PeerScoreTable::new();
    scores.register("fast");
    scores.register("slow");
    scores.record_sample("fast", Duration::from_millis(5), 512);
    scores.record_sample("slow", Duration::from_millis(250), 64);
    let top = scores.top_peers(2, |_| true);
    assert_eq!(top, vec!["fast".to_string(), "slow".to_string()]);
}

#[tokio::test(start_paused = true)]
async fn stage1_non_blocking_defer_sync_parks_only_deferred_peer() {
    let clock = SteppedClock::new();
    let schedule = DeferSyncSchedule::new(clock.now_fn());
    let resume_at = clock.now() + Duration::from_secs(30);
    let ctrl = PipelineControl::DeferSync {
        peer: "peer-a".into(),
        resume_at,
        from_height: 42,
    };
    if let PipelineControl::DeferSync {
        peer,
        resume_at: at,
        from_height,
    } = ctrl
    {
        schedule.defer(&peer, at, from_height);
    }

    assert!(schedule.is_deferred("peer-a"));
    assert!(!schedule.is_deferred("peer-b"));
    assert_eq!(schedule.get("peer-a"), Some((resume_at, 42)));

    clock.advance(Duration::from_secs(30));
    assert!(!schedule.is_deferred("peer-a"));
    assert_eq!(schedule.get("peer-a"), None);
}

// ---------------------------------------------------------------------------
// Stage 2: Parallel pre-verify + VerifyingKeyCache + PR #350 length guard
// ---------------------------------------------------------------------------

#[test]
fn stage2_verifying_key_cache_positive_negative_and_pr350_length_guard() {
    let mut cache = VerifyingKeyCache::new(64);

    // Valid momentum signature: first call is a cache miss, account block hits cache.
    let dm1 = make_signed_detailed(2, vec![make_signed_user_block(1)]);
    let m1 = dm1.momentum.clone();
    let pv1 = preverify_momentum_cached(dm1, &mut cache);
    assert!(pv1.mom_hash_checked && pv1.mom_hash_valid);
    assert!(pv1.mom_sig_checked && pv1.mom_sig_valid);
    assert_eq!(pv1.block_flags[0].hash_result(), Some(true));
    assert_eq!(pv1.block_flags[0].ed25519_sig_result(), Some(true));
    assert_eq!(cache.misses(), 1);
    assert_eq!(cache.hits(), 1); // account block reused USER1's cached VerifyingKey!

    // PR #350: malformed pubkey lengths (0, 31, 33) and sig lengths (0, 63, 65) NEVER panic
    // and NEVER reject early — they record `mom_sig_valid == false` cleanly.
    for (pk_len, sig_len) in [(0, 64), (31, 64), (33, 64), (32, 0), (32, 63), (32, 65)] {
        let mut bad = m1.clone();
        bad.public_key = vec![0xab; pk_len];
        bad.signature = vec![0xcd; sig_len];
        let dm = DetailedMomentum::new(bad, Vec::new());
        let pv = preverify_momentum_cached(dm, &mut cache);
        assert!(
            !pv.mom_sig_valid,
            "pk_len={pk_len}, sig_len={sig_len} must record mom_sig_valid=false"
        );
    }

    // Invalid 32-byte curve point caches a negative entry so repeat lookups hit the LRU.
    let invalid_point = {
        let mut b = [0xffu8; 32];
        b[0] = 0x02;
        b
    };
    let before_neg = cache.negative_hits();
    assert!(!cache.verify(&invalid_point, &[0u8; 32], &[0u8; 64]));
    assert!(!cache.verify(&invalid_point, &[0u8; 32], &[0u8; 64]));
    assert!(
        cache.negative_hits() > before_neg,
        "invalid curve point must cache negative entry"
    );

    // Parallel PreverifyPool produces bit-identical flags to serial preverify_momentum_cached.
    let batch: Vec<(String, DetailedMomentum)> = (2..18u64)
        .map(|h| {
            let dm = make_signed_detailed(h, vec![make_signed_user_block(h)]);
            ("peer-0".to_string(), dm)
        })
        .collect();
    let mut pool = PreverifyPool::spawn(4, 256, 64);
    let par = pool.preverify_batch(batch.clone());
    assert_eq!(par.len(), batch.len());
    let mut serial_cache = VerifyingKeyCache::new(256);
    for ((_, dm), out) in batch.into_iter().zip(par) {
        let s = preverify_momentum_cached(dm, &mut serial_cache);
        assert_eq!(out.preverified.mom_hash_valid, s.mom_hash_valid);
        assert_eq!(out.preverified.mom_sig_valid, s.mom_sig_valid);
        assert_eq!(out.preverified.block_flags, s.block_flags);
    }
    pool.shutdown();
}

/// go-zenon-v1 `PreverifyDetailedMomentum`: a momentum that is refused whatever its blocks are
/// costs one signature check. Its blocks count as not checked, so that the import still finds
/// the same fault.
#[test]
fn stage2_blocks_of_a_momentum_that_is_refused_anyway_are_not_checked() {
    let genuine = make_signed_detailed(2, (1..=3).map(make_signed_user_block).collect());
    let altered = |alter: fn(&mut DetailedMomentum)| {
        let mut detailed = genuine.clone();
        alter(&mut detailed);
        detailed
    };
    let cases = [
        ("genuine", genuine.clone(), true),
        (
            "hash",
            altered(|d| d.momentum.hash = Hash::new(b"another")),
            false,
        ),
        (
            "signature",
            altered(|d| d.momentum.signature[0] ^= 0xff),
            false,
        ),
        (
            "no signature",
            altered(|d| d.momentum.signature.clear()),
            false,
        ),
        (
            "no public key",
            altered(|d| d.momentum.public_key.clear()),
            false,
        ),
        (
            "missing block",
            altered(|d| {
                d.account_blocks.pop();
            }),
            false,
        ),
        ("order", altered(|d| d.account_blocks.swap(0, 1)), false),
    ];
    for (name, detailed, checked) in cases {
        let blocks = detailed.account_blocks.len();
        let signed =
            !detailed.momentum.signature.is_empty() && !detailed.momentum.public_key.is_empty();
        let mut cache = VerifyingKeyCache::new(8);
        let pv = preverify_momentum_cached(detailed, &mut cache);

        let of_blocks = if checked { blocks as u64 } else { 0 };
        assert_eq!(
            cache.hits() + cache.misses(),
            u64::from(signed) + of_blocks,
            "{name}: signatures checked"
        );
        assert_eq!(pv.block_flags.len(), blocks, "{name}");
        let want = checked.then_some(true);
        for flags in &pv.block_flags {
            assert_eq!(flags.hash_result(), want, "{name}");
            assert_eq!(flags.ed25519_sig_result(), want, "{name}");
        }
    }
}

/// Carry-over: `preverify_batch` chunks submissions below the bounded channel capacity, so a
/// batch far larger than `work + out` capacity completes in input order instead of deadlocking.
#[test]
fn stage2_preverify_batch_chunks_large_batches_without_deadlock() {
    // 2 workers, queue_cap 4 -> both channels hold 4 items; 300 items >> 4 + 2 + 4 in flight.
    let batch: Vec<(String, DetailedMomentum)> = (2..302u64)
        .map(|h| {
            let m = make_signed_momentum(h, Hash::ZERO);
            (format!("peer-{h}"), DetailedMomentum::new(m, Vec::new()))
        })
        .collect();
    let expected_peers: Vec<String> = batch.iter().map(|(p, _)| p.clone()).collect();
    let (tx, rx) = std::sync::mpsc::channel();
    let worker = std::thread::spawn(move || {
        let mut pool = PreverifyPool::spawn(2, 64, 4);
        let out = pool.preverify_batch(batch);
        pool.shutdown();
        let _ = tx.send(out);
    });
    let out = rx
        .recv_timeout(Duration::from_secs(30))
        .expect("preverify_batch deadlocked on a batch larger than the channel capacity");
    worker.join().unwrap();
    assert_eq!(out.len(), expected_peers.len());
    for (i, (o, want)) in out.iter().zip(&expected_peers).enumerate() {
        assert_eq!(
            o.seq, i as u64,
            "results must come back in submission order"
        );
        assert_eq!(&o.source_peer, want);
        assert!(o.preverified.mom_hash_checked && o.preverified.mom_hash_valid);
    }
}

/// Carry-over: a panic inside a Stage-2 worker's checks is contained to that momentum (emitted
/// unchecked so Stage 4 re-verifies it), the worker survives, and ordered reassembly completes.
#[test]
fn stage2_worker_panic_is_contained_and_batch_completes_in_order() {
    let poison_height = 7u64;
    let checks: crate::pipeline::preverify_stage::PreverifyCheckFn = Arc::new(
        move |dm: &DetailedMomentum, cache: &mut VerifyingKeyCache| {
            assert!(
                dm.momentum.height != poison_height,
                "injected Stage-2 panic at height {poison_height}"
            );
            crate::pipeline::preverify_stage::preverify_checks_cached(dm, cache)
        },
    );
    let batch: Vec<(String, DetailedMomentum)> = (2..40u64)
        .map(|h| {
            let dm = make_signed_detailed(h, vec![make_signed_user_block(h)]);
            ("peer-0".to_string(), dm)
        })
        .collect();
    let (tx, rx) = std::sync::mpsc::channel();
    let worker = std::thread::spawn(move || {
        // A single worker thread proves the same worker keeps serving after the panic.
        let mut pool = PreverifyPool::spawn_with_checks(1, 64, 4, checks);
        let out = pool.preverify_batch(batch);
        pool.shutdown();
        let _ = tx.send(out);
    });
    let out = rx
        .recv_timeout(Duration::from_secs(30))
        .expect("preverify_batch hung after a Stage-2 worker panic");
    worker.join().expect("pool owner thread must not panic");
    assert_eq!(out.len(), 38);
    for (i, o) in out.iter().enumerate() {
        let height = o.preverified.detailed.momentum.height;
        assert_eq!(height, 2 + i as u64, "order preserved");
        if height == poison_height {
            assert_eq!(o.preverified.momentum_hash_result(), None);
            assert_eq!(o.preverified.momentum_sig_result(), None);
            assert_eq!(o.preverified.block_flags.len(), 1);
            assert_eq!(o.preverified.block_flags[0].hash_result(), None);
            assert_eq!(o.preverified.block_flags[0].ed25519_sig_result(), None);
        } else {
            assert_eq!(o.preverified.momentum_hash_result(), Some(true));
            assert_eq!(o.preverified.momentum_sig_result(), Some(true));
        }
    }
}

// ---------------------------------------------------------------------------
// Stage 3: MVCC snapshot prefetch + C1 HotStateCache snap_tx_id coherence
// ---------------------------------------------------------------------------

#[test]
fn stage3_prefetch_pool_and_c1_mvcc_tx_id_coherence() {
    let dir = TempDirGuard::new("stage3");
    let mut store = VersionedStore::open_mem(&dir.0, StoreConfig::default()).expect("open_mem");
    let m1 = make_signed_momentum(1, Hash::ZERO);
    let mut ab = make_signed_user_block(1);
    ab.from_block_hash = m1.hash;
    let dm = DetailedMomentum::new(m1.clone(), vec![ab]);

    let keys = collect_prefetch_keys(&dm);
    assert!(!keys.is_empty(), "expected non-empty prefetch key set");

    // Stage + drain height 1 so `frontier_view` advances to commit_tx_id = 1.
    let mut p1 = Patch::new();
    p1.put(&keys[0], b"v1");
    store
        .stage_momentum(MomentumCommitInput {
            identifier: m1.identifier(),
            momentum_proto: Vec::new(),
            nom_patch: p1,
            chain_cache_patch: Patch::new(),
            consensus_ops: Vec::new(),
            meta_ops: Vec::new(),
        })
        .expect("stage 1");
    store.drain().expect("drain 1");

    let fv = store.shared_frontier_view();
    let hc = store.hot_cache();
    let snap1 = fv.load();
    let stale_tx_id = snap1.commit_tx_id();
    // The mutable keys are in the cache after it, there or not, and the write-once keys are not.
    let entries = hc.len();
    prefetch(&snap1, &keys);
    let stats = hc.stats();
    let mutable = keys.iter().filter(|key| !is_write_once_key(key)).count();
    assert!(mutable >= 3 && mutable < keys.len());
    assert_eq!(hc.len(), entries + mutable - 1);
    assert_eq!(
        hc.get_for_tx(stale_tx_id, &keys[0]),
        CacheLookup::Hit(Some(Arc::from(b"v1".as_slice())))
    );
    assert_eq!(hc.get_for_tx(stale_tx_id, &keys[1]), CacheLookup::Hit(None));
    // What is there already is not put in again.
    prefetch(&snap1, &keys);
    assert_eq!(hc.stats().prefetch_accepted, stats.prefetch_accepted);

    // Advance store commit_tx_id to 2 and verify C1: stale `snap1` tx_id is REJECTED by
    // `HotStateCache::try_prefetch_fill`!
    let m2 = make_signed_momentum(2, m1.hash);
    let mut p2 = Patch::new();
    p2.put(&keys[0], b"v2");
    store
        .stage_momentum(MomentumCommitInput {
            identifier: m2.identifier(),
            momentum_proto: Vec::new(),
            nom_patch: p2,
            chain_cache_patch: Patch::new(),
            consensus_ops: Vec::new(),
            meta_ops: Vec::new(),
        })
        .expect("stage 2");
    store.drain().expect("drain 2");
    assert!(fv.load().commit_tx_id() > stale_tx_id);
    assert!(
        !hc.try_prefetch_fill(stale_tx_id, &keys[0], Some(b"v1")),
        "C1: stale snap_tx_id prefetch MUST be rejected"
    );

    // PrefetchPool executes cleanly across a batch and shuts down deterministically.
    let pool = PrefetchPool::spawn(2, fv, 32);
    pool.hint_momentum(&dm);
    pool.shutdown();
    let _ = store.stop();
}

// ---------------------------------------------------------------------------
// Stage 4b + C3: Strict < j ordering, wait-before-post-changesHash, >= i rewind,
// anti-poisoning UncommittedBody vs poisoning SideChainRejected, VmRunPanic exclusion
// ---------------------------------------------------------------------------

#[test]
fn stage4b_strict_ordering_rewind_and_c3_split_disposition() {
    let (_dir, chain) = test_chain_with_momentums(5);
    let base_before_batch = chain
        .get_frontier_momentum_store()
        .unwrap()
        .get_momentum_by_height(1)
        .unwrap()
        .unwrap()
        .identifier();

    let m2 = chain
        .get_frontier_momentum_store()
        .unwrap()
        .get_momentum_by_height(2)
        .unwrap()
        .unwrap();
    let m3 = chain
        .get_frontier_momentum_store()
        .unwrap()
        .get_momentum_by_height(3)
        .unwrap()
        .unwrap();
    let m4 = chain
        .get_frontier_momentum_store()
        .unwrap()
        .get_momentum_by_height(4)
        .unwrap()
        .unwrap();
    let m5 = chain
        .get_frontier_momentum_store()
        .unwrap()
        .get_momentum_by_height(5)
        .unwrap()
        .unwrap();

    // Build valid patch at index 0 (height 2), mismatched empty-content patch at index 1
    // (height 3), and post-changesHash error at index 2 (height 4).
    let mut p2 = Patch::new();
    p2.put(b"k2", b"v2");
    let h2 = p2.hash();

    let mut p3 = Patch::new();
    p3.put(b"k3", b"v3");
    let bad_h3 = Hash::new(&[0xba, 0xd3]);

    let mut p4 = Patch::new();
    p4.put(b"k4", b"v4");
    let bad_h4 = Hash::new(&[0xba, 0xd4]);

    let mut tracker = Stage4bBatchTracker::new(2);
    tracker
        .submit_hash_check(ChangesHashTask {
            batch_index: 0,
            momentum_id: m2.identifier(),
            kind: ChangesHashKind::Momentum { has_content: false },
            expected_hash: h2,
            patch: p2,
        })
        .unwrap();
    tracker
        .submit_hash_check(ChangesHashTask {
            batch_index: 1,
            momentum_id: m3.identifier(),
            kind: ChangesHashKind::Momentum { has_content: false },
            expected_hash: bad_h3,
            patch: p3,
        })
        .unwrap();
    tracker
        .submit_hash_check(ChangesHashTask {
            batch_index: 2,
            momentum_id: m4.identifier(),
            kind: ChangesHashKind::Momentum { has_content: true },
            expected_hash: bad_h4,
            patch: p4,
        })
        .unwrap();

    let items = vec![
        (
            "peer-a".to_string(),
            DetailedMomentum::new(m2.clone(), Vec::new()),
            Stage4ItemOutcome::Staged,
        ),
        (
            "peer-a".to_string(),
            DetailedMomentum::new(m3.clone(), Vec::new()),
            Stage4ItemOutcome::PostChangesHashErr(ProtocolError::msg("later error at h3")),
        ),
        (
            "peer-a".to_string(),
            DetailedMomentum::new(m4.clone(), Vec::new()),
            Stage4ItemOutcome::PreChangesHashErr(ProtocolError::msg("pre-hash error at h4")),
        ),
        (
            "peer-a".to_string(),
            DetailedMomentum::new(m5.clone(), Vec::new()),
            Stage4ItemOutcome::Staged,
        ),
    ];

    let rejected =
        RejectedCandidates::new(Duration::from_secs(60), 16, SteppedClock::new().now_fn());
    let insert = chain.acquire_insert("stage4b reconcile");
    let outcome = tracker
        .reconcile_and_commit(
            &chain,
            &insert,
            &rejected,
            base_before_batch,
            &items,
            4,
            true,
        )
        .expect("reconcile_and_commit");
    drop(insert);

    // Strict `< j` + wait-before-post-changesHash law: index 1 (h=3) Stage-4b mismatch beats
    // BOTH h=3's PostChangesHashErr AND h=4's PreChangesHashErr, AND rewinds chain to h=2!
    assert_eq!(outcome.committed_prefix, 1);
    assert_eq!(outcome.failed_index, Some(1));
    let err = outcome.error.expect("expected mismatch error");
    assert!(err.is_side_chain_rejected());
    assert!(err.poisons_candidate_hash());
    assert!(err.quarantines_peer());
    assert_eq!(
        err.verifier_error(),
        Some(&VerifierError::MChangesHashInvalid)
    );
    assert_eq!(
        chain
            .get_frontier_momentum_store()
            .unwrap()
            .identifier()
            .unwrap(),
        m2.identifier(),
        "chain MUST rewind >= i leaving exact verified prefix 1..=2"
    );
    assert!(chain
        .get_frontier_momentum_store()
        .unwrap()
        .get_momentum_by_height(3)
        .unwrap()
        .is_none());

    // Direct C3 split-disposition verification for non-empty Momentum & AccountBlock mismatches.
    let non_empty_verdict = ChangesHashVerdict {
        batch_index: 2,
        momentum_id: m4.identifier(),
        kind: ChangesHashKind::Momentum { has_content: true },
        expected_hash: Hash::new(&[1]),
        computed_hash: Hash::new(&[2]),
    };
    let err_non_empty = classify_stage4b_mismatch(&non_empty_verdict);
    assert!(err_non_empty.is_uncommitted_body());
    assert!(!err_non_empty.poisons_candidate_hash());
    assert!(err_non_empty.quarantines_peer());

    let ab_verdict = ChangesHashVerdict {
        batch_index: 0,
        momentum_id: m2.identifier(),
        kind: ChangesHashKind::AccountBlock { block_index: 0 },
        expected_hash: Hash::new(&[1]),
        computed_hash: Hash::new(&[2]),
    };
    let err_ab = classify_stage4b_mismatch(&ab_verdict);
    assert!(err_ab.is_uncommitted_body());
    assert!(!err_ab.poisons_candidate_hash());
    assert!(err_ab.quarantines_peer());

    tracker.shutdown();
}

struct StopCacheOnDelete(Arc<Chain>);

impl MomentumEventListener for StopCacheOnDelete {
    fn insert_momentum(&self, _detailed: &DetailedMomentum) {}
    fn delete_momentum(&self, _detailed: &DetailedMomentum) {
        self.0.chain_cache().stop();
    }
}

/// A batch that can't be taken back leaves refused momentums on the chain, or a cache that does
/// not match it. No account block may be admitted on top of that.
#[test]
fn rewind_that_fails_ends_block_admission() {
    for cache_fails in [true, false] {
        let (_dir, chain) = test_chain_with_momentums(4);
        let store = chain.get_frontier_momentum_store().unwrap();
        let momentum = |height| store.get_momentum_by_height(height).unwrap().unwrap();
        let first = momentum(1).identifier();
        let mut base = first;
        if cache_fails {
            chain.register(Arc::new(StopCacheOnDelete(Arc::clone(&chain))));
        } else {
            base.hash = Hash::new(b"not on this chain");
        }
        let items = [2, 3, 4].map(|height| {
            let refused = ProtocolError::msg("refused");
            (
                "peer-a".to_string(),
                DetailedMomentum::new(momentum(height), Vec::new()),
                Stage4ItemOutcome::PreChangesHashErr(refused),
            )
        });
        let rejected =
            RejectedCandidates::new(Duration::from_secs(60), 16, SteppedClock::new().now_fn());

        let mut tracker = Stage4bBatchTracker::new(1);
        let insert = chain.acquire_insert("stage4b reconcile");
        let err = tracker
            .reconcile_and_commit(&chain, &insert, &rejected, base, &items, 3, false)
            .unwrap_err();
        insert.unlock();
        // As go-zenon-v1 joins them (`errors.Join(ErrCanonicalStateUncertain, rbErr, origErr)`).
        assert!(err.is_canonical_state_uncertain(), "got {err}");
        let text = err.to_string();
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(
            [lines[0], lines[lines.len() - 1]],
            [
                "chain: canonical state uncertain after failed rollback",
                "refused"
            ],
            "cache_fails={cache_fails}"
        );
        assert_eq!(lines[1] == "cache manager is stopped", cache_fails, "{err}");
        let halted = chain.check_not_halted().unwrap_err();
        assert_eq!(halted.to_string(), text, "cache_fails={cache_fails}");
        let halted = chain.account_pool().admission_halted_error();
        assert!(
            halted.is_some_and(|halted| halted.to_string().ends_with(&text)),
            "cache_fails={cache_fails}: {err}"
        );

        // From then on nothing is taken back either, where it would have been possible.
        let before = chain.get_frontier_momentum_store().unwrap().identifier();
        let insert = chain.acquire_insert("the next batch");
        let err = tracker
            .reconcile_and_commit(&chain, &insert, &rejected, first, &items, 3, false)
            .unwrap_err();
        assert!(err.is_canonical_state_uncertain(), "got {err}");
        let after = chain.get_frontier_momentum_store().unwrap().identifier();
        assert_eq!(after.unwrap(), before.unwrap(), "cache_fails={cache_fails}");
        tracker.shutdown();
    }
}

/// go-zenon-v1 `shouldBlacklistMomentumHash`: only a verdict on the header is remembered. A body
/// delivery error is not, also if the verifier alone has marked it, and neither is a verdict on
/// what the hash does not commit to. The chain bridge remembers the same.
#[test]
fn reconcile_remembers_what_the_chain_bridge_remembers() {
    let (_dir, chain) = test_chain_with_momentums(2);
    let store = chain.get_frontier_momentum_store().unwrap();
    let base = store.get_momentum_by_height(1).unwrap().unwrap();
    let next = store.get_momentum_by_height(2).unwrap().unwrap();
    let mut forged = next.clone();
    forged.previous_hash = Hash::new(b"unknown");
    let on_the_body = VerifierError::uncommitted_body(VerifierError::MContentTooBig);
    let before: fn(ProtocolError) -> _ = Stage4ItemOutcome::PreChangesHashErr;
    let after: fn(ProtocolError) -> _ = Stage4ItemOutcome::PostChangesHashErr;
    for (candidate, verdict, found, remembered) in [
        (&next, on_the_body, before, false),
        (&next, VerifierError::MContentTooBig, before, true),
        (&next, VerifierError::MPreviousMissing, before, true),
        (&forged, VerifierError::MPreviousMissing, before, false),
        (&next, VerifierError::MTimestampInTheFuture, before, false),
        (&forged, VerifierError::MHashInvalid, before, false),
        (&next, VerifierError::MSignatureInvalid, before, false),
        (&next, VerifierError::MBlockPriceTooSmall, before, false),
        (&next, VerifierError::MProducerInvalid, after, false),
    ] {
        let memory =
            || RejectedCandidates::new(Duration::from_secs(60), 16, SteppedClock::new().now_fn());
        let detailed = DetailedMomentum::new(candidate.clone(), Vec::new());
        let key = detailed.momentum.hash;
        let by_the_bridge = memory();
        let refused = crate::chain_bridge::reject_if_validation_with(
            &by_the_bridge,
            &detailed,
            validation_failure(ProtocolError::from(verdict.clone())),
        );
        assert_eq!(by_the_bridge.has(key), remembered, "{verdict:?}");

        let rejected = memory();
        let quarantine = refuse_first(
            &chain,
            &rejected,
            base.identifier(),
            detailed,
            found(refused),
        );
        assert_eq!(rejected.has(key), remembered, "{verdict:?}");
        assert_eq!(quarantine, Some(remembered), "{verdict:?}");
    }
}

/// go-zenon-v1 `rejected.Contains` and `rejectOrigin` (`reorg.go`): a hash that is remembered
/// already is refused, and its hour does not begin anew. What is no rejection is not remembered
/// either, even if the verdict in it is one on the header.
#[test]
fn reconcile_remembers_only_new_rejections() {
    let (_dir, chain) = test_chain_with_momentums(2);
    let store = chain.get_frontier_momentum_store().unwrap();
    let base = store.get_momentum_by_height(1).unwrap().unwrap();
    let next = store.get_momentum_by_height(2).unwrap().unwrap();
    let known = ProtocolError::SideChainKnownInvalid;
    let known = ProtocolError::side_chain_rejected(next.identifier(), known);
    let misplaced = ProtocolError::from(VerifierError::MPreviousMissing);
    let misplaced = ProtocolError::batch_misplaced(misplaced);
    let untagged = ProtocolError::from(VerifierError::MDataMustBeZero);
    for (err, remembered, quarantine) in [
        (known, true, Some(false)),
        (misplaced, false, None),
        (untagged, false, None),
    ] {
        let clock = SteppedClock::new();
        let rejected = RejectedCandidates::new(Duration::from_secs(60), 16, clock.now_fn());
        if remembered {
            rejected.add(next.hash);
        }
        clock.advance(Duration::from_secs(59));
        let detailed = DetailedMomentum::new(next.clone(), Vec::new());
        let failed = Stage4ItemOutcome::PreChangesHashErr(err.clone());
        let got = refuse_first(&chain, &rejected, base.identifier(), detailed, failed);
        assert_eq!(got, quarantine, "{err}");
        assert_eq!(rejected.has(next.hash), remembered, "{err}");
        clock.advance(Duration::from_secs(1));
        assert!(!rejected.has(next.hash), "{err}");
    }
}

/// Lets the tracker refuse `detailed`, the first of its batch. Returns whether the message that
/// quarantines the peer says that the hash is remembered, or `None` if there is no such message.
fn refuse_first(
    chain: &Chain,
    rejected: &RejectedCandidates,
    base: HashHeight,
    detailed: DetailedMomentum,
    failed: Stage4ItemOutcome,
) -> Option<bool> {
    let items = [("peer-a".to_string(), detailed, failed)];
    let mut tracker = Stage4bBatchTracker::new(1);
    let insert = chain.acquire_insert("stage4b reconcile");
    let outcome = tracker
        .reconcile_and_commit(chain, &insert, rejected, base, &items, 0, false)
        .unwrap();
    insert.unlock();
    tracker.shutdown();
    assert_eq!(
        (outcome.committed_prefix, outcome.failed_index),
        (0, Some(0))
    );
    outcome.control.map(|control| match control {
        PipelineControl::QuarantinePeer {
            poisons_candidate_hash,
            ..
        } => poisons_candidate_hash,
        other => panic!("{other:?}"),
    })
}

#[test]
fn c3_alternate_valid_signature_and_vm_panic_do_not_poison_the_candidate_hash() {
    let ab = make_signed_user_block(1);
    let mut m = Momentum {
        version: 1,
        chain_identifier: 1,
        height: 2,
        content: MomentumContent(vec![AccountHeader::new(ab.address, ab.identifier())]),
        ..Default::default()
    };
    m.hash = m.compute_hash();
    m.signature = USER1.sign(m.hash.bytes()).to_vec();
    m.public_key = USER1.public.to_vec();
    let detailed = DetailedMomentum::new(m.clone(), vec![ab]);

    // 1. Non-empty momentum `MChangesHashInvalid` -> non-poisoning `UncommittedBody`.
    let ch_err = ProtocolError::from(VerifierError::MChangesHashInvalid);
    assert!(is_uncommitted_body_error(&detailed, &ch_err));

    let rejected =
        RejectedCandidates::new(Duration::from_secs(60), 16, SteppedClock::new().now_fn());
    let verdict = crate::chain_bridge::reject_with(&rejected, &detailed, ch_err);
    assert!(verdict.is_uncommitted_body());
    assert!(!verdict.poisons_candidate_hash());
    assert!(verdict.quarantines_peer());
    let key = detailed.momentum.hash;
    assert!(
        !rejected.has(key),
        "C3: UncommittedBody MUST NOT poison rejected_candidates!"
    );

    // 2. Empty momentum `MChangesHashInvalid` -> poisoning `SideChainRejected`.
    let mut empty = Momentum {
        content: MomentumContent::default(),
        ..m
    };
    empty.hash = empty.compute_hash();
    let empty_dm = DetailedMomentum::new(empty, Vec::new());
    let empty_err = ProtocolError::from(VerifierError::MChangesHashInvalid);
    assert!(!is_uncommitted_body_error(&empty_dm, &empty_err));
    let empty_verdict = crate::chain_bridge::reject_with(&rejected, &empty_dm, empty_err);
    assert!(empty_verdict.is_side_chain_rejected());
    assert!(empty_verdict.poisons_candidate_hash());
    assert!(empty_verdict.quarantines_peer());
    assert!(rejected.has(empty_dm.momentum.hash));

    // 3. An account-block that panics the VM quarantines, and is NEVER remembered!
    let vm_panic = ProtocolError::from(VmError::VmRunPanic);
    assert!(!decided_by_hash(&detailed, &vm_panic));
    let block_type = detailed.account_blocks[0].block_type;
    let vm_panic = account_block_failure(detailed.momentum.identifier(), block_type, vm_panic);
    let panic_verdict = crate::chain_bridge::reject_with(&rejected, &detailed, vm_panic);
    assert!(panic_verdict.is_vm_run_panic());
    assert!(!panic_verdict.poisons_candidate_hash());
    assert!(panic_verdict.quarantines_peer());
    assert!(!rejected.has(key));
}

#[test]
fn request_budget_v2_8x_miss_penalty_and_pipeline_config_defaults() {
    assert_eq!(REQUEST_LOOKUP_RATE, 8_192);
    assert_eq!(REQUEST_LOOKUP_BURST, 32_768);
    assert_eq!(REQUEST_LOOKUP_MAX_DEBT, 32_768);
    assert_eq!(REQUEST_MISS_COST, 8);
    assert_eq!(REQUEST_REPLY_BYTE_RATE, 16 * 1024 * 1024);
    assert_eq!(REQUEST_REPLY_BYTE_BURST, 64 * 1024 * 1024);
    assert_eq!(REQUEST_REPLY_BYTE_MAX_DEBT, 64 * 1024 * 1024);
    assert_eq!(MAX_PACE_WAIT, Duration::from_secs(4));

    let cfg = PipelineConfig::default();
    assert_eq!(cfg.header_windows, 4);
    assert_eq!(cfg.header_window_size, 512);
    assert_eq!(cfg.body_ring_slots, 4096);
    assert_eq!(cfg.prefetch_threads, 8);
    assert_eq!(cfg.changes_hash_threads, 2);
}
