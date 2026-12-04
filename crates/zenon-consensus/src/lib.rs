//! Pillar election algorithm, producer tick scheduler, period/epoch points, concrete momentum
//! seal verification, and `zenon-store` consensus storage.
//!
//! 1:1 behavioral port of Go `consensus/`, `consensus/api/`, and `consensus/storage/`.

#![forbid(unsafe_code)]

pub mod api;
pub mod api_impl;
pub mod chain_ticker;
pub mod consensus;
pub mod context;
pub mod election;
pub mod election_algorithm;
pub mod error;
pub mod events;
pub mod go_rand;
pub mod points;
pub mod seal_verifier;
pub mod storage;

pub use api::{EpochPillarStats, EpochStats, PillarReader};
pub use api_impl::ConsensusApi;
pub use chain_ticker::{new_chain_ticker, ChainTicker, ChainTickerImpl};
pub use consensus::{
    new_consensus, new_consensus_with_params, Consensus, ConsensusImpl, ConsensusVerifier,
    EPOCH_DURATION,
};
pub use context::{new_consensus_context, Context};
pub use election::{ElectionManager, ElectionReader, ElectionResult};
pub use election_algorithm::{
    new_algorithm_context, new_election_algorithm, AlgorithmConfig, DefaultElectionAlgorithm,
    ElectionAlgorithm,
};
pub use error::{ConsensusError, PointMergeMismatchDetails};
pub use events::{
    ConsensusEventListener, ConsensusEventManager, EventListener, EventManager, ProducerEvent,
};
pub use go_rand::{GoRand, GoRandV1};
pub use points::{
    new_compound_points, new_period_points, CompoundPoints, PeriodPoints, Points, PointsImpl,
    PointsReader,
};
pub use seal_verifier::SealVerifier;
