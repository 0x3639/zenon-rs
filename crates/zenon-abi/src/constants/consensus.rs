//! Consensus pillar-election parameters.
//!
//! 1:1 port of Go `vm/constants/consensus.go`, aligned with `zenon_common::params::ConsensusConfig`.

pub use zenon_common::params::ConsensusConfig as Consensus;
pub use zenon_common::params::ConsensusConfig;

/// Alphanet election configuration: a momentum every 10 seconds, 30 slots per 300-second tick
/// (15 from the top-weighted pillars, 15 random) with weight counted in delegated ZNN.
pub const CONSENSUS_CONFIG: ConsensusConfig = ConsensusConfig::alphanet();
