//! Period and epoch pillar performance points (`consensus/points.go`).
//!
//! Follows `OWNERSHIP.tsv`: `last_completed_period` and `last_completed_epoch` are synchronized
//! via [`AtomicI64`] so `MomentumEventListener::{insert_momentum, delete_momentum}` update them
//! without holding any lock across DB/chain I/O while readers observe progress atomically.
//!
//! Preserves strict **B11 `#6` `EndHash` validation** on every cached point lookup and fixes
//! `PointsImpl::delete_momentum` so reorg rollbacks rewind completion watermarks and invalidate
//! stale period/epoch entries cleanly.

use std::collections::HashMap;
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::Arc;
use std::time::SystemTime;

use zenon_chain::MomentumEventListener;
use zenon_common::logs::targets;
use zenon_common::math::I512;
use zenon_common::ticker::{Ticker, TickerError};
use zenon_common::types::Address;
use zenon_common::{zdebug, zerror, zinfo};
use zenon_nom::{DetailedMomentum, Momentum};

use crate::chain_ticker::{new_chain_ticker, ChainTicker, ConsensusChain, ConsensusMomentumStore};
use crate::election::ElectionReader;
use crate::error::ConsensusError;
use crate::storage::{
    new_empty_point, ConsensusDb, Point, ProducerDetail, PREFIX_EPOCH_POINT, PREFIX_PERIOD_POINT,
};

/// Reads pillar performance points of period or epoch ticks (`consensus.PointsReader`).
pub trait PointsReader: Ticker + Send + Sync {
    /// Returns the point for `tick` on the live frontier, or `Ok(None)` if `tick` has not started.
    fn get_point(&self, tick: u64) -> Result<Option<Arc<Point>>, ConsensusError>;

    /// Store-pinned variant of [`Self::get_point`]: answers entirely from `momentum_store`.
    fn get_point_at(
        &self,
        momentum_store: Option<&dyn ConsensusMomentumStore>,
        tick: u64,
    ) -> Result<Option<Arc<Point>>, ConsensusError>;
}

/// Tracks pillar performance on period (election tick) and epoch (24h) schedules
/// (`consensus.Points`).
pub trait Points: MomentumEventListener + Send + Sync {
    fn get_period_points(&self) -> Arc<dyn PointsReader>;
    fn get_epoch_points(&self) -> Arc<dyn PointsReader>;
}

/// Top-level points coordinator (`consensus.points`).
pub struct PointsImpl {
    epoch_points: Arc<dyn PointsReader>,
    period_points: Arc<dyn PointsReader>,
    chain: Option<Arc<dyn ConsensusChain>>,
    db: Option<Arc<ConsensusDb>>,
    last_completed_period: AtomicI64,
    last_completed_epoch: AtomicI64,
    epoch_tick_multiplier: i64,
}

impl PointsImpl {
    /// Creates a new [`PointsImpl`], binary-searching the DB for the last completed period tick
    /// (`consensus.newPoints`).
    pub fn new(
        election_reader: Arc<dyn ElectionReader>,
        epoch_ticker: Arc<dyn Ticker>,
        chain: Arc<dyn ConsensusChain>,
        db: Arc<ConsensusDb>,
    ) -> Arc<Self> {
        let period_ticker: Arc<dyn Ticker> = election_reader.clone();
        let period_points: Arc<dyn PointsReader> = new_period_points(
            Some(election_reader),
            new_chain_ticker(Arc::clone(&chain), period_ticker),
            Arc::clone(&db),
        );
        let epoch_points: Arc<dyn PointsReader> = new_compound_points(
            Arc::clone(&period_points),
            new_chain_ticker(Arc::clone(&chain), epoch_ticker),
            Arc::clone(&db),
            PREFIX_EPOCH_POINT,
        );

        let mut last_completed_period: i64 = -1;
        // Binary search to determine the last completed period based on DB (matches Go points.go:46)
        for i in (0..=30).rev() {
            let now = last_completed_period + (1i64 << i);
            // Whether a point is stored is all this asks. go-zenon-v1 reads none at the start, so
            // neither a corrupt point nor a failed read may stop it: who needs the point gets the
            // error, and a point that is taken for missing is looked up again.
            match db.has_point(PREFIX_PERIOD_POINT, now as u64) {
                Ok(true) => last_completed_period = now,
                Ok(false) => {}
                Err(err) => zerror!(
                    target: targets::CONSENSUS,
                    submodule = "points",
                    tick = now,
                    reason = %err,
                    "failed to look for a period point"
                ),
            }
        }

        let epoch_tick_multiplier = period_points
            .tick_multiplier(epoch_points.as_ref())
            .expect("period ticker must divide epoch ticker");

        let last_completed_epoch = (last_completed_period / (epoch_tick_multiplier as i64)) - 1;

        Arc::new(Self {
            period_points,
            epoch_points,
            chain: Some(chain),
            db: Some(db),
            last_completed_period: AtomicI64::new(last_completed_period),
            last_completed_epoch: AtomicI64::new(last_completed_epoch),
            epoch_tick_multiplier: epoch_tick_multiplier as i64,
        })
    }

    /// Creates a [`PointsImpl`] directly from custom `period_points` and `epoch_points` readers
    /// (used by tests and custom fixtures).
    pub fn from_readers(
        period_points: Arc<dyn PointsReader>,
        epoch_points: Arc<dyn PointsReader>,
    ) -> Arc<Self> {
        let epoch_tick_multiplier = period_points
            .tick_multiplier(epoch_points.as_ref())
            .unwrap_or(1) as i64;
        Arc::new(Self {
            period_points,
            epoch_points,
            chain: None,
            db: None,
            last_completed_period: AtomicI64::new(-1),
            last_completed_epoch: AtomicI64::new(-1),
            epoch_tick_multiplier,
        })
    }

    /// Returns the last completed period tick index (`-1` if none).
    #[must_use]
    pub fn last_completed_period(&self) -> i64 {
        self.last_completed_period.load(Ordering::Acquire)
    }

    /// Returns the last completed epoch tick index (`-1` if none).
    #[must_use]
    pub fn last_completed_epoch(&self) -> i64 {
        self.last_completed_epoch.load(Ordering::Acquire)
    }

    /// Deletes the points of the period and the epoch of the frontier, and all later ones. None is
    /// over, so a process that ended while it took momentums back has left them: the chain goes
    /// back first.
    pub fn delete_unfinished(&self) {
        if let Some(tick) = self.frontier_tick() {
            self.rewind(tick, tick.max(self.last_completed_period()));
        }
    }

    fn frontier_tick(&self) -> Option<i64> {
        let store = self.chain.as_ref()?.get_frontier_momentum_store()?;
        let frontier = store.get_frontier_momentum().ok().flatten()?;
        Some(self.period_points.to_tick(frontier.timestamp_time()) as i64)
    }

    /// Deletes the points from period `target_tick` and its epoch on, up to the last ones or those
    /// of `deleted_tick`.
    ///
    /// The last points go first, and the epochs before the periods. So whatever is left if the
    /// process ends, or if a write fails, is found by the search in [`Self::new`], and
    /// [`Self::delete_unfinished`] deletes it.
    fn rewind(&self, target_tick: i64, deleted_tick: i64) {
        let target_epoch = target_tick / self.epoch_tick_multiplier;
        let deleted_epoch = deleted_tick / self.epoch_tick_multiplier;
        let prev_period = self
            .last_completed_period
            .fetch_min(target_tick - 1, Ordering::AcqRel);
        let prev_epoch = self
            .last_completed_epoch
            .fetch_min(target_epoch - 1, Ordering::AcqRel);

        let Some(db) = self.db.as_ref() else {
            return;
        };
        let epochs = target_epoch.max(0)..=prev_epoch.max(deleted_epoch);
        let periods = target_tick.max(0)..=prev_period.max(deleted_tick);
        for (prefix, ticks) in [(PREFIX_EPOCH_POINT, epochs), (PREFIX_PERIOD_POINT, periods)] {
            for tick in ticks.rev() {
                // Finding 6 (RS-26): skip absent keys so rollbacks never issue wasted durable
                // writes under the insert lock; still delete corrupt/present entries.
                if matches!(db.get_point_by_height(prefix, tick as u64), Ok(None)) {
                    continue;
                }
                if let Err(err) = db.delete_point_by_height(prefix, tick as u64) {
                    zerror!(
                        target: targets::CONSENSUS,
                        submodule = "points",
                        prefix = prefix,
                        tick = tick,
                        reason = %err,
                        "failed to invalidate point on rollback"
                    );
                    // The rest would be refused, too, and must not go before this one.
                    return;
                }
            }
        }
    }
}

impl Points for PointsImpl {
    fn get_period_points(&self) -> Arc<dyn PointsReader> {
        Arc::clone(&self.period_points)
    }

    fn get_epoch_points(&self) -> Arc<dyn PointsReader> {
        Arc::clone(&self.epoch_points)
    }
}

impl MomentumEventListener for PointsImpl {
    fn insert_momentum(&self, detailed: &DetailedMomentum) {
        let block = &detailed.momentum;
        let tick = self.period_points.to_tick(block.timestamp_time()) as i64;
        let epoch_tick = tick / self.epoch_tick_multiplier;

        // Update period ticks
        let start_period = self.last_completed_period.load(Ordering::Acquire) + 1;
        for i in start_period..tick {
            zdebug!(
                target: targets::CONSENSUS,
                submodule = "points",
                tick = i,
                "create period point"
            );
            if let Err(err) = self.period_points.get_point(i as u64) {
                zerror!(
                    target: targets::CONSENSUS,
                    submodule = "points",
                    tick = i,
                    reason = %err,
                    "failed to get point"
                );
                return;
            }
        }
        if tick > 0 {
            self.last_completed_period
                .fetch_max(tick - 1, Ordering::AcqRel);
        }

        // Update epoch ticks
        let start_epoch = self.last_completed_epoch.load(Ordering::Acquire) + 1;
        for i in start_epoch..epoch_tick {
            zinfo!(
                target: targets::CONSENSUS,
                submodule = "points",
                tick = i,
                "create epoch point"
            );
            if let Err(err) = self.epoch_points.get_point(i as u64) {
                zerror!(
                    target: targets::CONSENSUS,
                    submodule = "points",
                    tick = i,
                    reason = %err,
                    "failed to get point"
                );
                return;
            }
        }
        if epoch_tick > 0 {
            self.last_completed_epoch
                .fetch_max(epoch_tick - 1, Ordering::AcqRel);
        }
    }

    /// Handles canonical momentum rollback by rewinding `last_completed_period` and
    /// `last_completed_epoch` to the new unfinished boundary and invalidating affected
    /// stored/cached period and epoch points in [`ConsensusDb`].
    ///
    /// Preserves strict B11 `#6` `EndHash` validation on every subsequent read.
    fn delete_momentum(&self, detailed: &DetailedMomentum) {
        let block = &detailed.momentum;
        let deleted_tick = self.period_points.to_tick(block.timestamp_time()) as i64;

        // Deleting the first momentum of `deleted_tick` also un-finishes any earlier tick that
        // the rolled-back frontier moved back into.
        let target_tick = self
            .frontier_tick()
            .map_or(deleted_tick, |ft| ft.min(deleted_tick));
        self.rewind(target_tick, deleted_tick);
    }
}

/// Aggregates lower [`PointsReader`] ticks into higher compound ticks (e.g. periods -> epochs)
/// (`consensus.compoundPoints`).
pub struct CompoundPoints {
    chain_ticker: Arc<dyn ChainTicker>,
    db: Arc<ConsensusDb>,
    prefix: u8,
    lower_multiplier: u64,
    lower: Arc<dyn PointsReader>,
}

/// Creates a new [`CompoundPoints`] (`consensus.newCompoundPoints`).
pub fn new_compound_points(
    lower: Arc<dyn PointsReader>,
    chain_ticker: Arc<dyn ChainTicker>,
    db: Arc<ConsensusDb>,
    prefix: u8,
) -> Arc<CompoundPoints> {
    let lower_multiplier = lower
        .tick_multiplier(chain_ticker.as_ref())
        .expect("lower ticker must divide compound ticker");

    Arc::new(CompoundPoints {
        chain_ticker,
        db,
        prefix,
        lower_multiplier,
        lower,
    })
}

impl Ticker for CompoundPoints {
    fn to_time(&self, tick: u64) -> (SystemTime, SystemTime) {
        self.chain_ticker.to_time(tick)
    }

    fn to_tick(&self, tm: SystemTime) -> u64 {
        self.chain_ticker.to_tick(tm)
    }

    fn tick_multiplier(&self, bigger: &dyn Ticker) -> Result<u64, TickerError> {
        self.chain_ticker.tick_multiplier(bigger)
    }
}

impl CompoundPoints {
    fn generate_point_from_lower(
        &self,
        momentum_store: &dyn ConsensusMomentumStore,
        tick: u64,
        end_block: &Momentum,
    ) -> Result<Point, ConsensusError> {
        let mut result = new_empty_point(end_block.hash);
        let start = tick
            .checked_mul(self.lower_multiplier)
            .ok_or_else(|| ConsensusError::Other(format!("compound tick {tick} range overflow")))?;
        let end = start
            .checked_add(self.lower_multiplier)
            .ok_or_else(|| ConsensusError::Other(format!("compound tick {tick} range overflow")))?;
        let mut num_present: i64 = 0;

        let mut i = end - 1;
        loop {
            let p = self.lower.get_point_at(Some(momentum_store), i)?;
            match p {
                None => {
                    if num_present > 0 {
                        return Err(ConsensusError::FrontierMovedDuringWalk {
                            lower_tick: i,
                            tick,
                            merged_tick: i + 1,
                        });
                    }
                }
                Some(pt) => {
                    num_present += 1;
                    // B11 #6: strict EndHash/PrevHash boundary continuity check inside left_append.
                    result.left_append(&pt)?;
                }
            }
            if i == start {
                break;
            }
            i -= 1;
        }

        if num_present == 0 {
            return Err(ConsensusError::NoLowerPoints {
                tick,
                start,
                end_inclusive: end - 1,
            });
        }

        // Divide weight by the number of lower points merged (Go `Quo` -> `I512::trunc_div`).
        result.total_weight = I512::ZERO;
        let big_rate = I512::from_i64(num_present);
        for p in result.pillars.values_mut() {
            p.weight = p
                .weight
                .trunc_div(big_rate)
                .ok_or(ConsensusError::WeightOverflow)?;
            result.total_weight = result
                .total_weight
                .checked_add(p.weight)
                .ok_or(ConsensusError::WeightOverflow)?;
        }

        Ok(result)
    }
}

impl PointsReader for CompoundPoints {
    fn get_point(&self, tick: u64) -> Result<Option<Arc<Point>>, ConsensusError> {
        let store = self.chain_ticker.frontier_store();
        self.get_point_at(store.as_deref(), tick)
    }

    fn get_point_at(
        &self,
        momentum_store: Option<&dyn ConsensusMomentumStore>,
        tick: u64,
    ) -> Result<Option<Arc<Point>>, ConsensusError> {
        let Some(momentum_store) = momentum_store else {
            return Err(ConsensusError::NoMomentumStore);
        };
        if !self.chain_ticker.has_started_at(momentum_store, tick)? {
            return Ok(None);
        }

        let end_block = self.chain_ticker.get_end_block_at(momentum_store, tick)?;
        let finished = self.chain_ticker.is_finished_at(momentum_store, tick)?;

        let db_point = self.db.get_point_by_height(self.prefix, tick)?;
        // Only finished points are stored; an unfinished view must neither reuse a cached
        // completed point (even on matching end_hash, whose tail lower ticks may be empty in the
        // completed view) nor evict it. B11 #6: strict EndHash match required!
        if let Some(db_point) = db_point {
            if finished {
                if db_point.end_hash != end_block.hash {
                    self.db.delete_point_by_height(self.prefix, tick)?;
                } else {
                    return Ok(Some(db_point));
                }
            }
        }

        let point = self.generate_point_from_lower(momentum_store, tick, &end_block)?;

        if finished {
            self.db.store_point_by_height(self.prefix, tick, &point)?;
        }

        Ok(Some(Arc::new(point)))
    }
}

/// Computes and caches pillar performance points per election tick (`consensus.periodPoints`).
pub struct PeriodPoints {
    chain_ticker: Arc<dyn ChainTicker>,
    db: Arc<ConsensusDb>,
    election_reader: Option<Arc<dyn ElectionReader>>,
}

/// Creates a new [`PeriodPoints`] (`consensus.newPeriodPoints`).
pub fn new_period_points(
    election_reader: Option<Arc<dyn ElectionReader>>,
    chain_ticker: Arc<dyn ChainTicker>,
    db: Arc<ConsensusDb>,
) -> Arc<PeriodPoints> {
    Arc::new(PeriodPoints {
        chain_ticker,
        db,
        election_reader,
    })
}

impl Ticker for PeriodPoints {
    fn to_time(&self, tick: u64) -> (SystemTime, SystemTime) {
        self.chain_ticker.to_time(tick)
    }

    fn to_tick(&self, tm: SystemTime) -> u64 {
        self.chain_ticker.to_tick(tm)
    }

    fn tick_multiplier(&self, bigger: &dyn Ticker) -> Result<u64, TickerError> {
        self.chain_ticker.tick_multiplier(bigger)
    }
}

impl PeriodPoints {
    fn generate_point_from_chain(
        &self,
        momentum_store: &dyn ConsensusMomentumStore,
        tick: u64,
        end_block: &Momentum,
    ) -> Result<Point, ConsensusError> {
        let Some(er) = self.election_reader.as_ref() else {
            return Err(ConsensusError::Other(format!(
                "no election reader configured to generate period point {tick}"
            )));
        };

        let election = er.election_by_tick_at(Some(momentum_store), tick)?;
        let mut point = new_empty_point(end_block.hash);

        let blocks = self.chain_ticker.get_content_at(momentum_store, tick)?;
        if !blocks.is_empty() {
            point.prev_hash = blocks[0].previous_hash;
            point.end_hash = blocks[blocks.len() - 1].hash;

            let mut name_lookup: HashMap<Address, &str> =
                HashMap::with_capacity(election.producers.len());
            for el in &election.producers {
                name_lookup.insert(el.producer, el.name.as_str());
            }

            for v in &blocks {
                let name = name_lookup.get(&v.producer()).copied().unwrap_or("");
                point
                    .pillars
                    .entry(name.to_string())
                    .and_modify(|p| p.add_num(0, 1))
                    .or_insert_with(|| ProducerDetail::new(0, 1, I512::ZERO));
            }
        }

        // Add expected blocks
        for v in &election.producers {
            point
                .pillars
                .entry(v.name.clone())
                .and_modify(|p| p.add_num(1, 0))
                .or_insert_with(|| ProducerDetail::new(1, 0, I512::ZERO));
        }

        // Add weight
        for delegation in &election.delegations {
            point.total_weight = point
                .total_weight
                .checked_add(delegation.weight)
                .ok_or(ConsensusError::WeightOverflow)?;
            match point.pillars.get_mut(&delegation.name) {
                Some(p) => {
                    p.weight = p
                        .weight
                        .checked_add(delegation.weight)
                        .ok_or(ConsensusError::WeightOverflow)?;
                }
                None => {
                    point.pillars.insert(
                        delegation.name.clone(),
                        ProducerDetail::new(0, 0, delegation.weight),
                    );
                }
            }
        }

        Ok(point)
    }
}

impl PointsReader for PeriodPoints {
    fn get_point(&self, tick: u64) -> Result<Option<Arc<Point>>, ConsensusError> {
        let store = self.chain_ticker.frontier_store();
        self.get_point_at(store.as_deref(), tick)
    }

    fn get_point_at(
        &self,
        momentum_store: Option<&dyn ConsensusMomentumStore>,
        tick: u64,
    ) -> Result<Option<Arc<Point>>, ConsensusError> {
        let Some(momentum_store) = momentum_store else {
            return Err(ConsensusError::NoMomentumStore);
        };
        if !self.chain_ticker.has_started_at(momentum_store, tick)? {
            return Ok(None);
        }

        let end_block = self.chain_ticker.get_end_block_at(momentum_store, tick)?;
        let finished = self.chain_ticker.is_finished_at(momentum_store, tick)?;

        if let Some(db_point) = self.db.get_point_by_height(PREFIX_PERIOD_POINT, tick)? {
            // B11 #6: strict EndHash check before reusing any stored period point.
            if db_point.end_hash == end_block.hash {
                // A period point's expected slots do not depend on whether the tick has finished,
                // so a matching entry serves finished and unfinished views alike.
                return Ok(Some(db_point));
            }
            // Only a finished view may invalidate a stored finished entry.
            if finished {
                self.db.delete_point_by_height(PREFIX_PERIOD_POINT, tick)?;
            }
        }

        let point = self.generate_point_from_chain(momentum_store, tick, &end_block)?;

        if finished {
            self.db
                .store_point_by_height(PREFIX_PERIOD_POINT, tick, &point)?;
        }

        Ok(Some(Arc::new(point)))
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use zenon_chain::ChainError;
    use zenon_common::logs::SaveLogs;
    use zenon_common::params::ConsensusConfig;
    use zenon_common::sync::Mutex;
    use zenon_common::ticker::new_ticker;
    use zenon_common::time::unix_secs_to_system_time;
    use zenon_common::types::{
        pub_key_to_address, Hash, HashHeight, PillarDelegationDetail, ZNN_TOKEN_STANDARD,
    };
    use zenon_store::{MemEngine, StateBackend, TableId, WriteBatch};

    use crate::election::ElectionManager;
    use crate::storage::create_point_key;

    use super::*;

    struct MutableStore {
        momentums: Vec<Momentum>,
        delegations: Vec<PillarDelegationDetail>,
    }

    impl ConsensusMomentumStore for MutableStore {
        fn get_frontier_momentum(&self) -> Result<Option<Momentum>, ChainError> {
            Ok(self.momentums.last().cloned())
        }

        fn get_momentums_by_height(
            &self,
            height: u64,
            higher: bool,
            count: u64,
        ) -> Result<Vec<Momentum>, ChainError> {
            let mut out = Vec::new();
            if higher {
                for m in &self.momentums {
                    if m.height >= height && m.height < height.saturating_add(count) {
                        out.push(m.clone());
                    }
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
            Ok(self.delegations.clone())
        }
    }

    struct ReorgableChain {
        genesis: Momentum,
        frontier: Mutex<Arc<MutableStore>>,
    }

    impl ReorgableChain {
        fn set_momentums(
            &self,
            momentums: Vec<Momentum>,
            delegations: Vec<PillarDelegationDetail>,
        ) {
            *self.frontier.lock() = Arc::new(MutableStore {
                momentums,
                delegations,
            });
        }
    }

    impl ConsensusChain for ReorgableChain {
        fn get_genesis_momentum(&self) -> Momentum {
            self.genesis.clone()
        }

        fn get_frontier_momentum_store(&self) -> Option<Arc<dyn ConsensusMomentumStore>> {
            Some(Arc::clone(&*self.frontier.lock()) as Arc<dyn ConsensusMomentumStore>)
        }

        fn get_momentum_store(
            &self,
            _identifier: HashHeight,
        ) -> Option<Arc<dyn ConsensusMomentumStore>> {
            Some(Arc::clone(&*self.frontier.lock()) as Arc<dyn ConsensusMomentumStore>)
        }

        fn register(&self, _listener: Arc<dyn MomentumEventListener>) {}
        fn unregister(&self, _listener: &Arc<dyn MomentumEventListener>) {}
    }

    fn make_mom(height: u64, ts_unix: u64, prev: Hash, pk: &[u8], tag: &[u8]) -> Momentum {
        Momentum {
            version: 1,
            chain_identifier: 1,
            height,
            hash: Hash::new(tag),
            previous_hash: prev,
            timestamp_unix: ts_unix,
            timestamp: Some(unix_secs_to_system_time(ts_unix as i64)),
            public_key: pk.to_vec(),
            ..Default::default()
        }
    }

    #[test]
    fn delete_momentum_rewinds_watermarks_invalidates_db_and_keeps_end_hash_strict() {
        let g_unix = 1_700_000_000u64;
        let pk_a = vec![0x11u8; 32];
        let pk_b = vec![0x22u8; 32];
        let addr_a = pub_key_to_address(&pk_a);
        let addr_b = pub_key_to_address(&pk_b);

        let mut b_a = HashMap::new();
        b_a.insert(addr_a, I512::from_u64(5_000));
        let mut b_b = HashMap::new();
        b_b.insert(addr_b, I512::from_u64(3_000));
        let delegs = vec![
            PillarDelegationDetail::new("alpha", addr_a, I512::from_u64(5_000), b_a),
            PillarDelegationDetail::new("beta", addr_b, I512::from_u64(3_000), b_b),
        ];

        // Period = 4s (block_time=2, node_count=2), Epoch = 8s (multiplier = 2).
        let cfg = ConsensusConfig {
            block_time: 2,
            node_count: 2,
            rand_count: 1,
            counting_zts: ZNN_TOKEN_STANDARD,
        };
        let g = make_mom(1, g_unix, Hash::ZERO, &pk_a, b"g");
        let m2 = make_mom(2, g_unix + 2, g.hash, &pk_a, b"m2"); // tick 0
        let m3_a = make_mom(3, g_unix + 4, m2.hash, &pk_a, b"m3-branch-a"); // tick 1
        let m4_a = make_mom(4, g_unix + 8, m3_a.hash, &pk_a, b"m4-branch-a"); // tick 2 (epoch 1)

        let chain = Arc::new(ReorgableChain {
            genesis: g.clone(),
            frontier: Mutex::new(Arc::new(MutableStore {
                momentums: vec![g.clone(), m2.clone(), m3_a.clone(), m4_a.clone()],
                delegations: delegs.clone(),
            })),
        });
        let db = Arc::new(ConsensusDb::in_memory(16, 16));
        let em = ElectionManager::new_with_config(
            Arc::clone(&chain) as Arc<dyn ConsensusChain>,
            Arc::clone(&db),
            cfg,
        );
        let epoch_ticker = Arc::new(new_ticker(g.timestamp_time(), Duration::from_secs(8)));
        let pts = PointsImpl::new(
            em,
            epoch_ticker,
            Arc::clone(&chain) as Arc<dyn ConsensusChain>,
            Arc::clone(&db),
        );

        // Insert m4_a: completes periods 0, 1 and epoch 0.
        pts.insert_momentum(&DetailedMomentum::new(m4_a.clone(), Vec::new()));
        assert_eq!(pts.last_completed_period(), 1);
        assert_eq!(pts.last_completed_epoch(), 0);
        let ep0_a = db
            .get_point_by_height(PREFIX_EPOCH_POINT, 0)
            .unwrap()
            .expect("epoch 0 stored");
        assert_eq!(ep0_a.end_hash, m3_a.hash);

        // Roll back m4_a (frontier returns to m3_a in tick 1) and then m3_a (frontier returns to m2 in tick 0).
        chain.set_momentums(vec![g.clone(), m2.clone(), m3_a.clone()], delegs.clone());
        pts.delete_momentum(&DetailedMomentum::new(m4_a, Vec::new()));
        assert_eq!(pts.last_completed_period(), 0);
        assert_eq!(pts.last_completed_epoch(), -1);
        assert!(db
            .get_point_by_height(PREFIX_PERIOD_POINT, 0)
            .unwrap()
            .is_some());
        assert!(db
            .get_point_by_height(PREFIX_PERIOD_POINT, 1)
            .unwrap()
            .is_none());
        assert!(db
            .get_point_by_height(PREFIX_EPOCH_POINT, 0)
            .unwrap()
            .is_none());

        chain.set_momentums(vec![g.clone(), m2.clone()], delegs.clone());
        pts.delete_momentum(&DetailedMomentum::new(m3_a, Vec::new()));
        assert_eq!(pts.last_completed_period(), -1);
        assert_eq!(pts.last_completed_epoch(), -1);
        assert!(db
            .get_point_by_height(PREFIX_PERIOD_POINT, 0)
            .unwrap()
            .is_none());

        // Now advance on Branch B (m3_b produced by beta + m4_b at tick 2) and verify new points
        // are recomputed with exact Branch B EndHash!
        let m3_b = make_mom(3, g_unix + 4, m2.hash, &pk_b, b"m3-branch-b");
        let m4_b = make_mom(4, g_unix + 8, m3_b.hash, &pk_b, b"m4-branch-b");
        chain.set_momentums(vec![g, m2, m3_b.clone(), m4_b.clone()], delegs);
        pts.insert_momentum(&DetailedMomentum::new(m4_b, Vec::new()));
        assert_eq!(pts.last_completed_period(), 1);
        assert_eq!(pts.last_completed_epoch(), 0);
        let ep0_b = pts.get_epoch_points().get_point(0).unwrap().unwrap();
        assert_eq!(ep0_b.end_hash, m3_b.hash);
        assert_ne!(ep0_b.end_hash, ep0_a.end_hash);
        assert_eq!(ep0_b.pillars["beta"].factual_num, 1);

        // B11 #6: Poison DB with stale EndHash at period 1 -> PeriodPoints MUST reject and regenerate!
        let mut stale = new_empty_point(Hash::new(b"stale-end-hash"));
        stale
            .pillars
            .insert("stale".into(), ProducerDetail::new(99, 99, I512::ZERO));
        db.store_point_by_height(PREFIX_PERIOD_POINT, 1, &stale)
            .unwrap();
        let refreshed = pts.get_period_points().get_point(1).unwrap().unwrap();
        assert_eq!(refreshed.end_hash, m3_b.hash);
        assert!(!refreshed.pillars.contains_key("stale"));
    }

    #[test]
    fn compound_point_cache_rejects_stale_end_hash_and_recomputes() {
        let g_unix = 1_700_000_000u64;
        let pk_a = vec![0x11u8; 32];
        let addr_a = pub_key_to_address(&pk_a);
        let mut backers = HashMap::new();
        backers.insert(addr_a, I512::from_u64(5_000));
        let delegs = vec![PillarDelegationDetail::new(
            "alpha",
            addr_a,
            I512::from_u64(5_000),
            backers,
        )];

        // Period = 4s (block_time=2, node_count=2), Epoch = 8s (multiplier = 2).
        let cfg = ConsensusConfig {
            block_time: 2,
            node_count: 2,
            rand_count: 1,
            counting_zts: ZNN_TOKEN_STANDARD,
        };
        let g = make_mom(1, g_unix, Hash::ZERO, &pk_a, b"cmp-g");
        let m2 = make_mom(2, g_unix + 2, g.hash, &pk_a, b"cmp-m2");
        let m3 = make_mom(3, g_unix + 4, m2.hash, &pk_a, b"cmp-m3");
        let m4 = make_mom(4, g_unix + 8, m3.hash, &pk_a, b"cmp-m4"); // epoch 0 finished

        let chain = Arc::new(ReorgableChain {
            genesis: g.clone(),
            frontier: Mutex::new(Arc::new(MutableStore {
                momentums: vec![g.clone(), m2, m3.clone(), m4],
                delegations: delegs,
            })),
        });
        let db = Arc::new(ConsensusDb::in_memory(16, 16));
        let em = ElectionManager::new_with_config(
            Arc::clone(&chain) as Arc<dyn ConsensusChain>,
            Arc::clone(&db),
            cfg,
        );
        let epoch_ticker = Arc::new(new_ticker(g.timestamp_time(), Duration::from_secs(8)));
        let pts = PointsImpl::new(
            em,
            epoch_ticker,
            Arc::clone(&chain) as Arc<dyn ConsensusChain>,
            Arc::clone(&db),
        );

        // Pre-populate epoch 0 in ConsensusDb with a stale EndHash and bogus pillar entry.
        let mut stale_epoch = new_empty_point(Hash::new(b"stale-epoch-end-hash"));
        stale_epoch.pillars.insert(
            "poisoned".into(),
            ProducerDetail::new(77, 77, I512::from_u64(999)),
        );
        db.store_point_by_height(PREFIX_EPOCH_POINT, 0, &stale_epoch)
            .unwrap();

        // CompoundPoints::get_point_at MUST detect db_point.end_hash != end_block.hash, evict
        // the stale entry, recompute from lower period points, and persist the valid epoch point!
        let recomputed = pts
            .get_epoch_points()
            .get_point(0)
            .unwrap()
            .expect("finished epoch 0 point");
        assert_eq!(recomputed.end_hash, m3.hash);
        assert!(!recomputed.pillars.contains_key("poisoned"));
        assert_eq!(recomputed.pillars["alpha"].weight, I512::from_u64(5_000));

        // DB entry was refreshed with the true end_hash.
        let persisted = db
            .get_point_by_height(PREFIX_EPOCH_POINT, 0)
            .unwrap()
            .expect("refreshed epoch 0 persisted");
        assert_eq!(persisted.end_hash, m3.hash);
        assert!(!persisted.pillars.contains_key("poisoned"));
    }

    #[test]
    fn delete_momentum_skips_absent_db_keys_without_spurious_writes() {
        use std::sync::atomic::AtomicUsize;
        use zenon_store::{MemEngine, StateBackend, StateSnapshot, StoreError, WriteBatch};

        struct CountingBackend {
            inner: MemEngine,
            commits: AtomicUsize,
        }
        impl StateBackend for CountingBackend {
            fn snapshot(&self) -> Result<Arc<dyn StateSnapshot>, StoreError> {
                self.inner.snapshot()
            }
            fn commit_batch(&self, batch: WriteBatch) -> Result<u64, StoreError> {
                self.commits.fetch_add(1, Ordering::SeqCst);
                self.inner.commit_batch(batch)
            }
        }

        let g_unix = 1_700_000_000u64;
        let pk_a = vec![0x11u8; 32];
        let addr_a = pub_key_to_address(&pk_a);
        let mut backers = HashMap::new();
        backers.insert(addr_a, I512::from_u64(5_000));
        let delegs = vec![PillarDelegationDetail::new(
            "alpha",
            addr_a,
            I512::from_u64(5_000),
            backers,
        )];
        let cfg = ConsensusConfig {
            block_time: 2,
            node_count: 2,
            rand_count: 1,
            counting_zts: ZNN_TOKEN_STANDARD,
        };
        let g = make_mom(1, g_unix, Hash::ZERO, &pk_a, b"skip-g");
        let m2 = make_mom(2, g_unix + 2, g.hash, &pk_a, b"skip-m2");

        let chain = Arc::new(ReorgableChain {
            genesis: g.clone(),
            frontier: Mutex::new(Arc::new(MutableStore {
                momentums: vec![g.clone()],
                delegations: delegs,
            })),
        });
        let backend = Arc::new(CountingBackend {
            inner: MemEngine::new(),
            commits: AtomicUsize::new(0),
        });
        let db = Arc::new(ConsensusDb::from_backend(
            Arc::clone(&backend) as Arc<dyn StateBackend>,
            16,
            16,
        ));
        let em = ElectionManager::new_with_config(
            Arc::clone(&chain) as Arc<dyn ConsensusChain>,
            Arc::clone(&db),
            cfg,
        );
        let epoch_ticker = Arc::new(new_ticker(g.timestamp_time(), Duration::from_secs(8)));
        let pts = PointsImpl::new(
            em,
            epoch_ticker,
            Arc::clone(&chain) as Arc<dyn ConsensusChain>,
            db,
        );

        // Rolling back m2 when neither period 0 nor epoch 0 exists in DB MUST perform 0 durable commits!
        assert_eq!(backend.commits.load(Ordering::SeqCst), 0);
        pts.delete_momentum(&DetailedMomentum::new(m2, Vec::new()));
        assert_eq!(backend.commits.load(Ordering::SeqCst), 0);
    }

    /// The chain goes back before the points do. Whatever a process that ended meanwhile has left,
    /// the next one deletes the points of what is no longer over, also if it ends on the way too.
    #[test]
    fn the_start_deletes_the_points_of_what_is_not_over() {
        use std::sync::atomic::AtomicUsize;
        use zenon_store::{StateSnapshot, StoreError};

        /// The process ends after so many writes.
        struct Ending(MemEngine, AtomicUsize);
        impl StateBackend for Ending {
            fn snapshot(&self) -> Result<Arc<dyn StateSnapshot>, StoreError> {
                self.0.snapshot()
            }
            fn commit_batch(&self, batch: WriteBatch) -> Result<u64, StoreError> {
                if self.1.load(Ordering::SeqCst) == 0 {
                    return Err(StoreError::Closed);
                }
                self.1.fetch_sub(1, Ordering::SeqCst);
                self.0.commit_batch(batch)
            }
        }

        // A momentum in each period of 4 s, two periods in an epoch.
        let start = 1_700_000_000;
        let pillar = [0x11; 32];
        let mut momentums = vec![make_mom(1, start, Hash::ZERO, &pillar, b"g")];
        for height in 2..=10 {
            let previous = momentums[height as usize - 2].hash;
            let time = start + 4 * (height - 1);
            momentums.push(make_mom(height, time, previous, &pillar, &[height as u8]));
        }
        let address = pub_key_to_address(&pillar);
        let weight = I512::from_u64(5_000);
        let backers = HashMap::from([(address, weight)]);
        let delegations = vec![PillarDelegationDetail::new(
            "alpha", address, weight, backers,
        )];
        let chain = Arc::new(ReorgableChain {
            genesis: momentums[0].clone(),
            frontier: Mutex::new(Arc::new(MutableStore {
                momentums: Vec::new(),
                delegations: Vec::new(),
            })),
        });
        let points = |backend: &Arc<Ending>| {
            let chain = Arc::clone(&chain) as Arc<dyn ConsensusChain>;
            let backend = Arc::clone(backend) as Arc<dyn StateBackend>;
            let db = Arc::new(ConsensusDb::from_backend(backend, 16, 16));
            let cfg = ConsensusConfig {
                block_time: 2,
                node_count: 2,
                rand_count: 1,
                counting_zts: ZNN_TOKEN_STANDARD,
            };
            let elections =
                ElectionManager::new_with_config(Arc::clone(&chain), Arc::clone(&db), cfg);
            let epochs = Arc::new(new_ticker(
                momentums[0].timestamp_time(),
                Duration::from_secs(8),
            ));
            PointsImpl::new(elections, epochs, chain, db)
        };
        let rows = |backend: &Arc<Ending>| -> Vec<Vec<u8>> {
            let snapshot = backend.snapshot().unwrap();
            let all = snapshot.range(TableId::Consensus, &[], &[2]).unwrap();
            all.map(|row| row.unwrap().0).collect()
        };
        // Grows to `height`, then the chain goes back to `to`.
        let grown = |height: usize, to: usize| {
            let backend = Arc::new(Ending(MemEngine::new(), AtomicUsize::new(usize::MAX)));
            let points = points(&backend);
            for height in 2..=height {
                chain.set_momentums(momentums[..height].to_vec(), delegations.clone());
                let momentum = momentums[height - 1].clone();
                points.insert_momentum(&DetailedMomentum::new(momentum, Vec::new()));
            }
            chain.set_momentums(momentums[..to].to_vec(), delegations.clone());
            backend
        };

        // The last period that is over is the first one of an epoch, or the last one.
        let ways = (1..=10).map(|to| (10, to)).chain((1..=9).map(|to| (9, to)));
        for (top, to) in ways {
            let straight = rows(&grown(to, to));
            assert_eq!(straight.len(), (to - 1) + (to - 1) / 2);
            let all = rows(&grown(top, to)).len();
            for writes in 0..=all - straight.len() {
                let backend = grown(top, to);
                backend.1.store(writes, Ordering::SeqCst);
                let (_, lines) = SaveLogs::of(|| points(&backend).delete_unfinished());
                assert_eq!(rows(&backend).len(), all - writes);
                // The first refusal ends it.
                let refused = lines.matches("failed to invalidate point").count();
                assert_eq!(refused, usize::from(writes < all - straight.len()));
                backend.1.store(usize::MAX, Ordering::SeqCst);
                let points = points(&backend);
                let found = points.last_completed_period();
                points.delete_unfinished();
                assert_eq!(rows(&backend), straight, "{top} to {to}, {writes} writes");
                assert_eq!(points.last_completed_period(), to as i64 - 2);
                let epochs = (found / 2).min((to as i64 - 1) / 2);
                assert_eq!(points.last_completed_epoch(), epochs - 1);
            }
        }
    }

    /// go-zenon-v1 reads no point at the start. One that does not decode only fails who asks for
    /// it (`PointStore.loadPeriodPoint`).
    #[test]
    fn a_corrupt_point_does_not_stop_the_start() {
        let g = make_mom(1, 1_700_000_000, Hash::ZERO, &[0x11; 32], b"corrupt-g");
        let chain = Arc::new(ReorgableChain {
            genesis: g.clone(),
            frontier: Mutex::new(Arc::new(MutableStore {
                momentums: vec![g.clone()],
                delegations: Vec::new(),
            })),
        });
        let backend: Arc<dyn StateBackend> = Arc::new(MemEngine::new());
        let mut batch = WriteBatch::new();
        for (tick, point) in [
            (0, new_empty_point(g.hash).marshal()),
            (1, b"not a point".to_vec()),
        ] {
            let key = create_point_key(PREFIX_PERIOD_POINT, tick);
            batch.put(TableId::Consensus, key.to_vec(), point);
        }
        backend.commit_batch(batch).unwrap();
        let db = Arc::new(ConsensusDb::from_backend(backend, 16, 16));
        let chain = chain as Arc<dyn ConsensusChain>;
        let elections = ElectionManager::new_with_config(
            Arc::clone(&chain),
            Arc::clone(&db),
            ConsensusConfig {
                block_time: 2,
                node_count: 2,
                rand_count: 1,
                counting_zts: ZNN_TOKEN_STANDARD,
            },
        );
        let epochs = Arc::new(new_ticker(g.timestamp_time(), Duration::from_secs(8)));
        let points = PointsImpl::new(elections, epochs, chain, Arc::clone(&db));
        assert_eq!(points.last_completed_period(), 1);
        assert!(db.get_point_by_height(PREFIX_PERIOD_POINT, 1).is_err());
    }
}
