use std::sync::atomic::{AtomicI32, Ordering};
use std::sync::Arc;

use parking_lot::Mutex;
use tokio::sync::oneshot;
use tokio::time::{Duration, Instant};
use tokio_util::sync::CancellationToken;
use zenon_common::types::Hash;
use zenon_nom::{DetailedMomentum, Momentum};

use super::{noop_abs, noop_blocks, noop_rel};
use crate::downloader::peer::Peer;
use crate::downloader::{Block, Downloader, ImportDeferredError, Session};
use crate::error::Error;

/// Port of `TestImportDeferred_PreservesPeerAndRetriesAfterExpiry`.
#[tokio::test(start_paused = true)]
async fn import_deferred_preserves_peer_and_retries_after_expiry() {
    const PEER_ID: &str = "honest-peer";
    let m = Momentum {
        version: 1,
        chain_identifier: 1,
        height: 2,
        hash: Hash::new(b"deferred-momentum"),
        ..Default::default()
    };
    let detailed = Arc::new(DetailedMomentum {
        momentum: m.clone(),
        ..Default::default()
    });

    let attempts = Arc::new(AtomicI32::new(0));
    let dropped = Arc::new(AtomicI32::new(0));
    let rejected = Arc::new(AtomicI32::new(0));
    let retry_at = Instant::now() + Duration::from_millis(40);
    let (entered_tx, entered_rx) = oneshot::channel::<()>();
    let entered_tx = Arc::new(Mutex::new(Some(entered_tx)));
    let retried_early = Arc::new(AtomicI32::new(0));

    let attempts_c = Arc::clone(&attempts);
    let entered_c = Arc::clone(&entered_tx);
    let retried_early_c = Arc::clone(&retried_early);
    let dropped_c = Arc::clone(&dropped);
    let rejected_c = Arc::clone(&rejected);

    let d = Downloader::new(
        Arc::new(|_| false),
        Arc::new(|_| None),
        Arc::new(|| Momentum {
            height: 1,
            ..Default::default()
        }),
        Arc::new(move |_| {
            let n = attempts_c.fetch_add(1, Ordering::SeqCst) + 1;
            if n == 1 {
                if let Some(tx) = entered_c.lock().take() {
                    let _ = tx.send(());
                }
                return (
                    0,
                    Some(Error::new(ImportDeferredError {
                        retry_after: retry_at,
                        cause: Some(Error::msg("cooldown active")),
                    })),
                );
            }
            if Instant::now() < retry_at {
                retried_early_c.store(1, Ordering::SeqCst);
            }
            (0, None)
        }),
        Arc::new(move |_| {
            dropped_c.fetch_add(1, Ordering::SeqCst);
        }),
        Some(Arc::new(move |_, _| {
            rejected_c.fetch_add(1, Ordering::SeqCst);
        })),
    );
    d.inner.cancel_lock.write().cancel = Some(CancellationToken::new());

    // Directly verify drop_for_import_failure does not penalize the peer.
    d.inner.drop_for_import_failure(
        &Block {
            raw_block: Arc::clone(&detailed),
            origin_peer: PEER_ID.to_string(),
            session: None,
        },
        &Error::new(ImportDeferredError {
            retry_after: retry_at,
            cause: None,
        }),
    );
    assert_eq!(dropped.load(Ordering::SeqCst), 0);
    assert_eq!(rejected.load(Ordering::SeqCst), 0);

    // Queue one block and end the session normally while process() is waiting
    // on RetryAfter: end_session() must NOT drop the deferred batch.
    let s = Session::new(PEER_ID, Hash::new(b"head-1"));
    d.inner.queue.prepare(2);
    d.inner.queue.set_session(Some(s));
    d.inner.queue.insert(&[m.hash], true);
    let peer = Arc::new(Peer::new(
        PEER_ID,
        1,
        Hash::ZERO,
        noop_rel(),
        noop_abs(),
        noop_blocks(),
    ));
    assert!(
        d.inner.queue.reserve(&peer, 1).is_some(),
        "failed to reserve scheduled momentum"
    );
    d.inner
        .queue
        .deliver(PEER_ID, vec![Arc::clone(&detailed)])
        .expect("queue.deliver failed");

    let (done_tx, done_rx) = oneshot::channel::<()>();
    let d_proc = Arc::clone(&d);
    tokio::spawn(async move {
        d_proc.inner.process().await;
        let _ = done_tx.send(());
    });

    entered_rx.await.unwrap();
    d.inner.end_session();
    done_rx.await.unwrap();

    assert_eq!(
        retried_early.load(Ordering::SeqCst),
        0,
        "retried before RetryAfter elapsed"
    );
    assert_eq!(
        attempts.load(Ordering::SeqCst),
        2,
        "expected 2 insertChain attempts after normal endSession"
    );
    assert_eq!(dropped.load(Ordering::SeqCst), 0);
    assert_eq!(rejected.load(Ordering::SeqCst), 0);
}

/// Port of `TestImportDeferred_AbortsOnCancelAndTerminate`.
#[tokio::test(start_paused = true)]
async fn import_deferred_aborts_on_cancel_and_terminate() {
    for mode in ["cancel", "terminate"] {
        const PEER_ID: &str = "honest-peer";
        let m = Momentum {
            version: 1,
            chain_identifier: 1,
            height: 2,
            hash: Hash::new(format!("deferred-{}", mode).as_bytes()),
            ..Default::default()
        };
        let detailed = Arc::new(DetailedMomentum {
            momentum: m.clone(),
            ..Default::default()
        });

        let (entered_tx, entered_rx) = oneshot::channel::<()>();
        let entered_tx = Arc::new(Mutex::new(Some(entered_tx)));
        let attempts = Arc::new(AtomicI32::new(0));

        let attempts_c = Arc::clone(&attempts);
        let entered_c = Arc::clone(&entered_tx);
        let d = Downloader::new(
            Arc::new(|_| false),
            Arc::new(|_| None),
            Arc::new(|| Momentum {
                height: 1,
                ..Default::default()
            }),
            Arc::new(move |_| {
                if attempts_c.fetch_add(1, Ordering::SeqCst) == 0 {
                    if let Some(tx) = entered_c.lock().take() {
                        let _ = tx.send(());
                    }
                    return (
                        0,
                        Some(Error::new(ImportDeferredError {
                            retry_after: Instant::now() + Duration::from_secs(10),
                            cause: Some(Error::msg("long cooldown")),
                        })),
                    );
                }
                (0, None)
            }),
            Arc::new(|_| {}),
            Some(Arc::new(|_, _| {})),
        );
        d.inner.cancel_lock.write().cancel = Some(CancellationToken::new());

        let s = Session::new(PEER_ID, Hash::new(b"head-1"));
        d.inner.queue.prepare(2);
        d.inner.queue.set_session(Some(s));
        d.inner.queue.insert(&[m.hash], true);
        let peer = Arc::new(Peer::new(
            PEER_ID,
            1,
            Hash::ZERO,
            noop_rel(),
            noop_abs(),
            noop_blocks(),
        ));
        assert!(d.inner.queue.reserve(&peer, 1).is_some());
        d.inner
            .queue
            .deliver(PEER_ID, vec![Arc::clone(&detailed)])
            .expect("queue.deliver failed");

        let (done_tx, done_rx) = oneshot::channel::<()>();
        let d_proc = Arc::clone(&d);
        tokio::spawn(async move {
            d_proc.inner.process().await;
            let _ = done_tx.send(());
        });

        entered_rx.await.unwrap();
        let start = Instant::now();
        if mode == "cancel" {
            d.inner.cancel();
        } else {
            d.terminate().await;
        }
        tokio::time::timeout(Duration::from_secs(2), done_rx)
            .await
            .unwrap_or_else(|_| panic!("{} did not wake deferred RetryAfter wait", mode))
            .unwrap();
        let elapsed = start.elapsed();
        assert!(
            elapsed <= Duration::from_secs(1),
            "{} took {:?} to wake wait",
            mode,
            elapsed
        );
        assert_eq!(
            attempts.load(Ordering::SeqCst),
            1,
            "expected aborted wait not to retry"
        );
    }
}

/// Port of `TestImportDeferred_RetriesUnslicedBatchOnNonZeroIndex`.
#[tokio::test(start_paused = true)]
async fn import_deferred_retries_unsliced_batch_on_non_zero_index() {
    const PEER_ID: &str = "honest-peer";
    let m1 = Momentum {
        version: 1,
        chain_identifier: 1,
        height: 2,
        hash: Hash::new(b"side-1"),
        ..Default::default()
    };
    let m2 = Momentum {
        version: 1,
        chain_identifier: 1,
        height: 3,
        hash: Hash::new(b"side-2"),
        ..Default::default()
    };
    let initial_head = Hash::new(b"head-1");

    let attempts = Arc::new(AtomicI32::new(0));
    let second_batch_len = Arc::new(AtomicI32::new(0));
    let head_moved_early = Arc::new(AtomicI32::new(0));
    let s = Session::new(PEER_ID, initial_head);

    let attempts_c = Arc::clone(&attempts);
    let second_len_c = Arc::clone(&second_batch_len);
    let head_moved_c = Arc::clone(&head_moved_early);
    let s_c = Arc::clone(&s);
    let dropped = Arc::new(AtomicI32::new(0));
    let rejected = Arc::new(AtomicI32::new(0));
    let dropped_c = Arc::clone(&dropped);
    let rejected_c = Arc::clone(&rejected);

    let d = Downloader::new(
        Arc::new(|_| false),
        Arc::new(|_| None),
        Arc::new(move || Momentum {
            height: 1,
            hash: initial_head,
            ..Default::default()
        }),
        Arc::new(move |batch| {
            let n = attempts_c.fetch_add(1, Ordering::SeqCst) + 1;
            if n == 1 {
                return (
                    1,
                    Some(Error::new(ImportDeferredError {
                        retry_after: Instant::now() + Duration::from_millis(20),
                        cause: Some(Error::msg("side-chain deferred at index 1")),
                    })),
                );
            }
            second_len_c.store(batch.len() as i32, Ordering::SeqCst);
            if !s_c.knows_head(initial_head) {
                head_moved_c.store(1, Ordering::SeqCst);
            }
            (0, None)
        }),
        Arc::new(move |_| {
            dropped_c.fetch_add(1, Ordering::SeqCst);
        }),
        Some(Arc::new(move |_, _| {
            rejected_c.fetch_add(1, Ordering::SeqCst);
        })),
    );
    d.inner.cancel_lock.write().cancel = Some(CancellationToken::new());

    d.inner.queue.prepare(2);
    d.inner.queue.set_session(Some(Arc::clone(&s)));
    d.inner.queue.insert(&[m1.hash, m2.hash], true);
    let peer = Arc::new(Peer::new(
        PEER_ID,
        1,
        Hash::ZERO,
        noop_rel(),
        noop_abs(),
        noop_blocks(),
    ));
    assert!(d.inner.queue.reserve(&peer, 2).is_some());
    d.inner
        .queue
        .deliver(
            PEER_ID,
            vec![
                Arc::new(DetailedMomentum {
                    momentum: m1.clone(),
                    ..Default::default()
                }),
                Arc::new(DetailedMomentum {
                    momentum: m2.clone(),
                    ..Default::default()
                }),
            ],
        )
        .expect("queue.deliver failed");

    d.inner.process().await;

    assert_eq!(dropped.load(Ordering::SeqCst), 0, "unexpected dropPeer");
    assert_eq!(rejected.load(Ordering::SeqCst), 0, "unexpected rejectPeer");
    assert_eq!(
        head_moved_early.load(Ordering::SeqCst),
        0,
        "session head moved prematurely before retry succeeded"
    );
    assert_eq!(attempts.load(Ordering::SeqCst), 2);
    assert_eq!(second_batch_len.load(Ordering::SeqCst), 2);
    assert!(
        s.knows_head(m2.hash),
        "expected session head to advance to m2 after retry succeeded"
    );
}
