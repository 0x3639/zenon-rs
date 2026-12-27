//! Zenon engine configuration (`zenon/config.go`).

use std::path::PathBuf;
use std::sync::Arc;

use zenon_common::params::ProtocolParams;
use zenon_genesis::GenesisConfig;
use zenon_protocol::FatalHandler;
use zenon_store::StoreConfig;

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
    /// Genesis of the network. It wins over [`Self::genesis_file`]; without either, an existing
    /// database keeps its own genesis and a new one gets the embedded Alphanet genesis.
    pub genesis_config: Option<Arc<GenesisConfig>>,
    /// Path of a genesis file, or empty.
    pub genesis_file: String,
    /// Configured `PlasmaProfile`, as written by the operator.
    pub plasma_profile: String,
    /// Bounds live ledger subscriptions across all RPC connections; `0` selects
    /// the subscribe server's default (`DefaultMaxSubscriptions`).
    pub max_subscriptions: usize,
    /// Parameters to use instead of the Alphanet ones (zero global mutables).
    pub params: Option<Arc<ProtocolParams>>,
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
            .field("genesis_config", &self.genesis_config.is_some())
            .field("genesis_file", &self.genesis_file)
            .field("plasma_profile", &self.plasma_profile)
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
            genesis_config: None,
            genesis_file: String::new(),
            plasma_profile: String::new(),
            max_subscriptions: 0,
            params: None,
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
