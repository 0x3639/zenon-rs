//! Top-level consensus coordinator (`consensus/consensus.go` & `consensus/interfaces.go`).
//!
//! Wires together [`ElectionManager`], [`PointsImpl`], [`ConsensusEventManager`], and
//! [`ConsensusDb`]:
//! - Registers `points` and `election_manager` as [`MomentumEventListener`]s on `chain` on
//!   [`Consensus::start`] and unregisters them on [`Consensus::stop`].
//! - Skips spawning the producer-slot `work()` loop when `testing == true` (`OWNERSHIP.tsv`).
//! - Uses [`ProtocolParams`] for `consensus_config`, `epoch_duration`, and `clock` (zero global
//!   mutables).

use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

use parking_lot::{Condvar, Mutex};
use tokio_util::sync::CancellationToken;
use zenon_chain::store::Momentum as MomentumStore;
use zenon_chain::{Chain, MomentumEventListener};
use zenon_common::db::Db;
use zenon_common::errors::log_panic_payload;
use zenon_common::logs::targets;
use zenon_common::params::{ProtocolParams, DEFAULT_EPOCH_DURATION};
use zenon_common::ticker::{new_ticker, Ticker};
use zenon_common::types::{Address, HashHeight};
use zenon_nom::Momentum;

use crate::api::PillarReader;
use crate::api_impl::ConsensusApi;
use crate::election::{ElectionManager, ElectionReader, ElectionResult};
use crate::error::ConsensusError;
use crate::events::{ConsensusEventManager, EventListener, EventManager};
use crate::points::{Points, PointsImpl};
use crate::storage::new_consensus_db;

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

    fn frontier_pillar_reader(&self) -> Arc<dyn PillarReader>;
    fn fixed_pillar_reader(&self, identifier: HashHeight) -> Arc<dyn PillarReader>;
    fn fixed_pillar_reader_for_store(
        &self,
        momentum_store: Option<Arc<dyn MomentumStore>>,
    ) -> Arc<dyn PillarReader>;
}

fn producer_at(
    election: &ElectionResult,
    timestamp: SystemTime,
) -> Result<Address, ConsensusError> {
    for plan in &election.producers {
        if plan.start_time == timestamp {
            return Ok(plan.producer);
        }
    }
    Err(ConsensusError::ProducerNotFoundForTimestamp)
}

struct WorkerSignal {
    closed: Mutex<bool>,
    condvar: Condvar,
    cancel: CancellationToken,
}

impl WorkerSignal {
    fn new() -> Self {
        Self {
            closed: Mutex::new(false),
            condvar: Condvar::new(),
            cancel: CancellationToken::new(),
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
                    if self.condvar.wait_until(&mut closed, deadline).timed_out() {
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

fn join_worker_if_not_self(handle: std::thread::JoinHandle<()>) {
    if handle.thread().id() != std::thread::current().id() {
        let _ = handle.join();
    }
}

struct LifecycleState {
    started: bool,
    stopped: bool,
    points_listener: Option<Arc<dyn MomentumEventListener>>,
    election_listener: Option<Arc<dyn MomentumEventListener>>,
    worker_handle: Option<std::thread::JoinHandle<()>>,
}

/// Concrete [`Consensus`] implementation (`consensus.consensus`).
pub struct ConsensusImpl {
    chain: Arc<dyn Chain>,
    params: Arc<ProtocolParams>,
    testing: bool,
    event_manager: Arc<ConsensusEventManager>,
    election_manager: Arc<ElectionManager>,
    points: Arc<PointsImpl>,
    signal: Arc<WorkerSignal>,
    lifecycle: Mutex<LifecycleState>,
}

impl ConsensusImpl {
    /// Instantiates a new consensus object using Alphanet default [`ProtocolParams`]
    /// (`consensus.NewConsensus`).
    pub fn new(db: Arc<dyn Db>, chain: Arc<dyn Chain>, testing: bool) -> Arc<Self> {
        Self::with_params(db, chain, Arc::new(ProtocolParams::default()), testing)
    }

    /// Instantiates a new consensus object with explicit [`ProtocolParams`]
    /// (`PORTING.md` §5.3).
    pub fn with_params(
        db: Arc<dyn Db>,
        chain: Arc<dyn Chain>,
        params: Arc<ProtocolParams>,
        testing: bool,
    ) -> Arc<Self> {
        let genesis_time = chain.get_genesis_momentum().timestamp_time();
        let epoch_ticker = Arc::new(new_ticker(genesis_time, params.epoch_duration));

        let tick_secs = params.consensus_config.tick_duration_sec();
        let cache_size = ((7 * 24 * 60 * 60) / tick_secs.max(1)).max(1) as usize;

        let db_cache = new_consensus_db(db, cache_size, cache_size);
        let election_manager = ElectionManager::new_with_config(
            Arc::clone(&chain),
            Arc::clone(&db_cache),
            params.consensus_config,
        );
        let points = PointsImpl::new(
            Arc::clone(&election_manager) as Arc<dyn ElectionReader>,
            epoch_ticker,
            Arc::clone(&chain),
            db_cache,
        );

        Arc::new(Self {
            chain,
            params,
            testing,
            event_manager: Arc::new(ConsensusEventManager::new()),
            election_manager,
            points,
            signal: Arc::new(WorkerSignal::new()),
            lifecycle: Mutex::new(LifecycleState {
                started: false,
                stopped: false,
                points_listener: None,
                election_listener: None,
                worker_handle: None,
            }),
        })
    }

    /// Returns a reference to the underlying [`ElectionManager`].
    pub fn election_manager(&self) -> &Arc<ElectionManager> {
        &self.election_manager
    }

    /// Returns a reference to the underlying [`PointsImpl`].
    pub fn points(&self) -> &Arc<PointsImpl> {
        &self.points
    }

    /// Returns the cancellation token fired on [`Consensus::stop`].
    pub fn cancellation_token(&self) -> CancellationToken {
        self.signal.cancel.clone()
    }

    /// Asynchronously stops consensus without blocking a Tokio runtime worker thread.
    ///
    /// Note (`OWNERSHIP.tsv` line 11 / `PORTING.md` §5.2): `MomentumEventHub::unregister` removes
    /// the consensus listeners from future broadcasts without waiting for any already in-flight
    /// broadcast to return. This is safe under the documented node stop order
    /// (`protocol -> pillar -> subscribe -> evPrinter -> consensus -> chain -> db.close()`), where
    /// upstream momentum producers have already stopped before `consensus.stop()` and `chain` stays
    /// alive until after `consensus` stops.
    pub async fn stop_async(&self) -> Result<(), ConsensusError> {
        let handle = self.begin_stop();
        if let Some(th) = handle {
            let _ = tokio::task::spawn_blocking(move || {
                join_worker_if_not_self(th);
            })
            .await;
        }
        Ok(())
    }

    fn begin_stop(&self) -> Option<std::thread::JoinHandle<()>> {
        // Hold `self.lifecycle` across `chain.unregister` and `signal.close` so a concurrent
        // `start()` cannot register listeners after `stop()` has completed. Always release
        // `self.lifecycle` before joining the worker handle.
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

        self.signal.close();
        state.worker_handle.take()
    }
}

impl Drop for ConsensusImpl {
    fn drop(&mut self) {
        if let Some(handle) = self.begin_stop() {
            join_worker_if_not_self(handle);
        }
    }
}

/// Runs the producer-slot broadcast loop (`consensus.work`).
fn run_work_loop(
    chain: Arc<dyn Chain>,
    params: Arc<ProtocolParams>,
    election_manager: Arc<ElectionManager>,
    event_manager: Arc<ConsensusEventManager>,
    signal: Arc<WorkerSignal>,
) {
    // Wait for genesis to begin
    let genesis_time = chain.get_genesis_momentum().timestamp_time();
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
        let election = match election_manager.election_by_tick(tick) {
            Ok(e) => e,
            Err(err) => {
                tracing::error!(
                    target: targets::CONSENSUS,
                    reason = %err,
                    "can't get election result"
                );
                if signal.wait_timeout(Duration::from_secs(1)) {
                    return;
                }
                continue;
            }
        };

        if election.tick != tick {
            tracing::error!(
                target: targets::CONSENSUS,
                tick,
                "can't get Tick election result"
            );
            continue;
        }

        for event in &election.producers {
            // Event already ended
            if params.clock.now() > event.end_time {
                continue;
            }

            // Wait for event to start
            let wait_dur = event
                .start_time
                .duration_since(params.clock.now())
                .unwrap_or(Duration::ZERO);
            if signal.wait_timeout(wait_dur) {
                return;
            }

            // Broadcast event
            event_manager.broadcast_new_producer_event(event.clone());
        }

        // Wait for current election to end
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
        let expected = self.get_momentum_producer(momentum.timestamp_time())?;
        Ok(momentum.producer() == expected)
    }

    fn verify_momentum_producer_at(
        &self,
        frontier: HashHeight,
        momentum: &Momentum,
    ) -> Result<bool, ConsensusError> {
        let Some(store) = self.chain.get_momentum_store(frontier) else {
            return Err(ConsensusError::MissingMomentumStoreAt(frontier));
        };
        let election = self
            .election_manager
            .election_by_time_at(Some(store.as_ref()), momentum.timestamp_time())?;
        let expected = producer_at(&election, momentum.timestamp_time())?;
        Ok(momentum.producer() == expected)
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
        Ok(())
    }

    fn start(&self) -> Result<(), ConsensusError> {
        tracing::info!(target: targets::CONSENSUS, "starting ...");

        {
            let mut state = self.lifecycle.lock();
            if state.started || state.stopped {
                tracing::info!(target: targets::CONSENSUS, "started");
                return Ok(());
            }

            let worker_handle = if !self.testing {
                let chain = Arc::clone(&self.chain);
                let params = Arc::clone(&self.params);
                let election_manager = Arc::clone(&self.election_manager);
                let event_manager = Arc::clone(&self.event_manager);
                let signal = Arc::clone(&self.signal);

                let handle = std::thread::Builder::new()
                    .name("zenon-consensus-work".to_string())
                    .spawn(move || {
                        if let Err(payload) = catch_unwind(AssertUnwindSafe(|| {
                            run_work_loop(chain, params, election_manager, event_manager, signal);
                        })) {
                            log_panic_payload(&*payload);
                        }
                    })
                    .map_err(|e| {
                        ConsensusError::Other(format!("failed to spawn consensus worker: {e}"))
                    })?;
                Some(handle)
            } else {
                None
            };

            // Only mark started and register listeners once spawn has succeeded, while still
            // holding `self.lifecycle` so `stop()` cannot interleave unregister before register.
            let points_l: Arc<dyn MomentumEventListener> = self.points.clone();
            let election_l: Arc<dyn MomentumEventListener> = self.election_manager.clone();
            self.chain.register(Arc::clone(&points_l));
            self.chain.register(Arc::clone(&election_l));

            state.worker_handle = worker_handle;
            state.points_listener = Some(points_l);
            state.election_listener = Some(election_l);
            state.started = true;
        }

        tracing::info!(target: targets::CONSENSUS, "started");
        Ok(())
    }

    /// Stops consensus idempotently, unregistering its chain listeners and joining the worker.
    ///
    /// Note (`OWNERSHIP.tsv` line 11 / `PORTING.md` §5.2): `MomentumEventHub::unregister` does not
    /// wait for an in-flight broadcast to finish; this is safe under the documented node stop order
    /// (`protocol -> pillar -> subscribe -> evPrinter -> consensus -> chain -> db.close()`).
    fn stop(&self) -> Result<(), ConsensusError> {
        tracing::info!(target: targets::CONSENSUS, "stopping ...");
        if let Some(handle) = self.begin_stop() {
            join_worker_if_not_self(handle);
        }
        tracing::info!(target: targets::CONSENSUS, "stopped");
        Ok(())
    }

    fn get_momentum_producer(&self, timestamp: SystemTime) -> Result<Address, ConsensusError> {
        let election = self.election_manager.election_by_time(timestamp)?;
        producer_at(&election, timestamp)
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
        momentum_store: Option<Arc<dyn MomentumStore>>,
    ) -> Arc<dyn PillarReader> {
        Arc::new(ConsensusApi::new(
            momentum_store,
            Arc::clone(&self.election_manager) as Arc<dyn ElectionReader>,
            Arc::clone(&self.points) as Arc<dyn Points>,
        ))
    }
}

/// Convenience constructor mirroring Go `consensus.NewConsensus`.
pub fn new_consensus(db: Arc<dyn Db>, chain: Arc<dyn Chain>, testing: bool) -> Arc<ConsensusImpl> {
    ConsensusImpl::new(db, chain, testing)
}

/// Convenience constructor mirroring Go `consensus.NewConsensus` with explicit [`ProtocolParams`].
pub fn new_consensus_with_params(
    db: Arc<dyn Db>,
    chain: Arc<dyn Chain>,
    params: Arc<ProtocolParams>,
    testing: bool,
) -> Arc<ConsensusImpl> {
    ConsensusImpl::with_params(db, chain, params, testing)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn worker_signal_ignores_spurious_wakeup_until_deadline_or_close() {
        let signal = Arc::new(WorkerSignal::new());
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
}
