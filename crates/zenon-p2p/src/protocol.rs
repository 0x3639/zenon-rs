//! P2P subprotocol and capability types (`p2p/protocol.go`).

use std::cmp::Ordering;
use std::fmt;
use std::sync::Arc;

use alloy_rlp::{BufMut, Decodable, Encodable, Header};
use futures::future::BoxFuture;

use crate::message::MsgReadWriter;
use crate::peer::Peer;
use crate::peer_error::P2pError;

/// Async handler function invoked when a subprotocol is negotiated with a peer.
pub type ProtocolRunFn = Arc<
    dyn Fn(Arc<dyn Peer>, Arc<dyn MsgReadWriter>) -> BoxFuture<'static, Result<(), P2pError>>
        + Send
        + Sync,
>;

/// Represents a P2P subprotocol implementation (`p2p.Protocol`).
#[derive(Clone)]
pub struct Protocol {
    /// Official protocol name (e.g. `"eth"`).
    pub name: String,
    /// Protocol version number (e.g. `61`).
    pub version: u64,
    /// Number of message codes used by the protocol.
    pub length: u64,
    /// Invoked in a spawned task when negotiated with a peer.
    pub run: ProtocolRunFn,
}

impl fmt::Debug for Protocol {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Protocol")
            .field("name", &self.name)
            .field("version", &self.version)
            .field("length", &self.length)
            .finish()
    }
}

impl Protocol {
    /// Returns the capability (`name/version`) advertised for this subprotocol during handshake.
    pub fn cap(&self) -> Cap {
        Cap {
            name: self.name.clone(),
            version: self.version,
        }
    }
}

/// Structure of a peer capability (`p2p.Cap`).
///
/// RLP-encodes as a two-element list `[Name, Version]`, matching Go's `Cap.RlpData()`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct Cap {
    pub name: String,
    pub version: u64,
}

impl Cap {
    pub fn new(name: impl Into<String>, version: u64) -> Self {
        Self {
            name: name.into(),
            version,
        }
    }
}

impl fmt::Display for Cap {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}/{}", self.name, self.version)
    }
}

impl Ord for Cap {
    fn cmp(&self, other: &Self) -> Ordering {
        self.name
            .cmp(&other.name)
            .then_with(|| self.version.cmp(&other.version))
    }
}

impl PartialOrd for Cap {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Encodable for Cap {
    fn encode(&self, out: &mut dyn BufMut) {
        let payload_len = self.name.as_str().length() + self.version.length();
        Header {
            list: true,
            payload_length: payload_len,
        }
        .encode(out);
        self.name.as_str().encode(out);
        self.version.encode(out);
    }

    fn length(&self) -> usize {
        let payload_len = self.name.as_str().length() + self.version.length();
        Header {
            list: true,
            payload_length: payload_len,
        }
        .length()
            + payload_len
    }
}

impl Decodable for Cap {
    fn decode(buf: &mut &[u8]) -> alloy_rlp::Result<Self> {
        let header = Header::decode(buf)?;
        if !header.list {
            return Err(alloy_rlp::Error::UnexpectedString);
        }
        if buf.len() < header.payload_length {
            return Err(alloy_rlp::Error::InputTooShort);
        }
        let mut payload = &buf[..header.payload_length];
        *buf = &buf[header.payload_length..];

        // Decode raw RLP bytes lossily rather than rejecting non-UTF-8 Go strings.
        let name_bytes = alloy_rlp::Bytes::decode(&mut payload)?;
        let name = String::from_utf8_lossy(&name_bytes).into_owned();
        let version = u64::decode(&mut payload)?;
        if !payload.is_empty() {
            return Err(alloy_rlp::Error::UnexpectedLength);
        }
        Ok(Self { name, version })
    }
}

/// Sorts capabilities by name then version (`p2p.CapsByNameAndVersion`).
pub fn sort_caps_by_name_and_version(caps: &mut [Cap]) {
    caps.sort();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cap_rlp_and_sorting() {
        let cap = Cap::new("eth", 61);
        assert_eq!(cap.to_string(), "eth/61");
        let mut enc = Vec::new();
        cap.encode(&mut enc);
        let dec = Cap::decode(&mut enc.as_slice()).unwrap();
        assert_eq!(dec, cap);

        let mut caps = vec![Cap::new("znn", 2), Cap::new("eth", 62), Cap::new("eth", 61)];
        sort_caps_by_name_and_version(&mut caps);
        assert_eq!(
            caps,
            vec![Cap::new("eth", 61), Cap::new("eth", 62), Cap::new("znn", 2)]
        );

        // 64-bit capability versions roundtrip cleanly without u32 truncation.
        let wide = Cap::new("eth", u64::from(u32::MAX) + 7);
        let mut wide_enc = Vec::new();
        wide.encode(&mut wide_enc);
        let wide_dec = Cap::decode(&mut wide_enc.as_slice()).unwrap();
        assert_eq!(wide_dec, wide);

        // Non-UTF-8 Go string bytes in Cap.name decode without error.
        let non_utf8_rlp = [0xc4u8, 0x82, 0xff, 0xfe, 0x3d]; // [b"\xff\xfe", 61]
        let non_utf8_cap = Cap::decode(&mut non_utf8_rlp.as_slice()).unwrap();
        assert_eq!(non_utf8_cap.version, 61);
        assert_eq!(non_utf8_cap.name, "\u{FFFD}\u{FFFD}");
    }
}
