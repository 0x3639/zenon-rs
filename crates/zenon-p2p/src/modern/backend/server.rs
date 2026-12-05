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
use tokio::sync::{mpsc, oneshot, Mutex as AsyncMutex};
use tokio::task::JoinHandle;

use zenon_common::atomic_view::AtomicView;
use zenon_common::cancel::CancellationToken;
use zenon_common::logs::targets;
use zenon_common::rand::WyRand;
use zenon_common::sync::{Mutex as SyncMutex, RwLock};
use zenon_common::{zdebug, zinfo, zwarn};

use super::bootstrap::AddrInfo;
use super::identity::{
    ecdsa_to_modern_identity, node_id_from_peer_id, peer_id_from_ecdsa, peer_id_from_node_id,
    pubkey_to_node_id,
};
use super::peer::{
    count_matching_protocols, ModernPeer, ModernProtoHandshake, LIBP2P_BASE_PROTOCOL_MAX_MSG_SIZE,
    LIBP2P_BASE_PROTOCOL_VERSION, LIBP2P_DISC_MSG, LIBP2P_HANDSHAKE_MSG,
};
use super::peerdb::{observed_origin, subnet_key, PeerDb, PEER_DB_CLEANUP_CYCLE, RELAYED_ORIGIN};
use super::stream_rw::{StreamMeta, StreamRw};
use crate::config::DEFAULT_MAX_PENDING_PEERS;
use crate::discover::table::TaskCounter;
use crate::discover::{Node, NodeId};
use crate::legacy::nat;
use crate::message::{send, BoxFuture};
use crate::modern::multiaddr::{Multiaddr, Protocol as MaProtocol};
use crate::modern::noise::ModernPeerId;
use crate::modern::protocols::ETH_PROTOCOL_ID;
use crate::modern::{IncomingEthStream, ModernConfig, ModernEvent, ModernServer};
use crate::peer::Peer;
use crate::peer_error::{decode_disc_reason, DiscReason, P2pError};
use crate::protocol::Protocol;
use crate::server::Server;

pub const PROTO_ID: &str = ETH_PROTOCOL_ID;
pub const KAD_PROTO_ID: &str = crate::modern::protocols::KAD_PROTOCOL_ID;
pub const IDENTIFY_PROTO_ID: &str = crate::modern::protocols::ZENON_IDENTIFY_PROTOCOL_VERSION;
const ZENON_PEER_PROTECT_TAG: &str = "zenon-peer";
const ZENON_DIALING_PROTECT_TAG: &str = "zenon-dialing";
/// Periodic trim cadence matching Go `go-libp2p/p2p/net/connmgr/connmgr.go`'s 10s silence/trim tick.
const CONN_MGR_SILENCE_PERIOD: Duration = Duration::from_secs(10);
/// Observer threshold & per-(IP, transport) cap matching `go-libp2p/p2p/protocol/identify/obsaddr.go`.
const OBSERVED_ADDR_ACTIVATION_THRESH: usize = 4;
const OBSERVED_ADDR_MAX_PER_BUCKET: usize = 2;
const OBSERVED_ADDR_TTL: Duration = Duration::from_secs(10 * 60);
/// Kademlia routing-table refresh cadence (`go-libp2p-kad-dht` periodic bootstrap).
const KAD_PERIODIC_BOOTSTRAP: Duration = Duration::from_secs(60);
/// Bound on one outbound dial (all addresses of one peer).
const DIAL_TIMEOUT: Duration = Duration::from_secs(15);
/// Cadence of NAT external-address refreshes when `nat_port_map` is on.
const NAT_EXTERNAL_IP_REFRESH: Duration = Duration::from_secs(5 * 60);

pub const REFRESH_PEERS_INTERVAL: Duration = Duration::from_secs(30);
pub const FRAME_READ_TIMEOUT: Duration = Duration::from_secs(30);
pub const FRAME_WRITE_TIMEOUT: Duration = Duration::from_secs(20);
pub const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(5);
pub const DIAL_BACKOFF_BASE: Duration = Duration::from_secs(5);
pub const DIAL_BACKOFF_CAP: Duration = Duration::from_secs(5 * 60);
pub const DIAL_BACKOFF_JITTER: f64 = 0.3;
pub const DHT_DISCOVERY_INTERVAL: Duration = Duration::from_secs(15);
pub const INBOUND_ORIGIN_DIVISOR: usize = 4;
pub const MIN_INBOUND_PER_ORIGIN: usize = 2;

/// Configuration for [`ModernBackend`] (`libp2p.Server` config fields).
#[derive(Clone)]
pub struct ModernBackendConfig {
    pub private_key: Option<SigningKey>,
    pub max_peers: usize,
    pub min_connected_peers: usize,
    pub max_pending_peers: usize,
    pub discovery: bool,
    pub name: String,
    pub bootstrap_peers: Vec<AddrInfo>,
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
            max_peers: 60,
            min_connected_peers: 16,
            max_pending_peers: DEFAULT_MAX_PENDING_PEERS,
            discovery: false,
            name: String::new(),
            bootstrap_peers: Vec::new(),
            protocols: Vec::new(),
            listen_addr: String::new(),
            nat_port_map: false,
            peerstore_dir: String::new(),
            no_dial: false,
            dht_discovery_interval: DHT_DISCOVERY_INTERVAL,
        }
    }
}

enum TransportCmd {
    Dial {
        peer_id: ModernPeerId,
        addrs: Vec<Multiaddr>,
        reply: oneshot::Sender<Result<(), P2pError>>,
    },
    DialDone {
        peer_id: ModernPeerId,
        result: Result<(), String>,
    },
    ClosePeer(ModernPeerId),
    /// Re-checks `!peer_map && !dialing` under `peer_mu` synchronously right before closing,
    /// eliminating the async `ClosePeer` TOCTOU race.
    ClosePeerIfUnadopted(ModernPeerId),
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
    peer_local_addrs: RwLock<HashMap<ModernPeerId, Multiaddr>>,
    identified_addrs: RwLock<HashMap<ModernPeerId, Vec<Multiaddr>>>,
    /// Identify-confirmed external addresses (observer quorum) currently advertised.
    confirmed_external: RwLock<Vec<Multiaddr>>,
    /// NAT-mapped external address (UPnP / NAT-PMP) when `nat_port_map` is on.
    nat_external: RwLock<Option<Multiaddr>>,
    cmd_tx: mpsc::UnboundedSender<TransportCmd>,
    has_kad: bool,
}

impl TransportShared {
    fn close_peer_nonblocking(&self, peer_id: ModernPeerId) {
        let _ = self.cmd_tx.send(TransportCmd::ClosePeer(peer_id));
    }

    fn close_peer_if_unadopted(&self, peer_id: ModernPeerId) {
        let _ = self
            .cmd_tx
            .send(TransportCmd::ClosePeerIfUnadopted(peer_id));
    }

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
        self.server
            .advertised_addrs()
            .iter()
            .filter_map(|raw| Multiaddr::from_bytes(raw).ok())
            .collect()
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

    fn local_addr(&self, peer_id: &ModernPeerId) -> Option<Multiaddr> {
        self.peer_local_addrs.read().get(peer_id).cloned()
    }

    async fn connect(&self, info: &AddrInfo) -> Result<(), P2pError> {
        let (tx, rx) = oneshot::channel();
        self.cmd_tx
            .send(TransportCmd::Dial {
                peer_id: info.id.clone(),
                addrs: info.addrs.clone(),
                reply: tx,
            })
            .map_err(|_| P2pError::ServerStopped)?;
        tokio::time::timeout(DIAL_TIMEOUT, rx)
            .await
            .map_err(|_| P2pError::other("connect timeout"))?
            .map_err(|_| P2pError::ServerStopped)?
    }

    async fn open_zenon_stream(&self, peer_id: &ModernPeerId) -> Result<Arc<StreamRw>, P2pError> {
        let session = self
            .server
            .session(peer_id)
            .ok_or_else(|| P2pError::other(format!("open stream: not connected to {peer_id}")))?;
        let stream = tokio::time::timeout(
            Duration::from_secs(10),
            session.open_protocol_stream(PROTO_ID),
        )
        .await
        .map_err(|_| P2pError::other("open stream timeout"))?
        .map_err(|e| P2pError::other(format!("open stream: {e}")))?;

        let meta = StreamMeta {
            remote_peer: Some(peer_id.clone()),
            remote_addr: Some(socket_to_multiaddr(session.remote_addr())),
            local_addr: self.local_addr(peer_id),
        };
        Ok(StreamRw::new(stream, meta))
    }

    fn list_kad_peers(&self) -> Vec<(ModernPeerId, Vec<Multiaddr>)> {
        if !self.has_kad {
            return Vec::new();
        }
        self.server
            .kad_peers()
            .into_iter()
            .map(|kp| {
                let addrs = kp
                    .addrs
                    .iter()
                    .filter_map(|raw| Multiaddr::from_bytes(raw).ok())
                    .collect();
                (kp.peer_id, addrs)
            })
            .collect()
    }

    /// Runs one iterative `FIND_NODE` lookup for a random key (`kad.get_closest_peers(random)`).
    ///
    /// Discovered peers stay solely inside `ModernServer`'s [`MAX_KAD_PEERS`]-capped routing
    /// table (`list_kad_peers()`) rather than `identified_addrs`, which only tracks currently
    /// connected peers and is cleared on `Disconnected`.
    async fn refresh_kad(&self) -> Result<(), P2pError> {
        if !self.has_kad {
            return Ok(());
        }
        let _ = self.server.kad_lookup(&random_kad_key()).await;
        Ok(())
    }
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

/// `/ip4|ip6/<ip>/tcp/<port>` multiaddr of a socket address.
fn socket_to_multiaddr(sa: SocketAddr) -> Multiaddr {
    let ip = match sa.ip() {
        IpAddr::V4(v4) => MaProtocol::Ip4(v4),
        IpAddr::V6(v6) => MaProtocol::Ip6(v6),
    };
    Multiaddr::empty().with(ip).with(MaProtocol::Tcp(sa.port()))
}

/// Resolves a dialable multiaddr (`/ip4|ip6|dns|dns4|dns6/<host>/tcp/<port>[/p2p/<id>]`) to TCP
/// socket addresses. Other transports (QUIC, WebSocket, relays) are not dialable by P2P-A.
async fn resolve_tcp_multiaddr(addr: &Multiaddr) -> Vec<SocketAddr> {
    let protos = addr.protocols();
    let (host, port) = match protos {
        [h, MaProtocol::Tcp(p)] | [h, MaProtocol::Tcp(p), MaProtocol::P2p(_)] => (h, *p),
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

#[derive(Default)]
struct PeerTable {
    peer_map: HashMap<String, Arc<ModernPeer>>,
    dialing: HashSet<String>,
    pending_peers: HashSet<String>,
    shutting_down: bool,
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
    delpeer_tx: mpsc::UnboundedSender<Arc<ModernPeer>>,
    rt_handle: tokio::runtime::Handle,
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
    /// Active peer/dialing/pending state (`peer_mu` in `OWNERSHIP.tsv` row 38).
    peer_mu: Arc<RwLock<PeerTable>>,
    /// Per-peer exponential dial backoff (`backoff_mu` in `OWNERSHIP.tsv` row 38).
    backoff_mu: SyncMutex<HashMap<String, DialBackoff>>,
    /// Lock-free handle to persistent peer database (`AtomicView<Option<Arc<PeerDb>>>`).
    peerdb: AtomicView<Option<Arc<PeerDb>>>,
    refreshing_dht: Arc<std::sync::atomic::AtomicBool>,
    handles: RwLock<Option<Arc<RunningHandles>>>,
    driver_handle: AsyncMutex<Option<JoinHandle<()>>>,
    max_pending_peers: RwLock<usize>,
    #[cfg(test)]
    test_start_hook: RwLock<Option<TestStartHook>>,
    #[cfg(test)]
    test_refresh_hook: RwLock<Option<AsyncTestHook>>,
    #[cfg(test)]
    test_dial_adopt_hook: RwLock<Option<AsyncTestHook>>,
    #[cfg(test)]
    test_close_decision_hook: Arc<RwLock<Option<CloseDecisionHook>>>,
    #[cfg(test)]
    conn_mgr_grace: RwLock<Duration>,
    #[cfg(test)]
    conn_mgr_trim_period: RwLock<Duration>,
}

impl ModernBackend {
    pub fn new(cfg: ModernBackendConfig) -> Arc<Self> {
        let mp = if cfg.max_pending_peers == 0 {
            DEFAULT_MAX_PENDING_PEERS
        } else {
            cfg.max_pending_peers
        };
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
            max_pending_peers: RwLock::new(mp),
            #[cfg(test)]
            test_start_hook: RwLock::new(None),
            #[cfg(test)]
            test_refresh_hook: RwLock::new(None),
            #[cfg(test)]
            test_dial_adopt_hook: RwLock::new(None),
            #[cfg(test)]
            test_close_decision_hook: Arc::new(RwLock::new(None)),
            #[cfg(test)]
            conn_mgr_grace: RwLock::new(HANDSHAKE_TIMEOUT),
            #[cfg(test)]
            conn_mgr_trim_period: RwLock::new(CONN_MGR_SILENCE_PERIOD),
        })
    }

    #[cfg(test)]
    pub(crate) fn set_conn_mgr_timings(&self, grace: Duration, trim_period: Duration) {
        *self.conn_mgr_grace.write() = grace;
        *self.conn_mgr_trim_period.write() = trim_period;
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
        if self.cfg.no_dial || self.cfg.min_connected_peers == 0 {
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

    /// Evaluates whether an inbound peer in `group` can be admitted (`Server.inboundRefusalLocked`).
    fn inbound_refusal_locked(&self, pt: &PeerTable, group: &str) -> Option<&'static str> {
        if pt.peer_map.len() >= self.cfg.max_peers {
            return Some("max peers reached");
        }
        let mut inbound = 0usize;
        let mut in_group = 0usize;
        for p in pt.peer_map.values() {
            if !p.inbound {
                continue;
            }
            inbound += 1;
            if !group.is_empty() && p.origin_group == group {
                in_group += 1;
            }
        }
        if inbound >= self.max_inbound_peers() {
            return Some("max inbound peers reached");
        }
        if !group.is_empty() && in_group >= self.max_inbound_per_origin() {
            return Some("max inbound peers from one origin reached");
        }
        None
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
        if self.cfg.max_peers == 0 {
            return Err(P2pError::other(format!(
                "Server.MaxPeers must be > 0 (got {})",
                self.cfg.max_peers
            )));
        }
        let max_pending = if self.cfg.max_pending_peers == 0 {
            DEFAULT_MAX_PENDING_PEERS
        } else {
            self.cfg.max_pending_peers
        };
        *self.max_pending_peers.write() = max_pending;

        // Reset peer table and backoff state.
        {
            let mut pt = self.peer_mu.write();
            pt.peer_map.clear();
            pt.dialing.clear();
            pt.pending_peers.clear();
            pt.shutting_down = false;
        }
        self.backoff_mu.lock().clear();

        let identity = ecdsa_to_modern_identity(priv_key);
        let local_peer_id = identity.peer_id();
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

        // Bind the P2P-A transport (always unwind PeerDb on failure). The transport-level
        // session cap is a resource bound only; Zenon-level admission (`max_peers`, inbound
        // reservation, per-origin bounds) and `BasicConnMgr` trimming apply above it.
        let discovery = self.cfg.discovery;
        let transport_cap = self
            .cfg
            .max_peers
            .saturating_add(max_pending)
            .saturating_mul(2)
            .max(16);
        let modern_cfg = ModernConfig {
            enable_kad: discovery,
            max_peers: transport_cap,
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
        let (delpeer_tx, delpeer_rx) = mpsc::unbounded_channel();

        let transport = Arc::new(TransportShared {
            local_peer_id,
            server: Arc::clone(&server),
            peer_origins: RwLock::new(HashMap::new()),
            peer_local_addrs: RwLock::new(HashMap::new()),
            identified_addrs: RwLock::new(HashMap::new()),
            confirmed_external: RwLock::new(Vec::new()),
            nat_external: RwLock::new(None),
            cmd_tx,
            has_kad: discovery,
        });

        let transport_driver = Arc::clone(&transport);
        let peer_mu_driver = Arc::clone(&self.peer_mu);
        let conn_mgr_low = self.cfg.max_peers;
        let conn_mgr_high = self.cfg.max_peers.saturating_add(max_pending);
        #[cfg(test)]
        let (conn_mgr_grace, conn_mgr_trim_period) = (
            *self.conn_mgr_grace.read(),
            *self.conn_mgr_trim_period.read(),
        );
        #[cfg(not(test))]
        let (conn_mgr_grace, conn_mgr_trim_period) = (HANDSHAKE_TIMEOUT, CONN_MGR_SILENCE_PERIOD);
        #[cfg(test)]
        let close_hook_driver = Arc::clone(&self.test_close_decision_hook);
        let driver_task = tokio::spawn(async move {
            run_transport_driver(
                transport_driver,
                peer_mu_driver,
                cmd_rx,
                events_rx,
                conn_mgr_low,
                conn_mgr_high,
                conn_mgr_grace,
                conn_mgr_trim_period,
                #[cfg(test)]
                close_hook_driver,
            )
            .await;
        });

        let our_handshake = ModernProtoHandshake {
            version: LIBP2P_BASE_PROTOCOL_VERSION,
            name: self.cfg.name.clone(),
            caps: self.cfg.protocols.iter().map(Protocol::cap).collect(),
            listen_port: 0,
            id: pubkey_to_node_id(priv_key.verifying_key()),
        };

        let run_handles = Arc::new(RunningHandles {
            ctx_cancel: ctx_cancel.clone(),
            transport: Arc::clone(&transport),
            discovery_wg: Arc::clone(&discovery_wg),
            loop_wg: Arc::clone(&loop_wg),
            our_handshake,
            delpeer_tx,
            rt_handle: tokio::runtime::Handle::current(),
        });
        *self.handles.write() = Some(Arc::clone(&run_handles));
        *self.driver_handle.lock().await = Some(driver_task);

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

        // Launch peer cleanup loop.
        {
            let srv = Arc::clone(self);
            let cancel = ctx_cancel.clone();
            let guard = loop_wg.guard();
            tokio::spawn(async move {
                let _g = guard;
                srv.peer_cleanup_loop(delpeer_rx, cancel).await;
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

        // Immediate bootstrap dials + warm bootstrap from PeerDb.
        if !self.cfg.no_dial {
            for bp in &self.cfg.bootstrap_peers {
                let srv = Arc::clone(self);
                let pi = bp.clone();
                let guard = loop_wg.guard();
                tokio::spawn(async move {
                    let _g = guard;
                    if let Err(err) = srv.dial_peer(pi.clone()).await {
                        zdebug!(target: targets::P2P, peer = %pi.id, error = %err, "bootstrap dial failed");
                    }
                });
            }

            let warm_dials = self.warm_bootstrap(&loop_wg);
            if self.cfg.bootstrap_peers.is_empty() && warm_dials == 0 {
                zwarn!(
                    target: targets::P2P,
                    "no libp2p bootstrap peers configured and no remembered peers; node awaits inbound peers"
                );
            }
        }

        // Peer maintenance loop (periodic bootstrap redial).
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

        // Periodic PeerDb expiry loop.
        if self.peerdb.load().is_some() {
            let srv = Arc::clone(self);
            let cancel = ctx_cancel.clone();
            let guard = loop_wg.guard();
            tokio::spawn(async move {
                let _g = guard;
                srv.peerdb_cleanup_loop(cancel).await;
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
    ///    transport driver (which stops the P2P-A server), disconnect active peers, swap
    ///    `peerdb` to `None`.
    /// 2. Release `lock`!
    /// 3. Outside `lock`: drain `loop_wg` BEFORE closing `peerdb`.
    pub async fn stop_server(&self) {
        let (loop_wg, peerdb) = {
            let _guard = self.lock.lock().await;
            if !self
                .running
                .swap(false, std::sync::atomic::Ordering::AcqRel)
            {
                return;
            }

            let active_peers: Vec<Arc<ModernPeer>> = {
                let mut pt = self.peer_mu.write();
                pt.shutting_down = true;
                pt.peer_map.values().cloned().collect()
            };

            let handles = self.handles.read().clone();
            let driver_jh = self.driver_handle.lock().await.take();

            if let Some(ref h) = handles {
                // Step 1: Cancel context and drain discovery_wg BEFORE closing DHT/transport!
                h.ctx_cancel.cancel();
                h.discovery_wg.wait().await;

                // Step 2: Disconnect active peers cleanly before tearing down the transport.
                for p in &active_peers {
                    p.disconnect(DiscReason::QUITTING);
                }

                // Step 3: Shut down the transport driver (stops the P2P-A server + DHT).
                let _ = h.transport.cmd_tx.send(TransportCmd::Shutdown);
            }
            if let Some(jh) = driver_jh {
                let _ = jh.await;
            }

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
            let Some(IncomingEthStream {
                remote_peer_id: remote_peer,
                remote_addr,
                local_addr,
                stream,
            }) = next
            else {
                return;
            };
            let Some(handles) = self.handles.read().clone() else {
                return;
            };
            let meta = StreamMeta {
                remote_peer: Some(remote_peer.clone()),
                remote_addr: Some(socket_to_multiaddr(remote_addr)),
                local_addr: Some(socket_to_multiaddr(local_addr)),
            };
            let rw = StreamRw::new(stream.into_inner(), meta);
            let srv = Arc::clone(&self);
            let guard = handles.loop_wg.guard();
            tokio::spawn(async move {
                let _g = guard;
                srv.handle_stream(remote_peer, rw).await;
            });
        }
    }

    /// Handles an inbound `/znn/eth/1` stream (`libp2p.Server.handleStream`).
    pub(crate) async fn handle_stream(
        self: &Arc<Self>,
        remote_peer: ModernPeerId,
        rw: Arc<StreamRw>,
    ) {
        let Some(handles) = self.handles.read().clone() else {
            rw.reset();
            return;
        };
        let peer_key = remote_peer.to_string();
        let max_pending = *self.max_pending_peers.read();

        // Cap pending handshakes: 1 per remote peer AND `max_pending` globally.
        let pending_admitted = {
            let mut pt = self.peer_mu.write();
            if pt.pending_peers.contains(&peer_key) || pt.pending_peers.len() >= max_pending {
                false
            } else {
                pt.pending_peers.insert(peer_key.clone());
                true
            }
        };
        if !pending_admitted {
            rw.reset_and_drop().await;
            return;
        }

        struct PendingGuard<'a> {
            peer_mu: &'a RwLock<PeerTable>,
            key: String,
        }
        impl Drop for PendingGuard<'_> {
            fn drop(&mut self) {
                self.peer_mu.write().pending_peers.remove(&self.key);
            }
        }
        let _pending_guard = PendingGuard {
            peer_mu: &self.peer_mu,
            key: peer_key.clone(),
        };

        let phs = match self.do_proto_handshake(&rw, &handles.our_handshake).await {
            Ok(h) => h,
            Err(err) => {
                zdebug!(target: targets::P2P, peer = %remote_peer, error = %err, "proto handshake failed");
                rw.reset_and_drop().await;
                handles
                    .transport
                    .close_peer_if_unadopted(remote_peer.clone());
                return;
            }
        };

        let remote_id = phs.id;
        let expected_id = match node_id_from_peer_id(&remote_peer) {
            Ok(id) => id,
            Err(err) => {
                zwarn!(target: targets::P2P, peer = %remote_peer, error = %err, "rejecting non-secp256k1 peer");
                rw.reset();
                handles
                    .transport
                    .close_peer_nonblocking(remote_peer.clone());
                return;
            }
        };
        if remote_id != expected_id {
            zwarn!(target: targets::P2P, peer = %remote_peer, "NodeID mismatch; disconnecting peer");
            rw.reset();
            handles
                .transport
                .close_peer_nonblocking(remote_peer.clone());
            return;
        }
        if remote_id == handles.our_handshake.id {
            rw.reset();
            handles
                .transport
                .close_peer_nonblocking(remote_peer.clone());
            return;
        }
        if !self.cfg.protocols.is_empty()
            && count_matching_protocols(&self.cfg.protocols, &phs.caps) == 0
        {
            rw.reset();
            handles
                .transport
                .close_peer_nonblocking(remote_peer.clone());
            return;
        }

        let origin_group = self.inbound_origin_group(&remote_peer, rw.meta().remote_addr.as_ref());
        let peer = ModernPeer::from_stream(
            Arc::clone(&rw),
            remote_id,
            phs.caps,
            phs.name,
            &self.cfg.protocols,
            true,
            origin_group.clone(),
        );

        enum AdoptOutcome {
            ShuttingDown,
            Duplicate,
            Refused(&'static str),
            Adopted(crate::discover::table::TaskGuard),
        }

        let outcome = {
            let mut pt = self.peer_mu.write();
            if pt.shutting_down {
                AdoptOutcome::ShuttingDown
            } else if pt.peer_map.contains_key(&peer_key) {
                AdoptOutcome::Duplicate
            } else if let Some(refusal) = self.inbound_refusal_locked(&pt, &origin_group) {
                AdoptOutcome::Refused(refusal)
            } else {
                pt.peer_map.insert(peer_key.clone(), Arc::clone(&peer));
                handles
                    .transport
                    .protect(remote_peer.clone(), ZENON_PEER_PROTECT_TAG);
                AdoptOutcome::Adopted(handles.loop_wg.guard())
            }
        };

        let peer_guard = match outcome {
            AdoptOutcome::ShuttingDown => {
                rw.reset_and_drop().await;
                handles
                    .transport
                    .close_peer_nonblocking(remote_peer.clone());
                return;
            }
            AdoptOutcome::Duplicate => {
                // Reset duplicate stream ONLY (do NOT ClosePeer on already-adopted peer!).
                rw.reset_and_drop().await;
                return;
            }
            AdoptOutcome::Refused(refusal) => {
                handles
                    .transport
                    .close_peer_if_unadopted(remote_peer.clone());
                zdebug!(target: targets::P2P, peer = %remote_peer, refusal = refusal, "rejecting inbound peer");
                rw.reset_and_drop().await;
                return;
            }
            AdoptOutcome::Adopted(g) => g,
        };

        self.record_peer_connected(&remote_peer, rw.meta().remote_addr.as_ref(), &[]);

        let srv = Arc::clone(self);
        tokio::spawn(async move {
            let _g = peer_guard;
            srv.run_peer(peer).await;
        });
    }

    async fn do_proto_handshake(
        &self,
        rw: &StreamRw,
        our: &ModernProtoHandshake,
    ) -> Result<ModernProtoHandshake, P2pError> {
        let deadline = Instant::now() + HANDSHAKE_TIMEOUT;
        let send_fut = send(rw, LIBP2P_HANDSHAKE_MSG, our);
        let read_fut =
            rw.read_msg_limited_timeout(LIBP2P_BASE_PROTOCOL_MAX_MSG_SIZE, HANDSHAKE_TIMEOUT);
        tokio::pin!(send_fut);
        tokio::pin!(read_fut);

        let mut send_done: Option<Result<(), P2pError>> = None;
        let read_res = loop {
            tokio::select! {
                biased;
                r = &mut read_fut => break r,
                s = &mut send_fut, if send_done.is_none() => {
                    send_done = Some(s);
                }
            }
        };

        let mut msg = read_res.map_err(|e| P2pError::other(format!("read handshake: {e}")))?;

        if msg.code == LIBP2P_DISC_MSG {
            let raw = msg.read_all();
            let reason = decode_disc_reason(&raw)
                .map_err(|e| P2pError::other(format!("decode disconnect: {e}")))?;
            return Err(P2pError::Disc(reason));
        }
        if msg.code != LIBP2P_HANDSHAKE_MSG {
            return Err(P2pError::other(format!(
                "expected handshake msg, got code {}",
                msg.code
            )));
        }
        let phs: ModernProtoHandshake = msg
            .decode()
            .map_err(|e| P2pError::other(format!("decode handshake: {e}")))?;
        if phs.version != our.version {
            return Err(P2pError::Disc(DiscReason::INCOMPATIBLE_VERSION));
        }
        if phs.id.is_zero() {
            return Err(P2pError::Disc(DiscReason::INVALID_IDENTITY));
        }

        // Remote handshake is valid; bound our handshake write by the remaining
        // HANDSHAKE_TIMEOUT (never waiting 20s FRAME_WRITE_TIMEOUT).
        let send_res = match send_done {
            Some(res) => res,
            None => {
                let rem = deadline.saturating_duration_since(Instant::now());
                tokio::time::timeout(rem, send_fut)
                    .await
                    .map_err(|_| P2pError::other("send handshake: timeout"))?
            }
        };
        send_res.map_err(|e| P2pError::other(format!("send handshake: {e}")))?;
        Ok(phs)
    }

    /// Dials `info`, opens `/znn/eth/1`, runs protocol handshake, and adopts the peer
    /// (`libp2p.Server.dialPeer`).
    pub async fn dial_peer(self: &Arc<Self>, info: AddrInfo) -> Result<(), P2pError> {
        let Some(handles) = self.handles.read().clone() else {
            return Err(P2pError::ServerStopped);
        };
        let peer_key = info.id.to_string();

        {
            let mut pt = self.peer_mu.write();
            if pt.shutting_down {
                return Err(P2pError::ServerStopped);
            }
            if pt.peer_map.len() >= self.cfg.max_peers {
                return Err(P2pError::other("max peers reached"));
            }
            if pt.peer_map.contains_key(&peer_key) {
                return Err(P2pError::other(format!("already connected to {}", info.id)));
            }
            if !pt.dialing.insert(peer_key.clone()) {
                return Err(P2pError::other(format!(
                    "dial already in progress for {}",
                    info.id
                )));
            }
            handles
                .transport
                .protect(info.id.clone(), ZENON_DIALING_PROTECT_TAG);
        }

        struct DialGuard<'a> {
            peer_mu: &'a RwLock<PeerTable>,
            transport: Arc<TransportShared>,
            peer_id: ModernPeerId,
            key: String,
        }
        impl Drop for DialGuard<'_> {
            fn drop(&mut self) {
                self.peer_mu.write().dialing.remove(&self.key);
                self.transport
                    .unprotect(self.peer_id.clone(), ZENON_DIALING_PROTECT_TAG);
            }
        }
        let _dial_guard = DialGuard {
            peer_mu: &self.peer_mu,
            transport: Arc::clone(&handles.transport),
            peer_id: info.id.clone(),
            key: peer_key.clone(),
        };

        handles.transport.connect(&info).await?;
        let rw = handles.transport.open_zenon_stream(&info.id).await?;

        let phs = match self.do_proto_handshake(&rw, &handles.our_handshake).await {
            Ok(h) => h,
            Err(err) => {
                rw.reset();
                return Err(P2pError::other(format!("proto handshake: {err}")));
            }
        };

        let remote_id = phs.id;
        if remote_id == handles.our_handshake.id {
            rw.reset();
            return Err(P2pError::other("connected to self"));
        }
        let expected_id = node_id_from_peer_id(&info.id)?;
        if remote_id != expected_id {
            rw.reset();
            return Err(P2pError::other("NodeID mismatch"));
        }
        if !self.cfg.protocols.is_empty()
            && count_matching_protocols(&self.cfg.protocols, &phs.caps) == 0
        {
            rw.reset();
            handles.transport.close_peer_nonblocking(info.id.clone());
            return Err(P2pError::other("no matching protocols"));
        }

        #[cfg(test)]
        {
            let hook = self.test_dial_adopt_hook.read().clone();
            if let Some(hook) = hook {
                hook().await;
            }
        }

        let peer = ModernPeer::from_stream(
            Arc::clone(&rw),
            remote_id,
            phs.caps,
            phs.name,
            &self.cfg.protocols,
            false,
            String::new(),
        );

        let peer_guard = {
            let mut pt = self.peer_mu.write();
            if pt.shutting_down {
                drop(pt);
                rw.reset();
                handles.transport.close_peer_nonblocking(info.id.clone());
                return Err(P2pError::ServerStopped);
            }
            if pt.peer_map.contains_key(&peer_key) {
                drop(pt);
                rw.reset();
                return Err(P2pError::other(format!("duplicate peer {}", info.id)));
            }
            if pt.peer_map.len() >= self.cfg.max_peers {
                drop(pt);
                rw.reset();
                return Err(P2pError::other("max peers reached"));
            }
            pt.peer_map.insert(peer_key.clone(), Arc::clone(&peer));
            handles
                .transport
                .protect(info.id.clone(), ZENON_PEER_PROTECT_TAG);
            handles.loop_wg.guard()
        };

        let origin = rw
            .meta()
            .remote_addr
            .clone()
            .or_else(|| info.addrs.first().cloned());
        self.record_peer_connected(&info.id, origin.as_ref(), &info.addrs);

        let srv = Arc::clone(self);
        tokio::spawn(async move {
            let _g = peer_guard;
            srv.run_peer(peer).await;
        });
        Ok(())
    }

    fn record_peer_connected(
        &self,
        pid: &ModernPeerId,
        origin: Option<&Multiaddr>,
        extra: &[Multiaddr],
    ) {
        let Some(pdb) = self.peerdb.load().as_ref().clone() else {
            return;
        };
        let mut addrs = self
            .handles
            .read()
            .as_ref()
            .map(|h| h.transport.peer_addrs(pid))
            .unwrap_or_default();
        addrs.extend_from_slice(extra);
        pdb.record_connected(pid, &addrs, origin);
    }

    fn warm_bootstrap(self: &Arc<Self>, loop_wg: &Arc<TaskCounter>) -> usize {
        let Some(pdb) = self.peerdb.load().as_ref().clone() else {
            return 0;
        };
        let target = if self.cfg.min_connected_peers > 0 {
            self.cfg.min_connected_peers
        } else {
            8
        };
        let candidates = pdb.seeds(target * 2);
        if candidates.is_empty() {
            return 0;
        }
        let self_pid = self.local_peer_id();
        let mut dialed = 0usize;
        for info in candidates {
            if dialed >= target {
                break;
            }
            if self_pid.as_ref() == Some(&info.id) {
                continue;
            }
            let pkey = info.id.to_string();
            if !self.should_dial(&pkey) {
                continue;
            }
            dialed += 1;
            let srv = Arc::clone(self);
            let guard = loop_wg.guard();
            tokio::spawn(async move {
                let _g = guard;
                if let Err(err) = srv.dial_peer(info.clone()).await {
                    srv.record_dial_failure(&pkey);
                    zdebug!(target: targets::P2P, peer = %info.id, error = %err, "warm-bootstrap dial failed");
                } else {
                    srv.record_dial_success(&pkey);
                }
            });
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
        if let Some(pdb) = self.peerdb.load().as_ref().clone() {
            if let Ok(pid) = peer_id.parse::<ModernPeerId>() {
                pdb.record_dial_fail(&pid);
            }
        }
        let mut g = self.backoff_mu.lock();
        let entry = g.entry(peer_id.to_owned()).or_insert(DialBackoff {
            attempts: 0,
            next_dial: Instant::now(),
        });
        entry.attempts = entry.attempts.saturating_add(1);
        let shift = (entry.attempts - 1).min(16);
        let base_ms = DIAL_BACKOFF_BASE
            .as_millis()
            .saturating_mul(1u128 << shift)
            .min(DIAL_BACKOFF_CAP.as_millis()) as i64;
        let jitter_range = ((base_ms as f64) * DIAL_BACKOFF_JITTER * 2.0).max(1.0) as i64;
        let sample = (WyRand::from_entropy().next_u64() % (jitter_range as u64)) as i64;
        let offset = sample - (jitter_range / 2);
        let wait_ms = (base_ms + offset).max(1) as u64;
        entry.next_dial = Instant::now() + Duration::from_millis(wait_ms);
    }

    pub(crate) fn record_dial_success(&self, peer_id: &str) {
        self.backoff_mu.lock().remove(peer_id);
    }

    async fn peer_maintenance_loop(self: Arc<Self>, cancel: CancellationToken) {
        let mut ticker = tokio::time::interval(REFRESH_PEERS_INTERVAL);
        ticker.tick().await;
        loop {
            tokio::select! {
                _ = cancel.cancelled() => return,
                _ = ticker.tick() => {
                    self.redial_bootstrap_peers();
                }
            }
        }
    }

    fn redial_bootstrap_peers(self: &Arc<Self>) {
        if self.cfg.no_dial || self.cfg.bootstrap_peers.is_empty() {
            return;
        }
        let (deficit, _, _) = self.outbound_deficit();
        if deficit == 0 {
            return;
        }
        let Some(handles) = self.handles.read().clone() else {
            return;
        };
        for pi in &self.cfg.bootstrap_peers {
            let pkey = pi.id.to_string();
            if self.peer_mu.read().peer_map.contains_key(&pkey) {
                continue;
            }
            if !self.should_dial(&pkey) {
                continue;
            }
            let srv = Arc::clone(self);
            let pi = pi.clone();
            let guard = handles.loop_wg.guard();
            tokio::spawn(async move {
                let _g = guard;
                if srv.dial_peer(pi).await.is_err() {
                    srv.record_dial_failure(&pkey);
                } else {
                    srv.record_dial_success(&pkey);
                }
            });
        }
    }

    async fn dht_discovery_loop(self: Arc<Self>, cancel: CancellationToken) {
        let interval = if self.cfg.dht_discovery_interval.is_zero() {
            DHT_DISCOVERY_INTERVAL
        } else {
            self.cfg.dht_discovery_interval
        };
        let mut ticker = tokio::time::interval(interval);
        ticker.tick().await;
        loop {
            tokio::select! {
                _ = cancel.cancelled() => return,
                _ = ticker.tick() => {
                    self.dial_dht_candidates().await;
                }
            }
        }
    }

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

        let candidates = handles.transport.list_kad_peers();
        let self_pid = handles.transport.local_peer_id.clone();
        let mut dialed = 0usize;

        for (pid, mut addrs) in candidates {
            if dialed >= needed {
                break;
            }
            if pid == self_pid {
                continue;
            }
            let pkey = pid.to_string();
            {
                let pt = self.peer_mu.read();
                if pt.peer_map.contains_key(&pkey) || pt.dialing.contains(&pkey) {
                    continue;
                }
            }
            if !self.should_dial(&pkey) {
                continue;
            }
            if addrs.is_empty() {
                addrs = handles.transport.peer_addrs(&pid);
            }
            if addrs.is_empty() {
                continue;
            }
            dialed += 1;
            let info = AddrInfo { id: pid, addrs };
            let srv = Arc::clone(self);
            let guard = handles.loop_wg.guard();
            tokio::spawn(async move {
                let _g = guard;
                if srv.dial_peer(info).await.is_err() {
                    srv.record_dial_failure(&pkey);
                } else {
                    srv.record_dial_success(&pkey);
                }
            });
        }
    }

    fn trigger_dht_refresh(&self, handles: &Arc<RunningHandles>) {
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

    async fn peerdb_cleanup_loop(self: Arc<Self>, cancel: CancellationToken) {
        let mut ticker = tokio::time::interval(PEER_DB_CLEANUP_CYCLE);
        ticker.tick().await;
        loop {
            tokio::select! {
                _ = cancel.cancelled() => return,
                _ = ticker.tick() => {
                    if let Some(pdb) = self.peerdb.load().as_ref().clone() {
                        pdb.expire();
                    }
                }
            }
        }
    }

    async fn peer_cleanup_loop(
        self: Arc<Self>,
        mut delpeer_rx: mpsc::UnboundedReceiver<Arc<ModernPeer>>,
        cancel: CancellationToken,
    ) {
        loop {
            tokio::select! {
                _ = cancel.cancelled() => return,
                Some(p) = delpeer_rx.recv() => {
                    let key = p.remote_peer_id_string();
                    self.peer_mu.write().peer_map.remove(&key);
                    if let Some(pid) = p.remote_peer_id() {
                        if let Some(h) = self.handles.read().as_ref() {
                            h.transport.unprotect(pid, ZENON_PEER_PROTECT_TAG);
                        }
                    }
                }
            }
        }
    }

    async fn run_peer(&self, peer: Arc<ModernPeer>) {
        let reason = peer.run().await;
        if let Some(pid) = peer.remote_peer_id() {
            self.record_peer_connected(&pid, peer.origin_addr.as_ref(), &[]);
        }
        let key = peer.remote_peer_id_string();
        let sent = self.handles.read().as_ref().is_some_and(|h| {
            !h.ctx_cancel.is_cancelled() && h.delpeer_tx.send(Arc::clone(&peer)).is_ok()
        });
        if !sent {
            self.peer_mu.write().peer_map.remove(&key);
            if let Some(pid) = peer.remote_peer_id() {
                if let Some(h) = self.handles.read().as_ref() {
                    h.transport.unprotect(pid, ZENON_PEER_PROTECT_TAG);
                }
            }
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

/// Dials `peer_id` at each resolvable TCP address in turn until one session is established.
async fn dial_any(
    server: &ModernServer,
    peer_id: &ModernPeerId,
    addrs: &[Multiaddr],
) -> Result<(), String> {
    let mut last_err = String::from("no dialable tcp address");
    for addr in addrs {
        for sa in resolve_tcp_multiaddr(addr).await {
            match server.dial(sa, Some(peer_id)).await {
                Ok(_) => return Ok(()),
                Err(err) => last_err = format!("{sa}: {err}"),
            }
        }
    }
    Err(last_err)
}

#[allow(clippy::too_many_arguments)]
async fn run_transport_driver(
    shared: Arc<TransportShared>,
    peer_mu: Arc<RwLock<PeerTable>>,
    mut cmd_rx: mpsc::UnboundedReceiver<TransportCmd>,
    mut events_rx: mpsc::UnboundedReceiver<ModernEvent>,
    conn_mgr_low: usize,
    conn_mgr_high: usize,
    conn_mgr_grace: Duration,
    conn_mgr_trim_period: Duration,
    #[cfg(test)] close_decision_hook: Arc<RwLock<Option<CloseDecisionHook>>>,
) {
    let mut pending_dials: HashMap<ModernPeerId, Vec<oneshot::Sender<Result<(), P2pError>>>> =
        HashMap::new();
    let mut conn_mgr = BasicConnMgr::new(conn_mgr_low, conn_mgr_high, conn_mgr_grace);
    let mut obs_tracker = ObservedAddrTracker::new(OBSERVED_ADDR_TTL);
    let server = Arc::clone(&shared.server);

    let trim_period = conn_mgr_trim_period.max(Duration::from_millis(10));
    let mut trim_tick = tokio::time::interval(trim_period);
    trim_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

    let trim_connections = |conn_mgr: &mut BasicConnMgr| {
        let now = Instant::now();
        let pt = peer_mu.read();
        let victims = conn_mgr.select_conns_to_close(now, |pid| {
            let key = pid.to_string();
            pt.peer_map.contains_key(&key) || pt.dialing.contains(&key)
        });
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
                    Some(TransportCmd::Dial { peer_id, addrs, reply }) => {
                        if server.is_connected(&peer_id) {
                            let _ = reply.send(Ok(()));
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
                            let result = dial_any(&srv, &peer_id, &addrs).await;
                            let _ = done_tx.send(TransportCmd::DialDone { peer_id, result });
                        });
                    }
                    Some(TransportCmd::DialDone { peer_id, result }) => {
                        if let Err(ref err) = result {
                            // Like libp2p-kad: forget a peer whose every address failed.
                            server.remove_kad_peer(&peer_id);
                            zdebug!(target: targets::P2P, peer = %peer_id, error = %err, "dial failed");
                        }
                        if let Some(waiters) = pending_dials.remove(&peer_id) {
                            for tx in waiters {
                                let _ = tx.send(
                                    result
                                        .clone()
                                        .map_err(|e| P2pError::other(format!("connect: {e}"))),
                                );
                            }
                        }
                    }
                    Some(TransportCmd::ClosePeer(peer_id)) => {
                        server.close_peer_now(&peer_id);
                    }
                    Some(TransportCmd::ClosePeerIfUnadopted(peer_id)) => {
                        // Re-check adoption/dial state under `peer_mu` synchronously before
                        // closing (zero `.await` under lock) so a concurrently-adopted or
                        // concurrently-dialed peer is never closed.
                        let key = peer_id.to_string();
                        let pt = peer_mu.read();
                        let should_close =
                            !pt.peer_map.contains_key(&key) && !pt.dialing.contains(&key);
                        #[cfg(test)]
                        if let Some(hook) = close_decision_hook.read().clone() {
                            hook(should_close);
                        }
                        if should_close {
                            // Synchronous close under `peer_mu` (Go `ClosePeer` under `peerMu`).
                            server.close_peer_now(&peer_id);
                        }
                        drop(pt);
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
                    ModernEvent::Connected { peer_id, remote_addr, local_addr, inbound, .. } => {
                        shared
                            .peer_origins
                            .write()
                            .insert(peer_id.clone(), socket_to_multiaddr(remote_addr));
                        let dir = if inbound {
                            shared
                                .peer_local_addrs
                                .write()
                                .insert(peer_id.clone(), socket_to_multiaddr(local_addr));
                            ConnDirection::Inbound
                        } else {
                            ConnDirection::Outbound
                        };
                        conn_mgr.on_connected(peer_id, dir, Instant::now());
                        trim_connections(&mut conn_mgr);
                    }
                    ModernEvent::Disconnected { peer_id } => {
                        shared.peer_origins.write().remove(&peer_id);
                        shared.peer_local_addrs.write().remove(&peer_id);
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
                        if let (Some(observer_group), Ok(observed)) = (
                            shared
                                .remote_origin(&peer_id)
                                .and_then(|remote| observer_group_from_multiaddr(&remote)),
                            Multiaddr::from_bytes(&info.observed_addr),
                        ) {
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
            let _ = tx.send(Err(P2pError::ServerStopped));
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
    let (host, port_str) = if let Some(rest) = addr.strip_prefix('[') {
        rest.split_once("]:")
            .ok_or_else(|| P2pError::other(format!("invalid listen addr: {addr}")))?
    } else {
        addr.rsplit_once(':')
            .ok_or_else(|| P2pError::other(format!("invalid listen addr: {addr}")))?
    };
    let port: u16 = port_str
        .parse()
        .map_err(|_| P2pError::other(format!("invalid port in {addr}")))?;
    if host.is_empty() || host == "0.0.0.0" {
        return Ok(SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), port));
    }
    let ip: IpAddr = host
        .parse()
        .map_err(|_| P2pError::other(format!("invalid IP: {host}")))?;
    Ok(SocketAddr::new(ip, port))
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

fn is_exempt_local_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => v4.is_loopback() || v4.is_private() || v4.is_link_local(),
        IpAddr::V6(v6) => {
            if let Some(v4) = v6.to_ipv4_mapped() {
                return v4.is_loopback() || v4.is_private() || v4.is_link_local();
            }
            let s = v6.segments();
            v6.is_loopback() || (s[0] & 0xfe00) == 0xfc00 || (s[0] & 0xffc0) == 0xfe80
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
