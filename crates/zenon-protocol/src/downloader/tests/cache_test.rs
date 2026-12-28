//! How much a session caches, and what gives way when that is too much
//! (`downloader_cache_test.go`, `downloader_cache_bytes_test.go`).

use std::collections::{BTreeMap, BTreeSet, HashSet};

use zenon_common::math::WireInt;
use zenon_common::types::AccountHeader;
use zenon_nom::DescendantBlocks;
use zenon_testkit::WyRand;

use super::delivery_test::Fixture;
use super::*;
use crate::downloader::cache::{BlockCache, CachedBlock};
use crate::downloader::{
    HeaderSlot, Window, BLOCK_CACHE_LIMIT, BLOCK_CACHE_MAX_BYTES, BLOCK_SOFT_TTL,
    BLOCK_THROTTLE_THRESHOLD, HEAD_OF_LINE_PRIORITY_SLOTS, MAX_BLOCK_PROCESS,
};

/// Everything a cache promises: its bytes are the sum of what it holds, all it holds is queued at
/// the height it is cached for, and only the next momentum to import may exceed the limit, alone.
///
/// Nothing but queued hashes is on its way, to be asked for again, or offered to a second peer, and
/// what is offered is on its way from the slow peer.
#[track_caller]
pub(super) fn check(window: &Window) {
    let cache = &window.cache;
    let mut sum = 0;
    for (hash, cached) in cache.blocks() {
        assert_eq!(cached.bytes, momentum_bytes(&cached.dm), "size of {hash}");
        assert_eq!(window.queued.get(hash), Some(&cached.height), "{hash}");
        sum += cached.bytes;
    }
    assert_eq!(cache.bytes(), sum, "sum of what is cached");
    let by_height: BTreeMap<u64, Hash> = cache
        .blocks()
        .iter()
        .map(|(hash, c)| (c.height, *hash))
        .collect();
    assert_eq!(cache.by_height(), &by_height);
    let can_be_asked_for = |hash: &Hash| {
        let on_its_way = window.pending.contains_key(hash) && !window.hedge.contains_key(hash);
        !cache.contains(hash) && !on_its_way
    };
    let line = window.order.iter();
    let wanted: BTreeSet<u64> = line
        .filter(|(_, hash)| can_be_asked_for(hash))
        .map(|(height, _)| *height)
        .collect();
    assert_eq!(window.wanted, wanted);
    let known = window.pending.keys().chain(&window.retry_on_origin);
    for hash in known.chain(window.hedge.keys()) {
        assert!(window.queued.contains_key(hash), "{hash} is not queued");
    }
    for hash in &window.retry_on_origin {
        let on_its_way = window.pending.contains_key(hash);
        assert!(!on_its_way, "{hash} is on its way and to be asked for");
    }
    for (hash, slow) in &window.hedge {
        let request = window.pending.get(hash);
        let mut of_slow = window.requests.get(slow).into_iter().flatten();
        assert!(
            of_slow.any(|r| request == Some(&r.id) && r.hashes.contains(hash)),
            "{hash} is not on its way from {slow}"
        );
        assert!(!cache.contains(hash), "{hash} is offered and cached");
    }
    for hash in cache.turned_away().keys() {
        assert!(window.queued.contains_key(hash), "size of unqueued {hash}");
        assert!(!cache.contains(hash), "size of cached {hash}");
    }
    assert!(cache.len() <= BLOCK_CACHE_LIMIT, "{} cached", cache.len());
    if cache.bytes() > BLOCK_CACHE_MAX_BYTES {
        let (_, next) = window.order.first_key_value().expect("queue");
        assert_eq!(cache.len(), 1, "{} bytes cached", cache.bytes());
        assert!(cache.contains(next), "too large and not next in line");
    }
}

/// Has the origin deliver the momentum at `position` with a size of `bytes`.
#[track_caller]
fn deliver(f: &Fixture, position: usize, bytes: u64) {
    f.dispatch("origin", &[position]);
    f.deliver("origin", &[sized(&f.chain[position], bytes)]);
    f.window(|window| check(window));
}

fn positions<'a>(f: &Fixture, hashes: impl IntoIterator<Item = &'a Hash>) -> Vec<usize> {
    let mut found: Vec<usize> = hashes
        .into_iter()
        .map(|hash| {
            let at = f.chain.iter().position(|dm| dm.momentum.hash == *hash);
            at.expect("a momentum of the chain")
        })
        .collect();
    found.sort_unstable();
    found
}

fn cached(f: &Fixture) -> Vec<usize> {
    let hashes: Vec<Hash> = f.window(|w| w.cache.blocks().keys().copied().collect());
    positions(f, &hashes)
}

fn cached_bytes(f: &Fixture) -> u64 {
    f.window(|window| window.cache.bytes())
}

/// The positions that are not asked for until something below them is imported.
fn deferred(f: &Fixture) -> Vec<usize> {
    let hashes: Vec<Hash> = f.window(|window| {
        let have_room = window.head_of_line(u64::MAX);
        let held_back = |hash: &&Hash| !have_room.iter().any(|(_, asked)| asked == *hash);
        let known = window.cache.turned_away().keys();
        known.filter(held_back).copied().collect()
    });
    positions(f, &hashes)
}

/// Hands the front of the queue to the importer.
#[track_caller]
fn take(f: &Fixture, limit: usize) -> Vec<usize> {
    f.window(|window| {
        let taken = window.take_ready(limit);
        check(window);
        taken
    })
    .iter()
    .map(|block| {
        let hash = block.dm.momentum.hash;
        positions(f, [&hash])[0]
    })
    .collect()
}

/// Runs the scheduler once and returns the positions asked for, in order.
#[track_caller]
fn schedule(f: &Fixture) -> Vec<usize> {
    let downloader = &f.sim.downloader;
    let jobs = {
        let mut state = downloader.state.lock();
        state.session.as_mut().expect("session").origin_verified = true;
        let origin = Arc::clone(&state.peers["origin"].peer);
        downloader.schedule_block_fetches(&mut state, &origin, f.clock.now())
    };
    jobs.iter()
        .flat_map(|job| &job.hashes)
        .map(|hash| positions(f, [hash])[0])
        .collect()
}

/// Large momentums that arrive out of order can't pile up, whatever order they arrive in. Those
/// that would be refused again are not asked for.
#[tokio::test]
async fn byte_limit_holds_below_the_count_limits() {
    let last = 299;
    let ascending: Vec<usize> = (1..=last).collect();
    let descending: Vec<usize> = (1..=last).rev().collect();
    for order in [ascending, descending] {
        let f = Fixture::new(last + 1, &["origin"]);
        // The first never arrives.
        for position in order {
            deliver(&f, position, 8 * MIB);
        }
        assert_eq!(cached(&f), Vec::from_iter(1..=8));
        assert_eq!(cached_bytes(&f), BLOCK_CACHE_MAX_BYTES);
        assert_eq!(deferred(&f), Vec::from_iter(9..=last));
    }
}

/// One large momentum may take the place of many, the highest first.
#[tokio::test]
async fn evicts_until_there_is_room() {
    let f = Fixture::new(200, &["origin"]);
    for position in 100..164 {
        deliver(&f, position, MIB);
    }
    assert_eq!(cached(&f), Vec::from_iter(100..164));
    assert_eq!(cached_bytes(&f), BLOCK_CACHE_MAX_BYTES);

    deliver(&f, 5, 20 * MIB + 1);
    let kept: Vec<usize> = [5].into_iter().chain(100..=142).collect();
    assert_eq!(cached(&f), kept);
    assert_eq!(cached_bytes(&f), 63 * MIB + 1);
    assert_eq!(deferred(&f), Vec::from_iter(143..164));
}

/// When giving up everything above would not make room, nothing is given up.
#[tokio::test]
async fn refuses_without_evicting_when_room_cannot_be_made() {
    let f = Fixture::new(100, &["origin"]);
    let even: Vec<usize> = (10..=28).step_by(2).collect();
    for &position in &even {
        deliver(&f, position, 6 * MIB);
    }

    // 24 MiB are above it: 60 - 24 + 40 > 64.
    deliver(&f, 21, 40 * MIB);
    assert_eq!(cached(&f), even);
    assert_eq!(cached_bytes(&f), 60 * MIB);
    assert_eq!(deferred(&f), [21]);

    // One is enough here: 60 - 6 + 9 <= 64.
    deliver(&f, 27, 9 * MIB);
    assert_eq!(cached(&f), [10, 12, 14, 16, 18, 20, 22, 24, 26, 27]);
    assert_eq!(cached_bytes(&f), 63 * MIB);
}

/// A cache with as many momentums as it takes gives up its highest one for a lower one, and
/// refuses one above all it holds. The next one to import always fits.
#[test]
fn count_limit_evicts_the_highest_first() {
    let mut cache = BlockCache::default();
    let dm = &chain_of(1, 0)[0];
    let hash_at = |height: u64| fake_hash(2, height);
    let block_at = |height| CachedBlock {
        dm: Arc::clone(dm),
        deliverer: Arc::from("peer"),
        height,
        bytes: momentum_bytes(dm),
    };
    let mut want = Vec::new();
    for i in 0..BLOCK_CACHE_LIMIT as u64 {
        let height = 10 + 2 * i;
        want.push(height);
        let admitted = cache.admit(hash_at(height), block_at(height), false);
        assert_eq!(admitted, Some(vec![]));
    }
    let mut admit = |height, head_of_line| {
        let admitted = cache.admit(hash_at(height), block_at(height), head_of_line);
        let mut heights: Vec<u64> = cache.blocks().values().map(|block| block.height).collect();
        heights.sort_unstable();
        (admitted.is_some(), heights)
    };
    let highest = want[want.len() - 1];

    assert_eq!(admit(highest + 1, false), (false, want.clone()));
    want.pop();
    want.insert(1, 11);
    assert_eq!(admit(11, false), (true, want.clone()));
    want.pop();
    want.insert(0, 1);
    assert_eq!(admit(1, true), (true, want));
}

/// The next momentum to import takes the room it needs and is then the only one that has to fit.
#[tokio::test]
async fn next_momentum_makes_room_for_itself() {
    let f = Fixture::new(100, &["origin"]);
    for position in 1..=60 {
        deliver(&f, position, MIB);
    }
    deliver(&f, 0, 10 * MIB);
    assert_eq!(cached(&f), Vec::from_iter(0..=54));
    assert_eq!(cached_bytes(&f), BLOCK_CACHE_MAX_BYTES);
    assert_eq!(take(&f, MAX_BLOCK_PROCESS), Vec::from_iter(0..=54));
    assert_eq!(cached_bytes(&f), 0);
}

/// A momentum larger than the whole budget is cached alone once it is next, so it can't stop the
/// sync.
#[tokio::test]
async fn next_momentum_above_the_whole_budget_is_cached_alone() {
    let huge = BLOCK_CACHE_MAX_BYTES + MIB;
    let f = Fixture::new(20, &["origin"]);
    for position in 1..=10 {
        deliver(&f, position, MIB);
    }
    deliver(&f, 0, huge);
    assert_eq!(cached(&f), [0]);
    assert_eq!(cached_bytes(&f), huge);

    // Nothing fits beside it, and it does not give way.
    deliver(&f, 1, MIB);
    assert_eq!(cached(&f), [0]);
    assert_eq!(deferred(&f), Vec::from_iter(1..=10));

    assert_eq!(take(&f, MAX_BLOCK_PROCESS), [0]);
    assert_eq!(deferred(&f), [] as [usize; 0]);
    deliver(&f, 1, MIB);
    assert_eq!(cached(&f), [1]);
}

/// Refused while it was not next in line, such a momentum is asked for again once it is. Until
/// then nothing above it is asked for: it would have to give way.
#[tokio::test]
async fn deferred_momentum_is_requested_once_it_is_next() {
    let huge = BLOCK_CACHE_MAX_BYTES + MIB;
    let f = Fixture::new(4, &["origin"]);
    deliver(&f, 0, MIB);
    deliver(&f, 1, huge);
    assert_eq!(cached(&f), [0]);
    assert_eq!(deferred(&f), [1]);
    assert_eq!(schedule(&f), [] as [usize; 0]);

    assert_eq!(take(&f, MAX_BLOCK_PROCESS), [0]);
    assert_eq!(deferred(&f), [] as [usize; 0]);
    assert_eq!(schedule(&f), [1]);
    deliver(&f, 1, huge);
    assert_eq!(cached(&f), [1]);
    assert_eq!(cached_bytes(&f), huge);
}

/// What counts is the height a momentum is queued at. The height it claims, listed out of place
/// by a lying origin, evicts nothing.
#[tokio::test]
async fn claimed_height_evicts_nothing() {
    let f = Fixture::new(100, &["origin"]);
    // Position 0 of the chain is queued where position 50 belongs, and the other way round.
    f.window(|window| {
        *window = Window::default();
        for (i, dm) in f.chain.iter().enumerate() {
            let listed = match i {
                0 => &f.chain[50],
                50 => &f.chain[0],
                _ => dm,
            };
            assert!(window.queue_hash(listed.momentum.hash, dm.momentum.height));
        }
    });
    deliver(&f, 50, 30 * MIB);

    deliver(&f, 0, 40 * MIB);
    assert_eq!(cached(&f), [50]);
    deliver(&f, 0, 10 * MIB);
    assert_eq!(cached(&f), [0, 50]);
    let height = f.window(|window| window.cache.get(&f.hash(0)).expect("cached").height);
    assert_eq!(height, f.chain[50].momentum.height);

    // One that really is lower still displaces it.
    deliver(&f, 1, 30 * MIB);
    assert_eq!(cached(&f), [1, 50]);
}

/// The bytes stay exact over any mix of deliveries, evictions, refusals and imports, and what
/// goes to the importer is always the front of the queue.
#[tokio::test]
async fn bytes_stay_exact() {
    const QUEUED: usize = 400;
    let f = Fixture::new(QUEUED, &["origin"]);
    let mut rng = WyRand::new(48);
    let mut below = |n: u64| rng.range_u64(0, n - 1);
    let mut imported = 0;
    for _ in 0..3_000 {
        if imported == QUEUED {
            break;
        }
        match below(100) {
            0..8 => {
                let taken = take(&f, 1 + below(MAX_BLOCK_PROCESS as u64) as usize);
                let front = imported..imported + taken.len();
                assert_eq!(taken, Vec::from_iter(front));
                f.window(|window| {
                    for &position in &taken {
                        assert!(window.importing.contains(&f.hash(position)));
                    }
                });
                imported += taken.len();
            }
            // The next one, sometimes far larger than the budget.
            8..12 => {
                let bytes = 4_096 + below(BLOCK_CACHE_MAX_BYTES + 8 * MIB);
                deliver(&f, imported, bytes);
            }
            _ => {
                let position = imported + below((QUEUED - imported) as u64) as usize;
                let before = cached(&f).contains(&position).then(|| cached_bytes(&f));
                deliver(&f, position, 4_096 + below(12 * MIB));
                if let Some(before) = before {
                    assert_eq!(cached_bytes(&f), before, "a second copy changes nothing");
                }
            }
        }
    }
    assert!(imported > 0);

    // Dropping what a peer delivered gives its bytes back and keeps no size.
    f.window(|window| {
        window.drop_from("origin");
        check(window);
        assert_eq!((window.cache.len(), window.cache.bytes()), (0, 0));
    });
}

/// A second momentum under the same hash replaces the first and its size.
#[test]
fn replaced_momentum_gives_its_bytes_back() {
    let mut cache = BlockCache::default();
    let dm = &chain_of(1, 0)[0];
    for bytes in [3 * MIB, 4_096, 7 * MIB + 3] {
        let block = CachedBlock {
            dm: sized(dm, bytes),
            deliverer: Arc::from("peer"),
            height: 1,
            bytes,
        };
        assert_eq!(cache.admit(dm.momentum.hash, block, false), Some(vec![]));
        assert_eq!((cache.len(), cache.bytes()), (1, bytes));
    }
    cache.remove(&dm.momentum.hash);
    assert_eq!((cache.len(), cache.bytes()), (0, 0));
}

fn slot(f: &Fixture, from: u64, count: usize) {
    f.window(|window| {
        window.headers.push_back(HeaderSlot {
            from,
            count,
            sent_at: f.clock.now(),
            expired: false,
        });
    });
}

/// A hash for a height that has another one is not queued, so its momentum is never cached, and a
/// reply of nothing else is neither progress nor a reason to drop the origin.
#[tokio::test]
async fn height_conflicts_are_not_progress() {
    let f = Fixture::new(16, &["origin"]);
    let rivals = extend(&chain_of(1, 0)[0].momentum, 17, 9);
    let newest_first =
        |part: &[Detailed]| -> Vec<Hash> { part.iter().rev().map(|dm| dm.momentum.hash).collect() };
    let last_progress = || {
        let state = f.sim.downloader.state.lock();
        state.session.as_ref().expect("session").last_progress
    };
    let start = last_progress();

    f.clock.advance(Duration::from_secs(10));
    slot(&f, 2, 16);
    let hashes = newest_first(&rivals[..16]);
    assert_eq!(f.sim.downloader.deliver_hashes("origin", &hashes), 0);
    assert_eq!(last_progress(), start);
    f.sim.expect_untouched("origin", "conflicting heights");

    let rival = &rivals[3];
    let now = f.clock.now();
    f.window(|window| window.record_request("origin", 1, &[rival.momentum.hash], now));
    assert_eq!(f.deliver("origin", &[sized(rival, 4 * MIB)]), 0);
    assert_eq!(cached_bytes(&f), 0);

    // One new height is.
    f.clock.advance(Duration::from_secs(1));
    slot(&f, 17, 2);
    let hashes = newest_first(&rivals[15..]);
    assert_eq!(f.sim.downloader.deliver_hashes("origin", &hashes), 1);
    assert_eq!(last_progress(), f.clock.now());
}

/// While enough is cached only positions at the head of the line are asked for, also in a request
/// that starts there.
#[tokio::test]
async fn head_of_line_request_ends_with_the_head_of_the_line() {
    let above = HEAD_OF_LINE_PRIORITY_SLOTS + 200;
    let f = Fixture::new(above + BLOCK_THROTTLE_THRESHOLD, &["origin"]);
    let enough = Vec::from_iter(above..above + BLOCK_THROTTLE_THRESHOLD);
    f.dispatch("origin", &enough);
    assert_eq!(f.deliver("origin", &f.pick(&enough)), enough.len());
    f.dispatch("somebody", &Vec::from_iter(0..500));
    assert_eq!(
        schedule(&f),
        Vec::from_iter(500..HEAD_OF_LINE_PRIORITY_SLOTS)
    );

    // With one less there is room behind them.
    f.window(|window| {
        window.drop_queued(&f.hash(enough[enough.len() - 1]));
        check(window);
    });
    let next = schedule(&f);
    assert_eq!(next.first(), Some(&HEAD_OF_LINE_PRIORITY_SLOTS));
}

/// While the cache has no byte left nothing is asked for, not even at the head of the line: it
/// would have to give way again.
#[tokio::test]
async fn cache_without_room_asks_for_nothing() {
    let f = Fixture::new(HEAD_OF_LINE_PRIORITY_SLOTS + 200, &["origin"]);
    for position in 0..8 {
        deliver(&f, position, 8 * MIB);
    }
    assert_eq!(cached_bytes(&f), BLOCK_CACHE_MAX_BYTES);
    assert_eq!(schedule(&f), [] as [usize; 0]);

    assert_eq!(take(&f, 1), [0]);
    let next = schedule(&f);
    assert_eq!(next.first(), Some(&8));
}

/// Picks what to send of the hashes asked for, or `None` for no reply.
type Pick = Box<dyn Fn(&Window, &[Hash]) -> Option<Vec<Hash>> + Send + Sync>;

/// A peer that answers at once and looks at the cache before and after every reply.
pub(super) struct Watcher {
    id: &'static str,
    height: u64,
    hashes: HashReply,
    blocks: HashMap<Hash, Detailed>,
    pick: Pick,
    downloader: Weak<Downloader>,
    seen: Mutex<Seen>,
}

#[derive(Default)]
struct Seen {
    /// Requests of the scheduler runs so far.
    planned: HashSet<u64>,
    /// What the last run could know would be refused.
    refused: HashSet<Hash>,
    /// Most bytes cached.
    peak: u64,
    /// Something was not asked for because there was no room.
    deferred: bool,
}

impl Watcher {
    pub(super) fn new(
        id: &'static str,
        sim: &Sim,
        chain: &[Detailed],
        hashes: HashReply,
        pick: Pick,
    ) -> Arc<Self> {
        let blocks = chain
            .iter()
            .map(|dm| (dm.momentum.hash, Arc::clone(dm)))
            .collect();
        let watcher = Arc::new(Self {
            id,
            height: chain.len() as u64,
            hashes,
            blocks,
            pick,
            downloader: Arc::downgrade(&sim.downloader),
            seen: Mutex::with_rank(Seen::default(), lock_rank::L7),
        });
        sim.downloader
            .register_peer(Arc::clone(&watcher) as Arc<dyn SyncPeer>);
        watcher
    }

    /// Most bytes the session had cached after a reply of this peer.
    pub(super) fn peak(&self) -> u64 {
        self.seen.lock().peak
    }

    fn with_window<R>(&self, look: impl FnOnce(&Window, &mut Seen) -> R) -> Option<R> {
        let downloader = self.downloader.upgrade()?;
        let state = downloader.state.lock();
        let session = state.session.as_ref()?;
        let mut seen = self.seen.lock();
        Some(look(&session.window, &mut seen))
    }
}

/// The queued hashes whose delivery is certain to be refused: not next in line, and too large to
/// fit beside what is cached below them.
fn certain_refusals(window: &Window) -> HashSet<Hash> {
    let mut below = 0;
    let mut refused = HashSet::new();
    for (at, hash) in window.order.values().enumerate() {
        if let Some(cached) = window.cache.get(hash) {
            below += cached.bytes;
        } else if let Some(bytes) = window.cache.turned_away().get(hash) {
            if at > 0 && below + bytes > BLOCK_CACHE_MAX_BYTES {
                refused.insert(*hash);
            }
        }
    }
    refused
}

impl SyncPeer for Watcher {
    fn id(&self) -> &str {
        self.id
    }

    fn height(&self) -> u64 {
        self.height
    }

    fn request_hashes(&self, from: u64, count: usize) -> BoxFuture<'_, Result<(), ProtocolError>> {
        Box::pin(async move {
            let downloader = self.downloader.upgrade().expect("downloader");
            if let Some(hashes) = (self.hashes)(from, count) {
                downloader.deliver_hashes(self.id, &hashes);
            }
            Ok(())
        })
    }

    fn request_blocks(&self, hashes: Vec<Hash>) -> BoxFuture<'_, Result<(), ProtocolError>> {
        Box::pin(async move {
            let picked = self.with_window(|window, seen| {
                // All requests of one run are planned before the first is answered.
                let request = window.pending[&hashes[0]];
                if !seen.planned.contains(&request) {
                    seen.refused = certain_refusals(window);
                    let requests = &window.requests[self.id];
                    seen.planned.extend(requests.iter().map(|r| r.id));
                }
                for hash in &hashes {
                    assert!(!seen.refused.contains(hash), "no room for {hash} yet");
                }
                (self.pick)(window, &hashes)
            });
            let Some(picked) = picked.flatten() else {
                return Ok(());
            };
            let reply: Vec<Detailed> = picked
                .iter()
                .map(|hash| Arc::clone(&self.blocks[hash]))
                .collect();
            let downloader = self.downloader.upgrade().expect("downloader");
            downloader.deliver_blocks(self.id, &reply);
            self.with_window(|window, seen| {
                check(window);
                seen.peak = seen.peak.max(window.cache.bytes());
                seen.deferred |= !certain_refusals(window).is_empty();
            });
            Ok(())
        })
    }
}

/// Syncs 64 momentums of which 7 fit in the cache. `pick` sends some of what is asked for.
async fn sync_large_momentums(pick: Pick) {
    let mut chain = chain_of(65, 1);
    for dm in &mut chain[1..] {
        *dm = sized(dm, 9 * MIB);
    }
    let sim = Sim::new(&chain[..1]);
    let origin = Watcher::new("origin", &sim, &chain, hashes_of(&chain), pick);

    let start = tokio::time::Instant::now();
    let session = sim.downloader.synchronise_with(Arc::clone(&origin) as _);
    session.await.expect("session");
    sim.expect_height(&chain);
    sim.expect_untouched("origin", "large momentums");
    assert!(start.elapsed() < BLOCK_SOFT_TTL, "waited for a time limit");
    let peak = origin.peak();
    assert!((1..=BLOCK_CACHE_MAX_BYTES).contains(&peak), "peak {peak}");
    assert!(origin.seen.lock().deferred, "everything had room");
}

/// A chain of momentums that only fit a few at a time syncs without a stall. No more than the
/// budget is cached, and nothing is asked for that is certain to be refused again.
#[tokio::test(start_paused = true)]
async fn syncs_large_momentums_within_the_budget() {
    sync_large_momentums(Box::new(|_, hashes| Some(hashes.to_vec()))).await;
}

/// The same from a peer that sends one momentum per reply, as one of that size does, and holds
/// the next one back for a while.
#[tokio::test(start_paused = true)]
async fn syncs_large_momentums_from_partial_replies() {
    const HELD_BACK: u64 = 12;
    let held_back = Arc::new(AtomicU64::new(0));
    let count = Arc::clone(&held_back);
    sync_large_momentums(Box::new(move |window, hashes| {
        let next = window.order.first_key_value().map(|(_, hash)| *hash);
        let hold =
            next == Some(hashes[0]) && hashes.len() > 1 && count.load(Ordering::SeqCst) < HELD_BACK;
        if hold {
            count.fetch_add(1, Ordering::SeqCst);
        }
        Some(vec![hashes[usize::from(hold)]])
    }))
    .await;
    assert_eq!(held_back.load(Ordering::SeqCst), HELD_BACK);
}

fn momentum_with(edit: impl FnOnce(&mut DetailedMomentum)) -> u64 {
    let mut dm = DetailedMomentum::new(Momentum::default(), Vec::new());
    edit(&mut dm);
    momentum_bytes(&dm)
}

/// Payloads count wherever a peer can put them, also where no hash covers them.
#[test]
fn estimate_counts_every_payload() {
    let empty = momentum_with(|_| ());
    assert_eq!(empty, 512);
    type Edit = fn(&mut DetailedMomentum);
    let cases: [(&str, u64, Edit); 9] = [
        ("signature", 4 * MIB, |dm| {
            dm.momentum.signature = vec![0; 4 << 20];
        }),
        ("key", MIB, |dm| dm.momentum.public_key = vec![0; 1 << 20]),
        ("data", 3, |dm| dm.momentum.data = vec![0; 3]),
        ("content", 2 * 64, |dm| {
            dm.momentum.content = MomentumContent(vec![AccountHeader::default(); 2]);
        }),
        ("account-blocks", 2 * 520, |dm| {
            dm.account_blocks = vec![AccountBlock::default(), AccountBlock::default()];
        }),
        ("signature of an account-block", 520 + 5, |dm| {
            dm.account_blocks = vec![AccountBlock {
                signature: vec![0; 5],
                ..Default::default()
            }];
        }),
        ("oversized amount", 520 + 100, |dm| {
            dm.account_blocks = vec![AccountBlock {
                amount: WireInt::Oversized {
                    neg: false,
                    mag_be: vec![1; 100].into(),
                },
                ..Default::default()
            }];
        }),
        ("spare room for content", 9 * 64, |dm| {
            dm.momentum.content = MomentumContent(Vec::with_capacity(9));
        }),
        ("spare room for account-blocks", 5 * 520, |dm| {
            dm.account_blocks = Vec::with_capacity(5);
        }),
    ];
    for (what, bytes, edit) in cases {
        assert_eq!(momentum_with(edit) - empty, bytes, "{what}");
    }
}

/// `depth` account-blocks, each a descendant of the one before, the last carrying `last`.
fn nested(depth: usize, last: AccountBlock) -> AccountBlock {
    (1..depth).fold(last, |inner, _| AccountBlock {
        descendant_blocks: DescendantBlocks(vec![AccountBlock::default(), inner]),
        ..Default::default()
    })
}

/// Descendants count at every depth, and one far deeper than the stack would take is no danger.
#[test]
fn estimate_walks_descendants_without_recursion() {
    for depth in 1..=5 {
        let last = AccountBlock {
            data: vec![0; 1 << 10],
            public_key: vec![0; 512 << 10],
            signature: vec![0; 2 << 20],
            ..Default::default()
        };
        let bytes = momentum_with(|dm| dm.account_blocks = vec![nested(depth, last)]);
        let blocks = 2 * depth as u64 - 1;
        assert_eq!(
            bytes,
            512 + blocks * 520 + (1 << 10) + (512 << 10) + 2 * MIB
        );
    }

    const DEPTH: usize = 50_000;
    let deep = nested(DEPTH, AccountBlock::default());
    let small_stack = std::thread::Builder::new().stack_size(64 << 10);
    let walk = move || momentum_with(|dm| dm.account_blocks = vec![deep]);
    let bytes = small_stack.spawn(walk).expect("thread").join();
    assert_eq!(bytes.expect("walk"), 512 + (2 * DEPTH as u64 - 1) * 520);
}
