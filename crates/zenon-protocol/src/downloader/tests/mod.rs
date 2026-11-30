mod ancestor_test;
mod hash_fetch_liveness_test;
mod import_deferred_test;
mod import_failure_test;
mod processing_test;
mod session_end_test;
mod stall_test;

use std::sync::Arc;

use futures::FutureExt;
use tokio::sync::oneshot;
use tokio::time::{Duration, Instant};
use zenon_common::types::Hash;
use zenon_nom::Momentum;

use super::{AbsoluteHashFetcherFn, BlockFetcherFn, Config, Downloader, RelativeHashFetcherFn};
use crate::error::{Error, Sentinel};

pub(super) fn test_hash(prefix: u8, height: u64) -> Hash {
    let mut b = [0u8; 9];
    b[0] = prefix;
    b[1..].copy_from_slice(&height.to_be_bytes());
    Hash::new(&b)
}

pub(super) fn noop_rel() -> RelativeHashFetcherFn {
    Arc::new(|_| async { Ok(()) }.boxed())
}

pub(super) fn noop_abs() -> AbsoluteHashFetcherFn {
    Arc::new(|_, _| async { Ok(()) }.boxed())
}

pub(super) fn noop_blocks() -> BlockFetcherFn {
    Arc::new(|_| async { Ok(()) }.boxed())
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

pub(super) async fn expect_return_sentinel(
    what: &str,
    rx: oneshot::Receiver<Result<(), Error>>,
    want: &'static Sentinel,
    timeout: Duration,
) {
    match tokio::time::timeout(timeout, rx).await {
        Ok(Ok(Err(err))) => {
            assert!(err.is(want), "{} returned {}, want {}", what, err, want);
        }
        Ok(Ok(Ok(()))) => panic!("{} returned Ok, want {}", what, want),
        Ok(Err(_)) => panic!("{} channel dropped", what),
        Err(_) => panic!("{} did not return", what),
    }
}

#[tokio::test(start_paused = true)]
async fn end_to_end_synchronise_and_terminate() {
    use std::collections::HashMap;

    use parking_lot::Mutex;
    use zenon_nom::DetailedMomentum;

    use super::{
        ERR_ALREADY_REGISTERED, ERR_BAD_PEER, ERR_NOT_REGISTERED, ERR_TERMINATED, ERR_UNKNOWN_PEER,
        ETH61,
    };

    // Local chain has height 1; remote peer has heights 1..=10.
    let local_chain = Arc::new(Mutex::new(HashMap::<Hash, Arc<DetailedMomentum>>::new()));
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

    let head = Arc::new(Mutex::new(Momentum {
        height: 1,
        hash: h1,
        ..Default::default()
    }));
    let dropped = Arc::new(Mutex::new(Vec::<String>::new()));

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

    // Unregistered peer returns attempted=false, ERR_UNKNOWN_PEER, no drop.
    let (attempted, err) = d.synchronise("missing", remote_hashes[9], 10).await;
    assert!(!attempted);
    assert!(err.unwrap().is(&ERR_UNKNOWN_PEER));
    assert!(dropped.lock().is_empty());

    // Unsupported version peer is attempted, returns ERR_BAD_PEER, and dropped.
    d.register_peer(
        "old-peer",
        60,
        remote_hashes[9],
        noop_rel(),
        noop_abs(),
        noop_blocks(),
    )
    .unwrap();
    assert!(d
        .register_peer(
            "old-peer",
            60,
            remote_hashes[9],
            noop_rel(),
            noop_abs(),
            noop_blocks(),
        )
        .unwrap_err()
        .is(&ERR_ALREADY_REGISTERED));
    let (attempted, err) = d.synchronise("old-peer", remote_hashes[9], 10).await;
    assert!(attempted);
    assert!(err.unwrap().is(&ERR_BAD_PEER));
    assert_eq!(*dropped.lock(), vec!["old-peer".to_string()]);
    d.unregister_peer("old-peer").unwrap();
    assert!(d
        .unregister_peer("old-peer")
        .unwrap_err()
        .is(&ERR_NOT_REGISTERED));

    // Register a full eth61 peer and synchronise heights 2..=10.
    let d_h = Arc::downgrade(&d);
    let rh = Arc::new(remote_hashes.clone());
    let get_abs = Arc::new(move |from: u64, count: usize| {
        let d_weak = d_h.clone();
        let rh_c = Arc::clone(&rh);
        async move {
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
        }
        .boxed()
    });

    let d_b = Arc::downgrade(&d);
    let rmap = Arc::clone(&remote_by_hash);
    let get_blocks = Arc::new(move |hashes: Vec<Hash>| {
        let d_weak = d_b.clone();
        let rmap_c = Arc::clone(&rmap);
        async move {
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
        }
        .boxed()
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
    assert!(err.unwrap().is(&ERR_TERMINATED));
}
