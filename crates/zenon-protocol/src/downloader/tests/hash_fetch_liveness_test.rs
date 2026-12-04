use std::collections::HashMap;
use std::sync::atomic::{AtomicI32, Ordering};
use std::sync::Arc;

use tokio::sync::oneshot;
use tokio::time::Duration;
use zenon_common::cancel::CancellationToken;
use zenon_common::sync::{lock_rank, Mutex};
use zenon_common::types::Hash;
use zenon_nom::{DetailedMomentum, Momentum};

use super::{expect_return_ok, noop_rel, test_hash, wait_for};
use crate::downloader::peer::Peer;
use crate::downloader::{BlockPack, Config, Downloader, HashPack, ETH61, MAX_HASH_FETCH};
use crate::error::{Error, ProtocolError};

/// Generates a hash reply for heights `from..from+count-1` in wire order,
/// newest first, recording each hash's height in `heights`.
fn liveness_reply(
    heights: &Mutex<HashMap<Hash, u64>>,
    prefix: u8,
    from: u64,
    count: u64,
) -> Vec<Hash> {
    let mut hashes = Vec::with_capacity(count as usize);
    let mut map = heights.lock();
    for h in (from..(from + count)).rev() {
        let hash = test_hash(prefix, h);
        map.insert(hash, h);
        hashes.push(hash);
    }
    hashes
}

struct LivenessRun {
    d: Arc<Downloader>,
    p: Arc<Peer>,
    requests: Arc<AtomicI32>,
    froms: Arc<Mutex<Vec<u64>>>,
    imported: Arc<Mutex<Vec<u64>>>,
}

impl LivenessRun {
    fn new(
        config: Config,
        name: &str,
        heights: Arc<Mutex<HashMap<Hash, u64>>>,
        replies: Vec<Option<Vec<Hash>>>,
    ) -> Self {
        let imported = Arc::new(Mutex::with_rank(Vec::new(), lock_rank::L6));
        let imported_c = Arc::clone(&imported);

        let d = Downloader::with_config(
            config,
            Arc::new(|_| false),
            Arc::new(|_| None),
            Arc::new(|| Momentum {
                height: 0,
                ..Default::default()
            }),
            Arc::new(move |blocks| {
                let mut imp = imported_c.lock();
                for b in blocks {
                    imp.push(b.momentum.height);
                }
                (0, None)
            }),
            Arc::new(|_| {}),
            None,
        );

        let cancel = CancellationToken::new();
        d.inner.cancel_lock.write().cancel = Some(cancel.clone());
        d.inner.synchronising.store(1, Ordering::SeqCst);

        let requests = Arc::new(AtomicI32::new(0));
        let froms = Arc::new(Mutex::with_rank(Vec::new(), lock_rank::L6));
        let replies = Arc::new(replies);

        let req_c = Arc::clone(&requests);
        let froms_c = Arc::clone(&froms);
        let replies_c = Arc::clone(&replies);
        let hash_tx = d.inner.hash_tx.clone();
        let cancel_lock_h = Arc::clone(&d.inner);
        let name_h = name.to_string();

        let get_abs_hashes = Arc::new(move |from: u64, _count: usize| {
            let i = req_c.fetch_add(1, Ordering::SeqCst) as usize;
            froms_c.lock().push(from);
            let reply = replies_c.get(i).cloned();
            let tx = hash_tx.clone();
            let cancel_tok = cancel_lock_h.cancel_lock.read().cancel.clone();
            let peer_id = name_h.clone();
            Box::pin(async move {
                if let Some(opt_hashes) = reply {
                    let hashes = opt_hashes.unwrap_or_default();
                    tokio::select! {
                        _ = tx.send(HashPack { peer_id, hashes }) => {}
                        _ = async {
                            match cancel_tok {
                                Some(c) => c.cancelled().await,
                                None => std::future::pending().await,
                            }
                        } => {}
                    }
                }
                Ok(())
            }) as crate::downloader::FetchFuture
        });

        let heights_c = Arc::clone(&heights);
        let block_tx = d.inner.block_tx.clone();
        let cancel_lock_b = Arc::clone(&d.inner);
        let name_b = name.to_string();

        let get_blocks = Arc::new(move |hashes: Vec<Hash>| {
            let blocks: Vec<Arc<DetailedMomentum>> = {
                let map = heights_c.lock();
                hashes
                    .into_iter()
                    .map(|h| {
                        let height = map.get(&h).copied().unwrap_or(0);
                        Arc::new(DetailedMomentum {
                            momentum: Momentum {
                                hash: h,
                                height,
                                ..Default::default()
                            },
                            ..Default::default()
                        })
                    })
                    .collect()
            };
            let tx = block_tx.clone();
            let cancel_tok = cancel_lock_b.cancel_lock.read().cancel.clone();
            let peer_id = name_b.clone();
            Box::pin(async move {
                tokio::select! {
                    _ = tx.send(BlockPack { peer_id, blocks }) => {}
                    _ = async {
                        match cancel_tok {
                            Some(c) => c.cancelled().await,
                            None => std::future::pending().await,
                        }
                    } => {}
                }
                Ok(())
            }) as crate::downloader::FetchFuture
        });

        let p = Arc::new(Peer::new(
            name,
            ETH61,
            Hash::ZERO,
            noop_rel(),
            get_abs_hashes,
            get_blocks,
        ));
        d.inner
            .peers
            .register(Arc::clone(&p))
            .expect("register peer");

        Self {
            d,
            p,
            requests,
            froms,
            imported,
        }
    }

    async fn start_hash_fetch_to_full_queue(&self) -> oneshot::Receiver<Result<(), Error>> {
        self.d.inner.process_tx.send(true).await.unwrap();
        let (tx, mut rx) = oneshot::channel();
        let d = Arc::clone(&self.d);
        let p = Arc::clone(&self.p);
        tokio::spawn(async move {
            let _ = tx.send(d.inner.fetch_hashes(&p, 0, 1).await);
        });

        let max_q = self.d.inner.config.max_queued_hashes;
        wait_for(Duration::from_secs(10), "the queue to fill", || {
            self.d.inner.queue.pending() >= max_q
        })
        .await;

        tokio::time::sleep(Duration::from_secs(1)).await;
        assert!(
            rx.try_recv().is_err(),
            "fetch_hashes returned before anyone read its stop flag"
        );
        rx
    }

    async fn require_imported(&self, lo: u64, hi: u64) {
        let want_count = (hi - lo + 1) as usize;
        wait_for(Duration::from_secs(5), "the importer to finish", || {
            self.imported.lock().len() >= want_count
        })
        .await;

        let got = self.imported.lock().clone();
        assert!(
            got.windows(2).all(|w| w[0] <= w[1]),
            "imported out of order: {:?}",
            got
        );
        assert_eq!(
            got.len(),
            want_count,
            "imported {} heights, want {} ({}..{})",
            got.len(),
            want_count,
            lo,
            hi
        );
        for (i, &h) in got.iter().enumerate() {
            assert_eq!(h, lo + i as u64, "imported height mismatch at {}", i);
        }
    }
}

/// Port of `TestHashFetchQueueFullFlagReachesBlockFetcher`.
#[tokio::test(start_paused = true)]
async fn hash_fetch_queue_full_flag_reaches_block_fetcher() {
    let heights = Arc::new(Mutex::with_rank(HashMap::new(), lock_rank::L6));
    let reply = liveness_reply(&heights, b'a', 1, 400);
    let config = Config {
        max_queued_hashes: 300,
        ..Default::default()
    };
    let r = LivenessRun::new(config, "queue-full", heights, vec![Some(reply)]);
    let hash_err = r.start_hash_fetch_to_full_queue().await;

    let mut saw_stop = false;
    {
        let mut rx = r.d.inner.process_rx.lock().await;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        while !saw_stop {
            let cont = tokio::time::timeout_at(deadline, rx.recv())
                .await
                .expect("queue-full stop flag never reached the block fetcher")
                .expect("process_rx closed");
            saw_stop = !cont;
        }
    }

    expect_return_ok("fetchHashes", hash_err, Duration::from_secs(5)).await;
    assert_eq!(
        r.requests.load(Ordering::SeqCst),
        1,
        "the fetcher kept going after the queue filled"
    );
    r.d.inner.end_session();
}

/// Port of `TestBlockFetchCompletesAfterQueueFull`.
#[tokio::test(start_paused = true)]
async fn block_fetch_completes_after_queue_full() {
    let heights = Arc::new(Mutex::with_rank(HashMap::new(), lock_rank::L6));
    let reply = liveness_reply(&heights, b'c', 1, 400);
    let config = Config {
        max_queued_hashes: 300,
        ..Default::default()
    };
    let r = LivenessRun::new(config, "complete", heights, vec![Some(reply)]);
    let hash_err = r.start_hash_fetch_to_full_queue().await;

    let (block_tx, block_rx) = oneshot::channel();
    let d_b = Arc::clone(&r.d);
    tokio::spawn(async move {
        let _ = block_tx.send(d_b.inner.fetch_blocks(1).await);
    });

    expect_return_ok("fetchBlocks", block_rx, Duration::from_secs(15)).await;
    expect_return_ok("fetchHashes", hash_err, Duration::from_secs(5)).await;
    assert_eq!(r.requests.load(Ordering::SeqCst), 1);
    r.require_imported(1, 400).await;
    r.d.inner.end_session();
}

/// Port of `TestHashFetchStopFlagReleasedByCancel`.
#[tokio::test(start_paused = true)]
async fn hash_fetch_stop_flag_released_by_cancel() {
    let heights = Arc::new(Mutex::with_rank(HashMap::new(), lock_rank::L6));
    let reply = liveness_reply(&heights, b'x', 1, 400);
    let config = Config {
        max_queued_hashes: 300,
        ..Default::default()
    };
    let r = LivenessRun::new(config, "cancelled", heights, vec![Some(reply)]);
    let hash_err = r.start_hash_fetch_to_full_queue().await;
    r.d.inner.end_session();
    expect_return_ok("fetchHashes", hash_err, Duration::from_secs(5)).await;
}

/// Port of `TestBlockFetchCompletesAfterEmptyReply`.
#[tokio::test(start_paused = true)]
async fn block_fetch_completes_after_empty_reply() {
    let heights = Arc::new(Mutex::with_rank(HashMap::new(), lock_rank::L6));
    let reply = liveness_reply(&heights, b'e', 1, 300);
    let r = LivenessRun::new(
        Config::default(),
        "empty-reply",
        heights,
        vec![Some(reply), None],
    );

    let (h_tx, h_rx) = oneshot::channel();
    let (b_tx, b_rx) = oneshot::channel();
    let d1 = Arc::clone(&r.d);
    let p1 = Arc::clone(&r.p);
    tokio::spawn(async move {
        let _ = h_tx.send(d1.inner.fetch_hashes(&p1, 0, 1).await);
    });
    let d2 = Arc::clone(&r.d);
    tokio::spawn(async move {
        let _ = b_tx.send(d2.inner.fetch_blocks(1).await);
    });

    expect_return_ok("fetchHashes", h_rx, Duration::from_secs(15)).await;
    expect_return_ok("fetchBlocks", b_rx, Duration::from_secs(15)).await;
    r.require_imported(1, 300).await;
    r.d.inner.end_session();
}

/// Port of `TestHashFetchTruncatesOversizedReply`.
#[tokio::test(start_paused = true)]
async fn hash_fetch_truncates_oversized_reply() {
    let window = MAX_HASH_FETCH as u64;
    let heights = Arc::new(Mutex::with_rank(HashMap::new(), lock_rank::L6));
    let r1 = liveness_reply(&heights, b'f', 1, window + 1);
    let r2 = liveness_reply(&heights, b'f', window + 1, 101);
    let r = LivenessRun::new(
        Config::default(),
        "oversized",
        heights,
        vec![Some(r1), Some(r2), None],
    );

    let (h_tx, h_rx) = oneshot::channel();
    let (b_tx, b_rx) = oneshot::channel();
    let d1 = Arc::clone(&r.d);
    let p1 = Arc::clone(&r.p);
    tokio::spawn(async move {
        let _ = h_tx.send(d1.inner.fetch_hashes(&p1, 0, 1).await);
    });
    let d2 = Arc::clone(&r.d);
    tokio::spawn(async move {
        let _ = b_tx.send(d2.inner.fetch_blocks(1).await);
    });

    expect_return_ok("fetchHashes", h_rx, Duration::from_secs(15)).await;
    expect_return_ok("fetchBlocks", b_rx, Duration::from_secs(15)).await;

    let froms = r.froms.lock().clone();
    assert_eq!(froms, vec![1, window + 1, window + 102]);
    r.require_imported(1, window + 101).await;
    r.d.inner.end_session();
}

/// Port of `TestSynchroniseClearsStaleContinuationFlag`.
#[tokio::test(start_paused = true)]
async fn synchronise_clears_stale_continuation_flag() {
    for stale in [true, false] {
        let heights = Arc::new(Mutex::with_rank(HashMap::new(), lock_rank::L6));
        let r = LivenessRun::new(Config::default(), "stale-flag", heights, vec![None]);
        r.d.inner.synchronising.store(0, Ordering::SeqCst);
        r.d.inner.cancel_lock.write().cancel = None;
        r.d.inner.process_tx.send(stale).await.unwrap();

        let err =
            r.d.inner
                .synchronise_internal(&r.p.id, Hash::new(&[1]), 1)
                .await
                .unwrap_err();
        assert!(
            matches!(err, ProtocolError::EmptyHashSet),
            "synchronise returned {}, want EmptyHashSet",
            err
        );

        let leftover = r.d.inner.process_rx.lock().await.try_recv();
        assert!(
            leftover.is_err(),
            "stale continuation flag {} survived into the new run",
            stale
        );
    }
}
