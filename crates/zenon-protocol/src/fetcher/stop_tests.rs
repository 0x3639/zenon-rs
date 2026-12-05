//! 1:1 port of Go `protocol/fetcher/fetcher_stop_test.go`.

use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

use tokio::sync::{oneshot, Notify};
use tokio::time::Instant;
use zenon_common::types::ZERO_HASH;
use zenon_nom::DetailedMomentum;

use super::test_util::{detailed, new_test_momentum, noop_requester};
use super::Fetcher;
use crate::error::ProtocolError;

/// A blocking gate for synchronous callbacks: records entry (notifying async
/// waiters) and blocks the callback thread until `release` is called.
struct Gate {
    entered: AtomicBool,
    notify: Notify,
    released: (Mutex<bool>, Condvar),
}

impl Gate {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            entered: AtomicBool::new(false),
            notify: Notify::new(),
            released: (Mutex::new(false), Condvar::new()),
        })
    }

    fn enter_and_wait(&self) {
        if !self.entered.swap(true, Ordering::AcqRel) {
            self.notify.notify_waiters();
        }
        let mut released = self.released.0.lock().unwrap();
        while !*released {
            released = self.released.1.wait(released).unwrap();
        }
    }

    fn release(&self) {
        *self.released.0.lock().unwrap() = true;
        self.released.1.notify_all();
    }

    async fn wait_entered(&self, what: &str) {
        tokio::time::timeout(Duration::from_secs(3), async {
            loop {
                let notified = self.notify.notified();
                if self.entered.load(Ordering::Acquire) {
                    return;
                }
                notified.await;
            }
        })
        .await
        .unwrap_or_else(|_| panic!("{what} was not reached"));
    }
}

/// Drives a started `Fetcher` through the public API with gated callbacks, so
/// a test can hold an import at a chosen point and watch what `stop` does
/// meanwhile.
struct StopHarness {
    f: Arc<Fetcher>,
    child: Arc<DetailedMomentum>,
    get_block: Arc<Gate>,
    verify: Arc<Gate>,
    height: Arc<Gate>,
    insert: Arc<Gate>,
    broadcast: Arc<Gate>,
    inserted: Arc<AtomicI32>,
    broadcasted: Arc<AtomicI32>,
}

impl Drop for StopHarness {
    fn drop(&mut self) {
        // Release every gate so a failed test cannot leave the fetcher's tasks
        // parked.
        self.release_all();
    }
}

impl StopHarness {
    fn new(parent_known: bool, gate_height: bool) -> Self {
        let parent_m = new_test_momentum(1, ZERO_HASH);
        let child_m = new_test_momentum(2, parent_m.hash);
        let parent_hash = parent_m.hash;
        let parent = detailed(parent_m);
        let child = detailed(child_m);

        let get_block = Gate::new();
        let verify = Gate::new();
        let height = Gate::new();
        let insert = Gate::new();
        let broadcast = Gate::new();
        let inserted = Arc::new(AtomicI32::new(0));
        let broadcasted = Arc::new(AtomicI32::new(0));

        let g_get = Arc::clone(&get_block);
        let g_verify = Arc::clone(&verify);
        let g_height = Arc::clone(&height);
        let g_insert = Arc::clone(&insert);
        let g_bcast = Arc::clone(&broadcast);
        let parent_cb = Arc::clone(&parent);
        let inserted_cb = Arc::clone(&inserted);
        let broadcasted_cb = Arc::clone(&broadcasted);

        let f = Arc::new(Fetcher::new(
            Arc::new(move |hash| {
                if hash == parent_hash {
                    g_get.enter_and_wait();
                    if parent_known {
                        return Some(Arc::clone(&parent_cb));
                    }
                }
                None
            }),
            Arc::new(move |_| {
                g_verify.enter_and_wait();
                Ok(())
            }),
            Arc::new(move |_, _| {
                g_bcast.enter_and_wait();
                broadcasted_cb.store(1, Ordering::SeqCst);
            }),
            Arc::new(move || {
                if gate_height {
                    g_height.enter_and_wait();
                }
                1
            }),
            Arc::new(move |momentums| {
                g_insert.enter_and_wait();
                inserted_cb.store(1, Ordering::SeqCst);
                (momentums.len(), None)
            }),
            Arc::new(|_| {}),
            None,
        ));

        Self {
            f,
            child,
            get_block,
            verify,
            height,
            insert,
            broadcast,
            inserted,
            broadcasted,
        }
    }

    fn release_all(&self) {
        self.verify.release();
        self.get_block.release();
        self.height.release();
        self.insert.release();
        self.broadcast.release();
    }
}

/// Calls `stop` on another task and returns a receiver resolved when it has
/// returned.
fn stop_async(f: &Arc<Fetcher>) -> oneshot::Receiver<()> {
    let (tx, rx) = oneshot::channel();
    let f = Arc::clone(f);
    tokio::spawn(async move {
        f.stop().await;
        let _ = tx.send(());
    });
    rx
}

async fn must_not_return(stopped: &mut oneshot::Receiver<()>, what: &str) {
    tokio::select! {
        _ = &mut *stopped => panic!("Stop returned while {what}"),
        () = tokio::time::sleep(Duration::from_millis(150)) => {}
    }
}

async fn must_return(stopped: oneshot::Receiver<()>, what: &str) {
    tokio::time::timeout(Duration::from_secs(3), stopped)
        .await
        .unwrap_or_else(|_| panic!("Stop did not return after {what}"))
        .expect("stop task dropped unexpectedly");
}

/// `stop` must not return while an import is still being verified: the import
/// goes on to `insert_chain`, which must not run after the fetcher's owner has
/// moved on to tearing the chain down.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn stop_waits_for_an_import_still_in_verification() {
    let h = StopHarness::new(true, false);
    h.get_block.release();
    h.insert.release();
    h.broadcast.release();
    h.f.start();
    h.f.enqueue("peer", Arc::clone(&h.child))
        .await
        .expect("enqueue failed");
    h.verify.wait_entered("verifyBlock").await;

    let mut stopped = stop_async(&h.f);
    must_not_return(&mut stopped, "the import was still in verification").await;

    h.verify.release();
    must_return(stopped, "the verification was released").await;
    assert_eq!(
        h.inserted.load(Ordering::SeqCst),
        1,
        "the released import did not reach insertChain before Stop returned"
    );
}

/// The same with the import held inside `insert_chain`, the call the owner
/// most needs to see finished before it tears the chain down.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn stop_waits_for_an_import_still_in_insert_chain() {
    let h = StopHarness::new(true, false);
    h.get_block.release();
    h.verify.release();
    h.broadcast.release();
    h.f.start();
    h.f.enqueue("peer", Arc::clone(&h.child))
        .await
        .expect("enqueue failed");
    h.insert.wait_entered("insertChain").await;

    let mut stopped = stop_async(&h.f);
    must_not_return(&mut stopped, "the import was still in insertChain").await;

    h.insert.release();
    must_return(stopped, "the insert was released").await;
    assert_eq!(
        h.inserted.load(Ordering::SeqCst),
        1,
        "insertChain did not complete before Stop returned"
    );
}

/// The broadcast that follows a successful import is part of the import's
/// lifetime too.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn stop_waits_for_the_broadcast_of_an_imported_block() {
    let h = StopHarness::new(true, false);
    h.get_block.release();
    h.verify.release();
    h.insert.release();
    h.f.start();
    h.f.enqueue("peer", Arc::clone(&h.child))
        .await
        .expect("enqueue failed");
    h.broadcast.wait_entered("broadcastBlock").await;

    let mut stopped = stop_async(&h.f);
    must_not_return(&mut stopped, "the imported block was still being broadcast").await;

    h.broadcast.release();
    must_return(stopped, "the broadcast was released").await;
    assert_eq!(
        h.broadcasted.load(Ordering::SeqCst),
        1,
        "the broadcast did not complete before Stop returned"
    );
}

/// An import that aborts after `stop` (here: parent unknown) must still be
/// able to finish: its completion notice has no receiver once the loop has
/// exited, so it must not block on it, and `stop` must wait for it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn stop_releases_an_import_that_aborts_after_stop() {
    let h = StopHarness::new(false, false);
    h.f.start();
    h.f.enqueue("peer", Arc::clone(&h.child))
        .await
        .expect("enqueue failed");
    h.get_block.wait_entered("getBlock").await;

    let mut stopped = stop_async(&h.f);
    must_not_return(&mut stopped, "the import was still looking up its parent").await;

    // Once released the import aborts (parent unknown) and must still be able
    // to finish although the loop is gone: Stop returning is the evidence,
    // since it joins the import.
    h.get_block.release();
    must_return(stopped, "the parent lookup was released").await;

    // The public entry points refuse work after Stop.
    let err =
        h.f.enqueue("peer", Arc::clone(&h.child))
            .await
            .expect_err("Enqueue after Stop should fail");
    assert!(
        matches!(err, ProtocolError::Terminated),
        "Enqueue after Stop: {err}, want Terminated"
    );
    let err =
        h.f.notify(
            "peer",
            h.child.momentum.hash,
            Instant::now(),
            noop_requester(),
        )
        .await
        .expect_err("Notify after Stop should fail");
    assert!(
        matches!(err, ProtocolError::Terminated),
        "Notify after Stop: {err}, want Terminated"
    );
    let got = h.f.filter("peer", vec![Arc::clone(&h.child)]).await;
    assert!(
        got.is_empty(),
        "Filter after Stop returned {} items",
        got.len()
    );
}

/// `stop` must join the event loop itself, not only the imports: a loop that
/// is mid-iteration can still spawn an import after `stop` would otherwise
/// have returned.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn stop_joins_the_event_loop() {
    let h = StopHarness::new(true, true);
    h.f.start();
    h.height.wait_entered("chainHeight").await;

    let mut stopped = stop_async(&h.f);
    must_not_return(&mut stopped, "the loop was still inside an iteration").await;

    h.height.release();
    must_return(stopped, "the loop iteration was released").await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn stop_idle_fetcher_stops_promptly() {
    let h = StopHarness::new(true, false);
    h.f.start();
    must_return(stop_async(&h.f), "an idle start").await;
}

/// Calling `stop` more than once (and even before `start`) is idempotent.
#[tokio::test]
async fn stop_is_idempotent() {
    let h = StopHarness::new(true, false);
    h.f.start();
    h.f.stop().await;
    h.f.stop().await;

    let idle = StopHarness::new(true, false);
    idle.f.stop().await;
    idle.f.stop().await;
}
