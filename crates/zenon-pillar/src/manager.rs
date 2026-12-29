//! Block-producing side of a node (`pillar/manager.go`).
//!
//! From [`Manager::start`] to [`Manager::stop`] the [`PillarManager`] of a node with a key asks
//! consensus every 250 ms whose slot it is, and runs each slot of its pillar once on the worker,
//! which it ends at the slot deadline (`startSlotSchedulerLocked`). A slot first makes the
//! contracts' receives and updates. Its momentum, which has them, comes last: built and inserted
//! under one hold of the chain insert lock, then broadcast.
//!
//! # Scheduler vs Go
//!
//! Go hands a slot to the loop of the worker, where the freshest one replaces one that waits, and
//! asks again meanwhile. Here one task (tracked in a [`TaskGroup`], cancelled by
//! [`Manager::stop`]) waits for the slot with [`tokio::time::timeout_at`] and then asks for the
//! next one: a slot is over 250 ms before another one begins, even if the worker is still busy
//! with it.

use std::sync::{Arc, Weak};
use std::time::{Duration, SystemTime};

use tokio::time::MissedTickBehavior;
use zenon_chain::Chain;
use zenon_common::cancel::CancellationToken;
use zenon_common::errors::format_panic_payload;
use zenon_common::logs::targets;
use zenon_common::params::ProtocolParams;
use zenon_common::sync::{lock_rank, Mutex, RwLock};
use zenon_common::task::{Task, TaskGroup, TaskResolver};
use zenon_common::time::Clock;
use zenon_common::types::Address;
use zenon_common::{zerror, zinfo};
use zenon_consensus::{Consensus, ProducerEvent};
use zenon_protocol::Broadcaster;
use zenon_vm::{new_supervisor_with_params, Supervisor};
use zenon_wallet::KeyPair;

use crate::errors::PillarError;
use crate::interfaces::{BoxFuture, Manager};
use crate::worker::Worker;
use crate::worker_contract_generator::ReceiptListener;

/// How often the pillar asks whose slot it is (`startSlotSchedulerLocked`).
const SLOT_POLL: Duration = Duration::from_millis(250);

/// A producer slot is force-stopped this long before the event's end time
/// (`e.EndTime.Add(time.Millisecond * -250)`).
const SLOT_END_MARGIN: Duration = Duration::from_millis(250);

/// The time at which the slot of `e` has to be over: `e.end_time - 250ms`.
pub(crate) fn slot_end(e: &ProducerEvent) -> SystemTime {
    let end = e.end_time.checked_sub(SLOT_END_MARGIN);
    end.unwrap_or(e.end_time)
}

/// The node's momentum producer (`pillar.manager`).
pub struct PillarManager {
    weak_self: Weak<PillarManager>,
    coinbase: RwLock<Option<Arc<KeyPair>>>,

    worker: Arc<Worker>,

    chain: Arc<Chain>,
    consensus: Arc<dyn Consensus>,
    broadcaster: Arc<dyn Broadcaster>,
    params: Arc<ProtocolParams>,

    /// The slot scheduler, `Some` between [`Manager::start`] and [`Manager::stop`] with a key.
    scheduler: Mutex<Option<TaskGroup>>,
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
        Arc::clone(&chain),
        Arc::clone(&consensus),
        supervisor,
        Arc::clone(&broadcaster),
        Arc::clone(&params),
    ));
    Arc::new_cyclic(|weak_self| PillarManager {
        weak_self: weak_self.clone(),
        coinbase: RwLock::with_rank(None, lock_rank::L6),
        worker,
        chain,
        consensus,
        broadcaster,
        params,
        scheduler: Mutex::with_rank(None, lock_rank::L6),
    })
}

/// Decides whether the local producer handles `e` (`PillarWorker.ProduceSlot`). A slot that has not
/// begun is none of the reasons: its time had come when the pillar asked, and the clock has gone
/// back since.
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
    /// The slot scheduler was cancelled ([`Manager::stop`]); the task was force-stopped.
    Cancelled,
}

/// Waits for the producer `task` of one slot, force-stopping it (`task.force_stop()`, which
/// the worker observes as `TaskResolver::should_stop()`) when the slot `deadline` expires or
/// when the `scheduler` is cancelled by [`Manager::stop`] (`manager.processSupervised`).
pub(crate) async fn supervise_slot(
    task: &Task,
    deadline: tokio::time::Instant,
    scheduler: &CancellationToken,
) -> SlotEnd {
    let finished = task.finished_token();
    tokio::select! {
        biased;
        () = scheduler.cancelled() => {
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

/// Asks whose slot it is until the node stops or the chain is halted, and runs each slot of
/// `pillar` once. A slot of another one is asked for again until it ends, since the frontier may
/// make it a slot of `pillar` (`startSlotSchedulerLocked`).
async fn run_scheduler(manager: Weak<PillarManager>, pillar: Address, resolver: TaskResolver) {
    let start = tokio::time::Instant::now() + SLOT_POLL;
    let mut poll = tokio::time::interval_at(start, SLOT_POLL);
    poll.set_missed_tick_behavior(MissedTickBehavior::Skip);
    // No slot that begins before is run, also when the clock goes back.
    let mut done_until = SystemTime::UNIX_EPOCH;
    loop {
        tokio::select! {
            biased;
            () = resolver.cancelled() => return,
            _ = poll.tick() => {}
        }
        let Some(manager) = manager.upgrade() else {
            return;
        };
        if manager.chain.check_not_halted().is_err() {
            return;
        }
        let now = manager.params.clock.now();
        if now < done_until {
            continue;
        }
        match manager.slot_at(now).await {
            // The node may have begun to stop meanwhile.
            Some(slot) if slot.producer == pillar && !resolver.should_stop() => {
                done_until = slot.end_time;
                let _ = manager.process_supervised(slot, &resolver).await;
            }
            _ => {}
        }
    }
}

impl PillarManager {
    /// The slot of `now`. An election that can't be resolved is asked for again at the next poll,
    /// without a word, as there may be no momentum before its proof time yet. So is one that
    /// panicked, until the node has stopped for it.
    async fn slot_at(&self, now: SystemTime) -> Option<ProducerEvent> {
        let consensus = Arc::clone(&self.consensus);
        // The first one at a proof momentum is computed and stored.
        let asked = tokio::task::spawn_blocking(move || consensus.slot_at(now));
        asked.await.ok()?.ok().flatten()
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
    /// scheduler is cancelled (`manager.processSupervised`). Returns how the slot ended, or
    /// `None` when the event was not processed.
    pub(crate) async fn process_supervised(
        &self,
        e: ProducerEvent,
        scheduler: &TaskResolver,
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
            Some(task) => Some(supervise_slot(&task, deadline, &scheduler.token()).await),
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

impl Manager for PillarManager {
    fn init(&self) -> Result<(), PillarError> {
        zinfo!(target: targets::PILLAR, submodule = "manager", "initializing ...");
        let result = self.worker.init();
        zinfo!(target: targets::PILLAR, submodule = "manager", "initialized");
        result
    }

    fn start(&self) -> Result<(), PillarError> {
        zinfo!(target: targets::PILLAR, submodule = "manager", "starting ...");

        if tokio::runtime::Handle::try_current().is_err() {
            return Err(PillarError::Runtime(
                "pillar manager must be started inside a Tokio runtime".into(),
            ));
        }
        if let Err(err) = self.worker.start() {
            zerror!(
                target: targets::PILLAR,
                submodule = "manager",
                reason = %err,
                "failed to produce contracts"
            );
        }
        // A node without a key has no slots.
        if let Some(pillar) = self.get_coin_base() {
            let manager = self.weak_self.clone();
            self.scheduler.lock().get_or_insert_with(|| {
                let group = TaskGroup::new();
                // Tracked by the group and joined by `stop`.
                let _scheduler =
                    group.spawn_async(move |resolver| run_scheduler(manager, pillar, resolver));
                group
            });
        }

        zinfo!(target: targets::PILLAR, submodule = "manager", "started");
        Ok(())
    }

    fn stop(&self) -> BoxFuture<'_, Result<(), PillarError>> {
        Box::pin(async move {
            zinfo!(target: targets::PILLAR, submodule = "manager", "stopping ...");

            let scheduler = self.scheduler.lock().take();
            let scheduler = match scheduler {
                Some(scheduler) => scheduler.cancel_and_join_all().await,
                None => Ok(()),
            };
            let result = self.worker.stop().await.and(scheduler.map_err(|panic| {
                let reason = format_panic_payload(&*panic);
                PillarError::Runtime(format!("the slot scheduler panicked: {reason}"))
            }));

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
