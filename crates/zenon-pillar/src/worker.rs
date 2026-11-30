//! Momentum and contract-receive producer worker (`pillar/worker.go`).
//!
//! The worker is processed once per local producer event and automatically stops when the
//! event ends. Lock discipline (`OWNERSHIP.tsv`, `pillar manager / worker`): `working` is a
//! `tokio::sync::Mutex<()>` acquired by [`Worker::process`] via `lock_owned()` and the
//! resulting `OwnedMutexGuard` is moved into the spawned producer task, which releases it when
//! the work ends (Go locks `working` in `Process` and unlocks it in the spawned goroutine).
//! `children` (Go `sync.WaitGroup`) is a [`TaskTracker`] whose tokens are taken before waiting
//! on `working`, so [`Worker::stop`] also waits for callers queued behind the lock.

use std::sync::Arc;
use std::time::Duration;

use parking_lot::{Mutex, RwLock};
use tokio_util::sync::CancellationToken;
use tokio_util::task::TaskTracker;
use zenon_chain::Chain;
use zenon_common::errors::recover_stack;
use zenon_common::logs::targets;
use zenon_common::params::ProtocolParams;
use zenon_common::task::{Task, TaskResolver};
use zenon_common::types::{Address, EMBEDDED_CONTRACTS};
use zenon_consensus::ProducerEvent;
use zenon_protocol::Broadcaster;
use zenon_vm::{SignFunc, Supervisor, VmExecError, VmResult};
use zenon_wallet::KeyPair;

use crate::errors::PillarError;

/// Generates momentums, auto-receive blocks for embedded contracts, and embedded-contract
/// update blocks (`pillar.worker`).
pub(crate) struct Worker {
    /// Go `closed chan struct{}`: `None` until [`Worker::start`], cancelled by [`Worker::stop`].
    closed: Mutex<Option<CancellationToken>>,
    working: Arc<tokio::sync::Mutex<()>>,
    children: TaskTracker,

    contracts: Vec<Address>,
    coinbase: RwLock<Option<Arc<KeyPair>>>,

    // modules
    pub(crate) chain: Arc<dyn Chain>,
    pub(crate) supervisor: Arc<Supervisor>,
    pub(crate) broadcaster: Arc<dyn Broadcaster>,
    pub(crate) params: Arc<ProtocolParams>,
}

impl Worker {
    /// Creates a worker over `chain` (`pillar.newWorker`).
    pub(crate) fn new(
        chain: Arc<dyn Chain>,
        supervisor: Arc<Supervisor>,
        broadcaster: Arc<dyn Broadcaster>,
        params: Arc<ProtocolParams>,
    ) -> Self {
        Self {
            closed: Mutex::new(None),
            working: Arc::new(tokio::sync::Mutex::new(())),
            children: TaskTracker::new(),
            contracts: EMBEDDED_CONTRACTS.to_vec(),
            coinbase: RwLock::new(None),
            chain,
            supervisor,
            broadcaster,
            params,
        }
    }

    pub(crate) fn init(&self) -> Result<(), PillarError> {
        Ok(())
    }

    pub(crate) fn start(&self) -> Result<(), PillarError> {
        *self.closed.lock() = Some(CancellationToken::new());
        self.children.reopen();
        tracing::info!(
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
        self.closed
            .lock()
            .get_or_insert_with(CancellationToken::new)
            .cancel();

        tracing::info!(target: targets::PILLAR, submodule = "worker", "stop all task");
        self.children.close();
        self.children.wait().await;
        tracing::info!(target: targets::PILLAR, submodule = "worker", "end stop all task");
        tracing::info!(target: targets::PILLAR, submodule = "worker", "stopped");

        Ok(())
    }

    /// Reports whether [`Worker::stop`] has closed the worker (`worker.shouldStop`).
    pub(crate) fn should_stop(&self) -> bool {
        self.closed
            .lock()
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

    /// Waits for any previous producer task to release `working`, then spawns the producer
    /// task for `e` (`worker.Process`). Returns `None` if the worker has been stopped.
    ///
    /// Note: dropping the returned `Arc<Task>` calls [`Task::force_stop`] (unlike Go's
    /// `common.Task`); callers must keep the handle alive until completion.
    #[must_use = "dropping the returned Task cancels momentum production; use process_supervised for detached execution"]
    pub(crate) async fn process(self: &Arc<Self>, e: ProducerEvent) -> Option<Arc<Task>> {
        let child = self.children.token();
        let working = Arc::clone(&self.working).lock_owned().await;

        if self.should_stop() {
            drop(child);
            drop(working);
            return None;
        }

        let worker = Arc::clone(self);
        Some(Task::spawn_blocking(move |task| {
            // Dropped in reverse order: `child` (children.Done) first, then `working`
            // (working.Unlock), matching Go's deferred calls.
            let _working = working;
            let _child = child;
            recover_stack(|| worker.work(&task, &e));
        }))
    }

    fn work(&self, task: &TaskResolver, e: &ProducerEvent) {
        tracing::info!(
            target: targets::PILLAR,
            submodule = "worker",
            event = ?e,
            "producing momentum"
        );
        let (transaction, detailed) = match self.generate_momentum(e) {
            Ok(generated) => generated,
            Err(err) => {
                tracing::error!(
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
            tracing::error!(
                target: targets::PILLAR,
                submodule = "worker",
                identifier = ?identifier,
                reason = "too-late",
                "do not broadcast own momentum"
            );
        } else {
            tracing::info!(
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
        tracing::info!(
            target: targets::PILLAR,
            submodule = "worker",
            "start creating autoreceive blocks"
        );
        let Some(momentum_store) = self.chain.get_frontier_momentum_store() else {
            tracing::error!(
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

                let transaction = match self.generate_next(&*momentum_store, contract_address) {
                    Ok(transaction) => transaction,
                    Err(PillarError::NothingToGenerate) => continue,
                    Err(err) => {
                        tracing::error!(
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
                    tracing::error!(
                        target: targets::PILLAR,
                        submodule = "worker",
                        contract_address = %contract_address,
                        reason = %err,
                        "unable to insert autoreceive block for contract"
                    );
                    continue;
                }
                tracing::info!(
                    target: targets::PILLAR,
                    submodule = "worker",
                    identifier = ?header,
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
        tracing::info!(
            target: targets::PILLAR,
            submodule = "worker",
            "checking if can update contracts"
        );
        let Some(momentum_store) = self.chain.get_frontier_momentum_store() else {
            tracing::error!(
                target: targets::PILLAR,
                submodule = "worker",
                "unable to get frontier momentum store"
            );
            return;
        };
        if let Err(err) = self.update_contracts(&momentum_store) {
            tracing::error!(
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
    move |data: &[u8]| coinbase.signer(data).map_err(VmExecError::from)
}

/// Coerces a signer closure to the supervisor's [`SignFunc`].
pub(crate) fn as_sign_func<F>(f: &F) -> &SignFunc
where
    F: Fn(&[u8]) -> VmResult<SignOutput> + 'static,
{
    f
}
