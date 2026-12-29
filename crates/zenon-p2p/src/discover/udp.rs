//! UDP v4 discovery packets and their transport (`p2p/discover/udp.go`).
//!
//! `pending` (sync mutex) holds the requests waiting for a reply. Matchers run under it on the
//! read loop; it is a leaf lock and is never held across `.await`.

use std::future::Future;
use std::io;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use k256::ecdsa::SigningKey;
use tokio::net::UdpSocket;
use tokio::sync::oneshot;
use zenon_common::cancel::CancellationToken;
use zenon_common::crypto::keccak256;
use zenon_common::go_net::{
    go_listen, is_family_unavailable, is_only_ipv6, is_taken, opens_socket,
};
use zenon_common::logs::targets;
use zenon_common::rlp::{self, RlpError};
use zenon_common::sync::{Mutex, RwLock};
use zenon_common::zinfo;

use super::node::{
    ip_from_bytes, ip_to_bytes, normalize_ip, recover_node_id, sign_hash, Node, NodeId,
};
use super::relay::{check_relay, Network};
use super::table::{Config, Table};
use crate::legacy::nat::Nat;
use crate::message::{BoxFuture, RlpDecode, RlpEncode};
use crate::peer_error::P2pError;

/// Discovery protocol version stamped in ping packets and on the node database.
pub const VERSION: u64 = 4;

/// How long a PING or FINDNODE waits for its reply.
pub const RESP_TIMEOUT: Duration = Duration::from_millis(500);
/// Lifetime of the packets we sign.
pub const EXPIRATION: Duration = Duration::from_secs(20);

pub const PING_PACKET: u8 = 1;
pub const PONG_PACKET: u8 = 2;
pub const FINDNODE_PACKET: u8 = 3;
pub const NEIGHBORS_PACKET: u8 = 4;

/// Largest datagram discovery sends or accepts.
pub const MAX_PACKET_SIZE: usize = 1280;
/// Most records one NEIGHBORS datagram carries.
pub const MAX_NEIGHBORS: usize = 12;

pub const MAC_SIZE: usize = 32;
pub const SIG_SIZE: usize = 65;
pub const HEAD_SIZE: usize = MAC_SIZE + SIG_SIZE;

zenon_common::define_error! {
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub enum DiscoverError {
        PacketTooSmall => "discv4: packet smaller than 98 bytes",
        PacketTooLarge => "discv4: packet larger than 1280 bytes",
        BadHash => "discv4: invalid packet MAC",
        Timeout => "discv4: response timed out",
        /// The PING was sent and stayed unanswered: the only evidence that a peer is dead.
        PongTimeout => "discv4: response timed out: no pong",
        Send(cause: String) => "discv4: sending packet: {cause}",
        InvalidPingTarget => "discv4: invalid ping target",
        InvalidBondTarget => "discv4: invalid bond target",
        Closed => "p2p: server stopped",
        NodeDbFull => "legacy nodedb: at capacity with no evictable entry",
        NodeDbClosed => "legacy nodedb: closed",
        InvalidBondEndpoint => "legacy nodedb: invalid bond endpoint",
    }
}

impl From<DiscoverError> for P2pError {
    fn from(err: DiscoverError) -> Self {
        P2pError::other(err.to_string())
    }
}

/// Skips well-formed elements a newer peer appended to a packet.
fn skip_extra_elements(payload: &mut &[u8]) -> Result<(), RlpError> {
    while !payload.is_empty() {
        let header = rlp::decode_header(payload)?;
        *payload = &payload[header.payload_len..];
    }
    Ok(())
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RpcEndpoint {
    pub ip: Vec<u8>,
    pub udp: u16,
    pub tcp: u16,
}

impl RlpEncode for RpcEndpoint {
    fn rlp_encode(&self, out: &mut Vec<u8>) {
        let mut body = Vec::with_capacity(rlp::bytes_encoded_len(&self.ip) + 6);
        rlp::encode_bytes(&self.ip, &mut body);
        rlp::encode_u64(u64::from(self.udp), &mut body);
        rlp::encode_u64(u64::from(self.tcp), &mut body);
        rlp::encode_list_header(body.len(), out);
        out.extend_from_slice(&body);
    }
}

impl RlpDecode for RpcEndpoint {
    fn rlp_decode(buf: &mut &[u8]) -> Result<Self, RlpError> {
        let mut payload = rlp::decode_list_payload(buf)?;
        let ip = rlp::decode_bytes(&mut payload)?.to_vec();
        let udp = u16::rlp_decode(&mut payload)?;
        let tcp = u16::rlp_decode(&mut payload)?;
        if !payload.is_empty() {
            return Err(RlpError::TrailingBytes);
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

impl RpcNode {
    /// Reports whether the record has a 4- or 16-byte IP and a canonical on-curve identity.
    fn is_valid(&self) -> bool {
        matches!(self.ip.len(), 4 | 16) && self.id.pubkey().is_ok()
    }
}

impl RlpEncode for RpcNode {
    fn rlp_encode(&self, out: &mut Vec<u8>) {
        let mut body = Vec::with_capacity(rlp::bytes_encoded_len(&self.ip) + 6 + 66);
        rlp::encode_bytes(&self.ip, &mut body);
        rlp::encode_u64(u64::from(self.udp), &mut body);
        rlp::encode_u64(u64::from(self.tcp), &mut body);
        self.id.rlp_encode(&mut body);
        rlp::encode_list_header(body.len(), out);
        out.extend_from_slice(&body);
    }
}

impl RlpDecode for RpcNode {
    fn rlp_decode(buf: &mut &[u8]) -> Result<Self, RlpError> {
        let mut payload = rlp::decode_list_payload(buf)?;
        let ip = rlp::decode_bytes(&mut payload)?.to_vec();
        let udp = u16::rlp_decode(&mut payload)?;
        let tcp = u16::rlp_decode(&mut payload)?;
        let id = NodeId::rlp_decode(&mut payload)?;
        if !payload.is_empty() {
            return Err(RlpError::TrailingBytes);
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

impl RlpEncode for Ping {
    fn rlp_encode(&self, out: &mut Vec<u8>) {
        let mut body = Vec::with_capacity(64);
        rlp::encode_u64(self.version, &mut body);
        self.from.rlp_encode(&mut body);
        self.to.rlp_encode(&mut body);
        rlp::encode_u64(self.expiration, &mut body);
        rlp::encode_list_header(body.len(), out);
        out.extend_from_slice(&body);
    }
}

impl RlpDecode for Ping {
    fn rlp_decode(buf: &mut &[u8]) -> Result<Self, RlpError> {
        let mut payload = rlp::decode_list_payload(buf)?;
        let version = rlp::decode_u64(&mut payload)?;
        let from = RpcEndpoint::rlp_decode(&mut payload)?;
        let to = RpcEndpoint::rlp_decode(&mut payload)?;
        let expiration = rlp::decode_u64(&mut payload)?;
        skip_extra_elements(&mut payload)?;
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

impl RlpEncode for Pong {
    fn rlp_encode(&self, out: &mut Vec<u8>) {
        let mut body = Vec::with_capacity(64 + self.reply_tok.len());
        self.to.rlp_encode(&mut body);
        rlp::encode_bytes(&self.reply_tok, &mut body);
        rlp::encode_u64(self.expiration, &mut body);
        rlp::encode_list_header(body.len(), out);
        out.extend_from_slice(&body);
    }
}

impl RlpDecode for Pong {
    fn rlp_decode(buf: &mut &[u8]) -> Result<Self, RlpError> {
        let mut payload = rlp::decode_list_payload(buf)?;
        let to = RpcEndpoint::rlp_decode(&mut payload)?;
        let reply_tok = rlp::decode_fixed_bytes::<MAC_SIZE>(&mut payload)?.to_vec();
        let expiration = rlp::decode_u64(&mut payload)?;
        skip_extra_elements(&mut payload)?;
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

impl RlpEncode for Findnode {
    fn rlp_encode(&self, out: &mut Vec<u8>) {
        let mut body = Vec::with_capacity(80);
        self.target.rlp_encode(&mut body);
        rlp::encode_u64(self.expiration, &mut body);
        rlp::encode_list_header(body.len(), out);
        out.extend_from_slice(&body);
    }
}

impl RlpDecode for Findnode {
    fn rlp_decode(buf: &mut &[u8]) -> Result<Self, RlpError> {
        let mut payload = rlp::decode_list_payload(buf)?;
        let target = NodeId::rlp_decode(&mut payload)?;
        let expiration = rlp::decode_u64(&mut payload)?;
        skip_extra_elements(&mut payload)?;
        Ok(Self { target, expiration })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Neighbors {
    pub nodes: Vec<RpcNode>,
    pub expiration: u64,
}

impl RlpEncode for Neighbors {
    fn rlp_encode(&self, out: &mut Vec<u8>) {
        let mut nodes_body = Vec::with_capacity(self.nodes.len() * 92);
        for n in &self.nodes {
            n.rlp_encode(&mut nodes_body);
        }
        let mut body =
            Vec::with_capacity(rlp::list_header_len(nodes_body.len()) + nodes_body.len() + 9);
        rlp::encode_list_header(nodes_body.len(), &mut body);
        body.extend_from_slice(&nodes_body);
        rlp::encode_u64(self.expiration, &mut body);
        rlp::encode_list_header(body.len(), out);
        out.extend_from_slice(&body);
    }
}

impl RlpDecode for Neighbors {
    fn rlp_decode(buf: &mut &[u8]) -> Result<Self, RlpError> {
        let mut payload = rlp::decode_list_payload(buf)?;
        let mut nodes_buf = rlp::decode_list_payload(&mut payload)?;
        let mut nodes = Vec::new();
        while !nodes_buf.is_empty() {
            let entry = nodes_buf;
            rlp::decode_list_payload(&mut nodes_buf)?;
            let mut entry = &entry[..entry.len() - nodes_buf.len()];
            // One unusable record does not spoil the others.
            if let Ok(node) = RpcNode::rlp_decode(&mut entry) {
                if node.is_valid() {
                    nodes.push(node);
                }
            }
        }
        let expiration = rlp::decode_u64(&mut payload)?;
        skip_extra_elements(&mut payload)?;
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

/// Converts a record relayed by the discovery peer at `sender`, unless that peer may not name
/// its endpoint (see [`check_relay`]).
pub(crate) fn relayed_node(sender: IpAddr, rn: &RpcNode, attached: &[Network]) -> Option<Node> {
    let ip = ip_from_bytes(&rn.ip).ok()?;
    check_relay(sender, ip, rn.udp, attached).ok()?;
    Some(Node::new(rn.id, ip, rn.udp, rn.tcp))
}

/// Encodes and signs a UDP v4 discovery packet (`discover.encodePacket`).
pub fn encode_packet<T: RlpEncode>(
    priv_key: &SigningKey,
    ptype: u8,
    req: &T,
) -> Result<Vec<u8>, P2pError> {
    let mut packet = Vec::with_capacity(HEAD_SIZE + 1 + 128);
    packet.resize(HEAD_SIZE, 0);
    packet.push(ptype);
    req.rlp_encode(&mut packet);
    if packet.len() > MAX_PACKET_SIZE {
        return Err(DiscoverError::PacketTooLarge.into());
    }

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
    if buf.len() > MAX_PACKET_SIZE {
        return Err(DiscoverError::PacketTooLarge.into());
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
        PING_PACKET => Packet::Ping(Ping::rlp_decode(&mut payload)?),
        PONG_PACKET => Packet::Pong(Pong::rlp_decode(&mut payload)?),
        FINDNODE_PACKET => Packet::Findnode(Findnode::rlp_decode(&mut payload)?),
        NEIGHBORS_PACKET => Packet::Neighbors(Neighbors::rlp_decode(&mut payload)?),
        other => return Err(P2pError::other(format!("unknown type: {other}"))),
    };
    if !payload.is_empty() {
        return Err(P2pError::Rlp(RlpError::TrailingBytes));
    }
    Ok((pkt, from_id, mac))
}

fn unix_secs(at: SystemTime) -> u64 {
    at.duration_since(UNIX_EPOCH).unwrap_or_default().as_secs()
}

/// Compares a packet's expiration, a signed Unix time, with `now` in whole seconds.
pub(crate) fn expired(ts: u64, now: SystemTime) -> bool {
    (ts as i64) < unix_secs(now) as i64
}

/// The expiration of a packet signed at `now`.
pub(crate) fn expiration(now: SystemTime) -> u64 {
    unix_secs(now + EXPIRATION)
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

/// What discovery listens on.
pub(crate) struct UdpSockets {
    socket: UdpSocket,
    /// The same port of IPv4, where the system keeps a socket for `[::]` from taking that. Go
    /// changes the socket instead, which we have no means for before it is bound.
    pub(super) ipv4: Option<UdpSocket>,
    pub(crate) local: SocketAddr,
}

impl UdpSockets {
    /// The sockets for an address of [`go_listen`].
    async fn bind(addr: SocketAddr) -> io::Result<Self> {
        let socket = UdpSocket::bind(addr).await?;
        if addr.ip() == Ipv6Addr::UNSPECIFIED && is_only_ipv6(&socket)? {
            return Self::with_ipv4(socket, addr.port() == 0, UdpSocket::bind, opens_socket).await;
        }
        let local = socket.local_addr()?;
        Ok(Self {
            socket,
            ipv4: None,
            local,
        })
    }

    /// The socket of IPv6 with one for IPv4, for which it changes its port if it may.
    pub(super) async fn with_ipv4<F>(
        mut socket: UdpSocket,
        any_port: bool,
        bind: impl Fn(SocketAddr) -> F,
        opens: impl Fn(IpAddr) -> bool,
    ) -> io::Result<Self>
    where
        F: Future<Output = io::Result<UdpSocket>>,
    {
        // Kept for as long as this takes, or the system may give the same port again.
        let mut tried = Vec::new();
        loop {
            let local = socket.local_addr()?;
            let ip = Ipv4Addr::UNSPECIFIED;
            let ipv4 = match bind((ip, local.port()).into()).await {
                // Go does without IPv4, too, on a machine that has none (`favoriteAddrFamily`). The
                // error can be one that `is_taken` knows, so this comes first.
                Err(err) if is_family_unavailable(&err, ip.into(), &opens) => None,
                // For any port, the system only looked for one that is free for IPv6.
                Err(err) if is_taken(&err) && any_port && tried.len() < 16 => {
                    tried.push(socket);
                    socket = UdpSocket::bind((local.ip(), 0)).await?;
                    continue;
                }
                bound => Some(bound?),
            };
            return Ok(Self {
                socket,
                ipv4,
                local,
            });
        }
    }

    async fn recv_from(&self, buf: &mut [u8]) -> io::Result<(usize, SocketAddr)> {
        let Some(ipv4) = &self.ipv4 else {
            return self.socket.recv_from(buf).await;
        };
        loop {
            // In random order, so neither has to wait until the other has nothing left.
            let ready = tokio::select! {
                ready = self.socket.readable() => ready.map(|()| &self.socket),
                ready = ipv4.readable() => ready.map(|()| ipv4),
            }?;
            match ready.try_recv_from(buf) {
                Err(err) if err.kind() == io::ErrorKind::WouldBlock => {}
                received => return received,
            }
        }
    }

    async fn send_to(&self, buf: &[u8], addr: SocketAddr) -> io::Result<usize> {
        match (addr, &self.ipv4) {
            (SocketAddr::V4(_), Some(ipv4)) => ipv4.send_to(buf, addr).await,
            // Dual-stack AF_INET6 sockets require IPv4 destinations to be passed as
            // IPv4-mapped IPv6 addresses (`::ffff:a.b.c.d`) on Unix/macOS.
            (SocketAddr::V4(v4), None) if self.local.is_ipv6() => {
                let mapped = (v4.ip().to_ipv6_mapped(), v4.port());
                self.socket.send_to(buf, mapped).await
            }
            _ => self.socket.send_to(buf, addr).await,
        }
    }
}

struct RealUdpConn {
    socket: RwLock<Option<Arc<UdpSockets>>>,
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
            let sock = self.socket.read().clone();
            let Some(sock) = sock else {
                return Err(io::Error::new(io::ErrorKind::BrokenPipe, "socket closed"));
            };
            tokio::select! {
                biased;
                _ = self.closed.cancelled() => Err(io::Error::new(io::ErrorKind::BrokenPipe, "socket closed")),
                res = sock.send_to(buf, addr) => res,
            }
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

/// Inspects a reply and its canonical source endpoint; `true` completes the request.
type ReplyMatcher = Box<dyn FnMut(SocketAddr, &Packet) -> bool + Send>;

struct PendingReply {
    key: u64,
    from: NodeId,
    ptype: u8,
    matcher: ReplyMatcher,
    done: oneshot::Sender<SocketAddr>,
}

/// Requests waiting for a signed reply, keyed by sender identity and packet type.
#[derive(Default)]
struct PendingSet {
    closed: bool,
    next_key: u64,
    list: Vec<PendingReply>,
}

/// One registered request. Dropping it withdraws the matcher.
pub(crate) struct PendingGuard<'a> {
    set: &'a Mutex<PendingSet>,
    key: u64,
    done: oneshot::Receiver<SocketAddr>,
    outcome: Option<Result<SocketAddr, DiscoverError>>,
}

impl PendingGuard<'_> {
    /// Waits until the matcher completed the request, and returns the source of the completing
    /// reply, or until `timeout` passed or discovery closed.
    pub(crate) async fn wait(&mut self, timeout: Duration) -> Result<SocketAddr, DiscoverError> {
        if let Some(outcome) = &self.outcome {
            return outcome.clone();
        }
        let Ok(done) = tokio::time::timeout(timeout, &mut self.done).await else {
            return Err(DiscoverError::Timeout);
        };
        let outcome = done.map_err(|_| DiscoverError::Closed);
        self.outcome.insert(outcome).clone()
    }
}

impl Drop for PendingGuard<'_> {
    fn drop(&mut self) {
        self.set.lock().list.retain(|p| p.key != self.key);
    }
}

/// Signs and sends discovery packets on one socket and matches replies to requests.
pub(crate) struct UdpTransport {
    conn: Arc<dyn UdpConn>,
    priv_key: SigningKey,
    pending: Mutex<PendingSet>,
}

/// Binds the discovery socket. `SO_BROADCAST` must stay off, as it is by default: where the
/// attached networks are not known (see [`super::networks`]), a relayed record can name a broadcast
/// address, and the operating system then refuses to send there.
pub(crate) async fn bind_udp_socket(laddr: &str) -> io::Result<UdpSockets> {
    go_listen("udp", laddr, UdpSockets::bind).await
}

/// Starts listening for UDP v4 discovery packets on `laddr` and returns the routing [`Table`]
/// (`discover.ListenUDP`). `tcp_port` is where we accept peers, 0 if that is the UDP port. `seeds`
/// are where lookups start and never leave the identity store.
pub async fn listen_udp(
    priv_key: SigningKey,
    laddr: &str,
    tcp_port: u16,
    natm: Option<Arc<dyn Nat>>,
    node_db_path: &str,
    seeds: &[Node],
) -> Result<Arc<Table>, P2pError> {
    let socket = bind_udp_socket(laddr).await?;
    listen_on(socket, priv_key, tcp_port, natm, node_db_path, seeds).await
}

/// As [`listen_udp`], on a socket of [`bind_udp_socket`].
pub(crate) async fn listen_on(
    socket: UdpSockets,
    priv_key: SigningKey,
    tcp_port: u16,
    natm: Option<Arc<dyn Nat>>,
    node_db_path: &str,
    seeds: &[Node],
) -> Result<Arc<Table>, P2pError> {
    let local = socket.local;
    let conn = Arc::new(RealUdpConn {
        socket: RwLock::new(Some(Arc::new(socket))),
        local,
        closed: CancellationToken::new(),
    });
    let tab = Table::start(Config {
        tcp_port,
        seeds: seeds.to_vec(),
        ..Config::new(priv_key, conn, natm, node_db_path)
    })
    .await?;
    zinfo!(target: targets::P2P, node = %tab.self_node(), "Listening for discovery UDP");
    Ok(tab)
}

impl UdpTransport {
    pub(crate) fn new(conn: Arc<dyn UdpConn>, priv_key: SigningKey) -> Self {
        Self {
            conn,
            priv_key,
            pending: Mutex::new(PendingSet::default()),
        }
    }

    pub(crate) async fn recv_from(&self, buf: &mut [u8]) -> io::Result<(usize, SocketAddr)> {
        self.conn.recv_from(buf).await
    }

    /// Registers `matcher` for `ptype` packets signed by `from`. It runs under the
    /// `pending` lock, so it must not block or call back into discovery.
    pub(crate) fn register_pending<F>(
        &self,
        from: NodeId,
        ptype: u8,
        matcher: F,
    ) -> PendingGuard<'_>
    where
        F: FnMut(SocketAddr, &Packet) -> bool + Send + 'static,
    {
        let (tx, rx) = oneshot::channel();
        let mut set = self.pending.lock();
        let key = set.next_key;
        set.next_key += 1;
        if !set.closed {
            set.list.push(PendingReply {
                key,
                from,
                ptype,
                matcher: Box::new(matcher),
                done: tx,
            });
        }
        PendingGuard {
            set: &self.pending,
            key,
            done: rx,
            outcome: None,
        }
    }

    /// Offers a reply to every request pending for its sender and type.
    pub(crate) fn dispatch_reply(&self, from: NodeId, source: SocketAddr, ptype: u8, pkt: &Packet) {
        let mut set = self.pending.lock();
        let mut i = 0;
        while i < set.list.len() {
            let p = &mut set.list[i];
            if p.from == from && p.ptype == ptype && (p.matcher)(source, pkt) {
                let _ = set.list.remove(i).done.send(source);
            } else {
                i += 1;
            }
        }
    }

    /// Signs a packet and returns it with its MAC, which a PONG echoes.
    pub(crate) fn seal<T: RlpEncode>(
        &self,
        ptype: u8,
        req: &T,
    ) -> Result<(Vec<u8>, [u8; MAC_SIZE]), DiscoverError> {
        let packet = encode_packet(&self.priv_key, ptype, req)
            .map_err(|err| DiscoverError::Send(err.to_string()))?;
        let mut mac = [0; MAC_SIZE];
        mac.copy_from_slice(&packet[..MAC_SIZE]);
        Ok((packet, mac))
    }

    pub(crate) async fn send(&self, to: SocketAddr, packet: &[u8]) -> Result<(), DiscoverError> {
        match self.conn.send_to(packet, to).await {
            Ok(_) => Ok(()),
            Err(err) => Err(DiscoverError::Send(err.to_string())),
        }
    }

    /// Sends a reply. Datagrams get lost anyway, so a failure is not reported.
    pub(crate) async fn reply<T: RlpEncode>(&self, to: SocketAddr, ptype: u8, reply: &T) {
        if let Ok((packet, _)) = self.seal(ptype, reply) {
            let _ = self.send(to, &packet).await;
        }
    }

    /// Fails every pending request and closes the socket.
    pub(crate) fn close(&self) {
        {
            let mut pending = self.pending.lock();
            pending.closed = true;
            pending.list.clear();
        }
        self.conn.close();
    }

    /// Number of requests waiting for a `ptype` packet from `from`.
    #[cfg(test)]
    pub(crate) fn pending(&self, from: NodeId, ptype: u8) -> usize {
        let set = self.pending.lock();
        let waiting = set.list.iter();
        waiting
            .filter(|p| p.from == from && p.ptype == ptype)
            .count()
    }
}

#[cfg(test)]
mod tests {
    use super::super::testing::{non_canonical_ids, off_curve_id, random_id, record};
    use super::*;
    use crate::config::generate_key;

    /// Signs `body`, the raw RLP payload of a packet.
    struct RawBody(Vec<u8>);

    impl RlpEncode for RawBody {
        fn rlp_encode(&self, out: &mut Vec<u8>) {
            out.extend_from_slice(&self.0);
        }
    }

    fn rlp_list(items: &[Vec<u8>]) -> Vec<u8> {
        let body = items.concat();
        let mut out = Vec::new();
        rlp::encode_list_header(body.len(), &mut out);
        out.extend_from_slice(&body);
        out
    }

    fn decode_raw(ptype: u8, body: Vec<u8>) -> Result<Packet, P2pError> {
        let raw = encode_packet(&generate_key(), ptype, &RawBody(body)).unwrap();
        decode_packet(&raw).map(|(pkt, _, _)| pkt)
    }

    /// Go `decodePingRLP`, `decodePongRLP`, `decodeFindNodeRLP` and `decodeNeighborsRLP`
    /// ignore well-formed trailing list elements and nothing else.
    #[test]
    fn packets_tolerate_trailing_elements_only() {
        let ep = RpcEndpoint {
            ip: vec![127, 0, 0, 1],
            udp: 30303,
            tcp: 30303,
        }
        .rlp_to_vec();
        let exp = expiration(SystemTime::now()).rlp_to_vec();
        let bytes = |b: &[u8]| {
            let mut out = Vec::new();
            rlp::encode_bytes(b, &mut out);
            out
        };
        let packets = [
            (
                PING_PACKET,
                vec![4u64.rlp_to_vec(), ep.clone(), ep.clone(), exp.clone()],
            ),
            (PONG_PACKET, vec![ep.clone(), bytes(&[7; 32]), exp.clone()]),
            (FINDNODE_PACKET, vec![bytes(&[9; 64]), exp.clone()]),
            (NEIGHBORS_PACKET, vec![rlp_list(&[]), exp.clone()]),
        ];
        for (ptype, items) in packets {
            let with = |extra: &[&[u8]]| {
                let mut all = items.clone();
                all.extend(extra.iter().map(|e| e.to_vec()));
                rlp_list(&all)
            };
            assert!(decode_raw(ptype, with(&[])).is_ok(), "type {ptype}");
            assert!(
                decode_raw(ptype, with(&[&[0x05], &[0xc2, 0x01, 0x02]])).is_ok(),
                "type {ptype}: extra elements"
            );
            assert!(
                decode_raw(ptype, with(&[&[0x81, 0x05]])).is_err(),
                "type {ptype}: malformed extra element"
            );
            let mut trailing = with(&[]);
            trailing.push(0x80);
            assert!(
                decode_raw(ptype, trailing).is_err(),
                "type {ptype}: bytes after the packet"
            );
        }
        // The reply token is a MAC, so any other length is malformed.
        for len in [0, 31, 33] {
            let body = rlp_list(&[ep.clone(), bytes(&vec![7; len]), exp.clone()]);
            assert!(decode_raw(PONG_PACKET, body).is_err(), "{len}-byte token");
        }
    }

    /// Go `decodeNeighborsRLP` drops a record it cannot use and keeps the others; only an
    /// entry that is not an RLP list spoils the packet.
    #[test]
    fn neighbors_skip_unusable_records() {
        let good = [record(vec![8, 8, 8, 8], 30303), record(vec![1; 16], 0)];
        let off_curve = off_curve_id();
        let raw_record = |ip: &[u8], udp: u64, tcp: u64, id: &[u8], extra: bool| {
            let mut items = vec![Vec::new(), udp.rlp_to_vec(), tcp.rlp_to_vec(), Vec::new()];
            rlp::encode_bytes(ip, &mut items[0]);
            rlp::encode_bytes(id, &mut items[3]);
            if extra {
                items.push(vec![0x01]);
            }
            rlp_list(&items)
        };
        let id = random_id();
        let bad = [
            raw_record(&[], 1, 1, &id.0, false),
            raw_record(&[8, 8, 8], 1, 1, &id.0, false),
            raw_record(&[8; 17], 1, 1, &id.0, false),
            raw_record(&[8; 4], 0x1_0000, 1, &id.0, false),
            raw_record(&[8; 4], 1, 0x1_0000, &id.0, false),
            raw_record(&[8; 4], 1, 1, &off_curve.0, false),
            raw_record(&[8; 4], 1, 1, &NodeId::ZERO.0, false),
            raw_record(&[8; 4], 1, 1, &non_canonical_ids()[0].0, false),
            raw_record(&[8; 4], 1, 1, &id.0[..63], false),
            raw_record(&[8; 4], 1, 1, &id.0, true),
            rlp_list(&[]),
        ];
        let exp = expiration(SystemTime::now()).rlp_to_vec();
        for entry in &bad {
            let nodes = rlp_list(&[good[0].rlp_to_vec(), entry.clone(), good[1].rlp_to_vec()]);
            let pkt = decode_raw(NEIGHBORS_PACKET, rlp_list(&[nodes, exp.clone()])).unwrap();
            let Packet::Neighbors(got) = pkt else {
                panic!("not a neighbors packet");
            };
            assert_eq!(got.nodes, good, "entry {entry:02x?}");
        }
        let nodes = rlp_list(&[good[0].rlp_to_vec(), vec![0x05]]);
        assert!(decode_raw(NEIGHBORS_PACKET, rlp_list(&[nodes, exp])).is_err());
    }

    /// Go `isExpired` compares whole seconds as a signed integer.
    #[test]
    fn expiration_is_compared_in_whole_seconds() {
        let now = UNIX_EPOCH + Duration::from_millis(1_700_000_000_999);
        assert!(!expired(1_700_000_000, now));
        assert!(expired(1_699_999_999, now));
        assert!(expired(0, now));
        assert!(expired(1 << 63, now));
        assert!(expired(u64::MAX, now));
        assert!(!expired(i64::MAX as u64, now));
    }

    #[test]
    fn packet_size_limits() {
        let key = generate_key();
        let largest = record(vec![0xff; 16], u16::MAX);
        let mut reply = Neighbors {
            nodes: vec![largest.clone(); MAX_NEIGHBORS],
            expiration: u64::MAX,
        };
        assert!(encode_packet(&key, NEIGHBORS_PACKET, &reply).is_ok());
        reply.nodes.push(largest);
        assert!(encode_packet(&key, NEIGHBORS_PACKET, &reply).is_err());

        // HEAD_SIZE + type byte + payload == 1280.
        let full = encode_packet(&key, PING_PACKET, &RawBody(vec![0; 1182])).unwrap();
        assert_eq!(full.len(), MAX_PACKET_SIZE);
        assert!(encode_packet(&key, PING_PACKET, &RawBody(vec![0; 1183])).is_err());
        let mut long = full;
        long.push(0);
        assert_eq!(
            decode_packet(&long).unwrap_err().to_string(),
            DiscoverError::PacketTooLarge.to_string()
        );
    }
}
