//! Port of `protocol/readiness_test.go` (8 tests) and
//! `protocol/readiness_handoff_test.go` (3 tests).

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;

use tokio::sync::Notify;
use tokio::time::{timeout, Duration};
use zenon_common::sync::{lock_rank, Mutex};
use zenon_common::types::Hash;

use crate::clock::SteppedClock;
use crate::downloader::{AbsoluteHashFetcherFn, BlockFetcherFn, RelativeHashFetcherFn};
use crate::interfaces::SyncState;
use crate::protocol::PROTOCOL_VERSIONS;
use crate::readiness::{ImportWork, PRODUCER_STALL_WINDOW};
use crate::sync::FORCE_SYNC_CYCLE;
use crate::tests::{add_peer, new_readiness_manager};

#[derive(Clone, Copy, PartialEq, Eq)]
enum HandoffStage {
    Idle,
    Delivered,
    Taken,
    Importing,
}

struct HandoffDownloader {
    stage: Mutex<HandoffStage>,
    session: bool,
    worker_starts_after_first_read: bool,
    before_first_read: Mutex<Option<Box<dyn FnOnce() + Send>>>,
    worker_finishes_before_processing_read: Mutex<Option<Box<dyn FnOnce() + Send>>>,
    entered: AtomicBool,
    reads: Mutex<Vec<&'static str>>,
}

impl HandoffDownloader {
    fn new(stage: HandoffStage, session: bool) -> Self {
        Self {
            stage: Mutex::with_rank(stage, lock_rank::L7),
            session,
            worker_starts_after_first_read: false,
            before_first_read: Mutex::with_rank(None, lock_rank::L4),
            worker_finishes_before_processing_read: Mutex::with_rank(None, lock_rank::L4),
            entered: AtomicBool::new(false),
            reads: Mutex::with_rank(Vec::new(), lock_rank::L5),
        }
    }

    fn on_enter(&self) {
        if !self.entered.swap(true, Ordering::SeqCst) {
            if let Some(f) = self.before_first_read.lock().take() {
                f();
            }
        }
    }

    fn after_read(&self, name: &'static str) {
        let mut reads = self.reads.lock();
        reads.push(name);
        if self.worker_starts_after_first_read && reads.len() == 1 {
            *self.stage.lock() = HandoffStage::Taken;
        }
    }
}

impl ImportWork for HandoffDownloader {
    fn synchronising(&self) -> bool {
        self.on_enter();
        self.session
    }

    fn stats(&self) -> (usize, usize, usize, Duration) {
        self.on_enter();
        let stage = *self.stage.lock();
        let res = match stage {
            HandoffStage::Delivered => (0, 1, 0, Duration::ZERO),
            HandoffStage::Importing => (0, 0, 1, Duration::ZERO),
            _ => (0, 0, 0, Duration::ZERO),
        };
        self.after_read("Stats");
        res
    }

    fn processing(&self) -> bool {
        self.on_enter();
        if let Some(f) = self.worker_finishes_before_processing_read.lock().take() {
            f();
            *self.stage.lock() = HandoffStage::Idle;
        }
        let stage = *self.stage.lock();
        let active = matches!(stage, HandoffStage::Taken | HandoffStage::Importing);
        self.after_read("Processing");
        active
    }
}

struct ReadinessPath {
    name: &'static str,
    height: u64,
    td: u64,
    elapse: Duration,
}

const READINESS_PATHS: [ReadinessPath; 2] = [
    ReadinessPath {
        name: "caught up",
        height: 10,
        td: 10,
        elapse: Duration::ZERO,
    },
    ReadinessPath {
        name: "past stall window",
        height: 10,
        td: 12,
        elapse: PRODUCER_STALL_WINDOW,
    },
];

// --- readiness_test.go -------------------------------------------------------

/// `TestReadyToProduce_NotEnoughPeersBlocks`.
#[tokio::test]
async fn ready_to_produce_not_enough_peers_blocks() {
    let clock = SteppedClock::new();
    let (pm, _bridge) = new_readiness_manager(2, 10, &clock);
    add_peer(&pm, 1, 10);
    assert!(!pm.ready_to_produce());
    assert_eq!(pm.sync_info().state, SyncState::NotEnoughPeers);
    clock.advance(2 * PRODUCER_STALL_WINDOW);
    assert!(!pm.ready_to_produce());
    assert!(!pm.ready_to_produce_with(&HandoffDownloader::new(HandoffStage::Idle, true)));
    pm.stop().await;
}

/// `TestReadyToProduce_CaughtUpIsReady`.
#[tokio::test]
async fn ready_to_produce_caught_up_is_ready() {
    let clock = SteppedClock::new();
    let (pm, _bridge) = new_readiness_manager(1, 10, &clock);
    add_peer(&pm, 1, 10);
    assert!(pm.ready_to_produce());
    pm.stop().await;
}

/// `TestReadyToProduce_UnverifiedAdvertisementHoldsOnlyForTheWindow`.
#[tokio::test]
async fn ready_to_produce_unverified_advertisement_holds_only_for_window() {
    let clock = SteppedClock::new();
    let (pm, _bridge) = new_readiness_manager(1, 10, &clock);
    add_peer(&pm, 1, 12);

    assert!(!pm.ready_to_produce());
    clock.advance(PRODUCER_STALL_WINDOW - Duration::from_secs(1));
    assert!(!pm.ready_to_produce());
    clock.advance(Duration::from_secs(1));
    assert!(pm.ready_to_produce());
    let info = pm.sync_info();
    assert_eq!(info.state, SyncState::Syncing);
    assert_eq!(info.target_height, 12);
    pm.stop().await;
}

/// `TestReadyToProduce_ReconnectDoesNotRenewTheHold`.
#[tokio::test]
async fn ready_to_produce_reconnect_does_not_renew_hold() {
    let clock = SteppedClock::new();
    let (pm, _bridge) = new_readiness_manager(1, 10, &clock);
    let p = add_peer(&pm, 1, 12);
    clock.advance(PRODUCER_STALL_WINDOW);
    assert!(pm.ready_to_produce());
    pm.peers.unregister(&p.id).unwrap();
    add_peer(&pm, 1, 12);
    add_peer(&pm, 2, 15);
    assert!(pm.ready_to_produce());
    pm.stop().await;
}

/// `TestReadyToProduce_RemovingTheTallerPeerReleases`.
#[tokio::test]
async fn ready_to_produce_removing_taller_peer_releases() {
    let clock = SteppedClock::new();
    let (pm, _bridge) = new_readiness_manager(1, 10, &clock);
    add_peer(&pm, 1, 10);
    let taller = add_peer(&pm, 2, 12);
    assert!(!pm.ready_to_produce());
    pm.peers.unregister(&taller.id).unwrap();
    assert!(pm.ready_to_produce());
    pm.stop().await;
}

/// `TestReadyToProduce_DownloadImportRestartsTheWindow`.
#[tokio::test]
async fn ready_to_produce_download_import_restarts_window() {
    let clock = SteppedClock::new();
    let (pm, bridge) = new_readiness_manager(1, 10, &clock);
    add_peer(&pm, 1, 12);
    clock.advance(PRODUCER_STALL_WINDOW);
    assert!(pm.ready_to_produce());

    // Fetcher-path import does not restart the window.
    let (_, err) = pm.chainman.insert_chain(&[]);
    assert!(err.is_none());
    assert!(pm.ready_to_produce());

    // Download batch that moved nothing does not restart the window.
    let (_, err) = pm.insert_from_download(&[]);
    assert!(err.is_none());
    assert!(pm.ready_to_produce());

    // Download batch that moved the frontier restarts the window.
    bridge.moved.store(true, Ordering::SeqCst);
    let (_, err) = pm.insert_from_download(&[]);
    assert!(err.is_none());
    assert!(!pm.ready_to_produce());
    clock.advance(PRODUCER_STALL_WINDOW);
    assert!(pm.ready_to_produce());

    // Failed import that moved nothing is not progress; one that moved is.
    clock.advance(Duration::from_secs(1));
    bridge.fail_insert.store(true, Ordering::SeqCst);
    bridge.moved.store(false, Ordering::SeqCst);
    assert!(pm.insert_from_download(&[]).1.is_some());
    assert!(pm.ready_to_produce());

    bridge.moved.store(true, Ordering::SeqCst);
    assert!(pm.insert_from_download(&[]).1.is_some());
    assert!(!pm.ready_to_produce());
    pm.stop().await;
}

/// `TestReadyToProduce_RunningSessionHoldsOnlyWhileImporting`.
#[tokio::test]
async fn ready_to_produce_running_session_holds_only_while_importing() {
    let clock = SteppedClock::new();
    let (pm, bridge) = new_readiness_manager(1, 10, &clock);
    let p = add_peer(&pm, 1, 12);
    clock.advance(2 * PRODUCER_STALL_WINDOW);
    assert!(pm.ready_to_produce());

    let entered = Arc::new(Notify::new());
    let entered_flag = Arc::new(AtomicBool::new(false));
    let release = Arc::new(Notify::new());
    let released_flag = Arc::new(AtomicBool::new(false));

    let make_fetch = || {
        let entered = Arc::clone(&entered);
        let entered_flag = Arc::clone(&entered_flag);
        let release = Arc::clone(&release);
        let released_flag = Arc::clone(&released_flag);
        move || {
            let entered = Arc::clone(&entered);
            let entered_flag = Arc::clone(&entered_flag);
            let release = Arc::clone(&release);
            let released_flag = Arc::clone(&released_flag);
            async move {
                entered_flag.store(true, Ordering::SeqCst);
                entered.notify_waiters();
                while !released_flag.load(Ordering::SeqCst) {
                    release.notified().await;
                }
                Ok(())
            }
        }
    };
    let f1 = make_fetch();
    let rel: RelativeHashFetcherFn = Arc::new(move |_| Box::pin(f1()));
    let f2 = make_fetch();
    let abs: AbsoluteHashFetcherFn = Arc::new(move |_, _| Box::pin(f2()));
    let blk: BlockFetcherFn = Arc::new(|_| Box::pin(async { Ok(()) }));

    pm.downloader
        .register_peer(&p.id, PROTOCOL_VERSIONS[0] as i32, p.head(), rel, abs, blk)
        .unwrap();

    let pm_s = Arc::clone(&pm);
    let p_s = Arc::clone(&p);
    let sync_task = tokio::spawn(async move {
        pm_s.downloader
            .synchronise(&p_s.id, p_s.head(), p_s.td())
            .await;
    });

    timeout(Duration::from_secs(5), async {
        while !entered_flag.load(Ordering::SeqCst) {
            entered.notified().await;
        }
    })
    .await
    .expect("session did not start");
    assert!(pm.downloader.synchronising());
    // Window lapsed before session started -> stays ready.
    assert!(pm.ready_to_produce());

    // Session imports a batch -> holds production even when caught up.
    bridge.moved.store(true, Ordering::SeqCst);
    assert!(pm.insert_from_download(&[]).1.is_none());
    assert!(!pm.ready_to_produce());
    bridge.height.store(12, Ordering::SeqCst);
    assert!(!pm.ready_to_produce());
    clock.advance(PRODUCER_STALL_WINDOW - Duration::from_secs(1));
    assert!(!pm.ready_to_produce());
    bridge.height.store(10, Ordering::SeqCst);
    assert!(!pm.ready_to_produce());

    clock.advance(Duration::from_secs(1));
    assert!(pm.downloader.synchronising());
    assert!(pm.ready_to_produce());

    released_flag.store(true, Ordering::SeqCst);
    release.notify_waiters();
    let _ = pm.downloader.deliver_hashes(&p.id, Vec::new(), None).await;
    timeout(Duration::from_secs(15), sync_task)
        .await
        .expect("session did not end")
        .unwrap();

    if pm.peers.is_empty() {
        add_peer(&pm, 1, 12);
    }
    assert!(pm.ready_to_produce());
    pm.stop().await;
}

/// `TestReadyToProduce_SessionsThatImportNothingDoNotHoldPastTheWindow`.
#[tokio::test]
async fn ready_to_produce_sessions_that_import_nothing_do_not_hold_past_window() {
    let clock = SteppedClock::new();
    let (pm, bridge) = new_readiness_manager(1, 10, &clock);
    add_peer(&pm, 1, 1 << 24);

    let session_len = PRODUCER_STALL_WINDOW - Duration::from_secs(5);
    let cycle = session_len + FORCE_SYNC_CYCLE;
    let total = 10 * PRODUCER_STALL_WINDOW;
    let mut elapsed = Duration::ZERO;
    while elapsed < total {
        let phase_secs = elapsed.as_secs() % cycle.as_secs();
        let in_session = phase_secs < session_len.as_secs();
        let stage = if in_session && phase_secs >= session_len.as_secs() / 2 {
            HandoffStage::Delivered
        } else {
            HandoffStage::Idle
        };
        let work = HandoffDownloader::new(stage, in_session);
        let ready = pm.ready_to_produce_with(&work);
        if elapsed < PRODUCER_STALL_WINDOW {
            assert!(!ready, "ready at {elapsed:?} inside window");
        } else {
            assert!(ready, "blocked at {elapsed:?} past window");
        }
        clock.advance(Duration::from_secs(1));
        elapsed += Duration::from_secs(1);
    }

    bridge.moved.store(true, Ordering::SeqCst);
    assert!(pm.insert_from_download(&[]).1.is_none());
    assert!(!pm.ready_to_produce_with(&HandoffDownloader::new(HandoffStage::Idle, true)));
    assert!(!pm.ready_to_produce_with(&HandoffDownloader::new(HandoffStage::Delivered, true)));
    clock.advance(PRODUCER_STALL_WINDOW - Duration::from_secs(1));
    assert!(!pm.ready_to_produce_with(&HandoffDownloader::new(HandoffStage::Idle, true)));
    clock.advance(Duration::from_secs(1));
    assert!(pm.ready_to_produce_with(&HandoffDownloader::new(HandoffStage::Idle, true)));
    pm.stop().await;
}

/// `TestReadyToProduce_AncestorSearchSessionsDoNotHoldPastTheWindow`.
#[tokio::test]
async fn ready_to_produce_ancestor_search_sessions_do_not_hold_past_window() {
    let clock = SteppedClock::new();
    let (pm, _bridge) = new_readiness_manager(1, 1 << 20, &clock);
    let p = add_peer(&pm, 1, 1 << 24);

    let rounds = Arc::new(AtomicUsize::new(0));
    let not_running = Arc::new(AtomicUsize::new(0));
    let ready_cnt = Arc::new(AtomicUsize::new(0));
    let unknown_seq = Arc::new(std::sync::atomic::AtomicU64::new(0));

    let pm_ans = Arc::clone(&pm);
    let pid_ans = p.id.clone();
    let r_c = Arc::clone(&rounds);
    let nr_c = Arc::clone(&not_running);
    let rd_c = Arc::clone(&ready_cnt);
    let unk_c = Arc::clone(&unknown_seq);

    let abs: AbsoluteHashFetcherFn = Arc::new(move |from, count| {
        let pm = Arc::clone(&pm_ans);
        let pid = pid_ans.clone();
        let running = pm.downloader.synchronising();
        let gate = pm.ready_to_produce();
        r_c.fetch_add(1, Ordering::SeqCst);
        if !running {
            nr_c.fetch_add(1, Ordering::SeqCst);
        }
        if gate {
            rd_c.fetch_add(1, Ordering::SeqCst);
        }
        let u = unk_c.fetch_add(1, Ordering::SeqCst) + 1;
        let mut raw = [0u8; 32];
        raw[0] = 0xee;
        raw[24..32].copy_from_slice(&u.to_be_bytes());
        let h = Hash::from_bytes(&raw).unwrap();
        Box::pin(async move {
            let hashes = if from == 1 && count > 1 {
                Vec::new()
            } else {
                vec![h]
            };
            pm.downloader.deliver_hashes(&pid, hashes, None).await
        })
    });
    let rel: RelativeHashFetcherFn = Arc::new(|_| Box::pin(async { Ok(()) }));
    let blk: BlockFetcherFn = Arc::new(|_| Box::pin(async { Ok(()) }));

    pm.downloader
        .register_peer(&p.id, PROTOCOL_VERSIONS[0] as i32, p.head(), rel, abs, blk)
        .unwrap();

    let run_session = || {
        rounds.store(0, Ordering::SeqCst);
        not_running.store(0, Ordering::SeqCst);
        ready_cnt.store(0, Ordering::SeqCst);
        let pm = Arc::clone(&pm);
        let p = Arc::clone(&p);
        let rounds = Arc::clone(&rounds);
        let not_running = Arc::clone(&not_running);
        let ready_cnt = Arc::clone(&ready_cnt);
        async move {
            timeout(
                Duration::from_secs(30),
                pm.downloader.synchronise(&p.id, p.head(), p.td()),
            )
            .await
            .expect("session did not end");
            assert_eq!(not_running.load(Ordering::SeqCst), 0);
            (
                rounds.load(Ordering::SeqCst),
                ready_cnt.load(Ordering::SeqCst),
            )
        }
    };

    // Inside window: held at every round.
    let (r, rd) = run_session().await;
    assert!(r >= 3, "rounds = {r}");
    assert_eq!(rd, 0);
    assert!(pm.peers.peer(&p.id).is_some());

    // Past window: ready in every round.
    clock.advance(PRODUCER_STALL_WINDOW);
    for _ in 0..3 {
        let (r, rd) = run_session().await;
        assert!(r >= 3);
        assert_eq!(rd, r);
    }
    pm.stop().await;
}

// --- readiness_handoff_test.go -----------------------------------------------

/// `TestReadyToProduce_BlocksAtEveryHandoffStage`.
#[tokio::test]
async fn ready_to_produce_blocks_at_every_handoff_stage() {
    for path in &READINESS_PATHS {
        let clock = SteppedClock::new();
        let (pm, _) = new_readiness_manager(1, path.height, &clock);
        add_peer(&pm, 1, path.td);
        clock.advance(path.elapse);
        let inside_window = path.elapse < PRODUCER_STALL_WINDOW;

        assert!(
            pm.ready_to_produce_with(&HandoffDownloader::new(HandoffStage::Idle, false)),
            "{}: idle not ready",
            path.name
        );
        assert_ne!(
            pm.ready_to_produce_with(&HandoffDownloader::new(HandoffStage::Idle, true)),
            inside_window,
            "{}: session",
            path.name
        );
        assert_ne!(
            pm.ready_to_produce_with(&HandoffDownloader::new(HandoffStage::Delivered, false)),
            inside_window,
            "{}: delivered",
            path.name
        );
        for stage in [HandoffStage::Taken, HandoffStage::Importing] {
            for session in [false, true] {
                assert!(
                    !pm.ready_to_produce_with(&HandoffDownloader::new(stage, session)),
                    "{}: ready during taken/importing",
                    path.name
                );
            }
        }
        assert!(
            pm.ready_to_produce(),
            "{}: real idle downloader not ready",
            path.name
        );
        pm.stop().await;
    }
}

/// `TestReadyToProduce_SeesAWorkerStartingBetweenTheReads`.
#[tokio::test]
async fn ready_to_produce_sees_worker_starting_between_reads() {
    for path in &READINESS_PATHS {
        let clock = SteppedClock::new();
        let (pm, _) = new_readiness_manager(1, path.height, &clock);
        add_peer(&pm, 1, path.td);
        clock.advance(path.elapse);

        let mut work = HandoffDownloader::new(HandoffStage::Delivered, false);
        work.worker_starts_after_first_read = true;
        assert!(
            !pm.ready_to_produce_with(&work),
            "{}: ready although worker took batch between reads",
            path.name
        );
        assert_eq!(work.reads.lock().first().copied(), Some("Stats"));
        pm.stop().await;
    }
}

/// `TestReadyToProduce_SeesAnImportThatFinishedDuringTheReads`.
#[tokio::test]
async fn ready_to_produce_sees_import_that_finished_during_reads() {
    for landing in ["before the first read", "between Stats and Processing"] {
        let clock = SteppedClock::new();
        let (pm, bridge) = new_readiness_manager(1, 10, &clock);
        add_peer(&pm, 1, 12);
        clock.advance(PRODUCER_STALL_WINDOW);
        assert!(pm.ready_to_produce_with(&HandoffDownloader::new(HandoffStage::Idle, true)));

        bridge.moved.store(true, Ordering::SeqCst);
        let pm_imp = Arc::clone(&pm);
        let imported: Box<dyn FnOnce() + Send> = Box::new(move || {
            let (_, err) = pm_imp.insert_from_download(&[]);
            assert!(err.is_none());
        });

        let work = if landing == "before the first read" {
            let w = HandoffDownloader::new(HandoffStage::Idle, true);
            *w.before_first_read.lock() = Some(imported);
            w
        } else {
            let w = HandoffDownloader::new(HandoffStage::Taken, true);
            *w.worker_finishes_before_processing_read.lock() = Some(imported);
            w
        };
        assert!(
            !pm.ready_to_produce_with(&work),
            "ready although download import landed {landing}"
        );
        let reads = work.reads.lock().clone();
        assert_eq!(reads, vec!["Stats", "Processing"]);
        pm.stop().await;
    }
}
