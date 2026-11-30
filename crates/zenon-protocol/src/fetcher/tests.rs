//! 1:1 port of Go `protocol/fetcher/fetcher_test.go`.

use std::sync::atomic::{AtomicI32, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

use tokio::sync::mpsc;
use tokio::time::Instant;
use zenon_common::types::{Hash, ZERO_HASH};
use zenon_nom::DetailedMomentum;
use zenon_vm::verifier::VerifierError;

use crate::error::Error;

use super::test_util::{
    announce_all, announce_and_await_fetch, check_accounting, detailed, expect_discarded,
    expect_held, fill_fetching, knows_only, new_accounting_harness, new_idle_fetcher,
    new_test_momentum, siblings, test_blocks, wait_for, wait_for_expiry, wait_for_fetching,
    ImportedSet, TestHarness,
};
use super::{BLOCK_LIMIT, FETCH_TIMEOUT, HASH_LIMIT, MAX_QUEUE_DIST};

#[tokio::test]
async fn insert_verify_block_called() {
    let parent = new_test_momentum(1, ZERO_HASH);
    let block = new_test_momentum(2, parent.hash);

    let flags = Arc::new(Mutex::new((false, false)));
    let f_verify = Arc::clone(&flags);
    let f_insert = Arc::clone(&flags);

    let mut h = TestHarness::new(
        knows_only(parent),
        Arc::new(move |_| {
            f_verify.lock().unwrap().0 = true;
            Ok(())
        }),
        Arc::new(move |_| {
            f_insert.lock().unwrap().1 = true;
            (1, None)
        }),
    );

    h.f.insert("test-peer", detailed(block));

    // Wait for broadcast (indicates successful full flow)
    tokio::time::timeout(Duration::from_secs(3), h.broadcasts.recv())
        .await
        .expect("timed out waiting for broadcast")
        .expect("broadcast channel closed");

    h.stop().await;

    let (verify_called, insert_called) = *flags.lock().unwrap();
    assert!(verify_called, "verifyBlock was not called");
    assert!(insert_called, "insertChain was not called");
}

/// A gossiped momentum that fails the pre-check is discarded: it is not
/// imported and not broadcast, and the peer that delivered it stays connected.
/// The deliverer is usually a relayer, and no pre-check verdict shows that the
/// deliverer rather than the author is at fault. The timestamp verdict also
/// depends on the local clock.
#[tokio::test]
async fn insert_pre_check_failure_discards_and_keeps_deliverer() {
    let verdicts: Vec<(&str, Error)> = vec![
        (
            "timestamp in the future",
            Error::from(VerifierError::MTimestampInTheFuture),
        ),
        (
            "timestamp not increasing",
            Error::from(VerifierError::MTimestampNotIncreasing),
        ),
        (
            "version invalid",
            Error::from(VerifierError::MVersionInvalid),
        ),
        (
            "content layout",
            Error::msg(
                "momentum content size is different than the size of the prefetched account-blocks",
            ),
        ),
        (
            "internal error",
            Error::from(VerifierError::internal("store closed")),
        ),
    ];

    for (name, err) in verdicts {
        let parent = new_test_momentum(1, ZERO_HASH);
        let block = new_test_momentum(2, parent.hash);

        let (verified_tx, mut verified_rx) = mpsc::unbounded_channel();
        let inserted = Arc::new(AtomicI32::new(0));
        let ins_cb = Arc::clone(&inserted);
        let err_cb = err.clone();
        let mut h = TestHarness::new(
            knows_only(parent),
            Arc::new(move |_| {
                let _ = verified_tx.send(());
                Err(err_cb.clone())
            }),
            Arc::new(move |momentums| {
                ins_cb.fetch_add(1, Ordering::SeqCst);
                (momentums.len(), None)
            }),
        );

        h.f.enqueue("relayer", detailed(block))
            .await
            .unwrap_or_else(|e| panic!("[{name}] Enqueue failed: {e}"));
        wait_for(&mut verified_rx, &format!("[{name}] the pre-check")).await;
        expect_discarded(&mut h, &inserted).await;
    }
}

/// The timestamp verdict passes once the local clock has caught up, so the
/// discarded momentum must leave nothing behind that keeps a later delivery
/// out: the same peer delivers it again, and it is checked again, imported
/// and broadcast.
#[tokio::test]
async fn insert_future_timestamp_imports_on_later_delivery() {
    let parent = new_test_momentum(1, ZERO_HASH);
    let block = new_test_momentum(2, parent.hash);
    let block_hash = block.hash;
    let imported = ImportedSet::with_initial([detailed(parent)]);

    let verifies = Arc::new(AtomicI32::new(0));
    let v_cb = Arc::clone(&verifies);
    let imp_get = Arc::clone(&imported);
    let imp_add = Arc::clone(&imported);

    let mut h = TestHarness::new(
        Arc::new(move |hash| imp_get.get(hash)),
        Arc::new(move |_| {
            if v_cb.fetch_add(1, Ordering::SeqCst) == 0 {
                return Err(Error::from(VerifierError::MTimestampInTheFuture));
            }
            Ok(())
        }),
        Arc::new(move |momentums| {
            imp_add.add(momentums);
            (momentums.len(), None)
        }),
    );

    // A delivery made while the first one is still queued is deduplicated, so
    // keep delivering until one gets through.
    let block_detailed = detailed(block);
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        h.f.enqueue("relayer", Arc::clone(&block_detailed))
            .await
            .expect("Enqueue failed");
        tokio::select! {
            Some(got) = h.broadcasts.recv() => {
                assert_eq!(got.momentum.hash, block_hash, "broadcast wrong hash");
                break;
            }
            () = tokio::time::sleep(Duration::from_millis(10)) => {}
            () = tokio::time::sleep_until(deadline) => {
                panic!("the momentum was not imported on a later delivery");
            }
        }
    }

    h.stop().await;
    let n = verifies.load(Ordering::SeqCst);
    assert_eq!(
        n, 2,
        "the pre-check ran {n} times, want 2: once refused, once passed"
    );
    assert!(
        imported.get(block_hash).is_some(),
        "the momentum was broadcast without being imported"
    );
    if let Ok(peer) = h.dropped_peers.try_recv() {
        panic!("peer {peer:?} was dropped for a momentum that became valid");
    }
    let mut extra_bcasts = 0usize;
    while h.broadcasts.try_recv().is_ok() {
        extra_bcasts += 1;
    }
    assert_eq!(
        extra_bcasts, 0,
        "{extra_bcasts} further broadcasts of the same momentum"
    );
}

/// Without the drop, what holds a peer that keeps delivering momentums that
/// fail the pre-check is its queue allowance: at most `BLOCK_LIMIT` of its
/// deliveries are being checked at a time and the rest are refused.
#[tokio::test]
async fn enqueue_pre_check_failures_stay_within_peer_allowance() {
    let parent = new_test_momentum(1, ZERO_HASH);
    let limit = BLOCK_LIMIT as usize;
    let blocks = siblings(&parent, limit + 16);

    let (entered_tx, mut entered_rx) = mpsc::unbounded_channel();
    let release = Arc::new((Mutex::new(false), Condvar::new()));
    let release_cb = Arc::clone(&release);
    let verifies = Arc::new(AtomicI32::new(0));
    let inserted = Arc::new(AtomicI32::new(0));
    let v_cb = Arc::clone(&verifies);
    let i_cb = Arc::clone(&inserted);

    struct ReleaseOnDrop(Arc<(Mutex<bool>, Condvar)>);
    impl Drop for ReleaseOnDrop {
        fn drop(&mut self) {
            *self.0 .0.lock().unwrap() = true;
            self.0 .1.notify_all();
        }
    }
    let _guard = ReleaseOnDrop(Arc::clone(&release));

    let mut h = TestHarness::new(
        knows_only(parent),
        Arc::new(move |_| {
            v_cb.fetch_add(1, Ordering::SeqCst);
            let _ = entered_tx.send(());
            let mut released = release_cb.0.lock().unwrap();
            while !*released {
                released = release_cb.1.wait(released).unwrap();
            }
            Err(Error::from(VerifierError::MVersionInvalid))
        }),
        Arc::new(move |momentums| {
            i_cb.fetch_add(1, Ordering::SeqCst);
            (momentums.len(), None)
        }),
    );

    for block in &blocks {
        h.f.enqueue("flooder", Arc::clone(block))
            .await
            .expect("Enqueue failed");
    }
    for _ in 0..limit {
        wait_for(&mut entered_rx, "a queued delivery to reach the pre-check").await;
    }
    // The loop takes events in order, so once it has answered this request it
    // has started the import of every delivery above that it accepted, and
    // stopping the fetcher joins them all.
    h.f.filter("nobody", Vec::new()).await;

    *release.0.lock().unwrap() = true;
    release.1.notify_all();
    expect_discarded(&mut h, &inserted).await;

    let n = verifies.load(Ordering::SeqCst) as usize;
    assert_eq!(
        n,
        limit,
        "the pre-check ran for {n} of {} deliveries from one peer, want its allowance of {limit}",
        blocks.len()
    );
}

#[tokio::test]
async fn insert_insert_chain_fails_no_broadcast() {
    let parent = new_test_momentum(1, ZERO_HASH);
    let block = new_test_momentum(2, parent.hash);

    let insert_err = Error::msg("VM execution failed");
    let verify_called = Arc::new(Mutex::new(false));
    let v_cb = Arc::clone(&verify_called);

    let mut h = TestHarness::new(
        knows_only(parent),
        Arc::new(move |_| {
            *v_cb.lock().unwrap() = true;
            Ok(())
        }),
        Arc::new(move |_| (0, Some(insert_err.clone()))),
    );

    h.f.insert("test-peer", detailed(block));

    // Stop joins the import task (and any broadcast it might have spawned).
    h.stop().await;

    assert!(
        h.dropped_peers.try_recv().is_err(),
        "peer should not be dropped on insertion failure"
    );
    assert!(
        h.broadcasts.try_recv().is_err(),
        "broadcastBlock should not be called when insertion fails"
    );
    assert!(
        *verify_called.lock().unwrap(),
        "verifyBlock should be called even when insertion fails"
    );
}

#[tokio::test]
async fn insert_success_broadcasts_after_insertion() {
    let parent = new_test_momentum(1, ZERO_HASH);
    let block = new_test_momentum(2, parent.hash);
    let block_hash = block.hash;

    let times: Arc<Mutex<(Option<std::time::Instant>, Option<std::time::Instant>)>> =
        Arc::new(Mutex::new((None, None)));
    let t_verify = Arc::clone(&times);
    let t_insert = Arc::clone(&times);

    let mut h = TestHarness::new(
        knows_only(parent),
        Arc::new(move |_| {
            t_verify.lock().unwrap().0 = Some(std::time::Instant::now());
            Ok(())
        }),
        Arc::new(move |_| {
            t_insert.lock().unwrap().1 = Some(std::time::Instant::now());
            (1, None)
        }),
    );

    h.f.insert("test-peer", detailed(block));

    let received = tokio::time::timeout(Duration::from_secs(3), h.broadcasts.recv())
        .await
        .expect("timed out waiting for broadcast")
        .expect("broadcast channel closed");
    assert_eq!(received.momentum.hash, block_hash, "broadcast wrong block");

    h.stop().await;

    let (verify_time, insert_time) = *times.lock().unwrap();
    let verify_time = verify_time.expect("verifyBlock was not called");
    let insert_time = insert_time.expect("insertChain was not called");
    assert!(
        verify_time <= insert_time,
        "verifyBlock should be called before insertChain"
    );
}

/// An explicitly fetched momentum is attributed to the peer that delivered it,
/// not to the peer that announced its hash: when its import fails, the
/// import-failure hook is given the sender.
#[tokio::test(start_paused = true)]
async fn filter_explicit_fetch_attributes_to_actual_sender() {
    let parent = new_test_momentum(1, ZERO_HASH);
    let block = new_test_momentum(2, parent.hash);
    let block_hash = block.hash;

    let (fetching_tx, mut fetching_rx) = mpsc::unbounded_channel();
    let mut h = TestHarness::hooked(
        knows_only(parent),
        Arc::new(|_| Ok(())),
        Arc::new(|_| (0, Some(Error::msg("invalid momentum: bad signature")))),
        Some(Arc::new(move |hashes: &[Hash]| {
            let _ = fetching_tx.send(hashes.to_vec());
        })),
        None,
    );

    // "announcing-peer" announces the hash; it never delivers it.
    announce_and_await_fetch(&h, &mut fetching_rx, block_hash).await;

    // Resume wall-clock time before the blocking import task runs.
    tokio::time::resume();

    // A different peer delivers the momentum in response.
    let remaining = h.f.filter("sending-peer", vec![detailed(block)]).await;
    assert!(
        remaining.is_empty(),
        "expected explicit fetch to be consumed, got {} remaining",
        remaining.len()
    );

    let peer = tokio::time::timeout(Duration::from_secs(3), h.rejected_peers.recv())
        .await
        .expect("timed out waiting for the import failure to be reported")
        .expect("rejected_peers channel closed");
    assert_eq!(
        peer, "sending-peer",
        "the import failure was attributed to {peer:?}, want \"sending-peer\""
    );

    h.stop().await;
    if let Ok(peer) = h.rejected_peers.try_recv() {
        panic!("the import failure was also attributed to {peer:?}");
    }
    if let Ok(peer) = h.dropped_peers.try_recv() {
        panic!("peer {peer:?} was dropped");
    }
}

/// An explicitly fetched momentum that fails the pre-check is discarded like a
/// gossiped one. Neither the peer that announced the hash nor the peer that
/// answered the fetch is dropped.
#[tokio::test(start_paused = true)]
async fn filter_explicit_fetch_pre_check_failure_keeps_announcer_and_sender() {
    let parent = new_test_momentum(1, ZERO_HASH);
    let block = new_test_momentum(2, parent.hash);
    let block_hash = block.hash;

    let (fetching_tx, mut fetching_rx) = mpsc::unbounded_channel();
    let (verified_tx, mut verified_rx) = mpsc::unbounded_channel();
    let inserted = Arc::new(AtomicI32::new(0));
    let ins_cb = Arc::clone(&inserted);
    let mut h = TestHarness::hooked(
        knows_only(parent),
        Arc::new(move |_| {
            let _ = verified_tx.send(());
            Err(Error::from(VerifierError::MTimestampInTheFuture))
        }),
        Arc::new(move |momentums| {
            ins_cb.fetch_add(1, Ordering::SeqCst);
            (momentums.len(), None)
        }),
        Some(Arc::new(move |hashes: &[Hash]| {
            let _ = fetching_tx.send(hashes.to_vec());
        })),
        None,
    );

    announce_and_await_fetch(&h, &mut fetching_rx, block_hash).await;
    tokio::time::resume();

    let remaining = h.f.filter("sending-peer", vec![detailed(block)]).await;
    assert!(
        remaining.is_empty(),
        "expected explicit fetch to be consumed, got {} remaining",
        remaining.len()
    );
    wait_for(&mut verified_rx, "the pre-check").await;
    expect_discarded(&mut h, &inserted).await;
}

#[tokio::test]
async fn insert_parent_unknown_aborts() {
    let mut prev = [0u8; 32];
    prev[0] = 0xff;
    let block = new_test_momentum(2, Hash(prev));

    let flags = Arc::new(Mutex::new((false, false)));
    let f_verify = Arc::clone(&flags);
    let f_insert = Arc::clone(&flags);

    let mut h = TestHarness::new(
        Arc::new(|_| None),
        Arc::new(move |_| {
            f_verify.lock().unwrap().0 = true;
            Ok(())
        }),
        Arc::new(move |_| {
            f_insert.lock().unwrap().1 = true;
            (1, None)
        }),
    );

    h.f.insert("test-peer", detailed(block));
    h.stop().await;

    assert!(
        h.broadcasts.try_recv().is_err(),
        "broadcastBlock should not be called when parent is unknown"
    );
    assert!(
        h.dropped_peers.try_recv().is_err(),
        "peer should not be dropped when parent is unknown"
    );

    let (verify_called, insert_called) = *flags.lock().unwrap();
    assert!(
        !verify_called,
        "verifyBlock should not be called when parent is unknown"
    );
    assert!(
        !insert_called,
        "insertChain should not be called when parent is unknown"
    );
}

// ---------------------------------------------------------------------------
// Announce accounting tests (Go lines 592-1077)
// ---------------------------------------------------------------------------

/// A hash that is announced, fetched and then found imported at delivery must
/// leave the announcing peer's counter exactly where it started.
#[tokio::test(start_paused = true)]
async fn announces_exact_through_fetch_and_completion() {
    let (h, imported, mut events, blocks) = new_accounting_harness(8);

    announce_all(&h, "announcer", &blocks).await;
    wait_for_fetching(&mut events, blocks.len()).await;

    // Delivery finds every block already imported, which is the completion
    // path that does not go through the import queue.
    imported.add(&blocks);
    let rest = h.f.filter("deliverer", blocks.clone()).await;
    assert!(
        rest.is_empty(),
        "{} explicitly fetched blocks were not consumed",
        rest.len()
    );

    h.stop().await;
    h.f.with_state(|s| {
        assert!(
            s.announced.is_empty() && s.fetching.is_empty(),
            "{} announced and {} fetching entries remain",
            s.announced.len(),
            s.fetching.len()
        );
        assert!(
            !s.announces.contains_key("announcer"),
            "announcer's counter is {:?} after all its hashes completed, want no entry",
            s.announces.get("announcer")
        );
    });
    check_accounting(&h.f);
}

/// A hash whose fetch times out must be forgotten with the same effect on the
/// counter as a completed one.
#[tokio::test(start_paused = true)]
async fn announces_exact_through_fetch_timeout() {
    let (h, _imported, mut events, blocks) = new_accounting_harness(8);

    announce_all(&h, "announcer", &blocks).await;
    wait_for_fetching(&mut events, blocks.len()).await;
    // Nothing else wakes the loop from here on, so the sweep that reports
    // these hashes ran off the expiry timer.
    wait_for_expiry(&mut events, blocks.len()).await;

    h.stop().await;
    h.f.with_state(|s| {
        assert!(
            s.fetching.is_empty(),
            "{} fetching entries survived fetchTimeout",
            s.fetching.len()
        );
        assert!(
            !s.announces.contains_key("announcer"),
            "announcer's counter is {:?} after all its fetches timed out, want no entry",
            s.announces.get("announcer")
        );
    });
    check_accounting(&h.f);
}

/// Hashes in the fetching table are still outstanding work for the peer that
/// announced them, so they count toward `HASH_LIMIT`.
#[tokio::test(start_paused = true)]
async fn announces_fetching_counts_toward_hash_limit() {
    let (h, _imported, mut events, blocks) = new_accounting_harness(HASH_LIMIT + 8);

    announce_all(&h, "announcer", &blocks[..HASH_LIMIT]).await;
    wait_for_fetching(&mut events, HASH_LIMIT).await;
    announce_all(&h, "announcer", &blocks[HASH_LIMIT..]).await;

    h.stop().await;
    h.f.with_state(|s| {
        assert_eq!(
            s.fetching.len(),
            HASH_LIMIT,
            "{} fetching entries, want {HASH_LIMIT}",
            s.fetching.len()
        );
        assert!(
            s.announced.is_empty(),
            "{} announces accepted past HashLimit while {HASH_LIMIT} hashes were fetching",
            s.announced.len()
        );
    });
    check_accounting(&h.f);
}

/// Repeated lifecycles must not widen the set of announces a peer may hold:
/// after a full batch completes, the next batch is still bounded by
/// `HASH_LIMIT`.
#[tokio::test(start_paused = true)]
async fn announces_limit_holds_across_lifecycles() {
    let (h, imported, mut events, blocks) = new_accounting_harness(2 * HASH_LIMIT + 8);

    for round in 0..2 {
        let batch = &blocks[round * HASH_LIMIT..(round + 1) * HASH_LIMIT];
        announce_all(&h, "announcer", batch).await;
        wait_for_fetching(&mut events, HASH_LIMIT).await;
        imported.add(batch);
        h.f.filter("deliverer", batch.to_vec()).await;
    }
    announce_all(&h, "announcer", &blocks[2 * HASH_LIMIT..]).await;
    // Already imported hashes are still announces.
    announce_all(&h, "announcer", &blocks[..HASH_LIMIT]).await;

    h.stop().await;
    // Some of the final announces may already have moved to fetching, or been
    // dropped as known, if a timer fired meanwhile; the bound is on what the
    // peer holds in total, not on the announced table alone.
    h.f.with_state(|s| {
        let got = s.announced.len() + s.fetching.len();
        assert!(
            got <= HASH_LIMIT,
            "{got} announced or fetching entries held after two completed lifecycles, want at most {HASH_LIMIT}"
        );
    });
    check_accounting(&h.f);
}

/// Fetches that time out while the loop is idle must free the peer's allowance
/// before its next announce is judged, not after.
#[tokio::test(start_paused = true)]
async fn announces_expired_fetches_free_allowance_before_next_announce() {
    let (h, _imported, mut events, blocks) = new_accounting_harness(HASH_LIMIT + 8);

    announce_all(&h, "announcer", &blocks[..HASH_LIMIT]).await;
    wait_for_fetching(&mut events, HASH_LIMIT).await;
    // Let every fetch expire with the loop otherwise idle: nothing else wakes
    // it between here and the next announce.
    wait_for_expiry(&mut events, HASH_LIMIT).await;
    announce_all(&h, "announcer", &blocks[HASH_LIMIT..]).await;

    h.stop().await;
    // The new announces may already have moved to fetching if a timer fired
    // meanwhile, so check the exact set the peer holds across both tables.
    expect_held(&h.f, &blocks[HASH_LIMIT..], &blocks[..HASH_LIMIT]);
    check_accounting(&h.f);
}

/// Re-announcing a hash that is already fetching is dropped without charging
/// anyone: not the peer whose fetch it is, and not another peer.
#[tokio::test(start_paused = true)]
async fn announces_reannounce_of_fetching_hash_is_not_charged() {
    let (h, _imported, mut events, blocks) = new_accounting_harness(8);

    announce_all(&h, "announcer", &blocks).await;
    wait_for_fetching(&mut events, blocks.len()).await;
    announce_all(&h, "announcer", &blocks).await;
    announce_all(&h, "other", &blocks).await;

    h.stop().await;
    expect_held(&h.f, &blocks, &[]);
    h.f.with_state(|s| {
        assert!(
            s.announced.is_empty(),
            "{} re-announces of fetching hashes were kept",
            s.announced.len()
        );
        assert_eq!(
            s.announces.get("announcer").copied().unwrap_or(0),
            blocks.len() as i64,
            "announcer charged wrong count for fetching hashes after re-announcing them"
        );
        assert!(
            !s.announces.contains_key("other"),
            "other charged {:?} for re-announcing hashes it never fetches",
            s.announces.get("other")
        );
    });
    check_accounting(&h.f);
}

/// When several peers announce one hash, the fetch is charged to the peer it
/// was requested from and the other announcers are released.
#[tokio::test(start_paused = true)]
async fn announces_only_selected_announcer_is_charged_for_fetch() {
    let (h, _imported, mut events, blocks) = new_accounting_harness(8);

    // Announce each hash from every peer before moving to the next, so the
    // three announces of one hash are resident together long before the
    // announce timer can fire.
    let peers = ["first", "second", "third"];
    for b in &blocks {
        for peer in peers {
            announce_all(&h, peer, std::slice::from_ref(b)).await;
        }
    }
    wait_for_fetching(&mut events, blocks.len()).await;

    h.stop().await;
    expect_held(&h.f, &blocks, &[]);
    h.f.with_state(|s| {
        assert!(
            s.announced.is_empty(),
            "{} announces survived the transition to fetching",
            s.announced.len()
        );
        let total: i64 = s.announces.values().sum();
        assert_eq!(
            total,
            blocks.len() as i64,
            "{total} charged across {} announcers for {} fetches, want one charge per fetch",
            peers.len(),
            blocks.len()
        );
    });
    check_accounting(&h.f);
}

/// A hash that becomes known before its announce timer fires is released at
/// the transition and never charged as a fetch.
#[tokio::test(start_paused = true)]
async fn announces_known_at_transition_is_not_charged() {
    let (h, imported, mut events, blocks) = new_accounting_harness(9);

    let (known, probe) = blocks.split_at(8);
    // Known before they are announced: admission does not consult the chain, so
    // the announces are accepted and the transition finds them.
    imported.add(known);
    announce_all(&h, "announcer", known).await;
    // The probe is announced after the known hashes, so by the time it begins
    // fetching the known hashes have been through the transition.
    announce_all(&h, "probe", probe).await;
    wait_for_fetching(&mut events, probe.len()).await;

    h.stop().await;
    expect_held(&h.f, probe, known);
    check_accounting(&h.f);
    h.f.with_state(|s| {
        assert!(
            !s.announces.contains_key("announcer"),
            "announcer charged {:?} for hashes that were known at the transition",
            s.announces.get("announcer")
        );
    });
}

/// Returns a block too far above the chain head for `enqueue` to accept.
fn far_block() -> Vec<Arc<DetailedMomentum>> {
    vec![detailed(new_test_momentum(
        (MAX_QUEUE_DIST as u64) + 10,
        ZERO_HASH,
    ))]
}

/// Announces `far` on behalf of `"announcer"`, waits for it to begin fetching,
/// and delivers it, which the import queue refuses for distance.
async fn deliver_refused(
    h: &TestHarness,
    events: &mut super::test_util::AccountingEvents,
    far: &[Arc<DetailedMomentum>],
) {
    announce_all(h, "announcer", far).await;
    wait_for_fetching(events, 1).await;
    let rest = h.f.filter("deliverer", far.to_vec()).await;
    assert!(
        rest.is_empty(),
        "the explicitly fetched block was not consumed"
    );
}

/// A delivered block that the import queue refuses leaves its fetching entry
/// in place and still charged to the announcer.
#[tokio::test(start_paused = true)]
async fn announces_rejected_delivery_stays_charged() {
    let (h, _imported, mut events, _) = new_accounting_harness(1);

    let far = far_block();
    deliver_refused(&h, &mut events, &far).await;

    h.stop().await;
    expect_held(&h.f, &far, &[]);
    h.f.with_state(|s| {
        assert_eq!(
            s.fetching.len(),
            1,
            "{} fetching entries after a refused delivery, want the refused fetch",
            s.fetching.len()
        );
        assert_eq!(
            s.announces.get("announcer").copied().unwrap_or(0),
            1,
            "announcer charged wrong count while its refused fetch is still pending"
        );
    });
    check_accounting(&h.f);
}

/// The refused fetch is released by the sweep when it times out.
#[tokio::test(start_paused = true)]
async fn announces_rejected_delivery_released_at_timeout() {
    let (h, _imported, mut events, _) = new_accounting_harness(1);

    let far = far_block();
    deliver_refused(&h, &mut events, &far).await;
    // The sweep reports only entries it removed, so this event shows the
    // refused delivery left the fetch in place until it timed out.
    wait_for_expiry(&mut events, 1).await;

    h.stop().await;
    expect_held(&h.f, &[], &far);
    check_accounting(&h.f);
    h.f.with_state(|s| {
        assert!(
            !s.announces.contains_key("announcer"),
            "announcer still charged {:?} after its refused fetch timed out",
            s.announces.get("announcer")
        );
    });
}

/// A peer at its limit whose fetches have timed out since the last sweep has
/// them released before its next announce is judged. This is the state between
/// the loop's sweep and its select when the timeout passes and a notification
/// wins the select ahead of the expiry timer.
#[tokio::test(start_paused = true)]
async fn release_expired_frees_allowance_of_timed_out_fetches() {
    let blocks = test_blocks(HASH_LIMIT);
    let f = new_idle_fetcher();
    let stale = Instant::now();
    tokio::time::advance(FETCH_TIMEOUT + Duration::from_secs(1)).await;
    fill_fetching(&f, "announcer", &blocks, stale);

    f.with_state(|s| s.release_expired("announcer"));

    expect_held(&f, &[], &blocks);
    check_accounting(&f);
    f.with_state(|s| {
        let count = s.announces.get("announcer").copied().unwrap_or(0);
        assert!(
            count < HASH_LIMIT as i64,
            "announcer still charged {count} after every fetch timed out, next announce would be refused"
        );
    });
}

/// Live fetches are left alone: a peer at its limit stays refused, and a peer
/// under its limit never triggers a sweep.
#[tokio::test(start_paused = true)]
async fn release_expired_leaves_live_fetches_alone() {
    let blocks = test_blocks(HASH_LIMIT);
    let f = new_idle_fetcher();
    let stale = Instant::now();
    tokio::time::advance(FETCH_TIMEOUT + Duration::from_secs(1)).await;
    fill_fetching(&f, "announcer", &blocks, Instant::now());

    f.with_state(|s| s.release_expired("announcer"));

    expect_held(&f, &blocks, &[]);
    check_accounting(&f);
    f.with_state(|s| {
        let count = s.announces.get("announcer").copied().unwrap_or(0);
        assert!(
            count + 1 > HASH_LIMIT as i64,
            "announcer charged {count} with {HASH_LIMIT} live fetches, next announce would be accepted"
        );
    });

    // Under the limit with stale fetches: the sweep is not this peer's
    // problem, and nothing is released on its behalf.
    let other = test_blocks(HASH_LIMIT / 2);
    let g = new_idle_fetcher();
    fill_fetching(&g, "quiet", &other, stale);
    g.with_state(|s| s.release_expired("quiet"));
    expect_held(&g, &other, &[]);
}
