//! eth/61-derived wire protocol constants, message codes, error codes and RLP
//! payloads (`protocol/protocol.go`).

use std::fmt;

use alloy_rlp::{RlpDecodable, RlpEncodable};
use zenon_common::types::Hash;

/// Supported versions of the eth protocol (first is primary) (`ProtocolVersions`).
pub const PROTOCOL_VERSIONS: [u32; 1] = [61];

/// Number of implemented message codes for each entry of [`PROTOCOL_VERSIONS`]
/// (`ProtocolLengths`).
pub const PROTOCOL_LENGTHS: [u64; 1] = [9];

/// Maximum size accepted for a single protocol message; larger messages
/// disconnect the sending peer (`ProtocolMaxMsgSize`).
pub const PROTOCOL_MAX_MSG_SIZE: usize = 10 * 1024 * 1024;

/// The most hashes the receiver of one `GetBlocksMsg` looks up
/// (`MaxBlocksRequest`). Twice `downloader::MAX_BLOCK_FETCH`.
pub const MAX_BLOCKS_REQUEST: usize = 256;

/// Target maximum cumulative size of a GetBlocks reply (`SoftResponseLimit`).
/// The handler stops appending blocks once the encoded reply exceeds it.
pub const SOFT_RESPONSE_LIMIT: usize = 2 * 1024 * 1024;

/// Largest RLP-encoded `DetailedMomentum` the pillar content selector may
/// produce (`MaxDetailedMomentumWireSize`).
pub const MAX_DETAILED_MOMENTUM_WIRE_SIZE: usize =
    PROTOCOL_MAX_MSG_SIZE - SOFT_RESPONSE_LIMIT - 4096;

/// eth protocol message codes.
pub const STATUS_MSG: u64 = 0;
pub const NEW_BLOCK_HASHES_MSG: u64 = 1;
pub const TX_MSG: u64 = 2;
pub const GET_BLOCK_HASHES_MSG: u64 = 3;
pub const BLOCK_HASHES_MSG: u64 = 4;
pub const GET_BLOCKS_MSG: u64 = 5;
pub const BLOCKS_MSG: u64 = 6;
pub const NEW_BLOCK_MSG: u64 = 7;
pub const GET_BLOCK_HASHES_FROM_NUMBER_MSG: u64 = 8;

/// Protocol error codes, reported when a peer is disconnected for misbehaving
/// (`errCode`). `ErrSuspendedPeer` is declared and named but raised nowhere.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(i32)]
pub enum ErrCode {
    MsgTooLarge = 0,
    Decode = 1,
    InvalidMsgCode = 2,
    ProtocolVersionMismatch = 3,
    NetworkIdMismatch = 4,
    GenesisBlockMismatch = 5,
    NoStatusMsg = 6,
    ExtraStatusMsg = 7,
    SuspendedPeer = 8,
    RequestBudgetExceeded = 9,
}

impl ErrCode {
    /// `errorToString[code]`.
    pub fn as_str(self) -> &'static str {
        match self {
            ErrCode::MsgTooLarge => "Message too long",
            ErrCode::Decode => "Invalid message",
            ErrCode::InvalidMsgCode => "Invalid message code",
            ErrCode::ProtocolVersionMismatch => "Protocol version mismatch",
            ErrCode::NetworkIdMismatch => "NetworkId mismatch",
            ErrCode::GenesisBlockMismatch => "Genesis block mismatch",
            ErrCode::NoStatusMsg => "No status message",
            ErrCode::ExtraStatusMsg => "Extra status message",
            ErrCode::SuspendedPeer => "Suspended peer",
            ErrCode::RequestBudgetExceeded => "Request budget exceeded",
        }
    }
}

impl fmt::Display for ErrCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Network packet for the status message (`statusData`):
/// RLP `[ProtocolVersion uint32, NetworkId uint32, TD uint64, CurrentBlock [32]byte, GenesisBlock [32]byte]`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, RlpEncodable, RlpDecodable)]
pub struct StatusData {
    pub protocol_version: u32,
    pub network_id: u32,
    pub td: u64,
    pub current_block: Hash,
    pub genesis_block: Hash,
}

/// Network packet for the hash based block retrieval message
/// (`getBlockHashesData`): RLP `[Hash [32]byte, Amount uint64]`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, RlpEncodable, RlpDecodable)]
pub struct GetBlockHashesData {
    pub hash: Hash,
    pub amount: u64,
}

/// Network packet for the number based block retrieval message
/// (`getBlockHashesFromNumberData`): RLP `[Number uint64, Amount uint64]`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, RlpEncodable, RlpDecodable)]
pub struct GetBlockHashesFromNumberData {
    pub number: u64,
    pub amount: u64,
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloy_rlp::{Decodable, Encodable};

    fn enc<T: Encodable>(v: &T) -> Vec<u8> {
        let mut out = Vec::new();
        v.encode(&mut out);
        out
    }

    #[test]
    fn constants_match_go() {
        assert_eq!(
            MAX_DETAILED_MOMENTUM_WIRE_SIZE,
            10_485_760 - 2_097_152 - 4096
        );
        assert_eq!(GET_BLOCK_HASHES_FROM_NUMBER_MSG, 8);
        assert_eq!(PROTOCOL_LENGTHS[0], 9);
        assert_eq!(ErrCode::RequestBudgetExceeded as i32, 9);
        assert_eq!(ErrCode::Decode.to_string(), "Invalid message");
    }

    /// go-ethereum/rlp layout: uints minimal big-endian (0 -> 0x80), `[32]byte`
    /// as a 32-byte string (0xa0 prefix).
    #[test]
    fn status_data_wire_layout() {
        let s = StatusData {
            protocol_version: 61,
            network_id: 1,
            td: 0,
            current_block: Hash::from_bytes(&[0x11; 32]).unwrap(),
            genesis_block: Hash::from_bytes(&[0x22; 32]).unwrap(),
        };
        let mut want = vec![0xf8, 3 + 66];
        want.extend_from_slice(&[0x3d, 0x01, 0x80, 0xa0]);
        want.extend_from_slice(&[0x11; 32]);
        want.push(0xa0);
        want.extend_from_slice(&[0x22; 32]);
        let got = enc(&s);
        assert_eq!(hex::encode(&got), hex::encode(&want));
        assert_eq!(StatusData::decode(&mut got.as_slice()).unwrap(), s);
    }

    #[test]
    fn get_block_hashes_wire_layout() {
        let d = GetBlockHashesData {
            hash: Hash::from_bytes(&[0xab; 32]).unwrap(),
            amount: 512,
        };
        let mut want = vec![0xe4, 0xa0];
        want.extend_from_slice(&[0xab; 32]);
        want.extend_from_slice(&[0x82, 0x02, 0x00]);
        assert_eq!(enc(&d), want);
        assert_eq!(GetBlockHashesData::decode(&mut want.as_slice()).unwrap(), d);

        let n = GetBlockHashesFromNumberData {
            number: 0,
            amount: 1,
        };
        assert_eq!(enc(&n), vec![0xc2, 0x80, 0x01]);
        assert_eq!(
            GetBlockHashesFromNumberData::decode(&mut [0xc2, 0x80, 0x01].as_slice()).unwrap(),
            n
        );
    }

    #[test]
    fn non_canonical_integers_rejected() {
        // go-ethereum/rlp rejects leading zero bytes in integers.
        assert!(
            GetBlockHashesFromNumberData::decode(&mut [0xc3, 0x81, 0x00, 0x01].as_slice()).is_err()
        );
    }
}
