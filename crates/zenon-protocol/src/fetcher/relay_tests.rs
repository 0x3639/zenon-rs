//! Gossiped momentums beside the fetch of announced ones: a gossiped one may be an altered copy,
//! and nobody answers for it. Port of the fetcher part of go-zenon-v1
//! `internal/protocol/gossip_relay_test.go`.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, Mutex};

use zenon_common::logs::SaveLogs;

use super::test_util::{call, eventually, hash, momentum, peer, Env};
use super::{Fetched, Refusal, MAX_RELAYED_PER_PEER};
use crate::error::ProtocolError;

/// Holds every import until the test decides how it ends. The receiver gets whether the momentum
/// was requested as each one starts.
fn held_imports() -> (Env, Receiver<bool>, Sender<Result<(), ProtocolError>>) {
    let (started, starts) = channel();
    let (decide, decided) = channel();
    let decided = Mutex::new(decided);
    let e = Env::with_import(Arc::new(move |_, requested| {
        started.send(requested).unwrap();
        decided.lock().unwrap().recv().unwrap()
    }));
    (e, starts, decide)
}

fn altered() -> Result<(), ProtocolError> {
    Err(ProtocolError::msg("altered"))
}

/// A gossiped momentum neither ends the fetch of an announced one with the same hash nor keeps it
/// from starting, until it is imported (`TestUnsolicitedMomentumKeepsAnnouncedFetch`).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn gossiped_momentum_keeps_the_announced_fetch() {
    let (announcer, other) = (&*peer(1), &*peer(2));
    let h = hash(1);
    for imports in [false, true] {
        for announced_first in [true, false] {
            let (e, starts, decide) = held_imports();
            let dm = e.child(h);
            if announced_first {
                e.notify(announcer, &[h]).await;
            }
            e.f.start();
            e.f.enqueue(other, Arc::clone(&dm)).unwrap();
            assert!(!starts.recv().unwrap());
            if !announced_first {
                e.notify(announcer, &[h]).await;
            }
            eventually("the request", || e.rec.calls() == [call(announcer, &[h])]).await;

            decide
                .send(if imports { Ok(()) } else { altered() })
                .unwrap();
            eventually("the end of the import", || {
                e.imported.lock().unwrap().len() + e.relay_failures.lock().unwrap().len() == 1
            })
            .await;
            let (requested, _) = e.filter(announcer, &[dm], &[]).await;
            assert_eq!(
                requested.is_empty(),
                imports,
                "announced first: {announced_first}"
            );
            assert!(e.failures.lock().unwrap().is_empty());
            e.f.stop().await;
        }
    }
}

/// The answer to a request is imported even if it arrives while a gossiped copy is queued, unless
/// that copy turns out to be good (`TestRequestedMomentumIsQueuedBehindUnsolicitedCopy`).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn requested_momentum_is_queued_behind_a_gossiped_copy() {
    let (relay, server) = (&*peer(1), &*peer(2));
    let h = hash(1);
    for good_copy in [false, true] {
        let (e, starts, decide) = held_imports();
        let twice = Err(Refusal::AlreadyQueued);
        let dm = e.child(h);
        e.f.start();
        e.f.enqueue(relay, Arc::clone(&dm)).unwrap();
        assert!(!starts.recv().unwrap());

        e.f.enqueue_requested(server, Arc::clone(&dm)).unwrap();
        assert_eq!(e.f.enqueue(relay, Arc::clone(&dm)), twice);
        assert_eq!(e.f.enqueue_requested(relay, Arc::clone(&dm)), twice);
        assert_eq!(e.notify(&peer(3), &[h]).await, 0, "a third fetch");
        if good_copy {
            e.mark_known(h);
        } else {
            decide.send(altered()).unwrap();
            assert!(starts.recv().unwrap());
            // It is still known while the requested copy is imported.
            assert_eq!(e.f.enqueue(relay, Arc::clone(&dm)), twice);
        }
        decide.send(Ok(())).unwrap();
        eventually("the import", || !e.imported.lock().unwrap().is_empty()).await;

        // Whatever comes next finds the momentum out of the queue, imported once.
        let next = momentum(12, h, hash(2));
        e.f.enqueue_requested(server, next).unwrap();
        assert!(starts.recv().unwrap());
        decide.send(Ok(())).unwrap();
        eventually("the next import", || {
            *e.imported.lock().unwrap() == [h, hash(2)]
        })
        .await;
        // A momentum leaves the queue only after `on_imported`.
        e.f.stop().await;
        let failed = e.relay_failures.lock().unwrap().clone();
        assert_eq!(failed.is_empty(), good_copy);
        assert!(e.failures.lock().unwrap().is_empty());
        assert!(e.f.inner.state.lock().queued_by_hash.is_empty());
    }
}

/// `TestFetcherCapsUnsolicitedMomentumsPerPeer`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn gossiped_momentums_are_capped_per_peer() {
    let open = Arc::new(AtomicBool::new(true));
    let e = Env::with_import({
        let open = Arc::clone(&open);
        Arc::new(move |_, _| {
            assert!(open.load(Ordering::SeqCst));
            Ok(())
        })
    });
    let (p, other) = (&*peer(1), &*peer(2));
    let child = |i: u64| momentum(20, hash(5_000 + i), hash(1_000 + i));
    for i in 0..MAX_RELAYED_PER_PEER as u64 {
        e.f.enqueue(p, child(i)).unwrap();
    }
    assert_eq!(e.f.enqueue(p, child(100)), Err(Refusal::RelayCap));
    // A refusal takes no place, neither of the momentum nor of its parent.
    e.f.enqueue_requested(p, child(100)).unwrap();
    e.f.enqueue(other, child(101)).unwrap();

    e.f.start();
    eventually("the queue to empty", || e.f.queued_len() == 0).await;
    e.f.enqueue(p, child(102)).unwrap();
    eventually("the imports", || {
        e.imported.lock().unwrap().len() == MAX_RELAYED_PER_PEER + 3
    })
    .await;
    e.f.stop().await;
    let s = e.f.inner.state.lock();
    assert!(s.relayed.is_empty() && s.children.is_empty());
}

/// Any peer may send as many as it likes, whatever is wrong with them, so they write nothing at the
/// level info. go-zenon-v1 has a debug line for one that fails (`relayFailed`).
#[tokio::test]
async fn a_gossiped_momentum_that_fails_is_not_in_the_info_log() {
    let e = Env::with_import(Arc::new(|_, _| altered()));
    let gossiped = Fetched {
        origin: (&*peer(1)).into(),
        detailed: e.child(hash(1)),
        requested: false,
    };
    let ((), logs) = SaveLogs::of(|| e.f.inner.import_one(gossiped));
    assert_eq!(e.relay_failures.lock().unwrap().len(), 1);
    assert!(logs.contains("relayed momentum not imported"), "{logs}");
    assert!(logs.lines().all(|l| l.contains("level=debug")), "{logs}");
}
