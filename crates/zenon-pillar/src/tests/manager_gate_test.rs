//! Port of Go `pillar/manager_gate_test.go` plus manager lifecycle/coinbase/gate tests.

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{mpsc, Arc};
use std::time::{Duration, SystemTime};

use zenon_chain::{ChainError, InsertGuard};
use zenon_common::logs::{with_logger, ChannelLogger, Level, LogRecord, LogSink};
use zenon_common::params::ProtocolParams;
use zenon_common::sync::Mutex;
use zenon_common::task::Task;
use zenon_common::time::{
    system_time_to_unix_secs, unix_secs_to_system_time, Clock, MockClock, RealClock,
};
use zenon_common::types::Address;
use zenon_consensus::{Consensus, ConsensusError, ProducerEvent};
use zenon_nom::AccountBlockTransaction;
use zenon_protocol::{Broadcaster, BuildMomentum, InsertAccountBlock, SyncInfo, SyncState};
use zenon_wallet::KeyPair;

use crate::errors::PillarError;
use crate::interfaces::Manager;
use crate::manager::{
    new_pillar_with_params, should_process, slot_deadline, supervise_slot, PillarManager, SlotEnd,
};
use crate::tests::stubs::{GateBroadcaster, StubConsensus, TestChain};

#[test]
fn test_should_process_follows_ready_to_produce() {
    let clock = MockClock::from_unix(100);
    let event = ProducerEvent {
        start_time: unix_secs_to_system_time(100),
        end_time: unix_secs_to_system_time(110),
        producer: Address::ZERO,
        name: String::new(),
    };

    let err = should_process(&GateBroadcaster { ready: false }, None, &clock, &event)
        .expect_err("expected ErrSyncNotDone while not ready");
    assert!(
        matches!(err, PillarError::SyncNotDone),
        "expected SyncNotDone, got {err:?}"
    );

    let err = should_process(&GateBroadcaster { ready: true }, None, &clock, &event)
        .expect_err("expected the gate to pass to the coinbase check");
    assert!(
        matches!(err, PillarError::PillarNotDefined),
        "expected PillarNotDefined, got {err:?}"
    );
}

#[test]
fn test_should_process_all_gates() {
    let clock = MockClock::from_unix(100);
    let kp = KeyPair::from_seed([0x11; 32]);
    let other_kp = KeyPair::from_seed([0x22; 32]);
    let ready = GateBroadcaster { ready: true };

    let wrong_producer = ProducerEvent {
        start_time: unix_secs_to_system_time(95),
        end_time: unix_secs_to_system_time(105),
        producer: other_kp.address,
        name: "other".into(),
    };
    assert!(matches!(
        should_process(&ready, Some(&kp), &clock, &wrong_producer),
        Err(PillarError::NotOurEvent)
    ));

    let past_event = ProducerEvent {
        start_time: unix_secs_to_system_time(80),
        end_time: unix_secs_to_system_time(99),
        producer: kp.address,
        name: "ours".into(),
    };
    assert!(matches!(
        should_process(&ready, Some(&kp), &clock, &past_event),
        Err(PillarError::EventEnded)
    ));

    let active_event = ProducerEvent {
        start_time: unix_secs_to_system_time(95),
        end_time: unix_secs_to_system_time(105),
        producer: kp.address,
        name: "ours".into(),
    };
    should_process(&ready, Some(&kp), &clock, &active_event).expect("active event should pass");

    // The clock has gone back since the pillar asked.
    let early_event = ProducerEvent {
        start_time: unix_secs_to_system_time(101),
        end_time: unix_secs_to_system_time(111),
        ..active_event
    };
    should_process(&ready, Some(&kp), &clock, &early_event).expect("early event should pass");
}

/// Long enough to ask four times whose slot it is, on the paused clock of a test.
const FOUR_POLLS: Duration = Duration::from_millis(1_100);

#[tokio::test(start_paused = true)]
async fn test_manager_lifecycle_and_coinbase() {
    let params = Arc::new(ProtocolParams::default());
    let chain = TestChain::new(Arc::clone(&params));
    let consensus = Arc::new(StubConsensus::new());
    let broadcaster = Arc::new(GateBroadcaster { ready: false });

    let mgr = new_pillar_with_params(
        Arc::clone(&chain.chain),
        Arc::clone(&consensus) as Arc<dyn Consensus>,
        broadcaster,
        params,
    );
    assert_eq!(mgr.get_coin_base(), None);

    // Stopping before Start must succeed cleanly (node cleanup-on-error path)
    // AND mark the worker stopped so later `process` calls return `None`.
    mgr.stop().await.expect("stop before start");
    let kp = Arc::new(KeyPair::from_seed([0x33; 32]));
    let ev = ProducerEvent {
        start_time: unix_secs_to_system_time(100),
        end_time: unix_secs_to_system_time(100) + Duration::from_secs(10),
        producer: kp.address,
        name: "ours".into(),
    };
    assert!(
        mgr.process(ev.clone()).await.is_none(),
        "process after stop-before-start must return None"
    );

    mgr.init().expect("init");
    mgr.start().expect("start");
    // Without a key it has no slots.
    tokio::time::sleep(FOUR_POLLS).await;
    assert_eq!(consensus.asked(), 0);

    mgr.set_coin_base(Some(Arc::clone(&kp)));
    assert_eq!(mgr.get_coin_base(), Some(kp.address));
    mgr.start().expect("start with a key");
    // Double start is idempotent and does not ask twice as often.
    mgr.start().expect("second start");
    tokio::time::sleep(FOUR_POLLS).await;
    assert_eq!(consensus.asked(), 4);

    // Switching coinbase updates both manager and worker.
    let kp2 = Arc::new(KeyPair::from_seed([0x44; 32]));
    mgr.set_coin_base(Some(Arc::clone(&kp2)));
    assert_eq!(mgr.get_coin_base(), Some(kp2.address));

    mgr.set_coin_base(None);
    assert_eq!(mgr.get_coin_base(), None);

    // It ends at once, and not with the next question.
    let stopping = tokio::time::Instant::now();
    mgr.stop().await.expect("stop after start");
    assert_eq!(stopping.elapsed(), Duration::ZERO);
    tokio::time::sleep(FOUR_POLLS).await;
    assert_eq!(consensus.asked(), 4);

    // Calling process after stop returns None immediately.
    assert!(mgr.process(ev).await.is_none());

    // Stop is idempotent.
    mgr.stop().await.expect("second stop");
}

/// `Broadcaster` that counts `ready_to_produce` calls, i.e. how many events reached the
/// manager's `shouldProcess` gate, and the momentums that a slot comes to.
struct CountingBroadcaster {
    ready: bool,
    gate_calls: AtomicUsize,
    momentums: AtomicUsize,
}

impl CountingBroadcaster {
    fn new(ready: bool) -> Arc<Self> {
        Arc::new(Self {
            ready,
            gate_calls: AtomicUsize::new(0),
            momentums: AtomicUsize::new(0),
        })
    }

    fn gate_calls(&self) -> usize {
        self.gate_calls.load(Ordering::SeqCst)
    }
}

impl Broadcaster for CountingBroadcaster {
    fn sync_info(&self) -> SyncInfo {
        SyncInfo {
            state: SyncState::Syncing,
            current_height: 1,
            target_height: 2,
        }
    }

    fn ready_to_produce(&self) -> bool {
        self.gate_calls.fetch_add(1, Ordering::SeqCst);
        self.ready
    }

    /// The empty chain has no frontier to build on.
    fn create_momentum(&self, build: &BuildMomentum<'_>) {
        self.momentums.fetch_add(1, Ordering::SeqCst);
        let insert = Mutex::new(());
        assert!(build(&InsertGuard::acquire(&insert, "test")).is_none());
    }

    fn create_account_block(
        &self,
        _transaction: AccountBlockTransaction,
        _insert: &InsertAccountBlock<'_>,
    ) -> Result<(), ChainError> {
        Ok(())
    }
}

/// Yields to the runtime until `cond` holds, failing after `limit` of real time.
async fn wait_until(limit: Duration, mut cond: impl FnMut() -> bool) {
    tokio::time::timeout(limit, async {
        while !cond() {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    })
    .await
    .expect("condition not reached in time");
}

// The slot deadline is `end_time - 250ms` read from the protocol clock (here a frozen
// MockClock), counted down on the monotonic timer; an elapsed deadline expires immediately.
#[tokio::test(start_paused = true)]
async fn test_slot_deadline_follows_protocol_clock() {
    let clock = MockClock::from_unix(100);
    let event = ProducerEvent {
        start_time: unix_secs_to_system_time(100),
        end_time: unix_secs_to_system_time(110),
        producer: Address::ZERO,
        name: String::new(),
    };

    let now = tokio::time::Instant::now();
    assert_eq!(
        slot_deadline(&clock, &event) - now,
        Duration::from_millis(9_750)
    );

    clock.set_unix(105);
    assert_eq!(
        slot_deadline(&clock, &event) - now,
        Duration::from_millis(4_750)
    );

    // Inside the 250ms end margin, and after the end: expires now.
    clock.set(unix_secs_to_system_time(110) - Duration::from_millis(100));
    assert_eq!(slot_deadline(&clock, &event), now);
    clock.set_unix(120);
    assert_eq!(slot_deadline(&clock, &event), now);
}

/// A producer task that runs until it observes `force_stop()` (`TaskResolver::should_stop`),
/// recording that it did.
fn long_running_producer() -> (
    Arc<zenon_common::task::Task>,
    Arc<std::sync::atomic::AtomicBool>,
) {
    let observed = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let flag = Arc::clone(&observed);
    let task = zenon_common::task::Task::spawn_async(move |resolver| async move {
        resolver.cancelled().await;
        flag.store(resolver.should_stop(), Ordering::SeqCst);
    });
    (task, observed)
}

// The slot deadline and the event-loop cancel (`Manager::stop`) both force-stop a producer
// task that would otherwise run forever; a task that finishes in time is left alone.
#[tokio::test]
async fn test_slot_deadline_and_loop_cancel_force_stop_the_producer_task() {
    use zenon_common::cancel::CancellationToken;

    // Slot deadline expiry.
    let (task, observed) = long_running_producer();
    let deadline = tokio::time::Instant::now() + Duration::from_millis(20);
    let end = supervise_slot(&task, deadline, &CancellationToken::new()).await;
    assert_eq!(end, SlotEnd::Deadline);
    tokio::time::timeout(Duration::from_secs(10), task.wait())
        .await
        .expect("the producer task must observe force_stop at the slot deadline");
    assert!(observed.load(Ordering::SeqCst));

    // Event-loop cancel (manager stop) long before the deadline.
    let (task, observed) = long_running_producer();
    let event_loop = CancellationToken::new();
    let far = tokio::time::Instant::now() + Duration::from_secs(3600);
    let supervised = {
        let task = Arc::clone(&task);
        let event_loop = event_loop.clone();
        tokio::spawn(async move { supervise_slot(&task, far, &event_loop).await })
    };
    tokio::task::yield_now().await;
    assert!(!task.is_finished());
    event_loop.cancel();
    let end = tokio::time::timeout(Duration::from_secs(10), supervised)
        .await
        .expect("supervision must end on loop cancel")
        .unwrap();
    assert_eq!(end, SlotEnd::Cancelled);
    tokio::time::timeout(Duration::from_secs(10), task.wait())
        .await
        .expect("the producer task must observe force_stop on manager stop");
    assert!(observed.load(Ordering::SeqCst));

    // A task that finishes within its slot is not force-stopped.
    let task = zenon_common::task::Task::spawn_async(|_resolver| async {});
    let end = supervise_slot(&task, far, &CancellationToken::new()).await;
    assert_eq!(end, SlotEnd::Finished);
}

/// Slots of 10 s since second 0, all of `pillar` while `ours` says so.
fn slots_of(
    pillar: Address,
    ours: Arc<AtomicBool>,
) -> impl Fn(SystemTime) -> Result<Option<ProducerEvent>, ConsensusError> {
    move |time| {
        let start = system_time_to_unix_secs(time) / 10 * 10;
        let producer = if ours.load(Ordering::SeqCst) {
            pillar
        } else {
            Address::ZERO
        };
        Ok(Some(ProducerEvent {
            start_time: unix_secs_to_system_time(start),
            end_time: unix_secs_to_system_time(start + 10),
            producer,
            name: String::new(),
        }))
    }
}

/// A started pillar on an empty chain whose clock stands still at second 100.
struct Scheduled {
    clock: Arc<MockClock>,
    /// Whether the slots are those of the pillar.
    ours: Arc<AtomicBool>,
    consensus: Arc<StubConsensus>,
    broadcaster: Arc<CountingBroadcaster>,
    chain: TestChain,
    mgr: Arc<PillarManager>,
}

impl Scheduled {
    fn new(ready: bool, ours: bool) -> Self {
        let kp = KeyPair::from_seed([0x55; 32]);
        let ours = Arc::new(AtomicBool::new(ours));
        let consensus = StubConsensus::with_slots(slots_of(kp.address, Arc::clone(&ours)));
        Self::on(consensus, ours, ready, kp)
    }

    fn on(consensus: StubConsensus, ours: Arc<AtomicBool>, ready: bool, kp: KeyPair) -> Self {
        let clock = Arc::new(MockClock::from_unix(100));
        let params = ProtocolParams::default().with_clock(Arc::clone(&clock) as Arc<dyn Clock>);
        let params = Arc::new(params);
        let chain = TestChain::new(Arc::clone(&params));
        let consensus = Arc::new(consensus);
        let broadcaster = CountingBroadcaster::new(ready);
        let mgr = new_pillar_with_params(
            Arc::clone(&chain.chain),
            Arc::clone(&consensus) as Arc<dyn Consensus>,
            Arc::clone(&broadcaster) as Arc<dyn Broadcaster>,
            params,
        );
        mgr.set_coin_base(Some(Arc::new(kp)));
        mgr.init().expect("init");
        mgr.start().expect("start");
        Self {
            clock,
            ours,
            consensus,
            broadcaster,
            chain,
            mgr,
        }
    }

    /// How often it has asked whose slot it is, and how many slots it has begun, after four polls.
    async fn asked_and_begun(&self) -> (usize, usize) {
        tokio::time::sleep(FOUR_POLLS).await;
        (self.consensus.asked(), self.broadcaster.gate_calls())
    }
}

/// A slot is begun once, whatever comes of it: here the node is not ready, and nothing is made. A
/// slot of another pillar is asked for again, since a new frontier can make it ours while it runs.
/// A clock that goes back brings no slot back.
#[tokio::test(start_paused = true)]
async fn a_slot_is_begun_once_and_a_foreign_one_is_asked_for_again() {
    let pillar = Scheduled::new(false, false);
    assert_eq!(pillar.asked_and_begun().await, (4, 0));

    pillar.ours.store(true, Ordering::SeqCst);
    assert_eq!(pillar.asked_and_begun().await, (5, 1));
    for (second, begun) in [
        (100, 1),
        (109, 1),
        (110, 2),
        (109, 2),
        (90, 2),
        (119, 2),
        (120, 3),
    ] {
        pillar.clock.set_unix(second);
        let after = pillar.asked_and_begun().await;
        assert_eq!(after, (4 + begun, begun), "second {second}");
    }
    pillar.mgr.stop().await.expect("stop");
}

/// The scheduler ends with a halted chain, on which nothing is made any more.
#[tokio::test(start_paused = true)]
async fn the_scheduler_ends_with_a_halted_chain() {
    let pillar = Scheduled::new(true, false);
    assert_eq!(pillar.asked_and_begun().await, (4, 0));
    pillar.ours.store(true, Ordering::SeqCst);
    let chain = &pillar.chain.chain;
    chain.halt(
        &chain.acquire_insert("an import"),
        &ChainError::Other("half a rollback".into()),
    );
    assert_eq!(pillar.asked_and_begun().await, (4, 0));
    pillar.mgr.stop().await.expect("stop");
}

/// `stop` waits for an election that is being resolved, since the chain is closed after it. The slot
/// that it gives is not begun any more.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn stop_waits_for_the_election_that_is_being_resolved() {
    let limit = Duration::from_secs(10);
    let (enter, inside) = mpsc::channel();
    let (go_on, wait) = mpsc::channel::<()>();
    let wait = Mutex::new(wait);
    let kp = KeyPair::from_seed([0x55; 32]);
    let slots = slots_of(kp.address, Arc::new(AtomicBool::new(true)));
    let consensus = StubConsensus::with_slots(move |time| {
        enter.send(()).expect("the test runs");
        let _ = wait.lock().recv_timeout(limit);
        slots(time)
    });
    let pillar = Scheduled::on(consensus, Arc::default(), true, kp);
    tokio::task::block_in_place(|| inside.recv_timeout(limit)).expect("it asks");
    let mut stop = pillar.mgr.stop();
    let early = tokio::time::timeout(Duration::from_millis(50), &mut stop).await;
    assert!(early.is_err(), "it did not wait");
    drop(go_on);
    let stopped = tokio::time::timeout(limit, stop).await;
    stopped.expect("it ends").expect("stop");
    assert_eq!(pillar.broadcaster.gate_calls(), 0, "it began a slot");
}

/// The worker can still be busy with a slot when the next one begins. That one is not lost, and
/// nothing comes of the slot that is over.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_slot_begins_while_the_worker_is_busy_with_the_last_one() {
    let limit = Duration::from_secs(10);
    let pillar = Scheduled::new(true, false);
    let working = pillar.mgr.worker_for_test().hold_working();
    let end = unix_secs_to_system_time(110);
    pillar.clock.set(end - Duration::from_millis(300));
    pillar.ours.store(true, Ordering::SeqCst);
    wait_until(limit, || pillar.broadcaster.gate_calls() == 1).await;
    pillar.clock.set(end);
    wait_until(limit, || pillar.broadcaster.gate_calls() == 2).await;
    assert_eq!(pillar.broadcaster.momentums.load(Ordering::SeqCst), 0);

    drop(working);
    let momentums = || pillar.broadcaster.momentums.load(Ordering::SeqCst);
    wait_until(limit, || momentums() > 0).await;
    pillar.mgr.stop().await.expect("stop");
    assert_eq!(momentums(), 1);
}

/// An election that can't be resolved is asked for again, without a word: before the genesis time,
/// without a momentum before its proof time, and after a failed read. So is one that panics: it is
/// up to the hook to log that and to stop the node.
#[test]
fn an_election_that_fails_is_asked_for_again() {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .start_paused(true)
        .build()
        .unwrap();
    let lines = Arc::new(Lines::default());
    let sink = Arc::clone(&lines) as Arc<dyn LogSink>;
    let logger = ChannelLogger::with_sink(Level::DEBUG, Arc::new(RealClock), sink);
    let kp = KeyPair::from_seed([0x55; 32]);
    let ours = Arc::new(AtomicBool::new(true));
    let slots = slots_of(kp.address, Arc::clone(&ours));
    let asked = AtomicUsize::new(0);
    let consensus =
        StubConsensus::with_slots(move |time| match asked.fetch_add(1, Ordering::SeqCst) {
            0 => Ok(None),
            1 => Err(ConsensusError::NoBlockBeforeTime("a time".into())),
            2 => Err(ConsensusError::NoMomentumStore),
            3 => panic!("the election is broken"),
            _ => slots(time),
        });
    with_logger(Arc::clone(&logger), || {
        runtime.block_on(async {
            let pillar = Scheduled::on(consensus, ours, false, kp);
            logger.flush();
            let started = lines.0.lock().len();
            assert_eq!(pillar.asked_and_begun().await, (4, 0));
            logger.flush();
            assert_eq!(lines.0.lock()[started..], []);
            assert_eq!(pillar.asked_and_begun().await, (5, 1));
            pillar.mgr.stop().await.expect("stop");
        });
    });
}

/// A panic of the scheduler itself does not keep the stop from going on to the worker.
#[tokio::test(start_paused = true)]
async fn the_worker_stops_also_after_a_panic_of_the_scheduler() {
    let kp = KeyPair::from_seed([0x55; 32]);
    let producer = kp.address;
    let consensus = StubConsensus::with_slots(move |start_time| {
        Ok(Some(ProducerEvent {
            start_time,
            // No clock gets there.
            end_time: unix_secs_to_system_time(i64::MAX),
            producer,
            name: String::new(),
        }))
    });
    let pillar = Scheduled::on(consensus, Arc::default(), true, kp);
    assert_eq!(pillar.asked_and_begun().await, (1, 1));
    let err = pillar.mgr.stop().await.unwrap_err().to_string();
    assert!(err.starts_with("the slot scheduler panicked: "), "{err}");
    assert!(pillar.mgr.worker_for_test().should_stop());
}

/// The levels and messages of lines.
#[derive(Default)]
struct Lines(Mutex<Vec<(Level, String)>>);

impl LogSink for Lines {
    fn on_record(&self, record: &LogRecord) {
        self.0.lock().push((record.level, record.message.clone()));
    }
}

/// A pillar at second 100 whose chain has no frontier, and a slot of its own.
fn pillar_with_a_slot(start: i64, end: i64, lost: bool) -> (Arc<PillarManager>, ProducerEvent) {
    let clock = Arc::new(MockClock::from_unix(100));
    let params = Arc::new(ProtocolParams::default().with_clock(clock));
    let chain = TestChain::new(Arc::clone(&params)).chain;
    if lost {
        chain.halt(
            &chain.acquire_insert("an import"),
            &ChainError::Other("half a rollback".into()),
        );
    }
    let mgr = new_pillar_with_params(
        chain,
        Arc::new(StubConsensus::new()),
        Arc::new(GateBroadcaster { ready: true }),
        params,
    );
    mgr.set_coin_base(Some(Arc::new(KeyPair::from_seed([0x77; 32]))));
    let event = ProducerEvent {
        start_time: unix_secs_to_system_time(start),
        end_time: unix_secs_to_system_time(end),
        producer: Address::ZERO,
        name: "ours".into(),
    };
    (mgr, event)
}

/// The highest level that such a slot logs.
async fn level_of_a_slot(start: i64, end: i64, stopped: bool, lost: bool) -> Option<Level> {
    let (mgr, event) = pillar_with_a_slot(start, end, lost);
    let lines = Arc::new(Lines::default());
    let sink = Arc::clone(&lines) as Arc<dyn LogSink>;
    let logger = ChannelLogger::with_sink(Level::DEBUG, Arc::new(RealClock), sink);
    let slot = Task::spawn_blocking(move |task| {
        while stopped && !task.should_stop() {
            std::thread::yield_now();
        }
        with_logger(Arc::clone(&logger), || {
            mgr.worker_for_test().work(&task, &event);
            logger.flush();
        });
    });
    if stopped {
        slot.force_stop();
    }
    slot.wait().await;
    let lines = lines.0.lock();
    lines.iter().map(|line| line.0).max()
}

/// A slot that ran out of time has no momentum, which is a warning. A slot that the node stops in
/// time is nothing special, and a lost chain has its own line. A chain without a frontier is an
/// error.
#[tokio::test]
async fn only_what_is_wrong_with_the_node_is_logged_as_an_error() {
    for (start, end, stopped, lost, level) in [
        (90, 100, false, false, Level::WARN),
        (96, 106, true, false, Level::WARN),
        (98, 108, true, false, Level::INFO),
        (96, 106, false, true, Level::INFO),
        (98, 108, false, false, Level::ERROR),
    ] {
        let got = level_of_a_slot(start, end, stopped, lost).await;
        let what = format!("{start}..{end}, stopped: {stopped}, lost: {lost}");
        assert_eq!(got, Some(level), "{what}");
    }
    // A step can also fail for another reason in a slot whose time is up, or as the chain is lost.
    let (mgr, event) = pillar_with_a_slot(96, 106, false);
    let lost = ChainError::Halted("half a rollback".into());
    for (failure, level) in [
        (PillarError::SequencedBlockMissing, Level::ERROR),
        (PillarError::from(lost), Level::INFO),
    ] {
        let got = mgr.worker_for_test().level_in_slot(&failure, &event);
        assert_eq!(got, level, "{failure}");
    }
}

/// Nothing is made on a halted chain, which is why the slot ends, and not that it isn't synced.
#[tokio::test]
async fn a_halted_chain_has_no_slots() {
    #[derive(Default)]
    struct Records(Mutex<Vec<LogRecord>>);
    impl LogSink for Records {
        fn on_record(&self, record: &LogRecord) {
            self.0.lock().push(record.clone());
        }
    }
    let (mgr, event) = pillar_with_a_slot(96, 106, true);
    let records = Arc::new(Records::default());
    let sink = Arc::clone(&records) as Arc<dyn LogSink>;
    let logger = ChannelLogger::with_sink(Level::DEBUG, Arc::new(RealClock), sink);
    let slot = Task::spawn_blocking(move |task| {
        with_logger(Arc::clone(&logger), || {
            mgr.worker_for_test().work(&task, &event);
            logger.flush();
        });
    });
    slot.wait().await;
    let records = records.0.lock();
    assert_eq!(records.len(), 1, "{records:?}");
    assert_eq!(records[0].message, "do not produce in this slot");
    let reason = &records[0].fields.iter().find(|field| field.0 == "reason");
    let reason = &reason.expect("a reason").1;
    assert!(reason.contains("half a rollback"), "{reason}");
}

// A slot of our pillar passes the gate and runs on the worker. Over an empty chain the slot fails
// to build a momentum (no frontier), finishes, and `stop` joins the scheduler and the worker; a
// later forced `process` declines.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_scheduler_runs_our_slot_and_stop_joins_it() {
    let Scheduled {
        broadcaster, mgr, ..
    } = &Scheduled::new(true, true);

    // Asked once by the manager, and again by the worker under `working`.
    wait_until(Duration::from_secs(10), || broadcaster.gate_calls() == 2).await;

    // A forced slot queues behind the scheduler's slot on `working` and runs the same producer
    // path; `wait` re-raises any panic inside it (e.g. a lock-rank inversion).
    let ours = ProducerEvent {
        start_time: unix_secs_to_system_time(100),
        end_time: unix_secs_to_system_time(110),
        producer: mgr.get_coin_base().expect("a key"),
        name: "ours".into(),
    };
    let forced = mgr
        .process(ours.clone())
        .await
        .expect("a running worker accepts the slot");
    tokio::time::timeout(Duration::from_secs(10), forced.wait())
        .await
        .expect("forced slot must finish");
    assert!(forced.is_finished());
    assert_eq!(
        broadcaster.gate_calls(),
        3,
        "only the worker is asked to run it"
    );

    tokio::time::timeout(Duration::from_secs(10), mgr.stop())
        .await
        .expect("stop must join the scheduler and the producer slot")
        .expect("stop");
    assert!(mgr.process(ours).await.is_none());
}

/// Carry-over: `PillarManager::process_supervised` passes the REAL slot deadline (derived from
/// the event's `end_time` on the protocol clock) and the REAL event-loop cancel token to
/// `supervise_slot`: a slot held running (its worker slot lock is taken) ends at the deadline
/// when nothing cancels it, and ends at once when the event loop is cancelled long before it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_process_supervised_ends_slot_at_deadline_and_on_event_loop_cancel() {
    let clock = Arc::new(MockClock::from_unix(100));
    let params = Arc::new(ProtocolParams::default().with_clock(clock));
    let chain = TestChain::new(Arc::clone(&params));
    let consensus = Arc::new(StubConsensus::new());
    let broadcaster = Arc::new(GateBroadcaster { ready: true });
    let mgr = new_pillar_with_params(
        Arc::clone(&chain.chain),
        Arc::clone(&consensus) as Arc<dyn Consensus>,
        broadcaster,
        params,
    );
    let kp = Arc::new(KeyPair::from_seed([0x66; 32]));
    mgr.set_coin_base(Some(Arc::clone(&kp)));

    // 1. Deadline: end_time = now + 1s -> slot deadline = now + 750ms (250ms end margin).
    {
        let event = ProducerEvent {
            start_time: unix_secs_to_system_time(100),
            end_time: unix_secs_to_system_time(101),
            producer: kp.address,
            name: "ours".into(),
        };
        let slot_lock = mgr.worker_for_test().hold_working();
        let (tx, rx) = tokio::sync::oneshot::channel();
        let m = Arc::clone(&mgr);
        let started = tokio::time::Instant::now();
        let outer = zenon_common::task::Task::spawn_async(move |resolver| async move {
            let end = m.process_supervised(event, &resolver).await;
            let _ = tx.send(end);
        });
        let end = tokio::time::timeout(Duration::from_secs(10), rx)
            .await
            .expect("slot must end at its deadline")
            .unwrap();
        let elapsed = started.elapsed();
        assert_eq!(end, Some(SlotEnd::Deadline));
        assert!(
            elapsed >= Duration::from_millis(700) && elapsed < Duration::from_secs(5),
            "deadline slot ended after {elapsed:?}"
        );
        drop(slot_lock);
        tokio::time::timeout(Duration::from_secs(10), outer.wait())
            .await
            .expect("outer task finished");
    }

    // 2. Event-loop cancel long before a 1h deadline.
    {
        let event = ProducerEvent {
            start_time: unix_secs_to_system_time(100),
            end_time: unix_secs_to_system_time(3_700),
            producer: kp.address,
            name: "ours".into(),
        };
        let slot_lock = mgr.worker_for_test().hold_working();
        let (tx, rx) = tokio::sync::oneshot::channel();
        let m = Arc::clone(&mgr);
        let outer = zenon_common::task::Task::spawn_async(move |resolver| async move {
            let end = m.process_supervised(event, &resolver).await;
            let _ = tx.send(end);
        });
        tokio::time::sleep(Duration::from_millis(50)).await;
        let started = tokio::time::Instant::now();
        outer.force_stop();
        let end = tokio::time::timeout(Duration::from_secs(10), rx)
            .await
            .expect("slot must end when the event loop is cancelled")
            .unwrap();
        assert_eq!(end, Some(SlotEnd::Cancelled));
        assert!(started.elapsed() < Duration::from_secs(5));
        drop(slot_lock);
        tokio::time::timeout(Duration::from_secs(10), outer.wait())
            .await
            .expect("outer task finished");
    }

    // 3. An event that is not ours is not processed at all.
    let foreign = ProducerEvent {
        start_time: unix_secs_to_system_time(100),
        end_time: unix_secs_to_system_time(110),
        producer: Address::ZERO,
        name: "other".into(),
    };
    let (tx, rx) = tokio::sync::oneshot::channel();
    let m = Arc::clone(&mgr);
    let _outer = zenon_common::task::Task::spawn_async(move |resolver| async move {
        let _ = tx.send(m.process_supervised(foreign, &resolver).await);
    });
    assert_eq!(rx.await.unwrap(), None);
    mgr.stop().await.expect("stop");
}
