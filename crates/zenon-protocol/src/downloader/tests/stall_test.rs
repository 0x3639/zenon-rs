use std::collections::HashMap;
use std::sync::atomic::Ordering;
use std::sync::Arc;

use tokio::sync::oneshot;
use tokio::time::{Duration, Instant};
use zenon_common::cancel::CancellationToken;
use zenon_common::sync::{lock_rank, Mutex};
use zenon_common::types::Hash;
use zenon_nom::{DetailedMomentum, Momentum};

use super::{
    expect_return_err, expect_return_ok, new_idle_downloader, new_idle_downloader_with_config,
    noop_abs, noop_blocks, noop_rel, test_hash,
};
use crate::downloader::peer::Peer;
use crate::downloader::queue::Queue;
use crate::downloader::{Block, BlockPack, Config, Downloader, ETH61};
use crate::error::ProtocolError;

fn stall_hash(heights: &Mutex<HashMap<Hash, u64>>, prefix: u8, height: u64) -> Hash {
    let h = test_hash(prefix, height);
    heights.lock().insert(h, height);
    h
}

/// Port of `TestBlockFetchWithheldHeadEndsSession`.
#[tokio::test(start_paused = true)]
async fn block_fetch_withheld_head_ends_session() {
    let stall_timeout = Duration::from_secs(5);
    let config = Config {
        stall_timeout,
        block_hard_ttl: Duration::from_millis(200),
        block_cache_limit: 16,
        ..Default::default()
    };

    let d = new_idle_downloader_with_config(config);
    let cancel = CancellationToken::new();
    d.inner.cancel_lock.write().cancel = Some(cancel.clone());
    d.inner.synchronising.store(1, Ordering::SeqCst);

    let heights = Arc::new(Mutex::with_rank(HashMap::new(), lock_rank::L6));

    let register_staller = |id: &str| {
        let heights_c = Arc::clone(&heights);
        let block_tx = d.inner.block_tx.clone();
        let cancel_c = cancel.clone();
        let id_str = id.to_string();
        let p = Arc::new(Peer::new(
            id,
            ETH61,
            Hash::ZERO,
            noop_rel(),
            noop_abs(),
            Arc::new(move |hashes: Vec<Hash>| {
                let blocks: Vec<Arc<DetailedMomentum>> = {
                    let map = heights_c.lock();
                    hashes
                        .into_iter()
                        .filter_map(|h| {
                            let height = map.get(&h).copied().unwrap_or(0);
                            (height > 1).then(|| {
                                Arc::new(DetailedMomentum {
                                    momentum: Momentum {
                                        hash: h,
                                        height,
                                        ..Default::default()
                                    },
                                    ..Default::default()
                                })
                            })
                        })
                        .collect()
                };
                let tx = block_tx.clone();
                let cancel_tok = cancel_c.clone();
                let peer_id = id_str.clone();
                Box::pin(async move {
                    if blocks.is_empty() {
                        return Ok(());
                    }
                    tokio::select! {
                        _ = tx.send(BlockPack { peer_id, blocks }) => {}
                        _ = cancel_tok.cancelled() => {}
                    }
                    Ok(())
                }) as crate::downloader::FetchFuture
            }),
        ));
        d.inner.peers.register(p).expect("register peer");
    };
    register_staller("staller-a");
    register_staller("staller-b");

    let hashes: Vec<Hash> = (1..=10).map(|i| stall_hash(&heights, b's', i)).collect();
    d.inner.queue.prepare(1);
    d.inner.queue.insert(&hashes, true);
    d.inner.process_tx.send(false).await.unwrap();

    let start = Instant::now();
    let (tx, rx) = oneshot::channel();
    let d_clone = Arc::clone(&d);
    tokio::spawn(async move {
        let _ = tx.send(d_clone.inner.fetch_blocks(1).await);
    });

    expect_return_err(
        "fetchBlocks",
        rx,
        "PeersUnavailable",
        |e| matches!(e, ProtocolError::PeersUnavailable),
        Duration::from_secs(15),
    )
    .await;
    let elapsed = start.elapsed();
    assert!(
        elapsed <= stall_timeout,
        "peers-unavailable guard did not fire on the spot (took {:?})",
        elapsed
    );

    d.inner.end_session();
    d.inner.synchronising.store(0, Ordering::SeqCst);
}

/// Port of `TestBlockFetchNoStallWhileImportBusy`.
#[tokio::test]
async fn block_fetch_no_stall_while_import_busy() {
    let stall_timeout = Duration::from_millis(300);
    let config = Config {
        stall_timeout,
        block_cache_limit: 16,
        ..Default::default()
    };

    let (entered_tx, entered_rx) = oneshot::channel::<()>();
    let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
    let entered_tx = Arc::new(Mutex::with_rank(Some(entered_tx), lock_rank::L6));
    let release_rx = Arc::new(Mutex::with_rank(Some(release_rx), lock_rank::L6));

    let entered_c = Arc::clone(&entered_tx);
    let release_c = Arc::clone(&release_rx);

    let d = Downloader::with_config(
        config,
        Arc::new(|_| false),
        Arc::new(|_| None),
        Arc::new(Momentum::default),
        Arc::new(move |_| {
            if let Some(tx) = entered_c.lock().take() {
                let _ = tx.send(());
            }
            if let Some(rx) = release_c.lock().take() {
                let _ = rx.recv();
            }
            (0, None)
        }),
        Arc::new(|_| {}),
        None,
    );
    let cancel = CancellationToken::new();
    d.inner.cancel_lock.write().cancel = Some(cancel.clone());
    d.inner.synchronising.store(1, Ordering::SeqCst);

    let heights = Arc::new(Mutex::with_rank(HashMap::new(), lock_rank::L6));
    let heights_c = Arc::clone(&heights);
    let block_tx = d.inner.block_tx.clone();
    let cancel_c = cancel.clone();

    let p = Arc::new(Peer::new(
        "slowimport",
        ETH61,
        Hash::ZERO,
        noop_rel(),
        noop_abs(),
        Arc::new(move |hashes: Vec<Hash>| {
            let blocks: Vec<Arc<DetailedMomentum>> = {
                let map = heights_c.lock();
                hashes
                    .into_iter()
                    .filter_map(|h| {
                        let height = map.get(&h).copied().unwrap_or(0);
                        (height <= 8).then(|| {
                            Arc::new(DetailedMomentum {
                                momentum: Momentum {
                                    hash: h,
                                    height,
                                    ..Default::default()
                                },
                                ..Default::default()
                            })
                        })
                    })
                    .collect()
            };
            let tx = block_tx.clone();
            let cancel_tok = cancel_c.clone();
            Box::pin(async move {
                if blocks.is_empty() {
                    return Ok(());
                }
                tokio::select! {
                    _ = tx.send(BlockPack { peer_id: "slowimport".to_string(), blocks }) => {}
                    _ = cancel_tok.cancelled() => {}
                }
                Ok(())
            }) as crate::downloader::FetchFuture
        }),
    ));
    d.inner.peers.register(p).expect("register peer");

    d.inner.queue.prepare(1);
    let init_hashes: Vec<Hash> = (1..=15).map(|i| stall_hash(&heights, b'i', i)).collect();
    d.inner.queue.insert(&init_hashes, true);
    d.inner.process_tx.send(false).await.unwrap();

    let (block_tx_res, mut block_rx_res) = oneshot::channel();
    let d_clone = Arc::clone(&d);
    tokio::spawn(async move {
        let _ = block_tx_res.send(d_clone.inner.fetch_blocks(1).await);
    });

    entered_rx.await.expect("import worker never took a batch");

    let extra_hashes: Vec<Hash> = (16..=24).map(|i| stall_hash(&heights, b'j', i)).collect();
    d.inner.queue.insert(&extra_hashes, true);

    tokio::time::sleep(3 * stall_timeout).await;
    assert!(
        block_rx_res.try_recv().is_err(),
        "stall deadline fired while the import worker was busy"
    );

    let _ = release_tx.send(());
    expect_return_err(
        "fetchBlocks",
        block_rx_res,
        "StallNoProgress",
        |e| matches!(e, ProtocolError::StallNoProgress { .. }),
        Duration::from_secs(15),
    )
    .await;

    d.inner.end_session();
    d.inner.synchronising.store(0, Ordering::SeqCst);
}

/// Port of `TestBlockFetchProgressResetsStallTimer`.
#[tokio::test(start_paused = true)]
async fn block_fetch_progress_resets_stall_timer() {
    let config = Config {
        stall_timeout: Duration::from_millis(500),
        block_cache_limit: 16,
        ..Default::default()
    };

    let d = new_idle_downloader_with_config(config);
    let cancel = CancellationToken::new();
    d.inner.cancel_lock.write().cancel = Some(cancel.clone());
    d.inner.synchronising.store(1, Ordering::SeqCst);

    let heights = Arc::new(Mutex::with_rank(HashMap::new(), lock_rank::L6));
    const PACE: Duration = Duration::from_millis(200);

    let heights_c = Arc::clone(&heights);
    let block_tx = d.inner.block_tx.clone();
    let cancel_c = cancel.clone();
    let p = Arc::new(Peer::new(
        "paced",
        ETH61,
        Hash::ZERO,
        noop_rel(),
        noop_abs(),
        Arc::new(move |hashes: Vec<Hash>| {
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
            let cancel_tok = cancel_c.clone();
            Box::pin(async move {
                tokio::select! {
                    _ = tokio::time::sleep(PACE) => {
                        tokio::select! {
                            _ = tx.send(BlockPack { peer_id: "paced".to_string(), blocks }) => {}
                            _ = cancel_tok.cancelled() => {}
                        }
                    }
                    _ = cancel_tok.cancelled() => {}
                }
                Ok(())
            }) as crate::downloader::FetchFuture
        }),
    ));
    d.inner.peers.register(p).expect("register peer");

    let hashes: Vec<Hash> = (1..=24).map(|i| stall_hash(&heights, b'p', i)).collect();
    d.inner.queue.prepare(1);
    d.inner.queue.insert(&hashes, true);
    d.inner.process_tx.send(false).await.unwrap();

    let start = Instant::now();
    let (tx, rx) = oneshot::channel();
    let d_clone = Arc::clone(&d);
    tokio::spawn(async move {
        let _ = tx.send(d_clone.inner.fetch_blocks(1).await);
    });

    expect_return_ok("fetchBlocks", rx, Duration::from_secs(15)).await;
    let elapsed = start.elapsed();
    assert!(
        elapsed >= 6 * PACE,
        "download finished in {:?}, want at least {:?}",
        elapsed,
        6 * PACE
    );

    d.inner.end_session();
    d.inner.synchronising.store(0, Ordering::SeqCst);
}

/// Port of `TestBlockFetchNoStallWhenIdle`.
#[tokio::test(start_paused = true)]
async fn block_fetch_no_stall_when_idle() {
    let stall_timeout = Duration::from_millis(200);
    let config = Config {
        stall_timeout,
        ..Default::default()
    };

    let d = new_idle_downloader_with_config(config);
    d.inner.cancel_lock.write().cancel = Some(CancellationToken::new());
    d.inner.synchronising.store(1, Ordering::SeqCst);

    let p = Arc::new(Peer::new(
        "idle",
        ETH61,
        Hash::ZERO,
        noop_rel(),
        noop_abs(),
        noop_blocks(),
    ));
    d.inner.peers.register(p).expect("register peer");
    d.inner.queue.prepare(1);

    let (tx, rx) = oneshot::channel();
    let d_clone = Arc::clone(&d);
    tokio::spawn(async move {
        let _ = tx.send(d_clone.inner.fetch_blocks(1).await);
    });

    tokio::time::sleep(3 * stall_timeout).await;
    d.inner.process_tx.send(false).await.unwrap();
    expect_return_ok("fetchBlocks", rx, Duration::from_secs(5)).await;

    d.inner.end_session();
    d.inner.synchronising.store(0, Ordering::SeqCst);
}

/// Port of `TestBlockFetchLongImportResetsStallWindow`.
#[tokio::test]
async fn block_fetch_long_import_resets_stall_window() {
    let stall_timeout = Duration::from_millis(500);
    let config = Config {
        stall_timeout,
        block_cache_limit: 16,
        ..Default::default()
    };

    let (entered_tx, entered_rx) = oneshot::channel::<()>();
    let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
    let entered_tx = Arc::new(Mutex::with_rank(Some(entered_tx), lock_rank::L6));
    let release_rx = Arc::new(Mutex::with_rank(Some(release_rx), lock_rank::L6));

    let entered_c = Arc::clone(&entered_tx);
    let release_c = Arc::clone(&release_rx);

    let d = Downloader::with_config(
        config,
        Arc::new(|_| false),
        Arc::new(|_| None),
        Arc::new(Momentum::default),
        Arc::new(move |_| {
            if let Some(tx) = entered_c.lock().take() {
                let _ = tx.send(());
            }
            if let Some(rx) = release_c.lock().take() {
                let _ = rx.recv();
            }
            (0, None)
        }),
        Arc::new(|_| {}),
        None,
    );
    let cancel = CancellationToken::new();
    d.inner.cancel_lock.write().cancel = Some(cancel.clone());
    d.inner.synchronising.store(1, Ordering::SeqCst);

    let heights = Arc::new(Mutex::with_rank(HashMap::new(), lock_rank::L6));
    let heights_c = Arc::clone(&heights);
    let block_tx = d.inner.block_tx.clone();
    let cancel_c = cancel.clone();

    let p = Arc::new(Peer::new(
        "longimport",
        ETH61,
        Hash::ZERO,
        noop_rel(),
        noop_abs(),
        Arc::new(move |hashes: Vec<Hash>| {
            let blocks: Vec<Arc<DetailedMomentum>> = {
                let map = heights_c.lock();
                hashes
                    .into_iter()
                    .filter_map(|h| {
                        let height = map.get(&h).copied().unwrap_or(0);
                        (height <= 1).then(|| {
                            Arc::new(DetailedMomentum {
                                momentum: Momentum {
                                    hash: h,
                                    height,
                                    ..Default::default()
                                },
                                ..Default::default()
                            })
                        })
                    })
                    .collect()
            };
            let tx = block_tx.clone();
            let cancel_tok = cancel_c.clone();
            Box::pin(async move {
                if blocks.is_empty() {
                    return Ok(());
                }
                tokio::select! {
                    _ = tx.send(BlockPack { peer_id: "longimport".to_string(), blocks }) => {}
                    _ = cancel_tok.cancelled() => {}
                }
                Ok(())
            }) as crate::downloader::FetchFuture
        }),
    ));
    d.inner.peers.register(p).expect("register peer");

    d.inner.queue.prepare(1);
    let init_hashes: Vec<Hash> = (1..=12).map(|i| stall_hash(&heights, b'l', i)).collect();
    d.inner.queue.insert(&init_hashes, true);
    d.inner.process_tx.send(false).await.unwrap();

    let (tx, mut rx) = oneshot::channel();
    let d_clone = Arc::clone(&d);
    tokio::spawn(async move {
        let _ = tx.send(d_clone.inner.fetch_blocks(1).await);
    });

    entered_rx.await.expect("import worker never took a batch");

    let extra_hashes: Vec<Hash> = (16..=21).map(|i| stall_hash(&heights, b'm', i)).collect();
    d.inner.queue.insert(&extra_hashes, true);

    tokio::time::sleep(3 * stall_timeout).await;
    assert!(
        rx.try_recv().is_err(),
        "stall deadline fired while the import worker was busy"
    );

    let _ = release_tx.send(());
    tokio::time::sleep(stall_timeout / 2).await;
    assert!(
        rx.try_recv().is_err(),
        "stall deadline fired without a fresh window after the import"
    );

    expect_return_err(
        "fetchBlocks",
        rx,
        "StallNoProgress",
        |e| matches!(e, ProtocolError::StallNoProgress { .. }),
        Duration::from_secs(15),
    )
    .await;

    d.inner.end_session();
    d.inner.synchronising.store(0, Ordering::SeqCst);
}

/// Port of `TestSynchroniseStallDropGatedOnInFlight`.
#[tokio::test(start_paused = true)]
async fn synchronise_stall_drop_gated_on_in_flight() {
    let cases = [
        (
            "drops the withholder when nothing is in flight",
            0usize,
            true,
        ),
        (
            "keeps the origin while a request is in flight",
            1usize,
            false,
        ),
        (
            "keeps the origin while several requests are in flight",
            3usize,
            false,
        ),
    ];

    for (name, in_flight, want_drop) in cases {
        let dropped = Arc::new(Mutex::with_rank(Vec::<String>::new(), lock_rank::L6));
        let dropped_c = Arc::clone(&dropped);
        let d = Downloader::new(
            Arc::new(|_| false),
            Arc::new(|_| None),
            Arc::new(Momentum::default),
            Arc::new(|_| (0, None)),
            Arc::new(move |id| dropped_c.lock().push(id.to_string())),
            None,
        );
        *d.inner.synchronise_mock.lock() = Some(Box::new(move |_, _| {
            Err(ProtocolError::StallNoProgress { in_flight })
        }));

        d.synchronise("origin", Hash::ZERO, 100).await;
        let got = dropped.lock().clone();
        if want_drop {
            assert_eq!(got, vec!["origin".to_string()], "{}: expected drop", name);
        } else {
            assert!(
                got.is_empty(),
                "{}: origin must not be dropped while in flight, got {:?}",
                name,
                got
            );
        }
    }
}

/// Port of `TestSynchroniseCacheFullStallNoDrop`.
#[tokio::test(start_paused = true)]
async fn synchronise_cache_full_stall_no_drop() {
    let dropped = Arc::new(Mutex::with_rank(Vec::<String>::new(), lock_rank::L6));
    let dropped_c = Arc::clone(&dropped);
    let d = Downloader::new(
        Arc::new(|_| false),
        Arc::new(|_| None),
        Arc::new(Momentum::default),
        Arc::new(|_| (0, None)),
        Arc::new(move |id| dropped_c.lock().push(id.to_string())),
        None,
    );
    *d.inner.synchronise_mock.lock() = Some(Box::new(|_, _| Err(ProtocolError::StallCacheFull)));

    d.synchronise("origin", Hash::ZERO, 100).await;
    assert!(
        dropped.lock().is_empty(),
        "origin must not be dropped on a cache-full stall"
    );
}

/// Port of `TestBlockFetchStallCapturesInFlight`.
#[tokio::test(start_paused = true)]
async fn block_fetch_stall_captures_in_flight() {
    let config = Config {
        stall_timeout: Duration::from_millis(300),
        block_hard_ttl: Duration::from_secs(10),
        ..Default::default()
    };

    let d = new_idle_downloader_with_config(config);
    d.inner.cancel_lock.write().cancel = Some(CancellationToken::new());
    d.inner.synchronising.store(1, Ordering::SeqCst);

    let heights = Arc::new(Mutex::with_rank(HashMap::new(), lock_rank::L6));
    let p = Arc::new(Peer::new(
        "silent",
        ETH61,
        Hash::ZERO,
        noop_rel(),
        noop_abs(),
        noop_blocks(),
    ));
    d.inner.peers.register(p).expect("register peer");

    d.inner.queue.prepare(1);
    d.inner.queue.insert(&[stall_hash(&heights, b'f', 1)], true);
    d.inner.process_tx.send(false).await.unwrap();

    let (tx, rx) = oneshot::channel();
    let d_clone = Arc::clone(&d);
    tokio::spawn(async move {
        let _ = tx.send(d_clone.inner.fetch_blocks(1).await);
    });

    let err = tokio::time::timeout(Duration::from_secs(15), rx)
        .await
        .expect("fetchBlocks did not return")
        .unwrap()
        .unwrap_err();
    let in_flight = match err {
        ProtocolError::StallNoProgress { in_flight } => in_flight,
        other => panic!("fetchBlocks returned {}, want StallNoProgress", other),
    };
    assert_eq!(in_flight, 1, "deadline captured wrong in_flight");

    d.inner.end_session();
    d.inner.synchronising.store(0, Ordering::SeqCst);
}

/// Port of `TestBlockFetchDeadStateGuard`.
#[tokio::test(start_paused = true)]
async fn block_fetch_dead_state_guard() {
    let stall_timeout = Duration::from_millis(500);
    let config = Config {
        stall_timeout,
        block_cache_limit: 16,
        ..Default::default()
    };

    let d = new_idle_downloader_with_config(config);
    d.inner.cancel_lock.write().cancel = Some(CancellationToken::new());
    d.inner.synchronising.store(1, Ordering::SeqCst);

    let p = Arc::new(Peer::new(
        "staller",
        ETH61,
        Hash::ZERO,
        noop_rel(),
        noop_abs(),
        noop_blocks(),
    ));
    d.inner.peers.register(p).expect("register peer");

    let heights = Arc::new(Mutex::with_rank(HashMap::new(), lock_rank::L6));
    let hashes: Vec<Hash> = (1..=10).map(|i| stall_hash(&heights, b'd', i)).collect();
    d.inner.queue.prepare(1);
    d.inner.queue.insert(&hashes, true);

    {
        let mut q = d.inner.queue.state.write();
        for (i, &h) in hashes[1..9].iter().enumerate() {
            q.block_cache[i + 1] = Some(Block {
                raw_block: Arc::new(DetailedMomentum {
                    momentum: Momentum {
                        hash: h,
                        height: (i + 2) as u64,
                        ..Default::default()
                    },
                    ..Default::default()
                }),
                origin_peer: "staller".to_string(),
                session: None,
            });
            q.block_pool.insert(h, (i + 2) as u64);
        }
    }

    d.inner.process_tx.send(false).await.unwrap();
    let start = Instant::now();
    let (tx, rx) = oneshot::channel();
    let d_clone = Arc::clone(&d);
    tokio::spawn(async move {
        let _ = tx.send(d_clone.inner.fetch_blocks(1).await);
    });

    expect_return_err(
        "fetchBlocks",
        rx,
        "StallCacheFull",
        |e| matches!(e, ProtocolError::StallCacheFull),
        Duration::from_secs(15),
    )
    .await;
    assert!(
        start.elapsed() <= stall_timeout,
        "dead-state guard did not fire on the spot"
    );

    d.inner.end_session();
    d.inner.synchronising.store(0, Ordering::SeqCst);
}

/// Port of `TestBlockFetchOmittedHeadCacheFull`.
#[tokio::test(start_paused = true)]
async fn block_fetch_omitted_head_cache_full() {
    let stall_timeout = Duration::from_secs(5);
    let config = Config {
        stall_timeout,
        block_cache_limit: 16,
        ..Default::default()
    };

    let d = new_idle_downloader_with_config(config);
    let cancel = CancellationToken::new();
    d.inner.cancel_lock.write().cancel = Some(cancel.clone());
    d.inner.synchronising.store(1, Ordering::SeqCst);

    let heights = Arc::new(Mutex::with_rank(HashMap::new(), lock_rank::L6));
    let heights_c = Arc::clone(&heights);
    let block_tx = d.inner.block_tx.clone();
    let cancel_c = cancel.clone();

    let p = Arc::new(Peer::new(
        "honest",
        ETH61,
        Hash::ZERO,
        noop_rel(),
        noop_abs(),
        Arc::new(move |hashes: Vec<Hash>| {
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
            let cancel_tok = cancel_c.clone();
            Box::pin(async move {
                tokio::select! {
                    _ = tx.send(BlockPack { peer_id: "honest".to_string(), blocks }) => {}
                    _ = cancel_tok.cancelled() => {}
                }
                Ok(())
            }) as crate::downloader::FetchFuture
        }),
    ));
    d.inner.peers.register(p).expect("register peer");

    let hashes: Vec<Hash> = (2..=10).map(|i| stall_hash(&heights, b'o', i)).collect();
    d.inner.queue.prepare(1);
    d.inner.queue.insert(&hashes, true);
    d.inner.process_tx.send(false).await.unwrap();

    let start = Instant::now();
    let (tx, rx) = oneshot::channel();
    let d_clone = Arc::clone(&d);
    tokio::spawn(async move {
        let _ = tx.send(d_clone.inner.fetch_blocks(1).await);
    });

    expect_return_err(
        "fetchBlocks",
        rx,
        "StallCacheFull",
        |e| matches!(e, ProtocolError::StallCacheFull),
        Duration::from_secs(15),
    )
    .await;
    assert!(
        start.elapsed() <= stall_timeout,
        "cache-full guard did not fire on the spot"
    );

    d.inner.end_session();
    d.inner.synchronising.store(0, Ordering::SeqCst);
}

/// Port of `TestBlockFetchImportFreesCapacityDuringPass`.
#[tokio::test(start_paused = true)]
async fn block_fetch_import_frees_capacity_during_pass() {
    let config = Config {
        stall_timeout: Duration::from_secs(30),
        block_hard_ttl: Duration::from_secs(10),
        block_cache_limit: 16,
        ..Default::default()
    };

    let d = new_idle_downloader_with_config(config);
    let cancel = CancellationToken::new();
    d.inner.cancel_lock.write().cancel = Some(cancel.clone());
    d.inner.synchronising.store(1, Ordering::SeqCst);

    let heights = Arc::new(Mutex::with_rank(HashMap::new(), lock_rank::L6));
    let heights_c = Arc::clone(&heights);
    let block_tx = d.inner.block_tx.clone();
    let cancel_c = cancel.clone();

    let p = Arc::new(Peer::new(
        "server",
        ETH61,
        Hash::ZERO,
        noop_rel(),
        noop_abs(),
        Arc::new(move |hashes: Vec<Hash>| {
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
            let cancel_tok = cancel_c.clone();
            Box::pin(async move {
                tokio::select! {
                    _ = tx.send(BlockPack { peer_id: "server".to_string(), blocks }) => {}
                    _ = cancel_tok.cancelled() => {}
                }
                Ok(())
            }) as crate::downloader::FetchFuture
        }),
    ));
    d.inner.peers.register(p).expect("register peer");

    let hashes: Vec<Hash> = (1..=10).map(|i| stall_hash(&heights, b'r', i)).collect();
    d.inner.queue.prepare(1);
    d.inner.queue.insert(&hashes[8..], true);

    {
        let mut q = d.inner.queue.state.write();
        for (i, &h) in hashes[..8].iter().enumerate() {
            q.block_cache[i] = Some(Block {
                raw_block: Arc::new(DetailedMomentum {
                    momentum: Momentum {
                        hash: h,
                        height: (i + 1) as u64,
                        ..Default::default()
                    },
                    ..Default::default()
                }),
                origin_peer: "server".to_string(),
                session: None,
            });
            q.block_pool.insert(h, (i + 1) as u64);
        }
    }

    d.inner.process_tx.send(false).await.unwrap();
    let (tx, mut rx) = oneshot::channel();
    let d_clone = Arc::clone(&d);
    tokio::spawn(async move {
        let _ = tx.send(d_clone.inner.fetch_blocks(1).await);
    });

    tokio::time::sleep(Duration::from_millis(500)).await;
    assert!(
        rx.try_recv().is_err(),
        "fetchBlocks returned before the import freed capacity"
    );

    d.inner.process().await;

    expect_return_ok("fetchBlocks", rx, Duration::from_secs(15)).await;

    d.inner.end_session();
    d.inner.synchronising.store(0, Ordering::SeqCst);
}

/// Port of `TestQueueNoProgress`.
#[test]
fn queue_no_progress() {
    let h: Vec<Hash> = (1..=10).map(|i| test_hash(b'q', i)).collect();

    // Dead state (issue #247): half cache filled behind the missing head,
    // hashes pending, nothing in flight, no import running.
    let dead = Queue::new(16);
    dead.prepare(1);
    dead.insert(&h, true);
    {
        let mut q = dead.state.write();
        for i in 1..=8 {
            q.block_cache[i] = Some(Block {
                raw_block: Arc::new(DetailedMomentum {
                    momentum: Momentum {
                        hash: h[i],
                        height: (i + 1) as u64,
                        ..Default::default()
                    },
                    ..Default::default()
                }),
                origin_peer: String::new(),
                session: None,
            });
            q.block_pool.insert(h[i], (i + 1) as u64);
        }
    }
    assert!(
        dead.no_progress(0, false)
            .is_some_and(|e| matches!(e, ProtocolError::StallCacheFull)),
        "dead state must return StallCacheFull"
    );
    assert!(
        dead.no_progress(0, true).is_none(),
        "dead-state arm fired while an import is running"
    );
    assert!(
        dead.no_progress(0, false)
            .is_some_and(|e| matches!(e, ProtocolError::StallCacheFull)),
        "dead state not stable across ticks"
    );

    // Import freed room during the pass: must defer to the next tick.
    let freed = Queue::new(16);
    freed.prepare(1);
    freed.insert(&h[8..], true);
    freed.state.write().block_offset = 9;
    assert!(
        freed.no_progress(0, false).is_none(),
        "guard fired although an import freed space during the pass"
    );

    // Room before and after a failed pass: no idle peer could serve.
    let room = Queue::new(16);
    room.prepare(1);
    room.insert(&h, true);
    assert!(
        room.no_progress(8, false)
            .is_some_and(|e| matches!(e, ProtocolError::PeersUnavailable)),
        "guard did not fire with room before and after the pass"
    );
    assert!(
        room.no_progress(0, false).is_none(),
        "guard fired although the pass had no room to reserve anything"
    );

    // Unused helper smoke-check: idle downloader exists and reports clean state.
    let idle = new_idle_downloader();
    assert!(!idle.synchronising());
    assert!(!idle.processing());
    assert!(!idle.import_pending());
}
