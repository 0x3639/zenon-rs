//! Zenon engine configuration (`zenon/config.go`).

use std::path::PathBuf;
use std::sync::Arc;

use zenon_chain::store::Genesis;
use zenon_common::db::{new_leveldb, new_leveldb_manager, Db, DbError, FjallDb, LdbManager};
use zenon_common::params::ProtocolParams;
use zenon_protocol::FatalHandler;
use zenon_wallet::KeyPair;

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
    /// Optional fail-closed fatal handler (defaults to `process_exit_fatal_handler()`).
    pub fatal_handler: Option<FatalHandler>,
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
            fatal_handler: None,
        }
    }
}

impl ZenonConfig {
    /// Opens a versioned [`LdbManager`] rooted at `<data_dir>/<inside>` (e.g. `"nom"`).
    pub fn new_db_manager(&self, inside: &str) -> Result<Arc<LdbManager>, DbError> {
        let dir = self.data_dir.join(inside);
        new_leveldb_manager(&dir)
    }

    /// Opens a plain [`FjallDb`] at `<data_dir>/<inside>` (e.g. `"consensus"`), returning
    /// both the [`Db`] trait object and the underlying [`FjallDb`] handle so the caller
    /// can close it cleanly on shutdown.
    pub fn new_level_db(&self, inside: &str) -> Result<(Arc<dyn Db>, Arc<FjallDb>), DbError> {
        let dir = self.data_dir.join(inside);
        new_leveldb(&dir)
    }
}
