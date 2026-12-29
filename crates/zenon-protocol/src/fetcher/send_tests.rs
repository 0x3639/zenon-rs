//! How requests are written. Port of go-zenon-v1
//! `internal/protocol/fetcher_send_test.go`.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

use tokio::time::sleep;

use super::test_util::{call, eventually, hash, hashes, peer, Env};
use super::{
    FetchState, FETCH_TIMEOUT, IMPORT_BATCH, MAX_ANNOUNCES_PER_PEER, MAX_CONCURRENT_SENDS,
};
use crate::error::ProtocolError;

const MS: Duration = Duration::from_millis(1);

/// Retries to many slow peers are written by a bounded number of tasks.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn retry_sends_are_bounded() {
    let e = Env::new();
    e.f.start();
    const N: usize = 3 * MAX_CONCURRENT_SENDS;
    let a = &*peer(0);
    let hs = hashes(1, N);
    let alts: Vec<String> = (1..=N as u64).map(peer).collect();
    let releases: Vec<_> = alts.iter().map(|p| e.rec.gate(p)).collect();
    e.f.notify(a, &hs);
    for (p, h) in alts.iter().zip(&hs) {
        e.f.notify(p, &[*h]);
    }
    for h in &hs {
        e.await_in_flight(*h).await;
    }

    e.f.unregister_peer(a);
    for _ in 0..MAX_CONCURRENT_SENDS {
        e.rec.entered().await;
    }
    // No further write starts while those are held.
    sleep(Duration::from_millis(50)).await;
    assert_eq!(e.rec.active(), MAX_CONCURRENT_SENDS);
    assert_eq!(e.rec.calls().len(), 1 + MAX_CONCURRENT_SENDS);

    for release in &releases {
        release.send(Ok(())).unwrap();
    }
    for (p, h) in alts.iter().zip(&hs) {
        e.await_in_flight(*h).await;
        e.expect_announcers(*h, p, &[]);
        assert_eq!(e.rec.calls_to(p), [[*h]]);
    }
    assert_eq!(e.rec.max_active(), MAX_CONCURRENT_SENDS);
    assert_eq!(e.rec.calls().len(), 1 + N);
    e.f.stop().await;
}

/// The queue behind a stuck write stays bounded while its hashes keep expiring.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn pending_sends_stay_bounded_behind_a_stuck_write() {
    let e = Env::new();
    e.f.start();
    let p = &*peer(1);
    let _held = e.rec.gate(p);
    e.f.notify(p, &[hash(0)]);
    assert_eq!(e.rec.entered().await, call(p, &[hash(0)]));

    for i in 1..=3 * MAX_ANNOUNCES_PER_PEER as u64 {
        e.clock.advance(FETCH_TIMEOUT);
        e.f.inner.prune_expired();
        e.f.notify(p, &[hash(i)]);
        assert!(e.f.pending_sends(p) <= 2 * MAX_ANNOUNCES_PER_PEER);
    }
    assert_eq!(e.rec.calls().len(), 1);
    e.f.stop().await;
}

/// An environment where `h` was announced by peers 1, 2 and 3, peer 1 timed out
/// and the write to peer 2 is held.
async fn held_retry() -> (
    Env,
    tokio::sync::mpsc::UnboundedSender<Result<(), ProtocolError>>,
) {
    let e = Env::new();
    e.f.start();
    for p in 1..=3 {
        e.f.notify(&peer(p), &[hash(1)]);
    }
    e.await_in_flight(hash(1)).await;
    let release = e.rec.gate(&peer(2));
    e.clock.advance(FETCH_TIMEOUT);
    e.f.inner.prune_expired();
    assert_eq!(e.rec.entered().await, call(&peer(2), &[hash(1)]));
    e.expect_fetch(hash(1), FetchState::Sending, 2);
    (e, release)
}

/// The time to answer starts when the transport accepts the request.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn response_timer_starts_when_the_transport_accepts() {
    let (e, release) = held_retry().await;
    let h = hash(1);
    let (b, c) = (&*peer(2), &*peer(3));

    e.clock.advance(FETCH_TIMEOUT / 2);
    e.f.inner.prune_expired();
    release.send(Ok(())).unwrap();
    e.await_in_flight(h).await;

    e.clock.advance(FETCH_TIMEOUT - MS);
    e.f.inner.prune_expired();
    e.expect_announcers(h, b, &[c]);
    e.expect_fetch(h, FetchState::InFlight, 2);

    e.clock.advance(MS);
    e.f.inner.prune_expired();
    e.await_in_flight(h).await;
    e.expect_announcers(h, c, &[]);
    assert_eq!(e.rec.calls_to(c).len(), 1);
    e.f.stop().await;
}

/// A write that stays stuck does not hold the hash, and its late error leaves the
/// request that replaced it alone.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn stuck_write_moves_on_to_the_next_announcer() {
    let (e, release) = held_retry().await;
    let h = hash(1);
    let (b, c) = (&*peer(2), &*peer(3));

    e.clock.advance(FETCH_TIMEOUT);
    e.f.inner.prune_expired();
    e.await_in_flight(h).await;
    e.expect_announcers(h, c, &[]);
    e.expect_fetch(h, FetchState::InFlight, 3);

    release.send(Err(ProtocolError::msg("peer gone"))).unwrap();
    eventually("the stuck write to return", || e.rec.active() == 0).await;
    e.clock.advance(FETCH_TIMEOUT - MS);
    e.f.inner.prune_expired();
    e.expect_announcers(h, c, &[]);
    e.expect_fetch(h, FetchState::InFlight, 3);
    assert_eq!(e.rec.calls_to(c).len(), 1);
    assert_eq!(e.rec.calls_to(b).len(), 1);
    e.f.stop().await;
}

/// A write error is applied only to the request it was written for: here the hash
/// was dropped and announced again by the same peer meanwhile.
#[tokio::test]
async fn stale_send_error_cannot_cancel_a_fresh_request() {
    let e = Arc::new(Env::new());
    let h = hash(1);
    let (a, b) = (&*peer(1), &*peer(2));
    e.notify(a, &[h]).await;
    e.notify(b, &[h]).await;
    e.rec.expect(&[call(a, &[h])]);
    let release = e.rec.gate(b);

    let stuck = tokio::spawn({
        let e = Arc::clone(&e);
        async move { e.unregister(&peer(1)).await }
    });
    assert_eq!(e.rec.entered().await, call(b, &[h]));
    e.expect_fetch(h, FetchState::Sending, 2);

    // The stuck write outlives its timeout and h is dropped, then announced
    // again: a new entry, queued behind the stuck write to the same peer.
    e.clock.advance(FETCH_TIMEOUT);
    e.expire().await;
    assert!(!e.tracked(&h));
    assert_eq!(e.notify(b, &[h]).await, 1);
    e.expect_fetch(h, FetchState::Queued, 1);

    release.send(Err(ProtocolError::msg("peer gone"))).unwrap();
    assert_eq!(e.rec.entered().await, call(b, &[h]));
    release.send(Ok(())).unwrap();
    stuck.await.unwrap();

    e.rec.expect(&[call(b, &[h]), call(b, &[h])]);
    e.expect_announcers(h, b, &[]);
    e.expect_fetch(h, FetchState::InFlight, 1);
    e.expect_announces(1, &[(b, 1)]);
}

/// Peers disconnecting while the fetcher stops never cause a request after
/// `stop` returned.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn stop_races_unregister_peer() {
    for round in 0..40 {
        let e = Env::new();
        e.f.start();
        let hs = hashes(1, 24);
        for p in 1..=4 {
            e.f.notify(&peer(p), &hs);
        }
        for h in &hs {
            e.await_in_flight(*h).await;
        }

        let drops: Vec<_> = (1..=3)
            .map(|p| {
                let f = Arc::clone(&e.f);
                tokio::spawn(async move { f.unregister_peer(&peer(p)) })
            })
            .collect();
        e.f.stop().await;
        let written = e.rec.calls().len();
        for d in drops {
            d.await.unwrap();
        }

        e.f.unregister_peer(&peer(4));
        assert_eq!(e.f.notify(&peer(5), &[hash(99)]), 0);
        e.clock.advance(FETCH_TIMEOUT);
        e.f.inner.prune_expired();
        e.f.inner.drain_sends().await;
        assert_eq!(e.rec.calls().len(), written, "round {round}");
        e.expect_announces(0, &[]);
    }
}

/// A long import queue holds up a failover by one import batch at most.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn announces_expire_between_import_batches() {
    /// Imports that may complete, and imports started.
    #[derive(Default)]
    struct Gate {
        permits: Mutex<usize>,
        opened: Condvar,
        started: AtomicUsize,
    }
    let gate = Arc::new(Gate::default());
    let e = Env::with_import({
        let gate = Arc::clone(&gate);
        Arc::new(move |_, _| {
            gate.started.fetch_add(1, Ordering::SeqCst);
            let mut permits = gate.permits.lock().unwrap();
            while *permits == 0 {
                permits = gate.opened.wait(permits).unwrap();
            }
            *permits -= 1;
            Ok(())
        })
    });
    let release = |n: usize| {
        *gate.permits.lock().unwrap() += n;
        gate.opened.notify_all();
    };

    let h = hash(0);
    let (a, b) = (&*peer(1), &*peer(2));
    e.notify(a, &[h]).await;
    e.notify(b, &[h]).await;
    e.rec.expect(&[call(a, &[h])]);
    let (_, dms) = e.chain(3 * IMPORT_BATCH, 1_000, 0);
    for dm in dms {
        e.f.enqueue_requested(&peer(3), dm).unwrap();
    }
    e.clock.advance(FETCH_TIMEOUT);

    e.f.start();
    eventually("the first import", || {
        gate.started.load(Ordering::SeqCst) == 1
    })
    .await;
    // Let the loop's ticker come due while the first import is held.
    sleep(super::EXPIRY_INTERVAL + Duration::from_millis(100)).await;
    assert!(e.rec.calls_to(b).is_empty());

    release(IMPORT_BATCH);
    eventually("the alternate to be asked", || {
        !e.rec.calls_to(b).is_empty()
    })
    .await;
    assert!(
        e.f.queued_len() > 0,
        "asked only once the queue had drained"
    );
    e.await_in_flight(h).await;
    e.expect_announcers(h, b, &[]);

    release(usize::from(u16::MAX));
    e.f.stop().await;
}
