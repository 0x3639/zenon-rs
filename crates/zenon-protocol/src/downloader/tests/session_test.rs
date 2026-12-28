//! Whole sessions against scripted peers (`protocol_test.go`, `phase6_regression_test.go`,
//! `downloader_attribution_test.go`, `fetcher_sync_starvation_test.go`,
//! `downloader_local_failure_test.go`, `local_failure_test.go`).

use std::sync::atomic::{AtomicBool, AtomicUsize};

use tokio::time::Instant;
use zenon_vm::verifier::VerifierError;

use super::*;
use crate::downloader::{
    BLOCK_SOFT_TTL, BLOCK_THROTTLE_THRESHOLD, HASH_TTL, MAX_BLOCK_FETCH, MAX_BLOCK_PROCESS,
    MAX_HASH_FETCH, MAX_PEER_MAX_INFLIGHT, STALL_TIMEOUT,
};
use crate::tests::fatal_chain_errors;

/// Runs `intercept` before the import. What it returns replaces the import.
fn import_unless(
    intercept: impl Fn(usize, &SimChain, &BatchAttribution, &[Detailed]) -> Option<ImportOutcome>
        + Send
        + Sync
        + 'static,
) -> SimOptions {
    let calls = AtomicUsize::new(0);
    SimOptions {
        import: Arc::new(move |chain, attribution, batch| {
            let call = calls.fetch_add(1, Ordering::SeqCst);
            intercept(call, chain, attribution, batch)
                .unwrap_or_else(|| import_into(chain, attribution, batch))
        }),
        ..Default::default()
    }
}

fn failed(err: ProtocolError, culprit: Option<Arc<str>>) -> ImportOutcome {
    ImportOutcome {
        imported: false,
        failure: Some(ImportFailure {
            err,
            momentum: Hash::ZERO,
            culprit,
        }),
    }
}

/// The genuine header under a signature its hash does not fix.
fn resigned(dm: &DetailedMomentum) -> Detailed {
    let mut momentum = dm.momentum.clone();
    momentum.signature = vec![0x66; 64];
    Arc::new(DetailedMomentum::new(momentum, dm.account_blocks.clone()))
}

/// The hash of a momentum served by a peer that alters it is no use to a session whose hash
/// list came from another: the peer is out, the origin is kept, and the session goes on.
#[tokio::test(start_paused = true)]
async fn altered_bytes_are_blamed_on_their_deliverer() {
    let chain = chain_of(301, 1);
    let sim = Sim::new(&chain[..1]);
    let origin = SimPeer::serving("origin", &chain);
    let genuine = blocks_of(&chain, usize::MAX);
    let altered: BlockReply = Box::new(move |hashes| {
        Some(
            genuine(hashes)?
                .iter()
                .map(|dm| forged_header(dm))
                .collect(),
        )
    });
    let helper = SimPeer::new("helper", 301, silent_hashes(), altered);
    sim.add(&origin);
    sim.add(&helper);

    sim.sync(&origin).await.expect("session");
    assert!(!helper.block_requests().is_empty(), "helper was not asked");
    assert_eq!(*sim.rejected.lock(), ["helper"]);
    sim.expect_untouched("origin", "altered bytes of the helper");
    sim.expect_height(&chain);
}

/// A signature is not fixed by the hash, so the import finds it out. It still belongs to the
/// helper that served it: the session ends, and the next one with the same origin succeeds.
#[tokio::test(start_paused = true)]
async fn forged_signature_found_at_import_is_blamed_on_the_helper() {
    let chain = chain_of(301, 1);
    let options = import_unless(|_, _, attribution, batch| {
        let at = batch
            .iter()
            .position(|dm| !dm.momentum.signature.is_empty())?;
        let err = ProtocolError::side_chain_rejected(
            batch[at].momentum.identifier(),
            VerifierError::MSignatureInvalid.into(),
        );
        let culprit = attribution.culprit(batch, at, &err).cloned();
        Some(failed(err, culprit))
    });
    let sim = Sim::with(&chain[..1], options);
    let origin = SimPeer::serving("origin", &chain);
    let genuine = blocks_of(&chain, usize::MAX);
    let forged: BlockReply =
        Box::new(move |hashes| Some(genuine(hashes)?.iter().map(|dm| resigned(dm)).collect()));
    let helper = SimPeer::new("helper", 301, silent_hashes(), forged);
    sim.add(&origin);
    sim.add(&helper);

    let err = sim.sync(&origin).await.expect_err("forged signature");
    assert!(err.is_sync_peer_rejected(), "{err}");
    assert!(!err.is_sync_origin_rejected(), "{err}");
    assert_eq!(*sim.dropped.lock(), ["helper"]);
    assert!(sim.downloader.unproductive("helper"));
    sim.expect_untouched("origin", "forged signature of the helper");

    sim.sync(&origin).await.expect("next session");
    sim.expect_untouched("origin", "next session");
    sim.expect_height(&chain);
}

/// Altered momentums pushed by a peer that was not asked, and added to replies, are not cached
/// and nobody is blamed for them.
#[tokio::test(start_paused = true)]
async fn unsolicited_altered_blocks_cannot_poison_a_session() {
    let chain = chain_of(301, 1);
    let sim = Sim::new(&chain[..1]);
    let altered: Arc<Vec<Detailed>> = Arc::new(chain.iter().map(|dm| forged_header(dm)).collect());

    let genuine = blocks_of(&chain, usize::MAX);
    let pushed = AtomicBool::new(false);
    let (downloader, spam, all) = (
        Arc::downgrade(&sim.downloader),
        Arc::clone(&altered),
        chain.clone(),
    );
    let origin_blocks: BlockReply = Box::new(move |hashes| {
        if !pushed.swap(true, Ordering::SeqCst) {
            let downloader = downloader.upgrade().expect("downloader");
            assert_eq!(downloader.deliver_blocks("stranger", &spam).0, 0);
            assert_eq!(downloader.deliver_blocks("stranger", &all).0, 0);
        }
        genuine(hashes)
    });
    let padded = || -> BlockReply {
        let genuine = blocks_of(&chain, usize::MAX);
        let altered = Arc::clone(&altered);
        Box::new(move |hashes| {
            let mut reply = genuine(hashes)?;
            let others = altered
                .iter()
                .filter(|dm| !hashes.contains(&dm.momentum.hash));
            reply.extend(others.cloned());
            Some(reply)
        })
    };
    let origin = SimPeer::new("origin", 301, hashes_of(&chain), origin_blocks);
    let helper = SimPeer::new("helper", 301, silent_hashes(), padded());
    let stranger = SimPeer::new("stranger", 301, silent_hashes(), padded());
    for peer in [&origin, &helper, &stranger] {
        sim.add(peer);
    }

    sim.sync(&origin).await.expect("session");
    sim.expect_height(&chain);
    for id in ["origin", "helper", "stranger"] {
        sim.expect_untouched(id, "unsolicited momentums");
    }
}

/// Every momentum is attributed to a peer that was asked for it, and the work is shared.
#[tokio::test(start_paused = true)]
async fn session_attributes_each_momentum_to_its_deliverer() {
    let chain = chain_of(301, 1);
    type Import = (BatchAttribution, Vec<Hash>);
    let imports = Arc::new(Mutex::with_rank(Vec::<Import>::new(), lock_rank::L7));
    let log = Arc::clone(&imports);
    let options = import_unless(move |_, _, attribution, batch| {
        let hashes = batch.iter().map(|dm| dm.momentum.hash).collect();
        log.lock().push((attribution.clone(), hashes));
        None
    });
    let sim = Sim::with(&chain[..1], options);
    let peers: Vec<Arc<SimPeer>> = ["origin", "h1", "h2"]
        .iter()
        .map(|id| SimPeer::serving(id, &chain))
        .collect();
    for peer in &peers {
        sim.add(peer);
    }

    sim.sync(&peers[0]).await.expect("session");
    sim.expect_height(&chain);

    let mut imported = Vec::new();
    let mut deliverers = std::collections::HashSet::new();
    let imports = imports.lock().clone();
    for (attribution, hashes) in &imports {
        assert_eq!(&*attribution.session, "origin");
        assert_eq!(attribution.deliverers.len(), hashes.len());
        for (deliverer, hash) in attribution.deliverers.iter().zip(hashes) {
            let peer = peers.iter().find(|p| p.id == **deliverer).expect("peer");
            let asked = peer.block_requests().iter().any(|r| r.contains(hash));
            assert!(asked, "{deliverer} was never asked for {hash}");
            deliverers.insert(Arc::clone(deliverer));
            imported.push(*hash);
        }
    }
    let want: Vec<Hash> = chain[1..].iter().map(|dm| dm.momentum.hash).collect();
    assert_eq!(imported, want);
    assert!(deliverers.len() >= 2, "work not shared: {deliverers:?}");
    for peer in &peers {
        sim.expect_untouched(&peer.id, "genuine session");
    }
}

/// A verdict on the list of the origin ends the session and drops the origin, not a helper.
#[tokio::test(start_paused = true)]
async fn verdict_on_the_hash_list_drops_the_origin() {
    let chain = chain_of(301, 1);
    let options = import_unless(|_, _, attribution, batch| {
        let err = ProtocolError::side_chain_rejected(
            batch[0].momentum.identifier(),
            VerifierError::MDataMustBeZero.into(),
        );
        let culprit = attribution.culprit(batch, 0, &err).cloned();
        Some(failed(err, culprit))
    });
    let sim = Sim::with(&chain[..1], options);
    let origin = SimPeer::serving("origin", &chain);
    let helper = SimPeer::serving("helper", &chain);
    sim.add(&origin);
    sim.add(&helper);

    let err = sim.sync(&origin).await.expect_err("invalid header");
    assert!(err.is_sync_origin_rejected(), "{err}");
    assert_eq!(*sim.dropped.lock(), ["origin"]);
    assert!(sim.downloader.unproductive("origin"));
    sim.expect_untouched("helper", "verdict on the hash list");
}

/// A failure of this node says nothing about any peer. The session ends, nobody is dropped or
/// passed over, and the same origin serves the next session.
#[tokio::test(start_paused = true)]
async fn local_import_failure_blames_nobody() {
    type Failure = fn() -> ProtocolError;
    fn tagged(index: usize) -> ProtocolError {
        let err = fatal_chain_errors()[index].clone();
        ProtocolError::side_chain_rejected(Default::default(), err)
    }
    let failures: [(&str, Failure); 5] = [
        ("store", || ProtocolError::msg("store: disk full")),
        ("verifier internal", || {
            VerifierError::Internal("rollback patch unavailable".into()).into()
        }),
        ("wrapped verifier internal", || {
            ProtocolError::wrap(VerifierError::InternalSentinel.into(), "apply momentum")
        }),
        ("unknown spork", || tagged(0)),
        ("uncertain chain", || tagged(1)),
    ];
    for (what, failure) in failures {
        let chain = chain_of(301, 1);
        let options = import_unless(move |call, _, attribution, batch| {
            (call == 0).then(|| {
                let err = failure();
                let culprit = attribution.culprit(batch, 0, &err).cloned();
                failed(err, culprit)
            })
        });
        let sim = Sim::with(&chain[..1], options);
        let origin = SimPeer::serving("origin", &chain);
        let helper = SimPeer::serving("helper", &chain);
        sim.add(&origin);
        sim.add(&helper);

        let err = sim.sync(&origin).await.expect_err(what);
        assert!(
            !err.is_sync_origin_rejected() && !err.is_sync_peer_rejected(),
            "{what}: {err}"
        );
        for id in ["origin", "helper"] {
            sim.expect_untouched(id, what);
        }
        sim.sync(&origin).await.expect(what);
        sim.expect_height(&chain);
    }
}

/// Gossip may bring the momentums of a session first. That is progress, not a fault of the
/// origin, whether the import takes the batch for done or calls it inconclusive. A batch that is
/// inconclusive for any other reason is held against the origin.
#[tokio::test(start_paused = true)]
async fn batch_that_became_canonical_keeps_the_origin() {
    let inconclusive = || ProtocolError::batch_inconclusive(ProtocolError::msg("not longer"));
    let run = |options: SimOptions| async move {
        let chain = chain_of(13, 1);
        let sim = Sim::with(&chain[..1], options);
        let origin = SimPeer::serving("origin", &chain);
        sim.add(&origin);
        // Somebody else, so that a dropped origin would be passed over as well.
        sim.add(&SimPeer::silent("other", 1));
        let result = sim.sync(&origin).await;
        (sim, chain, result)
    };

    let (sim, chain, result) = run(import_unless(|call, chain, _, batch| {
        if call == 0 {
            assert!(chain.import(batch).1);
        }
        None
    }))
    .await;
    result.expect("canonical batch is progress");
    sim.expect_untouched("origin", "canonical batch");
    sim.expect_height(&chain);

    let (sim, chain, result) = run(import_unless(move |_, chain, _, batch| {
        assert!(chain.import(batch).1);
        Some(failed(inconclusive(), None))
    }))
    .await;
    let err = result.expect_err("inconclusive");
    assert!(err.is_batch_inconclusive() && !err.is_sync_origin_rejected());
    sim.expect_untouched("origin", "canonical batch called inconclusive");
    sim.expect_height(&chain);

    let (sim, chain, result) = run(import_unless(move |_, _, _, _| {
        Some(failed(inconclusive(), None))
    }))
    .await;
    let err = result.expect_err("inconclusive");
    assert!(err.is_sync_origin_rejected(), "{err}");
    assert_eq!(*sim.dropped.lock(), ["origin"]);
    assert!(sim.downloader.unproductive("origin"));
    sim.expect_height(&chain[..1]);
}

/// Far more momentums than the cache takes, one of the first missing from a reply: it is asked
/// for again and everything arrives, with no peer asked for more than it may have in flight.
#[tokio::test(start_paused = true)]
async fn missing_momentum_does_not_deadlock_a_full_cache() {
    let chain = chain_of(BLOCK_THROTTLE_THRESHOLD + 353, 1);
    let sim = Sim::new(&chain[..1]);
    let held_back = chain[129].momentum.hash;
    let dropped = Arc::new(AtomicBool::new(false));
    let peers: Vec<Arc<SimPeer>> = ["origin", "h1", "h2"]
        .iter()
        .map(|id| {
            let genuine = blocks_of(&chain, usize::MAX);
            let dropped = Arc::clone(&dropped);
            let blocks: BlockReply = Box::new(move |hashes| {
                let mut reply = genuine(hashes)?;
                if hashes.contains(&held_back) && !dropped.swap(true, Ordering::SeqCst) {
                    reply.retain(|dm| dm.momentum.hash != held_back);
                }
                Some(reply)
            });
            let height = chain.len() as u64;
            let delay = Duration::from_millis(20);
            SimPeer::slow(id, height, delay, hashes_of(&chain), blocks)
        })
        .collect();
    for peer in &peers {
        sim.add(peer);
    }

    let most = Arc::new(AtomicUsize::new(0));
    let watch = {
        let (downloader, most) = (Arc::clone(&sim.downloader), Arc::clone(&most));
        tokio::spawn(async move {
            loop {
                if let Some(session) = &downloader.state.lock().session {
                    for requests in session.window.requests.values() {
                        most.fetch_max(requests.len(), Ordering::SeqCst);
                    }
                }
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
        })
    };
    sim.sync(&peers[0]).await.expect("session");
    watch.abort();
    assert!(dropped.load(Ordering::SeqCst));
    sim.expect_height(&chain);
    let most = most.load(Ordering::SeqCst);
    assert!(
        (1..=MAX_PEER_MAX_INFLIGHT).contains(&most),
        "{most} in flight"
    );
}

/// A reply cut short by the size limit of the peer is fine: the rest is asked for at once, not
/// after a time limit.
#[tokio::test(start_paused = true)]
async fn rest_of_a_partial_reply_is_requested_at_once() {
    let chain = chain_of(301, 1);
    let sim = Sim::new(&chain[..1]);
    let origin = SimPeer::new("origin", 301, hashes_of(&chain), blocks_of(&chain, 32));
    sim.add(&origin);

    let start = Instant::now();
    sim.sync(&origin).await.expect("session");
    assert!(start.elapsed() < BLOCK_SOFT_TTL, "{:?}", start.elapsed());
    sim.expect_height(&chain);
    sim.expect_untouched("origin", "partial replies");
}

/// All a slow peer was asked for is asked of another one as soon as that is worth it, well before
/// [`BLOCK_SOFT_TTL`] when nothing can be imported without it.
#[tokio::test(start_paused = true)]
async fn slow_request_is_hedged_with_another_peer() {
    let chain = chain_of(385, 1);
    let sim = Sim::new(&chain[..1]);
    let origin = SimPeer::serving("origin", &chain);
    let slow = SimPeer::silent("slow", 385);
    sim.add(&origin);
    sim.add(&slow);

    let start = Instant::now();
    sim.sync(&origin).await.expect("session");
    assert!(!slow.block_requests().is_empty(), "slow peer was not asked");
    let took = start.elapsed();
    let soon = Duration::from_millis(400);
    assert!((soon..BLOCK_SOFT_TTL).contains(&took), "{took:?}");
    sim.expect_height(&chain);
}

/// A peer that keeps answering with few momentums is asked for fewer.
#[tokio::test(start_paused = true)]
async fn requests_shrink_to_what_a_peer_sends() {
    let chain = chain_of(97, 1);
    let sim = Sim::new(&chain[..1]);
    let origin = SimPeer::new("origin", 97, hashes_of(&chain), blocks_of(&chain, 8));
    sim.add(&origin);

    sim.sync(&origin).await.expect("session");
    let sizes: Vec<usize> = origin.block_requests().iter().map(Vec::len).collect();
    assert!(sizes.len() >= 4, "{sizes:?}");
    assert!(sizes[3..].iter().any(|&n| n < 32), "{sizes:?}");
}

/// Hashes that are queued already are no reason to drop the origin.
#[tokio::test(start_paused = true)]
async fn duplicate_hashes_keep_the_origin() {
    let chain = chain_of(601, 1);
    let sim_chain = chain.clone();
    let sent_twice = Arc::new(AtomicBool::new(false));
    // The first momentums stay with the importer until the duplicate list was delivered.
    let options = {
        let sent_twice = Arc::clone(&sent_twice);
        import_unless(move |_, _, _, _| {
            while !sent_twice.load(Ordering::SeqCst) {
                std::thread::yield_now();
            }
            None
        })
    };
    let sim = Sim::with(&chain[..1], options);
    let hashes = {
        let genuine = hashes_of(&sim_chain);
        let sent_twice = Arc::clone(&sent_twice);
        let downloader = Arc::downgrade(&sim.downloader);
        let reply: HashReply = Box::new(move |from, count| {
            if from > 2 && !sent_twice.load(Ordering::SeqCst) {
                let again = genuine(2, count)?;
                let downloader = downloader.upgrade().expect("downloader");
                assert_eq!(downloader.deliver_hashes("origin", &again), 0);
                sent_twice.store(true, Ordering::SeqCst);
                return None;
            }
            genuine(from, count)
        });
        reply
    };
    let origin = SimPeer::new("origin", 601, hashes, blocks_of(&chain, usize::MAX));
    sim.add(&origin);

    let result = sim.sync(&origin).await;
    assert!(sent_twice.load(Ordering::SeqCst), "no duplicate list sent");
    // The window it answered with duplicates is lost, so the session can only stall.
    assert!(result.expect_err("window lost").is_sync_stalled());
    sim.expect_untouched("origin", "duplicate hashes");
}

/// Of a hash list that is too long the end counts, since lists are newest first.
#[tokio::test(start_paused = true)]
async fn overlong_hash_list_is_cut_to_its_end() {
    let chain = chain_of(7, 1);
    let sim = Sim::new(&chain[..1]);
    let all: Vec<Hash> = chain[1..].iter().rev().map(|dm| dm.momentum.hash).collect();
    let hashes: HashReply = Box::new(move |_, _| Some(all.clone()));
    let origin = SimPeer::new("origin", 5, hashes, blocks_of(&chain, usize::MAX));
    sim.add(&origin);

    sim.sync(&origin).await.expect("session");
    assert_eq!(origin.hash_requests(), [(2, 4)]);
    sim.expect_height(&chain[..5]);
}

/// An origin that answers for heights above the local head with nothing new, an empty list
/// included, can't serve the chain it advertises. It is dropped, in the middle of a session too.
#[tokio::test(start_paused = true)]
async fn hash_list_without_anything_new_drops_the_origin() {
    let chain = chain_of(901, 1);
    let genesis = chain[0].momentum.hash;
    let replies: [(&str, u64, HashReply); 3] = [
        ("genesis only", 1, Box::new(move |_, _| Some(vec![genesis]))),
        ("empty", 1, Box::new(|_, _| Some(Vec::new()))),
        ("empty later on", 513, {
            let genuine = hashes_of(&chain);
            Box::new(move |from, count| {
                if from == 2 {
                    genuine(from, count)
                } else {
                    Some(Vec::new())
                }
            })
        }),
    ];
    for (what, reaches, hashes) in replies {
        let sim = Sim::new(&chain[..1]);
        let origin = SimPeer::new("origin", 901, hashes, blocks_of(&chain, usize::MAX));
        sim.add(&origin);
        let start = Instant::now();
        let err = sim.sync(&origin).await.expect_err(what);
        assert!(err.is_sync_origin_rejected(), "{what}: {err}");
        assert_eq!(*sim.dropped.lock(), ["origin"], "{what}");
        assert!(sim.downloader.unproductive("origin"), "{what}");
        assert!(start.elapsed() < HASH_TTL, "{what}: {:?}", start.elapsed());
        assert!(sim.chain.height() <= reaches, "{what}");
    }
}

/// Going back for a fork, hashes the node has count as progress once and no more, so an origin
/// can't keep a session alive with them.
#[tokio::test(start_paused = true)]
async fn known_hashes_count_as_progress_once() {
    let local = chain_of(5, 0);
    let sim = Sim::new(&local);
    // A momentum above the head that fits nowhere makes the session look for a fork.
    let elsewhere = chain_of(6, 7);
    let above = Arc::clone(&elsewhere[5]);
    let genesis = local[0].momentum.hash;
    let above_hash = above.momentum.hash;
    let hashes: HashReply =
        Box::new(move |from, _| Some(vec![if from == 6 { above_hash } else { genesis }]));
    let blocks: BlockReply = Box::new(move |_| Some(vec![Arc::clone(&above)]));
    let origin = SimPeer::new("origin", 6, hashes, blocks);
    sim.add(&origin);

    let start = Instant::now();
    let err = sim.sync(&origin).await.expect_err("nothing to import");
    assert!(err.is_sync_stalled(), "{err}");
    assert!(sim.dropped.lock().is_empty(), "{:?}", sim.dropped.lock());
    let took = start.elapsed();
    assert!(took <= STALL_TIMEOUT + HASH_TTL, "{took:?}");
    let asked = origin.hash_requests();
    assert_eq!(asked[..2], [(6, 1), (2, 5)]);
}

/// Hashes alone prove nothing: until the origin delivered the first momentum of its list, no
/// other peer is asked for any of it.
#[tokio::test(start_paused = true)]
async fn invented_hashes_are_asked_of_nobody_else() {
    let chain = chain_of(1, 0);
    let sim = Sim::new(&chain);
    let hashes: HashReply = Box::new(|from, count| {
        let to = from + count as u64;
        Some((from..to).rev().map(|h| fake_hash(0xfa, h)).collect())
    });
    let nothing: BlockReply = Box::new(|_| Some(Vec::new()));
    let origin = SimPeer::new("origin", 301, hashes, nothing);
    let helpers = [SimPeer::silent("h1", 400), SimPeer::silent("h2", 400)];
    sim.add(&origin);
    for helper in &helpers {
        sim.add(helper);
    }

    let start = Instant::now();
    let err = sim.sync(&origin).await.expect_err("nothing delivered");
    assert!(err.is_sync_stalled(), "{err}");
    assert!(start.elapsed() >= STALL_TIMEOUT);
    // An answer of nothing is not asked again at once.
    let asked = origin.block_requests().len();
    let at_most = (STALL_TIMEOUT.as_secs() / BLOCK_SOFT_TTL.as_secs()) as usize + 1;
    assert!((2..=at_most).contains(&asked), "{asked} requests");
    for helper in &helpers {
        assert!(
            helper.block_requests().is_empty(),
            "{} was asked",
            helper.id
        );
    }
}

/// The highest height there is, advertised or carried by a momentum, overflows nothing.
#[tokio::test(start_paused = true)]
async fn extreme_heights_do_not_overflow() {
    let mut chain = chain_of(2, 0);
    let top = Arc::make_mut(&mut chain[1]);
    top.momentum.height = u64::MAX;
    top.momentum.hash = top.momentum.compute_hash();
    let sim = Sim::new(&chain[..1]);
    let listed = chain[1].momentum.hash;
    let hashes: HashReply = Box::new(move |from, _| (from == 2).then(|| vec![listed]));
    let blocks = blocks_of(&chain, usize::MAX);
    let origin = SimPeer::new("origin", u64::MAX, hashes, blocks);
    sim.add(&origin);

    let err = sim.sync(&origin).await.expect_err("nothing more served");
    assert!(err.is_sync_stalled(), "{err}");
    assert_eq!(sim.chain.head(), listed);
    assert!(sim.fatal.lock().is_empty());
}

/// Nor do heights next to it that are asked for.
#[tokio::test(start_paused = true)]
async fn last_height_window_does_not_overflow() {
    let mut sim = Sim::new(&chain_of(1, 0));
    let downloader = Arc::get_mut(&mut sim.downloader).expect("nobody else has it yet");
    downloader.config.height = Arc::new(|| u64::MAX - 10);
    let origin = SimPeer::silent("origin", u64::MAX);
    sim.add(&origin);

    let err = sim.sync(&origin).await.expect_err("nothing served");
    assert!(err.is_sync_stalled(), "{err}");
    assert_eq!(origin.hash_requests(), [(u64::MAX - 9, 9)]);
}

/// The only peer is not passed over after a stall: there is nobody to sync with instead. With
/// others around it is, and neither way is it disconnected.
#[tokio::test(start_paused = true)]
async fn stalled_origin_stays_connected() {
    for others in [false, true] {
        let sim = Sim::new(&chain_of(1, 0));
        let origin = SimPeer::silent("origin", 50);
        sim.add(&origin);
        if others {
            sim.add(&SimPeer::silent("other", 1));
        }
        let start = Instant::now();
        let err = sim.sync(&origin).await.expect_err("no reply");
        assert!(err.is_sync_stalled(), "{err}");
        assert!(start.elapsed() <= STALL_TIMEOUT, "{:?}", start.elapsed());
        assert_eq!(sim.downloader.unproductive("origin"), others);
        assert!(sim.dropped.lock().is_empty());
        assert!(sim.rejected.lock().is_empty());
    }
}

/// An import that takes longer than [`STALL_TIMEOUT`] is not a stall of the origin.
#[tokio::test(start_paused = true)]
async fn slow_import_is_not_a_stall() {
    let chain = chain_of(65, 1);
    let (clock, held) = (crate::clock::SteppedClock::new(), Held::new());
    let importing = Arc::new(AtomicBool::new(false));
    let mut options = {
        let (wait, importing) = (held.waiter(), Arc::clone(&importing));
        import_unless(move |_, _, _, _| {
            importing.store(true, Ordering::SeqCst);
            wait();
            None
        })
    };
    options.now = clock.now_fn();
    let sim = Sim::with(&chain[..1], options);
    let origin = SimPeer::serving("origin", &chain);
    sim.add(&origin);
    sim.add(&SimPeer::serving("other", &chain));

    // Time does not move by itself while an import is running.
    tokio::time::resume();
    let session = {
        let (downloader, origin) = (Arc::clone(&sim.downloader), Arc::clone(&origin));
        tokio::spawn(async move { downloader.synchronise_with(origin).await })
    };
    wait_for("an import", || importing.load(Ordering::SeqCst)).await;
    for _ in 0..11 {
        clock.advance(Duration::from_secs(5));
        tokio::time::sleep(Duration::from_millis(60)).await;
    }
    assert!(!session.is_finished(), "session ended during an import");
    held.release();
    session.await.expect("session task").expect("session");
    sim.expect_height(&chain);
    sim.expect_untouched("origin", "slow import");
}

/// Batches are cut at [`MAX_BLOCK_PROCESS`], and hash windows and block requests at their limits.
#[tokio::test(start_paused = true)]
async fn requests_and_batches_keep_their_limits() {
    let chain = chain_of(1_401, 1);
    let largest = Arc::new(AtomicUsize::new(0));
    let options = {
        let largest = Arc::clone(&largest);
        import_unless(move |_, _, _, batch| {
            largest.fetch_max(batch.len(), Ordering::SeqCst);
            // Give the cache time to fill.
            std::thread::sleep(std::time::Duration::from_millis(5));
            None
        })
    };
    let sim = Sim::with(&chain[..1], options);
    let peers = [
        SimPeer::serving("origin", &chain),
        SimPeer::serving("helper", &chain),
    ];
    for peer in &peers {
        sim.add(peer);
    }
    sim.sync(&peers[0]).await.expect("session");
    sim.expect_height(&chain);
    assert!(largest.load(Ordering::SeqCst) <= MAX_BLOCK_PROCESS);
    let windows = peers[0].hash_requests();
    assert_eq!(
        windows,
        [(2, MAX_HASH_FETCH), (514, MAX_HASH_FETCH), (1_026, 376)]
    );
    assert!(
        peers[1].hash_requests().is_empty(),
        "hashes come from the origin"
    );
    for request in peers.iter().flat_map(|p| p.block_requests()) {
        assert!(request.len() <= MAX_BLOCK_FETCH);
    }
}

/// Losing the origin ends the session once what it listed is imported.
#[tokio::test(start_paused = true)]
async fn session_ends_when_its_origin_leaves() {
    let chain = chain_of(901, 1);
    let sim = Sim::new(&chain[..1]);
    let genuine = hashes_of(&chain);
    let downloader = Arc::downgrade(&sim.downloader);
    let hashes: HashReply = Box::new(move |from, count| {
        if from > 2 {
            downloader.upgrade()?.unregister_peer("origin");
            return None;
        }
        genuine(from, count)
    });
    let origin = SimPeer::new("origin", 901, hashes, blocks_of(&chain, usize::MAX));
    let helper = SimPeer::serving("helper", &chain);
    sim.add(&origin);
    sim.add(&helper);

    let start = Instant::now();
    let err = sim.sync(&origin).await.expect_err("origin left");
    assert!(err.is_sync_stalled(), "{err}");
    assert!(start.elapsed() < HASH_TTL, "{:?}", start.elapsed());
    sim.expect_height(&chain[..513]);
    assert!(!sim.downloader.synchronising());
}

/// Stopping ends a session at once, but not before a running import is done.
#[tokio::test(start_paused = true)]
async fn stop_waits_for_a_running_import() {
    let chain = chain_of(65, 1);
    let (importing, imported) = (
        Arc::new(AtomicBool::new(false)),
        Arc::new(AtomicBool::new(false)),
    );
    let options = {
        let (importing, imported) = (Arc::clone(&importing), Arc::clone(&imported));
        import_unless(move |_, chain, attribution, batch| {
            importing.store(true, Ordering::SeqCst);
            std::thread::sleep(std::time::Duration::from_millis(100));
            let outcome = import_into(chain, attribution, batch);
            imported.store(true, Ordering::SeqCst);
            Some(outcome)
        })
    };
    let sim = Sim::with(&chain[..1], options);
    let origin = SimPeer::new(
        "origin",
        200,
        hashes_of(&chain),
        blocks_of(&chain, usize::MAX),
    );
    sim.add(&origin);
    tokio::time::resume();
    let session = {
        let (downloader, origin) = (Arc::clone(&sim.downloader), Arc::clone(&origin));
        tokio::spawn(async move { downloader.synchronise_with(origin).await })
    };
    wait_for("an import", || importing.load(Ordering::SeqCst)).await;
    sim.downloader.stop();
    let err = session.await.expect("session task").expect_err("stopped");
    assert!(err.is_sync_cancelled(), "{err}");
    assert!(imported.load(Ordering::SeqCst), "import cut off");
    sim.expect_untouched("origin", "stop");
    let err = sim.sync(&origin).await.expect_err("stopped");
    assert!(err.is_sync_cancelled(), "{err}");
}

/// A session whose future is dropped is over: another one can start, and what it had handed to its
/// importer is not imported beside that one.
#[tokio::test(start_paused = true)]
async fn dropped_session_is_over() {
    let chain = chain_of(600, 1);
    let batches_of_first = Arc::new(AtomicUsize::new(0));
    let (release, released) = std::sync::mpsc::channel::<()>();
    let released = Mutex::with_rank(released, lock_rank::L6);
    let options = {
        let batches_of_first = Arc::clone(&batches_of_first);
        import_unless(move |_, _, attribution, _| {
            if &*attribution.session == "first"
                && batches_of_first.fetch_add(1, Ordering::SeqCst) == 0
            {
                released.lock().recv().expect("released");
            }
            None
        })
    };
    let sim = Sim::with(&chain[..1], options);
    let (first, second) = (
        SimPeer::serving("first", &chain),
        SimPeer::serving("second", &chain),
    );
    sim.add(&first);
    tokio::time::resume();
    let session = {
        let (downloader, first) = (Arc::clone(&sim.downloader), Arc::clone(&first));
        tokio::spawn(async move { downloader.synchronise_with(first).await })
    };
    wait_for("a batch behind the running import", || {
        let state = sim.downloader.state.lock();
        let session = state.session.as_ref();
        session.is_some_and(|session| session.window.active_imports >= 2)
            && batches_of_first.load(Ordering::SeqCst) == 1
    })
    .await;

    session.abort();
    assert!(session.await.expect_err("aborted").is_cancelled());
    assert!(!sim.downloader.synchronising());
    release.send(()).unwrap();
    sim.add(&second);
    sim.sync(&second).await.expect("the next session");
    sim.expect_height(&chain);
    assert_eq!(batches_of_first.load(Ordering::SeqCst), 1);
}

/// A panic in the import stops the node.
#[tokio::test(start_paused = true)]
async fn panic_in_an_import_is_fatal() {
    let chain = chain_of(5, 1);
    let sim = Sim::with(&chain[..1], import_unless(|_, _, _, _| panic!("boom")));
    let origin = SimPeer::serving("origin", &chain);
    sim.add(&origin);
    let err = sim.sync(&origin).await.expect_err("panic");
    assert!(err.to_string().contains("panicked"), "{err}");
    assert_eq!(sim.fatal.lock().len(), 1);
    sim.expect_untouched("origin", "panic of this node");
}

/// One session at a time.
#[tokio::test(start_paused = true)]
async fn second_session_is_refused() {
    let sim = Sim::new(&chain_of(1, 0));
    let origin = SimPeer::silent("origin", 50);
    sim.add(&origin);
    let first = {
        let (downloader, origin) = (Arc::clone(&sim.downloader), Arc::clone(&origin));
        tokio::spawn(async move { downloader.synchronise_with(origin).await })
    };
    let downloader = Arc::clone(&sim.downloader);
    wait_for("a session", || downloader.synchronising()).await;
    assert!(sim.sync(&origin).await.expect_err("busy").is_busy());
    sim.downloader.stop();
    let _ = first.await;
}
