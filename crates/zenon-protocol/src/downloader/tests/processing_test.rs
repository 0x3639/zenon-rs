use std::sync::Arc;

use tokio::sync::oneshot;
use tokio::time::Duration;
use zenon_common::sync::{lock_rank, Mutex};
use zenon_common::types::Hash;
use zenon_nom::{DetailedMomentum, Momentum};

use crate::downloader::{Block, Downloader};

/// Port of `TestProcessingCoversTheImportHandoff`.
#[tokio::test(start_paused = true)]
async fn processing_covers_the_import_handoff() {
    let (entered_tx, entered_rx) = oneshot::channel::<()>();
    let (release_tx, release_rx) = oneshot::channel::<()>();
    let (imported_tx, imported_rx) = oneshot::channel::<()>();

    let imported_tx = Arc::new(Mutex::with_rank(Some(imported_tx), lock_rank::L6));
    let d = Downloader::new(
        Arc::new(|_| false),
        Arc::new(|_| None),
        Arc::new(Momentum::default),
        Arc::new(move |_| {
            if let Some(tx) = imported_tx.lock().take() {
                let _ = tx.send(());
            }
            (0, None)
        }),
        Arc::new(|_| {}),
        None,
    );

    let hook_state = Arc::new(Mutex::with_rank(
        Some((entered_tx, release_rx)),
        lock_rank::L6,
    ));
    *d.inner.process_hook.lock() = Some(Arc::new(move |_| {
        let pair = hook_state.lock().take();
        Box::pin(async move {
            if let Some((entered_tx, release_rx)) = pair {
                let _ = entered_tx.send(());
                let _ = release_rx.await;
            }
        })
    }));

    // One delivered block at the head of the cache, as a finished session
    // leaves it; no session is running.
    let block = Momentum {
        height: 1,
        hash: Hash::new(&[1]),
        ..Default::default()
    };
    {
        let mut q = d.inner.queue.state.write();
        q.block_cache[0] = Some(Block {
            raw_block: Arc::new(DetailedMomentum {
                momentum: block.clone(),
                ..Default::default()
            }),
            origin_peer: "p".to_string(),
            session: None,
        });
        q.block_pool.insert(block.hash, block.height);
    }

    assert!(!d.processing(), "processing before the worker started");
    let (_, cached, _, _) = d.stats();
    assert_eq!(
        cached, 1,
        "Stats must see the delivered batch before the worker takes it"
    );

    let (done_tx, done_rx) = oneshot::channel::<()>();
    let d_clone = Arc::clone(&d);
    tokio::spawn(async move {
        d_clone.inner.process().await;
        let _ = done_tx.send(());
    });

    tokio::time::timeout(Duration::from_secs(5), entered_rx)
        .await
        .expect("worker did not take the batch")
        .expect("entered channel closed");

    assert!(!d.synchronising(), "no session is running in this test");
    let (_, cached, importing, _) = d.stats();
    assert_eq!(
        (cached, importing),
        (0, 0),
        "Stats sees the batch during the handoff"
    );
    assert!(
        d.processing(),
        "Processing must report the worker owning the batch during the handoff"
    );

    let _ = release_tx.send(());
    imported_rx.await.expect("batch was not imported");
    done_rx.await.expect("worker did not exit");

    assert!(
        !d.processing(),
        "Processing still set after the worker exited"
    );
}
