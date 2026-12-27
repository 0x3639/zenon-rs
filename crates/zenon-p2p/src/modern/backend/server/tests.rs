use zenon_common::fs_lock::ScratchDir;

use super::super::stream_rw::StreamEnd;
use super::*;
use crate::config::generate_key;
use crate::message::{expect_msg, send, MsgReader};
use crate::modern::noise::ModernIdentity;

fn rand_pid() -> ModernPeerId {
    ModernIdentity::generate_ed25519()
        .expect("ed25519 identity")
        .peer_id()
}

async fn wait_for_peers(srv: &ModernBackend, min_peers: usize, timeout: Duration) {
    let deadline = tokio::time::Instant::now() + timeout;
    while srv.peer_count() < min_peers {
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for {min_peers} peers (have {})",
            srv.peer_count()
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[test]
fn inbound_reservation_and_origin_bounds_math() {
    let key = generate_key();
    let srv = ModernBackend::new(ModernBackendConfig {
        private_key: Some(key),
        max_peers: 60,
        min_connected_peers: 16,
        ..Default::default()
    });
    assert_eq!(srv.reserved_outbound(), 16);
    assert_eq!(srv.max_inbound_peers(), 44);
    assert_eq!(srv.max_inbound_per_origin(), 11);

    // Capped at MaxPeers / 2 when MinConnectedPeers > MaxPeers / 2
    let srv_small = ModernBackend::new(ModernBackendConfig {
        private_key: Some(generate_key()),
        max_peers: 6,
        min_connected_peers: 10,
        ..Default::default()
    });
    assert_eq!(srv_small.reserved_outbound(), 3);
    assert_eq!(srv_small.max_inbound_peers(), 3);
    assert_eq!(srv_small.max_inbound_per_origin(), 2);

    // NoDial reserves 0 outbound slots
    let srv_nodial = ModernBackend::new(ModernBackendConfig {
        private_key: Some(generate_key()),
        max_peers: 10,
        min_connected_peers: 4,
        no_dial: true,
        ..Default::default()
    });
    assert_eq!(srv_nodial.reserved_outbound(), 0);
    assert_eq!(srv_nodial.max_inbound_peers(), 10);

    // `NewServer` reads 0 as "not set".
    let srv_unset = ModernBackend::new(ModernBackendConfig {
        private_key: Some(generate_key()),
        max_peers: 0,
        min_connected_peers: 0,
        ..Default::default()
    });
    assert_eq!(srv_unset.reserved_outbound(), 16);
    assert_eq!(srv_unset.max_inbound_peers(), 44);
    assert_eq!(srv_unset.outbound_deficit(), (16, 0, 0));

    // Exempt local/private/link-local/ip6zone origins return ""
    let rand_pid = peer_id_from_ecdsa(&generate_key());
    for exempt in [
        "/ip4/127.0.0.1/tcp/35995",
        "/ip4/10.0.0.5/tcp/35995",
        "/ip4/192.168.1.2/tcp/35995",
        "/ip4/169.254.1.1/tcp/35995",
        "/ip6/::1/tcp/35995",
        "/ip6/fe80::1/tcp/35995",
        "/ip6zone/en0/ip6/fe80::1/tcp/35995",
        "/ip4/0.0.0.0/tcp/35995",
        "/ip4/224.0.0.9/tcp/35995",
        "/ip6/::/tcp/35995",
        "/ip6/ff02::1/tcp/35995",
        "/ip6/::ffff:10.0.0.5/tcp/35995",
    ] {
        let ma: Multiaddr = exempt.parse().unwrap();
        assert_eq!(
            srv.inbound_origin_group(&rand_pid, Some(&ma)),
            "",
            "ma={exempt}"
        );
    }
    let public_ma: Multiaddr = "/ip4/203.0.113.5/tcp/35995".parse().unwrap();
    assert_eq!(
        srv.inbound_origin_group(&rand_pid, Some(&public_ma)),
        "4:203.0"
    );
}

#[tokio::test]
async fn start_takes_zero_max_peers_and_cleans_up_on_hook_failure() {
    let srv_zero = ModernBackend::new(ModernBackendConfig {
        private_key: Some(generate_key()),
        max_peers: 0,
        listen_addr: "127.0.0.1:0".into(),
        no_dial: true,
        ..Default::default()
    });
    srv_zero.start_server().await.unwrap();
    srv_zero.stop_server().await;

    let dir = ScratchDir::new("p2pa-backend-test").unwrap();
    let pdb_path = dir.path().join("peerdb");
    let srv = ModernBackend::new(ModernBackendConfig {
        private_key: Some(generate_key()),
        max_peers: 4,
        listen_addr: "127.0.0.1:0".into(),
        peerstore_dir: pdb_path.to_string_lossy().into_owned(),
        no_dial: true,
        ..Default::default()
    });
    *srv.test_start_hook.write() = Some(Arc::new(|| Err(P2pError::other("injected failure"))));
    assert!(srv.start_server().await.is_err());
    assert!(!srv.is_running());
    assert!(srv.peerdb().is_none());

    // PeerDB lock must have been released so opening again succeeds.
    *srv.test_start_hook.write() = None;
    srv.start_server().await.unwrap();
    srv.stop_server().await;
}

/// Live two-node loopback `/znn/eth/1` handshake, subprotocol message roundtrip,
/// and warm-bootstrap persistence across restart (`TestWarmBootstrapAcrossRestart`).
#[tokio::test]
async fn live_loopback_handshake_subprotocol_and_warm_bootstrap() {
    let key_a = generate_key();
    let key_b = generate_key();
    let dir_a = ScratchDir::new("p2pa-backend-test").unwrap();
    let dir_b = ScratchDir::new("p2pa-backend-test").unwrap();

    let (got_tx, got_rx) = oneshot::channel::<String>();
    let got_tx = Arc::new(SyncMutex::new(Some(got_tx)));

    let proto_b = Protocol {
        name: "eth".into(),
        version: 61,
        length: 9,
        run: Arc::new(move |_peer, rw| {
            let tx = Arc::clone(&got_tx);
            Box::pin(async move {
                let mut msg = rw.read_msg().await?;
                assert_eq!(msg.code, 0);
                let text: String = msg.decode()?;
                if let Some(ch) = tx.lock().take() {
                    let _ = ch.send(text);
                }
                send(&*rw, 1, &"pong-from-b".to_string()).await?;
                // Wait until peer closes
                if let Some(closed) = rw.closed() {
                    closed.cancelled().await;
                }
                Ok(())
            })
        }),
    };

    let (reply_tx, reply_rx) = oneshot::channel::<String>();
    let reply_tx = Arc::new(SyncMutex::new(Some(reply_tx)));
    let proto_a = Protocol {
        name: "eth".into(),
        version: 61,
        length: 9,
        run: Arc::new(move |_peer, rw| {
            let tx = Arc::clone(&reply_tx);
            Box::pin(async move {
                send(&*rw, 0, &"hello-from-a".to_string()).await?;
                expect_msg(&*rw, 1, Some(&"pong-from-b".to_string())).await?;
                if let Some(ch) = tx.lock().take() {
                    let _ = ch.send("ok".into());
                }
                if let Some(closed) = rw.closed() {
                    closed.cancelled().await;
                }
                Ok(())
            })
        }),
    };

    // Start Node B (listener)
    let srv_b = ModernBackend::new(ModernBackendConfig {
        private_key: Some(key_b.clone()),
        name: "node-b".into(),
        max_peers: 8,
        min_connected_peers: 1,
        no_dial: true,
        listen_addr: "127.0.0.1:0".into(),
        peerstore_dir: dir_b.path().join("peerdb").to_string_lossy().into_owned(),
        protocols: vec![proto_b],
        ..Default::default()
    });
    srv_b.start_server().await.unwrap();
    let pid_b = srv_b.local_peer_id().unwrap();
    let addr_b = srv_b.listen_multiaddrs()[0].clone();

    // Start Node A bootstrapping to B
    let srv_a = ModernBackend::new(ModernBackendConfig {
        private_key: Some(key_a.clone()),
        name: "node-a".into(),
        max_peers: 8,
        min_connected_peers: 1,
        listen_addr: "127.0.0.1:0".into(),
        peerstore_dir: dir_a.path().join("peerdb").to_string_lossy().into_owned(),
        bootstrap_peers: vec![AddrInfo {
            id: pid_b.clone(),
            addrs: vec![addr_b.clone()],
        }],
        protocols: vec![proto_a],
        ..Default::default()
    });
    srv_a.start_server().await.unwrap();

    wait_for_peers(&srv_a, 1, Duration::from_secs(10)).await;
    wait_for_peers(&srv_b, 1, Duration::from_secs(10)).await;

    assert_eq!(
        tokio::time::timeout(Duration::from_secs(5), got_rx)
            .await
            .unwrap()
            .unwrap(),
        "hello-from-a"
    );
    assert_eq!(
        tokio::time::timeout(Duration::from_secs(5), reply_rx)
            .await
            .unwrap()
            .unwrap(),
        "ok"
    );

    // Verify PeerDb recorded observed origin 127.0.0.1
    let rec_b = srv_a.peerdb().unwrap().record(&pid_b).unwrap();
    assert_eq!(rec_b.origin, "127.0.0.1");

    srv_a.stop_server().await;
    // Wait for B to notice disconnect before restarting A.
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while srv_b.peer_count() > 0 && tokio::time::Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    // Restart Node A with EMPTY bootstrap list -> must rejoin B purely from PeerDb!
    let proto_a2 = Protocol {
        name: "eth".into(),
        version: 61,
        length: 9,
        run: Arc::new(|_peer, rw| {
            Box::pin(async move {
                if let Some(closed) = rw.closed() {
                    closed.cancelled().await;
                }
                Ok(())
            })
        }),
    };
    let srv_a2 = ModernBackend::new(ModernBackendConfig {
        private_key: Some(key_a),
        name: "node-a".into(),
        max_peers: 8,
        min_connected_peers: 1,
        listen_addr: "127.0.0.1:0".into(),
        peerstore_dir: dir_a.path().join("peerdb").to_string_lossy().into_owned(),
        bootstrap_peers: vec![],
        protocols: vec![proto_a2],
        ..Default::default()
    });
    srv_a2.start_server().await.unwrap();
    wait_for_peers(&srv_a2, 1, Duration::from_secs(10)).await;
    wait_for_peers(&srv_b, 1, Duration::from_secs(10)).await;

    srv_a2.stop_server().await;
    srv_b.stop_server().await;
}

async fn wait_for_peer_gone(srv: &ModernBackend, pid: &ModernPeerId, timeout: Duration) {
    let key = pid.to_string();
    let deadline = tokio::time::Instant::now() + timeout;
    while srv.peer_mu.read().peer_map.contains_key(&key) {
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for peer {pid} to disappear"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

async fn dial_until_connected(srv: &Arc<ModernBackend>, target: AddrInfo, timeout: Duration) {
    let key = target.id.to_string();
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        if srv.peer_mu.read().peer_map.contains_key(&key) {
            return;
        }
        let _ = srv.dial_peer(target.clone()).await;
        if srv.peer_mu.read().peer_map.contains_key(&key) {
            return;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out dialing {}",
            target.id
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

async fn open_raw_zenon_stream(
    from: &ModernBackend,
    target: &ModernPeerId,
) -> Result<Arc<StreamRw>, P2pError> {
    let handles = from.handles.read().clone().ok_or(P2pError::ServerStopped)?;
    handles.transport.open_zenon_stream(target).await
}

async fn server_is_connected(srv: &ModernBackend, peer_id: &ModernPeerId) -> bool {
    let Some(handles) = srv.handles.read().clone() else {
        return false;
    };
    handles.transport.is_connected(peer_id)
}

/// Port of Go `TestStopWaitsForInFlightDHTRefreshBeforeClosingDHT` (`p2p/libp2p/server_test.go`).
/// Also directly verifies `OWNERSHIP.tsv:38`: Swarm/DHT remains alive until `discovery_wg` drains.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn stop_waits_for_in_flight_dht_refresh_before_closing_dht() {
    let srv = ModernBackend::new(ModernBackendConfig {
        private_key: Some(generate_key()),
        name: "refresh-stop-test".into(),
        max_peers: 8,
        discovery: true,
        no_dial: true,
        listen_addr: "127.0.0.1:0".into(),
        ..Default::default()
    });

    let in_refresh = Arc::new(tokio::sync::Notify::new());
    let release = CancellationToken::new();
    let in_ref_c = Arc::clone(&in_refresh);
    let rel_c = release.clone();
    *srv.test_refresh_hook.write() = Some(Arc::new(move || {
        let in_ref_c = Arc::clone(&in_ref_c);
        let rel_c = rel_c.clone();
        Box::pin(async move {
            in_ref_c.notify_one();
            rel_c.cancelled().await;
        })
    }));

    let in_ref_fut = in_refresh.notified();
    tokio::pin!(in_ref_fut);
    in_ref_fut.as_mut().enable();

    srv.start_server().await.unwrap();
    let handles = srv.handles.read().clone().unwrap();
    let srv_pid = srv.local_peer_id().unwrap();
    let (srv_ip, srv_port) = parse_multiaddr_ip_port(&srv.listen_multiaddrs()[0]).unwrap();
    srv.trigger_dht_refresh(&handles);

    tokio::time::timeout(Duration::from_secs(5), in_ref_fut)
        .await
        .expect("refresh task never entered hook");

    let srv_stop = Arc::clone(&srv);
    let stop_task = tokio::spawn(async move {
        srv_stop.stop_server().await;
    });

    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(
        !stop_task.is_finished(),
        "stop_server returned while DHT refresh was still in-flight"
    );

    // The P2P-A transport/DHT MUST still be alive while discovery_wg is draining
    // (OWNERSHIP.tsv:38): a fresh P2P-A dial (Noise + Yamux + identify) still succeeds.
    let probe = crate::modern::ModernServer::bind(
        "127.0.0.1:0".parse().unwrap(),
        ModernIdentity::generate_ed25519().unwrap(),
        crate::modern::ModernConfig::default(),
    )
    .await
    .unwrap();
    tokio::time::timeout(
        Duration::from_secs(2),
        probe.dial(SocketAddr::new(srv_ip, srv_port), Some(&srv_pid)),
    )
    .await
    .expect("transport dial timed out before discovery_wg drained")
    .expect("transport/DHT closed prematurely before discovery_wg drained");
    probe.stop().await;
    let _ = handles.transport.list_kad_peers();

    release.cancel();
    tokio::time::timeout(Duration::from_secs(5), stop_task)
        .await
        .expect("stop_server did not return after refresh released")
        .unwrap();
}

/// Port of Go `TestStopRejectsInFlightDialAdoption` (`p2p/libp2p/server_test.go`).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn stop_rejects_in_flight_dial_adoption() {
    let key_a = generate_key();
    let key_b = generate_key();

    let srv_a = ModernBackend::new(ModernBackendConfig {
        private_key: Some(key_a),
        name: "adopt-target".into(),
        max_peers: 8,
        no_dial: true,
        listen_addr: "127.0.0.1:0".into(),
        ..Default::default()
    });
    srv_a.start_server().await.unwrap();
    let info_a = AddrInfo {
        id: srv_a.local_peer_id().unwrap(),
        addrs: srv_a.listen_multiaddrs(),
    };

    let srv_b = ModernBackend::new(ModernBackendConfig {
        private_key: Some(key_b),
        name: "adopt-dialer".into(),
        max_peers: 8,
        no_dial: true,
        listen_addr: "127.0.0.1:0".into(),
        ..Default::default()
    });

    let in_adopt = Arc::new(tokio::sync::Notify::new());
    let release = CancellationToken::new();
    let in_adopt_c = Arc::clone(&in_adopt);
    let rel_c = release.clone();
    *srv_b.test_dial_adopt_hook.write() = Some(Arc::new(move || {
        let in_adopt_c = Arc::clone(&in_adopt_c);
        let rel_c = rel_c.clone();
        Box::pin(async move {
            in_adopt_c.notify_one();
            rel_c.cancelled().await;
        })
    }));

    let in_adopt_fut = in_adopt.notified();
    tokio::pin!(in_adopt_fut);
    in_adopt_fut.as_mut().enable();

    srv_b.start_server().await.unwrap();

    let srv_b_dial = Arc::clone(&srv_b);
    let dial_task = tokio::spawn(async move { srv_b_dial.dial_peer(info_a).await });

    tokio::time::timeout(Duration::from_secs(5), in_adopt_fut)
        .await
        .expect("dial did not reach adoption hook");

    // Stop must return promptly without blocking on the unadopted dial task.
    tokio::time::timeout(Duration::from_secs(5), srv_b.stop_server())
        .await
        .expect("stop_server blocked on unadopted dial");

    release.cancel();
    let dial_err = tokio::time::timeout(Duration::from_secs(5), dial_task)
        .await
        .expect("dial task did not return after release")
        .unwrap()
        .expect_err("dial must fail with ServerStopped");
    assert!(
        matches!(dial_err, P2pError::ServerStopped),
        "expected ServerStopped, got {dial_err:?}"
    );
    assert_eq!(srv_b.peer_count(), 0);
    srv_a.stop_server().await;
}

/// Port of Go `TestPendingHandshakeCapPerPeer` (`p2p/libp2p/server_test.go`).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn pending_handshake_cap_per_peer() {
    let srv_a = ModernBackend::new(ModernBackendConfig {
        private_key: Some(generate_key()),
        name: "pending-cap-target".into(),
        max_peers: 8,
        no_dial: true,
        listen_addr: "127.0.0.1:0".into(),
        ..Default::default()
    });
    srv_a.start_server().await.unwrap();
    let pid_a = srv_a.local_peer_id().unwrap();
    let info_a = AddrInfo {
        id: pid_a.clone(),
        addrs: srv_a.listen_multiaddrs(),
    };

    // Raw attacker P2P-A host opens 5 stalled `/znn/eth/1` streams; only one may be pending.
    let attacker = crate::modern::ModernServer::bind(
        "127.0.0.1:0".parse().unwrap(),
        crate::modern::backend::ecdsa_to_modern_identity(&generate_key()),
        crate::modern::ModernConfig::default(),
    )
    .await
    .unwrap();
    let target_sa = parse_multiaddr_ip_port(&info_a.addrs[0]).unwrap();
    let attacker_session = attacker
        .dial(SocketAddr::new(target_sa.0, target_sa.1), Some(&pid_a))
        .await
        .expect("attacker connect");

    let mut held_streams = Vec::new();
    for _ in 0..5 {
        if let Ok(mut s) = attacker_session.open_protocol_stream(PROTO_ID).await {
            use tokio::io::AsyncWriteExt as _;
            let _ = s.write_all(&[0u8]).await;
            let _ = s.flush().await;
            held_streams.push(s);
        }
    }
    assert!(
        !held_streams.is_empty(),
        "at least the first stalled stream must be pending at the target"
    );

    tokio::time::sleep(Duration::from_millis(250)).await;

    // Legitimate peer B must complete its handshake well under HANDSHAKE_TIMEOUT.
    let srv_b = ModernBackend::new(ModernBackendConfig {
        private_key: Some(generate_key()),
        name: "pending-cap-legit".into(),
        max_peers: 8,
        no_dial: true,
        listen_addr: "127.0.0.1:0".into(),
        ..Default::default()
    });
    srv_b.start_server().await.unwrap();

    dial_until_connected(&srv_b, info_a, Duration::from_secs(2)).await;
    wait_for_peers(&srv_a, 1, Duration::from_secs(2)).await;

    drop(held_streams);
    attacker.stop().await;
    srv_b.stop_server().await;
    srv_a.stop_server().await;
}

/// Port of Go `TestAdoptedPeerSurvivesFailedSecondHandshake` (`p2p/libp2p/server_test.go`).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn adopted_peer_survives_failed_second_handshake() {
    let srv_a = ModernBackend::new(ModernBackendConfig {
        private_key: Some(generate_key()),
        name: "second-hs-target".into(),
        max_peers: 8,
        no_dial: true,
        listen_addr: "127.0.0.1:0".into(),
        ..Default::default()
    });
    let srv_b = ModernBackend::new(ModernBackendConfig {
        private_key: Some(generate_key()),
        name: "second-hs-dialer".into(),
        max_peers: 8,
        no_dial: true,
        listen_addr: "127.0.0.1:0".into(),
        ..Default::default()
    });
    srv_a.start_server().await.unwrap();
    srv_b.start_server().await.unwrap();

    let pid_a = srv_a.local_peer_id().unwrap();
    let pid_b = srv_b.local_peer_id().unwrap();
    let info_a = AddrInfo {
        id: pid_a.clone(),
        addrs: srv_a.listen_multiaddrs(),
    };
    dial_until_connected(&srv_b, info_a, Duration::from_secs(10)).await;
    wait_for_peers(&srv_a, 1, Duration::from_secs(10)).await;

    // Open a second `/znn/eth/1` stream and send a non-handshake code (PING_MSG).
    let rw2 = open_raw_zenon_stream(&srv_b, &pid_a).await.unwrap();
    crate::message::send_empty_list(&*rw2, crate::legacy::PING_MSG)
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(300)).await;
    rw2.reset_and_drop().await;

    assert_eq!(srv_a.peer_count(), 1);
    assert!(srv_a
        .peer_mu
        .read()
        .peer_map
        .contains_key(&pid_b.to_string()));
    assert!(server_is_connected(&srv_a, &pid_b).await);

    srv_b.stop_server().await;
    srv_a.stop_server().await;
}

/// A duplicate stream of an adopted peer is refused, even with the peer table full, and the
/// connection survives (`handleInboundStream`).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn duplicate_stream_at_capacity_is_refused_not_closed() {
    let key_b = generate_key();
    let srv_a = ModernBackend::new(ModernBackendConfig {
        private_key: Some(generate_key()),
        name: "dup-target".into(),
        max_peers: 1,
        no_dial: true,
        listen_addr: "127.0.0.1:0".into(),
        ..Default::default()
    });
    let srv_b = ModernBackend::new(ModernBackendConfig {
        private_key: Some(key_b.clone()),
        name: "dup-dialer".into(),
        max_peers: 8,
        no_dial: true,
        listen_addr: "127.0.0.1:0".into(),
        ..Default::default()
    });
    srv_a.start_server().await.unwrap();
    srv_b.start_server().await.unwrap();

    let pid_a = srv_a.local_peer_id().unwrap();
    let pid_b = srv_b.local_peer_id().unwrap();
    let info_a = AddrInfo {
        id: pid_a.clone(),
        addrs: srv_a.listen_multiaddrs(),
    };
    dial_until_connected(&srv_b, info_a, Duration::from_secs(10)).await;
    wait_for_peers(&srv_a, 1, Duration::from_secs(10)).await;

    // Open a 2nd stream and send a valid handshake.
    let rw2 = open_raw_zenon_stream(&srv_b, &pid_a).await.unwrap();
    let hs = ModernProtoHandshake {
        version: LIBP2P_BASE_PROTOCOL_VERSION,
        name: "dup-dialer".into(),
        caps: Vec::new(),
        listen_port: 0,
        id: pubkey_to_node_id(key_b.verifying_key()),
    };
    send(&*rw2, LIBP2P_HANDSHAKE_MSG, &hs).await.unwrap();

    // A refuses the duplicate stream before its handshake.
    assert_eq!(disc_reason(&rw2).await, Some(DiscReason::ALREADY_CONNECTED));
    rw2.reset_and_drop().await;

    assert_eq!(srv_a.peer_count(), 1);
    assert!(srv_a
        .peer_mu
        .read()
        .peer_map
        .contains_key(&pid_b.to_string()));
    assert!(server_is_connected(&srv_a, &pid_b).await);

    srv_b.stop_server().await;
    srv_a.stop_server().await;
}

/// Port of Go `TestFailedHandshakeClosesUnadoptedPeerUnderLock` (`p2p/libp2p/server_test.go`).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn failed_handshake_closes_unadopted_peer_under_lock() {
    let srv_a = ModernBackend::new(ModernBackendConfig {
        private_key: Some(generate_key()),
        name: "close-decision-target".into(),
        max_peers: 8,
        no_dial: true,
        listen_addr: "127.0.0.1:0".into(),
        ..Default::default()
    });
    let (dec_tx, mut dec_rx) = mpsc::unbounded_channel::<(bool, bool)>();
    let peer_mu_ref = Arc::clone(&srv_a.peer_mu);
    *srv_a.test_close_decision_hook.write() = Some(Arc::new(move |closed| {
        // peer_mu MUST be held across the decision & disconnect (so try_write fails).
        let lock_held = peer_mu_ref.try_write().is_none();
        let _ = dec_tx.send((closed, lock_held));
    }));

    let srv_b = ModernBackend::new(ModernBackendConfig {
        private_key: Some(generate_key()),
        name: "close-decision-attacker".into(),
        max_peers: 8,
        no_dial: true,
        listen_addr: "127.0.0.1:0".into(),
        ..Default::default()
    });
    srv_a.start_server().await.unwrap();
    srv_b.start_server().await.unwrap();

    let pid_a = srv_a.local_peer_id().unwrap();
    let pid_b = srv_b.local_peer_id().unwrap();
    let info_a = AddrInfo {
        id: pid_a.clone(),
        addrs: srv_a.listen_multiaddrs(),
    };
    let handles_b = srv_b.handles.read().clone().unwrap();
    let deadline = tokio::time::Instant::now() + DIAL_TIMEOUT;
    let connect = handles_b.transport.connect(&info_a, deadline);
    connect.await.unwrap();
    let rw = handles_b.transport.open_zenon_stream(&pid_a).await.unwrap();
    crate::message::send_empty_list(&*rw, crate::legacy::PING_MSG)
        .await
        .unwrap();

    let (closed, lock_held) = tokio::time::timeout(Duration::from_secs(5), dec_rx.recv())
        .await
        .expect("timed out waiting for close decision")
        .unwrap();
    assert!(closed, "close decision = false, want true");
    assert!(lock_held, "close decision made without peer_mu held");

    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while server_is_connected(&srv_a, &pid_b).await {
        assert!(
            tokio::time::Instant::now() < deadline,
            "unadopted peer B remained connected after failed handshake"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    rw.reset_and_drop().await;
    srv_b.stop_server().await;
    srv_a.stop_server().await;
}

/// While our own handshake with a peer is in progress its streams are refused with
/// AlreadyConnected, and refusing one never closes the connection the dial runs on
/// (`handleInboundStream`).
#[tokio::test]
async fn inbound_stream_during_our_dial_is_refused_and_the_dial_completes() {
    let srv = start_node(quiet(8)).await;
    let raw = RawHost::new().await;
    let dial = tokio::spawn({
        let (srv, info) = (Arc::clone(&srv), raw.info());
        async move { srv.dial_peer(info).await }
    });
    let dialed = raw.accept().await;

    let rw = raw.open(&srv).await;
    assert_eq!(disc_reason(&rw).await, Some(DiscReason::ALREADY_CONNECTED));

    raw.shake(&dialed).await;
    dial.await
        .unwrap()
        .expect("the dial must adopt the peer cleanly");
    assert_eq!(srv.peer_count(), 1);
    assert!(raw.connected_to(&srv));
    srv.stop_server().await;
}

/// Ports Go `TestInboundCannotTakeReservedSlotOverLoopback`,
/// `TestBootstrapRedialCountsOutboundOnly`, and `TestDHTDialCountsOutboundOnly`
/// (`p2p/libp2p/server_inbound_test.go`).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn inbound_reservation_bootstrap_redial_and_dht_dial_runtime() {
    // 1. TestInboundCannotTakeReservedSlotOverLoopback
    {
        let srv_a = ModernBackend::new(ModernBackendConfig {
            private_key: Some(generate_key()),
            name: "reservation-target".into(),
            max_peers: 2,
            min_connected_peers: 1,
            listen_addr: "127.0.0.1:0".into(),
            ..Default::default()
        });
        srv_a.start_server().await.unwrap();
        let pid_a = srv_a.local_peer_id().unwrap();
        let info_a = AddrInfo {
            id: pid_a.clone(),
            addrs: srv_a.listen_multiaddrs(),
        };

        let make_peer = |name: &str| {
            ModernBackend::new(ModernBackendConfig {
                private_key: Some(generate_key()),
                name: name.into(),
                max_peers: 8,
                no_dial: true,
                listen_addr: "127.0.0.1:0".into(),
                ..Default::default()
            })
        };
        let srv_b = make_peer("first-inbound");
        let srv_c = make_peer("second-inbound");
        let srv_d = make_peer("dial-target");
        srv_b.start_server().await.unwrap();
        srv_c.start_server().await.unwrap();
        srv_d.start_server().await.unwrap();

        let pid_b = srv_b.local_peer_id().unwrap();
        let pid_c = srv_c.local_peer_id().unwrap();
        let info_d = AddrInfo {
            id: srv_d.local_peer_id().unwrap(),
            addrs: srv_d.listen_multiaddrs(),
        };

        dial_until_connected(&srv_b, info_a.clone(), Duration::from_secs(10)).await;
        wait_for_peers(&srv_a, 1, Duration::from_secs(10)).await;

        // Second inbound C must NOT take A's reserved outbound slot.
        let _ = srv_c.dial_peer(info_a.clone()).await;
        wait_for_peer_gone(&srv_c, &pid_a, Duration::from_secs(5)).await;
        assert!(!srv_a
            .peer_mu
            .read()
            .peer_map
            .contains_key(&pid_c.to_string()));
        assert_eq!(srv_a.peer_count(), 1);
        assert!(server_is_connected(&srv_a, &pid_b).await);

        // Once B disconnects, A's inbound slot opens and C is adopted.
        srv_b.stop_server().await;
        wait_for_peer_gone(&srv_a, &pid_b, Duration::from_secs(10)).await;
        dial_until_connected(&srv_c, info_a, Duration::from_secs(10)).await;
        wait_for_peers(&srv_a, 1, Duration::from_secs(10)).await;

        // A can dial D into its reserved outbound slot without displacing C.
        srv_a.dial_peer(info_d).await.unwrap();
        assert_eq!(srv_a.peer_count(), 2);
        assert!(srv_a
            .peer_mu
            .read()
            .peer_map
            .contains_key(&pid_c.to_string()));

        srv_d.stop_server().await;
        srv_c.stop_server().await;
        srv_a.stop_server().await;
    }

    // 2. TestBootstrapRedialCountsOutboundOnly
    {
        let key_c = generate_key();
        let listener_probe = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port_c = listener_probe.local_addr().unwrap().port();
        drop(listener_probe);
        let pid_c = peer_id_from_ecdsa(&key_c);
        let info_c = AddrInfo {
            id: pid_c.clone(),
            addrs: vec![format!("/ip4/127.0.0.1/tcp/{port_c}").parse().unwrap()],
        };

        let make_c = || {
            ModernBackend::new(ModernBackendConfig {
                private_key: Some(key_c.clone()),
                name: "bootstrap".into(),
                max_peers: 8,
                no_dial: true,
                listen_addr: format!("127.0.0.1:{port_c}"),
                ..Default::default()
            })
        };
        let srv_c1 = make_c();
        srv_c1.start_server().await.unwrap();

        let srv_a = ModernBackend::new(ModernBackendConfig {
            private_key: Some(generate_key()),
            name: "redial-node".into(),
            max_peers: 8,
            min_connected_peers: 1,
            listen_addr: "127.0.0.1:0".into(),
            bootstrap_peers: vec![info_c.clone()],
            ..Default::default()
        });
        srv_a.start_server().await.unwrap();
        dial_until_connected(&srv_a, info_c.clone(), Duration::from_secs(10)).await;

        let srv_b = ModernBackend::new(ModernBackendConfig {
            private_key: Some(generate_key()),
            name: "inbound-peer".into(),
            max_peers: 8,
            no_dial: true,
            listen_addr: "127.0.0.1:0".into(),
            ..Default::default()
        });
        srv_b.start_server().await.unwrap();
        let info_a = AddrInfo {
            id: srv_a.local_peer_id().unwrap(),
            addrs: srv_a.listen_multiaddrs(),
        };
        dial_until_connected(&srv_b, info_a, Duration::from_secs(10)).await;
        wait_for_peers(&srv_a, 2, Duration::from_secs(10)).await;

        // Bootstrap peer C goes away and restarts on the same port.
        srv_c1.stop_server().await;
        wait_for_peer_gone(&srv_a, &pid_c, Duration::from_secs(10)).await;
        let srv_c2 = make_c();
        srv_c2.start_server().await.unwrap();

        // A has 1 inbound peer (B) and 0 outbound -> deficit MUST be 1!
        assert_eq!(srv_a.outbound_deficit(), (1, 1, 0));
        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        while !srv_a
            .peer_mu
            .read()
            .peer_map
            .contains_key(&pid_c.to_string())
        {
            assert!(
                tokio::time::Instant::now() < deadline,
                "maintain_peers did not reconnect C"
            );
            srv_a.maintain_peers();
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        assert_eq!(srv_a.outbound_deficit().0, 0);

        srv_c2.stop_server().await;
        srv_b.stop_server().await;
        srv_a.stop_server().await;
    }

    // 3. TestDHTDialCountsOutboundOnly
    {
        let srv_a = ModernBackend::new(ModernBackendConfig {
            private_key: Some(generate_key()),
            name: "discovery-node".into(),
            max_peers: 8,
            min_connected_peers: 1,
            discovery: true,
            listen_addr: "127.0.0.1:0".into(),
            ..Default::default()
        });
        srv_a.start_server().await.unwrap();

        let srv_b = ModernBackend::new(ModernBackendConfig {
            private_key: Some(generate_key()),
            name: "inbound-peer".into(),
            max_peers: 8,
            no_dial: true,
            listen_addr: "127.0.0.1:0".into(),
            ..Default::default()
        });
        srv_b.start_server().await.unwrap();
        let info_a = AddrInfo {
            id: srv_a.local_peer_id().unwrap(),
            addrs: srv_a.listen_multiaddrs(),
        };
        dial_until_connected(&srv_b, info_a, Duration::from_secs(10)).await;
        wait_for_peers(&srv_a, 1, Duration::from_secs(10)).await;

        let srv_c = ModernBackend::new(ModernBackendConfig {
            private_key: Some(generate_key()),
            name: "candidate".into(),
            max_peers: 8,
            discovery: true,
            no_dial: true,
            listen_addr: "127.0.0.1:0".into(),
            ..Default::default()
        });
        srv_c.start_server().await.unwrap();
        let pid_c = srv_c.local_peer_id().unwrap();
        let handles_a = srv_a.handles.read().clone().unwrap();
        handles_a
            .transport
            .add_kad_address(pid_c.clone(), srv_c.listen_multiaddrs());

        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        while !srv_a
            .peer_mu
            .read()
            .peer_map
            .contains_key(&pid_c.to_string())
        {
            assert!(
                tokio::time::Instant::now() < deadline,
                "dial_dht_candidates did not dial outbound candidate C"
            );
            srv_a.dial_dht_candidates().await;
            tokio::time::sleep(Duration::from_millis(100)).await;
        }

        srv_c.stop_server().await;
        srv_b.stop_server().await;
        srv_a.stop_server().await;
    }
}

/// Port of Go `TestDHTDiscoveryConnectsIndirectPeer` (`p2p/libp2p/server_test.go`), plus
/// verifies Identify `/znn/kad/1.0.0` isolation (#113.5).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn dht_discovery_connects_indirect_peer() {
    let key_a = generate_key();
    let key_b = generate_key();
    let key_c = generate_key();

    let srv_a = ModernBackend::new(ModernBackendConfig {
        private_key: Some(key_a),
        name: "disc-a".into(),
        max_peers: 8,
        min_connected_peers: 1,
        discovery: true,
        listen_addr: "127.0.0.1:0".into(),
        dht_discovery_interval: Duration::from_millis(300),
        ..Default::default()
    });
    srv_a.start_server().await.unwrap();
    let pid_a = srv_a.local_peer_id().unwrap();
    let info_a = AddrInfo {
        id: pid_a.clone(),
        addrs: srv_a.listen_multiaddrs(),
    };

    let srv_b = ModernBackend::new(ModernBackendConfig {
        private_key: Some(key_b),
        name: "disc-b".into(),
        max_peers: 8,
        min_connected_peers: 1,
        discovery: true,
        listen_addr: "127.0.0.1:0".into(),
        bootstrap_peers: vec![info_a.clone()],
        dht_discovery_interval: Duration::from_millis(300),
        ..Default::default()
    });
    srv_b.start_server().await.unwrap();
    let pid_b = srv_b.local_peer_id().unwrap();

    // Establish A <-> B and wait for Identify to populate A's `/znn/kad/1.0.0` routing table.
    dial_until_connected(&srv_b, info_a.clone(), Duration::from_secs(10)).await;
    wait_for_peers(&srv_a, 1, Duration::from_secs(10)).await;
    let handles_a = srv_a.handles.read().clone().unwrap();
    let kad_deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while !handles_a
        .transport
        .list_kad_peers()
        .iter()
        .any(|(p, _)| *p == pid_b)
    {
        assert!(
            tokio::time::Instant::now() < kad_deadline,
            "A's Kademlia table did not learn B via Identify"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    // C knows ONLY A; reaching MinConnectedPeers=2 requires discovering B via `/znn/kad/1.0.0`.
    let srv_c = ModernBackend::new(ModernBackendConfig {
        private_key: Some(key_c),
        name: "disc-c".into(),
        max_peers: 8,
        min_connected_peers: 2,
        discovery: true,
        listen_addr: "127.0.0.1:0".into(),
        bootstrap_peers: vec![info_a],
        dht_discovery_interval: Duration::from_millis(300),
        ..Default::default()
    });
    srv_c.start_server().await.unwrap();

    wait_for_peers(&srv_c, 2, Duration::from_secs(20)).await;
    assert!(
        srv_c
            .peer_mu
            .read()
            .peer_map
            .contains_key(&pid_b.to_string()),
        "C connected to 2 peers but not indirectly discovered peer B"
    );

    // Also verify Identify gating (#113.5): a discovery-disabled peer D must NOT enter A's Kad table.
    let srv_d = ModernBackend::new(ModernBackendConfig {
        private_key: Some(generate_key()),
        name: "no-kad-d".into(),
        max_peers: 8,
        discovery: false,
        no_dial: true,
        listen_addr: "127.0.0.1:0".into(),
        ..Default::default()
    });
    srv_d.start_server().await.unwrap();
    let pid_d = srv_d.local_peer_id().unwrap();
    dial_until_connected(
        &srv_d,
        AddrInfo {
            id: pid_a.clone(),
            addrs: srv_a.listen_multiaddrs(),
        },
        Duration::from_secs(5),
    )
    .await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(
        !handles_a
            .transport
            .list_kad_peers()
            .iter()
            .any(|(p, _)| *p == pid_d),
        "non-Kad peer D was erroneously inserted into /znn/kad/1.0.0 routing table"
    );

    srv_d.stop_server().await;
    srv_c.stop_server().await;
    srv_b.stop_server().await;
    srv_a.stop_server().await;
}

fn slow_writer() -> ModernProtoHandshake {
    ModernProtoHandshake {
        version: LIBP2P_BASE_PROTOCOL_VERSION,
        name: "slow writer".into(),
        caps: Vec::new(),
        listen_port: 0,
        id: pubkey_to_node_id(generate_key().verifying_key()),
    }
}

/// Our own half of the handshake has to be out before the remote's is judged (`setupStream` awaits
/// `writeErrCh`), and a stream that breaks under it is no fault of the remote's.
#[tokio::test]
async fn our_handshake_is_sent_before_theirs_is_judged() {
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
    let srv = ModernBackend::new(quiet(4));
    let our = slow_writer();
    for write_ends in [true, false] {
        let (mut to_us, reader) = tokio::io::duplex(256);
        // Our frame does not fit until the other end reads.
        let (writer, mut from_us) = tokio::io::duplex(1);
        let rw = StreamRw::from_parts(Box::new(reader), Box::new(writer), StreamMeta::default());
        // An empty Ping (code 2) instead of a handshake.
        to_us
            .write_all(&[0, 0, 0, 2, 0, 0, 0, 1, 0xc0])
            .await
            .unwrap();

        let handshake = srv.do_proto_handshake(&rw, &our);
        tokio::pin!(handshake);
        let early = tokio::time::timeout(Duration::from_millis(200), &mut handshake).await;
        assert!(early.is_err(), "judged before our write was over");
        if write_ends {
            let mut header = [0u8; 8];
            let read = async {
                from_us.read_exact(&mut header).await.unwrap();
                let size = u32::from_be_bytes(header[4..].try_into().unwrap());
                let mut payload = vec![0; size as usize];
                from_us.read_exact(&mut payload).await.unwrap();
            };
            let (res, ()) = tokio::join!(handshake, read);
            let Err(HandshakeError::Refused(reason)) = res else {
                panic!("a Ping must be refused");
            };
            assert_eq!(reason, DiscReason::PROTOCOL_ERROR);
        } else {
            drop(from_us);
            assert!(matches!(handshake.await, Err(HandshakeError::Broken(_))));
        }
    }
}

/// A remote that sends its handshake but does not take ours has `StreamWriteTimeout`. Nothing else
/// ends the wait here, so the test lasts that long.
#[tokio::test]
async fn a_stalled_handshake_write_ends_after_20_s() {
    let srv = ModernBackend::new(quiet(4));
    let our = slow_writer();
    let (to_us, reader) = tokio::io::duplex(256);
    let (writer, _from_us) = tokio::io::duplex(1);
    let rw = StreamRw::from_parts(Box::new(reader), Box::new(writer), StreamMeta::default());
    let theirs = StreamRw::from_parts(
        Box::new(tokio::io::empty()),
        Box::new(to_us),
        StreamMeta::default(),
    );
    send(&*theirs, LIBP2P_HANDSHAKE_MSG, &our).await.unwrap();

    let started = Instant::now();
    let Err(HandshakeError::Broken(err)) = srv.do_proto_handshake(&rw, &our).await else {
        panic!("the write cannot have ended");
    };
    let took = started.elapsed();
    assert!(err.to_string().starts_with("send handshake: "), "{err}");
    let limit = Duration::from_secs(20);
    assert!(
        took >= limit && took < limit + Duration::from_secs(2),
        "{took:?}"
    );
}

/// M3: Exact Go `BasicConnMgr` trim math (`go-libp2p/p2p/net/connmgr/connmgr.go:465-540`)
/// verified across all 4 Go scenarios PLUS a live loopback test verifying oldest unprotected
/// trim while adopted and surviving unprotected peers stay connected.
#[tokio::test]
async fn conn_mgr_trims_unadopted_while_adopted_peer_survives() {
    // Part A: Pure Go `BasicConnMgr` scenarios:
    // (low/high, protected + unprotected -> exact victim count)
    let scenarios = [
        (
            "1/2: 1p+2u -> closes 1",
            1usize,
            2usize,
            1usize,
            2usize,
            1usize,
        ),
        ("60/70: 60p+11u -> closes 0", 60, 70, 60, 11, 0),
        ("60/70: 10p+61u -> closes 1", 60, 70, 10, 61, 1),
        ("60/70: 0p+71u -> closes 11", 60, 70, 0, 71, 11),
    ];
    for (name, low, high, n_prot, n_unprot, want_closed) in scenarios {
        let grace = Duration::from_secs(5);
        let mut cm = BasicConnMgr::new(low, high, grace);
        let t0 = Instant::now();
        let mut prot_ids = HashSet::new();
        for i in 0..n_prot {
            let pid = rand_pid();
            cm.on_connected(
                pid.clone(),
                ConnDirection::Inbound,
                t0 + Duration::from_millis(i as u64),
            );
            cm.protect(pid.clone(), ZENON_PEER_PROTECT_TAG);
            prot_ids.insert(pid);
        }
        let mut unprot_ids = Vec::new();
        for i in 0..n_unprot {
            let pid = rand_pid();
            cm.on_connected(
                pid.clone(),
                ConnDirection::Inbound,
                t0 + Duration::from_millis(100 + i as u64),
            );
            unprot_ids.push(pid);
        }
        // Before grace period elapses, 0 connections are trimmed.
        assert!(
            cm.select_conns_to_close(t0 + Duration::from_secs(1), |_| false)
                .is_empty(),
            "{name}: must not trim during grace"
        );
        // After grace elapses, exact victim count is closed, oldest unprotected first.
        let victims = cm.select_conns_to_close(t0 + Duration::from_secs(10), |_| false);
        assert_eq!(victims.len(), want_closed, "scenario={name}");
        for v in &victims {
            assert!(!prot_ids.contains(v), "{name}: trimmed protected peer");
        }
        assert_eq!(victims, unprot_ids[..want_closed], "{name}: oldest first");
    }

    // Ordering tie-break: lower tag value < fewer open streams < inbound before outbound < oldest.
    {
        let mut cm = BasicConnMgr::new(1, 2, Duration::from_secs(1));
        let t0 = Instant::now();
        let p_tagged = rand_pid();
        let p_streams = rand_pid();
        let p_out = rand_pid();
        let p_in_new = rand_pid();
        let p_in_old = rand_pid();
        cm.on_connected(p_tagged.clone(), ConnDirection::Inbound, t0);
        cm.set_meta(&p_tagged, 10, 0);
        cm.on_connected(p_streams.clone(), ConnDirection::Inbound, t0);
        cm.set_meta(&p_streams, 0, 2);
        cm.on_connected(p_out.clone(), ConnDirection::Outbound, t0);
        cm.on_connected(
            p_in_new.clone(),
            ConnDirection::Inbound,
            t0 + Duration::from_millis(20),
        );
        cm.on_connected(
            p_in_old.clone(),
            ConnDirection::Inbound,
            t0 + Duration::from_millis(10),
        );
        let victims = cm.select_conns_to_close(t0 + Duration::from_secs(5), |_| false);
        assert_eq!(victims, vec![p_in_old, p_in_new, p_out, p_streams]);
    }

    // Part B: Live loopback verification of (low=1, high=2, 1p + 2u -> closes 1 oldest).
    let srv_key = generate_key();
    let adopted_key = generate_key();
    let srv = ModernBackend::new(ModernBackendConfig {
        private_key: Some(srv_key),
        max_peers: 1,
        listen_addr: "127.0.0.1:0".into(),
        no_dial: true,
        ..Default::default()
    });
    *srv.test_conn_mgr_limits.write() = Some(ConnMgrLimits {
        low: 1,
        high: 2,
        grace: Duration::from_millis(120),
        trim_period: Duration::from_millis(40),
    });
    srv.start_server().await.unwrap();
    let srv_pid = srv.local_peer_id().unwrap();
    let srv_addrs = srv.listen_multiaddrs();

    // 1. Adopted peer completes full /znn/eth/1 handshake -> protected with "zenon-peer".
    let adopted = ModernBackend::new(ModernBackendConfig {
        private_key: Some(adopted_key),
        max_peers: 4,
        listen_addr: "127.0.0.1:0".into(),
        no_dial: true,
        ..Default::default()
    });
    adopted.start_server().await.unwrap();
    let adopted_pid = adopted.local_peer_id().unwrap();
    adopted
        .dial_peer(AddrInfo {
            id: srv_pid.clone(),
            addrs: srv_addrs.clone(),
        })
        .await
        .unwrap();
    wait_for_peers(&srv, 1, Duration::from_secs(5)).await;

    // 2. Open two unadopted transport-only P2P-A connections sequentially so total = 3 >= high (2)
    //    and `unadopted_1` is strictly older than `unadopted_2`.
    let (srv_ip, srv_port) = parse_multiaddr_ip_port(&srv_addrs[0]).unwrap();
    let srv_sa = SocketAddr::new(srv_ip, srv_port);
    let spawn_raw_client = |target: SocketAddr, expect: ModernPeerId| async move {
        let client = crate::modern::ModernServer::bind(
            "127.0.0.1:0".parse().unwrap(),
            ModernIdentity::generate_ed25519().unwrap(),
            crate::modern::ModernConfig::default(),
        )
        .await
        .unwrap();
        let pid = client.local_peer_id().clone();
        client.dial(target, Some(&expect)).await.unwrap();
        (pid, client)
    };

    let srv_handles = srv.handles.read().clone().unwrap();
    let (unadopted_1, client_1) = spawn_raw_client(srv_sa, srv_pid.clone()).await;
    let d1 = tokio::time::Instant::now() + Duration::from_secs(5);
    while !srv_handles.transport.is_connected(&unadopted_1) {
        assert!(
            tokio::time::Instant::now() < d1,
            "unadopted_1 failed to connect"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    tokio::time::sleep(Duration::from_millis(30)).await;
    let (unadopted_2, client_2) = spawn_raw_client(srv_sa, srv_pid.clone()).await;
    let d2 = tokio::time::Instant::now() + Duration::from_secs(5);
    while !srv_handles.transport.is_connected(&unadopted_2) {
        assert!(
            tokio::time::Instant::now() < d2,
            "unadopted_2 failed to connect"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    // Wait past grace for oldest unprotected (`unadopted_1`) to be trimmed (candidates 2 -> low 1).
    let trim_deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while srv_handles.transport.is_connected(&unadopted_1) {
        assert!(
            tokio::time::Instant::now() < trim_deadline,
            "connmgr did not trim oldest unadopted connection"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    // Let another trim cycle pass and confirm BOTH adopted AND remaining `unadopted_2` survive
    // (because remaining candidates.len() == 1 <= low == 1 closes 0!).
    tokio::time::sleep(Duration::from_millis(120)).await;
    assert!(srv_handles.transport.is_connected(&adopted_pid));
    assert!(
        srv_handles.transport.is_connected(&unadopted_2),
        "second unadopted peer must survive once candidates.len() <= low"
    );
    assert_eq!(srv.peer_count(), 1);

    client_1.stop().await;
    client_2.stop().await;
    adopted.stop_server().await;
    srv.stop_server().await;
}

/// B1 + B2 + B3 + loopback guard: Observed external addresses require 4 distinct remote
/// observer IPs (NOT PeerIds on one IP), are capped at 2 ports per port-zeroed `(IP, transport)`
/// group key so distinct IPs never compete, promote capped-out quorum addresses via `gc()`
/// `(added, removed)` when an active address expires, and ignore unspecified / non-local loopback.
#[test]
fn observed_addr_tracker_quorum_cap_and_ttl() {
    let ttl = Duration::from_secs(60);
    let mut tr = ObservedAddrTracker::new(ttl);
    let t0 = Instant::now();

    let p1_port1: Multiaddr = "/ip4/203.0.113.1/tcp/35995".parse().unwrap();
    let p1_port2: Multiaddr = "/ip4/203.0.113.1/tcp/35996".parse().unwrap();
    let p1_port3: Multiaddr = "/ip4/203.0.113.1/tcp/35997".parse().unwrap();
    let other_ip: Multiaddr = "/ip4/203.0.113.2/tcp/35995".parse().unwrap();
    let ip6_addr: Multiaddr = "/ip6/2001:db8::1/tcp/35995".parse().unwrap();
    let unspec: Multiaddr = "/ip4/0.0.0.0/tcp/35995".parse().unwrap();
    let loopback: Multiaddr = "/ip4/127.0.0.1/tcp/35995".parse().unwrap();

    let obs = |n: u8| {
        observer_group_from_multiaddr(&format!("/ip4/198.51.100.{n}/tcp/40000").parse().unwrap())
            .unwrap()
    };

    // B1: 4 distinct PeerIds connecting from ONE remote IP all map to the SAME observer_group
    // and MUST NOT confirm!
    let single_ip_conns = [
        format!("/ip4/198.51.100.1/tcp/40001/p2p/{}", rand_pid()),
        format!("/ip4/198.51.100.1/tcp/40002/p2p/{}", rand_pid()),
        format!("/ip4/198.51.100.1/tcp/40003/p2p/{}", rand_pid()),
        format!("/ip6/::ffff:198.51.100.1/tcp/40004/p2p/{}", rand_pid()),
    ];
    for conn in &single_ip_conns {
        let group = observer_group_from_multiaddr(&conn.parse().unwrap()).unwrap();
        let (added, removed) = tr.record_observation(group, p1_port1.clone(), t0);
        assert!(added.is_empty());
        assert!(removed.is_empty());
    }
    assert!(tr.confirmed_addrs().is_empty());

    // 2 more distinct IPs (total 3) -> still below quorum of 4.
    assert!(tr
        .record_observation(obs(2), p1_port1.clone(), t0)
        .0
        .is_empty());
    assert!(tr
        .record_observation(obs(3), p1_port1.clone(), t0)
        .0
        .is_empty());
    assert!(tr.confirmed_addrs().is_empty());

    // 4th distinct remote IP confirms `p1_port1`!
    let (added, removed) = tr.record_observation(obs(4), p1_port1.clone(), t0);
    assert_eq!(added, vec![p1_port1.clone()]);
    assert!(removed.is_empty());
    assert!(tr.confirmed_addrs().contains(&p1_port1));

    // B3: 2nd port on the SAME IP confirms cleanly (at t0 + 10s).
    let t1 = t0 + Duration::from_secs(10);
    for i in 1..=3 {
        assert!(tr
            .record_observation(obs(i), p1_port2.clone(), t1)
            .0
            .is_empty());
    }
    let (added, _) = tr.record_observation(obs(4), p1_port2.clone(), t1);
    assert_eq!(added, vec![p1_port2.clone()]);
    assert_eq!(tr.confirmed_addrs().len(), 2);

    // B3: 3rd port on the SAME IP (at t0 + 20s) has quorum of 4, but is capped at 2 ports
    // in the `/ip4/203.0.113.1/tcp/0` port-zeroed group!
    let t2 = t0 + Duration::from_secs(20);
    for i in 1..=4 {
        let (added, removed) = tr.record_observation(obs(i), p1_port3.clone(), t2);
        assert!(added.is_empty());
        assert!(removed.is_empty());
    }
    assert_eq!(tr.confirmed_addrs().len(), 2);
    assert!(!tr.confirmed_addrs().contains(&p1_port3));

    // B3: A DIFFERENT IPv4 address (`203.0.113.2`) has a distinct port-zeroed group key
    // (`/ip4/203.0.113.2/tcp/0`) and confirms cleanly without competing with `203.0.113.1`!
    for i in 1..=3 {
        assert!(tr
            .record_observation(obs(i), other_ip.clone(), t2)
            .0
            .is_empty());
    }
    let (added, removed) = tr.record_observation(obs(4), other_ip.clone(), t2);
    assert_eq!(added, vec![other_ip.clone()]);
    assert!(removed.is_empty());
    assert_eq!(tr.confirmed_addrs().len(), 3);

    // Distinct IPv6 address confirms independently too.
    for i in 1..=3 {
        assert!(tr
            .record_observation(obs(i), ip6_addr.clone(), t2)
            .0
            .is_empty());
    }
    let (added, _) = tr.record_observation(obs(4), ip6_addr.clone(), t2);
    assert_eq!(added, vec![ip6_addr.clone()]);
    assert_eq!(tr.confirmed_addrs().len(), 4);

    // Unspecified and loopback observed addresses are unconditionally rejected (`obsaddr.go:377`).
    let loopback_v6: Multiaddr = "/ip6/::1/tcp/35995".parse().unwrap();
    for i in 1..=4 {
        assert!(tr
            .record_observation(obs(i), unspec.clone(), t2)
            .0
            .is_empty());
        assert!(tr
            .record_observation(obs(i), loopback.clone(), t2)
            .0
            .is_empty());
        assert!(tr
            .record_observation(obs(i), loopback_v6.clone(), t2)
            .0
            .is_empty());
    }
    assert!(!tr.confirmed_addrs().contains(&unspec));
    assert!(!tr.confirmed_addrs().contains(&loopback));
    assert!(!tr.confirmed_addrs().contains(&loopback_v6));

    // B2: When `p1_port1` (observed at t0) expires at t0 + ttl + 1s while `p1_port2` (t1)
    // and capped-out `p1_port3` (t2) are still fresh, `gc()` MUST return BOTH
    // `added = [p1_port3]` (promoted!) AND `removed = [p1_port1]` (expired!).
    let (gc_added, gc_removed) = tr.gc(t0 + ttl + Duration::from_secs(1));
    assert_eq!(
        gc_removed,
        vec![p1_port1.clone()],
        "expired p1_port1 must be removed by gc()"
    );
    assert_eq!(
        gc_added,
        vec![p1_port3.clone()],
        "capped-out quorum address p1_port3 must be promoted in gc() added!"
    );
    assert!(tr.confirmed_addrs().contains(&p1_port2));
    assert!(tr.confirmed_addrs().contains(&p1_port3));
    assert!(!tr.confirmed_addrs().contains(&p1_port1));

    // After everything expires, `gc()` removes all remaining confirmed addresses.
    let (gc_added2, gc_removed2) = tr.gc(t2 + ttl + Duration::from_secs(1));
    assert!(gc_added2.is_empty());
    assert_eq!(gc_removed2.len(), 4);
    assert!(tr.confirmed_addrs().is_empty());
}

/// M4: Locked `peerstore_dir` propagates open error without quarantining or modifying
/// the live database directory, leaving stored peers intact once unlocked.
#[tokio::test]
async fn locked_peerstore_dir_fails_start_without_quarantine() {
    let dir = ScratchDir::new("p2pa-backend-test").unwrap();
    let pdb_path = dir.path().join("libp2p-peerstore");
    let held = PeerDb::open(&pdb_path).unwrap();
    let pid = rand_pid();
    let addr: Multiaddr = "/ip4/10.9.8.7/tcp/35995".parse().unwrap();
    held.record_connected(&pid, std::slice::from_ref(&addr), Some(&addr));

    let srv = ModernBackend::new(ModernBackendConfig {
        private_key: Some(generate_key()),
        max_peers: 4,
        listen_addr: "127.0.0.1:0".into(),
        peerstore_dir: pdb_path.to_string_lossy().into_owned(),
        no_dial: true,
        ..Default::default()
    });
    assert!(
        srv.start_server().await.is_err(),
        "locked PeerDb must fail server start rather than quarantining or silently disabling"
    );
    let quarantined: Vec<_> = std::fs::read_dir(dir.path())
        .unwrap()
        .filter_map(|e| e.ok())
        .filter(|e| e.file_name().to_string_lossy().contains(".corrupt-"))
        .collect();
    assert!(
        quarantined.is_empty(),
        "locked PeerDb must NEVER be quarantined"
    );

    held.close().unwrap();
    drop(held);

    // Once unlocked, server starts cleanly and sees the original stored peer!
    srv.start_server().await.unwrap();
    let seeds = srv.peerdb().unwrap().seeds(0);
    assert_eq!(seeds.len(), 1);
    assert_eq!(seeds[0].id, pid);
    srv.stop_server().await;
}

/// M4: Corrupt `peerstore_dir` is quarantined and recreated cleanly during `start_server`,
/// never failing or hanging startup.
#[tokio::test]
async fn corrupt_peerstore_dir_recovers_on_start() {
    let dir = ScratchDir::new("p2pa-backend-test").unwrap();
    let pdb_path = dir.path().join("libp2p-peerstore");
    std::fs::create_dir_all(&pdb_path).unwrap();
    std::fs::write(pdb_path.join("version"), b"corrupt-peerstore").unwrap();

    let srv = ModernBackend::new(ModernBackendConfig {
        private_key: Some(generate_key()),
        max_peers: 4,
        listen_addr: "127.0.0.1:0".into(),
        peerstore_dir: pdb_path.to_string_lossy().into_owned(),
        no_dial: true,
        ..Default::default()
    });
    srv.start_server()
        .await
        .expect("server must recover from corrupt peerstore dir");
    assert!(
        srv.peerdb().is_some(),
        "recovered persistent PeerDb should be open"
    );
    srv.stop_server().await;

    let quarantined: Vec<_> = std::fs::read_dir(dir.path())
        .unwrap()
        .filter_map(|e| e.ok())
        .filter(|e| {
            e.file_name()
                .to_string_lossy()
                .starts_with("libp2p-peerstore.corrupt-")
        })
        .collect();
    assert_eq!(quarantined.len(), 1);
}

/// L8 + L9: Outbound `peer_origins` strips trailing `/p2p/<id>`, and `identified_addrs`
/// is evicted on `ConnectionClosed`.
#[tokio::test]
async fn outbound_origin_strips_p2p_and_clears_identified_on_close() {
    let srv_a = ModernBackend::new(ModernBackendConfig {
        private_key: Some(generate_key()),
        max_peers: 4,
        listen_addr: "127.0.0.1:0".into(),
        no_dial: true,
        ..Default::default()
    });
    let srv_b = ModernBackend::new(ModernBackendConfig {
        private_key: Some(generate_key()),
        max_peers: 4,
        listen_addr: "127.0.0.1:0".into(),
        no_dial: true,
        ..Default::default()
    });
    srv_a.start_server().await.unwrap();
    srv_b.start_server().await.unwrap();

    let pid_b = srv_b.local_peer_id().unwrap();
    let addrs_b = srv_b.listen_multiaddrs();
    srv_a
        .dial_peer(AddrInfo {
            id: pid_b.clone(),
            addrs: addrs_b,
        })
        .await
        .unwrap();
    wait_for_peers(&srv_a, 1, Duration::from_secs(5)).await;

    // The origins are recorded by a task of their own.
    let handles_a = srv_a.handles.read().clone().unwrap();
    let origin = || handles_a.transport.remote_origin(&pid_b);
    eventually("outbound peer_origins entry", || origin().is_some()).await;
    let origin = origin().unwrap();
    assert!(
        !matches!(origin.iter().last(), Some(MaProtocol::P2p(_))),
        "outbound peer_origins must strip trailing /p2p/<id>, got {origin}"
    );

    // Wait briefly for Identify to populate identified_addrs, then shut down B.
    let id_deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    while handles_a.transport.peer_addrs(&pid_b).is_empty()
        && tokio::time::Instant::now() < id_deadline
    {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    srv_b.stop_server().await;

    let close_deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while !handles_a.transport.peer_addrs(&pid_b).is_empty()
        || handles_a.transport.remote_origin(&pid_b).is_some()
    {
        assert!(
            tokio::time::Instant::now() < close_deadline,
            "identified_addrs/peer_origins were not cleared on ConnectionClosed"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(
        handles_a.transport.peer_addrs(&pid_b).is_empty()
            && handles_a.transport.remote_origin(&pid_b).is_none()
    );
    srv_a.stop_server().await;
}

/// B1 regression: `refresh_kad` keeps discovered unconnected peers solely inside the bounded
/// `KadRoutingTable` and NEVER leaks them into `identified_addrs`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn refresh_kad_does_not_retain_unconnected_peers_in_identified_addrs() {
    let srv_a = ModernBackend::new(ModernBackendConfig {
        private_key: Some(generate_key()),
        max_peers: 8,
        listen_addr: "127.0.0.1:0".into(),
        no_dial: true,
        discovery: true,
        ..Default::default()
    });
    let srv_b = ModernBackend::new(ModernBackendConfig {
        private_key: Some(generate_key()),
        max_peers: 8,
        listen_addr: "127.0.0.1:0".into(),
        no_dial: true,
        discovery: true,
        ..Default::default()
    });
    srv_a.start_server().await.unwrap();
    srv_b.start_server().await.unwrap();

    // Seed B's Kademlia routing table with 15 synthetic unconnected peers so B returns them
    // in `FIND_NODE` responses when A runs `refresh_kad`.
    let handles_b = srv_b.handles.read().clone().unwrap();
    let mut synthetic_ids = Vec::new();
    for i in 0..15u8 {
        let mut raw_id = vec![0x12, 0x20];
        raw_id.extend_from_slice(&[0xA0u8.wrapping_add(i); 32]);
        let pid = ModernPeerId::from_bytes(raw_id).unwrap();
        let addr: Multiaddr = format!("/ip4/127.0.0.1/tcp/{}", 1)
            .parse()
            .expect("multiaddr");
        handles_b.transport.add_kad_address(pid.clone(), vec![addr]);
        synthetic_ids.push(pid);
    }

    let pid_b = srv_b.local_peer_id().unwrap();
    let addrs_b = srv_b.listen_multiaddrs();
    srv_a
        .dial_peer(AddrInfo {
            id: pid_b.clone(),
            addrs: addrs_b,
        })
        .await
        .unwrap();
    wait_for_peers(&srv_a, 1, Duration::from_secs(5)).await;

    let handles_a = srv_a.handles.read().clone().unwrap();
    // Wait until A has B in its Kad table via Identify.
    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    while !handles_a
        .transport
        .list_kad_peers()
        .iter()
        .any(|(p, _)| p == &pid_b)
    {
        assert!(
            tokio::time::Instant::now() < deadline,
            "B never entered A's Kad table"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    // Prove B really returns the synthetic peers over `/znn/kad/1.0.0` FIND_NODE...
    let wire_found = handles_a
        .transport
        .server
        .session(&pid_b)
        .expect("connected session to B")
        .find_node(&[0x12, 0x20, 0x55])
        .await
        .expect("FIND_NODE to B");
    assert!(
        wire_found
            .iter()
            .filter(|kp| synthetic_ids.contains(&kp.peer_id))
            .count()
            >= 15,
        "B must return the 15 synthetic peers in FIND_NODE"
    );

    handles_a.transport.refresh_kad().await.unwrap();
    // ...while NONE of the unconnected peers learned via Kademlia leak into `identified_addrs`.
    for pid in &synthetic_ids {
        assert!(
            handles_a.transport.peer_addrs(pid).is_empty(),
            "unconnected Kad peer {pid} leaked into identified_addrs"
        );
    }
    assert!(
        handles_a.transport.identified_addrs.read().len() <= 1,
        "identified_addrs must only track connected peers, got {}",
        handles_a.transport.identified_addrs.read().len()
    );

    srv_b.stop_server().await;
    let close_deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while !handles_a.transport.identified_addrs.read().is_empty() {
        assert!(
            tokio::time::Instant::now() < close_deadline,
            "identified_addrs not empty after peer disconnect: {}",
            handles_a.transport.identified_addrs.read().len()
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    srv_a.stop_server().await;
}

/// A refresh takes connected DHT servers that are missing into the Kademlia table, and out of it all
/// that do not answer, also those that the lookup does not come to. A failed dial of our own says
/// nothing about the table, as in go-zenon-v1.
#[tokio::test]
async fn a_refresh_looks_after_the_kademlia_table() {
    let with_kad = || ModernBackendConfig {
        discovery: true,
        ..quiet(4)
    };
    let (srv, peer) = (start_node(with_kad()).await, start_node(with_kad()).await);
    let id = peer.local_peer_id().unwrap();
    let addrs = peer.listen_multiaddrs();
    let info = AddrInfo {
        id: id.clone(),
        addrs,
    };
    dial_until_connected(&srv, info, Duration::from_secs(5)).await;
    let handles = srv.handles.read().clone().unwrap();
    let transport = &handles.transport;
    let has = |id| transport.list_kad_peers().iter().any(|(p, _)| p == id);
    eventually("the peer is in the table", || has(&id)).await;
    transport.server.remove_kad_peer(&id);
    srv.trigger_dht_refresh(&handles);
    assert!(has(&id));

    // From here on there is no refresh but ours.
    let order = std::sync::atomic::Ordering::AcqRel;
    let free = || !srv.refreshing_dht.swap(true, order);
    eventually("the refresh is over", free).await;
    let nowhere: Vec<Multiaddr> = vec!["/ip4/127.0.0.1/tcp/1".parse().unwrap()];
    let dead = AddrInfo {
        id: peer_id_from_ecdsa(&generate_key()),
        addrs: nowhere.clone(),
    };
    transport.add_kad_address(dead.id.clone(), nowhere.clone());
    assert!(srv.dial_peer(dead.clone()).await.is_err());
    assert!(has(&dead.id));
    for _ in 0..60 {
        transport.add_kad_address(peer_id_from_ecdsa(&generate_key()), nowhere.clone());
    }
    assert!(transport.list_kad_peers().len() > crate::modern::protocols::KAD_K_VALUE + 1);
    transport.refresh_kad().await.unwrap();
    let left: Vec<_> = transport
        .list_kad_peers()
        .into_iter()
        .map(|p| p.0)
        .collect();
    assert_eq!(left, [id]);
    srv.stop_server().await;
    peer.stop_server().await;
}

/// N1 + R2 regression: drives the REAL `run_transport_driver` over its `ModernEvent` channel
/// (`Connected -> Identified -> Disconnected -> late Identified`) and verifies that a late
/// `Identified` arriving after `Disconnected` is ignored and leaves zero entries in
/// `identified_addrs`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn late_identified_after_disconnected_does_not_leak_identified_addrs() {
    let key = generate_key();
    let local_id = ecdsa_to_modern_identity(&key);
    let server = Arc::new(
        ModernServer::bind(
            "127.0.0.1:0".parse().unwrap(),
            local_id.clone(),
            ModernConfig::default(),
        )
        .await
        .unwrap(),
    );
    let (cmd_tx, cmd_rx) = mpsc::unbounded_channel();
    let (events_tx, events_rx) = mpsc::unbounded_channel();
    let shared = Arc::new(TransportShared {
        local_peer_id: local_id.peer_id(),
        server: Arc::clone(&server),
        peer_origins: RwLock::new(HashMap::new()),
        identified_addrs: RwLock::new(HashMap::new()),
        confirmed_external: RwLock::new(Vec::new()),
        nat_external: RwLock::new(None),
        cmd_tx: cmd_tx.clone(),
        has_kad: false,
    });
    let peer_mu = Arc::new(RwLock::new(PeerTable::default()));
    let driver = tokio::spawn(run_transport_driver(
        Arc::clone(&shared),
        peer_mu,
        cmd_rx,
        events_rx,
        ConnMgrLimits {
            low: 4,
            high: 8,
            grace: Duration::from_secs(10),
            trim_period: Duration::from_secs(10),
        },
    ));

    let mk_pid = |b: u8| {
        let mut raw = vec![0x12, 0x20];
        raw.extend_from_slice(&[b; 32]);
        ModernPeerId::from_bytes(raw).unwrap()
    };
    let peer_a = mk_pid(0x5A);
    let peer_b = mk_pid(0x5B);
    let listen_ma: Multiaddr = "/ip4/127.0.0.1/tcp/40002".parse().unwrap();
    let info = crate::modern::protocols::IdentifyInfo {
        listen_addrs: vec![listen_ma.to_vec()],
        ..Default::default()
    };

    // 1. Connected + Identified populates `identified_addrs` for peer_a.
    events_tx
        .send(ModernEvent::Connected {
            peer_id: peer_a.clone(),
            remote_addr: "127.0.0.1:40001".parse().unwrap(),
            local_addr: server.listen_addr(),
            inbound: true,
            first: true,
        })
        .unwrap();
    events_tx
        .send(ModernEvent::Identified {
            peer_id: peer_a.clone(),
            info: info.clone(),
        })
        .unwrap();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    while shared.peer_addrs(&peer_a) != vec![listen_ma.clone()] {
        assert!(
            tokio::time::Instant::now() < deadline,
            "driver did not record Identified for connected peer_a"
        );
        tokio::time::sleep(Duration::from_millis(5)).await;
    }

    // 2. Disconnected clears peer_a, followed by a late out-of-order Identified for peer_a.
    events_tx
        .send(ModernEvent::Disconnected {
            peer_id: peer_a.clone(),
        })
        .unwrap();
    events_tx
        .send(ModernEvent::Identified {
            peer_id: peer_a.clone(),
            info,
        })
        .unwrap();
    // Sentinel Connected(peer_b) guarantees the driver has finished processing late Identified(peer_a).
    events_tx
        .send(ModernEvent::Connected {
            peer_id: peer_b.clone(),
            remote_addr: "127.0.0.1:40003".parse().unwrap(),
            local_addr: server.listen_addr(),
            inbound: true,
            first: true,
        })
        .unwrap();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    while shared.remote_origin(&peer_b).is_none() {
        assert!(
            tokio::time::Instant::now() < deadline,
            "driver did not process sentinel Connected(peer_b)"
        );
        tokio::time::sleep(Duration::from_millis(5)).await;
    }

    assert!(
        shared.peer_addrs(&peer_a).is_empty(),
        "late Identified after Disconnected leaked peer_a into identified_addrs"
    );
    assert!(
        shared.identified_addrs.read().is_empty(),
        "identified_addrs must have zero entries, got {}",
        shared.identified_addrs.read().len()
    );

    let _ = cmd_tx.send(TransportCmd::Shutdown);
    let _ = driver.await;
    server.stop().await;
}

mod addresses;
mod dial_hints;
mod dial_history;
mod simultaneous_dial;
mod stop;

const WAIT: Duration = Duration::from_secs(5);

/// Waits until `cond` holds.
async fn eventually(what: &str, mut cond: impl FnMut() -> bool) {
    let deadline = tokio::time::Instant::now() + WAIT;
    while !cond() {
        assert!(tokio::time::Instant::now() < deadline, "never: {what}");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

/// A peer driven frame by frame: the transport alone, with no Zenon session logic behind it.
struct RawHost {
    key: SigningKey,
    pid: ModernPeerId,
    host: ModernServer,
}

impl RawHost {
    /// A peer without the tie-break marker, like go-zenon.
    async fn new() -> Self {
        Self::with_key(generate_key(), false).await
    }

    async fn with_key(key: SigningKey, tie_break: bool) -> Self {
        let identity = ecdsa_to_modern_identity(&key);
        let config = ModernConfig {
            tie_break,
            ..ModernConfig::default()
        };
        let host = ModernServer::bind("127.0.0.1:0".parse().unwrap(), identity, config)
            .await
            .unwrap();
        Self {
            pid: host.local_peer_id().clone(),
            key,
            host,
        }
    }

    fn info(&self) -> AddrInfo {
        AddrInfo {
            id: self.pid.clone(),
            addrs: vec![socket_to_multiaddr(self.host.listen_addr())],
        }
    }

    fn handshake(&self) -> ModernProtoHandshake {
        ModernProtoHandshake {
            version: LIBP2P_BASE_PROTOCOL_VERSION,
            name: "raw".into(),
            caps: vec![crate::protocol::Cap::new("eth", 61)],
            listen_port: 0,
            id: pubkey_to_node_id(self.key.verifying_key()),
        }
    }

    /// Opens `/znn/eth/1` to `srv`, connecting first if needed.
    async fn open(&self, srv: &ModernBackend) -> Arc<StreamRw> {
        self.try_open(srv).await.unwrap()
    }

    async fn try_open(&self, srv: &ModernBackend) -> Result<Arc<StreamRw>, ModernError> {
        let pid = srv.local_peer_id().unwrap();
        let session = match self.host.session(&pid) {
            Some(s) => s,
            None => {
                let (ip, port) = parse_multiaddr_ip_port(&srv.listen_multiaddrs()[0]).unwrap();
                self.host
                    .dial(SocketAddr::new(ip, port), Some(&pid))
                    .await?
            }
        };
        let stream = session.open_protocol_stream(PROTO_ID).await?;
        Ok(StreamRw::new(stream, StreamMeta::default()))
    }

    async fn accept(&self) -> Arc<StreamRw> {
        let incoming = tokio::time::timeout(WAIT, self.host.accept_eth_stream())
            .await
            .expect("no incoming stream")
            .unwrap();
        StreamRw::new(incoming.stream.into_inner(), StreamMeta::default())
    }

    /// Completes the handshake on `rw` and returns the remote's half.
    async fn shake(&self, rw: &StreamRw) -> ModernProtoHandshake {
        send(rw, LIBP2P_HANDSHAKE_MSG, &self.handshake())
            .await
            .unwrap();
        next_frame(rw).await.expect("handshake").decode().unwrap()
    }

    fn connected_to(&self, srv: &ModernBackend) -> bool {
        self.host.is_connected(&srv.local_peer_id().unwrap())
    }

    /// Closes every connection to `srv` and waits until it noticed.
    async fn hang_up(&self, srv: &ModernBackend) {
        self.host.close_peer(&srv.local_peer_id().unwrap()).await;
        let handles = srv.handles.read().clone().unwrap();
        eventually("hang up", || !handles.transport.is_connected(&self.pid)).await;
    }
}

async fn next_frame(rw: &StreamRw) -> Result<crate::message::Msg, P2pError> {
    tokio::time::timeout(WAIT, rw.read_msg())
        .await
        .expect("the remote sent nothing and did not end the stream")
}

/// Reads up to the remote's `Disc`; `None` when the stream ends without one.
async fn disc_reason(rw: &StreamRw) -> Option<DiscReason> {
    loop {
        let mut msg = next_frame(rw).await.ok()?;
        if msg.code == LIBP2P_DISC_MSG {
            return Some(crate::peer_error::decode_disc_reason(&msg.read_all()).unwrap());
        }
    }
}

/// `eth/61` that idles until its peer ends.
fn idle_eth() -> Protocol {
    Protocol {
        name: "eth".into(),
        version: 61,
        length: 8,
        run: Arc::new(|_peer, rw| {
            Box::pin(async move {
                if let Some(closed) = rw.closed() {
                    closed.cancelled().await;
                }
                Ok(())
            })
        }),
    }
}

async fn start_node(mut cfg: ModernBackendConfig) -> Arc<ModernBackend> {
    if cfg.protocols.is_empty() {
        cfg.protocols.push(idle_eth());
    }
    let srv = ModernBackend::new(ModernBackendConfig {
        private_key: cfg.private_key.clone().or_else(|| Some(generate_key())),
        listen_addr: "127.0.0.1:0".into(),
        ..cfg
    });
    srv.start_server().await.unwrap();
    srv
}

fn quiet(max_peers: usize) -> ModernBackendConfig {
    ModernBackendConfig {
        max_peers,
        min_connected_peers: 0,
        no_dial: true,
        ..Default::default()
    }
}

/// Every refused handshake names its reason (`setupStream`). A peer that is not adopted also loses
/// its connection, except when it never got as far as a bad handshake.
#[tokio::test]
async fn refused_handshakes_name_their_reason() {
    let srv = start_node(quiet(8)).await;
    let other_id = pubkey_to_node_id(generate_key().verifying_key());
    type Edit = Box<dyn Fn(&mut ModernProtoHandshake)>;
    let cases: Vec<(&str, DiscReason, Edit)> = vec![
        (
            "version",
            DiscReason::INCOMPATIBLE_VERSION,
            Box::new(|h| h.version = 99),
        ),
        (
            "another node's id",
            DiscReason::UNEXPECTED_IDENTITY,
            Box::new(move |h| h.id = other_id),
        ),
        (
            "id off the curve",
            DiscReason::PROTOCOL_ERROR,
            Box::new(|h| h.id = NodeId([1; 64])),
        ),
        (
            "zero id",
            DiscReason::PROTOCOL_ERROR,
            Box::new(|h| h.id = NodeId::ZERO),
        ),
        (
            "no shared protocol",
            DiscReason::USELESS_PEER,
            Box::new(|h| h.caps = vec![crate::protocol::Cap::new("eth", 60)]),
        ),
    ];
    for (what, want, edit) in cases {
        let raw = RawHost::new().await;
        let rw = raw.open(&srv).await;
        let mut hs = raw.handshake();
        edit(&mut hs);
        send(&*rw, LIBP2P_HANDSHAKE_MSG, &hs).await.unwrap();
        assert_eq!(disc_reason(&rw).await, Some(want), "{what}");
        eventually(what, || !raw.connected_to(&srv)).await;
    }

    let raw = RawHost::new().await;
    let rw = raw.open(&srv).await;
    crate::message::send_empty_list(&*rw, crate::legacy::PING_MSG)
        .await
        .unwrap();
    assert_eq!(disc_reason(&rw).await, Some(DiscReason::PROTOCOL_ERROR));
    eventually("a Ping before the handshake", || !raw.connected_to(&srv)).await;

    // Leaving during the handshake is no offence: the connection stays.
    let raw = RawHost::new().await;
    let rw = raw.open(&srv).await;
    rw.end_with_disc(DiscReason::QUITTING, StreamEnd::Reset)
        .await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(raw.connected_to(&srv));
    srv.stop_server().await;
}

/// Streams refused before the handshake get `Disc` and `FIN` on an open connection
/// (`rejectStreamWithReason`).
#[tokio::test]
async fn refused_streams_name_their_reason_and_keep_the_connection() {
    let srv = start_node(quiet(1)).await;
    let first = RawHost::new().await;
    let stalled = first.open(&srv).await;
    let pending = first.open(&srv).await;
    assert_eq!(
        disc_reason(&pending).await,
        Some(DiscReason::ALREADY_CONNECTED),
        "second stream while the first is in its handshake"
    );

    let late = RawHost::new().await;
    let rw = late.open(&srv).await;
    assert_eq!(
        disc_reason(&rw).await,
        Some(DiscReason::TOO_MANY_PEERS),
        "a handshake in progress holds the only inbound slot"
    );

    first.shake(&stalled).await;
    wait_for_peers(&srv, 1, WAIT).await;
    let dup = first.open(&srv).await;
    assert_eq!(
        disc_reason(&dup).await,
        Some(DiscReason::ALREADY_CONNECTED),
        "second stream of an adopted peer"
    );
    let rw = late.open(&srv).await;
    assert_eq!(
        disc_reason(&rw).await,
        Some(DiscReason::TOO_MANY_PEERS),
        "the peer table is full"
    );
    assert!(first.connected_to(&srv) && late.connected_to(&srv));
    assert_eq!(srv.peer_count(), 1);
    srv.stop_server().await;
}

/// Handshakes in progress are bounded by the inbound peer limit alone. They used to share a limit
/// of 10, so ten silent peers locked everyone else out.
#[tokio::test]
async fn stalled_handshakes_do_not_block_other_inbound_peers() {
    let srv = start_node(quiet(16)).await;
    let mut held = Vec::new();
    for _ in 0..15 {
        let raw = RawHost::new().await;
        let rw = raw.open(&srv).await;
        // The server speaks first, so its handshake proves this one is in progress.
        assert_eq!(next_frame(&rw).await.unwrap().code, LIBP2P_HANDSHAKE_MSG);
        held.push((raw, rw));
    }
    let honest = RawHost::new().await;
    let rw = honest.open(&srv).await;
    honest.shake(&rw).await;
    wait_for_peers(&srv, 1, WAIT).await;

    let late = RawHost::new().await;
    let rw = late.open(&srv).await;
    assert_eq!(disc_reason(&rw).await, Some(DiscReason::TOO_MANY_PEERS));
    srv.stop_server().await;
}

/// The handshake carries the real listen port (`localProtoHandshake`).
#[tokio::test]
async fn handshake_carries_the_listen_port() {
    let srv = start_node(quiet(4)).await;
    let (_, port) = parse_multiaddr_ip_port(&srv.listen_multiaddrs()[0]).unwrap();
    let raw = RawHost::new().await;
    let rw = raw.open(&srv).await;

    let theirs = raw.shake(&rw).await;
    assert_eq!(theirs.listen_port, u64::from(port));
    wait_for_peers(&srv, 1, WAIT).await;
    srv.stop_server().await;
}

/// A dial that ends in a refusal or an identity failure is penalised; one that finds the peer
/// connected is not (`dialAddrInfoClaimed`).
#[tokio::test]
async fn failed_dials_back_off_and_connected_peers_do_not() {
    let srv = start_node(quiet(4)).await;
    let raw = RawHost::new().await;
    let key = raw.pid.to_string();

    let dial = tokio::spawn({
        let (srv, info) = (Arc::clone(&srv), raw.info());
        async move { srv.dial_peer(info).await }
    });
    let rw = raw.accept().await;
    rw.end_with_disc(DiscReason::TOO_MANY_PEERS, StreamEnd::Fin)
        .await;
    assert!(dial.await.unwrap().is_err());
    assert!(!srv.should_dial(&key), "a refused dial must back off");

    // The same peer then connects to us. That proves nothing about dialling it...
    raw.hang_up(&srv).await;
    let rw = raw.open(&srv).await;
    raw.shake(&rw).await;
    wait_for_peers(&srv, 1, WAIT).await;
    srv.dial_peer(raw.info())
        .await
        .expect("already connected is a success");
    assert!(!srv.should_dial(&key), "inbound must not clear the backoff");
    drop(rw);
    wait_for_peer_gone(&srv, &raw.pid, WAIT).await;

    // ...and neither does a stream we open over the connection it dialled.
    let dial = tokio::spawn({
        let (srv, info) = (Arc::clone(&srv), raw.info());
        async move { srv.dial_peer(info).await }
    });
    let rw = raw.accept().await;
    raw.shake(&rw).await;
    dial.await.unwrap().unwrap();
    assert!(!srv.should_dial(&key));
    drop(rw);
    wait_for_peer_gone(&srv, &raw.pid, WAIT).await;

    // A completed dial over our own connection does.
    raw.hang_up(&srv).await;
    let dial = tokio::spawn({
        let (srv, info) = (Arc::clone(&srv), raw.info());
        async move { srv.dial_peer(info).await }
    });
    let rw = raw.accept().await;
    raw.shake(&rw).await;
    dial.await.unwrap().unwrap();
    assert!(srv.should_dial(&key));
    srv.stop_server().await;
}

/// How a session ends decides what happens to the connection and the dial backoff
/// (`shouldCloseConn`, `setupStream` teardown).
#[tokio::test]
async fn session_end_closes_the_connection_like_go() {
    let srv = start_node(quiet(4)).await;
    let adopt = |raw: Arc<RawHost>| {
        let srv = Arc::clone(&srv);
        async move {
            let rw = raw.open(&srv).await;
            raw.shake(&rw).await;
            wait_for_peers(&srv, 1, WAIT).await;
            let peer = Arc::clone(&srv.peer_mu.read().peer_map[&raw.pid.to_string()]);
            (rw, peer)
        }
    };

    // We disconnect: the connection goes too.
    let raw = Arc::new(RawHost::new().await);
    let (rw, peer) = adopt(Arc::clone(&raw)).await;
    peer.disconnect(DiscReason::REQUESTED);
    assert_eq!(disc_reason(&rw).await, Some(DiscReason::REQUESTED));
    eventually("close after our disconnect", || !raw.connected_to(&srv)).await;
    assert!(srv.should_dial(&raw.pid.to_string()));
    wait_for_peer_gone(&srv, &raw.pid, WAIT).await;

    // The stream breaks right after adoption: the connection may carry the surviving stream of a
    // simultaneous dial, so it stays.
    let raw = Arc::new(RawHost::new().await);
    let (rw, _) = adopt(Arc::clone(&raw)).await;
    rw.reset_and_drop().await;
    wait_for_peer_gone(&srv, &raw.pid, WAIT).await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(raw.connected_to(&srv));

    // The remote leaves politely: connection kept, no penalty.
    let raw = Arc::new(RawHost::new().await);
    let (rw, _) = adopt(Arc::clone(&raw)).await;
    rw.end_with_disc(DiscReason::QUITTING, StreamEnd::Reset)
        .await;
    wait_for_peer_gone(&srv, &raw.pid, WAIT).await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(raw.connected_to(&srv));
    assert!(srv.should_dial(&raw.pid.to_string()));

    // Either side names a bad-peer reason: every connection closes and dialling backs off.
    for by_remote in [false, true] {
        let raw = Arc::new(RawHost::new().await);
        let (rw, peer) = adopt(Arc::clone(&raw)).await;
        if by_remote {
            rw.end_with_disc(DiscReason::USELESS_PEER, StreamEnd::Reset)
                .await;
        } else {
            peer.disconnect(DiscReason::USELESS_PEER);
        }
        eventually("close for a bad peer", || !raw.connected_to(&srv)).await;
        eventually("backoff for a bad peer", || {
            !srv.should_dial(&raw.pid.to_string())
        })
        .await;
        wait_for_peer_gone(&srv, &raw.pid, WAIT).await;
    }
    srv.stop_server().await;
}

/// Stopping tells every peer that we quit before the transport closes under it.
#[tokio::test]
async fn stop_says_quitting_to_every_peer() {
    let srv = start_node(quiet(8)).await;
    let mut peers = Vec::new();
    for _ in 0..4 {
        let raw = RawHost::new().await;
        let rw = raw.open(&srv).await;
        raw.shake(&rw).await;
        peers.push((raw, rw));
    }
    wait_for_peers(&srv, 4, WAIT).await;
    srv.stop_server().await;
    for (_raw, rw) in &peers {
        assert_eq!(disc_reason(rw).await, Some(DiscReason::QUITTING));
    }
}

/// The end of a session removes that session from the peer table, never another one that has taken
/// its place under the same key.
#[tokio::test]
async fn session_teardown_never_removes_its_replacement() {
    let srv = start_node(quiet(4)).await;
    let raw = RawHost::new().await;
    let rw = raw.open(&srv).await;
    raw.shake(&rw).await;
    wait_for_peers(&srv, 1, WAIT).await;

    let key = raw.pid.to_string();
    let winner = ModernPeer::new_test(NodeId([7; 64]), "winner", Vec::new());
    let loser = srv
        .peer_mu
        .write()
        .peer_map
        .insert(key.clone(), Arc::clone(&winner))
        .unwrap();
    loser.disconnect(DiscReason::ALREADY_CONNECTED);
    assert_eq!(disc_reason(&rw).await, Some(DiscReason::ALREADY_CONNECTED));
    let loser_weak = Arc::downgrade(&loser);
    drop(loser);
    eventually("the loser's session ends", || {
        loser_weak.strong_count() == 0
    })
    .await;
    let current = srv.peer_mu.read().peer_map.get(&key).cloned();
    assert!(current.is_some_and(|p| Arc::ptr_eq(&p, &winner)));
    srv.peer_mu.write().peer_map.clear();
    srv.stop_server().await;
}

/// The remote side of a stream that somebody at `addr` opens to `srv`.
fn stream_from(srv: &Arc<ModernBackend>, addr: &str) -> Arc<StreamRw> {
    stream_of(srv, peer_id_from_ecdsa(&generate_key()), addr)
}

fn stream_of(srv: &Arc<ModernBackend>, peer: ModernPeerId, addr: &str) -> Arc<StreamRw> {
    let (local, remote) = tokio::io::duplex(4096);
    let meta = StreamMeta {
        remote_addr: Some(addr.parse().unwrap()),
        ..StreamMeta::default()
    };
    let srv = Arc::clone(srv);
    tokio::spawn(async move {
        srv.handle_stream(peer, StreamRw::new(local, meta)).await;
    });
    StreamRw::new(remote, StreamMeta::default())
}

/// The per-origin limit counts handshakes in progress together with adopted peers.
#[tokio::test]
async fn origin_limit_counts_handshakes_in_progress() {
    // 8 inbound slots, so 2 per origin.
    let srv = start_node(quiet(8)).await;
    let open_from = |addr: &str| stream_from(&srv, addr);
    let first = open_from("/ip4/203.0.113.5/tcp/1");
    let second = open_from("/ip4/203.0.200.9/tcp/1");
    for rw in [&first, &second] {
        assert_eq!(next_frame(rw).await.unwrap().code, LIBP2P_HANDSHAKE_MSG);
    }
    let third = open_from("/ip4/203.0.113.77/tcp/1");
    assert_eq!(disc_reason(&third).await, Some(DiscReason::TOO_MANY_PEERS));
    let elsewhere = open_from("/ip4/198.51.100.1/tcp/1");
    let code = next_frame(&elsewhere).await.unwrap().code;
    assert_eq!(code, LIBP2P_HANDSHAKE_MSG);

    // A handshake that ends gives its place back.
    first.reset_and_drop().await;
    drop(first);
    eventually("the first handshake is cleared", || {
        srv.peer_mu.read().inbound_handshaking.len() == 2
    })
    .await;
    let fourth = open_from("/ip4/203.0.113.78/tcp/1");
    let code = next_frame(&fourth).await.unwrap().code;
    assert_eq!(code, LIBP2P_HANDSHAKE_MSG);
    srv.stop_server().await;
}

/// Port of `TestOriginGroup6to4ExemptionIgnoresEmbeddedIPv4`, with the same for Teredo: only an
/// address of our own networks is exempt, not a tunnel that claims to end at one.
#[test]
fn tunnels_to_local_addresses_are_not_exempt() {
    let srv = ModernBackend::new(quiet(8));
    let group = |ip: &str| {
        let addr = format!("/ip6/{ip}/tcp/35995").parse().unwrap();
        srv.inbound_origin_group(&rand_pid(), Some(&addr))
    };
    for (ip, want) in [
        ("2002:0a00:0001::1", "4:10.0"),
        ("2002:7f00:0001::1", "4:127.0"),
        ("2002:c0a8:0101::1", "4:192.168"),
        ("2002:ac10:0001::1", "4:172.16"),
        ("2002:a9fe:0101::1", "4:169.254"),
        ("2002:0000:0000::1", "4:0.0"),
        // Clients 10.0.0.1, 127.0.0.1, 192.168.1.1, 172.16.0.1, 169.254.1.1 and 0.0.0.0.
        ("2001:0:4136:e378:8000:63bf:f5ff:fffe", "4:10.0"),
        ("2001:0:4136:e378:8000:63bf:80ff:fffe", "4:127.0"),
        ("2001:0:4136:e378:8000:63bf:3f57:fefe", "4:192.168"),
        ("2001:0:4136:e378:8000:63bf:53ef:fffe", "4:172.16"),
        ("2001:0:4136:e378:8000:63bf:5601:fefe", "4:169.254"),
        ("2001:0:4136:e378:8000:63bf:ffff:ffff", "4:0.0"),
        // The server of a tunnel does not matter.
        ("2001:0:0a00:0001:8000:63bf:34ff:8efa", "4:203.0"),
        ("::ffff:10.0.0.1", ""),
        ("::1", ""),
    ] {
        assert_eq!(group(ip), want, "{ip}");
    }
}

/// Port of `TestInboundOriginCap6to4SharesNativeIPv4Bucket`: a tunnel counts for the network it
/// ends at, and has no place where that network has none left.
#[tokio::test]
async fn tunnels_share_the_limit_of_the_network_they_end_at() {
    let public = [
        "/ip4/203.0.113.5/tcp/1",
        "/ip6/2002:cb00:7101::1/tcp/1",
        "/ip6/2002:cb00:ffff:1234::5/tcp/1",
        "/ip6/2001:0:4136:e378:8000:63bf:34ff:8efa/tcp/1",
        "/ip6/2001:0:101:101:8000:63bf:34ff:8efa/tcp/1",
    ];
    let private = [
        "/ip6/2002:0a00:0001::1/tcp/1",
        "/ip6/2001:0:4136:e378:8000:63bf:f5ff:fffe/tcp/1",
        "/ip6/2002:0a00:0002::1/tcp/1",
        "/ip6/2001:0:101:101:8000:63bf:f5ff:fffd/tcp/1",
    ];
    let loopback = [
        "/ip6/2002:7f00:0001::1/tcp/1",
        "/ip6/2002:7f00:0002::1/tcp/1",
        "/ip6/2001:0:4136:e378:8000:63bf:80ff:fffe/tcp/1",
    ];
    let elsewhere = [
        "/ip6/2002:cb01:7105::1/tcp/1",
        "/ip6/2001:0:4136:e378:8000:63bf:34fe:8efa/tcp/1",
        "/ip4/10.0.0.1/tcp/1",
        "/ip4/10.0.0.1/tcp/2",
        "/ip4/10.0.0.1/tcp/3",
    ];
    for same_network in [&public[..], &private, &loopback] {
        // 8 inbound slots, so 2 per origin.
        let srv = start_node(quiet(8)).await;
        let mut admitted = Vec::new();
        let (first, more) = same_network.split_at(2);
        for addr in first {
            admitted.push((addr, stream_from(&srv, addr)));
            let rw = &admitted.last().unwrap().1;
            let code = next_frame(rw).await.unwrap().code;
            assert_eq!(code, LIBP2P_HANDSHAKE_MSG, "{addr}");
        }
        for addr in more {
            let reason = disc_reason(&stream_from(&srv, addr)).await;
            assert_eq!(reason, Some(DiscReason::TOO_MANY_PEERS), "{addr}");
        }
        for addr in &elsewhere {
            admitted.push((addr, stream_from(&srv, addr)));
            let rw = &admitted.last().unwrap().1;
            let code = next_frame(rw).await.unwrap().code;
            assert_eq!(code, LIBP2P_HANDSHAKE_MSG, "{addr}");
        }
        srv.stop_server().await;
    }
}

/// Dead addresses in front of a live one do not use up the time for the dial.
#[tokio::test]
async fn a_dead_address_does_not_hold_up_the_live_one() {
    // The kernel accepts these connections and nothing ever answers on them.
    let silent = [
        std::net::TcpListener::bind("127.0.0.1:0").unwrap(),
        std::net::TcpListener::bind("127.0.0.1:0").unwrap(),
    ];
    let target = start_node(quiet(4)).await;
    let srv = start_node(quiet(4)).await;
    let mut info = AddrInfo {
        id: target.local_peer_id().unwrap(),
        addrs: target.listen_multiaddrs(),
    };
    for listener in &silent {
        let port = listener.local_addr().unwrap().port();
        let addr = format!("/ip4/127.0.0.1/tcp/{port}").parse().unwrap();
        info.addrs.insert(0, addr);
    }
    let started = Instant::now();
    srv.dial_peer(info).await.unwrap();
    assert!(started.elapsed() < Duration::from_secs(3));
    wait_for_peers(&srv, 1, Duration::from_secs(5)).await;
    srv.stop_server().await;
    target.stop_server().await;
}

/// Refused streams take up nothing on the connection, even if the remote never ends its side, and
/// every one of them is told why.
#[tokio::test]
async fn refused_streams_do_not_use_up_the_connection() {
    let srv = start_node(quiet(4)).await;
    let raw = RawHost::new().await;
    let adopted = raw.open(&srv).await;
    raw.shake(&adopted).await;
    wait_for_peers(&srv, 1, WAIT).await;
    let handles = srv.handles.read().clone().unwrap();
    let ours = handles.transport.server.session(&raw.pid).unwrap();
    ours.identified().await;

    let mut held = Vec::new();
    for _ in 0..200 {
        let refused = raw.open(&srv).await;
        let reason = disc_reason(&refused).await;
        assert_eq!(reason, Some(DiscReason::ALREADY_CONNECTED));
        held.push(refused);
    }
    eventually("only the adopted stream is left", || {
        ours.yamux().active_streams() == 1
    })
    .await;
    assert!(ours.ping().await.is_ok());
    srv.stop_server().await;
}
