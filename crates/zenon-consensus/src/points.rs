//! Period and epoch pillar performance points (`consensus/points.go`).
//!
//! Follows `OWNERSHIP.tsv`: `last_completed_period` and `last_completed_epoch` are synchronized
//! via [`AtomicI64`] so `MomentumEventListener::insert_momentum` updates them without holding any
//! lock across DB/chain I/O while readers observe progress atomically.

use std::collections::HashMap;
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::Arc;
use std::time::SystemTime;

use num_bigint::BigInt;
use zenon_chain::store::Momentum as MomentumStore;
use zenon_chain::{Chain, MomentumEventListener};
use zenon_common::logs::targets;
use zenon_common::ticker::{Ticker, TickerError};
use zenon_common::types::Address;
use zenon_nom::{DetailedMomentum, Momentum};

use crate::chain_ticker::{new_chain_ticker, ChainTicker};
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
        momentum_store: Option<&dyn MomentumStore>,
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
        chain: Arc<dyn Chain>,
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
            new_chain_ticker(chain, epoch_ticker),
            Arc::clone(&db),
            PREFIX_EPOCH_POINT,
        );

        let mut last_completed_period: i64 = -1;
        // Binary search to determine the last completed period based on DB (matches Go points.go:46)
        for i in (0..=30).rev() {
            let now = last_completed_period + (1i64 << i);
            let p = db
                .get_point_by_height(PREFIX_PERIOD_POINT, now as u64)
                .expect("consensus DB error during points initialization");
            if p.is_some() {
                last_completed_period = now;
            }
        }

        let epoch_tick_multiplier = period_points
            .tick_multiplier(epoch_points.as_ref())
            .expect("period ticker must divide epoch ticker");

        let last_completed_epoch = (last_completed_period / (epoch_tick_multiplier as i64)) - 1;

        Arc::new(Self {
            period_points,
            epoch_points,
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
            last_completed_period: AtomicI64::new(-1),
            last_completed_epoch: AtomicI64::new(-1),
            epoch_tick_multiplier,
        })
    }

    /// Returns the last completed period tick index (`-1` if none).
    pub fn last_completed_period(&self) -> i64 {
        self.last_completed_period.load(Ordering::Acquire)
    }

    /// Returns the last completed epoch tick index (`-1` if none).
    pub fn last_completed_epoch(&self) -> i64 {
        self.last_completed_epoch.load(Ordering::Acquire)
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
            tracing::debug!(
                target: targets::CONSENSUS,
                submodule = "points",
                tick = i,
                "create period point"
            );
            if let Err(err) = self.period_points.get_point(i as u64) {
                tracing::error!(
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
            tracing::info!(
                target: targets::CONSENSUS,
                submodule = "points",
                tick = i,
                "create epoch point"
            );
            if let Err(err) = self.epoch_points.get_point(i as u64) {
                tracing::error!(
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

    fn delete_momentum(&self, _detailed: &DetailedMomentum) {}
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
        momentum_store: &dyn MomentumStore,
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

        // Divide weight by the number of lower points merged (Go `Quo` -> Rust `/`).
        result.total_weight = BigInt::ZERO;
        let big_rate = BigInt::from(num_present);
        for p in result.pillars.values_mut() {
            p.weight = &p.weight / &big_rate;
            result.total_weight += &p.weight;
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
        momentum_store: Option<&dyn MomentumStore>,
        tick: u64,
    ) -> Result<Option<Arc<Point>>, ConsensusError> {
        let Some(momentum_store) = momentum_store else {
            return Err(ConsensusError::NoMomentumStore);
        };
        if !self.chain_ticker.has_started_at(momentum_store, tick) {
            return Ok(None);
        }

        let end_block = self.chain_ticker.get_end_block_at(momentum_store, tick)?;
        let finished = self.chain_ticker.is_finished_at(momentum_store, tick);

        let db_point = self.db.get_point_by_height(self.prefix, tick)?;
        // Only finished points are stored; an unfinished view must neither reuse a cached
        // completed point (even on matching end_hash, whose tail lower ticks may be empty in the
        // completed view) nor evict it.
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
        momentum_store: &dyn MomentumStore,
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
                    .or_insert_with(|| ProducerDetail::new(0, 1, BigInt::ZERO));
            }
        }

        // Add expected blocks
        for v in &election.producers {
            point
                .pillars
                .entry(v.name.clone())
                .and_modify(|p| p.add_num(1, 0))
                .or_insert_with(|| ProducerDetail::new(1, 0, BigInt::ZERO));
        }

        // Add weight
        for delegation in &election.delegations {
            point.total_weight += &delegation.weight;
            point
                .pillars
                .entry(delegation.name.clone())
                .and_modify(|p| p.weight += &delegation.weight)
                .or_insert_with(|| ProducerDetail::new(0, 0, delegation.weight.clone()));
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
        momentum_store: Option<&dyn MomentumStore>,
        tick: u64,
    ) -> Result<Option<Arc<Point>>, ConsensusError> {
        let Some(momentum_store) = momentum_store else {
            return Err(ConsensusError::NoMomentumStore);
        };
        if !self.chain_ticker.has_started_at(momentum_store, tick) {
            return Ok(None);
        }

        let end_block = self.chain_ticker.get_end_block_at(momentum_store, tick)?;
        let finished = self.chain_ticker.is_finished_at(momentum_store, tick);

        if let Some(db_point) = self.db.get_point_by_height(PREFIX_PERIOD_POINT, tick)? {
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
