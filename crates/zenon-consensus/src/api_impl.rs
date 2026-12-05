//! [`PillarReader`] implementation backed by a momentum store, election reader, and points system
//! (`consensus/api.go`).
//!
//! Uses [`ElectionReader::epoch_delegations_at`] for O(1) 0-loop cached epoch delegation lookups
//! backed by [`zenon_chain::indexes::DelegationIndex`]'s `4`-entry `epoch_delegations` LRU when
//! reading canonical finished epochs, falling back to exact Go per-tick averaging when uncached or
//! driven by custom [`ElectionReader`] doubles.

use std::collections::HashMap;
use std::sync::Arc;

use zenon_common::math::I512;
use zenon_common::ticker::Ticker;
use zenon_common::types::PillarDelegationDetail;

use crate::api::{EpochPillarStats, EpochStats, PillarReader};
use crate::chain_ticker::ConsensusMomentumStore;
use crate::election::ElectionReader;
use crate::error::ConsensusError;
use crate::points::Points;

/// Implements [`PillarReader`] on top of a momentum store (frontier or fixed snapshot),
/// [`ElectionReader`], and [`Points`] (`consensus.API`).
pub struct ConsensusApi {
    momentum_store: Option<Arc<dyn ConsensusMomentumStore>>,
    er: Arc<dyn ElectionReader>,
    points: Arc<dyn Points>,
}

impl ConsensusApi {
    /// Creates a new [`ConsensusApi`] pinned to `momentum_store`.
    pub fn new(
        momentum_store: Option<Arc<dyn ConsensusMomentumStore>>,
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
    fn get_pillar_weights(&self) -> Result<HashMap<String, I512>, ConsensusError> {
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
            .map(|(name, pillar)| (name.clone(), pillar.weight))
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
            total_weight: point.total_weight,
            total_blocks: 0,
        };

        for (pillar_name, v) in &point.pillars {
            stats.pillars.insert(
                pillar_name.clone(),
                EpochPillarStats {
                    epoch,
                    block_num: u64::from(v.factual_num),
                    expected_block_num: u64::from(v.expected_num),
                    weight: v.weight,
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

        // Fast 0-loop O(1) epoch lookup via `ElectionManager` + `DelegationIndex::epoch_delegations`
        // (verified against the pinned store's final epoch proof momentum hash).
        if let Some(cached) =
            self.er
                .epoch_delegations_at(self.momentum_store.as_deref(), epoch, multiplier)?
        {
            return Ok(cached);
        }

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

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::{Duration, SystemTime};

    use zenon_chain::indexes::DelegationIndex;
    use zenon_chain::{ChainError, MomentumEventListener};
    use zenon_common::params::ConsensusConfig;
    use zenon_common::sync::Mutex;
    use zenon_common::ticker::new_ticker;
    use zenon_common::time::unix_secs_to_system_time;
    use zenon_common::types::{pub_key_to_address, Hash, HashHeight, ZNN_TOKEN_STANDARD};
    use zenon_nom::{DetailedMomentum, Momentum};

    use crate::chain_ticker::ConsensusChain;
    use crate::election::ElectionManager;
    use crate::points::PointsImpl;
    use crate::storage::ConsensusDb;

    use super::*;

    struct CountingStore {
        momentums: Vec<Momentum>,
        delegations: Vec<PillarDelegationDetail>,
        compute_calls: Arc<AtomicUsize>,
    }

    impl ConsensusMomentumStore for CountingStore {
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
            self.compute_calls.fetch_add(1, Ordering::SeqCst);
            Ok(self.delegations.clone())
        }
    }

    struct MultiHeightChain {
        genesis: Momentum,
        frontier: Arc<CountingStore>,
        stores: Mutex<HashMap<HashHeight, Arc<CountingStore>>>,
        delegations: Arc<DelegationIndex>,
    }

    impl ConsensusChain for MultiHeightChain {
        fn get_genesis_momentum(&self) -> Momentum {
            self.genesis.clone()
        }

        fn get_frontier_momentum_store(&self) -> Option<Arc<dyn ConsensusMomentumStore>> {
            Some(Arc::clone(&self.frontier) as Arc<dyn ConsensusMomentumStore>)
        }

        fn get_momentum_store(
            &self,
            identifier: HashHeight,
        ) -> Option<Arc<dyn ConsensusMomentumStore>> {
            self.stores
                .lock()
                .get(&identifier)
                .map(|s| Arc::clone(s) as Arc<dyn ConsensusMomentumStore>)
        }

        fn register(&self, _listener: Arc<dyn MomentumEventListener>) {}
        fn unregister(&self, _listener: &Arc<dyn MomentumEventListener>) {}

        fn delegation_index(&self) -> Option<&Arc<DelegationIndex>> {
            Some(&self.delegations)
        }
    }

    #[test]
    fn get_pillar_delegations_by_epoch_hits_zero_loop_cache_and_stays_branch_safe() {
        let g_unix = 1_700_000_000u64;
        let pk_a = vec![0x11u8; 32];
        let pk_b = vec![0x22u8; 32];
        let addr_a = pub_key_to_address(&pk_a);

        // Period = 4s (block_time=2, node_count=2), Epoch = 16s (multiplier = 4 ticks: 0,1,2,3).
        // Tick 0 -> proof genesis+1s -> g (weight 1000)
        // Tick 1 -> proof genesis+1s -> g (weight 1000)
        // Tick 2 -> proof end(0)=g+4s -> m2 at g+2s (weight 3000)
        // Tick 3 -> proof end(1)=g+8s -> m3 at g+6s (weight 5000)
        // Exact Go average = (1000 + 1000 + 3000 + 5000) / 4 = 2500!
        let make_d = |w: u64| {
            let mut backers = HashMap::new();
            backers.insert(addr_a, I512::from_u64(w));
            vec![PillarDelegationDetail::new(
                "alpha",
                addr_a,
                I512::from_u64(w),
                backers,
            )]
        };

        let mk_m = |h: u64, ts: u64, prev: Hash, tag: &[u8]| Momentum {
            version: 1,
            chain_identifier: 1,
            height: h,
            hash: Hash::new(tag),
            previous_hash: prev,
            timestamp_unix: ts,
            timestamp: Some(unix_secs_to_system_time(ts as i64)),
            public_key: pk_a.clone(),
            ..Default::default()
        };

        let g = mk_m(1, g_unix, Hash::ZERO, b"g");
        let m2 = mk_m(2, g_unix + 2, g.hash, b"m2");
        let m3 = mk_m(3, g_unix + 6, m2.hash, b"m3");
        let m4 = mk_m(4, g_unix + 16, m3.hash, b"m4"); // epoch 0 finished

        let calls = Arc::new(AtomicUsize::new(0));
        let s_g = Arc::new(CountingStore {
            momentums: vec![g.clone()],
            delegations: make_d(1_000),
            compute_calls: Arc::clone(&calls),
        });
        let s_m2 = Arc::new(CountingStore {
            momentums: vec![g.clone(), m2.clone()],
            delegations: make_d(3_000),
            compute_calls: Arc::clone(&calls),
        });
        let s_m3 = Arc::new(CountingStore {
            momentums: vec![g.clone(), m2.clone(), m3.clone()],
            delegations: make_d(5_000),
            compute_calls: Arc::clone(&calls),
        });
        let s_m4 = Arc::new(CountingStore {
            momentums: vec![g.clone(), m2.clone(), m3.clone(), m4.clone()],
            delegations: make_d(9_000),
            compute_calls: Arc::clone(&calls),
        });

        let mut stores = HashMap::new();
        stores.insert(g.identifier(), s_g);
        stores.insert(m2.identifier(), s_m2);
        stores.insert(m3.identifier(), s_m3);
        stores.insert(m4.identifier(), Arc::clone(&s_m4));

        let di = Arc::new(DelegationIndex::new());
        let chain = Arc::new(MultiHeightChain {
            genesis: g.clone(),
            frontier: Arc::clone(&s_m4),
            stores: Mutex::new(stores),
            delegations: Arc::clone(&di),
        });
        let db = Arc::new(ConsensusDb::in_memory(16, 16));
        let em = ElectionManager::new_with_config(
            Arc::clone(&chain) as Arc<dyn ConsensusChain>,
            Arc::clone(&db),
            ConsensusConfig {
                block_time: 2,
                node_count: 2,
                rand_count: 1,
                counting_zts: ZNN_TOKEN_STANDARD,
            },
        );
        let epoch_ticker = Arc::new(new_ticker(g.timestamp_time(), Duration::from_secs(16)));
        let pts = PointsImpl::new(
            Arc::clone(&em) as Arc<dyn ElectionReader>,
            epoch_ticker,
            Arc::clone(&chain) as Arc<dyn ConsensusChain>,
            db,
        );

        let api = ConsensusApi::new(
            Some(Arc::clone(&s_m4) as Arc<dyn ConsensusMomentumStore>),
            Arc::clone(&em) as Arc<dyn ElectionReader>,
            pts.clone() as Arc<dyn Points>,
        );

        // First call computes exact 4-tick average = 2500 with proof-block dedup (3 unique proofs,
        // NOT 4!) and populates `em.epoch_proof_cache`.
        let first = api.get_pillar_delegations_by_epoch(0).unwrap();
        assert_eq!(first["alpha"].delegation.weight, I512::from_u64(2_500));
        assert_eq!(first["alpha"].backers[&addr_a], I512::from_u64(2_500));
        assert_eq!(calls.load(Ordering::SeqCst), 3);
        assert!(em.has_cached_epoch_delegations(0));

        // Clear `delegation_details_cache` BEFORE the second call so `epoch_proof_cache` itself
        // is genuinely proven to answer with ZERO store compute calls!
        em.clear_delegation_details_cache();
        let second = api.get_pillar_delegations_by_epoch(0).unwrap();
        assert_eq!(second, first);
        assert_eq!(calls.load(Ordering::SeqCst), 3);

        // Branch-pin safety: a forked pinned store whose final proof momentum hash differs must
        // NEVER receive canonical epoch 0's cached delegations!
        let m3_fork = Momentum {
            version: 1,
            chain_identifier: 1,
            height: 3,
            hash: Hash::new(b"m3-fork"),
            previous_hash: m2.hash,
            timestamp_unix: g_unix + 6,
            timestamp: Some(unix_secs_to_system_time((g_unix + 6) as i64)),
            public_key: pk_b,
            ..Default::default()
        };
        let m4_fork = Momentum {
            version: 1,
            chain_identifier: 1,
            height: 4,
            hash: Hash::new(b"m4-fork"),
            previous_hash: m3_fork.hash,
            timestamp_unix: g_unix + 16,
            timestamp: Some(unix_secs_to_system_time((g_unix + 16) as i64)),
            public_key: pk_a,
            ..Default::default()
        };
        let fork_store = Arc::new(CountingStore {
            momentums: vec![g, m2, m3_fork.clone(), m4_fork],
            delegations: make_d(7_000),
            compute_calls: Arc::clone(&calls),
        });
        let fork_api = ConsensusApi::new(
            Some(fork_store as Arc<dyn ConsensusMomentumStore>),
            Arc::clone(&em) as Arc<dyn ElectionReader>,
            pts as Arc<dyn Points>,
        );
        // `m3_fork` is not in `chain.stores`, so it must NOT return canonical `first` from cache!
        let fork_err = fork_api.get_pillar_delegations_by_epoch(0).unwrap_err();
        assert!(matches!(
            fork_err,
            ConsensusError::MissingProofMomentumStoreForTick { identifier, tick: 3 }
                if identifier == m3_fork.identifier()
        ));

        // Non-canonical epoch proofs MUST NEVER be inserted into `epoch_proof_cache`:
        // re-warm `delegation_details_cache` for g/m2/m3, then simulate a reorg removing m3/m4
        // from the canonical chain and clearing `epoch_proof_cache`. Querying the orphaned pinned
        // `s_m4` still succeeds from hash-keyed `delegation_details_cache`, yet `epoch_proof_cache`
        // MUST remain empty because `m3` is no longer canonical!
        for t in 0..4 {
            let _ = em.delegations_by_tick_at(Some(s_m4.as_ref()), t).unwrap();
        }
        chain.stores.lock().remove(&m3.identifier());
        chain.stores.lock().remove(&m4.identifier());
        em.delete_momentum(&DetailedMomentum::new(m4, Vec::new()));
        assert!(!em.has_cached_epoch_delegations(0));

        let orphaned = api.get_pillar_delegations_by_epoch(0).unwrap();
        assert_eq!(orphaned, first);
        assert!(
            !em.has_cached_epoch_delegations(0),
            "non-canonical orphaned epoch proof must NOT be cached in epoch_proof_cache"
        );
    }
}
