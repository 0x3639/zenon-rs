//! Taking over a longer branch (`downloader_reorg_stage_test.go`). A fork can only be imported
//! whole: momentums at or below the local head are not longer than the local branch, so they
//! must not be handed over before the ones that make it longer.

use super::*;

/// Every depth a node may give up is adopted in one session, whatever order the momentums
/// arrive in, and nobody is blamed.
#[tokio::test(start_paused = true)]
async fn fork_is_adopted_in_one_session_at_every_depth() {
    for peers in [1, 3, 8] {
        for depth in 1..=MAX_SIDE_CHAIN_ROLLBACK_DEPTH as usize {
            for ahead in [1, 40] {
                let what = format!("{peers} peers, {depth} deep, {ahead} ahead");
                let shared = chain_of(60, 0);
                let ours = grown(&shared, depth, 1);
                let theirs = grown(&shared, depth + ahead, 2);
                let sim = Sim::new(&ours);
                let peers: Vec<Arc<SimPeer>> = (0..peers)
                    .map(|i| {
                        // Small replies at uneven speed leave gaps in the cache.
                        let delay = Duration::from_millis(7 * ((i * 5 + depth) as u64 % 11));
                        let blocks = blocks_of(&theirs, 3 + i % 4);
                        let height = theirs.len() as u64;
                        let id = format!("peer-{i}");
                        SimPeer::slow(&id, height, delay, hashes_of(&theirs), blocks)
                    })
                    .collect();
                for peer in &peers {
                    sim.add(peer);
                }
                let result = sim.sync(&peers[0]).await;
                assert!(result.is_ok(), "{what}: {result:?}");
                sim.expect_height(&theirs);
                for peer in &peers {
                    sim.expect_untouched(&peer.id, &what);
                }
            }
        }
    }
}

/// A fork that leaves the local chain deeper than that is not followed. Its origin is dropped, so
/// it is not asked for the same again.
#[tokio::test(start_paused = true)]
async fn too_deep_a_fork_drops_the_origin() {
    let shared = chain_of(60, 0);
    let depth = MAX_SIDE_CHAIN_ROLLBACK_DEPTH as usize + 1;
    let ours = grown(&shared, depth, 1);
    let theirs = grown(&shared, depth + 40, 2);
    let sim = Sim::new(&ours);
    let origin = SimPeer::serving("origin", &theirs);
    sim.add(&origin);

    let err = sim.sync(&origin).await.expect_err("too deep");
    assert!(err.is_sync_origin_rejected(), "{err}");
    assert_eq!(*sim.dropped.lock(), ["origin"]);
    sim.expect_height(&ours);
    let first = 60 + depth as u64 + 1;
    let back = first - MAX_SIDE_CHAIN_ROLLBACK_DEPTH;
    let asked: Vec<u64> = origin
        .hash_requests()
        .iter()
        .map(|&(from, _)| from)
        .collect();
    assert_eq!(asked[..2], [first, back], "looked back once");
}

/// A fork that is no longer than the local branch, although its origin advertised more, does not
/// wait for ever once nothing more is coming.
#[tokio::test(start_paused = true)]
async fn fork_shorter_than_advertised_is_not_adopted() {
    let shared = chain_of(20, 0);
    let ours = grown(&shared, 5, 1);
    let theirs = grown(&shared, 4, 2);
    let sim = Sim::new(&ours);
    // It has a momentum above the local head, but one that fits nowhere.
    let above = Arc::clone(&chain_of(26, 7)[25]);
    let (above_hash, genuine) = (above.momentum.hash, hashes_of(&theirs));
    let hashes: HashReply = Box::new(move |from, count| {
        if from == 26 {
            Some(vec![above_hash])
        } else {
            genuine(from, count)
        }
    });
    let mut served = theirs.clone();
    served.push(above);
    let origin = SimPeer::new("origin", 26, hashes, blocks_of(&served, usize::MAX));
    sim.add(&origin);

    let err = sim.sync(&origin).await.expect_err("not longer");
    assert!(
        err.is_sync_origin_rejected() || err.is_sync_stalled(),
        "{err}"
    );
    sim.expect_height(&ours);
    assert!(!sim.downloader.synchronising());
}
