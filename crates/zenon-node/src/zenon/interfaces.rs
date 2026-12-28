//! Core Zenon orchestrator interface (`zenon/interfaces.go`).

use std::any::Any;
use std::sync::Arc;

use zenon_chain::{Chain, ChainError};
use zenon_common::cancel::CancellationToken;
use zenon_common::define_error;
use zenon_common::params::ProtocolParams;
use zenon_common::sync::RwLock;
use zenon_common::task::TaskGroup;
use zenon_consensus::{Consensus, ConsensusError};
use zenon_p2p::Server as P2pServer;
use zenon_pillar::{Manager as PillarManager, PillarError};
use zenon_protocol::{Broadcaster, ProtocolManager};
use zenon_store::StoreError;
use zenon_vm::verifier::Verifier;
use zenon_vm::Supervisor;
use zenon_wallet::Manager as WalletManager;

use crate::zenon::config::ZenonConfig;
use crate::zenon::zenon::FatalState;

pub use crate::BoxFuture;

define_error! {
    /// Errors returned by [`Zenon`] construction, initialization, start, or shutdown.
    #[derive(Debug)]
    pub enum ZenonError {
        /// The unified `zenon-store` (`<DataDir>/nom`) could not be opened.
        OpenStore(err: StoreError) => "open chain database: {err}",
        #[from]
        Chain(err: ChainError) => "{err}",
        #[from]
        Consensus(err: ConsensusError) => "{err}",
        #[from]
        Pillar(err: PillarError) => "{err}",
        Subscribe(msg: String) => "subscribe server error: {msg}",
        /// The data directory holds a go-zenon LevelDB or a zenon-rs v1 `fjall` database that
        /// the v2 `zenon-store` cannot read (see [`crate::zenon::legacy_db`]).
        LegacyDataDir(msg: String) => "{msg}",
        Other(msg: String) => "{msg}",
        Multiple(errs: ErrorList) => "multiple errors: {errs}",
    }
}

/// Several error messages rendered as `"a; b"`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ErrorList(pub Vec<String>);

impl std::fmt::Display for ErrorList {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0.join("; "))
    }
}

impl ZenonError {
    /// Joins several shutdown errors (`None` when empty).
    #[must_use]
    pub fn join(mut errs: Vec<String>) -> Option<Self> {
        match errs.len() {
            0 => None,
            1 => Some(Self::Other(errs.remove(0))),
            _ => Some(Self::Multiple(ErrorList(errs))),
        }
    }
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
/// Owns the chain, consensus, verifier, protocol manager, pillar producer, broadcaster, the
/// single shared VM [`Supervisor`], and per-instance `ProtocolParams` + `SubscribeHook`,
/// running their shared `init` / `start` / `stop` lifecycle in strict dependency order
/// (`docs/ARCHITECTURE_UPGRADE_PLAN.md` §7.1).
pub trait Zenon: Send + Sync {
    fn init(&self) -> Result<(), ZenonError>;
    fn start(&self) -> Result<(), ZenonError>;
    fn stop(&self) -> BoxFuture<'_, Result<(), ZenonError>>;

    /// Starts the block producer, which [`Zenon::start`] leaves to the node: only one whose RPC
    /// endpoints are open makes blocks (go-zenon-v1 `startLocked`).
    fn start_producer(&self) -> Result<(), ZenonError> {
        Ok(())
    }

    /// Stops only the block producer (the first shutdown step, before the RPC drain);
    /// [`Zenon::stop`] skips an already stopped producer.
    fn stop_producer(&self) -> BoxFuture<'_, Result<(), ZenonError>> {
        Box::pin(async { Ok(()) })
    }

    fn chain(&self) -> Arc<Chain>;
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
    /// The node's single shared VM supervisor (also used by the chain bridge, the pillar
    /// producer and `ledger.publishRawTransaction`).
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

    /// Group tracking the node's background RPC work, joined by [`Zenon::stop`] before storage
    /// closes.
    fn background_tasks(&self) -> Option<Arc<TaskGroup>> {
        None
    }

    /// Where a failure is recorded after which the node cannot go on safely.
    fn fatal_state(&self) -> Option<Arc<FatalState>> {
        None
    }

    /// That failure, if there was one.
    fn fatal_error(&self) -> Option<String> {
        self.fatal_state().and_then(|state| state.error())
    }

    /// Token cancelled by such a failure. Whoever runs the node has to stop it then.
    fn halted(&self) -> Option<CancellationToken> {
        self.fatal_state().map(|state| state.halted())
    }
}
