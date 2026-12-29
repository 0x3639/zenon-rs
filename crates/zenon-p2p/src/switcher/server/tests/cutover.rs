//! Known peers are handed over at the switch (go-zenon-v1 #120).

use super::*;
use zenon_common::logs::{with_logger, ChannelLogger, Level, SaveLogs};
use zenon_common::time::RealClock;

use crate::discover::privkey_id;
use crate::message::send;
use crate::modern::backend::{
    peer_id_from_ecdsa, ModernBackend, ModernBackendConfig, ModernBackendHandle,
};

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

    /// One that dials nobody after the switch.
    async fn waiting() -> Self {
        Self::started(|cfg| {
            let new = ModernBackendConfig {
                private_key: cfg.private_key.clone(),
                max_peers: cfg.max_peers,
                no_dial: true,
                listen_addr: cfg.listen_addr.clone(),
                ..ModernBackendConfig::default()
            };
            let factory = move || Arc::new(ModernBackendHandle::new(new.clone())) as _;
            cfg.new_libp2p = Some(Arc::new(factory));
        })
        .await
    }

    /// Activates the spork and waits for the new backend.
    async fn switch(&self) {
        let legacy = self.srv.active_backend().unwrap();
        self.oracle.set_active(true);
        wait_for_condition(Duration::from_secs(20), "the switch", || {
            let active = self.srv.active_backend();
            active.is_some_and(|b| !Arc::ptr_eq(&b, &legacy))
        })
        .await;
    }

    /// Waits until the only peer is `other`, connected to the address it listens on. We have dialed
    /// it then, if `other` dials nobody: it would also dial from the port it listens on.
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

/// Greets the remote, and counts in `heard` the sessions that run over libp2p and have been greeted.
fn greeting(heard: Arc<AtomicUsize>) -> Protocol {
    Protocol {
        name: "znn".to_owned(),
        version: 61,
        length: 9,
        run: Arc::new(move |peer, rw| {
            let heard = Arc::clone(&heard);
            Box::pin(async move {
                send(&*rw, 0, &"hello").await?;
                let greeting: String = rw.read_msg().await?.decode()?;
                assert_eq!(greeting, "hello");
                let over_libp2p = usize::from(peer.remote_addr().network() == "libp2p");
                heard.fetch_add(over_libp2p, Ordering::SeqCst);
                let ended = rw.read_msg().await;
                heard.fetch_sub(over_libp2p, Ordering::SeqCst);
                ended.map(drop)
            })
        }),
    }
}

/// Port of `TestSwitcherTwoNodeAutoReconnectAcrossSporkWithEmptyBootstrapPeers`: both nodes look at
/// one oracle, and both may dial. It is left open who switches first and whose connection stays.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn nodes_that_switch_together_go_on_talking() {
    let oracle = FakeOracle::new(false);
    let heard = [(); 2].map(|()| Arc::new(AtomicUsize::new(0)));
    let node = |heard: &Arc<AtomicUsize>| {
        let (oracle, protocol) = (Arc::clone(&oracle), greeting(Arc::clone(heard)));
        Fixture::started(move |cfg| {
            cfg.oracle = Some(oracle);
            cfg.protocols = vec![protocol];
        })
    };
    let nodes: [Fixture; 2] = tokio::join!(node(&heard[0]), node(&heard[1])).into();
    let connected = || nodes.iter().all(|node| node.srv.peer_count() == 1);
    nodes[0].srv.add_peer(nodes[1].node.clone());
    wait_for_condition(Duration::from_secs(20), "the legacy session", connected).await;

    oracle.set_active(true);
    wait_for_condition(Duration::from_secs(20), "one session that works", || {
        let heard = heard.each_ref().map(|heard| heard.load(Ordering::SeqCst));
        connected() && heard == [1, 1]
    })
    .await;
    tokio::join!(nodes[0].srv.stop_server(), nodes[1].srv.stop_server());
}

/// Each of the two that may switch last finds the one that has switched already: the one that
/// dialed it knows its address, the other one only the port from its handshake. When the first one
/// switches it hangs up, so both cases also need the peers of the last minutes.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn nodes_without_bootstrap_peers_find_each_other_again() {
    for dialer_is_last in [true, false] {
        let (first, last) = tokio::join!(Fixture::waiting(), Fixture::started(|_| {}));
        let (dialer, dialed) = match dialer_is_last {
            true => (&last, &first),
            false => (&first, &last),
        };
        dialer.srv.add_peer(dialed.node.clone());
        wait_for_condition(Duration::from_secs(20), "the legacy session", || {
            dialer.srv.peer_count() == 1 && dialed.srv.peer_count() == 1
        })
        .await;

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
    let seeder = Fixture::waiting().await;
    let stale = Node::new(seeder.node.id, seeder.node.ip, 0, free_port());
    let srv = Fixture::started(|cfg| cfg.seeders = vec![stale.to_string()]).await;
    seeder.srv.add_peer(srv.node.clone());
    wait_for_condition(Duration::from_secs(20), "the legacy session", || {
        srv.srv.peer_count() == 1 && seeder.srv.peer_count() == 1
    })
    .await;
    seeder.switch().await;
    wait_for_condition(Duration::from_secs(20), "the end of the session", || {
        srv.srv.peer_count() == 0
    })
    .await;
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
    let srv = Fixture::new(|cfg| cfg.seeders = vec![seeder.node.to_string()]);
    srv.oracle.set_active(true);
    srv.srv.start_server().await.unwrap();
    srv.dials(&seeder.node).await;
    tokio::join!(srv.srv.stop_server(), seeder.srv.stop_server());

    let srv = Fixture::new(|cfg| {
        cfg.seeders = vec![seeder.node.to_string()];
        cfg.p2p_backend = P2pBackend::libp2p();
    });
    assert!(srv.srv.libp2p_config(&[]).bootstrap_peers.is_empty());
}

/// go-zenon-v1 logs the same, except that Go words the error of the seeder with spaces around in
/// another way. The legacy server takes that one for invalid, the switch does not.
#[test]
fn an_invalid_entry_is_logged_once_by_the_server_it_is_meant_for() {
    with_log(|logger, saved| Box::pin(invalid_entries_are_logged_once(logger, saved)));
}

/// Runs `test` on this thread, with the log it writes.
fn with_log(test: impl for<'a> FnOnce(&'a ChannelLogger, &'a SaveLogs) -> BoxFuture<'a, ()>) {
    let clock = Arc::new(RealClock);
    let saved = SaveLogs::new(Arc::clone(&clock) as _);
    let logger = ChannelLogger::with_sink(Level::WARN, clock, Arc::new(saved.clone()));
    let mut runtime = tokio::runtime::Builder::new_current_thread();
    let runtime = runtime.enable_all().build().unwrap();
    with_logger(Arc::clone(&logger), || {
        runtime.block_on(test(&logger, &saved));
    });
}

async fn invalid_entries_are_logged_once(logger: &ChannelLogger, saved: &SaveLogs) {
    let log = || {
        logger.flush();
        saved.contents()
    };
    let about_entries = || -> Vec<String> {
        let log = log();
        let lines = log.lines().filter(|line| line.contains("p2p: "));
        lines
            .map(|l| l[l.find("msg=").unwrap()..].to_owned())
            .collect()
    };
    let invalid_seeder = |raw: &str, why: &str| {
        let err = format!("p2p: invalid enode URL: {why}");
        format!(r#"msg="legacy p2p: ignoring invalid seeder" raw={raw} err="{err}""#)
    };

    let seeder = Fixture::started(|cfg| cfg.p2p_backend = P2pBackend::libp2p()).await;
    let spaced = format!(" {} ", seeder.node);
    let srv = Fixture::started(|cfg| {
        cfg.seeders = vec!["nonsense".to_owned(), spaced.clone()];
        cfg.bootstrap_peers = vec!["nonsense".to_owned()];
        cfg.swap_retry_base = Duration::from_millis(20);
        cfg.swap_retry_cap = Duration::from_millis(20);
    })
    .await;
    let mut expected = vec![
        invalid_seeder("nonsense", r#"invalid scheme \"\" (want \"enode\")"#),
        invalid_seeder(
            &format!("\"{spaced}\""),
            &format!(r#"parse \"{spaced}\": first path segment in URL cannot contain colon"#),
        ),
    ];
    assert_eq!(about_entries(), expected);

    // The first attempts to start the other server fail.
    srv.srv.active_backend().unwrap().stop().await;
    let port_in_use = TcpListener::bind(srv.node.tcp_addr()).unwrap();
    srv.oracle.set_active(true);
    let failed = "failed to start libp2p backend";
    wait_for_condition(Duration::from_secs(20), "failed attempts", || {
        log().matches(failed).count() > 1
    })
    .await;
    drop(port_in_use);
    srv.dials(&seeder.node).await;
    let err = r#"failed to parse multiaddr \"nonsense\": must begin with /"#;
    expected.push(format!(
        r#"msg="libp2p: ignoring invalid bootstrap multiaddr" addr=nonsense err="{err}""#
    ));
    assert_eq!(about_entries(), expected);
    tokio::join!(srv.srv.stop_server(), seeder.srv.stop_server());
}

/// The libp2p server of go-zenon-v1 logs the entries that are meant for it when it starts.
#[test]
fn a_switch_that_is_not_wanted_any_more_logs_nothing() {
    with_log(|logger, saved| {
        Box::pin(async move {
            let legacy = MockBackend::new(1);
            let gate = Arc::new(Notify::new());
            legacy.mu.lock().stop_gate = Some(Arc::clone(&gate));
            let factory = Arc::clone(&legacy);
            let srv = Fixture::started(|cfg| {
                cfg.new_legacy = Some(Arc::new(move || Arc::clone(&factory) as Arc<dyn Server>));
                cfg.bootstrap_peers = vec!["nonsense".to_owned()];
            })
            .await;
            srv.oracle.set_active(true);
            wait_for_condition(Duration::from_secs(20), "the stop", || legacy.is_stopped()).await;
            let stops = Arc::clone(&srv.srv);
            let stopped = tokio::spawn(async move { stops.stop_server().await });
            wait_for_condition(Duration::from_secs(20), "the other stop", || {
                srv.srv
                    .lifecycle
                    .try_lock()
                    .is_ok_and(|state| state.stop_token.is_none())
            })
            .await;
            gate.notify_one();
            stopped.await.unwrap();
            logger.flush();
            assert_eq!(saved.contents(), "");
        })
    });
}

/// `stop` finds the switch anywhere between the end of the legacy server and the start of the other
/// one, and waits until whoever has the port gives it up.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_port_is_free_after_a_stop_during_the_switch() {
    let addr = std::net::SocketAddr::from((Ipv4Addr::LOCALHOST, free_port()));
    for run in 0..50 {
        let srv = Fixture::started(|cfg| cfg.listen_addr = addr.to_string()).await;
        let legacy = srv.srv.active_backend().unwrap();
        srv.oracle.set_active(true);
        let still_legacy = |b: Arc<dyn Server>| Arc::ptr_eq(&b, &legacy);
        while srv.srv.active_backend().is_some_and(still_legacy) {
            tokio::task::yield_now().await;
        }
        let later = Instant::now() + Duration::from_micros(20 * run);
        while Instant::now() < later {
            tokio::task::yield_now().await;
        }
        srv.srv.stop_server().await;
        let tcp = TcpListener::bind(addr);
        tcp.unwrap_or_else(|err| panic!("run {run}: {err}"));
        let udp = UdpSocket::bind(addr);
        udp.unwrap_or_else(|err| panic!("run {run}: {err}"));
    }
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
        cfg.bootstrap_peers = vec![format!("{}/p2p/{}", libp2p.addrs[0], libp2p.id)];
        cfg.seeders = vec![
            at(&seeder, "192.0.2.33:35997").to_string(),
            at(&generate_key(), "192.0.2.34:0").to_string(),
            at(&ours, "192.0.2.35:35997").to_string(),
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

/// Port of `withoutStrings`, which compares each address with those of the configuration.
#[test]
fn a_hint_with_nothing_but_configured_addresses_is_dropped() {
    let (peer, other) = (generate_key(), generate_key());
    let at = |key: &SigningKey, hosts: &[u8]| AddrInfo {
        id: peer_id_from_ecdsa(key),
        addrs: hosts
            .iter()
            .map(|host| format!("/ip4/192.0.2.{host}/tcp/35995").parse().unwrap())
            .collect(),
    };
    let configured = [at(&other, &[3]), at(&peer, &[1, 2]), at(&peer, &[4])];
    for (hint, known) in [
        (at(&peer, &[1]), true),
        (at(&peer, &[2]), true),
        (at(&peer, &[1, 2]), true),
        (at(&peer, &[2, 4]), true),
        (at(&peer, &[3]), false),
        (at(&peer, &[2, 3]), false),
        (at(&other, &[1]), false),
    ] {
        assert_eq!(is_configured(&configured, &hint), known, "{hint:?}");
    }
}

/// Go takes `::ffff:a.b.c.d` for the IPv4 address: `IsUnspecified` and `To4` in
/// `LegacyEndpointToMultiaddr`.
#[test]
fn a_mapped_address_is_an_ipv4_address() {
    let mut node = node_at(&generate_key(), 35996);
    let mut addr = |ip: &str| {
        node.ip = ip.parse().unwrap();
        libp2p_addr(&node).map(|info| info.addrs[0].to_string())
    };
    let ip4 = Some("/ip4/203.0.113.21/tcp/35996".to_owned());
    assert_eq!(addr("::ffff:203.0.113.21"), ip4);
    assert_eq!(addr("203.0.113.21"), ip4);
    assert_eq!(addr("::ffff:0.0.0.0"), None);
    assert_eq!(addr("0.0.0.0"), None);
    assert_eq!(addr("::"), None);
    let ip6 = Some("/ip6/2001:db8::1/tcp/35996".to_owned());
    assert_eq!(addr("2001:db8::1"), ip6);
}
