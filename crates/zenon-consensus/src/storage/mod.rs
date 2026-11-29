//! Consensus storage layer (`consensus/storage/`):
//! - Protobuf wire messages ([`proto`])
//! - Pillar performance points ([`Point`], [`ProducerDetail`])
//! - Cached election outcomes ([`ElectionData`])
//! - Flat KV database with per-namespace LRU caches ([`ConsensusDb`])

pub mod db;
pub mod election_data;
pub mod point;
pub mod proto;

pub use db::{
    create_election_result_key, create_point_key, new_consensus_db, ConsensusDb, NUM_POINT_TYPES,
    PREFIX_ELECTION_RESULT, PREFIX_EPOCH_POINT, PREFIX_PERIOD_POINT,
};
pub use election_data::{gen_election_data, ElectionData};
pub use point::{new_empty_point, Point, ProducerDetail};
pub use proto::{
    ConsensusPointProto, ElectionDataProto, PillarDelegationProto, ProducerDetailProto,
};
