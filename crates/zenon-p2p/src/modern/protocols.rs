//! P2P-A application protocols over Yamux substreams:
//! - `/ipfs/id/1.0.0` (Identify protobuf with varint length framing)
//! - `/ipfs/ping/1.0.0` (32-byte echo ping)
//! - `/znn/kad/1.0.0` (Kademlia `FIND_NODE` protobuf + C6 `RandomState` routing table)
//! - `/znn/eth/1` (Zenon 8-byte BE `[u32(code) || u32(len) || RLP]` message stream)

#![forbid(unsafe_code)]

use std::cmp::Reverse;
use std::collections::hash_map::RandomState;
use std::collections::HashMap;
use std::fmt;
use std::io;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::time::{Duration, Instant};

use sha2::{Digest as _, Sha256};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use zenon_common::crypto::fill_random_bytes;
use zenon_common::protowire::{
    decode_bytes, decode_string, decode_tag, decode_varint, encode_bytes_field,
    encode_bytes_field_always, encode_i64_field, encode_string_field, encode_u64_field,
    skip_field_iterative, ProtoError, WireType,
};
use zenon_common::rand::WyRand;

use super::multistream::{encode_uvarint, read_uvarint, MultistreamError};
use super::noise::{ModernPeerId, ModernPublicKey};
use crate::discover::node::normalize_ip;

/// libp2p Identify protocol ID.
pub const IDENTIFY_PROTOCOL_ID: &str = "/ipfs/id/1.0.0";

/// libp2p Identify push protocol ID: the remote sends an Identify message unasked when its
/// protocols or addresses change.
pub const IDENTIFY_PUSH_PROTOCOL_ID: &str = "/ipfs/id/push/1.0.0";

/// Default Zenon P2P-A `agentVersion` string.
pub const ZENON_P2P_A_AGENT_VERSION: &str = "zenon-rs/p2p-a";

/// libp2p Ping protocol ID.
pub const PING_PROTOCOL_ID: &str = "/ipfs/ping/1.0.0";

/// Zenon Kademlia DHT protocol ID.
pub const KAD_PROTOCOL_ID: &str = "/znn/kad/1.0.0";

/// Zenon `/znn/eth/1` subprotocol stream ID.
pub const ETH_PROTOCOL_ID: &str = "/znn/eth/1";

/// Marker protocol, never spoken: a peer that lists it in Identify resolves simultaneous dials by
/// node id (`TieBreakProtocolID`).
pub const TIE_BREAK_PROTOCOL_ID: &str = "/znn/eth/1/tiebreak";

/// Maximum Kademlia protobuf message length (256 KiB).
const MAX_PROTO_FRAME_LEN: usize = 256 * 1024;

/// Maximum Identify protobuf message length (go-libp2p `signedIDSize`).
const MAX_IDENTIFY_FRAME_LEN: usize = 8 * 1024;

/// Maximum `/znn/eth/1` RLP message payload length (10 MiB, matching `stream_rw.rs`).
pub const MAX_ETH_MESSAGE_SIZE: u32 = 10 * 1024 * 1024;

/// Initial progressive read buffer for `/znn/eth/1` payloads (64 KiB, matching `stream_rw.rs`).
const ETH_INITIAL_PAYLOAD_BUFFER: usize = 64 * 1024;

/// Closest peers a Kademlia `FIND_NODE` response and a lookup hold, and how many peers of each
/// distance [`KadRoutingTable`] does (go-zenon-v1 `DHTBucketSize`).
pub const KAD_K_VALUE: usize = 16;

/// Closer peers accepted from one response. go-libp2p-kad-dht takes `2 × bucketSize` and sends up
/// to one more than its bucket size, which is 20 on go-zenon nodes.
pub const MAX_KAD_CLOSER_PEERS: usize = 2 * KAD_K_VALUE;

/// Maximum multiaddrs retained per peer in Kademlia protobuf decode, routing table, and
/// Identify listen-address storage (bounds memory and outbound dial fan-out from hostile peers).
pub const MAX_KAD_ADDRS_PER_PEER: usize = 16;

/// Maximum encoded byte length of a single multiaddr retained from Identify or Kademlia wire
/// messages (guarantees a `KAD_K_VALUE × MAX_KAD_ADDRS_PER_PEER` `FIND_NODE` response fits well
/// inside `MAX_PROTO_FRAME_LEN` = 256 KiB).
pub const MAX_MULTIADDR_BYTES: usize = 512;

/// Maximum protocol strings retained from an `/ipfs/id/1.0.0` Identify payload.
pub const MAX_IDENTIFY_PROTOCOLS: usize = 64;

/// Kademlia `MessageType::FIND_NODE` enum value (`dht.pb.Message.MessageType`).
pub const KAD_MSG_FIND_NODE: u64 = 4;

/// Kademlia `MessageType::PING` enum value (`dht.pb.Message.MessageType`).
pub const KAD_MSG_PING: u64 = 5;

/// Fields of a Kademlia message that name peers (`closerPeers`, `providerPeers`).
const KAD_CLOSER_PEERS: u32 = 8;
const KAD_PROVIDER_PEERS: u32 = 9;

/// Kademlia `ConnectionType` enum values.
pub const KAD_CONN_NOT_CONNECTED: u64 = 0;
pub const KAD_CONN_CONNECTED: u64 = 1;
pub const KAD_CONN_CAN_CONNECT: u64 = 2;

/// Error returned by P2P-A application protocol handlers/clients.
#[derive(Debug)]
pub enum ProtocolError {
    Io(io::Error),
    Multistream(MultistreamError),
    Protobuf(String),
    MessageTooLarge(usize),
    PingMismatch,
    Rng(String),
}

impl fmt::Display for ProtocolError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(e) => write!(f, "protocol io error: {e}"),
            Self::Multistream(e) => write!(f, "protocol multistream error: {e}"),
            Self::Protobuf(e) => write!(f, "protocol protobuf error: {e}"),
            Self::MessageTooLarge(n) => write!(f, "protocol message too large: {n} bytes"),
            Self::PingMismatch => f.write_str("ping echo payload mismatch"),
            Self::Rng(e) => write!(f, "rng error: {e}"),
        }
    }
}

impl std::error::Error for ProtocolError {}

impl From<io::Error> for ProtocolError {
    fn from(err: io::Error) -> Self {
        Self::Io(err)
    }
}

impl From<tokio::time::error::Elapsed> for ProtocolError {
    fn from(err: tokio::time::error::Elapsed) -> Self {
        Self::Io(err.into())
    }
}

impl From<MultistreamError> for ProtocolError {
    fn from(err: MultistreamError) -> Self {
        Self::Multistream(err)
    }
}

// ---------------------------------------------------------------------------
// Binary Multiaddr Helpers (`/ip4/<4B>/tcp/<2B>` and `/ip6/<16B>/tcp/<2B>`)
// ---------------------------------------------------------------------------

/// Encodes a TCP [`SocketAddr`] into binary libp2p multiaddr bytes, an IPv4-mapped one as `/ip4`
/// (`manet.FromNetAddr`).
#[must_use]
pub fn encode_tcp_multiaddr(addr: SocketAddr) -> Vec<u8> {
    let port_be = addr.port().to_be_bytes();
    match normalize_ip(addr.ip()) {
        IpAddr::V4(v4) => {
            let mut out = Vec::with_capacity(8);
            out.push(0x04); // /ip4
            out.extend_from_slice(&v4.octets());
            out.push(0x06); // /tcp
            out.extend_from_slice(&port_be);
            out
        }
        IpAddr::V6(v6) => {
            let mut out = Vec::with_capacity(20);
            out.push(0x29); // /ip6 (41)
            out.extend_from_slice(&v6.octets());
            out.push(0x06); // /tcp
            out.extend_from_slice(&port_be);
            out
        }
    }
}

/// Decodes a binary libp2p `/ip4/.../tcp/...` or `/ip6/.../tcp/...` multiaddr (ignoring any
/// trailing `/p2p/...` suffix if present).
#[must_use]
pub fn decode_tcp_multiaddr(bytes: &[u8]) -> Option<SocketAddr> {
    if bytes.len() >= 8 && bytes[0] == 0x04 && bytes[5] == 0x06 {
        let ip = Ipv4Addr::new(bytes[1], bytes[2], bytes[3], bytes[4]);
        let port = u16::from_be_bytes([bytes[6], bytes[7]]);
        return Some(SocketAddr::new(IpAddr::V4(ip), port));
    }
    if bytes.len() >= 20 && bytes[0] == 0x29 && bytes[17] == 0x06 {
        let mut octets = [0u8; 16];
        octets.copy_from_slice(&bytes[1..17]);
        let ip = Ipv6Addr::from(octets);
        let port = u16::from_be_bytes([bytes[18], bytes[19]]);
        return Some(SocketAddr::new(IpAddr::V6(ip), port));
    }
    None
}

async fn write_varint_framed<W: AsyncWrite + Unpin>(
    writer: &mut W,
    payload: &[u8],
) -> Result<(), ProtocolError> {
    let mut frame = Vec::with_capacity(10 + payload.len());
    encode_uvarint(payload.len() as u64, &mut frame);
    frame.extend_from_slice(payload);
    writer.write_all(&frame).await?;
    writer.flush().await?;
    Ok(())
}

async fn read_varint_framed<R: AsyncRead + Unpin>(
    reader: &mut R,
    max_len: usize,
) -> Result<Vec<u8>, ProtocolError> {
    let len = read_uvarint(reader, max_len as u64).await? as usize;
    let mut buf = vec![0u8; len];
    if len > 0 {
        reader.read_exact(&mut buf).await?;
    }
    Ok(buf)
}

// ---------------------------------------------------------------------------
// `/ipfs/id/1.0.0` (Identify)
// ---------------------------------------------------------------------------

/// Decoded `/ipfs/id/1.0.0` Identify payload.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct IdentifyInfo {
    pub protocol_version: String,
    pub agent_version: String,
    pub public_key_pb: Vec<u8>,
    pub listen_addrs: Vec<Vec<u8>>,
    pub observed_addr: Vec<u8>,
    pub protocols: Vec<String>,
}

impl IdentifyInfo {
    /// Decodes the embedded `public_key_pb` into a [`ModernPublicKey`], if present.
    pub fn decode_public_key(&self) -> Result<ModernPublicKey, ProtocolError> {
        ModernPublicKey::decode_protobuf(&self.public_key_pb)
            .map_err(|e| ProtocolError::Protobuf(e.to_string()))
    }

    /// Encodes this Identify message into libp2p `identify.pb.Identify` protobuf bytes.
    #[must_use]
    pub fn encode_protobuf(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(256);
        if !self.public_key_pb.is_empty() {
            encode_bytes_field(1, &self.public_key_pb, &mut out);
        }
        for addr in &self.listen_addrs {
            encode_bytes_field(2, addr, &mut out);
        }
        for proto in &self.protocols {
            encode_string_field(3, proto, &mut out);
        }
        if !self.observed_addr.is_empty() {
            encode_bytes_field(4, &self.observed_addr, &mut out);
        }
        // go-libp2p writes both version fields even when they are empty.
        encode_bytes_field_always(5, self.protocol_version.as_bytes(), &mut out);
        encode_bytes_field_always(6, self.agent_version.as_bytes(), &mut out);
        out
    }

    /// Decodes libp2p `identify.pb.Identify` protobuf bytes.
    pub fn decode_protobuf(mut input: &[u8]) -> Result<Self, ProtocolError> {
        let mut info = Self::default();
        while !input.is_empty() {
            let (field_num, wire_type) =
                decode_tag(&mut input).map_err(|e| ProtocolError::Protobuf(e.to_string()))?;
            match (field_num, wire_type) {
                (1, WireType::Bytes) => {
                    info.public_key_pb = decode_bytes(&mut input)
                        .map_err(|e| ProtocolError::Protobuf(e.to_string()))?
                        .to_vec();
                }
                (2, WireType::Bytes) => {
                    let raw = decode_bytes(&mut input)
                        .map_err(|e| ProtocolError::Protobuf(e.to_string()))?;
                    if info.listen_addrs.len() < MAX_KAD_ADDRS_PER_PEER
                        && raw.len() <= MAX_MULTIADDR_BYTES
                    {
                        info.listen_addrs.push(raw.to_vec());
                    }
                }
                (3, WireType::Bytes) => {
                    let proto = decode_string(&mut input)
                        .map_err(|e| ProtocolError::Protobuf(e.to_string()))?;
                    if info.protocols.len() < MAX_IDENTIFY_PROTOCOLS {
                        info.protocols.push(proto.to_owned());
                    }
                }
                (4, WireType::Bytes) => {
                    info.observed_addr = decode_bytes(&mut input)
                        .map_err(|e| ProtocolError::Protobuf(e.to_string()))?
                        .to_vec();
                }
                (5, WireType::Bytes) => {
                    info.protocol_version = decode_string(&mut input)
                        .map_err(|e| ProtocolError::Protobuf(e.to_string()))?
                        .to_owned();
                }
                (6, WireType::Bytes) => {
                    info.agent_version = decode_string(&mut input)
                        .map_err(|e| ProtocolError::Protobuf(e.to_string()))?
                        .to_owned();
                }
                _ => {
                    skip_field_iterative(wire_type, field_num, &mut input)
                        .map_err(|e| ProtocolError::Protobuf(e.to_string()))?;
                }
            }
        }
        Ok(info)
    }
}

/// Serves an inbound `/ipfs/id/1.0.0` request by writing the varint-framed Identify protobuf.
pub async fn serve_identify<S: AsyncRead + AsyncWrite + Unpin>(
    stream: &mut S,
    info: &IdentifyInfo,
) -> Result<(), ProtocolError> {
    let pb = info.encode_protobuf();
    write_varint_framed(stream, &pb).await?;
    stream.shutdown().await?;
    Ok(())
}

/// Requests `/ipfs/id/1.0.0` from a remote peer on an already-negotiated substream.
pub async fn request_identify<S: AsyncRead + AsyncWrite + Unpin>(
    stream: &mut S,
) -> Result<IdentifyInfo, ProtocolError> {
    stream.shutdown().await?;
    read_identify(stream).await
}

/// Reads one Identify message: the answer to a request, or what the remote pushes. go-libp2p may
/// send a large signed peer record in a second message, which is not used here.
pub async fn read_identify<S: AsyncRead + Unpin>(
    stream: &mut S,
) -> Result<IdentifyInfo, ProtocolError> {
    let pb = read_varint_framed(stream, MAX_IDENTIFY_FRAME_LEN).await?;
    IdentifyInfo::decode_protobuf(&pb)
}

// ---------------------------------------------------------------------------
// `/ipfs/ping/1.0.0` (Ping)
// ---------------------------------------------------------------------------

/// Serves inbound `/ipfs/ping/1.0.0` echoes until the remote closes the substream, for at most
/// `each` per ping and `total` for all of them.
pub async fn serve_ping<S: AsyncRead + AsyncWrite + Unpin>(
    stream: &mut S,
    each: Duration,
    total: Duration,
) -> Result<(), ProtocolError> {
    let end = tokio::time::Instant::now() + total;
    let mut buf = [0u8; 32];
    loop {
        let deadline = end.min(tokio::time::Instant::now() + each);
        let echo = async {
            stream.read_exact(&mut buf).await?;
            stream.write_all(&buf).await?;
            stream.flush().await
        };
        match tokio::time::timeout_at(deadline, echo).await? {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => return Ok(()),
            Err(e) => return Err(ProtocolError::Io(e)),
        }
    }
}

/// Executes a single 32-byte `/ipfs/ping/1.0.0` round-trip and returns measured RTT.
pub async fn request_ping<S: AsyncRead + AsyncWrite + Unpin>(
    stream: &mut S,
) -> Result<Duration, ProtocolError> {
    let mut challenge = [0u8; 32];
    fill_random_bytes(&mut challenge).map_err(|e| ProtocolError::Rng(e.to_string()))?;
    let started = Instant::now();
    stream.write_all(&challenge).await?;
    stream.flush().await?;
    let mut reply = [0u8; 32];
    stream.read_exact(&mut reply).await?;
    if reply != challenge {
        return Err(ProtocolError::PingMismatch);
    }
    Ok(started.elapsed())
}

// ---------------------------------------------------------------------------
// `/znn/kad/1.0.0` (Kademlia FIND_NODE + C6 RandomState Routing Table)
// ---------------------------------------------------------------------------

/// Peer entry carried in Kademlia `FIND_NODE` responses (`dht.pb.Message.Peer`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KadPeer {
    pub peer_id: ModernPeerId,
    pub addrs: Vec<Vec<u8>>,
    pub connection: u64,
}

impl KadPeer {
    fn encode_protobuf(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(64);
        encode_bytes_field(1, self.peer_id.as_bytes(), &mut out);
        for addr in &self.addrs {
            encode_bytes_field(2, addr, &mut out);
        }
        if self.connection != 0 {
            encode_u64_field(3, self.connection, &mut out);
        }
        out
    }

    /// Decodes a peer, or `None` if its id is no good. Also counts its addresses, including those
    /// that are left out.
    fn decode_protobuf(mut input: &[u8]) -> Result<(Option<Self>, usize), ProtocolError> {
        let mut id = Vec::new();
        let mut addrs = Vec::new();
        let mut addr_count = 0;
        let mut connection = 0u64;
        while !input.is_empty() {
            let (field_num, wire_type) =
                decode_tag(&mut input).map_err(|e| ProtocolError::Protobuf(e.to_string()))?;
            match (field_num, wire_type) {
                (1, WireType::Bytes) => {
                    id = decode_bytes(&mut input)
                        .map_err(|e| ProtocolError::Protobuf(e.to_string()))?
                        .to_vec();
                }
                (2, WireType::Bytes) => {
                    let raw = decode_bytes(&mut input)
                        .map_err(|e| ProtocolError::Protobuf(e.to_string()))?;
                    addr_count += 1;
                    if addrs.len() < MAX_KAD_ADDRS_PER_PEER && raw.len() <= MAX_MULTIADDR_BYTES {
                        addrs.push(raw.to_vec());
                    }
                }
                (3, WireType::Varint) => {
                    connection = decode_varint(&mut input)
                        .map_err(|e| ProtocolError::Protobuf(e.to_string()))?;
                }
                _ => {
                    skip_field_iterative(wire_type, field_num, &mut input)
                        .map_err(|e| ProtocolError::Protobuf(e.to_string()))?;
                }
            }
        }
        let peer = ModernPeerId::from_bytes(id).ok().map(|peer_id| Self {
            peer_id,
            addrs,
            connection,
        });
        Ok((peer, addr_count))
    }
}

/// A stored value (`record.pb.Record`). We keep none; it only goes back with the answer to a `PING`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct KadRecord {
    key: Vec<u8>,
    value: Vec<u8>,
    time_received: String,
    unknown: Vec<u8>,
}

impl KadRecord {
    fn encode_protobuf(&self) -> Vec<u8> {
        let mut out = Vec::new();
        encode_bytes_field(1, &self.key, &mut out);
        encode_bytes_field(2, &self.value, &mut out);
        encode_string_field(5, &self.time_received, &mut out);
        out.extend_from_slice(&self.unknown);
        out
    }

    /// Takes in one occurrence of the field; the later ones override what they name.
    fn merge_protobuf(&mut self, mut input: &[u8]) -> Result<(), ProtoError> {
        while !input.is_empty() {
            let field = input;
            match decode_tag(&mut input)? {
                (1, WireType::Bytes) => self.key = decode_bytes(&mut input)?.to_vec(),
                (2, WireType::Bytes) => self.value = decode_bytes(&mut input)?.to_vec(),
                (5, WireType::Bytes) => self.time_received = decode_string(&mut input)?.to_owned(),
                (number, wire_type) => {
                    skip_field_iterative(wire_type, number, &mut input)?;
                    let read = field.len() - input.len();
                    self.unknown.extend_from_slice(&field[..read]);
                }
            }
        }
        Ok(())
    }
}

/// The least a real peer entry and a real address take up. go-libp2p-kad-dht refuses a message
/// that names more of them than it has room for.
const MIN_KAD_PEER_BYTES: usize = 38;
const MIN_KAD_ADDR_BYTES: usize = 4;

/// Kademlia RPC message (`dht.pb.Message`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct KadMessage {
    pub msg_type: u64,
    pub key: Vec<u8>,
    pub record: Option<KadRecord>,
    pub closer_peers: Vec<KadPeer>,
    /// The Coral cluster of the message plus one. Nothing uses it, but every message has it.
    pub cluster_level_raw: i32,
    /// Fields we do not know, as they came.
    pub unknown: Vec<u8>,
}

impl KadMessage {
    /// Encodes a Kademlia RPC message to protobuf bytes.
    #[must_use]
    pub fn encode_protobuf(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(64 + self.closer_peers.len() * 64);
        if self.msg_type != 0 {
            encode_u64_field(1, self.msg_type, &mut out);
        }
        if !self.key.is_empty() {
            encode_bytes_field(2, &self.key, &mut out);
        }
        if let Some(record) = &self.record {
            encode_bytes_field_always(3, &record.encode_protobuf(), &mut out);
        }
        for peer in &self.closer_peers {
            let sub = peer.encode_protobuf();
            encode_bytes_field(8, &sub, &mut out);
        }
        encode_i64_field(10, i64::from(self.cluster_level_raw), &mut out);
        out.extend_from_slice(&self.unknown);
        out
    }

    /// Decodes a Kademlia RPC message from protobuf bytes.
    pub fn decode_protobuf(mut input: &[u8]) -> Result<Self, ProtocolError> {
        let invalid = |e: ProtoError| ProtocolError::Protobuf(e.to_string());
        let mut msg = Self::default();
        let mut room = input.len();
        while !input.is_empty() {
            let field = input;
            let (field_num, wire_type) = decode_tag(&mut input).map_err(invalid)?;
            match (field_num, wire_type) {
                (1, WireType::Varint) => {
                    // An enum is an `int32`, whatever its length.
                    let msg_type = decode_varint(&mut input).map_err(invalid)? as i32;
                    msg.msg_type = i64::from(msg_type) as u64;
                }
                (2, WireType::Bytes) => {
                    msg.key = decode_bytes(&mut input).map_err(invalid)?.to_vec();
                }
                (3, WireType::Bytes) => {
                    let sub = decode_bytes(&mut input).map_err(invalid)?;
                    let record = msg.record.get_or_insert_default();
                    record.merge_protobuf(sub).map_err(invalid)?;
                }
                (KAD_CLOSER_PEERS | KAD_PROVIDER_PEERS, WireType::Bytes) => {
                    let sub = decode_bytes(&mut input).map_err(invalid)?;
                    let (peer, addrs) = KadPeer::decode_protobuf(sub)?;
                    room = room
                        .checked_sub(MIN_KAD_PEER_BYTES + addrs * MIN_KAD_ADDR_BYTES)
                        .ok_or_else(|| ProtocolError::Protobuf("too many kad peers".into()))?;
                    let closer = field_num == KAD_CLOSER_PEERS;
                    if closer && msg.closer_peers.len() < MAX_KAD_CLOSER_PEERS {
                        msg.closer_peers.extend(peer);
                    }
                }
                (10, WireType::Varint) => {
                    msg.cluster_level_raw = decode_varint(&mut input).map_err(invalid)? as i32;
                }
                _ => {
                    skip_field_iterative(wire_type, field_num, &mut input).map_err(invalid)?;
                    let read = field.len() - input.len();
                    msg.unknown.extend_from_slice(&field[..read]);
                }
            }
        }
        Ok(msg)
    }

    /// What goes back for this request (`handleFindPeer`, `handlePing`): the peers `lookup` finds
    /// closest to its key, or for a `PING` everything in it but its peers.
    fn answer(
        self,
        lookup: impl FnOnce(&[u8], usize) -> Vec<KadPeer>,
    ) -> Result<Self, ProtocolError> {
        match self.msg_type {
            KAD_MSG_FIND_NODE if !self.key.is_empty() => {
                // `GetClusterLevel` takes one off and is never negative; `SetClusterLevel` adds it
                // again.
                let level = self.cluster_level_raw.wrapping_sub(1).max(0);
                Ok(Self {
                    msg_type: self.msg_type,
                    closer_peers: lookup(&self.key, KAD_K_VALUE),
                    cluster_level_raw: level.wrapping_add(1),
                    ..Self::default()
                })
            }
            KAD_MSG_PING => Ok(Self {
                closer_peers: Vec::new(),
                ..self
            }),
            _ => Err(ProtocolError::Protobuf("unsupported request".to_owned())),
        }
    }
}

/// XOR distance between the SHA-256 images of two Kademlia keys.
pub(super) fn kad_distance(a: &[u8], b: &[u8]) -> [u8; 32] {
    distance_to(Sha256::digest(a).into(), b)
}

fn distance_to(mut image: [u8; 32], key: &[u8]) -> [u8; 32] {
    let other = Sha256::digest(key);
    image.iter_mut().zip(&other).for_each(|(a, b)| *a ^= b);
    image
}

/// How many leading bits the SHA-256 images of two keys have in common (`CommonPrefixLen`).
fn common_bits(image: [u8; 32], key: &[u8]) -> usize {
    let distance = distance_to(image, key);
    let zeros = distance.iter().take_while(|byte| **byte == 0).count();
    let rest = distance.get(zeros).map_or(0, |byte| byte.leading_zeros());
    8 * zeros + rest as usize
}

/// A random key with just so many leading `bits` in common with that of `peer_id`, or none if it is
/// `stopped` before it has one. It tries `2^(bits + 1)` keys on average. go-libp2p-kbucket has a list
/// of such keys, one for each 16 leading bits (`GenRandPeerID`, `keyPrefixMap`).
pub(super) fn random_kad_key(
    peer_id: &ModernPeerId,
    bits: usize,
    stopped: impl Fn() -> bool,
) -> Option<[u8; 34]> {
    let image = Sha256::digest(peer_id.as_bytes()).into();
    let first = WyRand::from_entropy().next_u64() as u32;
    // A sha2-256 multihash, like the id of a peer with a long key.
    let mut key = [0; 34];
    key[..2].copy_from_slice(&[0x12, 0x20]);
    for tries in 0..=u32::MAX {
        if tries % 1024 == 0 && stopped() {
            break;
        }
        key[2..6].copy_from_slice(&first.wrapping_add(tries).to_be_bytes());
        if common_bits(image, &key) == bits {
            return Some(key);
        }
    }
    None
}

/// How long after the second refresh the first peers in the routing table still make way for others
/// (go-libp2p-kad-dht `rtFreezeTimeout`).
const KAD_FREEZE: Duration = Duration::from_secs(60);

/// How long a lookup for peers at some distance from us does (`RoutingTable.RefreshInterval`).
const KAD_REFRESH_INTERVAL: Duration = Duration::from_secs(10 * 60);

/// Refreshes go no closer to us than to keys with so many leading bits in common with ours
/// (go-libp2p-kbucket `maxCplForRefresh`).
const MAX_LOOKED_UP_BITS: usize = 15;

/// The DHT servers that have answered us, and before that the ones from the configuration. Where they
/// are is in the [`AddrBook`](super::addr_book::AddrBook), as go-libp2p-kad-dht has it in the
/// Peerstore.
///
/// It holds [`KAD_K_VALUE`] peers for each number of leading bits that their keys and ours have in
/// common. Those that come before the first refresh make way for later ones until shortly after the
/// second, so that who is there first does not decide on everything. From then on nobody makes way,
/// so that strangers cannot push out those we know (go-libp2p-kbucket `TryAddPeer`). A peer leaves
/// when it does not answer.
#[derive(Debug)]
pub struct KadRoutingTable {
    local: ModernPeerId,
    /// The SHA-256 image of `local`.
    image: [u8; 32],
    /// SipHash with `RandomState` keeps chosen ids from colliding (C6).
    peers: HashMap<ModernPeerId, KadServer, RandomState>,
    /// How many peers have come in so far.
    came: u64,
    /// Whether nothing has been refreshed since the table was empty (`isBootsrapping`).
    bootstrapping: bool,
    /// How many refreshes there have been since then (`bootstrapCount`).
    refreshes: u32,
    /// From when on nobody makes way for others.
    frozen: Option<Instant>,
    /// When there was the last lookup for a key with so many leading bits in common with ours
    /// (`cplRefreshedAt`).
    looked_up: [Option<Instant>; MAX_LOOKED_UP_BITS + 1],
}

#[derive(Debug)]
struct KadServer {
    /// How many leading bits its key and ours have in common.
    common_bits: usize,
    /// The lower, the longer it has been in the table.
    number: u64,
    /// When it last answered us. One from the configuration may not have done so yet.
    answered: Option<Instant>,
    /// Whether it came before the first refresh.
    replaceable: bool,
}

impl KadRoutingTable {
    /// Creates the empty routing table of `local`.
    #[must_use]
    pub fn new(local: ModernPeerId) -> Self {
        Self {
            image: Sha256::digest(local.as_bytes()).into(),
            local,
            peers: HashMap::default(),
            came: 0,
            bootstrapping: false,
            refreshes: 0,
            frozen: None,
            looked_up: [None; MAX_LOOKED_UP_BITS + 1],
        }
    }

    /// How many leading bits the keys of a peer and ours have in common.
    fn common_bits(&self, peer_id: &ModernPeerId) -> usize {
        common_bits(self.image, peer_id.as_bytes())
    }

    /// The peers whose places a peer with so many `common_bits` might take.
    fn alike(&self, common_bits: usize) -> impl Iterator<Item = (&ModernPeerId, &KadServer)> {
        let peers = self.peers.iter();
        peers.filter(move |(_, peer)| peer.common_bits == common_bits)
    }

    /// Whether `peer` makes way for one that answers.
    fn makes_way(&self, peer: &KadServer, now: Instant) -> bool {
        let frozen = self.frozen.is_some_and(|at| now >= at);
        peer.answered.is_none() || (peer.replaceable && !frozen)
    }

    fn put(&mut self, peer_id: &ModernPeerId, common_bits: usize, answered: Option<Instant>) {
        self.came += 1;
        let peer = KadServer {
            common_bits,
            number: self.came,
            answered,
            replaceable: self.bootstrapping,
        };
        self.peers.insert(peer_id.clone(), peer);
    }

    /// Takes in a peer from the configuration, which has not answered yet, unless there are enough
    /// like it.
    pub fn insert(&mut self, peer_id: &ModernPeerId) {
        if *peer_id == self.local || self.peers.contains_key(peer_id) {
            return;
        }
        let common_bits = self.common_bits(peer_id);
        if self.alike(common_bits).count() < KAD_K_VALUE {
            self.put(peer_id, common_bits, None);
        }
    }

    /// Whether a peer that is not in the table could get in (`UsefulNewPeer`).
    pub(super) fn has_use_for(&self, peer_id: &ModernPeerId, now: Instant) -> bool {
        if *peer_id == self.local {
            return false;
        }
        if let Some(peer) = self.peers.get(peer_id) {
            return peer.answered.is_none();
        }
        let common_bits = self.common_bits(peer_id);
        self.alike(common_bits).count() < KAD_K_VALUE
            || self
                .alike(common_bits)
                .any(|(_, peer)| self.makes_way(peer, now))
    }

    /// Notes that a peer has answered us, which makes it a DHT server, and takes it in if there is a
    /// place for it. Says whether it is new (`validPeerFound`, `TryAddPeer`).
    pub(super) fn answered(&mut self, peer_id: &ModernPeerId, now: Instant) -> bool {
        if *peer_id == self.local {
            return false;
        }
        if self.met() == 0 {
            self.bootstrapping = true;
            self.refreshes = 0;
            self.frozen = None;
        }
        if let Some(peer) = self.peers.get_mut(peer_id) {
            let new = peer.answered.replace(now).is_none();
            if new {
                peer.replaceable = self.bootstrapping;
            }
            return new;
        }
        let common_bits = self.common_bits(peer_id);
        if self.alike(common_bits).count() >= KAD_K_VALUE {
            let alike = self.alike(common_bits);
            let leaving = alike.filter(|(_, peer)| self.makes_way(peer, now));
            let Some((oldest, _)) = leaving.min_by_key(|(_, peer)| peer.number) else {
                return false;
            };
            let oldest = oldest.clone();
            self.peers.remove(&oldest);
        }
        self.put(peer_id, common_bits, Some(now));
        true
    }

    /// Notes that a refresh is over, and says whether another one should follow at once, because it was
    /// the first since the table was empty.
    pub(super) fn refreshed(&mut self, now: Instant) -> bool {
        self.refreshes = self.refreshes.saturating_add(1);
        if self.refreshes == 2 {
            self.frozen = Some(now + KAD_FREEZE);
        }
        std::mem::take(&mut self.bootstrapping)
    }

    /// Notes that there has been a lookup for `key` (`ResetCplRefreshedAtForID`).
    pub(super) fn looked_up(&mut self, key: &[u8], now: Instant) {
        let bits = common_bits(self.image, key);
        if let Some(at) = self.looked_up.get_mut(bits) {
            *at = Some(now);
        }
    }

    /// Notes that there has been a lookup at each distance.
    #[cfg(test)]
    pub(super) fn looked_up_everywhere(&mut self, now: Instant) {
        self.looked_up.fill(Some(now));
    }

    /// Whether it is time to look for a key with so many leading `bits` in common with ours
    /// (`refreshCplIfEligible`).
    pub(super) fn is_lookup_due(&self, bits: usize, now: Instant) -> bool {
        let last = self.looked_up.get(bits);
        let long_ago = |at| now.saturating_duration_since(at) > KAD_REFRESH_INTERVAL;
        last.is_some_and(|last| last.is_none_or(long_ago))
    }

    /// The most leading bits that lookups for others should have in common with ours
    /// (`GetTrackedCplsForRefresh`).
    pub(super) fn most_bits_to_look_for(&self) -> usize {
        let bits = self.peers.values().map(|peer| peer.common_bits);
        bits.max().unwrap_or(0).min(MAX_LOOKED_UP_BITS)
    }

    /// Whether there is a peer with just so many leading `bits` in common with us (`NPeersForCpl`).
    pub(super) fn has_peers_with(&self, bits: usize) -> bool {
        self.alike(bits).next().is_some()
    }

    /// How many of the peers have answered us. go-libp2p-kad-dht has no others.
    pub(super) fn met(&self) -> usize {
        let answered = |peer: &&KadServer| peer.answered.is_some();
        self.peers.values().filter(answered).count()
    }

    /// The peers that have not answered us for longer than `silence`.
    pub(super) fn silent(&self, silence: Duration, now: Instant) -> Vec<ModernPeerId> {
        let silent = self.peers.iter().filter(|(_, peer)| {
            let answered = peer.answered;
            answered.is_none_or(|at| now.saturating_duration_since(at) > silence)
        });
        silent.map(|(peer_id, _)| peer_id.clone()).collect()
    }

    /// Removes a peer from the routing table and says whether it was in it.
    pub fn remove(&mut self, peer_id: &ModernPeerId) -> bool {
        self.peers.remove(peer_id).is_some()
    }

    /// The peers in the routing table.
    pub fn peers(&self) -> impl Iterator<Item = &ModernPeerId> {
        self.peers.keys()
    }

    /// The peers in the order of the buckets that go-libp2p-kbucket has them in, and in each of them
    /// the newest first (`ListPeers`). Its last bucket has all that are closer than those in the others,
    /// as long as they fit into it.
    pub(super) fn by_bucket(&self) -> Vec<ModernPeerId> {
        let closer = |than: usize| {
            let peers = self.peers.values();
            peers.filter(move |peer| peer.common_bits >= than).count()
        };
        let mut last = 0;
        while closer(last) > KAD_K_VALUE {
            last += 1;
        }
        let mut peers: Vec<(&ModernPeerId, &KadServer)> = self.peers.iter().collect();
        peers.sort_by_key(|(_, peer)| (peer.common_bits.min(last), Reverse(peer.number)));
        peers.into_iter().map(|(id, _)| id.clone()).collect()
    }

    /// Returns the number of peers currently stored in the routing table.
    #[must_use]
    pub fn len(&self) -> usize {
        self.peers.len()
    }

    /// Returns `true` if no peers are stored.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.peers.is_empty()
    }

    /// Returns up to `limit` peers closest to `target_key` under libp2p's Kademlia metric, the XOR
    /// of SHA-256 hashes.
    #[must_use]
    pub fn closest_peers(&self, target_key: &[u8], limit: usize) -> Vec<ModernPeerId> {
        // A peer that asks chooses the key, which may be as long as a message.
        let target: [u8; 32] = Sha256::digest(target_key).into();
        let mut ranked: Vec<&ModernPeerId> = self.peers.keys().collect();
        ranked.sort_by_cached_key(|peer| distance_to(target, peer.as_bytes()));
        ranked.into_iter().take(limit).cloned().collect()
    }
}

/// Sends a `/znn/kad/1.0.0` `FIND_NODE` query for `target_key` and returns the peer's closer peers.
pub async fn request_find_node<S: AsyncRead + AsyncWrite + Unpin>(
    stream: &mut S,
    target_key: &[u8],
) -> Result<Vec<KadPeer>, ProtocolError> {
    let req = KadMessage {
        msg_type: KAD_MSG_FIND_NODE,
        key: target_key.to_vec(),
        cluster_level_raw: 1,
        ..KadMessage::default()
    };
    write_varint_framed(stream, &req.encode_protobuf()).await?;
    stream.shutdown().await?;
    let resp_pb = read_varint_framed(stream, MAX_PROTO_FRAME_LEN).await?;
    let resp = KadMessage::decode_protobuf(&resp_pb)?;
    Ok(resp.closer_peers)
}

/// Serves inbound `/znn/kad/1.0.0` `FIND_NODE` / `PING` requests using `lookup` until the remote
/// has no more. After a request there is `idle` to write the answer and to read the next one. Any
/// other request is an error, as for a go-libp2p-kad-dht that stores no values and no providers.
pub async fn serve_kad<S, F>(
    stream: &mut S,
    idle: Duration,
    mut lookup: F,
) -> Result<(), ProtocolError>
where
    S: AsyncRead + AsyncWrite + Unpin,
    F: FnMut(&[u8], usize) -> Vec<KadPeer>,
{
    let mut deadline = tokio::time::Instant::now() + idle;
    loop {
        let read = async {
            // Only between two requests is the end of the stream no error.
            let mut first = [0u8; 1];
            if stream.read(&mut first).await? == 0 {
                return Ok(None);
            }
            let mut rest = first.chain(&mut *stream);
            read_varint_framed(&mut rest, MAX_PROTO_FRAME_LEN)
                .await
                .map(Some)
        };
        let Some(req_pb) = tokio::time::timeout_at(deadline, read).await?? else {
            return Ok(());
        };
        let req = KadMessage::decode_protobuf(&req_pb)?;
        deadline = tokio::time::Instant::now() + idle;
        let answer = req.answer(&mut lookup)?.encode_protobuf();
        tokio::time::timeout_at(deadline, write_varint_framed(stream, &answer)).await??;
    }
}

// ---------------------------------------------------------------------------
// `/znn/eth/1` (Zenon `[be_u32(code) || be_u32(len) || RLP]` Stream)
// ---------------------------------------------------------------------------

/// Wire-framed `/znn/eth/1` message stream matching `crates/zenon-p2p/src/libp2p/stream_rw.rs`.
pub struct ModernEthStream<S> {
    inner: S,
}

impl<S: AsyncRead + AsyncWrite + Unpin> ModernEthStream<S> {
    /// Wraps an already-negotiated `/znn/eth/1` substream.
    pub fn new(inner: S) -> Self {
        Self { inner }
    }

    /// Writes a single `/znn/eth/1` message (`[be_u32(code) || be_u32(len) || payload]`).
    pub async fn write_msg(&mut self, code: u64, payload: &[u8]) -> Result<(), ProtocolError> {
        if payload.len() > MAX_ETH_MESSAGE_SIZE as usize {
            return Err(ProtocolError::MessageTooLarge(payload.len()));
        }
        let mut header = [0u8; 8];
        header[0..4].copy_from_slice(&(code as u32).to_be_bytes());
        header[4..8].copy_from_slice(&(payload.len() as u32).to_be_bytes());
        self.inner.write_all(&header).await?;
        if !payload.is_empty() {
            self.inner.write_all(payload).await?;
        }
        self.inner.flush().await?;
        Ok(())
    }

    /// Reads a single `/znn/eth/1` message (`(code, payload)`), rejecting sizes `> MAX_ETH_MESSAGE_SIZE`
    /// and growing the buffer progressively from `64 KiB` so spoofed headers never pre-allocate 10 MiB.
    pub async fn read_msg(&mut self) -> Result<(u64, Vec<u8>), ProtocolError> {
        let mut header = [0u8; 8];
        self.inner.read_exact(&mut header).await?;
        let code = u64::from(u32::from_be_bytes([
            header[0], header[1], header[2], header[3],
        ]));
        let size = u32::from_be_bytes([header[4], header[5], header[6], header[7]]);
        if size > MAX_ETH_MESSAGE_SIZE {
            return Err(ProtocolError::MessageTooLarge(size as usize));
        }
        let target = size as usize;
        if target == 0 {
            return Ok((code, Vec::new()));
        }
        let mut payload = vec![0u8; target.min(ETH_INITIAL_PAYLOAD_BUFFER)];
        let mut read = 0usize;
        while read < target {
            if read == payload.len() {
                let next_cap = (payload.len() * 2).min(target);
                payload.resize(next_cap, 0);
            }
            let n = self.inner.read(&mut payload[read..]).await?;
            if n == 0 {
                return Err(ProtocolError::Io(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "unexpected EOF reading /znn/eth/1 payload",
                )));
            }
            read += n;
        }
        Ok((code, payload))
    }

    /// Gracefully shuts down the underlying write half (`FIN`).
    pub async fn shutdown(&mut self) -> Result<(), ProtocolError> {
        self.inner.shutdown().await?;
        Ok(())
    }

    /// Unwraps the underlying substream.
    pub fn into_inner(self) -> S {
        self.inner
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::modern::noise::ModernIdentity;
    use std::hint::black_box;
    use std::ops::RangeInclusive;
    use zenon_common::encoding::hex::{decode_hex, encode_hex};

    /// Random keys look like those of go-libp2p-kbucket's `GenRandPeerIDWithCPL`, which has printed the
    /// ones here for `id`, and have just as many leading bits in common with it as asked for.
    #[test]
    fn random_keys_are_at_the_distance_asked_for() {
        let id = "002408011220a5fa667f354a66e689e9092fad0670644000d2ef57a97661c9bc4c0f9ae0e56c";
        let id = ModernPeerId::from_bytes(decode_hex(id).unwrap()).unwrap();
        let image = Sha256::digest(id.as_bytes()).into();
        let go = [
            0x0001_ffa0,
            0x8ef4,
            0x5341,
            0x77c6,
            0xbcfe,
            0x47e2,
            0x0001_61a5,
            0x0002_ee53,
            0xedd8,
            0x3ad5,
            0x0003_0cd5,
            0x0001_2eaa,
            0x0001_70f4,
            0xb6f7,
            0xa81a,
            0x0001_f5f1_u32,
        ];
        for (bits, number) in go.into_iter().enumerate() {
            let mut key = [0; 34];
            key[..2].copy_from_slice(&[0x12, 0x20]);
            key[2..6].copy_from_slice(&number.to_be_bytes());
            assert_eq!(common_bits(image, &key), bits);
            for _ in 0..if bits < 8 { 16 } else { 1 } {
                let ours = random_kad_key(&id, bits, || false).unwrap();
                assert_eq!(common_bits(image, &ours), bits);
                assert_eq!((&ours[..2], &ours[6..]), (&key[..2], &key[6..]));
            }
        }
        assert_eq!(random_kad_key(&id, 0, || true), None);
    }

    /// The search asks again and again whether it is stopped, not only when it begins.
    #[test]
    fn a_search_for_a_key_can_be_stopped_at_any_time() {
        let (asks, asked) = std::sync::mpsc::sync_channel(0);
        let search = std::thread::spawn(move || {
            let id = ModernIdentity::Ed25519([7; 32]).peer_id();
            // More bits than there are.
            random_kad_key(&id, 257, || asks.send(()).is_err())
        });
        for _ in 0..3 {
            let again = asked.recv_timeout(Duration::from_secs(20));
            again.expect("it asks again");
        }
        drop(asked);
        assert_eq!(search.join().unwrap(), None);
    }

    /// A lookup does for all keys at its distance from us, for 10 minutes. One for ourselves is at none.
    #[test]
    fn a_lookup_is_due_after_ten_minutes() {
        let id = ModernIdentity::Ed25519([7; 32]).peer_id();
        let mut table = KadRoutingTable::new(id.clone());
        let start = Instant::now();
        table.looked_up(id.as_bytes(), start);
        table.looked_up(&random_kad_key(&id, 3, || false).unwrap(), start);
        let due = |now| -> Vec<usize> {
            let bits = 0..20;
            bits.filter(|&bits| table.is_lookup_due(bits, now))
                .collect()
        };
        let all_but_one: Vec<usize> = (0..16).filter(|&bits| bits != 3).collect();
        assert_eq!(due(start), all_but_one);
        assert_eq!(due(start + KAD_REFRESH_INTERVAL), all_but_one);
        let later = start + KAD_REFRESH_INTERVAL + Duration::from_nanos(1);
        assert_eq!(due(later), (0..16).collect::<Vec<_>>());
    }

    #[test]
    fn tcp_multiaddr_v4_and_v6_roundtrip() {
        let a4: SocketAddr = "127.0.0.1:35995".parse().unwrap();
        let b4 = encode_tcp_multiaddr(a4);
        assert_eq!(decode_tcp_multiaddr(&b4), Some(a4));

        let a6: SocketAddr = "[::1]:35995".parse().unwrap();
        let b6 = encode_tcp_multiaddr(a6);
        assert_eq!(decode_tcp_multiaddr(&b6), Some(a6));

        // `manet.FromNetAddr` writes an IPv4-mapped address as `/ip4`.
        let mapped = encode_tcp_multiaddr("[::ffff:192.0.2.10]:35995".parse().unwrap());
        assert_eq!(encode_hex(&mapped), "04c000020a068c9b");
    }

    /// The bytes `proto.Marshal` gives for go-libp2p's `pb.Identify` with the same values. The two
    /// version fields are pointers that `createBaseIdentifyResponse` always sets.
    #[test]
    fn identify_writes_empty_version_fields() {
        let mut info = IdentifyInfo {
            protocol_version: String::new(),
            agent_version: "zenon".into(),
            public_key_pb: vec![1, 2],
            listen_addrs: vec![vec![3]],
            observed_addr: vec![4],
            protocols: vec!["/p".into()],
        };
        let want = "0a0201021201031a022f702201042a0032057a656e6f6e";
        assert_eq!(encode_hex(&info.encode_protobuf()), want);

        info = IdentifyInfo::default();
        assert_eq!(info.encode_protobuf(), [0x2a, 0x00, 0x32, 0x00]);
    }

    #[test]
    fn identify_and_kad_protobuf_roundtrip() {
        let id = ModernIdentity::generate_secp256k1().unwrap();
        let addr = encode_tcp_multiaddr("127.0.0.1:12345".parse().unwrap());
        let info = IdentifyInfo {
            protocol_version: String::new(),
            agent_version: ZENON_P2P_A_AGENT_VERSION.into(),
            public_key_pb: id.public_key().encode_protobuf(),
            listen_addrs: vec![addr.clone()],
            observed_addr: addr.clone(),
            protocols: vec![
                IDENTIFY_PROTOCOL_ID.into(),
                PING_PROTOCOL_ID.into(),
                KAD_PROTOCOL_ID.into(),
                ETH_PROTOCOL_ID.into(),
            ],
        };
        let encoded = info.encode_protobuf();
        assert_eq!(IdentifyInfo::decode_protobuf(&encoded).unwrap(), info);

        let closest = vec![KadPeer {
            peer_id: id.peer_id(),
            addrs: vec![addr],
            connection: KAD_CONN_CONNECTED,
        }];
        let msg = KadMessage {
            msg_type: KAD_MSG_FIND_NODE,
            key: id.peer_id().into_bytes(),
            closer_peers: closest,
            ..KadMessage::default()
        };
        let enc_kad = msg.encode_protobuf();
        assert_eq!(KadMessage::decode_protobuf(&enc_kad).unwrap(), msg);
    }

    #[tokio::test]
    async fn eth_stream_rejects_over_10mib_and_progressive_eof() {
        // 1. Declared size > 10 MiB MUST fail immediately with ProtocolError::MessageTooLarge.
        let (mut writer, reader) = tokio::io::duplex(64);
        let mut hdr = [0u8; 8];
        hdr[0..4].copy_from_slice(&7u32.to_be_bytes());
        hdr[4..8].copy_from_slice(&(MAX_ETH_MESSAGE_SIZE + 1).to_be_bytes());
        writer.write_all(&hdr).await.unwrap();
        drop(writer);
        let mut eth = ModernEthStream::new(reader);
        assert!(matches!(
            eth.read_msg().await,
            Err(ProtocolError::MessageTooLarge(n)) if n == (MAX_ETH_MESSAGE_SIZE + 1) as usize
        ));

        // 2. Spoofed 10 MiB header followed by immediate EOF fails cleanly without allocating 10 MiB.
        let (mut writer2, reader2) = tokio::io::duplex(64);
        let mut hdr2 = [0u8; 8];
        hdr2[0..4].copy_from_slice(&7u32.to_be_bytes());
        hdr2[4..8].copy_from_slice(&MAX_ETH_MESSAGE_SIZE.to_be_bytes());
        writer2.write_all(&hdr2).await.unwrap();
        drop(writer2);
        let mut eth2 = ModernEthStream::new(reader2);
        assert!(matches!(
            eth2.read_msg().await,
            Err(ProtocolError::Io(ref e)) if e.kind() == io::ErrorKind::UnexpectedEof
        ));
    }

    #[test]
    fn kad_decode_caps_peers_and_addrs() {
        let mut peers = Vec::new();
        for i in 0..(MAX_KAD_CLOSER_PEERS + 15) {
            let mut raw_id = vec![0x12, 0x20];
            raw_id.extend_from_slice(&[i as u8; 32]);
            let peer_id = ModernPeerId::from_bytes(raw_id).unwrap();
            let addrs: Vec<Vec<u8>> = (0..(MAX_KAD_ADDRS_PER_PEER + 24))
                .map(|p| {
                    encode_tcp_multiaddr(SocketAddr::from(([127, 0, 0, 1], 10_000 + p as u16)))
                })
                .collect();
            peers.push(KadPeer {
                peer_id,
                addrs,
                connection: KAD_CONN_CAN_CONNECT,
            });
        }
        let encoded = KadMessage {
            msg_type: KAD_MSG_FIND_NODE,
            key: vec![0x12, 0x20, 0xAA],
            closer_peers: peers,
            ..KadMessage::default()
        }
        .encode_protobuf();

        let decoded = KadMessage::decode_protobuf(&encoded).unwrap();
        assert_eq!(decoded.closer_peers.len(), MAX_KAD_CLOSER_PEERS);
        for peer in &decoded.closer_peers {
            assert_eq!(peer.addrs.len(), MAX_KAD_ADDRS_PER_PEER);
        }
    }

    #[test]
    fn identify_and_kad_decode_cap_addr_bytes_and_protocol_count() {
        const {
            assert!(
                (KAD_K_VALUE + 1) * MAX_KAD_ADDRS_PER_PEER * MAX_MULTIADDR_BYTES
                    <= MAX_PROTO_FRAME_LEN,
                "worst-case FIND_NODE payload must fit inside MAX_PROTO_FRAME_LEN"
            );
        }
        let small = encode_tcp_multiaddr(SocketAddr::from(([127, 0, 0, 1], 35995)));
        let exact = vec![0x42u8; MAX_MULTIADDR_BYTES];
        let huge = vec![0x41u8; MAX_MULTIADDR_BYTES + 1];

        // 1. Identify caps listen_addrs count, accepts exact MAX_MULTIADDR_BYTES, drops > MAX_MULTIADDR_BYTES, and caps protocols.
        let mut listen_addrs = vec![huge.clone(), exact.clone()];
        for p in 0..(MAX_KAD_ADDRS_PER_PEER + 10) {
            listen_addrs.push(encode_tcp_multiaddr(SocketAddr::from((
                [127, 0, 0, 1],
                30_000 + p as u16,
            ))));
        }
        let protocols: Vec<String> = (0..(MAX_IDENTIFY_PROTOCOLS + 200))
            .map(|i| format!("/p/{i}"))
            .collect();
        let enc_id = IdentifyInfo {
            protocol_version: "/znn/id/1.0.0".into(),
            agent_version: "test".into(),
            public_key_pb: Vec::new(),
            listen_addrs,
            observed_addr: small.clone(),
            protocols,
        }
        .encode_protobuf();
        let dec_id = IdentifyInfo::decode_protobuf(&enc_id).unwrap();
        assert_eq!(dec_id.listen_addrs.len(), MAX_KAD_ADDRS_PER_PEER);
        assert_eq!(dec_id.listen_addrs[0], exact);
        assert!(dec_id
            .listen_addrs
            .iter()
            .all(|a| a.len() <= MAX_MULTIADDR_BYTES));
        assert_eq!(dec_id.protocols.len(), MAX_IDENTIFY_PROTOCOLS);

        // 2. KadPeer decode accepts exact MAX_MULTIADDR_BYTES and drops > MAX_MULTIADDR_BYTES.
        let mut raw_id = vec![0x12, 0x20];
        raw_id.extend_from_slice(&[0x77u8; 32]);
        let pid = ModernPeerId::from_bytes(raw_id).unwrap();
        let enc_kad = KadMessage {
            msg_type: KAD_MSG_FIND_NODE,
            key: vec![0x12, 0x20, 1],
            closer_peers: vec![KadPeer {
                peer_id: pid.clone(),
                addrs: vec![huge, exact.clone(), small.clone()],
                connection: KAD_CONN_CAN_CONNECT,
            }],
            ..KadMessage::default()
        }
        .encode_protobuf();
        let dec_kad = KadMessage::decode_protobuf(&enc_kad).unwrap();
        assert_eq!(dec_kad.closer_peers.len(), 1);
        assert_eq!(dec_kad.closer_peers[0].addrs, vec![exact, small]);
    }

    /// What a running go-zenon-v1 node that knows no peers answers to these requests, or `reset`.
    #[tokio::test]
    async fn kad_answers_match_go_zenon_v1() {
        for (request, answer) in [
        ("080412036b6579", "0408045001"),
        ("080412036b65795000", "0408045001"),
        ("080412036b65795001", "0408045001"),
        ("080412036b65795007", "0408045007"),
        ("080412036b657950ffffffff07", "08080450ffffffff07"),
        ("080412036b657950ffffffffffffffffff01", "0408045001"),
        ("080412036b65795080808080f8ffffffff01", "0d08045080808080f8ffffffff01"),
        ("080412036b6579508180808010", "0408045001"),
        ("8480808010", "reset"),
        ("08848080801012036b6579", "0408045001"),
        ("080412036b65797a0178500212036b6579", "0408045002"),
        ("0805", "020805"),
        ("080512036b6579", "07080512036b6579"),
        ("080512005000", "020805"),
        ("500712036b65790805", "09080512036b65795007"),
        ("080550ffffffffffffffffff01", "0d080550ffffffffffffffffff01"),
        ("0805508180808010", "0408055001"),
        ("08057a01785009780a1a00", "0b08051a0050097a0178780a"),
        ("08051a0a0a016b12036162632a00", "0c08051a080a016b1203616263"),
        ("08051a060a016b12016c1a0412026d6d", "0b08051a070a016b12026d6d"),
        ("08051a062a01617a0179", "0a08051a062a01617a0179"),
        ("08051a032a01ff", "reset"),
        ("08051a0212ff", "reset"),
        ("08054204120201014a00", "reset"),
        ("080542240a221220abababababababababababababababababababababababababababababababab", "020805"),
        ("08054a240a221220abababababababababababababababababababababababababababababababab5003", "0408055003"),
        ("0805422c0a221220abababababababababababababababababababababababababababababababab12027f0112020101", "020805"),
        ("0805422c0a221220abababababababababababababababababababababababababababababababab12027f01120201017a2800000000000000000000000000000000000000000000000000000000000000000000000000000000", "2c08057a2800000000000000000000000000000000000000000000000000000000000000000000000000000000"),
        ("080542007a2800000000000000000000000000000000000000000000000000000000000000000000000000000000", "2c08057a2800000000000000000000000000000000000000000000000000000000000000000000000000000000"),
        ("080412036b657942040a02ffff7a2800000000000000000000000000000000000000000000000000000000000000000000000000000000", "0408045001"),
        ("080412036b65794200", "reset"),
        ("08054a021205", "reset"),
        ("080542021205", "reset"),
        ("080510055203616263", "09080510055203616263"),
        ("08057b08017c", "0608057b08017c"),
        ("08057b0801", "reset"),
        ("880505", "reset"),
    ] {
            let mut said = vec![request.len() as u8 / 2];
            said.extend(decode_hex(request).unwrap());
            let (mut ours, mut theirs) = tokio::io::duplex(1024);
            theirs.write_all(&said).await.unwrap();
            theirs.shutdown().await.unwrap();
            let served = serve_kad(&mut ours, Duration::from_secs(5), |_, _| Vec::new()).await;
            drop(ours);
            let mut got = Vec::new();
            theirs.read_to_end(&mut got).await.unwrap();
            let got = served.map_or("reset".to_owned(), |()| encode_hex(&got));
            assert_eq!(got, answer, "{request}");
        }
    }

    /// Who is in the routing table after each step, as printed by a real go-libp2p-kad-dht v0.43.1
    /// (`rtPeerLoop`) with go-libp2p-kbucket v0.9.0. The names stand for keys with their SHA-256 as
    /// seed, and `useful` of the hundred from 300 on could get in.
    #[test]
    fn the_routing_table_goes_through_the_phases_of_go_libp2p() {
        let id = |name: &str| ModernIdentity::Ed25519(Sha256::digest(name).into()).peer_id();
        let ids: Vec<ModernPeerId> = (0..400).map(|i| id(&i.to_string())).collect();
        let mut table = KadRoutingTable::new(id("node"));
        let check = |table: &KadRoutingTable, now, useful, want: &[RangeInclusive<usize>]| {
            let want: Vec<usize> = want.iter().cloned().flatten().collect();
            let has = |i: &usize| table.peers.contains_key(&ids[*i]);
            assert_eq!((0..400).filter(has).collect::<Vec<_>>(), want);
            let use_for = |id: &&ModernPeerId| table.has_use_for(id, now);
            assert_eq!(ids[300..].iter().filter(use_for).count(), useful);
        };
        let one = |i| i..=i;
        let start = Instant::now();
        // Neither counts, as nobody is there yet.
        assert!(!table.refreshed(start) && !table.refreshed(start));

        for id in &ids[..100] {
            table.answered(id, start);
        }
        let mut before: Vec<_> = [7, 9].map(one).into();
        before.push(12..=16);
        before.extend([19, 22, 29].map(one));
        before.extend([33..=35, 37..=38, 40..=40, 42..=45, 50..=51, 54..=54]);
        before.extend([57..=58, 60..=60, 62..=62, 64..=68, 70..=71, 75..=99]);
        check(&table, start, 100, &before);
        assert!(table.refreshed(start), "wants another one");
        for id in &ids[100..200] {
            table.answered(id, start);
        }
        let mut then: Vec<_> = [7, 16, 19, 29, 33, 35, 38, 40, 42, 50, 57, 62]
            .map(one)
            .into();
        then.extend([66..=67, 70..=71, 87..=87, 90..=90]);
        let second = [100..=134, 136..=139, 141..=141, 144..=146, 148..=148];
        let second = second.into_iter().chain([156..=156, 158..=158, 160..=163]);
        let second = second.chain([170..=171, 176..=176, 190..=190, 195..=195, 199..=199]);
        then.extend(second.clone());
        check(&table, start, 27, &then);

        let refreshed = start + Duration::from_secs(5);
        assert!(!table.refreshed(refreshed));
        let soon = refreshed + Duration::from_secs(59);
        for id in &ids[200..250] {
            table.answered(id, soon);
        }
        let mut after: Vec<_> = [16, 33, 35, 40, 42, 50, 57, 71, 87].map(one).into();
        after.extend(second);
        after.extend([214..=215, 228..=229, 234..=234, 236..=236, 239..=239]);
        after.extend([241..=243, 245..=245]);
        check(&table, soon, 13, &after);
        let frozen = refreshed + Duration::from_secs(60);
        check(&table, frozen, 6, &after);
        for id in &ids[250..300] {
            table.answered(id, frozen);
        }
        after.extend([262, 272, 278].map(one));
        check(&table, frozen, 6, &after);

        // It all starts again when they have left.
        assert!(!table.refreshed(frozen));
        for id in &ids {
            table.remove(id);
        }
        check(&table, frozen, 100, &[]);
        for id in &ids[300..340] {
            table.answered(id, frozen);
        }
        let mut again = vec![300..=300, 302..=303, 307..=310, 314..=315, 319..=320];
        again.push(322..=339);
        check(&table, frozen, 71, &again);
        let later = frozen + Duration::from_secs(1000);
        for id in &ids[340..] {
            table.answered(id, later);
        }
        let last = [307..=310, 314..=314, 319..=320, 322..=322, 340..=341];
        let more = [348..=348, 350..=351, 354..=399];
        let last: Vec<_> = last.into_iter().chain(more).collect();
        check(&table, later, 41, &last);
    }

    /// The one who asks chooses the key, up to the length of a message. What it costs to rank the
    /// peers for a long one must not grow with their number.
    #[test]
    fn a_long_key_is_hashed_once_for_all_peers() {
        let peer = || ModernIdentity::generate_ed25519().unwrap().peer_id();
        let mut table = KadRoutingTable::new(peer());
        (0..200).for_each(|_| table.insert(&peer()));
        assert!(table.len() >= 50, "{}", table.len());
        let key = vec![7; MAX_PROTO_FRAME_LEN];

        let mut closest: Vec<ModernPeerId> = table.peers.keys().cloned().collect();
        closest.sort_by_cached_key(|id| kad_distance(id.as_bytes(), &key));
        assert_eq!(table.closest_peers(&key, usize::MAX), closest);

        // The shortest of several runs, so that a busy machine does not matter.
        let shortest = |work: &dyn Fn()| {
            let time = || {
                let start = Instant::now();
                work();
                start.elapsed()
            };
            (0..10).map(|_| time()).min().unwrap()
        };
        let once = shortest(&|| _ = black_box(Sha256::digest(&key)));
        let ranking = shortest(&|| _ = black_box(table.closest_peers(&key, KAD_K_VALUE)));
        assert!(ranking < once * 10, "{ranking:?}, one hash takes {once:?}");
    }

    /// Those from the configuration are in the table before they have answered. They count for
    /// nothing until then: anybody who answers may take their place.
    #[test]
    fn configured_dht_servers_have_to_answer_as_well() {
        let peer = || ModernIdentity::generate_ed25519().unwrap().peer_id();
        let local = peer();
        let far = |id: &ModernPeerId| kad_distance(local.as_bytes(), id.as_bytes())[0] >= 0x80;
        let mut peers = std::iter::repeat_with(peer).filter(far);
        let mut table = KadRoutingTable::new(local.clone());
        let now = Instant::now();
        let configured: Vec<ModernPeerId> = peers.by_ref().take(KAD_K_VALUE + 1).collect();
        configured.iter().for_each(|id| table.insert(id));
        assert_eq!((table.len(), table.met()), (KAD_K_VALUE, 0));
        assert!(!table.peers.contains_key(&configured[KAD_K_VALUE]));
        assert!(table.has_use_for(&configured[3], now));
        assert!(table.answered(&configured[3], now) && !table.answered(&configured[3], now));
        assert!(!table.has_use_for(&configured[3], now));
        assert!(table.refreshed(now) && !table.refreshed(now));
        let frozen = now + Duration::from_secs(60);
        for (id, leaves) in peers
            .take(KAD_K_VALUE - 1)
            .zip([0, 1, 2, 4].into_iter().chain(5..))
        {
            assert!(table.answered(&id, frozen));
            assert!(!table.peers.contains_key(&configured[leaves]));
        }
        assert!(!table.has_use_for(&configured[0], frozen));
        assert!(!table.answered(&configured[0], frozen));
        assert_eq!((table.len(), table.met()), (KAD_K_VALUE, KAD_K_VALUE));
        assert!(!table.has_use_for(&local, now) && !table.answered(&local, now));
    }
}
