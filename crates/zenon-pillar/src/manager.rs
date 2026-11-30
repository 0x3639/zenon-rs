//! Block-producing side of a node (`pillar/manager.go`).
//!
//! The [`PillarManager`] registers as the sole production listener for consensus
//! `ProducerEvent`s and, when an event names this node's coinbase pillar, hands off to a fresh
//! tracked task that produces a momentum for the slot. The underlying worker holds the chain
//! insert lock while generating the momentum and any auto-generated contract-receive blocks,
//! then broadcasts the result.

use std::sync::{Arc, Weak};
use std::time::Duration;

use parking_lot::{Mutex, RwLock};
use tokio::runtime::Handle;
use tokio_util::task::TaskTracker;
use zenon_chain::Chain;
use zenon_common::logs::targets;
use zenon_common::params::ProtocolParams;
use zenon_common::task::Task;
use zenon_common::time::Clock;
use zenon_common::types::Address;
use zenon_consensus::{Consensus, EventListener, ProducerEvent};
use zenon_protocol::Broadcaster;
use zenon_vm::new_supervisor_with_params;
use zenon_wallet::KeyPair;

use crate::errors::PillarError;
use crate::interfaces::{BoxFuture, Manager};
use crate::worker::Worker;

/// The node's momentum producer (`pillar.manager`).
pub struct PillarManager {
    weak_self: Weak<PillarManager>,
    coinbase: RwLock<Option<Arc<KeyPair>>>,

    worker: Arc<Worker>,

    consensus: Arc<dyn Consensus>,
    broadcaster: Arc<dyn Broadcaster>,
    params: Arc<ProtocolParams>,

    /// Runtime the supervised producer tasks are spawned on, captured by [`Manager::start`]
    /// because consensus delivers events from its own worker thread.
    runtime: Mutex<Option<Handle>>,
    /// Tracks every `processSupervised` task (Go `go m.processSupervised(e)`), joined by
    /// [`Manager::stop`].
    supervised: TaskTracker,
}

/// Returns a [`Manager`] that produces momentums for this node with default Alphanet
/// [`ProtocolParams`] (`pillar.NewPillar`).
///
/// It creates a VM supervisor and worker over `chain` and `consensus` and uses `broadcaster`
/// to publish produced blocks. The coinbase pillar key is not set here; callers must call
/// [`Manager::set_coin_base`] before the manager will produce.
pub fn new_pillar(
    chain: Arc<dyn Chain>,
    consensus: Arc<dyn Consensus>,
    broadcaster: Arc<dyn Broadcaster>,
) -> Arc<PillarManager> {
    new_pillar_with_params(
        chain,
        consensus,
        broadcaster,
        Arc::new(ProtocolParams::default()),
    )
}

/// [`new_pillar`] with explicit per-instance [`ProtocolParams`].
pub fn new_pillar_with_params(
    chain: Arc<dyn Chain>,
    consensus: Arc<dyn Consensus>,
    broadcaster: Arc<dyn Broadcaster>,
    params: Arc<ProtocolParams>,
) -> Arc<PillarManager> {
    let supervisor = Arc::new(new_supervisor_with_params(
        Some(Arc::clone(&chain)),
        Some(Arc::clone(&consensus)),
        Arc::clone(&params),
    ));
    let worker = Arc::new(Worker::new(
        chain,
        supervisor,
        Arc::clone(&broadcaster),
        Arc::clone(&params),
    ));
    Arc::new_cyclic(|weak_self| PillarManager {
        weak_self: weak_self.clone(),
        coinbase: RwLock::new(None),
        worker,
        consensus,
        broadcaster,
        params,
        runtime: Mutex::new(None),
        supervised: TaskTracker::new(),
    })
}

/// Decides whether the local producer handles `e` (`manager.shouldProcess`).
pub(crate) fn should_process(
    broadcaster: &dyn Broadcaster,
    coinbase: Option<&KeyPair>,
    clock: &dyn Clock,
    e: &ProducerEvent,
) -> Result<(), PillarError> {
    if !broadcaster.ready_to_produce() {
        return Err(PillarError::SyncNotDone);
    }
    let Some(coinbase) = coinbase else {
        return Err(PillarError::PillarNotDefined);
    };
    if coinbase.address != e.producer {
        return Err(PillarError::NotOurEvent);
    }
    if clock.now() < e.start_time {
        return Err(PillarError::EventHasNotStarted);
    }
    if clock.now() > e.end_time {
        return Err(PillarError::EventEnded);
    }
    Ok(())
}

impl PillarManager {
    fn self_listener(&self) -> Option<Arc<dyn EventListener>> {
        self.weak_self
            .upgrade()
            .map(|this| this as Arc<dyn EventListener>)
    }

    fn should_process(&self, e: &ProducerEvent) -> Result<(), PillarError> {
        let coinbase = self.coinbase.read().clone();
        should_process(
            &*self.broadcaster,
            coinbase.as_deref(),
            &*self.params.clock,
            e,
        )
    }

    async fn process_supervised(&self, e: ProducerEvent) {
        if let Err(err) = self.should_process(&e) {
            tracing::info!(
                target: targets::PILLAR,
                submodule = "manager",
                event = ?e,
                reason = %err,
                "do not process current event"
            );
            return;
        }

        println!("Producing momentum ...");
        tracing::info!(
            target: targets::PILLAR,
            submodule = "manager",
            event = ?e,
            "momentum producer triggered"
        );

        let end_time = e
            .end_time
            .checked_sub(Duration::from_millis(250))
            .unwrap_or(e.end_time);
        if let Some(task) = self.worker.process(e.clone()).await {
            let finished = task.finished_token();
            loop {
                tokio::select! {
                    _ = finished.cancelled() => break,
                    _ = tokio::time::sleep(Duration::from_millis(100)) => {}
                }

                // Check for work expiration period
                if self.params.clock.now() > end_time {
                    tracing::info!(
                        target: targets::PILLAR,
                        submodule = "manager",
                        "force-stopping producer task"
                    );
                    task.force_stop();
                    break;
                }
            }
        }

        tracing::info!(
            target: targets::PILLAR,
            submodule = "manager",
            event = ?e,
            "momentum producer trigger finished"
        );
    }
}

impl EventListener for PillarManager {
    /// Handles every consensus producer event on a fresh tracked task
    /// (`manager.NewProducerEvent`).
    fn new_producer_event(&self, e: ProducerEvent) {
        let Some(this) = self.weak_self.upgrade() else {
            return;
        };
        let rt = self.runtime.lock();
        let Some(handle) = rt.as_ref() else {
            tracing::error!(
                target: targets::PILLAR,
                submodule = "manager",
                event = ?e,
                "producer event received while stopped; dropping it"
            );
            return;
        };
        // Hold `rt` across the non-blocking `spawn_on` so `stop()` cannot clear `runtime` and
        // close `supervised` between our check and task registration.
        self.supervised
            .spawn_on(async move { this.process_supervised(e).await }, handle);
    }
}

impl Manager for PillarManager {
    fn init(&self) -> Result<(), PillarError> {
        tracing::info!(target: targets::PILLAR, submodule = "manager", "initializing ...");
        let result = self.worker.init();
        tracing::info!(target: targets::PILLAR, submodule = "manager", "initialized");
        result
    }

    fn start(&self) -> Result<(), PillarError> {
        tracing::info!(target: targets::PILLAR, submodule = "manager", "starting ...");

        let handle = Handle::try_current().map_err(|_| {
            PillarError::Other("pillar manager must be started inside a Tokio runtime".into())
        })?;
        let should_register = {
            let mut rt = self.runtime.lock();
            let was_running = rt.is_some();
            *rt = Some(handle);
            self.supervised.reopen();
            !was_running
        };

        if should_register {
            if let Some(listener) = self.self_listener() {
                self.consensus.register(listener);
            }
        }
        if let Err(err) = self.worker.start() {
            tracing::error!(
                target: targets::PILLAR,
                submodule = "manager",
                reason = %err,
                "failed to produce contracts"
            );
        }

        tracing::info!(target: targets::PILLAR, submodule = "manager", "started");
        Ok(())
    }

    fn stop(&self) -> BoxFuture<'_, Result<(), PillarError>> {
        Box::pin(async move {
            tracing::info!(target: targets::PILLAR, submodule = "manager", "stopping ...");

            if let Some(listener) = self.self_listener() {
                self.consensus.unregister(&listener);
            }
            {
                let mut rt = self.runtime.lock();
                *rt = None;
                self.supervised.close();
            }
            let result = self.worker.stop().await;

            self.supervised.wait().await;

            tracing::info!(target: targets::PILLAR, submodule = "manager", "stopped");
            result
        })
    }

    /// Force-processes `e` and returns the [`Task`] handle (see [`Manager::process`] for
    /// cancel-on-drop semantics; dropping the returned `Arc<Task>` cancels production).
    fn process(&self, e: ProducerEvent) -> BoxFuture<'_, Option<Arc<Task>>> {
        // The shouldProcess gate is deliberately skipped: this entry point is used by the
        // testing environment, which drives the clock itself.
        Box::pin(async move { self.worker.process(e).await })
    }

    fn set_coin_base(&self, coinbase: Option<Arc<KeyPair>>) {
        *self.coinbase.write() = coinbase.clone();
        self.worker.set_coinbase(coinbase);
    }

    fn get_coin_base(&self) -> Option<Address> {
        self.coinbase
            .read()
            .as_ref()
            .map(|coinbase| coinbase.address)
    }
}
