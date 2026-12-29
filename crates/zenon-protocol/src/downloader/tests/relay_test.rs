//! Sessions for a momentum a peer relayed and need not hold. Port of the downloader part of
//! go-zenon-v1 `internal/protocol/gossip_relay_test.go`.

use tokio::time::Instant;

use super::readiness_test::held_import;
use super::*;
use crate::clock::SteppedClock;
use crate::downloader::{
    EARLY_MOMENTUM_BACKOFF, HASH_TTL, RELAY_PENDING_BACKOFF, UNPRODUCTIVE_PEER_BACKOFF,
};
use crate::interfaces::{SyncInfo, SyncState};
use crate::peer::RelayedMomentum;

const SECOND: Duration = Duration::from_secs(1);

/// `peer` passed on `detailed`, and the fetcher did not import it.
fn relayed(peer: &SimPeer, detailed: &Detailed) {
    *peer.relayed.lock() = Some(RelayedMomentum {
        hash: detailed.momentum.hash,
        height: detailed.momentum.height,
        unimported: true,
    });
}

/// A node at height 4 with two peers that hold as much, and the momentum that one of them relayed
/// on top.
fn probe(options: SimOptions, delay: Duration, hashes: HashReply) -> (Sim, Arc<SimPeer>) {
    let chain = chain_of(5, 1);
    let sim = Sim::with(&chain[..4], options);
    let relay = SimPeer::slow("relay", 4, delay, hashes, blocks_of(&chain, usize::MAX));
    relayed(&relay, &chain[4]);
    sim.add(&relay);
    sim.add(&SimPeer::silent("other", 4));
    (sim, relay)
}

fn picked(sim: &Sim) -> Option<String> {
    let peer = sim.downloader.select_sync_peer();
    peer.map(|peer| peer.id().to_string())
}

/// Whether the node was syncing each time that a peer was asked for hashes.
type Asked = Arc<Mutex<Vec<bool>>>;

/// Answers from `chain`, and notes whether `sim` is syncing by then.
fn noting(sim: &Sim, chain: &[Detailed]) -> (HashReply, Asked) {
    let asked = Arc::new(Mutex::with_rank(Vec::new(), lock_rank::L7));
    let (serve, downloader) = (hashes_of(chain), Arc::clone(&sim.downloader));
    let note = Arc::clone(&asked);
    let hashes: HashReply = Box::new(move |from, count| {
        let now = syncing(&downloader);
        note.lock().push(now);
        serve(from, count)
    });
    (hashes, asked)
}

fn syncing(downloader: &Downloader) -> bool {
    let state = downloader.sync_info().state;
    let ready = downloader.ready_to_produce();
    assert_eq!(state == SyncState::Syncing, !ready, "{state:?}");
    !ready
}

/// A relayed momentum is worth a session only once the node is at the height the peer is known to
/// hold and the fetcher did not import it. It never counts as a height the node lags behind
/// (`TestSelectSyncPeerRelayedMomentum`).
#[tokio::test]
async fn a_relayed_momentum_is_worth_a_session_only_at_the_known_head() {
    const LOCAL: u64 = 5;
    // What each peer holds, what it relayed, and whether that was left out.
    type Peers = &'static [(u64, u64, bool)];
    // The peer to sync with and up to what height.
    type Picked = Option<(&'static str, u64)>;
    let cases: [(&str, Peers, Picked, bool); 7] = [
        ("with the fetcher", &[(5, 6, false)], None, false),
        ("not imported", &[(5, 6, true)], Some(("0", 6)), false),
        ("already imported", &[(4, 5, true)], None, false),
        ("not next to the known head", &[(5, 8, true)], None, false),
        (
            "behind the known head",
            &[(7, 8, true)],
            Some(("0", 7)),
            true,
        ),
        (
            "known holder first",
            &[(5, 6, true), (6, 0, false)],
            Some(("1", 6)),
            true,
        ),
        (
            "at the last height",
            &[(u64::MAX, 0, true)],
            Some(("0", u64::MAX)),
            true,
        ),
    ];
    for (name, peers, want, lags) in cases {
        let sim = Sim::new(&chain_of(LOCAL as usize, 0));
        for (i, &(held, height, unimported)) in peers.iter().enumerate() {
            let peer = SimPeer::silent(&i.to_string(), held);
            *peer.relayed.lock() = Some(RelayedMomentum {
                hash: fake_hash(9, height),
                height,
                unimported,
            });
            sim.add(&peer);
        }
        assert_eq!(syncing(&sim.downloader), lags, "{name}");
        let peer = sim.downloader.select_sync_peer();
        let goal = |peer: &Arc<dyn SyncPeer>| {
            let state = sim.downloader.state.lock();
            state.peers[peer.id()]
                .sync_target(LOCAL, sim.downloader.now())
                .goal
        };
        let got = peer.as_ref().map(|peer| (peer.id(), goal(peer)));
        assert_eq!(got, want, "{name}");
    }
}

/// A session for a relayed momentum holds production back once the relay delivered it, not while
/// it is only asked for (`TestNotReadyToProduceWhileImportingRelayedMomentum`).
#[tokio::test]
async fn importing_a_relayed_momentum_holds_production_back() {
    let clock = SteppedClock::new();
    let (options, importing, held) = held_import(&clock);
    let chain = chain_of(5, 1);
    let sim = Sim::with(&chain[..4], options);
    let (hashes, asked) = noting(&sim, &chain);
    let relay = SimPeer::new("relay", 4, hashes, blocks_of(&chain, usize::MAX));
    relayed(&relay, &chain[4]);
    sim.add(&relay);
    assert!(!syncing(&sim.downloader), "for a relayed momentum alone");

    let session = {
        let (downloader, relay) = (Arc::clone(&sim.downloader), Arc::clone(&relay));
        tokio::spawn(async move { downloader.synchronise_with(relay).await })
    };
    wait_for("the import", || importing.load(Ordering::SeqCst)).await;
    assert_eq!(*asked.lock(), [false], "while asking");
    let SyncInfo {
        state,
        target_height,
        ..
    } = sim.downloader.sync_info();
    assert_eq!((state, target_height), (SyncState::Syncing, 5));
    assert!(!sim.downloader.ready_to_produce(), "during the import");
    held.release();
    session.await.expect("session task").expect("session");
    assert!(!syncing(&sim.downloader), "after the import");
}

/// Once the relay delivered the momentum it passed on, the node knows that it is on a losing fork,
/// and stays syncing while it goes back for the rest of the other one
/// (`TestStaysSyncingDuringReorgToRelayedMomentum`).
#[tokio::test(start_paused = true)]
async fn stays_syncing_while_it_goes_back_for_a_fork() {
    let shared = chain_of(2, 0);
    let winner = grown(&shared, 3, 2);
    let sim = Sim::new(&grown(&shared, 2, 1));
    let (hashes, asked) = noting(&sim, &winner);
    let relay = SimPeer::new("relay", 4, hashes, blocks_of(&winner, usize::MAX));
    relayed(&relay, &winner[4]);
    sim.add(&relay);
    sim.sync(&relay).await.expect("session");
    sim.expect_height(&winner);
    sim.expect_untouched("relay", "reorg");
    let asked = asked.lock().clone();
    assert!(asked.len() > 1, "never went back");
    assert!(!asked[0] && asked[1..].iter().all(|s| *s), "{asked:?}");
}

/// An origin that turns out to be a forger ends the session as one, although it said that it does not
/// hold what it relayed before the session looks at either.
#[tokio::test(start_paused = true)]
async fn a_rejected_relay_does_not_end_the_session_quietly() {
    let sim = Sim::new(&chain_of(4, 1));
    let downloader = Arc::clone(&sim.downloader);
    let hashes: HashReply = Box::new(move |_, _| {
        let downloader = Arc::clone(&downloader);
        // Both once the request is out, in one go.
        tokio::spawn(async move {
            downloader.deliver_hashes("relay", &[]);
            let mut state = downloader.state.lock();
            state.session.as_mut().expect("session").origin_rejected = true;
        });
        None
    });
    let relay = SimPeer::new("relay", 4, hashes, silent_blocks());
    relayed(&relay, &chain_of(5, 1)[4]);
    sim.add(&relay);
    let err = sim.sync(&relay).await.expect_err("rejected");
    assert!(err.is_sync_origin_rejected(), "{err}");
}

/// A peer that takes long to say that it does not hold the momentum it relayed is asked again only
/// after ten times that time, so that it can't keep the one session busy
/// (`TestSlowRelayDoesNotOccupySync`).
#[tokio::test(start_paused = true)]
async fn a_slow_relay_is_asked_less_often() {
    let nothing: HashReply = Box::new(|_, _| Some(Vec::new()));
    let (sim, relay) = probe(SimOptions::default(), 4 * SECOND, nothing);
    assert_eq!(picked(&sim).as_deref(), Some("relay"));
    sim.sync(&relay).await.expect("a quiet end");
    sim.expect_untouched("relay", "empty answer");
    tokio::time::sleep(RELAY_PENDING_BACKOFF + 39 * SECOND).await;
    assert_eq!(picked(&sim), None, "asked again too soon");
    tokio::time::sleep(2 * SECOND).await;
    assert_eq!(picked(&sim).as_deref(), Some("relay"));

    // Two empty answers are enough for one momentum, but the next one starts over.
    sim.sync(&relay).await.expect("a quiet end");
    tokio::time::sleep(100 * SECOND).await;
    assert_eq!(picked(&sim), None, "asked a third time");
    relayed(&relay, &chain_of(5, 3)[4]);
    assert_eq!(picked(&sim).as_deref(), Some("relay"));
    sim.sync(&relay).await.expect("a quiet end");
    tokio::time::sleep(100 * SECOND).await;
    assert_eq!(picked(&sim).as_deref(), Some("relay"));
}

/// One that does not answer at all is passed over as soon as the answer is late.
#[tokio::test(start_paused = true)]
async fn a_silent_relay_is_passed_over() {
    let (sim, relay) = probe(SimOptions::default(), Duration::ZERO, silent_hashes());
    let start = Instant::now();
    let err = sim.sync(&relay).await.expect_err("no answer");
    assert!(err.is_sync_stalled(), "{err}");
    assert!(start.elapsed() < HASH_TTL + SECOND, "{:?}", start.elapsed());
    assert!(sim.dropped.lock().is_empty() && sim.rejected.lock().is_empty());
    assert!(sim.downloader.unproductive("relay"));
}

/// The listed momentum may be imported from gossip while the answer is processed
/// (`TestRelayListingMomentumImportedMeanwhileIsKept`).
#[tokio::test(start_paused = true)]
async fn a_relay_may_list_what_was_imported_meanwhile() {
    let chain = chain_of(5, 1);
    let sim = Sim::new(&chain[..4]);
    let hashes: HashReply = {
        let (serve, local) = (hashes_of(&chain), Arc::clone(&sim.chain));
        let last = Arc::clone(&chain[4]);
        Box::new(move |from, count| {
            assert!(local.import(std::slice::from_ref(&last)).1);
            serve(from, count)
        })
    };
    let relay = SimPeer::new("relay", 4, hashes, silent_blocks());
    relayed(&relay, &chain[4]);
    sim.add(&relay);
    sim.sync(&relay).await.expect("session");
    sim.expect_untouched("relay", "imported meanwhile");
}

/// A peer that serves a momentum ahead of the clock is passed over for a while, but that never cuts
/// a longer time short (`TestEarlyMomentumBackoff`).
#[tokio::test(start_paused = true)]
async fn an_early_momentum_passes_its_server_over() {
    for unproductive in [false, true] {
        let options = SimOptions {
            import: Arc::new(|_, _, batch| ImportOutcome {
                imported: false,
                failure: Some(ImportFailure {
                    err: ProtocolError::MomentumEarly,
                    momentum: batch[0].momentum.hash,
                    culprit: None,
                }),
            }),
            ..Default::default()
        };
        let (sim, relay) = probe(options, Duration::ZERO, hashes_of(&chain_of(5, 1)));
        if unproductive {
            sim.downloader.mark_unproductive("relay");
        }
        let err = sim.sync(&relay).await.expect_err("early");
        assert!(err.is_momentum_early(), "{err}");
        assert!(sim.dropped.lock().is_empty() && sim.rejected.lock().is_empty());
        tokio::time::sleep(EARLY_MOMENTUM_BACKOFF - SECOND).await;
        assert!(sim.downloader.unproductive("relay"));
        tokio::time::sleep(SECOND).await;
        assert_eq!(sim.downloader.unproductive("relay"), unproductive);
        tokio::time::sleep(UNPRODUCTIVE_PEER_BACKOFF - EARLY_MOMENTUM_BACKOFF).await;
        assert!(!sim.downloader.unproductive("relay"));
    }
}
