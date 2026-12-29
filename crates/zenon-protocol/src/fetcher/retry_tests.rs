//! Announcer failover and reply routing. Port of go-zenon-v1
//! `internal/protocol/fetcher_retry_test.go` and of the filter cases of
//! `fetcher_sync_starvation_test.go`.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use zenon_common::types::Hash;
use zenon_nom::DetailedMomentum;

use super::test_util::{call, hash, hashes, peer, Env};
use super::{
    FetchState, Refusal, FETCH_TIMEOUT, MAX_ANNOUNCERS_PER_HASH, MAX_ANNOUNCES_PER_PEER,
    MAX_PARTIAL_RESENDS, MAX_REQUEST_BATCH,
};
use crate::downloader::MAX_BLOCK_FETCH;
use crate::protocol::SOFT_RESPONSE_LIMIT;

const MS: Duration = Duration::from_millis(1);

fn heights(dms: &[Arc<DetailedMomentum>]) -> Vec<u64> {
    dms.iter().map(|d| d.momentum.height).collect()
}

/// A silent first announcer does not blackhole the hash: once its request times
/// out, the next announcer is asked and its delivery is admitted.
#[tokio::test]
async fn retries_alternate_announcer_after_timeout() {
    let e = Env::new();
    let h = hash(1);
    let (mal, honest) = (&*peer(1), &*peer(2));

    assert_eq!(e.notify(mal, &[h]).await, 1);
    assert_eq!(e.notify(honest, &[h]).await, 0);
    e.rec.expect(&[call(mal, &[h])]);
    e.expect_announcers(h, mal, &[honest]);
    e.expect_announces(1, &[(mal, 1), (honest, 1)]);

    e.clock.advance(FETCH_TIMEOUT - MS);
    e.expire().await;
    e.rec.expect(&[]);
    e.expect_announcers(h, mal, &[honest]);

    e.clock.advance(MS);
    e.expire().await;
    e.rec.expect(&[call(honest, &[h])]);
    e.expect_announcers(h, honest, &[]);
    e.expect_announces(1, &[(honest, 1)]);

    // The silent peer cannot queue itself up again for a hash it failed.
    assert_eq!(e.notify(mal, &[h]).await, 0);
    e.expect_announcers(h, honest, &[]);
    e.expect_announces(1, &[(honest, 1)]);

    // The retry gets a full timeout of its own.
    e.clock.advance(FETCH_TIMEOUT - MS);
    e.expire().await;
    e.rec.expect(&[]);
    e.expect_announcers(h, honest, &[]);

    e.f.enqueue_requested(honest, e.child(h)).unwrap();
    assert_eq!(e.f.queued_len(), 1);
    e.expect_announces(0, &[]);
    e.clock.advance(2 * FETCH_TIMEOUT);
    e.expire().await;
    e.rec.expect(&[]);
}

#[tokio::test]
async fn falls_back_to_remaining_announcer_on_disconnect() {
    let e = Env::new();
    let h = hash(1);
    let (mal, honest, other) = (&*peer(1), &*peer(2), &*peer(3));
    for p in [mal, honest, other] {
        e.notify(p, &[h]).await;
    }
    e.rec.expect(&[call(mal, &[h])]);
    e.expect_announcers(h, mal, &[honest, other]);

    // Dropping an alternate only forgets it.
    e.unregister(other).await;
    e.rec.expect(&[]);
    e.expect_announcers(h, mal, &[honest]);
    e.expect_announces(1, &[(mal, 1), (honest, 1)]);

    // Dropping the asked peer moves on at once; the clock has not moved.
    e.unregister(mal).await;
    e.rec.expect(&[call(honest, &[h])]);
    e.expect_announcers(h, honest, &[]);
    e.expect_announces(1, &[(honest, 1)]);

    e.unregister(mal).await;
    e.unregister(&peer(9)).await;
    e.rec.expect(&[]);
    e.expect_announcers(h, honest, &[]);

    e.f.enqueue_requested(honest, e.child(h)).unwrap();
    e.expect_announces(0, &[]);
}

#[tokio::test]
async fn unreachable_alternate_is_skipped() {
    let e = Env::new();
    let h = hash(1);
    let (a, gone, c) = (&*peer(1), &*peer(2), &*peer(3));
    for p in [a, gone, c] {
        e.notify(p, &[h]).await;
    }
    e.rec.take();

    e.rec.fail_for(gone);
    e.unregister(a).await;
    e.rec.expect(&[call(gone, &[h]), call(c, &[h])]);
    e.expect_announcers(h, c, &[]);
    e.expect_announces(1, &[(c, 1)]);

    // The last announcer dropping forgets the hash.
    e.unregister(c).await;
    e.rec.expect(&[]);
    e.expect_announces(0, &[]);
}

#[tokio::test]
async fn failed_first_request_frees_the_hash() {
    let e = Env::new();
    let h = hash(1);
    let (gone, honest) = (&*peer(1), &*peer(2));
    e.rec.fail_for(gone);
    e.notify(gone, &[h]).await;
    e.expect_announces(0, &[]);
    e.rec.take();

    assert_eq!(e.notify(honest, &[h]).await, 1);
    e.rec.expect(&[call(honest, &[h])]);
}

#[tokio::test]
async fn announcers_per_hash_are_bounded_and_asked_in_order() {
    let e = Env::new();
    let h = hash(1);
    let peers: Vec<String> = (0..3 * MAX_ANNOUNCERS_PER_HASH as u64).map(peer).collect();
    let peers: Vec<&str> = peers.iter().map(String::as_str).collect();
    let (kept, late) = peers.split_at(MAX_ANNOUNCERS_PER_HASH);
    for _ in 0..2 {
        for p in &peers {
            e.notify(p, &[h]).await;
        }
    }
    e.rec.expect(&[call(kept[0], &[h])]);
    e.expect_announcers(h, kept[0], &kept[1..]);
    let held: Vec<(&str, usize)> = kept.iter().map(|&p| (p, 1)).collect();
    e.expect_announces(1, &held);

    for i in 1..kept.len() {
        e.clock.advance(FETCH_TIMEOUT);
        e.expire().await;
        e.rec.expect(&[call(kept[i], &[h])]);
        e.expect_announces(1, &held[i..]);
    }

    // Late announcers cannot extend the chain past the bound.
    for p in late {
        e.notify(p, &[h]).await;
    }
    e.expect_announcers(h, kept[kept.len() - 1], &[]);

    e.clock.advance(FETCH_TIMEOUT);
    e.expire().await;
    e.rec.expect(&[]);
    e.expect_announces(0, &[]);
}

#[tokio::test]
async fn alternates_count_against_the_allowance() {
    let e = Env::new();
    let (heavy, other) = (&*peer(1), &*peer(2));
    let owned = hashes(1_000, MAX_ANNOUNCES_PER_PEER);
    assert_eq!(e.notify(heavy, &owned).await, MAX_ANNOUNCES_PER_PEER);
    let g = hash(1);
    e.notify(other, &[g]).await;
    e.rec.take();

    // `heavy` is at its allowance and is not remembered as an alternate.
    e.notify(heavy, &[g]).await;
    e.expect_announcers(g, other, &[]);
    e.expect_announces(
        MAX_ANNOUNCES_PER_PEER + 1,
        &[(heavy, MAX_ANNOUNCES_PER_PEER), (other, 1)],
    );

    // Dropping it forgets every hash only it announced.
    e.unregister(heavy).await;
    e.rec.expect(&[]);
    e.expect_announces(1, &[(other, 1)]);

    e.notify(heavy, &[g]).await;
    e.expect_announcers(g, other, &[heavy]);
    e.expect_announces(1, &[(other, 1), (heavy, 1)]);
}

#[tokio::test]
async fn delivery_releases_every_announcer() {
    let e = Env::new();
    let h = hash(1);
    let (a, b, c) = (&*peer(1), &*peer(2), &*peer(3));
    for p in [a, b, c] {
        e.notify(p, &[h]).await;
    }
    e.expect_announces(1, &[(a, 1), (b, 1), (c, 1)]);

    // The delivery of any announcer ends the fetch, here of an alternate.
    e.f.enqueue_requested(c, e.child(h)).unwrap();
    e.expect_announces(0, &[]);

    // Announcing the queued momentum records nothing.
    e.notify(b, &[h]).await;
    e.expect_announces(0, &[]);
}

#[tokio::test]
async fn expiry_forgets_hashes_imported_elsewhere() {
    let e = Env::new();
    let h = hash(1);
    e.notify(&peer(1), &[h]).await;
    e.notify(&peer(2), &[h]).await;
    e.rec.take();

    e.mark_known(h);
    e.clock.advance(FETCH_TIMEOUT);
    e.expire().await;
    e.rec.expect(&[]);
    e.expect_announces(0, &[]);
}

/// Every requested momentum of a reply is handed back, in height order, and a
/// run of them on top of the head is admitted even while the node syncs.
#[tokio::test]
async fn filter_routes_requested_momentums_individually() {
    let e = Env::new();
    e.set_synced(false);
    let (hs, dms) = e.chain(4, 1, 0);
    let (mal, honest) = (&*peer(1), &*peer(2));
    e.notify(mal, &hs[..2]).await;
    e.notify(honest, &hs[..2]).await;
    e.rec.expect(&[call(mal, &hs[..2])]);

    // Both expire in one sweep and are asked for in one request.
    e.clock.advance(FETCH_TIMEOUT);
    e.expire().await;
    e.rec.expect(&[call(honest, &hs[..2])]);

    let reply = [&dms[1], &dms[3], &dms[0]].map(Arc::clone);
    let (requested, rest) = e.filter(honest, &reply, &[]).await;
    assert_eq!(heights(&requested), [11, 12]);
    assert_eq!(heights(&rest), [14]);
    for dm in requested {
        e.f.enqueue_requested(honest, dm).unwrap();
    }
    assert_eq!(e.f.queued_len(), 2);
    e.expect_announces(0, &[]);
    e.rec.expect(&[]);

    // Gossip may not extend a queued parent while the node syncs, and a requested
    // momentum that does not connect is refused too.
    let not_synced = Err(Refusal::NotSynced);
    assert_eq!(e.f.enqueue(honest, Arc::clone(&dms[2])), not_synced);
    let unconnected = Arc::clone(&dms[3]);
    assert_eq!(e.f.enqueue_requested(honest, unconnected), not_synced);

    let (requested, rest) = e.filter(honest, &dms[2..], &[]).await;
    assert!(requested.is_empty());
    assert_eq!(heights(&rest), [13, 14]);
}

/// A momentum nobody asked `origin` for is not its delivery, even when another
/// peer is being asked for the hash.
#[tokio::test]
async fn filter_leaves_other_peers_requests_alone() {
    let e = Env::new();
    let (hs, dms) = e.chain(1, 1, 0);
    let (asked, waiting, stranger) = (&*peer(1), &*peer(2), &*peer(3));
    e.notify(asked, &hs).await;
    e.notify(waiting, &hs).await;
    for p in [waiting, stranger] {
        let (requested, rest) = e.filter(p, &dms, &[]).await;
        assert!(requested.is_empty());
        assert_eq!(rest.len(), 1);
    }
    e.expect_announcers(hs[0], asked, &[waiting]);

    // A late answer of a replaced announcer still counts: it was asked.
    e.clock.advance(FETCH_TIMEOUT);
    e.expire().await;
    e.expect_announcers(hs[0], waiting, &[]);
    let (requested, _) = e.filter(asked, &dms, &[]).await;
    assert_eq!(requested.len(), 1);
}

/// Answers a request as `BuildBlocksResponse` does: request order, unknown hashes
/// skipped, cut at the block count or once the body passes the soft limit.
fn serve(dms: &[Arc<DetailedMomentum>], request: &[Hash]) -> Vec<Arc<DetailedMomentum>> {
    let have: HashMap<Hash, _> = dms.iter().map(|d| (d.momentum.hash, d)).collect();
    let mut out = Vec::new();
    let mut body = 0;
    for dm in request.iter().filter_map(|h| have.get(h)) {
        out.push(Arc::clone(dm));
        body += zenon_nom::encode_detailed_momentum(dm).unwrap().len();
        if out.len() >= MAX_BLOCK_FETCH || body > SOFT_RESPONSE_LIMIT {
            break;
        }
    }
    out
}

/// More hashes than a peer returns blocks are asked for in batches it can answer
/// whole.
#[tokio::test]
async fn requests_fit_the_reply_count_cap() {
    let e = Env::new();
    let (hs, dms) = e.chain(200, 1, 0);
    let (p, q) = (&*peer(1), &*peer(2));
    assert_eq!(serve(&dms, &hs).len(), MAX_REQUEST_BATCH);

    assert_eq!(e.notify(p, &hs).await, 200);
    e.notify(q, &hs).await;
    let (first, second) = hs.split_at(MAX_REQUEST_BATCH);
    e.rec.expect(&[call(p, first), call(p, second)]);

    e.deliver(p, &serve(&dms, first)).await;
    e.deliver(p, &serve(&dms, second)).await;
    assert_eq!(e.f.queued_len(), 200);
    e.rec.expect(&[]);
    e.expect_announces(0, &[]);
}

/// The tail of a reply cut at 2 MiB is asked from the same announcer again.
#[tokio::test]
async fn tail_of_a_byte_capped_reply_is_requested_again() {
    let e = Env::new();
    let (hs, dms) = e.chain(10, 1, 600 << 10);
    let (p, q) = (&*peer(1), &*peer(2));
    e.notify(p, &hs).await;
    e.notify(q, &hs).await;
    e.rec.expect(&[call(p, &hs)]);

    let reply = serve(&dms, &hs);
    assert_eq!(reply.len(), 4);
    e.deliver(p, &reply).await;
    e.rec.expect(&[call(p, &hs[4..])]);
    e.expect_announcers(hs[9], p, &[q]);
    e.expect_fetch(hs[9], FetchState::InFlight, 2);

    // The follow-up gets a full timeout of its own.
    e.clock.advance(FETCH_TIMEOUT - MS);
    e.expire().await;
    e.rec.expect(&[]);

    let reply = serve(&dms, &hs[4..]);
    assert_eq!(reply.len(), 4);
    e.deliver(p, &reply).await;
    e.rec.expect(&[call(p, &hs[8..])]);
    e.deliver(p, &serve(&dms, &hs[8..])).await;
    e.rec.expect(&[]);
    assert_eq!(e.f.queued_len(), hs.len());
    e.expect_announces(0, &[]);
}

#[tokio::test]
async fn skipped_hash_waits_for_its_timeout() {
    let e = Env::new();
    let (hs, dms) = e.chain(4, 1, 0);
    let (p, q) = (&*peer(1), &*peer(2));
    e.notify(p, &hs).await;
    e.notify(q, &hs).await;
    e.rec.expect(&[call(p, &hs)]);

    // `p` lacks hs[1] and stops after hs[2]: only the tail is asked again.
    e.deliver(p, &[&dms[0], &dms[2]].map(Arc::clone)).await;
    e.rec.expect(&[call(p, &hs[3..])]);
    e.expect_fetch(hs[1], FetchState::InFlight, 1);
    e.expect_announcers(hs[1], p, &[q]);

    e.deliver(p, &dms[3..]).await;
    e.rec.expect(&[]);

    e.clock.advance(FETCH_TIMEOUT);
    e.expire().await;
    e.rec.expect(&[call(q, &hs[1..2])]);
    e.expect_announcers(hs[1], q, &[]);
}

#[tokio::test]
async fn trickling_announcer_gets_bounded_follow_ups() {
    let e = Env::new();
    let n = MAX_PARTIAL_RESENDS + 3;
    let (hs, dms) = e.chain(n, 1, 0);
    let (p, q) = (&*peer(1), &*peer(2));
    e.notify(p, &hs).await;
    e.notify(q, &hs).await;
    e.rec.expect(&[call(p, &hs)]);

    for i in 0..MAX_PARTIAL_RESENDS {
        e.deliver(p, &dms[i..=i]).await;
        e.rec.expect(&[call(p, &hs[i + 1..])]);
        e.expect_fetch(hs[n - 1], FetchState::InFlight, i as u32 + 2);
    }
    e.deliver(p, &dms[MAX_PARTIAL_RESENDS..=MAX_PARTIAL_RESENDS])
        .await;
    e.rec.expect(&[call(q, &hs[MAX_PARTIAL_RESENDS + 1..])]);
    e.expect_announcers(hs[n - 1], q, &[]);
}

/// A canonical hash neither costs an announcer a unit nor stays tracked.
#[tokio::test]
async fn canonical_hashes_are_not_charged() {
    let e = Env::new();
    let (a, b) = (&*peer(1), &*peer(2));
    let (h, g) = (hash(1), hash(2));
    e.notify(b, &hashes(1_000, MAX_ANNOUNCES_PER_PEER - 1))
        .await;
    e.notify(a, &[h, g]).await;
    e.rec.take();

    // `b` must spend its last unit on g, not on h.
    e.mark_known(h);
    assert_eq!(e.notify(b, &[h, g]).await, 0);
    e.rec.expect(&[]);
    assert!(!e.tracked(&h));
    e.expect_announcers(g, a, &[b]);
    e.expect_announces(
        MAX_ANNOUNCES_PER_PEER,
        &[(a, 1), (b, MAX_ANNOUNCES_PER_PEER)],
    );
}

/// Retries that fail over together are written in announcement order, whatever
/// the map order.
#[tokio::test]
async fn retries_are_written_in_announcement_order() {
    for _ in 0..20 {
        let e = Env::new();
        let hs = hashes(1, 4);
        let (a, b, c) = (&*peer(1), &*peer(2), &*peer(3));
        let to_b = [hs[0], hs[2], hs[3]];
        e.notify(a, &hs).await;
        e.notify(b, &to_b).await;
        e.notify(c, &[hs[1]]).await;
        e.rec.expect(&[call(a, &hs)]);

        e.clock.advance(FETCH_TIMEOUT);
        e.expire().await;
        e.rec.expect(&[call(b, &to_b), call(c, &[hs[1]])]);

        e.unregister(b).await;
        e.rec.expect(&[]);
        e.expect_announces(1, &[(c, 1)]);
    }
}

/// Momentums announced by one peer and delivered to the sync session by another
/// stay with the session, and stop being fetched.
#[tokio::test]
async fn claimed_momentums_are_left_to_the_downloader() {
    let e = Env::new();
    e.set_synced(false);
    let (hs, dms) = e.chain(6, 1, 0);
    let (attacker, origin) = (&*peer(1), &*peer(2));
    assert_eq!(e.notify(attacker, &hs[..4]).await, 4);
    e.rec.expect(&[call(attacker, &hs[..4])]);

    let reply = [0, 1, 2, 4, 5].map(|i: usize| Arc::clone(&dms[i]));
    let claimed = [hs[0], hs[1], hs[2], hs[4]];
    let (requested, rest) = e.filter(origin, &reply, &claimed).await;
    assert!(requested.is_empty());
    assert_eq!(heights(&rest), [16]);
    assert_eq!(e.f.queued_len(), 0);
    e.expect_announces(1, &[(attacker, 1)]);
    e.expect_announcers(hs[3], attacker, &[]);
    e.rec.expect(&[]);
}

#[tokio::test]
async fn unclaimed_announced_momentums_reach_the_fetcher() {
    for claimed in [&[][..], &[hash(99)]] {
        let e = Env::new();
        e.set_synced(false);
        let (hs, dms) = e.chain(4, 1, 0);
        e.notify(&peer(1), &hs).await;
        let (requested, rest) = e.filter(&peer(1), &dms[..2], claimed).await;
        assert_eq!(heights(&requested), [11, 12]);
        assert!(rest.is_empty());
    }
}

#[tokio::test]
async fn claimed_momentum_counts_as_answered() {
    let e = Env::new();
    let (hs, dms) = e.chain(5, 1, 0);
    let (p, q) = (&*peer(1), &*peer(2));
    e.notify(p, &hs).await;
    e.notify(q, &hs).await;
    e.rec.expect(&[call(p, &hs)]);

    // The reply reached hs[2], which the session keeps: only hs[3..] is asked again.
    let (requested, rest) = e.filter(p, &dms[..3], &hs[2..3]).await;
    assert_eq!(heights(&requested), [11, 12]);
    assert!(rest.is_empty());
    e.rec.expect(&[call(p, &hs[3..])]);
    assert!(!e.tracked(&hs[2]));
    e.expect_announcers(hs[4], p, &[q]);
    e.expect_fetch(hs[4], FetchState::InFlight, 2);
}

#[tokio::test]
async fn claimed_momentums_are_not_in_rest() {
    let e = Env::new();
    let (hs, dms) = e.chain(3, 1, 0);
    let (requested, rest) = e.filter(&peer(1), &dms, &hs[1..2]).await;
    assert!(requested.is_empty());
    assert_eq!(heights(&rest), [11, 13]);
}
