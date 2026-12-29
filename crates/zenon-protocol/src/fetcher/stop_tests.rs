//! `Fetcher::stop` waits for the work in progress: the owner tears the chain down
//! right after it.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

use tokio::task::JoinHandle;
use tokio::time::{sleep, timeout};

use super::test_util::{eventually, hash, peer, Env};
use super::{EXPIRY_INTERVAL, FETCH_TIMEOUT};
use crate::error::ProtocolError;

/// Holds a callback until the test releases it.
#[derive(Default)]
struct Gate {
    entered: AtomicBool,
    released: Mutex<bool>,
    changed: Condvar,
}

impl Gate {
    fn pass(&self) {
        self.entered.store(true, Ordering::SeqCst);
        let mut released = self.released.lock().unwrap();
        while !*released {
            released = self.changed.wait(released).unwrap();
        }
    }

    fn release(&self) {
        *self.released.lock().unwrap() = true;
        self.changed.notify_all();
    }

    async fn entered(&self) {
        eventually("the callback", || self.entered.load(Ordering::SeqCst)).await;
    }
}

/// Requires a concurrent `stop` to wait until `gate` is released.
async fn stop_waits(e: &Env, gate: &Gate) {
    gate.entered().await;
    let mut stopped: JoinHandle<()> = tokio::spawn({
        let f = Arc::clone(&e.f);
        async move { f.stop().await }
    });
    let early = timeout(Duration::from_millis(150), &mut stopped).await;
    gate.release();
    assert!(early.is_err(), "stop returned while work was in progress");
    timeout(Duration::from_secs(5), stopped)
        .await
        .expect("stop did not return after the release")
        .unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn stop_waits_for_an_import() {
    let gate = Arc::new(Gate::default());
    let done = Arc::new(AtomicBool::new(false));
    let e = Env::with_import({
        let (gate, done) = (Arc::clone(&gate), Arc::clone(&done));
        Arc::new(move |_, _| {
            gate.pass();
            done.store(true, Ordering::SeqCst);
            Ok(())
        })
    });
    e.f.start();
    e.f.enqueue(&peer(1), e.child(hash(1))).unwrap();
    stop_waits(&e, &gate).await;
    assert!(done.load(Ordering::SeqCst));
    // What follows the import is part of it.
    assert_eq!(*e.imported.lock().unwrap(), [hash(1)]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn stop_waits_for_an_import_that_fails() {
    let gate = Arc::new(Gate::default());
    let e = Env::with_import({
        let gate = Arc::clone(&gate);
        Arc::new(move |_, _| {
            gate.pass();
            Err(ProtocolError::msg("unknown parent"))
        })
    });
    e.f.start();
    e.f.enqueue_requested(&peer(1), e.child(hash(1))).unwrap();
    stop_waits(&e, &gate).await;
    assert_eq!(e.failures.lock().unwrap().len(), 1);
}

/// Imports still queued when `stop` is called are not run.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn stop_leaves_queued_momentums_alone() {
    let gate = Arc::new(Gate::default());
    let e = Env::with_import({
        let gate = Arc::clone(&gate);
        Arc::new(move |_, _| {
            gate.pass();
            Ok(())
        })
    });
    e.f.start();
    let (_, dms) = e.chain(3, 1, 0);
    for dm in dms {
        e.f.enqueue(&peer(1), dm).unwrap();
    }
    stop_waits(&e, &gate).await;
    assert_eq!(*e.imported.lock().unwrap(), [hash(1)]);
    assert_eq!(e.f.queued_len(), 2);
}

/// The expiry sweep reads the store, so it must end before the owner goes on.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn stop_waits_for_the_expiry_sweep() {
    let gate = Arc::new(Gate::default());
    let e = Env::new();
    e.notify(&peer(1), &[hash(1)]).await;
    e.notify(&peer(2), &[hash(1)]).await;
    e.on_lookup({
        let gate = Arc::clone(&gate);
        move |_| gate.pass()
    });
    e.clock.advance(FETCH_TIMEOUT);
    e.f.start();
    sleep(EXPIRY_INTERVAL).await;
    stop_waits(&e, &gate).await;
}

/// A write stuck in the transport does not hold up `stop`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn stop_abandons_a_stuck_write() {
    let e = Env::new();
    let _held = e.rec.gate(&peer(1));
    e.f.start();
    e.f.notify(&peer(1), &[hash(1)]);
    e.rec.entered().await;
    timeout(Duration::from_secs(5), e.f.stop())
        .await
        .expect("stop waited for the stuck write");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn stop_is_idempotent_and_prompt() {
    timeout(Duration::from_secs(5), async {
        let e = Env::new();
        e.f.start();
        e.f.start();
        e.f.stop().await;
        e.f.stop().await;

        let idle = Env::new();
        idle.f.stop().await;
        idle.f.stop().await;
        // A stopped fetcher stays stopped.
        idle.f.start();
        idle.f.enqueue(&peer(1), idle.child(hash(1))).unwrap();
        sleep(Duration::from_millis(50)).await;
        assert!(idle.imported.lock().unwrap().is_empty());
    })
    .await
    .expect("stop hung");
}
