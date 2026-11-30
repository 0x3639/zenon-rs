//! Top-level [`Node`] container owning data-directory locking, wallet, Zenon core,
//! dual-stack P2P switcher, and HTTP/WebSocket RPC servers (`node/node.go`).

use std::fs::{self, File, OpenOptions};
use std::path::Path;
use std::sync::Arc;

use fs2::FileExt as _;
use parking_lot::RwLock as SyncRwLock;
use tokio::sync::RwLock as AsyncRwLock;
use tokio_util::sync::CancellationToken;
use zenon_chain::Chain;
use zenon_common::logs::targets;
use zenon_common::types::ImplementedSpork;
use zenon_p2p::libp2p::parse_bootstrap_peers;
use zenon_p2p::switcher::{SporkOracle, SwitcherConfig, SwitcherServerHandle};
use zenon_p2p::Server as P2pServer;
use zenon_wallet::Manager as WalletManager;

use crate::node::config::{join_host_port, Config};
use crate::node::errors::{convert_file_lock_error, NodeError};
use crate::node::rpc_exposure::{compute_rpc_exposure_warnings, RpcExposureWarning};
use crate::node::rpcstack::HttpServer;
use crate::rpc::apis::get_public_apis;
use crate::rpc::server::{origin_rule_admits_any_host, Api, DEFAULT_HTTP_TIMEOUTS};
use crate::zenon::{Zenon, ZenonImpl};

/// Node-side adapter implementing [`SporkOracle`] over [`Chain`] (`node.sporkOracle`).
struct ChainSporkOracle {
    chain: Arc<dyn Chain>,
    libp2p_spork: ImplementedSpork,
}

impl SporkOracle for ChainSporkOracle {
    fn is_libp2p_active(&self) -> bool {
        self.chain
            .get_frontier_momentum_store()
            .and_then(|store| store.is_spork_active(&self.libp2p_spork).ok())
            .unwrap_or(false)
    }
}

pub(crate) struct NodeState {
    pub(crate) started: bool,
    pub(crate) stopped: bool,
    pub(crate) data_dir_lock: Option<File>,
    pub(crate) rpc_apis: Vec<Api>,
    pub(crate) wallet_manager: Option<Arc<SyncRwLock<WalletManager>>>,
    pub(crate) server: Option<Arc<dyn P2pServer>>,
    pub(crate) zenon: Option<Arc<dyn Zenon>>,
}

/// Top-level Zenon node container (`node.Node`, `OWNERSHIP.tsv` Node lifecycle rules).
pub struct Node {
    pub(crate) config: Config,
    pub(crate) http: Arc<HttpServer>,
    pub(crate) ws: Arc<HttpServer>,
    pub(crate) state: AsyncRwLock<NodeState>,
    /// Lock-free snapshots for synchronous accessors (`zenon()`, `wallet_manager()`).
    zenon_ref: Option<Arc<dyn Zenon>>,
    wallet_ref: Option<Arc<SyncRwLock<WalletManager>>>,
    stop_token: CancellationToken,
}

impl Node {
    /// Prepares a [`Node`] from `conf` without starting it (`node.NewNode`):
    /// acquires the data-directory `.lock`, starts the wallet manager, builds the
    /// Zenon core, and assembles the dual-stack P2P switcher server.
    ///
    /// On any failure after acquiring the data-directory lock, every partially
    /// initialized resource (wallet, Zenon core DBs, `.lock`) is released before
    /// returning the error so callers can retry.
    pub fn new(conf: Config) -> Result<Arc<Self>, NodeError> {
        tracing::info!(target: targets::NODE, "preparing node ... ");

        let data_dir_lock = open_data_dir_lock(&conf.data_path)?;

        let wallet_manager = Arc::new(SyncRwLock::new(WalletManager::new(
            conf.make_wallet_config(),
        )));

        // Cleanup guard releasing wallet, zenon DBs, and data-dir lock on any construction error.
        struct CleanupGuard {
            wallet: Option<Arc<SyncRwLock<WalletManager>>>,
            zenon: Option<Arc<ZenonImpl>>,
            lock: Option<File>,
            armed: bool,
        }
        impl Drop for CleanupGuard {
            fn drop(&mut self) {
                if !self.armed {
                    return;
                }
                if let Some(ref wm) = self.wallet {
                    wm.write().stop();
                }
                if let Some(ref z) = self.zenon {
                    if let Err(err) = z.close_unstarted() {
                        tracing::error!(
                            target: targets::NODE,
                            reason = %err,
                            "cleanup: failed to stop zenon"
                        );
                    }
                }
                release_data_dir_lock(&mut self.lock);
            }
        }

        let mut cleanup = CleanupGuard {
            wallet: Some(Arc::clone(&wallet_manager)),
            zenon: None,
            lock: data_dir_lock,
            armed: true,
        };

        // Start wallet manager.
        if let Err(err) = wallet_manager.write().start() {
            tracing::error!(target: targets::NODE, reason = %err, "failed to start wallet");
            return Err(NodeError::Other(err.to_string()));
        }

        // Build Zenon core.
        let zenon_config = conf.make_zenon_config(&mut wallet_manager.write())?;
        let z_impl = match ZenonImpl::new(zenon_config) {
            Ok(z) => z,
            Err(err) => {
                tracing::error!(target: targets::NODE, reason = %err, "failed to create zenon");
                return Err(NodeError::Zenon(err));
            }
        };
        cleanup.zenon = Some(Arc::clone(&z_impl));

        // Build P2P switcher server, validating both bootstrap lists up front.
        let net_config = conf.make_net_config();
        let legacy_bootstrap = net_config
            .nodes()
            .map_err(|e| NodeError::Other(format!("parse legacy seeders: {e}")))?;
        let libp2p_bootstrap = parse_bootstrap_peers(&net_config.bootstrap_peers)
            .map_err(|e| NodeError::Other(format!("parse libp2p bootstrap peers: {e}")))?;
        let listen_addr =
            join_host_port(&net_config.listen_addr, i64::from(net_config.listen_port))
                .map_err(|e| NodeError::Other(format!("invalid p2p listen address: {e}")))?;

        let oracle: Arc<dyn SporkOracle> = Arc::new(ChainSporkOracle {
            chain: z_impl.chain(),
            libp2p_spork: z_impl.params().spork_ids.libp2p,
        });

        let switcher_cfg = SwitcherConfig {
            private_key: Some(net_config.resolve_private_key()),
            name: net_config.name.clone(),
            max_peers: net_config.max_peers,
            min_connected_peers: net_config.min_connected_peers,
            max_pending_peers: net_config.max_pending_peers,
            listen_addr,
            protocols: z_impl
                .protocol()
                .map(|p| p.sub_protocols.clone())
                .unwrap_or_default(),
            legacy_bootstrap_nodes: legacy_bootstrap,
            node_database: net_config.node_database.clone(),
            libp2p_bootstrap_peers: libp2p_bootstrap,
            nat_port_map: net_config.nat_port_map,
            peerstore_dir: net_config.peerstore_dir.clone(),
            p2p_backend: net_config.p2p_backend.clone(),
            oracle: Some(oracle),
            ..SwitcherConfig::default()
        };

        let p2p_server: Arc<dyn P2pServer> = Arc::new(SwitcherServerHandle::new(switcher_cfg));
        z_impl.set_p2p_server(Some(Arc::clone(&p2p_server)));
        z_impl.set_wallet_manager(Some(Arc::clone(&wallet_manager)));

        let z_dyn: Arc<dyn Zenon> = z_impl;
        let lock_file = cleanup.lock.take();
        cleanup.armed = false;

        Ok(Arc::new(Self {
            config: conf,
            http: HttpServer::new(DEFAULT_HTTP_TIMEOUTS),
            ws: HttpServer::new(DEFAULT_HTTP_TIMEOUTS),
            state: AsyncRwLock::new(NodeState {
                started: false,
                stopped: false,
                data_dir_lock: lock_file,
                rpc_apis: Vec::new(),
                wallet_manager: Some(Arc::clone(&wallet_manager)),
                server: Some(p2p_server),
                zenon: Some(Arc::clone(&z_dyn)),
            }),
            zenon_ref: Some(z_dyn),
            wallet_ref: Some(wallet_manager),
            stop_token: CancellationToken::new(),
        }))
    }

    /// Constructs a lightweight [`Node`] with custom subsystems for unit testing.
    #[cfg(test)]
    pub(crate) fn new_for_test(
        config: Config,
        server: Option<Arc<dyn P2pServer>>,
        zenon: Option<Arc<dyn Zenon>>,
        wallet_manager: Option<Arc<SyncRwLock<WalletManager>>>,
        rpc_apis: Vec<Api>,
    ) -> Arc<Self> {
        Arc::new(Self {
            config,
            http: HttpServer::new(DEFAULT_HTTP_TIMEOUTS),
            ws: HttpServer::new(DEFAULT_HTTP_TIMEOUTS),
            state: AsyncRwLock::new(NodeState {
                started: false,
                stopped: false,
                data_dir_lock: None,
                rpc_apis,
                wallet_manager: wallet_manager.clone(),
                server,
                zenon: zenon.clone(),
            }),
            zenon_ref: zenon,
            wallet_ref: wallet_manager,
            stop_token: CancellationToken::new(),
        })
    }

    /// Brings the node online (`node.Node.Start`): initializes and starts the Zenon core,
    /// starts the P2P switcher server, registers public RPC APIs, starts HTTP/WS RPC
    /// endpoints, and logs any RPC exposure warnings.
    ///
    /// If any step after `start_zenon` fails, [`Node::unwind_start`] releases every started
    /// resource directly while `self.state` write lock is held (NEVER re-acquiring the lock).
    pub async fn start(&self) -> Result<(), NodeError> {
        let mut state = self.state.write().await;
        if state.stopped {
            return Err(NodeError::NodeStopped);
        }
        if state.started {
            return Err(NodeError::NodeRunning);
        }

        // A failure inside start_zenon itself is not unwound here (matching Go node/node.go:226).
        start_zenon(&state)?;

        if let Some(ref server) = state.server {
            if let Err(err) = server.start().await {
                self.unwind_start(&mut state).await;
                return Err(NodeError::Other(err.to_string()));
            }
        }

        if state.rpc_apis.is_empty() {
            if let Some(ref z) = state.zenon {
                state.rpc_apis = get_public_apis(z, state.server.clone());
            }
        }

        let apis = state.rpc_apis.clone();
        if let Err(err) = self.start_rpc(&apis).await {
            tracing::error!(target: targets::NODE, reason = %err, "failed to start rpc");
            self.unwind_start(&mut state).await;
            return Err(err);
        }

        self.warn_rpc_exposure();
        state.started = true;
        Ok(())
    }

    /// Releases resources acquired by a failed [`Node::start`] while the caller ALREADY holds
    /// `self.state` write lock (`OWNERSHIP.tsv`: MUST NOT re-acquire `self.state`).
    async fn unwind_start(&self, state: &mut NodeState) {
        tracing::info!(target: targets::NODE, "unwinding failed start ...");
        if let Some(ref server) = state.server {
            server.stop().await;
        }
        self.stop_rpc().await;
        if let Some(ref z) = state.zenon {
            if let Err(err) = z.stop().await {
                tracing::error!(target: targets::NODE, reason = %err, "unwind: failed to stop zenon");
            }
        }
        if let Some(ref wm) = state.wallet_manager {
            wm.write().stop();
        }
        release_data_dir_lock(&mut state.data_dir_lock);
        state.stopped = true;
        self.stop_token.cancel();
    }

    /// Shuts the node down in reverse of [`Node::start`] (`node.Node.Stop`):
    /// stops P2P, wallet, Zenon core, HTTP/WS RPC servers, releases the data-dir lock, and
    /// unblocks [`Node::wait`].
    ///
    /// Idempotent (a second call returns `Ok(())`). Every cleanup step runs even when an
    /// earlier one fails; wallet and Zenon core errors are joined via [`NodeError::join`].
    pub async fn stop(&self) -> Result<(), NodeError> {
        let mut state = self.state.write().await;
        if state.stopped {
            return Ok(());
        }
        state.stopped = true;

        let mut errs: Vec<NodeError> = Vec::new();

        tracing::info!(target: targets::NODE, "stopping p2p server ...");
        if let Some(ref server) = state.server {
            server.stop().await;
        }

        if let Some(ref wm) = state.wallet_manager {
            wm.write().stop();
        } else {
            tracing::error!(
                target: targets::NODE,
                reason = %NodeError::NodeStopped,
                "failed to stop wallet"
            );
            errs.push(NodeError::NodeStopped);
        }

        if let Some(ref z) = state.zenon {
            if let Err(err) = z.stop().await {
                tracing::error!(target: targets::NODE, reason = %err, "failed to stop zenon");
                errs.push(NodeError::Zenon(err));
            }
        } else {
            tracing::error!(
                target: targets::NODE,
                reason = %NodeError::NodeStopped,
                "failed to stop zenon"
            );
            errs.push(NodeError::NodeStopped);
        }

        self.stop_rpc().await;
        release_data_dir_lock(&mut state.data_dir_lock);
        self.stop_token.cancel();

        match NodeError::join(errs) {
            Some(err) => Err(err),
            None => Ok(()),
        }
    }

    /// Blocks until the node has been stopped (`node.Node.Wait`).
    pub async fn wait(&self) {
        self.stop_token.cancelled().await;
    }

    /// Returns the node's configuration (`Node.Config`).
    pub fn config(&self) -> &Config {
        &self.config
    }

    /// Returns the node's Zenon core (`Node.Zenon`).
    pub fn zenon(&self) -> Result<Arc<dyn Zenon>, NodeError> {
        self.zenon_ref.clone().ok_or(NodeError::NodeStopped)
    }

    /// Returns the node's wallet manager (`Node.WalletManager`).
    pub fn wallet_manager(&self) -> Result<Arc<SyncRwLock<WalletManager>>, NodeError> {
        self.wallet_ref.clone().ok_or(NodeError::NodeStopped)
    }

    /// Returns the active HTTP RPC listen address (or configured endpoint when stopped).
    pub fn http_endpoint(&self) -> String {
        let live = self.http.listen_addr();
        if !live.is_empty() {
            live
        } else {
            self.config.http_endpoint()
        }
    }

    /// Returns the active WebSocket RPC listen address (or configured endpoint when stopped).
    pub fn ws_endpoint(&self) -> String {
        if self.ws.ws_allowed() {
            let live = self.ws.listen_addr();
            if !live.is_empty() {
                return live;
            }
        } else if self.http.ws_allowed() {
            let live = self.http.listen_addr();
            if !live.is_empty() {
                return live;
            }
        }
        self.config.ws_endpoint()
    }

    /// Computes structured RPC exposure warnings for the node's live listeners.
    pub fn rpc_exposure_warning_records(&self) -> Vec<RpcExposureWarning> {
        let exposures = [self.http.exposure(), self.ws.exposure()];
        compute_rpc_exposure_warnings(&exposures, origin_rule_admits_any_host)
    }

    /// Returns human-readable RPC exposure warning lines for console display
    /// (`Node.RPCExposureWarnings`).
    pub fn rpc_exposure_warnings(&self) -> Vec<String> {
        self.rpc_exposure_warning_records()
            .into_iter()
            .map(|w| w.to_string())
            .collect()
    }

    /// Logs each live RPC exposure warning at `WARN` level (`Node.warnRPCExposure`).
    pub fn warn_rpc_exposure(&self) {
        for w in self.rpc_exposure_warning_records() {
            match w.key {
                "endpoint" => {
                    tracing::warn!(target: targets::NODE, endpoint = %w.val, "{}", w.msg)
                }
                "cors" => tracing::warn!(target: targets::NODE, cors = %w.val, "{}", w.msg),
                "vhosts" => tracing::warn!(target: targets::NODE, vhosts = %w.val, "{}", w.msg),
                "origins" => {
                    tracing::warn!(target: targets::NODE, origins = %w.val, "{}", w.msg)
                }
                _ => tracing::warn!(target: targets::NODE, key = w.key, val = %w.val, "{}", w.msg),
            }
        }
    }

    #[cfg(test)]
    pub(crate) async fn open_data_dir_for_test(&self) -> Result<(), NodeError> {
        let lock = open_data_dir_lock(&self.config.data_path)?;
        self.state.write().await.data_dir_lock = lock;
        Ok(())
    }
}

fn start_zenon(state: &NodeState) -> Result<(), NodeError> {
    let Some(ref z) = state.zenon else {
        return Err(NodeError::NodeStopped);
    };
    if let Err(err) = z.init() {
        tracing::error!(target: targets::NODE, reason = %err, "failed to init zenon");
        return Err(NodeError::Zenon(err));
    }
    if let Err(err) = z.start() {
        tracing::error!(target: targets::NODE, reason = %err, "failed to start zenon");
        return Err(NodeError::Zenon(err));
    }
    Ok(())
}

/// Ensures `data_path` exists (`0700` on Unix) and acquires an exclusive non-blocking OS lock
/// on `<data_path>/.lock` (`Node.openDataDir`).
pub(crate) fn open_data_dir_lock(data_path: &str) -> Result<Option<File>, NodeError> {
    if data_path.is_empty() {
        return Ok(None);
    }

    create_dir_all_0700(Path::new(data_path))?;
    tracing::info!(
        target: targets::NODE,
        data_path = %data_path,
        "successfully ensured DataPath exists"
    );

    let lock_path = Path::new(data_path).join(".lock");
    let file = OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .truncate(false)
        .open(&lock_path)?;

    if let Err(err) = file.try_lock_exclusive() {
        tracing::info!(
            target: targets::NODE,
            reason = %err,
            "unable to acquire file-lock"
        );
        return Err(convert_file_lock_error(err));
    }

    tracing::info!(target: targets::NODE, "successfully locked dataDir");
    Ok(Some(file))
}

/// Releases and drops the data-directory lock file if held (`Node.closeDataDir`).
pub(crate) fn release_data_dir_lock(lock_slot: &mut Option<File>) {
    tracing::info!(target: targets::NODE, "releasing dataDir lock ... ");
    if let Some(file) = lock_slot.take() {
        if let Err(err) = file.unlock() {
            tracing::error!(
                target: targets::NODE,
                reason = %err,
                "can't release dataDir lock"
            );
        }
    }
}

fn create_dir_all_0700(path: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt as _;
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(path)
    }
    #[cfg(not(unix))]
    {
        fs::create_dir_all(path)
    }
}
