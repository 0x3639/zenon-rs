//! Chain-coupled tick schedule (`consensus/chain_ticker.go`).
//!
//! Couples a fixed-interval [`Ticker`] (anchored at genesis) with [`zenon_chain::Chain`] so
//! period and epoch ticks can be resolved onto momentum-chain segments against either the live
//! frontier or a pinned [`zenon_chain::store::Momentum`] snapshot.

use std::sync::Arc;
use std::time::SystemTime;

use zenon_chain::store::Momentum as MomentumStore;
use zenon_chain::Chain;
use zenon_common::ticker::{Ticker, TickerError};
use zenon_common::time::system_time_to_unix_secs;
use zenon_nom::Momentum;

use crate::error::ConsensusError;

/// Overflow guard matching Go `chain_ticker.go:76,89,102,117` (`tick > (1<<62)-1`).
const MAX_TICK: u64 = (1u64 << 62) - 1;

/// Couples a tick schedule with the momentum chain (`consensus.ChainTicker`).
pub trait ChainTicker: Ticker + Send + Sync {
    /// Reports whether the frontier momentum's timestamp has reached `tick`'s end time.
    fn is_finished(&self, tick: u64) -> bool;

    /// Reports whether the frontier momentum's timestamp has reached `tick`'s start time.
    fn has_started(&self, tick: u64) -> bool;

    /// Returns the latest momentum with a timestamp strictly before `tick`'s end time.
    fn get_end_block(&self, tick: u64) -> Result<Momentum, ConsensusError>;

    /// Returns momentums whose timestamps fall inside `tick` in ascending height order
    /// (excluding genesis itself for tick 0).
    fn get_content(&self, tick: u64) -> Result<Vec<Momentum>, ConsensusError>;

    /// Returns one snapshot of the frontier momentum store.
    fn frontier_store(&self) -> Option<Arc<dyn MomentumStore>>;

    /// Store-pinned variant of [`Self::is_finished`].
    fn is_finished_at(&self, momentum_store: &dyn MomentumStore, tick: u64) -> bool;

    /// Store-pinned variant of [`Self::has_started`].
    fn has_started_at(&self, momentum_store: &dyn MomentumStore, tick: u64) -> bool;

    /// Store-pinned variant of [`Self::get_end_block`].
    fn get_end_block_at(
        &self,
        momentum_store: &dyn MomentumStore,
        tick: u64,
    ) -> Result<Momentum, ConsensusError>;

    /// Store-pinned variant of [`Self::get_content`].
    fn get_content_at(
        &self,
        momentum_store: &dyn MomentumStore,
        tick: u64,
    ) -> Result<Vec<Momentum>, ConsensusError>;
}

/// Concrete [`ChainTicker`] implementation (`consensus.chainTicker`).
pub struct ChainTickerImpl {
    ticker: Arc<dyn Ticker>,
    chain: Arc<dyn Chain>,
}

impl ChainTickerImpl {
    /// Creates a new [`ChainTickerImpl`] (`consensus.newChainTicker`).
    pub fn new(chain: Arc<dyn Chain>, ticker: Arc<dyn Ticker>) -> Self {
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
    fn frontier_store(&self) -> Option<Arc<dyn MomentumStore>> {
        self.chain.get_frontier_momentum_store()
    }

    fn is_finished(&self, tick: u64) -> bool {
        let Some(store) = self.frontier_store() else {
            return false;
        };
        self.is_finished_at(store.as_ref(), tick)
    }

    fn has_started(&self, tick: u64) -> bool {
        let Some(store) = self.frontier_store() else {
            return false;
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

    fn is_finished_at(&self, momentum_store: &dyn MomentumStore, tick: u64) -> bool {
        if tick > MAX_TICK {
            panic!("most probably an overflow error");
        }
        let (_, e_time) = self.to_time(tick);
        let block = momentum_store
            .get_frontier_momentum()
            .expect("get_frontier_momentum failed");
        let Some(block) = block else {
            return false;
        };
        block.timestamp_time() >= e_time
    }

    fn has_started_at(&self, momentum_store: &dyn MomentumStore, tick: u64) -> bool {
        if tick > MAX_TICK {
            panic!("most probably an overflow error");
        }
        let (s_time, _) = self.to_time(tick);
        let block = momentum_store
            .get_frontier_momentum()
            .expect("get_frontier_momentum failed");
        let Some(block) = block else {
            return false;
        };
        block.timestamp_time() >= s_time
    }

    fn get_end_block_at(
        &self,
        momentum_store: &dyn MomentumStore,
        tick: u64,
    ) -> Result<Momentum, ConsensusError> {
        if tick > MAX_TICK {
            panic!("most probably an overflow error");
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
        momentum_store: &dyn MomentumStore,
        tick: u64,
    ) -> Result<Vec<Momentum>, ConsensusError> {
        if tick > MAX_TICK {
            panic!("most probably an overflow error");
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
pub fn new_chain_ticker(chain: Arc<dyn Chain>, ticker: Arc<dyn Ticker>) -> Arc<ChainTickerImpl> {
    Arc::new(ChainTickerImpl::new(chain, ticker))
}
