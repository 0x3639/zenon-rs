//! `sync_info` and `ready_to_produce` (`readiness_a3_test.go`).

use std::sync::atomic::AtomicBool;

use super::*;
use crate::clock::SteppedClock;
use crate::downloader::{PRODUCER_STALL_WINDOW, UNPRODUCTIVE_PEER_BACKOFF};
use crate::interfaces::SyncState;

const SECOND: Duration = Duration::from_secs(1);

fn sim_at(local: &[Detailed], min_peers: usize, clock: &Arc<SteppedClock>) -> Sim {
    Sim::with(
        local,
        SimOptions {
            min_peers,
            now: clock.now_fn(),
            ..Default::default()
        },
    )
}

/// `(state, current, target)`.
fn info(sim: &Sim) -> (SyncState, u64, u64) {
    let info = sim.downloader.sync_info();
    (info.state, info.current_height, info.target_height)
}

/// One peer advertising a height nobody serves blocks production for
/// [`PRODUCER_STALL_WINDOW`] and no longer, although gossip keeps moving the chain.
#[tokio::test]
async fn lying_peer_does_not_stop_production() {
    let clock = SteppedClock::new();
    let chain = chain_of(181, 0);
    let sim = sim_at(&chain[..1], 1, &clock);
    let honest: Vec<_> = (0..3)
        .map(|i| SimPeer::silent(&format!("honest-{i}"), 1))
        .collect();
    for peer in &honest {
        sim.add(peer);
    }
    sim.add(&SimPeer::silent("lying", 5_000_000));

    let mut ready = 0;
    for slot in 1..=180 {
        clock.advance(10 * SECOND);
        assert!(sim.chain.import(&chain[slot..=slot]).1);
        for peer in &honest {
            peer.height.store(sim.chain.height(), Ordering::SeqCst);
        }
        let height = sim.chain.height();
        assert_eq!(info(&sim), (SyncState::Syncing, height, 5_000_000));
        ready += usize::from(sim.downloader.ready_to_produce());
    }
    // The first five slots fall within the window.
    assert_eq!(ready, 175);
}

/// A peer passed over for a while, as honest ones are after a stall of the link, still shows how
/// far behind the node is.
#[tokio::test]
async fn backed_off_peers_still_count() {
    let clock = SteppedClock::new();
    let sim = sim_at(&chain_of(1, 0), 8, &clock);
    for i in 0..8 {
        let id = format!("peer-{i}");
        sim.add(&SimPeer::silent(&id, 2_000));
        sim.downloader.mark_unproductive(&id);
    }
    assert_eq!(info(&sim), (SyncState::Syncing, 1, 2_000));
    assert!(sim.downloader.select_sync_peer().is_none());
    assert!(!sim.downloader.ready_to_produce());
    clock.advance(PRODUCER_STALL_WINDOW - SECOND);
    assert!(!sim.downloader.ready_to_produce());
    clock.advance(SECOND);
    assert!(sim.downloader.ready_to_produce());
}

/// Reaching the minimum of peers starts the window. More peers do not, an import by a session
/// does.
#[tokio::test(start_paused = true)]
async fn reaching_min_peers_starts_the_window() {
    let clock = SteppedClock::new();
    let chain = chain_of(5, 1);
    let sim = sim_at(&chain[..1], 2, &clock);

    clock.advance(120 * SECOND);
    assert!(!sim.downloader.ready_to_produce(), "no peers");
    sim.add(&SimPeer::silent("silent", 5));
    assert_eq!(info(&sim), (SyncState::NotEnoughPeers, 1, 5));
    assert!(!sim.downloader.ready_to_produce(), "one peer of two");
    let serving = SimPeer::serving("serving", &chain);
    sim.add(&serving);
    assert_eq!(info(&sim).0, SyncState::Syncing);
    assert!(!sim.downloader.ready_to_produce(), "just reached two");

    clock.advance(30 * SECOND);
    sim.add(&SimPeer::silent("third", 999));
    clock.advance(29 * SECOND);
    assert!(!sim.downloader.ready_to_produce(), "59 s after the second");
    clock.advance(SECOND);
    assert!(sim.downloader.ready_to_produce(), "60 s after the second");

    sim.sync(&serving).await.expect("session");
    sim.expect_height(&chain);
    assert!(!sim.downloader.ready_to_produce(), "just imported");
    clock.advance(59 * SECOND);
    assert!(!sim.downloader.ready_to_produce(), "59 s after an import");
    clock.advance(SECOND);
    assert!(sim.downloader.ready_to_produce(), "60 s after an import");
}

/// Losing peers and reaching the minimum again starts the window anew: the node may have missed
/// anything meanwhile.
#[tokio::test]
async fn reconnecting_starts_the_window_again() {
    let clock = SteppedClock::new();
    let sim = sim_at(&chain_of(1, 0), 1, &clock);
    sim.add(&SimPeer::silent("peer", 10));
    clock.advance(PRODUCER_STALL_WINDOW);
    assert!(sim.downloader.ready_to_produce());

    sim.downloader.unregister_peer("peer");
    assert_eq!(info(&sim).0, SyncState::NotEnoughPeers);
    assert!(!sim.downloader.ready_to_produce());
    sim.add(&SimPeer::silent("peer", 10));
    assert!(!sim.downloader.ready_to_produce());
    clock.advance(PRODUCER_STALL_WINDOW);
    assert!(sim.downloader.ready_to_produce());

    // Registering a known peer again does not reach the minimum.
    sim.add(&SimPeer::silent("peer", 10));
    assert!(sim.downloader.ready_to_produce());
}

/// The target is the highest of the own head, the peers that are not in quarantine, and the
/// running session, whose origin may have left. A session means syncing whatever the heights say.
#[tokio::test(start_paused = true)]
async fn sync_info_covers_the_running_session() {
    let clock = SteppedClock::new();
    let local = chain_of(20, 0);
    let sim = sim_at(&local, 0, &clock);
    assert_eq!(info(&sim), (SyncState::SyncDone, 20, 20));
    assert!(sim.downloader.ready_to_produce());

    sim.add(&SimPeer::silent("behind", 10));
    assert_eq!(info(&sim), (SyncState::SyncDone, 20, 20));

    sim.add(&SimPeer::silent("rejected", 900));
    sim.quarantine.add("rejected");
    assert_eq!(info(&sim), (SyncState::SyncDone, 20, 20));

    let origin = SimPeer::silent("origin", 50);
    sim.add(&origin);
    assert_eq!(info(&sim), (SyncState::Syncing, 20, 50));
    let session = {
        let (downloader, origin) = (Arc::clone(&sim.downloader), Arc::clone(&origin));
        tokio::spawn(async move { downloader.synchronise_with(origin).await })
    };
    let downloader = Arc::clone(&sim.downloader);
    wait_for("a session", || downloader.synchronising()).await;
    origin.height.store(15, Ordering::SeqCst);
    assert_eq!(info(&sim), (SyncState::Syncing, 20, 50));

    // Caught up by gossip, the session has not ended yet.
    let more = grown(&local, 40, 0);
    assert!(sim.chain.import(&more[20..]).1);
    assert_eq!(info(&sim), (SyncState::Syncing, 60, 60));
    session
        .await
        .expect("session task")
        .expect("target reached");
    assert_eq!(info(&sim), (SyncState::SyncDone, 60, 60));
}

/// Momentums of a fork that wait for the rest of it are not an import, so they do not hold
/// production back.
#[tokio::test(start_paused = true)]
async fn held_fork_does_not_block_production() {
    let clock = SteppedClock::new();
    let shared = chain_of(1, 0);
    let ours = grown(&shared, 5, 1);
    let theirs = grown(&shared, 19, 2);
    let sim = sim_at(&ours, 1, &clock);
    // The fork up to the height below ours, and the one above, which makes the session look back.
    let withheld = theirs[5].momentum.hash;
    let genuine = blocks_of(&theirs, usize::MAX);
    let blocks: BlockReply = Box::new(move |hashes| {
        let mut reply = genuine(hashes)?;
        reply.retain(|dm| dm.momentum.hash != withheld);
        (!reply.is_empty()).then_some(reply)
    });
    let origin = SimPeer::new("origin", 20, hashes_of(&theirs), blocks);
    sim.add(&origin);
    clock.advance(PRODUCER_STALL_WINDOW);

    let session = {
        let (downloader, origin) = (Arc::clone(&sim.downloader), Arc::clone(&origin));
        tokio::spawn(async move { downloader.synchronise_with(origin).await })
    };
    let downloader = Arc::clone(&sim.downloader);
    let held = theirs[1].momentum.hash;
    wait_for("the start of the fork", || {
        let state = downloader.state.lock();
        let session = state.session.as_ref();
        session.is_some_and(|session| session.window.importing.contains(&held))
    })
    .await;
    tokio::time::sleep(SECOND).await;
    assert!(sim.downloader.synchronising());
    assert!(sim.downloader.ready_to_produce());
    sim.expect_height(&ours);
    sim.downloader.stop();
    let _ = session.await;
}

/// Runs a session on `sim` whose only import waits until it is released.
fn held_import(clock: &Arc<SteppedClock>) -> (SimOptions, Arc<AtomicBool>, Arc<AtomicBool>) {
    let (importing, held) = (
        Arc::new(AtomicBool::new(false)),
        Arc::new(AtomicBool::new(true)),
    );
    let options = SimOptions {
        min_peers: 1,
        now: clock.now_fn(),
        import: {
            let (importing, held) = (Arc::clone(&importing), Arc::clone(&held));
            Arc::new(move |chain, attribution, batch| {
                importing.store(true, Ordering::SeqCst);
                while held.load(Ordering::SeqCst) {
                    std::thread::sleep(std::time::Duration::from_millis(1));
                }
                import_into(chain, attribution, batch)
            })
        },
        ..Default::default()
    };
    (options, importing, held)
}

/// While an import runs nothing is produced, however long it takes. What it imported counts even
/// if the session is stopped before it looks at the result.
#[tokio::test]
async fn running_import_blocks_production() {
    let clock = SteppedClock::new();
    let chain = chain_of(5, 1);
    let (options, importing, held) = held_import(&clock);
    let sim = Sim::with(&chain[..1], options);
    // It advertises more than it serves, so the session goes on.
    let genuine = hashes_of(&chain);
    let hashes: HashReply =
        Box::new(move |from, count| (from == 2).then(|| genuine(from, count))?);
    let origin = SimPeer::new("origin", 1_000, hashes, blocks_of(&chain, usize::MAX));
    sim.add(&origin);
    clock.advance(PRODUCER_STALL_WINDOW + SECOND);
    assert!(sim.downloader.ready_to_produce());

    let session = {
        let (downloader, origin) = (Arc::clone(&sim.downloader), Arc::clone(&origin));
        tokio::spawn(async move { downloader.synchronise_with(origin).await })
    };
    wait_for("an import", || importing.load(Ordering::SeqCst)).await;
    assert!(!sim.downloader.ready_to_produce(), "import running");
    clock.advance(PRODUCER_STALL_WINDOW);
    assert!(!sim.downloader.ready_to_produce(), "import still running");

    sim.downloader.stop();
    held.store(false, Ordering::SeqCst);
    let err = session.await.expect("session task").expect_err("stopped");
    assert!(err.is_sync_cancelled(), "{err}");
    sim.expect_height(&chain);
    assert!(!sim.downloader.ready_to_produce(), "just imported");
    clock.advance(PRODUCER_STALL_WINDOW - SECOND);
    assert!(!sim.downloader.ready_to_produce(), "59 s after the import");
    clock.advance(SECOND);
    assert!(sim.downloader.ready_to_produce(), "60 s after the import");
}

/// An import that brought nothing new ends, and with it the hold on production.
#[tokio::test]
async fn import_of_nothing_new_releases_production() {
    let clock = SteppedClock::new();
    let chain = chain_of(5, 1);
    let (mut options, importing, held) = held_import(&clock);
    let wait = Arc::clone(&options.import);
    options.import = Arc::new(move |chain, attribution, batch| {
        // Gossip was first.
        chain.import(batch);
        wait(chain, attribution, batch)
    });
    let sim = Sim::with(&chain[..1], options);
    let genuine = hashes_of(&chain);
    let hashes: HashReply =
        Box::new(move |from, count| (from == 2).then(|| genuine(from, count))?);
    let origin = SimPeer::new("origin", 1_000, hashes, blocks_of(&chain, usize::MAX));
    sim.add(&origin);
    clock.advance(PRODUCER_STALL_WINDOW);

    let session = {
        let (downloader, origin) = (Arc::clone(&sim.downloader), Arc::clone(&origin));
        tokio::spawn(async move { downloader.synchronise_with(origin).await })
    };
    wait_for("an import", || importing.load(Ordering::SeqCst)).await;
    assert!(!sim.downloader.ready_to_produce(), "import running");
    held.store(false, Ordering::SeqCst);
    let downloader = Arc::clone(&sim.downloader);
    wait_for("the end of the import", || downloader.ready_to_produce()).await;
    assert!(sim.downloader.synchronising(), "session goes on");
    sim.downloader.stop();
    let _ = session.await;
}

/// The highest peer is synced with, equals take turns, and one in quarantine or passed over is
/// left out until its time is up.
#[tokio::test]
async fn sync_peer_is_the_highest_and_equals_take_turns() {
    let clock = SteppedClock::new();
    let sim = sim_at(&chain_of(10, 0), 0, &clock);
    let pick = || {
        let peer = sim.downloader.select_sync_peer();
        peer.map(|peer| peer.id().to_string())
    };
    assert_eq!(pick(), None);
    sim.add(&SimPeer::silent("same", 10));
    assert_eq!(pick(), None, "nobody is ahead");
    for (id, height) in [("a", 20), ("b", 20), ("low", 15), ("forger", 90)] {
        sim.add(&SimPeer::silent(id, height));
    }
    sim.quarantine.add("forger");
    let turns: Vec<_> = (0..4).map(|_| pick().expect("peer")).collect();
    assert_eq!(turns, ["a", "b", "a", "b"]);

    sim.downloader.mark_unproductive("a");
    sim.downloader.mark_unproductive("b");
    assert_eq!(pick().as_deref(), Some("low"));
    clock.advance(UNPRODUCTIVE_PEER_BACKOFF - SECOND);
    assert_eq!(pick().as_deref(), Some("low"));
    clock.advance(SECOND);
    assert_eq!(pick().as_deref(), Some("a"));
}
