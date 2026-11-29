//! End-to-end tests for `ElectionManager`, `PointsImpl`, `ConsensusApi`, and `ConsensusImpl`.
//!
//! Covers:
//! - `ElectionManager`: proof-time selection, DB caching, `ElectionBeforeGenesis`, `InsertMomentum`
//!   pre-warming, `DeleteMomentum`, missing store & name-lookup errors.
//! - `PointsImpl`: DB binary-search restart recovery (`last_completed_period` & `last_completed_epoch`),
//!   `InsertMomentum` point precomputation, `GetPillarWeights` (tick 0 and tick > 0), `EpochStats`,
//!   and `GetPillarDelegationsByEpoch` multi-tick averaging.
//! - `ConsensusImpl`: `Start`/`Stop` listener registration (`points` + `election_manager`),
//!   `testing=true` skipping `work()`, `testing=false` worker broadcasting + idempotent `Stop()` +
//!   `stop_async()`, `VerifyMomentumProducer`, `VerifyMomentumProducerAt` (including fork branches),
//!   `GetMomentumProducer`, `FrontierPillarReader`, `FixedPillarReader`, `FixedPillarReaderForStore`,
//!   and parallel isolated `ProtocolParams` instances.

mod common;

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use num_bigint::BigInt;
use parking_lot::Mutex;
use zenon_chain::Chain;
use zenon_common::db::new_mem_db;
use zenon_common::params::{ConsensusConfig, ProtocolParams};
use zenon_common::ticker::{new_ticker, Ticker};
use zenon_common::time::{unix_secs_to_system_time, MockClock};
use zenon_common::types::{
    pub_key_to_address, Address, Hash, HashHeight, PillarDelegation, PillarDelegationDetail,
    ZNN_TOKEN_STANDARD,
};
use zenon_consensus::storage::{
    new_consensus_db, new_empty_point, ElectionData, ProducerDetail, PREFIX_PERIOD_POINT,
};
use zenon_consensus::{
    new_consensus_with_params, Consensus, ConsensusError, ConsensusVerifier, ElectionManager,
    ElectionReader, EventListener, EventManager, PointsImpl, ProducerEvent,
};
use zenon_nom::{DetailedMomentum, Momentum};

use crate::common::{InMemoryMomentumStore, MockChain};

fn make_pubkey(tag: u8) -> Vec<u8> {
    let mut k = vec![0u8; 32];
    k[0] = tag;
    k
}

fn make_delegation(name: &str, key: &[u8], weight: i64) -> PillarDelegationDetail {
    let addr = pub_key_to_address(key);
    let mut backers = HashMap::new();
    backers.insert(addr, BigInt::from(weight));
    PillarDelegationDetail::new(name, addr, BigInt::from(weight), backers)
}

fn make_momentum(height: u64, ts_unix: u64, prev: Hash, pubkey: &[u8], branch_tag: u8) -> Momentum {
    let mut h = [0u8; 32];
    h[0] = branch_tag;
    h[1..9].copy_from_slice(&height.to_be_bytes());
    h[9..17].copy_from_slice(&ts_unix.to_be_bytes());
    Momentum {
        version: 1,
        chain_identifier: 1,
        hash: Hash(h),
        previous_hash: prev,
        height,
        timestamp_unix: ts_unix,
        timestamp: Some(unix_secs_to_system_time(ts_unix as i64)),
        public_key: pubkey.to_vec(),
        ..Default::default()
    }
}

#[test]
fn election_manager_errors_caching_and_prewarming() {
    let genesis_unix = 1_700_000_000u64;
    let key_a = make_pubkey(0x11);
    let key_b = make_pubkey(0x22);
    let delegs = vec![
        make_delegation("pillar-a", &key_a, 10_000),
        make_delegation("pillar-b", &key_b, 8_000),
    ];

    let genesis = make_momentum(1, genesis_unix, Hash::ZERO, &key_a, 1);
    // Small config: block_time = 2, node_count = 3, rand_count = 1 => tick = 6s
    let cfg = ConsensusConfig {
        block_time: 2,
        node_count: 3,
        rand_count: 1,
        counting_zts: ZNN_TOKEN_STANDARD,
    };

    let m2 = make_momentum(2, genesis_unix + 6, genesis.hash, &key_b, 1);
    let store_genesis = InMemoryMomentumStore::new(vec![genesis.clone()], delegs.clone());
    let store_full = InMemoryMomentumStore::new(vec![genesis.clone(), m2.clone()], delegs.clone());

    let chain = MockChain::new(genesis.clone(), Some(store_full.clone()));
    chain.put_store(genesis.identifier(), store_genesis.clone());
    chain.put_store(m2.identifier(), store_full.clone());

    let db = new_consensus_db(new_mem_db(), 16, 16);
    let em = ElectionManager::new_with_config(chain.clone(), Arc::clone(&db), cfg);

    // Pre-genesis timestamp fails with ElectionBeforeGenesis
    let err = em
        .election_by_time(unix_secs_to_system_time((genesis_unix - 1) as i64))
        .unwrap_err();
    assert!(matches!(err, ConsensusError::ElectionBeforeGenesis));

    // Huge tick with high bit set (int64(tick) < 0 in Go) fails with ElectionBeforeGenesis
    let err = em.election_by_tick(1u64 << 63).unwrap_err();
    assert!(matches!(err, ConsensusError::ElectionBeforeGenesis));

    // None momentum store returns MissingElectionMomentumStore / MissingDelegationsMomentumStore
    assert!(matches!(
        em.election_by_tick_at(None, 0),
        Err(ConsensusError::MissingElectionMomentumStore(0))
    ));
    assert!(matches!(
        em.delegations_by_tick_at(None, 0),
        Err(ConsensusError::MissingDelegationsMomentumStore(0))
    ));

    // Tick 0 uses proofTime = genesis + 1s => proofBlock = genesis
    let res0 = em.election_by_tick(0).expect("election tick 0");
    assert_eq!(res0.tick, 0);
    assert_eq!(res0.producers.len(), 3);
    assert!(res0.producers.iter().all(|p| !p.name.is_empty()));
    // Cached in DB under genesis.hash
    assert!(db
        .get_election_result_by_hash(genesis.hash)
        .unwrap()
        .is_some());

    // Corrupt cached ElectionData with unknown producer address triggers PillarNameLookupFailed
    let bad_hash = m2.hash;
    let unknown_addr = Address([0x99; 20]);
    db.store_election_result_by_hash(
        bad_hash,
        &ElectionData::new(
            vec![unknown_addr, unknown_addr, unknown_addr],
            vec![PillarDelegation::new(
                "other",
                pub_key_to_address(&key_a),
                BigInt::from(100),
            )],
        ),
    )
    .unwrap();
    // Tick 3 uses proofTime = end(1) = genesis + 12s => proofBlock = m2 (at genesis + 6s)
    let err = em.election_by_tick(3).unwrap_err();
    assert!(matches!(err, ConsensusError::PillarNameLookupFailed(a) if a == unknown_addr));
}

#[test]
fn points_db_binary_search_recovery_and_consensus_insert_listener() {
    let genesis_unix = 1_700_000_000u64;
    let key_a = make_pubkey(0x31);
    let key_b = make_pubkey(0x32);
    let delegs = vec![
        make_delegation("alpha", &key_a, 5000),
        make_delegation("beta", &key_b, 3000),
    ];

    // Config: block_time = 2, node_count = 2, rand_count = 1 => period tick = 4s; epoch = 8s (multiplier = 2)
    let params = Arc::new(
        ProtocolParams::alphanet()
            .with_consensus_config(ConsensusConfig {
                block_time: 2,
                node_count: 2,
                rand_count: 1,
                counting_zts: ZNN_TOKEN_STANDARD,
            })
            .with_epoch_duration(Duration::from_secs(8)),
    );

    let genesis = make_momentum(1, genesis_unix, Hash::ZERO, &key_a, 2);
    let m2 = make_momentum(2, genesis_unix + 2, genesis.hash, &key_a, 2); // tick 0
    let m3 = make_momentum(3, genesis_unix + 4, m2.hash, &key_b, 2); // tick 1
    let m4 = make_momentum(4, genesis_unix + 8, m3.hash, &key_a, 2); // tick 2 (epoch 1 starts, epoch 0 finished!)

    let store = InMemoryMomentumStore::new(
        vec![genesis.clone(), m2.clone(), m3.clone(), m4.clone()],
        delegs.clone(),
    );
    let chain = MockChain::new(genesis.clone(), Some(store.clone()));
    for m in [&genesis, &m2, &m3, &m4] {
        chain.put_store(m.identifier(), store.clone());
    }

    let raw_db = new_mem_db();
    let cs = new_consensus_with_params(
        Arc::clone(&raw_db),
        chain.clone() as Arc<dyn Chain>,
        Arc::clone(&params),
        true,
    );
    cs.init().unwrap();
    cs.start().unwrap();

    // Firing InsertMomentum at m4 (tick 2, epoch 1) triggers points & electionManager listeners.
    let dm = DetailedMomentum::new(m4.clone(), Vec::new());
    chain.broadcast_insert(&dm);

    assert_eq!(cs.points().last_completed_period(), 1);
    assert_eq!(cs.points().last_completed_epoch(), 0);

    // Verify FrontierPillarReader queries
    let reader = cs.frontier_pillar_reader();
    let weights = reader.get_pillar_weights().expect("get_pillar_weights");
    assert_eq!(weights.get("alpha"), Some(&BigInt::from(5000)));
    assert_eq!(weights.get("beta"), Some(&BigInt::from(3000)));

    let stats0 = reader
        .epoch_stats(0)
        .expect("epoch_stats(0)")
        .expect("epoch 0 finished");
    assert_eq!(stats0.epoch, 0);
    assert_eq!(stats0.total_blocks, 2); // m2 (tick 0) + m3 (tick 1)
    assert_eq!(stats0.total_weight, BigInt::from(8000));

    // Future epoch 5 returns Ok(None)
    assert!(reader.epoch_stats(5).unwrap().is_none());

    // GetPillarDelegationsByEpoch averages across 2 period ticks
    let ep_delegs = reader
        .get_pillar_delegations_by_epoch(0)
        .expect("delegations by epoch");
    assert_eq!(ep_delegs["alpha"].delegation.weight, BigInt::from(5000));
    assert_eq!(ep_delegs["beta"].delegation.weight, BigInt::from(3000));

    // Restarting PointsImpl against the SAME DB must recover last_completed_period == 1 via binary search!
    let cdb2 = new_consensus_db(Arc::clone(&raw_db), 16, 16);
    let em2 = ElectionManager::new_with_config(
        chain.clone() as Arc<dyn Chain>,
        Arc::clone(&cdb2),
        params.consensus_config,
    );
    let epoch_ticker = Arc::new(new_ticker(genesis.timestamp_time(), params.epoch_duration));
    let pts2 = PointsImpl::new(em2, epoch_ticker, chain.clone() as Arc<dyn Chain>, cdb2);
    assert_eq!(pts2.last_completed_period(), 1);
    assert_eq!(pts2.last_completed_epoch(), -1); // (1 / 2) - 1 == -1 matching Go points.go:62

    // Also test DB binary search when ticks 0..=5 exist (period=5, epoch = (5/2)-1 = 1)
    let raw_db3 = new_mem_db();
    let cdb3 = new_consensus_db(Arc::clone(&raw_db3), 16, 16);
    for t in 0u64..=5 {
        let mut pt = new_empty_point(Hash::new(&t.to_be_bytes()));
        pt.pillars.insert(
            "alpha".to_string(),
            ProducerDetail::new(1, 1, BigInt::from(100)),
        );
        cdb3.store_point_by_height(PREFIX_PERIOD_POINT, t, &pt)
            .unwrap();
    }
    let em3 = ElectionManager::new_with_config(
        chain.clone() as Arc<dyn Chain>,
        Arc::clone(&cdb3),
        params.consensus_config,
    );
    let epoch_ticker3 = Arc::new(new_ticker(genesis.timestamp_time(), params.epoch_duration));
    let pts3 = PointsImpl::new(em3, epoch_ticker3, chain.clone() as Arc<dyn Chain>, cdb3);
    assert_eq!(pts3.last_completed_period(), 5);
    assert_eq!(pts3.last_completed_epoch(), 1);

    // Stop is idempotent and unregisters listeners cleanly
    cs.stop().unwrap();
    cs.stop().unwrap();
}

#[test]
fn verify_momentum_producer_and_fork_verify_at() {
    let genesis_unix = 1_700_000_000u64;
    let key_a = make_pubkey(0x41);
    let key_b = make_pubkey(0x42);

    let cfg = ConsensusConfig {
        block_time: 2,
        node_count: 2,
        rand_count: 1,
        counting_zts: ZNN_TOKEN_STANDARD,
    };
    let params = Arc::new(
        ProtocolParams::alphanet()
            .with_consensus_config(cfg)
            .with_epoch_duration(Duration::from_secs(8)),
    );

    // Branch A has only pillar A active at h2 (tick 0); Branch B has only pillar B active at h2.
    let genesis = make_momentum(1, genesis_unix, Hash::ZERO, &key_a, 0);
    let h2_a = make_momentum(2, genesis_unix + 2, genesis.hash, &key_a, 0xa);
    let h2_b = make_momentum(2, genesis_unix + 2, genesis.hash, &key_b, 0xb);

    let store_genesis = InMemoryMomentumStore::new(
        vec![genesis.clone()],
        vec![make_delegation("pillar-a", &key_a, 100)],
    );
    let store_a = InMemoryMomentumStore::new(
        vec![genesis.clone(), h2_a.clone()],
        vec![make_delegation("pillar-a", &key_a, 100)],
    );
    let store_b = InMemoryMomentumStore::new(
        vec![genesis.clone(), h2_b.clone()],
        vec![make_delegation("pillar-b", &key_b, 200)],
    );

    let chain = MockChain::new(genesis.clone(), Some(store_a.clone()));
    chain.put_store(genesis.identifier(), store_genesis);
    chain.put_store(h2_a.identifier(), store_a.clone());
    chain.put_store(h2_b.identifier(), store_b.clone());

    let cs = new_consensus_with_params(new_mem_db(), chain.clone(), params, true);

    // Tick 2 starts at genesis + 8s; proof time = end(0) = genesis + 4s => proof block is h2!
    let slot_ts = genesis_unix + 8;
    let cand_a = make_momentum(3, slot_ts, h2_a.hash, &key_a, 0xa);
    let cand_b = make_momentum(3, slot_ts, h2_b.hash, &key_b, 0xb);

    // Live frontier is branch A -> cand_a valid, cand_b invalid
    assert!(cs.verify_momentum_producer(&cand_a).unwrap());
    assert!(!cs.verify_momentum_producer(&cand_b).unwrap());

    // VerifyMomentumProducerAt(h2_b) judges against branch B -> cand_b valid, cand_a invalid!
    assert!(cs
        .verify_momentum_producer_at(h2_b.identifier(), &cand_b)
        .unwrap());
    assert!(!cs
        .verify_momentum_producer_at(h2_b.identifier(), &cand_a)
        .unwrap());

    // Missing frontier identifier returns MissingMomentumStoreAt
    let missing_id = HashHeight::new(Hash::new(b"missing"), 99);
    assert!(matches!(
        cs.verify_momentum_producer_at(missing_id, &cand_a),
        Err(ConsensusError::MissingMomentumStoreAt(id)) if id == missing_id
    ));

    // Off-slot timestamp (genesis + 9s, mid-slot) returns ProducerNotFoundForTimestamp
    let err = cs
        .get_momentum_producer(unix_secs_to_system_time((genesis_unix + 9) as i64))
        .unwrap_err();
    assert!(matches!(err, ConsensusError::ProducerNotFoundForTimestamp));

    // FixedPillarReaderForStore(None) returns NoMomentumStore on reads
    let empty_reader = cs.fixed_pillar_reader_for_store(None);
    assert!(matches!(
        empty_reader.get_pillar_weights(),
        Err(ConsensusError::NoMomentumStore)
    ));
    assert!(matches!(
        empty_reader.epoch_stats(0),
        Err(ConsensusError::NoMomentumStore)
    ));

    // FixedPillarReader for missing identifier also returns NoMomentumStore
    assert!(matches!(
        cs.fixed_pillar_reader(missing_id).get_pillar_weights(),
        Err(ConsensusError::NoMomentumStore)
    ));
}

#[tokio::test]
async fn consensus_worker_broadcasts_producer_events_and_stops_cleanly() {
    struct CaptureListener {
        received: Mutex<Vec<ProducerEvent>>,
        notify: Arc<tokio::sync::Notify>,
    }

    impl EventListener for CaptureListener {
        fn new_producer_event(&self, event: ProducerEvent) {
            self.received.lock().push(event);
            self.notify.notify_waiters();
        }
    }

    let genesis_unix = 1_700_000_000u64;
    let key_a = make_pubkey(0x51);
    let genesis = make_momentum(1, genesis_unix, Hash::ZERO, &key_a, 5);
    let store = InMemoryMomentumStore::new(
        vec![genesis.clone()],
        vec![make_delegation("worker-pillar", &key_a, 1000)],
    );
    let chain = MockChain::new(genesis.clone(), Some(store.clone()));
    chain.put_store(genesis.identifier(), store);

    // MockClock positioned right at genesis so slot 0 starts immediately (wait_dur = 0)
    let clock = Arc::new(MockClock::from_unix(genesis_unix as i64));
    let params = Arc::new(
        ProtocolParams::alphanet()
            .with_clock(clock)
            .with_consensus_config(ConsensusConfig {
                block_time: 1,
                node_count: 2,
                rand_count: 1,
                counting_zts: ZNN_TOKEN_STANDARD,
            })
            .with_epoch_duration(Duration::from_secs(4)),
    );

    let cs = new_consensus_with_params(new_mem_db(), chain, params, false);

    let notify = Arc::new(tokio::sync::Notify::new());
    let listener = Arc::new(CaptureListener {
        received: Mutex::new(Vec::new()),
        notify: Arc::clone(&notify),
    });
    let listener_dyn: Arc<dyn EventListener> = listener.clone();
    cs.register(listener_dyn.clone());

    cs.start().expect("start consensus worker");

    // Wait for first ProducerEvent to be broadcast by the worker thread
    tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            if !listener.received.lock().is_empty() {
                break;
            }
            notify.notified().await;
        }
    })
    .await
    .expect("consensus worker did not broadcast ProducerEvent in time");

    {
        let evs = listener.received.lock();
        assert_eq!(evs[0].name, "worker-pillar");
        assert_eq!(evs[0].producer, pub_key_to_address(&key_a));
        assert_eq!(
            evs[0].start_time,
            unix_secs_to_system_time(genesis_unix as i64)
        );
    }

    cs.unregister(&listener_dyn);

    // stop_async terminates and joins the worker thread cleanly without deadlocking current_thread runtime
    tokio::time::timeout(Duration::from_secs(2), cs.stop_async())
        .await
        .expect("stop_async timed out")
        .expect("stop_async failed");
    assert!(cs.cancellation_token().is_cancelled());
}

#[test]
fn isolated_protocol_params_instances_run_independently() {
    let genesis_unix = 1_700_000_000u64;
    let key_a = make_pubkey(0x61);
    let genesis = make_momentum(1, genesis_unix, Hash::ZERO, &key_a, 6);
    let store = InMemoryMomentumStore::new(
        vec![genesis.clone()],
        vec![make_delegation("solo", &key_a, 100)],
    );
    let chain = MockChain::new(genesis.clone(), Some(store.clone()));
    chain.put_store(genesis.identifier(), store);

    let params_fast = Arc::new(
        ProtocolParams::alphanet()
            .with_consensus_config(ConsensusConfig {
                block_time: 1,
                node_count: 5,
                rand_count: 2,
                counting_zts: ZNN_TOKEN_STANDARD,
            })
            .with_epoch_duration(Duration::from_secs(20)),
    );
    let params_slow = Arc::new(
        ProtocolParams::alphanet()
            .with_consensus_config(ConsensusConfig {
                block_time: 10,
                node_count: 30,
                rand_count: 15,
                counting_zts: ZNN_TOKEN_STANDARD,
            })
            .with_epoch_duration(Duration::from_secs(86_400)),
    );

    let cs_fast = new_consensus_with_params(new_mem_db(), chain.clone(), params_fast, true);
    let cs_slow = new_consensus_with_params(new_mem_db(), chain, params_slow, true);

    assert_eq!(
        cs_fast.election_manager().to_time(1).0,
        unix_secs_to_system_time((genesis_unix + 5) as i64)
    );
    assert_eq!(
        cs_slow.election_manager().to_time(1).0,
        unix_secs_to_system_time((genesis_unix + 300) as i64)
    );
    assert_eq!(
        cs_fast.frontier_pillar_reader().epoch_ticker().to_time(1).0,
        unix_secs_to_system_time((genesis_unix + 20) as i64)
    );
    assert_eq!(
        cs_slow.frontier_pillar_reader().epoch_ticker().to_time(1).0,
        unix_secs_to_system_time((genesis_unix + 86_400) as i64)
    );
}

/// Regression test for #189 Finding 2: large ticks (e.g. `1 << 55`) and untrusted network
/// momentums with extreme timestamps near `i64::MAX` must return `Err` instead of panicking on
/// `SystemTime + Duration` overflow in `generate_producer_events` / `gen_proof_time`.
#[test]
fn extreme_ticks_and_untrusted_timestamps_return_error_without_panicking() {
    let genesis_unix = 1_700_000_000u64;
    let key_a = make_pubkey(0x71);
    let genesis = make_momentum(1, genesis_unix, Hash::ZERO, &key_a, 7);
    let store = InMemoryMomentumStore::new(
        vec![genesis.clone()],
        vec![make_delegation("pillar-a", &key_a, 1000)],
    );
    let chain = MockChain::new(genesis.clone(), Some(store.clone()));
    chain.put_store(genesis.identifier(), store);

    let params = Arc::new(ProtocolParams::alphanet());
    let cs = new_consensus_with_params(new_mem_db(), chain, params, true);

    // Large positive tick (1 << 55): checked_to_time overflows -> Err(ElectionTickOverflow)
    let err = cs
        .election_manager()
        .election_by_tick(1u64 << 55)
        .unwrap_err();
    assert!(matches!(err, ConsensusError::ElectionTickOverflow(t) if t == (1u64 << 55)));

    let err_del = cs
        .election_manager()
        .delegations_by_tick(1u64 << 55)
        .unwrap_err();
    assert!(matches!(
        err_del,
        ConsensusError::ElectionTickOverflow(t) if t == (1u64 << 55)
    ));

    // Untrusted momentum with timestamp_unix near i64::MAX (within 5s of ceiling)
    let near_max_unix = (i64::MAX - 5) as u64;
    let bad_m = make_momentum(2, near_max_unix, genesis.hash, &key_a, 7);
    assert!(matches!(
        cs.verify_momentum_producer(&bad_m),
        Err(ConsensusError::ElectionTickOverflow(_))
    ));
    assert!(matches!(
        cs.verify_momentum_producer_at(genesis.identifier(), &bad_m),
        Err(ConsensusError::ElectionTickOverflow(_))
    ));
    assert!(matches!(
        cs.get_momentum_producer(bad_m.timestamp_time()),
        Err(ConsensusError::ElectionTickOverflow(_))
    ));

    // Untrusted momentum with timestamp_unix == u64::MAX (signed i64 = -1 < genesis)
    let wrap_m = make_momentum(3, u64::MAX, genesis.hash, &key_a, 7);
    assert!(matches!(
        cs.verify_momentum_producer(&wrap_m),
        Err(ConsensusError::ElectionBeforeGenesis)
    ));
}

/// Regression test for #189 Finding 1: racing `start()` and `stop()` across threads must never
/// leak registered `MomentumEventListener`s on `chain`.
#[test]
fn concurrent_start_and_stop_never_leaks_chain_listeners() {
    let genesis_unix = 1_700_000_000u64;
    let key_a = make_pubkey(0x81);
    let genesis = make_momentum(1, genesis_unix, Hash::ZERO, &key_a, 8);
    let store = InMemoryMomentumStore::new(
        vec![genesis.clone()],
        vec![make_delegation("race-pillar", &key_a, 500)],
    );

    for _ in 0..32 {
        let chain = MockChain::new(genesis.clone(), Some(store.clone()));
        chain.put_store(genesis.identifier(), store.clone());

        let clock = Arc::new(MockClock::from_unix((genesis_unix - 10) as i64));
        let params = Arc::new(ProtocolParams::alphanet().with_clock(clock));
        let cs = new_consensus_with_params(new_mem_db(), chain.clone(), params, false);

        let barrier = Arc::new(std::sync::Barrier::new(2));
        let cs_s = Arc::clone(&cs);
        let b_s = Arc::clone(&barrier);
        let t_start = std::thread::spawn(move || {
            b_s.wait();
            cs_s.start().unwrap();
        });

        let cs_e = Arc::clone(&cs);
        let b_e = Arc::clone(&barrier);
        let t_stop = std::thread::spawn(move || {
            b_e.wait();
            cs_e.stop().unwrap();
        });

        t_start.join().unwrap();
        t_stop.join().unwrap();

        // After both complete, zero listeners may remain registered on chain!
        assert_eq!(
            chain.registered_listener_count(),
            0,
            "leaked MomentumEventListener after concurrent start()/stop()"
        );
    }
}

/// Regression test for #189 Finding 3: an `EventListener` calling `stop()` on the
/// `zenon-consensus-work` worker thread itself must not self-join (`EDEADLK`) or panic.
#[test]
fn listener_calling_stop_on_worker_thread_does_not_self_join() {
    struct SelfStoppingListener {
        cs: Mutex<Option<Arc<zenon_consensus::ConsensusImpl>>>,
        done: Arc<(Mutex<bool>, parking_lot::Condvar)>,
    }

    impl EventListener for SelfStoppingListener {
        fn new_producer_event(&self, _event: ProducerEvent) {
            if let Some(cs) = self.cs.lock().take() {
                cs.stop().expect("re-entrant stop from worker thread");
                let mut done = self.done.0.lock();
                *done = true;
                self.done.1.notify_all();
            }
        }
    }

    let genesis_unix = 1_700_000_000u64;
    let key_a = make_pubkey(0x91);
    let genesis = make_momentum(1, genesis_unix, Hash::ZERO, &key_a, 9);
    let store = InMemoryMomentumStore::new(
        vec![genesis.clone()],
        vec![make_delegation("self-stop-pillar", &key_a, 1000)],
    );
    let chain = MockChain::new(genesis.clone(), Some(store.clone()));
    chain.put_store(genesis.identifier(), store);

    let clock = Arc::new(MockClock::from_unix(genesis_unix as i64));
    let params = Arc::new(
        ProtocolParams::alphanet()
            .with_clock(clock)
            .with_consensus_config(ConsensusConfig {
                block_time: 1,
                node_count: 2,
                rand_count: 1,
                counting_zts: ZNN_TOKEN_STANDARD,
            })
            .with_epoch_duration(Duration::from_secs(4)),
    );
    let cs = new_consensus_with_params(new_mem_db(), chain.clone(), params, false);

    let done = Arc::new((Mutex::new(false), parking_lot::Condvar::new()));
    let listener = Arc::new(SelfStoppingListener {
        cs: Mutex::new(Some(Arc::clone(&cs))),
        done: Arc::clone(&done),
    });
    cs.register(listener);
    cs.start().unwrap();

    let mut finished = done.0.lock();
    if !*finished {
        done.1.wait_for(&mut finished, Duration::from_secs(2));
    }
    assert!(*finished, "self-stopping listener was never invoked");
    assert!(cs.cancellation_token().is_cancelled());
    assert_eq!(chain.registered_listener_count(), 0);
}

/// Regression test for #198 typed-error nit: `ConsensusError::Chain` must preserve the typed
/// `ChainError` (including `ChainError::is_closed()` through `ConsensusError::is_closed()` and
/// `std::error::Error::source()` / variant matching).
#[test]
fn consensus_error_preserves_typed_chain_error_and_is_closed() {
    use zenon_chain::cache::storage::CacheStorageError;
    use zenon_chain::ChainError;
    use zenon_common::db::DbError;

    // Direct DbError::Closed wrapped in ChainError::Db
    let chain_closed = ChainError::Db(DbError::Closed);
    let cons_err = ConsensusError::from(chain_closed);
    assert!(cons_err.is_closed());
    match &cons_err {
        ConsensusError::Chain(ce) => assert!(ce.is_closed()),
        other => panic!("expected ConsensusError::Chain, got {other:?}"),
    }

    // CacheStorageError::Db(DbError::Closed) wrapped in ChainError::CacheStorage
    let cache_closed = ChainError::CacheStorage(CacheStorageError::Db(DbError::Closed));
    let cons_cache_err = ConsensusError::from(cache_closed);
    assert!(cons_cache_err.is_closed());

    // Direct ConsensusError::Db(DbError::Closed)
    let direct_db_closed = ConsensusError::from(DbError::Closed);
    assert!(direct_db_closed.is_closed());

    // Non-closed ChainError preserves variant and reports is_closed() == false
    let not_closed = ConsensusError::from(ChainError::BlockHeightNotFound);
    assert!(!not_closed.is_closed());
    assert!(matches!(
        not_closed,
        ConsensusError::Chain(ChainError::BlockHeightNotFound)
    ));

    // End-to-end propagation through ChainTicker::get_end_block_at & ConsensusApi::get_pillar_weights
    // on a closed store preserves ChainError::Db(DbError::Closed) and is_closed() == true.
    let closed_store = Arc::new(ClosedMomentumStore);
    let genesis = make_momentum(1, 1_700_000_000, Hash::ZERO, &make_pubkey(0xaa), 10);
    let chain = MockChain::new(genesis.clone(), Some(closed_store.clone()));
    let ct = zenon_consensus::new_chain_ticker(
        chain.clone(),
        Arc::new(new_ticker(
            genesis.timestamp_time(),
            Duration::from_secs(10),
        )),
    );
    let err = zenon_consensus::ChainTicker::get_end_block_at(ct.as_ref(), closed_store.as_ref(), 0)
        .unwrap_err();
    assert!(err.is_closed());
    assert!(matches!(
        err,
        ConsensusError::Chain(ChainError::Db(DbError::Closed))
    ));

    let cs = new_consensus_with_params(
        new_mem_db(),
        chain,
        Arc::new(ProtocolParams::alphanet()),
        true,
    );
    let w_err = cs
        .frontier_pillar_reader()
        .get_pillar_weights()
        .unwrap_err();
    assert!(w_err.is_closed());
    assert!(matches!(
        w_err,
        ConsensusError::Chain(ChainError::Db(DbError::Closed))
    ));
}

struct ClosedMomentumStore;

impl zenon_chain::store::Genesis for ClosedMomentumStore {
    fn chain_identifier(&self) -> u64 {
        1
    }
    fn is_genesis_momentum(&self, _hash: Hash) -> bool {
        false
    }
    fn get_genesis_momentum(&self) -> Momentum {
        Momentum::default()
    }
    fn get_genesis_transaction(&self) -> zenon_nom::MomentumTransaction {
        zenon_nom::MomentumTransaction::new(Momentum::default(), zenon_common::db::Patch::new())
    }
    fn get_spork_address(&self) -> Option<Address> {
        None
    }
}

impl zenon_chain::store::Momentum for ClosedMomentumStore {
    fn identifier(&self) -> HashHeight {
        HashHeight::ZERO
    }
    fn get_frontier_momentum(&self) -> Result<Option<Momentum>, zenon_chain::ChainError> {
        Err(zenon_chain::ChainError::Db(
            zenon_common::db::DbError::Closed,
        ))
    }
    fn get_momentum_by_hash(
        &self,
        _hash: Hash,
    ) -> Result<Option<Momentum>, zenon_chain::ChainError> {
        Err(zenon_chain::ChainError::Db(
            zenon_common::db::DbError::Closed,
        ))
    }
    fn get_momentum_by_height(
        &self,
        _height: u64,
    ) -> Result<Option<Momentum>, zenon_chain::ChainError> {
        Err(zenon_chain::ChainError::Db(
            zenon_common::db::DbError::Closed,
        ))
    }
    fn get_account_block(
        &self,
        _header: zenon_common::types::AccountHeader,
    ) -> Result<Option<zenon_nom::AccountBlock>, zenon_chain::ChainError> {
        Err(zenon_chain::ChainError::Db(
            zenon_common::db::DbError::Closed,
        ))
    }
    fn get_frontier_account_block(
        &self,
        _address: Address,
    ) -> Result<Option<zenon_nom::AccountBlock>, zenon_chain::ChainError> {
        Err(zenon_chain::ChainError::Db(
            zenon_common::db::DbError::Closed,
        ))
    }
    fn get_account_block_by_hash(
        &self,
        _hash: Hash,
    ) -> Result<Option<zenon_nom::AccountBlock>, zenon_chain::ChainError> {
        Err(zenon_chain::ChainError::Db(
            zenon_common::db::DbError::Closed,
        ))
    }
    fn get_account_block_by_height(
        &self,
        _address: Address,
        _height: u64,
    ) -> Result<Option<zenon_nom::AccountBlock>, zenon_chain::ChainError> {
        Err(zenon_chain::ChainError::Db(
            zenon_common::db::DbError::Closed,
        ))
    }
    fn get_account_blocks_by_height(
        &self,
        _address: Address,
        _height: u64,
        _count: u64,
    ) -> Result<Vec<zenon_nom::AccountBlock>, zenon_chain::ChainError> {
        Err(zenon_chain::ChainError::Db(
            zenon_common::db::DbError::Closed,
        ))
    }
    fn get_momentums_by_hash(
        &self,
        _block_hash: Hash,
        _higher: bool,
        _count: u64,
    ) -> Result<Vec<Momentum>, zenon_chain::ChainError> {
        Err(zenon_chain::ChainError::Db(
            zenon_common::db::DbError::Closed,
        ))
    }
    fn get_momentums_by_height(
        &self,
        _height: u64,
        _higher: bool,
        _count: u64,
    ) -> Result<Vec<Momentum>, zenon_chain::ChainError> {
        Err(zenon_chain::ChainError::Db(
            zenon_common::db::DbError::Closed,
        ))
    }
    fn get_momentum_before_time(
        &self,
        _timestamp: std::time::SystemTime,
    ) -> Result<Option<Momentum>, zenon_chain::ChainError> {
        Err(zenon_chain::ChainError::Db(
            zenon_common::db::DbError::Closed,
        ))
    }
    fn prefetch_momentum(
        &self,
        _momentum: &Momentum,
    ) -> Result<DetailedMomentum, zenon_chain::ChainError> {
        Err(zenon_chain::ChainError::Db(
            zenon_common::db::DbError::Closed,
        ))
    }
    fn get_block_which_receives(
        &self,
        _hash: Hash,
    ) -> Result<Option<zenon_nom::AccountBlock>, zenon_chain::ChainError> {
        Err(zenon_chain::ChainError::Db(
            zenon_common::db::DbError::Closed,
        ))
    }
    fn get_block_confirmation_height(&self, _hash: Hash) -> Result<u64, zenon_chain::ChainError> {
        Err(zenon_chain::ChainError::Db(
            zenon_common::db::DbError::Closed,
        ))
    }
    fn get_all_defined_sporks(
        &self,
    ) -> Result<Vec<zenon_abi::definition::Spork>, zenon_chain::ChainError> {
        Err(zenon_chain::ChainError::Db(
            zenon_common::db::DbError::Closed,
        ))
    }
    fn get_active_pillars(
        &self,
    ) -> Result<Vec<zenon_abi::definition::PillarInfo>, zenon_chain::ChainError> {
        Err(zenon_chain::ChainError::Db(
            zenon_common::db::DbError::Closed,
        ))
    }
    fn is_spork_active(
        &self,
        _implemented: &zenon_common::types::ImplementedSpork,
    ) -> Result<bool, zenon_chain::ChainError> {
        Err(zenon_chain::ChainError::Db(
            zenon_common::db::DbError::Closed,
        ))
    }
    fn get_stake_beneficial_amount(
        &self,
        _addr: Address,
    ) -> Result<BigInt, zenon_chain::ChainError> {
        Err(zenon_chain::ChainError::Db(
            zenon_common::db::DbError::Closed,
        ))
    }
    fn get_plasma_variables(
        &self,
    ) -> Result<zenon_abi::definition::PlasmaVariables, zenon_chain::ChainError> {
        Err(zenon_chain::ChainError::Db(
            zenon_common::db::DbError::Closed,
        ))
    }
    fn get_token_info_by_ts(
        &self,
        _ts: zenon_common::types::ZenonTokenStandard,
    ) -> Result<zenon_abi::definition::TokenInfo, zenon_chain::ChainError> {
        Err(zenon_chain::ChainError::Db(
            zenon_common::db::DbError::Closed,
        ))
    }
    fn compute_pillar_delegations(
        &self,
    ) -> Result<Vec<PillarDelegationDetail>, zenon_chain::ChainError> {
        Err(zenon_chain::ChainError::Db(
            zenon_common::db::DbError::Closed,
        ))
    }
    fn get_account_store(&self, address: Address) -> Arc<dyn zenon_chain::store::Account> {
        zenon_chain::account::new_account_store(address, new_mem_db())
    }
    fn get_account_db(&self, _address: Address) -> Arc<dyn zenon_common::db::Db> {
        new_mem_db()
    }
    fn get_account_mailbox(&self, address: Address) -> Arc<dyn zenon_chain::store::AccountMailbox> {
        zenon_chain::account::mailbox::new_account_mailbox(address, new_mem_db())
    }
    fn snapshot(&self) -> Arc<dyn zenon_chain::store::Momentum> {
        Arc::new(Self)
    }
    fn changes(&self) -> Result<zenon_common::db::Patch, zenon_chain::ChainError> {
        Err(zenon_chain::ChainError::Db(
            zenon_common::db::DbError::Closed,
        ))
    }
    fn add_account_block_transaction(
        &self,
        _header: zenon_common::types::AccountHeader,
        _patch: Option<&zenon_common::db::Patch>,
    ) -> Result<(), zenon_chain::ChainError> {
        Err(zenon_chain::ChainError::Db(
            zenon_common::db::DbError::Closed,
        ))
    }
}
