//! Chain-coupled tick schedule (`consensus/chain_ticker.go`) and narrow chain/store bridges.
//!
//! Couples a fixed-interval [`Ticker`] (anchored at genesis) with [`ConsensusChain`] (implemented
//! directly by concrete [`zenon_chain::Chain`]) so period and epoch ticks resolve onto momentum
//! chain segments using O(log N) [`TimestampIndex`] lookups and O(1) [`DelegationIndex`] weights
//! while remaining 100% snapshot-pinned across concurrent reorgs.
//!
//! Eliminates both `consensus/chain_ticker.go:81,94` `DealWithErr`/`.expect()` panic sites
//! (`docs/DEAL_WITH_ERR_LEDGER.md` Rows #30–#31) and preserves strict B11 `#6` `EndHash` checking.

use std::sync::Arc;
use std::time::SystemTime;

use zenon_chain::indexes::{DelegationIndex, TimestampIndex};
use zenon_chain::momentum::MomentumStore;
use zenon_chain::store::Genesis;
use zenon_chain::{Chain, ChainError, MomentumEventListener, MomentumPool, MomentumStepper};
use zenon_common::params::ProtocolParams;
use zenon_common::storage::KvRead;
use zenon_common::ticker::{Ticker, TickerError};
use zenon_common::time::system_time_to_unix_secs;
use zenon_common::types::{HashHeight, PillarDelegationDetail};
use zenon_nom::Momentum;
use zenon_store::{FrontierView, PinnedStagedView};

use crate::error::ConsensusError;

/// Overflow guard matching Go `chain_ticker.go:76,89,102,117` (`tick > (1<<62)-1`).
pub const MAX_TICK: u64 = (1u64 << 62) - 1;

/// Narrow read-only momentum-store surface required by `zenon-consensus`.
///
/// Implemented automatically for every `zenon_chain::momentum::MomentumStore<S>`
/// (`FrontierView`, `HistoricalView`, `FlatOverlay`, `MemKv`) and for the index-accelerated
/// [`IndexedFrontierMomentumStore`] returned by [`zenon_chain::Chain`].
pub trait ConsensusMomentumStore: Send + Sync {
    /// Returns the frontier momentum of this snapshot, or `Ok(None)` if empty.
    fn get_frontier_momentum(&self) -> Result<Option<Momentum>, ChainError>;

    /// Returns up to `count` momentums starting from `height` with exact Go wraparound semantics.
    fn get_momentums_by_height(
        &self,
        height: u64,
        higher: bool,
        count: u64,
    ) -> Result<Vec<Momentum>, ChainError>;

    /// Returns the latest momentum strictly before `timestamp`, or `Ok(None)` if absent.
    fn get_momentum_before_time(
        &self,
        timestamp: SystemTime,
    ) -> Result<Option<Momentum>, ChainError>;

    /// Computes active pillar delegations and per-backer ZNN balances at this snapshot.
    fn compute_pillar_delegations(&self) -> Result<Vec<PillarDelegationDetail>, ChainError>;

    /// Returns the store of the momentum `identifier` on the chain that ends with this snapshot,
    /// or `Ok(None)` if it is not there or this snapshot cannot tell.
    fn get_momentum_store(
        &self,
        identifier: HashHeight,
    ) -> Result<Option<Arc<dyn ConsensusMomentumStore>>, ChainError> {
        let _ = identifier;
        Ok(None)
    }

    /// Walks back through the chain that ends with this snapshot, or `None` if this snapshot
    /// cannot.
    fn delegation_stepper(&self) -> Option<Box<dyn DelegationStepper>> {
        None
    }
}

/// The delegations at many momentums of one chain in a single walk
/// (`points.HistoricalStepperProvider`).
pub trait DelegationStepper {
    /// The delegations at `identifier`, or `None` if it is not on this chain. Whoever asks for the
    /// newest momentum first pays for the way down only once.
    fn pillar_delegations_at(
        &mut self,
        identifier: HashHeight,
    ) -> Result<Option<Vec<PillarDelegationDetail>>, ChainError>;
}

impl DelegationStepper for MomentumStepper {
    fn pillar_delegations_at(
        &mut self,
        identifier: HashHeight,
    ) -> Result<Option<Vec<PillarDelegationDetail>>, ChainError> {
        self.step_to(identifier)?
            .map(|store| store.compute_pillar_delegations())
            .transpose()
    }
}

impl<S: KvRead + Send + Sync> ConsensusMomentumStore for MomentumStore<S> {
    fn get_frontier_momentum(&self) -> Result<Option<Momentum>, ChainError> {
        MomentumStore::get_frontier_momentum(self)
    }

    fn get_momentums_by_height(
        &self,
        height: u64,
        higher: bool,
        count: u64,
    ) -> Result<Vec<Momentum>, ChainError> {
        MomentumStore::get_momentums_by_height(self, height, higher, count)
    }

    fn get_momentum_before_time(
        &self,
        timestamp: SystemTime,
    ) -> Result<Option<Momentum>, ChainError> {
        MomentumStore::get_momentum_before_time(self, timestamp)
    }

    fn compute_pillar_delegations(&self) -> Result<Vec<PillarDelegationDetail>, ChainError> {
        MomentumStore::compute_pillar_delegations(self)
    }
}

/// Snapshot-pinned frontier view accelerated by [`TimestampIndex`] (O(log N) + 1 `HeightLog`
/// `pread`) and [`DelegationIndex`] (O(1) RAM) via single-lock canonical [`HashHeight`] guards,
/// automatically falling back to the pinned [`MomentumStore<Arc<PinnedStagedView>>`] on any
/// concurrent advance or same-height sibling reorg (zero ABA window).
pub struct IndexedFrontierMomentumStore {
    pinned_store: MomentumStore<Arc<PinnedStagedView>>,
    pinned_view: Arc<PinnedStagedView>,
    pool: Arc<MomentumPool>,
}

impl IndexedFrontierMomentumStore {
    /// The momentums of `pool` as `view` sees them.
    #[must_use]
    pub fn new(pool: Arc<MomentumPool>, view: Arc<PinnedStagedView>) -> Self {
        Self {
            pinned_store: MomentumStore::with_params(
                pool.genesis().cloned(),
                Arc::clone(&view),
                Arc::clone(pool.params()),
            ),
            pinned_view: view,
            pool,
        }
    }
}

impl ConsensusMomentumStore for IndexedFrontierMomentumStore {
    fn get_frontier_momentum(&self) -> Result<Option<Momentum>, ChainError> {
        self.pinned_store.get_frontier_momentum()
    }

    fn get_momentums_by_height(
        &self,
        height: u64,
        higher: bool,
        count: u64,
    ) -> Result<Vec<Momentum>, ChainError> {
        self.pinned_store
            .get_momentums_by_height(height, higher, count)
    }

    fn get_momentum_before_time(
        &self,
        timestamp: SystemTime,
    ) -> Result<Option<Momentum>, ChainError> {
        if self.pinned_view.is_closed() {
            return Err(ChainError::Store(zenon_store::StoreError::Closed));
        }
        let pinned_id = self.pinned_view.frontier();
        if pinned_id.height == 0 {
            return Ok(None);
        }
        // Single-lock canonical `HashHeight` check inside `TimestampIndex` eliminates ABA bleed
        // across same-height sibling reorgs.
        if let Some(opt_h) = self
            .pool
            .timestamp_index()
            .height_before_time_if_frontier(pinned_id, timestamp)
        {
            return match opt_h {
                None => Ok(None),
                Some(h) => match self.pinned_view.read_momentum(h) {
                    Ok(Some(bytes)) => Ok(Some(Momentum::deserialize(&bytes)?)),
                    Ok(None) => self.pinned_store.get_momentum_before_time(timestamp),
                    Err(err) => Err(ChainError::Store(err)),
                },
            };
        }
        self.pinned_store.get_momentum_before_time(timestamp)
    }

    fn compute_pillar_delegations(&self) -> Result<Vec<PillarDelegationDetail>, ChainError> {
        if self.pinned_view.is_closed() {
            return Err(ChainError::Store(zenon_store::StoreError::Closed));
        }
        let pinned_id = self.pinned_view.frontier();
        if pinned_id.height > 0 {
            if let Some(details) = self
                .pool
                .delegation_index()
                .compute_pillar_delegations_if_frontier(pinned_id)
            {
                return Ok(details);
            }
        }
        self.pinned_store.compute_pillar_delegations()
    }

    fn get_momentum_store(
        &self,
        identifier: HashHeight,
    ) -> Result<Option<Arc<dyn ConsensusMomentumStore>>, ChainError> {
        let view = Arc::clone(&self.pinned_view);
        let store = self.pool.momentum_store_in(view, identifier)?;
        Ok(store.map(|store| Arc::new(store) as Arc<dyn ConsensusMomentumStore>))
    }

    fn delegation_stepper(&self) -> Option<Box<dyn DelegationStepper>> {
        let view = Arc::clone(&self.pinned_view);
        Some(Box::new(self.pool.momentum_stepper_in(view)))
    }
}

/// Narrow chain surface required by `zenon-consensus`, implemented directly by concrete
/// [`zenon_chain::Chain`].
pub trait ConsensusChain: Send + Sync {
    /// Returns the chain's genesis momentum.
    fn get_genesis_momentum(&self) -> Momentum;

    /// Returns a lock-free momentum store anchored at the current staged frontier (`None` if closed).
    fn get_frontier_momentum_store(&self) -> Option<Arc<dyn ConsensusMomentumStore>>;

    /// Returns a lock-free momentum store anchored at `identifier`, or `None` if absent/closed.
    fn get_momentum_store(&self, identifier: HashHeight)
        -> Option<Arc<dyn ConsensusMomentumStore>>;

    /// Registers a [`MomentumEventListener`].
    fn register(&self, listener: Arc<dyn MomentumEventListener>);

    /// Unregisters a [`MomentumEventListener`].
    fn unregister(&self, listener: &Arc<dyn MomentumEventListener>);

    /// Returns the chain's O(1) materialized [`DelegationIndex`] when backed by `zenon_chain::Chain`.
    fn delegation_index(&self) -> Option<&Arc<DelegationIndex>> {
        None
    }

    /// Returns the chain's O(log N) in-RAM [`TimestampIndex`] when backed by `zenon_chain::Chain`.
    fn timestamp_index(&self) -> Option<&Arc<TimestampIndex>> {
        None
    }

    /// Returns the live canonical frontier identifier if available without reconstructing a store.
    fn frontier_identifier(&self) -> Option<HashHeight> {
        self.get_frontier_momentum_store()
            .and_then(|s| s.get_frontier_momentum().ok().flatten())
            .map(|m| m.identifier())
    }
}

impl ConsensusChain for Chain {
    fn get_genesis_momentum(&self) -> Momentum {
        Genesis::get_genesis_momentum(self)
    }

    fn get_frontier_momentum_store(&self) -> Option<Arc<dyn ConsensusMomentumStore>> {
        let pool = self.momentum_pool();
        let view = pool.staged_view();
        if view.is_closed() {
            return None;
        }
        Some(Arc::new(IndexedFrontierMomentumStore::new(pool, view)))
    }

    fn get_momentum_store(
        &self,
        identifier: HashHeight,
    ) -> Option<Arc<dyn ConsensusMomentumStore>> {
        let pool = self.momentum_pool();
        let view = pool.staged_view();
        if view.is_closed() {
            return None;
        }
        if view.frontier() == identifier {
            return Some(Arc::new(IndexedFrontierMomentumStore::new(pool, view)));
        }
        Chain::get_momentum_store(self, identifier)
            .map(|ms| Arc::new(ms) as Arc<dyn ConsensusMomentumStore>)
    }

    fn register(&self, listener: Arc<dyn MomentumEventListener>) {
        Chain::register(self, listener);
    }

    fn unregister(&self, listener: &Arc<dyn MomentumEventListener>) {
        Chain::unregister(self, listener);
    }

    fn delegation_index(&self) -> Option<&Arc<DelegationIndex>> {
        Some(Chain::delegation_index(self))
    }

    fn timestamp_index(&self) -> Option<&Arc<TimestampIndex>> {
        Some(Chain::timestamp_index(self))
    }

    fn frontier_identifier(&self) -> Option<HashHeight> {
        let view = self.momentum_pool().staged_view();
        (!view.is_closed()).then(|| view.frontier())
    }
}

/// Wraps a standalone [`FrontierView`] into a [`ConsensusMomentumStore`] without a [`Chain`].
#[must_use]
pub fn momentum_store_from_view(
    view: Arc<FrontierView>,
    genesis: Option<Arc<dyn Genesis>>,
    params: Arc<ProtocolParams>,
) -> MomentumStore<Arc<FrontierView>> {
    MomentumStore::with_params(genesis, view, params)
}

/// Couples a tick schedule with the momentum chain (`consensus.ChainTicker`).
pub trait ChainTicker: Ticker + Send + Sync {
    /// Reports whether the frontier momentum's timestamp has reached `tick`'s end time.
    fn is_finished(&self, tick: u64) -> Result<bool, ConsensusError>;

    /// Reports whether the frontier momentum's timestamp has reached `tick`'s start time.
    fn has_started(&self, tick: u64) -> Result<bool, ConsensusError>;

    /// Returns the latest momentum with a timestamp strictly before `tick`'s end time.
    fn get_end_block(&self, tick: u64) -> Result<Momentum, ConsensusError>;

    /// Returns momentums whose timestamps fall inside `tick` in ascending height order
    /// (excluding genesis itself for tick 0).
    fn get_content(&self, tick: u64) -> Result<Vec<Momentum>, ConsensusError>;

    /// Returns one snapshot of the frontier momentum store.
    fn frontier_store(&self) -> Option<Arc<dyn ConsensusMomentumStore>>;

    /// Store-pinned variant of [`Self::is_finished`].
    fn is_finished_at(
        &self,
        momentum_store: &dyn ConsensusMomentumStore,
        tick: u64,
    ) -> Result<bool, ConsensusError>;

    /// Store-pinned variant of [`Self::has_started`].
    fn has_started_at(
        &self,
        momentum_store: &dyn ConsensusMomentumStore,
        tick: u64,
    ) -> Result<bool, ConsensusError>;

    /// Store-pinned variant of [`Self::get_end_block`].
    fn get_end_block_at(
        &self,
        momentum_store: &dyn ConsensusMomentumStore,
        tick: u64,
    ) -> Result<Momentum, ConsensusError>;

    /// Store-pinned variant of [`Self::get_content`].
    fn get_content_at(
        &self,
        momentum_store: &dyn ConsensusMomentumStore,
        tick: u64,
    ) -> Result<Vec<Momentum>, ConsensusError>;
}

/// Concrete [`ChainTicker`] implementation (`consensus.chainTicker`).
pub struct ChainTickerImpl {
    ticker: Arc<dyn Ticker>,
    chain: Arc<dyn ConsensusChain>,
}

impl ChainTickerImpl {
    /// Creates a new [`ChainTickerImpl`] (`consensus.newChainTicker`).
    pub fn new(chain: Arc<dyn ConsensusChain>, ticker: Arc<dyn Ticker>) -> Self {
        Self { ticker, chain }
    }
}

impl Ticker for ChainTickerImpl {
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

impl ChainTicker for ChainTickerImpl {
    fn frontier_store(&self) -> Option<Arc<dyn ConsensusMomentumStore>> {
        self.chain.get_frontier_momentum_store()
    }

    fn is_finished(&self, tick: u64) -> Result<bool, ConsensusError> {
        let Some(store) = self.frontier_store() else {
            return Ok(false);
        };
        self.is_finished_at(store.as_ref(), tick)
    }

    fn has_started(&self, tick: u64) -> Result<bool, ConsensusError> {
        let Some(store) = self.frontier_store() else {
            return Ok(false);
        };
        self.has_started_at(store.as_ref(), tick)
    }

    fn get_end_block(&self, tick: u64) -> Result<Momentum, ConsensusError> {
        let store = self
            .frontier_store()
            .ok_or(ConsensusError::NoMomentumStore)?;
        self.get_end_block_at(store.as_ref(), tick)
    }

    fn get_content(&self, tick: u64) -> Result<Vec<Momentum>, ConsensusError> {
        let store = self
            .frontier_store()
            .ok_or(ConsensusError::NoMomentumStore)?;
        self.get_content_at(store.as_ref(), tick)
    }

    fn is_finished_at(
        &self,
        momentum_store: &dyn ConsensusMomentumStore,
        tick: u64,
    ) -> Result<bool, ConsensusError> {
        if tick > MAX_TICK {
            return Err(ConsensusError::ElectionTickOverflow(tick));
        }
        let (_, e_time) = self.to_time(tick);
        let Some(block) = momentum_store.get_frontier_momentum()? else {
            return Ok(false);
        };
        Ok(block.timestamp_time() >= e_time)
    }

    fn has_started_at(
        &self,
        momentum_store: &dyn ConsensusMomentumStore,
        tick: u64,
    ) -> Result<bool, ConsensusError> {
        if tick > MAX_TICK {
            return Err(ConsensusError::ElectionTickOverflow(tick));
        }
        let (s_time, _) = self.to_time(tick);
        let Some(block) = momentum_store.get_frontier_momentum()? else {
            return Ok(false);
        };
        Ok(block.timestamp_time() >= s_time)
    }

    fn get_end_block_at(
        &self,
        momentum_store: &dyn ConsensusMomentumStore,
        tick: u64,
    ) -> Result<Momentum, ConsensusError> {
        if tick > MAX_TICK {
            return Err(ConsensusError::ElectionTickOverflow(tick));
        }
        let (_, e_time) = self.to_time(tick);
        let block = momentum_store.get_momentum_before_time(e_time)?;
        let Some(block) = block else {
            return Err(ConsensusError::ChainTickerNoEndBlock {
                tick,
                end_time_unix: system_time_to_unix_secs(e_time),
            });
        };
        Ok(block)
    }

    fn get_content_at(
        &self,
        momentum_store: &dyn ConsensusMomentumStore,
        tick: u64,
    ) -> Result<Vec<Momentum>, ConsensusError> {
        if tick > MAX_TICK {
            return Err(ConsensusError::ElectionTickOverflow(tick));
        }
        let (s_time, _) = self.to_time(tick);
        let end_block = self.get_end_block_at(momentum_store, tick)?;

        if end_block.timestamp_time() >= s_time {
            let start_block = if tick == 0 {
                self.chain.get_genesis_momentum()
            } else {
                self.get_end_block_at(momentum_store, tick - 1)?
            };

            if start_block.height == end_block.height {
                return Ok(Vec::new());
            }

            let Some(count) = end_block.height.checked_sub(start_block.height) else {
                return Err(ConsensusError::ChainTickerEmptyRange {
                    tick,
                    start_height: start_block.height,
                    end_height: end_block.height,
                });
            };
            let Some(start_height) = start_block.height.checked_add(1) else {
                return Err(ConsensusError::ChainTickerEmptyRange {
                    tick,
                    start_height: start_block.height,
                    end_height: end_block.height,
                });
            };

            let blocks = momentum_store.get_momentums_by_height(start_height, true, count)?;

            // The equal-height case (including empty genesis tick) returned above. An empty
            // range between distinct heights indicates an inconsistent store and must error.
            if blocks.is_empty() {
                return Err(ConsensusError::ChainTickerEmptyRange {
                    tick,
                    start_height: start_block.height,
                    end_height: end_block.height,
                });
            }

            // B11 #6: strict EndHash continuity check (must never be loosened).
            let last = blocks.last().expect("blocks checked non-empty");
            if end_block.hash != last.hash {
                return Err(ConsensusError::ChainTickerEndHashMismatch {
                    expected: end_block.hash,
                    got: last.hash,
                });
            }
            Ok(blocks)
        } else {
            Ok(Vec::new())
        }
    }
}

/// Convenience constructor mirroring Go `consensus.newChainTicker`.
pub fn new_chain_ticker(
    chain: Arc<dyn ConsensusChain>,
    ticker: Arc<dyn Ticker>,
) -> Arc<ChainTickerImpl> {
    Arc::new(ChainTickerImpl::new(chain, ticker))
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use zenon_common::ticker::new_ticker;
    use zenon_common::time::unix_secs_to_system_time;
    use zenon_common::types::Hash;
    use zenon_store::StoreError;

    use super::*;

    struct ClosedStore;

    impl ConsensusMomentumStore for ClosedStore {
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

    struct CorruptEndHashStore {
        genesis: Momentum,
        end_block: Momentum,
        mismatched_block: Momentum,
    }

    impl ConsensusMomentumStore for CorruptEndHashStore {
        fn get_frontier_momentum(&self) -> Result<Option<Momentum>, ChainError> {
            Ok(Some(self.end_block.clone()))
        }

        fn get_momentums_by_height(
            &self,
            _height: u64,
            _higher: bool,
            _count: u64,
        ) -> Result<Vec<Momentum>, ChainError> {
            Ok(vec![self.mismatched_block.clone()])
        }

        fn get_momentum_before_time(
            &self,
            timestamp: SystemTime,
        ) -> Result<Option<Momentum>, ChainError> {
            if self.end_block.timestamp_time() < timestamp {
                Ok(Some(self.end_block.clone()))
            } else if self.genesis.timestamp_time() < timestamp {
                Ok(Some(self.genesis.clone()))
            } else {
                Ok(None)
            }
        }

        fn compute_pillar_delegations(&self) -> Result<Vec<PillarDelegationDetail>, ChainError> {
            Ok(Vec::new())
        }
    }

    struct StubChain {
        genesis: Momentum,
        store: Arc<dyn ConsensusMomentumStore>,
    }

    impl ConsensusChain for StubChain {
        fn get_genesis_momentum(&self) -> Momentum {
            self.genesis.clone()
        }

        fn get_frontier_momentum_store(&self) -> Option<Arc<dyn ConsensusMomentumStore>> {
            Some(Arc::clone(&self.store))
        }

        fn get_momentum_store(
            &self,
            _identifier: HashHeight,
        ) -> Option<Arc<dyn ConsensusMomentumStore>> {
            Some(Arc::clone(&self.store))
        }

        fn register(&self, _listener: Arc<dyn MomentumEventListener>) {}
        fn unregister(&self, _listener: &Arc<dyn MomentumEventListener>) {}
    }

    fn make_m(height: u64, ts_unix: u64, hash_tag: &[u8]) -> Momentum {
        Momentum {
            height,
            hash: Hash::new(hash_tag),
            timestamp_unix: ts_unix,
            timestamp: Some(unix_secs_to_system_time(ts_unix as i64)),
            ..Default::default()
        }
    }

    #[test]
    fn chain_ticker_overflow_and_closed_store_return_err_without_panicking() {
        let genesis = make_m(1, 1_700_000_000, b"g");
        let closed: Arc<dyn ConsensusMomentumStore> = Arc::new(ClosedStore);
        let chain: Arc<dyn ConsensusChain> = Arc::new(StubChain {
            genesis: genesis.clone(),
            store: Arc::clone(&closed),
        });
        let ct = new_chain_ticker(
            chain,
            Arc::new(new_ticker(
                genesis.timestamp_time(),
                Duration::from_secs(10),
            )),
        );

        // Overflow ticks return ElectionTickOverflow cleanly instead of panicking (DEAL_WITH_ERR Rows #30-#31).
        for overflow_tick in [MAX_TICK + 1, u64::MAX] {
            assert!(matches!(
                ct.is_finished_at(closed.as_ref(), overflow_tick),
                Err(ConsensusError::ElectionTickOverflow(t)) if t == overflow_tick
            ));
            assert!(matches!(
                ct.has_started_at(closed.as_ref(), overflow_tick),
                Err(ConsensusError::ElectionTickOverflow(t)) if t == overflow_tick
            ));
            assert!(matches!(
                ct.get_end_block_at(closed.as_ref(), overflow_tick),
                Err(ConsensusError::ElectionTickOverflow(t)) if t == overflow_tick
            ));
            assert!(matches!(
                ct.get_content_at(closed.as_ref(), overflow_tick),
                Err(ConsensusError::ElectionTickOverflow(t)) if t == overflow_tick
            ));
        }

        // Closed store errors propagate typed ChainError::Store(StoreError::Closed) (never panic).
        let err_fin = ct.is_finished_at(closed.as_ref(), 0).unwrap_err();
        assert!(err_fin.is_closed());
        let err_start = ct.has_started_at(closed.as_ref(), 0).unwrap_err();
        assert!(err_start.is_closed());
    }

    #[test]
    fn chain_ticker_enforces_strict_end_hash_continuity_b11_6() {
        let genesis = make_m(1, 1_700_000_000, b"genesis");
        let end_block = make_m(2, 1_700_000_005, b"expected-end-hash");
        let mismatched = make_m(2, 1_700_000_005, b"corrupted-end-hash");

        let store: Arc<dyn ConsensusMomentumStore> = Arc::new(CorruptEndHashStore {
            genesis: genesis.clone(),
            end_block: end_block.clone(),
            mismatched_block: mismatched.clone(),
        });
        let chain: Arc<dyn ConsensusChain> = Arc::new(StubChain {
            genesis: genesis.clone(),
            store: Arc::clone(&store),
        });
        let ct = new_chain_ticker(
            chain,
            Arc::new(new_ticker(
                genesis.timestamp_time(),
                Duration::from_secs(10),
            )),
        );

        let err = ct.get_content_at(store.as_ref(), 0).unwrap_err();
        assert!(matches!(
            err,
            ConsensusError::ChainTickerEndHashMismatch { expected, got }
                if expected == end_block.hash && got == mismatched.hash
        ));
    }

    #[test]
    fn indexed_frontier_store_rejects_sibling_reorg_aba_on_delegations_and_timestamps() {
        use std::path::PathBuf;
        use std::sync::atomic::{AtomicU64, Ordering};

        use zenon_abi::abi::{AbiValue, GoString};
        use zenon_abi::definition::pillars::{
            get_delegation_info_key, get_pillar_info_key, ABI_PILLARS,
            DELEGATION_INFO_VARIABLE_NAME, PILLAR_INFO_VARIABLE_NAME,
        };
        use zenon_chain::momentum::get_account_storage_prefix;
        use zenon_common::bytes::{join_bytes, u256_to_bytes};
        use zenon_common::math::{I512, U256};
        use zenon_common::types::{Address, PILLAR_CONTRACT};
        use zenon_nom::MomentumTransaction;
        use zenon_store::{
            FlushPolicy, HeightLog, HeightLogConfig, MemEngine, Patch, StoreConfig, VersionedStore,
        };

        static SEQ: AtomicU64 = AtomicU64::new(0);
        struct TmpDir(PathBuf);
        impl Drop for TmpDir {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
        let dir = TmpDir(std::env::temp_dir().join(format!(
            "zenon_ct_aba_{}_{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        )));
        let _ = std::fs::remove_dir_all(&dir.0);
        std::fs::create_dir_all(&dir.0).unwrap();

        let g_unix = 1_700_000_000u64;
        let addr = Address([0x42; 20]);
        let name = GoString::from("alpha");
        let pillar_prefix = get_account_storage_prefix(PILLAR_CONTRACT);
        let pillar_data = ABI_PILLARS
            .pack_variable(
                PILLAR_INFO_VARIABLE_NAME,
                &[
                    AbiValue::from(name.clone()),
                    AbiValue::from(addr),
                    AbiValue::from(addr),
                    AbiValue::from(addr),
                    AbiValue::from(I512::from_u64(15_000)),
                    AbiValue::from(0i64),
                    AbiValue::from(0i64),
                    AbiValue::from(0u8),
                    AbiValue::from(100u8),
                    AbiValue::from(1u8),
                ],
            )
            .unwrap();
        let deleg_data = ABI_PILLARS
            .pack_variable(
                DELEGATION_INFO_VARIABLE_NAME,
                &[AbiValue::from(name.clone())],
            )
            .unwrap();
        let mut znn_key = [0u8; 21];
        znn_key[0] = 8;
        znn_key[1..].copy_from_slice(addr.bytes());

        let mut g_patch = Patch::new();
        g_patch.put(
            &join_bytes(&[&pillar_prefix, &get_pillar_info_key(&name)]),
            &pillar_data,
        );
        g_patch.put(
            &join_bytes(&[&pillar_prefix, &get_delegation_info_key(addr)]),
            &deleg_data,
        );
        g_patch.put(&znn_key, &u256_to_bytes(U256::from_u64(10_000)));

        let genesis = make_m(1, g_unix, b"aba-g");
        struct Gen {
            m: Momentum,
            patch: Patch,
        }
        impl Genesis for Gen {
            fn chain_identifier(&self) -> u64 {
                1
            }
            fn is_genesis_momentum(&self, hash: Hash) -> bool {
                self.m.hash == hash
            }
            fn get_genesis_momentum(&self) -> Momentum {
                self.m.clone()
            }
            fn get_genesis_transaction(&self) -> MomentumTransaction {
                MomentumTransaction::new(self.m.clone(), self.patch.clone())
            }
            fn get_spork_address(&self) -> Option<Address> {
                None
            }
        }

        let cfg = StoreConfig {
            hot_cache_bytes: 64 * 1024,
            flush_policy: FlushPolicy {
                max_count: 1,
                ..FlushPolicy::default()
            },
            ..StoreConfig::default()
        };
        let hlog = Arc::new(HeightLog::open_with(&dir.0, HeightLogConfig::default()).unwrap());
        let vstore =
            VersionedStore::from_parts_in_dir(Arc::new(MemEngine::new()), hlog, None, cfg).unwrap();
        let chain = Chain::with_params(
            vstore,
            "mem",
            false,
            Some(Arc::new(Gen {
                m: genesis.clone(),
                patch: g_patch,
            })),
            Arc::new(ProtocolParams::alphanet()),
        );
        chain.init().unwrap();

        // Commit Branch A at height 2 (ts = g + 10, weight stays 10_000) and pin `store_a`.
        let mut m2_a = make_m(2, g_unix + 10, b"aba-m2-branch-a");
        m2_a.previous_hash = genesis.hash;
        let guard = chain.acquire_insert("branch-a");
        chain
            .add_momentum_transaction(&guard, MomentumTransaction::new(m2_a.clone(), Patch::new()))
            .unwrap();
        let store_a = ConsensusChain::get_frontier_momentum_store(chain.as_ref()).unwrap();

        // Sanity: while Branch A is still live, `store_a` serves 10_000 via O(1) DelegationIndex.
        let live_delegs = store_a.compute_pillar_delegations().unwrap();
        assert_eq!(live_delegs[0].delegation.weight, I512::from_u64(10_000));

        // Sibling reorg to Branch B at the EXACT SAME HEIGHT 2 (different hash, ts = g + 5, weight 25_000)!
        chain.rollback_to(&guard, genesis.identifier()).unwrap();
        let mut m2_b = make_m(2, g_unix + 5, b"aba-m2-branch-b");
        m2_b.previous_hash = genesis.hash;
        let mut patch_b = Patch::new();
        patch_b.put(&znn_key, &u256_to_bytes(U256::from_u64(25_000)));
        chain
            .add_momentum_transaction(&guard, MomentumTransaction::new(m2_b.clone(), patch_b))
            .unwrap();
        drop(guard);

        // Live indexes are now at height 2 with `m2_b.hash` (weight 25_000, ts g+5), while
        // `store_a` is pinned at height 2 with `m2_a.hash` (weight 10_000, ts g+10)!
        assert_eq!(chain.delegation_index().frontier_id(), m2_b.identifier());
        assert_eq!(chain.timestamp_index().frontier_id(), m2_b.identifier());

        // `store_a` MUST reject the live same-height sibling indexes and return Branch A's data!
        let pinned_delegs = store_a.compute_pillar_delegations().unwrap();
        assert_eq!(
            pinned_delegs[0].delegation.weight,
            I512::from_u64(10_000),
            "pinned IndexedFrontierMomentumStore bled sibling Branch B's DelegationIndex!"
        );
        // Rejecting Branch B's `TimestampIndex`, `store_a` falls back to `pinned_store`, which still
        // reads Branch A: before g+8 there is only the genesis, not Branch B's `m2_b` (at g+5)!
        for (secs, expected) in [(8, &genesis), (11, &m2_a)] {
            let before = store_a
                .get_momentum_before_time(unix_secs_to_system_time((g_unix + secs) as i64))
                .unwrap()
                .expect("a momentum of Branch A");
            assert_eq!(before.identifier(), expected.identifier());
        }

        // Meanwhile, a fresh frontier store on Branch B sees 25_000 and m2_b before g+8.
        let store_b = ConsensusChain::get_frontier_momentum_store(chain.as_ref()).unwrap();
        assert_eq!(
            store_b.compute_pillar_delegations().unwrap()[0]
                .delegation
                .weight,
            I512::from_u64(25_000)
        );
        let before_8_b = store_b
            .get_momentum_before_time(unix_secs_to_system_time((g_unix + 8) as i64))
            .unwrap()
            .expect("m2_b before g+8");
        assert_eq!(before_8_b.height, 2);
        assert_eq!(before_8_b.hash, m2_b.hash);

        chain.stop().unwrap();
    }
}
