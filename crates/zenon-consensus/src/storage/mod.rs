//! Consensus storage layer (`consensus/storage/`):
//! - Iterative zero-`prost` Protobuf wire messages ([`proto`])
//! - Pillar performance points ([`Point`], [`ProducerDetail`])
//! - Cached election outcomes ([`ElectionData`])
//! - `zenon_store` `TableId::Consensus` KV database with `3 x 2,016` sharded `L5` LRU caches
//!   ([`ConsensusDb`])

pub mod db;
pub mod election_data;
pub mod point;
pub mod proto;

pub use db::{
    create_election_result_key, create_point_key, new_consensus_db, new_consensus_db_from_chain,
    new_in_memory_consensus_db, ConsensusDb, DEFAULT_CONSENSUS_CACHE_SIZE, NUM_POINT_TYPES,
    PREFIX_ELECTION_RESULT, PREFIX_EPOCH_POINT, PREFIX_PERIOD_POINT,
};
pub use election_data::{gen_election_data, ElectionData};
pub use point::{new_empty_point, Point, ProducerDetail};
pub use proto::{
    ConsensusPointProto, ElectionDataProto, PillarDelegationProto, ProducerDetailProto,
};
