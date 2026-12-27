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
use std::sync::Arc;
use std::time::Duration;

use zenon_chain::momentum::MomentumStore;
use zenon_chain::{Chain, ChainError};
use zenon_common::cancel::CancellationToken;
use zenon_common::logs::targets;
use zenon_common::params::ProtocolParams;
use zenon_common::storage::KvRead;
use zenon_common::sync::{lock_rank, Mutex, RwLock};
use zenon_common::task::{Task, TaskResolver};
use zenon_common::types::{Address, EMBEDDED_CONTRACTS};
use zenon_common::{zerror, zinfo};
use zenon_consensus::{Consensus, ProducerEvent};
use zenon_protocol::Broadcaster;
use zenon_store::PinnedStagedView;
use zenon_vm::{SignFunc, Supervisor, VmExecError, VmResult};
use zenon_wallet::KeyPair;

use crate::errors::PillarError;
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

    contracts: Vec<Address>,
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

    /// Closes the worker and waits for every producer task (`worker.Stop`).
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

    /// Spawns the producer task for `e` (`worker.Process`), or returns `None` if the worker has
    /// been stopped.
    ///
    /// The task first waits for any previous slot to release `working`, then re-checks
    /// `closed` (Go checks it after `working.Lock()`), so a slot queued behind a stopping
    /// worker never produces. The returned handle is also tracked by the worker, so dropping it
    /// does not cancel production; use [`Task::force_stop`] to end the slot early.
    /// Holds the slot lock (`working`) so a test can keep a producer slot from running until
    /// it is force-stopped.
    #[cfg(test)]
    pub(crate) fn hold_working(&self) -> zenon_common::sync::MutexGuard<'_, ()> {
        self.working.lock()
    }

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

    fn work(&self, task: &TaskResolver, e: &ProducerEvent) {
        zinfo!(
            target: targets::PILLAR,
            submodule = "worker",
            event = ?e,
            "producing momentum"
        );
        let (transaction, detailed) = match self.generate_momentum(e) {
            Ok(generated) => generated,
            Err(err) => {
                zerror!(
                    target: targets::PILLAR,
                    submodule = "worker",
                    reason = %err,
                    "failed to generate momentum"
                );
                return;
            }
        };

        if task.should_stop() {
            return;
        }
        if self.should_stop() {
            return;
        }
        let identifier = transaction.momentum.identifier();
        let is_too_late = e
            .start_time
            .checked_add(Duration::from_secs(3))
            .is_some_and(|too_late| self.params.clock.now() > too_late);
        if is_too_late {
            zerror!(
                target: targets::PILLAR,
                submodule = "worker",
                identifier = ?identifier,
                reason = "too-late",
                "do not broadcast own momentum"
            );
        } else {
            zinfo!(
                target: targets::PILLAR,
                submodule = "worker",
                identifier = ?identifier,
                "broadcasting own momentum"
            );
            self.broadcaster.create_momentum(transaction, detailed);
        }

        if task.should_stop() {
            return;
        }
        if self.should_stop() {
            return;
        }
        zinfo!(
            target: targets::PILLAR,
            submodule = "worker",
            "start creating autoreceive blocks"
        );
        let Some(momentum_store) = self.chain.get_frontier_momentum_store() else {
            zerror!(
                target: targets::PILLAR,
                submodule = "worker",
                "unable to get frontier momentum store"
            );
            return;
        };
        // A contract whose queue head cannot be generated is skipped for the rest of the slot
        // instead of ending it, so it does not also stall every contract after it in
        // `contracts`. Before this, a stalled Token queue (issue #271) kept the Spork contract
        // from receiving, so the spork that fixes the stall could never be created or
        // activated.
        let mut failed: Vec<Address> = Vec::new();
        loop {
            let mut one = false;
            for &contract_address in &self.contracts {
                if task.should_stop() {
                    return;
                }
                if self.should_stop() {
                    return;
                }
                if failed.contains(&contract_address) {
                    continue;
                }

                let (transaction, receipt) =
                    match self.generate_next(&momentum_store, contract_address) {
                        Ok(generated) => generated,
                        Err(PillarError::NothingToGenerate) => continue,
                        Err(err) => {
                            zerror!(
                                target: targets::PILLAR,
                                submodule = "worker",
                                contract_address = %contract_address,
                                reason = %err,
                                "unable to generate receive block for contract"
                            );
                            failed.push(contract_address);
                            continue;
                        }
                    };
                let header = transaction.block.header();
                if let Err(err) = self.broadcaster.create_account_block(transaction) {
                    if matches!(err, ChainError::BlockAlreadyInPool) {
                        // A peer's copy came first. Counts as nothing to receive.
                        continue;
                    }
                    zerror!(
                        target: targets::PILLAR,
                        submodule = "worker",
                        contract_address = %contract_address,
                        reason = %err,
                        "unable to insert autoreceive block for contract"
                    );
                    continue;
                }
                zinfo!(
                    target: targets::PILLAR,
                    submodule = "worker",
                    identifier = ?header,
                    receipt = ?receipt,
                    "created autoreceive-block"
                );

                one = true;
            }
            if !one {
                break;
            }
        }

        if task.should_stop() {
            return;
        }
        if self.should_stop() {
            return;
        }
        zinfo!(
            target: targets::PILLAR,
            submodule = "worker",
            "checking if can update contracts"
        );
        let Some(momentum_store) = self.chain.get_frontier_momentum_store() else {
            zerror!(
                target: targets::PILLAR,
                submodule = "worker",
                "unable to get frontier momentum store"
            );
            return;
        };
        if let Err(err) = self.update_contracts(&into_dyn_momentum_store(momentum_store)) {
            zerror!(
                target: targets::PILLAR,
                submodule = "worker",
                reason = %err,
                "failed to update contracts"
            );
        }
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
