//! Known peers are handed over at the switch (go-zenon-v1 #120).

use super::*;
use crate::discover::privkey_id;
use crate::modern::backend::{peer_id_from_ecdsa, ModernBackend};

fn node_at(key: &SigningKey, port: u16) -> Node {
    Node::new(privkey_id(key), IpAddr::V4(Ipv4Addr::LOCALHOST), port, port)
}

/// A real switcher without bootstrap peers and without an address book.
struct Fixture {
    srv: Arc<SwitcherServer>,
    oracle: Arc<FakeOracle>,
    node: Node,
}

impl Fixture {
    fn new(customize: impl FnOnce(&mut SwitcherConfig)) -> Self {
        let (oracle, key, port) = (FakeOracle::new(false), generate_key(), free_port());
        let node = node_at(&key, port);
        let mut cfg = SwitcherConfig {
            private_key: Some(key),
            max_peers: 8,
            min_connected_peers: 1,
            listen_addr: format!("127.0.0.1:{port}"),
            oracle: Some(Arc::clone(&oracle) as Arc<dyn SporkOracle>),
            poll_interval: Duration::from_millis(20),
            ..SwitcherConfig::default()
        };
        customize(&mut cfg);
        let srv = SwitcherServer::new(cfg);
        Self { srv, oracle, node }
    }

    async fn started(customize: impl FnOnce(&mut SwitcherConfig)) -> Self {
        let new = Self::new(customize);
        new.srv.start_server().await.unwrap();
        new
    }

    /// Activates the spork and waits for the new backend.
    async fn switch(&self) {
        let legacy = self.srv.active_backend().unwrap();
        self.oracle.set_active(true);
        self.srv.notify_activation();
        wait_for_condition(Duration::from_secs(20), "the switch", || {
            let active = self.srv.active_backend();
            active.is_some_and(|b| !Arc::ptr_eq(&b, &legacy))
        })
        .await;
    }

    /// Waits until the only peer is `other`, connected to the address it listens on, which means
    /// that we dialed it.
    async fn dials(&self, other: &Node) {
        let at = format!("/ip4/127.0.0.1/tcp/{}", other.tcp);
        wait_for_condition(Duration::from_secs(20), "an outbound peer", || {
            let peers = self.srv.peers();
            peers.len() == 1
                && peers[0].id() == other.id
                && peers[0].remote_addr().to_string() == at
        })
        .await;
    }
}

/// Port of `TestSwitcherTwoNodeAutoReconnectAcrossSporkWithEmptyBootstrapPeers`, once for each of
/// the two that may switch last and so has to find the other one: the one that dialed it knows its
/// address, the other one only the port from its handshake. When the first one switches it hangs
/// up, so both cases also need the peers of the last minutes.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn nodes_without_bootstrap_peers_find_each_other_again() {
    for dialer_is_last in [true, false] {
        let (dialer, dialed) = tokio::join!(Fixture::started(|_| {}), Fixture::started(|_| {}));
        dialer.srv.add_peer(dialed.node.clone());
        wait_for_condition(Duration::from_secs(20), "the legacy session", || {
            dialer.srv.peer_count() == 1 && dialed.srv.peer_count() == 1
        })
        .await;

        let (first, last) = match dialer_is_last {
            true => (&dialed, &dialer),
            false => (&dialer, &dialed),
        };
        first.switch().await;
        wait_for_condition(Duration::from_secs(20), "the end of the session", || {
            last.srv.peer_count() == 0
        })
        .await;
        last.switch().await;
        last.dials(&first.node).await;
        wait_for_condition(Duration::from_secs(20), "the inbound peer", || {
            first.srv.peer_count() == 1
        })
        .await;
        tokio::join!(first.srv.stop_server(), last.srv.stop_server());
    }
}

/// Port of `TestSwitcherCutoverReachesMovedSeederViaLiveHint`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_seeder_that_moved_is_found_where_it_was_last_seen() {
    let seeder = Fixture::started(|_| {}).await;
    let stale = Node::new(seeder.node.id, seeder.node.ip, 0, free_port());
    let srv = Fixture::started(|cfg| cfg.legacy_bootstrap_nodes = vec![stale]).await;
    seeder.srv.add_peer(srv.node.clone());
    wait_for_condition(Duration::from_secs(20), "the legacy session", || {
        srv.srv.peer_count() == 1 && seeder.srv.peer_count() == 1
    })
    .await;
    seeder.switch().await;
    srv.switch().await;
    srv.dials(&seeder.node).await;
    tokio::join!(srv.srv.stop_server(), seeder.srv.stop_server());
}

/// The peers are asked for before the legacy backend stops, and not forgotten when the new one
/// does not start at once.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn known_nodes_survive_a_failed_start() {
    let other = Fixture::new(|cfg| cfg.p2p_backend = P2pBackend::libp2p());
    other.srv.start_server().await.unwrap();
    let legacy = MockBackend::new(1);
    legacy.mu.lock().known_nodes = vec![other.node.clone()];
    let factory = Arc::clone(&legacy);
    let srv = Fixture::started(|cfg| {
        cfg.new_legacy = Some(Arc::new(move || Arc::clone(&factory) as Arc<dyn Server>));
        cfg.swap_retry_base = Duration::from_millis(20);
        cfg.swap_retry_cap = Duration::from_millis(20);
    })
    .await;
    let port_in_use = TcpListener::bind(srv.node.tcp_addr()).unwrap();
    srv.oracle.set_active(true);
    wait_for_condition(Duration::from_secs(20), "the stop", || legacy.is_stopped()).await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(srv.srv.active_backend().is_none(), "it should not start");
    drop(port_in_use);
    srv.dials(&other.node).await;
    tokio::join!(srv.srv.stop_server(), other.srv.stop_server());
}

/// A node that starts after the switch dials the legacy seeders as well, unless the configuration
/// asks for the libp2p backend.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn seeders_are_dialed_by_a_start_after_the_switch() {
    let seeder = Fixture::new(|_| {});
    seeder.oracle.set_active(true);
    seeder.srv.start_server().await.unwrap();
    let srv = Fixture::new(|cfg| cfg.legacy_bootstrap_nodes = vec![seeder.node.clone()]);
    srv.oracle.set_active(true);
    srv.srv.start_server().await.unwrap();
    srv.dials(&seeder.node).await;
    tokio::join!(srv.srv.stop_server(), seeder.srv.stop_server());

    let srv = Fixture::new(|cfg| {
        cfg.legacy_bootstrap_nodes = vec![seeder.node.clone()];
        cfg.p2p_backend = P2pBackend::libp2p();
    });
    assert!(srv.srv.libp2p_config(&[]).bootstrap_peers.is_empty());
}

/// Ports of `TestBuildCutoverBootstrapPeersInboundOutboundAndSeeders` and
/// `TestSwitcherCutoverMigratedLegacyPeersDialedButOriginCapped`. A legacy peer decides itself
/// that it is known to us and with which port, and discovery takes the word of others for the
/// address of a node. So neither may gain anything but a dial.
#[test]
fn only_configured_nodes_are_exempt_after_the_switch() {
    let [ours, peer, seeder, listed] = std::array::from_fn(|_| generate_key());
    let libp2p = AddrInfo {
        id: peer_id_from_ecdsa(&listed),
        addrs: vec!["/ip4/192.0.2.1/tcp/1".parse().unwrap()],
    };
    let at = |key: &SigningKey, addr: &str| {
        let addr: std::net::SocketAddr = addr.parse().unwrap();
        Node::new(privkey_id(key), addr.ip(), 30303, addr.port())
    };
    let info = |key: &SigningKey, addrs: &[&str]| AddrInfo {
        id: peer_id_from_ecdsa(key),
        addrs: addrs.iter().map(|a| a.parse().unwrap()).collect(),
    };
    let srv = Fixture::new(|cfg| {
        cfg.private_key = Some(ours.clone());
        cfg.libp2p_bootstrap_peers = vec![libp2p.clone()];
        cfg.legacy_bootstrap_nodes = vec![
            at(&seeder, "192.0.2.33:35997"),
            at(&generate_key(), "192.0.2.34:0"),
            at(&ours, "192.0.2.35:35997"),
        ];
    });
    let mut known = vec![
        at(&peer, "203.0.113.20:35996"),
        // The configured entry says the same.
        at(&seeder, "192.0.2.33:35997"),
        at(&seeder, "192.0.2.99:35997"),
        at(&peer, "[2001:db8::1]:35996"),
        at(&peer, "[::ffff:203.0.113.21]:35996"),
        // Nobody to dial.
        at(&ours, "192.0.2.35:35997"),
        at(&peer, "203.0.113.22:0"),
        at(&peer, "0.0.0.0:35996"),
        at(&peer, "[::]:35996"),
    ];
    let mut nobody = at(&peer, "203.0.113.23:35996");
    nobody.id = NodeId::ZERO;
    known.push(nobody);
    // Not a point of the curve.
    let mut nobody = at(&peer, "203.0.113.24:35996");
    nobody.id = NodeId([0xff; 64]);
    known.push(nobody);

    let cfg = srv.srv.libp2p_config(&known);
    let configured = info(&seeder, &["/ip4/192.0.2.33/tcp/35997"]);
    assert_eq!(cfg.bootstrap_peers, [libp2p.clone(), configured]);
    let hints = [
        info(&peer, &["/ip4/203.0.113.20/tcp/35996"]),
        info(&seeder, &["/ip4/192.0.2.99/tcp/35997"]),
        info(&peer, &["/ip6/2001:db8::1/tcp/35996"]),
        info(&peer, &["/ip4/203.0.113.21/tcp/35996"]),
    ];
    assert_eq!(cfg.dial_hints, hints);

    let backend = ModernBackend::new(cfg);
    let origin = "/ip4/203.0.113.20/tcp/35996".parse().unwrap();
    for (key, group) in [(&peer, "4:203.0"), (&seeder, ""), (&listed, "")] {
        let id = peer_id_from_ecdsa(key);
        assert_eq!(backend.inbound_origin_group(&id, Some(&origin)), group);
    }
}
