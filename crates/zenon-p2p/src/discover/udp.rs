//! UDP v4 discovery wire protocol and actor event loop (`p2p/discover/udp.go`).
//!
//! Locking discipline (`OWNERSHIP.tsv` row 35):
//! - Single event-loop task owns the `pending` reply queue (no mutex needed on `pending`).
//! - `close()` cancels the transport, closes the UDP socket, and awaits NAT port-mapping
//!   unmapping before returning.

use std::io;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, SocketAddrV6};
use std::sync::{Arc, OnceLock, Weak};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use alloy_rlp::{BufMut, Decodable, Encodable, Header};
use futures::future::BoxFuture;
use k256::ecdsa::SigningKey;
use socket2::{Domain, Protocol as SockProtocol, SockAddr, Socket, Type};
use tokio::net::UdpSocket;
use tokio::sync::{mpsc, oneshot, Mutex as AsyncMutex};
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

use zenon_common::crypto::keccak256;

use super::node::{
    ip_from_bytes, ip_to_bytes, normalize_ip, privkey_id, recover_node_id, sign_hash, Node, NodeId,
};
use super::table::{Table, TaskCounter, Transport, BUCKET_SIZE};
use crate::legacy::nat::{self, Nat};
use crate::peer_error::P2pError;

/// Discovery protocol version stamped in ping packets and on the node database.
pub const VERSION: u64 = 4;

pub const RESP_TIMEOUT: Duration = Duration::from_millis(500);
pub const SEND_TIMEOUT: Duration = Duration::from_millis(500);
pub const EXPIRATION: Duration = Duration::from_secs(20);
pub const REFRESH_INTERVAL: Duration = Duration::from_secs(30 * 60);

pub const PING_PACKET: u8 = 1;
pub const PONG_PACKET: u8 = 2;
pub const FINDNODE_PACKET: u8 = 3;
pub const NEIGHBORS_PACKET: u8 = 4;

pub const MAC_SIZE: usize = 32;
pub const SIG_SIZE: usize = 65;
pub const HEAD_SIZE: usize = MAC_SIZE + SIG_SIZE;

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum DiscoverError {
    #[error("too small")]
    PacketTooSmall,
    #[error("bad hash")]
    BadHash,
    #[error("expired")]
    Expired,
    #[error("version mismatch")]
    BadVersion,
    #[error("unsolicited reply")]
    UnsolicitedReply,
    #[error("unknown node")]
    UnknownNode,
    #[error("RPC timeout")]
    Timeout,
    #[error("socket closed")]
    Closed,
}

impl From<DiscoverError> for P2pError {
    fn from(err: DiscoverError) -> Self {
        P2pError::other(err.to_string())
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RpcEndpoint {
    pub ip: Vec<u8>,
    pub udp: u16,
    pub tcp: u16,
}

impl Encodable for RpcEndpoint {
    fn encode(&self, out: &mut dyn BufMut) {
        let payload_len = self.ip.as_slice().length() + self.udp.length() + self.tcp.length();
        Header {
            list: true,
            payload_length: payload_len,
        }
        .encode(out);
        self.ip.as_slice().encode(out);
        self.udp.encode(out);
        self.tcp.encode(out);
    }

    fn length(&self) -> usize {
        let payload_len = self.ip.as_slice().length() + self.udp.length() + self.tcp.length();
        Header {
            list: true,
            payload_length: payload_len,
        }
        .length()
            + payload_len
    }
}

impl Decodable for RpcEndpoint {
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

        let ip = alloy_rlp::Bytes::decode(&mut payload)?.to_vec();
        let udp = u16::decode(&mut payload)?;
        let tcp = u16::decode(&mut payload)?;
        if !payload.is_empty() {
            return Err(alloy_rlp::Error::UnexpectedLength);
        }
        Ok(Self { ip, udp, tcp })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RpcNode {
    pub ip: Vec<u8>,
    pub udp: u16,
    pub tcp: u16,
    pub id: NodeId,
}

impl Encodable for RpcNode {
    fn encode(&self, out: &mut dyn BufMut) {
        let payload_len =
            self.ip.as_slice().length() + self.udp.length() + self.tcp.length() + self.id.length();
        Header {
            list: true,
            payload_length: payload_len,
        }
        .encode(out);
        self.ip.as_slice().encode(out);
        self.udp.encode(out);
        self.tcp.encode(out);
        self.id.encode(out);
    }

    fn length(&self) -> usize {
        let payload_len =
            self.ip.as_slice().length() + self.udp.length() + self.tcp.length() + self.id.length();
        Header {
            list: true,
            payload_length: payload_len,
        }
        .length()
            + payload_len
    }
}

impl Decodable for RpcNode {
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

        let ip = alloy_rlp::Bytes::decode(&mut payload)?.to_vec();
        let udp = u16::decode(&mut payload)?;
        let tcp = u16::decode(&mut payload)?;
        let id = NodeId::decode(&mut payload)?;
        if !payload.is_empty() {
            return Err(alloy_rlp::Error::UnexpectedLength);
        }
        Ok(Self { ip, udp, tcp, id })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Ping {
    pub version: u64,
    pub from: RpcEndpoint,
    pub to: RpcEndpoint,
    pub expiration: u64,
}

impl Encodable for Ping {
    fn encode(&self, out: &mut dyn BufMut) {
        let payload_len = self.version.length()
            + self.from.length()
            + self.to.length()
            + self.expiration.length();
        Header {
            list: true,
            payload_length: payload_len,
        }
        .encode(out);
        self.version.encode(out);
        self.from.encode(out);
        self.to.encode(out);
        self.expiration.encode(out);
    }

    fn length(&self) -> usize {
        let payload_len = self.version.length()
            + self.from.length()
            + self.to.length()
            + self.expiration.length();
        Header {
            list: true,
            payload_length: payload_len,
        }
        .length()
            + payload_len
    }
}

impl Decodable for Ping {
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

        let version = u64::decode(&mut payload)?;
        let from = RpcEndpoint::decode(&mut payload)?;
        let to = RpcEndpoint::decode(&mut payload)?;
        let expiration = u64::decode(&mut payload)?;
        if !payload.is_empty() {
            return Err(alloy_rlp::Error::UnexpectedLength);
        }
        Ok(Self {
            version,
            from,
            to,
            expiration,
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Pong {
    pub to: RpcEndpoint,
    pub reply_tok: Vec<u8>,
    pub expiration: u64,
}

impl Encodable for Pong {
    fn encode(&self, out: &mut dyn BufMut) {
        let payload_len =
            self.to.length() + self.reply_tok.as_slice().length() + self.expiration.length();
        Header {
            list: true,
            payload_length: payload_len,
        }
        .encode(out);
        self.to.encode(out);
        self.reply_tok.as_slice().encode(out);
        self.expiration.encode(out);
    }

    fn length(&self) -> usize {
        let payload_len =
            self.to.length() + self.reply_tok.as_slice().length() + self.expiration.length();
        Header {
            list: true,
            payload_length: payload_len,
        }
        .length()
            + payload_len
    }
}

impl Decodable for Pong {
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

        let to = RpcEndpoint::decode(&mut payload)?;
        let reply_tok = alloy_rlp::Bytes::decode(&mut payload)?.to_vec();
        let expiration = u64::decode(&mut payload)?;
        if !payload.is_empty() {
            return Err(alloy_rlp::Error::UnexpectedLength);
        }
        Ok(Self {
            to,
            reply_tok,
            expiration,
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Findnode {
    pub target: NodeId,
    pub expiration: u64,
}

impl Encodable for Findnode {
    fn encode(&self, out: &mut dyn BufMut) {
        let payload_len = self.target.length() + self.expiration.length();
        Header {
            list: true,
            payload_length: payload_len,
        }
        .encode(out);
        self.target.encode(out);
        self.expiration.encode(out);
    }

    fn length(&self) -> usize {
        let payload_len = self.target.length() + self.expiration.length();
        Header {
            list: true,
            payload_length: payload_len,
        }
        .length()
            + payload_len
    }
}

impl Decodable for Findnode {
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

        let target = NodeId::decode(&mut payload)?;
        let expiration = u64::decode(&mut payload)?;
        if !payload.is_empty() {
            return Err(alloy_rlp::Error::UnexpectedLength);
        }
        Ok(Self { target, expiration })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Neighbors {
    pub nodes: Vec<RpcNode>,
    pub expiration: u64,
}

impl Encodable for Neighbors {
    fn encode(&self, out: &mut dyn BufMut) {
        let nodes_payload: usize = self.nodes.iter().map(Encodable::length).sum();
        let nodes_hdr = Header {
            list: true,
            payload_length: nodes_payload,
        };
        let payload_len = nodes_hdr.length() + nodes_payload + self.expiration.length();
        Header {
            list: true,
            payload_length: payload_len,
        }
        .encode(out);
        nodes_hdr.encode(out);
        for n in &self.nodes {
            n.encode(out);
        }
        self.expiration.encode(out);
    }

    fn length(&self) -> usize {
        let nodes_payload: usize = self.nodes.iter().map(Encodable::length).sum();
        let nodes_hdr = Header {
            list: true,
            payload_length: nodes_payload,
        };
        let payload_len = nodes_hdr.length() + nodes_payload + self.expiration.length();
        Header {
            list: true,
            payload_length: payload_len,
        }
        .length()
            + payload_len
    }
}

impl Decodable for Neighbors {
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

        let nodes_hdr = Header::decode(&mut payload)?;
        if !nodes_hdr.list {
            return Err(alloy_rlp::Error::UnexpectedString);
        }
        if payload.len() < nodes_hdr.payload_length {
            return Err(alloy_rlp::Error::InputTooShort);
        }
        let mut nodes_buf = &payload[..nodes_hdr.payload_length];
        payload = &payload[nodes_hdr.payload_length..];
        let mut nodes = Vec::new();
        while !nodes_buf.is_empty() {
            nodes.push(RpcNode::decode(&mut nodes_buf)?);
        }
        let expiration = u64::decode(&mut payload)?;
        if !payload.is_empty() {
            return Err(alloy_rlp::Error::UnexpectedLength);
        }
        Ok(Self { nodes, expiration })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Packet {
    Ping(Ping),
    Pong(Pong),
    Findnode(Findnode),
    Neighbors(Neighbors),
}

pub(crate) fn make_endpoint(addr: SocketAddr, tcp_port: u16) -> RpcEndpoint {
    RpcEndpoint {
        ip: ip_to_bytes(addr.ip()),
        udp: addr.port(),
        tcp: tcp_port,
    }
}

pub(crate) fn node_to_rpc(n: &Node) -> RpcNode {
    RpcNode {
        ip: ip_to_bytes(n.ip),
        udp: n.udp,
        tcp: n.tcp,
        id: n.id,
    }
}

/// Validates and converts an [`RpcNode`] into a [`Node`] (`discover.nodeFromRPC`).
///
/// Mirrors Go `p2p/discover/udp.go:124-140`: rejects multicast/unspecified 4- or 16-byte IPs,
/// zero UDP port, and invalid/off-curve/non-canonical `NodeId`s; empty or odd-length IP slices
/// have `IsMulticast() == false && IsUnspecified() == false` in Go `net.IP` and pass through.
pub(crate) fn node_from_rpc(rn: &RpcNode) -> Option<Node> {
    let ip = match rn.ip.len() {
        4 | 16 => {
            let parsed = ip_from_bytes(&rn.ip).ok()?;
            if parsed.is_multicast() || parsed.is_unspecified() {
                return None;
            }
            normalize_ip(parsed)
        }
        _ => IpAddr::V4(Ipv4Addr::UNSPECIFIED),
    };
    if rn.udp == 0 {
        return None;
    }
    // `NodeId::pubkey` enforces secp256k1 on-curve AND canonical coordinates `< P`.
    rn.id.pubkey().ok()?;
    Some(Node::new(rn.id, ip, rn.udp, rn.tcp))
}

/// Computes `maxNeighbors` matching Go's `init()` in `p2p/discover/udp.go`.
pub(crate) fn max_neighbors() -> usize {
    static MAX_NEIGHBORS: OnceLock<usize> = OnceLock::new();
    *MAX_NEIGHBORS.get_or_init(|| {
        let mut p = Neighbors {
            nodes: Vec::new(),
            expiration: u64::MAX,
        };
        let max_size_node = RpcNode {
            ip: vec![0u8; 16],
            udp: u16::MAX,
            tcp: u16::MAX,
            id: NodeId::ZERO,
        };
        for n in 0usize.. {
            p.nodes.push(max_size_node.clone());
            let size = p.length();
            if HEAD_SIZE + size + 1 >= 1280 {
                return n;
            }
        }
        unreachable!()
    })
}

/// Encodes and signs a UDP v4 discovery packet (`discover.encodePacket`).
pub fn encode_packet<T: Encodable>(
    priv_key: &SigningKey,
    ptype: u8,
    req: &T,
) -> Result<Vec<u8>, P2pError> {
    let mut packet = Vec::with_capacity(HEAD_SIZE + 1 + req.length());
    packet.resize(HEAD_SIZE, 0);
    packet.push(ptype);
    req.encode(&mut packet);

    let sig_hash = keccak256(&[&packet[HEAD_SIZE..]]);
    let sig = sign_hash(&sig_hash, priv_key)?;
    packet[MAC_SIZE..HEAD_SIZE].copy_from_slice(&sig);

    let mac = keccak256(&[&packet[MAC_SIZE..]]);
    packet[..MAC_SIZE].copy_from_slice(&mac);
    Ok(packet)
}

/// Verifies MAC and secp256k1 signature and decodes a UDP v4 discovery packet (`discover.decodePacket`).
pub fn decode_packet(buf: &[u8]) -> Result<(Packet, NodeId, [u8; 32]), P2pError> {
    if buf.len() < HEAD_SIZE + 1 {
        return Err(DiscoverError::PacketTooSmall.into());
    }
    let mut mac = [0u8; 32];
    mac.copy_from_slice(&buf[..MAC_SIZE]);
    let sig = &buf[MAC_SIZE..HEAD_SIZE];
    let sigdata = &buf[HEAD_SIZE..];

    let should_hash = keccak256(&[&buf[MAC_SIZE..]]);
    if mac != should_hash {
        return Err(DiscoverError::BadHash.into());
    }
    let sig_digest = keccak256(&[sigdata]);
    let from_id = recover_node_id(&sig_digest, sig)?;

    let mut payload = &sigdata[1..];
    let pkt = match sigdata[0] {
        PING_PACKET => Packet::Ping(Ping::decode(&mut payload)?),
        PONG_PACKET => Packet::Pong(Pong::decode(&mut payload)?),
        FINDNODE_PACKET => Packet::Findnode(Findnode::decode(&mut payload)?),
        NEIGHBORS_PACKET => Packet::Neighbors(Neighbors::decode(&mut payload)?),
        other => return Err(P2pError::other(format!("unknown type: {other}"))),
    };
    if !payload.is_empty() {
        return Err(P2pError::Rlp(alloy_rlp::Error::UnexpectedLength));
    }
    Ok((pkt, from_id, mac))
}

/// Offset between Unix epoch and Go's internal year-1 epoch (`unixToInternal` in Go `time`).
const GO_UNIX_TO_INTERNAL: i64 = 62_135_596_800;

fn expired(ts: u64) -> bool {
    let signed = ts as i64;
    if !(0..=i64::MAX - GO_UNIX_TO_INTERNAL).contains(&signed) {
        return true;
    }
    match UNIX_EPOCH.checked_add(Duration::from_secs(signed as u64)) {
        Some(t) => t < SystemTime::now(),
        None => false,
    }
}

fn future_expiration() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
        + EXPIRATION.as_secs()
}

pub(crate) trait UdpConn: Send + Sync {
    fn recv_from<'a>(
        &'a self,
        buf: &'a mut [u8],
    ) -> BoxFuture<'a, Result<(usize, SocketAddr), io::Error>>;
    fn send_to<'a>(
        &'a self,
        buf: &'a [u8],
        addr: SocketAddr,
    ) -> BoxFuture<'a, Result<usize, io::Error>>;
    fn local_addr(&self) -> io::Result<SocketAddr>;
    fn close(&self);
}

struct RealUdpConn {
    socket: parking_lot::RwLock<Option<Arc<UdpSocket>>>,
    local: SocketAddr,
    closed: CancellationToken,
}

impl UdpConn for RealUdpConn {
    fn recv_from<'a>(
        &'a self,
        buf: &'a mut [u8],
    ) -> BoxFuture<'a, Result<(usize, SocketAddr), io::Error>> {
        Box::pin(async move {
            let sock = self.socket.read().clone();
            let Some(sock) = sock else {
                return Err(io::Error::new(io::ErrorKind::BrokenPipe, "socket closed"));
            };
            tokio::select! {
                biased;
                _ = self.closed.cancelled() => Err(io::Error::new(io::ErrorKind::BrokenPipe, "socket closed")),
                res = sock.recv_from(buf) => res.map(|(n, from)| {
                    (n, SocketAddr::new(normalize_ip(from.ip()), from.port()))
                }),
            }
        })
    }

    fn send_to<'a>(
        &'a self,
        buf: &'a [u8],
        addr: SocketAddr,
    ) -> BoxFuture<'a, Result<usize, io::Error>> {
        Box::pin(async move {
            if self.closed.is_cancelled() {
                return Err(io::Error::new(io::ErrorKind::BrokenPipe, "socket closed"));
            }
            let sock = self.socket.read().clone();
            let Some(sock) = sock else {
                return Err(io::Error::new(io::ErrorKind::BrokenPipe, "socket closed"));
            };
            // Dual-stack AF_INET6 sockets require IPv4 destinations to be passed as
            // IPv4-mapped IPv6 addresses (`::ffff:a.b.c.d`) on Unix/macOS.
            let target = match (self.local.is_ipv6(), addr) {
                (true, SocketAddr::V4(v4)) => {
                    SocketAddr::V6(SocketAddrV6::new(v4.ip().to_ipv6_mapped(), v4.port(), 0, 0))
                }
                _ => addr,
            };
            sock.send_to(buf, target).await
        })
    }

    fn local_addr(&self) -> io::Result<SocketAddr> {
        Ok(self.local)
    }

    fn close(&self) {
        self.closed.cancel();
        *self.socket.write() = None;
    }
}

struct Pending {
    from: NodeId,
    ptype: u8,
    deadline: Instant,
    callback: Box<dyn FnMut(&Packet) -> bool + Send>,
    errc: oneshot::Sender<Result<(), P2pError>>,
    ack: Option<oneshot::Sender<()>>,
}

struct ReplyMsg {
    from: NodeId,
    ptype: u8,
    data: Packet,
    matched: oneshot::Sender<bool>,
}

/// UDP v4 discovery transport (`OWNERSHIP.tsv` row 35, `discover.udp`).
pub struct UdpTransport {
    conn: Arc<dyn UdpConn>,
    priv_key: SigningKey,
    our_endpoint: RpcEndpoint,
    addpending_tx: mpsc::Sender<Pending>,
    gotreply_tx: mpsc::Sender<ReplyMsg>,
    closing: CancellationToken,
    nat_task: AsyncMutex<Option<JoinHandle<()>>>,
    table: OnceLock<Weak<Table>>,
    loop_tasks: Arc<TaskCounter>,
    pub(crate) tasks: Arc<TaskCounter>,
}

/// Returns `Some(port)` when `laddr` names a wildcard / unspecified host (`":port"`,
/// `"0.0.0.0:port"`, or `"[::]:port"`), matching Go's dual-stack wildcard listening rules.
pub(crate) fn parse_wildcard_port(laddr: &str) -> Option<u16> {
    if let Some(port_str) = laddr.strip_prefix(':') {
        return port_str.parse::<u16>().ok();
    }
    let sa: SocketAddr = laddr.parse().ok()?;
    sa.ip().is_unspecified().then_some(sa.port())
}

/// Returns `true` when an IPv6 dual-stack bind error indicates IPv6 / `IPV6_V6ONLY=0`
/// is unavailable on the host rather than a port conflict or permission error.
pub(crate) fn is_ipv6_unavailable(err: &io::Error) -> bool {
    !matches!(
        err.kind(),
        io::ErrorKind::AddrInUse | io::ErrorKind::PermissionDenied
    )
}

fn try_bind_dual_stack_udp(port: u16) -> io::Result<UdpSocket> {
    let sock = Socket::new(Domain::IPV6, Type::DGRAM, Some(SockProtocol::UDP))?;
    sock.set_only_v6(false)?;
    sock.set_nonblocking(true)?;
    let addr = SocketAddr::new(IpAddr::V6(Ipv6Addr::UNSPECIFIED), port);
    sock.bind(&SockAddr::from(addr))?;
    let std_sock: std::net::UdpSocket = sock.into();
    UdpSocket::from_std(std_sock)
}

pub(crate) async fn bind_udp_socket(laddr: &str) -> io::Result<UdpSocket> {
    if let Some(port) = parse_wildcard_port(laddr) {
        match try_bind_dual_stack_udp(port) {
            Ok(sock) => return Ok(sock),
            Err(err) if is_ipv6_unavailable(&err) => {
                return UdpSocket::bind(SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), port))
                    .await;
            }
            Err(err) => return Err(err),
        }
    }
    UdpSocket::bind(laddr).await
}

/// Starts listening for UDP v4 discovery packets on `laddr` and returns the routing [`Table`]
/// (`discover.ListenUDP`).
pub async fn listen_udp(
    priv_key: SigningKey,
    laddr: &str,
    natm: Option<Arc<dyn Nat>>,
    node_db_path: &str,
) -> Result<Arc<Table>, P2pError> {
    let socket = bind_udp_socket(laddr).await?;
    let local = socket.local_addr()?;
    let conn = Arc::new(RealUdpConn {
        socket: parking_lot::RwLock::new(Some(Arc::new(socket))),
        local,
        closed: CancellationToken::new(),
    });
    let (tab, _) = new_udp(priv_key, conn, natm, node_db_path).await?;
    tracing::info!(node = %tab.self_node(), "Listening for discovery UDP");
    Ok(tab)
}

pub(crate) async fn new_udp(
    priv_key: SigningKey,
    conn: Arc<dyn UdpConn>,
    natm: Option<Arc<dyn Nat>>,
    node_db_path: &str,
) -> Result<(Arc<Table>, Arc<UdpTransport>), P2pError> {
    let mut realaddr = conn.local_addr()?;
    let closing = CancellationToken::new();

    let mut nat_handle = None;
    if let Some(ref m) = natm {
        if !realaddr.ip().is_loopback() {
            let port = realaddr.port();
            let m_clone = Arc::clone(m);
            let cancel = closing.clone();
            nat_handle = Some(tokio::spawn(async move {
                nat::map(m_clone, cancel, "udp", port, port, "ethereum discovery").await;
            }));
        }
        if let Ok(ext) = m.external_ip().await {
            realaddr = SocketAddr::new(ext, realaddr.port());
        }
    }

    let our_endpoint = make_endpoint(realaddr, realaddr.port());
    let (addpending_tx, addpending_rx) = mpsc::channel(256);
    let (gotreply_tx, gotreply_rx) = mpsc::channel(256);

    let udp = Arc::new(UdpTransport {
        conn,
        priv_key: priv_key.clone(),
        our_endpoint,
        addpending_tx,
        gotreply_tx,
        closing,
        nat_task: AsyncMutex::new(nat_handle),
        table: OnceLock::new(),
        loop_tasks: TaskCounter::new(),
        tasks: TaskCounter::new(),
    });

    let tab = Table::new(
        Arc::clone(&udp) as Arc<dyn Transport>,
        privkey_id(&priv_key),
        realaddr,
        node_db_path,
    );
    let _ = udp.table.set(Arc::downgrade(&tab));

    // Spawn event loop and read loop tasks.
    let udp_loop = Arc::clone(&udp);
    let g_loop = udp.loop_tasks.guard();
    tokio::spawn(async move {
        let _g = g_loop;
        udp_loop.run_loop(addpending_rx, gotreply_rx).await;
    });

    let udp_read = Arc::clone(&udp);
    let g_read = udp.loop_tasks.guard();
    tokio::spawn(async move {
        let _g = g_read;
        udp_read.read_loop().await;
    });

    Ok((tab, udp))
}

impl UdpTransport {
    fn upgrade_table(&self) -> Option<Arc<Table>> {
        self.table.get().and_then(Weak::upgrade)
    }

    pub(crate) async fn register_pending<F>(
        &self,
        id: NodeId,
        ptype: u8,
        callback: F,
    ) -> oneshot::Receiver<Result<(), P2pError>>
    where
        F: FnMut(&Packet) -> bool + Send + 'static,
    {
        let (tx, rx) = oneshot::channel();
        let (ack_tx, ack_rx) = oneshot::channel();
        let mut p = Some(Pending {
            from: id,
            ptype,
            deadline: Instant::now() + RESP_TIMEOUT,
            callback: Box::new(callback),
            errc: tx,
            ack: Some(ack_tx),
        });
        let sent = tokio::select! {
            biased;
            _ = self.closing.cancelled() => false,
            res = self.addpending_tx.reserve() => {
                match res {
                    Ok(permit) => {
                        if let Some(pending) = p.take() {
                            permit.send(pending);
                        }
                        true
                    }
                    Err(_) => false,
                }
            }
        };
        if !sent {
            if let Some(pending) = p {
                let _ = pending.errc.send(Err(DiscoverError::Closed.into()));
            }
            return rx;
        }
        // Rendezvous with `run_loop` (matching Go's unbuffered `addpending` channel) so
        // `p` is guaranteed registered BEFORE the caller transmits the request packet.
        tokio::select! {
            biased;
            _ = self.closing.cancelled() => {}
            _ = ack_rx => {}
        }
        rx
    }

    async fn handle_reply(&self, from: NodeId, ptype: u8, data: Packet) -> bool {
        let (tx, rx) = oneshot::channel();
        let msg = ReplyMsg {
            from,
            ptype,
            data,
            matched: tx,
        };
        let sent = tokio::select! {
            biased;
            _ = self.closing.cancelled() => false,
            res = self.gotreply_tx.send(msg) => res.is_ok(),
        };
        if !sent {
            return false;
        }
        tokio::select! {
            biased;
            _ = self.closing.cancelled() => false,
            res = rx => res.unwrap_or(false),
        }
    }

    async fn run_loop(
        self: Arc<Self>,
        mut addpending_rx: mpsc::Receiver<Pending>,
        mut gotreply_rx: mpsc::Receiver<ReplyMsg>,
    ) {
        let mut pending: Vec<Pending> = Vec::new();
        let mut refresh = tokio::time::interval(REFRESH_INTERVAL);
        refresh.tick().await; // consume immediate initial tick

        loop {
            let next_timeout = pending
                .first()
                .map(|p| p.deadline.saturating_duration_since(Instant::now()));

            let sleep_fut = async {
                match next_timeout {
                    Some(dur) => tokio::time::sleep(dur).await,
                    None => std::future::pending::<()>().await,
                }
            };
            tokio::pin!(sleep_fut);

            tokio::select! {
                _ = self.closing.cancelled() => {
                    for p in pending.drain(..) {
                        let _ = p.errc.send(Err(DiscoverError::Closed.into()));
                    }
                    return;
                }
                _ = refresh.tick() => {
                    if let Some(tab) = self.upgrade_table() {
                        let guard = self.tasks.guard();
                        tokio::spawn(async move {
                            let _g = guard;
                            tab.refresh(false).await;
                        });
                    }
                }
                Some(mut p) = addpending_rx.recv() => {
                    p.deadline = Instant::now() + RESP_TIMEOUT;
                    let ack = p.ack.take();
                    pending.push(p);
                    if let Some(tx) = ack {
                        let _ = tx.send(());
                    }
                }
                Some(r) = gotreply_rx.recv() => {
                    let mut matched = false;
                    let mut i = 0;
                    while i < pending.len() {
                        if pending[i].from == r.from && pending[i].ptype == r.ptype {
                            matched = true;
                            if (pending[i].callback)(&r.data) {
                                let p = pending.remove(i);
                                let _ = p.errc.send(Ok(()));
                                continue;
                            }
                        }
                        i += 1;
                    }
                    let _ = r.matched.send(matched);
                }
                _ = &mut sleep_fut => {
                    let now = Instant::now();
                    let mut expired_count = 0;
                    while expired_count < pending.len() && now >= pending[expired_count].deadline {
                        expired_count += 1;
                    }
                    for p in pending.drain(..expired_count) {
                        let _ = p.errc.send(Err(DiscoverError::Timeout.into()));
                    }
                }
            }
        }
    }

    async fn read_loop(self: Arc<Self>) {
        let mut buf = [0u8; 1280];
        loop {
            match self.conn.recv_from(&mut buf).await {
                Ok((nbytes, from)) => {
                    let _ = self.handle_packet(from, &buf[..nbytes]).await;
                }
                Err(_) => {
                    self.conn.close();
                    return;
                }
            }
        }
    }

    async fn send_packet<T: Encodable>(
        &self,
        to_addr: SocketAddr,
        ptype: u8,
        req: &T,
    ) -> Result<(), P2pError> {
        let packet = encode_packet(&self.priv_key, ptype, req)?;
        self.conn.send_to(&packet, to_addr).await?;
        Ok(())
    }

    pub(crate) async fn handle_packet(
        self: &Arc<Self>,
        from: SocketAddr,
        buf: &[u8],
    ) -> Result<(), P2pError> {
        let (pkt, from_id, mac) = decode_packet(buf)?;
        match pkt {
            Packet::Ping(req) => self.handle_ping(req, from, from_id, mac).await,
            Packet::Pong(req) => self.handle_pong(req, from_id).await,
            Packet::Findnode(req) => self.handle_findnode(req, from, from_id).await,
            Packet::Neighbors(req) => self.handle_neighbors(req, from_id).await,
        }
    }

    async fn handle_ping(
        self: &Arc<Self>,
        req: Ping,
        from: SocketAddr,
        from_id: NodeId,
        mac: [u8; 32],
    ) -> Result<(), P2pError> {
        if expired(req.expiration) {
            return Err(DiscoverError::Expired.into());
        }
        if req.version != VERSION {
            return Err(DiscoverError::BadVersion.into());
        }
        let pong = Pong {
            to: make_endpoint(from, req.from.tcp),
            reply_tok: mac.to_vec(),
            expiration: future_expiration(),
        };
        let _ = self.send_packet(from, PONG_PACKET, &pong).await;

        let matched = self
            .handle_reply(from_id, PING_PACKET, Packet::Ping(req.clone()))
            .await;
        if !matched {
            if let Some(tab) = self.upgrade_table() {
                if !tab.admit_inbound(from_id) {
                    tracing::debug!(%from_id, "Inbound bond not admitted");
                    return Ok(());
                }
                let guard = self.tasks.guard();
                tokio::spawn(async move {
                    let _g = guard;
                    let _ = tab.bond(true, from_id, from, req.from.tcp).await;
                    tab.release_inbound(from_id);
                });
            }
        }
        Ok(())
    }

    async fn handle_pong(&self, req: Pong, from_id: NodeId) -> Result<(), P2pError> {
        if expired(req.expiration) {
            return Err(DiscoverError::Expired.into());
        }
        if !self
            .handle_reply(from_id, PONG_PACKET, Packet::Pong(req))
            .await
        {
            return Err(DiscoverError::UnsolicitedReply.into());
        }
        Ok(())
    }

    async fn handle_findnode(
        &self,
        req: Findnode,
        from: SocketAddr,
        from_id: NodeId,
    ) -> Result<(), P2pError> {
        if expired(req.expiration) {
            return Err(DiscoverError::Expired.into());
        }
        let Some(tab) = self.upgrade_table() else {
            return Err(DiscoverError::Closed.into());
        };
        if tab.db.node(from_id).is_none() {
            return Err(DiscoverError::UnknownNode.into());
        }
        let target = keccak256(&[&req.target.0]);
        let closest = tab.closest_nodes(&target, BUCKET_SIZE);
        let chunk_max = max_neighbors();

        let mut chunk = Vec::with_capacity(chunk_max);
        let exp = future_expiration();
        for (i, n) in closest.iter().enumerate() {
            chunk.push(node_to_rpc(n));
            if chunk.len() == chunk_max || i + 1 == closest.len() {
                let pkt = Neighbors {
                    nodes: std::mem::take(&mut chunk),
                    expiration: exp,
                };
                let _ = self.send_packet(from, NEIGHBORS_PACKET, &pkt).await;
            }
        }
        Ok(())
    }

    async fn handle_neighbors(&self, req: Neighbors, from_id: NodeId) -> Result<(), P2pError> {
        if expired(req.expiration) {
            return Err(DiscoverError::Expired.into());
        }
        if !self
            .handle_reply(from_id, NEIGHBORS_PACKET, Packet::Neighbors(req))
            .await
        {
            return Err(DiscoverError::UnsolicitedReply.into());
        }
        Ok(())
    }
}

impl Transport for UdpTransport {
    fn ping(&self, to_id: NodeId, to_addr: SocketAddr) -> BoxFuture<'_, Result<(), P2pError>> {
        Box::pin(async move {
            let rx = self.register_pending(to_id, PONG_PACKET, |_| true).await;
            let req = Ping {
                version: VERSION,
                from: self.our_endpoint.clone(),
                to: make_endpoint(to_addr, 0),
                expiration: future_expiration(),
            };
            let _ = self.send_packet(to_addr, PING_PACKET, &req).await;
            rx.await
                .unwrap_or_else(|_| Err(DiscoverError::Closed.into()))
        })
    }

    fn waitping(&self, from_id: NodeId) -> BoxFuture<'_, Result<(), P2pError>> {
        Box::pin(async move {
            let rx = self.register_pending(from_id, PING_PACKET, |_| true).await;
            rx.await
                .unwrap_or_else(|_| Err(DiscoverError::Closed.into()))
        })
    }

    fn findnode(
        &self,
        to_id: NodeId,
        to_addr: SocketAddr,
        target: NodeId,
    ) -> BoxFuture<'_, (Vec<Node>, Option<P2pError>)> {
        Box::pin(async move {
            let collected = Arc::new(parking_lot::Mutex::new(Vec::<Node>::with_capacity(
                BUCKET_SIZE,
            )));
            let received = Arc::new(std::sync::atomic::AtomicUsize::new(0));

            let col_cb = Arc::clone(&collected);
            let rec_cb = Arc::clone(&received);
            let rx = self
                .register_pending(to_id, NEIGHBORS_PACKET, move |pkt| {
                    if let Packet::Neighbors(ref reply) = *pkt {
                        let mut guard = col_cb.lock();
                        for rn in &reply.nodes {
                            rec_cb.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
                            if let Some(n) = node_from_rpc(rn) {
                                guard.push(n);
                            }
                        }
                        return rec_cb.load(std::sync::atomic::Ordering::Acquire) >= BUCKET_SIZE;
                    }
                    false
                })
                .await;

            let req = Findnode {
                target,
                expiration: future_expiration(),
            };
            let _ = self.send_packet(to_addr, FINDNODE_PACKET, &req).await;

            let err = rx
                .await
                .unwrap_or_else(|_| Err(DiscoverError::Closed.into()))
                .err();
            let nodes = std::mem::take(&mut *collected.lock());
            (nodes, err)
        })
    }

    fn close(&self) -> BoxFuture<'_, ()> {
        Box::pin(async move {
            self.closing.cancel();
            self.conn.close();
            if let Some(jh) = self.nat_task.lock().await.take() {
                let _ = jh.await;
            }
            self.loop_tasks.wait().await;
        })
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::fmt;
    use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

    use num_bigint::BigUint;
    use parking_lot::Mutex;
    use rand::rngs::OsRng;

    use super::*;
    use crate::discover::database::{
        make_key, NODE_DB_DISCOVER_PING, NODE_DB_DISCOVER_PONG, NODE_DB_DISCOVER_ROOT,
        NODE_DB_VERSION_KEY,
    };
    use crate::discover::node::must_hex_id;
    use crate::discover::table::{MAX_BONDING_PING_PONGS, MAX_INBOUND_BONDS};

    type PingSentHook = Arc<dyn Fn(SocketAddr) + Send + Sync>;
    type FindnodeSentHook = Arc<dyn Fn(Vec<u8>, SocketAddr) + Send + Sync>;

    struct FakeConn {
        closed: CancellationToken,
        sent: Mutex<HashMap<SocketAddr, Vec<u8>>>,
        ping_sent: Mutex<Option<PingSentHook>>,
        findnode_sent: Mutex<Option<FindnodeSentHook>>,
        local: SocketAddr,
    }

    impl FakeConn {
        fn new(local: SocketAddr) -> Arc<Self> {
            Arc::new(Self {
                closed: CancellationToken::new(),
                sent: Mutex::new(HashMap::new()),
                ping_sent: Mutex::new(None),
                findnode_sent: Mutex::new(None),
                local,
            })
        }

        fn count(&self, addr: SocketAddr, ptype: u8) -> usize {
            self.sent
                .lock()
                .get(&addr)
                .map(|v| v.iter().filter(|&&b| b == ptype).count())
                .unwrap_or(0)
        }

        fn count_all(&self, ptype: u8) -> usize {
            self.sent
                .lock()
                .values()
                .flat_map(|v| v.iter())
                .filter(|&&b| b == ptype)
                .count()
        }
    }

    impl UdpConn for FakeConn {
        fn recv_from<'a>(
            &'a self,
            _buf: &'a mut [u8],
        ) -> BoxFuture<'a, Result<(usize, SocketAddr), io::Error>> {
            Box::pin(async move {
                self.closed.cancelled().await;
                Err(io::Error::new(io::ErrorKind::UnexpectedEof, "EOF"))
            })
        }

        fn send_to<'a>(
            &'a self,
            buf: &'a [u8],
            addr: SocketAddr,
        ) -> BoxFuture<'a, Result<usize, io::Error>> {
            let ptype = buf[HEAD_SIZE];
            self.sent.lock().entry(addr).or_default().push(ptype);
            let ping_cb = self.ping_sent.lock().clone();
            let find_cb = self.findnode_sent.lock().clone();
            let raw = buf.to_vec();
            let raw_len = raw.len();
            Box::pin(async move {
                match ptype {
                    PING_PACKET => {
                        if let Some(cb) = ping_cb {
                            cb(addr);
                        }
                    }
                    FINDNODE_PACKET => {
                        if let Some(cb) = find_cb {
                            cb(raw, addr);
                        }
                    }
                    _ => {}
                }
                Ok(raw_len)
            })
        }

        fn local_addr(&self) -> io::Result<SocketAddr> {
            Ok(self.local)
        }

        fn close(&self) {
            self.closed.cancel();
        }
    }

    type PingWantedCb = Arc<dyn Fn(NodeId) + Send + Sync>;

    struct GateTransport {
        udp: Arc<UdpTransport>,
        release: Option<CancellationToken>,
        ping_wanted: Mutex<Option<PingWantedCb>>,
    }

    impl Transport for GateTransport {
        fn ping(&self, id: NodeId, addr: SocketAddr) -> BoxFuture<'_, Result<(), P2pError>> {
            Box::pin(async move {
                if let Some(ref rel) = self.release {
                    rel.cancelled().await;
                }
                self.udp.ping(id, addr).await
            })
        }

        fn waitping(&self, id: NodeId) -> BoxFuture<'_, Result<(), P2pError>> {
            Box::pin(async move {
                let rx = self.udp.register_pending(id, PING_PACKET, |_| true).await;
                if let Some(cb) = self.ping_wanted.lock().clone() {
                    cb(id);
                }
                rx.await
                    .unwrap_or_else(|_| Err(DiscoverError::Closed.into()))
            })
        }

        fn findnode(
            &self,
            to_id: NodeId,
            to_addr: SocketAddr,
            target: NodeId,
        ) -> BoxFuture<'_, (Vec<Node>, Option<P2pError>)> {
            self.udp.findnode(to_id, to_addr, target)
        }

        fn close(&self) -> BoxFuture<'_, ()> {
            self.udp.close()
        }
    }

    #[derive(Clone)]
    struct Sender {
        priv_key: SigningKey,
        addr: SocketAddr,
    }

    impl Sender {
        fn new(port: u16) -> Self {
            Self {
                priv_key: SigningKey::random(&mut OsRng),
                addr: SocketAddr::new(IpAddr::V4(Ipv4Addr::new(10, 0, 0, 1)), port),
            }
        }

        fn id(&self) -> NodeId {
            privkey_id(&self.priv_key)
        }

        fn ping_pkt(&self, local: SocketAddr) -> Ping {
            Ping {
                version: VERSION,
                from: make_endpoint(self.addr, self.addr.port()),
                to: make_endpoint(local, 30303),
                expiration: future_expiration(),
            }
        }

        async fn deliver<T: Encodable>(
            &self,
            udp: &Arc<UdpTransport>,
            ptype: u8,
            req: &T,
        ) -> Result<(), P2pError> {
            let pkt = encode_packet(&self.priv_key, ptype, req)?;
            udp.handle_packet(self.addr, &pkt).await
        }
    }

    struct TestUdp {
        tab: Arc<Table>,
        udp: Arc<UdpTransport>,
        conn: Arc<FakeConn>,
        gate: Arc<GateTransport>,
        responders: Arc<Mutex<HashMap<SocketAddr, Sender>>>,
    }

    impl TestUdp {
        async fn new(hold_pings: bool) -> Self {
            let priv_key = SigningKey::random(&mut OsRng);
            let local = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 30303);
            let conn = FakeConn::new(local);
            let (tab, udp) = new_udp(priv_key, Arc::clone(&conn) as Arc<dyn UdpConn>, None, "")
                .await
                .unwrap();

            let responders: Arc<Mutex<HashMap<SocketAddr, Sender>>> =
                Arc::new(Mutex::new(HashMap::new()));
            let resp_clone = Arc::clone(&responders);
            let udp_clone = Arc::clone(&udp);
            *conn.ping_sent.lock() = Some(Arc::new(move |addr| {
                let maybe = resp_clone.lock().get(&addr).cloned();
                if let Some(s) = maybe {
                    let u = Arc::clone(&udp_clone);
                    tokio::spawn(async move {
                        let _ = s
                            .deliver(
                                &u,
                                PONG_PACKET,
                                &Pong {
                                    to: make_endpoint(local, 30303),
                                    reply_tok: Vec::new(),
                                    expiration: future_expiration(),
                                },
                            )
                            .await;
                    });
                }
            }));

            let gate = Arc::new(GateTransport {
                udp: Arc::clone(&udp),
                release: hold_pings.then(CancellationToken::new),
                ping_wanted: Mutex::new(None),
            });
            *tab.net.write() = Arc::clone(&gate) as Arc<dyn Transport>;

            Self {
                tab,
                udp,
                conn,
                gate,
                responders,
            }
        }

        fn respond(&self, s: &Sender) {
            self.responders.lock().insert(s.addr, s.clone());
        }

        fn release(&self) {
            if let Some(ref rel) = self.gate.release {
                rel.cancel();
            }
        }

        fn admitted(&self) -> usize {
            self.tab.bond_state.lock().inbound.len()
        }

        fn free_slots(&self) -> usize {
            self.tab.bondslots.available_permits()
        }

        fn bonding_len(&self) -> usize {
            self.tab.bond_state.lock().bonding.len()
        }

        fn is_bonding(&self, id: NodeId) -> bool {
            self.tab.bond_state.lock().bonding.contains_key(&id)
        }

        fn bonded(&self, s: &Sender) -> bool {
            self.tab.db.node(s.id()).is_some()
        }

        async fn wait_for<F>(&self, timeout: Duration, what: &str, cond: F)
        where
            F: Fn() -> bool,
        {
            let deadline = tokio::time::Instant::now() + timeout;
            while !cond() {
                assert!(
                    tokio::time::Instant::now() < deadline,
                    "{what}: not reached within {timeout:?}"
                );
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        }

        async fn close_and_join(&self) {
            self.tab.close().await;
            self.release();
            tokio::time::timeout(Duration::from_secs(5), self.udp.tasks.wait())
                .await
                .expect("udp tasks did not exit");
            tokio::time::timeout(Duration::from_secs(5), self.tab.tasks.wait())
                .await
                .expect("table tasks did not exit");
        }
    }

    fn rpc_node_test_ids() -> (NodeId, NodeId) {
        let valid = must_hex_id(
            "79be667ef9dcbbac55a06295ce870b07029bfcdb2dce28d959f2815b16f81798\
             483ada7726a3c4655da4fbfc0e1108a8fd17b448a68554199c47d08ffb10d4b8",
        );
        let mut off = [0u8; 64];
        off[31] = 1;
        off[63] = 1;
        (valid, NodeId(off))
    }

    fn non_canonical_ids() -> [NodeId; 2] {
        let p = BigUint::parse_bytes(
            b"FFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFEFFFFFC2F",
            16,
        )
        .unwrap();
        let mut ids = [
            must_hex_id(
                "0000000000000000000000000000000000000000000000000000000000000001\
                 4218f20ae6c646b363db68605822fb14264ca8d2587fdd6fbc750d587e76a7ee",
            ),
            must_hex_id(
                "1fe1e5ef3fceb5c135ab7741333ce5a6e80d68167653f6b2b24bcbcfaaaff507\
                 0000000000000000000000000000000000000000000000000000000000000001",
            ),
        ];
        for (i, id) in ids.iter_mut().enumerate() {
            let slice = &mut id.0[i * 32..(i + 1) * 32];
            let v = BigUint::from_bytes_be(slice) + &p;
            let bytes = v.to_bytes_be();
            assert!(bytes.len() <= 32);
            slice.fill(0);
            slice[32 - bytes.len()..].copy_from_slice(&bytes);
        }
        ids
    }

    /// Port of Go `TestNodeFromRPCValidatesID`.
    #[test]
    fn node_from_rpc_validates_id() {
        let (valid_id, off_curve_id) = rpc_node_test_ids();
        let non_canon = non_canonical_ids();

        let v4 = |a, b, c, d| vec![a, b, c, d];
        let v6 = |s: &str| s.parse::<Ipv6Addr>().unwrap().octets().to_vec();

        let cases = [
            (
                "zero identity",
                NodeId::ZERO,
                v4(192, 0, 2, 1),
                30301,
                30303,
                false,
            ),
            (
                "off-curve",
                off_curve_id,
                v4(192, 0, 2, 1),
                30301,
                30303,
                false,
            ),
            (
                "non-canonical X",
                non_canon[0],
                v4(192, 0, 2, 1),
                30301,
                30303,
                false,
            ),
            (
                "non-canonical Y",
                non_canon[1],
                v4(192, 0, 2, 1),
                30301,
                30303,
                false,
            ),
            ("IPv4", valid_id, v4(192, 0, 2, 1), 30301, 30303, true),
            ("IPv6", valid_id, v6("2001:db8::1"), 30301, 30303, true),
            (
                "IPv4 loopback",
                valid_id,
                v4(127, 0, 0, 1),
                30301,
                30303,
                true,
            ),
            ("IPv6 loopback", valid_id, v6("::1"), 30301, 30303, true),
            (
                "IPv4 private",
                valid_id,
                v4(10, 0, 0, 1),
                30301,
                30303,
                true,
            ),
            ("IPv6 private", valid_id, v6("fd00::1"), 30301, 30303, true),
            ("zero TCP", valid_id, v4(192, 0, 2, 1), 30301, 0, true),
            (
                "IPv4 multicast",
                valid_id,
                v4(224, 0, 0, 1),
                30301,
                30303,
                false,
            ),
            (
                "IPv6 multicast",
                valid_id,
                v6("ff02::1"),
                30301,
                30303,
                false,
            ),
            (
                "IPv4 unspecified",
                valid_id,
                v4(0, 0, 0, 0),
                30301,
                30303,
                false,
            ),
            ("IPv6 unspecified", valid_id, v6("::"), 30301, 30303, false),
            ("zero UDP", valid_id, v4(192, 0, 2, 1), 0, 30303, false),
            // Empty / odd-length IP slices: Go `net.IP.IsMulticast()` and `IsUnspecified()`
            // are both false for lengths other than 4 or 16 (`p2p/discover/udp.go:124-140`).
            ("empty IP", valid_id, vec![], 30301, 30303, true),
            ("3-byte IP", valid_id, vec![192, 0, 2], 30301, 30303, true),
            (
                "5-byte IP",
                valid_id,
                vec![192, 0, 2, 1, 0],
                30301,
                30303,
                true,
            ),
            ("17-byte IP", valid_id, vec![0u8; 17], 30301, 30303, true),
            ("empty IP with zero UDP", valid_id, vec![], 0, 30303, false),
            (
                "IPv4-mapped IPv6 valid",
                valid_id,
                v6("::ffff:192.0.2.1"),
                30301,
                30303,
                true,
            ),
            (
                "IPv4-mapped IPv6 unspecified",
                valid_id,
                v6("::ffff:0.0.0.0"),
                30301,
                30303,
                false,
            ),
            (
                "IPv4-mapped IPv6 multicast",
                valid_id,
                v6("::ffff:224.0.0.1"),
                30301,
                30303,
                false,
            ),
        ];

        for (name, id, ip, udp, tcp, want) in cases {
            let got = node_from_rpc(&RpcNode { id, ip, udp, tcp });
            assert_eq!(got.is_some(), want, "case={name}");
        }

        // IPv4-mapped IPv6 normalizes to 4-byte IPv4 matching Go `ip.To4()`.
        let mapped = node_from_rpc(&RpcNode {
            id: valid_id,
            ip: v6("::ffff:192.0.2.1"),
            udp: 30301,
            tcp: 30303,
        })
        .unwrap();
        assert_eq!(mapped.ip, IpAddr::V4(Ipv4Addr::new(192, 0, 2, 1)));
    }

    #[test]
    fn expired_matches_go_time_unix_overflow() {
        assert!(expired(0));
        assert!(expired(u64::MAX));
        assert!(expired(i64::MAX as u64));
        assert!(expired((i64::MAX - GO_UNIX_TO_INTERNAL + 1) as u64));
        assert!(!expired((i64::MAX - GO_UNIX_TO_INTERNAL) as u64));
        assert!(!expired(future_expiration()));
    }

    struct BondRecorder {
        valid_id: NodeId,
        pings: Mutex<HashMap<NodeId, usize>>,
    }

    impl Transport for BondRecorder {
        fn ping(&self, id: NodeId, _addr: SocketAddr) -> BoxFuture<'_, Result<(), P2pError>> {
            *self.pings.lock().entry(id).or_default() += 1;
            Box::pin(async move {
                if id == self.valid_id {
                    Ok(())
                } else {
                    Err(DiscoverError::UnknownNode.into())
                }
            })
        }

        fn waitping(&self, id: NodeId) -> BoxFuture<'_, Result<(), P2pError>> {
            Box::pin(async move {
                if id == self.valid_id {
                    Ok(())
                } else {
                    Err(DiscoverError::UnknownNode.into())
                }
            })
        }

        fn findnode(
            &self,
            _id: NodeId,
            _addr: SocketAddr,
            _target: NodeId,
        ) -> BoxFuture<'_, (Vec<Node>, Option<P2pError>)> {
            Box::pin(async { (Vec::new(), Some(DiscoverError::UnknownNode.into())) })
        }

        fn close(&self) -> BoxFuture<'_, ()> {
            Box::pin(async {})
        }
    }

    /// Port of Go `TestFindnodeRejectsInvalidNeighborIDsBeforeBonding`.
    #[tokio::test]
    async fn findnode_rejects_invalid_neighbor_ids_before_bonding() {
        let u = TestUdp::new(false).await;
        let peer = Sender::new(40000);
        let (valid_id, off_curve_id) = rpc_node_test_ids();
        let non_canon = non_canonical_ids();
        let valid_rpc = RpcNode {
            id: valid_id,
            ip: vec![10, 0, 0, 2],
            udp: 30301,
            tcp: 30303,
        };

        let mut raw = Vec::with_capacity(BUCKET_SIZE);
        for i in 0..BUCKET_SIZE {
            let id = match i % 4 {
                1 => off_curve_id,
                2 => non_canon[0],
                3 => non_canon[1],
                _ => NodeId::ZERO,
            };
            raw.push(RpcNode {
                id,
                ip: vec![192, 0, 2, (i + 1) as u8],
                udp: 31000 + i as u16,
                tcp: 32000 + i as u16,
            });
        }
        raw[BUCKET_SIZE - 1] = valid_rpc.clone();

        let target = off_curve_id;
        let udp_c = Arc::clone(&u.udp);
        let peer_c = peer.clone();
        let raw_c = raw.clone();
        *u.conn.findnode_sent.lock() = Some(Arc::new(move |buf, _addr| {
            let (pkt, _, _) = decode_packet(&buf).unwrap();
            assert!(matches!(pkt, Packet::Findnode(f) if f.target == target));
            let u_send = Arc::clone(&udp_c);
            let p_send = peer_c.clone();
            let raw_send = raw_c.clone();
            tokio::spawn(async move {
                let step = max_neighbors();
                for chunk in raw_send.chunks(step) {
                    p_send
                        .deliver(
                            &u_send,
                            NEIGHBORS_PACKET,
                            &Neighbors {
                                nodes: chunk.to_vec(),
                                expiration: future_expiration(),
                            },
                        )
                        .await
                        .unwrap();
                }
            });
        }));

        let (found, err) = tokio::time::timeout(
            Duration::from_secs(5),
            u.udp.findnode(peer.id(), peer.addr, target),
        )
        .await
        .unwrap();
        assert!(err.is_none());
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].id, valid_id);

        let recorder = Arc::new(BondRecorder {
            valid_id,
            pings: Mutex::new(HashMap::new()),
        });
        let tab = Table::new(
            Arc::clone(&recorder) as Arc<dyn Transport>,
            u.tab.self_node().id,
            u.conn.local,
            "",
        );
        let bonded = tab.bondall(&found).await;
        assert_eq!(bonded.len(), 1);
        assert_eq!(bonded[0].id, valid_id);

        let counts = recorder.pings.lock().clone();
        for id in [NodeId::ZERO, off_curve_id, non_canon[0], non_canon[1]] {
            assert_eq!(counts.get(&id).copied().unwrap_or(0), 0);
            for field in [
                NODE_DB_DISCOVER_ROOT,
                NODE_DB_DISCOVER_PING,
                NODE_DB_DISCOVER_PONG,
            ] {
                assert!(!tab.db.has_raw_key(&make_key(id, field)).unwrap());
            }
        }
        assert!(!tab
            .db
            .has_raw_key(NODE_DB_DISCOVER_PING.as_bytes())
            .unwrap());
        assert!(!tab.db.has_raw_key(NODE_DB_VERSION_KEY).unwrap());
        assert_eq!(counts.get(&valid_id).copied().unwrap_or(0), 1);
        assert!(tab.db.node(valid_id).is_some());

        tab.close().await;
        u.close_and_join().await;
    }

    /// Port of Go `TestInboundBondingIsBounded`, `TestRepeatedIdentityDoesNotStarveOthers`,
    /// `TestIdentityIsAdmittedAgainAfterItsBondEnds`, and `TestQueuedBondsExitOnClose`.
    #[tokio::test]
    async fn inbound_bonding_limits_coalescing_and_close() {
        // 1. Bounded inbound permits
        {
            let u = TestUdp::new(true).await;
            let senders: Vec<Sender> = (0..MAX_INBOUND_BONDS + 20)
                .map(|i| Sender::new(40000 + i as u16))
                .collect();
            for (i, s) in senders.iter().enumerate() {
                s.deliver(&u.udp, PING_PACKET, &s.ping_pkt(u.conn.local))
                    .await
                    .unwrap();
                if i < MAX_INBOUND_BONDS {
                    assert_eq!(u.admitted(), i + 1);
                }
            }
            assert_eq!(u.conn.count_all(PONG_PACKET), senders.len());
            assert_eq!(u.admitted(), MAX_INBOUND_BONDS);
            u.wait_for(Duration::from_secs(5), "admitted bonds registered", || {
                u.bonding_len() == MAX_INBOUND_BONDS
            })
            .await;
            for s in &senders[MAX_INBOUND_BONDS..] {
                assert!(!u.is_bonding(s.id()));
            }
            // Closing table unblocks queued bonds immediately while parked ones keep slots.
            u.tab.close().await;
            u.wait_for(Duration::from_secs(5), "queued bonds exited", || {
                u.bonding_len() == MAX_BONDING_PING_PONGS
            })
            .await;
            assert_eq!(u.free_slots(), 0);
            u.close_and_join().await;
        }

        // 2. Repeated identity coalesces onto single permit
        {
            let u = TestUdp::new(true).await;
            let noisy = Sender::new(40000);
            for _ in 0..32 {
                noisy
                    .deliver(&u.udp, PING_PACKET, &noisy.ping_pkt(u.conn.local))
                    .await
                    .unwrap();
            }
            assert_eq!(u.admitted(), 1);
            let other = Sender::new(40001);
            u.respond(&other);
            other
                .deliver(&u.udp, PING_PACKET, &other.ping_pkt(u.conn.local))
                .await
                .unwrap();
            assert_eq!(u.admitted(), 2);
            u.wait_for(Duration::from_secs(5), "2 bonding", || u.bonding_len() == 2)
                .await;
            u.release();
            u.wait_for(Duration::from_secs(5), "other bonded", || u.bonded(&other))
                .await;
            u.wait_for(Duration::from_secs(5), "all permits released", || {
                u.admitted() == 0
            })
            .await;
            assert_eq!(u.conn.count(noisy.addr, PING_PACKET), 1);
            u.close_and_join().await;
        }

        // 3. Queued outbound bond fails on close with errClosed
        {
            let u = TestUdp::new(true).await;
            for i in 0..MAX_BONDING_PING_PONGS {
                let s = Sender::new(41000 + i as u16);
                s.deliver(&u.udp, PING_PACKET, &s.ping_pkt(u.conn.local))
                    .await
                    .unwrap();
            }
            u.wait_for(Duration::from_secs(5), "every slot held", || {
                u.free_slots() == 0
            })
            .await;

            let peer = Sender::new(50000);
            let tab_c = Arc::clone(&u.tab);
            let peer_id = peer.id();
            let peer_addr = peer.addr;
            let h = tokio::spawn(async move {
                tab_c
                    .bond(false, peer_id, peer_addr, peer_addr.port())
                    .await
            });
            u.wait_for(Duration::from_secs(5), "outbound registered", || {
                u.is_bonding(peer_id)
            })
            .await;

            u.tab.close().await;
            let (node, res) = tokio::time::timeout(Duration::from_secs(5), h)
                .await
                .unwrap()
                .unwrap();
            assert!(node.is_none());
            assert_eq!(
                res.unwrap_err().to_string(),
                DiscoverError::Closed.to_string()
            );
            assert_eq!(u.conn.count(peer.addr, PING_PACKET), 0);
            u.close_and_join().await;
        }
    }

    struct GatedNat {
        added: tokio::sync::Notify,
        deleting: tokio::sync::Notify,
        deleted: tokio::sync::Notify,
        release: CancellationToken,
    }

    impl fmt::Display for GatedNat {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str("gated")
        }
    }

    impl Nat for GatedNat {
        fn add_mapping(
            &self,
            _protocol: &str,
            _extport: u16,
            _intport: u16,
            _name: &str,
            _lifetime: Duration,
        ) -> BoxFuture<'_, Result<(), P2pError>> {
            self.added.notify_one();
            Box::pin(async { Ok(()) })
        }

        fn delete_mapping(
            &self,
            _protocol: &str,
            _extport: u16,
            _intport: u16,
        ) -> BoxFuture<'_, Result<(), P2pError>> {
            Box::pin(async move {
                self.deleting.notify_one();
                self.release.cancelled().await;
                self.deleted.notify_one();
                Ok(())
            })
        }

        fn external_ip(&self) -> BoxFuture<'_, Result<IpAddr, P2pError>> {
            Box::pin(async { Ok(IpAddr::V4(Ipv4Addr::new(203, 0, 113, 7))) })
        }
    }

    /// Port of Go `TestTableCloseWaitsForNATUnmapping` (`p2p/discover/udp_close_test.go`).
    #[tokio::test]
    async fn table_close_waits_for_nat_unmapping() {
        let key = SigningKey::random(&mut OsRng);
        let conn = FakeConn::new(SocketAddr::new(
            IpAddr::V4(Ipv4Addr::new(10, 0, 0, 1)),
            30303,
        ));
        let natm = Arc::new(GatedNat {
            added: tokio::sync::Notify::new(),
            deleting: tokio::sync::Notify::new(),
            deleted: tokio::sync::Notify::new(),
            release: CancellationToken::new(),
        });
        let added_fut = natm.added.notified();
        tokio::pin!(added_fut);
        added_fut.as_mut().enable();

        let (tab, _) = new_udp(key, conn, Some(Arc::clone(&natm) as Arc<dyn Nat>), "")
            .await
            .unwrap();
        tokio::time::timeout(Duration::from_secs(5), added_fut)
            .await
            .expect("NAT worker did not add mapping");

        let deleting_fut = natm.deleting.notified();
        let deleted_fut = natm.deleted.notified();
        tokio::pin!(deleting_fut);
        tokio::pin!(deleted_fut);
        deleting_fut.as_mut().enable();
        deleted_fut.as_mut().enable();

        let tab_c = Arc::clone(&tab);
        let close_handle = tokio::spawn(async move {
            tab_c.close().await;
        });

        tokio::time::timeout(Duration::from_secs(5), deleting_fut)
            .await
            .expect("NAT unmapping not attempted after close");
        tokio::time::sleep(Duration::from_millis(80)).await;
        assert!(
            !close_handle.is_finished(),
            "Close returned while NAT unmapping was still in progress"
        );

        natm.release.cancel();
        tokio::time::timeout(Duration::from_secs(5), deleted_fut)
            .await
            .expect("NAT mapping not removed after release");
        tokio::time::timeout(Duration::from_secs(5), close_handle)
            .await
            .unwrap()
            .unwrap();
    }

    /// Live loopback UDP discovery ping/pong roundtrip.
    #[tokio::test]
    async fn live_loopback_udp_ping_pong() {
        let k1 = SigningKey::random(&mut OsRng);
        let k2 = SigningKey::random(&mut OsRng);
        let t1 = listen_udp(k1, "127.0.0.1:0", None, "").await.unwrap();
        let t2 = listen_udp(k2, "127.0.0.1:0", None, "").await.unwrap();

        let (bonded, res) = t1
            .bond(
                false,
                t2.self_node().id,
                t2.self_node().udp_addr(),
                t2.self_node().tcp,
            )
            .await;
        res.expect("loopback UDP bond failed");
        assert_eq!(bonded.unwrap().id, t2.self_node().id);

        t1.close().await;
        t2.close().await;
    }

    /// Regression test (#113.1): partial `< 16` neighbors received before `respTimeout`
    /// MUST be returned by `findnode` and bonded by `Table::lookup` (matching Go `udp.go:305-324`
    /// and `table.go:258-270`).
    #[tokio::test]
    async fn live_loopback_lookup_bonds_partial_neighbors_on_timeout() {
        let k_a = SigningKey::random(&mut OsRng);
        let k_b = SigningKey::random(&mut OsRng);
        let k_c = SigningKey::random(&mut OsRng);
        let tab_a = listen_udp(k_a, "127.0.0.1:0", None, "").await.unwrap();
        let tab_b = listen_udp(k_b, "127.0.0.1:0", None, "").await.unwrap();
        let tab_c = listen_udp(k_c, "127.0.0.1:0", None, "").await.unwrap();

        let node_b = tab_b.self_node().clone();
        let node_c = tab_c.self_node().clone();

        // B bonds with C (so B has < 16 nodes in its table: only C + A after bonding).
        let (_, res_bc) = tab_b
            .bond(false, node_c.id, node_c.udp_addr(), node_c.tcp)
            .await;
        res_bc.expect("B->C bond");

        // A bonds with B only.
        let (_, res_ab) = tab_a
            .bond(false, node_b.id, node_b.udp_addr(), node_b.tcp)
            .await;
        res_ab.expect("A->B bond");

        // A looks up C: B returns partial (< 16) neighbors [C, A] and stops -> findnode hits
        // respTimeout, yet Table::lookup MUST still bond and return C.
        let found = tokio::time::timeout(
            Duration::from_secs(10),
            Arc::clone(&tab_a).lookup(node_c.id, false),
        )
        .await
        .expect("lookup timed out");
        assert!(
            found.iter().any(|n| n.id == node_c.id),
            "Table::lookup dropped partial neighbor C on timeout"
        );

        tab_a.close().await;
        tab_b.close().await;
        tab_c.close().await;
    }

    /// Regression test (#113.3 & #113.4): `expired()` matches Go's signed `int64` + sub-second
    /// semantics, and RLP decoders strictly reject extra list elements & trailing packet bytes.
    #[test]
    fn expired_signed_and_strict_rlp_decoding() {
        // Signed negative i64 timestamps must be expired.
        assert!(expired(u64::MAX));
        assert!(expired(1u64 << 63));
        assert!(expired(0));
        // Current whole second is before `SystemTime::now()` once subsec_nanos > 0.
        let now_dur = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
        if now_dur.subsec_nanos() > 0 {
            assert!(expired(now_dur.as_secs()));
        }
        assert!(!expired(now_dur.as_secs() + 60));

        // Extra element inside Ping list must fail.
        let mut extra_ping = Vec::new();
        let ep = RpcEndpoint {
            ip: vec![127, 0, 0, 1],
            udp: 30303,
            tcp: 30303,
        };
        let body_len = 4u64.length() + ep.length() + ep.length() + 100u64.length() + 99u64.length();
        Header {
            list: true,
            payload_length: body_len,
        }
        .encode(&mut extra_ping);
        4u64.encode(&mut extra_ping);
        ep.encode(&mut extra_ping);
        ep.encode(&mut extra_ping);
        100u64.encode(&mut extra_ping);
        99u64.encode(&mut extra_ping);
        let mut slice = extra_ping.as_slice();
        assert!(Ping::decode(&mut slice).is_err());

        // Trailing bytes after signed packet payload must fail decode_packet.
        let key = SigningKey::random(&mut OsRng);
        let pkt = Findnode {
            target: NodeId::ZERO,
            expiration: future_expiration(),
        };
        let mut raw = vec![0; HEAD_SIZE];
        raw.push(FINDNODE_PACKET);
        pkt.encode(&mut raw);
        raw.push(0x80); // trailing RLP byte
        let sig_hash = keccak256(&[&raw[HEAD_SIZE..]]);
        let sig = sign_hash(&sig_hash, &key).unwrap();
        raw[MAC_SIZE..HEAD_SIZE].copy_from_slice(&sig);
        let mac = keccak256(&[&raw[MAC_SIZE..]]);
        raw[..MAC_SIZE].copy_from_slice(&mac);
        assert!(decode_packet(&raw).is_err());
    }

    #[tokio::test]
    async fn wildcard_udp_listener_dual_stack_ipv4_and_ipv6() {
        let srv_key = SigningKey::random(&mut OsRng);
        let tab = listen_udp(srv_key.clone(), "0.0.0.0:0", None, "")
            .await
            .unwrap();
        let self_node = tab.self_node().clone();
        let port = self_node.udp;
        assert_ne!(port, 0);

        if self_node.ip.is_ipv6() {
            assert_eq!(self_node.ip, IpAddr::V6(Ipv6Addr::UNSPECIFIED));
            assert!(
                self_node.to_string().contains(&format!("@[::]:{port}")),
                "unexpected Self() enode: {}",
                self_node
            );

            // Both IPv6 [::1] and IPv4 127.0.0.1 peers can ping/pong the SAME dual-stack socket!
            let v6_peer = listen_udp(SigningKey::random(&mut OsRng), "[::1]:0", None, "")
                .await
                .unwrap();
            let v6_target = SocketAddr::new(IpAddr::V6(Ipv6Addr::LOCALHOST), port);
            let v6_net = Arc::clone(&v6_peer.net.read());
            v6_net
                .ping(self_node.id, v6_target)
                .await
                .expect("IPv6 [::1] ping against wildcard dual-stack listener must succeed");
            v6_peer.close().await;
        }

        let v4_peer = listen_udp(SigningKey::random(&mut OsRng), "127.0.0.1:0", None, "")
            .await
            .unwrap();
        let v4_target = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), port);
        let v4_net = Arc::clone(&v4_peer.net.read());
        v4_net
            .ping(self_node.id, v4_target)
            .await
            .expect("IPv4 127.0.0.1 ping against wildcard dual-stack listener must succeed");
        v4_peer.close().await;

        // ":0" empty-host wildcard also binds cleanly.
        let tab_colon = listen_udp(SigningKey::random(&mut OsRng), ":0", None, "")
            .await
            .unwrap();
        assert_ne!(tab_colon.self_node().udp, 0);
        tab_colon.close().await;
        tab.close().await;
    }
}
