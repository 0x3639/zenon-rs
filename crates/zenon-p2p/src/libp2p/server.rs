//! Libp2p networking server driving `rust-libp2p` Swarm (`TCP + Noise + Yamux`),
//! `/znn/eth/1` stream framing via `libp2p-stream`, `/znn/kad/1.0.0` Kademlia DHT,
//! persistent [`PeerDb`] warm bootstrap, inbound reservation & per-origin bounds, and
//! exponential dial backoff (`p2p/libp2p/server.go`).
//!
//! Locking discipline (`OWNERSHIP.tsv` row 38):
//! - Lock order: `lock (tokio::sync::Mutex)` -> `peer_mu (parking_lot::RwLock)` ->
//!   `backoff_mu (parking_lot::Mutex)`.
//! - NEVER hold `peer_mu` or `backoff_mu` across `.await`.
//! - Separate `discovery_wg` and `loop_wg`: `stop()` drains `discovery_wg` BEFORE closing
//!   DHT/Swarm, and drains `loop_wg` OUTSIDE `lock` BEFORE closing `peerdb`.

use std::collections::{HashMap, HashSet};
use std::net::{IpAddr, Ipv4Addr};
use std::num::NonZeroUsize;
use std::sync::Arc;
use std::time::{Duration, Instant};

use k256::ecdsa::SigningKey;
use libp2p::futures::StreamExt;
use libp2p::multiaddr::Protocol as MaProtocol;
use libp2p::swarm::behaviour::toggle::Toggle;
use libp2p::swarm::dial_opts::{DialOpts, PeerCondition};
use libp2p::swarm::{NetworkBehaviour, SwarmEvent};
use libp2p::{
    identify, kad, noise, ping, tcp, upnp, yamux, Multiaddr, PeerId, StreamProtocol, SwarmBuilder,
};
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
    ecdsa_to_libp2p_keypair, node_id_from_peer_id, peer_id_from_ecdsa, peer_id_from_node_id,
    pubkey_to_node_id,
};
use super::peer::{
    count_matching_protocols, Libp2pPeer, Libp2pProtoHandshake, LIBP2P_BASE_PROTOCOL_MAX_MSG_SIZE,
    LIBP2P_BASE_PROTOCOL_VERSION, LIBP2P_DISC_MSG, LIBP2P_HANDSHAKE_MSG,
};
use super::peerdb::{observed_origin, subnet_key, PeerDb, PEER_DB_CLEANUP_CYCLE, RELAYED_ORIGIN};
use super::stream_rw::{StreamMeta, StreamRw};
use crate::config::DEFAULT_MAX_PENDING_PEERS;
use crate::discover::table::TaskCounter;
use crate::discover::{Node, NodeId};
use crate::message::{send, BoxFuture};
use crate::peer::Peer;
use crate::peer_error::{decode_disc_reason, DiscReason, P2pError};
use crate::protocol::Protocol;
use crate::server::Server;

pub const PROTO_ID: &str = "/znn/eth/1";
pub const KAD_PROTO_ID: &str = "/znn/kad/1.0.0";
pub const IDENTIFY_PROTO_ID: &str = "/znn/id/1.0.0";
const ZENON_PEER_PROTECT_TAG: &str = "zenon-peer";
const ZENON_DIALING_PROTECT_TAG: &str = "zenon-dialing";
/// Periodic trim cadence matching Go `go-libp2p/p2p/net/connmgr/connmgr.go`'s 10s silence/trim tick.
const CONN_MGR_SILENCE_PERIOD: Duration = Duration::from_secs(10);
/// Observer threshold & per-(IP, transport) cap matching `go-libp2p/p2p/protocol/identify/obsaddr.go`.
const OBSERVED_ADDR_ACTIVATION_THRESH: usize = 4;
const OBSERVED_ADDR_MAX_PER_BUCKET: usize = 2;
const OBSERVED_ADDR_TTL: Duration = Duration::from_secs(10 * 60);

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

/// Configuration for [`Libp2pServer`] (`libp2p.Server` config fields).
#[derive(Clone)]
pub struct Libp2pServerConfig {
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

impl Default for Libp2pServerConfig {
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

#[derive(NetworkBehaviour)]
struct ZenonBehaviour {
    stream: libp2p_stream::Behaviour,
    kad: Toggle<kad::Behaviour<kad::store::MemoryStore>>,
    identify: identify::Behaviour,
    ping: ping::Behaviour,
    upnp: Toggle<upnp::tokio::Behaviour>,
}

enum SwarmCmd {
    Dial {
        peer_id: PeerId,
        addrs: Vec<Multiaddr>,
        reply: oneshot::Sender<Result<(), P2pError>>,
    },
    ClosePeer(PeerId),
    /// Re-checks `!peer_map && !dialing` under `peer_mu` synchronously right before
    /// `swarm.disconnect_peer_id`, eliminating the async `ClosePeer` TOCTOU race.
    ClosePeerIfUnadopted(PeerId),
    Protect {
        peer_id: PeerId,
        tag: &'static str,
    },
    Unprotect {
        peer_id: PeerId,
        tag: &'static str,
    },
    ListKadPeers {
        reply: oneshot::Sender<Vec<(PeerId, Vec<Multiaddr>)>>,
    },
    RefreshKad {
        reply: oneshot::Sender<Result<(), P2pError>>,
    },
    #[cfg(test)]
    IsConnected {
        peer_id: PeerId,
        reply: oneshot::Sender<bool>,
    },
    #[cfg(test)]
    AddKadAddress {
        peer_id: PeerId,
        addrs: Vec<Multiaddr>,
        reply: oneshot::Sender<()>,
    },
    Shutdown,
}

struct SwarmShared {
    local_peer_id: PeerId,
    listen_addrs: RwLock<Vec<Multiaddr>>,
    peer_origins: RwLock<HashMap<PeerId, Multiaddr>>,
    peer_local_addrs: RwLock<HashMap<PeerId, Multiaddr>>,
    identified_addrs: RwLock<HashMap<PeerId, Vec<Multiaddr>>>,
    cmd_tx: mpsc::UnboundedSender<SwarmCmd>,
    stream_control: libp2p_stream::Control,
    has_kad: bool,
}

impl SwarmShared {
    fn close_peer_nonblocking(&self, peer_id: PeerId) {
        let _ = self.cmd_tx.send(SwarmCmd::ClosePeer(peer_id));
    }

    fn close_peer_if_unadopted(&self, peer_id: PeerId) {
        let _ = self.cmd_tx.send(SwarmCmd::ClosePeerIfUnadopted(peer_id));
    }

    fn protect(&self, peer_id: PeerId, tag: &'static str) {
        let _ = self.cmd_tx.send(SwarmCmd::Protect { peer_id, tag });
    }

    fn unprotect(&self, peer_id: PeerId, tag: &'static str) {
        let _ = self.cmd_tx.send(SwarmCmd::Unprotect { peer_id, tag });
    }

    #[cfg(test)]
    async fn is_connected(&self, peer_id: PeerId) -> bool {
        let (tx, rx) = oneshot::channel();
        if self
            .cmd_tx
            .send(SwarmCmd::IsConnected { peer_id, reply: tx })
            .is_err()
        {
            return false;
        }
        rx.await.unwrap_or(false)
    }

    #[cfg(test)]
    async fn add_kad_address(&self, peer_id: PeerId, addrs: Vec<Multiaddr>) {
        let (tx, rx) = oneshot::channel();
        if self
            .cmd_tx
            .send(SwarmCmd::AddKadAddress {
                peer_id,
                addrs,
                reply: tx,
            })
            .is_ok()
        {
            let _ = rx.await;
        }
    }

    fn peer_addrs(&self, peer_id: &PeerId) -> Vec<Multiaddr> {
        self.identified_addrs
            .read()
            .get(peer_id)
            .cloned()
            .unwrap_or_default()
    }

    fn remote_origin(&self, peer_id: &PeerId) -> Option<Multiaddr> {
        self.peer_origins.read().get(peer_id).cloned()
    }

    fn local_addr(&self, peer_id: &PeerId) -> Option<Multiaddr> {
        self.peer_local_addrs.read().get(peer_id).cloned()
    }

    async fn connect(&self, info: &AddrInfo) -> Result<(), P2pError> {
        let (tx, rx) = oneshot::channel();
        self.cmd_tx
            .send(SwarmCmd::Dial {
                peer_id: info.id,
                addrs: info.addrs.clone(),
                reply: tx,
            })
            .map_err(|_| P2pError::ServerStopped)?;
        tokio::time::timeout(Duration::from_secs(15), rx)
            .await
            .map_err(|_| P2pError::other("connect timeout"))?
            .map_err(|_| P2pError::ServerStopped)?
    }

    async fn open_zenon_stream(&self, peer_id: PeerId) -> Result<Arc<StreamRw>, P2pError> {
        let mut ctrl = self.stream_control.clone();
        let stream = tokio::time::timeout(
            Duration::from_secs(10),
            ctrl.open_stream(peer_id, StreamProtocol::new(PROTO_ID)),
        )
        .await
        .map_err(|_| P2pError::other("open stream timeout"))?
        .map_err(|e| P2pError::other(format!("open stream: {e}")))?;

        let meta = StreamMeta {
            remote_peer: Some(peer_id),
            remote_addr: self.remote_origin(&peer_id),
            local_addr: self.local_addr(&peer_id),
        };
        Ok(StreamRw::new(stream, meta))
    }

    async fn list_kad_peers(&self) -> Vec<(PeerId, Vec<Multiaddr>)> {
        if !self.has_kad {
            return Vec::new();
        }
        let (tx, rx) = oneshot::channel();
        if self
            .cmd_tx
            .send(SwarmCmd::ListKadPeers { reply: tx })
            .is_err()
        {
            return Vec::new();
        }
        rx.await.unwrap_or_default()
    }

    async fn refresh_kad(&self) -> Result<(), P2pError> {
        if !self.has_kad {
            return Ok(());
        }
        let (tx, rx) = oneshot::channel();
        self.cmd_tx
            .send(SwarmCmd::RefreshKad { reply: tx })
            .map_err(|_| P2pError::ServerStopped)?;
        rx.await.unwrap_or(Ok(()))
    }
}

#[derive(Default)]
struct PeerTable {
    peer_map: HashMap<String, Arc<Libp2pPeer>>,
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
    swarm_shared: Arc<SwarmShared>,
    discovery_wg: Arc<TaskCounter>,
    loop_wg: Arc<TaskCounter>,
    our_handshake: Libp2pProtoHandshake,
    delpeer_tx: mpsc::UnboundedSender<Arc<Libp2pPeer>>,
    rt_handle: tokio::runtime::Handle,
}

#[cfg(test)]
type TestStartHook = Arc<dyn Fn() -> Result<(), P2pError> + Send + Sync>;

#[cfg(test)]
type AsyncTestHook = Arc<dyn Fn() -> BoxFuture<'static, ()> + Send + Sync>;

#[cfg(test)]
type CloseDecisionHook = Arc<dyn Fn(bool) + Send + Sync>;

/// Libp2p P2P server (`OWNERSHIP.tsv` row 38, `libp2p.Server`).
pub struct Libp2pServer {
    cfg: Libp2pServerConfig,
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
    swarm_handle: AsyncMutex<Option<JoinHandle<()>>>,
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

impl Libp2pServer {
    pub fn new(cfg: Libp2pServerConfig) -> Arc<Self> {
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
            swarm_handle: AsyncMutex::new(None),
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

    pub fn listen_multiaddrs(&self) -> Vec<Multiaddr> {
        self.handles
            .read()
            .as_ref()
            .map(|h| h.swarm_shared.listen_addrs.read().clone())
            .unwrap_or_default()
    }

    pub fn local_peer_id(&self) -> Option<PeerId> {
        self.handles
            .read()
            .as_ref()
            .map(|h| h.swarm_shared.local_peer_id)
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
        pid: &PeerId,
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

    /// Starts the libp2p server (`libp2p.Server.Start`).
    ///
    /// On any mid-startup failure, unwinds all opened resources (`startup_cleanup`) so
    /// the listener and peerDB lock are released cleanly.
    pub async fn start_server(self: &Arc<Self>) -> Result<(), P2pError> {
        let _guard = self.lock.lock().await;
        if self.running.load(std::sync::atomic::Ordering::Acquire) {
            return Err(P2pError::ServerAlreadyRunning);
        }
        zinfo!(target: targets::P2P, "Starting Server (libp2p)");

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

        let keypair = ecdsa_to_libp2p_keypair(priv_key)?;
        let local_peer_id = PeerId::from_public_key(&keypair.public());
        let listen_maddr = parse_listen_addr(&self.cfg.listen_addr)?;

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

        // Build rust-libp2p Swarm (always unwind PeerDb on any builder failure).
        let discovery = self.cfg.discovery;
        let nat_port_map = self.cfg.nat_port_map;
        let tcp_builder = match SwarmBuilder::with_existing_identity(keypair)
            .with_tokio()
            .with_tcp(
                tcp::Config::default().nodelay(true),
                noise::Config::new,
                yamux::Config::default,
            ) {
            Ok(b) => b,
            Err(e) => {
                self.cleanup_peerdb_only();
                return Err(P2pError::other(format!("create libp2p tcp transport: {e}")));
            }
        };
        let behaviour_builder = match tcp_builder.with_behaviour(move |kp| {
            let peer_id = PeerId::from_public_key(&kp.public());
            let stream = libp2p_stream::Behaviour::new();
            let kad = Toggle::from(discovery.then(|| {
                let mut kcfg = kad::Config::new(StreamProtocol::new(KAD_PROTO_ID));
                kcfg.set_kbucket_inserts(kad::BucketInserts::OnConnected);
                kcfg.set_record_filtering(kad::StoreInserts::FilterBoth);
                kcfg.set_periodic_bootstrap_interval(Some(Duration::from_secs(60)));
                if let Some(k) = NonZeroUsize::new(16) {
                    kcfg.set_replication_factor(k);
                }
                let store = kad::store::MemoryStore::new(peer_id);
                let mut b = kad::Behaviour::with_config(peer_id, store, kcfg);
                b.set_mode(Some(kad::Mode::Server));
                b
            }));
            let identify = identify::Behaviour::new(identify::Config::new(
                IDENTIFY_PROTO_ID.to_owned(),
                kp.public(),
            ));
            let ping = ping::Behaviour::new(ping::Config::new());
            let upnp = Toggle::from(nat_port_map.then(upnp::tokio::Behaviour::default));
            ZenonBehaviour {
                stream,
                kad,
                identify,
                ping,
                upnp,
            }
        }) {
            Ok(b) => b,
            Err(e) => {
                self.cleanup_peerdb_only();
                return Err(P2pError::other(format!("create libp2p behaviour: {e}")));
            }
        };
        let mut swarm = behaviour_builder
            .with_swarm_config(|c| c.with_idle_connection_timeout(Duration::from_secs(60)))
            .build();

        let mut stream_control = swarm.behaviour().stream.new_control();
        let incoming_streams = match stream_control.accept(StreamProtocol::new(PROTO_ID)) {
            Ok(inc) => inc,
            Err(e) => {
                self.cleanup_peerdb_only();
                return Err(P2pError::other(format!("register /znn/eth/1: {e}")));
            }
        };

        if let Err(err) = swarm.listen_on(listen_maddr.clone()) {
            self.cleanup_peerdb_only();
            return Err(P2pError::other(format!("listen on {listen_maddr}: {err}")));
        }

        // Wait for the listener to bind (NewListenAddr or ListenerError).
        let mut initial_addrs = Vec::new();
        let bind_result = tokio::time::timeout(Duration::from_secs(5), async {
            while let Some(ev) = swarm.next().await {
                match ev {
                    SwarmEvent::NewListenAddr { address, .. } => {
                        initial_addrs.push(address);
                        return Ok(());
                    }
                    SwarmEvent::ListenerError { error, .. } => {
                        return Err(P2pError::other(format!("listener error: {error}")));
                    }
                    SwarmEvent::ListenerClosed { reason: Err(e), .. } => {
                        return Err(P2pError::other(format!("listener closed: {e}")));
                    }
                    _ => {}
                }
            }
            Err(P2pError::other("swarm stream ended before listener bound"))
        })
        .await;

        match bind_result {
            Ok(Ok(())) => {}
            Ok(Err(err)) => {
                drop(swarm);
                self.cleanup_peerdb_only();
                return Err(err);
            }
            Err(_) => {
                drop(swarm);
                self.cleanup_peerdb_only();
                return Err(P2pError::other("timed out waiting for libp2p listener"));
            }
        }

        // Seed Kad with configured bootstrap peers if discovery is on.
        if discovery {
            if let Some(kad) = swarm.behaviour_mut().kad.as_mut() {
                for bp in &self.cfg.bootstrap_peers {
                    for addr in &bp.addrs {
                        kad.add_address(&bp.id, addr.clone());
                    }
                }
                let _ = kad.bootstrap();
            }
        }

        let ctx_cancel = CancellationToken::new();
        let discovery_wg = TaskCounter::new();
        let loop_wg = TaskCounter::new();
        let (cmd_tx, cmd_rx) = mpsc::unbounded_channel();
        let (delpeer_tx, delpeer_rx) = mpsc::unbounded_channel();

        let swarm_shared = Arc::new(SwarmShared {
            local_peer_id,
            listen_addrs: RwLock::new(initial_addrs),
            peer_origins: RwLock::new(HashMap::new()),
            peer_local_addrs: RwLock::new(HashMap::new()),
            identified_addrs: RwLock::new(HashMap::new()),
            cmd_tx,
            stream_control,
            has_kad: discovery,
        });

        let swarm_shared_driver = Arc::clone(&swarm_shared);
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
        let swarm_task = tokio::spawn(async move {
            run_swarm_driver(
                swarm,
                swarm_shared_driver,
                peer_mu_driver,
                cmd_rx,
                conn_mgr_low,
                conn_mgr_high,
                conn_mgr_grace,
                conn_mgr_trim_period,
                #[cfg(test)]
                close_hook_driver,
            )
            .await;
        });

        let our_handshake = Libp2pProtoHandshake {
            version: LIBP2P_BASE_PROTOCOL_VERSION,
            name: self.cfg.name.clone(),
            caps: self.cfg.protocols.iter().map(Protocol::cap).collect(),
            listen_port: 0,
            id: pubkey_to_node_id(priv_key.verifying_key()),
        };

        let run_handles = Arc::new(RunningHandles {
            ctx_cancel: ctx_cancel.clone(),
            swarm_shared: Arc::clone(&swarm_shared),
            discovery_wg: Arc::clone(&discovery_wg),
            loop_wg: Arc::clone(&loop_wg),
            our_handshake,
            delpeer_tx,
            rt_handle: tokio::runtime::Handle::current(),
        });
        *self.handles.write() = Some(Arc::clone(&run_handles));
        *self.swarm_handle.lock().await = Some(swarm_task);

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

        // Launch inbound stream accept loop.
        {
            let srv = Arc::clone(self);
            let cancel = ctx_cancel.clone();
            let guard = loop_wg.guard();
            tokio::spawn(async move {
                let _g = guard;
                srv.accept_incoming_streams(incoming_streams, cancel).await;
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

        zinfo!(target: targets::P2P, addrs = ?swarm_shared.listen_addrs.read().as_slice(), "Listening (libp2p)");
        Ok(())
    }

    fn cleanup_peerdb_only(&self) {
        if let Some(pdb) = self.peerdb.swap(Arc::new(None)).as_ref().clone() {
            let _ = pdb.close();
        }
    }

    #[cfg(test)]
    async fn startup_cleanup_locked(&self) {
        let handles = self.handles.write().take();
        let swarm_jh = self.swarm_handle.lock().await.take();
        if let Some(ref h) = handles {
            h.ctx_cancel.cancel();
            h.discovery_wg.wait().await;
            let _ = h.swarm_shared.cmd_tx.send(SwarmCmd::Shutdown);
        }
        if let Some(jh) = swarm_jh {
            let _ = jh.await;
        }
        if let Some(ref h) = handles {
            h.loop_wg.wait().await;
        }
        self.cleanup_peerdb_only();
    }

    /// Stops the server following `OWNERSHIP.tsv` row 38 strict teardown order:
    /// 1. Under `lock`: mark `running = false`, mark `shutting_down = true` under `peer_mu`,
    ///    cancel `ctx`, drain `discovery_wg` BEFORE closing DHT/Swarm, shut down Swarm,
    ///    disconnect active peers, swap `peerdb` to `None`.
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

            let active_peers: Vec<Arc<Libp2pPeer>> = {
                let mut pt = self.peer_mu.write();
                pt.shutting_down = true;
                pt.peer_map.values().cloned().collect()
            };

            let handles = self.handles.read().clone();
            let swarm_jh = self.swarm_handle.lock().await.take();

            if let Some(ref h) = handles {
                // Step 1: Cancel context and drain discovery_wg BEFORE closing DHT/Swarm!
                h.ctx_cancel.cancel();
                h.discovery_wg.wait().await;

                // Step 2: Disconnect active peers cleanly before tearing down swarm.
                for p in &active_peers {
                    p.disconnect(DiscReason::QUITTING);
                }

                // Step 3: Shut down Swarm + DHT.
                let _ = h.swarm_shared.cmd_tx.send(SwarmCmd::Shutdown);
            }
            if let Some(jh) = swarm_jh {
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
        mut incoming: libp2p_stream::IncomingStreams,
        cancel: CancellationToken,
    ) {
        loop {
            let next = tokio::select! {
                biased;
                _ = cancel.cancelled() => return,
                item = incoming.next() => item,
            };
            let Some((remote_peer, stream)) = next else {
                return;
            };
            let Some(handles) = self.handles.read().clone() else {
                return;
            };
            let meta = StreamMeta {
                remote_peer: Some(remote_peer),
                remote_addr: handles.swarm_shared.remote_origin(&remote_peer),
                local_addr: handles.swarm_shared.local_addr(&remote_peer),
            };
            let rw = StreamRw::new(stream, meta);
            let srv = Arc::clone(&self);
            let guard = handles.loop_wg.guard();
            tokio::spawn(async move {
                let _g = guard;
                srv.handle_stream(remote_peer, rw).await;
            });
        }
    }

    /// Handles an inbound `/znn/eth/1` stream (`libp2p.Server.handleStream`).
    pub(crate) async fn handle_stream(self: &Arc<Self>, remote_peer: PeerId, rw: Arc<StreamRw>) {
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
                handles.swarm_shared.close_peer_if_unadopted(remote_peer);
                return;
            }
        };

        let remote_id = phs.id;
        let expected_id = match node_id_from_peer_id(&remote_peer) {
            Ok(id) => id,
            Err(err) => {
                zwarn!(target: targets::P2P, peer = %remote_peer, error = %err, "rejecting non-secp256k1 peer");
                rw.reset();
                handles.swarm_shared.close_peer_nonblocking(remote_peer);
                return;
            }
        };
        if remote_id != expected_id {
            zwarn!(target: targets::P2P, peer = %remote_peer, "NodeID mismatch; disconnecting peer");
            rw.reset();
            handles.swarm_shared.close_peer_nonblocking(remote_peer);
            return;
        }
        if remote_id == handles.our_handshake.id {
            rw.reset();
            handles.swarm_shared.close_peer_nonblocking(remote_peer);
            return;
        }
        if !self.cfg.protocols.is_empty()
            && count_matching_protocols(&self.cfg.protocols, &phs.caps) == 0
        {
            rw.reset();
            handles.swarm_shared.close_peer_nonblocking(remote_peer);
            return;
        }

        let origin_group = self.inbound_origin_group(&remote_peer, rw.meta().remote_addr.as_ref());
        let peer = Libp2pPeer::from_stream(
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
                    .swarm_shared
                    .protect(remote_peer, ZENON_PEER_PROTECT_TAG);
                AdoptOutcome::Adopted(handles.loop_wg.guard())
            }
        };

        let peer_guard = match outcome {
            AdoptOutcome::ShuttingDown => {
                rw.reset_and_drop().await;
                handles.swarm_shared.close_peer_nonblocking(remote_peer);
                return;
            }
            AdoptOutcome::Duplicate => {
                // Reset duplicate stream ONLY (do NOT ClosePeer on already-adopted peer!).
                rw.reset_and_drop().await;
                return;
            }
            AdoptOutcome::Refused(refusal) => {
                handles.swarm_shared.close_peer_if_unadopted(remote_peer);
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
        our: &Libp2pProtoHandshake,
    ) -> Result<Libp2pProtoHandshake, P2pError> {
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
        let phs: Libp2pProtoHandshake = msg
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
                .swarm_shared
                .protect(info.id, ZENON_DIALING_PROTECT_TAG);
        }

        struct DialGuard<'a> {
            peer_mu: &'a RwLock<PeerTable>,
            swarm_shared: Arc<SwarmShared>,
            peer_id: PeerId,
            key: String,
        }
        impl Drop for DialGuard<'_> {
            fn drop(&mut self) {
                self.peer_mu.write().dialing.remove(&self.key);
                self.swarm_shared
                    .unprotect(self.peer_id, ZENON_DIALING_PROTECT_TAG);
            }
        }
        let _dial_guard = DialGuard {
            peer_mu: &self.peer_mu,
            swarm_shared: Arc::clone(&handles.swarm_shared),
            peer_id: info.id,
            key: peer_key.clone(),
        };

        handles.swarm_shared.connect(&info).await?;
        let rw = handles.swarm_shared.open_zenon_stream(info.id).await?;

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
            handles.swarm_shared.close_peer_nonblocking(info.id);
            return Err(P2pError::other("no matching protocols"));
        }

        #[cfg(test)]
        {
            let hook = self.test_dial_adopt_hook.read().clone();
            if let Some(hook) = hook {
                hook().await;
            }
        }

        let peer = Libp2pPeer::from_stream(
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
                handles.swarm_shared.close_peer_nonblocking(info.id);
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
                .swarm_shared
                .protect(info.id, ZENON_PEER_PROTECT_TAG);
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

    fn record_peer_connected(&self, pid: &PeerId, origin: Option<&Multiaddr>, extra: &[Multiaddr]) {
        let Some(pdb) = self.peerdb.load().as_ref().clone() else {
            return;
        };
        let mut addrs = self
            .handles
            .read()
            .as_ref()
            .map(|h| h.swarm_shared.peer_addrs(pid))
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
            if self_pid == Some(info.id) {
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
            if let Ok(pid) = peer_id.parse::<PeerId>() {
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

        let candidates = handles.swarm_shared.list_kad_peers().await;
        let self_pid = handles.swarm_shared.local_peer_id;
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
                addrs = handles.swarm_shared.peer_addrs(&pid);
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
        let shared = Arc::clone(&handles.swarm_shared);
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
        mut delpeer_rx: mpsc::UnboundedReceiver<Arc<Libp2pPeer>>,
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
                            h.swarm_shared.unprotect(pid, ZENON_PEER_PROTECT_TAG);
                        }
                    }
                }
            }
        }
    }

    async fn run_peer(&self, peer: Arc<Libp2pPeer>) {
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
                    h.swarm_shared.unprotect(pid, ZENON_PEER_PROTECT_TAG);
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

impl Server for Arc<Libp2pServer> {
    fn start(&self) -> BoxFuture<'_, Result<(), P2pError>> {
        Box::pin(async move { self.start_server().await })
    }

    fn stop(&self) -> BoxFuture<'_, ()> {
        Box::pin(async move { self.stop_server().await })
    }

    fn peers(&self) -> Vec<Arc<dyn Peer>> {
        Libp2pServer::peers(self)
    }

    fn peer_count(&self) -> usize {
        Libp2pServer::peer_count(self)
    }

    fn add_peer(&self, node: Node) {
        self.add_peer_arc(node);
    }

    fn self_node(&self) -> Node {
        Libp2pServer::self_node(self)
    }
}

/// Owned handle wrapping `Arc<Libp2pServer>` implementing [`Server`] (including `start` & `add_peer`).
#[derive(Clone)]
pub struct Libp2pServerHandle(pub Arc<Libp2pServer>);

impl Libp2pServerHandle {
    pub fn new(cfg: Libp2pServerConfig) -> Self {
        Self(Libp2pServer::new(cfg))
    }

    pub fn inner(&self) -> &Arc<Libp2pServer> {
        &self.0
    }
}

impl Server for Libp2pServerHandle {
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
    conns: HashMap<PeerId, ConnMeta>,
    protected: HashMap<PeerId, HashSet<&'static str>>,
    trimming: HashSet<PeerId>,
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

    fn on_connected(&mut self, peer_id: PeerId, direction: ConnDirection, now: Instant) {
        self.trimming.remove(&peer_id);
        self.conns.entry(peer_id).or_insert(ConnMeta {
            connected_at: now,
            value: 0,
            open_streams: 0,
            direction,
        });
    }

    fn on_closed(&mut self, peer_id: &PeerId) {
        self.conns.remove(peer_id);
        self.trimming.remove(peer_id);
    }

    fn protect(&mut self, peer_id: PeerId, tag: &'static str) {
        self.protected.entry(peer_id).or_default().insert(tag);
    }

    fn unprotect(&mut self, peer_id: &PeerId, tag: &'static str) {
        if let Some(tags) = self.protected.get_mut(peer_id) {
            tags.remove(tag);
            if tags.is_empty() {
                self.protected.remove(peer_id);
            }
        }
    }

    #[cfg(test)]
    fn set_meta(&mut self, peer_id: &PeerId, value: i32, open_streams: usize) {
        if let Some(meta) = self.conns.get_mut(peer_id) {
            meta.value = value;
            meta.open_streams = open_streams;
        }
    }

    fn select_conns_to_close(
        &mut self,
        now: Instant,
        is_extra_protected: impl Fn(&PeerId) -> bool,
    ) -> Vec<PeerId> {
        let live_count = self.conns.len().saturating_sub(self.trimming.len());
        if live_count < self.high {
            return Vec::new();
        }
        let mut candidates: Vec<(i32, usize, ConnDirection, Instant, PeerId)> = self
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
                    *pid,
                )
            })
            .collect();
        if candidates.len() <= self.low {
            return Vec::new();
        }
        let to_close = candidates.len() - self.low;
        candidates.sort_by_key(|&(val, streams, dir, ts, pid)| (val, streams, dir, ts, pid));
        let victims: Vec<PeerId> = candidates
            .into_iter()
            .take(to_close)
            .map(|(_, _, _, _, pid)| pid)
            .collect();
        for &pid in &victims {
            self.trimming.insert(pid);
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
// Swarm event loop driver
// ---------------------------------------------------------------------------

#[allow(clippy::too_many_arguments)]
async fn run_swarm_driver(
    mut swarm: libp2p::Swarm<ZenonBehaviour>,
    shared: Arc<SwarmShared>,
    peer_mu: Arc<RwLock<PeerTable>>,
    mut cmd_rx: mpsc::UnboundedReceiver<SwarmCmd>,
    conn_mgr_low: usize,
    conn_mgr_high: usize,
    conn_mgr_grace: Duration,
    conn_mgr_trim_period: Duration,
    #[cfg(test)] close_decision_hook: Arc<RwLock<Option<CloseDecisionHook>>>,
) {
    let mut pending_dials: HashMap<PeerId, Vec<oneshot::Sender<Result<(), P2pError>>>> =
        HashMap::new();
    let mut pending_kad_queries: HashMap<kad::QueryId, oneshot::Sender<Result<(), P2pError>>> =
        HashMap::new();
    let mut conn_mgr = BasicConnMgr::new(conn_mgr_low, conn_mgr_high, conn_mgr_grace);
    let mut obs_tracker = ObservedAddrTracker::new(OBSERVED_ADDR_TTL);
    let mut upnp_external_addrs: HashSet<Multiaddr> = HashSet::new();

    let trim_period = conn_mgr_trim_period.max(Duration::from_millis(10));
    let mut trim_tick = tokio::time::interval(trim_period);
    trim_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

    let trim_connections = |swarm: &mut libp2p::Swarm<ZenonBehaviour>,
                            conn_mgr: &mut BasicConnMgr| {
        let now = Instant::now();
        let pt = peer_mu.read();
        let victims = conn_mgr.select_conns_to_close(now, |pid| {
            let key = pid.to_string();
            pt.peer_map.contains_key(&key) || pt.dialing.contains(&key)
        });
        drop(pt);
        for pid in victims {
            zdebug!(target: targets::P2P, peer = %pid, "connmgr trimming unprotected connection");
            let _ = swarm.disconnect_peer_id(pid);
        }
    };

    loop {
        tokio::select! {
            biased;
            cmd = cmd_rx.recv() => {
                match cmd {
                    // Swarm/DHT closes strictly on Shutdown (sent AFTER discovery_wg drains).
                    None | Some(SwarmCmd::Shutdown) => break,
                    Some(SwarmCmd::Dial { peer_id, addrs, reply }) => {
                        if swarm.is_connected(&peer_id) {
                            let _ = reply.send(Ok(()));
                            continue;
                        }
                        let opts = DialOpts::peer_id(peer_id)
                            .addresses(addrs)
                            .condition(PeerCondition::DisconnectedAndNotDialing)
                            .build();
                        match swarm.dial(opts) {
                            Ok(()) => {
                                pending_dials.entry(peer_id).or_default().push(reply);
                            }
                            Err(err) => {
                                // If already dialing, attach waiter so it resolves when dial completes.
                                if matches!(err, libp2p::swarm::DialError::DialPeerConditionFalse(_)) {
                                    if swarm.is_connected(&peer_id) {
                                        let _ = reply.send(Ok(()));
                                    } else {
                                        pending_dials.entry(peer_id).or_default().push(reply);
                                    }
                                } else {
                                    let _ = reply.send(Err(P2pError::other(format!("dial: {err}"))));
                                }
                            }
                        }
                    }
                    Some(SwarmCmd::ClosePeer(peer_id)) => {
                        let _ = swarm.disconnect_peer_id(peer_id);
                    }
                    Some(SwarmCmd::ClosePeerIfUnadopted(peer_id)) => {
                        // Re-check adoption/dial state under `peer_mu` synchronously across
                        // `swarm.disconnect_peer_id` (zero `.await` under lock) to prevent
                        // closing a concurrently-adopted or concurrently-dialed peer.
                        let key = peer_id.to_string();
                        let pt = peer_mu.read();
                        let should_close = !pt.peer_map.contains_key(&key)
                            && !pt.dialing.contains(&key);
                        #[cfg(test)]
                        if let Some(hook) = close_decision_hook.read().clone() {
                            hook(should_close);
                        }
                        if should_close {
                            let _ = swarm.disconnect_peer_id(peer_id);
                        }
                    }
                    Some(SwarmCmd::Protect { peer_id, tag }) => {
                        conn_mgr.protect(peer_id, tag);
                    }
                    Some(SwarmCmd::Unprotect { peer_id, tag }) => {
                        conn_mgr.unprotect(&peer_id, tag);
                        trim_connections(&mut swarm, &mut conn_mgr);
                    }
                    Some(SwarmCmd::ListKadPeers { reply }) => {
                        let mut out = Vec::new();
                        if let Some(kad) = swarm.behaviour_mut().kad.as_mut() {
                            for bucket in kad.kbuckets() {
                                for entry in bucket.iter() {
                                    let pid = *entry.node.key.preimage();
                                    let addrs: Vec<Multiaddr> = entry.node.value.iter().cloned().collect();
                                    out.push((pid, addrs));
                                }
                            }
                        }
                        let _ = reply.send(out);
                    }
                    Some(SwarmCmd::RefreshKad { reply }) => {
                        if let Some(kad) = swarm.behaviour_mut().kad.as_mut() {
                            let qid = kad.get_closest_peers(PeerId::random());
                            pending_kad_queries.insert(qid, reply);
                        } else {
                            let _ = reply.send(Ok(()));
                        }
                    }
                    #[cfg(test)]
                    Some(SwarmCmd::IsConnected { peer_id, reply }) => {
                        let _ = reply.send(swarm.is_connected(&peer_id));
                    }
                    #[cfg(test)]
                    Some(SwarmCmd::AddKadAddress { peer_id, addrs, reply }) => {
                        if let Some(kad) = swarm.behaviour_mut().kad.as_mut() {
                            for addr in &addrs {
                                kad.add_address(&peer_id, addr.clone());
                            }
                        }
                        shared.identified_addrs.write().insert(peer_id, addrs);
                        let _ = reply.send(());
                    }
                }
            }
            ev = swarm.next() => {
                let Some(ev) = ev else {
                    break;
                };
                match ev {
                    SwarmEvent::NewListenAddr { address, .. } => {
                        let mut g = shared.listen_addrs.write();
                        if !g.contains(&address) {
                            g.push(address);
                        }
                    }
                    SwarmEvent::NewExternalAddrCandidate { address } => {
                        // Do NOT confirm on a single candidate event; confirmation requires
                        // >= 4 distinct remote Identify observers via `obs_tracker`.
                        zdebug!(target: targets::P2P, address = %address, "external addr candidate observed (awaiting quorum)");
                    }
                    SwarmEvent::ConnectionEstablished { peer_id, endpoint, .. } => {
                        // Strip trailing `/p2p/<peer_id>` from outbound dial multiaddrs so
                        // `peer_origins` stores canonical transport multiaddrs matching Go.
                        let mut remote = endpoint.get_remote_address().clone();
                        if matches!(remote.iter().last(), Some(MaProtocol::P2p(_))) {
                            remote.pop();
                        }
                        shared.peer_origins.write().insert(peer_id, remote);
                        let dir = match &endpoint {
                            libp2p::core::ConnectedPoint::Listener { local_addr, .. } => {
                                shared.peer_local_addrs.write().insert(peer_id, local_addr.clone());
                                ConnDirection::Inbound
                            }
                            libp2p::core::ConnectedPoint::Dialer { .. } => ConnDirection::Outbound,
                        };
                        conn_mgr.on_connected(peer_id, dir, Instant::now());
                        if let Some(waiters) = pending_dials.remove(&peer_id) {
                            for tx in waiters {
                                let _ = tx.send(Ok(()));
                            }
                        }
                        trim_connections(&mut swarm, &mut conn_mgr);
                    }
                    SwarmEvent::OutgoingConnectionError { peer_id: Some(peer_id), error, .. } => {
                        if let Some(waiters) = pending_dials.remove(&peer_id) {
                            let msg = format!("connect: {error}");
                            for tx in waiters {
                                let _ = tx.send(Err(P2pError::other(msg.clone())));
                            }
                        }
                    }
                    SwarmEvent::ConnectionClosed { peer_id, num_established: 0, .. } => {
                        shared.peer_origins.write().remove(&peer_id);
                        shared.peer_local_addrs.write().remove(&peer_id);
                        shared.identified_addrs.write().remove(&peer_id);
                        conn_mgr.on_closed(&peer_id);
                    }
                    SwarmEvent::Behaviour(ZenonBehaviourEvent::Identify(
                        identify::Event::Received { peer_id, info, .. }
                    )) => {
                        shared.identified_addrs.write().insert(peer_id, info.listen_addrs.clone());
                        if let Some(observer_group) = shared
                            .remote_origin(&peer_id)
                            .and_then(|remote| observer_group_from_multiaddr(&remote))
                        {
                            let (added, removed) = obs_tracker.record_observation(
                                observer_group,
                                info.observed_addr,
                                Instant::now(),
                            );
                            for addr in added {
                                swarm.add_external_address(addr);
                            }
                            for addr in removed {
                                if !upnp_external_addrs.contains(&addr) {
                                    swarm.remove_external_address(&addr);
                                }
                            }
                        }
                        // Gate `/znn/kad/1.0.0` routing-table insertion strictly on peers
                        // advertising `KAD_PROTO_ID` (maintaining `/znn` DHT isolation).
                        let supports_kad = info
                            .protocols
                            .iter()
                            .any(|p| p == &StreamProtocol::new(KAD_PROTO_ID));
                        if supports_kad {
                            if let Some(kad) = swarm.behaviour_mut().kad.as_mut() {
                                for addr in info.listen_addrs {
                                    kad.add_address(&peer_id, addr);
                                }
                            }
                        }
                    }
                    SwarmEvent::Behaviour(ZenonBehaviourEvent::Upnp(ev)) => {
                        match ev {
                            upnp::Event::NewExternalAddr(addr) => {
                                upnp_external_addrs.insert(addr);
                            }
                            upnp::Event::ExpiredExternalAddr(addr) => {
                                upnp_external_addrs.remove(&addr);
                            }
                            _ => {}
                        }
                    }
                    SwarmEvent::Behaviour(ZenonBehaviourEvent::Kad(
                        kad::Event::OutboundQueryProgressed { id, result, step, .. }
                    )) => {
                        if let kad::QueryResult::GetClosestPeers(Ok(ok)) = result {
                            for pi in ok.peers {
                                if !pi.addrs.is_empty() {
                                    shared
                                        .identified_addrs
                                        .write()
                                        .entry(pi.peer_id)
                                        .or_insert_with(|| pi.addrs.clone());
                                    if let Some(kad) = swarm.behaviour_mut().kad.as_mut() {
                                        for addr in pi.addrs {
                                            kad.add_address(&pi.peer_id, addr);
                                        }
                                    }
                                }
                            }
                        }
                        if step.last {
                            if let Some(tx) = pending_kad_queries.remove(&id) {
                                let _ = tx.send(Ok(()));
                            }
                        }
                    }
                    _ => {}
                }
            }
            _ = trim_tick.tick() => {
                trim_connections(&mut swarm, &mut conn_mgr);
                let (added, removed) = obs_tracker.gc(Instant::now());
                for addr in added {
                    swarm.add_external_address(addr);
                }
                for addr in removed {
                    if !upnp_external_addrs.contains(&addr) {
                        swarm.remove_external_address(&addr);
                    }
                }
            }
        }
    }

    for (_, waiters) in pending_dials.drain() {
        for tx in waiters {
            let _ = tx.send(Err(P2pError::ServerStopped));
        }
    }
    for (_, tx) in pending_kad_queries.drain() {
        let _ = tx.send(Err(P2pError::ServerStopped));
    }
}

// ---------------------------------------------------------------------------
// Multiaddr & IP helpers
// ---------------------------------------------------------------------------

/// Converts `"host:port"` to a TCP multiaddr; rejects DNS hostnames (`parseListenAddr`).
pub fn parse_listen_addr(addr: &str) -> Result<Multiaddr, P2pError> {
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
        return format!("/ip4/0.0.0.0/tcp/{port}")
            .parse()
            .map_err(|e| P2pError::other(format!("multiaddr error: {e}")));
    }
    let ip: IpAddr = host
        .parse()
        .map_err(|_| P2pError::other(format!("invalid IP: {host}")))?;
    let maddr_str = match ip {
        IpAddr::V4(v4) => format!("/ip4/{v4}/tcp/{port}"),
        IpAddr::V6(v6) => format!("/ip6/{v6}/tcp/{port}"),
    };
    maddr_str
        .parse()
        .map_err(|e| P2pError::other(format!("multiaddr error: {e}")))
}

/// Converts a [`Node`] to an [`AddrInfo`] (`nodeToMultiaddr`).
pub fn node_to_addr_info(node: &Node) -> Result<AddrInfo, P2pError> {
    let pid = peer_id_from_node_id(node.id)?;
    let addr_str = match node.ip {
        IpAddr::V4(v4) => format!("/ip4/{v4}/tcp/{}", node.tcp),
        IpAddr::V6(v6) => format!("/ip6/{v6}/tcp/{}", node.tcp),
    };
    let maddr: Multiaddr = addr_str
        .parse()
        .map_err(|e| P2pError::other(format!("multiaddr error: {e}")))?;
    Ok(AddrInfo {
        id: pid,
        addrs: vec![maddr],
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
pub fn derive_peer_id(key: &SigningKey) -> Result<PeerId, P2pError> {
    peer_id_from_ecdsa(key)
}

#[cfg(test)]
mod tests {
    use zenon_common::fs_lock::ScratchDir;

    use super::*;
    use crate::config::generate_key;
    use crate::message::{expect_msg, send, MsgReader};

    async fn wait_for_peers(srv: &Libp2pServer, min_peers: usize, timeout: Duration) {
        let deadline = tokio::time::Instant::now() + timeout;
        while srv.peer_count() < min_peers {
            assert!(
                tokio::time::Instant::now() < deadline,
                "timed out waiting for {min_peers} peers (have {})",
                srv.peer_count()
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    #[test]
    fn inbound_reservation_and_origin_bounds_math() {
        let key = generate_key();
        let srv = Libp2pServer::new(Libp2pServerConfig {
            private_key: Some(key),
            max_peers: 60,
            min_connected_peers: 16,
            ..Default::default()
        });
        assert_eq!(srv.reserved_outbound(), 16);
        assert_eq!(srv.max_inbound_peers(), 44);
        assert_eq!(srv.max_inbound_per_origin(), 11);

        // Capped at MaxPeers / 2 when MinConnectedPeers > MaxPeers / 2
        let srv_small = Libp2pServer::new(Libp2pServerConfig {
            private_key: Some(generate_key()),
            max_peers: 6,
            min_connected_peers: 10,
            ..Default::default()
        });
        assert_eq!(srv_small.reserved_outbound(), 3);
        assert_eq!(srv_small.max_inbound_peers(), 3);
        assert_eq!(srv_small.max_inbound_per_origin(), 2);

        // NoDial reserves 0 outbound slots
        let srv_nodial = Libp2pServer::new(Libp2pServerConfig {
            private_key: Some(generate_key()),
            max_peers: 10,
            min_connected_peers: 4,
            no_dial: true,
            ..Default::default()
        });
        assert_eq!(srv_nodial.reserved_outbound(), 0);
        assert_eq!(srv_nodial.max_inbound_peers(), 10);

        // Exempt local/private/link-local/ip6zone origins return ""
        let rand_pid = peer_id_from_ecdsa(&generate_key()).unwrap();
        for exempt in [
            "/ip4/127.0.0.1/tcp/35995",
            "/ip4/10.0.0.5/tcp/35995",
            "/ip4/192.168.1.2/tcp/35995",
            "/ip4/169.254.1.1/tcp/35995",
            "/ip6/::1/tcp/35995",
            "/ip6/fe80::1/tcp/35995",
            "/ip6zone/en0/ip6/fe80::1/tcp/35995",
        ] {
            let ma: Multiaddr = exempt.parse().unwrap();
            assert_eq!(
                srv.inbound_origin_group(&rand_pid, Some(&ma)),
                "",
                "ma={exempt}"
            );
        }
        let public_ma: Multiaddr = "/ip4/203.0.113.5/tcp/35995".parse().unwrap();
        assert_eq!(
            srv.inbound_origin_group(&rand_pid, Some(&public_ma)),
            "4:203.0"
        );
    }

    #[tokio::test]
    async fn start_rejects_zero_max_peers_and_cleans_up_on_hook_failure() {
        let srv_zero = Libp2pServer::new(Libp2pServerConfig {
            private_key: Some(generate_key()),
            max_peers: 0,
            listen_addr: "127.0.0.1:0".into(),
            ..Default::default()
        });
        assert!(srv_zero.start_server().await.is_err());

        let dir = ScratchDir::new("libp2p-test").unwrap();
        let pdb_path = dir.path().join("peerdb");
        let srv = Libp2pServer::new(Libp2pServerConfig {
            private_key: Some(generate_key()),
            max_peers: 4,
            listen_addr: "127.0.0.1:0".into(),
            peerstore_dir: pdb_path.to_string_lossy().into_owned(),
            no_dial: true,
            ..Default::default()
        });
        *srv.test_start_hook.write() = Some(Arc::new(|| Err(P2pError::other("injected failure"))));
        assert!(srv.start_server().await.is_err());
        assert!(!srv.is_running());
        assert!(srv.peerdb().is_none());

        // PeerDB lock must have been released so opening again succeeds.
        *srv.test_start_hook.write() = None;
        srv.start_server().await.unwrap();
        srv.stop_server().await;
    }

    /// Live two-node loopback `/znn/eth/1` handshake, subprotocol message roundtrip,
    /// and warm-bootstrap persistence across restart (`TestWarmBootstrapAcrossRestart`).
    #[tokio::test]
    async fn live_loopback_handshake_subprotocol_and_warm_bootstrap() {
        let key_a = generate_key();
        let key_b = generate_key();
        let dir_a = ScratchDir::new("libp2p-test").unwrap();
        let dir_b = ScratchDir::new("libp2p-test").unwrap();

        let (got_tx, got_rx) = oneshot::channel::<String>();
        let got_tx = Arc::new(SyncMutex::new(Some(got_tx)));

        let proto_b = Protocol {
            name: "eth".into(),
            version: 61,
            length: 9,
            run: Arc::new(move |_peer, rw| {
                let tx = Arc::clone(&got_tx);
                Box::pin(async move {
                    let mut msg = rw.read_msg().await?;
                    assert_eq!(msg.code, 0);
                    let text: String = msg.decode()?;
                    if let Some(ch) = tx.lock().take() {
                        let _ = ch.send(text);
                    }
                    send(&*rw, 1, &"pong-from-b".to_string()).await?;
                    // Wait until peer closes
                    if let Some(closed) = rw.closed() {
                        closed.cancelled().await;
                    }
                    Ok(())
                })
            }),
        };

        let (reply_tx, reply_rx) = oneshot::channel::<String>();
        let reply_tx = Arc::new(SyncMutex::new(Some(reply_tx)));
        let proto_a = Protocol {
            name: "eth".into(),
            version: 61,
            length: 9,
            run: Arc::new(move |_peer, rw| {
                let tx = Arc::clone(&reply_tx);
                Box::pin(async move {
                    send(&*rw, 0, &"hello-from-a".to_string()).await?;
                    expect_msg(&*rw, 1, Some(&"pong-from-b".to_string())).await?;
                    if let Some(ch) = tx.lock().take() {
                        let _ = ch.send("ok".into());
                    }
                    if let Some(closed) = rw.closed() {
                        closed.cancelled().await;
                    }
                    Ok(())
                })
            }),
        };

        // Start Node B (listener)
        let srv_b = Libp2pServer::new(Libp2pServerConfig {
            private_key: Some(key_b.clone()),
            name: "node-b".into(),
            max_peers: 8,
            min_connected_peers: 1,
            no_dial: true,
            listen_addr: "127.0.0.1:0".into(),
            peerstore_dir: dir_b.path().join("peerdb").to_string_lossy().into_owned(),
            protocols: vec![proto_b],
            ..Default::default()
        });
        srv_b.start_server().await.unwrap();
        let pid_b = srv_b.local_peer_id().unwrap();
        let addr_b = srv_b.listen_multiaddrs()[0].clone();

        // Start Node A bootstrapping to B
        let srv_a = Libp2pServer::new(Libp2pServerConfig {
            private_key: Some(key_a.clone()),
            name: "node-a".into(),
            max_peers: 8,
            min_connected_peers: 1,
            listen_addr: "127.0.0.1:0".into(),
            peerstore_dir: dir_a.path().join("peerdb").to_string_lossy().into_owned(),
            bootstrap_peers: vec![AddrInfo {
                id: pid_b,
                addrs: vec![addr_b.clone()],
            }],
            protocols: vec![proto_a],
            ..Default::default()
        });
        srv_a.start_server().await.unwrap();

        wait_for_peers(&srv_a, 1, Duration::from_secs(10)).await;
        wait_for_peers(&srv_b, 1, Duration::from_secs(10)).await;

        assert_eq!(
            tokio::time::timeout(Duration::from_secs(5), got_rx)
                .await
                .unwrap()
                .unwrap(),
            "hello-from-a"
        );
        assert_eq!(
            tokio::time::timeout(Duration::from_secs(5), reply_rx)
                .await
                .unwrap()
                .unwrap(),
            "ok"
        );

        // Verify PeerDb recorded observed origin 127.0.0.1
        let rec_b = srv_a.peerdb().unwrap().record(&pid_b).unwrap();
        assert_eq!(rec_b.origin, "127.0.0.1");

        srv_a.stop_server().await;
        // Wait for B to notice disconnect before restarting A.
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        while srv_b.peer_count() > 0 && tokio::time::Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }

        // Restart Node A with EMPTY bootstrap list -> must rejoin B purely from PeerDb!
        let proto_a2 = Protocol {
            name: "eth".into(),
            version: 61,
            length: 9,
            run: Arc::new(|_peer, rw| {
                Box::pin(async move {
                    if let Some(closed) = rw.closed() {
                        closed.cancelled().await;
                    }
                    Ok(())
                })
            }),
        };
        let srv_a2 = Libp2pServer::new(Libp2pServerConfig {
            private_key: Some(key_a),
            name: "node-a".into(),
            max_peers: 8,
            min_connected_peers: 1,
            listen_addr: "127.0.0.1:0".into(),
            peerstore_dir: dir_a.path().join("peerdb").to_string_lossy().into_owned(),
            bootstrap_peers: vec![],
            protocols: vec![proto_a2],
            ..Default::default()
        });
        srv_a2.start_server().await.unwrap();
        wait_for_peers(&srv_a2, 1, Duration::from_secs(10)).await;
        wait_for_peers(&srv_b, 1, Duration::from_secs(10)).await;

        srv_a2.stop_server().await;
        srv_b.stop_server().await;
    }

    async fn wait_for_peer_gone(srv: &Libp2pServer, pid: PeerId, timeout: Duration) {
        let key = pid.to_string();
        let deadline = tokio::time::Instant::now() + timeout;
        while srv.peer_mu.read().peer_map.contains_key(&key) {
            assert!(
                tokio::time::Instant::now() < deadline,
                "timed out waiting for peer {pid} to disappear"
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    async fn dial_until_connected(srv: &Arc<Libp2pServer>, target: AddrInfo, timeout: Duration) {
        let key = target.id.to_string();
        let deadline = tokio::time::Instant::now() + timeout;
        loop {
            if srv.peer_mu.read().peer_map.contains_key(&key) {
                return;
            }
            let _ = srv.dial_peer(target.clone()).await;
            if srv.peer_mu.read().peer_map.contains_key(&key) {
                return;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "timed out dialing {}",
                target.id
            );
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    async fn open_raw_zenon_stream(
        from: &Libp2pServer,
        target: PeerId,
    ) -> Result<Arc<StreamRw>, P2pError> {
        let handles = from.handles.read().clone().ok_or(P2pError::ServerStopped)?;
        handles.swarm_shared.open_zenon_stream(target).await
    }

    async fn server_is_connected(srv: &Libp2pServer, peer_id: PeerId) -> bool {
        let Some(handles) = srv.handles.read().clone() else {
            return false;
        };
        handles.swarm_shared.is_connected(peer_id).await
    }

    /// Port of Go `TestStopWaitsForInFlightDHTRefreshBeforeClosingDHT` (`p2p/libp2p/server_test.go`).
    /// Also directly verifies `OWNERSHIP.tsv:38`: Swarm/DHT remains alive until `discovery_wg` drains.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn stop_waits_for_in_flight_dht_refresh_before_closing_dht() {
        let srv = Libp2pServer::new(Libp2pServerConfig {
            private_key: Some(generate_key()),
            name: "refresh-stop-test".into(),
            max_peers: 8,
            discovery: true,
            no_dial: true,
            listen_addr: "127.0.0.1:0".into(),
            ..Default::default()
        });

        let in_refresh = Arc::new(tokio::sync::Notify::new());
        let release = CancellationToken::new();
        let in_ref_c = Arc::clone(&in_refresh);
        let rel_c = release.clone();
        *srv.test_refresh_hook.write() = Some(Arc::new(move || {
            let in_ref_c = Arc::clone(&in_ref_c);
            let rel_c = rel_c.clone();
            Box::pin(async move {
                in_ref_c.notify_one();
                rel_c.cancelled().await;
            })
        }));

        let in_ref_fut = in_refresh.notified();
        tokio::pin!(in_ref_fut);
        in_ref_fut.as_mut().enable();

        srv.start_server().await.unwrap();
        let handles = srv.handles.read().clone().unwrap();
        srv.trigger_dht_refresh(&handles);

        tokio::time::timeout(Duration::from_secs(5), in_ref_fut)
            .await
            .expect("refresh task never entered hook");

        let srv_stop = Arc::clone(&srv);
        let stop_task = tokio::spawn(async move {
            srv_stop.stop_server().await;
        });

        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(
            !stop_task.is_finished(),
            "stop_server returned while DHT refresh was still in-flight"
        );

        // Swarm/DHT MUST still be alive while discovery_wg is draining (OWNERSHIP.tsv:38)!
        let _ = tokio::time::timeout(
            Duration::from_secs(2),
            handles.swarm_shared.list_kad_peers(),
        )
        .await
        .expect("Swarm/DHT closed prematurely before discovery_wg drained");

        release.cancel();
        tokio::time::timeout(Duration::from_secs(5), stop_task)
            .await
            .expect("stop_server did not return after refresh released")
            .unwrap();
    }

    /// Port of Go `TestStopRejectsInFlightDialAdoption` (`p2p/libp2p/server_test.go`).
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn stop_rejects_in_flight_dial_adoption() {
        let key_a = generate_key();
        let key_b = generate_key();

        let srv_a = Libp2pServer::new(Libp2pServerConfig {
            private_key: Some(key_a),
            name: "adopt-target".into(),
            max_peers: 8,
            no_dial: true,
            listen_addr: "127.0.0.1:0".into(),
            ..Default::default()
        });
        srv_a.start_server().await.unwrap();
        let info_a = AddrInfo {
            id: srv_a.local_peer_id().unwrap(),
            addrs: srv_a.listen_multiaddrs(),
        };

        let srv_b = Libp2pServer::new(Libp2pServerConfig {
            private_key: Some(key_b),
            name: "adopt-dialer".into(),
            max_peers: 8,
            no_dial: true,
            listen_addr: "127.0.0.1:0".into(),
            ..Default::default()
        });

        let in_adopt = Arc::new(tokio::sync::Notify::new());
        let release = CancellationToken::new();
        let in_adopt_c = Arc::clone(&in_adopt);
        let rel_c = release.clone();
        *srv_b.test_dial_adopt_hook.write() = Some(Arc::new(move || {
            let in_adopt_c = Arc::clone(&in_adopt_c);
            let rel_c = rel_c.clone();
            Box::pin(async move {
                in_adopt_c.notify_one();
                rel_c.cancelled().await;
            })
        }));

        let in_adopt_fut = in_adopt.notified();
        tokio::pin!(in_adopt_fut);
        in_adopt_fut.as_mut().enable();

        srv_b.start_server().await.unwrap();

        let srv_b_dial = Arc::clone(&srv_b);
        let dial_task = tokio::spawn(async move { srv_b_dial.dial_peer(info_a).await });

        tokio::time::timeout(Duration::from_secs(5), in_adopt_fut)
            .await
            .expect("dial did not reach adoption hook");

        // Stop must return promptly without blocking on the unadopted dial task.
        tokio::time::timeout(Duration::from_secs(5), srv_b.stop_server())
            .await
            .expect("stop_server blocked on unadopted dial");

        release.cancel();
        let dial_err = tokio::time::timeout(Duration::from_secs(5), dial_task)
            .await
            .expect("dial task did not return after release")
            .unwrap()
            .expect_err("dial must fail with ServerStopped");
        assert!(
            matches!(dial_err, P2pError::ServerStopped),
            "expected ServerStopped, got {dial_err:?}"
        );
        assert_eq!(srv_b.peer_count(), 0);
        srv_a.stop_server().await;
    }

    /// Port of Go `TestPendingHandshakeCapPerPeer` (`p2p/libp2p/server_test.go`).
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn pending_handshake_cap_per_peer() {
        let srv_a = Libp2pServer::new(Libp2pServerConfig {
            private_key: Some(generate_key()),
            name: "pending-cap-target".into(),
            max_peers: 8,
            max_pending_peers: 2,
            no_dial: true,
            listen_addr: "127.0.0.1:0".into(),
            ..Default::default()
        });
        srv_a.start_server().await.unwrap();
        let pid_a = srv_a.local_peer_id().unwrap();
        let info_a = AddrInfo {
            id: pid_a,
            addrs: srv_a.listen_multiaddrs(),
        };

        // Raw attacker libp2p host opens 5 stalled `/znn/eth/1` streams (> max_pending_peers=2).
        let attacker_kp = ecdsa_to_libp2p_keypair(&generate_key()).unwrap();
        let mut attacker_swarm = SwarmBuilder::with_existing_identity(attacker_kp)
            .with_tokio()
            .with_tcp(
                tcp::Config::default().nodelay(true),
                noise::Config::new,
                yamux::Config::default,
            )
            .unwrap()
            .with_behaviour(|_| libp2p_stream::Behaviour::new())
            .unwrap()
            .with_swarm_config(|c| c.with_idle_connection_timeout(Duration::from_secs(30)))
            .build();
        let mut attacker_ctrl = attacker_swarm.behaviour().new_control();
        attacker_swarm
            .dial(
                DialOpts::peer_id(pid_a)
                    .addresses(info_a.addrs.clone())
                    .build(),
            )
            .unwrap();
        let (conn_tx, conn_rx) = oneshot::channel();
        let attacker_stop = CancellationToken::new();
        let attacker_stop_c = attacker_stop.clone();
        let attacker_task = tokio::spawn(async move {
            let mut conn_tx = Some(conn_tx);
            loop {
                tokio::select! {
                    biased;
                    _ = attacker_stop_c.cancelled() => break,
                    ev = attacker_swarm.next() => {
                        let Some(ev) = ev else { break };
                        if let SwarmEvent::ConnectionEstablished { peer_id, .. } = ev {
                            if peer_id == pid_a {
                                if let Some(tx) = conn_tx.take() {
                                    let _ = tx.send(());
                                }
                            }
                        }
                    }
                }
            }
        });
        tokio::time::timeout(Duration::from_secs(5), conn_rx)
            .await
            .expect("attacker connect timeout")
            .unwrap();

        let mut held_streams = Vec::new();
        for _ in 0..5 {
            let mut s = attacker_ctrl
                .open_stream(pid_a, StreamProtocol::new(PROTO_ID))
                .await
                .unwrap();
            use libp2p::futures::AsyncWriteExt as _;
            let _ = s.write_all(&[0u8]).await;
            let _ = s.flush().await;
            held_streams.push(s);
        }

        tokio::time::sleep(Duration::from_millis(250)).await;

        // Legitimate peer B must complete handshake well under HANDSHAKE_TIMEOUT (5s).
        let srv_b = Libp2pServer::new(Libp2pServerConfig {
            private_key: Some(generate_key()),
            name: "pending-cap-legit".into(),
            max_peers: 8,
            no_dial: true,
            listen_addr: "127.0.0.1:0".into(),
            ..Default::default()
        });
        srv_b.start_server().await.unwrap();

        dial_until_connected(&srv_b, info_a, Duration::from_secs(2)).await;
        wait_for_peers(&srv_a, 1, Duration::from_secs(2)).await;

        drop(held_streams);
        attacker_stop.cancel();
        let _ = attacker_task.await;
        srv_b.stop_server().await;
        srv_a.stop_server().await;
    }

    /// Port of Go `TestAdoptedPeerSurvivesFailedSecondHandshake` (`p2p/libp2p/server_test.go`).
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn adopted_peer_survives_failed_second_handshake() {
        let srv_a = Libp2pServer::new(Libp2pServerConfig {
            private_key: Some(generate_key()),
            name: "second-hs-target".into(),
            max_peers: 8,
            no_dial: true,
            listen_addr: "127.0.0.1:0".into(),
            ..Default::default()
        });
        let srv_b = Libp2pServer::new(Libp2pServerConfig {
            private_key: Some(generate_key()),
            name: "second-hs-dialer".into(),
            max_peers: 8,
            no_dial: true,
            listen_addr: "127.0.0.1:0".into(),
            ..Default::default()
        });
        srv_a.start_server().await.unwrap();
        srv_b.start_server().await.unwrap();

        let pid_a = srv_a.local_peer_id().unwrap();
        let pid_b = srv_b.local_peer_id().unwrap();
        let info_a = AddrInfo {
            id: pid_a,
            addrs: srv_a.listen_multiaddrs(),
        };
        dial_until_connected(&srv_b, info_a, Duration::from_secs(10)).await;
        wait_for_peers(&srv_a, 1, Duration::from_secs(10)).await;

        // Open a second `/znn/eth/1` stream and send a non-handshake code (PING_MSG).
        let rw2 = open_raw_zenon_stream(&srv_b, pid_a).await.unwrap();
        crate::message::send_empty_list(&*rw2, crate::legacy::PING_MSG)
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_millis(300)).await;
        rw2.reset_and_drop().await;

        assert_eq!(srv_a.peer_count(), 1);
        assert!(srv_a
            .peer_mu
            .read()
            .peer_map
            .contains_key(&pid_b.to_string()));
        assert!(server_is_connected(&srv_a, pid_b).await);

        srv_b.stop_server().await;
        srv_a.stop_server().await;
    }

    /// Port of Go `TestDuplicateStreamAtCapacityIsResetNotClosed` (`p2p/libp2p/server_test.go`).
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn duplicate_stream_at_capacity_is_reset_not_closed() {
        let key_b = generate_key();
        let srv_a = Libp2pServer::new(Libp2pServerConfig {
            private_key: Some(generate_key()),
            name: "dup-target".into(),
            max_peers: 1,
            no_dial: true,
            listen_addr: "127.0.0.1:0".into(),
            ..Default::default()
        });
        let srv_b = Libp2pServer::new(Libp2pServerConfig {
            private_key: Some(key_b.clone()),
            name: "dup-dialer".into(),
            max_peers: 8,
            no_dial: true,
            listen_addr: "127.0.0.1:0".into(),
            ..Default::default()
        });
        srv_a.start_server().await.unwrap();
        srv_b.start_server().await.unwrap();

        let pid_a = srv_a.local_peer_id().unwrap();
        let pid_b = srv_b.local_peer_id().unwrap();
        let info_a = AddrInfo {
            id: pid_a,
            addrs: srv_a.listen_multiaddrs(),
        };
        dial_until_connected(&srv_b, info_a, Duration::from_secs(10)).await;
        wait_for_peers(&srv_a, 1, Duration::from_secs(10)).await;

        // Open a 2nd stream and send a valid handshake so duplicate is caught at peerMap check.
        let rw2 = open_raw_zenon_stream(&srv_b, pid_a).await.unwrap();
        let hs = Libp2pProtoHandshake {
            version: LIBP2P_BASE_PROTOCOL_VERSION,
            name: "dup-dialer".into(),
            caps: Vec::new(),
            listen_port: 0,
            id: pubkey_to_node_id(key_b.verifying_key()),
        };
        send(&*rw2, LIBP2P_HANDSHAKE_MSG, &hs).await.unwrap();

        // A resets the duplicate stream (either before or right after its handshake reply).
        let read_err = tokio::time::timeout(Duration::from_secs(5), async {
            if let Err(e) = rw2.read_msg().await {
                return e;
            }
            rw2.read_msg().await.expect_err("expected reset error")
        })
        .await
        .expect("timed out waiting for duplicate stream reset");
        let _ = read_err;
        rw2.reset_and_drop().await;

        assert_eq!(srv_a.peer_count(), 1);
        assert!(srv_a
            .peer_mu
            .read()
            .peer_map
            .contains_key(&pid_b.to_string()));
        assert!(server_is_connected(&srv_a, pid_b).await);

        srv_b.stop_server().await;
        srv_a.stop_server().await;
    }

    /// Port of Go `TestFailedHandshakeClosesUnadoptedPeerUnderLock` (`p2p/libp2p/server_test.go`).
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn failed_handshake_closes_unadopted_peer_under_lock() {
        let srv_a = Libp2pServer::new(Libp2pServerConfig {
            private_key: Some(generate_key()),
            name: "close-decision-target".into(),
            max_peers: 8,
            no_dial: true,
            listen_addr: "127.0.0.1:0".into(),
            ..Default::default()
        });
        let (dec_tx, mut dec_rx) = mpsc::unbounded_channel::<(bool, bool)>();
        let peer_mu_ref = Arc::clone(&srv_a.peer_mu);
        *srv_a.test_close_decision_hook.write() = Some(Arc::new(move |closed| {
            // peer_mu MUST be held across the decision & disconnect (so try_write fails).
            let lock_held = peer_mu_ref.try_write().is_none();
            let _ = dec_tx.send((closed, lock_held));
        }));

        let srv_b = Libp2pServer::new(Libp2pServerConfig {
            private_key: Some(generate_key()),
            name: "close-decision-attacker".into(),
            max_peers: 8,
            no_dial: true,
            listen_addr: "127.0.0.1:0".into(),
            ..Default::default()
        });
        srv_a.start_server().await.unwrap();
        srv_b.start_server().await.unwrap();

        let pid_a = srv_a.local_peer_id().unwrap();
        let pid_b = srv_b.local_peer_id().unwrap();
        let info_a = AddrInfo {
            id: pid_a,
            addrs: srv_a.listen_multiaddrs(),
        };
        let handles_b = srv_b.handles.read().clone().unwrap();
        handles_b.swarm_shared.connect(&info_a).await.unwrap();
        let rw = handles_b
            .swarm_shared
            .open_zenon_stream(pid_a)
            .await
            .unwrap();
        crate::message::send_empty_list(&*rw, crate::legacy::PING_MSG)
            .await
            .unwrap();

        let (closed, lock_held) = tokio::time::timeout(Duration::from_secs(5), dec_rx.recv())
            .await
            .expect("timed out waiting for close decision")
            .unwrap();
        assert!(closed, "close decision = false, want true");
        assert!(lock_held, "close decision made without peer_mu held");

        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        while server_is_connected(&srv_a, pid_b).await {
            assert!(
                tokio::time::Instant::now() < deadline,
                "unadopted peer B remained connected after failed handshake"
            );
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        rw.reset_and_drop().await;
        srv_b.stop_server().await;
        srv_a.stop_server().await;
    }

    /// Port of Go `TestFailedHandshakeSkipsCloseWhileDialInFlight` (`p2p/libp2p/server_test.go`).
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn failed_handshake_skips_close_while_dial_in_flight() {
        let srv_a = Libp2pServer::new(Libp2pServerConfig {
            private_key: Some(generate_key()),
            name: "dial-in-flight-target".into(),
            max_peers: 8,
            no_dial: true,
            listen_addr: "127.0.0.1:0".into(),
            ..Default::default()
        });
        let srv_b = Libp2pServer::new(Libp2pServerConfig {
            private_key: Some(generate_key()),
            name: "dial-in-flight-dialer".into(),
            max_peers: 8,
            no_dial: true,
            listen_addr: "127.0.0.1:0".into(),
            ..Default::default()
        });

        let in_adopt = Arc::new(tokio::sync::Notify::new());
        let release = CancellationToken::new();
        let in_adopt_c = Arc::clone(&in_adopt);
        let rel_c = release.clone();
        *srv_a.test_dial_adopt_hook.write() = Some(Arc::new(move || {
            let in_adopt_c = Arc::clone(&in_adopt_c);
            let rel_c = rel_c.clone();
            Box::pin(async move {
                in_adopt_c.notify_one();
                rel_c.cancelled().await;
            })
        }));

        let (dec_tx, mut dec_rx) = mpsc::unbounded_channel::<bool>();
        *srv_a.test_close_decision_hook.write() = Some(Arc::new(move |closed| {
            let _ = dec_tx.send(closed);
        }));

        let in_adopt_fut = in_adopt.notified();
        tokio::pin!(in_adopt_fut);
        in_adopt_fut.as_mut().enable();

        srv_b.start_server().await.unwrap();
        srv_a.start_server().await.unwrap();

        let pid_a = srv_a.local_peer_id().unwrap();
        let pid_b = srv_b.local_peer_id().unwrap();
        let info_b = AddrInfo {
            id: pid_b,
            addrs: srv_b.listen_multiaddrs(),
        };

        let srv_a_dial = Arc::clone(&srv_a);
        let dial_task = tokio::spawn(async move { srv_a_dial.dial_peer(info_b).await });

        tokio::time::timeout(Duration::from_secs(5), in_adopt_fut)
            .await
            .expect("dial did not reach adoption hook");

        // While A's dial to B is in flight, B opens an inbound stream and fails handshake.
        let rw = open_raw_zenon_stream(&srv_b, pid_a).await.unwrap();
        crate::message::send_empty_list(&*rw, crate::legacy::PING_MSG)
            .await
            .unwrap();

        let closed = tokio::time::timeout(Duration::from_secs(5), dec_rx.recv())
            .await
            .expect("timed out waiting for close decision")
            .unwrap();
        assert!(
            !closed,
            "close decision = true while dial in flight for same peer, want false"
        );

        release.cancel();
        tokio::time::timeout(Duration::from_secs(5), dial_task)
            .await
            .expect("dial task timed out")
            .unwrap()
            .expect("dial to B must adopt cleanly");
        assert_eq!(srv_a.peer_count(), 1);
        assert!(server_is_connected(&srv_a, pid_b).await);

        rw.reset_and_drop().await;
        srv_b.stop_server().await;
        srv_a.stop_server().await;
    }

    /// Ports Go `TestInboundCannotTakeReservedSlotOverLoopback`,
    /// `TestBootstrapRedialCountsOutboundOnly`, and `TestDHTDialCountsOutboundOnly`
    /// (`p2p/libp2p/server_inbound_test.go`).
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn inbound_reservation_bootstrap_redial_and_dht_dial_runtime() {
        // 1. TestInboundCannotTakeReservedSlotOverLoopback
        {
            let srv_a = Libp2pServer::new(Libp2pServerConfig {
                private_key: Some(generate_key()),
                name: "reservation-target".into(),
                max_peers: 2,
                min_connected_peers: 1,
                listen_addr: "127.0.0.1:0".into(),
                ..Default::default()
            });
            srv_a.start_server().await.unwrap();
            let pid_a = srv_a.local_peer_id().unwrap();
            let info_a = AddrInfo {
                id: pid_a,
                addrs: srv_a.listen_multiaddrs(),
            };

            let make_peer = |name: &str| {
                Libp2pServer::new(Libp2pServerConfig {
                    private_key: Some(generate_key()),
                    name: name.into(),
                    max_peers: 8,
                    no_dial: true,
                    listen_addr: "127.0.0.1:0".into(),
                    ..Default::default()
                })
            };
            let srv_b = make_peer("first-inbound");
            let srv_c = make_peer("second-inbound");
            let srv_d = make_peer("dial-target");
            srv_b.start_server().await.unwrap();
            srv_c.start_server().await.unwrap();
            srv_d.start_server().await.unwrap();

            let pid_b = srv_b.local_peer_id().unwrap();
            let pid_c = srv_c.local_peer_id().unwrap();
            let info_d = AddrInfo {
                id: srv_d.local_peer_id().unwrap(),
                addrs: srv_d.listen_multiaddrs(),
            };

            dial_until_connected(&srv_b, info_a.clone(), Duration::from_secs(10)).await;
            wait_for_peers(&srv_a, 1, Duration::from_secs(10)).await;

            // Second inbound C must NOT take A's reserved outbound slot.
            let _ = srv_c.dial_peer(info_a.clone()).await;
            wait_for_peer_gone(&srv_c, pid_a, Duration::from_secs(5)).await;
            assert!(!srv_a
                .peer_mu
                .read()
                .peer_map
                .contains_key(&pid_c.to_string()));
            assert_eq!(srv_a.peer_count(), 1);
            assert!(server_is_connected(&srv_a, pid_b).await);

            // Once B disconnects, A's inbound slot opens and C is adopted.
            srv_b.stop_server().await;
            wait_for_peer_gone(&srv_a, pid_b, Duration::from_secs(10)).await;
            dial_until_connected(&srv_c, info_a, Duration::from_secs(10)).await;
            wait_for_peers(&srv_a, 1, Duration::from_secs(10)).await;

            // A can dial D into its reserved outbound slot without displacing C.
            srv_a.dial_peer(info_d).await.unwrap();
            assert_eq!(srv_a.peer_count(), 2);
            assert!(srv_a
                .peer_mu
                .read()
                .peer_map
                .contains_key(&pid_c.to_string()));

            srv_d.stop_server().await;
            srv_c.stop_server().await;
            srv_a.stop_server().await;
        }

        // 2. TestBootstrapRedialCountsOutboundOnly
        {
            let key_c = generate_key();
            let listener_probe = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            let port_c = listener_probe.local_addr().unwrap().port();
            drop(listener_probe);
            let pid_c = peer_id_from_ecdsa(&key_c).unwrap();
            let info_c = AddrInfo {
                id: pid_c,
                addrs: vec![format!("/ip4/127.0.0.1/tcp/{port_c}").parse().unwrap()],
            };

            let make_c = || {
                Libp2pServer::new(Libp2pServerConfig {
                    private_key: Some(key_c.clone()),
                    name: "bootstrap".into(),
                    max_peers: 8,
                    no_dial: true,
                    listen_addr: format!("127.0.0.1:{port_c}"),
                    ..Default::default()
                })
            };
            let srv_c1 = make_c();
            srv_c1.start_server().await.unwrap();

            let srv_a = Libp2pServer::new(Libp2pServerConfig {
                private_key: Some(generate_key()),
                name: "redial-node".into(),
                max_peers: 8,
                min_connected_peers: 1,
                listen_addr: "127.0.0.1:0".into(),
                bootstrap_peers: vec![info_c.clone()],
                ..Default::default()
            });
            srv_a.start_server().await.unwrap();
            dial_until_connected(&srv_a, info_c.clone(), Duration::from_secs(10)).await;

            let srv_b = Libp2pServer::new(Libp2pServerConfig {
                private_key: Some(generate_key()),
                name: "inbound-peer".into(),
                max_peers: 8,
                no_dial: true,
                listen_addr: "127.0.0.1:0".into(),
                ..Default::default()
            });
            srv_b.start_server().await.unwrap();
            let info_a = AddrInfo {
                id: srv_a.local_peer_id().unwrap(),
                addrs: srv_a.listen_multiaddrs(),
            };
            dial_until_connected(&srv_b, info_a, Duration::from_secs(10)).await;
            wait_for_peers(&srv_a, 2, Duration::from_secs(10)).await;

            // Bootstrap peer C goes away and restarts on the same port.
            srv_c1.stop_server().await;
            wait_for_peer_gone(&srv_a, pid_c, Duration::from_secs(10)).await;
            let srv_c2 = make_c();
            srv_c2.start_server().await.unwrap();

            // A has 1 inbound peer (B) and 0 outbound -> deficit MUST be 1!
            assert_eq!(srv_a.outbound_deficit(), (1, 1, 0));
            let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
            while !srv_a
                .peer_mu
                .read()
                .peer_map
                .contains_key(&pid_c.to_string())
            {
                assert!(
                    tokio::time::Instant::now() < deadline,
                    "redial_bootstrap_peers did not reconnect C"
                );
                srv_a.redial_bootstrap_peers();
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
            assert_eq!(srv_a.outbound_deficit().0, 0);

            srv_c2.stop_server().await;
            srv_b.stop_server().await;
            srv_a.stop_server().await;
        }

        // 3. TestDHTDialCountsOutboundOnly
        {
            let srv_a = Libp2pServer::new(Libp2pServerConfig {
                private_key: Some(generate_key()),
                name: "discovery-node".into(),
                max_peers: 8,
                min_connected_peers: 1,
                discovery: true,
                listen_addr: "127.0.0.1:0".into(),
                ..Default::default()
            });
            srv_a.start_server().await.unwrap();

            let srv_b = Libp2pServer::new(Libp2pServerConfig {
                private_key: Some(generate_key()),
                name: "inbound-peer".into(),
                max_peers: 8,
                no_dial: true,
                listen_addr: "127.0.0.1:0".into(),
                ..Default::default()
            });
            srv_b.start_server().await.unwrap();
            let info_a = AddrInfo {
                id: srv_a.local_peer_id().unwrap(),
                addrs: srv_a.listen_multiaddrs(),
            };
            dial_until_connected(&srv_b, info_a, Duration::from_secs(10)).await;
            wait_for_peers(&srv_a, 1, Duration::from_secs(10)).await;

            let srv_c = Libp2pServer::new(Libp2pServerConfig {
                private_key: Some(generate_key()),
                name: "candidate".into(),
                max_peers: 8,
                discovery: true,
                no_dial: true,
                listen_addr: "127.0.0.1:0".into(),
                ..Default::default()
            });
            srv_c.start_server().await.unwrap();
            let pid_c = srv_c.local_peer_id().unwrap();
            let handles_a = srv_a.handles.read().clone().unwrap();
            handles_a
                .swarm_shared
                .add_kad_address(pid_c, srv_c.listen_multiaddrs())
                .await;

            let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
            while !srv_a
                .peer_mu
                .read()
                .peer_map
                .contains_key(&pid_c.to_string())
            {
                assert!(
                    tokio::time::Instant::now() < deadline,
                    "dial_dht_candidates did not dial outbound candidate C"
                );
                srv_a.dial_dht_candidates().await;
                tokio::time::sleep(Duration::from_millis(100)).await;
            }

            srv_c.stop_server().await;
            srv_b.stop_server().await;
            srv_a.stop_server().await;
        }
    }

    /// Port of Go `TestDHTDiscoveryConnectsIndirectPeer` (`p2p/libp2p/server_test.go`), plus
    /// verifies Identify `/znn/kad/1.0.0` isolation (#113.5).
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn dht_discovery_connects_indirect_peer() {
        let key_a = generate_key();
        let key_b = generate_key();
        let key_c = generate_key();

        let srv_a = Libp2pServer::new(Libp2pServerConfig {
            private_key: Some(key_a),
            name: "disc-a".into(),
            max_peers: 8,
            min_connected_peers: 1,
            discovery: true,
            listen_addr: "127.0.0.1:0".into(),
            dht_discovery_interval: Duration::from_millis(300),
            ..Default::default()
        });
        srv_a.start_server().await.unwrap();
        let pid_a = srv_a.local_peer_id().unwrap();
        let info_a = AddrInfo {
            id: pid_a,
            addrs: srv_a.listen_multiaddrs(),
        };

        let srv_b = Libp2pServer::new(Libp2pServerConfig {
            private_key: Some(key_b),
            name: "disc-b".into(),
            max_peers: 8,
            min_connected_peers: 1,
            discovery: true,
            listen_addr: "127.0.0.1:0".into(),
            bootstrap_peers: vec![info_a.clone()],
            dht_discovery_interval: Duration::from_millis(300),
            ..Default::default()
        });
        srv_b.start_server().await.unwrap();
        let pid_b = srv_b.local_peer_id().unwrap();

        // Establish A <-> B and wait for Identify to populate A's `/znn/kad/1.0.0` routing table.
        dial_until_connected(&srv_b, info_a.clone(), Duration::from_secs(10)).await;
        wait_for_peers(&srv_a, 1, Duration::from_secs(10)).await;
        let handles_a = srv_a.handles.read().clone().unwrap();
        let kad_deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        while !handles_a
            .swarm_shared
            .list_kad_peers()
            .await
            .iter()
            .any(|(p, _)| *p == pid_b)
        {
            assert!(
                tokio::time::Instant::now() < kad_deadline,
                "A's Kademlia table did not learn B via Identify"
            );
            tokio::time::sleep(Duration::from_millis(50)).await;
        }

        // C knows ONLY A; reaching MinConnectedPeers=2 requires discovering B via `/znn/kad/1.0.0`.
        let srv_c = Libp2pServer::new(Libp2pServerConfig {
            private_key: Some(key_c),
            name: "disc-c".into(),
            max_peers: 8,
            min_connected_peers: 2,
            discovery: true,
            listen_addr: "127.0.0.1:0".into(),
            bootstrap_peers: vec![info_a],
            dht_discovery_interval: Duration::from_millis(300),
            ..Default::default()
        });
        srv_c.start_server().await.unwrap();

        wait_for_peers(&srv_c, 2, Duration::from_secs(20)).await;
        assert!(
            srv_c
                .peer_mu
                .read()
                .peer_map
                .contains_key(&pid_b.to_string()),
            "C connected to 2 peers but not indirectly discovered peer B"
        );

        // Also verify Identify gating (#113.5): a discovery-disabled peer D must NOT enter A's Kad table.
        let srv_d = Libp2pServer::new(Libp2pServerConfig {
            private_key: Some(generate_key()),
            name: "no-kad-d".into(),
            max_peers: 8,
            discovery: false,
            no_dial: true,
            listen_addr: "127.0.0.1:0".into(),
            ..Default::default()
        });
        srv_d.start_server().await.unwrap();
        let pid_d = srv_d.local_peer_id().unwrap();
        dial_until_connected(
            &srv_d,
            AddrInfo {
                id: pid_a,
                addrs: srv_a.listen_multiaddrs(),
            },
            Duration::from_secs(5),
        )
        .await;
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert!(
            !handles_a
                .swarm_shared
                .list_kad_peers()
                .await
                .iter()
                .any(|(p, _)| *p == pid_d),
            "non-Kad peer D was erroneously inserted into /znn/kad/1.0.0 routing table"
        );

        srv_d.stop_server().await;
        srv_c.stop_server().await;
        srv_b.stop_server().await;
        srv_a.stop_server().await;
    }

    /// Regression test (#112.3): `do_proto_handshake` fails fast when remote sends an invalid
    /// frame even if the write side is completely stalled (never waiting 20s FRAME_WRITE_TIMEOUT).
    #[tokio::test]
    async fn do_proto_handshake_fails_fast_on_bad_frame_with_stalled_write() {
        struct PendingWriter;
        impl libp2p::futures::AsyncWrite for PendingWriter {
            fn poll_write(
                self: std::pin::Pin<&mut Self>,
                _cx: &mut std::task::Context<'_>,
                _buf: &[u8],
            ) -> std::task::Poll<std::io::Result<usize>> {
                std::task::Poll::Pending
            }
            fn poll_flush(
                self: std::pin::Pin<&mut Self>,
                _cx: &mut std::task::Context<'_>,
            ) -> std::task::Poll<std::io::Result<()>> {
                std::task::Poll::Ready(Ok(()))
            }
            fn poll_close(
                self: std::pin::Pin<&mut Self>,
                _cx: &mut std::task::Context<'_>,
            ) -> std::task::Poll<std::io::Result<()>> {
                std::task::Poll::Ready(Ok(()))
            }
        }

        let (mut raw_tx, raw_rx) = tokio::io::duplex(256);
        let rw = StreamRw::from_parts(
            Box::new(super::super::stream_rw::TokioCompatStream(raw_rx)),
            Box::new(PendingWriter),
            StreamMeta::default(),
        );
        // Send an invalid non-handshake code (PING_MSG = 2, empty list 0xc0).
        let mut frame = Vec::with_capacity(9);
        frame.extend_from_slice(&(crate::legacy::PING_MSG as u32).to_be_bytes());
        frame.extend_from_slice(&1u32.to_be_bytes());
        frame.push(0xc0);
        use tokio::io::AsyncWriteExt as _;
        raw_tx.write_all(&frame).await.unwrap();

        let key = generate_key();
        let srv = Libp2pServer::new(Libp2pServerConfig {
            private_key: Some(key.clone()),
            max_peers: 8,
            ..Default::default()
        });
        let our = Libp2pProtoHandshake {
            version: LIBP2P_BASE_PROTOCOL_VERSION,
            name: "fast-fail".into(),
            caps: Vec::new(),
            listen_port: 0,
            id: pubkey_to_node_id(key.verifying_key()),
        };

        let t0 = Instant::now();
        let res = tokio::time::timeout(Duration::from_secs(2), srv.do_proto_handshake(&rw, &our))
            .await
            .expect("do_proto_handshake stalled on write side despite immediate invalid read");
        assert!(res.is_err());
        assert!(t0.elapsed() < Duration::from_secs(1));
    }

    /// M3: Exact Go `BasicConnMgr` trim math (`go-libp2p/p2p/net/connmgr/connmgr.go:465-540`)
    /// verified across all 4 Go scenarios PLUS a live loopback test verifying oldest unprotected
    /// trim while adopted and surviving unprotected peers stay connected.
    #[tokio::test]
    async fn conn_mgr_trims_unadopted_while_adopted_peer_survives() {
        // Part A: Pure Go `BasicConnMgr` scenarios:
        // (low/high, protected + unprotected -> exact victim count)
        let scenarios = [
            (
                "1/2: 1p+2u -> closes 1",
                1usize,
                2usize,
                1usize,
                2usize,
                1usize,
            ),
            ("60/70: 60p+11u -> closes 0", 60, 70, 60, 11, 0),
            ("60/70: 10p+61u -> closes 1", 60, 70, 10, 61, 1),
            ("60/70: 0p+71u -> closes 11", 60, 70, 0, 71, 11),
        ];
        for (name, low, high, n_prot, n_unprot, want_closed) in scenarios {
            let grace = Duration::from_secs(5);
            let mut cm = BasicConnMgr::new(low, high, grace);
            let t0 = Instant::now();
            let mut prot_ids = HashSet::new();
            for i in 0..n_prot {
                let pid = PeerId::random();
                cm.on_connected(
                    pid,
                    ConnDirection::Inbound,
                    t0 + Duration::from_millis(i as u64),
                );
                cm.protect(pid, ZENON_PEER_PROTECT_TAG);
                prot_ids.insert(pid);
            }
            let mut unprot_ids = Vec::new();
            for i in 0..n_unprot {
                let pid = PeerId::random();
                cm.on_connected(
                    pid,
                    ConnDirection::Inbound,
                    t0 + Duration::from_millis(100 + i as u64),
                );
                unprot_ids.push(pid);
            }
            // Before grace period elapses, 0 connections are trimmed.
            assert!(
                cm.select_conns_to_close(t0 + Duration::from_secs(1), |_| false)
                    .is_empty(),
                "{name}: must not trim during grace"
            );
            // After grace elapses, exact victim count is closed, oldest unprotected first.
            let victims = cm.select_conns_to_close(t0 + Duration::from_secs(10), |_| false);
            assert_eq!(victims.len(), want_closed, "scenario={name}");
            for v in &victims {
                assert!(!prot_ids.contains(v), "{name}: trimmed protected peer");
            }
            assert_eq!(victims, unprot_ids[..want_closed], "{name}: oldest first");
        }

        // Ordering tie-break: lower tag value < fewer open streams < inbound before outbound < oldest.
        {
            let mut cm = BasicConnMgr::new(1, 2, Duration::from_secs(1));
            let t0 = Instant::now();
            let p_tagged = PeerId::random();
            let p_streams = PeerId::random();
            let p_out = PeerId::random();
            let p_in_new = PeerId::random();
            let p_in_old = PeerId::random();
            cm.on_connected(p_tagged, ConnDirection::Inbound, t0);
            cm.set_meta(&p_tagged, 10, 0);
            cm.on_connected(p_streams, ConnDirection::Inbound, t0);
            cm.set_meta(&p_streams, 0, 2);
            cm.on_connected(p_out, ConnDirection::Outbound, t0);
            cm.on_connected(
                p_in_new,
                ConnDirection::Inbound,
                t0 + Duration::from_millis(20),
            );
            cm.on_connected(
                p_in_old,
                ConnDirection::Inbound,
                t0 + Duration::from_millis(10),
            );
            let victims = cm.select_conns_to_close(t0 + Duration::from_secs(5), |_| false);
            assert_eq!(victims, vec![p_in_old, p_in_new, p_out, p_streams]);
        }

        // Part B: Live loopback verification of (low=1, high=2, 1p + 2u -> closes 1 oldest).
        let srv_key = generate_key();
        let adopted_key = generate_key();
        let srv = Libp2pServer::new(Libp2pServerConfig {
            private_key: Some(srv_key),
            max_peers: 1,
            max_pending_peers: 1, // low = 1, high = 2
            listen_addr: "127.0.0.1:0".into(),
            no_dial: true,
            ..Default::default()
        });
        srv.set_conn_mgr_timings(Duration::from_millis(120), Duration::from_millis(40));
        srv.start_server().await.unwrap();
        let srv_pid = srv.local_peer_id().unwrap();
        let srv_addrs = srv.listen_multiaddrs();

        // 1. Adopted peer completes full /znn/eth/1 handshake -> protected with "zenon-peer".
        let adopted = Libp2pServer::new(Libp2pServerConfig {
            private_key: Some(adopted_key),
            max_peers: 4,
            listen_addr: "127.0.0.1:0".into(),
            no_dial: true,
            ..Default::default()
        });
        adopted.start_server().await.unwrap();
        let adopted_pid = adopted.local_peer_id().unwrap();
        adopted
            .dial_peer(AddrInfo {
                id: srv_pid,
                addrs: srv_addrs.clone(),
            })
            .await
            .unwrap();
        wait_for_peers(&srv, 1, Duration::from_secs(5)).await;

        // 2. Open two unadopted transport-only libp2p connections sequentially so total = 3 >= high (2)
        //    and `unadopted_1` is strictly older than `unadopted_2`.
        let spawn_raw_client = |target: Multiaddr| {
            let mut client = SwarmBuilder::with_new_identity()
                .with_tokio()
                .with_tcp(
                    tcp::Config::default().nodelay(true),
                    noise::Config::new,
                    yamux::Config::default,
                )
                .unwrap()
                .with_behaviour(|_| ping::Behaviour::new(ping::Config::new()))
                .unwrap()
                .with_swarm_config(|c| c.with_idle_connection_timeout(Duration::from_secs(30)))
                .build();
            let pid = *client.local_peer_id();
            client.dial(target).unwrap();
            let task = tokio::spawn(async move { while client.next().await.is_some() {} });
            (pid, task)
        };

        let srv_handles = srv.handles.read().clone().unwrap();
        let target_maddr = srv_addrs[0].clone();
        let (unadopted_1, task_1) = spawn_raw_client(target_maddr.clone());
        let d1 = tokio::time::Instant::now() + Duration::from_secs(5);
        while !srv_handles.swarm_shared.is_connected(unadopted_1).await {
            assert!(
                tokio::time::Instant::now() < d1,
                "unadopted_1 failed to connect"
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        tokio::time::sleep(Duration::from_millis(30)).await;
        let (unadopted_2, task_2) = spawn_raw_client(target_maddr);
        let d2 = tokio::time::Instant::now() + Duration::from_secs(5);
        while !srv_handles.swarm_shared.is_connected(unadopted_2).await {
            assert!(
                tokio::time::Instant::now() < d2,
                "unadopted_2 failed to connect"
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }

        // Wait past grace for oldest unprotected (`unadopted_1`) to be trimmed (candidates 2 -> low 1).
        let trim_deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        while srv_handles.swarm_shared.is_connected(unadopted_1).await {
            assert!(
                tokio::time::Instant::now() < trim_deadline,
                "connmgr did not trim oldest unadopted connection"
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        // Let another trim cycle pass and confirm BOTH adopted AND remaining `unadopted_2` survive
        // (because remaining candidates.len() == 1 <= low == 1 closes 0!).
        tokio::time::sleep(Duration::from_millis(120)).await;
        assert!(srv_handles.swarm_shared.is_connected(adopted_pid).await);
        assert!(
            srv_handles.swarm_shared.is_connected(unadopted_2).await,
            "second unadopted peer must survive once candidates.len() <= low"
        );
        assert_eq!(srv.peer_count(), 1);

        task_1.abort();
        task_2.abort();
        adopted.stop_server().await;
        srv.stop_server().await;
    }

    /// B1 + B2 + B3 + loopback guard: Observed external addresses require 4 distinct remote
    /// observer IPs (NOT PeerIds on one IP), are capped at 2 ports per port-zeroed `(IP, transport)`
    /// group key so distinct IPs never compete, promote capped-out quorum addresses via `gc()`
    /// `(added, removed)` when an active address expires, and ignore unspecified / non-local loopback.
    #[test]
    fn observed_addr_tracker_quorum_cap_and_ttl() {
        let ttl = Duration::from_secs(60);
        let mut tr = ObservedAddrTracker::new(ttl);
        let t0 = Instant::now();

        let p1_port1: Multiaddr = "/ip4/203.0.113.1/tcp/35995".parse().unwrap();
        let p1_port2: Multiaddr = "/ip4/203.0.113.1/tcp/35996".parse().unwrap();
        let p1_port3: Multiaddr = "/ip4/203.0.113.1/tcp/35997".parse().unwrap();
        let other_ip: Multiaddr = "/ip4/203.0.113.2/tcp/35995".parse().unwrap();
        let ip6_addr: Multiaddr = "/ip6/2001:db8::1/tcp/35995".parse().unwrap();
        let unspec: Multiaddr = "/ip4/0.0.0.0/tcp/35995".parse().unwrap();
        let loopback: Multiaddr = "/ip4/127.0.0.1/tcp/35995".parse().unwrap();

        let obs = |n: u8| {
            observer_group_from_multiaddr(
                &format!("/ip4/198.51.100.{n}/tcp/40000").parse().unwrap(),
            )
            .unwrap()
        };

        // B1: 4 distinct PeerIds connecting from ONE remote IP all map to the SAME observer_group
        // and MUST NOT confirm!
        let single_ip_conns = [
            format!("/ip4/198.51.100.1/tcp/40001/p2p/{}", PeerId::random()),
            format!("/ip4/198.51.100.1/tcp/40002/p2p/{}", PeerId::random()),
            format!("/ip4/198.51.100.1/tcp/40003/p2p/{}", PeerId::random()),
            format!(
                "/ip6/::ffff:198.51.100.1/tcp/40004/p2p/{}",
                PeerId::random()
            ),
        ];
        for conn in &single_ip_conns {
            let group = observer_group_from_multiaddr(&conn.parse().unwrap()).unwrap();
            let (added, removed) = tr.record_observation(group, p1_port1.clone(), t0);
            assert!(added.is_empty());
            assert!(removed.is_empty());
        }
        assert!(tr.confirmed_addrs().is_empty());

        // 2 more distinct IPs (total 3) -> still below quorum of 4.
        assert!(tr
            .record_observation(obs(2), p1_port1.clone(), t0)
            .0
            .is_empty());
        assert!(tr
            .record_observation(obs(3), p1_port1.clone(), t0)
            .0
            .is_empty());
        assert!(tr.confirmed_addrs().is_empty());

        // 4th distinct remote IP confirms `p1_port1`!
        let (added, removed) = tr.record_observation(obs(4), p1_port1.clone(), t0);
        assert_eq!(added, vec![p1_port1.clone()]);
        assert!(removed.is_empty());
        assert!(tr.confirmed_addrs().contains(&p1_port1));

        // B3: 2nd port on the SAME IP confirms cleanly (at t0 + 10s).
        let t1 = t0 + Duration::from_secs(10);
        for i in 1..=3 {
            assert!(tr
                .record_observation(obs(i), p1_port2.clone(), t1)
                .0
                .is_empty());
        }
        let (added, _) = tr.record_observation(obs(4), p1_port2.clone(), t1);
        assert_eq!(added, vec![p1_port2.clone()]);
        assert_eq!(tr.confirmed_addrs().len(), 2);

        // B3: 3rd port on the SAME IP (at t0 + 20s) has quorum of 4, but is capped at 2 ports
        // in the `/ip4/203.0.113.1/tcp/0` port-zeroed group!
        let t2 = t0 + Duration::from_secs(20);
        for i in 1..=4 {
            let (added, removed) = tr.record_observation(obs(i), p1_port3.clone(), t2);
            assert!(added.is_empty());
            assert!(removed.is_empty());
        }
        assert_eq!(tr.confirmed_addrs().len(), 2);
        assert!(!tr.confirmed_addrs().contains(&p1_port3));

        // B3: A DIFFERENT IPv4 address (`203.0.113.2`) has a distinct port-zeroed group key
        // (`/ip4/203.0.113.2/tcp/0`) and confirms cleanly without competing with `203.0.113.1`!
        for i in 1..=3 {
            assert!(tr
                .record_observation(obs(i), other_ip.clone(), t2)
                .0
                .is_empty());
        }
        let (added, removed) = tr.record_observation(obs(4), other_ip.clone(), t2);
        assert_eq!(added, vec![other_ip.clone()]);
        assert!(removed.is_empty());
        assert_eq!(tr.confirmed_addrs().len(), 3);

        // Distinct IPv6 address confirms independently too.
        for i in 1..=3 {
            assert!(tr
                .record_observation(obs(i), ip6_addr.clone(), t2)
                .0
                .is_empty());
        }
        let (added, _) = tr.record_observation(obs(4), ip6_addr.clone(), t2);
        assert_eq!(added, vec![ip6_addr.clone()]);
        assert_eq!(tr.confirmed_addrs().len(), 4);

        // Unspecified and loopback observed addresses are unconditionally rejected (`obsaddr.go:377`).
        let loopback_v6: Multiaddr = "/ip6/::1/tcp/35995".parse().unwrap();
        for i in 1..=4 {
            assert!(tr
                .record_observation(obs(i), unspec.clone(), t2)
                .0
                .is_empty());
            assert!(tr
                .record_observation(obs(i), loopback.clone(), t2)
                .0
                .is_empty());
            assert!(tr
                .record_observation(obs(i), loopback_v6.clone(), t2)
                .0
                .is_empty());
        }
        assert!(!tr.confirmed_addrs().contains(&unspec));
        assert!(!tr.confirmed_addrs().contains(&loopback));
        assert!(!tr.confirmed_addrs().contains(&loopback_v6));

        // B2: When `p1_port1` (observed at t0) expires at t0 + ttl + 1s while `p1_port2` (t1)
        // and capped-out `p1_port3` (t2) are still fresh, `gc()` MUST return BOTH
        // `added = [p1_port3]` (promoted!) AND `removed = [p1_port1]` (expired!).
        let (gc_added, gc_removed) = tr.gc(t0 + ttl + Duration::from_secs(1));
        assert_eq!(
            gc_removed,
            vec![p1_port1.clone()],
            "expired p1_port1 must be removed by gc()"
        );
        assert_eq!(
            gc_added,
            vec![p1_port3.clone()],
            "capped-out quorum address p1_port3 must be promoted in gc() added!"
        );
        assert!(tr.confirmed_addrs().contains(&p1_port2));
        assert!(tr.confirmed_addrs().contains(&p1_port3));
        assert!(!tr.confirmed_addrs().contains(&p1_port1));

        // After everything expires, `gc()` removes all remaining confirmed addresses.
        let (gc_added2, gc_removed2) = tr.gc(t2 + ttl + Duration::from_secs(1));
        assert!(gc_added2.is_empty());
        assert_eq!(gc_removed2.len(), 4);
        assert!(tr.confirmed_addrs().is_empty());
    }

    /// M4: Locked `peerstore_dir` propagates open error without quarantining or modifying
    /// the live database directory, leaving stored peers intact once unlocked.
    #[tokio::test]
    async fn locked_peerstore_dir_fails_start_without_quarantine() {
        let dir = ScratchDir::new("libp2p-test").unwrap();
        let pdb_path = dir.path().join("libp2p-peerstore");
        let held = PeerDb::open(&pdb_path).unwrap();
        let pid = PeerId::random();
        let addr: Multiaddr = "/ip4/10.9.8.7/tcp/35995".parse().unwrap();
        held.record_connected(&pid, std::slice::from_ref(&addr), Some(&addr));

        let srv = Libp2pServer::new(Libp2pServerConfig {
            private_key: Some(generate_key()),
            max_peers: 4,
            listen_addr: "127.0.0.1:0".into(),
            peerstore_dir: pdb_path.to_string_lossy().into_owned(),
            no_dial: true,
            ..Default::default()
        });
        assert!(
            srv.start_server().await.is_err(),
            "locked PeerDb must fail server start rather than quarantining or silently disabling"
        );
        let quarantined: Vec<_> = std::fs::read_dir(dir.path())
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().contains(".corrupt-"))
            .collect();
        assert!(
            quarantined.is_empty(),
            "locked PeerDb must NEVER be quarantined"
        );

        held.close().unwrap();
        drop(held);

        // Once unlocked, server starts cleanly and sees the original stored peer!
        srv.start_server().await.unwrap();
        let seeds = srv.peerdb().unwrap().seeds(0);
        assert_eq!(seeds.len(), 1);
        assert_eq!(seeds[0].id, pid);
        srv.stop_server().await;
    }

    /// M4: Corrupt `peerstore_dir` is quarantined and recreated cleanly during `start_server`,
    /// never failing or hanging startup.
    #[tokio::test]
    async fn corrupt_peerstore_dir_recovers_on_start() {
        let dir = ScratchDir::new("libp2p-test").unwrap();
        let pdb_path = dir.path().join("libp2p-peerstore");
        std::fs::create_dir_all(&pdb_path).unwrap();
        std::fs::write(pdb_path.join("version"), b"corrupt-peerstore").unwrap();

        let srv = Libp2pServer::new(Libp2pServerConfig {
            private_key: Some(generate_key()),
            max_peers: 4,
            listen_addr: "127.0.0.1:0".into(),
            peerstore_dir: pdb_path.to_string_lossy().into_owned(),
            no_dial: true,
            ..Default::default()
        });
        srv.start_server()
            .await
            .expect("server must recover from corrupt peerstore dir");
        assert!(
            srv.peerdb().is_some(),
            "recovered persistent PeerDb should be open"
        );
        srv.stop_server().await;

        let quarantined: Vec<_> = std::fs::read_dir(dir.path())
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| {
                e.file_name()
                    .to_string_lossy()
                    .starts_with("libp2p-peerstore.corrupt-")
            })
            .collect();
        assert_eq!(quarantined.len(), 1);
    }

    /// L8 + L9: Outbound `peer_origins` strips trailing `/p2p/<id>`, and `identified_addrs`
    /// is evicted on `ConnectionClosed`.
    #[tokio::test]
    async fn outbound_origin_strips_p2p_and_clears_identified_on_close() {
        let srv_a = Libp2pServer::new(Libp2pServerConfig {
            private_key: Some(generate_key()),
            max_peers: 4,
            listen_addr: "127.0.0.1:0".into(),
            no_dial: true,
            ..Default::default()
        });
        let srv_b = Libp2pServer::new(Libp2pServerConfig {
            private_key: Some(generate_key()),
            max_peers: 4,
            listen_addr: "127.0.0.1:0".into(),
            no_dial: true,
            ..Default::default()
        });
        srv_a.start_server().await.unwrap();
        srv_b.start_server().await.unwrap();

        let pid_b = srv_b.local_peer_id().unwrap();
        let addrs_b = srv_b.listen_multiaddrs();
        srv_a
            .dial_peer(AddrInfo {
                id: pid_b,
                addrs: addrs_b,
            })
            .await
            .unwrap();
        wait_for_peers(&srv_a, 1, Duration::from_secs(5)).await;

        let handles_a = srv_a.handles.read().clone().unwrap();
        let origin = handles_a
            .swarm_shared
            .remote_origin(&pid_b)
            .expect("outbound peer_origins entry");
        assert!(
            !matches!(origin.iter().last(), Some(MaProtocol::P2p(_))),
            "outbound peer_origins must strip trailing /p2p/<id>, got {origin}"
        );

        // Wait briefly for Identify to populate identified_addrs, then shut down B.
        let id_deadline = tokio::time::Instant::now() + Duration::from_secs(3);
        while handles_a.swarm_shared.peer_addrs(&pid_b).is_empty()
            && tokio::time::Instant::now() < id_deadline
        {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        srv_b.stop_server().await;

        let close_deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        while !handles_a.swarm_shared.peer_addrs(&pid_b).is_empty()
            || handles_a.swarm_shared.remote_origin(&pid_b).is_some()
        {
            assert!(
                tokio::time::Instant::now() < close_deadline,
                "identified_addrs/peer_origins were not cleared on ConnectionClosed"
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        srv_a.stop_server().await;
    }
}
