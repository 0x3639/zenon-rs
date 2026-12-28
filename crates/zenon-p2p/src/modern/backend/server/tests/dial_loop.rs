//! Whom the dial loop dials, and in what order (go-zenon-v1 #104). The names in the comments are those
//! of `internal/p2p/libp2p/{maintain_seeds,maintain_hints}_test.go`.

use std::sync::atomic::Ordering;

use super::dial_hints::{after_backoff, dials_over, failed, node_pid, unreachable};
use super::*;

/// A node with a peer database whose dial loop runs only when a test says so.
async fn node(cfg: ModernBackendConfig) -> (ScratchDir, Arc<ModernBackend>) {
    let dir = ScratchDir::new("p2pa-dial-loop").unwrap();
    let srv = start_node(ModernBackendConfig {
        max_peers: 10,
        peerstore_dir: dir.path().join("peerdb").to_string_lossy().into_owned(),
        dial_loop_interval: Duration::from_secs(3600),
        ..cfg
    })
    .await;
    (dir, srv)
}

/// Stores a peer that is gone, and whose connection came from `10.<net>.0.1`.
fn store(srv: &ModernBackend, net: usize) -> String {
    let peer = unreachable(node_pid());
    let origin = format!("/ip4/10.{net}.0.1/tcp/1").parse().unwrap();
    let db = srv.peerdb().unwrap();
    db.record_connected(&peer.id, &peer.addrs, Some(&origin));
    peer.id.to_string()
}

/// Nobody whose dial has failed is dialed again until [`after_backoff`].
fn hold_backoff(srv: &ModernBackend) {
    let mut backoff = srv.backoff_mu.lock();
    let long = Instant::now() + Duration::from_secs(3600);
    backoff.values_mut().for_each(|b| b.next_dial = long);
}

/// Runs the loop once and returns whom it has dialed.
async fn tick(srv: &Arc<ModernBackend>, seeds: &mut VecDeque<ModernPeerId>) -> Vec<String> {
    let before = failed(srv);
    srv.maintain_peers(seeds);
    dials_over(srv).await;
    hold_backoff(srv);
    let mut dialed = failed(srv);
    dialed.retain(|id| !before.contains(id));
    dialed
}

/// Port of `TestLibp2pMaintainPeersDialsEveryPeerDBOrigin`: however few peers are missing, everybody
/// taken from the database has a turn before it is asked for more.
#[tokio::test]
async fn every_stored_peer_has_its_turn() {
    let (_dir, srv) = node(ModernBackendConfig {
        min_connected_peers: 1,
        ..Default::default()
    })
    .await;
    let mut stored: Vec<String> = (0..32).map(|net| store(&srv, net)).collect();
    stored.sort_unstable();
    let mut seeds = VecDeque::new();
    for round in 0..3 {
        let mut dialed = Vec::new();
        for turn in 0..32 {
            // In the last round nobody can be dialed twice, in the others everybody can.
            if round < 2 || turn == 0 {
                after_backoff(&srv);
            }
            let one = tick(&srv, &mut seeds).await;
            assert_eq!(one.len(), 1, "round {round}, turn {turn}");
            dialed.extend(one);
            if (round, turn) == (0, 0) {
                assert_eq!(seeds.len(), 15);
            }
        }
        dialed.sort_unstable();
        assert_eq!(dialed, stored, "round {round}");
    }
    // All of them have just failed. The loop looks at 16 of them and keeps none for later.
    for _ in 0..2 {
        assert!(tick(&srv, &mut seeds).await.is_empty());
        assert!(seeds.is_empty());
    }
    srv.stop_server().await;
}

/// Port of `TestLibp2pMaintainAlternatesHintsWithQueuedSeeds`: neither stored peers nor hints keep the
/// others from being dialed, and either of them has all dials when the others have none to make.
#[tokio::test]
async fn stored_peers_and_hints_take_turns() {
    let hints: Vec<AddrInfo> = (0..3).map(|_| unreachable(node_pid())).collect();
    let ids: Vec<String> = hints.iter().map(|hint| hint.id.to_string()).collect();
    let (_dir, srv) = node(ModernBackendConfig {
        dial_hints: hints,
        min_connected_peers: 3,
        ..Default::default()
    })
    .await;
    dials_over(&srv).await;
    let mut seeds = VecDeque::new();
    let count = |dialed: &[String]| {
        let hinted = ids.iter().map(|id| dialed.contains(id));
        let hinted: Vec<bool> = hinted.collect();
        let stored = dialed.iter().filter(|id| !ids.contains(id)).count();
        (stored, hinted)
    };

    after_backoff(&srv);
    let dialed = tick(&srv, &mut seeds).await;
    assert_eq!(count(&dialed), (0, vec![true; 3]));

    let mut stored: Vec<String> = (0..32).map(|net| store(&srv, net)).collect();
    let mut seen = Vec::new();
    for turn in 0..16 {
        after_backoff(&srv);
        let mut dialed = tick(&srv, &mut seeds).await;
        assert_eq!(count(&dialed), (2, vec![true, false, false]), "{turn}");
        if turn == 0 {
            assert_eq!(seeds.len(), 14);
        }
        dialed.retain(|id| !ids.contains(id));
        seen.extend(dialed);
    }
    seen.sort_unstable();
    stored.sort_unstable();
    assert_eq!(seen, stored);

    for want in [
        (2, vec![false, true, false]),
        (2, vec![false, false, true]),
        (3, vec![false; 3]),
    ] {
        let dialed = tick(&srv, &mut seeds).await;
        assert_eq!(count(&dialed), want);
    }
    srv.stop_server().await;
}

/// A hint that is stored as well does not go before others that are only hinted at.
#[tokio::test]
async fn a_stored_hint_has_its_turn_among_the_hints() {
    let hints = [(); 2].map(|()| unreachable(node_pid()));
    let (_dir, srv) = node(ModernBackendConfig {
        dial_hints: hints.to_vec(),
        min_connected_peers: 1,
        ..Default::default()
    })
    .await;
    dials_over(&srv).await;
    after_backoff(&srv);
    let db = srv.peerdb().unwrap();
    let [first, second] = &hints;
    db.record_connected(&second.id, &second.addrs, second.addrs.first());
    let mut seeds = VecDeque::new();
    for hint in [first, second] {
        assert_eq!(tick(&srv, &mut seeds).await, [hint.id.to_string()]);
    }
    srv.stop_server().await;
}

/// Those who are first among the peers we have only heard of are dialed most, so it is not always the
/// same ones (Go goes through its maps from a random start).
#[tokio::test]
async fn everybody_we_have_heard_of_may_be_the_first() {
    let (_dir, srv) = node(quiet(10)).await;
    let server = &srv.handles.read().clone().unwrap().transport.server;
    let peers = [(); 2].map(|()| unreachable(node_pid()));
    for peer in &peers {
        server.heard_of(&peer.id, &[peer.addrs[0].to_vec()]);
    }
    let first: HashSet<ModernPeerId> = (0..64).map(|_| server.known_peers().remove(0)).collect();
    assert_eq!(first.len(), 2);
    srv.stop_server().await;
}

/// The configured peers first, then stored ones and hints, then the DHT servers that we have met, and
/// last those we have only heard of, whether we take part in the DHT or not. A hint that is stored as
/// well is dialed as a hint, at both addresses.
#[tokio::test]
async fn whoever_we_know_is_dialed_in_the_end() {
    for discovery in [false, true] {
        let [configured, hint] = [(); 2].map(|()| unreachable(node_pid()));
        let (_dir, srv) = node(ModernBackendConfig {
            bootstrap_peers: vec![configured.clone()],
            dial_hints: vec![hint.clone()],
            min_connected_peers: 1,
            discovery,
            ..Default::default()
        })
        .await;
        // There is no refresh, which would find out that the DHT server is gone.
        assert!(!srv.refreshing_dht.swap(true, Ordering::AcqRel));
        dials_over(&srv).await;
        after_backoff(&srv);

        let [met, heard_of, unknown] = [(); 3].map(|()| unreachable(node_pid()));
        let handles = srv.handles.read().clone().unwrap();
        let raw = |peer: &AddrInfo| vec![peer.addrs[0].to_vec()];
        let server = &handles.transport.server;
        server.heard_of(&heard_of.id, &raw(&heard_of));
        server.add_kad_peer(met.id.clone(), raw(&met));
        server.add_kad_peer(unknown.id, Vec::new());
        let db = srv.peerdb().unwrap();
        let elsewhere = unreachable(hint.id.clone());
        db.record_connected(&hint.id, &elsewhere.addrs, elsewhere.addrs.first());
        let stored = store(&srv, 1);

        let mut seeds = VecDeque::new();
        let id = |peer: &AddrInfo| peer.id.to_string();
        let order = [id(&configured), stored, id(&hint), id(&met), id(&heard_of)];
        for (turn, id) in order.into_iter().enumerate() {
            assert_eq!(tick(&srv, &mut seeds).await, [id], "turn {turn}");
        }
        assert!(tick(&srv, &mut seeds).await.is_empty());
        let known = multiaddrs(&server.peer_addrs(&hint.id));
        assert_eq!(known, [hint.addrs, elsewhere.addrs].concat());
        srv.stop_server().await;
    }
}

/// Kademlia looks for more only when there are not enough to dial, counting those being dialed.
#[tokio::test]
async fn kademlia_is_asked_when_there_are_too_few_to_dial() {
    // It takes the connection and says nothing.
    let silent = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let hanging = || AddrInfo {
        id: node_pid(),
        addrs: vec![socket_to_multiaddr(silent.local_addr().unwrap())],
    };
    for (dialing, dialable, wanted) in [(0, 1, true), (0, 2, false), (1, 0, true), (1, 1, false)] {
        let (_dir, srv) = node(ModernBackendConfig {
            bootstrap_peers: (0..dialing).map(|_| hanging()).collect(),
            min_connected_peers: 2,
            discovery: true,
            ..Default::default()
        })
        .await;
        assert_eq!(srv.peer_mu.read().dialing.len(), dialing);
        (0..dialable).for_each(|net| drop(store(&srv, net)));
        let asked = || srv.refreshing_dht.load(Ordering::Acquire);
        assert!(!asked());
        srv.maintain_peers(&mut VecDeque::new());
        assert_eq!(asked(), wanted, "{dialing} dialing, {dialable} to dial");
        srv.stop_server().await;
    }
}

/// A start dials as many stored peers as are wanted, whatever else it dials.
#[tokio::test]
async fn a_start_dials_stored_peers() {
    let (_dir, srv) = node(quiet(10)).await;
    let mut stored: Vec<String> = (0..5).map(|net| store(&srv, net)).collect();
    stored.sort_unstable();
    srv.stop_server().await;
    let srv = start_node(ModernBackendConfig {
        bootstrap_peers: vec![unreachable(node_pid())],
        dial_hints: vec![unreachable(node_pid())],
        min_connected_peers: 3,
        peerstore_dir: srv.cfg.peerstore_dir.clone(),
        ..Default::default()
    })
    .await;
    dials_over(&srv).await;
    let mut dialed = failed(&srv);
    assert_eq!(dialed.len(), 2 + 3);
    dialed.retain(|id| stored.contains(id));
    assert_eq!(dialed.len(), 3);
    srv.stop_server().await;
}
