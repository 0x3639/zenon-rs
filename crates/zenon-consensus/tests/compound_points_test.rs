//! 1:1 port of Go `consensus/compound_points_test.go`.
//!
//! Drives the real `PeriodPoints`, `CompoundPoints`, and `ChainTickerImpl` over a momentum store
//! whose frontier can move backwards while a compound walk is in flight (simulating a rollback
//! racing a concurrent epoch-point read).

mod common;

use std::sync::Arc;
use std::time::{Duration, SystemTime};

use num_bigint::BigInt;
use parking_lot::Mutex;
use zenon_abi::definition::{PillarInfo, PlasmaVariables, Spork, TokenInfo};
use zenon_chain::account::mailbox::new_account_mailbox;
use zenon_chain::account::new_account_store;
use zenon_chain::store::{Account, AccountMailbox, Genesis, Momentum as MomentumStore};
use zenon_chain::ChainError;
use zenon_common::db::{new_mem_db, Db, Patch};
use zenon_common::ticker::new_ticker;
use zenon_common::time::unix_secs_to_system_time;
use zenon_common::types::{
    AccountHeader, Address, Hash, HashHeight, ImplementedSpork, PillarDelegationDetail,
    ZenonTokenStandard,
};
use zenon_consensus::storage::{
    new_consensus_db, new_empty_point, ProducerDetail, PREFIX_EPOCH_POINT, PREFIX_PERIOD_POINT,
};
use zenon_consensus::{new_chain_ticker, new_compound_points, new_period_points, PointsReader};
use zenon_nom::{AccountBlock, DetailedMomentum, Momentum, MomentumTransaction};

use crate::common::MockChain;

struct WalkStoreState {
    momentums: Vec<Momentum>,
    frontier: usize,
    move_on_first_end_block: bool,
    move_after_end_block_calls: usize,
    end_block_calls: usize,
    moved: bool,
}

struct WalkTestStore {
    state: Mutex<WalkStoreState>,
}

impl WalkTestStore {
    fn new(move_on_first_end_block: bool, move_after_end_block_calls: usize) -> Arc<Self> {
        Arc::new(Self {
            state: Mutex::new(WalkStoreState {
                momentums: Vec::new(),
                frontier: 0,
                move_on_first_end_block,
                move_after_end_block_calls,
                end_block_calls: 0,
                moved: false,
            }),
        })
    }
}

impl Genesis for WalkTestStore {
    fn chain_identifier(&self) -> u64 {
        1
    }

    fn is_genesis_momentum(&self, hash: Hash) -> bool {
        self.state
            .lock()
            .momentums
            .first()
            .map(|m| m.hash == hash)
            .unwrap_or(false)
    }

    fn get_genesis_momentum(&self) -> Momentum {
        self.state
            .lock()
            .momentums
            .first()
            .cloned()
            .unwrap_or_default()
    }

    fn get_genesis_transaction(&self) -> MomentumTransaction {
        MomentumTransaction::new(self.get_genesis_momentum(), Patch::new())
    }

    fn get_spork_address(&self) -> Option<Address> {
        None
    }
}

impl MomentumStore for WalkTestStore {
    fn identifier(&self) -> HashHeight {
        let st = self.state.lock();
        st.momentums[st.frontier].identifier()
    }

    fn get_frontier_momentum(&self) -> Result<Option<Momentum>, ChainError> {
        let mut st = self.state.lock();
        if st.move_after_end_block_calls > 0
            && !st.moved
            && st.end_block_calls >= st.move_after_end_block_calls
        {
            st.moved = true;
            st.frontier = 2;
        }
        Ok(Some(st.momentums[st.frontier].clone()))
    }

    fn get_momentum_by_hash(&self, hash: Hash) -> Result<Option<Momentum>, ChainError> {
        let st = self.state.lock();
        Ok(st.momentums[..=st.frontier]
            .iter()
            .find(|m| m.hash == hash)
            .cloned())
    }

    fn get_momentum_by_height(&self, height: u64) -> Result<Option<Momentum>, ChainError> {
        let st = self.state.lock();
        Ok(st.momentums[..=st.frontier]
            .iter()
            .find(|m| m.height == height)
            .cloned())
    }

    fn get_account_block(
        &self,
        _header: AccountHeader,
    ) -> Result<Option<AccountBlock>, ChainError> {
        Ok(None)
    }

    fn get_frontier_account_block(
        &self,
        _address: Address,
    ) -> Result<Option<AccountBlock>, ChainError> {
        Ok(None)
    }

    fn get_account_block_by_hash(&self, _hash: Hash) -> Result<Option<AccountBlock>, ChainError> {
        Ok(None)
    }

    fn get_account_block_by_height(
        &self,
        _address: Address,
        _height: u64,
    ) -> Result<Option<AccountBlock>, ChainError> {
        Ok(None)
    }

    fn get_account_blocks_by_height(
        &self,
        _address: Address,
        _height: u64,
        _count: u64,
    ) -> Result<Vec<AccountBlock>, ChainError> {
        Ok(Vec::new())
    }

    fn get_momentums_by_hash(
        &self,
        _block_hash: Hash,
        _higher: bool,
        _count: u64,
    ) -> Result<Vec<Momentum>, ChainError> {
        Ok(Vec::new())
    }

    fn get_momentums_by_height(
        &self,
        _height: u64,
        _higher: bool,
        _count: u64,
    ) -> Result<Vec<Momentum>, ChainError> {
        Ok(Vec::new())
    }

    fn get_momentum_before_time(
        &self,
        timestamp: SystemTime,
    ) -> Result<Option<Momentum>, ChainError> {
        let mut st = self.state.lock();
        st.end_block_calls += 1;
        if st.move_on_first_end_block && !st.moved {
            st.moved = true;
            st.frontier = 2;
        }
        let mut best: Option<&Momentum> = None;
        for m in &st.momentums[..=st.frontier] {
            if m.timestamp_time() < timestamp {
                best = Some(m);
            }
        }
        Ok(best.cloned())
    }

    fn prefetch_momentum(&self, momentum: &Momentum) -> Result<DetailedMomentum, ChainError> {
        Ok(DetailedMomentum::new(momentum.clone(), Vec::new()))
    }

    fn get_block_which_receives(&self, _hash: Hash) -> Result<Option<AccountBlock>, ChainError> {
        Ok(None)
    }

    fn get_block_confirmation_height(&self, _hash: Hash) -> Result<u64, ChainError> {
        Ok(0)
    }

    fn get_all_defined_sporks(&self) -> Result<Vec<Spork>, ChainError> {
        Ok(Vec::new())
    }

    fn get_active_pillars(&self) -> Result<Vec<PillarInfo>, ChainError> {
        Ok(Vec::new())
    }

    fn is_spork_active(&self, _implemented: &ImplementedSpork) -> Result<bool, ChainError> {
        Ok(false)
    }

    fn get_stake_beneficial_amount(&self, _addr: Address) -> Result<BigInt, ChainError> {
        Ok(BigInt::ZERO)
    }

    fn get_plasma_variables(&self) -> Result<PlasmaVariables, ChainError> {
        Ok(PlasmaVariables::default())
    }

    fn get_token_info_by_ts(&self, _ts: ZenonTokenStandard) -> Result<TokenInfo, ChainError> {
        Err(ChainError::Other("token not found".to_string()))
    }

    fn compute_pillar_delegations(&self) -> Result<Vec<PillarDelegationDetail>, ChainError> {
        Ok(Vec::new())
    }

    fn get_account_store(&self, address: Address) -> Arc<dyn Account> {
        new_account_store(address, new_mem_db())
    }

    fn get_account_db(&self, _address: Address) -> Arc<dyn Db> {
        new_mem_db()
    }

    fn get_account_mailbox(&self, address: Address) -> Arc<dyn AccountMailbox> {
        new_account_mailbox(address, new_mem_db())
    }

    fn snapshot(&self) -> Arc<dyn MomentumStore> {
        let st = self.state.lock();
        Arc::new(Self {
            state: Mutex::new(WalkStoreState {
                momentums: st.momentums.clone(),
                frontier: st.frontier,
                move_on_first_end_block: st.move_on_first_end_block,
                move_after_end_block_calls: st.move_after_end_block_calls,
                end_block_calls: st.end_block_calls,
                moved: st.moved,
            }),
        })
    }

    fn changes(&self) -> Result<Patch, ChainError> {
        Ok(Patch::new())
    }

    fn add_account_block_transaction(
        &self,
        _header: AccountHeader,
        _patch: Option<&Patch>,
    ) -> Result<(), ChainError> {
        Ok(())
    }
}

fn new_walk_test_compound_points(st: Arc<WalkTestStore>) -> (Arc<dyn PointsReader>, Vec<Hash>) {
    let genesis = unix_secs_to_system_time(1_700_000_000);
    let period_ticker = Arc::new(new_ticker(genesis, Duration::from_secs(10)));
    let epoch_ticker = Arc::new(new_ticker(genesis, Duration::from_secs(40)));

    let mut momentums = Vec::with_capacity(6);
    let mut hashes = Vec::with_capacity(6);
    for k in 0u64..6 {
        let mut h = [0u8; 32];
        h[..4].copy_from_slice(&((k as u32) + 1).to_be_bytes());
        let hash = Hash(h);
        hashes.push(hash);

        let ts_unix = 1_700_000_000u64 + 10 * k + 5;
        let ts = unix_secs_to_system_time(ts_unix as i64);
        momentums.push(Momentum {
            hash,
            height: k,
            timestamp: Some(ts),
            timestamp_unix: ts_unix,
            ..Default::default()
        });
    }

    let genesis_m = momentums[0].clone();
    {
        let mut guard = st.state.lock();
        guard.momentums = momentums;
        guard.frontier = 5;
    }

    let ch = MockChain::new(genesis_m, Some(st));
    let consensus_db = new_consensus_db(new_mem_db(), 16, 16);

    // Warm node: period points 0..=5 are stored and hash-chained ((H(k-1), H(k)]).
    for (k, &hash) in hashes.iter().enumerate() {
        let mut p = new_empty_point(hash);
        p.prev_hash = if k > 0 { hashes[k - 1] } else { Hash::ZERO };
        p.pillars.insert(
            "pillar-a".to_string(),
            ProducerDetail::new(1, 1, BigInt::from(1)),
        );
        p.total_weight = BigInt::from(1);
        consensus_db
            .store_point_by_height(PREFIX_PERIOD_POINT, k as u64, &p)
            .expect("store period point");
    }

    let period: Arc<dyn PointsReader> = new_period_points(
        None,
        new_chain_ticker(ch.clone(), period_ticker),
        Arc::clone(&consensus_db),
    );
    let compound: Arc<dyn PointsReader> = new_compound_points(
        period,
        new_chain_ticker(ch, epoch_ticker),
        consensus_db,
        PREFIX_EPOCH_POINT,
    );
    (compound, hashes)
}

/// Port of Go `TestCompoundPoints_WalkStopsAtRangeStartOnStableFrontier`.
#[test]
fn test_compound_points_walk_stops_at_range_start_on_stable_frontier() {
    let (compound, hashes) = new_walk_test_compound_points(WalkTestStore::new(false, 0));

    // Finished epoch 0: all four lower ticks present, range (zero, H3].
    let point = compound
        .get_point(0)
        .expect("GetPoint(0)")
        .expect("expected a point for finished epoch 0");
    let d = point.pillars.get("pillar-a").expect("missing pillar-a");
    assert_eq!(d.expected_num, 4);
    assert_eq!(d.factual_num, 4);
    assert_eq!(d.weight, BigInt::from(1));
    assert!(point.prev_hash.is_zero());
    assert_eq!(point.end_hash, hashes[3]);
    assert_eq!(point.total_weight, BigInt::from(1));

    // Epoch 1 in progress: ticks 4 and 5 present, 6 and 7 not started.
    let point = compound
        .get_point(1)
        .expect("GetPoint(1)")
        .expect("expected a point for epoch 1 in progress");
    let d = point.pillars.get("pillar-a").expect("missing pillar-a");
    assert_eq!(d.expected_num, 2);
    assert_eq!(d.factual_num, 2);
    assert_eq!(d.weight, BigInt::from(1));
    assert_eq!(point.total_weight, BigInt::from(1));
    assert_eq!(point.prev_hash, hashes[3]);
    assert_eq!(point.end_hash, hashes[5]);
}

/// Port of Go `TestCompoundPoints_FrontierMovedBelowRangeReturnsError`.
#[test]
fn test_compound_points_frontier_moved_below_range_returns_error() {
    let (compound, _) = new_walk_test_compound_points(WalkTestStore::new(true, 0));
    let err = compound
        .get_point(1)
        .expect_err("expected error when frontier moves below range");
    assert!(
        err.to_string().contains("no lower points for tick 1"),
        "unexpected error: {err}"
    );
}

/// Port of Go `TestCompoundPoints_FrontierMovedAfterFirstMergeReturnsError`.
#[test]
fn test_compound_points_frontier_moved_after_first_merge_returns_error() {
    let (compound, _) = new_walk_test_compound_points(WalkTestStore::new(false, 2));
    let err = compound
        .get_point(1)
        .expect_err("expected error when frontier moves after first merge");
    assert!(
        err.to_string()
            .contains("lower tick 4 of tick 1 reads as not started after tick 5 was merged"),
        "unexpected error: {err}"
    );
}
