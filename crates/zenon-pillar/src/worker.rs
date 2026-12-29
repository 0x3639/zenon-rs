//! Momentum and contract-receive producer worker (`pillar/worker.go`).
//!
//! The worker is processed once per local producer event and automatically stops when the
//! event ends.
//!
//! # Concurrency (`OWNERSHIP.tsv`, `pillar manager / worker`)
//!
//! - `working` (Go `working sync.Mutex`) serializes producer slots. It is acquired **inside**
//!   the producer task itself (never handed across tasks as an owned guard), held for the whole
//!   slot, and ranked `L0` because the slot acquires the chain insert lock (`L1`) and every
//!   lower-level lock beneath it while holding it.
//! - `state` (`L6` leaf) holds Go's `closed chan struct{}` (as a [`CancellationToken`]) and the
//!   `children sync.WaitGroup` (as the live producer [`Task`] handles). [`Worker::process`]
//!   checks `closed` and registers the new task under the same lock that [`Worker::stop`] uses
//!   to cancel `closed` and drain `children`, so a slot can never slip past a concurrent stop.
//! - Panics inside a producer slot are caught, logged and recorded by the [`Task`] primitive
//!   (Go `defer common.RecoverStack()`); [`Worker::stop`] waits for the slot to finish without
//!   re-raising them.

use std::mem;
use std::sync::atomic::AtomicUsize;
use std::sync::Arc;

use zenon_chain::momentum::MomentumStore;
use zenon_chain::Chain;
use zenon_common::cancel::CancellationToken;
use zenon_common::logs::{targets, Level};
use zenon_common::params::ProtocolParams;
use zenon_common::storage::KvRead;
use zenon_common::sync::{lock_rank, Mutex, RwLock};
use zenon_common::task::{Task, TaskResolver};
use zenon_common::types::{Address, EMBEDDED_CONTRACTS};
use zenon_common::{zinfo, zlog};
use zenon_consensus::{Consensus, ProducerEvent};
use zenon_protocol::Broadcaster;
use zenon_store::PinnedStagedView;
use zenon_vm::{SignFunc, Supervisor, VmExecError, VmResult};
use zenon_wallet::KeyPair;

use crate::errors::PillarError;
use crate::manager::slot_end;
use crate::worker_contract_generator::ReceiptListener;

/// Read-only momentum store over a type-erased KV view, as consumed by embedded VM contexts.
pub(crate) type DynMomentumStore = MomentumStore<Arc<dyn KvRead + Send + Sync>>;

/// Type-erases the chain's staged frontier [`MomentumStore`] (the form embedded VM contexts
/// and the consensus pillar reader consume).
pub(crate) fn into_dyn_momentum_store(
    store: MomentumStore<Arc<PinnedStagedView>>,
) -> DynMomentumStore {
    let genesis = store.genesis().cloned();
    let params = Arc::clone(store.params());
    let kv: Arc<dyn KvRead + Send + Sync> = store.into_inner();
    MomentumStore::with_params(genesis, kv, params)
}

/// Go's `closed` channel and `children` wait group, guarded together (`L6` leaf).
struct WorkerState {
    /// `None` until [`Worker::start`], cancelled by [`Worker::stop`].
    closed: Option<CancellationToken>,
    /// Producer tasks that may still be running.
    children: Vec<Arc<Task>>,
}

/// Generates momentums, auto-receive blocks for embedded contracts, and embedded-contract
/// update blocks (`pillar.worker`).
pub(crate) struct Worker {
    state: Mutex<WorkerState>,
    working: Mutex<()>,

    pub(crate) contracts: Vec<Address>,
    /// Counts the contracts' turns to receive a block; only used under `working`
    /// (Go `AutoReceiver.rrIdx`).
    pub(crate) next_turn: AtomicUsize,
    coinbase: RwLock<Option<Arc<KeyPair>>>,
    /// Observer of generated auto-receives (`L6` leaf; cloned out before it is called).
    receipt_listener: RwLock<Option<ReceiptListener>>,

    // modules
    pub(crate) chain: Arc<Chain>,
    pub(crate) consensus: Arc<dyn Consensus>,
    pub(crate) supervisor: Arc<Supervisor>,
    pub(crate) broadcaster: Arc<dyn Broadcaster>,
    pub(crate) params: Arc<ProtocolParams>,
}

impl Worker {
    /// Creates a worker over `chain` (`pillar.newWorker`).
    pub(crate) fn new(
        chain: Arc<Chain>,
        consensus: Arc<dyn Consensus>,
        supervisor: Arc<Supervisor>,
        broadcaster: Arc<dyn Broadcaster>,
        params: Arc<ProtocolParams>,
    ) -> Self {
        Self {
            state: Mutex::with_rank(
                WorkerState {
                    closed: None,
                    children: Vec::new(),
                },
                lock_rank::L6,
            ),
            working: Mutex::with_rank((), lock_rank::L0),
            contracts: EMBEDDED_CONTRACTS.to_vec(),
            next_turn: AtomicUsize::new(0),
            coinbase: RwLock::with_rank(None, lock_rank::L6),
            receipt_listener: RwLock::with_rank(None, lock_rank::L6),
            chain,
            consensus,
            supervisor,
            broadcaster,
            params,
        }
    }

    pub(crate) fn init(&self) -> Result<(), PillarError> {
        Ok(())
    }

    pub(crate) fn start(&self) -> Result<(), PillarError> {
        self.state.lock().closed = Some(CancellationToken::new());
        zinfo!(
            target: targets::PILLAR,
            submodule = "worker",
            "start contract worker"
        );
        Ok(())
    }

    /// Closes the worker, ends every producer task and waits for it (`worker.Stop`).
    ///
    /// Safe to call on a worker that was never started (the node's cleanup-on-error path stops
    /// sub-components that were never started), and still marks the worker stopped so later
    /// [`Worker::process`] calls decline to spawn work.
    pub(crate) async fn stop(&self) -> Result<(), PillarError> {
        let children = {
            let mut state = self.state.lock();
            state
                .closed
                .get_or_insert_with(CancellationToken::new)
                .cancel();
            mem::take(&mut state.children)
        };

        zinfo!(target: targets::PILLAR, submodule = "worker", "stop all task");
        for child in children {
            child.force_stop();
            child.finished_token().cancelled().await;
        }
        zinfo!(target: targets::PILLAR, submodule = "worker", "end stop all task");
        zinfo!(target: targets::PILLAR, submodule = "worker", "stopped");

        Ok(())
    }

    /// Reports whether [`Worker::stop`] has closed the worker (`worker.shouldStop`).
    pub(crate) fn should_stop(&self) -> bool {
        self.state
            .lock()
            .closed
            .as_ref()
            .is_some_and(CancellationToken::is_cancelled)
    }

    pub(crate) fn set_coinbase(&self, coinbase: Option<Arc<KeyPair>>) {
        *self.coinbase.write() = coinbase;
    }

    /// Returns the coinbase key pair, failing with [`PillarError::PillarNotDefined`] when none
    /// is set.
    pub(crate) fn coinbase(&self) -> Result<Arc<KeyPair>, PillarError> {
        self.coinbase_opt().ok_or(PillarError::PillarNotDefined)
    }

    /// Returns a snapshot of the current coinbase key pair, if set.
    pub(crate) fn coinbase_opt(&self) -> Option<Arc<KeyPair>> {
        self.coinbase.read().clone()
    }

    pub(crate) fn set_receipt_listener(&self, listener: Option<ReceiptListener>) {
        *self.receipt_listener.write() = listener;
    }

    /// The current [`ReceiptListener`], cloned out so it is called with no lock held.
    pub(crate) fn receipt_listener(&self) -> Option<ReceiptListener> {
        self.receipt_listener.read().clone()
    }

    /// Holds the slot lock (`working`) so a test can keep a producer slot from running until
    /// it is force-stopped.
    #[cfg(test)]
    pub(crate) fn hold_working(&self) -> zenon_common::sync::MutexGuard<'_, ()> {
        self.working.lock()
    }

    /// Spawns the producer task for `e` (`worker.Process`), or returns `None` if the worker has
    /// been stopped.
    ///
    /// The task first waits for any previous slot to release `working`, then re-checks
    /// `closed` (Go checks it after `working.Lock()`), so a slot queued behind a stopping
    /// worker never produces. The returned handle is also tracked by the worker, so dropping it
    /// does not cancel production; use [`Task::force_stop`] to end the slot early.
    pub(crate) fn process(self: &Arc<Self>, e: ProducerEvent) -> Option<Arc<Task>> {
        let mut state = self.state.lock();
        if state
            .closed
            .as_ref()
            .is_some_and(CancellationToken::is_cancelled)
        {
            return None;
        }
        state.children.retain(|child| !child.is_finished());

        let worker = Arc::clone(self);
        let task = Task::spawn_blocking(move |task| {
            let _working = worker.working.lock();
            if worker.should_stop() {
                return;
            }
            worker.work(&task, &e);
        });
        state.children.push(Arc::clone(&task));
        Some(task)
    }

    /// Runs one slot (`PillarWorker.ProduceSlot`): the contracts receive, then they are updated,
    /// and the momentum comes last, so that it has those blocks. What goes wrong before does not
    /// cost the slot its momentum, unless the slot is over or the chain in an unknown state. Each
    /// step looks at the clock before every block it makes.
    pub(crate) fn work(&self, task: &TaskResolver, e: &ProducerEvent) {
        // The manager has asked too, but before the slot waited for the one before it.
        let ready = if self.broadcaster.ready_to_produce() {
            self.chain.check_not_halted().map_err(PillarError::from)
        } else {
            Err(PillarError::SyncNotDone)
        };
        if let Err(err) = ready {
            zinfo!(
                target: targets::PILLAR,
                submodule = "worker",
                event = ?e,
                reason = %err,
                "do not produce in this slot"
            );
            return;
        }

        zinfo!(
            target: targets::PILLAR,
            submodule = "worker",
            "start creating autoreceive blocks"
        );
        if let Err(err) = self.receive_in_turns(task, e) {
            zlog!(
                self.level_in_slot(&err, e),
                target: targets::PILLAR,
                submodule = "worker",
                reason = %err,
                "stopped creating autoreceive blocks"
            );
            if err.ends_slot() {
                return;
            }
        }

        zinfo!(
            target: targets::PILLAR,
            submodule = "worker",
            "checking if can update contracts"
        );
        if let Err(err) = self.update_contracts(task, e) {
            zlog!(
                self.level_in_slot(&err, e),
                target: targets::PILLAR,
                submodule = "worker",
                reason = %err,
                "failed to update contracts"
            );
            if err.ends_slot() {
                return;
            }
        }

        zinfo!(
            target: targets::PILLAR,
            submodule = "worker",
            event = ?e,
            "producing momentum"
        );
        if let Err(err) = self.produce_momentum(task, e) {
            zlog!(
                self.level_in_slot(&err, e),
                target: targets::PILLAR,
                submodule = "worker",
                reason = %err,
                "failed to generate momentum"
            );
        }
    }

    /// The level of a line about the end of a step in the slot of `e`. A slot that is stopped
    /// after the time for its momentum has missed it.
    pub(crate) fn level_in_slot(&self, err: &PillarError, e: &ProducerEvent) -> Level {
        if err.ends_slot() && !err.is_chain_lost() && self.is_too_late(e) {
            Level::WARN
        } else {
            err.level()
        }
    }

    /// Fails once `task` was stopped or the slot of `e` has come to its last 250 ms.
    pub(crate) fn check_slot_end(
        &self,
        task: &TaskResolver,
        e: &ProducerEvent,
    ) -> Result<(), PillarError> {
        if task.should_stop() || self.params.clock.now() >= slot_end(e) {
            return Err(PillarError::SlotEnded);
        }
        Ok(())
    }
}

type SignOutput = (Vec<u8>, Address, Vec<u8>);

/// Signs `data` with `coinbase` (Go method value `coinbase.Signer`).
pub(crate) fn coinbase_signer(
    coinbase: Arc<KeyPair>,
) -> impl Fn(&[u8]) -> VmResult<SignOutput> + 'static {
    move |data: &[u8]| {
        coinbase
            .signer(data)
            .map_err(|err| VmExecError::Other(err.to_string()))
    }
}

/// Coerces a signer closure to the supervisor's [`SignFunc`].
pub(crate) fn as_sign_func<F>(f: &F) -> &SignFunc
where
    F: Fn(&[u8]) -> VmResult<SignOutput> + 'static,
{
    f
}
