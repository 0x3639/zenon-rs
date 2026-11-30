//! Core Zenon orchestrator interface (`zenon/interfaces.go`).

use std::any::Any;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use parking_lot::RwLock;
use zenon_chain::cache::storage::CacheStorageError;
use zenon_chain::{Chain, ChainError};
use zenon_common::db::DbError;
use zenon_common::params::ProtocolParams;
use zenon_consensus::{Consensus, ConsensusError};
use zenon_p2p::Server as P2pServer;
use zenon_pillar::{Manager as PillarManager, PillarError};
use zenon_protocol::{Broadcaster, ProtocolManager};
use zenon_vm::verifier::Verifier;
use zenon_vm::Supervisor;
use zenon_wallet::Manager as WalletManager;

use crate::zenon::config::ZenonConfig;

/// Boxed `Send` future returned by asynchronous [`Zenon`] and [`SubscribeHook`] lifecycle methods.
pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Errors returned by [`Zenon`] construction, initialization, start, or shutdown.
#[derive(Debug, thiserror::Error)]
pub enum ZenonError {
    #[error("open chain database: {0}")]
    OpenChainDb(#[source] DbError),
    #[error("open cache database: {0}")]
    OpenCacheDb(#[source] CacheStorageError),
    #[error("open consensus database: {0}")]
    OpenConsensusDb(#[source] DbError),
    #[error(transparent)]
    Chain(#[from] ChainError),
    #[error(transparent)]
    Consensus(#[from] ConsensusError),
    #[error(transparent)]
    Pillar(#[from] PillarError),
    #[error(transparent)]
    Db(#[from] DbError),
    #[error("subscribe server error: {0}")]
    Subscribe(String),
    /// The data directory holds a go-zenon LevelDB database that the `fjall`-backed
    /// `zenon-rs` storage cannot read (see [`crate::zenon::legacy_db`]).
    #[error("{0}")]
    LegacyLevelDbDataDir(String),
    #[error("{0}")]
    Other(String),
    #[error("multiple errors: {}", .0.join("; "))]
    Multiple(Vec<String>),
}

/// Per-instance lifecycle and downcast hook for the RPC subscription server
/// (`rpc/api/subscribe::Server`), eliminating Go's global subscribe singleton (`PORTING.md` §5.3).
///
/// The concrete `SubscribeServer` in `crate::rpc` implements this trait so `zenon` can drive
/// its `init`/`start`/`stop`/`set_max_subscriptions` lifecycle in exact dependency order while
/// `rpc::apis` recovers `Arc<SubscribeServer>` via `as_any_arc().downcast()`.
pub trait SubscribeHook: Send + Sync {
    fn init(&self) -> Result<(), ZenonError>;
    fn start(&self) -> Result<(), ZenonError>;
    fn stop(&self) -> BoxFuture<'_, Result<(), ZenonError>>;
    fn set_max_subscriptions(&self, max: usize);
    fn as_any_arc(self: Arc<Self>) -> Arc<dyn Any + Send + Sync>;
}

/// Core Zenon node orchestrator (`zenon.Zenon`).
///
/// Owns the chain, consensus, verifier, protocol manager, pillar producer, broadcaster,
/// VM supervisor, and per-instance `ProtocolParams` + `SubscribeHook`, running their shared
/// `init` / `start` / `stop` lifecycle in strict dependency order (`PORTING.md` §5.2).
pub trait Zenon: Send + Sync {
    fn init(&self) -> Result<(), ZenonError>;
    fn start(&self) -> Result<(), ZenonError>;
    fn stop(&self) -> BoxFuture<'_, Result<(), ZenonError>>;

    fn chain(&self) -> Arc<dyn Chain>;
    fn consensus(&self) -> Arc<dyn Consensus>;
    fn verifier(&self) -> Option<Arc<dyn Verifier>>;
    fn protocol(&self) -> Option<Arc<ProtocolManager>>;
    fn producer(&self) -> Option<Arc<dyn PillarManager>>;

    /// Convenience alias for [`Zenon::producer`].
    fn pillar(&self) -> Option<Arc<dyn PillarManager>> {
        self.producer()
    }

    fn config(&self) -> Option<&ZenonConfig>;
    fn broadcaster(&self) -> Arc<dyn Broadcaster>;
    fn supervisor(&self) -> Arc<Supervisor>;
    fn params(&self) -> Arc<ProtocolParams>;

    fn p2p_server(&self) -> Option<Arc<dyn P2pServer>> {
        None
    }

    fn wallet_manager(&self) -> Option<Arc<RwLock<WalletManager>>> {
        None
    }

    fn subscribe_server(&self) -> Option<Arc<dyn SubscribeHook>> {
        None
    }
}
