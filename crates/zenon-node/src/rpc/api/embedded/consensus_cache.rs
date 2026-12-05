//! Consensus cache for `PillarApi` weights and current epoch stats
//! (`rpc/api/embedded/consensus_cache.go`).
//!
//! The cached value is an immutable [`ConsensusCacheSnapshot`] shared by `Arc` (no map cloning
//! on hits). Refresh rules:
//!
//! - **Cold start** (no snapshot yet): the first caller performs the refresh itself while
//!   concurrent cold callers wait on the same refresh (singleflight), so the first RPC call
//!   never reports zero pillar weights or empty stats (v1 returned `(None, None)` here).
//! - **Stale** (older than 5 minutes): one background refresh is started (coalesced with
//!   `updating`) on the node's `TaskGroup` when available, so `Zenon::stop` joins it
//!   deterministically; callers keep reading the previous snapshot meanwhile.
//! - `testing` refreshes synchronously on every call (Go `testing` flag).
//!
//! No lock is held across the consensus reads except the cold-start singleflight lock, which
//! only cold callers ever take.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use zenon_chain::Chain;
use zenon_common::logs::targets;
use zenon_common::math::I512;
use zenon_common::params::ProtocolParams;
use zenon_common::sync::{Mutex, RwLock};
use zenon_common::task::TaskGroup;
use zenon_common::zerror;
use zenon_consensus::{Consensus, EpochStats};

use crate::zenon::Zenon;

const CACHE_TTL: Duration = Duration::from_secs(5 * 60);

/// One consistent view of pillar weights and the current epoch's stats.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ConsensusCacheSnapshot {
    pub weights: HashMap<String, I512>,
    pub current_stats: Option<EpochStats>,
}

/// Caches pillar voting weights and current-epoch momentum stats.
pub trait ConsensusCache: Send + Sync {
    /// The current snapshot (`None` only if no refresh has ever succeeded).
    fn get(&self) -> Option<Arc<ConsensusCacheSnapshot>>;
}

struct RefreshState {
    updating: bool,
    next_time: Option<SystemTime>,
}

/// Concrete [`ConsensusCache`] implementation.
pub struct ConsensusCacheImpl {
    testing: bool,
    chain: Arc<Chain>,
    consensus: Arc<dyn Consensus>,
    params: Arc<ProtocolParams>,
    tasks: Option<Arc<TaskGroup>>,
    snapshot: RwLock<Option<Arc<ConsensusCacheSnapshot>>>,
    state: Mutex<RefreshState>,
    cold_start: Mutex<()>,
}

impl ConsensusCacheImpl {
    pub fn new(z: &Arc<dyn Zenon>, testing: bool) -> Arc<Self> {
        Arc::new(Self {
            testing,
            chain: z.chain(),
            consensus: z.consensus(),
            params: z.params(),
            tasks: z.background_tasks(),
            snapshot: RwLock::new(None),
            state: Mutex::new(RefreshState {
                updating: false,
                next_time: None,
            }),
            cold_start: Mutex::new(()),
        })
    }

    fn compute(&self) -> Option<ConsensusCacheSnapshot> {
        let Some(store) = self.chain.get_frontier_momentum_store() else {
            zerror!(target: targets::RPC, "failed to get frontier momentum store");
            return None;
        };
        let frontier = match store.get_frontier_momentum() {
            Ok(Some(m)) => m,
            Ok(None) => {
                zerror!(target: targets::RPC, "failed to get frontier momentum: missing");
                return None;
            }
            Err(err) => {
                zerror!(target: targets::RPC, reason = %err, "failed to get frontier momentum");
                return None;
            }
        };

        let reader = self.consensus.fixed_pillar_reader(frontier.identifier());
        let epoch = reader.epoch_ticker().to_tick(frontier.timestamp_time());

        let weights = match reader.get_pillar_weights() {
            Ok(w) => w,
            Err(err) => {
                zerror!(target: targets::RPC, reason = %err, "failed to get pillar weights");
                return None;
            }
        };
        let current_stats = match reader.epoch_stats(epoch) {
            Ok(s) => s,
            Err(err) => {
                zerror!(target: targets::RPC, reason = %err, "failed to get epoch stats");
                return None;
            }
        };
        Some(ConsensusCacheSnapshot {
            weights,
            current_stats,
        })
    }

    /// Recomputes and publishes a snapshot; always clears `updating`.
    fn update(&self) {
        let computed = self.compute();
        let mut state = self.state.lock();
        state.updating = false;
        if let Some(snap) = computed {
            state.next_time = Some(self.params.clock.now() + CACHE_TTL);
            drop(state);
            *self.snapshot.write() = Some(Arc::new(snap));
        }
    }

    fn current(&self) -> Option<Arc<ConsensusCacheSnapshot>> {
        self.snapshot.read().clone()
    }

    /// Returns the cached snapshot, refreshing as described in the module docs.
    pub fn get_arc(self: &Arc<Self>) -> Option<Arc<ConsensusCacheSnapshot>> {
        if self.testing {
            self.update();
            return self.current();
        }

        if self.current().is_none() {
            // Cold start: singleflight synchronous refresh.
            let _flight = self.cold_start.lock();
            if self.current().is_none() {
                self.state.lock().updating = true;
                self.update();
            }
            return self.current();
        }

        let need_refresh = {
            let mut state = self.state.lock();
            let stale = match state.next_time {
                None => true,
                Some(next) => self.params.clock.now() > next,
            };
            if stale && !state.updating {
                state.updating = true;
                true
            } else {
                false
            }
        };
        if need_refresh {
            let me = Arc::clone(self);
            match (&self.tasks, tokio::runtime::Handle::try_current()) {
                (Some(tasks), Ok(_)) if !tasks.token().is_cancelled() => {
                    tasks.spawn_async(move |_resolver| async move { me.update() });
                }
                _ => me.update(),
            }
        }
        self.current()
    }
}

/// Wrapper implementing [`ConsensusCache`] over `Arc<ConsensusCacheImpl>`.
pub struct ArcConsensusCache(pub Arc<ConsensusCacheImpl>);

impl ConsensusCache for ArcConsensusCache {
    fn get(&self) -> Option<Arc<ConsensusCacheSnapshot>> {
        self.0.get_arc()
    }
}

pub fn new_consensus_cache(z: &Arc<dyn Zenon>, testing: bool) -> Arc<dyn ConsensusCache> {
    Arc::new(ArcConsensusCache(ConsensusCacheImpl::new(z, testing)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::zenon::mock::new_mock_zenon;

    // Cold start: the first caller refreshes synchronously (v1 returned `(None, None)` here, so
    // the first RPC reported zero pillar weights), concurrent cold callers wait on that single
    // refresh and share its snapshot, and a warm call within the TTL serves the same snapshot.
    #[test]
    fn cold_start_refreshes_synchronously_once_for_concurrent_callers() {
        let mock = new_mock_zenon();
        let z: Arc<dyn Zenon> = mock.clone();
        let cache = ConsensusCacheImpl::new(&z, false);
        let callers = 8;
        let barrier = Arc::new(std::sync::Barrier::new(callers));
        let handles: Vec<_> = (0..callers)
            .map(|_| {
                let cache = Arc::clone(&cache);
                let barrier = Arc::clone(&barrier);
                std::thread::spawn(move || {
                    barrier.wait();
                    cache.get_arc()
                })
            })
            .collect();
        let snaps: Vec<Arc<ConsensusCacheSnapshot>> = handles
            .into_iter()
            .map(|h| {
                h.join()
                    .expect("cold caller")
                    .expect("a cold start returns the refreshed snapshot")
            })
            .collect();
        for snap in &snaps {
            assert!(
                Arc::ptr_eq(snap, &snaps[0]),
                "concurrent cold callers share one refresh"
            );
        }
        assert!(
            !snaps[0].weights.is_empty(),
            "the first call already reports the genesis pillar weights"
        );
        let warm = cache.get_arc().expect("warm snapshot");
        assert!(
            Arc::ptr_eq(&warm, &snaps[0]),
            "a warm call within the TTL serves the cached snapshot"
        );
    }
}
