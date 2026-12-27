//! What connections and failures do to the record of a peer and to its dial backoff. Ports
//! go-zenon-v1's `internal/p2p/libp2p/peerdb_inbound_test.go`.

use super::super::super::peerdb::{PeerDbRecord, PEER_DB_MAX_FAIL_COUNT};
use super::*;

async fn node_with_records() -> (ScratchDir, Arc<ModernBackend>, Arc<PeerDb>) {
    let dir = ScratchDir::new("p2pa-dial-history").unwrap();
    let srv = start_node(ModernBackendConfig {
        peerstore_dir: dir.path().join("peerdb").to_string_lossy().into_owned(),
        ..quiet(4)
    })
    .await;
    let db = srv.peerdb().unwrap();
    (dir, srv, db)
}

/// An address that no connection of a test comes from, so storing one is always visible.
fn stored_addr() -> Multiaddr {
    "/ip4/127.0.0.1/tcp/1".parse().unwrap()
}

type Backoff = Option<(u32, Instant)>;

fn backoff(srv: &ModernBackend, pid: &ModernPeerId) -> Backoff {
    let table = srv.backoff_mu.lock();
    table
        .get(&pid.to_string())
        .map(|b| (b.attempts, b.next_dial))
}

/// Stores `pid` with an address and five failed dials (`seedFailingPeer`), last seen in 1970.
fn seed_failing_peer(srv: &ModernBackend, db: &PeerDb, pid: &ModernPeerId) -> Backoff {
    db.set_clock(Arc::new(|| std::time::UNIX_EPOCH + Duration::from_secs(60)));
    db.record_connected(pid, &[stored_addr()], Some(&stored_addr()));
    db.set_clock(Arc::new(std::time::SystemTime::now));
    for _ in 0..5 {
        srv.record_dial_failure(&pid.to_string());
    }
    assert_eq!(db.record(pid).unwrap().fail_count, 5);
    let before = backoff(srv, pid);
    assert_eq!(before.unwrap().0, 5);
    before
}

async fn refreshed(db: &PeerDb, pid: &ModernPeerId) -> PeerDbRecord {
    eventually("the record is refreshed", || {
        db.record(pid).is_some_and(|r| r.last_seen > 60)
    })
    .await;
    db.record(pid).unwrap()
}

fn assert_history_kept(rec: &PeerDbRecord) {
    assert_eq!(rec.fail_count, 5);
    assert_eq!(rec.addrs, [stored_addr().to_string()]);
    assert_eq!((rec.first_seen, rec.origin.as_str()), (60, "127.0.0.1"));
}

/// A peer that connects to us proves nothing about dialling it
/// (`TestLibp2pInboundKnownPeerPreservesDialBackoff`).
#[tokio::test]
async fn inbound_connection_keeps_the_dial_history() {
    let (_dir, srv, db) = node_with_records().await;
    let raw = RawHost::new().await;
    let before = seed_failing_peer(&srv, &db, &raw.pid);

    let rw = raw.open(&srv).await;
    raw.shake(&rw).await;
    assert_history_kept(&refreshed(&db, &raw.pid).await);
    drop(rw);
    wait_for_peer_gone(&srv, &raw.pid, WAIT).await;
    assert_history_kept(&db.record(&raw.pid).unwrap());
    assert_eq!(backoff(&srv, &raw.pid), before);
    srv.stop_server().await;
}

/// Neither does a stream we open over the connection it dialled
/// (`TestLibp2pLocalStreamOverInboundConnPreservesDialHistory`).
#[tokio::test]
async fn own_stream_over_an_inbound_connection_keeps_the_dial_history() {
    let (_dir, srv, db) = node_with_records().await;
    let raw = RawHost::new().await;
    let before = seed_failing_peer(&srv, &db, &raw.pid);
    let (ip, port) = parse_multiaddr_ip_port(&srv.listen_multiaddrs()[0]).unwrap();
    let us = srv.local_peer_id().unwrap();
    raw.host
        .dial(SocketAddr::new(ip, port), Some(&us))
        .await
        .unwrap();
    let transport = Arc::clone(&srv.handles.read().clone().unwrap().transport);
    eventually("connected", || transport.is_connected(&raw.pid)).await;

    let dial = tokio::spawn({
        let (srv, info) = (Arc::clone(&srv), raw.info());
        async move { srv.dial_peer(info).await }
    });
    let rw = raw.accept().await;
    raw.shake(&rw).await;
    dial.await.unwrap().unwrap();
    assert_history_kept(&refreshed(&db, &raw.pid).await);
    assert_eq!(backoff(&srv, &raw.pid), before);
    srv.stop_server().await;
}

/// `TestLibp2pInboundUnknownPeerNotInserted`.
#[tokio::test]
async fn inbound_connection_of_an_unknown_peer_stores_nothing() {
    let (_dir, srv, db) = node_with_records().await;
    let raw = RawHost::new().await;
    let rw = raw.open(&srv).await;
    raw.shake(&rw).await;
    wait_for_peers(&srv, 1, WAIT).await;
    rw.end_with_disc(DiscReason::USELESS_PEER, StreamEnd::Reset)
        .await;
    wait_for_peer_gone(&srv, &raw.pid, WAIT).await;
    eventually("the bad reason backs off", || {
        backoff(&srv, &raw.pid).is_some_and(|(attempts, _)| attempts == 1)
    })
    .await;
    assert_eq!(db.count_records(), 0);
    srv.stop_server().await;
}

/// `TestLibp2pOutboundSuccessResetsFailCountAndCooldown`.
#[tokio::test]
async fn completed_dial_clears_the_dial_history() {
    let (_dir, srv, db) = node_with_records().await;
    let raw = RawHost::new().await;
    seed_failing_peer(&srv, &db, &raw.pid);

    let dial = tokio::spawn({
        let (srv, info) = (Arc::clone(&srv), raw.info());
        async move { srv.dial_peer(info).await }
    });
    let rw = raw.accept().await;
    raw.shake(&rw).await;
    dial.await.unwrap().unwrap();
    let rec = refreshed(&db, &raw.pid).await;
    assert_eq!(rec.fail_count, 0);
    assert_eq!(rec.addrs, [raw.info().addrs[0].to_string()]);
    assert_eq!(backoff(&srv, &raw.pid), None);

    // The end of the session does not clear the failures counted while it ran.
    srv.record_dial_failure(&raw.pid.to_string());
    drop(rw);
    wait_for_peer_gone(&srv, &raw.pid, WAIT).await;
    assert_eq!(db.record(&raw.pid).unwrap().fail_count, 1);
    srv.stop_server().await;
}

/// Every session that ends for a bad reason counts, on top of the failures already on record.
#[tokio::test]
async fn bad_sessions_add_up() {
    let (_dir, srv, db) = node_with_records().await;
    let raw = RawHost::new().await;
    db.record_connected(&raw.pid, &[stored_addr()], Some(&stored_addr()));
    for _ in 0..3 {
        db.record_dial_fail(&raw.pid);
    }
    for want in 4..=6 {
        let rw = raw.open(&srv).await;
        raw.shake(&rw).await;
        wait_for_peers(&srv, 1, WAIT).await;
        rw.end_with_disc(DiscReason::USELESS_PEER, StreamEnd::Reset)
            .await;
        wait_for_peer_gone(&srv, &raw.pid, WAIT).await;
        eventually("the bad reason counts", || {
            backoff(&srv, &raw.pid).is_some_and(|(attempts, _)| attempts == want)
        })
        .await;
        assert_eq!(db.record(&raw.pid).unwrap().fail_count, want as i32);
        eventually("hang up", || !raw.connected_to(&srv)).await;
    }
    srv.stop_server().await;
}

/// The backoff table is bounded, and entries that no longer hold back a dial go first
/// (`recordPeerDialFailure`).
#[tokio::test]
async fn dial_backoffs_are_bounded() {
    let srv = start_node(quiet(4)).await;
    for i in 0..MAX_TRACKED_DIAL_STATES {
        srv.record_dial_failure(&format!("peer-{i}"));
    }
    let expired = "peer-77";
    srv.backoff_mu.lock().get_mut(expired).unwrap().next_dial = Instant::now();

    // A peer that is in the table needs no room.
    srv.record_dial_failure("peer-5");
    assert!(srv.backoff_mu.lock().contains_key(expired));

    srv.record_dial_failure("one more");
    {
        let table = srv.backoff_mu.lock();
        assert_eq!(table.len(), MAX_TRACKED_DIAL_STATES);
        assert!(!table.contains_key(expired));
        assert!(table.contains_key("one more"));
    }
    srv.record_dial_failure("and another");
    assert_eq!(srv.backoff_mu.lock().len(), MAX_TRACKED_DIAL_STATES);
    assert!(!srv.should_dial("and another"));

    for _ in 0..30 {
        srv.record_dial_failure("and another");
    }
    let attempts = srv.backoff_mu.lock()["and another"].attempts;
    assert_eq!(attempts, PEER_DB_MAX_FAIL_COUNT as u32);
    srv.stop_server().await;
}
