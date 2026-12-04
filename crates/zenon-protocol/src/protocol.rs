//! eth/61-derived wire protocol constants, message codes, error codes, and canonical RLP payloads
//! (`protocol/protocol.go`) backed by [`zenon_common::rlp`].

use std::fmt;

use zenon_common::rlp::{
    decode_fixed_bytes, decode_header, decode_u64, encode_bytes, encode_list_header, encode_u64,
    RlpError,
};
use zenon_common::types::{Hash, HASH_SIZE};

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

/// Decodes a canonical RLP `u32`, rejecting values `> u32::MAX` or leading zeros.
#[inline]
fn decode_u32(src: &mut &[u8]) -> Result<u32, RlpError> {
    let v = decode_u64(src)?;
    u32::try_from(v).map_err(|_| RlpError::IntegerOverflow)
}

/// Decodes an RLP list payload slice, returning the exact inner bytes of the list and advancing
/// `src` past the list item (ignoring any trailing bytes outside the outer list).
#[inline]
fn decode_list_payload<'a>(src: &mut &'a [u8]) -> Result<&'a [u8], RlpError> {
    let hdr = decode_header(src)?;
    if !hdr.list {
        return Err(RlpError::ExpectedList);
    }
    let (payload, rest) = src.split_at(hdr.payload_len);
    *src = rest;
    Ok(payload)
}

/// Encodes a slice of 32-byte [`Hash`] values as a canonical RLP list of 32-byte strings.
pub fn encode_hash_list(hashes: &[Hash]) -> Vec<u8> {
    let payload_len = hashes.len() * (HASH_SIZE + 1);
    let mut out = Vec::with_capacity(payload_len + 9);
    encode_list_header(payload_len, &mut out);
    for h in hashes {
        encode_bytes(h.bytes(), &mut out);
    }
    out
}

/// Decodes a canonical RLP list of 32-byte [`Hash`] values (accepting trailing bytes after the
/// outer list, matching Go's `rlp.Stream` / `msg.Decode`).
pub fn decode_hash_list(raw: &[u8]) -> Result<Vec<Hash>, RlpError> {
    let mut outer = raw;
    let mut inner = decode_list_payload(&mut outer)?;
    let mut hashes = Vec::with_capacity(inner.len() / (HASH_SIZE + 1));
    while !inner.is_empty() {
        let bytes = decode_fixed_bytes::<HASH_SIZE>(&mut inner)?;
        hashes.push(Hash(bytes));
    }
    Ok(hashes)
}

/// Network packet for the status message (`statusData`):
/// RLP `[ProtocolVersion uint32, NetworkId uint32, TD uint64, CurrentBlock [32]byte, GenesisBlock [32]byte]`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StatusData {
    pub protocol_version: u32,
    pub network_id: u32,
    pub td: u64,
    pub current_block: Hash,
    pub genesis_block: Hash,
}

impl StatusData {
    /// Encodes `self` as a canonical RLP list.
    pub fn rlp_encode(&self) -> Vec<u8> {
        let mut body = Vec::with_capacity(80);
        encode_u64(u64::from(self.protocol_version), &mut body);
        encode_u64(u64::from(self.network_id), &mut body);
        encode_u64(self.td, &mut body);
        encode_bytes(self.current_block.bytes(), &mut body);
        encode_bytes(self.genesis_block.bytes(), &mut body);
        let mut out = Vec::with_capacity(body.len() + 4);
        encode_list_header(body.len(), &mut out);
        out.extend_from_slice(&body);
        out
    }

    /// Compatibility alias for [`Self::rlp_encode`].
    #[inline]
    pub fn rlp_encode_to_vec(&self) -> Vec<u8> {
        self.rlp_encode()
    }

    /// Decodes `StatusData` from a canonical RLP list (ignoring trailing bytes after the list).
    pub fn rlp_decode(raw: &[u8]) -> Result<Self, RlpError> {
        let mut outer = raw;
        let mut inner = decode_list_payload(&mut outer)?;
        let protocol_version = decode_u32(&mut inner)?;
        let network_id = decode_u32(&mut inner)?;
        let td = decode_u64(&mut inner)?;
        let current_block = Hash(decode_fixed_bytes::<HASH_SIZE>(&mut inner)?);
        let genesis_block = Hash(decode_fixed_bytes::<HASH_SIZE>(&mut inner)?);
        if !inner.is_empty() {
            return Err(RlpError::TrailingBytes);
        }
        Ok(Self {
            protocol_version,
            network_id,
            td,
            current_block,
            genesis_block,
        })
    }
}

/// Network packet for the hash based block retrieval message
/// (`getBlockHashesData`): RLP `[Hash [32]byte, Amount uint64]`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GetBlockHashesData {
    pub hash: Hash,
    pub amount: u64,
}

impl GetBlockHashesData {
    /// Encodes `self` as a canonical RLP list.
    pub fn rlp_encode(&self) -> Vec<u8> {
        let mut body = Vec::with_capacity(42);
        encode_bytes(self.hash.bytes(), &mut body);
        encode_u64(self.amount, &mut body);
        let mut out = Vec::with_capacity(body.len() + 2);
        encode_list_header(body.len(), &mut out);
        out.extend_from_slice(&body);
        out
    }

    /// Compatibility alias for [`Self::rlp_encode`].
    #[inline]
    pub fn rlp_encode_to_vec(&self) -> Vec<u8> {
        self.rlp_encode()
    }

    /// Decodes `GetBlockHashesData` from a canonical RLP list.
    pub fn rlp_decode(raw: &[u8]) -> Result<Self, RlpError> {
        let mut outer = raw;
        let mut inner = decode_list_payload(&mut outer)?;
        let hash = Hash(decode_fixed_bytes::<HASH_SIZE>(&mut inner)?);
        let amount = decode_u64(&mut inner)?;
        if !inner.is_empty() {
            return Err(RlpError::TrailingBytes);
        }
        Ok(Self { hash, amount })
    }
}

/// Network packet for the number based block retrieval message
/// (`getBlockHashesFromNumberData`): RLP `[Number uint64, Amount uint64]`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GetBlockHashesFromNumberData {
    pub number: u64,
    pub amount: u64,
}

impl GetBlockHashesFromNumberData {
    /// Encodes `self` as a canonical RLP list.
    pub fn rlp_encode(&self) -> Vec<u8> {
        let mut body = Vec::with_capacity(18);
        encode_u64(self.number, &mut body);
        encode_u64(self.amount, &mut body);
        let mut out = Vec::with_capacity(body.len() + 2);
        encode_list_header(body.len(), &mut out);
        out.extend_from_slice(&body);
        out
    }

    /// Compatibility alias for [`Self::rlp_encode`].
    #[inline]
    pub fn rlp_encode_to_vec(&self) -> Vec<u8> {
        self.rlp_encode()
    }

    /// Decodes `GetBlockHashesFromNumberData` from a canonical RLP list.
    pub fn rlp_decode(raw: &[u8]) -> Result<Self, RlpError> {
        let mut outer = raw;
        let mut inner = decode_list_payload(&mut outer)?;
        let number = decode_u64(&mut inner)?;
        let amount = decode_u64(&mut inner)?;
        if !inner.is_empty() {
            return Err(RlpError::TrailingBytes);
        }
        Ok(Self { number, amount })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use zenon_common::encoding::hex;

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
        let got = s.rlp_encode();
        assert_eq!(hex::encode_hex(&got), hex::encode_hex(&want));
        assert_eq!(StatusData::rlp_decode(&got).unwrap(), s);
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
        assert_eq!(d.rlp_encode(), want);
        assert_eq!(GetBlockHashesData::rlp_decode(&want).unwrap(), d);

        let n = GetBlockHashesFromNumberData {
            number: 0,
            amount: 1,
        };
        assert_eq!(n.rlp_encode(), vec![0xc2, 0x80, 0x01]);
        assert_eq!(
            GetBlockHashesFromNumberData::rlp_decode(&[0xc2, 0x80, 0x01]).unwrap(),
            n
        );
    }

    #[test]
    fn non_canonical_integers_rejected() {
        // go-ethereum/rlp rejects leading zero bytes in integers.
        assert!(GetBlockHashesFromNumberData::rlp_decode(&[0xc3, 0x81, 0x00, 0x01]).is_err());
    }
}
