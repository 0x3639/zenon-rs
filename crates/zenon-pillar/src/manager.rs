//! Block-producing side of a node (`pillar/manager.go`).
//!
//! The [`PillarManager`] registers as the sole production listener for consensus
//! `ProducerEvent`s. Events are handed (non-blocking `try_send`, from the consensus worker
//! thread) to a dedicated producer event loop over a bounded channel; when an event names this
//! node's coinbase pillar the loop runs one producer slot on the worker and ends it at the
//! slot deadline. A slot first makes the contracts' receives and updates. Its momentum, which has
//! them, comes last: built and inserted under one hold of the chain insert lock, then broadcast.
//!
//! # Event loop vs Go
//!
//! Go spawns `go m.processSupervised(e)` per event and polls the slot every 100ms. Here one
//! event-loop task (tracked in a [`TaskGroup`], cancelled by [`Manager::stop`]) handles events
//! in arrival order — slots are serialized by the worker anyway (Go `working`) — and waits for
//! the slot with [`tokio::time::timeout_at`] instead of polling.

use std::sync::{Arc, Weak};
use std::time::{Duration, SystemTime};

use tokio::sync::mpsc;
use zenon_chain::Chain;
use zenon_common::cancel::CancellationToken;
use zenon_common::logs::targets;
use zenon_common::params::ProtocolParams;
use zenon_common::sync::{lock_rank, Mutex, RwLock};
use zenon_common::task::{Task, TaskGroup, TaskResolver};
use zenon_common::time::Clock;
use zenon_common::types::Address;
use zenon_common::{zerror, zinfo, zwarn};
use zenon_consensus::{Consensus, EventListener, ProducerEvent};
use zenon_protocol::Broadcaster;
use zenon_vm::{new_supervisor_with_params, Supervisor};
use zenon_wallet::KeyPair;

use crate::errors::PillarError;
use crate::interfaces::{BoxFuture, Manager};
use crate::worker::Worker;
use crate::worker_contract_generator::ReceiptListener;

/// Capacity of the bounded producer-event queue between consensus and the event loop. Events
/// arrive once per 10s slot, so a full queue means the loop is wedged; further events are
/// dropped (and logged) rather than blocking the consensus worker thread.
pub const PRODUCER_EVENT_QUEUE: usize = 64;

/// A producer slot is force-stopped this long before the event's end time
/// (`e.EndTime.Add(time.Millisecond * -250)`).
const SLOT_END_MARGIN: Duration = Duration::from_millis(250);

/// The time at which the slot of `e` has to be over: `e.end_time - 250ms`.
pub(crate) fn slot_end(e: &ProducerEvent) -> SystemTime {
    let end = e.end_time.checked_sub(SLOT_END_MARGIN);
    end.unwrap_or(e.end_time)
}

/// The running producer event loop: the sending half of its queue and the group tracking it.
struct ProducerLoop {
    events: mpsc::Sender<ProducerEvent>,
    group: Arc<TaskGroup>,
}

/// The node's momentum producer (`pillar.manager`).
pub struct PillarManager {
    weak_self: Weak<PillarManager>,
    coinbase: RwLock<Option<Arc<KeyPair>>>,

    worker: Arc<Worker>,

    consensus: Arc<dyn Consensus>,
    broadcaster: Arc<dyn Broadcaster>,
    params: Arc<ProtocolParams>,

    /// The producer event loop, `Some` between [`Manager::start`] and [`Manager::stop`].
    producer: Mutex<Option<ProducerLoop>>,
}

/// Returns a [`Manager`] that produces momentums for this node with default Alphanet
/// [`ProtocolParams`] (`pillar.NewPillar`).
///
/// It creates a VM supervisor and worker over `chain` and `consensus` and uses `broadcaster`
/// to publish produced blocks. The coinbase pillar key is not set here; callers must call
/// [`Manager::set_coin_base`] before the manager will produce.
pub fn new_pillar(
    chain: Arc<Chain>,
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
    chain: Arc<Chain>,
    consensus: Arc<dyn Consensus>,
    broadcaster: Arc<dyn Broadcaster>,
    params: Arc<ProtocolParams>,
) -> Arc<PillarManager> {
    let supervisor = Arc::new(new_supervisor_with_params(
        Some(Arc::clone(&chain)),
        Some(Arc::clone(&consensus)),
        Arc::clone(&params),
    ));
    new_pillar_with_supervisor(chain, consensus, broadcaster, supervisor, params)
}

/// [`new_pillar_with_params`] over an existing `supervisor`, so the node can share a single
/// [`Supervisor`] between its chain bridge, the producer and the ledger RPC.
pub fn new_pillar_with_supervisor(
    chain: Arc<Chain>,
    consensus: Arc<dyn Consensus>,
    broadcaster: Arc<dyn Broadcaster>,
    supervisor: Arc<Supervisor>,
    params: Arc<ProtocolParams>,
) -> Arc<PillarManager> {
    let worker = Arc::new(Worker::new(
        chain,
        Arc::clone(&consensus),
        supervisor,
        Arc::clone(&broadcaster),
        Arc::clone(&params),
    ));
    Arc::new_cyclic(|weak_self| PillarManager {
        weak_self: weak_self.clone(),
        coinbase: RwLock::with_rank(None, lock_rank::L6),
        worker,
        consensus,
        broadcaster,
        params,
        producer: Mutex::with_rank(None, lock_rank::L6),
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

/// Returns the monotonic instant at which the slot of `e` is force-stopped:
/// `e.end_time - 250ms`, measured from `clock.now()`.
///
/// The remaining slot time is read once from the protocol clock and then counted down on the
/// Tokio monotonic timer, so a frozen [`zenon_common::time::MockClock`] still gets a slot of its
/// nominal length, and an already-elapsed deadline expires immediately.
pub(crate) fn slot_deadline(clock: &dyn Clock, e: &ProducerEvent) -> tokio::time::Instant {
    let remaining = slot_end(e).duration_since(clock.now());
    let remaining = remaining.unwrap_or(Duration::ZERO);
    tokio::time::Instant::now() + remaining
}

/// How a supervised producer slot ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SlotEnd {
    /// The producer task finished before the deadline.
    Finished,
    /// The slot deadline expired first; the task was force-stopped.
    Deadline,
    /// The producer event loop was cancelled ([`Manager::stop`]); the task was force-stopped.
    Cancelled,
}

/// Waits for the producer `task` of one slot, force-stopping it (`task.force_stop()`, which
/// the worker observes as `TaskResolver::should_stop()`) when the slot `deadline` expires or
/// when the event loop is cancelled by [`Manager::stop`] (`manager.processSupervised`).
pub(crate) async fn supervise_slot(
    task: &Task,
    deadline: tokio::time::Instant,
    event_loop: &CancellationToken,
) -> SlotEnd {
    let finished = task.finished_token();
    tokio::select! {
        biased;
        () = event_loop.cancelled() => {
            zinfo!(
                target: targets::PILLAR,
                submodule = "manager",
                "stopping producer task"
            );
            task.force_stop();
            SlotEnd::Cancelled
        }
        outcome = tokio::time::timeout_at(deadline, finished.cancelled()) => {
            // Check for work expiration period
            if outcome.is_err() {
                zinfo!(
                    target: targets::PILLAR,
                    submodule = "manager",
                    "force-stopping producer task"
                );
                task.force_stop();
                SlotEnd::Deadline
            } else {
                SlotEnd::Finished
            }
        }
    }
}

/// The producer event loop: handles each queued event in order until cancelled or until the
/// queue is closed.
async fn run_producer_loop(
    manager: Weak<PillarManager>,
    mut events: mpsc::Receiver<ProducerEvent>,
    resolver: TaskResolver,
) {
    loop {
        let event = tokio::select! {
            biased;
            () = resolver.cancelled() => break,
            event = events.recv() => match event {
                Some(event) => event,
                None => break,
            },
        };
        let Some(manager) = manager.upgrade() else {
            break;
        };
        let _ = manager.process_supervised(event, &resolver).await;
    }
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

    /// The worker (tests hold its slot lock to keep a slot running).
    #[cfg(test)]
    pub(crate) fn worker_for_test(&self) -> &Arc<Worker> {
        &self.worker
    }

    /// Runs one producer slot for `e` if it is ours, ending it at the slot deadline or when the
    /// event loop is cancelled (`manager.processSupervised`). Returns how the slot ended, or
    /// `None` when the event was not processed.
    pub(crate) async fn process_supervised(
        &self,
        e: ProducerEvent,
        event_loop: &TaskResolver,
    ) -> Option<SlotEnd> {
        if let Err(err) = self.should_process(&e) {
            zinfo!(
                target: targets::PILLAR,
                submodule = "manager",
                event = ?e,
                reason = %err,
                "do not process current event"
            );
            return None;
        }

        zinfo!(
            target: targets::PILLAR,
            submodule = "manager",
            event = ?e,
            "momentum producer triggered"
        );

        let deadline = slot_deadline(&*self.params.clock, &e);
        let end = match self.worker.process(e.clone()) {
            Some(task) => Some(supervise_slot(&task, deadline, &event_loop.token()).await),
            None => None,
        };

        zinfo!(
            target: targets::PILLAR,
            submodule = "manager",
            event = ?e,
            "momentum producer trigger finished"
        );
        end
    }
}

impl PillarManager {
    /// Installs (or with `None` removes) the observer called with the [`ExecutionReceipt`] of
    /// every embedded-contract auto-receive this producer generates, from the same single VM
    /// execution that produced the block.
    ///
    /// [`ExecutionReceipt`]: crate::ExecutionReceipt
    pub fn set_receipt_listener(&self, listener: Option<ReceiptListener>) {
        self.worker.set_receipt_listener(listener);
    }
}

impl EventListener for PillarManager {
    /// Queues every consensus producer event for the producer event loop without blocking the
    /// caller (`manager.NewProducerEvent`).
    fn new_producer_event(&self, e: ProducerEvent) {
        let events = self
            .producer
            .lock()
            .as_ref()
            .map(|producer| producer.events.clone());
        let Some(events) = events else {
            zerror!(
                target: targets::PILLAR,
                submodule = "manager",
                event = ?e,
                "producer event received while stopped; dropping it"
            );
            return;
        };
        match events.try_send(e) {
            Ok(()) => {}
            Err(mpsc::error::TrySendError::Full(e)) => {
                zwarn!(
                    target: targets::PILLAR,
                    submodule = "manager",
                    event = ?e,
                    capacity = PRODUCER_EVENT_QUEUE,
                    "producer event queue is full; dropping event"
                );
            }
            Err(mpsc::error::TrySendError::Closed(e)) => {
                zerror!(
                    target: targets::PILLAR,
                    submodule = "manager",
                    event = ?e,
                    "producer event loop has ended; dropping event"
                );
            }
        }
    }
}

impl Manager for PillarManager {
    fn init(&self) -> Result<(), PillarError> {
        zinfo!(target: targets::PILLAR, submodule = "manager", "initializing ...");
        let result = self.worker.init();
        zinfo!(target: targets::PILLAR, submodule = "manager", "initialized");
        result
    }

    fn start(&self) -> Result<(), PillarError> {
        zinfo!(target: targets::PILLAR, submodule = "manager", "starting ...");

        let started = {
            let mut producer = self.producer.lock();
            if producer.is_some() {
                false
            } else {
                if tokio::runtime::Handle::try_current().is_err() {
                    return Err(PillarError::Runtime(
                        "pillar manager must be started inside a Tokio runtime".into(),
                    ));
                }
                let (events, queue) = mpsc::channel(PRODUCER_EVENT_QUEUE);
                let group = Arc::new(TaskGroup::new());
                let manager = self.weak_self.clone();
                // The handle is tracked by the group and joined by `stop`.
                let _event_loop =
                    group.spawn_async(move |resolver| run_producer_loop(manager, queue, resolver));
                *producer = Some(ProducerLoop { events, group });
                true
            }
        };

        if started {
            if let Some(listener) = self.self_listener() {
                self.consensus.register(listener);
            }
        }
        if let Err(err) = self.worker.start() {
            zerror!(
                target: targets::PILLAR,
                submodule = "manager",
                reason = %err,
                "failed to produce contracts"
            );
        }

        zinfo!(target: targets::PILLAR, submodule = "manager", "started");
        Ok(())
    }

    fn stop(&self) -> BoxFuture<'_, Result<(), PillarError>> {
        Box::pin(async move {
            zinfo!(target: targets::PILLAR, submodule = "manager", "stopping ...");

            if let Some(listener) = self.self_listener() {
                self.consensus.unregister(&listener);
            }
            let producer = self.producer.lock().take();
            if let Some(ProducerLoop { events, group }) = producer {
                drop(events);
                group.cancel_and_join_all().await;
            }
            let result = self.worker.stop().await;

            zinfo!(target: targets::PILLAR, submodule = "manager", "stopped");
            result
        })
    }

    /// Force-processes `e` and returns the producer task (see [`Manager::process`]).
    fn process(&self, e: ProducerEvent) -> BoxFuture<'_, Option<Arc<Task>>> {
        // The shouldProcess gate is deliberately skipped: this entry point is used by the
        // testing environment, which drives the clock itself.
        Box::pin(async move { self.worker.process(e) })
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
