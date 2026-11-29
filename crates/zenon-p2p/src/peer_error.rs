//! Protocol error types and disconnect reasons (`p2p/peer_error.go`).

use std::fmt;

use alloy_rlp::{BufMut, Decodable, Encodable, Header};

/// Error codes for [`PeerError`] matching Go `p2p/peer_error.go`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(i32)]
pub enum PeerErrorCode {
    /// Message code outside the protocol's range.
    InvalidMsgCode = 0,
    /// Payload failed to decode.
    InvalidMsg = 1,
}

impl PeerErrorCode {
    pub const fn description(self) -> &'static str {
        match self {
            Self::InvalidMsgCode => "invalid message code",
            Self::InvalidMsg => "invalid message",
        }
    }
}

/// Protocol violation by a remote peer (`p2p.PeerError`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PeerError {
    code: PeerErrorCode,
    message: String,
}

impl PeerError {
    /// Builds a `PeerError` for `code`, appending `detail` when non-empty.
    pub fn new(code: PeerErrorCode, detail: impl AsRef<str>) -> Self {
        let mut message = code.description().to_owned();
        let detail = detail.as_ref();
        if !detail.is_empty() {
            message.push_str(": ");
            message.push_str(detail);
        }
        Self { code, message }
    }

    pub const fn code(&self) -> PeerErrorCode {
        self.code
    }

    pub fn message(&self) -> &str {
        &self.message
    }
}

impl fmt::Display for PeerError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for PeerError {}

/// Explains why a peer is being disconnected (`p2p.DiscReason`).
///
/// The numeric values match Go's `p2p/peer_error.go` (`0x00..=0x0c`, with
/// `DiscSubprotocolError = 0x0c`), and arbitrary wire values are preserved via
/// the wrapper struct so decoding unknown reasons from the wire never loses
/// their numeric value or panics in `Display`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct DiscReason(pub u64);

impl DiscReason {
    pub const REQUESTED: Self = Self(0);
    pub const NETWORK_ERROR: Self = Self(1);
    pub const PROTOCOL_ERROR: Self = Self(2);
    pub const USELESS_PEER: Self = Self(3);
    pub const TOO_MANY_PEERS: Self = Self(4);
    pub const ALREADY_CONNECTED: Self = Self(5);
    pub const INCOMPATIBLE_VERSION: Self = Self(6);
    pub const INVALID_IDENTITY: Self = Self(7);
    pub const QUITTING: Self = Self(8);
    pub const UNEXPECTED_IDENTITY: Self = Self(9);
    pub const SELF: Self = Self(10);
    pub const READ_TIMEOUT: Self = Self(11);
    pub const SUBPROTOCOL_ERROR: Self = Self(12);

    pub const DECLARED_COUNT: usize = 13;

    pub const fn as_u64(self) -> u64 {
        self.0
    }
}

const DISC_REASON_STRINGS: [&str; DiscReason::DECLARED_COUNT] = [
    "Disconnect requested",
    "Network error",
    "Breach of protocol",
    "Useless peer",
    "Too many peers",
    "Already connected",
    "Incompatible P2P protocol version",
    "Invalid node identity",
    "Client quitting",
    "Unexpected identity",
    "Connected to self",
    "Read timeout",
    "Subprotocol error",
];

impl fmt::Display for DiscReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if let Some(name) = usize::try_from(self.0)
            .ok()
            .and_then(|idx| DISC_REASON_STRINGS.get(idx))
        {
            f.write_str(name)
        } else {
            write!(f, "Unknown Reason({})", self.0)
        }
    }
}

impl std::error::Error for DiscReason {}

impl Encodable for DiscReason {
    fn encode(&self, out: &mut dyn BufMut) {
        self.0.encode(out);
    }

    fn length(&self) -> usize {
        self.0.length()
    }
}

impl Decodable for DiscReason {
    fn decode(buf: &mut &[u8]) -> alloy_rlp::Result<Self> {
        Ok(Self(u64::decode(buf)?))
    }
}

/// Unified error type for `zenon-p2p` transport, framing, protocol, and server operations.
#[derive(Debug, thiserror::Error)]
pub enum P2pError {
    #[error("{0}")]
    Disc(#[from] DiscReason),
    #[error("{0}")]
    Peer(#[from] PeerError),
    #[error("p2p: read or write on closed message pipe")]
    PipeClosed,
    #[error("server stopped")]
    ServerStopped,
    #[error("server already running")]
    ServerAlreadyRunning,
    #[error("rlp decode error: {0}")]
    Rlp(#[from] alloy_rlp::Error),
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    #[error("db error: {0}")]
    Db(#[from] zenon_common::db::DbError),
    #[error("{0}")]
    Other(String),
}

impl P2pError {
    pub fn other(msg: impl Into<String>) -> Self {
        Self::Other(msg.into())
    }

    pub fn is_eof(&self) -> bool {
        matches!(self, Self::Io(e) if e.kind() == std::io::ErrorKind::UnexpectedEof)
            || matches!(self, Self::Other(s) if s == "EOF")
    }
}

/// Maps an error raised while handling a peer to the disconnect reason sent on
/// the wire (`p2p.DiscReasonForError`).
pub fn disc_reason_for_error(err: &P2pError) -> DiscReason {
    match err {
        P2pError::Disc(reason) => *reason,
        P2pError::Peer(peer_err) => match peer_err.code() {
            PeerErrorCode::InvalidMsgCode | PeerErrorCode::InvalidMsg => DiscReason::PROTOCOL_ERROR,
        },
        _ => DiscReason::SUBPROTOCOL_ERROR,
    }
}

/// RLP helper for Go's `[1]p2p.DiscReason` / `[]p2p.DiscReason{r}` disconnect payload.
pub fn encode_disc_reason(reason: DiscReason) -> Vec<u8> {
    let payload_len = reason.length();
    let header = Header {
        list: true,
        payload_length: payload_len,
    };
    let mut out = Vec::with_capacity(header.length() + payload_len);
    header.encode(&mut out);
    reason.encode(&mut out);
    out
}

/// Strictly decodes an RLP disconnect payload `[reason]` (Go `[1]p2p.DiscReason`).
///
/// Rejects non-list payloads, truncated frames (`data.len() < header.payload_length`),
/// empty lists (`0xc0`), extra list elements (`[3, 4]`), and trailing bytes.
pub fn decode_disc_reason(mut data: &[u8]) -> Result<DiscReason, alloy_rlp::Error> {
    let header = Header::decode(&mut data)?;
    if !header.list {
        return Err(alloy_rlp::Error::UnexpectedString);
    }
    if data.len() < header.payload_length {
        return Err(alloy_rlp::Error::InputTooShort);
    }
    let mut list_body = &data[..header.payload_length];
    let rest = &data[header.payload_length..];
    if !rest.is_empty() {
        return Err(alloy_rlp::Error::UnexpectedLength);
    }
    if list_body.is_empty() {
        return Err(alloy_rlp::Error::InputTooShort);
    }
    let reason = DiscReason::decode(&mut list_body)?;
    if !list_body.is_empty() {
        return Err(alloy_rlp::Error::UnexpectedList);
    }
    Ok(reason)
}

/// Best-effort decode of an RLP disconnect payload `[reason]` matching Go's
/// `var reason [1]p2p.DiscReason; rlp.Decode(msg.Payload, &reason); return reason[0]`.
///
/// Decodes the first element of the RLP list when valid (ignoring extra list elements or
/// trailing bytes such as `c2 03 04` or `c1 03 00`), and returns [`DiscReason::REQUESTED`]
/// (`0`) if the payload is not a list, empty, or the first element fails to decode.
pub fn decode_disc_reason_lenient(mut data: &[u8]) -> DiscReason {
    let Ok(header) = Header::decode(&mut data) else {
        return DiscReason::REQUESTED;
    };
    if !header.list || header.payload_length == 0 || data.len() < header.payload_length {
        return DiscReason::REQUESTED;
    }
    let mut list_body = &data[..header.payload_length];
    DiscReason::decode(&mut list_body).unwrap_or(DiscReason::REQUESTED)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn disc_reason_string_out_of_range() {
        for d in 0..DiscReason::DECLARED_COUNT as u64 {
            let got = DiscReason(d).to_string();
            assert!(
                !got.is_empty() && !got.starts_with("Unknown Reason"),
                "DiscReason({d}) should name a declared reason, got {got:?}"
            );
        }

        for d in [
            DiscReason::DECLARED_COUNT as u64,
            DiscReason::DECLARED_COUNT as u64 + 1,
            255,
            1 << 16,
            u64::MAX,
        ] {
            let got = DiscReason(d).to_string();
            assert_eq!(got, format!("Unknown Reason({d})"));
        }
    }

    #[test]
    fn disc_reason_for_error_mapping() {
        assert_eq!(
            disc_reason_for_error(&P2pError::Disc(DiscReason::TOO_MANY_PEERS)),
            DiscReason::TOO_MANY_PEERS
        );
        assert_eq!(
            disc_reason_for_error(&P2pError::Peer(PeerError::new(
                PeerErrorCode::InvalidMsg,
                "bad rlp"
            ))),
            DiscReason::PROTOCOL_ERROR
        );
        assert_eq!(
            disc_reason_for_error(&P2pError::Peer(PeerError::new(
                PeerErrorCode::InvalidMsgCode,
                "99"
            ))),
            DiscReason::PROTOCOL_ERROR
        );
        assert_eq!(
            disc_reason_for_error(&P2pError::other("boom")),
            DiscReason::SUBPROTOCOL_ERROR
        );
    }

    #[test]
    fn disc_reason_rlp_roundtrip() {
        for r in [
            DiscReason::REQUESTED,
            DiscReason::QUITTING,
            DiscReason::TOO_MANY_PEERS,
            DiscReason::SUBPROTOCOL_ERROR,
            DiscReason(42),
        ] {
            let enc = encode_disc_reason(r);
            let dec = decode_disc_reason(&enc).unwrap();
            assert_eq!(dec, r);
        }
        // Strict rejection of truncated, empty, extra-element, and trailing-byte payloads.
        assert!(decode_disc_reason(&[0xc0]).is_err()); // []
        assert!(decode_disc_reason(&[0xc2, 0x03]).is_err()); // truncated list
        assert!(decode_disc_reason(&[0xc2, 0x03, 0x04]).is_err()); // [3, 4]
        assert!(decode_disc_reason(&[0xc1, 0x03, 0x00]).is_err()); // trailing byte
        assert!(decode_disc_reason(&[0x03]).is_err()); // non-list

        // Lenient decode matches Go `[1]DiscReason` best-effort behavior.
        assert_eq!(decode_disc_reason_lenient(&[0xc1, 0x03]), DiscReason(3));
        assert_eq!(decode_disc_reason_lenient(&[0xc1, 0x80]), DiscReason(0));
        assert_eq!(
            decode_disc_reason_lenient(&[0xc2, 0x03, 0x04]),
            DiscReason(3)
        );
        assert_eq!(
            decode_disc_reason_lenient(&[0xc1, 0x03, 0x00]),
            DiscReason(3)
        );
        assert_eq!(
            decode_disc_reason_lenient(&[0xc2, 0x03]),
            DiscReason::REQUESTED
        );
        assert_eq!(decode_disc_reason_lenient(&[0xc0]), DiscReason::REQUESTED);
        assert_eq!(decode_disc_reason_lenient(&[0x03]), DiscReason::REQUESTED);
        assert_eq!(
            decode_disc_reason_lenient(&[0xc1, 0xc0]),
            DiscReason::REQUESTED
        );
        assert_eq!(decode_disc_reason_lenient(&[]), DiscReason::REQUESTED);
    }
}
