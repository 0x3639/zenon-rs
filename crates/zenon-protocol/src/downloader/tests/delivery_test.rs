//! What a `BlocksMsg` and a hash list do to a running session
//! (`downloader_attribution_internal_test.go`).

use std::sync::atomic::{AtomicBool, AtomicUsize};

use tokio::time::Instant;

use super::*;
use crate::clock::SteppedClock;
use crate::downloader::delivery::match_reply;
use crate::downloader::{BlockRequest, HeaderSlot, Session, Window, BLOCK_SOFT_TTL};

/// A session of `peers[0]` with every hash of `chain` queued. No task runs it.
pub(super) struct Fixture {
    pub(super) sim: Sim,
    pub(super) clock: Arc<SteppedClock>,
    pub(super) chain: Vec<Detailed>,
    peers: Vec<&'static str>,
    next_request: AtomicU64,
}

impl Fixture {
    pub(super) fn new(queued: usize, peers: &[&'static str]) -> Self {
        let clock = SteppedClock::new();
        let now = clock.now_fn();
        Self::with_now(queued, peers, clock, now)
    }

    fn with_now(
        queued: usize,
        peers: &[&'static str],
        clock: Arc<SteppedClock>,
        now: NowFn,
    ) -> Self {
        let genesis = chain_of(1, 0);
        let sim = Sim::with(
            &genesis,
            SimOptions {
                now,
                ..Default::default()
            },
        );
        for id in peers {
            sim.add(&SimPeer::silent(id, 1_000));
        }
        let chain = extend(&genesis[0].momentum, queued, 1);
        let fixture = Self {
            sim,
            clock,
            chain,
            peers: peers.to_vec(),
            next_request: AtomicU64::new(1_000),
        };
        fixture.start_session();
        fixture
    }

    fn start_session(&self) {
        let mut window = Window::default();
        for dm in &self.chain {
            assert!(window.queue_hash(dm.momentum.hash, dm.momentum.height));
        }
        let mut state = self.sim.downloader.state.lock();
        state.generation += 1;
        state.session = Some(Session {
            origin: Arc::from(self.peers[0]),
            target: 1_000,
            next_header: 2 + self.chain.len() as u64,
            last_progress: self.clock.now(),
            overlap_counted: false,
            origin_rejected: false,
            origin_gone: false,
            origin_verified: false,
            origin_retry_at: None,
            header_timeouts: 0,
            window,
        });
    }

    /// Records a request to `id` for the momentums at `indexes`, as the session does.
    pub(super) fn dispatch(&self, id: &str, indexes: &[usize]) -> u64 {
        let request = self.next_request.fetch_add(1, Ordering::SeqCst);
        let hashes: Vec<Hash> = indexes.iter().map(|&i| self.hash(i)).collect();
        self.window(|window| {
            for hash in &hashes {
                window.pending.insert(*hash, request);
            }
            window
                .requests
                .entry(Arc::from(id))
                .or_default()
                .push(BlockRequest {
                    id: request,
                    hashes,
                    sent_at: self.clock.now(),
                    hedged: false,
                });
        });
        request
    }

    pub(super) fn window<R>(&self, read: impl FnOnce(&mut Window) -> R) -> R {
        let mut state = self.sim.downloader.state.lock();
        read(&mut state.session.as_mut().expect("session").window)
    }

    pub(super) fn hash(&self, index: usize) -> Hash {
        self.chain[index].momentum.hash
    }

    pub(super) fn pick(&self, indexes: &[usize]) -> Vec<Detailed> {
        indexes
            .iter()
            .map(|&i| Arc::clone(&self.chain[i]))
            .collect()
    }

    pub(super) fn deliver(&self, id: &str, blocks: &[Detailed]) -> usize {
        self.sim.downloader.deliver_blocks(id, blocks).0
    }

    /// `(max_inflight, batch_cap, answered a request before)` of a peer.
    fn limits(&self, id: &str) -> (usize, usize, bool) {
        let state = self.sim.downloader.state.lock();
        let rec = &state.peers[id];
        (
            rec.max_inflight,
            rec.batch_cap,
            rec.last_delivered.is_some(),
        )
    }

    fn origin_rejected(&self) -> bool {
        let state = self.sim.downloader.state.lock();
        state.session.as_ref().expect("session").origin_rejected
    }

    #[track_caller]
    fn expect_cached(&self, index: usize, from: &str, what: &str) {
        self.window(|window| {
            let cached = window.cache.get(&self.hash(index));
            let cached = cached.unwrap_or_else(|| panic!("{what}: momentum {index} not cached"));
            assert_eq!(&*cached.deliverer, from, "{what}: deliverer of {index}");
            assert!(
                Arc::ptr_eq(&cached.dm, &self.chain[index]),
                "{what}: bytes cached for {index}"
            );
        });
    }

    #[track_caller]
    fn expect_not_cached(&self, index: usize, what: &str) {
        let cached = self.window(|window| window.cache.contains(&self.hash(index)));
        assert!(!cached, "{what}: momentum {index} is cached");
    }

    #[track_caller]
    fn expect_pending(&self, index: usize, request: Option<u64>, what: &str) {
        let pending = self.window(|window| window.pending.get(&self.hash(index)).copied());
        assert_eq!(pending, request, "{what}: request for {index}");
    }

    #[track_caller]
    fn expect_in_flight(&self, id: &str, want: usize, what: &str) {
        let got = self.window(|window| window.in_flight(id));
        assert_eq!(got, want, "{what}: requests of {id} in flight");
    }

    #[track_caller]
    fn expect_rejected(&self, id: &str, what: &str) {
        assert_eq!(*self.sim.rejected.lock(), [id], "{what}: rejected peers");
        assert!(self.sim.quarantine.active(id), "{what}: {id} in quarantine");
        assert!(
            self.sim.downloader.unproductive(id),
            "{what}: {id} passed over"
        );
    }
}

/// Momentums nobody asked their sender for are ignored, forged or genuine: they are not cached
/// under a queued hash, do not answer the request of another peer or an unrelated one of the
/// sender, and earn it nothing.
#[tokio::test]
async fn unsolicited_blocks_do_not_poison_queued_hashes() {
    let f = Fixture::new(4, &["origin", "helper", "stranger"]);
    let to_origin = f.dispatch("origin", &[0, 1]);
    let to_helper = f.dispatch("helper", &[2, 3]);

    let unsolicited: [(&str, &str, Vec<Detailed>); 6] = [
        (
            "forged, asked of the origin",
            "stranger",
            vec![forged_header(&f.chain[0])],
        ),
        ("asked of the origin", "stranger", f.pick(&[0, 1])),
        ("asked of the helper", "stranger", f.pick(&[2])),
        (
            "forged, asked of the origin, by the helper",
            "helper",
            vec![forged_header(&f.chain[0])],
        ),
        (
            "asked of the origin, by the helper",
            "helper",
            f.pick(&[0, 1]),
        ),
        ("asked of the helper, by the origin", "origin", f.pick(&[3])),
    ];
    for (what, from, blocks) in unsolicited {
        assert_eq!(f.deliver(from, &blocks), 0, "{what}");
        for i in 0..4 {
            f.expect_not_cached(i, what);
        }
        f.expect_pending(0, Some(to_origin), what);
        f.expect_pending(1, Some(to_origin), what);
        f.expect_pending(2, Some(to_helper), what);
        f.expect_pending(3, Some(to_helper), what);
        f.expect_in_flight("origin", 1, what);
        f.expect_in_flight("helper", 1, what);
        for id in &f.peers {
            f.sim.expect_untouched(id, what);
            assert!(!f.limits(id).2, "{what}: counted for {id}");
        }
    }

    // The helper answers its request and adds a momentum it was not asked for.
    assert_eq!(f.deliver("helper", &f.pick(&[2, 0])), 1);
    f.expect_cached(2, "helper", "helper reply");
    f.expect_not_cached(0, "helper padding");
    f.expect_pending(0, Some(to_origin), "helper padding");
    f.expect_pending(3, None, "left out by the helper");
    f.expect_in_flight("helper", 0, "helper reply");
    f.expect_in_flight("origin", 1, "helper reply");

    assert_eq!(f.deliver("origin", &f.pick(&[0, 1])), 2);
    f.expect_cached(0, "origin", "origin reply");
    f.expect_cached(1, "origin", "origin reply");
    f.expect_in_flight("origin", 0, "origin reply");
    for id in &f.peers {
        f.sim.expect_untouched(id, "genuine replies");
    }
}

/// A momentum that was asked for but is not what its hash names is held against the peer that
/// sent it alone. The reply and what it delivered before are thrown away, its requests can be
/// sent to others, and the origin keeps the session.
#[tokio::test]
async fn forged_helper_block_blames_only_its_deliverer() {
    type Forge = fn(&DetailedMomentum) -> Detailed;
    fn no_height(dm: &DetailedMomentum) -> Detailed {
        let mut momentum = dm.momentum.clone();
        momentum.height = 0;
        Arc::new(DetailedMomentum::new(momentum, dm.account_blocks.clone()))
    }
    let forgeries: [(&str, Forge); 3] = [
        ("header does not hash to the hash", forged_header),
        ("body is not the content", forged_body),
        ("height is zero", no_height),
    ];
    for (what, forge) in forgeries {
        let f = Fixture::new(5, &["origin", "helper"]);
        let to_origin = f.dispatch("origin", &[0, 1]);
        f.dispatch("helper", &[4]);
        assert_eq!(f.deliver("helper", &f.pick(&[4])), 1, "{what}");
        f.expect_cached(4, "helper", what);
        f.dispatch("helper", &[2, 3]);

        let reply = [forge(&f.chain[2]), Arc::clone(&f.chain[3])];
        assert_eq!(f.deliver("helper", &reply), 0, "{what}");
        for i in 2..=4 {
            f.expect_not_cached(i, what);
            f.expect_pending(i, None, what);
        }
        f.expect_in_flight("helper", 0, what);
        f.expect_rejected("helper", what);

        f.sim.expect_untouched("origin", what);
        f.expect_pending(0, Some(to_origin), what);
        f.expect_pending(1, Some(to_origin), what);
        f.expect_in_flight("origin", 1, what);
        assert!(!f.origin_rejected(), "{what}");

        // Whatever it sends now is unsolicited.
        assert_eq!(f.deliver("helper", &f.pick(&[2])), 0, "{what}");
        assert_eq!(f.deliver("origin", &f.pick(&[0, 1])), 2, "{what}");
        f.expect_cached(0, "origin", what);
        f.expect_cached(1, "origin", what);
    }
}

#[tokio::test]
async fn forged_origin_block_ends_the_session() {
    let f = Fixture::new(3, &["origin", "helper"]);
    f.dispatch("origin", &[0, 1]);
    let to_helper = f.dispatch("helper", &[2]);

    let reply = [forged_header(&f.chain[0]), Arc::clone(&f.chain[1])];
    assert_eq!(f.deliver("origin", &reply), 0);
    f.expect_rejected("origin", "forged reply");
    f.sim.expect_untouched("helper", "forged reply");
    f.expect_pending(2, Some(to_helper), "helper request");
    assert!(f.origin_rejected());
}

/// A hash asked of two peers is taken from whichever answers first. The answer of the other
/// changes nothing, and neither is held against anybody.
#[tokio::test]
async fn hedged_hash_is_taken_from_the_first_answer() {
    for slow_first in [true, false] {
        let what = format!("slow peer first: {slow_first}");
        let f = Fixture::new(3, &["origin", "slow", "fast"]);
        f.dispatch("slow", &[1, 2]);
        f.clock.advance(BLOCK_SOFT_TTL);
        let hedge = f.dispatch("fast", &[1, 2]);

        let (first, second) = if slow_first {
            ("slow", "fast")
        } else {
            ("fast", "slow")
        };
        let reply = f.pick(&[1, 2]);
        assert_eq!(f.deliver(first, &reply), 2, "{what}");
        // The hashes are the newer request's: the slow peer does not clear them.
        let left = slow_first.then_some(hedge);
        f.expect_pending(1, left, &what);
        f.expect_pending(2, left, &what);
        assert_eq!(f.deliver(second, &reply), 0, "{what}");
        f.expect_cached(1, first, &what);
        f.expect_cached(2, first, &what);
        f.expect_pending(1, None, &what);
        f.expect_pending(2, None, &what);
        for id in &f.peers {
            f.expect_in_flight(id, 0, &what);
            f.sim.expect_untouched(id, &what);
        }
        assert!(f.limits("slow").2 && f.limits("fast").2, "{what}");
    }
}

/// An empty reply names no hash. With several requests in flight it could answer any of them, so
/// all stay in flight and a full reply to any is still taken.
#[tokio::test]
async fn ambiguous_empty_reply_answers_no_request() {
    let f = Fixture::new(4, &["origin", "helper"]);
    let first = f.dispatch("helper", &[0, 1]);
    let second = f.dispatch("helper", &[2, 3]);

    assert_eq!(f.deliver("helper", &[]), 0);
    f.expect_in_flight("helper", 2, "ambiguous empty reply");
    for (i, request) in [(0, first), (1, first), (2, second), (3, second)] {
        f.expect_pending(i, Some(request), "ambiguous empty reply");
    }
    assert!(f.window(|window| window.retry_on_origin.is_empty()));
    assert_eq!(f.limits("helper").0, 1, "one request at a time from now on");

    // Replies come in any order.
    assert_eq!(f.deliver("helper", &f.pick(&[2, 3])), 2);
    f.expect_cached(2, "helper", "second reply");
    f.expect_in_flight("helper", 1, "second reply");
    f.expect_pending(0, Some(first), "second reply");

    // With one request left an empty reply answers it, and the origin is asked instead.
    assert_eq!(f.deliver("helper", &[]), 0);
    f.expect_in_flight("helper", 0, "empty reply");
    f.expect_pending(0, None, "empty reply");
    f.expect_pending(1, None, "empty reply");
    let retry = f.window(|window| window.retry_on_origin.len());
    assert_eq!(retry, 2);
    for id in &f.peers {
        f.sim.expect_untouched(id, "empty replies");
    }
}

/// A reply is matched by the hashes its momentums claim, before any is hashed, and every hash
/// asked for is checked once however many copies there are.
#[tokio::test]
async fn unsolicited_replies_cost_no_verification() {
    let chain = extend(&Momentum::default(), 8, 1)[1..].to_vec();
    let hash = |i: usize| chain[i].momentum.hash;
    let request = |id, hashes| BlockRequest {
        id,
        hashes,
        sent_at: tokio::time::Instant::now(),
        hedged: false,
    };
    let requests = [
        request(7, vec![hash(2), hash(3)]),
        request(8, vec![hash(4), hash(5)]),
    ];

    let unsolicited = [Arc::clone(&chain[0]), forged_header(&chain[1])];
    assert!(match_reply(&requests, &unsolicited).is_none());
    assert!(match_reply(&[], &chain).is_none());

    // The oldest request named by the reply is the one it answers.
    let mut padded = vec![forged_header(&chain[4]), forged_header(&chain[2])];
    for _ in 0..4 {
        padded.extend(chain.iter().cloned());
    }
    let (id, taken) = match_reply(&requests, &padded).expect("answers a request");
    assert_eq!(id, 7);
    let taken: Vec<Hash> = taken.iter().map(|dm| dm.momentum.hash).collect();
    assert_eq!(taken, [hash(2), hash(3)], "one copy of each");
}

/// The request a reply answers must still be there, in the same session, once its momentums are
/// checked. One made in the meantime does not make an earlier reply asked for.
#[tokio::test]
async fn request_must_outlive_verification() {
    // `deliver_blocks` reads the clock before and after it checks the momentums.
    type Interruption = Box<dyn Fn(&Fixture) -> u64 + Send + Sync>;
    let interruptions: [(&str, Interruption); 2] = [
        (
            "request given up and sent again",
            Box::new(|f: &Fixture| {
                f.window(|window| window.reclaim_requests("helper"));
                f.dispatch("helper", &[2, 3])
            }),
        ),
        (
            "another session",
            Box::new(|f: &Fixture| {
                f.start_session();
                // Even if the very same request is in flight again.
                f.next_request.store(1_000, Ordering::SeqCst);
                f.dispatch("helper", &[2, 3])
            }),
        ),
    ];
    for (what, interrupt) in interruptions {
        let clock = SteppedClock::new();
        let reads = Arc::new(AtomicUsize::new(usize::MAX));
        let fixture: Arc<OnceLock<Fixture>> = Arc::new(OnceLock::new());
        let reissued = Arc::new(AtomicU64::new(0));
        let now: NowFn = {
            let (clock, reads) = (Arc::clone(&clock), Arc::clone(&reads));
            let (fixture, reissued) = (Arc::clone(&fixture), Arc::clone(&reissued));
            Arc::new(move || {
                if reads.load(Ordering::SeqCst) != usize::MAX
                    && reads.fetch_add(1, Ordering::SeqCst) == 1
                {
                    let f = fixture.get().expect("fixture");
                    reissued.store(interrupt(f), Ordering::SeqCst);
                }
                clock.now()
            })
        };
        let f = Fixture::with_now(4, &["origin", "helper"], Arc::clone(&clock), now);
        let _ = fixture.set(f);
        let f = fixture.get().expect("fixture");
        f.dispatch("helper", &[2, 3]);

        reads.store(0, Ordering::SeqCst);
        assert_eq!(f.deliver("helper", &f.pick(&[2, 3])), 0, "{what}");
        reads.store(usize::MAX, Ordering::SeqCst);
        let reissued = reissued.load(Ordering::SeqCst);
        assert!(reissued >= 1_000, "{what}: never interrupted");
        f.expect_not_cached(2, what);
        f.expect_not_cached(3, what);
        f.expect_pending(2, Some(reissued), what);
        f.expect_pending(3, Some(reissued), what);
        f.expect_in_flight("helper", 1, what);
        assert!(!f.limits("helper").2, "{what}: counted for the helper");

        assert_eq!(f.deliver("helper", &f.pick(&[2, 3])), 2, "{what}");
        f.expect_in_flight("helper", 0, what);
    }
}

/// The same for a hash list: the window it answers may be gone, and another one asked for, by the
/// time its hashes are looked up. That one still waits for its own reply.
#[tokio::test]
async fn hash_window_must_outlive_the_lookups() {
    let window = |from, count, sent_at| HeaderSlot {
        from,
        count,
        sent_at,
        expired: false,
    };
    type Interruption = Box<dyn Fn(&mut Window, Instant) + Send + Sync>;
    let interruptions: [(&str, Interruption); 3] = [
        ("gone", Box::new(|w, _| w.headers.clear())),
        (
            "another window",
            Box::new(move |w, at| w.headers = [window(50, 4, at)].into()),
        ),
        (
            "asked for again",
            Box::new(move |w, at| w.headers = [window(6, 4, at + Duration::from_secs(1))].into()),
        ),
    ];
    for (what, interrupt) in interruptions {
        let clock = SteppedClock::new();
        let armed = Arc::new(AtomicBool::new(false));
        let fixture: Arc<OnceLock<Fixture>> = Arc::new(OnceLock::new());
        let now: NowFn = {
            let (clock, armed) = (Arc::clone(&clock), Arc::clone(&armed));
            let fixture = Arc::clone(&fixture);
            // `deliver_hashes` reads the clock once, after the lookups.
            Arc::new(move || {
                if armed.swap(false, Ordering::SeqCst) {
                    let f = fixture.get().expect("fixture");
                    f.window(|window| interrupt(window, clock.now()));
                }
                clock.now()
            })
        };
        let f = Fixture::with_now(4, &["origin"], Arc::clone(&clock), now);
        let _ = fixture.set(f);
        let f = fixture.get().expect("fixture");
        f.window(|w| w.headers = [window(6, 4, clock.now())].into());
        let left = |window: &mut Window| window.headers.iter().map(|slot| slot.from).collect();

        armed.store(true, Ordering::SeqCst);
        let more = extend(&f.chain[3].momentum, 4, 1);
        let hashes: Vec<Hash> = more.iter().rev().map(|dm| dm.momentum.hash).collect();
        assert_eq!(
            f.sim.downloader.deliver_hashes("origin", &hashes),
            0,
            "{what}"
        );
        assert!(!armed.load(Ordering::SeqCst), "{what}: never interrupted");
        let want: &[u64] = match what {
            "gone" => &[],
            "another window" => &[50],
            _ => &[6],
        };
        let left: Vec<u64> = f.window(left);
        assert_eq!(left, want, "{what}");
        f.window(|window| assert_eq!(window.order.len(), 4, "{what}"));
        f.sim.expect_untouched("origin", what);
    }
}

/// The momentums of the session are named in every reply, taken or not, so the caller keeps them
/// from the fetcher: otherwise a peer could announce them and have them imported beside the
/// session.
#[tokio::test]
async fn claims_momentums_of_replies_it_does_not_take() {
    #[track_caller]
    fn expect(
        f: &Fixture,
        what: &str,
        from: &str,
        blocks: &[Detailed],
        added: usize,
        want: &[usize],
    ) {
        let (got, claimed) = f.sim.downloader.deliver_blocks(from, blocks);
        assert_eq!(got, added, "{what}: cached");
        let want: std::collections::HashSet<Hash> = want.iter().map(|&i| f.hash(i)).collect();
        assert_eq!(claimed, want, "{what}: claimed");
    }

    let f = Fixture::new(6, &["origin", "helper", "stranger"]);
    let stray = Arc::clone(&extend(&f.chain[5].momentum, 1, 1)[0]);
    let with_stray = |indexes: &[usize]| {
        let mut blocks = f.pick(indexes);
        blocks.push(Arc::clone(&stray));
        blocks
    };
    f.dispatch("origin", &[0, 1]);
    f.dispatch("helper", &[2, 3]);

    let forged = [
        forged_header(&f.chain[0]),
        Arc::clone(&f.chain[2]),
        Arc::clone(&stray),
    ];
    expect(&f, "nothing in flight", "stranger", &forged, 0, &[0, 2]);
    expect(
        &f,
        "asked for others",
        "helper",
        &with_stray(&[0, 4]),
        0,
        &[0, 4],
    );
    expect(
        &f,
        "none of the session",
        "helper",
        &with_stray(&[]),
        0,
        &[],
    );
    f.expect_in_flight("helper", 1, "unsolicited replies");
    f.sim.expect_untouched("helper", "unsolicited replies");

    let forged = [
        forged_header(&f.chain[2]),
        Arc::clone(&f.chain[3]),
        Arc::clone(&stray),
    ];
    expect(&f, "forged reply", "helper", &forged, 0, &[2, 3]);
    f.expect_rejected("helper", "forged reply");

    expect(
        &f,
        "reply taken",
        "origin",
        &with_stray(&[0, 1]),
        2,
        &[0, 1],
    );
    expect(
        &f,
        "cached already",
        "stranger",
        &f.pick(&[1, 5]),
        0,
        &[1, 5],
    );

    // Handed to the importer they still are the session's.
    let taken = f.window(|window| window.take_ready(2)).len();
    assert_eq!(taken, 2);
    expect(
        &f,
        "being imported",
        "stranger",
        &f.pick(&[0, 1]),
        0,
        &[0, 1],
    );

    f.sim.downloader.state.lock().session = None;
    expect(&f, "no session", "origin", &f.pick(&[0, 1]), 0, &[]);
}

/// Once anybody else can look, a rejected deliverer has no request, no cached momentum and can't
/// be picked.
#[tokio::test]
async fn forger_is_out_before_it_is_disconnected() {
    let f = Fixture::new(6, &["origin", "helper"]);
    f.dispatch("origin", &[0, 1]);
    assert_eq!(f.deliver("origin", &f.pick(&[0, 1])), 2);
    f.dispatch("helper", &[4, 5]);
    assert_eq!(f.deliver("helper", &f.pick(&[4, 5])), 2);
    f.dispatch("helper", &[2, 3]);

    // The quarantine is told first thing after the state lock is released.
    let seen = Arc::new(AtomicBool::new(false));
    let downloader = Arc::clone(&f.sim.downloader);
    let reply = [forged_body(&f.chain[2]), Arc::clone(&f.chain[3])];
    let watcher = {
        let seen = Arc::clone(&seen);
        let rejected = Arc::clone(&f.sim.rejected);
        std::thread::spawn(move || loop {
            {
                let state = downloader.state.lock();
                let window = &state.session.as_ref().expect("session").window;
                let from_helper = window
                    .cache
                    .blocks()
                    .values()
                    .filter(|cached| &*cached.deliverer == "helper")
                    .count();
                let backed_off = state.peers["helper"].unproductive_until.is_some();
                let in_flight = window.in_flight("helper");
                let untouched = (from_helper, backed_off, in_flight) == (2, false, 1);
                let out = (from_helper, backed_off, in_flight) == (0, true, 0);
                assert!(
                    untouched || out,
                    "half out: {from_helper} {backed_off} {in_flight}"
                );
                if out {
                    seen.store(true, Ordering::SeqCst);
                    return;
                }
                assert!(rejected.lock().is_empty(), "told before it was out");
            }
            std::thread::yield_now();
        })
    };
    assert_eq!(f.deliver("helper", &reply), 0);
    watcher.join().expect("watcher");
    assert!(seen.load(Ordering::SeqCst));
    f.expect_cached(0, "origin", "momentums of the origin stay");
    f.expect_cached(1, "origin", "momentums of the origin stay");
    f.expect_rejected("helper", "forged reply");
    f.sim.expect_untouched("origin", "forged reply");
}

/// Limits grow with the hashes answered. More copies of one earn nothing.
#[tokio::test]
async fn duplicate_copies_earn_no_credit() {
    let f = Fixture::new(5, &["origin", "padder", "honest"]);
    f.dispatch("padder", &[0, 1]);
    f.dispatch("honest", &[2, 3]);
    let (max_inflight, batch_cap, _) = f.limits("padder");

    assert_eq!(f.deliver("padder", &f.pick(&[0, 0, 0, 0])), 1);
    assert_eq!(f.limits("padder"), (max_inflight, batch_cap, true));
    f.expect_pending(1, None, "left out");

    assert_eq!(f.deliver("honest", &f.pick(&[2, 3])), 2);
    assert_eq!(f.limits("honest").0, max_inflight + 1);
}

/// Genesis is local. A hash list never queues it, and the copy on the wire, which comes without
/// its content, is ignored rather than taken for a forgery.
#[tokio::test]
async fn genesis_is_never_requested_nor_blamed() {
    let genesis = &chain_of(1, 9)[0];
    let on_wire = {
        let mut momentum = genesis.momentum.clone();
        momentum.content = MomentumContent::default();
        Arc::new(DetailedMomentum::new(momentum, Vec::new()))
    };
    assert!(crate::downloader::delivery::verify_delivered(&on_wire).is_err());

    // In a hash list.
    let f = Fixture::new(0, &["origin"]);
    let next = extend(&genesis.momentum, 2, 1);
    f.window(|window| {
        window.headers.push_back(HeaderSlot {
            from: 1,
            count: 3,
            sent_at: f.clock.now(),
            expired: false,
        });
    });
    let list = [
        next[1].momentum.hash,
        next[0].momentum.hash,
        genesis.momentum.hash,
    ];
    assert_eq!(f.sim.downloader.deliver_hashes("origin", &list), 2);
    let heights: Vec<u64> = f.window(|window| window.order.keys().copied().collect());
    assert_eq!(heights, [2, 3]);
    f.sim.expect_untouched("origin", "genesis in a hash list");

    // In a reply, at worst to a request that names it.
    let f = Fixture::new(2, &["origin", "helper"]);
    let request = f.dispatch("helper", &[0]);
    f.window(|window| {
        window.pending.insert(genesis.momentum.hash, request);
        let requests = window.requests.get_mut("helper").expect("request");
        requests[0].hashes.push(genesis.momentum.hash);
    });
    assert_eq!(f.deliver("helper", &[Arc::clone(&on_wire)]), 0);
    f.expect_in_flight("helper", 1, "genesis alone");
    let reply = [on_wire, Arc::clone(&f.chain[0])];
    assert_eq!(f.deliver("helper", &reply), 1);
    f.expect_cached(0, "helper", "genesis and a momentum");
    assert_eq!(f.window(|window| window.cache.len()), 1);
    for id in &f.peers {
        f.sim.expect_untouched(id, "genesis in a reply");
    }
}
