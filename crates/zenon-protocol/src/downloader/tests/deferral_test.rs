//! Imports this node puts off for a while (`downloader_deferred_test.go`,
//! `downloader_attribution_test.go`, `readiness_a3_test.go`).

use std::sync::atomic::AtomicBool;

use tokio::task::JoinHandle;
use tokio::time::Instant;

use super::*;
use crate::downloader::{
    BLOCK_CACHE_MAX_BYTES, MAX_BLOCK_PROCESS, PRODUCER_STALL_WINDOW, SESSION_TICK, STALL_TIMEOUT,
};

const WAIT: Duration = Duration::from_secs(30);

/// One import.
#[derive(Clone)]
struct Import {
    at: Instant,
    hashes: Vec<Hash>,
    /// The momentum it was put off at.
    deferred: Option<Hash>,
}

/// Decides whether to put off a momentum that is imported for the n-th time, from 1.
type Decide = Box<dyn Fn(Hash, usize) -> bool + Send + Sync>;
/// Runs before every import.
type Before = Box<dyn Fn(&SimChain, &Downloader, &[Detailed]) + Send + Sync>;

/// A [`Sim`] whose imports are put off for `wait` where `decide` says so. What comes before is
/// imported.
struct Deferring {
    sim: Sim,
    imports: Arc<Mutex<Vec<Import>>>,
}

impl Deferring {
    fn new(local: &[Detailed], wait: Duration, decide: Decide, before: Before) -> Self {
        let imports = Arc::new(Mutex::with_rank(Vec::<Import>::new(), lock_rank::L7));
        let attempts = Mutex::with_rank(HashMap::<Hash, usize>::new(), lock_rank::L7);
        let downloader: Arc<OnceLock<Weak<Downloader>>> = Arc::new(OnceLock::new());
        let (log, own) = (Arc::clone(&imports), Arc::clone(&downloader));
        let import: ImportHook = Arc::new(move |chain, attribution, batch| {
            let downloader = own.get().and_then(Weak::upgrade).expect("downloader");
            before(chain, &downloader, batch);
            let at = batch.iter().position(|dm| {
                let hash = dm.momentum.hash;
                if chain.has(hash) {
                    return false;
                }
                let mut attempts = attempts.lock();
                let attempt = attempts.entry(hash).or_default();
                *attempt += 1;
                decide(hash, *attempt)
            });
            log.lock().push(Import {
                at: Instant::now(),
                hashes: batch.iter().map(|dm| dm.momentum.hash).collect(),
                deferred: at.map(|at| batch[at].momentum.hash),
            });
            let Some(at) = at else {
                return import_into(chain, attribution, batch);
            };
            let imported = at > 0 && chain.import(&batch[..at]).1;
            let err = ProtocolError::import_deferred(Instant::now() + wait, None);
            ImportOutcome {
                imported,
                failure: Some(ImportFailure {
                    culprit: attribution.culprit(batch, at, &err).cloned(),
                    momentum: batch[at].momentum.hash,
                    err,
                }),
            }
        });
        let sim = Sim::with(
            local,
            SimOptions {
                import,
                ..Default::default()
            },
        );
        downloader
            .set(Arc::downgrade(&sim.downloader))
            .expect("set once");
        Self { sim, imports }
    }

    fn start(&self, origin: &Arc<SimPeer>) -> JoinHandle<Result<(), ProtocolError>> {
        let (downloader, origin) = (Arc::clone(&self.sim.downloader), Arc::clone(origin));
        tokio::spawn(async move { downloader.synchronise_with(origin).await })
    }

    fn imports(&self) -> Vec<Import> {
        self.imports.lock().clone()
    }

    /// Waits for the n-th deferral, and until the session has taken note of it.
    async fn deferred(&self, n: usize) -> Import {
        let count = || {
            let imports = self.imports.lock();
            imports.iter().filter(|i| i.deferred.is_some()).count()
        };
        wait_for("a deferral", || count() >= n).await;
        wait_for("the session to go on", || importing(&self.sim).0 == 0).await;
        self.imports().last().cloned().expect("an import")
    }
}

/// `(batches with the importer, momentums with it, momentums cached)`.
fn importing(sim: &Sim) -> (usize, usize, usize) {
    window(&sim.downloader)
}

fn window(downloader: &Downloader) -> (usize, usize, usize) {
    let state = downloader.state.lock();
    state.session.as_ref().map_or((0, 0, 0), |s| {
        let window = &s.window;
        (
            window.active_imports,
            window.importing.len(),
            window.cache.len(),
        )
    })
}

fn nothing() -> Before {
    Box::new(|_, _, _| {})
}

/// Runs `hold` before the first import of `hash`.
fn before_first(hash: Hash, hold: impl Fn(&Downloader) + Send + Sync + 'static) -> Before {
    let done = AtomicBool::new(false);
    Box::new(move |_, downloader, batch| {
        if batch.iter().any(|dm| dm.momentum.hash == hash) && !done.swap(true, Ordering::SeqCst) {
            hold(downloader);
        }
    })
}

/// Blocks the import until `done`.
fn hold_until(done: impl Fn() -> bool) {
    for _ in 0..5_000 {
        if done() {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
}

#[track_caller]
fn expect_fetched_once(chain: &[Detailed], peers: &[&Arc<SimPeer>]) {
    let mut asked: HashMap<Hash, usize> = HashMap::new();
    for hash in peers.iter().flat_map(|p| p.block_requests()).flatten() {
        *asked.entry(hash).or_default() += 1;
    }
    for dm in chain {
        let height = dm.momentum.height;
        assert_eq!(asked.get(&dm.momentum.hash), Some(&1), "height {height}");
    }
}

fn hash_at(chain: &[Detailed], height: usize) -> Hash {
    chain[height - 1].momentum.hash
}

/// What comes before the momentum is imported. It and everything behind it, batches with the
/// importer too, waits in the session, is not fetched again, and is imported in order when the
/// time is up. Nobody pays for it, and the wait counts neither as a stall of the origin nor as an
/// import.
#[tokio::test(start_paused = true)]
async fn deferred_momentums_wait_in_the_session() {
    // Longer than a stalled session lives, and long enough to produce again.
    let wait = 2 * PRODUCER_STALL_WINDOW;
    for deferred in [2, 300] {
        // There is always a batch behind the deferred one.
        let chain = chain_of(2 * MAX_BLOCK_PROCESS + 51, 1);
        let x = hash_at(&chain, deferred);
        let run = Deferring::new(
            &chain[..1],
            wait,
            Box::new(move |hash, attempt| hash == x && attempt == 1),
            before_first(x, |downloader| hold_until(|| window(downloader).0 > 1)),
        );
        let origin = SimPeer::serving("origin", &chain);
        run.sim.add(&origin);
        let session = run.start(&origin);

        let first = run.deferred(1).await;
        run.sim.expect_height(&chain[..deferred - 1]);
        let imports = run.imports().len();
        let kept = chain.len() - (deferred - 1);
        wait_for("the rest", || importing(&run.sim).2 == kept).await;
        assert_eq!(importing(&run.sim), (0, 0, kept), "kept");

        tokio::time::sleep(PRODUCER_STALL_WINDOW + SESSION_TICK).await;
        assert!(PRODUCER_STALL_WINDOW > STALL_TIMEOUT);
        assert!(!session.is_finished(), "session ended while waiting");
        assert!(run.sim.downloader.ready_to_produce(), "not producing");
        assert_eq!(run.imports().len(), imports, "imported while waiting");
        run.sim.expect_untouched("origin", "deferred import");

        session.await.expect("session task").expect("session");
        run.sim.expect_height(&chain);
        let after = &run.imports()[imports..];
        assert!(after[0].at >= first.at + wait, "retried too early");
        assert_eq!(after[0].hashes[0], x);
        let again: Vec<Hash> = after.iter().flat_map(|i| i.hashes.clone()).collect();
        let want: Vec<Hash> = chain[deferred - 1..]
            .iter()
            .map(|dm| dm.momentum.hash)
            .collect();
        assert_eq!(again, want, "imported in order, once");
        expect_fetched_once(&chain[1..], &[&origin]);
        run.sim.expect_untouched("origin", "deferred import");
    }
}

/// A momentum put off twice in a row ends the session with that error, whether the origin is
/// still there or not. Nobody pays for it, and the next session goes to another peer.
#[tokio::test(start_paused = true)]
async fn second_deferral_of_a_momentum_ends_the_session() {
    for origin_leaves in [false, true] {
        let shared = chain_of(4, 0);
        let (stuck, clean) = (grown(&shared, 5, 1), grown(&shared, 5, 2));
        let x = hash_at(&stuck, 5);
        let run = Deferring::new(
            &shared[..1],
            WAIT,
            // Not forever, so that a session without a limit comes to an end too.
            Box::new(move |hash, attempt| hash == x && attempt < 5),
            nothing(),
        );
        let origin = SimPeer::serving("origin", &stuck);
        let both = [&stuck[..], &clean[4..]].concat();
        let blocks = blocks_of(&both, usize::MAX);
        let second = SimPeer::new("second", 9, hashes_of(&clean), blocks);
        run.sim.add(&origin);
        run.sim.add(&second);
        let picked = run.sim.downloader.select_sync_peer().expect("a peer");
        assert_eq!(picked.id(), "origin");
        let session = run.start(&origin);

        run.deferred(1).await;
        run.sim.expect_height(&shared);
        assert_eq!(importing(&run.sim).2, 5, "kept");
        if origin_leaves {
            run.sim.downloader.unregister_peer("origin");
        }
        let err = session.await.expect("session task").expect_err("deferred");
        assert!(err.is_import_deferred(), "{err}");
        assert_eq!(run.imports().len(), 2, "one retry");
        run.sim.expect_height(&shared);
        expect_fetched_once(&stuck[1..], &[&origin, &second]);
        for id in ["origin", "second"] {
            run.sim.expect_untouched(id, "deferred twice");
        }

        let next = run.sim.downloader.select_sync_peer().expect("a peer");
        assert_eq!(next.id(), "second");
        run.sim
            .downloader
            .synchronise_with(next)
            .await
            .expect("next");
        run.sim.expect_height(&clean);
    }
}

/// There is no waiting for the chain of an origin that is gone.
#[tokio::test(start_paused = true)]
async fn deferral_ends_the_session_of_a_gone_origin() {
    let chain = chain_of(9, 1);
    let x = hash_at(&chain, 5);
    let run = Deferring::new(
        &chain[..1],
        WAIT,
        Box::new(move |hash, _| hash == x),
        before_first(x, |downloader| downloader.unregister_peer("origin")),
    );
    let origin = SimPeer::serving("origin", &chain);
    run.sim.add(&origin);
    let start = Instant::now();
    let err = run.sim.sync(&origin).await.expect_err("deferred");
    assert!(err.is_import_deferred(), "{err}");
    assert!(start.elapsed() < WAIT, "waited {:?}", start.elapsed());
    assert_eq!(run.imports().len(), 1);
    run.sim.expect_height(&chain[..4]);
    run.sim.expect_untouched("origin", "deferred import");
}

/// The limit is on one momentum, not on the session.
#[tokio::test(start_paused = true)]
async fn each_deferred_momentum_gets_a_retry() {
    let chain = chain_of(9, 1);
    let late = [hash_at(&chain, 5), hash_at(&chain, 7)];
    let run = Deferring::new(
        &chain[..1],
        WAIT,
        Box::new(move |hash, attempt| late.contains(&hash) && attempt == 1),
        nothing(),
    );
    let origin = SimPeer::serving("origin", &chain);
    run.sim.add(&origin);
    run.sim.sync(&origin).await.expect("session");
    run.sim.expect_height(&chain);
    assert_eq!(run.imports().len(), 3);
    expect_fetched_once(&chain[1..], &[&origin]);
    run.sim.expect_untouched("origin", "two deferrals");
}

/// It counts deferrals in a row. After a clean import, a momentum that comes back through a
/// rollback starts over.
#[tokio::test(start_paused = true)]
async fn clean_import_forgets_the_deferral() {
    const LATE: usize = 100;
    let chain = chain_of(2 * MAX_BLOCK_PROCESS + 41, 1);
    let x = hash_at(&chain, LATE);
    let below = chain[..LATE - 1].to_vec();
    let rolled_back = Arc::new(AtomicBool::new(false));
    let done = Arc::clone(&rolled_back);
    let run = Deferring::new(
        &chain[..1],
        WAIT,
        Box::new(move |hash, attempt| hash == x && attempt % 2 == 1),
        // The first import after the retry finds the chain rolled back.
        Box::new(move |chain, _, _| {
            if chain.has(x) && !done.swap(true, Ordering::SeqCst) {
                *chain.canonical.lock() = below.clone();
            }
        }),
    );
    let origin = SimPeer::serving("origin", &chain);
    run.sim.add(&origin);
    run.sim.sync(&origin).await.expect("session");
    assert!(rolled_back.load(Ordering::SeqCst));
    run.sim.expect_height(&chain);
    let deferrals = run
        .imports()
        .iter()
        .filter(|i| i.deferred.is_some())
        .count();
    assert_eq!(deferrals, 2);
    run.sim.expect_untouched("origin", "two deferrals");
}

/// What gossip brings during the wait is not imported again.
#[tokio::test(start_paused = true)]
async fn waiting_momentums_that_became_canonical_are_dropped() {
    let chain = chain_of(9, 1);
    let x = hash_at(&chain, 5);
    let at_import = Arc::new(Mutex::with_rank(Vec::new(), lock_rank::L7));
    let seen = Arc::clone(&at_import);
    let run = Deferring::new(
        &chain[..1],
        WAIT,
        Box::new(move |hash, attempt| hash == x && attempt == 1),
        Box::new(move |_, downloader, _| {
            let window = window(downloader);
            seen.lock().push(window);
        }),
    );
    let origin = SimPeer::serving("origin", &chain);
    run.sim.add(&origin);
    let session = run.start(&origin);
    run.deferred(1).await;
    assert_eq!(importing(&run.sim).2, 5);
    assert!(run.sim.chain.import(&chain[4..6]).1);

    session.await.expect("session task").expect("session");
    run.sim.expect_height(&chain);
    let imports = run.imports();
    assert_eq!(imports.len(), 2);
    let want: Vec<Hash> = chain[6..].iter().map(|dm| dm.momentum.hash).collect();
    assert_eq!(imports[1].hashes, want);
    // Nothing of the two is left behind in the cache.
    assert_eq!(at_import.lock()[1], (1, 3, 0));
    expect_fetched_once(&chain[1..], &[&origin]);
    run.sim.expect_untouched("origin", "deferred import");
}

/// What waits goes back into the cache under the rules of a delivery: the lowest is kept, what is
/// above gives way, and what does not fit is fetched again later.
#[tokio::test(start_paused = true)]
async fn waiting_momentums_keep_to_the_cache_limit() {
    const LATE: usize = 3;
    const FIT: usize = 4;
    let mut chain = chain_of(25, 1);
    for dm in &mut chain[1..] {
        *dm = sized(dm, BLOCK_CACHE_MAX_BYTES / FIT as u64);
    }
    let x = hash_at(&chain, LATE);
    let held = Arc::new(Mutex::with_rank((0, 0, 0), lock_rank::L7));
    let seen = Arc::clone(&held);
    let run = Deferring::new(
        &chain[..1],
        WAIT,
        Box::new(move |hash, attempt| hash == x && attempt == 1),
        // Until more is with the importer than the cache holds, and the cache is full again.
        before_first(x, move |downloader| {
            hold_until(|| {
                let now = window(downloader);
                now.1 > FIT + 1 && now.2 == FIT
            });
            *seen.lock() = window(downloader);
        }),
    );
    let origin = SimPeer::serving("origin", &chain);
    run.sim.add(&origin);
    let session = run.start(&origin);
    run.deferred(1).await;
    let (_, with_importer, cached) = *held.lock();
    assert!(with_importer > FIT + 1 && cached == FIT, "{with_importer}");
    run.sim.expect_height(&chain[..LATE - 1]);

    let kept: Vec<Hash> = chain[LATE - 1..LATE - 1 + FIT]
        .iter()
        .map(|dm| dm.momentum.hash)
        .collect();
    let requests = |hash: &Hash| {
        let all = origin.block_requests();
        all.iter().flatten().filter(|h| *h == hash).count()
    };
    let before: Vec<usize> = kept.iter().map(requests).collect();
    for _ in 0..3 {
        {
            let state = run.sim.downloader.state.lock();
            let cache = &state.session.as_ref().expect("a session").window.cache;
            assert!(cache.bytes() <= BLOCK_CACHE_MAX_BYTES);
            assert_eq!(cache.len(), FIT);
            assert!(kept.iter().all(|hash| cache.contains(hash)));
        }
        tokio::time::sleep(5 * SESSION_TICK).await;
    }

    session.await.expect("session task").expect("session");
    run.sim.expect_height(&chain);
    assert_eq!(kept.iter().map(requests).collect::<Vec<_>>(), before);
    run.sim.expect_untouched("origin", "deferred import");
}

/// The start of a fork that waits for its end cannot be put back in line, so the session ends.
#[tokio::test(start_paused = true)]
async fn deferral_beside_a_staged_fork_ends_the_session() {
    let shared = chain_of(11, 0);
    let ours = grown(&shared, 14, 1);
    let theirs = grown(&shared, 40, 2);
    let (front, behind, staged) = (
        hash_at(&theirs, 21),
        hash_at(&theirs, 22),
        hash_at(&theirs, 24),
    );
    let run = Deferring::new(
        &ours[..20],
        WAIT,
        Box::new(|_, _| true),
        before_first(front, move |downloader| {
            hold_until(|| {
                let state = downloader.state.lock();
                let session = state.session.as_ref();
                session.is_none_or(|s| s.window.importing.contains(&staged))
            });
        }),
    );
    // One momentum first, and three more once the local chain reaches above them.
    let one = blocks_of(&theirs[..21], 1);
    let some = blocks_of(&theirs[..24], usize::MAX);
    let chain = Arc::clone(&run.sim.chain);
    let grown = ours.clone();
    let blocks: BlockReply = Box::new(move |hashes| {
        if hashes.contains(&front) {
            one(hashes)
        } else if hashes.contains(&behind) {
            *chain.canonical.lock() = grown.clone();
            some(hashes)
        } else {
            None
        }
    });
    let origin = SimPeer::new("origin", 51, hashes_of(&theirs), blocks);
    run.sim.add(&origin);

    let start = Instant::now();
    let err = run.sim.sync(&origin).await.expect_err("deferred");
    assert!(err.is_import_deferred(), "{err}");
    assert!(start.elapsed() < WAIT, "waited {:?}", start.elapsed());
    run.sim.expect_height(&ours);
    run.sim.expect_untouched("origin", "deferred import");
}

/// A momentum that waited is still held against the peer that delivered it.
#[tokio::test(start_paused = true)]
async fn waiting_momentums_keep_their_deliverers() {
    let chain = chain_of(301, 1);
    type By = HashMap<Hash, Arc<str>>;
    let batches = Arc::new(Mutex::with_rank(Vec::<By>::new(), lock_rank::L7));
    let log = Arc::clone(&batches);
    let deferred = Arc::new(OnceLock::<usize>::new());
    let which = Arc::clone(&deferred);
    let sim = Sim::with(
        &chain[..1],
        SimOptions {
            import: Arc::new(move |chain, attribution, batch| {
                let hashes = batch.iter().map(|dm| dm.momentum.hash);
                let by: By = hashes.zip(attribution.deliverers.clone()).collect();
                let mixed = by.values().any(|id| *id != attribution.deliverers[0]);
                let mut log = log.lock();
                log.push(by);
                if mixed && which.set(log.len() - 1).is_ok() {
                    let err = ProtocolError::import_deferred(Instant::now(), None);
                    return ImportOutcome {
                        imported: false,
                        failure: Some(ImportFailure {
                            err,
                            momentum: batch[0].momentum.hash,
                            culprit: None,
                        }),
                    };
                }
                drop(log);
                import_into(chain, attribution, batch)
            }),
            ..Default::default()
        },
    );
    let peers = ["origin", "h1", "h2"].map(|id| SimPeer::serving(id, &chain));
    for peer in &peers {
        sim.add(peer);
    }
    sim.sync(&peers[0]).await.expect("session");
    sim.expect_height(&chain);

    let batches = batches.lock().clone();
    let at = *deferred.get().expect("a batch of two peers");
    let mut again = 0;
    for (hash, id) in batches[at + 1..].iter().flatten() {
        if let Some(before) = batches[at].get(hash) {
            assert_eq!(before, id, "deliverer changed");
            again += 1;
        }
    }
    assert_eq!(again, batches[at].len(), "imported again, once");
    let [origin, h1, h2] = &peers;
    expect_fetched_once(&chain[1..], &[origin, h1, h2]);
    for peer in &peers {
        sim.expect_untouched(&peer.id, "deferred import");
    }
}
