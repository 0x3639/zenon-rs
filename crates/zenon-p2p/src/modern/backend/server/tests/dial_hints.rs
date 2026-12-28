//! Hints are dialed like configured peers, but never trusted like them (go-zenon-v1 #120). The
//! names in the comments are those of `internal/p2p/libp2p/{libp2p_test,maintain_hints_test}.go`.

use super::*;

/// The ID of some node. Others than those of secp256k1 keys are never dialed.
pub(super) fn node_pid() -> ModernPeerId {
    peer_id_from_ecdsa(&generate_key())
}

/// `peer` at an address where nobody listens.
pub(super) fn unreachable(peer: ModernPeerId) -> AddrInfo {
    let port = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addrs = vec![socket_to_multiaddr(port.local_addr().unwrap())];
    AddrInfo { id: peer, addrs }
}

fn info(srv: &ModernBackend) -> AddrInfo {
    AddrInfo {
        id: srv.local_peer_id().unwrap(),
        addrs: srv.listen_multiaddrs(),
    }
}

/// For a node with hints that wants 2 of its 6 peers to be outbound: so 4 may be inbound, 2 of them
/// from one origin.
fn config_with(hints: Vec<AddrInfo>, bootstrap_peers: Vec<AddrInfo>) -> ModernBackendConfig {
    ModernBackendConfig {
        dial_hints: hints,
        bootstrap_peers,
        max_peers: 6,
        min_connected_peers: 2,
        ..Default::default()
    }
}

async fn node_with(hints: Vec<AddrInfo>, bootstrap_peers: Vec<AddrInfo>) -> Arc<ModernBackend> {
    start_node(config_with(hints, bootstrap_peers)).await
}

fn hinted(srv: &ModernBackend) -> Vec<ModernPeerId> {
    srv.peer_mu.read().dial_hints.peers()
}

/// Whether the only peer is `other`, reached by a dial to its first address.
fn dialed_only(srv: &ModernBackend, other: &AddrInfo) -> bool {
    let table = srv.peer_mu.read();
    let peer = table.peer_map.get(&other.id.to_string());
    let reached = |p: &Arc<ModernPeer>| !p.inbound && p.origin_addr.as_ref() == other.addrs.first();
    table.peer_map.len() == 1 && peer.is_some_and(reached)
}

pub(super) async fn dials_over(srv: &ModernBackend) {
    eventually("the dials are over", || {
        srv.peer_mu.read().dialing.is_empty()
    })
    .await;
}

/// Those whose last dial failed.
pub(super) fn failed(srv: &ModernBackend) -> Vec<String> {
    let mut peers: Vec<String> = srv.backoff_mu.lock().keys().cloned().collect();
    peers.sort_unstable();
    peers
}

/// Lets every failed peer be dialed again.
pub(super) fn after_backoff(srv: &ModernBackend) {
    srv.backoff_mu.lock().clear();
}

/// Whether an identity at a public address gets to the handshake after two others from there.
async fn admitted_from_full_origin(srv: &Arc<ModernBackend>, peer: &ModernPeerId) -> bool {
    let origin = "/ip4/203.0.113.5/tcp/1";
    let fillers = [stream_from(srv, origin), stream_from(srv, origin)];
    for rw in &fillers {
        assert_eq!(next_frame(rw).await.unwrap().code, LIBP2P_HANDSHAKE_MSG);
    }
    let rw = stream_of(srv, peer.clone(), origin);
    let mut first = next_frame(&rw).await.unwrap();
    for rw in fillers.iter().chain([&rw]) {
        rw.reset_and_drop().await;
    }
    drop((fillers, rw));
    eventually("the handshakes are over", || {
        srv.peer_mu.read().inbound_handshaking.is_empty()
    })
    .await;
    match first.code {
        LIBP2P_HANDSHAKE_MSG => true,
        LIBP2P_DISC_MSG => {
            let reason = crate::peer_error::decode_disc_reason(&first.read_all()).unwrap();
            assert_eq!(reason, DiscReason::TOO_MANY_PEERS);
            false
        }
        code => panic!("unexpected code {code}"),
    }
}

/// Port of `TestLibp2pDialHintsDialedButNotOriginCapExempt`: whoever gets into the hints, by being
/// a peer of the legacy network or by a discovery record, gains nothing for its own connections.
#[tokio::test]
async fn hints_are_dialed_but_not_exempt() {
    let live = start_node(quiet(4)).await;
    let (hint, configured) = (unreachable(node_pid()), unreachable(node_pid()));
    let srv = node_with(
        vec![info(&live), unreachable(hint.id.clone())],
        vec![configured.clone()],
    )
    .await;
    eventually("the hint is dialed", || dialed_only(&srv, &info(&live))).await;
    // A hint that was good is not needed any longer.
    assert_eq!(hinted(&srv), std::slice::from_ref(&hint.id));

    for hint in [&hint.id, &info(&live).id] {
        let group =
            srv.inbound_origin_group(hint, Some(&"/ip4/203.0.113.5/tcp/1".parse().unwrap()));
        assert_eq!(group, "4:203.0");
    }
    assert!(!admitted_from_full_origin(&srv, &hint.id).await);
    assert!(admitted_from_full_origin(&srv, &configured.id).await);
    srv.stop_server().await;
    live.stop_server().await;
}

/// Port of `TestLibp2pStaleBootstrapAddrMergedWithLiveHint`: a hint helps to find a configured
/// peer that has moved, which stays exempt.
#[tokio::test]
async fn a_hint_leads_to_a_configured_peer_that_moved() {
    for by_hint in [true, false] {
        let moved = start_node(quiet(4)).await;
        let info = info(&moved);
        let mut configured = vec![unreachable(info.id.clone())];
        let mut hints = Vec::new();
        // The new address may be a second entry of the configuration as well.
        let known_by = if by_hint { &mut hints } else { &mut configured };
        known_by.push(info.clone());
        let srv = node_with(hints, configured).await;
        eventually("the peer is found", || dialed_only(&srv, &info)).await;
        assert_eq!(failed(&srv), [""; 0], "it took more than one dial");
        moved.stop_server().await;
        wait_for_peer_gone(&srv, &info.id, WAIT).await;
        assert!(admitted_from_full_origin(&srv, &info.id).await);
        srv.stop_server().await;
    }
}

/// The first part of `TestLibp2pDialHintsBoundedExpiringAndShareBudgetWithPeerDB`.
#[tokio::test]
async fn hints_are_bounded() {
    let peers: Vec<ModernPeerId> = (0..8).map(|_| node_pid()).collect();
    let mut hints: Vec<AddrInfo> = peers.iter().cloned().map(unreachable).collect();
    // Further addresses of a peer do not count as further peers.
    hints.insert(1, unreachable(peers[0].clone()));
    let ids = |range: std::ops::Range<usize>| {
        let mut ids: Vec<String> = peers[range].iter().map(|p| p.to_string()).collect();
        ids.sort_unstable();
        ids
    };
    // 0 means the default of 16.
    for (min_connected_peers, first, second) in [(2, 0..2, 0..4), (0, 0..6, 0..6)] {
        let srv = start_node(ModernBackendConfig {
            min_connected_peers,
            ..config_with(hints.clone(), Vec::new())
        })
        .await;
        // As many as there can be peers are kept, as many as are wanted are dialed at the start.
        assert_eq!(hinted(&srv), peers[..6]);
        dials_over(&srv).await;
        assert_eq!(failed(&srv), ids(first));
        // Then those that did not just fail.
        srv.maintain_peers(&mut VecDeque::new());
        dials_over(&srv).await;
        assert_eq!(failed(&srv), ids(second));
        srv.stop_server().await;
    }
}

/// Its last part. The time to live counts from the start, and zero means the default.
#[tokio::test]
async fn hints_expire_by_themselves() {
    let go = (Duration::from_secs(600), Duration::from_secs(5));
    assert_eq!((DIAL_HINT_TTL, REFRESH_PEERS_INTERVAL), go);
    let ttls = [
        (Duration::from_nanos(1), false),
        (Duration::ZERO, true),
        (Duration::MAX, true),
    ];
    for (dial_hint_ttl, kept) in ttls {
        let srv = start_node(ModernBackendConfig {
            dial_hints: vec![unreachable(node_pid())],
            dial_hint_ttl,
            ..quiet(4)
        })
        .await;
        srv.maintain_peers(&mut VecDeque::new());
        assert_eq!(hinted(&srv).is_empty(), !kept);
        srv.stop_server().await;
    }
}

/// Configured peers come first, and both together are no more than there are peers missing.
#[tokio::test]
async fn configured_peers_are_dialed_before_hints() {
    let configured: Vec<AddrInfo> = (0..3).map(|_| unreachable(node_pid())).collect();
    let hint = unreachable(node_pid());
    let srv = node_with(vec![hint.clone()], configured.clone()).await;
    dials_over(&srv).await;
    assert_eq!(failed(&srv).len(), 4, "a start dials all of them");
    let id = |peer: &AddrInfo| peer.id.to_string();

    after_backoff(&srv);
    srv.maintain_peers(&mut VecDeque::new());
    dials_over(&srv).await;
    let mut want = [id(&configured[0]), id(&configured[1])];
    want.sort_unstable();
    assert_eq!(failed(&srv), want);
    srv.maintain_peers(&mut VecDeque::new());
    dials_over(&srv).await;
    assert_eq!(failed(&srv).len(), 4);
    srv.stop_server().await;
}

/// Port of `TestLibp2pMaintainRetriesDelayedHintDespiteInboundOccupancy`: a hint is tried again,
/// however many peers have dialed us, and also at the address on record
/// (`TestLibp2pMaintainMergesPeerDBAddrsIntoHintDial`).
#[tokio::test]
async fn a_hint_is_tried_again_at_every_address() {
    let late = start_node(quiet(4)).await;
    let info = info(&late);
    let dir = ScratchDir::new("p2pa-dial-hints").unwrap();
    let srv = start_node(ModernBackendConfig {
        dial_hints: vec![unreachable(info.id.clone())],
        max_peers: 10,
        min_connected_peers: 2,
        peerstore_dir: dir.path().join("peerdb").to_string_lossy().into_owned(),
        ..Default::default()
    })
    .await;
    dials_over(&srv).await;
    assert_eq!(failed(&srv), [info.id.to_string()]);
    let inbound = [RawHost::new().await, RawHost::new().await];
    let mut streams = Vec::new();
    for raw in &inbound {
        let rw = raw.open(&srv).await;
        raw.shake(&rw).await;
        streams.push(rw);
    }
    wait_for_peers(&srv, 2, WAIT).await;

    let db = srv.peerdb().unwrap();
    db.record_connected(&info.id, &info.addrs, info.addrs.first());
    after_backoff(&srv);
    srv.maintain_peers(&mut VecDeque::new());
    let found = || {
        let table = srv.peer_mu.read();
        let peer = table.peer_map.get(&info.id.to_string());
        peer.is_some_and(|p| !p.inbound)
    };
    eventually("the hint is found", found).await;
    srv.stop_server().await;
    late.stop_server().await;
}

/// Port of `TestLibp2pDialHintKeptWhenDialRidesInboundConn`: only a connection that we dialed
/// shows that the address is good.
#[tokio::test]
async fn a_hint_is_kept_until_its_address_is_proven() {
    let raw = RawHost::new().await;
    let srv = start_node(ModernBackendConfig {
        dial_hints: vec![raw.info()],
        ..quiet(4)
    })
    .await;
    let (ip, port) = parse_multiaddr_ip_port(&srv.listen_multiaddrs()[0]).unwrap();
    let us = srv.local_peer_id().unwrap();
    let addr = SocketAddr::new(ip, port);
    raw.host.dial(addr, Some(&us)).await.unwrap();
    let transport = Arc::clone(&srv.handles.read().clone().unwrap().transport);
    eventually("connected", || transport.is_connected(&raw.pid)).await;

    for proven in [false, true] {
        let dial = tokio::spawn({
            let (srv, info) = (Arc::clone(&srv), raw.info());
            async move { srv.dial_peer(info).await }
        });
        let rw = raw.accept().await;
        raw.shake(&rw).await;
        dial.await.unwrap().unwrap();
        assert_eq!(srv.peer_count(), 1);
        assert_eq!(hinted(&srv).is_empty(), proven);
        raw.hang_up(&srv).await;
        wait_for_peer_gone(&srv, &raw.pid, WAIT).await;
    }
    srv.stop_server().await;
}

/// Neither the Kademlia table nor we ourselves are given a hint.
#[tokio::test]
async fn hints_stay_out_of_the_kademlia_table() {
    let key = generate_key();
    let (hint, configured) = (unreachable(node_pid()), unreachable(node_pid()));
    let srv = start_node(ModernBackendConfig {
        private_key: Some(key.clone()),
        dial_hints: vec![unreachable(peer_id_from_ecdsa(&key)), hint.clone()],
        bootstrap_peers: vec![configured.clone()],
        discovery: true,
        ..quiet(4)
    })
    .await;
    assert_eq!(hinted(&srv), [hint.id]);
    let transport = Arc::clone(&srv.handles.read().clone().unwrap().transport);
    let known: Vec<_> = transport.list_kad_peers();
    let known: Vec<_> = known.into_iter().map(|(id, _)| id).collect();
    assert_eq!(known, [configured.id]);
    srv.stop_server().await;
}

/// `parsePeerAddrList` skips our own entry, which a list shared by several nodes has.
#[tokio::test]
async fn our_own_entry_is_no_bootstrap_peer() {
    let (key, other) = (generate_key(), unreachable(node_pid()));
    let own = unreachable(peer_id_from_ecdsa(&key));
    let srv = start_node(ModernBackendConfig {
        private_key: Some(key),
        no_dial: true,
        discovery: true,
        ..config_with(Vec::new(), vec![own.clone(), other.clone()])
    })
    .await;
    assert_eq!(srv.dial_targets(), (vec![other.clone()], Vec::new()));
    let transport = Arc::clone(&srv.handles.read().clone().unwrap().transport);
    assert_eq!(transport.list_kad_peers(), [(other.id, other.addrs)]);
    let origin = "/ip4/203.0.113.5/tcp/1".parse().unwrap();
    let group = srv.inbound_origin_group(&own.id, Some(&origin));
    assert_eq!(group, "4:203.0", "not exempt");
    srv.stop_server().await;
}
