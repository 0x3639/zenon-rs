//! P2P subprotocol and capability types (`p2p/protocol.go`).

use std::cmp::Ordering;
use std::collections::HashMap;
use std::fmt;
use std::io;
use std::sync::Arc;

use tokio::sync::{mpsc, Mutex, OwnedSemaphorePermit};
use zenon_common::cancel::CancellationToken;
use zenon_common::rlp::{self, RlpError};

use crate::legacy::MAX_MESSAGE_SIZE;
use crate::message::{BoxFuture, Msg, MsgReadWriter, MsgReader, MsgWriter, RlpDecode, RlpEncode};
use crate::peer::Peer;
use crate::peer_error::{P2pError, PeerError, PeerErrorCode};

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

impl RlpEncode for Cap {
    fn rlp_encode(&self, out: &mut Vec<u8>) {
        let mut body = Vec::with_capacity(rlp::bytes_encoded_len(self.name.as_bytes()) + 9);
        rlp::encode_bytes(self.name.as_bytes(), &mut body);
        rlp::encode_u64(self.version, &mut body);
        rlp::encode_list_header(body.len(), out);
        out.extend_from_slice(&body);
    }
}

impl RlpDecode for Cap {
    fn rlp_decode(buf: &mut &[u8]) -> Result<Self, RlpError> {
        let mut payload = rlp::decode_list_payload(buf)?;
        // Decode raw RLP bytes lossily rather than rejecting non-UTF-8 Go strings.
        let name_bytes = rlp::decode_bytes(&mut payload)?;
        let name = String::from_utf8_lossy(name_bytes).into_owned();
        let version = rlp::decode_u64(&mut payload)?;
        if !payload.is_empty() {
            return Err(RlpError::TrailingBytes);
        }
        Ok(Self { name, version })
    }
}

/// Sorts capabilities by name then version (`p2p.CapsByNameAndVersion`).
pub fn sort_caps_by_name_and_version(caps: &mut [Cap]) {
    caps.sort();
}

/// A received message waiting for its subprotocol, with the share of the peer's read budget it
/// holds until [`ProtoRw::read_msg`] takes it (`queuedReadMsg`).
pub(crate) struct QueuedMsg {
    msg: Msg,
    _reserved: Option<OwnedSemaphorePermit>,
}

impl QueuedMsg {
    pub(crate) fn with_reservation(msg: Msg, reserved: Option<OwnedSemaphorePermit>) -> Self {
        Self {
            msg,
            _reserved: reserved,
        }
    }
}

impl From<Msg> for QueuedMsg {
    fn from(msg: Msg) -> Self {
        Self::with_reservation(msg, None)
    }
}

/// Sending half of a [`ProtoRw`]'s read queue.
pub(crate) struct ReadQueue(mpsc::Sender<QueuedMsg>);

impl ReadQueue {
    /// Queues `msg`, waiting while the queue is full. Fails once the [`ProtoRw`] is gone.
    pub(crate) async fn send(&self, msg: impl Into<QueuedMsg>) -> Result<(), P2pError> {
        self.0
            .send(msg.into())
            .await
            .map_err(|_| P2pError::other("read queue closed"))
    }
}

/// Multiplexed subprotocol message stream shared by both legacy RLPx and libp2p peers.
///
/// Writes go directly to the underlying transport's serialized `MsgWriter` (eliminating Go's
/// `wstart`/`werr` channel dance) while reporting transport write errors non-blockingly to the
/// owning peer's run loop.
pub struct ProtoRw {
    pub(crate) protocol: Protocol,
    pub(crate) in_tx: ReadQueue,
    in_rx: Mutex<mpsc::Receiver<QueuedMsg>>,
    closed: CancellationToken,
    werr_tx: mpsc::Sender<P2pError>,
    pub(crate) offset: u64,
    w: Arc<dyn MsgWriter>,
}

impl ProtoRw {
    pub(crate) fn new(
        protocol: Protocol,
        offset: u64,
        closed: CancellationToken,
        werr_tx: mpsc::Sender<P2pError>,
        w: Arc<dyn MsgWriter>,
    ) -> Arc<Self> {
        Self::with_read_queue(protocol, offset, closed, werr_tx, w, 1)
    }

    /// Like [`Self::new`], with room for `queue_len` received messages.
    pub(crate) fn with_read_queue(
        protocol: Protocol,
        offset: u64,
        closed: CancellationToken,
        werr_tx: mpsc::Sender<P2pError>,
        w: Arc<dyn MsgWriter>,
        queue_len: usize,
    ) -> Arc<Self> {
        let (in_tx, in_rx) = mpsc::channel(queue_len);
        Arc::new(Self {
            protocol,
            in_tx: ReadQueue(in_tx),
            in_rx: Mutex::new(in_rx),
            closed,
            werr_tx,
            offset,
            w,
        })
    }
}

impl MsgWriter for ProtoRw {
    fn write_msg(&self, mut msg: Msg) -> BoxFuture<'_, Result<(), P2pError>> {
        Box::pin(async move {
            if msg.code >= self.protocol.length {
                return Err(P2pError::Peer(PeerError::new(
                    PeerErrorCode::InvalidMsgCode,
                    "not handled",
                )));
            }
            // For the protocol to deal with: nothing is wrong with the connection.
            if msg.size > MAX_MESSAGE_SIZE {
                return Err(P2pError::MsgTooLarge);
            }
            if self.closed.is_cancelled() {
                return Err(P2pError::other("shutting down"));
            }
            msg.code += self.offset;
            let res = self.w.write_msg(msg).await;
            if let Err(ref err) = res {
                let _ = self.werr_tx.try_send(P2pError::other(err.to_string()));
            }
            res
        })
    }
}

impl MsgReader for ProtoRw {
    fn read_msg(&self) -> BoxFuture<'_, Result<Msg, P2pError>> {
        Box::pin(async move {
            let mut rx = self.in_rx.lock().await;
            tokio::select! {
                biased;
                _ = self.closed.cancelled() => {
                    Err(P2pError::Io(io::Error::new(io::ErrorKind::UnexpectedEof, "EOF")))
                }
                maybe = rx.recv() => match maybe {
                    Some(QueuedMsg { mut msg, .. }) => {
                        msg.code -= self.offset;
                        Ok(msg)
                    }
                    None => Err(P2pError::Io(io::Error::new(io::ErrorKind::UnexpectedEof, "EOF"))),
                }
            }
        })
    }
}

impl MsgReadWriter for ProtoRw {
    fn closed(&self) -> Option<CancellationToken> {
        Some(self.closed.child_token())
    }
}

/// Counts how many local `protocols` match remote `caps`.
pub(crate) fn count_matching_protocols(protocols: &[Protocol], caps: &[Cap]) -> usize {
    let mut n = 0;
    for cap in caps {
        for proto in protocols {
            if proto.name == cap.name && proto.version == cap.version {
                n += 1;
            }
        }
    }
    n
}

pub(crate) struct MatchedProto {
    pub(crate) protocol: Protocol,
    pub(crate) offset: u64,
}

pub(crate) fn compute_matched_protocols(
    protocols: &[Protocol],
    caps: &[Cap],
    base_offset: u64,
) -> HashMap<String, MatchedProto> {
    let mut sorted = caps.to_vec();
    sort_caps_by_name_and_version(&mut sorted);
    let mut offset = base_offset;
    let mut result: HashMap<String, MatchedProto> = HashMap::new();

    'outer: for cap in &sorted {
        for proto in protocols {
            if proto.name == cap.name && proto.version == cap.version {
                if let Some(old) = result.get(&cap.name) {
                    offset -= old.protocol.length;
                }
                result.insert(
                    cap.name.clone(),
                    MatchedProto {
                        protocol: proto.clone(),
                        offset,
                    },
                );
                offset += proto.length;
                continue 'outer;
            }
        }
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cap_rlp_and_sorting() {
        let cap = Cap::new("eth", 61);
        assert_eq!(cap.to_string(), "eth/61");
        let mut enc = Vec::new();
        cap.rlp_encode(&mut enc);
        let dec = Cap::rlp_decode(&mut enc.as_slice()).unwrap();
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
        wide.rlp_encode(&mut wide_enc);
        let wide_dec = Cap::rlp_decode(&mut wide_enc.as_slice()).unwrap();
        assert_eq!(wide_dec, wide);

        // Non-UTF-8 Go string bytes in Cap.name decode without error.
        let non_utf8_rlp = [0xc4u8, 0x82, 0xff, 0xfe, 0x3d]; // [b"\xff\xfe", 61]
        let non_utf8_cap = Cap::rlp_decode(&mut non_utf8_rlp.as_slice()).unwrap();
        assert_eq!(non_utf8_cap.version, 61);
        assert_eq!(non_utf8_cap.name, "\u{FFFD}\u{FFFD}");
    }

    /// The end of the session reaches the protocol, but not the other way round.
    #[tokio::test]
    async fn a_protocol_cannot_close_the_session_by_its_token() {
        struct NoWriter;
        impl MsgWriter for NoWriter {
            fn write_msg(&self, _: Msg) -> BoxFuture<'_, Result<(), P2pError>> {
                Box::pin(async { Ok(()) })
            }
        }
        let protocol = Protocol {
            name: "tst".into(),
            version: 1,
            length: 1,
            run: Arc::new(|_, _| Box::pin(async { Ok(()) })),
        };
        let session = CancellationToken::new();
        let (werr_tx, _werr_rx) = mpsc::channel(1);
        let rw = ProtoRw::new(protocol, 16, session.clone(), werr_tx, Arc::new(NoWriter));
        let (first, second) = (rw.closed().unwrap(), rw.closed().unwrap());
        first.cancel();
        assert!(!session.is_cancelled() && !second.is_cancelled());
        rw.write_msg(Msg::empty(0)).await.unwrap();
        session.cancel();
        assert!(second.is_cancelled());
        assert!(rw.write_msg(Msg::empty(0)).await.is_err());
    }
}
