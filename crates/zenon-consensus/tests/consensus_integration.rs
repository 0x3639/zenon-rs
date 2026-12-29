//! End-to-end tests for `ElectionManager`, `PointsImpl`, `ConsensusApi`, `SealVerifier`,
//! `FinalityWatermark`, and `ConsensusImpl`.
//!
//! Covers:
//! - `ElectionManager`: proof-time selection, DB caching, `ElectionBeforeGenesis`, `InsertMomentum`
//!   pre-warming, `DeleteMomentum`, missing store & name-lookup errors, the walk of an epoch.
//! - `PointsImpl`: DB binary-search restart recovery (`last_completed_period` & `last_completed_epoch`),
//!   `InsertMomentum` point precomputation, `GetPillarWeights` (tick 0 and tick > 0), `EpochStats`,
//!   and `GetPillarDelegationsByEpoch` multi-tick averaging.
//! - `ConsensusImpl`: `Start`/`Stop` listener registration (`points` + `election_manager`),
//!   `slot_at`, `VerifyMomentumProducer`, `VerifyMomentumProducerAt` (including fork branches),
//!   `GetMomentumProducer`, `FrontierPillarReader`, `FixedPillarReader`, `FixedPillarReaderForStore`,
//!   and parallel isolated `ProtocolParams` instances.
//! - `SealVerifier`: concrete `LegacyDposV1` valid/invalid producer & PR #350 bad key/sig lengths.
//! - `FinalityWatermark`: default-`0` preserving Go's 30-deep reorg cap & nonzero floor clamping pops.

#![forbid(unsafe_code)]

mod common;

use std::collections::HashMap;
use std::error::Error as _;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use zenon_chain::{ChainError, MomentumEventListener};
use zenon_common::crypto::{ed25519_public_key, ed25519_sign};
use zenon_common::fs_lock::ScratchDir;
use zenon_common::logs::SaveLogs;
use zenon_common::math::I512;
use zenon_common::params::{ConsensusConfig, ProtocolParams};
use zenon_common::storage::KvError;
use zenon_common::sync::Mutex;
use zenon_common::ticker::{new_ticker, Ticker};
use zenon_common::time::{unix_secs_to_system_time, MockClock};
use zenon_common::types::{
    pub_key_to_address, Address, Hash, HashHeight, PillarDelegation, PillarDelegationDetail,
    ZNN_TOKEN_STANDARD,
};
use zenon_consensus::chain_ticker::{ConsensusChain, ConsensusMomentumStore, DelegationStepper};
use zenon_consensus::seal_verifier::SealError;
use zenon_consensus::storage::{
    new_consensus_db, new_empty_point, new_in_memory_consensus_db, ElectionData, ProducerDetail,
    PREFIX_PERIOD_POINT,
};
use zenon_consensus::{
    new_consensus_with_params, Consensus, ConsensusError, ConsensusVerifier, ElectionManager,
    ElectionReader, PointsImpl, ProducerEvent, SealVerifier,
};
use zenon_nom::{DetailedMomentum, Momentum};
use zenon_store::{
    MemEngine, MomentumCommitInput, Patch, StateBackend, StoreConfig, StoreError, VersionedStore,
};

use crate::common::{InMemoryMomentumStore, MockChain};

fn make_pubkey(tag: u8) -> Vec<u8> {
    let mut k = vec![0u8; 32];
    k[0] = tag;
    k
}

fn make_delegation(name: &str, key: &[u8], weight: i64) -> PillarDelegationDetail {
    let addr = pub_key_to_address(key);
    let mut backers = HashMap::new();
    backers.insert(addr, I512::from_i64(weight));
    PillarDelegationDetail::new(name, addr, I512::from_i64(weight), backers)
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

fn make_signed_momentum(
    height: u64,
    ts_unix: u64,
    prev: Hash,
    seed: &[u8; 32],
    data: &[u8],
) -> Momentum {
    let pk = ed25519_public_key(seed);
    let mut m = Momentum {
        version: 1,
        chain_identifier: 1,
        previous_hash: prev,
        height,
        timestamp_unix: ts_unix,
        timestamp: Some(unix_secs_to_system_time(ts_unix as i64)),
        data: data.to_vec(),
        public_key: pk.to_vec(),
        ..Default::default()
    };
    m.hash = m.compute_hash();
    m.signature = ed25519_sign(seed, m.hash.bytes()).to_vec();
    m
}

fn mem_backend() -> Arc<dyn StateBackend> {
    Arc::new(MemEngine::new())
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

    let db = new_in_memory_consensus_db(16, 16);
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
                I512::from_i64(100),
            )],
        ),
    )
    .unwrap();
    // Tick 3 uses proofTime = end(1) = genesis + 12s => proofBlock = m2 (at genesis + 6s)
    let err = em.election_by_tick(3).unwrap_err();
    assert!(matches!(err, ConsensusError::PillarNameLookupFailed(a) if a == unknown_addr));
}

/// A chain whose delegations can only be had by walking down, and which notes what is asked for.
struct WalkedStore {
    chain: Arc<InMemoryMomentumStore>,
    walks: Arc<Mutex<Vec<Vec<u64>>>>,
    details: DetailsAt,
}

type DetailsAt = Arc<dyn Fn(u64) -> Vec<PillarDelegationDetail> + Send + Sync>;

impl ConsensusMomentumStore for WalkedStore {
    fn get_frontier_momentum(&self) -> Result<Option<Momentum>, ChainError> {
        self.chain.get_frontier_momentum()
    }

    fn get_momentums_by_height(
        &self,
        height: u64,
        higher: bool,
        count: u64,
    ) -> Result<Vec<Momentum>, ChainError> {
        self.chain.get_momentums_by_height(height, higher, count)
    }

    fn get_momentum_before_time(
        &self,
        timestamp: SystemTime,
    ) -> Result<Option<Momentum>, ChainError> {
        self.chain.get_momentum_before_time(timestamp)
    }

    fn compute_pillar_delegations(&self) -> Result<Vec<PillarDelegationDetail>, ChainError> {
        panic!("only the walk may be asked");
    }

    fn delegation_stepper(&self) -> Option<Box<dyn DelegationStepper>> {
        self.walks.lock().push(Vec::new());
        let walk = Walk(Arc::clone(&self.walks), Arc::clone(&self.details));
        Some(Box::new(walk))
    }
}

struct Walk(Arc<Mutex<Vec<Vec<u64>>>>, DetailsAt);

impl DelegationStepper for Walk {
    fn pillar_delegations_at(
        &mut self,
        identifier: HashHeight,
    ) -> Result<Option<Vec<PillarDelegationDetail>>, ChainError> {
        let height = identifier.height;
        self.0.lock().last_mut().unwrap().push(height);
        Ok(Some(self.1(height)))
    }
}

/// What an epoch needs and is not in memory comes out of one walk, which goes down only: a step
/// back up would undo everything again (`LegacyDposV1.GetPillarDelegationsByEpoch`).
#[test]
fn the_delegations_of_an_epoch_take_one_walk_down() {
    let start = 1_700_000_000u64;
    let key = make_pubkey(1);
    // Ticks of 6 s. The proofs of ticks 0 to 5 are at heights 1, 1, 2, 2, 3, 4.
    let mut momentums = vec![make_momentum(1, start, Hash::ZERO, &key, 1)];
    for (height, time) in [(2, 3), (3, 13), (4, 20), (5, 40)] {
        let previous = momentums.last().unwrap().hash;
        momentums.push(make_momentum(height, start + time, previous, &key, 1));
    }
    let bare = InMemoryMomentumStore::new(momentums.clone(), Vec::new());
    let config = ConsensusConfig {
        block_time: 2,
        node_count: 3,
        rand_count: 1,
        counting_zts: ZNN_TOKEN_STANDARD,
    };

    // The store that is asked about can walk, or only the one of the chain can.
    for pinned_can_walk in [true, false] {
        let walks = Arc::new(Mutex::new(Vec::new()));
        let walked = Arc::new(WalkedStore {
            chain: Arc::clone(&bare),
            walks: Arc::clone(&walks),
            details: Arc::new(|height| {
                let weight = 100 * height as i64;
                vec![make_delegation("a", &make_pubkey(1), weight)]
            }),
        });
        // It has no store for a single momentum.
        let (live, pinned): (
            Arc<dyn ConsensusMomentumStore>,
            Arc<dyn ConsensusMomentumStore>,
        ) = if pinned_can_walk {
            (bare.clone(), walked)
        } else {
            (walked, bare.clone())
        };
        let chain = MockChain::new(momentums[0].clone(), Some(live));
        let db = new_in_memory_consensus_db(16, 16);
        let em = ElectionManager::new_with_config(chain, db, config);

        let epoch = |ticks| em.epoch_delegations_at(Some(&*pinned), 0, ticks);
        let weight = epoch(6).unwrap().unwrap()["a"].delegation.weight;
        assert_eq!(weight, I512::from_i64((1 + 1 + 2 + 2 + 3 + 4) * 100 / 6));
        assert_eq!(*walks.lock(), [[4, 3, 2, 1]]);

        // Now they are in memory.
        epoch(5).unwrap().unwrap();
        assert_eq!(walks.lock().len(), 1);
    }
}

/// The rewards of an epoch are paid an hour or a day after it, and need the delegations at each of
/// its 288 ticks. They are in memory still. Once they are not, the walk gives the same.
#[test]
fn the_delegations_of_the_last_two_epochs_are_kept() {
    const EPOCH: u64 = 288;
    let start = 1_700_000_000u64;
    let key = make_pubkey(1);
    // Ticks of 6 s with a momentum each. The proofs of an epoch are at heights 1, 1, 1, 2, 3, ...
    let mut momentums = vec![make_momentum(1, start, Hash::ZERO, &key, 1)];
    for height in 2..=2 * EPOCH + 4 {
        let previous = momentums.last().unwrap().hash;
        momentums.push(make_momentum(
            height,
            start + 6 * (height - 1),
            previous,
            &key,
            1,
        ));
    }
    let details = |height: u64| {
        let mut detail = make_delegation("a", &make_pubkey(1), 100 * height as i64);
        detail
            .backers
            .insert(Address([7; 20]), I512::from_u64(height / 10));
        vec![detail]
    };
    let config = ConsensusConfig {
        block_time: 2,
        node_count: 3,
        rand_count: 1,
        counting_zts: ZNN_TOKEN_STANDARD,
    };
    let sum_after = |inserted: u64| {
        let walks = Arc::new(Mutex::new(Vec::new()));
        let walked = Arc::new(WalkedStore {
            chain: InMemoryMomentumStore::new(momentums.clone(), Vec::new()),
            walks: Arc::clone(&walks),
            details: Arc::new(details),
        });
        let chain = MockChain::new(momentums[0].clone(), Some(walked.clone()));
        for momentum in &momentums {
            let one = InMemoryMomentumStore::new(Vec::new(), details(momentum.height));
            chain.put_store(momentum.identifier(), one);
        }
        let em =
            ElectionManager::new_with_config(chain, new_in_memory_consensus_db(16, 16), config);
        for momentum in &momentums[1..inserted as usize] {
            em.insert_momentum(&DetailedMomentum::new(momentum.clone(), Vec::new()));
        }
        let sum = em.epoch_delegations_at(Some(&*walked), 0, EPOCH);
        let walks = walks.lock().clone();
        (sum.unwrap().unwrap(), walks)
    };

    // The last momentum ends the tick of the one before.
    let (sum, walks) = sum_after(2 * EPOCH + 1);
    assert_eq!(walks, Vec::<Vec<u64>>::new());
    assert_eq!(sum_after(2 * EPOCH + 4), (sum.clone(), vec![vec![3, 2, 1]]));
    let all: Vec<u64> = (1..EPOCH - 1).rev().collect();
    assert_eq!(sum_after(1), (sum.clone(), vec![all]));

    let heights = || [1, 1].into_iter().chain(1..EPOCH - 1);
    let mean = |sum: u64| I512::from_u64(sum / EPOCH);
    assert_eq!(
        sum["a"].delegation.weight,
        mean(heights().map(|h| 100 * h).sum())
    );
    let of_other = sum["a"].backers[&Address([7; 20])];
    assert_eq!(of_other, mean(heights().map(|h| h / 10).sum()));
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

    let raw_db = mem_backend();
    let cs = new_consensus_with_params(
        Arc::clone(&raw_db),
        chain.clone() as Arc<dyn ConsensusChain>,
        Arc::clone(&params),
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
    assert_eq!(weights.get("alpha"), Some(&I512::from_i64(5000)));
    assert_eq!(weights.get("beta"), Some(&I512::from_i64(3000)));

    let stats0 = reader
        .epoch_stats(0)
        .expect("epoch_stats(0)")
        .expect("epoch 0 finished");
    assert_eq!(stats0.epoch, 0);
    assert_eq!(stats0.total_blocks, 2); // m2 (tick 0) + m3 (tick 1)
    assert_eq!(stats0.total_weight, I512::from_i64(8000));

    // Future epoch 5 returns Ok(None)
    assert!(reader.epoch_stats(5).unwrap().is_none());

    // GetPillarDelegationsByEpoch averages across 2 period ticks
    let ep_delegs = reader
        .get_pillar_delegations_by_epoch(0)
        .expect("delegations by epoch");
    assert_eq!(ep_delegs["alpha"].delegation.weight, I512::from_i64(5000));
    assert_eq!(ep_delegs["beta"].delegation.weight, I512::from_i64(3000));

    // Restarting PointsImpl against the SAME DB must recover last_completed_period == 1 via binary search!
    let cdb2 = new_consensus_db(Arc::clone(&raw_db), 16, 16);
    let em2 = ElectionManager::new_with_config(
        chain.clone() as Arc<dyn ConsensusChain>,
        Arc::clone(&cdb2),
        params.consensus_config,
    );
    let epoch_ticker = Arc::new(new_ticker(genesis.timestamp_time(), params.epoch_duration));
    let pts2 = PointsImpl::new(
        em2,
        epoch_ticker,
        chain.clone() as Arc<dyn ConsensusChain>,
        cdb2,
    );
    assert_eq!(pts2.last_completed_period(), 1);
    assert_eq!(pts2.last_completed_epoch(), -1); // (1 / 2) - 1 == -1 matching Go points.go:62

    // Also test DB binary search when ticks 0..=5 exist (period=5, epoch = (5/2)-1 = 1)
    let cdb3 = new_in_memory_consensus_db(16, 16);
    for t in 0u64..=5 {
        let mut pt = new_empty_point(Hash::new(&t.to_be_bytes()));
        pt.pillars.insert(
            "alpha".to_string(),
            ProducerDetail::new(1, 1, I512::from_i64(100)),
        );
        cdb3.store_point_by_height(PREFIX_PERIOD_POINT, t, &pt)
            .unwrap();
    }
    let em3 = ElectionManager::new_with_config(
        chain.clone() as Arc<dyn ConsensusChain>,
        Arc::clone(&cdb3),
        params.consensus_config,
    );
    let epoch_ticker3 = Arc::new(new_ticker(genesis.timestamp_time(), params.epoch_duration));
    let pts3 = PointsImpl::new(
        em3,
        epoch_ticker3,
        chain.clone() as Arc<dyn ConsensusChain>,
        cdb3,
    );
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

    let cs = new_consensus_with_params(mem_backend(), chain.clone(), params);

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

/// A pillar asks four times a second whose slot it is. The answer is that of the present frontier,
/// also in the middle of a tick, and there is nothing in the log if there is none.
#[test]
fn a_slot_is_that_of_the_present_frontier() {
    const GENESIS: u64 = 1_700_000_000;
    let (key_a, key_b) = (make_pubkey(0x41), make_pubkey(0x42));
    let genesis = make_momentum(1, GENESIS, Hash::ZERO, &key_a, 0);
    let on_branch = |name: &str, key: &[u8], tag: u8| {
        let second = make_momentum(2, GENESIS + 2, genesis.hash, key, tag);
        InMemoryMomentumStore::new(
            vec![genesis.clone(), second],
            vec![make_delegation(name, key, 100)],
        )
    };
    let branches = [
        ("pillar-a", &key_a, on_branch("pillar-a", &key_a, 0xa)),
        ("pillar-b", &key_b, on_branch("pillar-b", &key_b, 0xb)),
    ];
    let chain = MockChain::new(genesis.clone(), None);
    for (_, _, store) in &branches {
        let frontier = store.momentums[1].identifier();
        chain.put_store(
            frontier,
            Arc::clone(store) as Arc<dyn ConsensusMomentumStore>,
        );
    }
    let params = ProtocolParams::alphanet().with_consensus_config(ConsensusConfig {
        block_time: 2,
        node_count: 2,
        rand_count: 1,
        counting_zts: ZNN_TOKEN_STANDARD,
    });
    let consensus =
        new_consensus_with_params(mem_backend(), Arc::clone(&chain) as _, Arc::new(params));
    let after = |ms: u64| unix_secs_to_system_time(GENESIS as i64) + Duration::from_millis(ms);

    let none = consensus.slot_at(after(8_000));
    assert!(matches!(none, Ok(None)), "without a frontier: {none:?}");
    // The third tick begins after 8 s, and its proof time is the end of the first one.
    for (name, key, store) in branches {
        chain.set_live(Some(store));
        for (ms, start) in [(8_000, 8), (9_999, 8), (10_000, 10), (11_999, 10)] {
            let slot = consensus.slot_at(after(ms)).unwrap().expect("a slot");
            let expected = ProducerEvent {
                start_time: after(1_000 * start),
                end_time: after(1_000 * (start + 2)),
                producer: pub_key_to_address(key),
                name: name.into(),
            };
            assert_eq!(slot, expected, "after {ms} ms");
        }
    }
    let early = genesis.timestamp_time() - Duration::from_millis(1);
    assert!(matches!(consensus.slot_at(early), Ok(None)));

    let far = consensus.slot_at(unix_secs_to_system_time(i64::MAX));
    assert!(matches!(far, Err(ConsensusError::ElectionTickOverflow(_))));

    chain.set_live(Some(InMemoryMomentumStore::new(Vec::new(), Vec::new())));
    let (unresolved, lines) = SaveLogs::of(|| consensus.slot_at(after(8_000)));
    assert!(matches!(
        unresolved,
        Err(ConsensusError::NoBlockBeforeTime(_))
    ));
    assert_eq!(lines, "");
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

    let cs_fast = new_consensus_with_params(mem_backend(), chain.clone(), params_fast);
    let cs_slow = new_consensus_with_params(mem_backend(), chain, params_slow);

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

/// Regression test for #189 Finding 2: large ticks (e.g. `1 << 55`) and times near `i64::MAX` must
/// return `Err` instead of panicking on `SystemTime + Duration` overflow in
/// `generate_producer_events` / `gen_proof_time`. For the timestamp of a momentum, which anybody
/// may choose, there is an answer.
#[test]
fn extreme_ticks_and_untrusted_timestamps_do_not_panic() {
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
    let cs = new_consensus_with_params(mem_backend(), chain, params);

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

    // Untrusted momentum with timestamp_unix near i64::MAX (within 5s of ceiling), or at u64::MAX
    // (signed i64 = -1 < genesis). Neither is on the grid of the slots.
    for ts_unix in [(i64::MAX - 5) as u64, u64::MAX] {
        let bad_m = make_momentum(2, ts_unix, genesis.hash, &key_a, 7);
        assert!(!cs.verify_momentum_producer(&bad_m).unwrap());
        let pinned = cs.verify_momentum_producer_at(genesis.identifier(), &bad_m);
        assert!(!pinned.unwrap());
    }
    assert!(matches!(
        cs.get_momentum_producer(unix_secs_to_system_time(i64::MAX - 5)),
        Err(ConsensusError::ElectionTickOverflow(_))
    ));
}

/// Whoever sends a momentum chooses its timestamp, and it has a slot like any other one, also if no
/// clock can say it (`TestVerifySlotProducerOnGridVsOffGrid`, `election.Ticker`). The last second
/// of all is in none: the tick it would be in has no end.
#[test]
fn a_slot_has_its_producer_however_far_ahead_it_is() {
    // `u64::MAX` is on the grid of this genesis.
    const GENESIS: u64 = 1_700_000_005;
    const CEILING: u64 = i64::MAX as u64;
    let (elected, stranger) = (make_pubkey(0x51), make_pubkey(0x52));
    let genesis = make_momentum(1, GENESIS, Hash::ZERO, &elected, 0);
    let store = InMemoryMomentumStore::new(
        vec![genesis.clone()],
        vec![make_delegation("pillar", &elected, 100)],
    );
    let chain = MockChain::new(genesis.clone(), Some(store.clone()));
    chain.put_store(genesis.identifier(), store);
    let params = Arc::new(ProtocolParams::alphanet());
    let consensus = new_consensus_with_params(mem_backend(), chain, params);
    let is_elected = |ts_unix: u64, key: &[u8]| {
        let momentum = make_momentum(2, ts_unix, genesis.hash, key, 0);
        let live = consensus.verify_momentum_producer(&momentum).unwrap();
        let pinned = consensus.verify_momentum_producer_at(genesis.identifier(), &momentum);
        assert_eq!(live, pinned.unwrap(), "{ts_unix}");
        live
    };
    for start in [
        GENESIS + 10,
        GENESIS + 1_000_000_000,
        CEILING - 12,
        CEILING - 2,
        CEILING + 8,
        u64::MAX - 10,
    ] {
        assert!(is_elected(start, &elected), "{start}");
        assert!(!is_elected(start, &stranger), "{start}");
        for between in start + 1..start + 10 {
            assert!(!is_elected(between, &elected), "{between}");
        }
    }
    assert!(!is_elected(u64::MAX, &elected));
}

/// The producer of a slot is the one of the schedule of its tick, which changes with the momentum
/// that the election looks at.
#[test]
fn the_producer_of_a_slot_is_the_one_of_the_schedule() {
    const GENESIS: u64 = 1_700_000_000;
    let keys: Vec<Vec<u8>> = (0x61..0x66).map(make_pubkey).collect();
    let delegations: Vec<PillarDelegationDetail> = keys
        .iter()
        .enumerate()
        .map(|(i, key)| make_delegation(&format!("pillar-{i}"), key, 100 + i as i64))
        .collect();
    let mut momentums = vec![make_momentum(1, GENESIS, Hash::ZERO, &keys[0], 0)];
    for height in 2..=30 {
        let previous = momentums.last().unwrap().hash;
        let ts_unix = GENESIS + 2 * (height - 1);
        momentums.push(make_momentum(height, ts_unix, previous, &keys[0], 0));
    }
    let chain = MockChain::new(momentums[0].clone(), None);
    let store = InMemoryMomentumStore::new(momentums.clone(), delegations);
    for momentum in &momentums {
        chain.put_store(
            momentum.identifier(),
            Arc::clone(&store) as Arc<dyn ConsensusMomentumStore>,
        );
    }
    let config = ConsensusConfig {
        block_time: 2,
        node_count: 5,
        rand_count: 2,
        counting_zts: ZNN_TOKEN_STANDARD,
    };
    let db = new_in_memory_consensus_db(16, 16);
    let elections = ElectionManager::new_with_config(chain, db, config);

    let mut schedules = Vec::new();
    for tick in 0..8 {
        let schedule = elections.election_by_tick_at(Some(&*store), tick).unwrap();
        let producers: Vec<Address> = (0..5)
            .map(|slot| {
                let start = GENESIS + 10 * tick + 2 * slot;
                elections.slot_producer_at(Some(&*store), start).unwrap()
            })
            .collect();
        let expected: Vec<Address> = schedule.producers.iter().map(|p| p.producer).collect();
        assert_eq!(producers, expected, "tick {tick}");
        schedules.push(producers);
    }
    // Ticks 0 and 1 look at the genesis momentum, and each later one at another momentum.
    assert_eq!(schedules[0], schedules[1]);
    schedules.dedup();
    assert_eq!(schedules.len(), 7);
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
        let cs = new_consensus_with_params(mem_backend(), chain.clone(), params);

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

/// Regression test for #198 typed-error nit: `ConsensusError::Chain` must preserve the typed
/// `ChainError` (including `ChainError::is_closed()` through `ConsensusError::is_closed()` and
/// `std::error::Error::source()` / variant matching).
#[test]
fn consensus_error_preserves_typed_chain_error_and_is_closed() {
    // Direct StoreError::Closed wrapped in ChainError::Store
    let chain_store_closed = ChainError::Store(StoreError::Closed);
    let cons_err = ConsensusError::from(chain_store_closed);
    assert!(cons_err.is_closed());
    assert!(cons_err.source().is_some());
    match &cons_err {
        ConsensusError::Chain(ce) => assert!(ce.is_closed()),
        other => panic!("expected ConsensusError::Chain, got {other:?}"),
    }

    // KvError::Closed wrapped in ChainError::Kv
    let kv_closed = ChainError::Kv(KvError::Closed);
    let cons_kv_err = ConsensusError::from(kv_closed);
    assert!(cons_kv_err.is_closed());

    // Shared(StoreError::Closed) wrapped in ChainError::Shared
    let shared_closed = ChainError::Shared(Arc::new(ChainError::Store(StoreError::Closed)));
    let cons_shared_err = ConsensusError::from(shared_closed);
    assert!(cons_shared_err.is_closed());

    // ChainError::CacheStopped preserves typed is_cache_stopped() through ConsensusError::Chain
    let cache_stopped = ChainError::cache_stopped();
    let cons_cache_err = ConsensusError::from(cache_stopped);
    match &cons_cache_err {
        ConsensusError::Chain(ce) => assert!(ce.is_cache_stopped()),
        other => panic!("expected ConsensusError::Chain, got {other:?}"),
    }

    // Direct ConsensusError::Store(StoreError::Closed)
    let direct_store_closed = ConsensusError::from(StoreError::Closed);
    assert!(direct_store_closed.is_closed());

    // Non-closed ChainError preserves variant and reports is_closed() == false
    let not_closed = ConsensusError::from(ChainError::BlockHeightNotFound);
    assert!(!not_closed.is_closed());
    assert!(matches!(
        not_closed,
        ConsensusError::Chain(ChainError::BlockHeightNotFound)
    ));

    // End-to-end propagation through ChainTicker::get_end_block_at & ConsensusApi::get_pillar_weights
    // on a closed store preserves ChainError::Store(StoreError::Closed) and is_closed() == true.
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
        ConsensusError::Chain(ChainError::Store(StoreError::Closed))
    ));

    let cs = new_consensus_with_params(mem_backend(), chain, Arc::new(ProtocolParams::alphanet()));
    let w_err = cs
        .frontier_pillar_reader()
        .get_pillar_weights()
        .unwrap_err();
    assert!(w_err.is_closed());
    assert!(matches!(
        w_err,
        ConsensusError::Chain(ChainError::Store(StoreError::Closed))
    ));
}

struct ClosedMomentumStore;

impl ConsensusMomentumStore for ClosedMomentumStore {
    fn get_frontier_momentum(&self) -> Result<Option<Momentum>, ChainError> {
        Err(ChainError::Store(StoreError::Closed))
    }

    fn get_momentums_by_height(
        &self,
        _height: u64,
        _higher: bool,
        _count: u64,
    ) -> Result<Vec<Momentum>, ChainError> {
        Err(ChainError::Store(StoreError::Closed))
    }

    fn get_momentum_before_time(
        &self,
        _timestamp: SystemTime,
    ) -> Result<Option<Momentum>, ChainError> {
        Err(ChainError::Store(StoreError::Closed))
    }

    fn compute_pillar_delegations(&self) -> Result<Vec<PillarDelegationDetail>, ChainError> {
        Err(ChainError::Store(StoreError::Closed))
    }
}

/// Phase 3 §6.3 concrete `SealVerifier` integration test:
/// verifies `LegacyDposV1` valid/invalid producer across live & forked branches plus PR #350
/// non-canonical public-key/signature lengths (`0`, `31`, `33`, `63`, `65` -> `SealError` cleanly,
/// never panicking).
#[test]
fn seal_verifier_legacy_dpos_v1_valid_invalid_and_pr350_lengths() {
    let genesis_unix = 1_700_000_000u64;
    let seed_a = [0x11u8; 32];
    let seed_b = [0x22u8; 32];
    let pk_a = ed25519_public_key(&seed_a);
    let pk_b = ed25519_public_key(&seed_b);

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

    let genesis = make_signed_momentum(1, genesis_unix, Hash::ZERO, &seed_a, b"genesis");
    let h2_a = make_signed_momentum(2, genesis_unix + 2, genesis.hash, &seed_a, b"a2");
    let h2_b = make_signed_momentum(2, genesis_unix + 2, genesis.hash, &seed_b, b"b2");

    let store_a = InMemoryMomentumStore::new(
        vec![genesis.clone(), h2_a.clone()],
        vec![make_delegation("pillar-a", &pk_a, 1000)],
    );
    let store_b = InMemoryMomentumStore::new(
        vec![genesis.clone(), h2_b.clone()],
        vec![make_delegation("pillar-b", &pk_b, 2000)],
    );

    let chain = MockChain::new(genesis.clone(), Some(store_a.clone()));
    chain.put_store(h2_a.identifier(), store_a.clone());
    chain.put_store(h2_b.identifier(), store_b.clone());

    let cs = new_consensus_with_params(mem_backend(), chain, params);
    let verifier = cs.seal_verifier();

    // Tick 2 slot 0 = genesis + 8s; proof block is h2 (branch A -> pillar-a, branch B -> pillar-b).
    let slot_ts = genesis_unix + 8;
    let valid_a = make_signed_momentum(3, slot_ts, h2_a.hash, &seed_a, b"slot-a");
    let valid_b = make_signed_momentum(3, slot_ts, h2_b.hash, &seed_b, b"slot-b");

    // 1. Valid signed momentum accepted on its elected branch; rejected as ProducerInvalid on other branch.
    verifier.verify_seal(&valid_a).expect("valid_a on live A");
    assert!(matches!(
        verifier.verify_seal(&valid_b),
        Err(SealError::ProducerInvalid { expected, got })
            if expected == pub_key_to_address(&pk_a) && got == pub_key_to_address(&pk_b)
    ));
    verifier
        .verify_seal_at(h2_b.identifier(), &valid_b)
        .expect("valid_b on pinned fork B");
    assert!(matches!(
        verifier.verify_seal_at(h2_b.identifier(), &valid_a),
        Err(SealError::ProducerInvalid { expected, got })
            if expected == pub_key_to_address(&pk_b) && got == pub_key_to_address(&pk_a)
    ));

    // 2. Hash tampering -> SealError::HashInvalid.
    let mut bad_hash = valid_a.clone();
    bad_hash.hash = Hash([0xFF; 32]);
    assert!(matches!(
        SealVerifier::verify_static_seal(&bad_hash),
        Err(SealError::HashInvalid { .. })
    ));

    // 3. Empty signature / empty public key -> SignatureMissing / PublicKeyMissing.
    let mut no_sig = valid_a.clone();
    no_sig.signature.clear();
    assert!(matches!(
        SealVerifier::verify_static_seal(&no_sig),
        Err(SealError::SignatureMissing)
    ));

    let mut no_pk = valid_a.clone();
    no_pk.public_key.clear();
    assert!(matches!(
        SealVerifier::verify_static_seal(&no_pk),
        Err(SealError::PublicKeyMissing)
    ));

    // 4. PR #350 strict length classification: bad pubkey lengths (31, 33) and bad sig lengths
    //    (63, 65) + bit-flipped 64B sig MUST return SealError::SignatureInvalid without panicking.
    for bad_pk_len in [1usize, 31, 33, 64] {
        let mut m = valid_a.clone();
        m.public_key = vec![0x42; bad_pk_len];
        assert!(
            matches!(verifier.verify_seal(&m), Err(SealError::SignatureInvalid)),
            "expected SignatureInvalid for pubkey len {bad_pk_len}"
        );
    }
    for bad_sig_len in [1usize, 63, 65, 96] {
        let mut m = valid_a.clone();
        m.signature = vec![0x42; bad_sig_len];
        assert!(
            matches!(verifier.verify_seal(&m), Err(SealError::SignatureInvalid)),
            "expected SignatureInvalid for sig len {bad_sig_len}"
        );
    }
    let mut flipped_sig = valid_a.clone();
    flipped_sig.signature[0] ^= 0x01;
    assert!(matches!(
        verifier.verify_seal(&flipped_sig),
        Err(SealError::SignatureInvalid)
    ));
}

/// Phase 3 `FinalityWatermark` integration test on real persistent `VersionedStore::open_redb`:
/// - Default `finalized_height == 0` preserves Go's exact `30`-deep reorg window (`40 -> 10` allowed).
/// - Raising `finalized_height > 0` monotonically clamps `pop_to(target < finalized_height)` with
///   `StoreError::Finalized { requested, finalized }`, while allowing `pop_to(finalized_height)`.
#[test]
fn finality_watermark_default_zero_preserves_30_deep_cap_and_nonzero_clamps_pop() {
    const GO_MAX_REORG_DEPTH: u64 = 30;

    let dir = ScratchDir::new("zenon_consensus_finality_watermark").expect("scratch dir");
    let mut store =
        VersionedStore::open_redb(dir.path(), StoreConfig::default()).expect("open redb store");

    let commit_range = |store: &mut VersionedStore, from: u64, to: u64| {
        let mut prev = if from == 1 {
            Hash::ZERO
        } else {
            store.frontier_view().frontier().hash
        };
        for h in from..=to {
            let m = make_momentum(h, 1_700_000_000 + h * 10, prev, &make_pubkey(0xCC), 0xF1);
            let proto = m.serialize().expect("serialize momentum");
            store
                .stage_momentum(MomentumCommitInput {
                    identifier: m.identifier(),
                    momentum_proto: proto,
                    nom_patch: Patch::new(),
                    chain_cache_patch: Patch::new(),
                    consensus_ops: Vec::new(),
                    meta_ops: Vec::new(),
                })
                .expect("stage momentum");
            prev = m.hash;
        }
        store.drain().expect("drain momentums");
    };

    commit_range(&mut store, 1, 40);
    assert_eq!(store.frontier_view().frontier().height, 40);

    // 1. Default `finalized_height == 0`: Go's exact 30-deep reorg cap applies unchanged
    //    (depth 30 -> 40 - 30 = 10 allowed; depth 31 -> 40 - 31 = 9 rejected by 30-deep policy).
    let tip = store.frontier_view().frontier().height;
    let watermark = store.finality();
    assert_eq!(watermark.get(), 0);
    assert!(watermark.check_pop(10).is_ok());
    assert!(tip - 10 <= GO_MAX_REORG_DEPTH);
    assert!(tip - 9 > GO_MAX_REORG_DEPTH);

    // Actually pop 30 momentums (40 -> 10) under default finalized_height == 0!
    store
        .pop_to(10)
        .expect("30-deep pop_to(10) allowed when finalized == 0");
    assert_eq!(store.frontier_view().frontier().height, 10);

    // Re-commit heights 11..=40 to test nonzero finality watermark clamping.
    commit_range(&mut store, 11, 40);
    assert_eq!(store.frontier_view().frontier().height, 40);

    // 2. Monotonic watermark advancement: advance(25) -> 25; advance(20) MUST NOT regress (< 25).
    assert_eq!(watermark.advance(25), 25);
    assert_eq!(watermark.advance(20), 25);
    assert_eq!(watermark.get(), 25);

    // 3. Reorg below finalized_height=25 (even though depth 40-24=16 <= 30!) MUST fail with Finalized.
    let err = store
        .pop_to(24)
        .expect_err("pop_to(24) below finalized_height=25 must fail");
    assert!(
        matches!(
            err,
            StoreError::Finalized {
                requested: 24,
                finalized: 25
            }
        ),
        "expected StoreError::Finalized {{ requested: 24, finalized: 25 }}, got {err:?}"
    );
    assert_eq!(store.frontier_view().frontier().height, 40);

    // 4. Reorg landing AT finalized_height=25 (depth 15 <= 30) succeeds cleanly!
    store
        .pop_to(25)
        .expect("pop_to(25) at finalized_height=25 must succeed");
    assert_eq!(store.frontier_view().frontier().height, 25);

    // 5. Further single pop (25 -> 24) MUST also be blocked by finalized_height=25!
    let pop_err = store
        .pop()
        .expect_err("pop() below finalized_height=25 must fail");
    assert!(
        matches!(
            pop_err,
            StoreError::Finalized {
                requested: 24,
                finalized: 25
            }
        ),
        "expected StoreError::Finalized from pop(), got {pop_err:?}"
    );
    assert_eq!(store.frontier_view().frontier().height, 25);

    store.stop().expect("stop store");
}
