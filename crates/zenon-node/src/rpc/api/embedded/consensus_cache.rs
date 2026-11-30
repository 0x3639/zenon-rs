//! Consensus cache for `PillarApi` weights and current epoch stats (`rpc/api/embedded/consensus_cache.go`).
//!
//! Follows `OWNERSHIP.tsv` row 50: releases `changes` mutex BEFORE running expensive
//! chain/consensus weight recomputation, coalesces refreshes with `updating`, and tracks
//! any spawned background refresh task in a `JoinSet` (no detached spawns).

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use num_bigint::BigInt;
use parking_lot::Mutex;
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;
use zenon_chain::Chain;
use zenon_common::params::ProtocolParams;
use zenon_consensus::{Consensus, EpochStats};

use crate::zenon::Zenon;

const CACHE_TTL: Duration = Duration::from_secs(5 * 60);

/// Caches pillar voting weights and current-epoch momentum stats.
pub trait ConsensusCache: Send + Sync {
    fn get(&self) -> (Option<HashMap<String, BigInt>>, Option<EpochStats>);
}

struct CacheInner {
    updating: bool,
    next_time: Option<SystemTime>,
    weights: Option<HashMap<String, BigInt>>,
    current_stats: Option<EpochStats>,
}

/// Concrete [`ConsensusCache`] implementation with tracked background refreshes.
pub struct ConsensusCacheImpl {
    testing: bool,
    chain: Arc<dyn Chain>,
    consensus: Arc<dyn Consensus>,
    params: Arc<ProtocolParams>,
    changes: Mutex<CacheInner>,
    cancel: CancellationToken,
    tasks: Mutex<JoinSet<()>>,
}

impl ConsensusCacheImpl {
    pub fn new(z: &Arc<dyn Zenon>, testing: bool) -> Arc<Self> {
        Arc::new(Self {
            testing,
            chain: z.chain(),
            consensus: z.consensus(),
            params: z.params(),
            changes: Mutex::new(CacheInner {
                updating: false,
                next_time: None,
                weights: None,
                current_stats: None,
            }),
            cancel: CancellationToken::new(),
            tasks: Mutex::new(JoinSet::new()),
        })
    }

    fn should_update_locked(&self, inner: &CacheInner) -> bool {
        if inner.updating {
            return false;
        }
        match inner.next_time {
            None => true,
            Some(next) => self.params.clock.now() > next,
        }
    }

    fn update(&self) {
        struct ResetGuard<'a>(&'a Mutex<CacheInner>);
        impl Drop for ResetGuard<'_> {
            fn drop(&mut self) {
                self.0.lock().updating = false;
            }
        }
        let _reset = ResetGuard(&self.changes);

        let Some(store) = self.chain.get_frontier_momentum_store() else {
            tracing::error!("failed to get frontier momentum store");
            return;
        };
        let frontier = match store.get_frontier_momentum() {
            Ok(Some(m)) => m,
            Ok(None) => {
                tracing::error!("failed to get frontier momentum: missing");
                return;
            }
            Err(err) => {
                tracing::error!(reason = %err, "failed to get frontier momentum");
                return;
            }
        };

        let reader = self.consensus.fixed_pillar_reader(frontier.identifier());
        let ts = frontier.timestamp.unwrap_or_else(|| {
            zenon_common::time::unix_secs_to_system_time(frontier.timestamp_unix as i64)
        });
        let epoch = reader.epoch_ticker().to_tick(ts);

        let weights = match reader.get_pillar_weights() {
            Ok(w) => w,
            Err(err) => {
                tracing::error!(reason = %err, "failed to get pillar weights");
                return;
            }
        };
        let stats = match reader.epoch_stats(epoch) {
            Ok(s) => s,
            Err(err) => {
                tracing::error!(reason = %err, "failed to get epoch stats");
                return;
            }
        };

        let next_time = self.params.clock.now() + CACHE_TTL;
        let mut inner = self.changes.lock();
        inner.weights = Some(weights);
        inner.current_stats = stats;
        inner.next_time = Some(next_time);
    }

    pub fn get_arc(self: &Arc<Self>) -> (Option<HashMap<String, BigInt>>, Option<EpochStats>) {
        if self.testing {
            self.update();
            let inner = self.changes.lock();
            return (inner.weights.clone(), inner.current_stats.clone());
        }

        let need_spawn = {
            let mut inner = self.changes.lock();
            if self.should_update_locked(&inner) && !self.cancel.is_cancelled() {
                inner.updating = true;
                true
            } else {
                false
            }
        };

        if need_spawn {
            let me = Arc::clone(self);
            if let Ok(handle) = tokio::runtime::Handle::try_current() {
                let mut tasks = self.tasks.lock();
                while tasks.try_join_next().is_some() {}
                tasks.spawn_on(
                    async move {
                        let _ = tokio::task::spawn_blocking(move || me.update()).await;
                    },
                    &handle,
                );
            } else {
                // Outside a Tokio runtime, fall back to synchronous update without detached threads.
                me.update();
            }
        }

        let inner = self.changes.lock();
        (inner.weights.clone(), inner.current_stats.clone())
    }
}

impl Drop for ConsensusCacheImpl {
    fn drop(&mut self) {
        self.cancel.cancel();
        self.tasks.get_mut().abort_all();
    }
}

/// Wrapper implementing [`ConsensusCache`] over `Arc<ConsensusCacheImpl>`.
pub struct ArcConsensusCache(pub Arc<ConsensusCacheImpl>);

impl ConsensusCache for ArcConsensusCache {
    fn get(&self) -> (Option<HashMap<String, BigInt>>, Option<EpochStats>) {
        self.0.get_arc()
    }
}

pub fn new_consensus_cache(z: &Arc<dyn Zenon>, testing: bool) -> Arc<dyn ConsensusCache> {
    Arc::new(ArcConsensusCache(ConsensusCacheImpl::new(z, testing)))
}
