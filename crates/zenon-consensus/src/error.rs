//! Error types for `zenon-consensus`.

use zenon_chain::ChainError;
use zenon_common::db::DbError;
use zenon_common::ticker::TickerError;
use zenon_common::types::{Address, Hash, HashHeight, TypeError};

/// Endpoints of a failed [`crate::storage::Point::left_append`] merge.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PointMergeMismatchDetails {
    pub left_prev: Hash,
    pub left_end: Hash,
    pub right_prev: Hash,
    pub right_end: Hash,
}

impl std::fmt::Display for PointMergeMismatchDetails {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "failed to merge consensus points. LeftPoint is ({},{}] and RightPoint is ({},{}]",
            self.left_prev, self.left_end, self.right_prev, self.right_end
        )
    }
}

/// Errors produced by consensus election, storage, points, and reader operations.
#[derive(Debug, thiserror::Error)]
pub enum ConsensusError {
    /// Returned when producer selection is called with an empty delegation set
    /// (`consensus.ErrNoActivePillars`).
    #[error("no active pillars to select producers from")]
    NoActivePillars,

    /// Returned when an election is requested for a time or tick before the genesis timestamp
    /// (`consensus.ErrElectionBeforeGenesis`).
    #[error("election time/tick before genesis timestamp")]
    ElectionBeforeGenesis,

    /// Returned when an election tick or slot timestamp overflows platform `SystemTime` bounds.
    #[error("election tick {0} timestamp overflow")]
    ElectionTickOverflow(u64),

    /// Returned when a point or reader query has no momentum store to read from
    /// (`consensus.errNoMomentumStore`).
    #[error("consensus: no momentum store to read from")]
    NoMomentumStore,

    /// Returned when `Point::left_append` is given a non-contiguous left point
    /// (`left.end_hash != right.prev_hash`).
    #[error("{0}")]
    PointMergeMismatch(Box<PointMergeMismatchDetails>),

    /// Returned when an invalid point prefix (`>= NUM_POINT_TYPES`) is passed to `ConsensusDb`.
    #[error("invalid consensus point prefix: {0}")]
    InvalidPointPrefix(u8),

    /// Returned when no momentum store exists at the requested frontier or proof identifier.
    #[error("no momentum store at {0:?}")]
    MissingMomentumStoreAt(HashHeight),

    /// Returned when no momentum store is available to read an election for a tick.
    #[error("no momentum store to read the election of tick {0} from")]
    MissingElectionMomentumStore(u64),

    /// Returned when no momentum store is available to read delegations for a tick.
    #[error("no momentum store to read the delegations of tick {0} from")]
    MissingDelegationsMomentumStore(u64),

    /// Returned when no momentum store exists at the proof momentum of a tick.
    #[error("no momentum store at proof momentum {identifier:?} of tick {tick}")]
    MissingProofMomentumStoreForTick { identifier: HashHeight, tick: u64 },

    /// Returned when no momentum store exists at a proof momentum.
    #[error("no momentum store at proof momentum {0:?}")]
    MissingProofMomentumStore(HashHeight),

    /// Returned when no momentum exists before the requested timestamp.
    #[error("no block before time {0}")]
    NoBlockBeforeTime(String),

    /// Returned when no producer slot matches the requested timestamp.
    #[error("couldn't find producer for timestamp")]
    ProducerNotFoundForTimestamp,

    /// Returned when a producer address cannot be resolved to a pillar name.
    #[error("pillar name-lookup failed. reason: can't find name for producing-address {0}")]
    PillarNameLookupFailed(Address),

    /// Returned when `GetPillarWeights` finds no period point for the target tick.
    #[error("no period point for tick {tick} at momentum {momentum:?}")]
    NoPeriodPoint { tick: u64, momentum: HashHeight },

    /// Returned when `ChainTicker::get_end_block` finds no block before the tick end time.
    #[error("chainTicker.GetEndBlock failed to get block for tick {tick} endTime {end_time_unix}")]
    ChainTickerNoEndBlock { tick: u64, end_time_unix: i64 },

    /// Returned when `ChainTicker::get_content` finds no start block for a non-zero tick.
    #[error("failed to get startBlock for content. Tick:{0}")]
    ChainTickerNoStartBlock(u64),

    /// Returned when `ChainTicker::get_content` finds no momentums between distinct heights.
    #[error("chainTicker.GetContent found no momentums for tick {tick} between heights {start_height} and {end_height}")]
    ChainTickerEmptyRange {
        tick: u64,
        start_height: u64,
        end_height: u64,
    },

    /// Returned when `ChainTicker::get_content`'s last momentum hash mismatches `end_block.hash`.
    #[error("chainTicker.GetContent failed expects {expected} but got {got}")]
    ChainTickerEndHashMismatch { expected: Hash, got: Hash },

    /// Returned when a lower tick reads as not started after a higher tick was already merged.
    #[error("lower tick {lower_tick} of tick {tick} reads as not started after tick {merged_tick} was merged: the frontier moved during the walk")]
    FrontierMovedDuringWalk {
        lower_tick: u64,
        tick: u64,
        merged_tick: u64,
    },

    /// Returned when a compound tick has no present lower points in its range.
    #[error("no lower points for tick {tick} (range {start} to {end_inclusive}): the frontier is below the range")]
    NoLowerPoints {
        tick: u64,
        start: u64,
        end_inclusive: u64,
    },

    /// Protobuf decode failure.
    #[error("protobuf decode error: {0}")]
    ProtobufDecode(#[from] prost::DecodeError),

    /// Underlying `zenon_common::types::TypeError` (exact message preserved, e.g. `"error hash size 3"`).
    #[error("{0}")]
    Type(#[from] TypeError),

    /// Underlying database error.
    #[error("{0}")]
    Db(#[from] DbError),

    /// Underlying ticker error.
    #[error("{0}")]
    Ticker(#[from] TickerError),

    /// Error decoding a stored point from the consensus DB.
    #[error("error Unmarshal Point prefix {prefix} height {height} reason {source}")]
    UnmarshalPoint {
        prefix: u8,
        height: u64,
        #[source]
        source: Box<ConsensusError>,
    },

    /// Error decoding stored election data from the consensus DB.
    #[error("error Unmarshal ElectionData hash {hash} reason {source}")]
    UnmarshalElectionData {
        hash: Hash,
        #[source]
        source: Box<ConsensusError>,
    },

    /// Typed error propagated from an underlying chain/store operation, preserving
    /// sentinel predicates such as [`ChainError::is_closed`].
    #[error(transparent)]
    Chain(#[from] ChainError),

    /// General consensus error message.
    #[error("{0}")]
    Other(String),
}

impl ConsensusError {
    /// Reports whether this error wraps a closed storage handle (`DbError::Closed` or
    /// `ChainError::is_closed()`).
    #[inline]
    pub fn is_closed(&self) -> bool {
        match self {
            Self::Db(err) => err.is_closed(),
            Self::Chain(err) => err.is_closed(),
            _ => false,
        }
    }
}
