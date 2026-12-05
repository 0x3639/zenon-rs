//! 1:1 port of ALL 8 tests from Go `consensus/store_pin_test.go`.
//!
//! Models a reorg racing a consensus read across two diverging branches A and B, verifying that
//! period points, epoch points, fixed pillar readers, and chain tickers stay strictly pinned to
//! one momentum store snapshot and never mix branches or poison cached completed points.

#![forbid(unsafe_code)]

mod common;

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use zenon_common::math::I512;
use zenon_common::sync::{lock_rank, Mutex};
use zenon_common::ticker::{new_ticker, FixedTicker, Ticker, TickerError};
use zenon_common::time::unix_secs_to_system_time;
use zenon_common::types::{
    pub_key_to_address, Address, Hash, PillarDelegation, PillarDelegationDetail,
};
use zenon_consensus::chain_ticker::{ConsensusChain, ConsensusMomentumStore};
use zenon_consensus::storage::{
    new_in_memory_consensus_db, ConsensusDb, Point, PREFIX_EPOCH_POINT, PREFIX_PERIOD_POINT,
};
use zenon_consensus::{
    new_chain_ticker, new_compound_points, new_period_points, ChainTicker, ConsensusApi,
    ConsensusError, ElectionReader, ElectionResult, EpochStats, PillarReader, PointsImpl,
    PointsReader, ProducerEvent,
};
use zenon_nom::Momentum;

use crate::common::{InMemoryMomentumStore, MockChain};

const PIN_TEST_GENESIS_UNIX: i64 = 1_700_000_000;

fn pin_test_genesis_time() -> SystemTime {
    unix_secs_to_system_time(PIN_TEST_GENESIS_UNIX)
}

fn pin_test_period_ticker() -> FixedTicker {
    new_ticker(pin_test_genesis_time(), Duration::from_secs(10))
}

fn pin_test_epoch_ticker() -> FixedTicker {
    new_ticker(pin_test_genesis_time(), Duration::from_secs(40))
}

#[derive(Clone)]
struct PinTestPillar {
    name: &'static str,
    key: Vec<u8>,
    weight: i64,
}

fn pin_test_key(b: u8) -> Vec<u8> {
    let mut key = vec![0u8; 32];
    key[0] = b;
    key
}

fn pin_test_common() -> PinTestPillar {
    PinTestPillar {
        name: "pillar-c",
        key: pin_test_key(0xc0),
        weight: 5,
    }
}

fn pin_test_branch_a() -> PinTestPillar {
    PinTestPillar {
        name: "pillar-a",
        key: pin_test_key(0xa0),
        weight: 10,
    }
}

fn pin_test_branch_b() -> PinTestPillar {
    PinTestPillar {
        name: "pillar-b",
        key: pin_test_key(0xb0),
        weight: 20,
    }
}

fn pin_test_pillar_of(producer: Address) -> PinTestPillar {
    for p in [pin_test_common(), pin_test_branch_a(), pin_test_branch_b()] {
        if pub_key_to_address(&p.key) == producer {
            return p;
        }
    }
    panic!("unknown producer {producer}");
}

fn pin_test_momentum(branch: u8, height: u64, producer: &PinTestPillar) -> Momentum {
    let ts_unix = if height > 1 {
        (PIN_TEST_GENESIS_UNIX as u64) + 10 * (height - 1) + 5
    } else {
        PIN_TEST_GENESIS_UNIX as u64
    };
    let ts = unix_secs_to_system_time(ts_unix as i64);
    let mut hash = [0u8; 32];
    hash[0] = branch;
    hash[1] = height as u8;
    Momentum {
        hash: Hash(hash),
        height,
        timestamp: Some(ts),
        timestamp_unix: ts_unix,
        public_key: producer.key.clone(),
        ..Default::default()
    }
}

fn pin_test_branch(branch: u8, producer: &PinTestPillar, top: u64) -> Arc<InMemoryMomentumStore> {
    let common_p = pin_test_common();
    let mut momentums: Vec<Momentum> = Vec::new();
    for h in 1..=top {
        let mut m = if h <= 3 {
            pin_test_momentum(0, h, &common_p)
        } else {
            pin_test_momentum(branch, h, producer)
        };
        if h > 1 {
            m.previous_hash = momentums[(h - 2) as usize].hash;
        }
        momentums.push(m);
    }
    InMemoryMomentumStore::new(momentums, Vec::new())
}

type AfterElectionHook = Box<dyn FnOnce() + Send + Sync>;

struct PinTestElection {
    ticker: FixedTicker,
    chain: Arc<MockChain>,
    after_election: Mutex<Option<AfterElectionHook>>,
}

impl PinTestElection {
    fn new(chain: Arc<MockChain>) -> Arc<Self> {
        Arc::new(Self {
            ticker: pin_test_period_ticker(),
            chain,
            after_election: Mutex::with_rank(None, lock_rank::L6),
        })
    }

    fn set_after_election(&self, hook: impl FnOnce() + Send + Sync + 'static) {
        *self.after_election.lock() = Some(Box::new(hook));
    }

    fn proof_pillar(
        &self,
        momentum_store: &dyn ConsensusMomentumStore,
        tick: u64,
    ) -> Result<PinTestPillar, ConsensusError> {
        let proof_time = if tick >= 2 {
            self.ticker.to_time(tick - 2).1
        } else {
            pin_test_genesis_time() + Duration::from_secs(1)
        };
        let proof = momentum_store
            .get_momentum_before_time(proof_time)?
            .ok_or_else(|| ConsensusError::NoBlockBeforeTime(format!("{proof_time:?}")))?;
        Ok(pin_test_pillar_of(proof.producer()))
    }
}

impl Ticker for PinTestElection {
    fn to_time(&self, tick: u64) -> (SystemTime, SystemTime) {
        self.ticker.to_time(tick)
    }

    fn to_tick(&self, tm: SystemTime) -> u64 {
        self.ticker.to_tick(tm)
    }

    fn tick_multiplier(&self, bigger: &dyn Ticker) -> Result<u64, TickerError> {
        self.ticker.tick_multiplier(bigger)
    }
}

impl ElectionReader for PinTestElection {
    fn election_by_time(&self, t: SystemTime) -> Result<ElectionResult, ConsensusError> {
        self.election_by_tick(self.to_tick(t))
    }

    fn election_by_tick(&self, tick: u64) -> Result<ElectionResult, ConsensusError> {
        let store = self.chain.get_frontier_momentum_store();
        self.election_by_tick_at(store.as_deref(), tick)
    }

    fn delegations_by_tick(
        &self,
        tick: u64,
    ) -> Result<Vec<PillarDelegationDetail>, ConsensusError> {
        let store = self.chain.get_frontier_momentum_store();
        self.delegations_by_tick_at(store.as_deref(), tick)
    }

    fn election_by_time_at(
        &self,
        momentum_store: Option<&dyn ConsensusMomentumStore>,
        t: SystemTime,
    ) -> Result<ElectionResult, ConsensusError> {
        self.election_by_tick_at(momentum_store, self.to_tick(t))
    }

    fn election_by_tick_at(
        &self,
        momentum_store: Option<&dyn ConsensusMomentumStore>,
        tick: u64,
    ) -> Result<ElectionResult, ConsensusError> {
        let Some(momentum_store) = momentum_store else {
            return Err(ConsensusError::MissingElectionMomentumStore(tick));
        };
        let pillar = self.proof_pillar(momentum_store, tick)?;
        let producer = pub_key_to_address(&pillar.key);
        let (s_time, e_time) = self.to_time(tick);
        let result = ElectionResult {
            s_time,
            e_time,
            tick,
            producers: vec![ProducerEvent {
                start_time: s_time,
                end_time: e_time,
                producer,
                name: pillar.name.to_string(),
            }],
            delegations: vec![PillarDelegation::new(
                pillar.name,
                producer,
                I512::from_i64(pillar.weight),
            )],
        };
        let hook = self.after_election.lock().take();
        if let Some(hook) = hook {
            hook();
        }
        Ok(result)
    }

    fn delegations_by_tick_at(
        &self,
        momentum_store: Option<&dyn ConsensusMomentumStore>,
        tick: u64,
    ) -> Result<Vec<PillarDelegationDetail>, ConsensusError> {
        let Some(momentum_store) = momentum_store else {
            return Err(ConsensusError::MissingDelegationsMomentumStore(tick));
        };
        let pillar = self.proof_pillar(momentum_store, tick)?;
        let producer = pub_key_to_address(&pillar.key);
        let mut backers = HashMap::new();
        backers.insert(producer, I512::from_i64(pillar.weight));
        Ok(vec![PillarDelegationDetail::new(
            pillar.name,
            producer,
            I512::from_i64(pillar.weight),
            backers,
        )])
    }
}

struct PinTestFixture {
    chain: Arc<MockChain>,
    election: Arc<PinTestElection>,
    db: Arc<ConsensusDb>,
    period: Arc<dyn PointsReader>,
    epoch: Arc<dyn PointsReader>,
}

impl PinTestFixture {
    fn new(live: Arc<dyn ConsensusMomentumStore>) -> Self {
        let genesis = pin_test_momentum(0, 1, &pin_test_common());
        let ch = MockChain::new(genesis, Some(live));
        let election = PinTestElection::new(Arc::clone(&ch));
        let consensus_db = new_in_memory_consensus_db(16, 16);
        let period: Arc<dyn PointsReader> = new_period_points(
            Some(election.clone()),
            new_chain_ticker(ch.clone(), Arc::new(pin_test_period_ticker())),
            Arc::clone(&consensus_db),
        );
        let epoch: Arc<dyn PointsReader> = new_compound_points(
            Arc::clone(&period),
            new_chain_ticker(ch.clone(), Arc::new(pin_test_epoch_ticker())),
            Arc::clone(&consensus_db),
            PREFIX_EPOCH_POINT,
        );
        Self {
            chain: ch,
            election,
            db: consensus_db,
            period,
            epoch,
        }
    }

    fn reader(&self, momentum_store: Arc<dyn ConsensusMomentumStore>) -> ConsensusApi {
        ConsensusApi::new(
            Some(momentum_store),
            self.election.clone(),
            PointsImpl::from_readers(Arc::clone(&self.period), Arc::clone(&self.epoch)),
        )
    }
}

fn describe_point(p: Option<&Point>) -> String {
    let Some(p) = p else {
        return "<nil>".to_string();
    };
    let mut names: Vec<&String> = p.pillars.keys().collect();
    names.sort();
    let parts: Vec<String> = names
        .into_iter()
        .map(|name| {
            let d = &p.pillars[name];
            format!(
                "{name:?}:{}/{}/{}",
                d.expected_num,
                d.factual_num,
                d.weight.to_dec_string()
            )
        })
        .collect();
    format!(
        "({:02x}{:02x}, {:02x}{:02x}] total {} {{{}}}",
        p.prev_hash.0[0],
        p.prev_hash.0[1],
        p.end_hash.0[0],
        p.end_hash.0[1],
        p.total_weight.to_dec_string(),
        parts.join(" ")
    )
}

fn describe_weights(weights: &HashMap<String, I512>) -> String {
    let mut names: Vec<&String> = weights.keys().collect();
    names.sort();
    names
        .into_iter()
        .map(|name| format!("{name:?}:{}", weights[name].to_dec_string()))
        .collect::<Vec<_>>()
        .join(" ")
}

fn describe_delegations(details: &HashMap<String, PillarDelegationDetail>) -> String {
    let mut names: Vec<&String> = details.keys().collect();
    names.sort();
    names
        .into_iter()
        .map(|name| {
            let d = &details[name];
            let mut backers: Vec<String> = d
                .backers
                .iter()
                .map(|(addr, amount)| format!("{addr}={}", amount.to_dec_string()))
                .collect();
            backers.sort();
            format!(
                "{name:?}:{}[{}]",
                d.delegation.weight.to_dec_string(),
                backers.join(",")
            )
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn assert_same_epoch_stats(what: &str, got: &EpochStats, want: &EpochStats) {
    assert_eq!(got.total_blocks, want.total_blocks, "{what}: total_blocks");
    assert_eq!(got.total_weight, want.total_weight, "{what}: total_weight");
    assert_eq!(got.pillars.len(), want.pillars.len(), "{what}: pillars.len");
    for (name, w) in &want.pillars {
        let g = got
            .pillars
            .get(name)
            .unwrap_or_else(|| panic!("{what}: missing pillar {name:?}"));
        assert_eq!(g.block_num, w.block_num, "{what}: pillar {name} block_num");
        assert_eq!(
            g.expected_block_num, w.expected_block_num,
            "{what}: pillar {name} expected_block_num"
        );
        assert_eq!(g.weight, w.weight, "{what}: pillar {name} weight");
    }
}

/// Port of Go `TestPeriodPoint_FrontierMovedMidComputationIsNotMixed`.
#[test]
fn test_period_point_frontier_moved_mid_computation_is_not_mixed() {
    let store_a = pin_test_branch(0xa, &pin_test_branch_a(), 7);
    let store_b = pin_test_branch(0xb, &pin_test_branch_b(), 7);

    let want = PinTestFixture::new(store_a.clone())
        .period
        .get_point(5)
        .expect("stable A GetPoint(5)")
        .expect("expected point");

    let f = PinTestFixture::new(store_a);
    let ch = Arc::clone(&f.chain);
    let sb = store_b.clone();
    f.election.set_after_election(move || ch.set_live(Some(sb)));

    let got = f
        .period
        .get_point(5)
        .expect("GetPoint(5) during reorg")
        .expect("expected point");
    assert_eq!(
        describe_point(Some(got.as_ref())),
        describe_point(Some(want.as_ref()))
    );

    let stored =
        f.db.get_point_by_height(PREFIX_PERIOD_POINT, 5)
            .expect("GetPointByHeight(5)");
    if let Some(st) = stored {
        assert_eq!(
            describe_point(Some(st.as_ref())),
            describe_point(Some(want.as_ref()))
        );
    }
}

/// Port of Go `TestEpochPoint_FrontierMovedMidWalkIsNotMixed`.
#[test]
fn test_epoch_point_frontier_moved_mid_walk_is_not_mixed() {
    let store_a = pin_test_branch(0xa, &pin_test_branch_a(), 7);
    let store_b = pin_test_branch(0xb, &pin_test_branch_b(), 7);

    let want = PinTestFixture::new(store_a.clone())
        .epoch
        .get_point(1)
        .expect("stable A epoch GetPoint(1)")
        .expect("expected point");

    let f = PinTestFixture::new(store_a);
    let ch = Arc::clone(&f.chain);
    let sb = store_b.clone();
    f.election.set_after_election(move || ch.set_live(Some(sb)));

    let got = f
        .epoch
        .get_point(1)
        .expect("epoch GetPoint(1) during reorg")
        .expect("expected point");
    assert_eq!(
        describe_point(Some(got.as_ref())),
        describe_point(Some(want.as_ref()))
    );
}

/// Port of Go `TestFixedReader_PillarWeightsIgnoreOtherBranchCache`.
#[test]
fn test_fixed_reader_pillar_weights_ignore_other_branch_cache() {
    let store_a = pin_test_branch(0xa, &pin_test_branch_a(), 7);
    let store_b = pin_test_branch(0xb, &pin_test_branch_b(), 7);

    let want = PinTestFixture::new(store_a.clone())
        .reader(store_a.clone())
        .get_pillar_weights()
        .expect("stable A weights");

    let f = PinTestFixture::new(store_b);
    let p = f
        .period
        .get_point(5)
        .expect("live B GetPoint(5)")
        .expect("expected point");
    assert!(!p.pillars.is_empty());

    let got = f
        .reader(store_a)
        .get_pillar_weights()
        .expect("fixed A weights with B live");
    assert_eq!(describe_weights(&got), describe_weights(&want));
}

/// Port of Go `TestFixedReader_EpochStatsAnswerFromOlderMomentum`.
#[test]
fn test_fixed_reader_epoch_stats_answer_from_older_momentum() {
    let older = pin_test_branch(0xa, &pin_test_branch_a(), 5);
    let live = pin_test_branch(0xa, &pin_test_branch_a(), 7);

    let want_stats = PinTestFixture::new(older.clone())
        .reader(older.clone())
        .epoch_stats(1)
        .expect("EpochStats(1) at h5")
        .expect("expected stats");

    let f = PinTestFixture::new(live);
    let got = f
        .reader(older)
        .epoch_stats(1)
        .expect("EpochStats(1) fixed at h5 with h7 live")
        .expect("expected stats");
    assert_same_epoch_stats("EpochStats(1) fixed at h5 with h7 live", &got, &want_stats);
}

/// Port of Go `TestFixedReader_DelegationsByEpochAnswerFromFixedBranch`.
#[test]
fn test_fixed_reader_delegations_by_epoch_answer_from_fixed_branch() {
    let store_a = pin_test_branch(0xa, &pin_test_branch_a(), 7);
    let store_b = pin_test_branch(0xb, &pin_test_branch_b(), 7);

    let want = PinTestFixture::new(store_a.clone())
        .reader(store_a.clone())
        .get_pillar_delegations_by_epoch(1)
        .expect("stable A delegations");
    let got = PinTestFixture::new(store_b)
        .reader(store_a)
        .get_pillar_delegations_by_epoch(1)
        .expect("fixed A delegations with B live");
    assert_eq!(describe_delegations(&got), describe_delegations(&want));
}

/// Port of Go `TestChainTicker_EmptyRangeBetweenDifferentHeightsIsAnError`.
#[test]
fn test_chain_ticker_empty_range_between_different_heights_is_an_error() {
    let st = pin_test_branch(0xa, &pin_test_branch_a(), 7);
    let genesis = pin_test_momentum(0, 1, &pin_test_common());
    let ch = MockChain::new(genesis.clone(), Some(st.clone()));
    let ct = new_chain_ticker(ch.clone(), Arc::new(pin_test_period_ticker()));

    let blocks = ct
        .get_content(5)
        .expect("GetContent(5) on consistent store");
    assert_eq!(blocks.len(), 1);

    // Tick 0 holds only genesis -> genuinely empty.
    let zero_blocks = ct.get_content(0).expect("GetContent(0)");
    assert!(zero_blocks.is_empty());

    // Inconsistent store that reports endBlock at height 6 but drops GetMomentumsByHeight range.
    let drop_st = InMemoryMomentumStore::with_drop_range(st.momentums.clone(), true);
    ch.set_live(Some(drop_st));
    let err = ct
        .get_content(5)
        .expect_err("expected error on dropped range between heights 5 and 6");
    assert!(
        err.to_string().contains(
            "chainTicker.GetContent found no momentums for tick 5 between heights 5 and 6"
        ),
        "unexpected error: {err}"
    );
}

/// Port of Go `TestFixedReader_EpochStatsIgnoreCompletedCacheBeyondMomentum`.
#[test]
fn test_fixed_reader_epoch_stats_ignore_completed_cache_beyond_momentum() {
    let older = pin_test_branch(0xa, &pin_test_branch_a(), 5);
    let mut live_momentums = older.momentums.clone();
    let mut next = pin_test_momentum(0xa, 6, &pin_test_branch_a());
    let ts_unix = (PIN_TEST_GENESIS_UNIX + 85) as u64;
    next.timestamp = Some(unix_secs_to_system_time(ts_unix as i64));
    next.timestamp_unix = ts_unix;
    next.previous_hash = live_momentums[4].hash;
    live_momentums.push(next);
    let live = InMemoryMomentumStore::new(live_momentums, Vec::new());

    let want_stats = PinTestFixture::new(older.clone())
        .reader(older.clone())
        .epoch_stats(1)
        .expect("EpochStats(1) with h5 live")
        .expect("expected stats");

    let f = PinTestFixture::new(live);
    let completed = f
        .epoch
        .get_point(1)
        .expect("epoch GetPoint(1) on live chain")
        .expect("expected point");
    assert_eq!(completed.end_hash, older.momentums[4].hash);

    let got = f
        .reader(older)
        .epoch_stats(1)
        .expect("EpochStats(1) fixed at h5 with completed epoch cached")
        .expect("expected stats");
    assert_same_epoch_stats(
        "EpochStats(1) fixed at h5 with completed epoch cached",
        &got,
        &want_stats,
    );

    // Completed entry stays cached for views that finished it.
    let again = f
        .epoch
        .get_point(1)
        .expect("epoch GetPoint(1) after pinned read")
        .expect("expected point");
    assert_eq!(
        describe_point(Some(again.as_ref())),
        describe_point(Some(completed.as_ref()))
    );
}

/// Port of Go `TestPeriodPoint_UnfinishedViewKeepsFinishedCacheEntry`.
#[test]
fn test_period_point_unfinished_view_keeps_finished_cache_entry() {
    let older = pin_test_branch(0xa, &pin_test_branch_a(), 5);
    let mut live_momentums = older.momentums.clone();
    for (i, offset) in [48i64, 55i64].into_iter().enumerate() {
        let mut m = pin_test_momentum(0xa, 6 + i as u64, &pin_test_branch_a());
        let ts_unix = (PIN_TEST_GENESIS_UNIX + offset) as u64;
        m.timestamp = Some(unix_secs_to_system_time(ts_unix as i64));
        m.timestamp_unix = ts_unix;
        m.previous_hash = live_momentums.last().unwrap().hash;
        live_momentums.push(m);
    }
    let live = InMemoryMomentumStore::new(live_momentums.clone(), Vec::new());

    let want = PinTestFixture::new(older.clone())
        .period
        .get_point(4)
        .expect("GetPoint(4) at h5")
        .expect("expected point");

    let f = PinTestFixture::new(live);
    let completed = f
        .period
        .get_point(4)
        .expect("GetPoint(4) on live chain")
        .expect("expected point");
    assert_eq!(completed.end_hash, live_momentums[5].hash);

    let got = f
        .period
        .get_point_at(Some(older.as_ref()), 4)
        .expect("period point 4 pinned at h5")
        .expect("expected point");
    assert_eq!(
        describe_point(Some(got.as_ref())),
        describe_point(Some(want.as_ref()))
    );

    let stored =
        f.db.get_point_by_height(PREFIX_PERIOD_POINT, 4)
            .expect("GetPointByHeight(4)")
            .expect("completed point must remain stored");
    assert_eq!(
        describe_point(Some(stored.as_ref())),
        describe_point(Some(completed.as_ref()))
    );
}
