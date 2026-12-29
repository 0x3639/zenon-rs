//! Work bounds of `Fetcher::notify`. Port of go-zenon-v1
//! `internal/protocol/fetcher_notify_test.go`. That no store lookup runs under the
//! lock is checked by the fixture in every test.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::channel;
use std::sync::{Arc, Weak};
use std::time::Duration;

use zenon_common::types::Hash;

use super::test_util::{call, hash, hashes, momentum, peer, Env};
use super::{FetchState, Fetcher, FETCH_TIMEOUT, MAX_ANNOUNCERS_PER_HASH, MAX_ANNOUNCES_PER_PEER};
use crate::downloader::MAX_HASH_FETCH;

const MS: Duration = Duration::from_millis(1);

/// Hashes requested from `peer` since the recorder was last emptied, in order.
fn asked(e: &Env, peer: &str) -> Vec<Hash> {
    e.rec.calls_to(peer).concat()
}

/// Gives `p` exactly `n` tracked hashes and forgets how.
async fn hold(e: &Env, p: &str, from: u64, n: usize) {
    assert_eq!(e.notify(p, &hashes(from, n)).await, n);
    e.rec.take();
    e.take_lookups();
}

#[tokio::test]
async fn at_cap_performs_no_store_lookups() {
    let e = Env::new();
    let p = &*peer(1);
    hold(&e, p, 1_000, MAX_ANNOUNCES_PER_PEER).await;

    let known = hashes(20_000, MAX_HASH_FETCH);
    e.known.lock().unwrap().extend(&known);
    for batch in [hashes(10_000, MAX_HASH_FETCH), known] {
        assert_eq!(e.notify(p, &batch).await, 0);
        assert_eq!(e.take_lookups(), 0);
    }
    assert_eq!(e.announced_by(p), MAX_ANNOUNCES_PER_PEER);
    e.rec.expect(&[]);

    // Another peer is not affected.
    assert_eq!(e.notify(&peer(2), &hashes(30_000, 3)).await, 3);
    assert_eq!(e.take_lookups(), 3);
}

#[tokio::test]
async fn lookups_are_bounded_by_the_free_units() {
    let e = Env::new();
    let p = &*peer(1);
    hold(&e, p, 1_000, MAX_ANNOUNCES_PER_PEER - 1).await;
    let batch = hashes(10_000, MAX_HASH_FETCH);
    assert_eq!(e.notify(p, &batch).await, 1);
    assert_eq!(e.take_lookups(), 1);
    e.rec.expect(&[call(p, &batch[..1])]);
    assert_eq!(e.announced_by(p), MAX_ANNOUNCES_PER_PEER);
}

/// Hashes that are queued, already announced by the peer, or have a full list of
/// announcers never reach the store.
#[tokio::test]
async fn tracked_hashes_perform_no_store_lookups() {
    let e = Env::new();
    let (announcer, repeater) = (&*peer(1), &*peer(2));
    let tracked = hashes(1_000, 100);
    e.notify(announcer, &tracked).await;
    let queued = hashes(2_000, 4);
    for (i, h) in (0..).zip(&queued) {
        e.f.enqueue_requested(announcer, momentum(5, hash(3_000 + i), *h))
            .unwrap();
    }
    e.rec.take();
    e.take_lookups();

    let zeros = vec![Hash::ZERO; 2];
    let mixed = [&tracked[..50], &queued, &zeros].concat();
    let free = |p: &'static str, batches: Vec<Vec<Hash>>| {
        let e = &e;
        async move {
            for batch in batches {
                assert_eq!(e.notify(p, &batch).await, 0);
                assert_eq!(e.take_lookups(), 0, "{p}");
            }
        }
    };
    let all = vec![
        tracked.clone(),
        queued.clone(),
        zeros.clone(),
        mixed.clone(),
    ];
    free("peer-1", all.clone()).await;
    free("peer-2", vec![queued.clone(), zeros]).await;

    // Joining a hash another peer announced costs a lookup and a unit each.
    assert_eq!(e.notify(repeater, &tracked).await, 0);
    assert_eq!(e.take_lookups(), tracked.len());
    assert_eq!(e.announced_by(repeater), tracked.len());
    e.expect_announcers(tracked[0], announcer, &[repeater]);
    free("peer-2", all).await;

    let full = hash(4_000);
    for i in 0..MAX_ANNOUNCERS_PER_HASH as u64 {
        e.notify(&peer(100 + i), &[full]).await;
    }
    e.take_lookups();
    free("peer-2", vec![vec![full]]).await;
    assert_eq!(e.announced_by(repeater), tracked.len());
    assert!(asked(&e, repeater).is_empty() && asked(&e, announcer).is_empty());

    // A repeated fresh hash costs one lookup.
    let fresh = hash(9_999);
    let batch = [fresh, tracked[0], fresh, queued[0], fresh];
    e.rec.take();
    assert_eq!(e.notify(repeater, &batch).await, 1);
    assert_eq!(e.take_lookups(), 1);
    e.rec.expect(&[call(repeater, &[fresh])]);
}

/// While one announcement waits for the store, the fetcher keeps working.
#[tokio::test]
async fn store_lookup_does_not_block_the_fetcher() {
    let e = Arc::new(Env::new());
    let slow = hash(42);
    let (entered_tx, entered) = channel();
    let (release, released) = channel::<()>();
    let released = std::sync::Mutex::new(released);
    e.on_lookup(move |h| {
        if h == slow {
            entered_tx.send(()).unwrap();
            released.lock().unwrap().recv().unwrap();
        }
    });
    let blocked = std::thread::spawn({
        let f = Arc::clone(&e.f);
        move || f.notify(&peer(1), &[slow])
    });
    let wait = Duration::from_secs(10);
    entered.recv_timeout(wait).unwrap();

    let (done_tx, done) = channel();
    let other = std::thread::spawn({
        let e = Arc::clone(&e);
        move || {
            assert_eq!(e.f.notify(&peer(2), &[hash(43)]), 1);
            e.f.enqueue_requested(&peer(2), e.child(hash(44))).unwrap();
            assert_eq!(e.f.queued_len(), 1);
            e.f.inner.prune_expired();
            done_tx.send(()).unwrap();
        }
    });
    let progressed = done.recv_timeout(wait);
    release.send(()).unwrap();
    progressed.expect("the fetcher was blocked by the lookup");
    other.join().unwrap();
    assert_eq!(blocked.join().unwrap(), 1);
    assert_eq!(e.announced_by(&peer(1)), 1);
}

/// State that changed during the lookup is checked again before recording.
#[tokio::test]
async fn state_is_checked_again_after_the_lookup() {
    let e = Env::new();
    let (p, rival) = (&*peer(1), &*peer(2));
    let (queued, announced, fresh) = (hash(100), hash(101), hash(102));
    let fired = AtomicBool::new(false);
    let f = Arc::downgrade(&e.f);
    let dm = e.child(queued);
    e.on_lookup(move |_| {
        if !fired.swap(true, Ordering::SeqCst) {
            let f = f.upgrade().unwrap();
            f.enqueue_requested(&peer(2), Arc::clone(&dm)).unwrap();
            assert_eq!(f.notify(&peer(2), &[announced]), 1);
        }
    });

    assert_eq!(e.notify(p, &[queued, announced, fresh]).await, 1);
    e.rec
        .expect(&[call(rival, &[announced]), call(p, &[fresh])]);
    e.expect_announcers(announced, rival, &[p]);
    e.expect_announcers(fresh, p, &[]);
    assert!(!e.tracked(&queued));
    e.expect_announces(2, &[(p, 2), (rival, 1)]);
}

#[tokio::test]
async fn unknown_hashes_are_requested_in_announced_order() {
    let e = Env::new();
    let (p, other) = (&*peer(1), &*peer(2));
    let (canon1, canon2) = (hash(1), hash(2));
    e.mark_known(canon1);
    e.mark_known(canon2);
    let announced = hash(3);
    e.notify(other, &[announced]).await;
    let queued = hash(4);
    e.f.enqueue_requested(other, e.child(queued)).unwrap();
    let u = hashes(11, 3);
    e.rec.take();
    e.take_lookups();

    let batch = [
        Hash::ZERO,
        canon1,
        u[0],
        u[0],
        queued,
        u[1],
        canon2,
        announced,
        u[2],
    ];
    assert_eq!(e.notify(p, &batch).await, 3);
    e.rec.expect(&[call(p, &u)]);
    assert_eq!(e.take_lookups(), 6);
    e.expect_announcers(announced, other, &[p]);
    assert_eq!(e.announced_by(p), 4);
}

#[tokio::test]
async fn canonical_hashes_do_not_use_up_the_free_units() {
    let e = Env::new();
    let p = &*peer(1);
    hold(&e, p, 1_000, MAX_ANNOUNCES_PER_PEER - 4).await;
    let unknown = hashes(6_000, 10);
    let mut batch = Vec::new();
    for (c, u) in hashes(5_000, 10).into_iter().zip(&unknown) {
        e.mark_known(c);
        batch.extend([c, *u]);
    }
    assert_eq!(e.notify(p, &batch).await, 4);
    assert_eq!(asked(&e, p), unknown[..4]);
    assert_eq!(e.announced_by(p), MAX_ANNOUNCES_PER_PEER);
}

#[tokio::test]
async fn failed_request_releases_the_units() {
    let e = Env::new();
    let p = &*peer(1);
    e.rec.fail_for(p);
    e.notify(p, &hashes(1, 5)).await;
    e.expect_announces(0, &[]);
    e.rec.heal(p);
    assert_eq!(e.notify(p, &hashes(1, 5)).await, 5);
}

/// SplitMix64, so the seeded run needs no dependency.
struct Rng(u64);

impl Rng {
    fn below(&mut self, n: usize) -> usize {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        ((z ^ (z >> 31)) % n as u64) as usize
    }
}

/// A model of the announcement rules that walks a message one hash at a time.
#[derive(Default)]
struct Model {
    /// Tracked hash to its announcers, the asked one first.
    announced: HashMap<Hash, Vec<String>>,
    by_peer: HashMap<String, usize>,
    queued: HashSet<Hash>,
}

impl Model {
    fn held(&self, p: &str) -> usize {
        self.by_peer.get(p).copied().unwrap_or(0)
    }

    fn forget(&mut self, h: &Hash) {
        for p in self.announced.remove(h).unwrap_or_default() {
            *self.by_peer.get_mut(&p).unwrap() -= 1;
        }
    }

    fn notify(&mut self, p: &str, hashes: &[Hash], known: &HashSet<Hash>) -> Vec<Hash> {
        let mut out = Vec::new();
        let mut seen = HashSet::new();
        for h in hashes {
            if *h == Hash::ZERO || self.queued.contains(h) {
                continue;
            }
            let announcers = self.announced.get(h);
            if announcers
                .is_some_and(|a| a.iter().any(|x| x == p) || a.len() >= MAX_ANNOUNCERS_PER_HASH)
            {
                continue;
            }
            if self.held(p) >= MAX_ANNOUNCES_PER_PEER {
                break;
            }
            if !seen.insert(*h) {
                continue;
            }
            if known.contains(h) {
                self.forget(h);
                continue;
            }
            if announcers.is_none() {
                out.push(*h);
            }
            *self.by_peer.entry(p.to_owned()).or_insert(0) += 1;
            self.announced.entry(*h).or_default().push(p.to_owned());
        }
        out
    }
}

#[tokio::test]
async fn matches_the_one_hash_at_a_time_model() {
    const PEERS: usize = 4;
    let mut rng = Rng(187);
    let e = Env::new();
    let pool = hashes(1, 4_000);
    for h in pool.iter().step_by(7) {
        e.mark_known(*h);
    }
    let mut model = Model::default();
    let mut parent = 1 << 40;
    let (mut at_cap, mut enqueues, mut sweeps, mut requests, mut joins) = (0, 0, 0, 0, 0);
    for round in 0..2_000 {
        if round % 97 == 96 {
            // Import what is queued, then let every request run out of announcers.
            loop {
                let Some(item) = e.f.inner.state.lock().pop_next() else {
                    break;
                };
                let h = item.detailed.momentum.hash;
                e.f.inner.state.lock().queued_by_hash.remove(&h);
                assert!(model.queued.remove(&h));
                e.mark_known(h);
            }
            assert!(model.queued.is_empty());
            for _ in 0..MAX_ANNOUNCERS_PER_HASH {
                e.clock.advance(FETCH_TIMEOUT);
                e.expire().await;
            }
            e.expect_announces(0, &[]);
            model = Model::default();
            sweeps += 1;
            continue;
        }
        if round % 5 == 4 && !model.announced.is_empty() {
            let mut keys: Vec<Hash> = model.announced.keys().copied().collect();
            keys.sort_unstable_by_key(|h| h.0);
            for h in keys {
                let origin = model.announced[&h][0].clone();
                parent += 1;
                e.f.enqueue_requested(&origin, momentum(2, hash(parent), h))
                    .unwrap();
                model.forget(&h);
                model.queued.insert(h);
                enqueues += 1;
                if rng.below(3) == 0 {
                    break;
                }
            }
            continue;
        }

        let p = peer(rng.below(PEERS) as u64);
        let held = model.held(&p);
        at_cap += usize::from(held >= MAX_ANNOUNCES_PER_PEER);
        // Honest announcements are short.
        let longest = if rng.below(4) == 0 { MAX_HASH_FETCH } else { 8 };
        let batch: Vec<Hash> = (0..=rng.below(longest))
            .map(|_| match rng.below(50) {
                0 => Hash::ZERO,
                _ => pool[rng.below(pool.len())],
            })
            .collect();
        let want = {
            let known = e.known.lock().unwrap();
            model.notify(&p, &batch, &known)
        };
        joins += model.held(&p) - held - want.len();
        e.rec.take();
        assert_eq!(e.notify(&p, &batch).await, want.len(), "round {round}");
        assert_eq!(asked(&e, &p), want, "round {round}");
        assert_eq!(e.rec.calls().len(), e.rec.calls_to(&p).len());
        requests += usize::from(!want.is_empty());

        let (tracked, by_peer) = e.f.announce_state();
        assert_eq!(tracked, model.announced.len(), "round {round}");
        for i in 0..PEERS as u64 {
            let got = by_peer.get(&peer(i)).copied().unwrap_or(0);
            assert_eq!(got, model.held(&peer(i)), "round {round}");
        }
        for (h, announcers) in &model.announced {
            let want = (announcers[0].clone(), announcers[1..].to_vec());
            assert_eq!(e.f.announcers(h), Some(want), "round {round}");
        }
    }
    assert_eq!(e.f.queued_len(), model.queued.len());
    for exercised in [at_cap, enqueues, sweeps, requests, joins] {
        assert!(exercised > 0, "weak run");
    }
}

/// What another caller does to a hash during its lookup decides what it costs:
/// queued for import it costs nothing and the next hash is looked at.
async fn concurrently_claimed(claim: impl Fn(&Fetcher) + Send + Sync + 'static) -> Env {
    let e = Env::new();
    hold(&e, &peer(1), 1_000, MAX_ANNOUNCES_PER_PEER - 1).await;
    let fired = Arc::new(AtomicBool::new(false));
    let f: Weak<Fetcher> = Arc::downgrade(&e.f);
    let claimed = Arc::clone(&fired);
    e.on_lookup(move |h| {
        if h == hash(100) && !fired.swap(true, Ordering::SeqCst) {
            let f = f.upgrade().unwrap();
            // From another thread, so a lock held by the caller would show.
            std::thread::scope(|s| s.spawn(|| claim(&f)).join().unwrap());
        }
    });
    e.notify(&peer(1), &[hash(100), hash(101)]).await;
    assert!(claimed.load(Ordering::SeqCst));
    assert_eq!(e.announced_by(&peer(1)), MAX_ANNOUNCES_PER_PEER);
    e
}

#[tokio::test]
async fn joins_a_hash_announced_during_its_lookup() {
    let e = concurrently_claimed(|f| assert_eq!(f.notify(&peer(2), &[hash(100)]), 1)).await;
    e.expect_announcers(hash(100), &peer(2), &[&peer(1)]);
    assert!(!e.tracked(&hash(101)));
    assert!(asked(&e, &peer(1)).is_empty());
    assert_eq!(e.take_lookups(), 2);
}

#[tokio::test]
async fn continues_past_a_hash_queued_during_its_lookup() {
    let e = concurrently_claimed(|f| {
        let dm = momentum(1, hash(0), hash(100));
        f.enqueue_requested(&peer(2), dm).unwrap();
    })
    .await;
    assert_eq!(asked(&e, &peer(1)), [hash(101)]);
    e.expect_announcers(hash(101), &peer(1), &[]);
    assert!(!e.tracked(&hash(100)));
    assert_eq!(e.take_lookups(), 3);
}

/// At most `MAX_HASH_FETCH` hashes of one call are looked at.
#[tokio::test]
async fn inspects_a_bounded_number_of_hashes() {
    const OVERSIZED: usize = 5_000;
    let known = hashes(100_000, OVERSIZED);
    let p = &*peer(1);
    for (held, lookups) in [
        (MAX_ANNOUNCES_PER_PEER - 1, MAX_HASH_FETCH),
        (0, MAX_HASH_FETCH),
        (MAX_ANNOUNCES_PER_PEER, 0),
    ] {
        let e = Env::new();
        e.known.lock().unwrap().extend(&known);
        hold(&e, p, 1_000, held).await;
        assert_eq!(e.notify(p, &known).await, 0);
        assert_eq!(e.take_lookups(), lookups, "{held} held");
        e.rec.expect(&[]);
    }

    // Only the hashes past the bound are unknown.
    let e = Env::new();
    e.known.lock().unwrap().extend(&known[..MAX_HASH_FETCH]);
    assert_eq!(e.notify(p, &known).await, 0);
    assert_eq!(e.take_lookups(), MAX_HASH_FETCH);
    e.rec.expect(&[]);

    let e = Env::new();
    assert_eq!(e.notify(p, &known).await, MAX_ANNOUNCES_PER_PEER);
    assert_eq!(e.take_lookups(), MAX_ANNOUNCES_PER_PEER);
    assert_eq!(asked(&e, p), known[..MAX_ANNOUNCES_PER_PEER]);
}

/// Expired requests the ticker did not sweep yet do not keep a peer capped.
#[tokio::test]
async fn expired_announces_are_released_at_the_cap() {
    let e = Env::new();
    let p = &*peer(1);
    let half = MAX_ANNOUNCES_PER_PEER / 2;
    hold(&e, p, 1_000, half).await;
    e.clock.advance(Duration::from_secs(3));
    hold(&e, p, 2_000, half).await;

    e.clock.advance(FETCH_TIMEOUT - Duration::from_secs(3) - MS);
    assert_eq!(e.notify(p, &hashes(50_000, 200)).await, 0);
    assert_eq!(e.take_lookups(), 0);

    // Only the first half has expired.
    e.clock.advance(MS);
    assert_eq!(e.notify(p, &hashes(50_000, 200)).await, half);
    assert_eq!(e.take_lookups(), half);
    assert_eq!(e.announced_by(p), MAX_ANNOUNCES_PER_PEER);
    assert!(e.tracked(&hash(2_000)) && !e.tracked(&hash(1_000)));

    e.clock.advance(FETCH_TIMEOUT);
    assert_eq!(e.notify(p, &[hash(60_000)]).await, 1);
    e.expect_announces(1, &[(p, 1)]);
}

#[tokio::test]
async fn expired_announce_does_not_suppress_the_hash() {
    let e = Env::new();
    let (p, rival) = (&*peer(1), &*peer(2));
    e.notify(rival, &[hash(1)]).await;
    e.clock.advance(FETCH_TIMEOUT);
    assert_eq!(e.notify(p, &[hash(1)]).await, 1);
    e.expect_announcers(hash(1), p, &[]);
    assert_eq!(e.announced_by(rival), 0);
}

/// An expired request with an alternate waiting goes to it, whoever notices.
#[tokio::test]
async fn expired_request_found_on_lookup_goes_to_its_alternate() {
    let e = Env::new();
    let (p, silent, alt) = (&*peer(1), &*peer(2), &*peer(3));
    let h = hash(1);
    e.notify(silent, &[h]).await;
    e.notify(alt, &[h]).await;
    e.rec.take();

    e.clock.advance(FETCH_TIMEOUT);
    assert_eq!(e.notify(p, &[h]).await, 0);
    e.expect_announcers(h, alt, &[p]);
    e.rec.expect(&[call(alt, &[h])]);
    assert_eq!(e.announced_by(silent), 0);

    assert_eq!(e.notify(silent, &[h]).await, 0);
    e.expect_announcers(h, alt, &[p]);
}

#[tokio::test]
async fn sweep_at_the_cap_hands_expired_requests_on() {
    let e = Env::new();
    let (p, alt) = (&*peer(1), &*peer(2));
    let held = hashes(1_000, MAX_ANNOUNCES_PER_PEER);
    e.notify(p, &held).await;
    e.notify(alt, &held).await;
    e.rec.take();
    e.take_lookups();

    e.clock.advance(FETCH_TIMEOUT);
    assert_eq!(e.notify(p, &[hash(1)]).await, 1);
    assert_eq!(e.take_lookups(), 1, "the sweep must make no lookup");
    assert_eq!(asked(&e, alt), held);
    e.expect_announces(
        MAX_ANNOUNCES_PER_PEER + 1,
        &[(p, 1), (alt, MAX_ANNOUNCES_PER_PEER)],
    );
    e.expect_announcers(held[0], alt, &[]);
}

/// A failed write rolls back only what its own call recorded.
#[tokio::test]
async fn late_rollback_keeps_the_newer_entry() {
    let e = Arc::new(Env::new());
    let (p, h) = (&*peer(1), hash(1));
    let release = e.rec.gate(p);
    let first = tokio::spawn({
        let e = Arc::clone(&e);
        async move { e.notify(&peer(1), &[hash(1)]).await }
    });
    e.rec.entered().await;

    e.clock.advance(FETCH_TIMEOUT);
    e.expire().await;
    assert!(!e.tracked(&h));
    assert_eq!(e.notify(p, &[h]).await, 1);
    let entry = |e: &Env| {
        let s = e.f.inner.state.lock();
        (s.announces[&h].id, s.announces[&h].since)
    };
    let second = entry(&e);

    release
        .send(Err(crate::error::ProtocolError::msg("send failed")))
        .unwrap();
    e.rec.entered().await;
    release.send(Ok(())).unwrap();
    first.await.unwrap();
    assert_eq!(entry(&e), second);
    e.expect_announcers(h, p, &[]);
    e.expect_fetch(h, FetchState::InFlight, 1);
    assert_eq!(e.rec.calls().len(), 2);
    e.expect_announces(1, &[(p, 1)]);
}

#[tokio::test]
async fn nothing_is_recorded_after_stop() {
    let e = Env::new();
    e.f.stop().await;
    assert_eq!(e.notify(&peer(1), &hashes(1, 5)).await, 0);
    assert_eq!(e.take_lookups(), 0);
    e.rec.expect(&[]);
    e.expect_announces(0, &[]);
}

/// `stop` landing between two rounds of a call undoes the earlier rounds, both
/// the hashes it created and those it joined.
#[tokio::test]
async fn stop_during_a_call_rolls_it_back() {
    let e = Env::new();
    let (p, rival) = (&*peer(1), &*peer(2));
    let held = MAX_ANNOUNCES_PER_PEER - 3;
    hold(&e, p, 1_000, held).await;
    let (new, joined, canon, last) = (hash(10), hash(11), hash(12), hash(13));
    hold(&e, rival, 11, 1).await;
    e.mark_known(canon);

    let f = Arc::downgrade(&e.f);
    let recorded = Arc::new(AtomicBool::new(false));
    let saw = Arc::clone(&recorded);
    e.on_lookup(move |h| {
        if h == last {
            let f = f.upgrade().unwrap();
            let alternates = f.announcers(&joined).unwrap().1;
            saw.store(
                f.announcers(&new).is_some() && alternates == [peer(1)],
                Ordering::SeqCst,
            );
            f.inner.state.lock().stopped = true;
        }
    });
    assert_eq!(e.notify(p, &[new, joined, canon, last]).await, 0);
    assert!(recorded.load(Ordering::SeqCst), "nothing to roll back");
    e.rec.expect(&[]);
    assert!(!e.tracked(&new));
    e.expect_announcers(joined, rival, &[]);
    e.expect_announces(held + 1, &[(p, held), (rival, 1)]);
}

/// Concurrent announcements over overlapping hashes keep the bookkeeping whole.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_calls_keep_the_invariants() {
    const POOL: usize = 1_500;
    let e = Arc::new(Env::new());
    let pool = Arc::new(hashes(1, POOL));
    e.known.lock().unwrap().extend(pool.iter().step_by(5));
    let alternates_seen = Arc::new(AtomicUsize::new(0));
    let tasks: Vec<_> = (0..18u64)
        .map(|i| {
            let (e, pool) = (Arc::clone(&e), Arc::clone(&pool));
            let seen = Arc::clone(&alternates_seen);
            tokio::spawn(async move {
                let p = peer(i / 3);
                let mut rng = Rng(1_000 * i);
                for _ in 0..150 {
                    let longest = if rng.below(10) == 0 {
                        2 * MAX_HASH_FETCH
                    } else {
                        16
                    };
                    let batch: Vec<Hash> = (0..=rng.below(longest))
                        .map(|_| pool[rng.below(POOL)])
                        .collect();
                    match rng.below(11) {
                        0 => e.rec.fail_for(&p),
                        _ => e.rec.heal(&p),
                    }
                    e.notify(&p, &batch).await;
                    if e.f.announcers(&batch[0]).is_some_and(|a| !a.1.is_empty()) {
                        seen.fetch_add(1, Ordering::Relaxed);
                    }
                    match rng.below(40) {
                        0 => e.clock.advance(FETCH_TIMEOUT / 2),
                        1 => e.expire().await,
                        _ => {}
                    }
                }
            })
        })
        .collect();
    for t in tasks {
        t.await.unwrap();
    }
    // Write what the last failover left.
    e.f.inner.drain_sends().await;

    let known = e.known.lock().unwrap();
    let mut requested: HashSet<(String, Hash)> = HashSet::new();
    for c in e.rec.calls() {
        requested.extend(c.hashes.iter().map(|h| (c.peer.clone(), *h)));
    }
    let s = e.f.inner.state.lock();
    let mut counts: HashMap<_, usize> = HashMap::new();
    for (h, entry) in &s.announces {
        assert!(!known.contains(h));
        assert!((1..=entry.peers.len()).contains(&entry.next));
        assert!(entry.peers.len() <= MAX_ANNOUNCERS_PER_HASH);
        let distinct: HashSet<_> = entry.peers.iter().collect();
        assert_eq!(distinct.len(), entry.peers.len());
        for p in &entry.peers[entry.next - 1..] {
            *counts.entry(Arc::clone(p)).or_default() += 1;
        }
        assert_eq!(entry.state, FetchState::InFlight);
        assert!(requested.contains(&(entry.current().to_string(), *h)));
    }
    assert!(s
        .announces_by_peer
        .values()
        .all(|n| (1..=MAX_ANNOUNCES_PER_PEER).contains(n)));
    assert_eq!(counts, s.announces_by_peer.clone().into_iter().collect());
    assert!(alternates_seen.load(Ordering::Relaxed) > 0, "weak run");
}
