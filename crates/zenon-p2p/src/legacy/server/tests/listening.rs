//! The sockets of a server and what it says about them. Test names in the comments are those of
//! go-zenon-v1 `internal/p2p/legacy`.

use serde_json::Value;
use zenon_common::go_net::go_join_host_port;

use super::*;
use crate::discover::listen_udp;

fn discovering() -> LegacyServerConfig {
    LegacyServerConfig {
        discovery: true,
        ..config()
    }
}

/// The TCP port that `node` names in a PING, over what a record of it said.
async fn port_in_ping(node: &Node) -> u16 {
    let probe = listen_udp(generate_key(), "127.0.0.1:0", 0, None, "", &[]);
    let probe = probe.await.unwrap();
    let outdated = Node::new(node.id, node.ip, node.udp, 1);
    probe.bond(&outdated).await.unwrap();
    let known = || probe.closest(&node.sha, 1).pop().map_or(1, |n| n.tcp);
    wait_until("port learned", || known() != 1).await;
    probe.close().await;
    known()
}

/// UDP and TCP are bound one after the other, so the port is that of the socket meant.
#[tokio::test]
async fn others_are_told_the_tcp_port() {
    let key = generate_key();
    let srv = started(LegacyServerConfig {
        private_key: Some(key.clone()),
        ..discovering()
    })
    .await;
    let port = srv.listen_addr().unwrap().port();
    let node = srv.self_node();
    assert_eq!((node.ip, node.tcp), (Ipv4Addr::LOCALHOST.into(), port));

    // In the hello.
    let id = generate_key();
    let client = new_rlpx_tcp(TcpStream::connect(node.tcp_addr()).await.unwrap());
    client.do_enc_handshake(&id, Some(&node)).await.unwrap();
    let hello = make_proto_handshake(&id, BASE_PROTOCOL_VERSION, "probe", vec![]);
    let hello = client.do_proto_handshake(&hello).await.unwrap();
    assert_eq!(hello.listen_port, u64::from(port));

    assert_eq!(port_in_ping(&node).await, port);
    srv.stop_server().await;
}

/// Port of `TestLegacyServerMaintainPeersLoopSeedCooldownAndDiscoveryLookup`, part B: a server that
/// knows one seed finds another node through it.
#[tokio::test]
async fn a_lookup_finds_more_peers() {
    // These two look for peers just once, which may connect them with each other.
    let idle = || LegacyServerConfig {
        dial_interval: Duration::from_secs(3600),
        ..discovering()
    };
    let (seed, third) = (started(idle()).await, started(idle()).await);
    let table = third.running().unwrap().table.clone().unwrap();
    table.bond(&seed.self_node()).await.unwrap();
    let of_seed = seed.running().unwrap().table.clone().unwrap();
    let all = [0; 32];
    wait_until("third node known", || !of_seed.closest(&all, 1).is_empty()).await;

    let srv = started(LegacyServerConfig {
        min_peers: 2,
        bootstrap_nodes: vec![seed.self_node()],
        dial_interval: Duration::from_millis(40),
        ..discovering()
    })
    .await;
    wait_until("both dialed", || srv.peer_count() == 2).await;
    // The side that was dialed admits the peer on its own, so maybe a little later.
    let id = srv.self_node().id;
    for peer in [&seed, &third] {
        let admitted = || peer.peers().iter().any(|p| p.id() == id);
        wait_until("dialer admitted", admitted).await;
    }
    for srv in [srv, seed, third] {
        srv.stop_server().await;
    }
}

/// Port of `TestLegacyServerWildcardBindWithDiscovery`.
#[tokio::test]
async fn a_wildcard_address_with_discovery() {
    for listen_addr in ["0.0.0.0:0", "[::]:0", ":0"] {
        let srv = started(LegacyServerConfig {
            listen_addr: listen_addr.into(),
            ..discovering()
        })
        .await;
        let (node, bound) = (srv.self_node(), srv.listen_addr().unwrap());
        assert_eq!(node.ip, Ipv4Addr::LOCALHOST, "{listen_addr}");
        assert_eq!(node.tcp, bound.port(), "{listen_addr}");
        assert_ne!(node.udp, 0, "{listen_addr}");
        srv.stop_server().await;
    }
}

/// The sockets for the hosts of the settings are where those of go-zenon-v1 are
/// (`tools/go-v1-config/run.sh`), or its error is ours.
#[tokio::test]
async fn hosts_are_listened_on_like_in_go_v1() {
    let recorded: Value = serde_json::from_str(include_str!(
        "../../../../../zenon-common/tests/fixtures/go_v1_hosts.json"
    ))
    .unwrap();
    // Not every machine has these addresses.
    let has = |ip: Ipv6Addr| std::net::TcpListener::bind((ip, 0)).is_ok();
    let (has_loopback, has_all) = (has(Ipv6Addr::LOCALHOST), has(Ipv6Addr::UNSPECIFIED));
    let listeners = recorded["listeners"].as_array().unwrap();
    assert!(listeners.len() > 20);
    for case in listeners {
        let host = case["host"].as_str().unwrap();
        let listen_addr = go_join_host_port(host, 0);
        let srv = LegacyServer::new(LegacyServerConfig {
            listen_addr: listen_addr.clone(),
            ..discovering()
        });
        if let Some(error) = case["error"].as_str() {
            let got = srv.start_server().await.unwrap_err().to_string();
            assert!(got.ends_with(error), "{host}: {got} instead of {error}");
            continue;
        }
        let mut bound: IpAddr = case["bound"].as_str().unwrap().parse().unwrap();
        if bound == Ipv6Addr::LOCALHOST && !has_loopback {
            continue;
        }
        if bound.is_unspecified() && !has_all {
            bound = Ipv4Addr::UNSPECIFIED.into();
        }
        srv.start_server().await.unwrap();
        assert_eq!(srv.listen_addr().unwrap().ip(), bound, "{host}");
        srv.stop_server().await;
        let udp = bind_udp_socket(&listen_addr).await.unwrap();
        assert_eq!(udp.local_addr().unwrap().ip(), bound, "UDP of {host}");
    }
}

/// The addresses that Go refuses before it asks the system. A port is always a number here.
#[tokio::test]
async fn a_port_that_is_none_is_refused() {
    for port in [-1, 65_536] {
        let srv = LegacyServer::new(LegacyServerConfig {
            listen_addr: go_join_host_port("127.0.0.1", port),
            ..discovering()
        });
        let err = srv.start_server().await.unwrap_err().to_string();
        let reason = format!("listen tcp: address {port}: invalid port");
        assert!(err.ends_with(&reason), "{err}");
    }
}

/// The server does not run without the identities it stored.
#[tokio::test]
async fn a_store_that_does_not_open_fails_the_start() {
    let scratch = ScratchDir::new("p2p_server_store").unwrap();
    let dir = scratch.path().join("nodes").to_str().unwrap().to_owned();
    let open = || NodeDb::open(&dir, Arc::new(SystemClock), NodeDbLimits::default(), &[]);
    let in_use = open().unwrap();
    let srv = LegacyServer::new(LegacyServerConfig {
        node_database: dir.clone(),
        ..discovering()
    });
    assert!(srv.start_server().await.is_err());
    assert!(!srv.is_running());
    in_use.close();
    srv.start_server().await.unwrap();
    assert!(open().is_err(), "the server does not use the store");
    srv.stop_server().await;
}

/// Any UDP port will do if any TCP port does, and otherwise none but that of the TCP port.
#[tokio::test]
async fn the_udp_port_is_taken() {
    // The TCP port with the same number is ours too until the server is to have it.
    let (tcp, _udp) = both_ports().await;
    let addr = tcp.local_addr().unwrap();
    let srv = |listen_addr: String| {
        LegacyServer::new(LegacyServerConfig {
            listen_addr,
            ..discovering()
        })
    };
    let (any, key) = (srv("127.0.0.1:0".into()), generate_key());
    let table = any.discover(&key, addr.port()).await.unwrap();
    let node = table.self_node();
    assert_eq!(node.tcp, addr.port());
    assert!(node.udp != 0 && node.udp != node.tcp, "{node}");
    assert_eq!(port_in_ping(node).await, node.tcp);
    table.close().await;

    drop(tcp);
    assert!(srv(addr.to_string()).start_server().await.is_err());
    // Nor does the failed start keep the TCP port.
    TcpListener::bind(addr).await.unwrap();
}

/// What Go `NewServer` puts in place of settings left empty.
#[test]
fn settings_left_empty_have_defaults() {
    let srv = LegacyServer::new(LegacyServerConfig::default());
    assert_eq!(srv.cfg.name, "znn-node");
    assert_eq!(srv.cfg.listen_addr, "0.0.0.0:35995");
    assert_eq!(srv.cfg.min_peers, 8);
    assert_eq!(srv.cfg.max_peers, 60);
    assert_eq!(srv.cfg.max_pending_peers, 50);
    assert_eq!(srv.cfg.dial_interval, Duration::from_secs(5));
    assert_eq!(srv.cfg.handshake_timeout, Duration::from_secs(5));
}

/// A server without protocols says it has one, as Go `NewServer` has it.
#[tokio::test]
async fn the_hello_names_the_protocols() {
    for (protocols, caps) in [
        (vec![], [Cap::new("eth", 61)]),
        (vec![panics::listening()], [Cap::new("tst", 1)]),
    ] {
        let srv = started(LegacyServerConfig {
            protocols,
            ..config()
        })
        .await;
        let (key, node) = (generate_key(), srv.self_node());
        let client = new_rlpx_tcp(TcpStream::connect(node.tcp_addr()).await.unwrap());
        client.do_enc_handshake(&key, Some(&node)).await.unwrap();
        let ours = make_proto_handshake(&key, BASE_PROTOCOL_VERSION, "probe", vec![]);
        let theirs = client.do_proto_handshake(&ours).await.unwrap();
        assert_eq!(
            (theirs.name.as_str(), &theirs.caps[..]),
            ("znn-node", &caps[..])
        );
        srv.stop_server().await;
    }
}
