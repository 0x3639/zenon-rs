//! Legacy devp2p/RLPx TCP server, listener, handshaking, and actor peer loop
//! (`p2p/legacy/server.go`).
//!
//! Locking discipline (`OWNERSHIP.tsv` row 36):
//! - `lifecycle` (`tokio::sync::Mutex`) serializes `start()` and `stop()` transitions only.
//! - `stop()` releases `lifecycle` before awaiting `loop_tasks` drain so concurrent callers
//!   and callbacks reading `self_node()` / `peers()` never deadlock.
//! - The actor `run` task owns mutable peer table updates and publishes snapshots for
//!   lock-free synchronous `peers()` / `peer_count()`.

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::io;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use k256::ecdsa::SigningKey;
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{mpsc, oneshot, Mutex as AsyncMutex, Semaphore};

use zenon_common::cancel::CancellationToken;
use zenon_common::logs::targets;
use zenon_common::sync::RwLock;
use zenon_common::{zdebug, zinfo, zwarn};

use super::dial::{CompletedTask, DialState, DialTask, LOOKUP_INTERVAL};
use super::metrics::{MeteredStream, TrafficMeters};
use super::nat::{self, Nat};
use super::peer::{count_matching_protocols, LegacyPeer, ProtoHandshake, BASE_PROTOCOL_VERSION};
use super::rlpx::Rlpx;
use crate::discover::node::normalize_ip;
use crate::discover::table::TaskCounter;
use crate::discover::udp::{is_ipv6_unavailable, parse_wildcard_port};
use crate::discover::{listen_udp, privkey_id, Node, NodeId, Table};
use crate::message::{BoxFuture, MsgReadWriter};
use crate::peer::{Peer, RemoteAddr};
use crate::peer_error::{DiscReason, P2pError};
use crate::protocol::{sort_caps_by_name_and_version, Protocol};
use crate::server::Server;

pub const DEFAULT_DIAL_TIMEOUT: Duration = Duration::from_secs(15);
pub const MAX_ACCEPT_CONNS: usize = 50;
pub const MAX_ACTIVE_DIAL_TASKS: usize = 16;
pub const FRAME_READ_TIMEOUT: Duration = Duration::from_secs(30);
pub const FRAME_WRITE_TIMEOUT: Duration = Duration::from_secs(20);

/// Connection classification flags (`legacy.connFlag`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ConnFlag(u8);

impl ConnFlag {
    pub const DYN_DIALED: Self = Self(1 << 0);
    pub const STATIC_DIALED: Self = Self(1 << 1);
    pub const INBOUND: Self = Self(1 << 2);
    pub const TRUSTED: Self = Self(1 << 3);

    pub const fn contains(self, other: Self) -> bool {
        (self.0 & other.0) != 0
    }

    pub const fn union(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }
}

impl fmt::Display for ConnFlag {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut parts = Vec::new();
        if self.contains(Self::TRUSTED) {
            parts.push("trusted");
        }
        if self.contains(Self::DYN_DIALED) {
            parts.push("dyn dial");
        }
        if self.contains(Self::STATIC_DIALED) {
            parts.push("static dial");
        }
        if self.contains(Self::INBOUND) {
            parts.push("inbound");
        }
        f.write_str(&parts.join(" "))
    }
}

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
    /// (`10 MiB + 9`). Called by `setup_conn` after handshake & identity verification succeed.
    fn raise_frame_limit(&self);

    fn close(&self, err: Option<P2pError>) -> BoxFuture<'_, ()>;
}

/// Active connection metadata gathered across encryption and protocol handshakes (`legacy.conn`).
pub struct Conn {
    pub transport: Arc<dyn Transport>,
    pub flags: ConnFlag,
    pub id: NodeId,
    pub caps: Vec<crate::protocol::Cap>,
    pub name: String,
    pub remote_addr: RemoteAddr,
    pub local_addr: RemoteAddr,
}

impl Conn {
    pub fn is(&self, flag: ConnFlag) -> bool {
        self.flags.contains(flag)
    }
}

struct CheckpointReq {
    conn: Conn,
    reply: oneshot::Sender<(Conn, Result<(), P2pError>)>,
}

pub type NewPeerHook = Arc<dyn Fn(Arc<LegacyPeer>) -> BoxFuture<'static, ()> + Send + Sync>;

/// Configuration for [`LegacyServer`] (`legacy.Server` config fields).
#[derive(Clone)]
pub struct LegacyServerConfig {
    pub private_key: Option<SigningKey>,
    pub max_peers: usize,
    pub min_connected_peers: usize,
    pub max_pending_peers: usize,
    pub discovery: bool,
    pub name: String,
    pub bootstrap_nodes: Vec<Node>,
    pub static_nodes: Vec<Node>,
    pub trusted_nodes: Vec<Node>,
    pub node_database: String,
    pub protocols: Vec<Protocol>,
    pub listen_addr: String,
    pub nat: Option<Arc<dyn Nat>>,
    pub dial_timeout: Duration,
    pub no_dial: bool,
    pub new_peer_hook: Option<NewPeerHook>,
}

impl Default for LegacyServerConfig {
    fn default() -> Self {
        Self {
            private_key: None,
            max_peers: 60,
            min_connected_peers: 16,
            max_pending_peers: 10,
            discovery: false,
            name: String::new(),
            bootstrap_nodes: Vec::new(),
            static_nodes: Vec::new(),
            trusted_nodes: Vec::new(),
            node_database: String::new(),
            protocols: Vec::new(),
            listen_addr: String::new(),
            nat: None,
            dial_timeout: DEFAULT_DIAL_TIMEOUT,
            no_dial: false,
            new_peer_hook: None,
        }
    }
}

struct ActiveRunState {
    quit: CancellationToken,
    ntab: Option<Arc<Table>>,
    our_handshake: ProtoHandshake,
    addstatic_tx: mpsc::UnboundedSender<Node>,
    posthandshake_tx: mpsc::Sender<CheckpointReq>,
    addpeer_tx: mpsc::Sender<CheckpointReq>,
    delpeer_tx: mpsc::UnboundedSender<Arc<LegacyPeer>>,
    tasks: Arc<TaskCounter>,
}

/// Legacy devp2p/RLPx P2P server (`OWNERSHIP.tsv` row 36, `legacy.Server`).
pub struct LegacyServer {
    cfg: LegacyServerConfig,
    lifecycle: AsyncMutex<()>,
    running: AtomicBool,
    active: RwLock<Option<Arc<ActiveRunState>>>,
    /// Tracks the latest `TaskCounter` across `stop()` calls so concurrent callers all wait.
    draining_tasks: RwLock<Option<Arc<TaskCounter>>>,
    peers_snapshot: RwLock<HashMap<NodeId, Arc<LegacyPeer>>>,
    self_node_cache: RwLock<Option<Node>>,
    bound_listen_addr: RwLock<Option<SocketAddr>>,
    last_lookup: AsyncMutex<Option<Instant>>,
    meters: Arc<TrafficMeters>,
}

impl LegacyServer {
    pub fn new(cfg: LegacyServerConfig) -> Arc<Self> {
        Arc::new(Self {
            cfg,
            lifecycle: AsyncMutex::new(()),
            running: AtomicBool::new(false),
            active: RwLock::new(None),
            draining_tasks: RwLock::new(None),
            peers_snapshot: RwLock::new(HashMap::new()),
            self_node_cache: RwLock::new(None),
            bound_listen_addr: RwLock::new(None),
            last_lookup: AsyncMutex::new(None),
            meters: TrafficMeters::new(),
        })
    }

    pub fn listen_addr(&self) -> Option<SocketAddr> {
        *self.bound_listen_addr.read()
    }

    pub fn is_running(&self) -> bool {
        self.running.load(Ordering::Acquire)
    }

    pub(crate) async fn quit_cancelled(&self) {
        let token = self.active.read().as_ref().map(|a| a.quit.clone());
        if let Some(tok) = token {
            tok.cancelled().await;
        }
    }

    /// Starts the legacy devp2p/RLPx server (`legacy.Server.Start`).
    ///
    /// On failure at any step (e.g. TCP listen after discovery already opened), cleans up
    /// all opened resources and resets `running = false` so the caller can retry.
    pub async fn start_server(self: &Arc<Self>) -> Result<(), P2pError> {
        let _guard = self.lifecycle.lock().await;
        if self.running.load(Ordering::Acquire) {
            return Err(P2pError::ServerAlreadyRunning);
        }
        let Some(ref priv_key) = self.cfg.private_key else {
            return Err(P2pError::other(
                "Server.PrivateKey must be set to a non-nil key",
            ));
        };

        self.running.store(true, Ordering::Release);
        zinfo!(target: targets::P2P, "Starting legacy devp2p Server");

        let mut ntab: Option<Arc<Table>> = None;
        if self.cfg.discovery {
            match listen_udp(
                priv_key.clone(),
                &self.cfg.listen_addr,
                self.cfg.nat.clone(),
                &self.cfg.node_database,
                &self.cfg.bootstrap_nodes,
            )
            .await
            {
                Ok(tab) => ntab = Some(tab),
                Err(err) => {
                    self.running.store(false, Ordering::Release);
                    return Err(err);
                }
            }
        }

        let listener = if !self.cfg.listen_addr.is_empty() {
            match bind_tcp_listener(&self.cfg.listen_addr).await {
                Ok(l) => Some(l),
                Err(err) => {
                    // Unwind discovery socket cleanly before returning error!
                    if let Some(tab) = ntab.take() {
                        tab.close().await;
                    }
                    self.running.store(false, Ordering::Release);
                    return Err(P2pError::Io(err));
                }
            }
        } else {
            None
        };

        let bound_addr = match listener.as_ref() {
            Some(l) => match l.local_addr() {
                Ok(addr) => Some(addr),
                Err(err) => {
                    if let Some(tab) = ntab.take() {
                        tab.close().await;
                    }
                    self.running.store(false, Ordering::Release);
                    return Err(P2pError::Io(err));
                }
            },
            None => None,
        };
        *self.bound_listen_addr.write() = bound_addr;

        // Compute cached `self_node` snapshot.
        let self_node = if let Some(ref tab) = ntab {
            tab.self_node().clone()
        } else if let Some(addr) = bound_addr {
            Node::new(privkey_id(priv_key), addr.ip(), 0, addr.port())
        } else {
            Node::new(
                privkey_id(priv_key),
                IpAddr::V4(Ipv4Addr::UNSPECIFIED),
                0,
                0,
            )
        };
        *self.self_node_cache.write() = Some(self_node);

        let our_handshake = ProtoHandshake {
            version: BASE_PROTOCOL_VERSION,
            name: self.cfg.name.clone(),
            caps: self.cfg.protocols.iter().map(Protocol::cap).collect(),
            listen_port: 0,
            id: privkey_id(priv_key),
        };

        let quit = CancellationToken::new();
        let (addstatic_tx, addstatic_rx) = mpsc::unbounded_channel();
        let (posthandshake_tx, posthandshake_rx) = mpsc::channel(64);
        let (addpeer_tx, addpeer_rx) = mpsc::channel(64);
        let (delpeer_tx, delpeer_rx) = mpsc::unbounded_channel();
        let tasks = TaskCounter::new();

        let dyn_peers = if self.cfg.discovery {
            self.cfg.min_connected_peers
        } else {
            0
        };
        let dialstate = DialState::new(&self.cfg.static_nodes, ntab.clone(), dyn_peers);

        let state = Arc::new(ActiveRunState {
            quit: quit.clone(),
            ntab: ntab.clone(),
            our_handshake,
            addstatic_tx,
            posthandshake_tx,
            addpeer_tx,
            delpeer_tx,
            tasks: Arc::clone(&tasks),
        });
        *self.active.write() = Some(Arc::clone(&state));
        *self.draining_tasks.write() = Some(Arc::clone(&tasks));

        // Start TCP listener loop + optional TCP NAT mapping.
        if let Some(tcp_listener) = listener {
            let srv = Arc::clone(self);
            let quit_l = quit.clone();
            let guard = tasks.guard();
            tokio::spawn(async move {
                let _g = guard;
                srv.listen_loop(tcp_listener, quit_l).await;
            });

            if let Some(laddr) = bound_addr {
                if !laddr.ip().is_loopback() {
                    if let Some(ref natm) = self.cfg.nat {
                        let natm = Arc::clone(natm);
                        let quit_n = quit.clone();
                        let port = laddr.port();
                        let guard = tasks.guard();
                        tokio::spawn(async move {
                            let _g = guard;
                            nat::map(natm, quit_n, "tcp", port, port, "ethereum p2p").await;
                        });
                    }
                }
            }
        }

        // Start main actor run loop.
        {
            let srv = Arc::clone(self);
            let guard = tasks.guard();
            tokio::spawn(async move {
                let _g = guard;
                srv.run_loop(
                    state,
                    dialstate,
                    addstatic_rx,
                    posthandshake_rx,
                    addpeer_rx,
                    delpeer_rx,
                )
                .await;
            });
        }

        Ok(())
    }

    /// Stops the server and awaits full shutdown of all listeners, dialers, and peers
    /// (`legacy.Server.Stop`). Safe to call repeatedly or concurrently.
    pub async fn stop_server(&self) {
        let drain = {
            let _guard = self.lifecycle.lock().await;
            if self.running.swap(false, Ordering::AcqRel) {
                if let Some(st) = self.active.read().clone() {
                    st.quit.cancel();
                }
            }
            self.draining_tasks.read().clone()
        };

        // Wait OUTSIDE `lifecycle` lock so callbacks/concurrent `stop()` never deadlock.
        if let Some(tasks) = drain {
            tasks.wait().await;
        }
    }

    async fn listen_loop(self: Arc<Self>, listener: TcpListener, quit: CancellationToken) {
        let tokens = if self.cfg.max_pending_peers > 0 {
            self.cfg.max_pending_peers
        } else {
            MAX_ACCEPT_CONNS
        };
        let slots = Arc::new(Semaphore::new(tokens));
        let tasks = match self.active.read().clone() {
            Some(st) => Arc::clone(&st.tasks),
            None => return,
        };

        loop {
            let permit = tokio::select! {
                biased;
                _ = quit.cancelled() => return,
                p = Arc::clone(&slots).acquire_owned() => match p {
                    Ok(p) => p,
                    Err(_) => return,
                },
            };

            let accepted = tokio::select! {
                biased;
                _ = quit.cancelled() => return,
                res = listener.accept() => res,
            };

            let (stream, remote_sa) = match accepted {
                Ok(pair) => pair,
                Err(_) => return,
            };
            let _ = stream.set_nodelay(true);
            let remote_sa = SocketAddr::new(normalize_ip(remote_sa.ip()), remote_sa.port());
            let local_sa = stream
                .local_addr()
                .map(|sa| SocketAddr::new(normalize_ip(sa.ip()), sa.port()))
                .unwrap_or_else(|_| SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), 0));

            let srv = Arc::clone(&self);
            let guard = tasks.guard();
            tokio::spawn(async move {
                let _g = guard;
                let _p = permit;
                let metered = MeteredStream::new(stream, Arc::clone(&srv.meters), true);
                let (r, w) = tokio::io::split(metered);
                let transport = Rlpx::new(r, w) as Arc<dyn Transport>;
                srv.setup_conn(
                    transport,
                    ConnFlag::INBOUND,
                    None,
                    RemoteAddr::Tcp(remote_sa),
                    RemoteAddr::Tcp(local_sa),
                )
                .await;
            });
        }
    }

    pub(crate) async fn dial_node(self: &Arc<Self>, flags: ConnFlag, dest: Node) {
        let addr = dest.tcp_addr();
        let quit = match self.active.read().clone() {
            Some(st) => st.quit.clone(),
            None => return,
        };
        let connect_res = tokio::select! {
            biased;
            _ = quit.cancelled() => return,
            res = tokio::time::timeout(self.cfg.dial_timeout, TcpStream::connect(addr)) => res,
        };
        let Ok(Ok(stream)) = connect_res else {
            return;
        };
        let _ = stream.set_nodelay(true);
        let local_sa = stream
            .local_addr()
            .unwrap_or_else(|_| SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), 0));
        let metered = MeteredStream::new(stream, Arc::clone(&self.meters), false);
        let (r, w) = tokio::io::split(metered);
        let transport = Rlpx::new(r, w) as Arc<dyn Transport>;
        self.setup_conn(
            transport,
            flags,
            Some(&dest),
            RemoteAddr::Tcp(addr),
            RemoteAddr::Tcp(local_sa),
        )
        .await;
    }

    pub(crate) async fn run_discover_task(&self, bootstrap: bool) -> Vec<Node> {
        let (ntab, quit) = match self.active.read().clone() {
            Some(st) => (st.ntab.clone(), st.quit.clone()),
            None => return Vec::new(),
        };
        let Some(tab) = ntab else {
            return Vec::new();
        };
        if bootstrap {
            tab.bootstrap().await;
            return Vec::new();
        }
        {
            let mut last = self.last_lookup.lock().await;
            if let Some(prev) = *last {
                let next = prev + LOOKUP_INTERVAL;
                let now = Instant::now();
                if now < next {
                    tokio::select! {
                        _ = tokio::time::sleep(next - now) => {}
                        _ = quit.cancelled() => return Vec::new(),
                    }
                }
            }
            *last = Some(Instant::now());
        }
        let target = super::dial::random_node_id();
        tab.lookup(target, false).await
    }

    /// Runs encryption + protocol handshakes and checkpoints admission with the actor loop
    /// (`legacy.Server.setupConn`).
    pub async fn setup_conn(
        &self,
        transport: Arc<dyn Transport>,
        flags: ConnFlag,
        dial_dest: Option<&Node>,
        remote_addr: RemoteAddr,
        local_addr: RemoteAddr,
    ) {
        if !self.running.load(Ordering::Acquire) {
            transport.close(Some(P2pError::ServerStopped)).await;
            return;
        }
        let Some(state) = self.active.read().clone() else {
            transport.close(Some(P2pError::ServerStopped)).await;
            return;
        };
        let Some(ref priv_key) = self.cfg.private_key else {
            transport.close(Some(P2pError::ServerStopped)).await;
            return;
        };

        // 1. Encryption handshake
        let remote_id = match transport.do_enc_handshake(priv_key, dial_dest).await {
            Ok(id) => id,
            Err(err) => {
                transport.close(Some(err)).await;
                return;
            }
        };
        if let Some(dest) = dial_dest {
            if remote_id != dest.id {
                transport
                    .close(Some(P2pError::Disc(DiscReason::UNEXPECTED_IDENTITY)))
                    .await;
                return;
            }
        }

        let conn = Conn {
            transport: Arc::clone(&transport),
            flags,
            id: remote_id,
            caps: Vec::new(),
            name: String::new(),
            remote_addr,
            local_addr,
        };

        // 2. Post-encryption checkpoint
        let mut conn = match self
            .checkpoint(conn, &state.posthandshake_tx, &state.quit)
            .await
        {
            Ok(c) => c,
            Err(err) => {
                transport.close(Some(err)).await;
                return;
            }
        };

        // 3. Protocol handshake
        let phs = match transport.do_proto_handshake(&state.our_handshake).await {
            Ok(h) => h,
            Err(err) => {
                transport.close(Some(err)).await;
                return;
            }
        };
        if phs.id != conn.id {
            transport
                .close(Some(P2pError::Disc(DiscReason::UNEXPECTED_IDENTITY)))
                .await;
            return;
        }
        conn.caps = phs.caps;
        sort_caps_by_name_and_version(&mut conn.caps);
        conn.name = phs.name;

        // 4. Promote frame limit AFTER handshakes + identity checks succeed, BEFORE addpeer!
        transport.raise_frame_limit();

        // 5. Admission checkpoint
        if let Err(err) = self.checkpoint(conn, &state.addpeer_tx, &state.quit).await {
            transport.close(Some(err)).await;
        }
    }

    async fn checkpoint(
        &self,
        conn: Conn,
        stage: &mpsc::Sender<CheckpointReq>,
        quit: &CancellationToken,
    ) -> Result<Conn, P2pError> {
        let (tx, rx) = oneshot::channel();
        let req = CheckpointReq { conn, reply: tx };
        let sent = tokio::select! {
            biased;
            _ = quit.cancelled() => false,
            res = stage.send(req) => res.is_ok(),
        };
        if !sent {
            return Err(P2pError::ServerStopped);
        }
        tokio::select! {
            biased;
            _ = quit.cancelled() => Err(P2pError::ServerStopped),
            res = rx => match res {
                Ok((c, Ok(()))) => Ok(c),
                Ok((_, Err(err))) => Err(err),
                Err(_) => Err(P2pError::ServerStopped),
            },
        }
    }

    async fn run_loop(
        self: Arc<Self>,
        state: Arc<ActiveRunState>,
        mut dialstate: DialState,
        mut addstatic_rx: mpsc::UnboundedReceiver<Node>,
        mut posthandshake_rx: mpsc::Receiver<CheckpointReq>,
        mut addpeer_rx: mpsc::Receiver<CheckpointReq>,
        mut delpeer_rx: mpsc::UnboundedReceiver<Arc<LegacyPeer>>,
    ) {
        let mut peers: HashMap<NodeId, Arc<LegacyPeer>> = HashMap::new();
        let trusted: HashSet<NodeId> = self.cfg.trusted_nodes.iter().map(|n| n.id).collect();
        let (taskdone_tx, mut taskdone_rx) = mpsc::channel::<CompletedTask>(MAX_ACTIVE_DIAL_TASKS);
        let mut running_tasks: Vec<u64> = Vec::new();
        let mut queued_tasks: Vec<DialTask> = Vec::new();

        let start_tasks = |ts: Vec<DialTask>,
                           running_tasks: &mut Vec<u64>,
                           srv: &Arc<LegacyServer>,
                           tasks_counter: &Arc<TaskCounter>,
                           done_tx: &mpsc::Sender<CompletedTask>|
         -> Vec<DialTask> {
            let mut rest = Vec::new();
            for t in ts {
                if running_tasks.len() < MAX_ACTIVE_DIAL_TASKS {
                    running_tasks.push(t.task_id());
                    let srv_c = Arc::clone(srv);
                    let guard = tasks_counter.guard();
                    let tx = done_tx.clone();
                    tokio::spawn(async move {
                        let _g = guard;
                        let completed = t.execute(srv_c).await;
                        let _ = tx.send(completed).await;
                    });
                } else {
                    rest.push(t);
                }
            }
            rest
        };

        loop {
            let now = Instant::now();
            // Schedule outbound dial/discovery tasks when running (matching Go
            // `legacy/server.go:scheduleTasks`, which does not suppress static/added dials
            // on `no_dial`).
            if self.running.load(Ordering::Acquire) {
                let q = std::mem::take(&mut queued_tasks);
                queued_tasks =
                    start_tasks(q, &mut running_tasks, &self, &state.tasks, &taskdone_tx);
                if running_tasks.len() < MAX_ACTIVE_DIAL_TASKS {
                    let nt = dialstate.new_tasks(
                        running_tasks.len() + queued_tasks.len(),
                        &peers,
                        Instant::now(),
                    );
                    let rem =
                        start_tasks(nt, &mut running_tasks, &self, &state.tasks, &taskdone_tx);
                    queued_tasks.extend(rem);
                }
            }

            tokio::select! {
                _ = state.quit.cancelled() => {
                    zdebug!(target: targets::P2P, "legacy server run loop spinning down");
                    break;
                }
                Some(n) = addstatic_rx.recv() => {
                    dialstate.add_static(n);
                }
                Some(completed) = taskdone_rx.recv() => {
                    let tid = completed.task_id();
                    dialstate.task_done(completed, now);
                    if let Some(pos) = running_tasks.iter().position(|&id| id == tid) {
                        running_tasks.remove(pos);
                    }
                }
                Some(mut req) = posthandshake_rx.recv() => {
                    if trusted.contains(&req.conn.id) {
                        req.conn.flags = req.conn.flags.union(ConnFlag::TRUSTED);
                    }
                    let check = self.enc_handshake_checks(&peers, &req.conn);
                    let _ = req.reply.send((req.conn, check));
                }
                Some(req) = addpeer_rx.recv() => {
                    let check = self.proto_handshake_checks(&peers, &req.conn);
                    if let Err(err) = check {
                        let _ = req.reply.send((req.conn, Err(err)));
                    } else {
                        let conn_id = req.conn.id;
                        let conn_arc = Arc::new(req.conn);
                        let peer = LegacyPeer::new(Arc::clone(&conn_arc), &self.cfg.protocols);
                        peers.insert(conn_id, Arc::clone(&peer));
                        self.peers_snapshot.write().insert(conn_id, Arc::clone(&peer));

                        let srv_c = Arc::clone(&self);
                        let del_tx = state.delpeer_tx.clone();
                        let guard = state.tasks.guard();
                        tokio::spawn(async move {
                            let _g = guard;
                            if let Some(ref hook) = srv_c.cfg.new_peer_hook {
                                hook(Arc::clone(&peer)).await;
                            }
                            let reason = peer.run().await;
                            zdebug!(target: targets::P2P, peer = %peer, reason = %reason, "Removed legacy peer");
                            let _ = del_tx.send(peer);
                        });

                        // Signal admission success (reply carries dummy/empty conn unused by caller).
                        let dummy = Conn {
                            transport: Arc::clone(&conn_arc.transport),
                            flags: conn_arc.flags,
                            id: conn_arc.id,
                            caps: Vec::new(),
                            name: String::new(),
                            remote_addr: conn_arc.remote_addr.clone(),
                            local_addr: conn_arc.local_addr.clone(),
                        };
                        let _ = req.reply.send((dummy, Ok(())));
                    }
                }
                Some(p) = delpeer_rx.recv() => {
                    peers.remove(&p.id());
                    self.peers_snapshot.write().remove(&p.id());
                }
            }
        }

        // Disconnect all peers.
        for p in peers.values() {
            p.disconnect(DiscReason::QUITTING);
        }

        // Close discovery table if running.
        if let Some(ref tab) = state.ntab {
            tab.close().await;
        }

        // Wait for all active peers to finish disconnecting and unregister.
        while !peers.is_empty() {
            match delpeer_rx.recv().await {
                Some(p) => {
                    peers.remove(&p.id());
                    self.peers_snapshot.write().remove(&p.id());
                }
                None => break,
            }
        }
        self.peers_snapshot.write().clear();
    }

    fn proto_handshake_checks(
        &self,
        peers: &HashMap<NodeId, Arc<LegacyPeer>>,
        c: &Conn,
    ) -> Result<(), P2pError> {
        if !self.cfg.protocols.is_empty()
            && count_matching_protocols(&self.cfg.protocols, &c.caps) == 0
        {
            return Err(P2pError::Disc(DiscReason::USELESS_PEER));
        }
        self.enc_handshake_checks(peers, c)
    }

    fn enc_handshake_checks(
        &self,
        peers: &HashMap<NodeId, Arc<LegacyPeer>>,
        c: &Conn,
    ) -> Result<(), P2pError> {
        if !c.is(ConnFlag::TRUSTED.union(ConnFlag::STATIC_DIALED))
            && peers.len() >= self.cfg.max_peers
        {
            return Err(P2pError::Disc(DiscReason::TOO_MANY_PEERS));
        }
        if peers.contains_key(&c.id) {
            return Err(P2pError::Disc(DiscReason::ALREADY_CONNECTED));
        }
        if c.id == self.self_node().id {
            return Err(P2pError::Disc(DiscReason::SELF));
        }
        Ok(())
    }
    pub fn peers(&self) -> Vec<Arc<dyn Peer>> {
        self.peers_snapshot
            .read()
            .values()
            .map(|p| Arc::clone(p) as Arc<dyn Peer>)
            .collect()
    }

    pub fn peer_count(&self) -> usize {
        self.peers_snapshot.read().len()
    }

    pub fn add_peer(&self, node: Node) {
        if let Some(st) = self.active.read().as_ref() {
            let _ = st.addstatic_tx.send(node);
        } else {
            zwarn!(target: targets::P2P, node = %node, "AddPeer called on stopped legacy server; ignoring");
        }
    }

    pub fn self_node(&self) -> Node {
        if !self.running.load(Ordering::Acquire) {
            return Node::new(NodeId::ZERO, IpAddr::V4(Ipv4Addr::UNSPECIFIED), 0, 0);
        }
        self.self_node_cache
            .read()
            .clone()
            .unwrap_or_else(|| Node::new(NodeId::ZERO, IpAddr::V4(Ipv4Addr::UNSPECIFIED), 0, 0))
    }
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
    use std::sync::atomic::AtomicU32;
    use std::time::SystemTime;

    use zenon_common::fs_lock::ScratchDir;
    use zenon_common::sync::Mutex as SyncMutex;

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
    use crate::protocol::Cap;

    const TEST_TIMEOUT: Duration = Duration::from_secs(5);

    async fn dial_handshake(
        srv: &LegacyServer,
        srv_key: &SigningKey,
        cli_key: &SigningKey,
        caps: Vec<Cap>,
    ) -> Result<Arc<Rlpx<tokio::net::tcp::OwnedReadHalf, tokio::net::tcp::OwnedWriteHalf>>, P2pError>
    {
        let addr = srv.listen_addr().expect("server listening");
        let stream = TcpStream::connect(addr).await?;
        let dest = Node::new(privkey_id(srv_key), addr.ip(), addr.port(), addr.port());
        let cli = new_rlpx_tcp(stream);
        cli.do_enc_handshake(cli_key, Some(&dest)).await?;
        let hs = make_proto_handshake(cli_key, BASE_PROTOCOL_VERSION, "probe", caps);
        cli.do_proto_handshake(&hs).await?;
        Ok(cli)
    }

    /// Port of Go `TestStartCleansUpAfterListenFailure` (`p2p/legacy/server_start_test.go`).
    #[tokio::test]
    async fn start_cleans_up_after_listen_failure() {
        let occupied = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = occupied.local_addr().unwrap();

        let srv = LegacyServer::new(LegacyServerConfig {
            private_key: Some(generate_key()),
            name: "start-cleanup-test".into(),
            max_peers: 1,
            discovery: true,
            listen_addr: addr.to_string(),
            no_dial: true,
            ..Default::default()
        });

        assert!(srv.start_server().await.is_err());
        assert!(!srv.is_running());

        // Discovery UDP port MUST be free after failed Start!
        let udp = tokio::net::UdpSocket::bind(addr)
            .await
            .expect("discovery socket still held after failed Start");
        drop(udp);

        // Once TCP port is released, the same server starts cleanly.
        drop(occupied);
        srv.start_server().await.expect("retry Start failed");
        srv.stop_server().await;
    }

    /// Port of go-zenon-v1 `TestLegacyServerProtectsSeedsBeforeNodeDBLoad`: opening the store trims
    /// it, which must not evict a seed that is the oldest identity on a full IP. Nothing is
    /// dialed here, so protection does not depend on the server looking for peers.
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
            min_connected_peers: 0,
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
            no_dial: true,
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
            no_dial: true,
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
        let registry: Arc<SyncMutex<HashSet<NodeId>>> = Arc::new(SyncMutex::new(HashSet::new()));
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
            no_dial: true,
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

    /// Port of Go `TestWaitExpireTaskReturnsOnQuit` (`p2p/legacy/shutdown_test.go`).
    #[tokio::test]
    async fn wait_expire_task_returns_on_quit() {
        let srv = LegacyServer::new(LegacyServerConfig {
            private_key: Some(generate_key()),
            listen_addr: "127.0.0.1:0".into(),
            no_dial: true,
            ..Default::default()
        });
        srv.start_server().await.unwrap();
        srv.stop_server().await;

        let task = DialTask::WaitExpire {
            id: 1,
            duration: Duration::from_secs(3600),
        };
        tokio::time::timeout(TEST_TIMEOUT, task.execute(Arc::clone(&srv)))
            .await
            .expect("wait task slept through quit");
    }

    /// Port of Go `TestStopDoesNotStrandRunLoopOnCheckpoint` (`p2p/legacy/shutdown_test.go`).
    #[tokio::test]
    async fn stop_does_not_strand_run_loop_on_checkpoint() {
        for stage in ["posthandshake", "addpeer"] {
            let srv = LegacyServer::new(LegacyServerConfig {
                private_key: Some(generate_key()),
                max_peers: 0,
                listen_addr: "127.0.0.1:0".into(),
                no_dial: true,
                ..Default::default()
            });
            srv.start_server().await.unwrap();

            let (a, _b) = tokio::io::duplex(256);
            let (ar, aw) = tokio::io::split(a);
            let mut id = [0u8; 64];
            id[0] = 7;
            let conn = Conn {
                transport: Rlpx::new(ar, aw),
                flags: ConnFlag::INBOUND,
                id: NodeId(id),
                caps: Vec::new(),
                name: "orphan-checkpoint".into(),
                remote_addr: RemoteAddr::Tcp("127.0.0.1:1".parse().unwrap()),
                local_addr: RemoteAddr::Tcp("127.0.0.1:2".parse().unwrap()),
            };

            let state = srv.active.read().clone().expect("active state");
            let (reply_tx, reply_rx) = oneshot::channel();
            // Drop receiver immediately so nobody reads the checkpoint reply!
            drop(reply_rx);
            let req = CheckpointReq {
                conn,
                reply: reply_tx,
            };
            if stage == "posthandshake" {
                state.posthandshake_tx.send(req).await.unwrap();
            } else {
                state.addpeer_tx.send(req).await.unwrap();
            }

            tokio::time::timeout(TEST_TIMEOUT, srv.stop_server())
                .await
                .unwrap_or_else(|_| panic!("stop stranded on {stage} checkpoint"));
            tokio::time::timeout(TEST_TIMEOUT, state.tasks.wait())
                .await
                .unwrap_or_else(|_| panic!("run_loop tasks stranded on {stage} checkpoint"));
        }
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

        let mut clients = Vec::new();
        if self_node.ip.is_ipv6() {
            assert_eq!(self_node.ip, IpAddr::V6(Ipv6Addr::UNSPECIFIED));
            assert!(
                self_node.to_string().contains(&format!("@[::]:{port}")),
                "unexpected Self() enode: {self_node}"
            );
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
