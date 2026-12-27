//! Spork-gated dual-stack P2P server transitioning atomically from legacy
//! devp2p/RLPx to the libp2p protocol when `Libp2pSpork` activates
//! (`p2p/switcher/server.go`). The post-spork backend is P2P-A
//! ([`crate::modern::backend::ModernBackend`] on [`crate::modern::ModernServer`]), the sole
//! post-`Libp2pSpork` network since Phase 8.
//!
//! Concurrency & locking discipline (`OWNERSHIP.tsv` row 40):
//! - `active: AtomicView<Option<Arc<dyn Server>>>` serves lock-free reads for
//!   `peers()`, `peer_count()`, `add_peer()`, and `self_node()`.
//! - `lifecycle: tokio::sync::Mutex<SwitcherLifecycle>` serializes `start()`,
//!   `stop()`, and Stage 1 / Stage 3 of `swap()` without blocking Tokio worker
//!   threads.
//! - Backend teardown in `stop()` and Stage 1/2/3 startup + retry backoff in
//!   `swap()` execute OUTSIDE `lifecycle` so RPC/protocol readers and concurrent
//!   `stop()` calls never deadlock or stall behind slow NAT/libp2p initialization.

use std::net::{IpAddr, Ipv4Addr};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use k256::ecdsa::SigningKey;
use tokio::sync::{Mutex as AsyncMutex, Notify};
use tokio::task::JoinHandle;

use zenon_common::atomic_view::AtomicView;
use zenon_common::cancel::CancellationToken;
use zenon_common::logs::targets;
use zenon_common::{zerror, zinfo, zwarn};

use super::oracle::SporkOracle;
use crate::config::{P2pBackend, DEFAULT_MAX_PEERS};
use crate::discover::node::normalize_ip;
use crate::discover::{parse_node, privkey_id, Node, NodeId};
use crate::legacy::{LegacyServerConfig, LegacyServerHandle};
use crate::message::BoxFuture;
use crate::modern::backend::{
    node_to_addr_info, parse_bootstrap_peers, AddrInfo, ModernBackendConfig, ModernBackendHandle,
};
use crate::peer::Peer;
use crate::peer_error::P2pError;
use crate::protocol::Protocol;
use crate::server::Server;

/// Default cadence for polling [`SporkOracle::is_libp2p_active`].
pub const DEFAULT_SPORK_POLL_INTERVAL: Duration = Duration::from_secs(1);

/// Default initial backoff between libp2p start retries during a swap.
pub const DEFAULT_SWAP_RETRY_BASE: Duration = Duration::from_secs(1);

/// Default upper cap for exponential backoff during a swap.
pub const DEFAULT_SWAP_RETRY_CAP: Duration = Duration::from_secs(60);

/// Factory hook type used to inject mock backends in unit tests without real I/O.
pub type BackendFactory = Arc<dyn Fn() -> Arc<dyn Server> + Send + Sync>;

/// Immutable configuration for [`SwitcherServer`] (`switcher.Server` public fields).
#[derive(Clone)]
pub struct SwitcherConfig {
    // ---- shared config ----
    pub private_key: Option<SigningKey>,
    pub name: String,
    /// `0` stands for [`DEFAULT_MAX_PEERS`], with either backend.
    pub max_peers: usize,
    /// How many peers the legacy backend looks for, see `LegacyServerConfig`.
    pub min_peers: usize,
    /// The same for the libp2p backend, which counts the outbound ones.
    pub min_connected_peers: usize,
    pub max_pending_peers: usize,
    pub listen_addr: String,
    pub protocols: Vec<Protocol>,

    // ---- legacy backend config ----
    /// The enode URLs of the seeds. The libp2p backend uses them as well, unless it was chosen by
    /// the configuration.
    pub seeders: Vec<String>,
    pub node_database: String,

    // ---- libp2p backend config ----
    /// Multiaddrs.
    pub bootstrap_peers: Vec<String>,
    pub nat_port_map: bool,
    pub peerstore_dir: String,

    // ---- activation gate ----
    pub oracle: Option<Arc<dyn SporkOracle>>,
    /// Optional event-driven wakeup triggered when a spork activates (avoids waiting for
    /// `poll_interval`; `poll_interval` remains as fallback).
    pub activation_notify: Option<Arc<Notify>>,
    pub p2p_backend: P2pBackend,

    // ---- timing parameters (per-instance; zero mutable globals) ----
    pub poll_interval: Duration,
    pub swap_retry_base: Duration,
    pub swap_retry_cap: Duration,

    // ---- optional backend factories (None = real legacy / libp2p servers) ----
    pub new_legacy: Option<BackendFactory>,
    pub new_libp2p: Option<BackendFactory>,
}

impl Default for SwitcherConfig {
    fn default() -> Self {
        Self {
            private_key: None,
            name: String::new(),
            max_peers: 0,
            min_peers: 0,
            min_connected_peers: 0,
            max_pending_peers: 0,
            listen_addr: String::new(),
            protocols: Vec::new(),
            seeders: Vec::new(),
            node_database: String::new(),
            bootstrap_peers: Vec::new(),
            nat_port_map: false,
            peerstore_dir: String::new(),
            oracle: None,
            activation_notify: None,
            p2p_backend: P2pBackend::default(),
            poll_interval: DEFAULT_SPORK_POLL_INTERVAL,
            swap_retry_base: DEFAULT_SWAP_RETRY_BASE,
            swap_retry_cap: DEFAULT_SWAP_RETRY_CAP,
            new_legacy: None,
            new_libp2p: None,
        }
    }
}

struct SwitcherLifecycle {
    stop_token: Option<CancellationToken>,
    legacy: Option<Arc<dyn Server>>,
    libp2p: Option<Arc<dyn Server>>,
    watcher: Option<JoinHandle<()>>,
}

/// Spork-gated dual-stack P2P server (`OWNERSHIP.tsv` row 40, `switcher.Server`).
pub struct SwitcherServer {
    cfg: SwitcherConfig,
    lifecycle: AsyncMutex<SwitcherLifecycle>,
    active: AtomicView<Option<Arc<dyn Server>>>,
    activation_notify: Arc<Notify>,
    swap_once: AtomicBool,
}

impl SwitcherServer {
    pub fn new(mut cfg: SwitcherConfig) -> Arc<Self> {
        if let Some(backend) = cfg.p2p_backend.normalized() {
            cfg.p2p_backend = backend;
        }
        if cfg.max_peers == 0 {
            cfg.max_peers = DEFAULT_MAX_PEERS;
        }
        let activation_notify = cfg
            .activation_notify
            .clone()
            .unwrap_or_else(|| Arc::new(Notify::new()));
        Arc::new(Self {
            cfg,
            lifecycle: AsyncMutex::new(SwitcherLifecycle {
                stop_token: None,
                legacy: None,
                libp2p: None,
                watcher: None,
            }),
            active: AtomicView::new(Arc::new(None)),
            activation_notify,
            swap_once: AtomicBool::new(false),
        })
    }

    /// Signals the activation watcher immediately when a spork event fires (event-driven
    /// transition without waiting for the fallback poll tick).
    ///
    /// Wired to `zenon-node`'s `Chain` spork activation listener; the swap starts the P2P-A
    /// backend ([`ModernBackend`](crate::modern::backend::ModernBackend)).
    pub fn notify_activation(&self) {
        self.activation_notify.notify_waiters();
    }

    /// Returns a clone of the currently active backend, if any (lock-free).
    pub fn active_backend(&self) -> Option<Arc<dyn Server>> {
        self.active.load().as_ref().clone()
    }

    /// Launches the switcher and the selected transport backend (`Server.Start`).
    pub async fn start_server(self: &Arc<Self>) -> Result<(), P2pError> {
        let mut state = self.lifecycle.lock().await;
        if state.stop_token.is_some() {
            return Err(P2pError::other("switcher: server already started"));
        }

        match self.cfg.p2p_backend.as_str() {
            "" | P2pBackend::AUTO | P2pBackend::LIBP2P | P2pBackend::LEGACY => {}
            other => {
                return Err(P2pError::other(format!(
                    "switcher: invalid P2PBackend {:?} (valid values: {:?}, {:?}, {:?})",
                    other,
                    P2pBackend::AUTO,
                    P2pBackend::LIBP2P,
                    P2pBackend::LEGACY
                )));
            }
        }

        let stop_token = CancellationToken::new();
        state.stop_token = Some(stop_token.clone());

        let result = match self.cfg.p2p_backend.as_str() {
            P2pBackend::LIBP2P => {
                zinfo!(
                    target: targets::P2P,
                    "P2PBackend=libp2p; starting libp2p backend directly (skipping spork oracle)"
                );
                self.start_libp2p_locked(&mut state).await
            }
            P2pBackend::LEGACY => {
                zwarn!(
                    target: targets::P2P,
                    "P2PBackend=legacy; starting legacy backend (will not swap to libp2p)"
                );
                self.start_legacy_locked(&mut state).await
            }
            _ => {
                // Auto mode: consult the oracle.
                let libp2p_active = self
                    .cfg
                    .oracle
                    .as_ref()
                    .is_some_and(|o| o.is_libp2p_active());
                if libp2p_active {
                    zinfo!(
                        target: targets::P2P,
                        "libp2p spork already active on local chain; starting libp2p backend directly"
                    );
                    self.start_libp2p_locked(&mut state).await
                } else {
                    zinfo!(
                        target: targets::P2P,
                        "libp2p spork not active; starting legacy (devp2p/RLPX) backend"
                    );
                    match self.start_legacy_locked(&mut state).await {
                        Ok(()) => {
                            if let Some(ref oracle) = self.cfg.oracle {
                                let srv = Arc::clone(self);
                                let oracle = Arc::clone(oracle);
                                let token = stop_token.clone();
                                state.watcher = Some(tokio::spawn(async move {
                                    srv.watch_activation(oracle, token).await;
                                }));
                            } else {
                                zwarn!(
                                    target: targets::P2P,
                                    "no spork oracle configured; activation watcher not started"
                                );
                            }
                            Ok(())
                        }
                        Err(err) => Err(err),
                    }
                }
            }
        };

        if result.is_err() {
            state.stop_token = None;
        }
        result
    }

    /// Terminates whichever backend is active and shuts down the activation
    /// watcher (`Server.Stop`). Idempotent and safe to call before `start()`.
    pub async fn stop_server(&self) {
        let (legacy_srv, libp2p_srv, watcher) = {
            let mut state = self.lifecycle.lock().await;
            let Some(token) = state.stop_token.take() else {
                return;
            };
            token.cancel();
            self.active.store(Arc::new(None));
            (
                state.legacy.take(),
                state.libp2p.take(),
                state.watcher.take(),
            )
        };

        if let Some(b) = legacy_srv {
            b.stop().await;
        }
        if let Some(b) = libp2p_srv {
            b.stop().await;
        }
        if let Some(handle) = watcher {
            let _ = handle.await;
        }
    }

    /// Returns currently connected peers from the active backend, or empty if
    /// stopped or mid-swap.
    pub fn peers(&self) -> Vec<Arc<dyn Peer>> {
        self.active_backend().map(|b| b.peers()).unwrap_or_default()
    }

    /// Returns the number of currently connected peers, or `0` if stopped or
    /// mid-swap.
    pub fn peer_count(&self) -> usize {
        self.active_backend().map_or(0, |b| b.peer_count())
    }

    /// Forwards `add_peer` to the active backend, or discards if stopped or
    /// mid-swap.
    pub fn add_peer(&self, node: Node) {
        if let Some(b) = self.active_backend() {
            b.add_peer(node);
        }
    }

    /// Returns the active backend's local node endpoint, or an empty [`Node`]
    /// when stopped or mid-swap.
    pub fn self_node(&self) -> Node {
        self.active_backend()
            .map(|b| b.self_node())
            .unwrap_or_else(|| Node::new(NodeId::ZERO, IpAddr::V4(Ipv4Addr::UNSPECIFIED), 0, 0))
    }

    async fn start_legacy_locked(&self, state: &mut SwitcherLifecycle) -> Result<(), P2pError> {
        let backend: Arc<dyn Server> = if let Some(ref factory) = self.cfg.new_legacy {
            factory()
        } else {
            self.build_legacy()
        };
        if let Err(err) = backend.start().await {
            backend.stop().await;
            return Err(P2pError::other(format!(
                "switcher: start legacy backend: {err}"
            )));
        }
        state.legacy = Some(Arc::clone(&backend));
        self.active.store(Arc::new(Some(backend)));
        Ok(())
    }

    async fn start_libp2p_locked(&self, state: &mut SwitcherLifecycle) -> Result<(), P2pError> {
        let backend = self.build_libp2p(&self.libp2p_config(&[]));
        if let Err(err) = backend.start().await {
            backend.stop().await;
            return Err(P2pError::other(format!(
                "switcher: start libp2p backend: {err}"
            )));
        }
        state.libp2p = Some(Arc::clone(&backend));
        self.active.store(Arc::new(Some(backend)));
        Ok(())
    }

    fn build_legacy(&self) -> Arc<dyn Server> {
        Arc::new(LegacyServerHandle::new(LegacyServerConfig {
            private_key: self.cfg.private_key.clone(),
            min_peers: self.cfg.min_peers,
            max_peers: self.cfg.max_peers,
            max_pending_peers: self.cfg.max_pending_peers,
            discovery: true,
            name: self.cfg.name.clone(),
            bootstrap_nodes: parse_seeders(&self.cfg.seeders),
            node_database: self.cfg.node_database.clone(),
            protocols: self.cfg.protocols.clone(),
            listen_addr: self.cfg.listen_addr.clone(),
            ..LegacyServerConfig::default()
        }))
    }

    /// Builds the post-spork P2P-A backend (the only libp2p-protocol implementation).
    fn build_libp2p(&self, config: &ModernBackendConfig) -> Arc<dyn Server> {
        match &self.cfg.new_libp2p {
            Some(factory) => factory(),
            None => Arc::new(ModernBackendHandle::new(config.clone())),
        }
    }

    /// What the libp2p backend starts with, given the nodes that the legacy one knew.
    ///
    /// Bootstrap peers are exempt from the limit on inbound peers per origin. Anybody can become
    /// known to the legacy backend, so only nodes from the configuration are bootstrap peers
    /// (`BuildCutoverBootstrapPeers`), and the known ones are hints (`BuildCutoverDialHints`).
    fn libp2p_config(&self, known: &[Node]) -> ModernBackendConfig {
        let ourselves = self.cfg.private_key.as_ref().map(privkey_id);
        let addrs = |nodes: &[Node]| -> Vec<AddrInfo> {
            let others = nodes.iter().filter(|n| Some(n.id) != ourselves);
            others.filter_map(libp2p_addr).collect()
        };
        let mut bootstrap_peers = parse_bootstrap_peers(&self.cfg.bootstrap_peers);
        if self.cfg.p2p_backend.as_str() != P2pBackend::LIBP2P {
            // The legacy backend logs the invalid ones, and takes one with spaces around for
            // invalid.
            let seeders = self.cfg.seeders.iter().map(|raw| parse_node(raw.trim()));
            bootstrap_peers.extend(addrs(&seeders.flatten().collect::<Vec<_>>()));
        }
        let mut dial_hints = addrs(known);
        dial_hints.retain(|hint| !is_configured(&bootstrap_peers, hint));
        ModernBackendConfig {
            private_key: self.cfg.private_key.clone(),
            name: self.cfg.name.clone(),
            max_peers: self.cfg.max_peers,
            min_connected_peers: self.cfg.min_connected_peers,
            discovery: true,
            no_dial: false,
            bootstrap_peers,
            dial_hints,
            nat_port_map: self.cfg.nat_port_map,
            peerstore_dir: self.cfg.peerstore_dir.clone(),
            listen_addr: self.cfg.listen_addr.clone(),
            protocols: self.cfg.protocols.clone(),
            ..ModernBackendConfig::default()
        }
    }

    async fn watch_activation(
        self: Arc<Self>,
        oracle: Arc<dyn SporkOracle>,
        stop_token: CancellationToken,
    ) {
        let interval = if self.cfg.poll_interval.is_zero() {
            DEFAULT_SPORK_POLL_INTERVAL
        } else {
            self.cfg.poll_interval
        };
        let mut ticker = tokio::time::interval(interval);
        // Consume the immediate first tick so polling matches Go's time.NewTicker.
        ticker.tick().await;

        loop {
            let notified = self.activation_notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            if oracle.is_libp2p_active() {
                self.swap().await;
                return;
            }
            tokio::select! {
                _ = stop_token.cancelled() => return,
                _ = notified => {
                    if oracle.is_libp2p_active() {
                        self.swap().await;
                        return;
                    }
                }
                _ = ticker.tick() => {
                    if oracle.is_libp2p_active() {
                        self.swap().await;
                        return;
                    }
                }
            }
        }
    }

    /// Performs the one-shot atomic transition from legacy to libp2p (`Server.swap`).
    async fn swap(&self) {
        if self
            .swap_once
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return;
        }

        // Stage 1: detach legacy from active state under the lock, then stop it
        // outside the lock so readers observe an empty peer set rather than blocking.
        let (stop_token, legacy_srv) = {
            let mut state = self.lifecycle.lock().await;
            let Some(ref token) = state.stop_token else {
                return;
            };
            let token = token.clone();
            let legacy_srv = state.legacy.take();
            self.active.store(Arc::new(None));
            (token, legacy_srv)
        };

        // While the legacy backend still has its peers.
        let known = legacy_srv
            .as_ref()
            .map_or_else(Vec::new, |b| b.known_nodes());
        zinfo!(
            target: targets::P2P,
            known_nodes = known.len(),
            "libp2p spork EnforcementHeight reached; swapping to libp2p backend"
        );
        if let Some(b) = legacy_srv {
            b.stop().await;
        }

        // Stage 2: construct and start the libp2p backend OUTSIDE the lifecycle
        // mutex, retrying with capped exponential backoff until success or Stop().
        let base = if self.cfg.swap_retry_base.is_zero() {
            DEFAULT_SWAP_RETRY_BASE
        } else {
            self.cfg.swap_retry_base
        };
        let cap = if self.cfg.swap_retry_cap < base {
            base
        } else {
            self.cfg.swap_retry_cap
        };

        // Built once, by the first attempt, as that logs the invalid entries.
        let mut config = None;
        let mut delay = base;
        let mut attempt = 0u64;
        let new_backend: Arc<dyn Server> = loop {
            if stop_token.is_cancelled() {
                return;
            }
            attempt += 1;
            let config = config.get_or_insert_with(|| self.libp2p_config(&known));
            let candidate = self.build_libp2p(config);
            match candidate.start().await {
                Ok(()) => {
                    if attempt > 1 {
                        zinfo!(
                            target: targets::P2P,
                            attempts = attempt,
                            "libp2p backend started during swap after retries"
                        );
                    }
                    break candidate;
                }
                Err(err) => {
                    zerror!(
                        target: targets::P2P,
                        err = %err,
                        attempt = attempt,
                        next_retry = ?delay,
                        "failed to start libp2p backend during swap; node has no active network listener; will retry"
                    );
                    candidate.stop().await;
                    tokio::select! {
                        _ = stop_token.cancelled() => return,
                        _ = tokio::time::sleep(delay) => {}
                    }
                    delay = delay.saturating_mul(2).min(cap);
                }
            }
        };

        // Stage 3: publish the new backend under the lock. If Stop() arrived
        // while libp2p was starting, tear down the freshly-built backend cleanly.
        let still_running = {
            let mut state = self.lifecycle.lock().await;
            if state.stop_token.is_none() {
                false
            } else {
                state.libp2p = Some(Arc::clone(&new_backend));
                self.active.store(Arc::new(Some(Arc::clone(&new_backend))));
                true
            }
        };

        if !still_running {
            new_backend.stop().await;
            return;
        }

        zinfo!(target: targets::P2P, "libp2p swap complete");
    }
}

/// The valid seeders, the others are logged (`LegacyServer.Start`).
fn parse_seeders(seeders: &[String]) -> Vec<Node> {
    let mut nodes = Vec::with_capacity(seeders.len());
    for raw in seeders {
        match parse_node(raw) {
            Ok(node) => nodes.push(node),
            Err(err) => zwarn!(
                target: targets::P2P,
                raw = raw,
                err = %err,
                "legacy p2p: ignoring invalid seeder"
            ),
        }
    }
    nodes
}

/// Whether `hint` has only addresses that the configuration has for the same peer
/// (`withoutStrings`).
fn is_configured(configured: &[AddrInfo], hint: &AddrInfo) -> bool {
    let of_peer = configured.iter().filter(|peer| peer.id == hint.id);
    let known: Vec<_> = of_peer.flat_map(|peer| &peer.addrs).collect();
    hint.addrs.iter().all(|addr| known.contains(&addr))
}

/// Where the libp2p server of a legacy node is, as both use the same key and the same port
/// (`LegacyEndpointToMultiaddr`). `None` if there is nothing to dial.
fn libp2p_addr(node: &Node) -> Option<AddrInfo> {
    if node.tcp == 0 || normalize_ip(node.ip).is_unspecified() {
        return None;
    }
    node_to_addr_info(node).ok()
}

/// Owned handle wrapping `Arc<SwitcherServer>` that implements [`Server`].
#[derive(Clone)]
pub struct SwitcherServerHandle(pub Arc<SwitcherServer>);

impl SwitcherServerHandle {
    pub fn new(cfg: SwitcherConfig) -> Self {
        Self(SwitcherServer::new(cfg))
    }

    pub fn inner(&self) -> &Arc<SwitcherServer> {
        &self.0
    }
}

impl Server for SwitcherServerHandle {
    fn start(&self) -> BoxFuture<'_, Result<(), P2pError>> {
        Box::pin(async move { self.0.start_server().await })
    }

    fn stop(&self) -> BoxFuture<'_, ()> {
        Box::pin(async move { self.0.stop_server().await })
    }

    fn peers(&self) -> Vec<Arc<dyn Peer>> {
        self.0.peers()
    }

    fn peer_count(&self) -> usize {
        self.0.peer_count()
    }

    fn add_peer(&self, node: Node) {
        self.0.add_peer(node);
    }

    fn self_node(&self) -> Node {
        self.0.self_node()
    }
}

impl Server for Arc<SwitcherServer> {
    fn start(&self) -> BoxFuture<'_, Result<(), P2pError>> {
        Box::pin(async move { self.start_server().await })
    }

    fn stop(&self) -> BoxFuture<'_, ()> {
        Box::pin(async move { self.stop_server().await })
    }

    fn peers(&self) -> Vec<Arc<dyn Peer>> {
        SwitcherServer::peers(self)
    }

    fn peer_count(&self) -> usize {
        SwitcherServer::peer_count(self)
    }

    fn add_peer(&self, node: Node) {
        SwitcherServer::add_peer(self, node);
    }

    fn self_node(&self) -> Node {
        SwitcherServer::self_node(self)
    }
}

#[cfg(test)]
mod tests {
    use std::net::{TcpListener, UdpSocket};
    use std::sync::atomic::AtomicUsize;
    use std::time::Instant;

    use tokio::sync::mpsc;
    use zenon_common::sync::Mutex as SyncMutex;

    use super::*;
    use crate::config::generate_key;
    use crate::message::Msg;

    struct FakeOracle {
        active: AtomicBool,
    }

    impl FakeOracle {
        fn new(active: bool) -> Arc<Self> {
            Arc::new(Self {
                active: AtomicBool::new(active),
            })
        }

        fn set_active(&self, v: bool) {
            self.active.store(v, Ordering::Release);
        }
    }

    impl SporkOracle for FakeOracle {
        fn is_libp2p_active(&self) -> bool {
            self.active.load(Ordering::Acquire)
        }
    }

    /// The legacy server needs the port for UDP as well, where another program may have it.
    fn free_port() -> u16 {
        loop {
            let listener = TcpListener::bind("127.0.0.1:0").expect("bind ephemeral port");
            let addr = listener.local_addr().expect("local addr");
            if UdpSocket::bind(addr).is_ok() {
                return addr.port();
            }
        }
    }

    type AsyncStartFn = Arc<dyn Fn() -> BoxFuture<'static, Result<(), P2pError>> + Send + Sync>;

    struct MockBackendState {
        started: bool,
        stopped: bool,
        start_err: Option<String>,
        start_fn: Option<AsyncStartFn>,
        /// Lets `stop` go on.
        stop_gate: Option<Arc<Notify>>,
        peer_cnt: usize,
        peers: Vec<Arc<dyn Peer>>,
        self_node: Option<Node>,
        known_nodes: Vec<Node>,
        add_peer_tx: Option<mpsc::UnboundedSender<Node>>,
    }

    struct MockBackend {
        mu: SyncMutex<MockBackendState>,
    }

    impl MockBackend {
        fn new(peer_cnt: usize) -> Arc<Self> {
            Arc::new(Self {
                mu: SyncMutex::new(MockBackendState {
                    started: false,
                    stopped: false,
                    start_err: None,
                    start_fn: None,
                    stop_gate: None,
                    peer_cnt,
                    peers: Vec::new(),
                    self_node: None,
                    known_nodes: Vec::new(),
                    add_peer_tx: None,
                }),
            })
        }

        fn is_started(&self) -> bool {
            self.mu.lock().started
        }

        fn is_stopped(&self) -> bool {
            self.mu.lock().stopped
        }

        fn set_start_err(&self, err: Option<&str>) {
            self.mu.lock().start_err = err.map(ToOwned::to_owned);
        }

        fn set_start_fn(&self, f: AsyncStartFn) {
            self.mu.lock().start_fn = Some(f);
        }
    }

    impl Server for MockBackend {
        fn start(&self) -> BoxFuture<'_, Result<(), P2pError>> {
            let start_fn = self.mu.lock().start_fn.clone();
            Box::pin(async move {
                if let Some(f) = start_fn {
                    return f().await;
                }
                let mut g = self.mu.lock();
                if let Some(ref msg) = g.start_err {
                    return Err(P2pError::other(msg.clone()));
                }
                g.started = true;
                Ok(())
            })
        }

        fn stop(&self) -> BoxFuture<'_, ()> {
            Box::pin(async move {
                self.mu.lock().stopped = true;
                let gate = self.mu.lock().stop_gate.clone();
                if let Some(gate) = gate {
                    gate.notified().await;
                }
            })
        }

        fn peers(&self) -> Vec<Arc<dyn Peer>> {
            self.mu.lock().peers.clone()
        }

        fn peer_count(&self) -> usize {
            self.mu.lock().peer_cnt
        }

        fn add_peer(&self, node: Node) {
            let tx = self.mu.lock().add_peer_tx.clone();
            if let Some(tx) = tx {
                let _ = tx.send(node);
            }
        }

        fn self_node(&self) -> Node {
            self.mu
                .lock()
                .self_node
                .clone()
                .unwrap_or_else(|| Node::new(NodeId::ZERO, IpAddr::V4(Ipv4Addr::UNSPECIFIED), 0, 0))
        }

        /// Nobody any longer once it is stopped.
        fn known_nodes(&self) -> Vec<Node> {
            let state = self.mu.lock();
            let known = (!state.stopped).then(|| state.known_nodes.clone());
            known.unwrap_or_default()
        }
    }

    fn new_test_server(oracle: Option<Arc<FakeOracle>>) -> Arc<SwitcherServer> {
        SwitcherServer::new(SwitcherConfig {
            private_key: Some(generate_key()),
            name: "test-node".to_owned(),
            max_peers: 10,
            listen_addr: format!("127.0.0.1:{}", free_port()),
            oracle: oracle.map(|o| o as Arc<dyn SporkOracle>),
            poll_interval: Duration::from_millis(50),
            ..SwitcherConfig::default()
        })
    }

    fn new_mock_server_with(
        oracle: Option<Arc<FakeOracle>>,
        mut customize: impl FnMut(&mut SwitcherConfig),
    ) -> (Arc<SwitcherServer>, Arc<MockBackend>, Arc<MockBackend>) {
        let legacy = MockBackend::new(5);
        let libp2p = MockBackend::new(10);
        let legacy_factory_ref = Arc::clone(&legacy);
        let libp2p_factory_ref = Arc::clone(&libp2p);
        let mut cfg = SwitcherConfig {
            private_key: Some(generate_key()),
            name: "test-node".to_owned(),
            max_peers: 10,
            listen_addr: format!("127.0.0.1:{}", free_port()),
            oracle: oracle.map(|o| o as Arc<dyn SporkOracle>),
            poll_interval: Duration::from_millis(25),
            swap_retry_base: Duration::from_millis(20),
            swap_retry_cap: Duration::from_millis(100),
            new_legacy: Some(Arc::new(move || {
                Arc::clone(&legacy_factory_ref) as Arc<dyn Server>
            })),
            new_libp2p: Some(Arc::new(move || {
                Arc::clone(&libp2p_factory_ref) as Arc<dyn Server>
            })),
            ..SwitcherConfig::default()
        };
        customize(&mut cfg);
        (SwitcherServer::new(cfg), legacy, libp2p)
    }

    async fn wait_for_condition(timeout: Duration, desc: &str, cond: impl Fn() -> bool) {
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            if cond() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("wait_for_condition: timed out waiting for {desc}");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn stop_does_not_deadlock_before_activation() {
        let oracle = FakeOracle::new(false);
        let srv = new_test_server(Some(oracle));
        srv.start_server().await.expect("start");
        tokio::time::timeout(Duration::from_secs(5), srv.stop_server())
            .await
            .expect("stop deadlocked before activation");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn stop_during_swap_does_not_leak_backend() {
        let oracle = FakeOracle::new(false);
        let srv = new_test_server(Some(Arc::clone(&oracle)));
        srv.start_server().await.expect("start");
        oracle.set_active(true);
        tokio::time::sleep(Duration::from_millis(40)).await;
        tokio::time::timeout(Duration::from_secs(5), srv.stop_server())
            .await
            .expect("stop deadlocked during swap");
        assert_eq!(srv.peer_count(), 0);
        assert!(srv.active_backend().is_none());
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn start_with_nil_oracle_does_not_launch_watcher() {
        let srv = new_test_server(None);
        srv.start_server().await.expect("start");
        tokio::time::timeout(Duration::from_secs(5), srv.stop_server())
            .await
            .expect("stop deadlocked with nil oracle");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn spork_already_active_real_backend() {
        let oracle = FakeOracle::new(true);
        let srv = new_test_server(Some(oracle));
        srv.start_server().await.expect("start");
        tokio::time::timeout(Duration::from_secs(5), srv.stop_server())
            .await
            .expect("stop deadlocked when spork already active");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn double_stop() {
        let oracle = FakeOracle::new(false);
        let srv = new_test_server(Some(oracle));
        srv.start_server().await.expect("start");
        srv.stop_server().await;
        srv.stop_server().await;
    }

    #[tokio::test]
    async fn swap_happy_path() {
        let oracle = FakeOracle::new(false);
        let (srv, legacy_mock, libp2p_mock) =
            new_mock_server_with(Some(Arc::clone(&oracle)), |_| {});

        srv.start_server().await.expect("start");
        assert!(legacy_mock.is_started());
        assert_eq!(srv.peer_count(), 5);

        oracle.set_active(true);
        wait_for_condition(Duration::from_secs(5), "swap to libp2p", || {
            libp2p_mock.is_started() && srv.peer_count() == 10
        })
        .await;

        assert!(legacy_mock.is_stopped());
        assert_eq!(srv.peer_count(), 10);

        srv.stop_server().await;
        assert!(libp2p_mock.is_stopped());
    }

    #[tokio::test]
    async fn swap_retries_until_success() {
        let oracle = FakeOracle::new(false);
        let (srv, legacy_mock, libp2p_mock) =
            new_mock_server_with(Some(Arc::clone(&oracle)), |_| {});

        let attempts = Arc::new(AtomicUsize::new(0));
        let attempts_cb = Arc::clone(&attempts);
        let libp2p_cb = Arc::clone(&libp2p_mock);
        libp2p_mock.set_start_fn(Arc::new(move || {
            let attempts_cb = Arc::clone(&attempts_cb);
            let libp2p_cb = Arc::clone(&libp2p_cb);
            Box::pin(async move {
                let n = attempts_cb.fetch_add(1, Ordering::AcqRel) + 1;
                if n <= 2 {
                    return Err(P2pError::other(format!("injected start failure {n}")));
                }
                libp2p_cb.mu.lock().started = true;
                Ok(())
            })
        }));

        srv.start_server().await.expect("start");
        oracle.set_active(true);

        wait_for_condition(
            Duration::from_secs(5),
            "swap to complete after retries",
            || libp2p_mock.is_started() && srv.peer_count() == 10,
        )
        .await;

        assert_eq!(attempts.load(Ordering::Acquire), 3);
        assert!(legacy_mock.is_stopped());
        srv.stop_server().await;
    }

    #[tokio::test]
    async fn swap_retry_aborts_on_stop() {
        let oracle = FakeOracle::new(false);
        let (srv, _, libp2p_mock) = new_mock_server_with(Some(Arc::clone(&oracle)), |cfg| {
            cfg.swap_retry_base = Duration::from_secs(2);
            cfg.swap_retry_cap = Duration::from_secs(10);
        });

        let attempts = Arc::new(AtomicUsize::new(0));
        let attempts_cb = Arc::clone(&attempts);
        libp2p_mock.set_start_fn(Arc::new(move || {
            let attempts_cb = Arc::clone(&attempts_cb);
            Box::pin(async move {
                attempts_cb.fetch_add(1, Ordering::AcqRel);
                Err(P2pError::other("injected: libp2p never starts"))
            })
        }));

        srv.start_server().await.expect("start");
        oracle.set_active(true);

        wait_for_condition(Duration::from_secs(5), "first failed swap attempt", || {
            attempts.load(Ordering::Acquire) >= 1
        })
        .await;

        let t0 = Instant::now();
        srv.stop_server().await;
        assert!(
            t0.elapsed() < Duration::from_secs(1),
            "stop took {:?}; retry backoff not interrupted",
            t0.elapsed()
        );
        assert_eq!(srv.peer_count(), 0);
        let final_attempts = attempts.load(Ordering::Acquire);
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert_eq!(attempts.load(Ordering::Acquire), final_attempts);
    }

    /// go-zenon-v1 `swap` looks before every attempt whether it is still wanted.
    #[tokio::test]
    async fn a_stop_while_the_legacy_backend_stops_ends_the_swap() {
        let oracle = FakeOracle::new(false);
        let (srv, legacy, libp2p) = new_mock_server_with(Some(Arc::clone(&oracle)), |_| {});
        let gate = Arc::new(Notify::new());
        legacy.mu.lock().stop_gate = Some(Arc::clone(&gate));
        srv.start_server().await.unwrap();
        oracle.set_active(true);
        wait_for_condition(Duration::from_secs(5), "the swap", || legacy.is_stopped()).await;

        let stop = srv.stop_server();
        tokio::pin!(stop);
        let waits = tokio::time::timeout(Duration::from_millis(20), &mut stop).await;
        assert!(waits.is_err(), "the swap is not over");
        gate.notify_one();
        stop.await;
        assert!(!libp2p.is_started());
    }

    #[tokio::test]
    async fn a_backend_that_did_not_start_is_stopped_before_the_next_attempt() {
        let oracle = FakeOracle::new(false);
        let tried = Arc::new(SyncMutex::new(Vec::<Arc<MockBackend>>::new()));
        let tried_by_swap = Arc::clone(&tried);
        let (srv, ..) = new_mock_server_with(Some(Arc::clone(&oracle)), move |cfg| {
            let tried = Arc::clone(&tried_by_swap);
            cfg.new_libp2p = Some(Arc::new(move || {
                let next = MockBackend::new(10);
                let mut tried = tried.lock();
                let clean = tried.iter().all(|b| b.is_stopped());
                assert!(clean, "one is still there at attempt {}", tried.len() + 1);
                next.set_start_err((tried.len() < 2).then_some("injected"));
                tried.push(Arc::clone(&next));
                next
            }));
        });
        srv.start_server().await.unwrap();
        oracle.set_active(true);
        let in_time = Duration::from_secs(5);
        wait_for_condition(in_time, "the swap", || srv.peer_count() == 10).await;
        let stopped: Vec<_> = tried.lock().iter().map(|b| b.is_stopped()).collect();
        assert_eq!(stopped, [true, true, false]);
        srv.stop_server().await;
    }

    #[tokio::test]
    async fn stop_during_swap_race() {
        let oracle = FakeOracle::new(false);
        let (srv, _, libp2p_mock) = new_mock_server_with(Some(Arc::clone(&oracle)), |_| {});

        let (started_tx, started_rx) = tokio::sync::oneshot::channel();
        let started_tx = Arc::new(SyncMutex::new(Some(started_tx)));
        let (release_tx, release_rx) = tokio::sync::oneshot::channel();
        let release_rx = Arc::new(AsyncMutex::new(Some(release_rx)));
        let libp2p_cb = Arc::clone(&libp2p_mock);

        libp2p_mock.set_start_fn(Arc::new(move || {
            let started_tx = Arc::clone(&started_tx);
            let release_rx = Arc::clone(&release_rx);
            let libp2p_cb = Arc::clone(&libp2p_cb);
            Box::pin(async move {
                libp2p_cb.mu.lock().started = true;
                if let Some(tx) = started_tx.lock().take() {
                    let _ = tx.send(());
                }
                if let Some(rx) = release_rx.lock().await.take() {
                    let _ = rx.await;
                }
                Ok(())
            })
        }));

        srv.start_server().await.expect("start");
        oracle.set_active(true);

        tokio::time::timeout(Duration::from_secs(5), started_rx)
            .await
            .expect("timed out waiting for libp2p start")
            .expect("started channel");

        let srv_stop = Arc::clone(&srv);
        let stop_task = tokio::spawn(async move {
            srv_stop.stop_server().await;
        });

        tokio::time::sleep(Duration::from_millis(20)).await;
        let _ = release_tx.send(());

        tokio::time::timeout(Duration::from_secs(5), stop_task)
            .await
            .expect("stop deadlocked during swap race")
            .expect("stop task panicked");

        assert!(libp2p_mock.is_stopped());
        assert_eq!(srv.peer_count(), 0);
    }

    #[tokio::test]
    async fn double_start() {
        let oracle = FakeOracle::new(false);
        let (srv, _, _) = new_mock_server_with(Some(oracle), |_| {});
        srv.start_server().await.expect("first start");
        assert!(srv.start_server().await.is_err());
        srv.stop_server().await;
    }

    #[tokio::test]
    async fn stop_before_start() {
        let srv = SwitcherServer::new(SwitcherConfig {
            private_key: Some(generate_key()),
            name: "test-node".to_owned(),
            max_peers: 10,
            listen_addr: format!("127.0.0.1:{}", free_port()),
            ..SwitcherConfig::default()
        });
        tokio::time::timeout(Duration::from_secs(2), srv.stop_server())
            .await
            .expect("stop on unstarted server deadlocked");
    }

    #[tokio::test]
    async fn delegation() {
        let oracle = FakeOracle::new(true);
        let (srv, _, libp2p_mock) = new_mock_server_with(Some(oracle), |_| {});
        let self_node = Node::new(
            NodeId::ZERO,
            IpAddr::V4(Ipv4Addr::new(1, 2, 3, 4)),
            0,
            35555,
        );
        let (tx, mut rx) = mpsc::unbounded_channel();
        {
            let mut g = libp2p_mock.mu.lock();
            g.self_node = Some(self_node.clone());
            g.add_peer_tx = Some(tx);
        }

        srv.start_server().await.expect("start");
        assert_eq!(srv.peer_count(), 10);
        assert!(srv.peers().is_empty());
        assert_eq!(srv.self_node().ip, self_node.ip);

        let add_node = Node::new(
            NodeId::ZERO,
            IpAddr::V4(Ipv4Addr::new(5, 6, 7, 8)),
            0,
            35556,
        );
        srv.add_peer(add_node.clone());
        let got = rx.try_recv().expect("AddPeer did not reach backend");
        assert_eq!(got.ip, add_node.ip);

        srv.stop_server().await;
    }

    #[tokio::test]
    async fn swap_aborts_if_stopped() {
        let oracle = FakeOracle::new(false);
        let (srv, legacy_mock, libp2p_mock) =
            new_mock_server_with(Some(Arc::clone(&oracle)), |_| {});
        srv.start_server().await.expect("start");
        srv.stop_server().await;

        oracle.set_active(true);
        tokio::time::sleep(Duration::from_millis(120)).await;

        assert!(!libp2p_mock.is_started());
        assert!(legacy_mock.is_stopped());
    }

    #[tokio::test]
    async fn swap_once_guard() {
        let oracle = FakeOracle::new(false);
        let (srv, legacy_mock, libp2p_mock) =
            new_mock_server_with(Some(Arc::clone(&oracle)), |_| {});
        srv.start_server().await.expect("start");
        oracle.set_active(true);

        wait_for_condition(Duration::from_secs(5), "swap to libp2p", || {
            libp2p_mock.is_started() && srv.peer_count() == 10
        })
        .await;
        assert!(legacy_mock.is_stopped());

        // Calling swap() a second time directly must be a no-op.
        srv.swap().await;
        assert_eq!(srv.peer_count(), 10);
        srv.stop_server().await;
    }

    #[tokio::test]
    async fn legacy_start_fails() {
        let oracle = FakeOracle::new(false);
        let (srv, legacy_mock, _) = new_mock_server_with(Some(oracle), |_| {});
        legacy_mock.set_start_err(Some("port in use"));
        assert!(srv.start_server().await.is_err());
        srv.stop_server().await;
    }

    #[tokio::test]
    async fn zero_max_peers_is_the_default() {
        let oracle = FakeOracle::new(false);
        let (srv, legacy_mock, _) = new_mock_server_with(Some(oracle), |cfg| {
            cfg.max_peers = 0;
        });
        assert_eq!(srv.cfg.max_peers, DEFAULT_MAX_PEERS);
        srv.start_server().await.expect("start");
        assert!(legacy_mock.is_started());
        srv.stop_server().await;
    }

    /// `MinPeers` is the number of places the legacy backend keeps for the peers it dials itself,
    /// `MinConnectedPeers` is only for the new one (go-zenon-v1 `buildLegacy`).
    #[tokio::test]
    async fn legacy_backend_gets_min_peers_and_not_min_connected_peers() {
        let srv = SwitcherServer::new(SwitcherConfig {
            private_key: Some(generate_key()),
            max_peers: 4,
            min_peers: 1,
            min_connected_peers: 2,
            listen_addr: "127.0.0.1:0".into(),
            ..SwitcherConfig::default()
        });
        srv.start_server().await.unwrap();
        let mut dialers = Vec::new();
        for n in 1..=3 {
            let dialer = LegacyServerHandle::new(LegacyServerConfig {
                private_key: Some(generate_key()),
                listen_addr: "127.0.0.1:0".into(),
                ..LegacyServerConfig::default()
            });
            dialer.start().await.unwrap();
            dialer.add_peer(srv.self_node());
            dialers.push(dialer);
            wait_for_condition(Duration::from_secs(20), "an inbound peer", || {
                srv.peer_count() == n
            })
            .await;
        }
        srv.stop_server().await;
        for dialer in dialers {
            dialer.stop().await;
        }
    }

    #[tokio::test]
    async fn spork_already_active_mock() {
        let oracle = FakeOracle::new(true);
        let (srv, legacy_mock, libp2p_mock) = new_mock_server_with(Some(oracle), |_| {});
        srv.start_server().await.expect("start");
        assert!(!legacy_mock.is_started());
        assert!(libp2p_mock.is_started());
        assert_eq!(srv.peer_count(), 10);
        srv.stop_server().await;
    }

    #[tokio::test]
    async fn p2p_backend_libp2p_override() {
        let oracle = FakeOracle::new(false);
        let (srv, legacy_mock, libp2p_mock) =
            new_mock_server_with(Some(Arc::clone(&oracle)), |cfg| {
                cfg.p2p_backend = P2pBackend::libp2p();
            });
        srv.start_server().await.expect("start");
        assert!(!legacy_mock.is_started());
        assert!(libp2p_mock.is_started());

        oracle.set_active(true);
        tokio::time::sleep(Duration::from_millis(120)).await;
        assert!(!legacy_mock.is_started());
        srv.stop_server().await;
    }

    #[tokio::test]
    async fn p2p_backend_legacy_override() {
        let oracle = FakeOracle::new(true);
        let (srv, legacy_mock, libp2p_mock) = new_mock_server_with(Some(oracle), |cfg| {
            cfg.p2p_backend = P2pBackend::legacy();
        });
        srv.start_server().await.expect("start");
        assert!(legacy_mock.is_started());
        assert!(!libp2p_mock.is_started());
        srv.stop_server().await;
    }

    #[tokio::test]
    async fn p2p_backend_invalid_rejected() {
        let oracle = FakeOracle::new(false);
        let (srv, legacy_mock, libp2p_mock) = new_mock_server_with(Some(oracle), |cfg| {
            cfg.p2p_backend = P2pBackend::from("invalid");
        });
        assert!(srv.start_server().await.is_err());
        assert!(!legacy_mock.is_started());
        assert!(!libp2p_mock.is_started());
    }

    /// The names go-zenon-v1 `NewServer` takes for each backend.
    #[tokio::test]
    async fn p2p_backend_in_any_case_and_with_spaces() {
        for (raw, backend) in [
            (" LibP2P\t", P2pBackend::libp2p()),
            ("L\u{130}BP2P", P2pBackend::libp2p()),
            ("LEGACY\n", P2pBackend::legacy()),
            ("\u{a0}AUTO\u{2003}", P2pBackend::auto()),
            (" ", P2pBackend::auto()),
        ] {
            let oracle = FakeOracle::new(true);
            let (srv, legacy_mock, libp2p_mock) = new_mock_server_with(Some(oracle), |cfg| {
                cfg.p2p_backend = P2pBackend::from(raw);
            });
            assert_eq!(srv.cfg.p2p_backend, backend, "{raw:?}");
            srv.start_server().await.expect(raw);
            let legacy = backend == P2pBackend::legacy();
            assert_eq!(legacy_mock.is_started(), legacy, "{raw:?}");
            assert_eq!(libp2p_mock.is_started(), !legacy, "{raw:?}");
            srv.stop_server().await;
        }
    }

    #[tokio::test]
    async fn p2p_backend_empty_defaults_to_auto() {
        let oracle = FakeOracle::new(false);
        let (srv, legacy_mock, libp2p_mock) = new_mock_server_with(Some(oracle), |cfg| {
            cfg.p2p_backend = P2pBackend::from("");
        });
        srv.start_server().await.expect("start");
        assert!(legacy_mock.is_started());
        assert!(!libp2p_mock.is_started());
        srv.stop_server().await;
    }

    #[tokio::test]
    async fn delegation_nil_backend() {
        let srv = SwitcherServer::new(SwitcherConfig {
            private_key: Some(generate_key()),
            name: "test-node".to_owned(),
            max_peers: 10,
            listen_addr: format!("127.0.0.1:{}", free_port()),
            ..SwitcherConfig::default()
        });
        assert_eq!(srv.peer_count(), 0);
        assert!(srv.peers().is_empty());
        assert_eq!(srv.self_node().id, NodeId::ZERO);
        srv.add_peer(Node::new(
            NodeId::ZERO,
            IpAddr::V4(Ipv4Addr::UNSPECIFIED),
            0,
            0,
        ));
    }

    #[tokio::test]
    async fn start_failure_stops_backend_and_allows_retry() {
        for active in [false, true] {
            let oracle = FakeOracle::new(active);
            let (srv, legacy_mock, libp2p_mock) = new_mock_server_with(Some(oracle), |_| {});
            let failing = if active { &libp2p_mock } else { &legacy_mock };
            failing.set_start_err(Some("port in use"));

            assert!(srv.start_server().await.is_err());
            assert!(failing.is_stopped());
            assert!(srv.active_backend().is_none());

            {
                let mut g = failing.mu.lock();
                g.start_err = None;
                g.stopped = false;
            }
            srv.start_server().await.expect("retry start");
            assert!(failing.is_started());
            srv.stop_server().await;
            assert!(failing.is_stopped());
        }
    }

    /// Relay protocol: on every adopted peer sends `relay-from-<name>` and reports
    /// `(transport network, received text)`.
    fn relay_protocol(name: &'static str, tx: mpsc::UnboundedSender<(String, String)>) -> Protocol {
        Protocol {
            name: "znn".to_owned(),
            version: 61,
            length: 9,
            run: Arc::new(move |peer, rw| {
                let tx = tx.clone();
                Box::pin(async move {
                    crate::message::send(&*rw, 0, &format!("relay-from-{name}")).await?;
                    let mut msg = rw.read_msg().await?;
                    let text: String = msg.decode()?;
                    let _ = tx.send((peer.remote_addr().network().to_owned(), text));
                    if let Some(closed) = rw.closed() {
                        closed.cancelled().await;
                    }
                    Ok(())
                })
            }),
        }
    }

    async fn recv_relay(
        rx: &mut mpsc::UnboundedReceiver<(String, String)>,
        want_network: &str,
        want_text: &str,
    ) {
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            let (net, text) = tokio::time::timeout(left, rx.recv())
                .await
                .unwrap_or_else(|_| panic!("no {want_network} relay message {want_text:?}"))
                .expect("relay channel closed");
            if net == want_network && text == want_text {
                return;
            }
        }
    }

    /// Phase 8 cutover: two real switchers peer over DevP2P/RLPx, the `Libp2pSpork` activates,
    /// both swap atomically to the P2P-A backend on the same port, reconnect over
    /// `TCP + Noise XX + Yamux` (`/znn/eth/1`), and relay protocol messages again.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn real_switchers_cut_over_from_devp2p_to_p2p_a_and_relay_messages() {
        let oracle_a = FakeOracle::new(false);
        let oracle_b = FakeOracle::new(false);
        let key_a = generate_key();
        let key_b = generate_key();
        let port_a = free_port();
        let port_b = free_port();
        let (tx_a, mut rx_a) = mpsc::unbounded_channel();
        let (tx_b, mut rx_b) = mpsc::unbounded_channel();

        let b_node = Node::new(
            crate::discover::pubkey_id(key_b.verifying_key()),
            IpAddr::V4(Ipv4Addr::LOCALHOST),
            port_b,
            port_b,
        );
        let b_libp2p = format!(
            "/ip4/127.0.0.1/tcp/{port_b}/p2p/{}",
            crate::modern::backend::peer_id_from_ecdsa(&key_b)
        );

        let srv_b = SwitcherServer::new(SwitcherConfig {
            private_key: Some(key_b),
            name: "switcher-b".to_owned(),
            max_peers: 8,
            listen_addr: format!("127.0.0.1:{port_b}"),
            protocols: vec![relay_protocol("b", tx_b)],
            oracle: Some(Arc::clone(&oracle_b) as Arc<dyn SporkOracle>),
            poll_interval: Duration::from_millis(20),
            ..SwitcherConfig::default()
        });
        let srv_a = SwitcherServer::new(SwitcherConfig {
            private_key: Some(key_a),
            name: "switcher-a".to_owned(),
            max_peers: 8,
            min_connected_peers: 1,
            listen_addr: format!("127.0.0.1:{port_a}"),
            protocols: vec![relay_protocol("a", tx_a)],
            bootstrap_peers: vec![b_libp2p],
            oracle: Some(Arc::clone(&oracle_a) as Arc<dyn SporkOracle>),
            poll_interval: Duration::from_millis(20),
            ..SwitcherConfig::default()
        });
        srv_b.start_server().await.expect("start B (legacy)");
        srv_a.start_server().await.expect("start A (legacy)");

        // 1. DevP2P/RLPx: A dials B, both relay over `tcp` (RLPx) peers.
        srv_a.add_peer(b_node);
        recv_relay(&mut rx_a, "tcp", "relay-from-b").await;
        recv_relay(&mut rx_b, "tcp", "relay-from-a").await;
        assert_eq!(srv_a.peer_count(), 1);

        // 2. Spork activates: both swap to P2P-A on the same ports (legacy unbinds first). B
        //    swaps first so A's immediate bootstrap dial finds B's P2P-A listener (otherwise it
        //    has to wait for the next round of the maintenance loop).
        let b_legacy = srv_b.active_backend().expect("B legacy backend");
        oracle_b.set_active(true);
        srv_b.notify_activation();
        let deadline = Instant::now() + Duration::from_secs(20);
        while srv_b
            .active_backend()
            .is_none_or(|cur| Arc::ptr_eq(&cur, &b_legacy))
        {
            assert!(Instant::now() < deadline, "B did not swap to P2P-A");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        oracle_a.set_active(true);
        srv_a.notify_activation();

        // 3. A reconnects to B over P2P-A (`libp2p` network) and both relay again.
        recv_relay(&mut rx_a, "libp2p", "relay-from-b").await;
        recv_relay(&mut rx_b, "libp2p", "relay-from-a").await;
        let a_backend = srv_a.active_backend().expect("A active backend");
        assert_eq!(a_backend.peer_count(), 1);
        let a_peer = &srv_a.peers()[0];
        assert_eq!(a_peer.remote_addr().network(), "libp2p");
        assert_eq!(a_peer.name(), "switcher-b");
        assert_eq!(srv_b.peers()[0].name(), "switcher-a");
        assert_eq!(srv_a.self_node().tcp, port_a);

        tokio::time::timeout(Duration::from_secs(10), srv_a.stop_server())
            .await
            .expect("stop A");
        tokio::time::timeout(Duration::from_secs(10), srv_b.stop_server())
            .await
            .expect("stop B");
    }

    /// Go refuses such a message in `WriteMsg` of either transport and leaves it to the protocol
    /// what to do then.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_message_over_the_limit_does_not_end_the_session() {
        use crate::legacy::MAX_MESSAGE_SIZE;

        for backend in [P2pBackend::legacy(), P2pBackend::libp2p()] {
            let (tx, mut rx) = mpsc::unbounded_channel();
            let protocol = Protocol {
                name: "znn".to_owned(),
                version: 61,
                length: 9,
                run: Arc::new(move |_, rw| {
                    let tx = tx.clone();
                    Box::pin(async move {
                        for size in [MAX_MESSAGE_SIZE + 1, MAX_MESSAGE_SIZE] {
                            let msg = Msg::from_bytes(3, vec![0x80; size as usize]);
                            let sent = rw.write_msg(msg).await;
                            let refused = matches!(sent, Err(P2pError::MsgTooLarge));
                            assert_eq!(refused, size > MAX_MESSAGE_SIZE, "{sent:?}");
                        }
                        let got = rw.read_msg().await?;
                        let _ = tx.send((got.code, got.size));
                        rw.read_msg().await.map(drop)
                    })
                }),
            };
            let node = |protocol| {
                SwitcherServer::new(SwitcherConfig {
                    private_key: Some(generate_key()),
                    max_peers: 8,
                    listen_addr: format!("127.0.0.1:{}", free_port()),
                    protocols: vec![protocol],
                    p2p_backend: backend.clone(),
                    ..SwitcherConfig::default()
                })
            };
            let (a, b) = (node(protocol.clone()), node(protocol));
            a.start_server().await.unwrap();
            b.start_server().await.unwrap();
            a.add_peer(b.self_node());
            for _ in 0..2 {
                let got = tokio::time::timeout(Duration::from_secs(20), rx.recv()).await;
                let got = got.unwrap_or_else(|_| panic!("{backend:?}: nothing came"));
                assert_eq!(got, Some((3, MAX_MESSAGE_SIZE)), "{backend:?}");
            }
            assert_eq!((a.peer_count(), b.peer_count()), (1, 1), "{backend:?}");
            a.stop_server().await;
            b.stop_server().await;
        }
    }

    mod cutover;
}
