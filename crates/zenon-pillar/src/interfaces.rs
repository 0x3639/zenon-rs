//! Pillar producer manager interface (`pillar/interfaces.go`).

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use zenon_common::task::Task;
use zenon_common::types::Address;
use zenon_consensus::ProducerEvent;
use zenon_wallet::KeyPair;

use crate::errors::PillarError;

/// Boxed `Send` future returned by the asynchronous [`Manager`] methods.
pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// The node's block producer (`pillar.Manager`).
///
/// While it is started it runs the slots of its pillar, whose key is supplied through
/// [`Manager::set_coin_base`] and reported by [`Manager::get_coin_base`]. The mock node does not
/// start it, but runs each slot itself with [`Manager::process`].
pub trait Manager: Send + Sync {
    fn init(&self) -> Result<(), PillarError>;
    /// Starts to run the slots of the pillar whose key is set by now, if there is one. Must be
    /// called inside a Tokio runtime; idempotent while running.
    fn start(&self) -> Result<(), PillarError>;
    /// Stops the slot scheduler (ending any running slot), closes the worker and waits for every
    /// producer task.
    fn stop(&self) -> BoxFuture<'_, Result<(), PillarError>>;

    /// Force-processes `e` (used by the testing environment) and returns the task doing the
    /// work so the caller can wait for it, or `None` when the worker has been stopped.
    ///
    /// The `shouldProcess` gate is skipped. The task is also tracked by the worker (Go
    /// `children`), so dropping the returned handle does not cancel production; call
    /// [`Task::force_stop`] to end it early, and [`Task::wait`] to wait for it.
    fn process(&self, e: ProducerEvent) -> BoxFuture<'_, Option<Arc<Task>>>;

    fn set_coin_base(&self, coinbase: Option<Arc<KeyPair>>);
    fn get_coin_base(&self) -> Option<Address>;
}
