//! What a session asks for ahead of the importer: how far, how often twice, and what that costs
//! peers that are slow or count what they are asked for.

use std::ops::Range;
use std::sync::atomic::AtomicUsize;

use tokio::sync::mpsc::{unbounded_channel, UnboundedReceiver, UnboundedSender};
use tokio::time::{sleep, sleep_until, Instant};

use super::cache_test::check;
use super::delivery_test::Fixture;
use super::*;
use crate::downloader::{
    HeaderSlot, Session, BLOCK_CACHE_LIMIT, BLOCK_CACHE_MAX_BYTES, BLOCK_SOFT_TTL,
    BLOCK_THROTTLE_THRESHOLD, HEADER_LOOKAHEAD_CAP, HEADER_WINDOW_PIPELINES, MAX_BLOCK_FETCH,
    MAX_HASH_FETCH, MAX_PEER_MAX_INFLIGHT, MIN_HEADER_LOOKAHEAD, MIN_HEADER_WINDOW_PIPELINES,
    PROMPT_HASH_REPLY, SECOND_REQUEST_SHARE, SOON_SLOTS,
};
use crate::request_budget::{RequestBudget, MAX_PACE_WAIT};

/// The origin and 15 more.
const PEERS: [&str; 16] = [
    "origin", "b", "c", "d", "e", "f", "g", "h", "i", "j", "k", "l", "m", "n", "o", "p",
];

/// Looks for late requests, with an origin that has proved itself.
#[track_caller]
fn expire(f: &Fixture) {
    expire_with(f, true);
}

#[track_caller]
fn expire_with(f: &Fixture, verified: bool) {
    {
        let downloader = &f.sim.downloader;
        let mut state = downloader.state.lock();
        state.session.as_mut().expect("session").origin_verified = verified;
        downloader.expire_block_requests(&mut state, f.clock.now());
    }
    f.window(|window| check(window));
}

/// Runs the scheduler once and returns `(peer, positions)` of every request.
fn schedule(f: &Fixture) -> Vec<(String, Vec<usize>)> {
    let mut state = f.sim.downloader.state.lock();
    state.session.as_mut().expect("session").origin_verified = true;
    let origin = Arc::clone(&state.peers["origin"].peer);
    let jobs = f
        .sim
        .downloader
        .schedule_block_fetches(&mut state, &origin, f.clock.now());
    let window = &state.session.as_ref().expect("session").window;
    let position = |hash: &Hash| (window.queued[hash] - 2) as usize;
    jobs.iter()
        .map(|job| {
            let positions = job.hashes.iter().map(position).collect();
            (job.peer.id().to_string(), positions)
        })
        .collect()
}

/// The positions a second peer is to be asked for.
fn offered(f: &Fixture) -> Vec<usize> {
    let mut positions: Vec<usize> = f.window(|window| {
        let heights = window.hedge.keys().map(|hash| window.queued[hash]);
        heights.map(|height| (height - 2) as usize).collect()
    });
    positions.sort_unstable();
    positions
}

/// A session of `peers` that all have what is queued.
fn all_have_it(queued: usize, peers: &[&'static str]) -> Fixture {
    let f = Fixture::new(queued, peers);
    for id in peers {
        f.sim.add(&SimPeer::silent(id, 1 + queued as u64));
    }
    f
}

/// How long a request may take before it is late, once the origin has answered one.
fn answer_once(f: &Fixture, position: usize) -> Duration {
    f.dispatch("origin", &[position]);
    assert_eq!(f.deliver("origin", &f.pick(&[position])), 1);
    let slow = f.sim.downloader.state.lock().slow_above();
    assert!(slow < BLOCK_SOFT_TTL, "{slow:?}");
    slow
}

const MS: Duration = Duration::from_millis(1);

/// What the importer needs soon is offered to a second peer once a peer that is not slow would
/// have answered, and the rest after [`BLOCK_SOFT_TTL`]. What comes first goes first.
#[tokio::test]
async fn request_needed_soon_is_late_sooner() {
    let far = SOON_SLOTS as usize + 200;
    let f = all_have_it(far + 10, &["origin", "b"]);
    let slow = answer_once(&f, 100);
    f.dispatch("b", &Vec::from_iter(far..far + 10));
    f.clock.advance(slow);
    expire(&f);
    assert_eq!(offered(&f), [] as [usize; 0]);

    f.dispatch("b", &[20, 21]);
    f.dispatch("b", &[10, 11]);
    f.clock.advance(slow - MS);
    expire(&f);
    assert_eq!(offered(&f), [] as [usize; 0]);
    f.clock.advance(MS);
    expire(&f);
    assert_eq!(offered(&f), [10, 11]);

    f.clock.advance(BLOCK_SOFT_TTL - 2 * slow - MS);
    expire(&f);
    assert_eq!(offered(&f), [10, 11]);
    f.clock.advance(MS);
    expire(&f);
    let mut late: Vec<usize> = [10, 11].into_iter().chain(far..far + 10).collect();
    assert_eq!(offered(&f), late);
    f.clock.advance(slow);
    expire(&f);
    late.splice(2..2, [20, 21]);
    assert_eq!(offered(&f), late);
}

/// What was imported while a slow request for it was open is not offered to anybody. It would stay
/// on offer for the rest of the session and take the place of a second request.
#[tokio::test]
async fn imported_momentums_are_not_offered() {
    let f = Fixture::new(4 * MAX_BLOCK_FETCH, &["origin", "b", "c"]);
    let slow = answer_once(&f, 4 * MAX_BLOCK_FETCH - 1);
    let all = Vec::from_iter(0..MAX_BLOCK_FETCH);
    f.dispatch("b", &all);
    f.clock.advance(slow);
    expire(&f);
    assert_eq!(offered(&f), all);

    // The second peer has it all, the slow one brings all but the last after all.
    f.dispatch("c", &all);
    let last = MAX_BLOCK_FETCH - 1;
    assert_eq!(f.deliver("b", &f.pick(&all[..last])), last);
    assert_eq!(f.window(|window| window.take_ready(usize::MAX).len()), last);
    f.clock.advance(BLOCK_SOFT_TTL);
    expire(&f);
    assert_eq!(offered(&f), [last]);

    f.dispatch("origin", &[last]);
    assert_eq!(f.deliver("origin", &f.pick(&[last])), 1);
    f.window(|window| {
        check(window);
        assert!(window.hedge.is_empty(), "{} on offer", window.hedge.len());
    });
}

/// A helper that has nothing, not even what another peer brought and was imported since, leaves
/// nothing behind that the origin would be asked for.
#[tokio::test]
async fn imported_momentums_are_not_asked_for_again() {
    let f = Fixture::new(10, &["origin", "b", "c"]);
    f.dispatch("b", &[0, 1, 2]);
    f.dispatch("c", &[0, 1, 2]);
    assert_eq!(f.deliver("c", &f.pick(&[0, 1])), 2);
    assert_eq!(f.window(|window| window.take_ready(usize::MAX).len()), 2);
    assert_eq!(f.deliver("b", &[]), 0);
    f.window(|window| {
        check(window);
        assert_eq!(Vec::from_iter(&window.retry_on_origin), [&f.hash(2)]);
    });
}

/// The positions `id` was asked for, request by request.
fn asked_of(id: &str, requests: &[(String, Vec<usize>)]) -> Vec<Vec<usize>> {
    let of_peer = requests.iter().filter(|(peer, _)| peer == id);
    of_peer.map(|(_, positions)| positions.clone()).collect()
}

/// Nothing is offered while no other peer could take it. The one peer that has it would be left
/// out, and asked for nothing more until it answers.
#[tokio::test]
async fn nothing_is_offered_to_nobody() {
    let f = Fixture::new(4_000, &["origin"]);
    f.sim.add(&SimPeer::silent("low", 50));
    f.sim.add(&SimPeer::silent("idle", 1_000));
    f.sim.downloader.mark_unproductive("idle");
    f.sim.add(&SimPeer::silent("bad", 1_000));
    f.sim.quarantine.add("bad");
    let slow = answer_once(&f, 3_999);
    let first = asked_of("origin", &schedule(&f));
    assert_eq!(first.len(), MAX_PEER_MAX_INFLIGHT);

    // The first of them takes longer than the others.
    for positions in &first[1..] {
        assert_eq!(f.deliver("origin", &f.pick(positions)), positions.len());
    }
    f.clock.advance(slow);
    expire(&f);
    assert_eq!(offered(&f), [] as [usize; 0]);
    let next = asked_of("origin", &schedule(&f));
    assert_eq!(next.len(), MAX_PEER_MAX_INFLIGHT - 1, "{next:?}");

    // As soon as somebody can take it, it is offered.
    f.sim.add(&SimPeer::silent("new", 1_000));
    expire(&f);
    assert_eq!(offered(&f), first[0]);
    let second = asked_of("new", &schedule(&f));
    assert_eq!(second[0], first[0]);
}

/// A second request holds nothing but what is offered: more could be above what the peer has that
/// is to take it, and nobody would be asked.
#[tokio::test]
async fn second_request_holds_only_what_is_offered() {
    let f = Fixture::new(4_000, &["origin"]);
    f.sim.add(&SimPeer::silent("low", 50));
    let slow = answer_once(&f, 3_999);
    let first = Vec::from_iter(0..40);
    f.dispatch("origin", &first);
    f.clock.advance(slow);
    expire(&f);
    assert_eq!(offered(&f), first);
    let next = schedule(&f);
    assert_eq!(asked_of("low", &next), [first]);
    let more = asked_of("origin", &next);
    assert_eq!(more[0], Vec::from_iter(40..40 + MAX_BLOCK_FETCH));
}

/// What only the origin has does not send what lies before it back to the origin when that is the
/// slow peer, nor keep it from being asked for when the origin has no free slot.
#[tokio::test]
async fn late_request_of_the_origin_goes_to_another_peer() {
    for busy in [false, true] {
        let f = all_have_it(4_000, &["origin", "b", "c"]);
        let slow = answer_once(&f, 3_999);
        let first = Vec::from_iter(0..40);
        f.dispatch("origin", &first);
        if busy {
            for more in 1..MAX_PEER_MAX_INFLIGHT {
                f.dispatch("origin", &[3_000 + more]);
            }
        }
        f.dispatch("c", &Vec::from_iter(40..50));
        assert_eq!(f.deliver("c", &[]), 0);
        assert_eq!(f.window(|window| window.retry_on_origin.len()), 10);
        f.clock.advance(slow);
        expire(&f);
        assert_eq!(offered(&f), first);

        let next = schedule(&f);
        assert!(!next.is_empty(), "nobody is asked, busy: {busy}");
        assert_ne!(next[0].0, "origin", "busy: {busy}");
        assert_eq!(next[0].1, first);
        // The origin gets what only it has, if it can take more.
        let more = asked_of("origin", &next);
        assert_eq!(more.is_empty(), busy, "{more:?}");
        assert!(more.iter().take(1).all(|at| at[0] == 40), "{more:?}");
    }
}

/// Until the origin has proved itself nobody else is asked, so what it is slow with would go to it
/// a second time.
#[tokio::test]
async fn nothing_is_offered_before_the_origin_has_proved_itself() {
    let f = all_have_it(4_000, &["origin", "b"]);
    answer_once(&f, 3_999);
    f.dispatch("origin", &[0, 1]);
    f.clock.advance(BLOCK_SOFT_TTL);
    expire_with(&f, false);
    assert_eq!(offered(&f), [] as [usize; 0]);
    expire_with(&f, true);
    assert_eq!(offered(&f), [0, 1]);
}

/// An empty reply that comes after the origin was asked as the second peer leaves nothing to be
/// asked of the origin: it is on its way from there.
#[tokio::test]
async fn late_empty_reply_does_not_ask_the_origin_again() {
    let f = all_have_it(4_000, &["origin", "b", "c"]);
    let slow = answer_once(&f, 3_999);
    let first = Vec::from_iter(0..40);
    f.dispatch("b", &first);
    f.clock.advance(slow);
    expire(&f);
    assert_eq!(offered(&f), first);
    f.dispatch("origin", &first);
    assert_eq!(f.deliver("b", &[]), 0);
    f.window(|window| {
        check(window);
        assert!(window.retry_on_origin.is_empty());
    });

    f.clock.advance(BLOCK_SOFT_TTL);
    expire(&f);
    assert_eq!(offered(&f), first);
    let next = schedule(&f);
    assert_ne!(next[0].0, "origin");
    assert_eq!(next[0].1, first);
}

/// Peers that take seconds for a reply are waited for longer than [`BLOCK_SOFT_TTL`].
#[tokio::test]
async fn request_is_not_late_when_every_peer_is_slow() {
    let f = Fixture::new(2_000, &["origin", "b"]);
    // Until its time counts for more than the guess it starts with.
    for position in 0..20 {
        f.dispatch("origin", &[position]);
        f.clock.advance(Duration::from_secs(4));
        assert_eq!(f.deliver("origin", &f.pick(&[position])), 1);
    }
    let late = f.sim.downloader.state.lock().late_after();
    assert!((7..=8).contains(&late.as_secs()), "{late:?}");
    f.dispatch("b", &[30, 31]);
    f.clock.advance(late - MS);
    expire(&f);
    assert_eq!(offered(&f), [] as [usize; 0]);
    f.clock.advance(MS);
    expire(&f);
    assert_eq!(offered(&f), [30, 31]);
}

/// When everything is late, asking for all of it twice would make it later still. One request in
/// [`SECOND_REQUEST_SHARE`] is a second one, the next goes out when one of them is answered.
#[tokio::test]
async fn second_requests_are_a_share_of_all() {
    let requests = (PEERS.len() - 2) * MAX_PEER_MAX_INFLIGHT;
    let f = all_have_it(requests * MAX_BLOCK_FETCH, &PEERS);
    answer_once(&f, 0);
    let part = |n: usize| -> Range<usize> {
        let from = n * MAX_BLOCK_FETCH;
        from + usize::from(n == 0)..from + MAX_BLOCK_FETCH
    };
    for n in 0..requests {
        f.dispatch(
            PEERS[2 + n / MAX_PEER_MAX_INFLIGHT],
            &Vec::from_iter(part(n)),
        );
    }
    let share = requests / SECOND_REQUEST_SHARE;
    assert_eq!(share, 7);

    f.clock.advance(BLOCK_SOFT_TTL);
    expire(&f);
    assert_eq!(offered(&f), Vec::from_iter(1..share * MAX_BLOCK_FETCH));
    expire(&f);
    assert_eq!(offered(&f), Vec::from_iter(1..share * MAX_BLOCK_FETCH));

    // Two peers are free, and one of them may take some of it.
    let second = schedule(&f);
    let asked: Vec<usize> = second.iter().flat_map(|(_, at)| at).copied().collect();
    assert!(!asked.is_empty());
    assert_eq!(asked, Vec::from_iter(1..=asked[asked.len() - 1]));
    expire(&f);
    let left = Vec::from_iter(1 + asked.len()..share * MAX_BLOCK_FETCH);
    assert_eq!(offered(&f), left);

    let (peer, positions) = &second[0];
    assert_eq!(f.deliver(peer, &f.pick(positions)), positions.len());
    expire(&f);
    let next = part(share);
    assert_eq!(offered(&f), Vec::from_iter(left[0]..next.end));
}

/// What is on its way counts against the bytes of the cache like what is there, so no momentum
/// arrives only to be turned away and fetched again.
#[tokio::test]
async fn momentums_in_flight_have_room() {
    const BYTES: u64 = 32 * 1024;
    let fit = (BLOCK_CACHE_MAX_BYTES / BYTES) as usize;
    let f = Fixture::new(4 * fit, &PEERS);
    let deliver = |id: &str, positions: &[usize]| {
        let blocks: Vec<Detailed> = positions
            .iter()
            .map(|&at| sized(&f.chain[at], BYTES))
            .collect();
        assert_eq!(f.deliver(id, &blocks), positions.len());
    };
    let first = Vec::from_iter(0..fit / 4);
    f.dispatch("origin", &first);
    deliver("origin", &first);

    let mut here = first.len();
    while here < fit - MAX_BLOCK_FETCH {
        let asked = schedule(&f);
        assert!(!asked.is_empty(), "{here} of {fit}");
        for (id, positions) in &asked {
            assert_eq!(*positions, Vec::from_iter(here..here + positions.len()));
            here += positions.len();
            deliver(id, positions);
        }
        assert!(here <= fit + 1, "{here} of {fit}");
    }
    f.window(|window| {
        assert_eq!(window.cache.len(), here);
        assert!(window.cache.turned_away().is_empty());
    });
}

/// The hash windows in flight grow while the origin answers at once and shrink when it does not.
#[tokio::test]
async fn hash_windows_follow_the_origin() {
    let f = Fixture::new(1, &["origin"]);
    let read = |field: fn(&mut Session) -> usize| {
        let mut state = f.sim.downloader.state.lock();
        field(state.session.as_mut().expect("session"))
    };
    let mut from = 100;
    let mut answer_after = |took: Duration| {
        f.window(|window| {
            window.headers.push_back(HeaderSlot {
                from,
                count: 1,
                sent_at: f.clock.now(),
                expired: false,
            });
        });
        f.clock.advance(took);
        let hashes = [fake_hash(7, from)];
        assert_eq!(f.sim.downloader.deliver_hashes("origin", &hashes), 1);
        from += 1;
        read(|session| session.header_pipelines)
    };
    let (least, most) = (MIN_HEADER_WINDOW_PIPELINES, HEADER_WINDOW_PIPELINES);
    let grown: Vec<usize> = (least..most + 3)
        .map(|_| answer_after(PROMPT_HASH_REPLY))
        .collect();
    let want: Vec<usize> = (least + 1..=most).chain([most; 3]).collect();
    assert_eq!(grown, want);
    let late = PROMPT_HASH_REPLY + MS;
    assert_eq!(
        [(); 3].map(|()| answer_after(late)),
        [most / 2, least, least]
    );
}

/// What a peer was asked for.
enum Asked {
    Hashes(u64, usize),
    Blocks(Vec<Hash>),
}

impl Asked {
    /// What go-zenon-v1 charges for it.
    fn lookups(&self) -> u64 {
        1 + match self {
            Self::Hashes(_, count) => *count as u64,
            Self::Blocks(hashes) => hashes.len() as u64,
        }
    }
}

/// A peer that serves one request after the other, as go-zenon does, each taking its time.
struct InTurn {
    id: &'static str,
    height: u64,
    queue: UnboundedSender<Asked>,
    /// Momentums it was asked for.
    asked: AtomicUsize,
}

/// How long a request takes to serve.
type Serve = Box<dyn Fn(&Asked) -> BoxFuture<'static, ()> + Send + Sync>;

impl InTurn {
    /// Adds a peer with `chain` to `sim`. Every reply arrives `delay` after it was served.
    fn add(
        sim: &Sim,
        id: &'static str,
        chain: &[Detailed],
        delay: Duration,
        serve: Serve,
    ) -> Arc<Self> {
        let (queue, requests) = unbounded_channel();
        let (send, sent) = unbounded_channel();
        let peer = Arc::new(Self {
            id,
            height: chain.len() as u64,
            queue,
            asked: AtomicUsize::new(0),
        });
        tokio::spawn(Self::serve(requests, serve, delay, send));
        let replies = (hashes_of(chain), blocks_of(chain, usize::MAX));
        let downloader = Arc::downgrade(&sim.downloader);
        tokio::spawn(Self::reply(id, sent, replies, downloader));
        sim.downloader
            .register_peer(Arc::clone(&peer) as Arc<dyn SyncPeer>);
        peer
    }

    async fn serve(
        mut requests: UnboundedReceiver<Asked>,
        serve: Serve,
        delay: Duration,
        send: UnboundedSender<(Instant, Asked)>,
    ) {
        while let Some(asked) = requests.recv().await {
            serve(&asked).await;
            let _ = send.send((Instant::now() + delay, asked));
        }
    }

    async fn reply(
        id: &'static str,
        mut sent: UnboundedReceiver<(Instant, Asked)>,
        (hashes, blocks): (HashReply, BlockReply),
        downloader: Weak<Downloader>,
    ) {
        while let Some((at, asked)) = sent.recv().await {
            sleep_until(at).await;
            let Some(downloader) = downloader.upgrade() else {
                return;
            };
            match asked {
                Asked::Hashes(from, count) => {
                    let list = hashes(from, count).expect("a list");
                    downloader.deliver_hashes(id, &list);
                }
                Asked::Blocks(asked) => {
                    let found = blocks(&asked).expect("momentums");
                    downloader.deliver_blocks(id, &found);
                }
            }
        }
    }
}

impl SyncPeer for InTurn {
    fn id(&self) -> &str {
        self.id
    }

    fn height(&self) -> u64 {
        self.height
    }

    fn request_hashes(&self, from: u64, count: usize) -> BoxFuture<'_, Result<(), ProtocolError>> {
        let _ = self.queue.send(Asked::Hashes(from, count));
        Box::pin(async { Ok(()) })
    }

    fn request_blocks(&self, hashes: Vec<Hash>) -> BoxFuture<'_, Result<(), ProtocolError>> {
        self.asked.fetch_add(hashes.len(), Ordering::SeqCst);
        let _ = self.queue.send(Asked::Blocks(hashes));
        Box::pin(async { Ok(()) })
    }
}

/// Notes the most that `read` finds in the session while `sync` runs.
async fn watching<R>(
    sim: &Sim,
    read: fn(&Session) -> usize,
    sync: impl std::future::Future<Output = R>,
) -> (R, usize) {
    let most = Arc::new(AtomicUsize::new(0));
    let watch = {
        let (downloader, most) = (Arc::clone(&sim.downloader), Arc::clone(&most));
        tokio::spawn(async move {
            loop {
                if let Some(session) = &downloader.state.lock().session {
                    most.fetch_max(read(session), Ordering::SeqCst);
                }
                sleep(5 * MS).await;
            }
        })
    };
    let result = sync.await;
    watch.abort();
    (result, most.load(Ordering::SeqCst))
}

/// go-zenon-v1 lets a peer have so many look-ups a second, makes it wait for more, and
/// disconnects it when a wait would not be enough. The only peer of a session is asked for every
/// hash and every momentum, and never has to do that, however late its replies are.
#[tokio::test(start_paused = true)]
async fn origin_that_counts_lookups_is_not_overdrawn() {
    let chain = chain_of(20_001, 1);
    for delay in [20, 1_500, 6_000].map(Duration::from_millis) {
        let sim = Sim::new(&chain[..1]);
        let budget = Arc::new(RequestBudget::new_default("node", None));
        let (overdrawn, longest) = (
            Arc::new(AtomicBool::new(false)),
            Arc::new(AtomicU64::new(0)),
        );
        let serve: Serve = {
            let (overdrawn, longest) = (Arc::clone(&overdrawn), Arc::clone(&longest));
            Box::new(move |asked| {
                let (budget, cost) = (Arc::clone(&budget), asked.lookups());
                let (overdrawn, longest) = (Arc::clone(&overdrawn), Arc::clone(&longest));
                Box::pin(async move {
                    let start = Instant::now();
                    if budget.admit_or_pace(cost, 0).await.is_err() {
                        overdrawn.store(true, Ordering::SeqCst);
                    }
                    let took = start.elapsed().as_millis() as u64;
                    longest.fetch_max(took, Ordering::SeqCst);
                })
            })
        };
        let origin = InTurn::add(&sim, "origin", &chain, delay, serve);
        let sync = sim.downloader.synchronise_with(origin);
        let (result, windows) = watching(&sim, |s| s.window.headers.len(), sync).await;
        result.expect("session");
        sim.expect_height(&chain);
        sim.expect_untouched("origin", "look-ups");
        assert!(!overdrawn.load(Ordering::SeqCst), "{delay:?}");
        let longest = Duration::from_millis(longest.load(Ordering::SeqCst));
        assert!(longest < MAX_PACE_WAIT / 4, "{delay:?}: {longest:?}");
        if delay > PROMPT_HASH_REPLY {
            assert_eq!(windows, MIN_HEADER_WINDOW_PIPELINES, "{delay:?}");
        } else {
            assert!(windows > MIN_HEADER_WINDOW_PIPELINES, "{windows}");
            assert!(!longest.is_zero(), "the budget lasted");
        }
    }
}

/// A peer that sends one momentum every 10 ms, 100 ms away.
fn slow_line(sim: &Sim, id: &'static str, chain: &[Detailed]) -> Arc<InTurn> {
    let serve: Serve = Box::new(|asked| {
        let momentums = match asked {
            Asked::Hashes(..) => 1,
            Asked::Blocks(hashes) => hashes.len() as u32,
        };
        Box::pin(sleep(Duration::from_millis(10) * momentums))
    });
    InTurn::add(sim, id, chain, Duration::from_millis(100), serve)
}

/// A slow line stays in use, alone or as one of several, and most of what it brings is of use:
/// when no peer is faster, a request that takes long is no reason to ask another one.
#[tokio::test(start_paused = true)]
async fn slow_lines_are_used_to_the_full() {
    const N: usize = 6_000;
    let chain = chain_of(N + 1, 1);
    for ids in [
        &["origin"][..],
        &["origin", "b"],
        &["origin", "b", "c", "d"],
    ] {
        let sim = Sim::new(&chain[..1]);
        let peers: Vec<Arc<InTurn>> = ids.iter().map(|id| slow_line(&sim, id, &chain)).collect();
        let start = Instant::now();
        let origin = Arc::clone(&peers[0]);
        let result = sim.downloader.synchronise_with(origin).await;
        result.expect("session");
        sim.expect_height(&chain);
        let took = start.elapsed();
        let ideal = Duration::from_millis(10) * N as u32 / ids.len() as u32;
        assert!(took < ideal * 3 / 2, "{ids:?}: {took:?} for {ideal:?}");
        for id in ids {
            sim.expect_untouched(id, "slow line");
        }
        let asked: usize = peers.iter().map(|p| p.asked.load(Ordering::SeqCst)).sum();
        let twice = asked - N;
        assert!(twice <= N * 3 / 10, "{ids:?}: {twice} asked for twice");
    }
}

/// One peer took the first request and never answers. The session goes on behind it with a full
/// window, and gets those momentums from another peer in good time.
#[tokio::test(start_paused = true)]
async fn full_window_goes_on_behind_a_silent_peer() {
    let chain = chain_of(2 * BLOCK_THROTTLE_THRESHOLD, 1);
    let sim = Sim::new(&chain[..1]);
    let delay = Duration::from_millis(20);
    let height = chain.len() as u64;
    let peers = ["origin", "b", "c", "d"].map(|id| {
        let (hashes, blocks) = (hashes_of(&chain), blocks_of(&chain, usize::MAX));
        SimPeer::slow(id, height, delay, hashes, blocks)
    });
    let silent = SimPeer::silent("silent", height);
    sim.add(&peers[0]);
    sim.add(&silent);
    for peer in &peers[1..] {
        sim.add(peer);
    }

    let start = Instant::now();
    let sync = sim.sync(&peers[0]);
    let (result, cached) = watching(&sim, |s| s.window.cache.len(), sync).await;
    result.expect("session");
    sim.expect_height(&chain);
    assert!(!silent.block_requests().is_empty());
    let took = start.elapsed();
    assert!(took < BLOCK_SOFT_TTL, "{took:?}");
    assert!(
        (BLOCK_THROTTLE_THRESHOLD..=BLOCK_CACHE_LIMIT).contains(&cached),
        "{cached} cached"
    );
    let all = peers.iter().chain([&silent]);
    let asked: usize = all.flat_map(|p| p.block_requests()).map(|r| r.len()).sum();
    let twice = asked - (chain.len() - 1);
    let silents: usize = silent.block_requests().iter().map(Vec::len).sum();
    assert!(twice <= silents, "{twice} asked for twice, {silents}");
}

/// An origin that proved it can serve the start of its list, and invented the rest, keeps the
/// session busy with no more hashes than fit ahead of an importer that has nothing to do, and
/// its helpers with no more requests than they may have at once.
#[tokio::test(start_paused = true)]
async fn invented_hashes_stay_within_the_first_look_ahead() {
    let chain = chain_of(129, 1);
    let sim = Sim::new(&chain[..1]);
    let hashes: HashReply = {
        let genuine = hashes_of(&chain);
        Box::new(move |from, count| {
            let invented = (from.max(130)..from + count as u64).rev();
            let mut list: Vec<Hash> = invented.map(|height| fake_hash(9, height)).collect();
            list.extend(genuine(from, count)?);
            Some(list)
        })
    };
    let blocks = |chain: &[Detailed]| blocks_of(chain, usize::MAX);
    let delay = Duration::from_millis(20);
    let origin = SimPeer::slow("origin", 1_000_000, delay, hashes, blocks(&chain));
    let helpers = ["b", "c", "d"]
        .map(|id| SimPeer::slow(id, 1_000_000, delay, silent_hashes(), blocks(&chain)));
    sim.add(&origin);
    for helper in &helpers {
        sim.add(helper);
    }
    let sync = sim.sync(&origin);
    let (result, queued) = watching(&sim, |s| s.window.order.len(), sync).await;
    assert!(result.expect_err("nothing to import").is_sync_stalled());
    sim.expect_height(&chain);

    let in_flight = (1 + helpers.len()) * MAX_PEER_MAX_INFLIGHT * MAX_BLOCK_FETCH;
    let most = MIN_HEADER_LOOKAHEAD + 2 * in_flight + MAX_HASH_FETCH;
    assert!(most < HEADER_LOOKAHEAD_CAP);
    assert!(queued <= most, "{queued} queued");
    for helper in &helpers {
        let requests = helper.block_requests().len();
        assert!(requests <= 3 * MAX_PEER_MAX_INFLIGHT, "{requests} requests");
    }
    assert!(sim.dropped.lock().is_empty(), "{:?}", sim.dropped.lock());
}
