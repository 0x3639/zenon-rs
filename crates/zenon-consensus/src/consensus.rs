//! Top-level consensus coordinator (`consensus/consensus.go` & `consensus/interfaces.go`).
//!
//! Wires together concrete [`ElectionManager`], [`PointsImpl`], [`ConsensusEventManager`],
//! [`SealVerifier`], and [`ConsensusDb`] (`TableId::Consensus`):
//! - Registers `points` and `election_manager` as [`MomentumEventListener`]s on `chain` on
//!   [`Consensus::start`] and unregisters them on [`Consensus::stop`].
//! - Runs the producer-slot broadcast loop on a [`TaskGroup`]-owned OS thread
//!   (`zenon-consensus-work`) with [`SyncSleepSignal`] (`Condvar` + [`CancellationToken`]) so
//!   blocking store reads and synchronous [`EventListener`] callbacks never stall a Tokio runtime
//!   and [`Consensus::stop`] / [`ConsensusImpl::stop_async`] deterministically join the worker.
//! - Enforces **B11 `#7` background crash isolation**: isolates panics inside the producer-slot
//!   worker / listener callbacks with structured logging and clean recovery without killing the
//!   process or altering consensus-visible state transitions.
//! - Uses [`ProtocolParams`] for `consensus_config`, `epoch_duration`, and `clock` (zero global
//!   mutables).

use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::Arc;
use std::thread::ThreadId;
use std::time::{Duration, Instant, SystemTime};

use zenon_chain::{Chain, MomentumEventListener};
use zenon_common::cancel::CancellationToken;
use zenon_common::errors::log_panic_payload;
use zenon_common::logs::targets;
use zenon_common::params::{ProtocolParams, DEFAULT_EPOCH_DURATION};
use zenon_common::sync::{lock_rank, Condvar, Mutex};
use zenon_common::task::{Task, TaskGroup};
use zenon_common::ticker::{new_ticker, Ticker};
use zenon_common::types::{Address, HashHeight};
use zenon_common::{zerror, zinfo};
use zenon_nom::Momentum;
use zenon_store::StateBackend;

use crate::api::PillarReader;
use crate::api_impl::ConsensusApi;
use crate::chain_ticker::{ConsensusChain, ConsensusMomentumStore};
use crate::election::{ElectionManager, ElectionReader};
use crate::error::ConsensusError;
use crate::events::{ConsensusEventManager, EventListener, EventManager, ProducerEvent};
use crate::points::{Points, PointsImpl};
use crate::seal_verifier::{producer_at, SealVerifier};
use crate::storage::{new_consensus_db, ConsensusDb};

/// Default consensus epoch duration (24 hours; `consensus.EpochDuration`).
pub const EPOCH_DURATION: Duration = DEFAULT_EPOCH_DURATION;

/// Interface for verifying momentum producers (`consensus.Verifier`).
pub trait ConsensusVerifier: Send + Sync {
    /// Checks `momentum` against the election implied by the current frontier.
    fn verify_momentum_producer(&self, momentum: &Momentum) -> Result<bool, ConsensusError>;

    /// Checks `momentum` against the election implied by the chain ending at `frontier`.
    fn verify_momentum_producer_at(
        &self,
        frontier: HashHeight,
        momentum: &Momentum,
    ) -> Result<bool, ConsensusError>;
}

/// Full consensus module interface (`consensus.Consensus`).
pub trait Consensus: ConsensusVerifier + EventManager + Send + Sync {
    fn init(&self) -> Result<(), ConsensusError>;
    fn start(&self) -> Result<(), ConsensusError>;
    fn stop(&self) -> Result<(), ConsensusError>;

    fn get_momentum_producer(&self, timestamp: SystemTime) -> Result<Address, ConsensusError>;

    /// The slot of `time` and whose it is as seen from the present frontier, if there is one
    /// ([`ElectionManager::slot_at`]).
    fn slot_at(&self, time: SystemTime) -> Result<Option<ProducerEvent>, ConsensusError>;

    fn frontier_pillar_reader(&self) -> Arc<dyn PillarReader>;
    fn fixed_pillar_reader(&self, identifier: HashHeight) -> Arc<dyn PillarReader>;
    fn fixed_pillar_reader_for_store(
        &self,
        momentum_store: Option<Arc<dyn ConsensusMomentumStore>>,
    ) -> Arc<dyn PillarReader>;
}

/// Cooperative cancelable sleep primitive (`Condvar` + [`CancellationToken`]) used by the
/// [`TaskGroup`]-owned consensus worker OS thread (`run_work_loop`) to sleep between producer
/// slots and wake immediately on [`Consensus::stop`] / [`ConsensusImpl::stop_async`].
struct SyncSleepSignal {
    closed: Mutex<bool>,
    condvar: Condvar,
    cancel: CancellationToken,
}

impl SyncSleepSignal {
    fn new(cancel: CancellationToken) -> Self {
        Self {
            closed: Mutex::with_rank(false, lock_rank::L6),
            condvar: Condvar::new(),
            cancel,
        }
    }

    fn is_closed(&self) -> bool {
        self.cancel.is_cancelled()
    }

    fn close(&self) {
        self.cancel.cancel();
        let mut closed = self.closed.lock();
        *closed = true;
        self.condvar.notify_all();
    }

    /// Sleeps up to `dur` unless closed, looping across spurious condvar wakeups until either
    /// closed or `deadline` elapses; returns `true` if closed while waiting.
    fn wait_timeout(&self, dur: Duration) -> bool {
        if self.is_closed() {
            return true;
        }
        if dur.is_zero() {
            return self.is_closed();
        }
        let mut closed = self.closed.lock();
        match Instant::now().checked_add(dur) {
            Some(deadline) => {
                while !*closed {
                    let remaining = deadline.saturating_duration_since(Instant::now());
                    if remaining.is_zero() {
                        break;
                    }
                    if self.condvar.wait_for(&mut closed, remaining) {
                        break;
                    }
                }
            }
            None => {
                while !*closed {
                    self.condvar.wait(&mut closed);
                }
            }
        }
        *closed
    }
}

struct WorkerHandle {
    task: Arc<Task>,
    thread_id: Arc<Mutex<Option<ThreadId>>>,
}

struct LifecycleState {
    started: bool,
    stopped: bool,
    points_listener: Option<Arc<dyn MomentumEventListener>>,
    election_listener: Option<Arc<dyn MomentumEventListener>>,
    worker: Option<WorkerHandle>,
}

/// Concrete [`Consensus`] implementation (`consensus.consensus`).
pub struct ConsensusImpl {
    chain: Arc<dyn ConsensusChain>,
    params: Arc<ProtocolParams>,
    testing: bool,
    db: Arc<ConsensusDb>,
    event_manager: Arc<ConsensusEventManager>,
    election_manager: Arc<ElectionManager>,
    points: Arc<PointsImpl>,
    seal_verifier: SealVerifier,
    tasks: TaskGroup,
    sync_signal: Arc<SyncSleepSignal>,
    lifecycle: Mutex<LifecycleState>,
}

fn cache_size_for_params(params: &ProtocolParams) -> usize {
    let tick_secs = params.consensus_config.tick_duration_sec();
    ((7 * 24 * 60 * 60) / tick_secs.max(1)).max(1) as usize
}

impl ConsensusImpl {
    /// Instantiates a new consensus object sharing `chain`'s unified 5-table `TableId::Consensus`
    /// with Alphanet default [`ProtocolParams`].
    pub fn from_chain(chain: Arc<Chain>, testing: bool) -> Arc<Self> {
        let params = Arc::clone(chain.params());
        Self::from_chain_with_params(chain, params, testing)
    }

    /// Instantiates a new consensus object sharing `chain`'s unified 5-table `TableId::Consensus`
    /// with explicit [`ProtocolParams`].
    pub fn from_chain_with_params(
        chain: Arc<Chain>,
        params: Arc<ProtocolParams>,
        testing: bool,
    ) -> Arc<Self> {
        let cap = cache_size_for_params(&params);
        let db = Arc::new(ConsensusDb::from_chain(Arc::clone(&chain), cap, cap));
        Self::with_db_and_params(db, chain as Arc<dyn ConsensusChain>, params, testing)
    }

    /// Instantiates a new consensus object over `backend` (`TableId::Consensus`) using Alphanet
    /// default [`ProtocolParams`] (`consensus.NewConsensus`).
    pub fn new(
        backend: Arc<dyn StateBackend>,
        chain: Arc<dyn ConsensusChain>,
        testing: bool,
    ) -> Arc<Self> {
        Self::with_params(backend, chain, Arc::new(ProtocolParams::default()), testing)
    }

    /// Instantiates a new consensus object over `backend` (`TableId::Consensus`) with explicit
    /// [`ProtocolParams`] (`PORTING.md` §5.3).
    pub fn with_params(
        backend: Arc<dyn StateBackend>,
        chain: Arc<dyn ConsensusChain>,
        params: Arc<ProtocolParams>,
        testing: bool,
    ) -> Arc<Self> {
        let cap = cache_size_for_params(&params);
        let db = new_consensus_db(backend, cap, cap);
        Self::with_db_and_params(db, chain, params, testing)
    }

    /// Instantiates a new consensus object over a pre-constructed [`ConsensusDb`].
    pub fn with_db_and_params(
        db: Arc<ConsensusDb>,
        chain: Arc<dyn ConsensusChain>,
        params: Arc<ProtocolParams>,
        testing: bool,
    ) -> Arc<Self> {
        let genesis_time = chain.get_genesis_momentum().timestamp_time();
        let epoch_ticker = Arc::new(new_ticker(genesis_time, params.epoch_duration));

        let election_manager = ElectionManager::new_with_config(
            Arc::clone(&chain),
            Arc::clone(&db),
            params.consensus_config,
        );
        let points = PointsImpl::new(
            Arc::clone(&election_manager) as Arc<dyn ElectionReader>,
            epoch_ticker,
            Arc::clone(&chain),
            Arc::clone(&db),
        );
        let seal_verifier = SealVerifier::new(
            Arc::clone(&chain),
            Arc::clone(&election_manager) as Arc<dyn ElectionReader>,
        );
        let tasks = TaskGroup::new();
        let sync_signal = Arc::new(SyncSleepSignal::new(tasks.token()));

        Arc::new(Self {
            chain,
            params,
            testing,
            db,
            event_manager: Arc::new(ConsensusEventManager::new()),
            election_manager,
            points,
            seal_verifier,
            tasks,
            sync_signal,
            lifecycle: Mutex::with_rank(
                LifecycleState {
                    started: false,
                    stopped: false,
                    points_listener: None,
                    election_listener: None,
                    worker: None,
                },
                lock_rank::L2,
            ),
        })
    }

    /// Returns a reference to the underlying [`ConsensusDb`].
    #[must_use]
    pub fn db(&self) -> &Arc<ConsensusDb> {
        &self.db
    }

    /// Returns a reference to the underlying [`ElectionManager`].
    #[must_use]
    pub fn election_manager(&self) -> &Arc<ElectionManager> {
        &self.election_manager
    }

    /// Returns a reference to the underlying [`PointsImpl`].
    #[must_use]
    pub fn points(&self) -> &Arc<PointsImpl> {
        &self.points
    }

    /// Returns a reference to the concrete [`SealVerifier`].
    #[must_use]
    pub fn seal_verifier(&self) -> &SealVerifier {
        &self.seal_verifier
    }

    /// Returns the cancellation token fired on [`Consensus::stop`].
    #[must_use]
    pub fn cancellation_token(&self) -> CancellationToken {
        self.tasks.token()
    }

    /// Asynchronously stops consensus without blocking a Tokio runtime worker thread.
    ///
    /// Note (`OWNERSHIP.tsv` line 11 / `PORTING.md` §5.2): `MomentumEventHub::unregister` removes
    /// the consensus listeners from future broadcasts without waiting for any already in-flight
    /// broadcast to return.
    pub async fn stop_async(&self) -> Result<(), ConsensusError> {
        let worker = self.begin_stop();
        if let Some(WorkerHandle { task, thread_id }) = worker {
            let is_self = *thread_id.lock() == Some(std::thread::current().id());
            if !is_self {
                task.wait().await;
            }
        }
        self.tasks.cancel_and_join_all().await;
        Ok(())
    }

    fn begin_stop(&self) -> Option<WorkerHandle> {
        // Hold `self.lifecycle` (`L2`) across `chain.unregister` (`L6`) and cancellation so a
        // concurrent `start()` cannot register listeners after `stop()` has completed. Always
        // release `self.lifecycle` before joining any worker handle.
        let mut state = self.lifecycle.lock();
        if state.stopped {
            return None;
        }
        state.stopped = true;

        if let Some(listener) = state.points_listener.take() {
            self.chain.unregister(&listener);
        }
        if let Some(listener) = state.election_listener.take() {
            self.chain.unregister(&listener);
        }

        self.sync_signal.close();
        state.worker.take()
    }
}

impl Drop for ConsensusImpl {
    fn drop(&mut self) {
        if let Some(worker) = self.begin_stop() {
            join_worker_blocking(worker);
        }
    }
}

fn join_worker_blocking(worker: WorkerHandle) {
    let is_self = *worker.thread_id.lock() == Some(std::thread::current().id());
    if !is_self {
        worker.task.wait_blocking();
    }
}

/// Runs one synchronous operation inside a B11 `#7` panic-isolation guard, logging any panic
/// payload without bringing down the worker loop or altering consensus-visible state.
fn isolate_background_step<T, F>(context: &str, f: F) -> Option<T>
where
    F: FnOnce() -> T,
{
    match catch_unwind(AssertUnwindSafe(f)) {
        Ok(val) => Some(val),
        Err(payload) => {
            log_panic_payload(&*payload);
            zerror!(
                target: targets::CONSENSUS,
                submodule = "worker",
                step = context,
                "isolated background consensus panic; continuing"
            );
            None
        }
    }
}

/// Dedicated OS-thread producer-slot broadcast loop (`consensus.work`) owned via [`TaskGroup`]
/// with [`CancellationToken`] wakeup and B11 `#7` crash isolation.
///
/// Runs off Tokio worker threads so blocking store reads and synchronous [`EventListener`]
/// callbacks never stall the async executor and [`Consensus::stop`] always deterministically
/// joins the worker before returning (`OWNERSHIP.tsv` row 18).
fn run_work_loop(
    chain: Arc<dyn ConsensusChain>,
    params: Arc<ProtocolParams>,
    election_manager: Arc<ElectionManager>,
    event_manager: Arc<ConsensusEventManager>,
    signal: Arc<SyncSleepSignal>,
) {
    let Some(genesis_time) = isolate_background_step("genesis-time", || {
        chain.get_genesis_momentum().timestamp_time()
    }) else {
        return;
    };
    while genesis_time > params.clock.now() {
        if signal.wait_timeout(Duration::from_millis(100)) {
            return;
        }
    }

    loop {
        if signal.is_closed() {
            return;
        }

        let now = params.clock.now();
        let tick = election_manager.to_tick(now);
        let election_res = isolate_background_step("election-by-tick", || {
            election_manager.election_by_tick(tick)
        });
        let election = match election_res {
            Some(Ok(e)) => e,
            Some(Err(err)) => {
                zerror!(
                    target: targets::CONSENSUS,
                    reason = %err,
                    "can't get election result"
                );
                // Nothing is stored on a halted chain any more, and the node is about to stop.
                if err.is_canonical_state_uncertain() {
                    return;
                }
                if signal.wait_timeout(Duration::from_secs(1)) {
                    return;
                }
                continue;
            }
            None => {
                if signal.wait_timeout(Duration::from_millis(100)) {
                    return;
                }
                continue;
            }
        };

        if election.tick != tick {
            zerror!(
                target: targets::CONSENSUS,
                tick = tick,
                "can't get Tick election result"
            );
            continue;
        }

        for event in &election.producers {
            if params.clock.now() > event.end_time {
                continue;
            }
            let wait_dur = event
                .start_time
                .duration_since(params.clock.now())
                .unwrap_or(Duration::ZERO);
            if signal.wait_timeout(wait_dur) {
                return;
            }
            let _ = isolate_background_step("broadcast-producer-event", || {
                event_manager.broadcast_new_producer_event(event.clone());
            });
            if signal.is_closed() {
                return;
            }
        }

        let end_wait = election
            .e_time
            .duration_since(params.clock.now())
            .unwrap_or(Duration::ZERO);
        if signal.wait_timeout(end_wait) {
            return;
        }
    }
}

impl ConsensusVerifier for ConsensusImpl {
    fn verify_momentum_producer(&self, momentum: &Momentum) -> Result<bool, ConsensusError> {
        self.seal_verifier.verify_producer(momentum)
    }

    fn verify_momentum_producer_at(
        &self,
        frontier: HashHeight,
        momentum: &Momentum,
    ) -> Result<bool, ConsensusError> {
        self.seal_verifier.verify_producer_at(frontier, momentum)
    }
}

impl EventManager for ConsensusImpl {
    fn register(&self, callback: Arc<dyn EventListener>) {
        self.event_manager.register(callback);
    }

    fn unregister(&self, callback: &Arc<dyn EventListener>) {
        self.event_manager.unregister(callback);
    }
}

impl Consensus for ConsensusImpl {
    fn init(&self) -> Result<(), ConsensusError> {
        self.points.delete_unfinished();
        Ok(())
    }

    fn start(&self) -> Result<(), ConsensusError> {
        zinfo!(target: targets::CONSENSUS, "starting ...");

        {
            let mut state = self.lifecycle.lock();
            if state.started || state.stopped {
                zinfo!(target: targets::CONSENSUS, "started");
                return Ok(());
            }

            let worker = if !self.testing {
                let chain = Arc::clone(&self.chain);
                let params = Arc::clone(&self.params);
                let election_manager = Arc::clone(&self.election_manager);
                let event_manager = Arc::clone(&self.event_manager);
                let signal = Arc::clone(&self.sync_signal);
                let thread_id = Arc::new(Mutex::with_rank(None, lock_rank::L6));
                let tid_slot = Arc::clone(&thread_id);
                let task = self
                    .tasks
                    .spawn_os_thread("zenon-consensus-work", move |_resolver| {
                        *tid_slot.lock() = Some(std::thread::current().id());
                        run_work_loop(chain, params, election_manager, event_manager, signal);
                    })
                    .map_err(|e| {
                        ConsensusError::Other(format!("failed to spawn consensus worker: {e}"))
                    })?;
                Some(WorkerHandle { task, thread_id })
            } else {
                None
            };

            // Only mark started and register listeners once spawn has succeeded, while still
            // holding `self.lifecycle` (`L2`) so `stop()` cannot interleave unregister before register.
            let points_l: Arc<dyn MomentumEventListener> = self.points.clone();
            let election_l: Arc<dyn MomentumEventListener> = self.election_manager.clone();
            self.chain.register(Arc::clone(&points_l));
            self.chain.register(Arc::clone(&election_l));

            state.worker = worker;
            state.points_listener = Some(points_l);
            state.election_listener = Some(election_l);
            state.started = true;
        }

        zinfo!(target: targets::CONSENSUS, "started");
        Ok(())
    }

    /// Stops consensus idempotently, unregistering its chain listeners and stopping the worker.
    fn stop(&self) -> Result<(), ConsensusError> {
        zinfo!(target: targets::CONSENSUS, "stopping ...");
        if let Some(worker) = self.begin_stop() {
            join_worker_blocking(worker);
        }
        zinfo!(target: targets::CONSENSUS, "stopped");
        Ok(())
    }

    fn get_momentum_producer(&self, timestamp: SystemTime) -> Result<Address, ConsensusError> {
        let election = self.election_manager.election_by_time(timestamp)?;
        producer_at(&election, timestamp)
    }

    fn slot_at(&self, time: SystemTime) -> Result<Option<ProducerEvent>, ConsensusError> {
        self.election_manager.slot_at(time)
    }

    fn frontier_pillar_reader(&self) -> Arc<dyn PillarReader> {
        Arc::new(ConsensusApi::new(
            self.chain.get_frontier_momentum_store(),
            Arc::clone(&self.election_manager) as Arc<dyn ElectionReader>,
            Arc::clone(&self.points) as Arc<dyn Points>,
        ))
    }

    fn fixed_pillar_reader(&self, identifier: HashHeight) -> Arc<dyn PillarReader> {
        self.fixed_pillar_reader_for_store(self.chain.get_momentum_store(identifier))
    }

    fn fixed_pillar_reader_for_store(
        &self,
        momentum_store: Option<Arc<dyn ConsensusMomentumStore>>,
    ) -> Arc<dyn PillarReader> {
        Arc::new(ConsensusApi::new(
            momentum_store,
            Arc::clone(&self.election_manager) as Arc<dyn ElectionReader>,
            Arc::clone(&self.points) as Arc<dyn Points>,
        ))
    }
}

/// Convenience constructor mirroring Go `consensus.NewConsensus`.
pub fn new_consensus(
    backend: Arc<dyn StateBackend>,
    chain: Arc<dyn ConsensusChain>,
    testing: bool,
) -> Arc<ConsensusImpl> {
    ConsensusImpl::new(backend, chain, testing)
}

/// Convenience constructor mirroring Go `consensus.NewConsensus` with explicit [`ProtocolParams`].
pub fn new_consensus_with_params(
    backend: Arc<dyn StateBackend>,
    chain: Arc<dyn ConsensusChain>,
    params: Arc<ProtocolParams>,
    testing: bool,
) -> Arc<ConsensusImpl> {
    ConsensusImpl::with_params(backend, chain, params, testing)
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use zenon_chain::ChainError;
    use zenon_common::fs_lock::ScratchDir;
    use zenon_common::logs::SaveLogs;
    use zenon_common::math::I512;
    use zenon_common::params::ConsensusConfig;
    use zenon_common::time::{unix_secs_to_system_time, MockClock};
    use zenon_common::types::{
        pub_key_to_address, Hash, PillarDelegationDetail, ZNN_TOKEN_STANDARD,
    };
    use zenon_store::{MemEngine, StoreConfig, VersionedStore};

    use crate::events::ProducerEvent;

    use super::*;

    struct SimpleStore {
        momentums: Vec<Momentum>,
        delegations: Vec<PillarDelegationDetail>,
    }

    impl ConsensusMomentumStore for SimpleStore {
        fn get_frontier_momentum(&self) -> Result<Option<Momentum>, ChainError> {
            Ok(self.momentums.last().cloned())
        }

        fn get_momentums_by_height(
            &self,
            _height: u64,
            _higher: bool,
            _count: u64,
        ) -> Result<Vec<Momentum>, ChainError> {
            Ok(Vec::new())
        }

        fn get_momentum_before_time(
            &self,
            timestamp: SystemTime,
        ) -> Result<Option<Momentum>, ChainError> {
            Ok(self
                .momentums
                .iter()
                .rev()
                .find(|m| m.timestamp_time() < timestamp)
                .cloned())
        }

        fn compute_pillar_delegations(&self) -> Result<Vec<PillarDelegationDetail>, ChainError> {
            Ok(self.delegations.clone())
        }
    }

    struct SimpleChain {
        genesis: Momentum,
        store: Arc<dyn ConsensusMomentumStore>,
    }

    impl ConsensusChain for SimpleChain {
        fn get_genesis_momentum(&self) -> Momentum {
            self.genesis.clone()
        }

        fn get_frontier_momentum_store(&self) -> Option<Arc<dyn ConsensusMomentumStore>> {
            Some(Arc::clone(&self.store))
        }

        fn get_momentum_store(
            &self,
            _identifier: HashHeight,
        ) -> Option<Arc<dyn ConsensusMomentumStore>> {
            Some(Arc::clone(&self.store))
        }

        fn register(&self, _listener: Arc<dyn MomentumEventListener>) {}
        fn unregister(&self, _listener: &Arc<dyn MomentumEventListener>) {}
    }

    #[test]
    fn worker_signal_ignores_spurious_wakeup_until_deadline_or_close() {
        let signal = Arc::new(SyncSleepSignal::new(CancellationToken::new()));
        let notifier = Arc::clone(&signal);

        // Trigger a spurious condvar notify while `closed == false` after 15ms.
        let handle = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(15));
            notifier.condvar.notify_all();
        });

        let start = Instant::now();
        let was_closed = signal.wait_timeout(Duration::from_millis(80));
        let elapsed = start.elapsed();
        handle.join().unwrap();

        assert!(!was_closed);
        assert!(
            elapsed >= Duration::from_millis(70),
            "wait_timeout returned early on spurious wakeup after {elapsed:?}"
        );

        // Closing wakes wait_timeout immediately.
        let closer = Arc::clone(&signal);
        let h2 = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(15));
            closer.close();
        });
        let start2 = Instant::now();
        assert!(signal.wait_timeout(Duration::from_secs(5)));
        assert!(start2.elapsed() < Duration::from_secs(1));
        h2.join().unwrap();
    }

    #[tokio::test]
    async fn background_worker_isolates_listener_panic_and_continues_b11_7() {
        struct PanicThenRecover {
            calls: AtomicUsize,
        }
        impl EventListener for PanicThenRecover {
            fn new_producer_event(&self, _event: ProducerEvent) {
                let n = self.calls.fetch_add(1, Ordering::SeqCst);
                if n == 0 {
                    panic!("injected background listener panic (B11 #7)");
                }
            }
        }

        let genesis_unix = 1_700_000_000u64;
        let pk = vec![0x33u8; 32];
        let addr = pub_key_to_address(&pk);
        let genesis = Momentum {
            version: 1,
            chain_identifier: 1,
            height: 1,
            hash: Hash::new(b"g-b11-7"),
            timestamp_unix: genesis_unix,
            timestamp: Some(unix_secs_to_system_time(genesis_unix as i64)),
            public_key: pk,
            ..Default::default()
        };
        let mut backers = HashMap::new();
        backers.insert(addr, I512::from_u64(1_000));
        let store: Arc<dyn ConsensusMomentumStore> = Arc::new(SimpleStore {
            momentums: vec![genesis.clone()],
            delegations: vec![PillarDelegationDetail::new(
                "p1",
                addr,
                I512::from_u64(1_000),
                backers,
            )],
        });
        let chain: Arc<dyn ConsensusChain> = Arc::new(SimpleChain { genesis, store });
        let clock = Arc::new(MockClock::from_unix(genesis_unix as i64));
        let params = Arc::new(
            ProtocolParams::alphanet()
                .with_clock(Arc::clone(&clock) as Arc<dyn zenon_common::time::Clock>)
                .with_consensus_config(ConsensusConfig {
                    block_time: 1,
                    node_count: 2,
                    rand_count: 1,
                    counting_zts: ZNN_TOKEN_STANDARD,
                })
                .with_epoch_duration(Duration::from_secs(4)),
        );
        let cs = new_consensus_with_params(Arc::new(MemEngine::new()), chain, params, false);
        let listener = Arc::new(PanicThenRecover {
            calls: AtomicUsize::new(0),
        });
        cs.register(Arc::clone(&listener) as Arc<dyn EventListener>);
        cs.start().unwrap();

        // Slot 0 fires immediately and panics inside listener; worker MUST isolate the panic
        // and continue to fire Slot 1 once clock advances by 1s!
        let deadline = Instant::now() + Duration::from_secs(2);
        while listener.calls.load(Ordering::SeqCst) < 1 && Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(listener.calls.load(Ordering::SeqCst) >= 1);

        clock.advance(Duration::from_secs(1));
        let deadline2 = Instant::now() + Duration::from_secs(2);
        while listener.calls.load(Ordering::SeqCst) < 2 && Instant::now() < deadline2 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(
            listener.calls.load(Ordering::SeqCst) >= 2,
            "worker did not recover after isolated listener panic"
        );

        // stop_async MUST return Ok(()) cleanly without re-raising the isolated panic!
        cs.stop_async().await.unwrap();
    }

    /// Nothing is elected on a halted chain, and it stays halted until the node stops.
    #[test]
    fn the_worker_ends_with_a_halted_chain() {
        let dir = ScratchDir::new("consensus-halted").unwrap();
        let store = VersionedStore::open_mem(dir.path(), StoreConfig::default()).unwrap();
        let halted = zenon_chain::new_chain(store, "mem", false, None);
        let insert = halted.acquire_insert("a side chain");
        halted.halt(&insert, &ChainError::Other("half a rollback".into()));
        drop(insert);

        let pillar = [0x33; 32];
        let address = pub_key_to_address(&pillar);
        let genesis = Momentum {
            version: 1,
            chain_identifier: 1,
            height: 1,
            hash: Hash::new(b"g"),
            timestamp_unix: 1_700_000_000,
            public_key: pillar.to_vec(),
            ..Default::default()
        };
        let weight = I512::from_u64(1_000);
        let backers = HashMap::from([(address, weight)]);
        let store = Arc::new(SimpleStore {
            momentums: vec![genesis.clone()],
            delegations: vec![PillarDelegationDetail::new("p1", address, weight, backers)],
        });
        let chain: Arc<dyn ConsensusChain> = Arc::new(SimpleChain { genesis, store });
        let clock = Arc::new(MockClock::from_unix(1_700_000_000));
        let params = Arc::new(ProtocolParams::alphanet().with_clock(clock));
        let db = Arc::new(ConsensusDb::from_chain_default(halted));
        let elections = ElectionManager::new(Arc::clone(&chain), db);
        let signal = Arc::new(SyncSleepSignal::new(CancellationToken::new()));
        let late = Arc::clone(&signal);
        let ((), lines) = SaveLogs::of(|| {
            // Else the test would never end if the loop doesn't.
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_secs(5));
                late.close();
            });
            run_work_loop(
                chain,
                params,
                elections,
                Arc::default(),
                Arc::clone(&signal),
            );
        });
        assert!(!signal.is_closed(), "it went on: {lines}");
        let errors = lines.matches("can't get election result").count();
        assert_eq!(errors, 1, "{lines}");
    }

    #[test]
    fn from_chain_end_to_end_indexes_seal_verifier_and_rollback() {
        use std::path::PathBuf;
        use std::sync::atomic::AtomicU64;

        use zenon_abi::abi::{AbiValue, GoString};
        use zenon_abi::definition::pillars::{
            get_delegation_info_key, get_pillar_info_key, ABI_PILLARS,
            DELEGATION_INFO_VARIABLE_NAME, PILLAR_INFO_VARIABLE_NAME,
        };
        use zenon_chain::momentum::get_account_storage_prefix;
        use zenon_chain::store::Genesis;
        use zenon_common::bytes::{join_bytes, u256_to_bytes};
        use zenon_common::crypto::{ed25519_pubkey_to_address, ed25519_public_key, ed25519_sign};
        use zenon_common::math::U256;
        use zenon_common::types::PILLAR_CONTRACT;
        use zenon_nom::MomentumTransaction;
        use zenon_store::{FlushPolicy, HeightLog, HeightLogConfig, Patch};

        static SEQ: AtomicU64 = AtomicU64::new(0);
        struct TmpDir(PathBuf);
        impl Drop for TmpDir {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
        let dir = TmpDir(std::env::temp_dir().join(format!(
            "zenon_cons_e2e_{}_{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        )));
        let _ = std::fs::remove_dir_all(&dir.0);
        std::fs::create_dir_all(&dir.0).unwrap();

        let seed = [0x44u8; 32];
        let pk = ed25519_public_key(&seed);
        let addr = ed25519_pubkey_to_address(&pk);
        let g_unix = 1_700_000_000u64;

        let sign_m = |h: u64, ts: u64, prev: Hash| {
            let mut m = Momentum {
                version: 1,
                chain_identifier: 1,
                previous_hash: prev,
                height: h,
                timestamp_unix: ts,
                timestamp: Some(unix_secs_to_system_time(ts as i64)),
                public_key: pk.to_vec(),
                ..Default::default()
            };
            m.hash = m.compute_hash();
            m.signature = ed25519_sign(&seed, m.hash.bytes()).to_vec();
            m
        };

        // Build genesis patch registering active pillar "alpha" backed by 10_000 ZNN.
        let mut g_patch = Patch::new();
        let name = GoString::from("alpha");
        let pillar_data = ABI_PILLARS
            .pack_variable(
                PILLAR_INFO_VARIABLE_NAME,
                &[
                    AbiValue::from(name.clone()),
                    AbiValue::from(addr),
                    AbiValue::from(addr),
                    AbiValue::from(addr),
                    AbiValue::from(I512::from_u64(15_000)),
                    AbiValue::from(0i64),
                    AbiValue::from(0i64),
                    AbiValue::from(0u8),
                    AbiValue::from(100u8),
                    AbiValue::from(1u8),
                ],
            )
            .unwrap();
        let deleg_data = ABI_PILLARS
            .pack_variable(
                DELEGATION_INFO_VARIABLE_NAME,
                &[AbiValue::from(name.clone())],
            )
            .unwrap();
        let pillar_prefix = get_account_storage_prefix(PILLAR_CONTRACT);
        g_patch.put(
            &join_bytes(&[&pillar_prefix, &get_pillar_info_key(&name)]),
            &pillar_data,
        );
        g_patch.put(
            &join_bytes(&[&pillar_prefix, &get_delegation_info_key(addr)]),
            &deleg_data,
        );
        let mut znn_key = [0u8; 21];
        znn_key[0] = 8;
        znn_key[1..].copy_from_slice(addr.bytes());
        g_patch.put(&znn_key, &u256_to_bytes(U256::from_u64(10_000)));

        let genesis = sign_m(1, g_unix, Hash::ZERO);

        struct StaticGenesis {
            m: Momentum,
            patch: Patch,
        }
        impl Genesis for StaticGenesis {
            fn chain_identifier(&self) -> u64 {
                1
            }
            fn is_genesis_momentum(&self, hash: Hash) -> bool {
                self.m.hash == hash
            }
            fn get_genesis_momentum(&self) -> Momentum {
                self.m.clone()
            }
            fn get_genesis_transaction(&self) -> MomentumTransaction {
                MomentumTransaction::new(self.m.clone(), self.patch.clone())
            }
            fn get_spork_address(&self) -> Option<Address> {
                None
            }
        }

        let cfg = StoreConfig {
            hot_cache_bytes: 64 * 1024,
            flush_policy: FlushPolicy {
                max_count: 1,
                ..FlushPolicy::default()
            },
            ..StoreConfig::default()
        };
        let hlog = Arc::new(HeightLog::open_with(&dir.0, HeightLogConfig::default()).unwrap());
        let vstore =
            VersionedStore::from_parts_in_dir(Arc::new(MemEngine::new()), hlog, None, cfg).unwrap();
        let params = Arc::new(
            ProtocolParams::alphanet()
                .with_consensus_config(ConsensusConfig {
                    block_time: 2,
                    node_count: 2,
                    rand_count: 1,
                    counting_zts: ZNN_TOKEN_STANDARD,
                })
                .with_epoch_duration(Duration::from_secs(8)),
        );
        let gen_arc: Arc<dyn Genesis> = Arc::new(StaticGenesis {
            m: genesis.clone(),
            patch: g_patch,
        });
        let chain = Chain::with_params(
            vstore,
            "mem",
            false,
            Some(Arc::clone(&gen_arc)),
            Arc::clone(&params),
        );
        chain.init().unwrap();

        let cs =
            ConsensusImpl::from_chain_with_params(Arc::clone(&chain), Arc::clone(&params), true);
        cs.init().unwrap();
        cs.start().unwrap();

        // Commit m2 (tick 0, +2s), m3 (tick 1, +4s), m4 (tick 2 / epoch 1, +8s).
        let m2 = sign_m(2, g_unix + 2, genesis.hash);
        let m3 = sign_m(3, g_unix + 4, m2.hash);
        let m4 = sign_m(4, g_unix + 8, m3.hash);

        // Verify SealVerifier directly over FrontierView before committing m2!
        let view = chain.momentum_pool().frontier_view();
        cs.seal_verifier()
            .verify_seal_on_view(view, Some(gen_arc), Arc::clone(&params), &m2)
            .expect("valid signed m2 must pass SealVerifier::verify_seal_on_view");

        let guard = chain.acquire_insert("test");
        for m in [&m2, &m3, &m4] {
            chain
                .add_momentum_transaction(&guard, MomentumTransaction::new(m.clone(), Patch::new()))
                .unwrap();
        }
        assert_eq!(cs.points().last_completed_period(), 1);
        assert_eq!(cs.points().last_completed_epoch(), 0);

        let reader = cs.frontier_pillar_reader();
        let delegs = reader.get_pillar_delegations_by_epoch(0).unwrap();
        assert_eq!(delegs["alpha"].delegation.weight, I512::from_u64(10_000));
        assert!(cs.election_manager().has_cached_epoch_delegations(0));

        // Rollback to m2 (inside tick 0) fires PointsImpl::delete_momentum and rewinds watermarks!
        chain.rollback_to(&guard, m2.identifier()).unwrap();
        drop(guard);
        assert_eq!(cs.points().last_completed_period(), -1);
        assert_eq!(cs.points().last_completed_epoch(), -1);
        assert!(!cs.election_manager().has_cached_epoch_delegations(0));

        cs.stop().unwrap();
        chain.stop().unwrap();
    }

    #[tokio::test]
    async fn stop_waits_for_in_flight_producer_event_inside_tokio_runtime() {
        use std::sync::atomic::AtomicBool;

        struct BlockingListener {
            entered: Arc<(Mutex<bool>, Condvar)>,
            release: Arc<(Mutex<bool>, Condvar)>,
            finished: Arc<AtomicBool>,
        }
        impl EventListener for BlockingListener {
            fn new_producer_event(&self, _event: ProducerEvent) {
                {
                    let mut entered = self.entered.0.lock();
                    *entered = true;
                    self.entered.1.notify_all();
                }
                let mut rel = self.release.0.lock();
                while !*rel {
                    self.release.1.wait(&mut rel);
                }
                self.finished.store(true, Ordering::SeqCst);
            }
        }

        let genesis_unix = 1_700_000_000u64;
        let pk = vec![0x55u8; 32];
        let addr = pub_key_to_address(&pk);
        let genesis = Momentum {
            version: 1,
            chain_identifier: 1,
            height: 1,
            hash: Hash::new(b"g-stop-join"),
            timestamp_unix: genesis_unix,
            timestamp: Some(unix_secs_to_system_time(genesis_unix as i64)),
            public_key: pk,
            ..Default::default()
        };
        let mut backers = HashMap::new();
        backers.insert(addr, I512::from_u64(1_000));
        let store: Arc<dyn ConsensusMomentumStore> = Arc::new(SimpleStore {
            momentums: vec![genesis.clone()],
            delegations: vec![PillarDelegationDetail::new(
                "p1",
                addr,
                I512::from_u64(1_000),
                backers,
            )],
        });
        let chain: Arc<dyn ConsensusChain> = Arc::new(SimpleChain { genesis, store });
        let clock = Arc::new(MockClock::from_unix(genesis_unix as i64));
        let params = Arc::new(
            ProtocolParams::alphanet()
                .with_clock(Arc::clone(&clock) as Arc<dyn zenon_common::time::Clock>)
                .with_consensus_config(ConsensusConfig {
                    block_time: 1,
                    node_count: 2,
                    rand_count: 1,
                    counting_zts: ZNN_TOKEN_STANDARD,
                })
                .with_epoch_duration(Duration::from_secs(4)),
        );
        let cs = new_consensus_with_params(Arc::new(MemEngine::new()), chain, params, false);

        let entered = Arc::new((Mutex::new(false), Condvar::new()));
        let release = Arc::new((Mutex::new(false), Condvar::new()));
        let finished = Arc::new(AtomicBool::new(false));
        cs.register(Arc::new(BlockingListener {
            entered: Arc::clone(&entered),
            release: Arc::clone(&release),
            finished: Arc::clone(&finished),
        }));
        cs.start().unwrap();

        // Wait until the worker OS thread has entered the listener callback.
        {
            let mut g = entered.0.lock();
            while !*g {
                assert!(
                    !entered.1.wait_for(&mut g, Duration::from_secs(2)),
                    "worker never entered listener callback"
                );
            }
        }

        // Release the listener 60ms later from a separate thread so we prove `cs.stop()` blocks
        // inside a Tokio runtime until the in-flight callback finishes!
        let rel_clone = Arc::clone(&release);
        let releaser = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(60));
            let mut g = rel_clone.0.lock();
            *g = true;
            rel_clone.1.notify_all();
        });

        cs.stop().unwrap();
        assert!(
            finished.load(Ordering::SeqCst),
            "Consensus::stop() returned before in-flight producer event listener finished"
        );
        releaser.join().unwrap();
    }
}
