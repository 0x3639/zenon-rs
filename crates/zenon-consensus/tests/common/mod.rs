//! Shared test harness mocks for `zenon-consensus` integration tests.
//!
//! Provides composable in-memory [`ConsensusMomentumStore`] and [`ConsensusChain`] test doubles
//! backed by a real [`MomentumEventHub`] (zero `todo!()` / `unimplemented!()`).

#![forbid(unsafe_code)]
#![allow(dead_code)]

use std::collections::HashMap;
use std::sync::atomic::{AtomicIsize, Ordering};
use std::sync::Arc;
use std::time::SystemTime;

use zenon_chain::{ChainError, MomentumEventHub, MomentumEventListener};
use zenon_common::sync::{lock_rank, RwLock};
use zenon_common::types::{HashHeight, PillarDelegationDetail};
use zenon_consensus::chain_ticker::{ConsensusChain, ConsensusMomentumStore};
use zenon_nom::{DetailedMomentum, Momentum};

/// Immutable snapshot [`ConsensusMomentumStore`] backed by an in-memory momentum slice and
/// optional per-store pillar delegations.
pub struct InMemoryMomentumStore {
    pub momentums: Vec<Momentum>,
    pub delegations: Vec<PillarDelegationDetail>,
    pub drop_range: bool,
}

impl InMemoryMomentumStore {
    pub fn new(momentums: Vec<Momentum>, delegations: Vec<PillarDelegationDetail>) -> Arc<Self> {
        Arc::new(Self {
            momentums,
            delegations,
            drop_range: false,
        })
    }

    pub fn with_drop_range(mut momentums: Vec<Momentum>, drop_range: bool) -> Arc<Self> {
        for m in &mut momentums {
            m.ensure_cache();
        }
        Arc::new(Self {
            momentums,
            delegations: Vec::new(),
            drop_range,
        })
    }
}

impl ConsensusMomentumStore for InMemoryMomentumStore {
    fn get_frontier_momentum(&self) -> Result<Option<Momentum>, ChainError> {
        Ok(self.momentums.last().cloned())
    }

    fn get_momentums_by_height(
        &self,
        height: u64,
        higher: bool,
        count: u64,
    ) -> Result<Vec<Momentum>, ChainError> {
        if self.drop_range {
            return Ok(Vec::new());
        }
        if !higher {
            let mut out: Vec<Momentum> = self
                .momentums
                .iter()
                .filter(|m| m.height <= height)
                .rev()
                .take(count as usize)
                .cloned()
                .collect();
            out.reverse();
            return Ok(out);
        }
        let mut out = Vec::new();
        for h in height..height.saturating_add(count) {
            if let Some(m) = self.momentums.iter().find(|m| m.height == h) {
                out.push(m.clone());
            }
        }
        Ok(out)
    }

    fn get_momentum_before_time(
        &self,
        timestamp: SystemTime,
    ) -> Result<Option<Momentum>, ChainError> {
        let mut best: Option<&Momentum> = None;
        for m in &self.momentums {
            if m.timestamp_time() < timestamp {
                best = Some(m);
            }
        }
        Ok(best.cloned())
    }

    fn compute_pillar_delegations(&self) -> Result<Vec<PillarDelegationDetail>, ChainError> {
        Ok(self.delegations.clone())
    }
}

/// Configurable in-memory [`ConsensusChain`] test double with live-frontier switching, fixed
/// historical store lookup by [`HashHeight`], and a real [`MomentumEventHub`].
pub struct MockChain {
    genesis: Momentum,
    live: RwLock<Option<Arc<dyn ConsensusMomentumStore>>>,
    by_identifier: RwLock<HashMap<HashHeight, Arc<dyn ConsensusMomentumStore>>>,
    events: Arc<MomentumEventHub>,
    registered_listeners: AtomicIsize,
}

impl MockChain {
    pub fn new(genesis: Momentum, live: Option<Arc<dyn ConsensusMomentumStore>>) -> Arc<Self> {
        Arc::new(Self {
            genesis,
            live: RwLock::with_rank(live, lock_rank::L6),
            by_identifier: RwLock::with_rank(HashMap::new(), lock_rank::L6),
            events: Arc::new(MomentumEventHub::new()),
            registered_listeners: AtomicIsize::new(0),
        })
    }

    pub fn registered_listener_count(&self) -> isize {
        self.registered_listeners.load(Ordering::Acquire)
    }

    pub fn set_live(&self, store: Option<Arc<dyn ConsensusMomentumStore>>) {
        *self.live.write() = store;
    }

    pub fn put_store(&self, id: HashHeight, store: Arc<dyn ConsensusMomentumStore>) {
        self.by_identifier.write().insert(id, store);
    }

    pub fn broadcast_insert(&self, detailed: &DetailedMomentum) {
        self.events.broadcast_insert_momentum(detailed);
    }

    pub fn broadcast_delete(&self, detailed: &DetailedMomentum) {
        self.events.broadcast_delete_momentum(detailed);
    }
}

impl ConsensusChain for MockChain {
    fn get_genesis_momentum(&self) -> Momentum {
        self.genesis.clone()
    }

    fn get_frontier_momentum_store(&self) -> Option<Arc<dyn ConsensusMomentumStore>> {
        self.live.read().clone()
    }

    fn get_momentum_store(
        &self,
        identifier: HashHeight,
    ) -> Option<Arc<dyn ConsensusMomentumStore>> {
        self.by_identifier.read().get(&identifier).cloned()
    }

    fn register(&self, listener: Arc<dyn MomentumEventListener>) {
        self.events.register(listener);
        self.registered_listeners.fetch_add(1, Ordering::AcqRel);
    }

    fn unregister(&self, listener: &Arc<dyn MomentumEventListener>) {
        self.events.unregister(listener);
        self.registered_listeners.fetch_sub(1, Ordering::AcqRel);
    }
}
