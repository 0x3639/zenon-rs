mod ancestor_test;
mod hash_fetch_liveness_test;
mod import_deferred_test;
mod import_failure_test;
mod processing_test;
mod session_end_test;
mod stall_test;

use std::sync::Arc;

use tokio::sync::oneshot;
use tokio::time::{Duration, Instant};
use zenon_common::types::Hash;
use zenon_nom::Momentum;

use super::{AbsoluteHashFetcherFn, BlockFetcherFn, Config, Downloader, RelativeHashFetcherFn};
use crate::error::{Error, ProtocolError};

pub(super) fn test_hash(prefix: u8, height: u64) -> Hash {
    let mut b = [0u8; 9];
    b[0] = prefix;
    b[1..].copy_from_slice(&height.to_be_bytes());
    Hash::new(&b)
}

pub(super) fn noop_rel() -> RelativeHashFetcherFn {
    Arc::new(|_| Box::pin(async { Ok(()) }))
}

pub(super) fn noop_abs() -> AbsoluteHashFetcherFn {
    Arc::new(|_, _| Box::pin(async { Ok(()) }))
}

pub(super) fn noop_blocks() -> BlockFetcherFn {
    Arc::new(|_| Box::pin(async { Ok(()) }))
}

pub(super) fn new_idle_downloader() -> Arc<Downloader> {
    new_idle_downloader_with_config(Config::default())
}

pub(super) fn new_idle_downloader_with_config(config: Config) -> Arc<Downloader> {
    Downloader::with_config(
        config,
        Arc::new(|_| false),
        Arc::new(|_| None),
        Arc::new(Momentum::default),
        Arc::new(|_| (0, None)),
        Arc::new(|_| {}),
        None,
    )
}

pub(super) async fn wait_for(timeout: Duration, what: &str, mut cond: impl FnMut() -> bool) {
    let deadline = Instant::now() + timeout;
    while !cond() {
        assert!(Instant::now() <= deadline, "timed out waiting for {}", what);
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

pub(super) async fn expect_return_ok(
    what: &str,
    rx: oneshot::Receiver<Result<(), Error>>,
    timeout: Duration,
) {
    match tokio::time::timeout(timeout, rx).await {
        Ok(Ok(Ok(()))) => {}
        Ok(Ok(Err(err))) => panic!("{} returned {}, want Ok", what, err),
        Ok(Err(_)) => panic!("{} channel dropped", what),
        Err(_) => panic!("{} did not return", what),
    }
}

pub(super) async fn expect_return_err(
    what: &str,
    rx: oneshot::Receiver<Result<(), Error>>,
    want_name: &str,
    pred: impl FnOnce(&Error) -> bool,
    timeout: Duration,
) {
    match tokio::time::timeout(timeout, rx).await {
        Ok(Ok(Err(err))) => {
            assert!(pred(&err), "{} returned {}, want {}", what, err, want_name);
        }
        Ok(Ok(Ok(()))) => panic!("{} returned Ok, want {}", what, want_name),
        Ok(Err(_)) => panic!("{} channel dropped", what),
        Err(_) => panic!("{} did not return", what),
    }
}

#[tokio::test(start_paused = true)]
async fn end_to_end_synchronise_and_terminate() {
    use std::collections::HashMap;

    use zenon_common::sync::{lock_rank, Mutex};
    use zenon_nom::DetailedMomentum;

    use super::ETH61;

    // Local chain has height 1; remote peer has heights 1..=10.
    let local_chain = Arc::new(Mutex::with_rank(
        HashMap::<Hash, Arc<DetailedMomentum>>::new(),
        lock_rank::L5,
    ));
    let h1 = test_hash(b'c', 1);
    local_chain.lock().insert(
        h1,
        Arc::new(DetailedMomentum {
            momentum: Momentum {
                height: 1,
                hash: h1,
                ..Default::default()
            },
            ..Default::default()
        }),
    );

    let remote_hashes: Vec<Hash> = (1..=10).map(|h| test_hash(b'c', h)).collect();
    let remote_by_hash: Arc<HashMap<Hash, u64>> = Arc::new(
        remote_hashes
            .iter()
            .enumerate()
            .map(|(i, &h)| (h, (i + 1) as u64))
            .collect(),
    );

    let head = Arc::new(Mutex::with_rank(
        Momentum {
            height: 1,
            hash: h1,
            ..Default::default()
        },
        lock_rank::L6,
    ));
    let dropped = Arc::new(Mutex::with_rank(Vec::<String>::new(), lock_rank::L6));

    let c1 = Arc::clone(&local_chain);
    let c2 = Arc::clone(&local_chain);
    let c3 = Arc::clone(&local_chain);
    let head_r = Arc::clone(&head);
    let head_w = Arc::clone(&head);
    let dropped_c = Arc::clone(&dropped);

    let d = Downloader::new(
        Arc::new(move |h| c1.lock().contains_key(&h)),
        Arc::new(move |h| c2.lock().get(&h).cloned()),
        Arc::new(move || head_r.lock().clone()),
        Arc::new(move |batch| {
            let mut chain = c3.lock();
            let mut hd = head_w.lock();
            for dm in batch {
                chain.insert(dm.momentum.hash, Arc::clone(dm));
                if dm.momentum.height > hd.height {
                    *hd = dm.momentum.clone();
                }
            }
            (0, None)
        }),
        Arc::new(move |id| dropped_c.lock().push(id.to_string())),
        None,
    );

    // Unregistered peer returns attempted=false, UnknownPeer, no drop.
    let (attempted, err) = d.synchronise("missing", remote_hashes[9], 10).await;
    assert!(!attempted);
    assert!(matches!(err.unwrap(), ProtocolError::UnknownPeer));
    assert!(dropped.lock().is_empty());

    // Unsupported version peer is attempted, returns BadPeer, and dropped.
    d.register_peer(
        "old-peer",
        60,
        remote_hashes[9],
        noop_rel(),
        noop_abs(),
        noop_blocks(),
    )
    .unwrap();
    assert!(matches!(
        d.register_peer(
            "old-peer",
            60,
            remote_hashes[9],
            noop_rel(),
            noop_abs(),
            noop_blocks(),
        )
        .unwrap_err(),
        ProtocolError::AlreadyRegistered
    ));
    let (attempted, err) = d.synchronise("old-peer", remote_hashes[9], 10).await;
    assert!(attempted);
    assert!(matches!(err.unwrap(), ProtocolError::BadPeer));
    assert_eq!(*dropped.lock(), vec!["old-peer".to_string()]);
    d.unregister_peer("old-peer").unwrap();
    assert!(matches!(
        d.unregister_peer("old-peer").unwrap_err(),
        ProtocolError::NotRegistered
    ));

    // Register a full eth61 peer and synchronise heights 2..=10.
    let d_h = Arc::downgrade(&d);
    let rh = Arc::new(remote_hashes.clone());
    let get_abs = Arc::new(move |from: u64, count: usize| {
        let d_weak = d_h.clone();
        let rh_c = Arc::clone(&rh);
        Box::pin(async move {
            let Some(dl) = d_weak.upgrade() else {
                return Ok(());
            };
            let mut reply = Vec::new();
            if from <= 10 && count > 0 {
                let last = (from + count as u64 - 1).min(10);
                let start = from.max(1);
                for h in (start..=last).rev() {
                    reply.push(rh_c[(h - 1) as usize]);
                }
            }
            let _ = dl.deliver_hashes("peer-1", reply, None).await;
            Ok(())
        }) as crate::downloader::FetchFuture
    });

    let d_b = Arc::downgrade(&d);
    let rmap = Arc::clone(&remote_by_hash);
    let get_blocks = Arc::new(move |hashes: Vec<Hash>| {
        let d_weak = d_b.clone();
        let rmap_c = Arc::clone(&rmap);
        Box::pin(async move {
            let Some(dl) = d_weak.upgrade() else {
                return Ok(());
            };
            let blocks: Vec<Arc<DetailedMomentum>> = hashes
                .into_iter()
                .filter_map(|h| {
                    rmap_c.get(&h).map(|&height| {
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
                .collect();
            let _ = dl.deliver_blocks("peer-1", blocks, None).await;
            Ok(())
        }) as crate::downloader::FetchFuture
    });

    d.register_peer(
        "peer-1",
        ETH61,
        remote_hashes[9],
        noop_rel(),
        get_abs,
        get_blocks,
    )
    .unwrap();

    let (attempted, err) = d.synchronise("peer-1", remote_hashes[9], 10).await;
    assert!(attempted);
    assert!(err.is_none(), "unexpected sync error: {:?}", err);

    wait_for(Duration::from_secs(5), "heights 1..=10 imported", || {
        head.lock().height == 10 && !d.import_pending()
    })
    .await;
    assert!(!d.has(remote_hashes[9]));
    let (pending, cached, importing, _) = d.stats();
    assert_eq!((pending, cached, importing), (0, 0, 0));

    // Terminate is idempotent and prevents further sessions.
    d.terminate().await;
    d.terminate().await;
    let (attempted, err) = d.synchronise("peer-1", remote_hashes[9], 10).await;
    assert!(!attempted);
    assert!(matches!(err.unwrap(), ProtocolError::DownloaderTerminated));
}
