//! Looking for peers. Test names in the comments are those of go-zenon-v1 `internal/p2p/legacy`.

use super::*;
use crate::discover::clock::TestClock;
use crate::peer_error::encode_disc_reason;

/// Records `nodes` as bonded in the identity store at `dir`.
fn store_bonds(dir: &str, nodes: &[Node]) {
    let limits = NodeDbLimits::default();
    let db = NodeDb::open(dir, Arc::new(SystemClock), limits, &[]).unwrap();
    let now = SystemTime::now();
    for n in nodes {
        db.commit_bond(n, true, Some(now), now).unwrap();
    }
    db.close();
}

fn ids(srv: &LegacyServer) -> Vec<NodeId> {
    let mut ids: Vec<NodeId> = srv.peers().iter().map(|p| p.id()).collect();
    ids.sort_unstable();
    ids
}

/// Discovery is no precondition for reaching the configured seeds. A start dials all of them,
/// however few peers are wanted.
#[tokio::test]
async fn seeds_are_dialed_over_tcp() {
    for discovery in [true, false] {
        // Nothing answers on the UDP ports of the seeds.
        let seeds = [started(config()).await, started(config()).await];
        let srv = started(LegacyServerConfig {
            min_peers: 1,
            discovery,
            bootstrap_nodes: seeds.iter().map(|s| s.self_node()).collect(),
            ..config()
        })
        .await;
        wait_until("seeds dialed", || srv.peer_count() == 2).await;
        srv.stop_server().await;
        for seed in seeds {
            seed.stop_server().await;
        }
    }
}

/// Port of `TestLegacyServerMaintainPeersLoopSeedCooldownAndDiscoveryLookup`, part A.
#[tokio::test]
async fn a_seed_is_dialed_again_after_its_rest() {
    let clock = TestClock::new();
    let key = generate_key();
    let broken = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = broken.local_addr().unwrap();
    let srv = started(LegacyServerConfig {
        min_peers: 2,
        bootstrap_nodes: vec![Node::new(privkey_id(&key), addr.ip(), 0, addr.port())],
        dial_interval: Duration::from_millis(5),
        clock: Arc::clone(&clock) as Arc<dyn Clock>,
        ..config()
    })
    .await;
    let running = srv.running().unwrap();
    let fail = async || {
        drop(timeout(TEST_TIMEOUT, broken.accept()).await.unwrap());
        let over = || running.state.lock().dials.running() == 0;
        wait_until("dial failed", over).await;
    };
    fail().await;
    for rest in [5, 10, 20].map(Duration::from_secs) {
        clock.advance(rest - Duration::from_nanos(1));
        assert!(timeout(QUIET, broken.accept()).await.is_err());
        clock.advance(Duration::from_nanos(1));
        fail().await;
    }

    drop(broken);
    let seed = started(LegacyServerConfig {
        private_key: Some(key),
        listen_addr: addr.to_string(),
        ..config()
    })
    .await;
    clock.advance(Duration::from_secs(40));
    wait_until("reconnected", || srv.peer_count() == 1).await;
    srv.stop_server().await;
    seed.stop_server().await;
}

/// Peers of an earlier run are dialed without asking anyone, as many as there are peers missing.
#[tokio::test]
async fn stored_nodes_are_dialed() {
    let mut nodes = Vec::new();
    for _ in 0..5 {
        nodes.push(started(config()).await);
    }
    let record = |n: &Arc<LegacyServer>| {
        let n = n.self_node();
        Node::new(n.id, n.ip, n.tcp, n.tcp)
    };
    let mut records: Vec<Node> = nodes.iter().map(record).collect();
    let scratch = ScratchDir::new("p2p_server_stored").unwrap();
    let dir = scratch.path().join("nodes");
    let dir = dir.to_str().unwrap();
    store_bonds(dir, &records);
    let srv = started(LegacyServerConfig {
        min_peers: 2,
        discovery: true,
        node_database: dir.to_owned(),
        ..config()
    })
    .await;
    wait_until("stored nodes dialed", || srv.peer_count() == 2).await;
    tokio::time::sleep(QUIET).await;
    records.sort_unstable_by_key(|n| n.id);
    assert_eq!(ids(&srv), [records[0].id, records[1].id]);
    srv.stop_server().await;
    for n in nodes {
        n.stop_server().await;
    }
}

/// An inbound peer counts, so a server that has enough of them does not dial.
#[tokio::test]
async fn inbound_peers_count_as_peers() {
    let key = generate_key();
    let seed = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = seed.local_addr().unwrap();
    let clock = TestClock::new();
    let srv = started(LegacyServerConfig {
        private_key: Some(key.clone()),
        min_peers: 1,
        bootstrap_nodes: vec![Node::new(
            privkey_id(&generate_key()),
            addr.ip(),
            0,
            addr.port(),
        )],
        dial_interval: Duration::from_millis(5),
        clock: Arc::clone(&clock) as Arc<dyn Clock>,
        ..config()
    })
    .await;
    // The dial at the start, which does not ask how many peers there are.
    let first = seed.accept().await.unwrap();
    let peer = dial_handshake(&srv, &key, &generate_key(), vec![]).await;
    wait_until("peer admitted", || srv.peer_count() == 1).await;
    drop(first);
    let running = srv.running().unwrap();
    let over = || running.state.lock().dials.running() == 0;
    wait_until("dial failed", over).await;
    clock.advance(Duration::from_secs(60));
    assert!(timeout(QUIET, seed.accept()).await.is_err());
    drop(peer);
    timeout(TEST_TIMEOUT, seed.accept()).await.unwrap().unwrap();
    srv.stop_server().await;
}

/// The reasons of Go `isBadLegacyDiscReason`, given by the remote side.
#[tokio::test]
async fn a_peer_that_left_for_good_is_left_alone() {
    let key = generate_key();
    let srv = started(LegacyServerConfig {
        private_key: Some(key.clone()),
        ..config()
    })
    .await;
    let running = srv.running().unwrap();
    for reason in 0..DiscReason::DECLARED_COUNT as u64 {
        let peer = generate_key();
        let conn = dial_handshake(&srv, &key, &peer, vec![]).await.unwrap();
        wait_until("peer admitted", || srv.peer_count() == 1).await;
        let payload = encode_disc_reason(DiscReason(reason));
        let disc = Msg::from_bytes(DISC_MSG, payload);
        conn.write_msg(disc).await.unwrap();
        wait_until("peer removed", || srv.peer_count() == 0).await;
        let mut state = running.state.lock();
        let dials = state.dials.start(privkey_id(&peer), Instant::now(), false);
        let left_alone = [2, 3, 4, 6, 7, 9].contains(&reason);
        assert_eq!(dials, !left_alone, "reason {reason}");
    }
    srv.stop_server().await;
}

/// After an ordinary goodbye, that also holds for a peer that we dialed: its dial did not fail.
#[tokio::test]
async fn a_peer_we_dialed_may_be_dialed_again() {
    let (srv, other) = (started(config()).await, started(config()).await);
    let (running, node) = (srv.running().unwrap(), other.self_node());
    srv.add_peer(node.clone());
    // Only a server that admitted the peer says goodbye to it.
    let connected = || srv.peer_count() == 1 && other.peer_count() == 1;
    wait_until("connected", connected).await;
    other.stop_server().await;
    wait_until("disconnected", || srv.peer_count() == 0).await;
    // Waits until the dial is over.
    srv.stop_server().await;
    let mut state = running.state.lock();
    assert!(state.dials.start(node.id, Instant::now(), false));
}

/// An added node is dialed at once and even if it failed lately, but only once.
#[tokio::test]
async fn an_added_node_is_dialed_once() {
    let srv = started(LegacyServerConfig {
        dial_interval: Duration::from_millis(5),
        ..config()
    })
    .await;
    let node = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = node.local_addr().unwrap();
    let node_id = privkey_id(&generate_key());
    let running = srv.running().unwrap();
    for _ in 0..2 {
        srv.add_peer(Node::new(node_id, addr.ip(), 0, addr.port()));
        drop(timeout(TEST_TIMEOUT, node.accept()).await.unwrap());
        let over = || running.state.lock().dials.running() == 0;
        wait_until("dial over", over).await;
        assert!(timeout(QUIET, node.accept()).await.is_err());
    }
    srv.add_peer(Node::new(srv.self_node().id, addr.ip(), 0, addr.port()));
    srv.add_peer(Node::new(NodeId::ZERO, addr.ip(), 0, addr.port()));
    assert!(timeout(QUIET, node.accept()).await.is_err());
    srv.stop_server().await;
    srv.add_peer(Node::new(node_id, addr.ip(), 0, addr.port()));
    assert!(timeout(QUIET, node.accept()).await.is_err());
}

/// A dial slot is held until the session ends.
#[tokio::test]
async fn outbound_connections_are_bounded() {
    let mut nodes = Vec::new();
    let srv = started(config()).await;
    for _ in 0..=MAX_ACTIVE_DIALS {
        let node = started(config()).await;
        srv.add_peer(node.self_node());
        nodes.push(node);
    }
    wait_until("slots taken", || srv.peer_count() == MAX_ACTIVE_DIALS).await;
    tokio::time::sleep(QUIET).await;
    let before = ids(&srv);
    assert_eq!(before.len(), MAX_ACTIVE_DIALS);
    srv.peers()[0].disconnect(DiscReason::REQUESTED);
    let next = || srv.peer_count() == MAX_ACTIVE_DIALS && ids(&srv) != before;
    wait_until("slot passed on", next).await;
    srv.stop_server().await;
    for n in nodes {
        n.stop_server().await;
    }
}

/// Neither a dial nor a handshake under way delays the stop.
#[tokio::test]
async fn stop_does_not_wait_for_silent_connections() {
    let silent = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = silent.local_addr().unwrap();
    let srv = started(LegacyServerConfig {
        bootstrap_nodes: vec![Node::new(
            privkey_id(&generate_key()),
            addr.ip(),
            0,
            addr.port(),
        )],
        ..config()
    })
    .await;
    // One connection each way.
    let _dialed = timeout(TEST_TIMEOUT, silent.accept()).await.unwrap();
    let _inbound = TcpStream::connect(srv.listen_addr().unwrap())
        .await
        .unwrap();
    let running = srv.running().unwrap();
    let slots = || running.admission.slots.available_permits();
    wait_until("slot taken", || slots() < srv.cfg.max_pending_peers).await;
    let quickly = HANDSHAKE_TIMEOUT / 5;
    timeout(quickly, srv.stop_server()).await.expect("stalled");
    let restart = srv.start_server().await;
    assert!(matches!(restart, Err(P2pError::ServerStopped)));
}
