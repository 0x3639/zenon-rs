//! Admission and import of momentums. Port of go-zenon-v1
//! `internal/protocol/protocol_test.go` `TestFetcherAdmissionCapsAndNotify` plus
//! the import outcomes.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use super::test_util::{call, eventually, hash, hashes, momentum, peer, Env};
use super::{Refusal, QUEUE_CAP};
use crate::error::ProtocolError;

#[tokio::test]
async fn admission_while_syncing_and_child_cap() {
    let e = Env::new();
    e.set_synced(false);
    let p = &*peer(1);

    let far = momentum(12, hash(11), hash(12));
    assert_eq!(e.f.enqueue(p, far), Err(Refusal::NotSynced));
    // The parent matches, the height does not.
    let skewed = momentum(12, e.head, hash(13));
    assert_eq!(e.f.enqueue(p, skewed), Err(Refusal::NotSynced));

    e.f.enqueue(p, e.child(hash(1))).unwrap();
    assert_eq!(
        e.f.enqueue(p, e.child(hash(1))),
        Err(Refusal::AlreadyQueued)
    );
    assert_eq!(e.f.enqueue(p, e.child(hash(2))), Err(Refusal::ChildCap));
    // The cap is per peer.
    e.f.enqueue(&peer(2), e.child(hash(2))).unwrap();

    let announced = [hash(901), hash(902)];
    assert_eq!(e.notify(p, &announced).await, 2);
    e.rec.expect(&[call(p, &announced)]);
}

#[tokio::test]
async fn canonical_momentum_is_not_queued() {
    let e = Env::new();
    let h = hash(1);
    e.notify(&peer(1), &[h]).await;
    e.mark_known(h);
    assert_eq!(e.f.enqueue(&peer(1), e.child(h)), Err(Refusal::Canonical));
    e.expect_announces(0, &[]);
}

#[tokio::test]
async fn queue_is_bounded() {
    let e = Env::new();
    for (i, h) in (0..).zip(hashes(10_000, QUEUE_CAP)) {
        e.f.enqueue_requested(&peer(i % 7), momentum(20, hash(i), h))
            .unwrap();
    }
    let extra = momentum(20, hash(5_000), hash(5_001));
    assert_eq!(e.f.enqueue(&peer(1), extra), Err(Refusal::QueueFull));
    assert_eq!(e.f.queued_len(), QUEUE_CAP);
}

/// A failed import is reported as the failure of a peer that was asked for the momentum, or as
/// that of a relay, and is not announced. The momentum may be delivered again.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn import_outcome_is_reported() {
    let healthy = Arc::new(AtomicBool::new(false));
    let e = Env::with_import({
        let healthy = Arc::clone(&healthy);
        Arc::new(move |_, _| {
            if healthy.load(Ordering::SeqCst) {
                Ok(())
            } else {
                Err(ProtocolError::msg("rejected on consensus"))
            }
        })
    });
    e.f.start();
    let h = hash(1);
    e.f.enqueue_requested("deliverer", e.child(h)).unwrap();
    eventually("the failure", || !e.failures.lock().unwrap().is_empty()).await;
    let failures = e.failures.lock().unwrap().clone();
    assert_eq!(failures.len(), 1);
    assert_eq!(failures[0].0, "deliverer");
    assert!(failures[0].1.contains("rejected on consensus"));

    eventually("the momentum to be admitted again", || {
        e.f.enqueue("relay", e.child(h)).is_ok()
    })
    .await;
    let relayed = [("relay".to_owned(), h)];
    eventually("the failure", || {
        *e.relay_failures.lock().unwrap() == relayed
    })
    .await;
    assert!(e.imported.lock().unwrap().is_empty());

    healthy.store(true, Ordering::SeqCst);
    eventually("the momentum to be admitted again", || {
        e.f.enqueue("other", e.child(h)).is_ok()
    })
    .await;
    eventually("the import", || *e.imported.lock().unwrap() == [h]).await;
    assert_eq!(e.failures.lock().unwrap().len(), 1);
    assert_eq!(*e.relay_failures.lock().unwrap(), relayed);
    e.f.stop().await;
}

/// A momentum stays known while its import runs, so it is not queued twice.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn momentum_being_imported_is_not_queued_again() {
    let (release, released) = std::sync::mpsc::channel::<()>();
    let released = std::sync::Mutex::new(released);
    let started = Arc::new(AtomicBool::new(false));
    let e = Env::with_import({
        let started = Arc::clone(&started);
        Arc::new(move |_, _| {
            started.store(true, Ordering::SeqCst);
            let _ = released.lock().unwrap().recv();
            Ok(())
        })
    });
    e.f.start();
    let h = hash(1);
    e.f.enqueue_requested(&peer(1), e.child(h)).unwrap();
    eventually("the import", || started.load(Ordering::SeqCst)).await;
    assert_eq!(e.f.queued_len(), 0);
    assert_eq!(
        e.f.enqueue(&peer(2), e.child(h)),
        Err(Refusal::AlreadyQueued)
    );
    assert_eq!(e.f.notify(&peer(2), &[h]), 0);
    release.send(()).unwrap();
    e.f.stop().await;
}
