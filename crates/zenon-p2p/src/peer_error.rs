//! Protocol error types and disconnect reasons (`p2p/peer_error.go`).

use std::fmt;

use zenon_common::rlp::{self, RlpError};
use zenon_store::StoreError;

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
    "disconnect requested",
    "network error",
    "breach of protocol",
    "useless peer",
    "too many peers",
    "already connected",
    "incompatible p2p protocol version",
    "invalid node identity",
    "client quitting",
    "unexpected identity",
    "connected to self",
    "read timeout",
    "subprotocol error",
];

impl fmt::Display for DiscReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if let Some(name) = usize::try_from(self.0)
            .ok()
            .and_then(|idx| DISC_REASON_STRINGS.get(idx))
        {
            f.write_str(name)
        } else {
            write!(f, "unknown disconnect reason {}", self.0)
        }
    }
}

impl std::error::Error for DiscReason {}

zenon_common::define_error! {
    /// Unified error type for `zenon-p2p` transport, framing, protocol, and server operations.
    #[derive(Debug)]
    pub enum P2pError {
        #[from]
        Disc(reason: DiscReason) => "{reason}",
        /// The remote side disconnected for this reason. It is not told ours.
        RemoteDisc(reason: DiscReason) => "{reason}",
        #[from]
        Peer(err: PeerError) => "{err}",
        PipeClosed => "p2p: read or write on closed message pipe",
        /// More than [`MAX_MESSAGE_SIZE`](crate::legacy::rlpx::MAX_MESSAGE_SIZE) bytes.
        MsgTooLarge => "p2p: message payload exceeds maximum size",
        ServerStopped => "server stopped",
        ServerAlreadyRunning => "server already running",
        #[from]
        Rlp(err: RlpError) => "rlp decode error: {err}",
        #[from]
        Io(err: std::io::Error) => "io error: {err}",
        #[from]
        Store(err: StoreError) => "store error: {err}",
        Other(msg: String) => "{msg}",
    }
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
    let mut inner = Vec::with_capacity(9);
    rlp::encode_u64(reason.0, &mut inner);
    let mut out = Vec::with_capacity(rlp::list_header_len(inner.len()) + inner.len());
    rlp::encode_list_header(inner.len(), &mut out);
    out.extend_from_slice(&inner);
    out
}

/// Decodes a disconnect payload: the reason in a list or alone. An empty list is a requested
/// disconnect, and further elements of the list are ignored (go-zenon-v1 `DecodeDiscReason`).
pub fn decode_disc_reason(mut data: &[u8]) -> Result<DiscReason, RlpError> {
    let reason = if rlp::decode_header(&mut &*data)?.list {
        match rlp::decode_list_payload(&mut data)? {
            [] => 0,
            mut list => rlp::decode_u64(&mut list)?,
        }
    } else {
        rlp::decode_u64(&mut data)?
    };
    if !data.is_empty() {
        return Err(RlpError::TrailingBytes);
    }
    if reason > 0xff {
        return Err(RlpError::IntegerOverflow);
    }
    Ok(DiscReason(reason))
}

/// As [`decode_disc_reason`]. A payload that cannot be read is itself a breach of protocol.
pub fn decode_disc_reason_lenient(data: &[u8]) -> DiscReason {
    decode_disc_reason(data).unwrap_or(DiscReason::PROTOCOL_ERROR)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn disc_reason_string_out_of_range() {
        for d in 0..DiscReason::DECLARED_COUNT as u64 {
            let got = DiscReason(d).to_string();
            assert!(
                !got.is_empty() && !got.starts_with("unknown"),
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
            assert_eq!(got, format!("unknown disconnect reason {d}"));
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
    }

    /// What Go `DecodeDiscReason` makes of these payloads.
    #[test]
    fn disc_payloads_are_read_as_in_go() {
        for (payload, want) in [
            (&[0xc1, 0x03][..], Some(3)),
            (&[0xc1, 0x80], Some(0)),
            (&[0x03], Some(3)),
            (&[0x80], Some(0)),
            (&[0xc0], Some(0)),
            (&[0xc2, 0x03, 0x04], Some(3)),
            // Only the first element is looked at.
            (&[0xc3, 0x03, 0x81, 0x01], Some(3)),
            (&[0xc2, 0x81, 0xff], Some(255)),
            (&[0xc3, 0x82, 0x01, 0x00], None),
            (&[0x82, 0x01, 0x00], None),
            (&[], None),
            (&[0xc1, 0x03, 0x00], None),
            (&[0x03, 0x00], None),
            (&[0xc2, 0x03], None),
            (&[0xc1, 0xc0], None),
            (&[0xc1, 0x00], None),
        ] {
            let want = want.map(DiscReason);
            assert_eq!(decode_disc_reason(payload).ok(), want, "{payload:02x?}");
            let lenient = decode_disc_reason_lenient(payload);
            assert_eq!(lenient, want.unwrap_or(DiscReason::PROTOCOL_ERROR));
        }
    }
}
