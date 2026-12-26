//! Whom the server knows when a libp2p server takes over (go-zenon-v1 `swap` in
//! `internal/p2p/switcher/switcher.go`).

use super::*;
use crate::discover::clock::TestClock;

/// How long `swap` takes a former peer into account.
const AGE: Duration = Duration::from_secs(120);

fn known(srv: &LegacyServer) -> Vec<(NodeId, u16)> {
    let nodes = srv.known_nodes();
    nodes.iter().map(|n| (n.id, n.tcp)).collect()
}

/// The port rules of Go `TestBuildCutoverBootstrapPeersInboundOutboundAndSeeders` and
/// `TestBuildCutoverDialHintsSkipsInboundWithoutListenPort`.
#[test]
fn a_peer_listens_where_we_dialed_it_or_where_it_says() {
    let id = privkey_id(&generate_key());
    let listener = |inbound, addr: &str, listen_port| {
        let conn = Conn {
            transport: Rlpx::new(tokio::io::empty(), tokio::io::sink()),
            inbound,
            id,
            caps: Vec::new(),
            name: String::new(),
            remote_addr: RemoteAddr::Tcp(addr.parse().unwrap()),
            listen_port,
        };
        conn.listener().map(|n| (n.id, n.ip.to_string(), n.tcp))
    };
    for (inbound, addr, listen_port, want) in [
        (false, "198.51.100.10:35995", 35995, 35995),
        (false, "198.51.100.10:35995", 1, 35995),
        (false, "198.51.100.10:35995", 0, 35995),
        (false, "198.51.100.10:0", 35996, 35996),
        // The port that an inbound peer dialed from says nothing.
        (true, "198.51.100.10:59123", 35996, 35996),
        (true, "198.51.100.10:59123", 0, 0),
        (true, "[::ffff:198.51.100.10]:59123", 35996, 35996),
    ] {
        let got = listener(inbound, addr, listen_port);
        let want = (id, "198.51.100.10".to_owned(), want);
        assert_eq!(got, Some(want), "{inbound} {addr} {listen_port}");
    }
    assert!(listener(true, "[2001:db8::1]:59123", 35996).is_some());
    // Without the interface, that is no address.
    assert_eq!(listener(true, "[fe80::1]:59123", 35996), None);
}

/// Peers are named first, then recent peers, then the nodes of the table.
#[tokio::test]
async fn peers_come_before_recent_ones_and_the_table() {
    let clock = TestClock::new();
    let seed = started(LegacyServerConfig {
        discovery: true,
        ..config()
    })
    .await;
    // It asks the network for more nodes, as one peer is not enough.
    let srv = started(LegacyServerConfig {
        min_peers: 3,
        discovery: true,
        bootstrap_nodes: vec![seed.self_node()],
        clock: Arc::clone(&clock) as Arc<dyn Clock>,
        ..config()
    })
    .await;
    let entry = |s: &Arc<LegacyServer>| (s.self_node().id, s.self_node().tcp);
    let (seed_entry, srv_entry) = (entry(&seed), entry(&srv));
    // As a peer, as a recent one, and out of the table.
    wait_until("the seed is known", || known(&srv) == [seed_entry; 3]).await;
    let inbound = || known(&seed).starts_with(&[srv_entry; 2]);
    wait_until("the inbound peer is known", inbound).await;

    let late = started(config()).await;
    let late_entry = entry(&late);
    srv.add_peer(late.self_node());
    wait_until("one more peer", || srv.peer_count() == 2).await;
    seed.stop_server().await;
    wait_until("the seed is gone", || srv.peer_count() == 1).await;
    let nodes = known(&srv);
    assert_eq!((nodes[0], nodes[3]), (late_entry, seed_entry), "{nodes:?}");
    let mut recent = [nodes[1], nodes[2]];
    recent.sort_unstable();
    let mut want = [seed_entry, late_entry];
    want.sort_unstable();
    assert_eq!(recent, want);

    // Both entries are as old as their last event.
    clock.advance(AGE);
    assert_eq!(known(&srv).len(), 4);
    clock.advance(Duration::from_nanos(1));
    assert_eq!(known(&srv), [late_entry, seed_entry]);
    srv.stop_server().await;
    assert_eq!(known(&srv), []);
    late.stop_server().await;
}

/// A peer counts as recent from the end of its session on, unless that says it is of no use.
#[tokio::test]
async fn a_peer_that_ended_well_is_remembered() {
    let clock = TestClock::new();
    let srv = started(LegacyServerConfig {
        clock: Arc::clone(&clock) as Arc<dyn Clock>,
        ..config()
    })
    .await;
    let other = started(config()).await;
    let entry = (other.self_node().id, other.self_node().tcp);
    for (reason, remembered) in [
        (DiscReason::QUITTING, true),
        (DiscReason::USELESS_PEER, false),
        (DiscReason::REQUESTED, true),
        (DiscReason::TOO_MANY_PEERS, false),
    ] {
        srv.add_peer(other.self_node());
        wait_until("connected", || srv.peer_count() == 1).await;
        if remembered {
            // Not from its beginning, which nothing but a bad end makes us forget.
            clock.advance(2 * AGE);
        }
        srv.peers()[0].disconnect(reason);
        wait_until("disconnected", || srv.peer_count() == 0).await;
        let want = if remembered { vec![entry] } else { Vec::new() };
        assert_eq!(known(&srv), want, "{reason}");
        clock.advance(2 * AGE);
        assert_eq!(known(&srv), [], "{reason}");
        wait_until("the other side is done", || other.peer_count() == 0).await;
    }
    srv.stop_server().await;
    other.stop_server().await;
}

/// Port 0 stands for one that we do not know, also if the remote side named one that cannot be.
#[tokio::test]
async fn an_impossible_port_is_none() {
    let key = generate_key();
    let srv = started(LegacyServerConfig {
        private_key: Some(key.clone()),
        ..config()
    })
    .await;
    for (listen_port, want) in [(0xffff, 0xffff), (0x1_0000 + 35995, 0)] {
        let id = generate_key();
        let node = Node::new(srv.self_node().id, Ipv4Addr::LOCALHOST.into(), 0, 0);
        let stream = TcpStream::connect(srv.listen_addr().unwrap()).await;
        let client = new_rlpx_tcp(stream.unwrap());
        client.do_enc_handshake(&id, Some(&node)).await.unwrap();
        let mut hello = make_proto_handshake(&id, BASE_PROTOCOL_VERSION, "probe", vec![]);
        hello.listen_port = listen_port;
        client.do_proto_handshake(&hello).await.unwrap();
        wait_until("peer admitted", || srv.peer_count() == 1).await;
        assert!(known(&srv).contains(&(privkey_id(&id), want)));
        client.close(None).await;
        wait_until("peer removed", || srv.peer_count() == 0).await;
    }
    srv.stop_server().await;
}
