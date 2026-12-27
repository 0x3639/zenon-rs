//! Legacy devp2p/RLPx TCP server: listener, admission of peers and dialing (go-zenon-v1
//! `internal/p2p/legacy/server.go`).
//!
//! A connection is one task from its first byte to the end of its session. The tasks of a server
//! share [`State`], which is locked briefly and never across an await; under that lock they also
//! find out whether the server stops, so that no peer escapes [`LegacyServer::stop_server`].

use std::collections::HashMap;
use std::io;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::Arc;
use std::time::{Duration, Instant};

use k256::ecdsa::SigningKey;
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{Mutex as AsyncMutex, Semaphore};
use tokio::time::{interval, timeout, timeout_at, MissedTickBehavior};

use zenon_common::crypto::keccak256;
use zenon_common::logs::targets;
use zenon_common::sync::{Mutex, RwLock};
use zenon_common::{zdebug, zerror, zinfo, zwarn};

use super::admission::{max_inbound, Admission, Pending, MAX_INBOUND_PER_IP};
use super::dial::{wanted_peers, will_recur, Dials, DIAL_INTERVAL, DIAL_TIMEOUT, MAX_ACTIVE_DIALS};
use super::metrics::{MeteredStream, TrafficMeters};
use super::nat::{self, Nat};
use super::peer::{count_matching_protocols, LegacyPeer, ProtoHandshake, BASE_PROTOCOL_VERSION};
use super::recent::RecentPeers;
use super::rlpx::{Rlpx, HANDSHAKE_TIMEOUT};
use crate::config::{
    generate_key, DEFAULT_LISTEN_HOST, DEFAULT_LISTEN_PORT, DEFAULT_MAX_PEERS, DEFAULT_MIN_PEERS,
    DEFAULT_NODE_NAME,
};
use crate::discover::clock::{Clock, SystemClock};
use crate::discover::database::is_exempt_ip;
use crate::discover::node::normalize_ip;
use crate::discover::table::own_ip;
use crate::discover::table::TaskGroup;
use crate::discover::udp::{bind_udp_socket, is_ipv6_unavailable, listen_on, parse_wildcard_port};
use crate::discover::{privkey_id, Node, NodeId, Table, BUCKET_SIZE};
use crate::message::{BoxFuture, MsgReadWriter};
use crate::modern::InboundListener;
use crate::peer::{Peer, RemoteAddr};
use crate::peer_error::{DiscReason, P2pError};
use crate::protocol::{sort_caps_by_name_and_version, Cap, Protocol};
use crate::server::Server;

/// Bounds the inbound handshakes under way unless the configuration says otherwise.
pub const DEFAULT_MAX_PENDING: usize = 50;
/// How long after its session a peer is still worth dialing.
const RECENT_PEER_AGE: Duration = Duration::from_secs(2 * 60);
pub const FRAME_READ_TIMEOUT: Duration = Duration::from_secs(30);
pub const FRAME_WRITE_TIMEOUT: Duration = Duration::from_secs(20);

/// Transport abstraction implemented by [`Rlpx`] (and test mocks).
pub trait Transport: MsgReadWriter {
    fn do_enc_handshake<'a>(
        &'a self,
        prv: &'a SigningKey,
        dial_dest: Option<&'a Node>,
    ) -> BoxFuture<'a, Result<NodeId, P2pError>>;

    fn do_proto_handshake<'a>(
        &'a self,
        our: &'a ProtoHandshake,
    ) -> BoxFuture<'a, Result<ProtoHandshake, P2pError>>;

    /// Promotes the frame size limit from handshake phase (`2 KiB + 9`) to steady state
    /// (`10 MiB + 9`). Called once the peer is admitted.
    fn raise_frame_limit(&self);

    fn close(&self, err: Option<P2pError>) -> BoxFuture<'_, ()>;
}

/// A connection whose handshakes are done.
pub struct Conn {
    pub transport: Arc<dyn Transport>,
    pub inbound: bool,
    pub id: NodeId,
    pub caps: Vec<Cap>,
    pub name: String,
    pub remote_addr: RemoteAddr,
    /// The TCP port the remote side says it listens on, or 0.
    pub listen_port: u16,
}

impl Conn {
    /// Where the remote side can be dialed. The port is 0 if that is not known.
    pub(super) fn listener(&self) -> Option<Node> {
        let RemoteAddr::Tcp(addr) = self.remote_addr else {
            return None;
        };
        if matches!(addr.ip(), IpAddr::V6(ip) if ip.is_unicast_link_local()) {
            // It would take the interface as well.
            return None;
        }
        let port = match addr.port() {
            port if port != 0 && !self.inbound => port,
            // We only see the port that the remote side dialed from.
            _ => self.listen_port,
        };
        Some(Node::new(self.id, addr.ip(), port, port))
    }
}

pub type NewPeerHook = Arc<dyn Fn(Arc<LegacyPeer>) -> BoxFuture<'static, ()> + Send + Sync>;

/// Configuration of a [`LegacyServer`]. A number, duration, address or name left empty selects its
/// default.
#[derive(Clone)]
pub struct LegacyServerConfig {
    pub private_key: Option<SigningKey>,
    /// See [`wanted_peers`].
    pub min_peers: usize,
    pub max_peers: usize,
    /// Bounds the handshakes of accepted connections. As many connections more wait for theirs.
    pub max_pending_peers: usize,
    pub discovery: bool,
    pub name: String,
    /// The seeds. The server keeps dialing them while it has too few peers.
    pub bootstrap_nodes: Vec<Node>,
    pub node_database: String,
    pub protocols: Vec<Protocol>,
    pub listen_addr: String,
    pub nat: Option<Arc<dyn Nat>>,
    /// How often the server looks for peers.
    pub dial_interval: Duration,
    /// Bounds both handshakes of a connection together, for an accepted one from the accept on.
    pub handshake_timeout: Duration,
    pub clock: Arc<dyn Clock>,
    pub new_peer_hook: Option<NewPeerHook>,
}

impl Default for LegacyServerConfig {
    fn default() -> Self {
        Self {
            private_key: None,
            min_peers: 0,
            max_peers: 0,
            max_pending_peers: 0,
            discovery: false,
            name: String::new(),
            bootstrap_nodes: Vec::new(),
            node_database: String::new(),
            protocols: Vec::new(),
            listen_addr: String::new(),
            nat: None,
            dial_interval: Duration::ZERO,
            handshake_timeout: Duration::ZERO,
            clock: Arc::new(SystemClock),
            new_peer_hook: None,
        }
    }
}

/// Legacy devp2p/RLPx P2P server (`OWNERSHIP.tsv` row 36). It runs once: after a stop, it cannot
/// be started again.
pub struct LegacyServer {
    cfg: LegacyServerConfig,
    /// Serializes starting and stopping.
    lifecycle: AsyncMutex<()>,
    running: RwLock<Option<Arc<Running>>>,
}

impl LegacyServer {
    pub fn new(mut cfg: LegacyServerConfig) -> Arc<Self> {
        fn or_default<T: Default + PartialEq>(setting: &mut T, default: T) {
            if *setting == T::default() {
                *setting = default;
            }
        }
        or_default(&mut cfg.name, DEFAULT_NODE_NAME.into());
        or_default(&mut cfg.min_peers, DEFAULT_MIN_PEERS);
        or_default(&mut cfg.max_peers, DEFAULT_MAX_PEERS);
        or_default(&mut cfg.max_pending_peers, DEFAULT_MAX_PENDING);
        let any = format!("{DEFAULT_LISTEN_HOST}:{DEFAULT_LISTEN_PORT}");
        or_default(&mut cfg.listen_addr, any);
        or_default(&mut cfg.dial_interval, DIAL_INTERVAL);
        or_default(&mut cfg.handshake_timeout, HANDSHAKE_TIMEOUT);
        Arc::new(Self {
            cfg,
            lifecycle: AsyncMutex::new(()),
            running: RwLock::new(None),
        })
    }

    /// The started server, until it is stopped.
    fn running(&self) -> Option<Arc<Running>> {
        let running = self.running.read().clone();
        running.filter(|r| !r.tasks.is_closed())
    }

    pub fn listen_addr(&self) -> Option<SocketAddr> {
        self.running.read().as_ref().map(|r| r.listen_addr)
    }

    pub fn is_running(&self) -> bool {
        self.running().is_some()
    }

    /// Binds the sockets, dials the seeds and starts looking for peers. After a failure nothing is
    /// left open and the start may be tried again.
    pub async fn start_server(&self) -> Result<(), P2pError> {
        let _starting = self.lifecycle.lock().await;
        if let Some(started) = self.running.read().as_ref() {
            return Err(if started.tasks.is_closed() {
                P2pError::ServerStopped
            } else {
                P2pError::ServerAlreadyRunning
            });
        }
        let Some(key) = self.cfg.private_key.clone() else {
            return Err(P2pError::other(
                "Server.PrivateKey must be set to a non-nil key",
            ));
        };
        zinfo!(target: targets::P2P, "Starting legacy devp2p Server");

        let cfg = &self.cfg;
        let listener = bind_tcp_listener(&cfg.listen_addr).await?;
        let listen_addr = listener.local_addr()?;
        let port = listen_addr.port();
        let table = match cfg.discovery {
            true => Some(self.discover(&key, port).await?),
            false => None,
        };

        let mut caps: Vec<Cap> = cfg.protocols.iter().map(Protocol::cap).collect();
        if caps.is_empty() {
            // As go-zenon-v1 says, though it does not run it either.
            caps.push(Cap::new("eth", 61));
        }
        let id = privkey_id(&key);
        let self_node = match &table {
            Some(table) => table.self_node().clone(),
            None => Node::new(id, own_ip(listen_addr.ip()), port, port),
        };
        let running = Arc::new(Running {
            hello: ProtoHandshake {
                version: BASE_PROTOCOL_VERSION,
                name: cfg.name.clone(),
                caps,
                listen_port: port.into(),
                id,
            },
            key,
            table,
            self_node,
            listen_addr,
            state: Mutex::new(State::default()),
            admission: Admission::new(cfg.max_pending_peers),
            dial_slots: Semaphore::new(MAX_ACTIVE_DIALS),
            tasks: TaskGroup::new(),
            meters: TrafficMeters::new(),
            cfg: cfg.clone(),
        });
        *self.running.write() = Some(Arc::clone(&running));

        running
            .tasks
            .spawn(Arc::clone(&running).accept_loop(listener));
        if let Some(natm) = cfg.nat.clone().filter(|_| !listen_addr.ip().is_loopback()) {
            let closing = running.tasks.closing.clone();
            let mapping =
                async move { nat::map(natm, closing, "tcp", port, port, "ethereum p2p").await };
            running.tasks.spawn(mapping);
        }
        for seed in &cfg.bootstrap_nodes {
            running.dial(seed, false);
        }
        if cfg.discovery || !cfg.bootstrap_nodes.is_empty() {
            running.tasks.spawn(Arc::clone(&running).maintain_peers());
        }
        Ok(())
    }

    /// Starts discovery on the UDP port with the number of our TCP port. If that is taken, another
    /// one will do, unless the configuration names the port.
    async fn discover(&self, key: &SigningKey, tcp_port: u16) -> Result<Arc<Table>, P2pError> {
        let cfg = &self.cfg;
        let (host, port) = cfg.listen_addr.rsplit_once(':').unwrap_or_default();
        let bind = async |port: u16| bind_udp_socket(&format!("{host}:{port}")).await;
        let socket = match bind(tcp_port).await {
            Err(_) if port == "0" => bind(0).await,
            bound => bound,
        }?;
        let (natm, db) = (cfg.nat.clone(), &cfg.node_database);
        let seeds = &cfg.bootstrap_nodes;
        listen_on(socket, key.clone(), tcp_port, natm, db, seeds).await
    }

    /// Disconnects every peer and returns when all tasks have ended, which concurrent calls wait
    /// for as well.
    pub async fn stop_server(&self) {
        let _stopping = self.lifecycle.lock().await;
        let running = self.running.read().clone();
        if let Some(running) = running {
            running.stop().await;
        }
    }

    pub fn peers(&self) -> Vec<Arc<dyn Peer>> {
        let as_peer = |p: &Arc<LegacyPeer>| Arc::clone(p) as Arc<dyn Peer>;
        self.running.read().as_ref().map_or_else(Vec::new, |r| {
            r.state.lock().peers.values().map(as_peer).collect()
        })
    }

    pub fn peer_count(&self) -> usize {
        let running = self.running.read();
        running.as_ref().map_or(0, |r| r.state.lock().peers.len())
    }

    /// Dials `node` once, even if it failed lately. The server does not keep it connected.
    pub fn add_peer(&self, node: Node) {
        match self.running() {
            Some(running) => {
                running.dial(&node, true);
            }
            None => {
                zwarn!(target: targets::P2P, node = %node, "AddPeer called on stopped legacy server; ignoring");
            }
        }
    }

    /// Peers, then those of the last [`RECENT_PEER_AGE`], then the nodes of the table that are
    /// closest to us (go-zenon-v1 `Peers`, `RecentPeers` and `Discovery().Closest`).
    pub fn known_nodes(&self) -> Vec<Node> {
        let Some(running) = self.running() else {
            return Vec::new();
        };
        let mut nodes: Vec<Node> = {
            let state = running.state.lock();
            let peers = state.peers.values().filter_map(|p| p.listener());
            let now = running.cfg.clock.now();
            let recent = state.recent.within(RECENT_PEER_AGE, now).cloned();
            peers.chain(recent).collect()
        };
        if let Some(table) = &running.table {
            let ourselves = keccak256(&[&running.hello.id.0]);
            nodes.extend(table.closest(&ourselves, BUCKET_SIZE));
        }
        nodes
    }

    /// Our own record, all zero unless the server runs.
    pub fn self_node(&self) -> Node {
        match self.running() {
            Some(running) => running.self_node.clone(),
            None => Node::new(NodeId::ZERO, IpAddr::V4(Ipv4Addr::UNSPECIFIED), 0, 0),
        }
    }
}

/// What the tasks of a started server share.
struct Running {
    cfg: LegacyServerConfig,
    key: SigningKey,
    hello: ProtoHandshake,
    /// `None` without discovery.
    table: Option<Arc<Table>>,
    self_node: Node,
    listen_addr: SocketAddr,
    state: Mutex<State>,
    admission: Arc<Admission>,
    dial_slots: Semaphore,
    tasks: TaskGroup,
    meters: Arc<TrafficMeters>,
}

#[derive(Default)]
struct State {
    peers: HashMap<NodeId, Arc<LegacyPeer>>,
    recent: RecentPeers,
    dials: Dials,
}

impl Running {
    async fn stop(&self) {
        self.tasks.close();
        let peers: Vec<_> = self.state.lock().peers.values().cloned().collect();
        for peer in peers {
            peer.disconnect(DiscReason::QUITTING);
        }
        if let Some(table) = &self.table {
            table.close().await;
        }
        self.tasks.wait().await;
    }

    /// Never waits for a handshake, so that a connection which cannot have one is closed at once
    /// instead of holding up those behind it.
    async fn accept_loop(self: Arc<Self>, mut listener: impl InboundListener) {
        loop {
            let accepted = tokio::select! {
                biased;
                _ = self.tasks.closing.cancelled() => return,
                accepted = listener.accept_conn() => accepted,
            };
            let Ok((stream, addr)) = accepted else {
                // Errors report on one connection or on a shortage that will pass.
                tokio::task::yield_now().await;
                continue;
            };
            if let Some(pending) = self.admission.enter(addr.ip()) {
                let deadline = Instant::now() + self.cfg.handshake_timeout;
                let addr = SocketAddr::new(normalize_ip(addr.ip()), addr.port());
                let running = Arc::clone(&self);
                self.tasks
                    .spawn(async move { running.receive(stream, addr, deadline, pending).await });
            }
        }
    }

    /// Runs an accepted connection. Waiting for a slot counts as part of its handshakes.
    async fn receive(
        self: &Arc<Self>,
        stream: TcpStream,
        addr: SocketAddr,
        deadline: Instant,
        mut pending: Pending,
    ) {
        let ready = tokio::select! {
            biased;
            _ = self.tasks.closing.cancelled() => return,
            ready = timeout_at(deadline.into(), pending.slot()) => ready,
        };
        if ready.is_ok() {
            self.run_conn(stream, addr, None, deadline, pending).await;
        }
    }

    /// Keeps dialing while there are too few peers.
    async fn maintain_peers(self: Arc<Self>) {
        let mut ticks = interval(self.cfg.dial_interval);
        ticks.set_missed_tick_behavior(MissedTickBehavior::Skip);
        let passes = async {
            loop {
                ticks.tick().await;
                self.look_for_peers().await;
            }
        };
        tokio::select! {
            _ = self.tasks.closing.cancelled() => {}
            () = passes => {}
        }
    }

    /// Dials seeds, then peers of an earlier run, then nodes of the table, and asks the network for
    /// more nodes if those are too few.
    async fn look_for_peers(self: &Arc<Self>) {
        let wanted = wanted_peers(self.cfg.min_peers, self.cfg.max_peers);
        let (connected, dialing) = {
            let state = self.state.lock();
            (state.peers.len(), state.dials.running())
        };
        let missing = wanted.saturating_sub(connected);
        if missing == 0 {
            return;
        }
        let mut candidates = self.cfg.bootstrap_nodes.clone();
        if let Some(table) = &self.table {
            let random_target = keccak256(&[&random_node_id().0]);
            candidates.extend(table.stored_nodes((2 * wanted).max(16)));
            candidates.extend(table.closest(&random_target, BUCKET_SIZE));
        }
        let dialed = self.dial_some(&candidates, missing);
        if let Some(table) = &self.table {
            if dialing + dialed < missing {
                let found = table.lookup(random_node_id()).await;
                self.dial_some(&found, missing - dialed);
            }
        }
    }

    /// Starts up to `max` dials. Returns how many it did.
    fn dial_some(self: &Arc<Self>, nodes: &[Node], max: usize) -> usize {
        let dialed = nodes.iter().filter(|n| self.dial(n, false));
        dialed.take(max).count()
    }

    /// Dials `node` in the background, unless it is connected, being dialed or, if the dial is not
    /// `forced`, to be left alone. Returns whether it does.
    fn dial(self: &Arc<Self>, node: &Node, forced: bool) -> bool {
        let id = node.id;
        if id.is_zero() || id == self.hello.id {
            return false;
        }
        {
            let mut state = self.state.lock();
            let now = self.cfg.clock.now();
            if state.peers.contains_key(&id) || !state.dials.start(id, now, forced) {
                return false;
            }
        }
        let (running, node) = (Arc::clone(self), node.clone());
        let started = self.tasks.spawn(async move {
            let mut dial = DialUnderWay {
                running: Arc::clone(&running),
                id,
                admitted: false,
            };
            running.connect(&node, &mut dial).await;
        });
        if !started {
            self.state.lock().dials.abandon(id);
        }
        started
    }

    /// Connects to `node` and returns after the session. `dial` learns whether there was one.
    async fn connect(self: &Arc<Self>, node: &Node, dial: &mut DialUnderWay) {
        let addr = node.tcp_addr();
        // Held for the session: the slots bound the outbound connections, not just the dials.
        // Any number of dials may wait for one, as in go-zenon-v1.
        let connected = async {
            let slot = self.dial_slots.acquire().await.ok()?;
            let stream = timeout(DIAL_TIMEOUT, TcpStream::connect(addr)).await;
            Some((slot, stream.ok()?.ok()?))
        };
        let connected = tokio::select! {
            biased;
            _ = self.tasks.closing.cancelled() => None,
            connected = connected => connected,
        };
        let Some((_slot, stream)) = connected else {
            return;
        };
        let deadline = Instant::now() + self.cfg.handshake_timeout;
        let dialed = Some((node, dial));
        self.run_conn(stream, addr, dialed, deadline, ()).await;
    }

    /// Runs the handshakes, which have to end by `deadline`, and, if the peer is admitted, its
    /// session. `pending` is what the connection holds until then.
    async fn run_conn(
        self: &Arc<Self>,
        stream: TcpStream,
        addr: SocketAddr,
        dialed: Option<(&Node, &mut DialUnderWay)>,
        deadline: Instant,
        pending: impl Send,
    ) {
        let _ = stream.set_nodelay(true);
        let (dest, dial) = dialed.unzip();
        let inbound = dest.is_none();
        let stream = MeteredStream::new(stream, Arc::clone(&self.meters), inbound);
        let (r, w) = tokio::io::split(stream);
        let transport: Arc<dyn Transport> = Rlpx::with_handshake_deadline(r, w, deadline);
        let admission = async {
            let conn = self.shake_hands(&transport, dest, addr).await;
            match conn.and_then(|conn| self.admit(conn)) {
                Ok(peer) => Some(peer),
                Err(err) => {
                    transport.close(Some(err)).await;
                    None
                }
            }
        };
        let admitted = tokio::select! {
            biased;
            _ = self.tasks.closing.cancelled() => None,
            admitted = admission => admitted,
        };
        let Some(peer) = admitted else {
            return;
        };
        // Now, as from here on a failure is one of the session.
        if let Some(dial) = dial {
            dial.admitted = true;
        }
        drop(pending);
        let mut admitted = AdmittedPeer {
            running: self,
            peer,
            reason: None,
        };
        let peer = &admitted.peer;
        if let Some(hook) = self.cfg.new_peer_hook.clone() {
            let new_peer = Arc::clone(peer);
            // In a task of its own, as nobody else would close the connection after a panic.
            let hook = tokio::spawn(async move { hook(new_peer).await });
            if let Err(panic) = hook.await {
                zerror!(target: targets::P2P, peer = %peer, error = %panic, "new peer hook panicked");
                let farewell = P2pError::Disc(DiscReason::SUBPROTOCOL_ERROR);
                transport.close(Some(farewell)).await;
                return;
            }
        }
        let reason = peer.run().await;
        zdebug!(target: targets::P2P, peer = %peer, reason = %reason, "Removed legacy peer");
        admitted.reason = Some(reason);
    }

    async fn shake_hands(
        &self,
        transport: &Arc<dyn Transport>,
        dest: Option<&Node>,
        addr: SocketAddr,
    ) -> Result<Conn, P2pError> {
        let id = transport.do_enc_handshake(&self.key, dest).await?;
        let mut hello = transport.do_proto_handshake(&self.hello).await?;
        if hello.id != id {
            return Err(P2pError::Disc(DiscReason::UNEXPECTED_IDENTITY));
        }
        if id == self.hello.id {
            return Err(P2pError::Disc(DiscReason::SELF));
        }
        let ours = &self.cfg.protocols;
        if !ours.is_empty() && count_matching_protocols(ours, &hello.caps) == 0 {
            return Err(P2pError::Disc(DiscReason::USELESS_PEER));
        }
        sort_caps_by_name_and_version(&mut hello.caps);
        Ok(Conn {
            transport: Arc::clone(transport),
            inbound: dest.is_none(),
            id,
            caps: hello.caps,
            name: hello.name,
            remote_addr: RemoteAddr::Tcp(addr),
            listen_port: hello.listen_port.try_into().unwrap_or(0),
        })
    }

    /// Registers the peer if there is room for it.
    fn admit(&self, conn: Conn) -> Result<Arc<LegacyPeer>, P2pError> {
        let mut state = self.state.lock();
        if self.tasks.is_closed() {
            return Err(P2pError::Disc(DiscReason::QUITTING));
        }
        if state.peers.contains_key(&conn.id) {
            return Err(P2pError::Disc(DiscReason::ALREADY_CONNECTED));
        }
        let ip = conn.remote_addr.ip().filter(|_| conn.inbound);
        let refused = ip.is_some_and(|ip| !self.accepts_from(&state, ip));
        if refused || state.peers.len() >= self.cfg.max_peers {
            return Err(P2pError::Disc(DiscReason::TOO_MANY_PEERS));
        }
        conn.transport.raise_frame_limit();
        state.dials.admitted(conn.id);
        if let Some(node) = conn.listener() {
            state.recent.record(node, self.cfg.clock.now());
        }
        let id = conn.id;
        let peer = LegacyPeer::new(Arc::new(conn), &self.cfg.protocols);
        state.peers.insert(id, Arc::clone(&peer));
        Ok(peer)
    }

    /// Whether one more peer may have dialed us, from `ip`.
    fn accepts_from(&self, state: &State, ip: IpAddr) -> bool {
        let inbound = state.peers.values().filter(|p| p.is_inbound());
        let ips: Vec<IpAddr> = inbound.filter_map(|p| p.remote_addr().ip()).collect();
        ips.len() < max_inbound(self.cfg.min_peers, self.cfg.max_peers)
            && (is_exempt_ip(ip) || ips.iter().filter(|&&i| i == ip).count() < MAX_INBOUND_PER_IP)
    }
}

/// A dial from [`Dials::start`] on. If this is dropped before a peer is admitted, the dial has
/// failed, even if by a panic.
struct DialUnderWay {
    running: Arc<Running>,
    id: NodeId,
    admitted: bool,
}

impl Drop for DialUnderWay {
    fn drop(&mut self) {
        if !self.admitted {
            let now = self.running.cfg.clock.now();
            self.running.state.lock().dials.failed(self.id, now);
        }
    }
}

/// Takes an admitted peer off the list when its connection ends, even by a panic.
struct AdmittedPeer<'a> {
    running: &'a Running,
    peer: Arc<LegacyPeer>,
    /// Why the session ended.
    reason: Option<DiscReason>,
}

impl Drop for AdmittedPeer<'_> {
    fn drop(&mut self) {
        let id = self.peer.id();
        let now = self.running.cfg.clock.now();
        let mut state = self.running.state.lock();
        let peer = state.peers.get(&id);
        if peer.is_some_and(|peer| Arc::ptr_eq(peer, &self.peer)) {
            state.peers.remove(&id);
        }
        if self.reason.is_some_and(will_recur) {
            state.dials.failed(id, now);
            state.recent.forget(id);
        } else if let Some(node) = self.peer.listener() {
            state.recent.record(node, now);
        }
    }
}

/// The ID of a throwaway key, as the target of a lookup.
fn random_node_id() -> NodeId {
    privkey_id(&generate_key())
}

impl Server for Arc<LegacyServer> {
    fn start(&self) -> BoxFuture<'_, Result<(), P2pError>> {
        Box::pin(async move { self.start_server().await })
    }

    fn stop(&self) -> BoxFuture<'_, ()> {
        Box::pin(async move { self.stop_server().await })
    }

    fn peers(&self) -> Vec<Arc<dyn Peer>> {
        LegacyServer::peers(self)
    }

    fn peer_count(&self) -> usize {
        LegacyServer::peer_count(self)
    }

    fn add_peer(&self, node: Node) {
        LegacyServer::add_peer(self, node);
    }

    fn self_node(&self) -> Node {
        LegacyServer::self_node(self)
    }

    fn known_nodes(&self) -> Vec<Node> {
        LegacyServer::known_nodes(self)
    }
}

/// Owned handle wrapping `Arc<LegacyServer>` that implements [`Server`] (including `start()`).
#[derive(Clone)]
pub struct LegacyServerHandle(pub Arc<LegacyServer>);

impl LegacyServerHandle {
    pub fn new(cfg: LegacyServerConfig) -> Self {
        Self(LegacyServer::new(cfg))
    }

    pub fn inner(&self) -> &Arc<LegacyServer> {
        &self.0
    }
}

impl Server for LegacyServerHandle {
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

    fn known_nodes(&self) -> Vec<Node> {
        self.0.known_nodes()
    }
}

fn try_bind_dual_stack_tcp(port: u16) -> io::Result<TcpListener> {
    let sock = tokio::net::TcpSocket::new_v6()?;
    sock.set_reuseaddr(true)?;
    let addr = SocketAddr::new(IpAddr::V6(Ipv6Addr::UNSPECIFIED), port);
    sock.bind(addr)?;
    sock.listen(1024)
}

async fn bind_tcp_listener(laddr: &str) -> io::Result<TcpListener> {
    if let Some(port) = parse_wildcard_port(laddr) {
        match try_bind_dual_stack_tcp(port) {
            Ok(l) => return Ok(l),
            Err(err) if is_ipv6_unavailable(&err) => {
                return TcpListener::bind(SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), port))
                    .await;
            }
            Err(err) => return Err(err),
        }
    }
    TcpListener::bind(laddr).await
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;
    use std::sync::atomic::{AtomicU32, Ordering};
    use std::time::SystemTime;

    use tokio::net::UdpSocket;
    use zenon_common::cancel::CancellationToken;
    use zenon_common::fs_lock::ScratchDir;

    use super::*;
    use crate::config::generate_key;
    use crate::discover::clock::SystemClock;
    use crate::discover::database::{
        NodeDb, NodeDbLimits, MAX_NODES_PER_IP, NODE_DB_NODE_EXPIRATION,
    };
    use crate::legacy::peer::{DISC_MSG, PING_MSG, PONG_MSG};
    use crate::legacy::rlpx::{make_proto_handshake, new_rlpx_tcp};
    use crate::message::{Msg, MsgReader, MsgWriter};
    use crate::peer_error::decode_disc_reason;

    mod admission;
    mod dialing;
    mod known_nodes;
    mod listening;
    mod panics;
    mod reasons;

    const TEST_TIMEOUT: Duration = Duration::from_secs(5);
    /// Long enough for something that must not happen to happen.
    const QUIET: Duration = Duration::from_millis(50);

    fn config() -> LegacyServerConfig {
        LegacyServerConfig {
            private_key: Some(generate_key()),
            listen_addr: "127.0.0.1:0".into(),
            ..Default::default()
        }
    }

    async fn started(cfg: LegacyServerConfig) -> Arc<LegacyServer> {
        let srv = LegacyServer::new(cfg);
        srv.start_server().await.unwrap();
        srv
    }

    async fn wait_until(what: &str, cond: impl Fn() -> bool) {
        let deadline = Instant::now() + TEST_TIMEOUT;
        while !cond() {
            assert!(Instant::now() < deadline, "timeout: {what}");
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
    }

    type Client = Arc<Rlpx<tokio::net::tcp::OwnedReadHalf, tokio::net::tcp::OwnedWriteHalf>>;

    async fn dial_handshake(
        srv: &LegacyServer,
        srv_key: &SigningKey,
        cli_key: &SigningKey,
        caps: Vec<Cap>,
    ) -> Result<Client, P2pError> {
        let addr = srv.listen_addr().expect("server listening");
        let node = Node::new(privkey_id(srv_key), addr.ip(), addr.port(), addr.port());
        handshake_with(&node, cli_key, caps).await
    }

    /// Dials `node` as `id` and runs both handshakes.
    async fn handshake_with(
        node: &Node,
        id: &SigningKey,
        caps: Vec<Cap>,
    ) -> Result<Client, P2pError> {
        let client = new_rlpx_tcp(TcpStream::connect(node.tcp_addr()).await?);
        client.do_enc_handshake(id, Some(node)).await?;
        let hello = make_proto_handshake(id, BASE_PROTOCOL_VERSION, "probe", caps);
        client.do_proto_handshake(&hello).await?;
        Ok(client)
    }

    /// A TCP and a UDP port with the same number, for a test that needs either of them free later.
    async fn both_ports() -> (TcpListener, UdpSocket) {
        loop {
            let tcp = TcpListener::bind("127.0.0.1:0").await.unwrap();
            if let Ok(udp) = UdpSocket::bind(tcp.local_addr().unwrap()).await {
                return (tcp, udp);
            }
        }
    }

    /// Port of Go `TestStartCleansUpAfterListenFailure` (`p2p/legacy/server_start_test.go`).
    #[tokio::test]
    async fn start_cleans_up_after_listen_failure() {
        let (occupied, udp) = both_ports().await;
        let addr = occupied.local_addr().unwrap();
        drop(udp);

        let srv = LegacyServer::new(LegacyServerConfig {
            private_key: Some(generate_key()),
            name: "start-cleanup-test".into(),
            max_peers: 1,
            discovery: true,
            listen_addr: addr.to_string(),
            ..Default::default()
        });

        assert!(srv.start_server().await.is_err());
        assert!(!srv.is_running());

        // Discovery UDP port MUST be free after failed Start!
        let udp = UdpSocket::bind(addr)
            .await
            .expect("discovery socket still held after failed Start");
        drop(udp);

        // Once TCP port is released, the same server starts cleanly.
        drop(occupied);
        srv.start_server().await.expect("retry Start failed");
        srv.stop_server().await;
    }

    /// Port of go-zenon-v1 `TestLegacyServerProtectsSeedsBeforeNodeDBLoad`: opening the store trims
    /// it, which must not evict a seed that is the oldest identity on a full IP.
    #[tokio::test]
    async fn seeds_are_protected_before_the_node_database_is_loaded() {
        let scratch = ScratchDir::new("p2p_server_seeds").unwrap();
        let dir = scratch.path().join("nodes");
        let dir = dir.to_str().unwrap();
        let open = |per_ip: usize, protected: &[NodeId]| {
            let limits = NodeDbLimits {
                max_nodes_per_ip: per_ip,
                ..NodeDbLimits::default()
            };
            NodeDb::open(dir, Arc::new(SystemClock), limits, protected).unwrap()
        };
        let ip = IpAddr::V4(Ipv4Addr::new(198, 51, 100, 9));
        let start = SystemTime::now() - Duration::from_secs(100);
        let nodes: Vec<Node> = (0..=MAX_NODES_PER_IP)
            .map(|_| Node::new(privkey_id(&generate_key()), ip, 35995, 35995))
            .collect();
        let seed = &nodes[0];
        let db = open(nodes.len(), &[]);
        for (i, n) in nodes.iter().enumerate() {
            let at = start + Duration::from_secs(i as u64);
            db.commit_bond(n, true, Some(at), at).unwrap();
        }
        db.close();

        let srv = LegacyServer::new(LegacyServerConfig {
            private_key: Some(generate_key()),
            discovery: true,
            bootstrap_nodes: vec![seed.clone()],
            node_database: dir.to_owned(),
            listen_addr: "127.0.0.1:0".into(),
            ..Default::default()
        });
        srv.start_server().await.unwrap();
        srv.stop_server().await;

        let db = open(MAX_NODES_PER_IP, &[seed.id]);
        assert!(db.has_bond_with_ip(seed.id, ip, NODE_DB_NODE_EXPIRATION));
        assert_eq!(db.len(), 1 + MAX_NODES_PER_IP);
    }

    /// Port of Go `TestSetupConnPromotesFrameLimit` (`p2p/legacy/rlpx_test.go`).
    #[tokio::test]
    async fn setup_conn_promotes_frame_limit() {
        let srv_key = generate_key();
        let cli_key = generate_key();
        let added = Arc::new(tokio::sync::Notify::new());
        let added_c = Arc::clone(&added);

        let srv = LegacyServer::new(LegacyServerConfig {
            private_key: Some(srv_key.clone()),
            max_peers: 10,
            listen_addr: "127.0.0.1:0".into(),
            new_peer_hook: Some(Arc::new(move |_| {
                let n = Arc::clone(&added_c);
                Box::pin(async move {
                    n.notify_one();
                })
            })),
            ..Default::default()
        });

        let added_fut = added.notified();
        tokio::pin!(added_fut);
        added_fut.as_mut().enable();

        srv.start_server().await.unwrap();
        let cli = dial_handshake(&srv, &srv_key, &cli_key, vec![])
            .await
            .unwrap();
        tokio::time::timeout(TEST_TIMEOUT, added_fut).await.unwrap();

        cli.raise_frame_limit();
        let big = vec![0x42u8; 4096];
        cli.write_msg(Msg::from_bytes(PING_MSG, big)).await.unwrap();

        loop {
            let mut msg = tokio::time::timeout(TEST_TIMEOUT, cli.read_msg())
                .await
                .unwrap()
                .expect("server dropped us after 4 KiB frame");
            match msg.code {
                PONG_MSG => break,
                DISC_MSG => {
                    let r = decode_disc_reason(&msg.read_all()).unwrap_or(DiscReason::REQUESTED);
                    panic!("server disconnected after 4 KiB frame: {r}");
                }
                _ => {
                    let _ = msg.discard();
                }
            }
        }
        srv.stop_server().await;
    }

    /// Port of Go `TestStopWaitsForGatedRunPeer` & `TestStopIsIdempotentAndConcurrent`
    /// (`p2p/legacy/shutdown_test.go`).
    #[tokio::test]
    async fn stop_waits_for_gated_run_peer_and_is_idempotent_concurrent() {
        let srv_key = generate_key();
        let cli_key = generate_key();
        let entered = Arc::new(tokio::sync::Notify::new());
        let gate = CancellationToken::new();

        let entered_c = Arc::clone(&entered);
        let gate_c = gate.clone();
        let srv = LegacyServer::new(LegacyServerConfig {
            private_key: Some(srv_key.clone()),
            max_peers: 1,
            listen_addr: "127.0.0.1:0".into(),
            new_peer_hook: Some(Arc::new(move |_| {
                let e = Arc::clone(&entered_c);
                let g = gate_c.clone();
                Box::pin(async move {
                    e.notify_one();
                    g.cancelled().await;
                })
            })),
            ..Default::default()
        });

        let entered_fut = entered.notified();
        tokio::pin!(entered_fut);
        entered_fut.as_mut().enable();

        srv.start_server().await.unwrap();
        let _cli = dial_handshake(&srv, &srv_key, &cli_key, vec![])
            .await
            .unwrap();
        tokio::time::timeout(TEST_TIMEOUT, entered_fut)
            .await
            .unwrap();

        let mut stops = Vec::new();
        for _ in 0..3 {
            let s = Arc::clone(&srv);
            stops.push(tokio::spawn(async move {
                s.stop_server().await;
            }));
        }
        tokio::time::sleep(Duration::from_millis(80)).await;
        for (i, h) in stops.iter().enumerate() {
            assert!(
                !h.is_finished(),
                "Stop call {i} returned while peer was held in hook"
            );
        }

        gate.cancel();
        for h in stops {
            tokio::time::timeout(TEST_TIMEOUT, h)
                .await
                .unwrap()
                .unwrap();
        }
        // Idempotent extra stop
        srv.stop_server().await;
    }

    /// Port of Go `TestSameIdentityReconnectDuringGatedCleanup` (`p2p/legacy/shutdown_test.go`).
    #[tokio::test]
    async fn same_identity_reconnect_during_gated_cleanup() {
        let srv_key = generate_key();
        let cli_key = generate_key();
        let registry: Arc<Mutex<HashSet<NodeId>>> = Arc::new(Mutex::new(HashSet::new()));
        let stale = Arc::new(AtomicU32::new(0));
        let runs = Arc::new(AtomicU32::new(0));
        let gate = CancellationToken::new();
        let at_gate = Arc::new(tokio::sync::Notify::new());

        let reg_c = Arc::clone(&registry);
        let stale_c = Arc::clone(&stale);
        let runs_c = Arc::clone(&runs);
        let gate_c = gate.clone();
        let at_gate_c = Arc::clone(&at_gate);

        let proto = Protocol {
            name: "zen".into(),
            version: 1,
            length: 1,
            run: Arc::new(move |peer, rw| {
                let reg = Arc::clone(&reg_c);
                let stale = Arc::clone(&stale_c);
                let runs = Arc::clone(&runs_c);
                let gate = gate_c.clone();
                let at_gate = Arc::clone(&at_gate_c);
                Box::pin(async move {
                    let id = peer.id();
                    {
                        let mut g = reg.lock();
                        if g.contains(&id) {
                            stale.store(1, Ordering::Release);
                        }
                        g.insert(id);
                    }
                    let first = runs.fetch_add(1, Ordering::AcqRel) == 0;
                    while rw.read_msg().await.is_ok() {}
                    if first {
                        at_gate.notify_one();
                        gate.cancelled().await;
                    }
                    reg.lock().remove(&id);
                    Err(P2pError::other("done"))
                })
            }),
        };

        let srv = LegacyServer::new(LegacyServerConfig {
            private_key: Some(srv_key.clone()),
            max_peers: 2,
            listen_addr: "127.0.0.1:0".into(),
            protocols: vec![proto],
            ..Default::default()
        });
        srv.start_server().await.unwrap();

        let caps = vec![Cap::new("zen", 1)];
        let cli_id = privkey_id(&cli_key);

        let at_gate_fut = at_gate.notified();
        tokio::pin!(at_gate_fut);
        at_gate_fut.as_mut().enable();

        let first = dial_handshake(&srv, &srv_key, &cli_key, caps.clone())
            .await
            .unwrap();
        let deadline = tokio::time::Instant::now() + TEST_TIMEOUT;
        while !registry.lock().contains(&cli_id) {
            assert!(tokio::time::Instant::now() < deadline);
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        first.close(None).await;
        tokio::time::timeout(TEST_TIMEOUT, at_gate_fut)
            .await
            .unwrap();

        // While cleanup is gated, reconnect must either be rejected as AlreadyConnected
        // or never observe stale registration.
        if let Err(err) = dial_handshake(&srv, &srv_key, &cli_key, caps.clone()).await {
            assert_eq!(
                err.to_string(),
                DiscReason::ALREADY_CONNECTED.to_string(),
                "err={err}"
            );
        }
        assert_eq!(stale.load(Ordering::Acquire), 0);

        gate.cancel();
        let deadline = tokio::time::Instant::now() + TEST_TIMEOUT;
        while srv.peer_count() != 0 || registry.lock().contains(&cli_id) {
            assert!(tokio::time::Instant::now() < deadline);
            tokio::time::sleep(Duration::from_millis(5)).await;
        }

        let _third = dial_handshake(&srv, &srv_key, &cli_key, caps)
            .await
            .expect("reconnect after cleanup must succeed");
        let deadline = tokio::time::Instant::now() + TEST_TIMEOUT;
        while !registry.lock().contains(&cli_id) {
            assert!(tokio::time::Instant::now() < deadline);
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert_eq!(stale.load(Ordering::Acquire), 0);
        srv.stop_server().await;
    }

    /// M1 + L5: Wildcard TCP listener binds dual-stack `[::]:port` (`IPV6_V6ONLY = 0`),
    /// accepts both IPv6 `[::1]` and IPv4 `127.0.0.1` RLPx clients, renders `Self()` as
    /// `@[::]:port`, and sorts negotiated `peer.caps()` in place.
    #[tokio::test]
    async fn wildcard_tcp_listener_dual_stack_and_sorts_peer_caps() {
        let srv_key = generate_key();
        let srv = LegacyServer::new(LegacyServerConfig {
            private_key: Some(srv_key.clone()),
            name: "dual-stack-legacy".into(),
            max_peers: 4,
            listen_addr: "0.0.0.0:0".into(),
            ..Default::default()
        });
        srv.start_server().await.unwrap();
        let self_node = srv.self_node();
        let port = self_node.tcp;
        assert_ne!(port, 0);

        let connect_and_handshake = |addr: SocketAddr, srv_key: SigningKey, caps: Vec<Cap>| async move {
            let cli_key = generate_key();
            let stream = TcpStream::connect(addr).await.unwrap();
            let rlpx = crate::legacy::rlpx::new_rlpx_tcp(stream);
            let target = Node::new(privkey_id(&srv_key), addr.ip(), 0, addr.port());
            rlpx.do_enc_handshake(&cli_key, Some(&target))
                .await
                .unwrap();
            let hs = ProtoHandshake {
                version: BASE_PROTOCOL_VERSION,
                name: "dual-stack-cli".into(),
                caps,
                listen_port: 0,
                id: privkey_id(&cli_key),
            };
            rlpx.do_proto_handshake(&hs).await.unwrap();
            (privkey_id(&cli_key), rlpx)
        };

        let unsorted = vec![
            Cap::new("znn", 61),
            Cap::new("eth", 62),
            Cap::new("eth", 61),
        ];
        let expected_sorted = vec![
            Cap::new("eth", 61),
            Cap::new("eth", 62),
            Cap::new("znn", 61),
        ];

        assert!(
            self_node
                .to_string()
                .ends_with(&format!("@127.0.0.1:{port}")),
            "unexpected Self() enode: {self_node}"
        );
        let mut clients = Vec::new();
        if srv.listen_addr().unwrap().is_ipv6() {
            let v6_addr = SocketAddr::new(IpAddr::V6(Ipv6Addr::LOCALHOST), port);
            clients.push(connect_and_handshake(v6_addr, srv_key.clone(), unsorted.clone()).await);
        }

        let v4_addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), port);
        clients.push(connect_and_handshake(v4_addr, srv_key.clone(), unsorted).await);

        let want_count = clients.len();
        let deadline = tokio::time::Instant::now() + TEST_TIMEOUT;
        while srv.peer_count() < want_count {
            assert!(tokio::time::Instant::now() < deadline);
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        for peer in srv.peers() {
            assert_eq!(peer.caps(), expected_sorted);
        }

        for (_, cli) in clients {
            cli.close(None).await;
        }
        srv.stop_server().await;
    }
}
