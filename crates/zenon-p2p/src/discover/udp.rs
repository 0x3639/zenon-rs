//! UDP v4 discovery wire protocol and event loops (`p2p/discover/udp.go`).
//!
//! Locking discipline (`OWNERSHIP.tsv` row 35):
//! - `pending` (sync mutex) holds the requests waiting for a reply. Matchers run under it on
//!   the read loop; it is a leaf lock and is never held across `.await`.
//! - `close()` cancels the transport, closes the UDP socket, and awaits NAT port-mapping
//!   unmapping before returning.

use std::collections::HashSet;
use std::io;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, SocketAddrV6};
use std::sync::{Arc, OnceLock, Weak};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use k256::ecdsa::SigningKey;
use tokio::net::UdpSocket;
use tokio::sync::{oneshot, Mutex as AsyncMutex};
use tokio::task::JoinHandle;
use tokio::time::{interval_at, Instant};
use zenon_common::cancel::CancellationToken;
use zenon_common::crypto::keccak256;
use zenon_common::logs::targets;
use zenon_common::rlp::{self, RlpError};
use zenon_common::sync::{Mutex, RwLock};
use zenon_common::{zdebug, zinfo};

use super::database::{NodeDb, NODE_DB_NODE_EXPIRATION};
use super::node::{
    ip_from_bytes, ip_to_bytes, normalize_ip, privkey_id, recover_node_id, sign_hash, Node, NodeId,
};
use super::relay::check_relay;
use super::table::{Table, TaskCounter, Transport, BUCKET_SIZE};
use crate::legacy::nat::{self, Nat};
use crate::message::{BoxFuture, RlpDecode, RlpEncode};
use crate::peer_error::P2pError;

/// Discovery protocol version stamped in ping packets and on the node database.
pub const VERSION: u64 = 4;

pub const RESP_TIMEOUT: Duration = Duration::from_millis(500);
pub const SEND_TIMEOUT: Duration = Duration::from_millis(500);
pub const EXPIRATION: Duration = Duration::from_secs(20);
pub const REFRESH_INTERVAL: Duration = Duration::from_secs(30 * 60);
/// How often stale identities are expired.
const EXPIRE_INTERVAL: Duration = Duration::from_secs(60 * 60);
/// How often changes to the identity store are persisted.
const FLUSH_INTERVAL: Duration = Duration::from_secs(5);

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
        PacketTooSmall => "too small",
        PacketTooLarge => "too large",
        BadHash => "bad hash",
        Expired => "expired",
        BadVersion => "version mismatch",
        UnsolicitedReply => "unsolicited reply",
        UnknownNode => "unknown node",
        Timeout => "RPC timeout",
        Closed => "socket closed",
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
fn relayed_node(sender: IpAddr, rn: &RpcNode) -> Option<Node> {
    let ip = ip_from_bytes(&rn.ip).ok()?;
    check_relay(sender, ip, rn.udp).ok()?;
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

/// Compares a packet's expiration, a signed Unix time, with `now` in whole seconds.
fn expired_at(ts: u64, now: SystemTime) -> bool {
    let now = now.duration_since(UNIX_EPOCH).unwrap_or_default().as_secs();
    (ts as i64) < now as i64
}

fn expired(ts: u64) -> bool {
    expired_at(ts, SystemTime::now())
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
    socket: RwLock<Option<Arc<UdpSocket>>>,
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

/// Inspects a reply and its canonical source endpoint; `true` completes the request.
type ReplyMatcher = Box<dyn FnMut(SocketAddr, &Packet) -> bool + Send>;

struct PendingReply {
    key: u64,
    from: NodeId,
    ptype: u8,
    matcher: ReplyMatcher,
    done: oneshot::Sender<()>,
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
    done: oneshot::Receiver<()>,
}

impl PendingGuard<'_> {
    /// Waits until the matcher completed the request, `timeout` passed or discovery closed.
    async fn wait(&mut self, timeout: Duration) -> Result<(), DiscoverError> {
        match tokio::time::timeout(timeout, &mut self.done).await {
            Ok(Ok(())) => Ok(()),
            Ok(Err(_)) => Err(DiscoverError::Closed),
            Err(_) => Err(DiscoverError::Timeout),
        }
    }
}

impl Drop for PendingGuard<'_> {
    fn drop(&mut self) {
        self.set.lock().list.retain(|p| p.key != self.key);
    }
}

/// UDP v4 discovery transport (`OWNERSHIP.tsv` row 35, `discover.udp`).
pub struct UdpTransport {
    conn: Arc<dyn UdpConn>,
    priv_key: SigningKey,
    self_id: NodeId,
    our_endpoint: RpcEndpoint,
    pending: Mutex<PendingSet>,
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
    let addr = SocketAddr::new(IpAddr::V6(Ipv6Addr::UNSPECIFIED), port);
    let std_sock = std::net::UdpSocket::bind(addr)?;
    std_sock.set_nonblocking(true)?;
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
        socket: RwLock::new(Some(Arc::new(socket))),
        local,
        closed: CancellationToken::new(),
    });
    let (tab, _) = new_udp(priv_key, conn, natm, node_db_path).await?;
    zinfo!(target: targets::P2P, node = %tab.self_node(), "Listening for discovery UDP");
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

    let self_id = privkey_id(&priv_key);
    let udp = Arc::new(UdpTransport {
        conn,
        priv_key,
        self_id,
        our_endpoint,
        pending: Mutex::new(PendingSet::default()),
        closing,
        nat_task: AsyncMutex::new(nat_handle),
        table: OnceLock::new(),
        loop_tasks: TaskCounter::new(),
        tasks: TaskCounter::new(),
    });

    let tab = Table::new(
        Arc::clone(&udp) as Arc<dyn Transport>,
        self_id,
        realaddr,
        node_db_path,
    );
    let _ = udp.table.set(Arc::downgrade(&tab));

    // Spawn refresh and read loop tasks.
    let udp_loop = Arc::clone(&udp);
    let g_loop = udp.loop_tasks.guard();
    tokio::spawn(async move {
        let _g = g_loop;
        udp_loop.refresh_loop().await;
    });

    let udp_store = Arc::clone(&udp);
    let db = Arc::clone(&tab.db);
    let g_store = udp.loop_tasks.guard();
    tokio::spawn(async move {
        let _g = g_store;
        udp_store.store_loop(db).await;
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
        }
    }

    /// Offers a reply to every request pending for its sender and type, and reports
    /// whether there was one.
    fn dispatch_reply(&self, from: NodeId, source: SocketAddr, ptype: u8, data: &Packet) -> bool {
        let mut matched = false;
        let mut set = self.pending.lock();
        let mut i = 0;
        while i < set.list.len() {
            let p = &mut set.list[i];
            if p.from == from && p.ptype == ptype {
                matched = true;
                if (p.matcher)(source, data) {
                    let _ = set.list.remove(i).done.send(());
                    continue;
                }
            }
            i += 1;
        }
        matched
    }

    async fn refresh_loop(self: Arc<Self>) {
        let mut refresh = tokio::time::interval(REFRESH_INTERVAL);
        refresh.tick().await; // consume immediate initial tick
        loop {
            tokio::select! {
                _ = self.closing.cancelled() => return,
                _ = refresh.tick() => {
                    if let Some(tab) = self.upgrade_table() {
                        let guard = self.tasks.guard();
                        tokio::spawn(async move {
                            let _g = guard;
                            tab.refresh(false).await;
                        });
                    }
                }
            }
        }
    }

    /// Expires stale identities and persists changes to the identity store.
    async fn store_loop(self: Arc<Self>, db: Arc<NodeDb>) {
        let start = Instant::now();
        let mut expire = interval_at(start + EXPIRE_INTERVAL, EXPIRE_INTERVAL);
        let mut flush = interval_at(start + FLUSH_INTERVAL, FLUSH_INTERVAL);
        loop {
            tokio::select! {
                _ = self.closing.cancelled() => return,
                _ = expire.tick() => {
                    db.expire_nodes(NODE_DB_NODE_EXPIRATION, &HashSet::new());
                }
                _ = flush.tick() => {
                    let db = Arc::clone(&db);
                    let _ = tokio::task::spawn_blocking(move || db.flush()).await;
                }
            }
        }
    }

    async fn read_loop(self: Arc<Self>) {
        // One byte more than a valid packet, so an oversized datagram is seen as such.
        let mut buf = [0u8; MAX_PACKET_SIZE + 1];
        loop {
            match self.conn.recv_from(&mut buf).await {
                Ok((nbytes, from)) => {
                    let _ = self.handle_packet(from, &buf[..nbytes]).await;
                }
                Err(_) if self.closing.is_cancelled() => return,
                // Receive errors report on single datagrams; only close() ends the loop.
                Err(_) => tokio::task::yield_now().await,
            }
        }
    }

    async fn send_packet<T: RlpEncode>(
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
        if from_id == self.self_id {
            return Ok(());
        }
        match pkt {
            Packet::Ping(req) => self.handle_ping(req, from, from_id, mac).await,
            Packet::Pong(ref req) => {
                self.handle_reply(req.expiration, PONG_PACKET, &pkt, from, from_id)
            }
            Packet::Findnode(req) => self.handle_findnode(req, from, from_id).await,
            Packet::Neighbors(ref req) => {
                self.handle_reply(req.expiration, NEIGHBORS_PACKET, &pkt, from, from_id)
            }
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
        if req.version < VERSION {
            return Err(DiscoverError::BadVersion.into());
        }
        let pong = Pong {
            to: make_endpoint(from, req.from.tcp),
            reply_tok: mac.to_vec(),
            expiration: future_expiration(),
        };
        let _ = self.send_packet(from, PONG_PACKET, &pong).await;

        let tcp_port = req.from.tcp;
        if !self.dispatch_reply(from_id, from, PING_PACKET, &Packet::Ping(req)) {
            if let Some(tab) = self.upgrade_table() {
                if !tab.admit_inbound(from_id) {
                    zdebug!(target: targets::P2P, from_id = %from_id, "Inbound bond not admitted");
                    return Ok(());
                }
                let guard = self.tasks.guard();
                tokio::spawn(async move {
                    let _g = guard;
                    let _ = tab.bond(true, from_id, from, tcp_port).await;
                    tab.release_inbound(from_id);
                });
            }
        }
        Ok(())
    }

    fn handle_reply(
        &self,
        expiration: u64,
        ptype: u8,
        pkt: &Packet,
        from: SocketAddr,
        from_id: NodeId,
    ) -> Result<(), P2pError> {
        if expired(expiration) {
            return Err(DiscoverError::Expired.into());
        }
        if !self.dispatch_reply(from_id, from, ptype, pkt) {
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
        let nodes: Vec<RpcNode> = closest.iter().map(node_to_rpc).collect();
        let expiration = future_expiration();
        for chunk in nodes.chunks(MAX_NEIGHBORS) {
            let pkt = Neighbors {
                nodes: chunk.to_vec(),
                expiration,
            };
            let _ = self.send_packet(from, NEIGHBORS_PACKET, &pkt).await;
        }
        if nodes.is_empty() {
            // Lets the peer tell an empty table from a lost reply.
            let pkt = Neighbors { nodes, expiration };
            let _ = self.send_packet(from, NEIGHBORS_PACKET, &pkt).await;
        }
        Ok(())
    }
}

impl Transport for UdpTransport {
    fn ping(&self, to_id: NodeId, to_addr: SocketAddr) -> BoxFuture<'_, Result<(), P2pError>> {
        Box::pin(async move {
            let mut pending = self.register_pending(to_id, PONG_PACKET, |_, _| true);
            let req = Ping {
                version: VERSION,
                from: self.our_endpoint.clone(),
                to: make_endpoint(to_addr, 0),
                expiration: future_expiration(),
            };
            let _ = self.send_packet(to_addr, PING_PACKET, &req).await;
            pending.wait(RESP_TIMEOUT).await?;
            Ok(())
        })
    }

    fn waitping(&self, from_id: NodeId) -> BoxFuture<'_, Result<(), P2pError>> {
        Box::pin(async move {
            self.register_pending(from_id, PING_PACKET, |_, _| true)
                .wait(RESP_TIMEOUT)
                .await?;
            Ok(())
        })
    }

    fn findnode(
        &self,
        to_id: NodeId,
        to_addr: SocketAddr,
        target: NodeId,
    ) -> BoxFuture<'_, (Vec<Node>, Option<P2pError>)> {
        Box::pin(async move {
            // The records accepted so far; `None` until a reply arrived.
            let collected = Arc::new(Mutex::new(None::<Vec<Node>>));
            let col_cb = Arc::clone(&collected);
            let self_id = self.self_id;
            let mut received = 0usize;
            let mut pending = self.register_pending(to_id, NEIGHBORS_PACKET, move |source, pkt| {
                let Packet::Neighbors(reply) = pkt else {
                    return false;
                };
                // Requests are keyed by identity only, so a signed reply from any endpoint but
                // the queried one must not touch them.
                if source != to_addr {
                    return false;
                }
                let mut collected = col_cb.lock();
                let nodes = collected.get_or_insert_default();
                for node in reply
                    .nodes
                    .iter()
                    .filter_map(|rn| relayed_node(to_addr.ip(), rn))
                {
                    if node.id != self_id && nodes.iter().all(|n| n.id != node.id) {
                        nodes.push(node);
                    }
                }
                // A full bucket is split into datagrams that may arrive in any order, so count
                // every record sent, accepted or not. An empty datagram says "that is all".
                received += reply.nodes.len();
                received >= BUCKET_SIZE || reply.nodes.is_empty()
            });

            let req = Findnode {
                target,
                expiration: future_expiration(),
            };
            let _ = self.send_packet(to_addr, FINDNODE_PACKET, &req).await;

            let outcome = pending.wait(RESP_TIMEOUT).await;
            let collected = collected.lock().take();
            match (collected, outcome) {
                // Small networks never fill a bucket: any reply is an answer.
                (Some(nodes), Ok(()) | Err(DiscoverError::Timeout)) => (nodes, None),
                (_, Err(err)) => (Vec::new(), Some(err.into())),
                (None, Ok(())) => (Vec::new(), Some(DiscoverError::Closed.into())),
            }
        })
    }

    fn close(&self) -> BoxFuture<'_, ()> {
        Box::pin(async move {
            self.closing.cancel();
            {
                let mut pending = self.pending.lock();
                pending.closed = true;
                pending.list.clear();
            }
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
    use std::collections::{HashMap, VecDeque};
    use std::fmt;
    use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

    use zenon_common::encoding::hex::decode_hex;
    use zenon_common::math::U256;
    use zenon_common::sync::Mutex;

    use tokio::sync::Notify;

    use super::*;
    use crate::config::generate_key;
    use crate::discover::database::MAX_NODES_PER_IP;
    use crate::discover::node::must_hex_id;
    use crate::discover::table::{MAX_BONDING_PING_PONGS, MAX_INBOUND_BONDS};

    type SentHook = Arc<dyn Fn(Vec<u8>, SocketAddr) + Send + Sync>;
    /// Peer endpoint and raw packet.
    type Datagram = (SocketAddr, Vec<u8>);

    struct FakeConn {
        closed: CancellationToken,
        sent: Mutex<HashMap<SocketAddr, Vec<u8>>>,
        outbox: Mutex<VecDeque<Datagram>>,
        out_ready: Notify,
        inbox: Mutex<VecDeque<io::Result<Datagram>>>,
        in_ready: Notify,
        ping_sent: Mutex<Option<SentHook>>,
        findnode_sent: Mutex<Option<SentHook>>,
        local: SocketAddr,
    }

    impl FakeConn {
        fn new(local: SocketAddr) -> Arc<Self> {
            Arc::new(Self {
                closed: CancellationToken::new(),
                sent: Mutex::new(HashMap::new()),
                outbox: Mutex::new(VecDeque::new()),
                out_ready: Notify::new(),
                inbox: Mutex::new(VecDeque::new()),
                in_ready: Notify::new(),
                ping_sent: Mutex::new(None),
                findnode_sent: Mutex::new(None),
                local,
            })
        }

        /// Queues a datagram, or a receive error, for the read loop.
        fn push_inbound(&self, item: io::Result<Datagram>) {
            self.inbox.lock().push_back(item);
            self.in_ready.notify_one();
        }

        /// Returns the next datagram discovery sent, in order.
        async fn next_sent(&self) -> Datagram {
            let next = async {
                loop {
                    if let Some(sent) = self.outbox.lock().pop_front() {
                        return sent;
                    }
                    self.out_ready.notified().await;
                }
            };
            tokio::time::timeout(Duration::from_secs(5), next)
                .await
                .expect("no datagram sent")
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
            buf: &'a mut [u8],
        ) -> BoxFuture<'a, Result<(usize, SocketAddr), io::Error>> {
            Box::pin(async move {
                loop {
                    if self.closed.is_cancelled() {
                        return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "EOF"));
                    }
                    if let Some(item) = self.inbox.lock().pop_front() {
                        let (from, data) = item?;
                        let n = data.len().min(buf.len());
                        buf[..n].copy_from_slice(&data[..n]);
                        return Ok((n, from));
                    }
                    tokio::select! {
                        _ = self.closed.cancelled() => {}
                        _ = self.in_ready.notified() => {}
                    }
                }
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
            self.outbox.lock().push_back((addr, raw.clone()));
            self.out_ready.notify_one();
            Box::pin(async move {
                match ptype {
                    PING_PACKET => {
                        if let Some(cb) = ping_cb {
                            cb(raw, addr);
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
                let mut pending = self.udp.register_pending(id, PING_PACKET, |_, _| true);
                if let Some(cb) = self.ping_wanted.lock().clone() {
                    cb(id);
                }
                pending.wait(RESP_TIMEOUT).await?;
                Ok(())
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
                priv_key: generate_key(),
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

        async fn deliver<T: RlpEncode>(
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
            let priv_key = generate_key();
            let local = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 30303);
            let conn = FakeConn::new(local);
            let (tab, udp) = new_udp(priv_key, Arc::clone(&conn) as Arc<dyn UdpConn>, None, "")
                .await
                .unwrap();

            let responders: Arc<Mutex<HashMap<SocketAddr, Sender>>> =
                Arc::new(Mutex::new(HashMap::new()));
            let resp_clone = Arc::clone(&responders);
            let udp_clone = Arc::clone(&udp);
            *conn.ping_sent.lock() = Some(Arc::new(move |raw, addr| {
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
                                    reply_tok: raw[..MAC_SIZE].to_vec(),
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
        let p_bytes =
            decode_hex("FFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFEFFFFFC2F").unwrap();
        let p = U256::from_be_slice(&p_bytes).unwrap();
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
            let v = U256::from_be_slice(slice).unwrap().checked_add(p).unwrap();
            v.to_be_bytes_into(slice);
        }
        ids
    }

    fn ip(s: &str) -> IpAddr {
        s.parse().unwrap()
    }

    /// The wire form of an IP literal: 4 bytes for IPv4, 16 for IPv6.
    fn ip_wire(s: &str) -> Vec<u8> {
        match ip(s) {
            IpAddr::V4(v4) => v4.octets().to_vec(),
            IpAddr::V6(v6) => v6.octets().to_vec(),
        }
    }

    /// The 16-byte IPv4-mapped wire form of an IPv4 literal.
    fn mapped_wire(s: &str) -> Vec<u8> {
        let v4: Ipv4Addr = s.parse().unwrap();
        v4.to_ipv6_mapped().octets().to_vec()
    }

    fn random_id() -> NodeId {
        privkey_id(&generate_key())
    }

    fn record(ip: Vec<u8>, udp: u16) -> RpcNode {
        RpcNode {
            ip,
            udp,
            tcp: udp,
            id: random_id(),
        }
    }

    /// `n` records on distinct globally routable addresses, which every sender may relay.
    fn public_records(n: usize) -> Vec<RpcNode> {
        (0..n)
            .map(|i| record(vec![8, 20, i as u8, 1], 30303))
            .collect()
    }

    /// `n` records a public sender may not relay.
    fn filtered_records(n: usize) -> Vec<RpcNode> {
        const FROM_PUBLIC: [&str; 12] = [
            "127.0.0.1",
            "10.0.0.1",
            "192.168.1.1",
            "169.254.169.254",
            "100.64.0.1",
            "192.0.2.1",
            "fd00::1",
            "fe80::1",
            "::1",
            "224.0.0.1",
            "64:ff9b:1::a00:1",
            "172.16.0.1",
        ];
        (0..n)
            .map(|i| record(ip_wire(FROM_PUBLIC[i % FROM_PUBLIC.len()]), 30303))
            .collect()
    }

    fn neighbors(nodes: &[RpcNode]) -> Neighbors {
        Neighbors {
            nodes: nodes.to_vec(),
            expiration: future_expiration(),
        }
    }

    fn ids<'a>(nodes: impl IntoIterator<Item = &'a RpcNode>) -> HashSet<NodeId> {
        nodes.into_iter().map(|n| n.id).collect()
    }

    /// Drives one FINDNODE against a simulated peer at any address (Go `findNodeHarness`):
    /// our datagrams are captured, the peer's are signed with its key and handed to
    /// `handle_packet`.
    struct FindNodeHarness {
        u: TestUdp,
        peer: Sender,
    }

    impl FindNodeHarness {
        async fn new(peer_ip: IpAddr) -> Self {
            let peer = Sender {
                priv_key: generate_key(),
                addr: SocketAddr::new(normalize_ip(peer_ip), 30303),
            };
            Self {
                u: TestUdp::new(false).await,
                peer,
            }
        }

        fn start(&self) -> JoinHandle<Result<Vec<Node>, P2pError>> {
            let udp = Arc::clone(&self.u.udp);
            let (id, addr) = (self.peer.id(), self.peer.addr);
            tokio::spawn(async move {
                let (nodes, err) = udp.findnode(id, addr, id).await;
                match err {
                    Some(err) => Err(err),
                    None => Ok(nodes),
                }
            })
        }

        /// Checks the type and destination of the next datagram and returns its MAC.
        async fn expect(&self, ptype: u8) -> Vec<u8> {
            let (to, raw) = self.u.conn.next_sent().await;
            assert_eq!((to, raw[HEAD_SIZE]), (self.peer.addr, ptype));
            raw[..MAC_SIZE].to_vec()
        }

        async fn inject<T: RlpEncode>(&self, from: SocketAddr, ptype: u8, payload: &T) {
            let raw = encode_packet(&self.peer.priv_key, ptype, payload).unwrap();
            let _ = self.u.udp.handle_packet(from, &raw).await;
        }

        async fn inject_neighbors(&self, from: SocketAddr, nodes: &[RpcNode]) {
            self.inject(from, NEIGHBORS_PACKET, &neighbors(nodes)).await;
        }

        /// Number of registered NEIGHBORS matchers; 0 once a datagram completed the request.
        fn pending(&self) -> usize {
            let set = self.u.udp.pending.lock();
            set.list
                .iter()
                .filter(|p| p.from == self.peer.id() && p.ptype == NEIGHBORS_PACKET)
                .count()
        }
    }

    fn assert_nodes(got: &[Node], want: &[RpcNode], what: &str) {
        let got_ids: HashSet<NodeId> = got.iter().map(|n| n.id).collect();
        assert_eq!(got_ids, ids(want), "{what}");
        assert_eq!(got.len(), want.len(), "{what}: duplicate records");
    }

    /// Port of Go `TestDiscoveryV4FindNodeFiltersRelayedNeighborsBySender`.
    #[tokio::test]
    async fn findnode_filters_relayed_neighbors_by_sender() {
        // The least trusted sender class that may relay a record.
        #[derive(Clone, Copy, PartialEq, PartialOrd)]
        enum Least {
            Public,
            Lan,
            Loopback,
            Nobody,
        }
        use Least::{Lan, Loopback, Nobody, Public};
        let groups: Vec<Vec<(Least, RpcNode)>> = vec![
            [
                (Loopback, "127.0.0.1", 30303),
                (Loopback, "127.8.9.10", 30303),
                (Lan, "10.0.0.1", 30303),
                (Lan, "172.16.5.4", 30303),
                (Lan, "192.168.1.1", 30303),
                (Lan, "100.64.1.1", 30303),
                (Lan, "169.254.169.254", 80),
                (Lan, "192.0.2.1", 30303),
                (Lan, "198.18.0.1", 30303),
                (Public, "8.8.4.4", 30303),
                (Nobody, "224.0.0.1", 30303),
                (Nobody, "255.255.255.255", 30303),
            ]
            .map(|(from, ip, udp)| (from, record(ip_wire(ip), udp)))
            .to_vec(),
            [
                (Loopback, mapped_wire("127.0.0.1"), 30303),
                (Lan, mapped_wire("10.0.0.1"), 30303),
                (Lan, mapped_wire("169.254.169.254"), 30303),
                (Lan, mapped_wire("203.0.113.5"), 30303),
                (Public, mapped_wire("8.8.8.8"), 30303),
                (Nobody, mapped_wire("224.0.0.251"), 30303),
                (Nobody, mapped_wire("255.255.255.255"), 30303),
                (Nobody, ip_wire("0.0.0.0"), 30303),
                (Nobody, ip_wire("0.1.2.3"), 30303),
                (Nobody, ip_wire("9.9.9.9"), 0),
            ]
            .map(|(from, ip, udp)| (from, record(ip, udp)))
            .to_vec(),
            [
                (Loopback, "::1"),
                (Lan, "fd12:3456::1"),
                (Lan, "fe80::1"),
                (Lan, "fec0::1"),
                (Lan, "64:ff9b:1::a00:1"),
                (Lan, "64:ff9b::a00:1"),
                (Lan, "2001:db8::1"),
                (Lan, "2002:a00:1::1"),
                (Public, "2606:4700:4700::1111"),
                (Public, "64:ff9b::808:808"),
                (Nobody, "ff02::1"),
                (Nobody, "::"),
            ]
            .map(|(from, ip)| (from, record(ip_wire(ip), 30303)))
            .to_vec(),
        ];
        let senders = [
            (Public, "8.8.8.8"),
            (Public, "::ffff:8.8.8.8"),
            (Public, "2606:4700:4700::1111"),
            (Public, "100.64.0.20"),
            (Public, "64:ff9b:1::a00:14"),
            (Public, "64:ff9b::a00:14"),
            (Lan, "192.168.1.20"),
            (Lan, "::ffff:10.0.0.20"),
            (Lan, "fd00::20"),
            (Lan, "169.254.10.1"),
            (Loopback, "127.0.0.1"),
            (Loopback, "::ffff:127.0.0.1"),
            (Loopback, "::1"),
        ];
        let mut runs = tokio::task::JoinSet::new();
        for (class, sender) in senders {
            for group in groups.clone() {
                runs.spawn(async move {
                    let h = FindNodeHarness::new(ip(sender)).await;
                    let result = h.start();
                    h.expect(FINDNODE_PACKET).await;
                    let all: Vec<RpcNode> = group.iter().map(|(_, n)| n.clone()).collect();
                    h.inject_neighbors(h.peer.addr, &all).await;
                    assert_eq!(h.pending(), 1, "{sender}: a short reply is not the end");
                    let want: Vec<RpcNode> = group
                        .iter()
                        .filter(|(from, _)| *from <= class)
                        .map(|(_, n)| n.clone())
                        .collect();
                    let got = result.await.unwrap().expect("a reply is a success");
                    assert_nodes(&got, &want, sender);
                    h.u.close_and_join().await;
                });
            }
        }
        while let Some(run) = runs.join_next().await {
            run.unwrap();
        }
    }

    /// Port of Go `TestDiscoveryV4FindNodeRelayIgnoresRepliesFromUnqueriedIP`, with the
    /// other-port case that v1 rejects too (go-zenon-v1 #111).
    #[tokio::test]
    async fn findnode_ignores_replies_from_unqueried_endpoints() {
        let addr = |s: &str, port| SocketAddr::new(normalize_ip(ip(s)), port);
        let cases = [
            ("8.8.8.8", addr("9.9.9.9", 30303)),
            ("::ffff:8.8.8.8", addr("8.8.4.4", 30303)),
            ("192.168.1.20", addr("192.168.1.21", 30303)),
            ("127.0.0.1", addr("10.0.0.1", 30303)),
            ("8.8.8.8", addr("127.0.0.1", 30303)),
            ("2606:4700:4700::1111", addr("2606:4700:4700::1001", 30303)),
            ("8.8.8.8", addr("8.8.8.8", 30304)),
        ];
        for (queried, spoofed_from) in cases {
            let h = FindNodeHarness::new(ip(queried)).await;
            let result = h.start();
            h.expect(FINDNODE_PACKET).await;

            // A full bucket plus an empty terminator: any of them would complete the request.
            let spoofed = public_records(BUCKET_SIZE);
            h.inject_neighbors(spoofed_from, &spoofed[..MAX_NEIGHBORS])
                .await;
            h.inject_neighbors(spoofed_from, &spoofed[MAX_NEIGHBORS..])
                .await;
            h.inject_neighbors(spoofed_from, &[]).await;
            assert_eq!(h.pending(), 1, "{queried}: completed by {spoofed_from}");

            let genuine = public_records(BUCKET_SIZE);
            h.inject_neighbors(h.peer.addr, &genuine[..MAX_NEIGHBORS])
                .await;
            assert_eq!(h.pending(), 1);
            h.inject_neighbors(h.peer.addr, &genuine[MAX_NEIGHBORS..])
                .await;
            assert_eq!(h.pending(), 0);
            assert_nodes(&result.await.unwrap().unwrap(), &genuine, queried);
            h.u.close_and_join().await;
        }

        // Spoofed replies alone leave the request unanswered.
        let h = FindNodeHarness::new(ip("8.8.8.8")).await;
        let result = h.start();
        h.expect(FINDNODE_PACKET).await;
        h.inject_neighbors(addr("9.9.9.9", 30303), &[]).await;
        let err = result.await.unwrap().unwrap_err();
        assert_eq!(err.to_string(), DiscoverError::Timeout.to_string());
        h.u.close_and_join().await;
    }

    /// Port of Go `TestDiscoveryV4FindNodeRelayMultiPacketCompletion`: received records count
    /// towards a full bucket whether or not they are accepted, an empty datagram ends the
    /// reply, and a short reply is returned at the timeout without an error.
    #[tokio::test]
    async fn findnode_multi_packet_completion() {
        // (valid, filtered) records per datagram, and the matchers pending after each.
        type Case = (&'static [(usize, usize)], &'static [usize]);
        let cases: [Case; 10] = [
            (&[(12, 0), (0, 4)], &[1, 0]),
            (&[(0, 4), (12, 0)], &[1, 0]),
            (&[(12, 0), (3, 1)], &[1, 0]),
            (&[(3, 1), (12, 0)], &[1, 0]),
            (&[(0, 12), (0, 4)], &[1, 0]),
            (&[(0, 4)], &[1]),
            (&[(5, 0)], &[1]),
            (&[(12, 0)], &[1]),
            (&[(0, 0)], &[0]),
            (&[(5, 0), (0, 0)], &[1, 0]),
        ];
        let mut runs = tokio::task::JoinSet::new();
        for (datagrams, pending) in cases {
            runs.spawn(async move {
                let h = FindNodeHarness::new(ip("8.8.8.8")).await;
                let result = h.start();
                h.expect(FINDNODE_PACKET).await;
                let mut want = Vec::new();
                for (&(valid, filtered), &left) in datagrams.iter().zip(pending) {
                    let mut nodes = public_records(valid);
                    want.extend(nodes.clone());
                    nodes.extend(filtered_records(filtered));
                    h.inject_neighbors(h.peer.addr, &nodes).await;
                    assert_eq!(h.pending(), left, "{datagrams:?}");
                }
                let got = result.await.unwrap().expect("a reply is a success");
                assert_nodes(&got, &want, &format!("{datagrams:?}"));
                h.u.close_and_join().await;
            });
        }
        while let Some(run) = runs.join_next().await {
            run.unwrap();
        }
    }

    /// Port of Go `TestDiscV4FindNodeEmptyAndSelfOnlyNeighborsReply`: on a small network a
    /// peer that knows only us, or nobody, has still answered.
    #[tokio::test]
    async fn findnode_empty_and_self_only_replies_succeed() {
        let h = FindNodeHarness::new(ip("127.0.0.1")).await;
        let ourselves = node_to_rpc(h.u.tab.self_node());
        let result = h.start();
        h.expect(FINDNODE_PACKET).await;
        h.inject_neighbors(h.peer.addr, &[ourselves]).await;
        assert_eq!(result.await.unwrap().unwrap(), vec![]);

        let result = h.start();
        h.expect(FINDNODE_PACKET).await;
        h.inject_neighbors(h.peer.addr, &[]).await;
        assert_eq!(h.pending(), 0);
        assert_eq!(result.await.unwrap().unwrap(), vec![]);

        // Our own empty table is answered with one empty NEIGHBORS, not with silence.
        h.u.tab
            .db
            .update_node_if_unbonded(
                &Node::new(h.peer.id(), h.peer.addr.ip(), 30303, 30303),
                NODE_DB_NODE_EXPIRATION,
            )
            .unwrap();
        h.inject(
            h.peer.addr,
            FINDNODE_PACKET,
            &Findnode {
                target: random_id(),
                expiration: future_expiration(),
            },
        )
        .await;
        let (to, raw) = h.u.conn.next_sent().await;
        assert_eq!(to, h.peer.addr);
        let (pkt, _, _) = decode_packet(&raw).unwrap();
        assert!(matches!(pkt, Packet::Neighbors(n) if n.nodes.is_empty()));
        h.u.close_and_join().await;
    }

    /// A receive error (an ICMP port-unreachable surfacing on the socket, for example) must
    /// not end discovery: Go `readLoop` reads on until discovery is stopped.
    #[tokio::test]
    async fn read_loop_survives_receive_errors() {
        let u = TestUdp::new(false).await;
        let peer = Sender::new(40000);
        for kind in [
            io::ErrorKind::ConnectionRefused,
            io::ErrorKind::ConnectionReset,
        ] {
            u.conn.push_inbound(Err(kind.into()));
        }
        let ping = encode_packet(&peer.priv_key, PING_PACKET, &peer.ping_pkt(u.conn.local));
        u.conn.push_inbound(Ok((peer.addr, ping.unwrap())));
        u.wait_for(Duration::from_secs(5), "pong after receive errors", || {
            u.conn.count(peer.addr, PONG_PACKET) == 1
        })
        .await;
        u.close_and_join().await;
    }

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
        let exp = future_expiration().rlp_to_vec();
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
        let (_, off_curve) = rpc_node_test_ids();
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
        let exp = future_expiration().rlp_to_vec();
        for entry in &bad {
            let nodes = rlp_list(&[good[0].rlp_to_vec(), entry.clone(), good[1].rlp_to_vec()]);
            let pkt = decode_raw(NEIGHBORS_PACKET, rlp_list(&[nodes, exp.clone()])).unwrap();
            let Packet::Neighbors(got) = pkt else {
                panic!("not a neighbors packet");
            };
            assert_eq!(ids(&got.nodes), ids(&good), "entry {entry:02x?}");
        }
        let nodes = rlp_list(&[good[0].rlp_to_vec(), vec![0x05]]);
        assert!(decode_raw(NEIGHBORS_PACKET, rlp_list(&[nodes, exp])).is_err());
    }

    /// Go `isExpired` compares whole seconds as a signed integer.
    #[test]
    fn expiration_is_compared_in_whole_seconds() {
        let now = UNIX_EPOCH + Duration::from_millis(1_700_000_000_999);
        assert!(!expired_at(1_700_000_000, now));
        assert!(expired_at(1_699_999_999, now));
        assert!(expired_at(0, now));
        assert!(expired_at(1 << 63, now));
        assert!(expired_at(u64::MAX, now));
        assert!(!expired_at(i64::MAX as u64, now));
    }

    /// A newer protocol version is still answered, an older one and our own identity are not.
    #[tokio::test]
    async fn ping_versions_and_own_identity() {
        let u = TestUdp::new(true).await;
        for (version, pongs) in [(3, 0), (4, 1), (5, 2)] {
            let peer = Sender::new(40000);
            let mut ping = peer.ping_pkt(u.conn.local);
            ping.version = version;
            let _ = peer.deliver(&u.udp, PING_PACKET, &ping).await;
            assert_eq!(
                u.conn.count(peer.addr, PONG_PACKET),
                pongs,
                "version {version}"
            );
        }
        let ourselves = Sender {
            priv_key: u.udp.priv_key.clone(),
            addr: SocketAddr::new(ip("10.0.0.1"), 41000),
        };
        let ping = ourselves.ping_pkt(u.conn.local);
        let _ = ourselves.deliver(&u.udp, PING_PACKET, &ping).await;
        assert_eq!(u.conn.count(ourselves.addr, PONG_PACKET), 0);
        u.close_and_join().await;
    }

    #[test]
    fn packet_size_limits() {
        let key = generate_key();
        let largest = record(vec![0xff; 16], u16::MAX);
        let mut reply = neighbors(&vec![largest.clone(); MAX_NEIGHBORS]);
        reply.expiration = u64::MAX;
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
        // Unusable records are dropped one by one, so the second datagram counts as empty.
        raw[0] = valid_rpc.clone();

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
                for chunk in raw_send.chunks(MAX_NEIGHBORS) {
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
        }
        assert_eq!(tab.db.len(), 1);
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

    /// go-zenon-v1 `TestNodeDBPerIPCapStopsSingleIPChurn` over the wire: a public host that keeps
    /// bonding fresh identities only recycles its own places in the identity store.
    #[tokio::test]
    async fn one_public_ip_cannot_fill_the_identity_store() {
        let u = TestUdp::new(false).await;
        let mut senders = Vec::new();
        for i in 0..20 {
            let mut s = Sender::new(40000 + i);
            s.addr.set_ip(ip("203.0.113.7"));
            u.respond(&s);
            let ping = s.ping_pkt(u.conn.local);
            s.deliver(&u.udp, PING_PACKET, &ping).await.unwrap();
            u.wait_for(Duration::from_secs(5), "bond", || u.bonded(&s))
                .await;
            senders.push(s);
        }
        let stored = senders.iter().filter(|s| u.bonded(s)).count();
        assert_eq!(stored, MAX_NODES_PER_IP);
        assert!(u.bonded(senders.last().unwrap()));
        u.close_and_join().await;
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
        let key = generate_key();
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
        let k1 = generate_key();
        let k2 = generate_key();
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
        let k_a = generate_key();
        let k_b = generate_key();
        let k_c = generate_key();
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

    #[tokio::test]
    async fn wildcard_udp_listener_dual_stack_ipv4_and_ipv6() {
        let srv_key = generate_key();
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
            let v6_peer = listen_udp(generate_key(), "[::1]:0", None, "")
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

        let v4_peer = listen_udp(generate_key(), "127.0.0.1:0", None, "")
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
        let tab_colon = listen_udp(generate_key(), ":0", None, "").await.unwrap();
        assert_ne!(tab_colon.self_node().udp, 0);
        tab_colon.close().await;
        tab.close().await;
    }
}
