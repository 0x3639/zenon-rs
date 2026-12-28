//! Error types for `zenon-consensus`.

use std::fmt;

use zenon_chain::ChainError;
use zenon_common::protowire::ProtoError;
use zenon_common::storage::KvError;
use zenon_common::ticker::TickerError;
use zenon_common::types::{Address, Hash, HashHeight, TypeError};
use zenon_store::StoreError;

/// Endpoints of a failed [`crate::storage::Point::left_append`] merge.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PointMergeMismatchDetails {
    pub left_prev: Hash,
    pub left_end: Hash,
    pub right_prev: Hash,
    pub right_end: Hash,
}

impl fmt::Display for PointMergeMismatchDetails {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "points: hash chain discontinuity in compound point: prev.EndHash={} != acc.PrevHash={}",
            self.left_end, self.right_prev
        )
    }
}

/// Errors produced by consensus election, storage, points, and reader operations.
#[derive(Debug)]
pub enum ConsensusError {
    /// Returned when producer selection is called with an empty delegation set
    /// (`consensus.ErrNoActivePillars`).
    NoActivePillars,

    /// Returned when an election is requested for a time or tick before the genesis timestamp
    /// (`consensus.ErrElectionBeforeGenesis`).
    ElectionBeforeGenesis,

    /// Returned when an election tick or slot timestamp overflows platform `SystemTime` bounds.
    ElectionTickOverflow(u64),

    /// Returned when a point or reader query has no momentum store to read from
    /// (`consensus.errNoMomentumStore`).
    NoMomentumStore,

    /// Returned when `Point::left_append` is given a non-contiguous left point
    /// (`left.end_hash != right.prev_hash`).
    PointMergeMismatch(Box<PointMergeMismatchDetails>),

    /// Returned when an invalid point prefix (`>= NUM_POINT_TYPES`) is passed to `ConsensusDb`.
    InvalidPointPrefix(u8),

    /// Returned when a stored point has a field of another type or length
    /// (`points.ErrCorruptConsensusPoint`).
    CorruptPoint(String),

    /// Returned when stored election data has a field of another type or length
    /// (`election.ErrCorruptElectionData`).
    CorruptElectionData(String),

    /// Returned when a serialized or accumulated pillar weight exceeds the 512-bit `I512` bound.
    WeightOverflow,

    /// Returned when no momentum store exists at the requested frontier or proof identifier.
    MissingMomentumStoreAt(HashHeight),

    /// Returned when no momentum store is available to read an election for a tick.
    MissingElectionMomentumStore(u64),

    /// Returned when no momentum store is available to read delegations for a tick.
    MissingDelegationsMomentumStore(u64),

    /// Returned when no momentum store exists at the proof momentum of a tick.
    MissingProofMomentumStoreForTick { identifier: HashHeight, tick: u64 },

    /// Returned when no momentum store exists at a proof momentum.
    MissingProofMomentumStore(HashHeight),

    /// Returned when no momentum exists before the requested timestamp.
    NoBlockBeforeTime(String),

    /// Returned when no producer slot matches the requested timestamp.
    ProducerNotFoundForTimestamp,

    /// Returned when a producer address cannot be resolved to a pillar name.
    PillarNameLookupFailed(Address),

    /// Returned when `GetPillarWeights` finds no period point for the target tick.
    NoPeriodPoint { tick: u64, momentum: HashHeight },

    /// Returned when `ChainTicker::get_end_block` finds no block before the tick end time.
    ChainTickerNoEndBlock { tick: u64, end_time_unix: i64 },

    /// Returned when `ChainTicker::get_content` finds no start block for a non-zero tick.
    ChainTickerNoStartBlock(u64),

    /// Returned when `ChainTicker::get_content` finds no momentums between distinct heights.
    ChainTickerEmptyRange {
        tick: u64,
        start_height: u64,
        end_height: u64,
    },

    /// Returned when `ChainTicker::get_content`'s last momentum hash mismatches `end_block.hash`.
    ChainTickerEndHashMismatch { expected: Hash, got: Hash },

    /// Returned when a lower tick reads as not started after a higher tick was already merged.
    FrontierMovedDuringWalk {
        lower_tick: u64,
        tick: u64,
        merged_tick: u64,
    },

    /// Returned when a compound tick has no present lower points in its range.
    NoLowerPoints {
        tick: u64,
        start: u64,
        end_inclusive: u64,
    },

    /// Protobuf decode failure (`zenon_common::protowire`).
    ProtobufDecode(ProtoError),

    /// Underlying `zenon_common::types::TypeError` (exact message preserved).
    Type(TypeError),

    /// Underlying `zenon-store` storage error.
    Store(StoreError),

    /// Underlying backend-agnostic KV error.
    Kv(KvError),

    /// Underlying ticker error.
    Ticker(TickerError),

    /// Error decoding a stored point from the consensus DB.
    UnmarshalPoint {
        prefix: u8,
        height: u64,
        source: Box<ConsensusError>,
    },

    /// Error decoding stored election data from the consensus DB.
    UnmarshalElectionData {
        hash: Hash,
        source: Box<ConsensusError>,
    },

    /// Transparent error propagated from an underlying chain/store operation, preserving
    /// sentinel predicates such as [`ChainError::is_closed`] without double-printing.
    Chain(ChainError),

    /// General consensus error message.
    Other(String),
}

impl fmt::Display for ConsensusError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoActivePillars => f.write_str("election: no active pillars"),
            Self::ElectionBeforeGenesis => {
                f.write_str("election time/tick before genesis timestamp")
            }
            Self::ElectionTickOverflow(tick) => {
                write!(f, "election tick {tick} timestamp overflow")
            }
            Self::NoMomentumStore => f.write_str("consensus: no momentum store to read from"),
            Self::PointMergeMismatch(details) => fmt::Display::fmt(details, f),
            Self::InvalidPointPrefix(prefix) => {
                write!(f, "invalid consensus point prefix: {prefix}")
            }
            Self::CorruptPoint(detail) => {
                write!(f, "points: corrupt consensus point encoding: {detail}")
            }
            Self::CorruptElectionData(detail) => {
                write!(f, "election: corrupt election data encoding: {detail}")
            }
            Self::WeightOverflow => f.write_str("consensus weight overflow (> 512 bits)"),
            Self::MissingMomentumStoreAt(hh) => write!(f, "no momentum store at {hh:?}"),
            Self::MissingElectionMomentumStore(tick) => {
                write!(f, "no momentum store to read the election of tick {tick} from")
            }
            Self::MissingDelegationsMomentumStore(tick) => {
                write!(
                    f,
                    "no momentum store to read the delegations of tick {tick} from"
                )
            }
            Self::MissingProofMomentumStoreForTick { identifier, tick } => write!(
                f,
                "no momentum store at proof momentum {identifier:?} of tick {tick}"
            ),
            Self::MissingProofMomentumStore(hh) => {
                write!(f, "no momentum store at proof momentum {hh:?}")
            }
            Self::NoBlockBeforeTime(ts) => write!(f, "no block before time {ts}"),
            Self::ProducerNotFoundForTimestamp => {
                f.write_str("couldn't find producer for timestamp")
            }
            Self::PillarNameLookupFailed(addr) => write!(
                f,
                "pillar name-lookup failed. reason: can't find name for producing-address {addr}"
            ),
            Self::NoPeriodPoint { tick, momentum } => {
                write!(f, "no period point for tick {tick} at momentum {momentum:?}")
            }
            Self::ChainTickerNoEndBlock {
                tick,
                end_time_unix,
            } => write!(
                f,
                "chainTicker.GetEndBlock failed to get block for tick {tick} endTime {end_time_unix}"
            ),
            Self::ChainTickerNoStartBlock(tick) => {
                write!(f, "failed to get startBlock for content. Tick:{tick}")
            }
            Self::ChainTickerEmptyRange {
                tick,
                start_height,
                end_height,
            } => write!(
                f,
                "chainTicker.GetContent found no momentums for tick {tick} between heights {start_height} and {end_height}"
            ),
            Self::ChainTickerEndHashMismatch { expected, got } => {
                write!(
                    f,
                    "chainTicker.GetContent failed expects {expected} but got {got}"
                )
            }
            Self::FrontierMovedDuringWalk {
                lower_tick,
                tick,
                merged_tick,
            } => write!(
                f,
                "lower tick {lower_tick} of tick {tick} reads as not started after tick {merged_tick} was merged: the frontier moved during the walk"
            ),
            Self::NoLowerPoints {
                tick,
                start,
                end_inclusive,
            } => write!(
                f,
                "no lower points for tick {tick} (range {start} to {end_inclusive}): the frontier is below the range"
            ),
            Self::ProtobufDecode(err) => write!(f, "protobuf decode error: {err}"),
            Self::Type(err) => fmt::Display::fmt(err, f),
            Self::Store(err) => fmt::Display::fmt(err, f),
            Self::Kv(err) => fmt::Display::fmt(err, f),
            Self::Ticker(err) => fmt::Display::fmt(err, f),
            Self::UnmarshalPoint {
                prefix,
                height,
                source,
            } => write!(
                f,
                "error Unmarshal Point prefix {prefix} height {height} reason {source}"
            ),
            Self::UnmarshalElectionData { hash, source } => {
                write!(f, "error Unmarshal ElectionData hash {hash} reason {source}")
            }
            Self::Chain(err) => fmt::Display::fmt(err, f),
            Self::Other(msg) => f.write_str(msg),
        }
    }
}

impl std::error::Error for ConsensusError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::ProtobufDecode(err) => Some(err),
            Self::Type(err) => Some(err),
            Self::Store(err) => Some(err),
            Self::Kv(err) => Some(err),
            Self::Ticker(err) => Some(err),
            Self::UnmarshalPoint { source, .. } => Some(&**source),
            Self::UnmarshalElectionData { source, .. } => Some(&**source),
            // Transparent wrapper: forward inner `source()` to avoid double-printing.
            Self::Chain(err) => err.source(),
            _ => None,
        }
    }
}

impl From<ProtoError> for ConsensusError {
    #[inline]
    fn from(err: ProtoError) -> Self {
        Self::ProtobufDecode(err)
    }
}

impl From<TypeError> for ConsensusError {
    #[inline]
    fn from(err: TypeError) -> Self {
        Self::Type(err)
    }
}

impl From<StoreError> for ConsensusError {
    #[inline]
    fn from(err: StoreError) -> Self {
        Self::Store(err)
    }
}

impl From<KvError> for ConsensusError {
    #[inline]
    fn from(err: KvError) -> Self {
        Self::Kv(err)
    }
}

impl From<TickerError> for ConsensusError {
    #[inline]
    fn from(err: TickerError) -> Self {
        Self::Ticker(err)
    }
}

impl From<ChainError> for ConsensusError {
    #[inline]
    fn from(err: ChainError) -> Self {
        Self::Chain(err)
    }
}

impl ConsensusError {
    /// Reports whether this error wraps a closed storage handle (`StoreError::Closed`,
    /// `KvError::Closed`, or `ChainError::is_closed()`).
    #[inline]
    pub fn is_closed(&self) -> bool {
        match self {
            Self::Store(StoreError::Closed) | Self::Kv(KvError::Closed) => true,
            Self::Chain(err) => err.is_closed(),
            _ => false,
        }
    }

    /// See [`ChainError::is_canonical_state_uncertain`].
    #[inline]
    pub fn is_canonical_state_uncertain(&self) -> bool {
        matches!(self, Self::Chain(err) if err.is_canonical_state_uncertain())
    }

    /// Reports whether this error wraps a fatal disk/corruption failure (`FatalStore`).
    #[inline]
    pub fn is_fatal_io_or_corrupt(&self) -> bool {
        match self {
            Self::Store(err) => err.is_fatal_io_or_corrupt(),
            Self::Kv(err) => err.is_fatal_io_or_corrupt(),
            Self::Chain(err) => err.is_fatal_io_or_corrupt(),
            _ => false,
        }
    }
}

#[cfg(test)]
mod tests {
    use std::error::Error as _;

    use super::*;

    #[test]
    fn error_display_and_source_forwarding() {
        // Transparent Chain wrapper forwards source() directly without double-printing.
        let chain_plain = ConsensusError::from(ChainError::Other("plain chain err".into()));
        assert_eq!(chain_plain.to_string(), "plain chain err");
        assert!(chain_plain.source().is_none());

        let chain_closed = ConsensusError::from(ChainError::Store(StoreError::Closed));
        assert!(chain_closed.is_closed());
        assert!(!chain_closed.is_fatal_io_or_corrupt());
        let src = chain_closed
            .source()
            .expect("transparent Chain(Store) forwards inner StoreError source");
        assert_eq!(src.to_string(), StoreError::Closed.to_string());

        // Direct Store/Kv closed and fatal predicates.
        let direct_closed = ConsensusError::from(StoreError::Closed);
        assert!(direct_closed.is_closed());
        assert!(direct_closed.source().is_some());

        let kv_closed = ConsensusError::from(KvError::Closed);
        assert!(kv_closed.is_closed());
        assert!(kv_closed.source().is_some());

        let fatal_corrupt = ConsensusError::from(StoreError::Corrupt("bad crc".into()));
        assert!(fatal_corrupt.is_fatal_io_or_corrupt());
        assert!(!fatal_corrupt.is_closed());

        // ProtobufDecode and UnmarshalPoint preserve source chain and exact Display strings.
        let proto_err = ConsensusError::from(ProtoError::Truncated);
        assert!(proto_err.to_string().starts_with("protobuf decode error: "));
        assert!(proto_err.source().is_some());

        let unmarshal_err = ConsensusError::UnmarshalPoint {
            prefix: 0,
            height: 7,
            source: Box::new(ConsensusError::CorruptPoint("endHash len 3 != 32".into())),
        };
        assert_eq!(
            unmarshal_err.to_string(),
            "error Unmarshal Point prefix 0 height 7 reason points: corrupt consensus point encoding: endHash len 3 != 32"
        );
        assert_eq!(
            unmarshal_err.source().unwrap().to_string(),
            "points: corrupt consensus point encoding: endHash len 3 != 32"
        );
    }
}
