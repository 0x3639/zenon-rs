//! Zenon libp2p-protocol server on the hand-rolled P2P-A transport (`TCP + /multistream/1.0.0 +
//! Noise XX + /yamux/1.0.0`): `/znn/eth/1` stream framing, `/znn/kad/1.0.0` Kademlia discovery,
//! persistent [`PeerDb`] warm bootstrap, inbound reservation & per-origin bounds, Go-faithful
//! `BasicConnMgr` trimming, identify observed-address quorum, and exponential dial backoff
//! (`p2p/libp2p/server.go`).
//!
//! The transport driver ([`run_transport_driver`]) replaces the former `rust-libp2p` Swarm
//! driver: it owns the [`ModernServer`] connection events, the connection manager and the
//! observed-address tracker, and executes dial / close commands.
//!
//! Locking discipline (`OWNERSHIP.tsv` row 38):
//! - Lock order: `lock (tokio::sync::Mutex)` -> `peer_mu (RwLock)` -> `backoff_mu (Mutex)`.
//! - NEVER hold `peer_mu` or `backoff_mu` across `.await`.
//! - Separate `discovery_wg` and `loop_wg`: `stop()` drains `discovery_wg` BEFORE closing the
//!   transport, and drains `loop_wg` OUTSIDE `lock` BEFORE closing `peerdb`.

use std::collections::{HashMap, HashSet};
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::time::{Duration, Instant};

use k256::ecdsa::SigningKey;
use tokio::sync::{mpsc, oneshot, Mutex as AsyncMutex, OwnedSemaphorePermit, Semaphore};
use tokio::task::JoinHandle;

use zenon_common::atomic_view::AtomicView;
use zenon_common::cancel::CancellationToken;
use zenon_common::logs::targets;
use zenon_common::rand::WyRand;
use zenon_common::sync::{Mutex as SyncMutex, RwLock};
use zenon_common::{zdebug, zinfo, zwarn};

use super::bootstrap::AddrInfo;
use super::hints::{add_addrs, merge_by_peer, DialHints, DIAL_HINT_TTL};
use super::identity::{
    ecdsa_to_modern_identity, node_id_from_peer_id, peer_id_from_ecdsa, peer_id_from_node_id,
    pubkey_to_node_id,
};
use super::peer::{
    count_matching_protocols, decode_remote_disc, is_bad_peer_reason, CanCloseConn, ModernPeer,
    ModernProtoHandshake, DISC_WRITE_TIMEOUT, LIBP2P_BASE_PROTOCOL_VERSION, LIBP2P_DISC_MSG,
    LIBP2P_HANDSHAKE_MAX_SIZE, LIBP2P_HANDSHAKE_MSG,
};
use super::peerdb::{observed_origin, subnet_key, PeerDb, PEER_DB_MAX_FAIL_COUNT, RELAYED_ORIGIN};
use super::stream_rw::{StreamEnd, StreamMeta, StreamRw};
use crate::config::{DEFAULT_MAX_PEERS, DEFAULT_MIN_CONNECTED_PEERS, DEFAULT_NODE_NAME};
use crate::discover::node::{normalize_ip, parse_port, split_host_port};
use crate::discover::table::TaskCounter;
use crate::discover::{Node, NodeId};
use crate::legacy::nat;
use crate::message::{send, BoxFuture};
use crate::modern::multiaddr::{Multiaddr, Protocol as MaProtocol};
use crate::modern::noise::ModernPeerId;
use crate::modern::protocols::ETH_PROTOCOL_ID;
use crate::modern::{
    IncomingEthStream, ModernConfig, ModernError, ModernEvent, ModernPeerSession, ModernServer,
};
use crate::peer::Peer;
use crate::peer_error::{DiscReason, P2pError};
use crate::protocol::{Cap, Protocol};
use crate::server::Server;

pub const PROTO_ID: &str = ETH_PROTOCOL_ID;
pub const KAD_PROTO_ID: &str = crate::modern::protocols::KAD_PROTOCOL_ID;
const ZENON_PEER_PROTECT_TAG: &str = "zenon-peer";
/// Periodic trim cadence matching Go `go-libp2p/p2p/net/connmgr/connmgr.go`'s 10s silence/trim tick.
const CONN_MGR_SILENCE_PERIOD: Duration = Duration::from_secs(10);
/// Observer threshold & per-(IP, transport) cap matching `go-libp2p/p2p/protocol/identify/obsaddr.go`.
const OBSERVED_ADDR_ACTIVATION_THRESH: usize = 4;
const OBSERVED_ADDR_MAX_PER_BUCKET: usize = 2;
const OBSERVED_ADDR_TTL: Duration = Duration::from_secs(10 * 60);
/// Kademlia routing-table refresh cadence (`go-libp2p-kad-dht` periodic bootstrap).
const KAD_PERIODIC_BOOTSTRAP: Duration = Duration::from_secs(60);
/// Connections kept above `MaxPeers` before trimming starts, and how long a new one is left alone
/// (`connmgr.NewConnManager(MaxPeers, MaxPeers+32, WithGracePeriod(30s))`).
const CONN_MGR_HEADROOM: usize = 32;
const CONN_MGR_GRACE: Duration = Duration::from_secs(30);
/// Bound on one outbound dial: connecting, over all addresses, and opening the stream.
const DIAL_TIMEOUT: Duration = Duration::from_secs(15);
/// Cadence of NAT external-address refreshes when `nat_port_map` is on.
const NAT_EXTERNAL_IP_REFRESH: Duration = Duration::from_secs(5 * 60);

/// How often the server dials the peers it was given while it has too few
/// (`DefaultLibp2pDialLoopInterval`).
pub const REFRESH_PEERS_INTERVAL: Duration = Duration::from_secs(5);
pub const FRAME_READ_TIMEOUT: Duration = Duration::from_secs(30);
pub const FRAME_WRITE_TIMEOUT: Duration = Duration::from_secs(20);
/// Bound on the `/znn/eth/1` handshake, both directions together (`StreamWriteTimeout`).
pub const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(20);
/// How long to wait before dialing again after a simultaneous open. The node with the lower id goes
/// first, and the other one takes its connection.
const SIMULTANEOUS_OPEN_RETRY_LOW_ID: Duration = Duration::from_millis(20);
const SIMULTANEOUS_OPEN_RETRY_HIGH_ID: Duration = Duration::from_millis(750);
/// How long after its adoption a stream may still be one half of a simultaneous dial
/// (`simultaneousDialWindow`).
pub const SIMULTANEOUS_DIAL_WINDOW: Duration = Duration::from_secs(5);
/// Bound on waiting to learn whether a peer has the tie-break rule (`identifyTieBreakWait`).
pub const IDENTIFY_TIE_BREAK_WAIT: Duration = Duration::from_millis(500);
pub const DIAL_BACKOFF_BASE: Duration = Duration::from_secs(5);
pub const DIAL_BACKOFF_CAP: Duration = Duration::from_secs(5 * 60);
pub const DIAL_BACKOFF_JITTER: f64 = 0.3;

/// Peers whose dial backoff is remembered at once (`maxTrackedPeerDialStates`). Any peer that
/// misbehaves gets an entry, so the table must not grow with their number.
const MAX_TRACKED_DIAL_STATES: usize = 2048;
pub const DHT_DISCOVERY_INTERVAL: Duration = Duration::from_secs(15);
/// How far each tick of a dial loop may move, as a fraction of its period (`DialLoopJitter`).
pub const DIAL_LOOP_JITTER: f64 = 0.20;
pub const INBOUND_ORIGIN_DIVISOR: usize = 4;
pub const MIN_INBOUND_PER_ORIGIN: usize = 2;

/// Configuration for [`ModernBackend`] (`libp2p.Server` config fields).
#[derive(Clone)]
pub struct ModernBackendConfig {
    pub private_key: Option<SigningKey>,
    pub max_peers: usize,
    pub min_connected_peers: usize,
    pub discovery: bool,
    pub name: String,
    /// The peers that the operator chose. They are exempt from the limit on inbound peers per
    /// origin.
    pub bootstrap_peers: Vec<AddrInfo>,
    /// More peers to dial, the most useful ones first. They are not trusted and have no exemption.
    pub dial_hints: Vec<AddrInfo>,
    /// How long the hints are tried. Zero selects [`DIAL_HINT_TTL`].
    pub dial_hint_ttl: Duration,
    pub protocols: Vec<Protocol>,
    pub listen_addr: String,
    pub nat_port_map: bool,
    pub peerstore_dir: String,
    pub no_dial: bool,
    pub dht_discovery_interval: Duration,
}

impl Default for ModernBackendConfig {
    fn default() -> Self {
        Self {
            private_key: None,
            max_peers: DEFAULT_MAX_PEERS,
            min_connected_peers: DEFAULT_MIN_CONNECTED_PEERS,
            discovery: false,
            name: String::new(),
            bootstrap_peers: Vec::new(),
            dial_hints: Vec::new(),
            dial_hint_ttl: DIAL_HINT_TTL,
            protocols: Vec::new(),
            listen_addr: String::new(),
            nat_port_map: false,
            peerstore_dir: String::new(),
            no_dial: false,
            dht_discovery_interval: DHT_DISCOVERY_INTERVAL,
        }
    }
}

/// Why a dial has not led to a connection.
enum DialError {
    Failed(P2pError),
    /// Its time was over while it waited to be repeated. That is not held against the peer.
    NotRepeated,
}

impl From<P2pError> for DialError {
    fn from(err: P2pError) -> Self {
        Self::Failed(err)
    }
}

/// The connection a dial has made, or `None` if there was one already.
type DialReply = oneshot::Sender<Result<Option<Arc<ModernPeerSession>>, Arc<ModernError>>>;

enum TransportCmd {
    Dial {
        peer_id: ModernPeerId,
        addrs: Vec<Multiaddr>,
        deadline: tokio::time::Instant,
        reply: DialReply,
    },
    DialDone {
        peer_id: ModernPeerId,
        result: Result<Arc<ModernPeerSession>, Arc<ModernError>>,
    },
    Protect {
        peer_id: ModernPeerId,
        tag: &'static str,
    },
    Unprotect {
        peer_id: ModernPeerId,
        tag: &'static str,
    },
    Shutdown,
}

/// Shared transport handle (the P2P-A counterpart of the former Swarm handle).
struct TransportShared {
    local_peer_id: ModernPeerId,
    server: Arc<ModernServer>,
    peer_origins: RwLock<HashMap<ModernPeerId, Multiaddr>>,
    identified_addrs: RwLock<HashMap<ModernPeerId, Vec<Multiaddr>>>,
    /// Identify-confirmed external addresses (observer quorum) currently advertised.
    confirmed_external: RwLock<Vec<Multiaddr>>,
    /// NAT-mapped external address (UPnP / NAT-PMP) when `nat_port_map` is on.
    nat_external: RwLock<Option<Multiaddr>>,
    cmd_tx: mpsc::UnboundedSender<TransportCmd>,
    has_kad: bool,
}

impl TransportShared {
    fn protect(&self, peer_id: ModernPeerId, tag: &'static str) {
        let _ = self.cmd_tx.send(TransportCmd::Protect { peer_id, tag });
    }

    fn unprotect(&self, peer_id: ModernPeerId, tag: &'static str) {
        let _ = self.cmd_tx.send(TransportCmd::Unprotect { peer_id, tag });
    }

    #[cfg(test)]
    fn is_connected(&self, peer_id: &ModernPeerId) -> bool {
        self.server.is_connected(peer_id)
    }

    #[cfg(test)]
    fn add_kad_address(&self, peer_id: ModernPeerId, addrs: Vec<Multiaddr>) {
        self.server
            .add_kad_peer(peer_id, addrs.iter().map(Multiaddr::to_vec).collect());
    }

    /// Recomputes the extra advertised addresses (confirmed observed + NAT external).
    fn refresh_advertised(&self) {
        let mut extra: Vec<Vec<u8>> = self
            .confirmed_external
            .read()
            .iter()
            .map(Multiaddr::to_vec)
            .collect();
        if let Some(nat) = self.nat_external.read().as_ref() {
            let raw = nat.to_vec();
            if !extra.contains(&raw) {
                extra.push(raw);
            }
        }
        self.server.set_extra_advertised_addrs(extra);
    }

    fn listen_addrs(&self) -> Vec<Multiaddr> {
        multiaddrs(&self.server.advertised_addrs())
    }

    fn peer_addrs(&self, peer_id: &ModernPeerId) -> Vec<Multiaddr> {
        self.identified_addrs
            .read()
            .get(peer_id)
            .cloned()
            .unwrap_or_default()
    }

    /// Records Identify listen addresses ONLY while `peer_id` is currently connected (present in
    /// `peer_origins`). A late `ModernEvent::Identified` emitted concurrently with `Disconnected`
    /// is ignored so unconnected peers can never leave permanent entries in `identified_addrs`.
    fn record_identified_addrs(&self, peer_id: &ModernPeerId, listen: Vec<Multiaddr>) -> bool {
        if !self.peer_origins.read().contains_key(peer_id) {
            return false;
        }
        self.identified_addrs
            .write()
            .insert(peer_id.clone(), listen);
        true
    }

    fn remote_origin(&self, peer_id: &ModernPeerId) -> Option<Multiaddr> {
        self.peer_origins.read().get(peer_id).cloned()
    }

    /// Connects to `info` unless it is connected, and waits for Identify on a new connection only
    /// (`Host.Connect`).
    async fn connect(
        &self,
        info: &AddrInfo,
        deadline: tokio::time::Instant,
    ) -> Result<(), Arc<ModernError>> {
        let (tx, rx) = oneshot::channel();
        self.cmd_tx
            .send(TransportCmd::Dial {
                peer_id: info.id.clone(),
                addrs: info.addrs.clone(),
                deadline,
                reply: tx,
            })
            .map_err(|_| ModernError::Stopped)?;
        if let Some(dialed) = rx.await.map_err(|_| ModernError::Stopped)?? {
            dialed.identified().await;
        }
        Ok(())
    }

    async fn open_zenon_stream(&self, peer_id: &ModernPeerId) -> Result<Arc<StreamRw>, P2pError> {
        let (session, stream) = self
            .server
            .open_eth_stream(peer_id)
            .await
            .map_err(|e| P2pError::other(format!("open stream to {peer_id}: {e}")))?;
        Ok(StreamRw::new(stream, stream_meta(session)))
    }

    #[cfg(test)]
    fn list_kad_peers(&self) -> Vec<(ModernPeerId, Vec<Multiaddr>)> {
        if !self.has_kad {
            return Vec::new();
        }
        self.server
            .kad_peers()
            .into_iter()
            .map(|kp| (kp.peer_id, multiaddrs(&kp.addrs)))
            .collect()
    }

    /// Runs one iterative `FIND_NODE` lookup for a random key (`kad.get_closest_peers(random)`).
    ///
    /// What it finds is in `ModernServer` (`known_peers`) and not in `identified_addrs`, which only
    /// tracks currently connected peers and is cleared on `Disconnected`.
    async fn refresh_kad(&self) -> Result<(), P2pError> {
        if !self.has_kad {
            return Ok(());
        }
        self.server.check_kad_peers(Instant::now()).await;
        let _ = self.server.kad_lookup(&random_kad_key()).await;
        Ok(())
    }
}

fn multiaddrs(raw: &[Vec<u8>]) -> Vec<Multiaddr> {
    let addrs = raw.iter().map(|raw| Multiaddr::from_bytes(raw));
    addrs.filter_map(Result::ok).collect()
}

/// Random 32-byte sha2-256 multihash used as a Kademlia refresh target (`PeerId::random()`).
fn random_kad_key() -> Vec<u8> {
    let mut key = vec![0x12, 0x20];
    let mut rng = WyRand::from_entropy();
    for _ in 0..4 {
        key.extend_from_slice(&rng.next_u64().to_be_bytes());
    }
    key
}

/// `/ip4|ip6/<ip>/tcp/<port>` multiaddr of a socket address. A mapped IPv4 address becomes an
/// `/ip4` one (`FromIPAndZone` of go-multiaddr).
fn socket_to_multiaddr(sa: SocketAddr) -> Multiaddr {
    let ip = match normalize_ip(sa.ip()) {
        IpAddr::V4(v4) => MaProtocol::Ip4(v4),
        IpAddr::V6(v6) => MaProtocol::Ip6(v6),
    };
    Multiaddr::empty().with(ip).with(MaProtocol::Tcp(sa.port()))
}

fn stream_meta(conn: Arc<ModernPeerSession>) -> StreamMeta {
    StreamMeta {
        remote_peer: Some(conn.remote_peer_id().clone()),
        remote_addr: Some(socket_to_multiaddr(conn.remote_addr())),
        local_addr: Some(socket_to_multiaddr(conn.local_addr())),
        conn: Some(conn),
    }
}

/// Resolves a dialable multiaddr (`/ip4|ip6|dns|dns4|dns6/<host>/tcp/<port>[/p2p/<id>]`) of
/// `peer_id` to TCP socket addresses. Other transports (QUIC, WebSocket, relays) are not dialable by
/// P2P-A, and the addresses of other peers are none of this one (`peer.SplitAddr`).
async fn resolve_tcp_multiaddr(peer_id: &ModernPeerId, addr: &Multiaddr) -> Vec<SocketAddr> {
    let protos = addr.protocols();
    let (host, port) = match protos {
        [h, MaProtocol::Tcp(p)] => (h, *p),
        [h, MaProtocol::Tcp(p), MaProtocol::P2p(id)] if id == peer_id => (h, *p),
        _ => return Vec::new(),
    };
    match host {
        MaProtocol::Ip4(v4) => vec![SocketAddr::new(IpAddr::V4(*v4), port)],
        MaProtocol::Ip6(v6) => vec![SocketAddr::new(IpAddr::V6(*v6), port)],
        MaProtocol::Dns(name) | MaProtocol::Dns4(name) | MaProtocol::Dns6(name) => {
            let want_v4 = matches!(host, MaProtocol::Dns4(_));
            let want_v6 = matches!(host, MaProtocol::Dns6(_));
            match tokio::net::lookup_host((name.as_str(), port)).await {
                Ok(it) => it
                    .filter(|sa| (!want_v4 || sa.is_ipv4()) && (!want_v6 || sa.is_ipv6()))
                    .collect(),
                Err(_) => Vec::new(),
            }
        }
        _ => Vec::new(),
    }
}

/// `base` moved by up to [`DIAL_LOOP_JITTER`] either way; `unit`, from -1 to 1, says how far
/// (`JitteredDialInterval`).
fn jittered_dial_interval(base: Duration, unit: f64) -> Duration {
    if base.is_zero() {
        return base;
    }
    let nanos = base.as_nanos() as f64 * (1.0 + DIAL_LOOP_JITTER * unit.clamp(-1.0, 1.0));
    Duration::from_nanos(nanos.round() as u64).max(Duration::from_millis(1))
}

/// The wait before the next tick of a dial loop, drawn anew each time so that nodes started
/// together do not keep dialling each other at the same moment (`RandomDialLoopInterval`).
fn random_dial_loop_interval(base: Duration) -> Duration {
    let sample = WyRand::from_entropy().next_u64() as f64 / u64::MAX as f64;
    jittered_dial_interval(base, sample * 2.0 - 1.0)
}

/// Peers and streams by remote peer id.
#[derive(Default)]
struct PeerTable {
    peer_map: HashMap<String, Arc<ModernPeer>>,
    /// Peers an automatic dial is working on (`dialingPeers`).
    dialing: HashSet<String>,
    /// Streams the remote opened that are in their handshake, with the origin group each one counts
    /// against (`inFlightHandshakes`, `inFlightOriginCounts`).
    inbound_handshaking: HashMap<String, String>,
    /// How many streams we opened are in their handshake (`outboundHandshaking`).
    outbound_handshaking: HashMap<String, usize>,
    dial_hints: DialHints,
    shutting_down: bool,
}

impl PeerTable {
    /// Inbound peers and handshakes that count against origin `group`.
    fn origin_in_use(&self, group: &str) -> usize {
        let peers = self.peer_map.values();
        peers
            .filter(|p| p.inbound && p.origin_group == group)
            .count()
            + self
                .inbound_handshaking
                .values()
                .filter(|g| *g == group)
                .count()
    }

    /// Whether the remote already has a stream with us that it opened or that was adopted.
    fn has_peer_or_inbound(&self, key: &str) -> bool {
        self.peer_map.contains_key(key) || self.inbound_handshaking.contains_key(key)
    }
}

#[derive(Clone, Copy)]
enum MarkKind {
    Dialing,
    InboundHandshake,
    OutboundHandshake,
}

/// One "in progress" entry of [`PeerTable`]. Only its owner removes it, once: with [`Mark::clear`]
/// in the critical section that adopts the peer, or else on drop.
struct Mark {
    peer_mu: Arc<RwLock<PeerTable>>,
    key: String,
    kind: MarkKind,
    held: bool,
}

impl Mark {
    fn clear(&mut self, pt: &mut PeerTable) {
        if !std::mem::take(&mut self.held) {
            return;
        }
        match self.kind {
            MarkKind::Dialing => {
                pt.dialing.remove(&self.key);
            }
            MarkKind::InboundHandshake => {
                pt.inbound_handshaking.remove(&self.key);
            }
            MarkKind::OutboundHandshake => {
                if let Some(n) = pt.outbound_handshaking.get_mut(&self.key) {
                    *n -= 1;
                    if *n == 0 {
                        pt.outbound_handshaking.remove(&self.key);
                    }
                }
            }
        }
    }
}

impl Drop for Mark {
    fn drop(&mut self) {
        if self.held {
            let peer_mu = Arc::clone(&self.peer_mu);
            self.clear(&mut peer_mu.write());
        }
    }
}

/// Who opened a `/znn/eth/1` stream, with what is released once it is adopted or over.
enum StreamRole {
    Inbound {
        origin_group: String,
        /// Its place among the inbound peers, held for the whole session (`inboundSem`).
        slot: OwnedSemaphorePermit,
    },
    Outbound {
        /// The `dialing` mark of the automatic dial behind the stream, if any (`dialClaim`).
        claim: Option<Mark>,
    },
}

/// Why a `/znn/eth/1` handshake failed.
enum HandshakeError {
    /// The stream broke, or the remote refused us.
    Broken(P2pError),
    /// We refuse the remote and tell it why.
    Refused(DiscReason),
}

/// Connection manager settings.
#[derive(Clone, Copy)]
struct ConnMgrLimits {
    low: usize,
    high: usize,
    grace: Duration,
    trim_period: Duration,
}

#[derive(Clone, Debug)]
struct DialBackoff {
    attempts: u32,
    next_dial: Instant,
}

struct RunningHandles {
    ctx_cancel: CancellationToken,
    transport: Arc<TransportShared>,
    discovery_wg: Arc<TaskCounter>,
    loop_wg: Arc<TaskCounter>,
    our_handshake: ModernProtoHandshake,
    /// One permit per inbound peer or handshake (`inboundSem`).
    inbound_slots: Arc<Semaphore>,
    rt_handle: tokio::runtime::Handle,
}

impl RunningHandles {
    /// Of two streams that we and `remote` opened to each other at the same time, whether ours is
    /// kept (`outboundWinsSimultaneousDial`). The remote compares the same two ids, so both sides
    /// keep the same stream.
    fn outbound_wins(&self, remote: NodeId) -> bool {
        self.our_handshake.id < remote
    }

    /// Whether `remote` has the tie-break rule, waiting a moment for it to say so on `sessions`
    /// (`waitIdentifyForTieBreaker`). Never call with `peer_mu` held.
    async fn learn_tie_break(
        &self,
        remote: &ModernPeerId,
        sessions: &[Arc<ModernPeerSession>],
    ) -> bool {
        let server = &self.transport.server;
        let known = server.wait_tie_break_known(remote, sessions);
        tokio::select! {
            () = self.ctx_cancel.cancelled() => {}
            _ = tokio::time::timeout(IDENTIFY_TIE_BREAK_WAIT, known) => {}
        }
        server.known_protocols(remote).tie_break
    }
}

#[cfg(test)]
type TestStartHook = Arc<dyn Fn() -> Result<(), P2pError> + Send + Sync>;

#[cfg(test)]
type AsyncTestHook = Arc<dyn Fn() -> BoxFuture<'static, ()> + Send + Sync>;

#[cfg(test)]
type CloseDecisionHook = Arc<dyn Fn(bool) + Send + Sync>;

/// Zenon P2P server on the P2P-A transport (`OWNERSHIP.tsv` row 38, `libp2p.Server`).
pub struct ModernBackend {
    cfg: ModernBackendConfig,
    /// Lifecycle mutex (`lock` in `OWNERSHIP.tsv` row 38).
    lock: AsyncMutex<()>,
    running: std::sync::atomic::AtomicBool,
    /// Adopted peers, handshakes and dials in progress (`peer_mu` in `OWNERSHIP.tsv` row 38).
    peer_mu: Arc<RwLock<PeerTable>>,
    /// Per-peer exponential dial backoff (`backoff_mu` in `OWNERSHIP.tsv` row 38).
    backoff_mu: SyncMutex<HashMap<String, DialBackoff>>,
    /// Lock-free handle to persistent peer database (`AtomicView<Option<Arc<PeerDb>>>`).
    peerdb: AtomicView<Option<Arc<PeerDb>>>,
    refreshing_dht: Arc<std::sync::atomic::AtomicBool>,
    handles: RwLock<Option<Arc<RunningHandles>>>,
    driver_handle: AsyncMutex<Option<JoinHandle<()>>>,
    #[cfg(test)]
    test_start_hook: RwLock<Option<TestStartHook>>,
    #[cfg(test)]
    test_refresh_hook: RwLock<Option<AsyncTestHook>>,
    #[cfg(test)]
    test_dial_adopt_hook: RwLock<Option<AsyncTestHook>>,
    #[cfg(test)]
    test_close_decision_hook: RwLock<Option<CloseDecisionHook>>,
    #[cfg(test)]
    test_conn_mgr_limits: RwLock<Option<ConnMgrLimits>>,
}

impl ModernBackend {
    pub fn new(mut cfg: ModernBackendConfig) -> Arc<Self> {
        // `NewServer` reads 0 as "not set".
        if cfg.max_peers == 0 {
            cfg.max_peers = DEFAULT_MAX_PEERS;
        }
        if cfg.min_connected_peers == 0 {
            cfg.min_connected_peers = DEFAULT_MIN_CONNECTED_PEERS;
        }
        cfg.bootstrap_peers = merge_by_peer(&cfg.bootstrap_peers);
        // `parsePeerAddrList`, without a word.
        if let Some(key) = &cfg.private_key {
            let ourselves = peer_id_from_ecdsa(key);
            cfg.bootstrap_peers.retain(|p| p.id != ourselves);
        }
        Arc::new(Self {
            cfg,
            lock: AsyncMutex::new(()),
            running: std::sync::atomic::AtomicBool::new(false),
            peer_mu: Arc::new(RwLock::new(PeerTable::default())),
            backoff_mu: SyncMutex::new(HashMap::new()),
            peerdb: AtomicView::new(Arc::new(None)),
            refreshing_dht: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            handles: RwLock::new(None),
            driver_handle: AsyncMutex::new(None),
            #[cfg(test)]
            test_start_hook: RwLock::new(None),
            #[cfg(test)]
            test_refresh_hook: RwLock::new(None),
            #[cfg(test)]
            test_dial_adopt_hook: RwLock::new(None),
            #[cfg(test)]
            test_close_decision_hook: RwLock::new(None),
            #[cfg(test)]
            test_conn_mgr_limits: RwLock::new(None),
        })
    }

    pub fn is_running(&self) -> bool {
        self.running.load(std::sync::atomic::Ordering::Acquire)
    }

    /// Addresses this node advertises (bound listen address, expanded to local interface
    /// addresses when bound to an unspecified IP, plus confirmed external addresses).
    pub fn listen_multiaddrs(&self) -> Vec<Multiaddr> {
        self.handles
            .read()
            .as_ref()
            .map(|h| h.transport.listen_addrs())
            .unwrap_or_default()
    }

    pub fn local_peer_id(&self) -> Option<ModernPeerId> {
        self.handles
            .read()
            .as_ref()
            .map(|h| h.transport.local_peer_id.clone())
    }

    pub fn peerdb(&self) -> Option<Arc<PeerDb>> {
        self.peerdb.load().as_ref().clone()
    }
    /// Number of peer slots reserved for outbound peers (`Server.reservedOutbound`).
    pub(crate) fn reserved_outbound(&self) -> usize {
        if self.cfg.no_dial {
            return 0;
        }
        self.cfg.min_connected_peers.min(self.cfg.max_peers / 2)
    }

    /// Maximum slots inbound peers may occupy (`Server.maxInboundPeers`).
    pub(crate) fn max_inbound_peers(&self) -> usize {
        self.cfg.max_peers.saturating_sub(self.reserved_outbound())
    }

    /// Maximum inbound peers permitted from a single origin group (`Server.maxInboundPerOrigin`).
    pub(crate) fn max_inbound_per_origin(&self) -> usize {
        (self.max_inbound_peers() / INBOUND_ORIGIN_DIVISOR).max(MIN_INBOUND_PER_ORIGIN)
    }

    /// Origin group an inbound peer counts against, or `""` when exempt (`Server.inboundOriginGroup`).
    pub(crate) fn inbound_origin_group(
        &self,
        pid: &ModernPeerId,
        remote_addr: Option<&Multiaddr>,
    ) -> String {
        if self.cfg.bootstrap_peers.iter().any(|pi| pi.id == *pid) {
            return String::new();
        }
        let origin = observed_origin(remote_addr);
        if origin == RELAYED_ORIGIN {
            return RELAYED_ORIGIN.to_owned();
        }
        let ip = origin
            .parse::<IpAddr>()
            .ok()
            .or_else(|| zoned_ip6(remote_addr));
        if let Some(addr) = ip {
            if is_exempt_local_ip(addr) {
                return String::new();
            }
        }
        subnet_key(ip)
    }

    /// Whether origin `group` has room for another inbound peer. Exempt peers have no group.
    fn origin_has_room(&self, pt: &PeerTable, group: &str) -> bool {
        group.is_empty() || pt.origin_in_use(group) < self.max_inbound_per_origin()
    }

    /// Computes `(deficit, total_peers, outbound_peers)` (`Server.outboundDeficit`).
    pub(crate) fn outbound_deficit(&self) -> (usize, usize, usize) {
        let (peers, outbound) = {
            let pt = self.peer_mu.read();
            let total = pt.peer_map.len();
            let out = pt.peer_map.values().filter(|p| !p.inbound).count();
            (total, out)
        };
        let mut deficit = self.cfg.min_connected_peers.saturating_sub(outbound);
        let free = self.cfg.max_peers.saturating_sub(peers);
        if deficit > free {
            deficit = free;
        }
        (deficit, peers, outbound)
    }

    /// Starts the server (`libp2p.Server.Start`).
    ///
    /// On any mid-startup failure, unwinds all opened resources (`startup_cleanup`) so
    /// the listener and peerDB lock are released cleanly.
    pub async fn start_server(self: &Arc<Self>) -> Result<(), P2pError> {
        let _guard = self.lock.lock().await;
        if self.running.load(std::sync::atomic::Ordering::Acquire) {
            return Err(P2pError::ServerAlreadyRunning);
        }
        zinfo!(target: targets::P2P, "Starting Server (libp2p protocol on P2P-A)");

        let Some(ref priv_key) = self.cfg.private_key else {
            return Err(P2pError::other(
                "Server.PrivateKey must be set to a non-nil key",
            ));
        };

        let identity = ecdsa_to_modern_identity(priv_key);
        let local_peer_id = identity.peer_id();

        // Reset peer table and backoff state.
        *self.peer_mu.write() = PeerTable {
            dial_hints: self.dial_hints(&local_peer_id),
            ..PeerTable::default()
        };
        self.backoff_mu.lock().clear();

        let listen_sa = parse_listen_socket_addr(&self.cfg.listen_addr)?;

        // Open optional persistent PeerDb: quarantine and recreate ONLY on genuine
        // on-disk corruption; propagate lock/permission/IO errors matching Go
        // `p2p/libp2p/server.go:724-727`.
        if !self.cfg.peerstore_dir.is_empty() {
            let pdb = PeerDb::open_or_recover(&self.cfg.peerstore_dir).map_err(|e| {
                P2pError::other(format!(
                    "open peer database at {:?}: {e}",
                    self.cfg.peerstore_dir
                ))
            })?;
            self.peerdb.store(Arc::new(Some(pdb)));
            zinfo!(target: targets::P2P, path = %self.cfg.peerstore_dir, "peer database opened");
        }

        // Held until the driver is in it. Nothing below waits from the bind to there, so
        // `stop_server` finds all or nothing of a start that is dropped.
        let mut driver_handle = self.driver_handle.lock().await;

        // Bind the P2P-A transport (always unwind PeerDb on failure). It has no limit on peers of
        // its own, only those of `ConnLimiter`; Zenon-level admission (`max_peers`, inbound
        // reservation, per-origin bounds) and `BasicConnMgr` trimming apply above it.
        let discovery = self.cfg.discovery;
        let modern_cfg = ModernConfig {
            enable_kad: discovery,
            tie_break: true,
            max_peers: usize::MAX,
            ..ModernConfig::default()
        };
        let (server, events_rx) =
            match ModernServer::bind_with_events(listen_sa, identity, modern_cfg).await {
                Ok(pair) => pair,
                Err(err) => {
                    self.cleanup_peerdb_only();
                    return Err(P2pError::other(format!("listen on {listen_sa}: {err}")));
                }
            };
        let server = Arc::new(server);

        // Seed Kad with configured bootstrap peers if discovery is on.
        if discovery {
            for bp in &self.cfg.bootstrap_peers {
                if !bp.addrs.is_empty() {
                    server.add_kad_peer(
                        bp.id.clone(),
                        bp.addrs.iter().map(Multiaddr::to_vec).collect(),
                    );
                }
            }
        }

        let ctx_cancel = CancellationToken::new();
        let discovery_wg = TaskCounter::new();
        let loop_wg = TaskCounter::new();
        let (cmd_tx, cmd_rx) = mpsc::unbounded_channel();

        let transport = Arc::new(TransportShared {
            local_peer_id,
            server: Arc::clone(&server),
            peer_origins: RwLock::new(HashMap::new()),
            identified_addrs: RwLock::new(HashMap::new()),
            confirmed_external: RwLock::new(Vec::new()),
            nat_external: RwLock::new(None),
            cmd_tx,
            has_kad: discovery,
        });

        let transport_driver = Arc::clone(&transport);
        let peer_mu_driver = Arc::clone(&self.peer_mu);
        let limits = ConnMgrLimits {
            low: self.cfg.max_peers,
            high: self.cfg.max_peers.saturating_add(CONN_MGR_HEADROOM),
            grace: CONN_MGR_GRACE,
            trim_period: CONN_MGR_SILENCE_PERIOD,
        };
        #[cfg(test)]
        let limits = (*self.test_conn_mgr_limits.read()).unwrap_or(limits);
        let driver_task = tokio::spawn(run_transport_driver(
            transport_driver,
            peer_mu_driver,
            cmd_rx,
            events_rx,
            limits,
        ));

        // `localProtoHandshake`, with `NewServer`'s defaults for a missing name and protocols.
        let name = match self.cfg.name.as_str() {
            "" => DEFAULT_NODE_NAME.to_owned(),
            name => name.to_owned(),
        };
        let mut caps: Vec<Cap> = self.cfg.protocols.iter().map(Protocol::cap).collect();
        if caps.is_empty() {
            caps.push(Cap::new("eth", 61));
        }
        let our_handshake = ModernProtoHandshake {
            version: LIBP2P_BASE_PROTOCOL_VERSION,
            name,
            caps,
            listen_port: u64::from(server.listen_addr().port()),
            id: pubkey_to_node_id(priv_key.verifying_key()),
        };

        let run_handles = Arc::new(RunningHandles {
            ctx_cancel: ctx_cancel.clone(),
            transport: Arc::clone(&transport),
            discovery_wg: Arc::clone(&discovery_wg),
            loop_wg: Arc::clone(&loop_wg),
            our_handshake,
            inbound_slots: Arc::new(Semaphore::new(self.max_inbound_peers().max(1))),
            rt_handle: tokio::runtime::Handle::current(),
        });
        *self.handles.write() = Some(Arc::clone(&run_handles));
        *driver_handle = Some(driver_task);
        drop(driver_handle);

        // Optional test hook exercising mid-startup failure cleanup.
        #[cfg(test)]
        {
            let hook = self.test_start_hook.read().clone();
            if let Some(hook) = hook {
                if let Err(err) = hook() {
                    self.startup_cleanup_locked().await;
                    return Err(err);
                }
            }
        }

        // Launch inbound `/znn/eth/1` stream accept loop.
        {
            let srv = Arc::clone(self);
            let cancel = ctx_cancel.clone();
            let guard = loop_wg.guard();
            let server_in = Arc::clone(&server);
            tokio::spawn(async move {
                let _g = guard;
                srv.accept_incoming_streams(server_in, cancel).await;
            });
        }

        // UPnP / NAT-PMP port mapping (hand-rolled `legacy::nat`, replacing libp2p `upnp`).
        if self.cfg.nat_port_map {
            let port = server.listen_addr().port();
            let nat_impl = nat::any();
            {
                let cancel = ctx_cancel.clone();
                let guard = loop_wg.guard();
                let m = Arc::clone(&nat_impl);
                tokio::spawn(async move {
                    let _g = guard;
                    nat::map(m, cancel, "tcp", port, port, "zenon libp2p").await;
                });
            }
            {
                let cancel = ctx_cancel.clone();
                let guard = loop_wg.guard();
                let tr = Arc::clone(&transport);
                tokio::spawn(async move {
                    let _g = guard;
                    loop {
                        if let Ok(ip) = nat_impl.external_ip().await {
                            if !ip.is_unspecified() {
                                *tr.nat_external.write() =
                                    Some(socket_to_multiaddr(SocketAddr::new(ip, port)));
                                tr.refresh_advertised();
                            }
                        }
                        tokio::select! {
                            () = cancel.cancelled() => return,
                            () = tokio::time::sleep(NAT_EXTERNAL_IP_REFRESH) => {}
                        }
                    }
                });
            }
        }

        // Mark running BEFORE kicking off outbound bootstrap dials.
        self.running
            .store(true, std::sync::atomic::Ordering::Release);

        // Immediate dials of configured peers and hints + warm bootstrap from PeerDb.
        if !self.cfg.no_dial {
            let (configured, hinted) = self.dial_targets();
            let nobody = configured.is_empty() && hinted.is_empty();
            let at_once = self.cfg.min_connected_peers.min(self.cfg.max_peers);
            for info in configured
                .into_iter()
                .chain(hinted.into_iter().take(at_once))
            {
                self.dial_auto(info);
            }

            let warm_dials = self.warm_bootstrap();
            if nobody && warm_dials == 0 {
                zwarn!(
                    target: targets::P2P,
                    "no libp2p bootstrap peers configured and no remembered peers; node awaits inbound peers"
                );
            }
        }

        // Peer maintenance loop (periodic redial of configured peers and hints).
        {
            let srv = Arc::clone(self);
            let cancel = ctx_cancel.clone();
            let guard = loop_wg.guard();
            tokio::spawn(async move {
                let _g = guard;
                srv.peer_maintenance_loop(cancel).await;
            });
        }

        // Kademlia periodic bootstrap (`kad.bootstrap()` + 60s refresh), tracked in
        // `discovery_wg` so `stop()` drains it before closing the transport.
        if discovery {
            let srv = Arc::clone(self);
            let cancel = ctx_cancel.clone();
            let guard = discovery_wg.guard();
            tokio::spawn(async move {
                let _g = guard;
                srv.kad_bootstrap_loop(cancel).await;
            });
        }

        // DHT discovery loop (tracked in SEPARATE discovery_wg!).
        if discovery && !self.cfg.no_dial {
            let srv = Arc::clone(self);
            let cancel = ctx_cancel.clone();
            let guard = discovery_wg.guard();
            tokio::spawn(async move {
                let _g = guard;
                srv.dht_discovery_loop(cancel).await;
            });
        }

        zinfo!(target: targets::P2P, peer_id = %transport.local_peer_id, addrs = ?transport.listen_addrs(), "Listening (libp2p protocol on P2P-A)");
        Ok(())
    }

    /// Kademlia bootstrap: an immediate lookup once the bootstrap dials had a moment to land,
    /// then one every [`KAD_PERIODIC_BOOTSTRAP`] (`kad.bootstrap()` + periodic bootstrap).
    async fn kad_bootstrap_loop(self: Arc<Self>, cancel: CancellationToken) {
        let mut delay = Duration::from_secs(1);
        loop {
            tokio::select! {
                () = cancel.cancelled() => return,
                () = tokio::time::sleep(delay) => {}
            }
            if let Some(handles) = self.handles.read().clone() {
                self.trigger_dht_refresh(&handles);
            }
            delay = KAD_PERIODIC_BOOTSTRAP;
        }
    }

    fn cleanup_peerdb_only(&self) {
        if let Some(pdb) = self.peerdb.swap(Arc::new(None)).as_ref().clone() {
            let _ = pdb.close();
        }
    }

    #[cfg(test)]
    async fn startup_cleanup_locked(&self) {
        let handles = self.handles.write().take();
        let driver_jh = self.driver_handle.lock().await.take();
        if let Some(ref h) = handles {
            h.ctx_cancel.cancel();
            h.discovery_wg.wait().await;
            let _ = h.transport.cmd_tx.send(TransportCmd::Shutdown);
        }
        if let Some(jh) = driver_jh {
            let _ = jh.await;
        }
        if let Some(ref h) = handles {
            h.loop_wg.wait().await;
        }
        self.cleanup_peerdb_only();
    }

    /// Stops the server following `OWNERSHIP.tsv` row 38 strict teardown order:
    /// 1. Under `lock`: mark `running = false`, mark `shutting_down = true` under `peer_mu`,
    ///    cancel `ctx`, drain `discovery_wg` BEFORE closing the DHT/transport, shut down the
    ///    transport driver (which stops the P2P-A server and so frees the port), disconnect active
    ///    peers, forget the handles, swap `peerdb` to `None`.
    /// 2. Release `lock`!
    /// 3. Outside `lock`: drain `loop_wg` BEFORE closing `peerdb`.
    pub async fn stop_server(&self) {
        let (loop_wg, peerdb) = {
            let _guard = self.lock.lock().await;
            // A start that broke off has left something as well.
            self.running
                .store(false, std::sync::atomic::Ordering::Release);

            let active_peers: Vec<Arc<ModernPeer>> = {
                let mut pt = self.peer_mu.write();
                pt.shutting_down = true;
                pt.peer_map.values().cloned().collect()
            };

            let handles = self.handles.read().clone();

            if let Some(ref h) = handles {
                // Step 1: Cancel context and drain discovery_wg BEFORE closing DHT/transport!
                h.ctx_cancel.cancel();
                h.discovery_wg.wait().await;

                // Step 2: Disconnect active peers cleanly before tearing down the transport.
                for p in &active_peers {
                    p.disconnect(DiscReason::QUITTING);
                }
                // Let every `Disc` out first; each one takes at most `DISC_WRITE_TIMEOUT`.
                let ended = async {
                    for p in &active_peers {
                        p.stream_ended().await;
                    }
                };
                let _ = tokio::time::timeout(2 * DISC_WRITE_TIMEOUT, ended).await;

                // Step 3: Shut down the transport driver (stops the P2P-A server + DHT).
                let _ = h.transport.cmd_tx.send(TransportCmd::Shutdown);
            }
            let mut driver = self.driver_handle.lock().await;
            if let Some(task) = driver.as_mut() {
                let _ = task.await;
            }
            *driver = None;
            *self.handles.write() = None;

            let pdb = self.peerdb.swap(Arc::new(None)).as_ref().clone();
            let lwg = handles.map(|h| Arc::clone(&h.loop_wg));
            (lwg, pdb)
        };

        // Wait OUTSIDE `lock` so running peer hooks / handlers never deadlock!
        if let Some(lwg) = loop_wg {
            lwg.wait().await;
        }

        if let Some(pdb) = peerdb {
            if let Err(err) = pdb.close() {
                zwarn!(target: targets::P2P, reason = %err, "error closing peer database");
            }
        }
    }

    async fn accept_incoming_streams(
        self: Arc<Self>,
        server: Arc<ModernServer>,
        cancel: CancellationToken,
    ) {
        loop {
            let next = tokio::select! {
                biased;
                () = cancel.cancelled() => return,
                item = server.accept_eth_stream() => item,
            };
            let Some(IncomingEthStream { session, stream }) = next else {
                return;
            };
            let Some(handles) = self.handles.read().clone() else {
                return;
            };
            let remote_peer = session.remote_peer_id().clone();
            let rw = StreamRw::new(stream.into_inner(), stream_meta(session));
            let srv = Arc::clone(&self);
            let guard = handles.loop_wg.guard();
            tokio::spawn(async move {
                let _g = guard;
                srv.handle_stream(remote_peer, rw).await;
            });
        }
    }

    /// Handles an inbound `/znn/eth/1` stream (`handleInboundStream`). A refused stream gets `Disc`
    /// and `FIN`; its connection stays open.
    pub(crate) async fn handle_stream(
        self: &Arc<Self>,
        remote_peer: ModernPeerId,
        rw: Arc<StreamRw>,
    ) {
        let Some(handles) = self.handles.read().clone() else {
            rw.reset();
            return;
        };
        let Ok(expected_id) = node_id_from_peer_id(&remote_peer) else {
            let reason = DiscReason::INVALID_IDENTITY;
            return rw.end_with_disc(reason, StreamEnd::Fin).await;
        };
        if expected_id == handles.our_handshake.id {
            return rw.end_with_disc(DiscReason::SELF, StreamEnd::Fin).await;
        }
        let key = remote_peer.to_string();
        let origin_group = self.inbound_origin_group(&remote_peer, rw.meta().remote_addr.as_ref());

        let server = &handles.transport.server;
        let known = server.known_protocols(&remote_peer);
        let mut tie_break = known.tie_break.then_some(true);
        let (mark, slot) = loop {
            let admitted = {
                let mut pt = self.peer_mu.write();
                let wins = handles.outbound_wins(expected_id);
                self.admit_inbound_stream(&mut pt, &handles, &key, &origin_group, tie_break, wins)
            };
            match admitted {
                Ok(Some(admitted)) => break admitted,
                Ok(None) => {
                    let conn = rw.meta().conn.as_slice();
                    tie_break = Some(handles.learn_tie_break(&remote_peer, conn).await);
                }
                Err(reason) => {
                    zdebug!(target: targets::P2P, peer = %remote_peer, reason = %reason, "refusing inbound stream");
                    return rw.end_with_disc(reason, StreamEnd::Fin).await;
                }
            }
        };
        let role = StreamRole::Inbound { origin_group, slot };
        if let Err(err) = self
            .setup_stream(handles, rw, remote_peer.clone(), expected_id, mark, role)
            .await
        {
            zdebug!(target: targets::P2P, peer = %remote_peer, error = %err, "inbound stream setup failed");
        }
    }

    /// Decides whether an inbound stream may start its handshake, and takes its slot. Returns
    /// `None` when that depends on whether the remote has the tie-break rule and `tie_break` does
    /// not say.
    fn admit_inbound_stream(
        &self,
        pt: &mut PeerTable,
        handles: &RunningHandles,
        key: &str,
        origin_group: &str,
        tie_break: Option<bool>,
        outbound_wins: bool,
    ) -> Result<Option<(Mark, OwnedSemaphorePermit)>, DiscReason> {
        if pt.shutting_down {
            return Err(DiscReason::QUITTING);
        }
        let existing = pt.peer_map.get(key);
        let handshaking = pt.outbound_handshaking.contains_key(key);
        let replaces =
            existing.is_some_and(|p| p.can_be_superseded(true, outbound_wins, Instant::now()));
        if tie_break.is_none() && (replaces || handshaking && !outbound_wins) {
            return Ok(None);
        }
        // A remote without the rule keeps whichever stream it adopts first, so our handshake in
        // progress wins.
        let has_rule = tie_break == Some(true);
        if handshaking && (outbound_wins || !has_rule)
            || existing.is_some() && !(replaces && has_rule)
            || pt.inbound_handshaking.contains_key(key)
        {
            return Err(DiscReason::ALREADY_CONNECTED);
        }
        if existing.is_none() && pt.peer_map.len() >= self.cfg.max_peers
            || !self.origin_has_room(pt, origin_group)
        {
            return Err(DiscReason::TOO_MANY_PEERS);
        }
        let slot = Arc::clone(&handles.inbound_slots)
            .try_acquire_owned()
            .map_err(|_| DiscReason::TOO_MANY_PEERS)?;
        pt.inbound_handshaking
            .insert(key.to_owned(), origin_group.to_owned());
        Ok(Some((self.mark(key, MarkKind::InboundHandshake), slot)))
    }

    /// Takes ownership of an entry just added to the peer table.
    fn mark(&self, key: &str, kind: MarkKind) -> Mark {
        Mark {
            peer_mu: Arc::clone(&self.peer_mu),
            key: key.to_owned(),
            kind,
            held: true,
        }
    }

    /// Runs the handshake on `rw`, adopts the peer and starts its session (`setupStream`).
    ///
    /// `Ok` also covers a stream given up because the peer is connected by another one; only an
    /// error counts against the peer's dial backoff.
    async fn setup_stream(
        self: &Arc<Self>,
        handles: Arc<RunningHandles>,
        rw: Arc<StreamRw>,
        remote: ModernPeerId,
        expected_id: NodeId,
        mut mark: Mark,
        role: StreamRole,
    ) -> Result<(), P2pError> {
        let key = remote.to_string();
        let inbound = matches!(role, StreamRole::Inbound { .. });
        let handshake = self.do_proto_handshake(&rw, &handles.our_handshake).await;
        let phs = match handshake.and_then(|phs| self.check_handshake(phs, expected_id)) {
            Ok(phs) => phs,
            Err(HandshakeError::Broken(err)) => {
                rw.reset_and_drop().await;
                if !inbound && self.peer_mu.read().has_peer_or_inbound(&key) {
                    return Ok(());
                }
                return Err(err);
            }
            Err(HandshakeError::Refused(reason)) => {
                rw.end_with_disc(reason, StreamEnd::Reset).await;
                self.close_conn_if_disconnected(&rw, &key);
                return Err(P2pError::Disc(reason));
            }
        };

        #[cfg(test)]
        if !inbound {
            let hook = self.test_dial_adopt_hook.read().clone();
            if let Some(hook) = hook {
                hook().await;
            }
        }

        // We may have opened the stream on a connection the remote dialled. Only one we dialled
        // proves that the peer can be reached.
        let dial_confirmed = !inbound && rw.meta().conn.as_ref().is_some_and(|c| !c.is_inbound());
        let (origin_group, slot, mut claim) = match role {
            StreamRole::Inbound { origin_group, slot } => (origin_group, Some(slot), None),
            StreamRole::Outbound { claim } => (String::new(), None, claim),
        };
        let peer = ModernPeer::from_stream(
            Arc::clone(&rw),
            phs.id,
            phs.caps,
            phs.name,
            &self.cfg.protocols,
            inbound,
            origin_group,
        );

        let wins = handles.outbound_wins(expected_id);
        let replaces = |old: &Arc<ModernPeer>| old.can_be_superseded(inbound, wins, Instant::now());
        let mut tie_break = handles.transport.server.known_protocols(&remote).tie_break;
        if !tie_break {
            let collides = self.peer_mu.read().peer_map.get(&key).is_some_and(replaces);
            if collides {
                let conn = rw.meta().conn.as_slice();
                tie_break = handles.learn_tie_break(&remote, conn).await;
            }
        }

        let adopted = {
            let mut pt = self.peer_mu.write();
            mark.clear(&mut pt);
            let loser = pt.peer_map.get(&key).cloned();
            if pt.shutting_down {
                Err(DiscReason::QUITTING)
            } else if loser
                .as_ref()
                .is_some_and(|old| !tie_break || !replaces(old))
            {
                Err(DiscReason::ALREADY_CONNECTED)
            } else if loser.is_none() && pt.peer_map.len() >= self.cfg.max_peers
                || !self.origin_has_room(&pt, &peer.origin_group)
            {
                Err(DiscReason::TOO_MANY_PEERS)
            } else {
                if let Some(old) = &loser {
                    old.supersede();
                }
                if dial_confirmed {
                    self.record_dial_success(&key);
                    pt.dial_hints.forget(&remote);
                }
                if let Some(claim) = &mut claim {
                    claim.clear(&mut pt);
                }
                peer.admit(Instant::now(), self.can_close_conn(&key));
                pt.peer_map.insert(key.clone(), Arc::clone(&peer));
                handles
                    .transport
                    .protect(remote.clone(), ZENON_PEER_PROTECT_TAG);
                Ok((loser, handles.loop_wg.guard()))
            }
        };
        let (loser, guard) = match adopted {
            Ok(adopted) => adopted,
            Err(reason) => {
                rw.end_with_disc(reason, StreamEnd::Reset).await;
                return match reason {
                    DiscReason::ALREADY_CONNECTED => Ok(()),
                    DiscReason::QUITTING => Err(P2pError::ServerStopped),
                    _ => Err(P2pError::Disc(reason)),
                };
            }
        };

        let srv = Arc::clone(self);
        tokio::spawn(async move {
            let _g = guard;
            // Only the losing stream ends. Its subprotocols must be done before new ones start for
            // the same node.
            if let Some(loser) = loser {
                loser.retire().await;
            }
            srv.run_peer(&handles, peer, remote, dial_confirmed).await;
            drop(slot);
        });
        Ok(())
    }

    /// Checks the remote's handshake against its authenticated identity and our protocols.
    fn check_handshake(
        &self,
        phs: ModernProtoHandshake,
        expected_id: NodeId,
    ) -> Result<ModernProtoHandshake, HandshakeError> {
        let refusal = if phs.version != LIBP2P_BASE_PROTOCOL_VERSION {
            DiscReason::INCOMPATIBLE_VERSION
        } else if phs.id != expected_id {
            DiscReason::UNEXPECTED_IDENTITY
        } else if !self.cfg.protocols.is_empty()
            && count_matching_protocols(&self.cfg.protocols, &phs.caps) == 0
        {
            DiscReason::USELESS_PEER
        } else {
            return Ok(phs);
        };
        Err(HandshakeError::Refused(refusal))
    }

    /// Closes the connection under `rw` unless its peer is adopted (`closeConnIfDisconnected`).
    /// `peer_mu` is held throughout, so a peer adopted meanwhile keeps its connection.
    fn close_conn_if_disconnected(&self, rw: &StreamRw, key: &str) {
        let pt = self.peer_mu.read();
        let close = !pt.peer_map.contains_key(key);
        #[cfg(test)]
        if let Some(hook) = self.test_close_decision_hook.read().clone() {
            hook(close);
        }
        if close {
            rw.close_conn();
        }
        drop(pt);
    }

    /// The connection of a session that ended may be closed unless another stream of the same peer
    /// needs it: an adopted one, or one still in its handshake (`canCloseConn`).
    fn can_close_conn(&self, key: &str) -> CanCloseConn {
        let peer_mu = Arc::clone(&self.peer_mu);
        let key = key.to_owned();
        Box::new(move |peer| {
            let pt = peer_mu.read();
            if peer.is_superseded() {
                return false;
            }
            let replaced = pt
                .peer_map
                .get(&key)
                .is_some_and(|cur| !std::ptr::eq(Arc::as_ptr(cur), peer));
            !replaced
                && !pt.inbound_handshaking.contains_key(&key)
                && !pt.outbound_handshaking.contains_key(&key)
        })
    }

    async fn do_proto_handshake(
        &self,
        rw: &StreamRw,
        our: &ModernProtoHandshake,
    ) -> Result<ModernProtoHandshake, HandshakeError> {
        let broken = |what: &str, err: P2pError| {
            HandshakeError::Broken(P2pError::other(format!("{what} handshake: {err}")))
        };
        // Writes have the same time limit. go-zenon-v1 waits for its own before it looks at what
        // came in.
        let (sent, received) = tokio::join!(
            send(rw, LIBP2P_HANDSHAKE_MSG, our),
            rw.read_msg_limited_timeout(LIBP2P_HANDSHAKE_MAX_SIZE, HANDSHAKE_TIMEOUT),
        );
        let mut msg = received.map_err(|e| broken("read", e))?;
        sent.map_err(|e| broken("send", e))?;
        if msg.code == LIBP2P_DISC_MSG {
            return Err(HandshakeError::Broken(P2pError::Disc(decode_remote_disc(
                &msg.read_all(),
            ))));
        }
        let malformed = HandshakeError::Refused(DiscReason::PROTOCOL_ERROR);
        if msg.code != LIBP2P_HANDSHAKE_MSG {
            return Err(malformed);
        }
        match msg.decode::<ModernProtoHandshake>() {
            // A node id is a public key, so one off the curve is malformed (`NodeIDFromBytes`).
            Ok(phs) if phs.id.pubkey().is_ok() => Ok(phs),
            _ => Err(malformed),
        }
    }

    /// Starts dialling `info` in the background unless it is connected, being dialled or backing
    /// off, and reports whether it did (`dialAddrInfoAuto`).
    fn dial_auto(self: &Arc<Self>, info: AddrInfo) -> bool {
        let Some(handles) = self.handles.read().clone() else {
            return false;
        };
        // Ours is ours under any peer ID that holds the key.
        let ours = handles.our_handshake.id;
        if info.addrs.is_empty() || !node_id_from_peer_id(&info.id).is_ok_and(|id| id != ours) {
            return false;
        }
        let key = info.id.to_string();
        let (claim, guard) = {
            let mut pt = self.peer_mu.write();
            if pt.shutting_down
                || pt.peer_map.contains_key(&key)
                || !self.should_dial(&key)
                || !pt.dialing.insert(key.clone())
            {
                return false;
            }
            (self.mark(&key, MarkKind::Dialing), handles.loop_wg.guard())
        };
        let srv = Arc::clone(self);
        tokio::spawn(async move {
            let _g = guard;
            let peer = info.id.clone();
            if let Err(err) = srv.dial(info, Some(claim)).await {
                zdebug!(target: targets::P2P, peer = %peer, error = %err, "dial failed");
            }
        });
        true
    }

    /// Dials `info` regardless of its backoff and of other dials in progress (`dialAddrInfo`).
    /// Succeeds when the peer ends up connected, or is about to be by a stream of its own.
    pub async fn dial_peer(self: &Arc<Self>, info: AddrInfo) -> Result<(), P2pError> {
        self.dial(info, None).await
    }

    /// Dials `info` and counts a failure against it, unless we are stopping
    /// (`dialAddrInfoClaimed`).
    async fn dial(self: &Arc<Self>, info: AddrInfo, claim: Option<Mark>) -> Result<(), P2pError> {
        let key = info.id.to_string();
        let dialed = self.connect_and_setup(info, &key, claim).await;
        dialed.map_err(|err| match err {
            DialError::Failed(err) => {
                self.record_dial_failure(&key);
                err
            }
            DialError::NotRepeated => P2pError::other("dial timeout"),
        })
    }

    async fn connect_and_setup(
        self: &Arc<Self>,
        info: AddrInfo,
        key: &str,
        claim: Option<Mark>,
    ) -> Result<(), DialError> {
        let Some(handles) = self.handles.read().clone() else {
            return Err(P2pError::ServerStopped.into());
        };
        let expected_id = node_id_from_peer_id(&info.id)?;
        if expected_id == handles.our_handshake.id {
            return Err(P2pError::other("dial to self").into());
        }
        {
            let pt = self.peer_mu.read();
            if pt.shutting_down {
                return Err(P2pError::ServerStopped.into());
            }
            if pt.peer_map.contains_key(key) {
                return Ok(());
            }
        }

        let deadline = tokio::time::Instant::now() + DIAL_TIMEOUT;
        let timed_out = |_| P2pError::other("dial timeout");
        let connect = || async {
            let connect = handles.transport.connect(&info, deadline);
            let done = tokio::time::timeout_at(deadline, connect).await;
            done.unwrap_or_else(|_| Err(ModernError::Timeout.into()))
        };
        let ours_wins = handles.outbound_wins(expected_id);
        let mut connected = connect().await;
        if matches!(&connected, Err(err) if matches!(**err, ModernError::SimultaneousOpen)) {
            // One more try, at different times on the two sides. It ends at once if the peer has
            // connected by then.
            let wait = if ours_wins {
                SIMULTANEOUS_OPEN_RETRY_LOW_ID
            } else {
                SIMULTANEOUS_OPEN_RETRY_HIGH_ID
            };
            tokio::select! {
                biased;
                () = handles.ctx_cancel.cancelled() => {
                    return Err(P2pError::ServerStopped.into());
                }
                () = tokio::time::sleep_until(deadline) => return Err(DialError::NotRepeated),
                () = tokio::time::sleep(wait) => {}
            }
            connected = connect().await;
        }
        connected.map_err(|err| match *err {
            ModernError::Stopped => P2pError::ServerStopped,
            _ => P2pError::other(format!("connect: {err}")),
        })?;

        let server = &handles.transport.server;
        let sessions = server.sessions(&info.id);
        let has_rule = handles.learn_tie_break(&info.id, &sessions).await;
        {
            // The peer came in while we were connecting. Open a second stream only if both sides
            // will prefer it: a peer without the rule keeps whichever it adopts first.
            let pt = self.peer_mu.read();
            if pt.peer_map.contains_key(key)
                || pt.inbound_handshaking.contains_key(key) && !(has_rule && ours_wins)
            {
                return Ok(());
            }
        }

        let open = handles.transport.open_zenon_stream(&info.id);
        let rw = tokio::time::timeout_at(deadline, open)
            .await
            .map_err(timed_out)??;

        // There was no mark for our handshake until now, so the peer's own stream was still
        // welcome. Ours goes on beside it only if the peer has the rule that picks one of them.
        let mut tie_break = server.known_protocols(&info.id).tie_break;
        let mut learned = false;
        let mark = loop {
            {
                let mut pt = self.peer_mu.write();
                if pt.shutting_down {
                    return Err(P2pError::ServerStopped.into());
                }
                if tie_break || !pt.has_peer_or_inbound(key) {
                    *pt.outbound_handshaking.entry(key.to_owned()).or_default() += 1;
                    break self.mark(key, MarkKind::OutboundHandshake);
                }
            }
            if learned {
                rw.reset_and_drop().await;
                return Ok(());
            }
            let conn = rw.meta().conn.as_slice();
            tie_break = handles.learn_tie_break(&info.id, conn).await;
            learned = true;
        };
        let role = StreamRole::Outbound { claim };
        let setup = self.setup_stream(handles, rw, info.id, expected_id, mark, role);
        Ok(setup.await?)
    }

    /// The configured hints, at most as many as there can be peers.
    fn dial_hints(&self, ourselves: &ModernPeerId) -> DialHints {
        let mut hints = merge_by_peer(&self.cfg.dial_hints);
        hints.retain(|h| h.id != *ourselves);
        hints.truncate(self.cfg.max_peers);
        let ttl = match self.cfg.dial_hint_ttl {
            Duration::ZERO => DIAL_HINT_TTL,
            ttl => ttl,
        };
        // `None`, so never, for one that is too long for the clock.
        DialHints::new(hints, Instant::now().checked_add(ttl))
    }

    /// See [`DialHints::targets`].
    fn dial_targets(&self) -> (Vec<AddrInfo>, Vec<AddrInfo>) {
        let hints = self.peer_mu.read().dial_hints.clone();
        hints.targets(&self.cfg.bootstrap_peers, |peer| self.addrs_on_record(peer))
    }

    /// What the peer database has for `peer` (`peerDBAddrs`).
    fn addrs_on_record(&self, peer: &ModernPeerId) -> Vec<Multiaddr> {
        let record = self.peerdb().and_then(|db| db.record(peer));
        let addrs = record.map(|r| r.addrs).unwrap_or_default();
        addrs.iter().filter_map(|a| a.parse().ok()).collect()
    }

    fn warm_bootstrap(self: &Arc<Self>) -> usize {
        let Some(pdb) = self.peerdb.load().as_ref().clone() else {
            return 0;
        };
        let target = self.cfg.min_connected_peers;
        let candidates = pdb.seeds(target * 2);
        if candidates.is_empty() {
            return 0;
        }
        let mut dialed = 0usize;
        for info in candidates {
            if dialed >= target {
                break;
            }
            dialed += usize::from(self.dial_auto(info));
        }
        dialed
    }

    pub(crate) fn should_dial(&self, peer_id: &str) -> bool {
        let g = self.backoff_mu.lock();
        match g.get(peer_id) {
            None => true,
            Some(b) => Instant::now() >= b.next_dial,
        }
    }

    pub(crate) fn record_dial_failure(&self, peer_id: &str) {
        if self.peer_mu.read().shutting_down {
            return;
        }
        let on_record = match (self.peerdb.load().as_ref(), peer_id.parse()) {
            (Some(db), Ok(pid)) => db.record_dial_fail(&pid),
            _ => 0,
        };
        let now = Instant::now();
        let mut g = self.backoff_mu.lock();
        if g.len() >= MAX_TRACKED_DIAL_STATES && !g.contains_key(peer_id) {
            let expired = g.iter().find(|(_, b)| now >= b.next_dial);
            let victim = expired
                .or_else(|| g.iter().next())
                .map(|(id, _)| id.clone());
            victim.and_then(|id| g.remove(&id));
        }
        let entry = g.entry(peer_id.to_owned()).or_insert(DialBackoff {
            attempts: 0,
            next_dial: now,
        });
        entry.attempts = (entry.attempts + 1)
            .max(on_record as u32)
            .min(PEER_DB_MAX_FAIL_COUNT as u32);
        let shift = entry.attempts - 1;
        let base_ms = DIAL_BACKOFF_BASE
            .as_millis()
            .saturating_mul(1u128 << shift)
            .min(DIAL_BACKOFF_CAP.as_millis()) as i64;
        let jitter_range = ((base_ms as f64) * DIAL_BACKOFF_JITTER * 2.0).max(1.0) as i64;
        let sample = (WyRand::from_entropy().next_u64() % (jitter_range as u64)) as i64;
        let offset = sample - (jitter_range / 2);
        let wait_ms = (base_ms + offset).max(1) as u64;
        entry.next_dial = now + Duration::from_millis(wait_ms);
    }

    pub(crate) fn record_dial_success(&self, peer_id: &str) {
        self.backoff_mu.lock().remove(peer_id);
    }

    async fn peer_maintenance_loop(self: Arc<Self>, cancel: CancellationToken) {
        loop {
            let interval = random_dial_loop_interval(REFRESH_PEERS_INTERVAL);
            tokio::select! {
                () = cancel.cancelled() => return,
                () = tokio::time::sleep(interval) => self.maintain_peers(),
            }
        }
    }

    /// Dials as many peers as are missing, the configured ones before those hinted at (the first
    /// part of `maintainPeersOnce`).
    fn maintain_peers(self: &Arc<Self>) {
        self.peer_mu.write().dial_hints.expire(Instant::now());
        let (missing, _, _) = self.outbound_deficit();
        if self.cfg.no_dial || missing == 0 {
            return;
        }
        let (configured, mut hinted) = self.dial_targets();
        for peer in &mut hinted {
            let on_record = self.addrs_on_record(&peer.id);
            add_addrs(peer, &on_record);
        }
        let candidates = configured.into_iter().chain(hinted);
        let dialed = candidates.filter(|peer| self.dial_auto(peer.clone()));
        dialed.take(missing).for_each(drop);
    }

    async fn dht_discovery_loop(self: Arc<Self>, cancel: CancellationToken) {
        let period = if self.cfg.dht_discovery_interval.is_zero() {
            DHT_DISCOVERY_INTERVAL
        } else {
            self.cfg.dht_discovery_interval
        };
        loop {
            tokio::select! {
                () = cancel.cancelled() => return,
                () = tokio::time::sleep(random_dial_loop_interval(period)) => {
                    self.dial_dht_candidates().await;
                }
            }
        }
    }

    /// Dials those that Kademlia has found as long as peers are missing, the DHT servers we have met
    /// first (the last part of `maintainPeersOnce`).
    async fn dial_dht_candidates(self: &Arc<Self>) {
        if self.cfg.no_dial {
            return;
        }
        let (needed, _, _) = self.outbound_deficit();
        if needed == 0 {
            return;
        }
        let Some(handles) = self.handles.read().clone() else {
            return;
        };
        self.trigger_dht_refresh(&handles);

        let mut dialed = 0usize;
        let server = &handles.transport.server;
        for id in server.known_peers() {
            if dialed >= needed {
                break;
            }
            let mut addrs = multiaddrs(&server.peer_addrs(&id));
            if addrs.is_empty() {
                addrs = handles.transport.peer_addrs(&id);
            }
            dialed += usize::from(self.dial_auto(AddrInfo { id, addrs }));
        }
    }

    fn trigger_dht_refresh(&self, handles: &Arc<RunningHandles>) {
        handles.transport.server.tend_kad_table(Instant::now());
        if self
            .refreshing_dht
            .compare_exchange(
                false,
                true,
                std::sync::atomic::Ordering::AcqRel,
                std::sync::atomic::Ordering::Acquire,
            )
            .is_err()
        {
            return;
        }
        let shared = Arc::clone(&handles.transport);
        let guard = handles.discovery_wg.guard();
        let flag = Arc::clone(&self.refreshing_dht);
        let handles_c = Arc::clone(handles);
        #[cfg(test)]
        let refresh_hook = self.test_refresh_hook.read().clone();
        tokio::spawn(async move {
            let _g = guard;
            #[cfg(test)]
            if let Some(hook) = refresh_hook {
                hook().await;
            }
            let _ = tokio::select! {
                _ = handles_c.ctx_cancel.cancelled() => Ok(()),
                res = shared.refresh_kad() => res,
            };
            flag.store(false, std::sync::atomic::Ordering::Release);
        });
    }

    /// Runs an adopted peer until its session ends, then takes it out of the table (the tail of
    /// `setupStream`).
    async fn run_peer(
        &self,
        handles: &RunningHandles,
        peer: Arc<ModernPeer>,
        remote: ModernPeerId,
        dial_confirmed: bool,
    ) {
        let reason = if peer.is_superseded() {
            peer.end_unstarted().await
        } else {
            if let Some(db) = self.peerdb.load().as_ref().clone() {
                let addr = peer.origin_addr.as_ref();
                if dial_confirmed {
                    db.record_connected(&remote, addr.map_or(&[], std::slice::from_ref), addr);
                } else {
                    db.touch_inbound(&remote, addr);
                }
            }
            peer.run().await
        };

        let key = remote.to_string();
        {
            // The entry may belong to another session of the same peer by now.
            let mut pt = self.peer_mu.write();
            if pt.peer_map.get(&key).is_some_and(|p| Arc::ptr_eq(p, &peer)) {
                pt.peer_map.remove(&key);
                handles
                    .transport
                    .unprotect(remote.clone(), ZENON_PEER_PROTECT_TAG);
            }
        }
        peer.set_gone();
        if is_bad_peer_reason(reason) {
            handles.transport.server.close_peer_now(&remote);
            self.record_dial_failure(&key);
        }
        zdebug!(target: targets::P2P, peer = %peer, reason = %reason, "Removed libp2p peer");
    }

    pub fn peers(&self) -> Vec<Arc<dyn Peer>> {
        self.peer_mu
            .read()
            .peer_map
            .values()
            .map(|p| Arc::clone(p) as Arc<dyn Peer>)
            .collect()
    }

    pub fn peer_count(&self) -> usize {
        self.peer_mu.read().peer_map.len()
    }

    pub fn add_peer_arc(self: &Arc<Self>, node: Node) {
        if self.cfg.no_dial {
            zwarn!(target: targets::P2P, node = %node, "AddPeer called with NoDial set; ignoring");
            return;
        }
        if !self.is_running() {
            zwarn!(target: targets::P2P, node = %node, "AddPeer called before Server.Start; ignoring");
            return;
        }
        let info = match node_to_addr_info(&node) {
            Ok(info) => info,
            Err(err) => {
                zwarn!(target: targets::P2P, node = %node, error = %err, "AddPeer: cannot convert node to multiaddr");
                return;
            }
        };
        let Some(handles) = self.handles.read().clone() else {
            zwarn!(target: targets::P2P, node = %node, "AddPeer called while server handles unavailable; ignoring");
            return;
        };
        let srv = Arc::clone(self);
        handles.rt_handle.spawn(async move {
            if let Err(err) = srv.dial_peer(info.clone()).await {
                zwarn!(target: targets::P2P, peer = %info.id, error = %err, "AddPeer: dial failed");
            }
        });
    }

    pub fn self_node(&self) -> Node {
        if !self.is_running() {
            return Node::new(NodeId::ZERO, IpAddr::V4(Ipv4Addr::UNSPECIFIED), 0, 0);
        }
        let Some(ref priv_key) = self.cfg.private_key else {
            return Node::new(NodeId::ZERO, IpAddr::V4(Ipv4Addr::UNSPECIFIED), 0, 0);
        };
        let node_id = pubkey_to_node_id(priv_key.verifying_key());
        let addrs = self.listen_multiaddrs();
        let mut chosen: Option<(IpAddr, u16)> = None;
        for a in &addrs {
            if let Ok((ip, port)) = parse_multiaddr_ip_port(a) {
                if !ip.is_unspecified() {
                    chosen = Some((ip, port));
                    break;
                }
            }
        }
        if chosen.is_none() {
            if let Some(first) = addrs.first() {
                chosen = parse_multiaddr_ip_port(first).ok();
            }
        }
        let (ip, port) = chosen.unwrap_or((IpAddr::V4(Ipv4Addr::UNSPECIFIED), 0));
        Node::new(node_id, ip, 0, port)
    }
}

impl Server for Arc<ModernBackend> {
    fn start(&self) -> BoxFuture<'_, Result<(), P2pError>> {
        Box::pin(async move { self.start_server().await })
    }

    fn stop(&self) -> BoxFuture<'_, ()> {
        Box::pin(async move { self.stop_server().await })
    }

    fn peers(&self) -> Vec<Arc<dyn Peer>> {
        ModernBackend::peers(self)
    }

    fn peer_count(&self) -> usize {
        ModernBackend::peer_count(self)
    }

    fn add_peer(&self, node: Node) {
        self.add_peer_arc(node);
    }

    fn self_node(&self) -> Node {
        ModernBackend::self_node(self)
    }
}

/// Owned handle wrapping `Arc<ModernBackend>` implementing [`Server`] (including `start` & `add_peer`).
#[derive(Clone)]
pub struct ModernBackendHandle(pub Arc<ModernBackend>);

impl ModernBackendHandle {
    pub fn new(cfg: ModernBackendConfig) -> Self {
        Self(ModernBackend::new(cfg))
    }

    pub fn inner(&self) -> &Arc<ModernBackend> {
        &self.0
    }
}

impl Server for ModernBackendHandle {
    fn start(&self) -> BoxFuture<'_, Result<(), P2pError>> {
        self.0.start()
    }

    fn stop(&self) -> BoxFuture<'_, ()> {
        self.0.stop()
    }

    fn peers(&self) -> Vec<Arc<dyn Peer>> {
        self.0.peers()
    }

    fn peer_count(&self) -> usize {
        self.0.peer_count()
    }

    fn add_peer(&self, node: Node) {
        self.0.add_peer(node)
    }

    fn self_node(&self) -> Node {
        self.0.self_node()
    }
}

// ---------------------------------------------------------------------------
// Go-faithful BasicConnMgr (`go-libp2p/p2p/net/connmgr/connmgr.go:465-540`)
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum ConnDirection {
    Inbound = 0,
    Outbound = 1,
}

#[derive(Clone, Debug)]
struct ConnMeta {
    connected_at: Instant,
    value: i32,
    open_streams: usize,
    direction: ConnDirection,
}

/// Connection manager mirroring Go's `BasicConnMgr` (`connmgr.go:465-540`).
///
/// Triggered when total live connections `>= high`. Candidate victims are ONLY unprotected
/// connections past the grace period; if `candidates.len() <= low`, 0 connections are closed,
/// otherwise exactly `candidates.len() - low` candidates are closed (ordered by lower tag
/// value, fewer open streams, direction, oldest).
struct BasicConnMgr {
    low: usize,
    high: usize,
    grace: Duration,
    conns: HashMap<ModernPeerId, ConnMeta>,
    protected: HashMap<ModernPeerId, HashSet<&'static str>>,
    trimming: HashSet<ModernPeerId>,
}

impl BasicConnMgr {
    fn new(low: usize, high: usize, grace: Duration) -> Self {
        Self {
            low,
            high,
            grace,
            conns: HashMap::new(),
            protected: HashMap::new(),
            trimming: HashSet::new(),
        }
    }

    fn on_connected(&mut self, peer_id: ModernPeerId, direction: ConnDirection, now: Instant) {
        self.trimming.remove(&peer_id);
        self.conns.entry(peer_id).or_insert(ConnMeta {
            connected_at: now,
            value: 0,
            open_streams: 0,
            direction,
        });
    }

    fn on_closed(&mut self, peer_id: &ModernPeerId) {
        self.conns.remove(peer_id);
        self.trimming.remove(peer_id);
    }

    fn protect(&mut self, peer_id: ModernPeerId, tag: &'static str) {
        self.protected.entry(peer_id).or_default().insert(tag);
    }

    fn unprotect(&mut self, peer_id: &ModernPeerId, tag: &'static str) {
        if let Some(tags) = self.protected.get_mut(peer_id) {
            tags.remove(tag);
            if tags.is_empty() {
                self.protected.remove(peer_id);
            }
        }
    }

    #[cfg(test)]
    fn set_meta(&mut self, peer_id: &ModernPeerId, value: i32, open_streams: usize) {
        if let Some(meta) = self.conns.get_mut(peer_id) {
            meta.value = value;
            meta.open_streams = open_streams;
        }
    }

    fn select_conns_to_close(
        &mut self,
        now: Instant,
        is_extra_protected: impl Fn(&ModernPeerId) -> bool,
    ) -> Vec<ModernPeerId> {
        let live_count = self.conns.len().saturating_sub(self.trimming.len());
        if live_count < self.high {
            return Vec::new();
        }
        let mut candidates: Vec<(i32, usize, ConnDirection, Instant, ModernPeerId)> = self
            .conns
            .iter()
            .filter(|(pid, meta)| {
                if self.trimming.contains(*pid) {
                    return false;
                }
                if now.saturating_duration_since(meta.connected_at) < self.grace {
                    return false;
                }
                if self
                    .protected
                    .get(*pid)
                    .is_some_and(|tags| !tags.is_empty())
                {
                    return false;
                }
                !is_extra_protected(pid)
            })
            .map(|(pid, meta)| {
                (
                    meta.value,
                    meta.open_streams,
                    meta.direction,
                    meta.connected_at,
                    pid.clone(),
                )
            })
            .collect();
        if candidates.len() <= self.low {
            return Vec::new();
        }
        let to_close = candidates.len() - self.low;
        candidates.sort();
        let victims: Vec<ModernPeerId> = candidates
            .into_iter()
            .take(to_close)
            .map(|(_, _, _, _, pid)| pid)
            .collect();
        for pid in &victims {
            self.trimming.insert(pid.clone());
        }
        victims
    }
}

// ---------------------------------------------------------------------------
// Go-faithful Identify ObservedAddr tracker (`identify/obsaddr.go:26,40,70-91,462,598-612`)
// ---------------------------------------------------------------------------

fn first_ip(addr: &Multiaddr) -> Option<IpAddr> {
    for proto in addr.iter() {
        match proto {
            MaProtocol::Ip4(v4) => return Some(IpAddr::V4(v4)),
            MaProtocol::Ip6(v6) => {
                return Some(
                    v6.to_ipv4_mapped()
                        .map(IpAddr::V4)
                        .unwrap_or(IpAddr::V6(v6)),
                );
            }
            _ => {}
        }
    }
    None
}

/// Extracts the remote observer grouping key (normalized remote IP) from a connected
/// multiaddr (`go-libp2p/p2p/protocol/identify/obsaddr.go:42-43,462,598-612`).
fn observer_group_from_multiaddr(addr: &Multiaddr) -> Option<String> {
    first_ip(addr).map(|ip| ip.to_string())
}

/// Who tells us our address, and which one. It has to be of the same kind as the connection to
/// `remote`, so an IPv4-mapped one does not count over IPv4 (`hasConsistentTransport`).
fn observation(remote: &Multiaddr, observed: &[u8]) -> Option<(String, Multiaddr)> {
    let observed = Multiaddr::from_bytes(observed).ok()?;
    let same_kind = match (remote.protocols(), observed.protocols()) {
        ([a, MaProtocol::Tcp(_), ..], [b, MaProtocol::Tcp(_), ..]) => matches!(
            (a, b),
            (MaProtocol::Ip4(_), MaProtocol::Ip4(_)) | (MaProtocol::Ip6(_), MaProtocol::Ip6(_))
        ),
        _ => false,
    };
    if !same_kind {
        return None;
    }
    Some((observer_group_from_multiaddr(remote)?, observed))
}

/// Returns the port-zeroed multiaddr grouping key (`obsaddr.go:77-91`): zeroes TCP and UDP
/// ports while preserving IP and transport protocols, so the cap of 2 applies per
/// `(IP, transport)` and distinct IPs never compete or evict each other.
fn observed_group_key(addr: &Multiaddr) -> Multiaddr {
    let mut key = Multiaddr::empty();
    for proto in addr.iter() {
        match proto {
            MaProtocol::Tcp(_) => key.push(MaProtocol::Tcp(0)),
            MaProtocol::Udp(_) => key.push(MaProtocol::Udp(0)),
            other => key.push(other),
        }
    }
    key
}

/// Unconditionally rejects empty, unspecified, and loopback observed addresses
/// (`go-libp2p/p2p/protocol/identify/obsaddr.go:377`).
fn should_record_observed(addr: &Multiaddr) -> bool {
    if addr.is_empty() {
        return false;
    }
    !matches!(first_ip(addr), Some(ip) if ip.is_unspecified() || ip.is_loopback())
}

struct ObservedEntry {
    /// Distinct remote observer IPs (`observer_group`) mapped to their last report time.
    seen_by: HashMap<String, Instant>,
    first_seen: Instant,
}

/// Tracks external address observations reported by remote peers via Identify, confirming
/// an external address ONLY once [`OBSERVED_ADDR_ACTIVATION_THRESH`] (4) distinct remote
/// observer IPs report it, capped at [`OBSERVED_ADDR_MAX_PER_BUCKET`] (2) confirmed ports
/// per port-zeroed `(IP, transport)` group key with TTL expiry.
struct ObservedAddrTracker {
    ttl: Duration,
    entries: HashMap<Multiaddr, ObservedEntry>,
    confirmed: HashSet<Multiaddr>,
}

impl ObservedAddrTracker {
    fn new(ttl: Duration) -> Self {
        Self {
            ttl,
            entries: HashMap::new(),
            confirmed: HashSet::new(),
        }
    }

    fn record_observation(
        &mut self,
        observer_group: String,
        mut addr: Multiaddr,
        now: Instant,
    ) -> (Vec<Multiaddr>, Vec<Multiaddr>) {
        if matches!(addr.iter().last(), Some(MaProtocol::P2p(_))) {
            addr.pop();
        }
        if !should_record_observed(&addr) {
            return (Vec::new(), Vec::new());
        }
        self.expire_stale(now);
        let entry = self.entries.entry(addr).or_insert_with(|| ObservedEntry {
            seen_by: HashMap::new(),
            first_seen: now,
        });
        entry.seen_by.insert(observer_group, now);
        self.recompute_confirmed()
    }

    /// Expires stale observations and recomputes the confirmed set, returning BOTH
    /// `(newly_added, newly_removed)` so capped-out quorum addresses promoted when a
    /// confirmed address expires are added to the swarm as well.
    fn gc(&mut self, now: Instant) -> (Vec<Multiaddr>, Vec<Multiaddr>) {
        self.expire_stale(now);
        self.recompute_confirmed()
    }

    fn expire_stale(&mut self, now: Instant) {
        let ttl = self.ttl;
        self.entries.retain(|_, entry| {
            entry
                .seen_by
                .retain(|_, ts| now.saturating_duration_since(*ts) <= ttl);
            !entry.seen_by.is_empty()
        });
    }

    fn recompute_confirmed(&mut self) -> (Vec<Multiaddr>, Vec<Multiaddr>) {
        struct RankedAddr {
            observers: usize,
            was_confirmed: bool,
            first_seen: Instant,
            addr_key: String,
            addr: Multiaddr,
        }
        let mut by_group: HashMap<Multiaddr, Vec<RankedAddr>> = HashMap::new();
        for (addr, entry) in &self.entries {
            if entry.seen_by.len() >= OBSERVED_ADDR_ACTIVATION_THRESH {
                let group = observed_group_key(addr);
                let was_confirmed = self.confirmed.contains(addr);
                by_group.entry(group).or_default().push(RankedAddr {
                    observers: entry.seen_by.len(),
                    was_confirmed,
                    first_seen: entry.first_seen,
                    addr_key: addr.to_string(),
                    addr: addr.clone(),
                });
            }
        }
        let mut next_confirmed = HashSet::new();
        for (_, mut list) in by_group {
            // Higher observer count wins; among ties prefer already-confirmed & earlier seen.
            list.sort_by(|a, b| {
                b.observers
                    .cmp(&a.observers)
                    .then_with(|| b.was_confirmed.cmp(&a.was_confirmed))
                    .then_with(|| a.first_seen.cmp(&b.first_seen))
                    .then_with(|| a.addr_key.cmp(&b.addr_key))
            });
            for item in list.into_iter().take(OBSERVED_ADDR_MAX_PER_BUCKET) {
                next_confirmed.insert(item.addr);
            }
        }
        let added: Vec<Multiaddr> = next_confirmed
            .difference(&self.confirmed)
            .cloned()
            .collect();
        let removed: Vec<Multiaddr> = self
            .confirmed
            .difference(&next_confirmed)
            .cloned()
            .collect();
        self.confirmed = next_confirmed;
        (added, removed)
    }

    #[cfg(test)]
    fn confirmed_addrs(&self) -> &HashSet<Multiaddr> {
        &self.confirmed
    }
}

// ---------------------------------------------------------------------------
// P2P-A transport driver
// ---------------------------------------------------------------------------

/// Dials `peer_id` at all its TCP addresses by `deadline`, names resolved first (`Host.Connect`).
async fn dial_any(
    server: &ModernServer,
    peer_id: &ModernPeerId,
    addrs: &[Multiaddr],
    deadline: tokio::time::Instant,
) -> Result<Arc<ModernPeerSession>, Arc<ModernError>> {
    // As they are, whether we can dial them or not.
    let given: Vec<Vec<u8>> = addrs.iter().map(Multiaddr::to_vec).collect();
    server.heard_of(peer_id, &given);
    let resolve = async {
        let mut resolved = Vec::with_capacity(addrs.len());
        for addr in addrs {
            resolved.extend(resolve_tcp_multiaddr(peer_id, addr).await);
        }
        resolved
    };
    let resolved = tokio::time::timeout_at(deadline, resolve)
        .await
        .map_err(|_| ModernError::Timeout)?;
    let dialed = server.dial_any(&resolved, Some(peer_id), deadline).await;
    dialed.map_err(Arc::new)
}

async fn run_transport_driver(
    shared: Arc<TransportShared>,
    peer_mu: Arc<RwLock<PeerTable>>,
    mut cmd_rx: mpsc::UnboundedReceiver<TransportCmd>,
    mut events_rx: mpsc::UnboundedReceiver<ModernEvent>,
    limits: ConnMgrLimits,
) {
    let mut pending_dials: HashMap<ModernPeerId, Vec<DialReply>> = HashMap::new();
    let mut conn_mgr = BasicConnMgr::new(limits.low, limits.high, limits.grace);
    let mut obs_tracker = ObservedAddrTracker::new(OBSERVED_ADDR_TTL);
    let server = Arc::clone(&shared.server);

    let trim_period = limits.trim_period.max(Duration::from_millis(10));
    let mut trim_tick = tokio::time::interval(trim_period);
    trim_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

    let trim_connections = |conn_mgr: &mut BasicConnMgr| {
        let now = Instant::now();
        let pt = peer_mu.read();
        let victims =
            conn_mgr.select_conns_to_close(now, |pid| pt.peer_map.contains_key(&pid.to_string()));
        drop(pt);
        for pid in victims {
            zdebug!(target: targets::P2P, peer = %pid, "connmgr trimming unprotected connection");
            server.close_peer_now(&pid);
        }
    };

    let apply_observed = |shared: &TransportShared, tracker: &ObservedAddrTracker| {
        let mut confirmed: Vec<Multiaddr> = tracker.confirmed.iter().cloned().collect();
        confirmed.sort();
        *shared.confirmed_external.write() = confirmed;
        shared.refresh_advertised();
    };

    loop {
        tokio::select! {
            biased;
            cmd = cmd_rx.recv() => {
                match cmd {
                    // Transport/DHT closes strictly on Shutdown (sent AFTER discovery_wg drains).
                    None | Some(TransportCmd::Shutdown) => break,
                    Some(TransportCmd::Dial { peer_id, addrs, deadline, reply }) => {
                        if server.is_connected(&peer_id) {
                            let _ = reply.send(Ok(None));
                            continue;
                        }
                        // `DisconnectedAndNotDialing`: attach to an in-flight dial.
                        if let Some(waiters) = pending_dials.get_mut(&peer_id) {
                            waiters.push(reply);
                            continue;
                        }
                        pending_dials.insert(peer_id.clone(), vec![reply]);
                        let srv = Arc::clone(&server);
                        let done_tx = shared.cmd_tx.clone();
                        tokio::spawn(async move {
                            let result = dial_any(&srv, &peer_id, &addrs, deadline).await;
                            let _ = done_tx.send(TransportCmd::DialDone { peer_id, result });
                        });
                    }
                    Some(TransportCmd::DialDone { peer_id, result }) => {
                        // The peer may have connected to us while its addresses failed
                        // (`dialWorker.dispatchError`).
                        let result = result.or_else(|err| server.session(&peer_id).ok_or(err));
                        if let Err(ref err) = result {
                            zdebug!(target: targets::P2P, peer = %peer_id, error = %err, "dial failed");
                        }
                        if let Some(waiters) = pending_dials.remove(&peer_id) {
                            for tx in waiters {
                                let _ = tx.send(result.clone().map(Some));
                            }
                        }
                    }
                    Some(TransportCmd::Protect { peer_id, tag }) => {
                        conn_mgr.protect(peer_id, tag);
                    }
                    Some(TransportCmd::Unprotect { peer_id, tag }) => {
                        conn_mgr.unprotect(&peer_id, tag);
                        trim_connections(&mut conn_mgr);
                    }
                }
            }
            ev = events_rx.recv() => {
                let Some(ev) = ev else {
                    break;
                };
                match ev {
                    ModernEvent::Connected { peer_id, remote_addr, inbound, .. } => {
                        shared
                            .peer_origins
                            .write()
                            .insert(peer_id.clone(), socket_to_multiaddr(remote_addr));
                        let dir = if inbound {
                            ConnDirection::Inbound
                        } else {
                            ConnDirection::Outbound
                        };
                        conn_mgr.on_connected(peer_id, dir, Instant::now());
                        trim_connections(&mut conn_mgr);
                    }
                    ModernEvent::Disconnected { peer_id } => {
                        shared.peer_origins.write().remove(&peer_id);
                        shared.identified_addrs.write().remove(&peer_id);
                        conn_mgr.on_closed(&peer_id);
                    }
                    ModernEvent::Identified { peer_id, info } => {
                        let listen: Vec<Multiaddr> = info
                            .listen_addrs
                            .iter()
                            .filter_map(|raw| Multiaddr::from_bytes(raw).ok())
                            .take(crate::modern::protocols::MAX_KAD_ADDRS_PER_PEER)
                            .collect();
                        if !shared.record_identified_addrs(&peer_id, listen) {
                            continue;
                        }
                        if let Some((observer_group, observed)) = shared
                            .remote_origin(&peer_id)
                            .and_then(|remote| observation(&remote, &info.observed_addr))
                        {
                            let (added, removed) = obs_tracker.record_observation(
                                observer_group,
                                observed,
                                Instant::now(),
                            );
                            if !added.is_empty() || !removed.is_empty() {
                                apply_observed(&shared, &obs_tracker);
                            }
                        }
                        // `/znn/kad/1.0.0` routing-table insertion is gated on the peer
                        // advertising the Kademlia protocol inside `ModernServer` (`/znn` DHT
                        // isolation).
                    }
                }
            }
            _ = trim_tick.tick() => {
                trim_connections(&mut conn_mgr);
                let (added, removed) = obs_tracker.gc(Instant::now());
                if !added.is_empty() || !removed.is_empty() {
                    apply_observed(&shared, &obs_tracker);
                }
            }
        }
    }

    for (_, waiters) in pending_dials.drain() {
        for tx in waiters {
            let _ = tx.send(Err(ModernError::Stopped.into()));
        }
    }
    server.stop().await;
}

// ---------------------------------------------------------------------------
// Multiaddr & IP helpers
// ---------------------------------------------------------------------------

/// Converts `"host:port"` to a TCP listen socket address; rejects DNS hostnames
/// (`parseListenAddr`). An empty host or `0.0.0.0` listens on all IPv4 interfaces.
pub fn parse_listen_socket_addr(addr: &str) -> Result<SocketAddr, P2pError> {
    let (host, port_str) = split_host_port(addr)
        .ok_or_else(|| P2pError::other(format!("invalid listen addr: {addr}")))?;
    let port =
        parse_port(port_str).map_err(|_| P2pError::other(format!("invalid port in {addr}")))?;
    if host.is_empty() || host == "0.0.0.0" {
        return Ok(SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), port));
    }
    let ip: IpAddr = host
        .parse()
        .map_err(|_| P2pError::other(format!("invalid IP: {host}")))?;
    Ok(SocketAddr::new(normalize_ip(ip), port))
}

/// Converts `"host:port"` to a TCP multiaddr; rejects DNS hostnames (`parseListenAddr`).
pub fn parse_listen_addr(addr: &str) -> Result<Multiaddr, P2pError> {
    parse_listen_socket_addr(addr).map(socket_to_multiaddr)
}

/// Converts a [`Node`] to an [`AddrInfo`] (`nodeToMultiaddr`).
pub fn node_to_addr_info(node: &Node) -> Result<AddrInfo, P2pError> {
    let pid = peer_id_from_node_id(node.id)?;
    Ok(AddrInfo {
        id: pid,
        addrs: vec![socket_to_multiaddr(SocketAddr::new(node.ip, node.tcp))],
    })
}

/// Extracts `(IpAddr, tcp_port)` from a multiaddr (`parseMultiaddrIPPort`).
pub fn parse_multiaddr_ip_port(maddr: &Multiaddr) -> Result<(IpAddr, u16), P2pError> {
    let mut ip: Option<IpAddr> = None;
    let mut port: Option<u16> = None;
    for p in maddr.iter() {
        match p {
            MaProtocol::Ip4(v4) if ip.is_none() => ip = Some(IpAddr::V4(v4)),
            MaProtocol::Ip6(v6) if ip.is_none() => ip = Some(IpAddr::V6(v6)),
            MaProtocol::Tcp(p) if port.is_none() => port = Some(p),
            _ => {}
        }
    }
    match (ip, port) {
        (Some(i), Some(p)) => Ok((i, p)),
        _ => Err(P2pError::other(format!(
            "multiaddr {maddr} missing ip or tcp port"
        ))),
    }
}

/// Extracts the IPv6 address from a `/ip6zone/<zone>/ip6/<addr>` multiaddr (`zonedIP6`).
pub fn zoned_ip6(addr: Option<&Multiaddr>) -> Option<IpAddr> {
    let a = addr?;
    let mut it = a.iter();
    let first = it.next()?;
    let second = it.next()?;
    if matches!(first, MaProtocol::Ip6zone(_)) {
        if let MaProtocol::Ip6(v6) = second {
            return Some(IpAddr::V6(v6));
        }
    }
    None
}

/// Private, loopback, link-local and unspecified addresses (`isExemptIP`).
fn is_exempt_local_ip(ip: IpAddr) -> bool {
    match ip.to_canonical() {
        IpAddr::V4(v4) => {
            v4.is_loopback()
                || v4.is_private()
                || v4.is_link_local()
                || v4.is_unspecified()
                || v4.octets()[..3] == [224, 0, 0]
        }
        IpAddr::V6(v6) => {
            let first = v6.segments()[0];
            v6.is_loopback()
                || v6.is_unspecified()
                || v6.is_unique_local()
                || v6.is_unicast_link_local()
                || first & 0xff0f == 0xff02
        }
    }
}

/// Re-export helper so callers don't have to import `peer_id_from_ecdsa` separately.
#[must_use]
pub fn derive_peer_id(key: &SigningKey) -> ModernPeerId {
    peer_id_from_ecdsa(key)
}

#[cfg(test)]
mod tests;
