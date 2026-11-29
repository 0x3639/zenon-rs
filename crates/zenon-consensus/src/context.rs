//! Consensus timing and configuration context (`consensus/context.go`).
//!
//! Backed by [`zenon_common::params::ConsensusConfig`] / [`ProtocolParams`] instead of a
//! process-global mutable config so parallel tests remain completely isolated (`PORTING.md` §5.3).

use std::time::{Duration, SystemTime};

use zenon_common::params::{ConsensusConfig, ProtocolParams};
use zenon_common::ticker::{new_ticker, FixedTicker, Ticker, TickerError};

/// Bundles what the election needs to know about timing (`consensus.Context`):
/// - The consensus parameters ([`ConsensusConfig`])
/// - The genesis timestamp
/// - The election-tick [`FixedTicker`] anchored at genesis whose interval is
///   `BlockTime * NodeCount` seconds (300 seconds on Alphanet).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Context {
    pub ticker: FixedTicker,
    pub consensus: ConsensusConfig,
    pub genesis_time: SystemTime,
}

impl Context {
    /// Builds a `Context` using the provided `genesis_time` and [`ConsensusConfig`].
    ///
    /// # Panics
    /// Panics if `config.block_time <= 0` or `config.node_count == 0`, matching Go's
    /// `common.NewTicker` interval validation.
    pub fn with_config(genesis_time: SystemTime, config: ConsensusConfig) -> Self {
        assert!(
            config.block_time > 0 && config.node_count > 0,
            "consensus block_time and node_count must be positive"
        );
        let tick_secs = (config.block_time as u64)
            .checked_mul(config.node_count as u64)
            .expect("consensus tick duration overflow");
        let interval = Duration::from_secs(tick_secs);
        Self {
            ticker: new_ticker(genesis_time, interval),
            consensus: config,
            genesis_time,
        }
    }

    /// Builds a `Context` from `genesis_time` and `params.consensus_config`.
    pub fn from_params(genesis_time: SystemTime, params: &ProtocolParams) -> Self {
        Self::with_config(genesis_time, params.consensus_config)
    }

    /// Builds a `Context` using Alphanet default [`ConsensusConfig`]
    /// (`consensus.NewConsensusContext`).
    pub fn new(genesis_time: SystemTime) -> Self {
        Self::with_config(genesis_time, ConsensusConfig::alphanet())
    }
}

impl Ticker for Context {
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

/// Convenience constructor mirroring Go `consensus.NewConsensusContext` with explicit config.
pub fn new_consensus_context(genesis_time: SystemTime, config: ConsensusConfig) -> Context {
    Context::with_config(genesis_time, config)
}
