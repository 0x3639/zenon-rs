//! [`PillarReader`] implementation backed by a momentum store, election reader, and points system
//! (`consensus/api.go`).

use std::collections::HashMap;
use std::sync::Arc;

use num_bigint::BigInt;
use zenon_chain::store::Momentum as MomentumStore;
use zenon_common::ticker::Ticker;
use zenon_common::types::PillarDelegationDetail;

use crate::api::{EpochPillarStats, EpochStats, PillarReader};
use crate::election::ElectionReader;
use crate::error::ConsensusError;
use crate::points::Points;

/// Implements [`PillarReader`] on top of a momentum store (frontier or fixed snapshot),
/// [`ElectionReader`], and [`Points`] (`consensus.API`).
pub struct ConsensusApi {
    momentum_store: Option<Arc<dyn MomentumStore>>,
    er: Arc<dyn ElectionReader>,
    points: Arc<dyn Points>,
}

impl ConsensusApi {
    /// Creates a new [`ConsensusApi`] pinned to `momentum_store`.
    pub fn new(
        momentum_store: Option<Arc<dyn MomentumStore>>,
        er: Arc<dyn ElectionReader>,
        points: Arc<dyn Points>,
    ) -> Self {
        Self {
            momentum_store,
            er,
            points,
        }
    }
}

impl PillarReader for ConsensusApi {
    fn get_pillar_weights(&self) -> Result<HashMap<String, BigInt>, ConsensusError> {
        let Some(momentum_store) = self.momentum_store.as_deref() else {
            return Err(ConsensusError::NoMomentumStore);
        };
        let m = momentum_store
            .get_frontier_momentum()?
            .ok_or(ConsensusError::NoMomentumStore)?;

        let consensus_tick = self
            .points
            .get_period_points()
            .to_tick(m.timestamp_time())
            .saturating_sub(1);

        let point = self
            .points
            .get_period_points()
            .get_point_at(Some(momentum_store), consensus_tick)?
            .ok_or_else(|| ConsensusError::NoPeriodPoint {
                tick: consensus_tick,
                momentum: m.identifier(),
            })?;

        let weights = point
            .pillars
            .iter()
            .map(|(name, pillar)| (name.clone(), pillar.weight.clone()))
            .collect();
        Ok(weights)
    }

    fn epoch_ticker(&self) -> Arc<dyn Ticker> {
        self.points.get_epoch_points()
    }

    fn epoch_stats(&self, epoch: u64) -> Result<Option<EpochStats>, ConsensusError> {
        let Some(point) = self
            .points
            .get_epoch_points()
            .get_point_at(self.momentum_store.as_deref(), epoch)?
        else {
            return Ok(None);
        };

        let mut stats = EpochStats {
            epoch,
            pillars: HashMap::with_capacity(point.pillars.len()),
            total_weight: point.total_weight.clone(),
            total_blocks: 0,
        };

        for (pillar_name, v) in &point.pillars {
            stats.pillars.insert(
                pillar_name.clone(),
                EpochPillarStats {
                    epoch,
                    block_num: u64::from(v.factual_num),
                    expected_block_num: u64::from(v.expected_num),
                    weight: v.weight.clone(),
                    name: pillar_name.clone(),
                },
            );
            stats.total_blocks += u64::from(v.factual_num);
        }

        Ok(Some(stats))
    }

    fn get_pillar_delegations_by_epoch(
        &self,
        epoch: u64,
    ) -> Result<HashMap<String, PillarDelegationDetail>, ConsensusError> {
        let epoch_ticker = self.epoch_ticker();
        let multiplier = self.er.tick_multiplier(epoch_ticker.as_ref())?;

        let mut result: HashMap<String, PillarDelegationDetail> = HashMap::new();
        for i in 0..multiplier {
            let tick = epoch
                .checked_mul(multiplier)
                .and_then(|base| base.checked_add(i))
                .ok_or(ConsensusError::ElectionBeforeGenesis)?;
            let current = self
                .er
                .delegations_by_tick_at(self.momentum_store.as_deref(), tick)?;

            for c in current {
                match result.get_mut(&c.delegation.name) {
                    None => {
                        result.insert(c.delegation.name.clone(), c);
                    }
                    Some(existing) => {
                        existing.merge(&c);
                    }
                }
            }
        }

        for detail in result.values_mut() {
            detail.reduce(multiplier as i64);
        }
        Ok(result)
    }
}
