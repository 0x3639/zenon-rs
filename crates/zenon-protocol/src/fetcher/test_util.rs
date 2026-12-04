//! Shared helpers for fetcher tests (port of helpers from `fetcher_test.go`).

use std::collections::HashMap;
use std::sync::atomic::{AtomicI32, Ordering};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use tokio::sync::mpsc;
use tokio::time::Instant;
use zenon_common::sync::{lock_rank, Mutex};
use zenon_common::types::{Hash, ZERO_HASH};
use zenon_nom::{DetailedMomentum, Momentum};

use super::{
    Announce, BlockRequesterFn, BlockRetrievalFn, BlockVerifierFn, ChainInsertFn, Fetcher,
    HashesHook, Hooks, ARRIVE_TIMEOUT, FETCH_TIMEOUT,
};

pub(crate) fn new_test_momentum(height: u64, prev_hash: Hash) -> Momentum {
    let ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    let mut m = Momentum {
        version: 1,
        chain_identifier: 69,
        previous_hash: prev_hash,
        height,
        timestamp_unix: ts,
        ..Default::default()
    };
    m.hash = m.compute_hash();
    m
}

pub(crate) fn detailed(momentum: Momentum) -> Arc<DetailedMomentum> {
    Arc::new(DetailedMomentum::new(momentum, Vec::new()))
}

pub(crate) fn noop_requester() -> BlockRequesterFn {
    Arc::new(|_| Box::pin(async { Ok(()) }))
}

pub(crate) struct TestHarness {
    pub(crate) f: Fetcher,
    pub(crate) dropped_peers: mpsc::UnboundedReceiver<String>,
    pub(crate) rejected_peers: mpsc::UnboundedReceiver<String>,
    pub(crate) broadcasts: mpsc::UnboundedReceiver<Arc<DetailedMomentum>>,
}

impl TestHarness {
    pub(crate) fn new(
        get_block: BlockRetrievalFn,
        verify_block: BlockVerifierFn,
        insert_chain: ChainInsertFn,
    ) -> Self {
        Self::hooked(get_block, verify_block, insert_chain, None, None)
    }

    /// `TestHarness::new` with the fetcher's `fetching` and `expired` hooks
    /// set before the loop starts, so a test can observe when hashes begin
    /// fetching and when timed-out fetches are swept.
    pub(crate) fn hooked(
        get_block: BlockRetrievalFn,
        verify_block: BlockVerifierFn,
        insert_chain: ChainInsertFn,
        fetching_hook: Option<HashesHook>,
        expired_hook: Option<HashesHook>,
    ) -> Self {
        let (dropped_tx, dropped_rx) = mpsc::unbounded_channel();
        let (rejected_tx, rejected_rx) = mpsc::unbounded_channel();
        let (bcast_tx, bcast_rx) = mpsc::unbounded_channel();

        let f = Fetcher::with_hooks(
            get_block,
            verify_block,
            Arc::new(move |block, propagate| {
                if propagate {
                    let _ = bcast_tx.send(block);
                }
            }),
            Arc::new(|| 1),
            insert_chain,
            Arc::new(move |id| {
                let _ = dropped_tx.send(id.to_owned());
            }),
            Some(Arc::new(move |id, _err| {
                let _ = rejected_tx.send(id.to_owned());
            })),
            Hooks {
                fetching: fetching_hook,
                expired: expired_hook,
                imported: None,
            },
        );
        f.start();

        Self {
            f,
            dropped_peers: dropped_rx,
            rejected_peers: rejected_rx,
            broadcasts: bcast_rx,
        }
    }

    pub(crate) async fn stop(&self) {
        self.f.stop().await;
    }
}

/// Returns a chain lookup that knows `parent` and nothing else.
pub(crate) fn knows_only(parent: Momentum) -> BlockRetrievalFn {
    let parent_hash = parent.hash;
    let parent_block = detailed(parent);
    Arc::new(move |hash| {
        if hash == parent_hash {
            Some(Arc::clone(&parent_block))
        } else {
            None
        }
    })
}

/// Returns `n` distinct momentums at height 2 on top of `parent`.
pub(crate) fn siblings(parent: &Momentum, n: usize) -> Vec<Arc<DetailedMomentum>> {
    (0..n)
        .map(|i| {
            let mut m = new_test_momentum(2, parent.hash);
            m.timestamp_unix += i as u64;
            m.hash = m.compute_hash();
            detailed(m)
        })
        .collect()
}

/// Fails the test unless `signal` receives a value within the deadline.
pub(crate) async fn wait_for(signal: &mut mpsc::UnboundedReceiver<()>, what: &str) {
    tokio::time::timeout(Duration::from_secs(3), signal.recv())
        .await
        .unwrap_or_else(|_| panic!("timed out waiting for {what}"))
        .unwrap_or_else(|| panic!("channel closed while waiting for {what}"));
}

/// Stops the fetcher and fails unless the momentums that failed the pre-check
/// were discarded and nothing else: no peer dropped, no peer reported to the
/// import-failure hook, nothing imported and nothing broadcast.
pub(crate) async fn expect_discarded(h: &mut TestHarness, inserted: &AtomicI32) {
    h.stop().await;
    let mut dropped = Vec::new();
    while let Ok(p) = h.dropped_peers.try_recv() {
        dropped.push(p);
    }
    assert!(
        dropped.is_empty(),
        "{} peer drops for a momentum that failed the pre-check, the first of {:?}",
        dropped.len(),
        dropped[0],
    );
    let mut rejected = Vec::new();
    while let Ok(p) = h.rejected_peers.try_recv() {
        rejected.push(p);
    }
    assert!(
        rejected.is_empty(),
        "{} reports to the import-failure hook for a momentum that was never imported, the first of {:?}",
        rejected.len(),
        rejected[0],
    );
    let ins = inserted.load(Ordering::SeqCst);
    assert_eq!(
        ins, 0,
        "insertChain was called {ins} times for a momentum that failed the pre-check",
    );
    let mut bcasts = 0usize;
    while h.broadcasts.try_recv().is_ok() {
        bcasts += 1;
    }
    assert_eq!(
        bcasts, 0,
        "{bcasts} broadcasts of a momentum that failed the pre-check",
    );
}

/// Lets a test flip `get_block` from "unknown" to "known" for chosen hashes
/// while the loop is running.
pub(crate) struct ImportedSet {
    blocks: Mutex<HashMap<Hash, Arc<DetailedMomentum>>>,
}

impl Default for ImportedSet {
    fn default() -> Self {
        Self {
            blocks: Mutex::with_rank(HashMap::new(), lock_rank::L6),
        }
    }
}

impl ImportedSet {
    pub(crate) fn with_initial(
        blocks: impl IntoIterator<Item = Arc<DetailedMomentum>>,
    ) -> Arc<Self> {
        let mut map = HashMap::new();
        for b in blocks {
            map.insert(b.momentum.hash, b);
        }
        Arc::new(Self {
            blocks: Mutex::with_rank(map, lock_rank::L6),
        })
    }

    pub(crate) fn get(&self, hash: Hash) -> Option<Arc<DetailedMomentum>> {
        self.blocks.lock().get(&hash).cloned()
    }

    pub(crate) fn add(&self, blocks: &[Arc<DetailedMomentum>]) {
        let mut guard = self.blocks.lock();
        for b in blocks {
            guard.insert(b.momentum.hash, Arc::clone(b));
        }
    }
}

/// Carries the fetcher's test hooks: each batch of hashes as it begins
/// fetching, and each batch swept after timing out.
pub(crate) struct AccountingEvents {
    pub(crate) fetching: mpsc::UnboundedReceiver<Vec<Hash>>,
    pub(crate) expired: mpsc::UnboundedReceiver<Vec<Hash>>,
}

/// Returns a harness whose chain knows only what the test marks imported, the
/// hook events, and `n` distinct blocks to announce.
pub(crate) fn new_accounting_harness(
    n: usize,
) -> (
    TestHarness,
    Arc<ImportedSet>,
    AccountingEvents,
    Vec<Arc<DetailedMomentum>>,
) {
    let imported = Arc::new(ImportedSet::default());
    let (fetching_tx, fetching_rx) = mpsc::unbounded_channel();
    let (expired_tx, expired_rx) = mpsc::unbounded_channel();
    let imp_get = Arc::clone(&imported);
    let h = TestHarness::hooked(
        Arc::new(move |hash| imp_get.get(hash)),
        Arc::new(|_| Ok(())),
        Arc::new(|_| (0, None)),
        Some(Arc::new(move |hashes: &[Hash]| {
            let _ = fetching_tx.send(hashes.to_vec());
        })),
        Some(Arc::new(move |hashes: &[Hash]| {
            let _ = expired_tx.send(hashes.to_vec());
        })),
    );
    (
        h,
        imported,
        AccountingEvents {
            fetching: fetching_rx,
            expired: expired_rx,
        },
        test_blocks(n),
    )
}

/// Returns `n` distinct chained blocks starting at height 2.
pub(crate) fn test_blocks(n: usize) -> Vec<Arc<DetailedMomentum>> {
    let mut blocks = Vec::with_capacity(n);
    let mut prev = ZERO_HASH;
    for i in 0..n {
        let m = new_test_momentum((i + 2) as u64, prev);
        prev = m.hash;
        blocks.push(detailed(m));
    }
    blocks
}

/// Sends every block's hash to the fetcher on behalf of `peer` with a request
/// function that never delivers.
pub(crate) async fn announce_all(h: &TestHarness, peer: &str, blocks: &[Arc<DetailedMomentum>]) {
    let req = noop_requester();
    for b in blocks {
        h.f.notify(peer, b.momentum.hash, Instant::now(), Arc::clone(&req))
            .await
            .expect("notify failed");
    }
}

/// Blocks until `n` hashes have been reported on `events`, or fails once the
/// deadline passes.
pub(crate) async fn wait_for_hashes(
    events: &mut mpsc::UnboundedReceiver<Vec<Hash>>,
    n: usize,
    deadline: Duration,
    what: &str,
) {
    let mut got = 0usize;
    let res = tokio::time::timeout(deadline, async {
        while got < n {
            match events.recv().await {
                Some(hashes) => got += hashes.len(),
                None => panic!("channel closed after {got} of {n} hashes {what}"),
            }
        }
    })
    .await;
    assert!(
        res.is_ok(),
        "only {got} of {n} hashes {what} before the deadline"
    );
}

/// Blocks until `n` hashes have been handed to a fetch request.
pub(crate) async fn wait_for_fetching(events: &mut AccountingEvents, n: usize) {
    wait_for_hashes(
        &mut events.fetching,
        n,
        ARRIVE_TIMEOUT * 10,
        "began fetching",
    )
    .await;
}

/// Blocks until `n` fetches have timed out and been swept.
pub(crate) async fn wait_for_expiry(events: &mut AccountingEvents, n: usize) {
    wait_for_hashes(
        &mut events.expired,
        n,
        FETCH_TIMEOUT + ARRIVE_TIMEOUT * 10,
        "expired",
    )
    .await;
}

/// Announces `hash` on behalf of `"announcing-peer"` with a request function
/// that never delivers, and waits until the fetcher has asked for it.
pub(crate) async fn announce_and_await_fetch(
    h: &TestHarness,
    fetching: &mut mpsc::UnboundedReceiver<Vec<Hash>>,
    hash: Hash,
) {
    h.f.notify("announcing-peer", hash, Instant::now(), noop_requester())
        .await
        .expect("notify failed");
    wait_for_hashes(fetching, 1, ARRIVE_TIMEOUT * 10, "began fetching").await;
}

/// Compares, on a stopped fetcher, each peer's counter with the announced and
/// fetching entries attributed to it, and fails on any negative or stale
/// counter.
pub(crate) fn check_accounting(f: &Fetcher) {
    f.with_state(|s| {
        let mut want: HashMap<String, i64> = HashMap::new();
        for announces in s.announced.values() {
            for a in announces {
                *want.entry(a.origin.clone()).or_insert(0) += 1;
            }
        }
        for a in s.fetching.values() {
            *want.entry(a.origin.clone()).or_insert(0) += 1;
        }
        for (peer, &count) in &s.announces {
            assert!(count > 0, "peer {peer:?}: counter {count} is not positive");
            let w = want.get(peer).copied().unwrap_or(0);
            assert_eq!(
                count, w,
                "peer {peer:?}: counter {count}, but {w} announced or fetching entries",
            );
        }
        for (peer, &count) in &want {
            assert!(
                s.announces.contains_key(peer),
                "peer {peer:?}: no counter, but {count} announced or fetching entries",
            );
        }
    });
}

/// Fails unless the fetcher holds exactly the `want` blocks, each in
/// `announced` or `fetching`, and none of the `gone` blocks.
pub(crate) fn expect_held(
    f: &Fetcher,
    want: &[Arc<DetailedMomentum>],
    gone: &[Arc<DetailedMomentum>],
) {
    f.with_state(|s| {
        let held = |hash: Hash| s.announced.contains_key(&hash) || s.fetching.contains_key(&hash);
        for (i, b) in want.iter().enumerate() {
            assert!(
                held(b.momentum.hash),
                "wanted block {i} is neither announced nor fetching"
            );
        }
        for (i, b) in gone.iter().enumerate() {
            assert!(
                !held(b.momentum.hash),
                "block {i} should be gone but is still announced or fetching"
            );
        }
        let total = s.announced.len() + s.fetching.len();
        assert_eq!(
            total,
            want.len(),
            "{total} announced or fetching entries, want {}",
            want.len()
        );
    });
}

/// Returns a fetcher whose loop is not running, for driving the admission path
/// directly with hand-built state.
pub(crate) fn new_idle_fetcher() -> Fetcher {
    Fetcher::new(
        Arc::new(|_| None),
        Arc::new(|_| Ok(())),
        Arc::new(|_, _| {}),
        Arc::new(|| 1),
        Arc::new(|_| (0, None)),
        Arc::new(|_| {}),
        None,
    )
}

/// Puts `blocks.len()` fetches from `peer` into the fetcher, all with the
/// given announce time, and charges the peer for them as the loop would.
pub(crate) fn fill_fetching(
    f: &Fetcher,
    peer: &str,
    blocks: &[Arc<DetailedMomentum>],
    at: Instant,
) {
    let req = noop_requester();
    f.with_state(|s| {
        for b in blocks {
            s.fetching.insert(
                b.momentum.hash,
                Announce {
                    hash: b.momentum.hash,
                    time: at,
                    origin: peer.to_owned(),
                    fetch: Arc::clone(&req),
                },
            );
        }
        s.announces.insert(peer.to_owned(), blocks.len() as i64);
        s.oldest_fetch = Some(at);
    });
}
