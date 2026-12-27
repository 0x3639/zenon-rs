//! The addresses the backend listens on, dials and tells others.

use super::*;

/// The results of go-zenon-v1 `listenAddrToMultiaddr` (libp2p/server.go).
#[test]
fn a_listen_address_is_read_like_go_zenon_v1_reads_it() {
    for (addr, want) in [
        ("127.0.0.1:35995", "/ip4/127.0.0.1/tcp/35995"),
        ("127.0.0.1:035995", "/ip4/127.0.0.1/tcp/35995"),
        ("[127.0.0.1]:35995", "/ip4/127.0.0.1/tcp/35995"),
        (":35995", "/ip4/0.0.0.0/tcp/35995"),
        ("0.0.0.0:35995", "/ip4/0.0.0.0/tcp/35995"),
        ("[::]:35995", "/ip6/::/tcp/35995"),
        ("[::1]:35995", "/ip6/::1/tcp/35995"),
        ("[::ffff:127.0.0.1]:35995", "/ip4/127.0.0.1/tcp/35995"),
        ("[::ffff:0.0.0.0]:35995", "/ip4/0.0.0.0/tcp/35995"),
    ] {
        let got = parse_listen_addr(addr).map(|ma| ma.to_string());
        assert_eq!(got.as_deref().ok(), Some(want), "{addr:?}");
    }
    for addr in [
        "127.0.0.1:+35995",
        "127.0.0.1:",
        "127.0.0.1:65536",
        "127.0.0.1",
        "localhost:35995",
        "::1:35995",
        "[fe80::1%lo0]:35995",
    ] {
        assert!(parse_listen_addr(addr).is_err(), "{addr:?}");
    }
}

/// `[::ffff:a.b.c.d]` is the IPv4 address, also for what the node says about itself.
#[tokio::test]
async fn a_node_at_an_ipv4_mapped_address_is_an_ipv4_node() {
    for (host, want) in [
        ("::ffff:127.0.0.1", "127.0.0.1"),
        ("::ffff:0.0.0.0", "0.0.0.0"),
    ] {
        let srv = ModernBackend::new(ModernBackendConfig {
            private_key: Some(generate_key()),
            listen_addr: format!("[{host}]:0"),
            ..quiet(4)
        });
        srv.start_server().await.unwrap();
        let node = srv.self_node();
        assert_eq!(node.ip, want.parse::<IpAddr>().unwrap());
        let listen = srv.listen_multiaddrs()[0].to_string();
        assert_eq!(listen, format!("/ip4/{want}/tcp/{}", node.tcp));
        srv.stop_server().await;
    }
}

/// What go-libp2p v0.52.0 `Manager.shouldRecordObservation` counts, and as which address: only a
/// report of the same kind of address as the connection it came over.
#[test]
fn an_observed_address_must_fit_the_connection() {
    let (v4, v6) = ("/ip4/198.51.100.1/tcp/2", "/ip6/2001:db8:1::1/tcp/2");
    for (remote, observed, counts) in [
        (v4, "/ip4/203.0.113.9/tcp/1", true),
        (v4, "/ip6/::ffff:203.0.113.9/tcp/1", false),
        (v4, "/ip6/2001:db8::9/tcp/1", false),
        (v4, "/ip4/203.0.113.9/udp/1", false),
        (v4, "/ip4/203.0.113.9", false),
        (v4, "/dns4/a.example/tcp/1", false),
        (v6, "/ip4/203.0.113.9/tcp/1", false),
        (v6, "/ip6/::ffff:203.0.113.9/tcp/1", true),
        (v6, "/ip6/2001:db8::9/tcp/1", true),
    ] {
        let remote: Multiaddr = remote.parse().unwrap();
        let observed: Multiaddr = observed.parse().unwrap();
        let got = observation(&remote, &observed.to_vec());
        let want = counts.then(|| (first_ip(&remote).unwrap().to_string(), observed.clone()));
        assert_eq!(got, want, "{observed} over {remote}");
    }
}

/// What we know of a peer that we have dialed, and so what a `FIND_NODE` for it gets: the addresses as
/// we were given them, and those that names stand for. Printed by a go-libp2p v0.52.0 host that
/// listens on `/ip4/0.0.0.0` (`BasicHost.Connect`, `Swarm.addrsForDial`), where `OWN` is its port.
#[tokio::test]
async fn the_addresses_of_a_dial_are_kept_as_they_are() {
    let any = "0.0.0.0:0".parse().unwrap();
    let identity = ecdsa_to_modern_identity(&generate_key());
    let server = ModernServer::bind(any, identity, ModernConfig::default());
    let server = server.await.unwrap();
    let own = server.listen_addr().port().to_string();
    let gone = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let closed = gone.local_addr().unwrap().port().to_string();
    drop(gone);
    for (given, kept) in [
        ("/ip6/::ffff:127.0.0.1/tcp/9", "/ip6/::ffff:127.0.0.1/tcp/9"),
        ("/ip4/0.0.0.0/tcp/9", "/ip4/0.0.0.0/tcp/9"),
        ("/ip4/127.0.0.1/udp/9", "/ip4/127.0.0.1/udp/9"),
        (
            "/dns4/localhost/tcp/9",
            "/dns4/localhost/tcp/9 /ip4/127.0.0.1/tcp/9",
        ),
        ("/ip4/127.0.0.1/tcp/OWN", "/ip4/127.0.0.1/tcp/OWN"),
        ("/ip4/127.0.0.1/tcp/9/p2p/OTHER", ""),
        ("/ip4/127.0.0.1/tcp/9/p2p/PEER", "/ip4/127.0.0.1/tcp/9"),
    ] {
        let peer = peer_id_from_ecdsa(&generate_key());
        let here = |text: &str| {
            text.replace("OWN", &own)
                .replace("/9", &format!("/{closed}"))
                .replace("OTHER", &server.local_peer_id().to_string())
                .replace("PEER", &peer.to_string())
        };
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        let addrs = [here(given).parse().unwrap()];
        let dialed = dial_any(&server, &peer, &addrs, deadline).await;
        assert!(dialed.is_err(), "{given}");
        let answer =
            server
                .shared
                .find_node(&peer_id_from_ecdsa(&generate_key()), peer.as_bytes(), 16);
        let addrs = answer.iter().flat_map(|found| &found.addrs);
        let addrs = addrs.map(|raw| Multiaddr::from_bytes(raw).unwrap().to_string());
        assert_eq!(addrs.collect::<Vec<_>>().join(" "), here(kept));
    }
    server.stop().await;
}

/// A peer ID that holds our own key, and something after it, is ours as well (`dialAddrInfoAuto`).
#[tokio::test]
async fn we_do_not_dial_ourselves_under_another_name() {
    let key = generate_key();
    let srv = start_node(ModernBackendConfig {
        private_key: Some(key.clone()),
        ..quiet(4)
    })
    .await;
    let ours = peer_id_from_ecdsa(&key);
    let mut other_name = ours.as_bytes().to_vec();
    other_name.extend([0x18, 1]);
    other_name[1] += 2;
    let other_name = ModernPeerId::from_bytes(other_name).unwrap();
    for id in [ours, other_name] {
        let addrs = srv.listen_multiaddrs();
        assert!(!srv.dial_auto(AddrInfo { id, addrs }));
    }
    srv.stop_server().await;
}
