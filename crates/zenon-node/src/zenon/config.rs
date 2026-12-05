//! Zenon engine configuration (`zenon/config.go`).

use std::path::PathBuf;
use std::sync::Arc;

use zenon_chain::store::Genesis;
use zenon_common::params::ProtocolParams;
use zenon_protocol::FatalHandler;
use zenon_store::StoreConfig;
use zenon_wallet::KeyPair;

/// Name of the unified `zenon-store` directory under `<DataDir>` (chain, cache and consensus
/// tables live in one `VersionedStore`).
pub const STORE_DIR_NAME: &str = "nom";

/// What the node does when canonical chain state becomes uncertain (a failed momentum insert,
/// branch restore or cache rollback; Go `log.Crit` + `os.Exit(2)`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum NodeFatalPolicy {
    /// Log and terminate the process with this exit code (`znnd`: `ExitProcess(2)`).
    ExitProcess(i32),
    /// Record the failure, halt the node (`Node::wait` returns) and surface it through
    /// `Zenon::fatal_error` / `Node::fatal_error`, never calling `std::process::exit`
    /// (`libznn` FFI hosts and tests).
    #[default]
    ReturnError,
}

/// Parameters required to construct a Zenon core node (`zenon.Config`).
#[derive(Clone)]
pub struct ZenonConfig {
    pub min_peers: usize,
    pub min_connected_peers: usize,
    pub data_dir: PathBuf,
    pub producing_key_pair: Option<Arc<KeyPair>>,
    pub genesis_config: Option<Arc<dyn Genesis>>,
    /// Bounds live ledger subscriptions across all RPC connections; `0` selects
    /// the subscribe server's default (`DefaultMaxSubscriptions`).
    pub max_subscriptions: usize,
    /// Per-instance overridable protocol parameters (zero global mutables).
    pub params: Arc<ProtocolParams>,
    /// How fatal canonical-state failures are handled.
    pub fatal_policy: NodeFatalPolicy,
    /// Optional explicit fatal handler, overriding [`ZenonConfig::fatal_policy`].
    pub fatal_handler: Option<FatalHandler>,
    /// `zenon-store` tuning (hot cache, `redb` cache, flush policy).
    pub store_config: StoreConfig,
}

/// Go-parity alias for [`ZenonConfig`].
pub type Config = ZenonConfig;

impl std::fmt::Debug for ZenonConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ZenonConfig")
            .field("min_peers", &self.min_peers)
            .field("min_connected_peers", &self.min_connected_peers)
            .field("data_dir", &self.data_dir)
            .field("producing_key_pair", &self.producing_key_pair.is_some())
            .field("genesis_config", &self.genesis_config.is_some())
            .field("max_subscriptions", &self.max_subscriptions)
            .field("fatal_policy", &self.fatal_policy)
            .field("fatal_handler", &self.fatal_handler.is_some())
            .field("store_config", &self.store_config)
            .finish()
    }
}

impl Default for ZenonConfig {
    fn default() -> Self {
        Self {
            min_peers: 0,
            min_connected_peers: 0,
            data_dir: PathBuf::new(),
            producing_key_pair: None,
            genesis_config: None,
            max_subscriptions: 0,
            params: Arc::new(ProtocolParams::default()),
            fatal_policy: NodeFatalPolicy::default(),
            fatal_handler: None,
            store_config: StoreConfig::default(),
        }
    }
}

impl ZenonConfig {
    /// `<data_dir>/nom`: the unified `zenon-store` directory.
    #[must_use]
    pub fn store_dir(&self) -> PathBuf {
        self.data_dir.join(STORE_DIR_NAME)
    }
}
