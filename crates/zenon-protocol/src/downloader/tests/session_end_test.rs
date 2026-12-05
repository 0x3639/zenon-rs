use std::sync::atomic::Ordering;
use std::sync::Arc;

use tokio::sync::oneshot;
use tokio::time::{Duration, Instant};
use zenon_common::cancel::CancellationToken;
use zenon_common::types::Hash;

use super::new_idle_downloader;
use crate::downloader::{BlockPack, HashPack};
use crate::error::ProtocolError;

/// Port of `TestEndSessionReleasesLateDelivery`.
#[tokio::test(start_paused = true)]
async fn end_session_releases_late_delivery() {
    let d = new_idle_downloader();
    d.inner.synchronising.store(1, Ordering::SeqCst);
    d.inner.cancel_lock.write().cancel = Some(CancellationToken::new());

    // Fill the 1-slot channel; the fetcher is gone.
    d.inner
        .hash_tx
        .send(HashPack {
            peer_id: "p".to_string(),
            hashes: Vec::new(),
        })
        .await
        .unwrap();

    let (tx, mut rx) = oneshot::channel();
    let d_clone = Arc::clone(&d);
    tokio::spawn(async move {
        let _ = tx.send(d_clone.deliver_hashes("p", Vec::new(), None).await);
    });

    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(
        rx.try_recv().is_err(),
        "delivery returned before the session ended"
    );

    d.inner.end_session();
    let err = tokio::time::timeout(Duration::from_secs(5), rx)
        .await
        .expect("late delivery still blocked after the session ended")
        .unwrap()
        .unwrap_err();
    assert!(
        matches!(err, ProtocolError::NoSyncActive),
        "released delivery returned {}, want NoSyncActive",
        err
    );
    d.inner.synchronising.store(0, Ordering::SeqCst);
}

/// Port of `TestDeliveryBeforeFirstSessionIsReleased`.
///
/// Uses a multi-thread runtime and a dedicated OS thread holding
/// `queue.state.write()` while `synchronise` blocks on `queue.size()`,
/// ensuring no synchronous lock guard is held across `.await`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn delivery_before_first_session_is_released() {
    for kind in ["hashes", "blocks"] {
        let d = new_idle_downloader();
        let (locked_tx, locked_rx) = std::sync::mpsc::channel::<()>();
        let (unlock_tx, unlock_rx) = std::sync::mpsc::channel::<()>();
        let d_lock = Arc::clone(&d);
        let holder = std::thread::spawn(move || {
            let _guard = d_lock.inner.queue.state.write();
            let _ = locked_tx.send(());
            let _ = unlock_rx.recv();
        });
        locked_rx.recv().unwrap();

        let (sync_tx, sync_rx) = oneshot::channel();
        let d_sync = Arc::clone(&d);
        tokio::spawn(async move {
            let _ = sync_tx.send(
                d_sync
                    .inner
                    .synchronise_internal("nobody", Hash::ZERO, 1)
                    .await,
            );
        });

        let deadline = Instant::now() + Duration::from_secs(5);
        while d.inner.synchronising.load(Ordering::SeqCst) == 0 {
            if Instant::now() > deadline {
                let _ = unlock_tx.send(());
                let _ = holder.join();
                panic!("{}: synchronise never published its flag", kind);
            }
            tokio::time::sleep(Duration::from_millis(1)).await;
        }

        // The slot is full and the session has no cancel token yet.
        let (del_tx, del_rx) = oneshot::channel();
        let d_del = Arc::clone(&d);
        if kind == "hashes" {
            d.inner
                .hash_tx
                .send(HashPack {
                    peer_id: "a".to_string(),
                    hashes: Vec::new(),
                })
                .await
                .unwrap();
            tokio::spawn(async move {
                let _ = del_tx.send(d_del.deliver_hashes("b", Vec::new(), None).await);
            });
        } else {
            d.inner
                .block_tx
                .send(BlockPack {
                    peer_id: "a".to_string(),
                    blocks: Vec::new(),
                })
                .await
                .unwrap();
            tokio::spawn(async move {
                let _ = del_tx.send(d_del.deliver_blocks("b", Vec::new(), None).await);
            });
        }

        let res = tokio::time::timeout(Duration::from_secs(5), del_rx).await;
        let _ = unlock_tx.send(());
        let _ = holder.join();

        let err = res
            .unwrap_or_else(|_| {
                panic!(
                    "{}: delivery that raced the first session's setup is blocked",
                    kind
                )
            })
            .unwrap()
            .unwrap_err();
        assert!(
            matches!(err, ProtocolError::NoSyncActive),
            "{}: early delivery returned {}, want NoSyncActive",
            kind,
            err
        );

        let sync_err = sync_rx.await.unwrap().unwrap_err();
        assert!(
            matches!(sync_err, ProtocolError::UnknownPeer),
            "{}: synchronise returned {}, want UnknownPeer",
            kind,
            sync_err
        );
    }
}

/// Port of `TestSynchroniseEndsSessionOnReturn`.
#[tokio::test(start_paused = true)]
async fn synchronise_ends_session_on_return() {
    let d = new_idle_downloader();
    let err = d
        .inner
        .synchronise_internal("nobody", Hash::ZERO, 1)
        .await
        .unwrap_err();
    assert!(
        matches!(err, ProtocolError::UnknownPeer),
        "synchronise returned {}, want UnknownPeer",
        err
    );
    let cancel = d.inner.cancel_lock.read().cancel.clone();
    assert!(
        cancel.as_ref().is_some_and(CancellationToken::is_cancelled),
        "session cancel token left open after synchronise returned"
    );
}

/// Port of `TestDeliveryAbortsWhenPeerCloses`.
#[tokio::test(start_paused = true)]
async fn delivery_aborts_when_peer_closes() {
    for kind in ["hashes", "blocks"] {
        let d = new_idle_downloader();
        d.inner.synchronising.store(1, Ordering::SeqCst);
        d.inner.cancel_lock.write().cancel = Some(CancellationToken::new());

        let abort = CancellationToken::new();
        let (del_tx, mut del_rx) = oneshot::channel();
        let d_del = Arc::clone(&d);
        let abort_clone = abort.clone();
        if kind == "hashes" {
            d.inner
                .hash_tx
                .send(HashPack {
                    peer_id: "a".to_string(),
                    hashes: Vec::new(),
                })
                .await
                .unwrap();
            tokio::spawn(async move {
                let _ = del_tx.send(
                    d_del
                        .deliver_hashes("b", Vec::new(), Some(abort_clone))
                        .await,
                );
            });
        } else {
            d.inner
                .block_tx
                .send(BlockPack {
                    peer_id: "a".to_string(),
                    blocks: Vec::new(),
                })
                .await
                .unwrap();
            tokio::spawn(async move {
                let _ = del_tx.send(
                    d_del
                        .deliver_blocks("b", Vec::new(), Some(abort_clone))
                        .await,
                );
            });
        }

        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(
            del_rx.try_recv().is_err(),
            "{}: delivery returned before the peer closed",
            kind
        );

        abort.cancel();
        let err = tokio::time::timeout(Duration::from_secs(5), del_rx)
            .await
            .unwrap_or_else(|_| panic!("{}: delivery still blocked after its peer closed", kind))
            .unwrap()
            .unwrap_err();
        assert!(
            matches!(err, ProtocolError::PeerClosed),
            "{}: delivery returned {}, want PeerClosed",
            kind,
            err
        );
        d.inner.synchronising.store(0, Ordering::SeqCst);
    }
}
