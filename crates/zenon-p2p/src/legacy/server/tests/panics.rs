//! A panic ends the connection it happened on and nothing else. go-zenon-v1 cleans up with `defer`.

use super::*;

/// Lets connections, one each way in turn, run into a panic and checks that nothing is left of
/// them. `panicking` makes a server that counts its panics.
async fn leaves_nothing_behind(panicking: impl Fn(Arc<AtomicU32>) -> LegacyServerConfig) {
    let panics = Arc::new(AtomicU32::new(0));
    let srv = started(panicking(Arc::clone(&panics))).await;
    let other = started(LegacyServerConfig {
        protocols: vec![listening()],
        ..config()
    })
    .await;
    let running = srv.running().unwrap();
    for round in 1..=4 {
        match round % 2 {
            0 => srv.add_peer(other.self_node()),
            _ => other.add_peer(srv.self_node()),
        }
        wait_until("panic", || panics.load(Ordering::SeqCst) == round).await;
        let gone = || {
            let state = running.state.lock();
            let slots = running.dial_slots.available_permits();
            state.peers.is_empty() && state.dials.running() == 0 && slots == MAX_ACTIVE_DIALS
        };
        wait_until("connection gone", gone).await;
        wait_until("other side done", || other.peer_count() == 0).await;
    }
    timeout(TEST_TIMEOUT, srv.stop_server()).await.unwrap();
    // The dial had succeeded, so its peer is not to be left alone for a while.
    let (now, id) = (Instant::now(), other.self_node().id);
    assert!(running.state.lock().dials.start(id, now, false));
    other.stop_server().await;
}

/// A protocol that runs until the connection ends.
pub(super) fn listening() -> Protocol {
    Protocol {
        name: "tst".into(),
        version: 1,
        length: 1,
        run: Arc::new(|_, rw| Box::pin(async move { rw.read_msg().await.map(drop) })),
    }
}

#[tokio::test]
async fn a_protocol_that_panics() {
    leaves_nothing_behind(|panics| LegacyServerConfig {
        protocols: vec![Protocol {
            run: Arc::new(move |_, _| {
                panics.fetch_add(1, Ordering::SeqCst);
                panic!("the protocol panics")
            }),
            ..listening()
        }],
        ..config()
    })
    .await;
}

/// The connection is closed even if somebody else still has the peer, and no protocol starts.
#[tokio::test]
async fn a_new_peer_hook_that_panics() {
    let kept = Arc::new(Mutex::new(Vec::new()));
    let runs = Arc::new(AtomicU32::new(0));
    leaves_nothing_behind(|panics| {
        let (kept, runs) = (kept.clone(), runs.clone());
        let protocol = listening();
        LegacyServerConfig {
            protocols: vec![Protocol {
                run: Arc::new(move |peer, rw| {
                    runs.fetch_add(1, Ordering::SeqCst);
                    (protocol.run)(peer, rw)
                }),
                ..listening()
            }],
            new_peer_hook: Some(Arc::new(move |peer| {
                kept.lock().push(peer);
                panics.fetch_add(1, Ordering::SeqCst);
                panic!("the hook panics")
            })),
            ..config()
        }
    })
    .await;
    assert_eq!(runs.load(Ordering::SeqCst), 0);
}

/// Before the peer is admitted, nothing we can make panic runs in a dial. This stands in for it.
#[tokio::test]
async fn a_dial_that_panics() {
    let srv = started(config()).await;
    let (running, id) = (srv.running().unwrap(), privkey_id(&generate_key()));
    let start = |forced| {
        let now = running.cfg.clock.now();
        running.state.lock().dials.start(id, now, forced)
    };
    assert!(start(false));
    let dial = DialUnderWay {
        running: Arc::clone(&running),
        id,
        admitted: false,
    };
    let panicked = tokio::spawn(async move {
        let _dial = dial;
        panic!("the dial panics")
    });
    let panicked: Result<(), _> = panicked.await;
    assert!(panicked.unwrap_err().is_panic());
    assert!(!start(false), "it did not count as failed");
    assert!(start(true), "it is still under way");
    srv.stop_server().await;
}
