//! [`ModernServer`] transport tests: loopback protocol suite, peer/IP/Kademlia caps, accept-error
//! retry, half-closed peers, progressive `/znn/eth/1` allocation, and `GoAway` flush.

use std::sync::atomic::{AtomicBool, Ordering};

use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

use super::*;

#[tokio::test]
async fn modern_server_full_loopback_secp256k1_and_ed25519() {
    let srv_id = ModernIdentity::generate_secp256k1().unwrap();
    let cli_id = ModernIdentity::generate_ed25519().unwrap();
    let kad_seed_peer = ModernIdentity::generate_secp256k1().unwrap().peer_id();
    let kad_seed_addr = encode_tcp_multiaddr("127.0.0.1:44444".parse().unwrap());

    let server = ModernServer::bind(
        "127.0.0.1:0".parse().unwrap(),
        srv_id.clone(),
        ModernConfig::default(),
    )
    .await
    .unwrap();
    server.add_kad_peer(kad_seed_peer.clone(), vec![kad_seed_addr]);

    let client = ModernServer::bind(
        "127.0.0.1:0".parse().unwrap(),
        cli_id.clone(),
        ModernConfig::default(),
    )
    .await
    .unwrap();

    let session = client
        .dial(server.listen_addr(), Some(server.local_peer_id()))
        .await
        .unwrap();
    assert_eq!(session.remote_peer_id(), server.local_peer_id());

    // 1. Identify
    let id_info = session.identify().await.unwrap();
    assert_eq!(id_info.protocol_version, "", "go-zenon-v1 sets none");
    assert_eq!(id_info.agent_version, ZENON_P2P_A_AGENT_VERSION);
    assert_eq!(
        id_info.decode_public_key().unwrap().to_peer_id(),
        *server.local_peer_id()
    );

    // 2. Ping
    let rtt = session.ping().await.unwrap();
    assert!(rtt < Duration::from_secs(5));

    // 3. Kademlia FIND_NODE
    let found = session.find_node(kad_seed_peer.as_bytes()).await.unwrap();
    assert!(found.iter().any(|p| p.peer_id == kad_seed_peer));

    // 4. `/znn/eth/1` > 256 KiB payload roundtrip (proves Yamux WindowUpdate + eth framing).
    let big_payload: Vec<u8> = (0..(512 * 1024)).map(|i| (i * 17 + 3) as u8).collect();
    let expected_big = big_payload.clone();

    let eth_srv = tokio::spawn(async move {
        let mut inc = server.accept_eth_stream().await.expect("inbound eth");
        assert_eq!(*inc.session.remote_peer_id(), cli_id.peer_id());
        let (code, data) = inc.stream.read_msg().await.unwrap();
        assert_eq!(code, 0x07);
        assert_eq!(data, expected_big);
        inc.stream.write_msg(0x08, &data).await.unwrap();
        inc.stream.shutdown().await.unwrap();
        server
    });

    let mut eth_cli = session.open_eth_stream().await.unwrap();
    eth_cli.write_msg(0x07, &big_payload).await.unwrap();
    let (reply_code, reply_data) = eth_cli.read_msg().await.unwrap();
    assert_eq!(reply_code, 0x08);
    assert_eq!(reply_data, big_payload);
    eth_cli.shutdown().await.unwrap();

    let server = eth_srv.await.unwrap();
    session.close().await;
    client.stop().await;
    server.stop().await;
}

async fn bind(identity: ModernIdentity, config: ModernConfig) -> ModernServer {
    ModernServer::bind("127.0.0.1:0".parse().unwrap(), identity, config)
        .await
        .unwrap()
}

fn ed() -> ModernIdentity {
    ModernIdentity::generate_ed25519().unwrap()
}

async fn wait_until(desc: &str, mut cond: impl FnMut() -> bool) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while !cond() {
        assert!(tokio::time::Instant::now() < deadline, "timed out: {desc}");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

/// Carry-over: inbound sessions beyond `max_peers` are refused, the admitted peer survives.
#[tokio::test]
async fn inbound_max_peers_refuses_extra_peer() {
    let server = bind(
        ed(),
        ModernConfig {
            max_peers: 1,
            ..ModernConfig::default()
        },
    )
    .await;
    let a = bind(ed(), ModernConfig::default()).await;
    let b = bind(ed(), ModernConfig::default()).await;
    let sa = a
        .dial(server.listen_addr(), Some(server.local_peer_id()))
        .await
        .unwrap();
    wait_until("server admits A", || server.peer_count() == 1).await;
    let b_res = b
        .dial(server.listen_addr(), Some(server.local_peer_id()))
        .await;
    if let Ok(sb) = b_res {
        wait_until("refused session closes", || sb.is_closed()).await;
    }
    assert_eq!(server.peer_count(), 1);
    assert!(server.is_connected(a.local_peer_id()));
    assert!(!server.is_connected(b.local_peer_id()));
    assert!(sa.ping().await.is_ok(), "admitted peer must keep working");
    a.stop().await;
    b.stop().await;
    server.stop().await;
}

/// Carry-over: `dial()` enforces `max_peers` and closes a session it displaces cleanly.
#[tokio::test]
async fn dial_enforces_max_peers_and_connections_per_peer() {
    let dialer = bind(
        ed(),
        ModernConfig {
            max_peers: 1,
            ..ModernConfig::default()
        },
    )
    .await;
    let t1 = bind(ed(), ModernConfig::default()).await;
    let t2 = bind(ed(), ModernConfig::default()).await;

    // One peer may have 8 connections, as in go-libp2p. The next one is refused; those in use
    // stay.
    let mut sessions = Vec::new();
    for _ in 0..8 {
        let dial = dialer.dial(t1.listen_addr(), Some(t1.local_peer_id()));
        sessions.push(dial.await.unwrap());
    }
    let ninth = dialer.dial(t1.listen_addr(), None).await;
    assert!(matches!(ninth, Err(ModernError::TooManyConnections)));
    // When we know who it is, we do not even try: nobody answers here.
    let silent = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let ninth = dialer.dial(silent.local_addr().unwrap(), Some(t1.local_peer_id()));
    assert!(matches!(ninth.await, Err(ModernError::TooManyConnections)));
    for session in &sessions {
        assert!(session.ping().await.is_ok());
    }
    assert_eq!(dialer.sessions(t1.local_peer_id()).len(), 8);

    // A second distinct peer exceeds max_peers = 1.
    let err = match dialer
        .dial(t2.listen_addr(), Some(t2.local_peer_id()))
        .await
    {
        Ok(_) => panic!("dial beyond max_peers must fail"),
        Err(e) => e,
    };
    assert!(matches!(err, ModernError::MaxPeers), "{err}");
    assert_eq!(dialer.peer_count(), 1);
    assert!(!dialer.is_connected(t2.local_peer_id()));
    dialer.stop().await;
    t1.stop().await;
    t2.stop().await;
}

/// The connections of a peer count from when it has proved who it is, before it has agreed on a
/// multiplexer (`connectionScope.SetPeer` in go-libp2p's upgrader).
#[tokio::test]
async fn connections_of_a_peer_count_before_they_are_ready() {
    let node = bind(ed(), ModernConfig::default()).await;
    let (peer, other) = (ed(), ed());
    let connect = |identity: &ModernIdentity| {
        let (identity, to) = (identity.clone(), node.listen_addr());
        async move {
            let mut tcp = TcpStream::connect(to).await.unwrap();
            let noise = dialer_select(&mut tcp, &[NOISE_PROTOCOL_ID]).await;
            noise.unwrap();
            let secured = noise::handshake_initiator(tcp, &identity, None).await;
            secured.unwrap().stream
        }
    };
    let mut held = Vec::new();
    for _ in 0..MAX_SESSIONS_PER_PEER {
        let mut stream = connect(&peer).await;
        // The node has greeted us, so it has counted the connection.
        stream.read_exact(&mut [0; 20]).await.unwrap();
        held.push(stream);
    }
    let mut one_more = connect(&peer).await;
    let refused = dialer_select(&mut one_more, &[YAMUX_PROTOCOL_ID]).await;
    assert!(matches!(refused, Err(MultistreamError::Io(_))));
    let mut stream = connect(&other).await;
    let agreed = dialer_select(&mut stream, &[YAMUX_PROTOCOL_ID]).await;
    assert_eq!(agreed.unwrap(), YAMUX_PROTOCOL_ID);

    held.pop();
    wait_until("the place is free", || {
        node.shared.conn_limiter.pending_inbound() == 0
            && node.shared.conn_limiter.open_with_peer(&peer.peer_id()) == 7
    })
    .await;
    let mut stream = connect(&peer).await;
    let agreed = dialer_select(&mut stream, &[YAMUX_PROTOCOL_ID]).await;
    assert_eq!(agreed.unwrap(), YAMUX_PROTOCOL_ID);
    node.stop().await;
}

/// Listener that reports every connection as coming from `from`: loopback addresses are exempt from
/// the connection limits.
struct ListenerFrom {
    inner: TcpListener,
    from: IpAddr,
}

impl InboundListener for ListenerFrom {
    async fn accept_conn(&mut self) -> io::Result<(TcpStream, SocketAddr)> {
        let (tcp, addr) = self.inner.accept().await?;
        Ok((tcp, SocketAddr::new(self.from, addr.port())))
    }
}

async fn bind_from(from: &str, config: ModernConfig) -> ModernServer {
    let inner = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = inner.local_addr().unwrap();
    let from = from.parse().unwrap();
    ModernServer::start(ListenerFrom { inner, from }, addr, ed(), config, None)
}

/// Whether the server hung up on a client that says nothing.
async fn is_refused(tcp: &mut TcpStream) -> bool {
    let mut buf = [0u8; 1];
    let read = tokio::io::AsyncReadExt::read(tcp, &mut buf);
    let read = tokio::time::timeout(Duration::from_millis(200), read).await;
    matches!(read, Ok(Ok(0) | Err(_)))
}

/// Carry-over: concurrent inbound handshakes from one IP are capped, at 8 as in go-libp2p. An
/// IPv6 neighbour in the same /56 counts as the same IP.
#[tokio::test]
async fn inbound_per_ip_cap_drops_excess_concurrent_handshakes() {
    for from in ["203.0.113.7", "2001:db8:1:200::1"] {
        let config = ModernConfig {
            handshake_timeout: Duration::from_millis(800),
            ..ModernConfig::default()
        };
        let server = bind_from(from, config).await;
        // Raw TCP clients that never speak multistream occupy every slot.
        let mut stallers = Vec::new();
        for _ in 0..8 {
            stallers.push(TcpStream::connect(server.listen_addr()).await.unwrap());
        }
        for tcp in stallers.iter_mut().take(1) {
            assert!(!is_refused(tcp).await, "{from}: refused within the limit");
        }
        let c = bind(ed(), ModernConfig::default()).await;
        let started = std::time::Instant::now();
        let refused = c
            .dial(server.listen_addr(), Some(server.local_peer_id()))
            .await;
        assert!(
            refused.is_err(),
            "{from}: a ninth handshake must be dropped"
        );
        assert!(
            started.elapsed() < Duration::from_millis(400),
            "refusal must be immediate, not a handshake timeout"
        );
        // Once the stallers' handshakes time out the slots free up.
        for tcp in &mut stallers {
            let end = tokio::io::AsyncReadExt::read_to_end(tcp, &mut Vec::new()).await;
            assert_eq!(end.unwrap_err().kind(), io::ErrorKind::ConnectionReset);
        }
        c.dial(server.listen_addr(), Some(server.local_peer_id()))
            .await
            .expect("dial after the per-IP slots free up");
        c.stop().await;
        server.stop().await;
    }
}

/// Established connections count too, until they end. Only handshakes used to.
#[tokio::test]
async fn inbound_per_ip_cap_counts_established_connections() {
    let server = bind_from("203.0.113.7", ModernConfig::default()).await;
    let mut clients = Vec::new();
    for _ in 0..8 {
        let c = bind(ed(), ModernConfig::default()).await;
        c.dial(server.listen_addr(), Some(server.local_peer_id()))
            .await
            .unwrap();
        clients.push(c);
    }
    wait_until("eight peers", || server.peer_count() == 8).await;
    let late = bind(ed(), ModernConfig::default()).await;
    let refused = late
        .dial(server.listen_addr(), Some(server.local_peer_id()))
        .await;
    assert!(refused.is_err(), "a ninth connection must be refused");

    clients.pop().unwrap().stop().await;
    wait_until("one leaves", || server.peer_count() == 7).await;
    wait_until("its place is free", || {
        server.shared.conn_limiter.open_with("203.0.113.7") == 7
    })
    .await;
    late.dial(server.listen_addr(), Some(server.local_peer_id()))
        .await
        .expect("the free place is available");
    server.stop().await;
}

/// Silent clients from many addresses share one limit of 32 handshakes in progress on a small
/// machine. It leaves alone who has proved its identity, connected or not.
#[tokio::test]
async fn handshakes_in_progress_are_capped_over_all_addresses() {
    let server = bind(ed(), small()).await;
    let c = bind(ed(), ModernConfig::default()).await;
    let session = c
        .dial(server.listen_addr(), Some(server.local_peer_id()))
        .await
        .unwrap();
    // These end the Noise handshake and do not go on to Yamux.
    let mut secured = Vec::new();
    for _ in 0..4 {
        let mut tcp = TcpStream::connect(server.listen_addr()).await.unwrap();
        dialer_select(&mut tcp, &[NOISE_PROTOCOL_ID]).await.unwrap();
        let shake = noise::handshake_initiator(tcp, &ed(), None).await;
        secured.push(shake.unwrap());
    }
    wait_until("the server knows them all", || {
        server.shared.conn_limiter.pending_inbound() == 0
    })
    .await;
    let mut stallers = Vec::new();
    for _ in 0..32 {
        stallers.push(TcpStream::connect(server.listen_addr()).await.unwrap());
    }
    assert!(!is_refused(&mut stallers[31]).await);
    let mut late = TcpStream::connect(server.listen_addr()).await.unwrap();
    assert!(is_refused(&mut late).await, "a 33rd handshake");
    session.ping().await.unwrap();

    drop(stallers);
    let d = bind(ed(), ModernConfig::default()).await;
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while d
        .dial(server.listen_addr(), Some(server.local_peer_id()))
        .await
        .is_err()
    {
        assert!(std::time::Instant::now() < deadline, "no slot was freed");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    server.stop().await;
}

/// The routing table takes in 16 peers for each number of leading bits that their keys have in common
/// with ours, and once there are so many it stays with them: strangers push nobody out. Which of 300
/// peers get in, and the order they are dialed in (`ListPeers`), is printed by go-libp2p-kbucket
/// v0.9.0, with the SHA-256 of their names as keys.
#[tokio::test]
async fn the_kademlia_table_takes_who_go_libp2p_kbucket_takes() {
    use sha2::{Digest as _, Sha256};
    let key = |name: &str| ModernIdentity::Ed25519(Sha256::digest(name).into());
    let node = bind(key("node"), ModernConfig::default()).await;
    let mut names = HashMap::new();
    for i in 0..300 {
        let id = key(&i.to_string()).peer_id();
        node.add_kad_peer(id.clone(), Vec::new());
        names.insert(id, i);
    }
    let taken: Vec<i32> = node.known_peers().iter().map(|id| names[id]).collect();
    let want = [
        32, 31, 30, 28, 27, 26, 25, 24, 23, 20, 18, 17, 10, 8, 6, 4, 68, 65, 64, 54, 51, 45, 44,
        37, 22, 21, 11, 5, 3, 2, 1, 0, 103, 100, 90, 70, 67, 66, 62, 60, 58, 43, 34, 15, 14, 13,
        12, 9, 195, 190, 141, 139, 137, 114, 112, 104, 87, 57, 50, 42, 38, 29, 19, 7, 278, 272,
        262, 245, 239, 199, 171, 160, 115, 108, 71, 40, 35, 33, 16,
    ];
    assert_eq!(taken, want);
    node.stop().await;
}

/// Whom a refresh looks for: ourselves, and for each number of leading bits that keys have in common
/// with ours somebody with so many, unless there has been a lookup for one in the last 10 minutes. Where
/// we know nobody it is not worth much to go on. Printed by go-libp2p-kad-dht v0.43.1
/// (`RtRefreshManager.doRefresh`), with DHT servers that have so many bits in common.
#[tokio::test]
async fn a_refresh_looks_for_ourselves_and_at_every_distance() {
    for (servers, want) in [
        (vec![3], vec![0, 1, 2]),
        (vec![0, 1, 2], vec![0, 1, 2]),
        (vec![0, 1, 5], vec![0, 1, 2, 3, 4, 5]),
        (vec![0, 8], vec![0, 1, 2, 3, 4]),
        (vec![8], vec![0, 1, 2]),
    ] {
        let node = bind(ed(), ModernConfig::default()).await;
        let own = node.local_peer_id().as_bytes().to_vec();
        let bits = |key: &[u8]| {
            let distance = kad_distance(&own, key);
            u128::from_be_bytes(distance[..16].try_into().unwrap()).leading_zeros()
        };
        let noted = Arc::new(Mutex::new(Vec::new()));
        for n in &servers {
            let mut keys = std::iter::repeat_with(ed);
            let key = keys.find(|key| bits(key.peer_id().as_bytes()) == *n);
            let does = Dht::Notes(Arc::clone(&noted));
            dht_server(&node, does, &key.unwrap(), node.listen_addr()).await;
        }
        let all = || node.kad_peers().len() == servers.len();
        wait_until("they are servers", all).await;
        noted.lock().clear();
        // Every server is asked for the same.
        let asked = async |now: Instant| {
            node.refresh_kad_table(now).await;
            let mut noted = std::mem::take(&mut *noted.lock());
            noted.dedup();
            let (ours, others) = noted.split_first().unwrap();
            assert_eq!(*ours, own);
            others.iter().map(|key| bits(key)).collect::<Vec<u32>>()
        };
        let start = Instant::now();
        assert_eq!(asked(start).await, want, "{servers:?}");
        let ten_minutes = Duration::from_secs(600);
        assert!(asked(start + ten_minutes).await.is_empty(), "{servers:?}");
        let later = Instant::now() + ten_minutes;
        assert_eq!(asked(later + Duration::from_millis(1)).await, want);
        node.stop().await;
    }
}

/// Who has not answered in time leaves the routing table (`RtRefreshManager.pingAndEvictPeers`), also
/// while strangers have all names looked up that may be at once, and one of the peer has to wait. With
/// such a name they could keep a dead peer in the table otherwise.
#[tokio::test]
async fn a_name_without_a_turn_keeps_nobody_in_the_routing_table() {
    let config = ModernConfig {
        // Before the lookup is over.
        handshake_timeout: Duration::from_secs(5),
        ..ModernConfig::default()
    };
    let node = bind(ed(), config).await;
    let gone = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let dead = encode_tcp_multiaddr(gone.local_addr().unwrap());
    drop(gone);
    let name = "/dns4/example.org/tcp/7".parse::<Multiaddr>().unwrap();
    let add = || {
        node.add_kad_peer(ed().peer_id(), vec![name.to_vec()]);
        node.add_kad_peer(ed().peer_id(), vec![dead.clone(), name.to_vec()]);
        assert_eq!(node.kad_peers().len(), 2);
    };
    let slots = node.shared.name_slots.acquire_many(dialer::NAMES as u32);
    let _slots = slots.await;
    tokio::time::pause();
    add();
    node.check_kad_peers(Instant::now()).await;
    assert!(node.kad_peers().is_empty());
    add();
    node.kad_lookup(b"any key").await;
    assert!(node.kad_peers().is_empty());
    node.stop().await;
}

/// With crafted ids a stranger can make the search for a random key long. Meanwhile the routing table
/// is free and the thread of the runtime has time for others, and a server that stops waits for no key
/// and looks for no more.
#[test]
fn a_refresh_looks_for_keys_beside_everything_else() {
    let mut runtime = tokio::runtime::Builder::new_current_thread();
    let runtime = runtime.enable_all().max_blocking_threads(1).build();
    runtime.unwrap().block_on(async {
        let node = Arc::new(bind(ed(), ModernConfig::default()).await);
        // Nothing gets done on the other thread until we say so.
        let (free, busy) = std::sync::mpsc::channel::<()>();
        tokio::task::spawn_blocking(move || busy.recv());
        let refresh = || {
            let node = Arc::clone(&node);
            tokio::spawn(async move { node.refresh_kad_table(Instant::now()).await })
        };
        let searches = refresh();
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(!searches.is_finished());
        assert!(node.shared.kad_table.try_write().is_some());

        node.stop().await;
        for refresh in [searches, refresh()] {
            let over = tokio::time::timeout(Duration::from_secs(5), refresh).await;
            over.expect("it waits for no key").unwrap();
        }
        let users = Arc::strong_count(&node.shared);
        assert_eq!(node.random_kad_key(0).await, None);
        assert!(Arc::strong_count(&node.shared) <= users, "no search begins");
        drop(free);
    });
}

/// The search for a random key ends with the server.
#[test]
fn a_stop_ends_the_search_for_a_key() {
    let (begins, mut has_begun) = mpsc::unbounded_channel();
    let mut runtime = tokio::runtime::Builder::new_current_thread();
    let runtime = runtime.enable_all().max_blocking_threads(1);
    let runtime = runtime.on_thread_start(move || begins.send(()).unwrap());
    let runtime = runtime.build().unwrap();
    let limit = Duration::from_secs(5);
    let (found, thread) = runtime.block_on(async {
        let node = Arc::new(bind(ed(), ModernConfig::default()).await);
        assert!(has_begun.try_recv().is_err(), "the search needs the thread");
        // More bits than there are.
        let search = tokio::spawn({
            let node = Arc::clone(&node);
            async move { node.random_kad_key(257).await }
        });
        let begun = tokio::time::timeout(limit, has_begun.recv()).await;
        begun.expect("the search begins").unwrap();
        assert!(!search.is_finished());
        node.stop().await;
        let thread = tokio::task::spawn_blocking(|| ());
        let found = tokio::time::timeout(limit, search).await;
        (found, tokio::time::timeout(limit, thread).await)
    });
    // Does not wait for a search that goes on.
    runtime.shutdown_background();
    assert_eq!(found.expect("nobody waits for it").unwrap(), None);
    thread.expect("the thread is free again").unwrap();
}

/// A DHT server stays in the routing table only as long as it answers. Who has not done so for long,
/// or never has, is asked (`pingAndEvictPeers`, `queryPeer`).
#[tokio::test]
async fn dht_servers_that_do_not_answer_leave_the_routing_table() {
    let node = bind(ed(), ModernConfig::default()).await;
    let no_server = ModernConfig {
        enable_kad: false,
        ..ModernConfig::default()
    };
    let answers = bind(ed(), ModernConfig::default()).await;
    let refuses = bind(ed(), no_server).await;
    let gone = bind(ed(), ModernConfig::default()).await;
    for server in [&answers, &refuses, &gone] {
        let at = encode_tcp_multiaddr(server.listen_addr());
        node.add_kad_peer(server.local_peer_id().clone(), vec![at]);
    }
    gone.stop().await;
    let table = || -> Vec<ModernPeerId> {
        let peers = node.kad_peers().into_iter();
        peers.map(|peer| peer.peer_id).collect()
    };
    let start = Instant::now();
    node.check_kad_peers(start).await;
    let id = answers.local_peer_id();
    assert_eq!(table(), std::slice::from_ref(id));

    // It has answered just now, so it is not asked again for a while.
    answers.stop().await;
    wait_until("the peer is gone", || !node.is_connected(id)).await;
    node.check_kad_peers(start + KAD_SILENCE).await;
    assert_eq!(table(), std::slice::from_ref(id));
    node.check_kad_peers(Instant::now() + KAD_SILENCE + Duration::from_millis(1))
        .await;
    assert!(table().is_empty());

    let at = encode_tcp_multiaddr(refuses.listen_addr());
    node.add_kad_peer(refuses.local_peer_id().clone(), vec![at]);
    node.kad_lookup(b"any key").await;
    assert!(table().is_empty(), "a lookup finds that out too");
    refuses.stop().await;
    node.stop().await;
}

/// What one does that says it is a DHT server when it is asked something.
#[derive(Clone)]
enum Dht {
    Refuses,
    Silent,
    Names(Vec<KadPeer>),
    /// Does so after a second.
    NamesLate(Vec<KadPeer>),
    /// Notes whom it is asked for.
    Notes(Arc<Mutex<Vec<Vec<u8>>>>),
}

/// Connects to `node` as a peer that says it is a DHT server and can be reached at `at`.
async fn dht_server(node: &ModernServer, does: Dht, key: &ModernIdentity, at: SocketAddr) {
    let info = IdentifyInfo {
        public_key_pb: key.public_key().encode_protobuf(),
        listen_addrs: vec![encode_tcp_multiaddr(at)],
        protocols: vec![KAD_PROTOCOL_ID.to_owned()],
        ..IdentifyInfo::default()
    };
    let mut tcp = TcpStream::connect(node.listen_addr()).await.unwrap();
    dialer_select(&mut tcp, &[NOISE_PROTOCOL_ID]).await.unwrap();
    let shake = noise::handshake_initiator(tcp, key, None).await.unwrap();
    let mut noise = shake.stream;
    let muxer = dialer_select(&mut noise, &[YAMUX_PROTOCOL_ID]).await;
    muxer.unwrap();
    let (reader, writer) = noise.into_split();
    let session = YamuxSession::new(reader, writer, YamuxRole::Client);
    tokio::spawn(async move {
        let mut unanswered = Vec::new();
        while let Some(mut stream) = session.accept_stream().await {
            let ours = [IDENTIFY_PROTOCOL_ID, KAD_PROTOCOL_ID];
            let asked = listener_select(&mut stream, &ours).await;
            match (asked, &does) {
                (Ok(IDENTIFY_PROTOCOL_ID), _) => {
                    serve_identify(&mut stream, &info).await.unwrap();
                }
                (Ok(_), Dht::Silent) => unanswered.push(stream),
                (Ok(_), Dht::Names(peers)) => {
                    let idle = Duration::from_secs(5);
                    let _ = serve_kad(&mut stream, idle, |_, _| peers.clone()).await;
                }
                (Ok(_), Dht::Notes(asked)) => {
                    let note = |key: &[u8], _| {
                        asked.lock().push(key.to_vec());
                        Vec::new()
                    };
                    let _ = serve_kad(&mut stream, Duration::from_secs(5), note).await;
                }
                (Ok(_), Dht::NamesLate(peers)) => {
                    tokio::time::sleep(Duration::from_secs(1)).await;
                    let idle = Duration::from_secs(5);
                    let _ = serve_kad(&mut stream, idle, |_, _| peers.clone()).await;
                }
                _ => stream.reset(),
            }
        }
    });
    let id = key.peer_id();
    wait_until("it says so", || node.known_protocols(&id).kad).await;
}

/// To say that one is a DHT server is not enough to get into the routing table. Who does not answer
/// takes nobody's place, is told to nobody, and is not looked for when it has left (`peerFound`,
/// `lookupCheck`).
#[tokio::test]
async fn only_dht_servers_that_answer_get_into_the_routing_table() {
    let node = bind(ed(), ModernConfig::default()).await;
    let own = node.local_peer_id().as_bytes();
    let far = |key: &ModernIdentity| kad_distance(own, key.peer_id().as_bytes())[0] >= 0x80;
    let mut keys = std::iter::repeat_with(ed).filter(far);
    let elsewhere = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let at = elsewhere.local_addr().unwrap();
    let mut liars = Vec::new();
    let both = std::iter::repeat_with(|| [Dht::Refuses, Dht::Silent]);
    for does in both.flatten().take(KAD_K_VALUE) {
        let key = keys.next().unwrap();
        dht_server(&node, does, &key, at).await;
        liars.push(key.peer_id());
    }

    let honest = bind(keys.next().unwrap(), ModernConfig::default()).await;
    let id = honest.local_peer_id();
    let table = || -> Vec<ModernPeerId> {
        let peers = node.kad_peers().into_iter();
        peers.map(|peer| peer.peer_id).collect()
    };
    honest.dial(node.listen_addr(), None).await.unwrap();
    wait_until("one that answers gets in", || table().contains(id)).await;
    assert_eq!(table(), std::slice::from_ref(id));
    let asker = bind(ed(), ModernConfig::default()).await;
    let session = asker.dial(node.listen_addr(), None).await.unwrap();
    let told = session.find_node(b"any key").await.unwrap();
    assert!(told.iter().all(|peer| !liars.contains(&peer.peer_id)));

    node.tend_kad_table(Instant::now());
    for liar in &liars {
        node.close_peer_now(liar);
    }
    wait_until("they are gone", || node.peer_count() == 2).await;
    node.tend_kad_table(Instant::now());
    let long_after = Instant::now() + 2 * KAD_SILENCE;
    node.check_kad_peers(long_after).await;
    assert!(table().iter().all(|peer| !liars.contains(peer)));
    let dialed = tokio::time::timeout(Duration::from_millis(100), elsewhere.accept());
    assert!(dialed.await.is_err());
    for server in [&honest, &asker, &node] {
        server.stop().await;
    }
}

/// No more than 256 peers are asked at once whether they are DHT servers, each for ten seconds at most.
/// Others are passed over meanwhile (`LookupCheckConcurrency`, `lookupCheckTimeout`).
#[tokio::test]
async fn few_peers_are_checked_at_once_and_not_for_long() {
    let node = bind(ed(), ModernConfig::default()).await;
    let begun = tokio::time::Instant::now();
    let key = ed();
    dht_server(&node, Dht::Silent, &key, node.listen_addr()).await;
    let session = node.session(&key.peer_id()).unwrap();
    let info = session.identify().await.unwrap();
    let free = || node.shared.kad_checks.available_permits();
    assert_eq!(free(), 255);
    for _ in 1..256 {
        node.shared.apply_identify(&session, info.clone());
    }
    assert_eq!(free(), 0);
    let honest = bind(ed(), ModernConfig::default()).await;
    let id = honest.local_peer_id();
    let session = node.dial(honest.listen_addr(), Some(id)).await.unwrap();
    session.identified().await;
    assert!(node.known_protocols(id).kad);

    // Time does not pass by itself here, so that nothing else runs out.
    tokio::time::pause();
    // The first check began up to this long ago, and the last one just now.
    let spent = begun.elapsed();
    tokio::time::advance(Duration::from_millis(9_900).saturating_sub(spent)).await;
    tokio::task::yield_now().await;
    assert_eq!(free(), 0);
    tokio::time::advance(Duration::from_millis(200) + spent).await;
    tokio::time::resume();
    wait_until("the checks are over", || free() == 256).await;
    assert!(node.kad_peers().is_empty());
    node.tend_kad_table(Instant::now());
    wait_until("the other one gets in", || node.kad_peers().len() == 1).await;
    assert_eq!(node.kad_peers()[0].peer_id, *id);
    honest.stop().await;
    node.stop().await;
}

/// Whoever knows nobody, not even itself, is no DHT server that we want, unless we know fewer than 16.
/// That holds for one that is in the routing table too (`lookupCheck`).
#[tokio::test]
async fn who_knows_nobody_is_not_needed_for_long() {
    let node = bind(ed(), ModernConfig::default()).await;
    let (first, second) = (ed(), ed());
    let len = || node.kad_peers().len();
    let has = |id| node.kad_peers().iter().any(|peer| peer.peer_id == id);
    let others = |n| {
        while len() < n {
            let mut table = node.shared.kad_table.write();
            table.answered(&ed().peer_id(), Instant::now());
        }
    };
    others(14);
    dht_server(&node, Dht::Names(Vec::new()), &first, node.listen_addr()).await;
    wait_until("one of 15 may", || has(first.peer_id())).await;
    node.check_kad_peer(&first.peer_id()).await;
    assert!(has(first.peer_id()));
    others(16);
    dht_server(&node, Dht::Names(Vec::new()), &second, node.listen_addr()).await;
    let checks = &node.shared.kad_checks;
    wait_until("it is over", || checks.available_permits() == KAD_CHECKS).await;
    assert!(!has(second.peer_id()));
    node.check_kad_peer(&first.peer_id()).await;
    assert!(!has(first.peer_id()));
    node.stop().await;
}

/// Who says that it is a DHT server is asked whether that is so, also later on if only a few are left in
/// the routing table, and who no longer says so leaves it (`handlePeerChangeEvent`, `fixLowPeers`).
#[tokio::test]
async fn the_routing_table_follows_what_connected_peers_speak() {
    let node = bind(ed(), ModernConfig::default()).await;
    let peer = bind(ed(), ModernConfig::default()).await;
    let id = peer.local_peer_id();
    let session = node.dial(peer.listen_addr(), Some(id)).await.unwrap();
    let table = || node.kad_peers().len();
    let asked = || KAD_CHECKS - node.shared.kad_checks.available_permits();
    wait_until("it has answered", || table() == 1).await;

    let known = node.known_protocols(id);
    for others in [KAD_FEW_PEERS + 1, KAD_FEW_PEERS] {
        for peer in node.kad_peers() {
            node.remove_kad_peer(&peer.peer_id);
        }
        while table() < others {
            let mut table = node.shared.kad_table.write();
            table.answered(&ed().peer_id(), Instant::now());
        }
        node.tend_kad_table(Instant::now());
        assert_eq!(asked(), usize::from(others == KAD_FEW_PEERS), "{others}");
    }
    let has_it = || node.kad_peers().iter().any(|p| p.peer_id == *id);
    wait_until("it has answered again", has_it).await;
    wait_until("the check is over", || asked() == 0).await;
    let another = node.kad_peers().into_iter().find(|p| p.peer_id != *id);
    node.remove_kad_peer(&another.unwrap().peer_id);
    assert_eq!(table(), KAD_FEW_PEERS);
    node.tend_kad_table(Instant::now());
    assert_eq!(asked(), 0, "nothing to find out");

    let mut info = session.identify().await.unwrap();
    info.protocols
        .retain(|protocol| protocol != KAD_PROTOCOL_ID);
    node.shared.apply_identify(&session, info);
    assert_eq!(table(), KAD_FEW_PEERS - 1);
    node.tend_kad_table(Instant::now());
    assert_eq!((table(), asked()), (KAD_FEW_PEERS - 1, 0));
    assert!(known.kad && !node.known_protocols(id).kad);
    peer.stop().await;
    node.stop().await;
}

/// A DHT server that has left can be found as long as it is in the routing table, and not only for
/// 15 minutes (`persistRTPeersInPeerStore`).
#[tokio::test]
async fn we_know_where_the_dht_servers_in_the_routing_table_are() {
    let minute = Duration::from_secs(60);
    let node = bind(ed(), ModernConfig::default()).await;
    let peer = bind(ed(), ModernConfig::default()).await;
    let id = peer.local_peer_id();
    let session = node.dial(peer.listen_addr(), Some(id)).await.unwrap();
    session.identified().await;
    wait_until("it has answered", || node.kad_peers().len() == 1).await;
    peer.stop().await;
    wait_until("the peer is gone", || node.peer_count() == 0).await;
    let gone = Instant::now();
    let known = |after| {
        !node
            .shared
            .addr_book
            .lock()
            .addrs(id, gone + after * minute)
            .is_empty()
    };
    node.tend_kad_table(gone + 10 * minute);
    assert!(known(24) && !known(25));
    node.remove_kad_peer(id);
    node.tend_kad_table(gone + 20 * minute);
    assert!(known(24) && !known(25));
    node.stop().await;
}

/// `FIND_NODE` answers with at most `k` peers (go-zenon-v1 `DHTBucketSize` = 16), never the one
/// asking.
#[tokio::test]
async fn find_node_returns_k_peers_and_never_the_one_asking() {
    let server = bind(ed(), ModernConfig::default()).await;
    for i in 0..300u16 {
        server.add_kad_peer(
            ed().peer_id(),
            vec![encode_tcp_multiaddr(SocketAddr::new(
                "10.0.0.1".parse().unwrap(),
                1000 + i,
            ))],
        );
    }
    let client = bind(ed(), ModernConfig::default()).await;
    let session = client
        .dial(server.listen_addr(), Some(server.local_peer_id()))
        .await
        .unwrap();
    let found = session.find_node(ed().peer_id().as_bytes()).await.unwrap();
    assert_eq!(found.len(), 16);

    // Whoever asks is not part of the answer, unless it asks for itself.
    let me = client.local_peer_id().clone();
    server.remove_kad_peer(&me);
    for p in &server.kad_peers()[1..] {
        server.remove_kad_peer(&p.peer_id);
    }
    server.add_kad_peer(me.clone(), client.advertised_addrs());
    let found = session.find_node(ed().peer_id().as_bytes()).await.unwrap();
    assert_eq!(found.len(), 1);
    assert_ne!(found[0].peer_id, me);
    let found = session.find_node(me.as_bytes()).await.unwrap();
    assert_eq!(found.len(), 2);
    assert_eq!(found[0].peer_id, me);
    client.stop().await;
    server.stop().await;
}

/// Listener that fails its first `errors` accepts (transient `EMFILE`-style errors).
struct FlakyListener {
    inner: TcpListener,
    errors: usize,
    attempts: Arc<std::sync::atomic::AtomicUsize>,
}

impl InboundListener for FlakyListener {
    async fn accept_conn(&mut self) -> io::Result<(TcpStream, SocketAddr)> {
        self.attempts
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        if self.errors > 0 {
            self.errors -= 1;
            return Err(io::Error::other("injected EMFILE"));
        }
        self.inner.accept().await
    }
}

/// Carry-over: transient accept errors never stop the accept loop.
#[tokio::test]
async fn accept_loop_survives_transient_accept_errors() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let attempts = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let id = ed();
    let pid = id.peer_id();
    let server = ModernServer::start(
        FlakyListener {
            inner: listener,
            errors: 3,
            attempts: Arc::clone(&attempts),
        },
        addr,
        id,
        ModernConfig::default(),
        None,
    );
    let client = bind(ed(), ModernConfig::default()).await;
    let session = tokio::time::timeout(Duration::from_secs(5), client.dial(addr, Some(&pid)))
        .await
        .expect("dial timed out")
        .expect("dial after transient accept errors");
    assert!(attempts.load(std::sync::atomic::Ordering::SeqCst) >= 4);
    assert!(session.ping().await.is_ok());
    client.stop().await;
    server.stop().await;
}

/// Reader recording the largest destination slice offered to `poll_read`.
struct RecordingReader {
    data: Vec<u8>,
    pos: usize,
    max_slice: Arc<std::sync::atomic::AtomicUsize>,
    first_payload_slice: Arc<std::sync::atomic::AtomicUsize>,
}

impl tokio::io::AsyncRead for RecordingReader {
    fn poll_read(
        mut self: std::pin::Pin<&mut Self>,
        _cx: &mut std::task::Context<'_>,
        buf: &mut tokio::io::ReadBuf<'_>,
    ) -> std::task::Poll<io::Result<()>> {
        let rem = buf.remaining();
        self.max_slice
            .fetch_max(rem, std::sync::atomic::Ordering::SeqCst);
        if self.pos >= 8 {
            let _ = self.first_payload_slice.compare_exchange(
                0,
                rem,
                std::sync::atomic::Ordering::SeqCst,
                std::sync::atomic::Ordering::SeqCst,
            );
        }
        let n = rem.min(self.data.len() - self.pos).min(8 * 1024);
        let start = self.pos;
        buf.put_slice(&self.data[start..start + n]);
        self.pos += n;
        std::task::Poll::Ready(Ok(()))
    }
}

impl tokio::io::AsyncWrite for RecordingReader {
    fn poll_write(
        self: std::pin::Pin<&mut Self>,
        _cx: &mut std::task::Context<'_>,
        buf: &[u8],
    ) -> std::task::Poll<io::Result<usize>> {
        std::task::Poll::Ready(Ok(buf.len()))
    }
    fn poll_flush(
        self: std::pin::Pin<&mut Self>,
        _cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<io::Result<()>> {
        std::task::Poll::Ready(Ok(()))
    }
    fn poll_shutdown(
        self: std::pin::Pin<&mut Self>,
        _cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<io::Result<()>> {
        std::task::Poll::Ready(Ok(()))
    }
}

/// Carry-over: `/znn/eth/1` reads allocate progressively (`64 KiB` first, doubling up to the
/// declared `10 MiB`), so a spoofed header never pre-allocates the whole frame.
#[tokio::test]
async fn eth_stream_allocates_progressively_from_64kib_to_10mib() {
    use protocols::MAX_ETH_MESSAGE_SIZE;
    let size = MAX_ETH_MESSAGE_SIZE as usize;
    let mk = |payload_len: usize| {
        let mut frame = Vec::with_capacity(8 + payload_len);
        frame.extend_from_slice(&7u32.to_be_bytes());
        frame.extend_from_slice(&(size as u32).to_be_bytes());
        frame.extend((0..payload_len).map(|i| (i * 13) as u8));
        frame
    };
    // Spoofed 10 MiB header followed by 100 bytes and EOF.
    let max_slice = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let first = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let mut s = ModernEthStream::new(RecordingReader {
        data: mk(100),
        pos: 0,
        max_slice: Arc::clone(&max_slice),
        first_payload_slice: Arc::clone(&first),
    });
    assert!(s.read_msg().await.is_err());
    assert_eq!(first.load(std::sync::atomic::Ordering::SeqCst), 64 * 1024);
    assert!(max_slice.load(std::sync::atomic::Ordering::SeqCst) <= 64 * 1024);

    // A real 10 MiB frame grows 64 KiB -> ... -> 10 MiB and decodes intact.
    let max_slice = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let first = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let mut s = ModernEthStream::new(RecordingReader {
        data: mk(size),
        pos: 0,
        max_slice: Arc::clone(&max_slice),
        first_payload_slice: Arc::clone(&first),
    });
    let (code, payload) = s.read_msg().await.unwrap();
    assert_eq!(code, 7);
    assert_eq!(payload.len(), size);
    assert!(payload
        .iter()
        .enumerate()
        .all(|(i, b)| *b == (i * 13) as u8));
    assert_eq!(first.load(std::sync::atomic::Ordering::SeqCst), 64 * 1024);
    let max = max_slice.load(std::sync::atomic::Ordering::SeqCst);
    assert!(max > 64 * 1024 && max <= size, "max slice {max}");
}

/// Carry-over: `close()` flushes `GoAway` to the wire before tearing the session down.
#[tokio::test]
async fn yamux_close_flushes_go_away() {
    let (cli_io, mut raw) = tokio::io::duplex(4096);
    let (cr, cw) = tokio::io::split(cli_io);
    let session = YamuxSession::new(cr, cw, YamuxRole::Client);
    session.close().await;
    let mut hdr = [0u8; 12];
    tokio::time::timeout(
        Duration::from_secs(2),
        tokio::io::AsyncReadExt::read_exact(&mut raw, &mut hdr),
    )
    .await
    .expect("GoAway never reached the wire")
    .unwrap();
    assert_eq!(hdr[1], 0x03, "first frame after close() must be GoAway");
    assert_eq!(u32::from_be_bytes([hdr[8], hdr[9], hdr[10], hdr[11]]), 0);
}

/// Carry-over: when a peer half-closes the connection (its reader side ends) the inbound
/// router closes the session cleanly: `GoAway`, then the TCP connection is torn down, and the
/// peer leaves the table.
#[tokio::test]
async fn half_closed_peer_session_is_closed_cleanly() {
    let server = bind(ed(), ModernConfig::default()).await;
    let client_id = ed();
    let mut tcp = TcpStream::connect(server.listen_addr()).await.unwrap();
    let _ = dialer_select(&mut tcp, &[NOISE_PROTOCOL_ID]).await.unwrap();
    let hs = noise::handshake_initiator(tcp, &client_id, Some(server.local_peer_id()))
        .await
        .unwrap();
    let mut noise = hs.stream;
    let _ = dialer_select(&mut noise, &[YAMUX_PROTOCOL_ID])
        .await
        .unwrap();
    wait_until("server admits raw client", || {
        server.is_connected(&client_id.peer_id())
    })
    .await;
    let (mut nr, mut nw) = noise.into_split();
    // Half-close: send FIN on our write side, keep reading.
    tokio::io::AsyncWriteExt::shutdown(&mut nw).await.unwrap();
    let saw_go_away = tokio::time::timeout(Duration::from_secs(3), async {
        let mut saw = false;
        loop {
            let mut hdr = [0u8; 12];
            match tokio::io::AsyncReadExt::read_exact(&mut nr, &mut hdr).await {
                Ok(_) => {
                    let len = u32::from_be_bytes([hdr[8], hdr[9], hdr[10], hdr[11]]) as usize;
                    if hdr[1] == 0x00 && len > 0 {
                        let mut skip = vec![0u8; len];
                        tokio::io::AsyncReadExt::read_exact(&mut nr, &mut skip)
                            .await
                            .unwrap();
                    }
                    if hdr[1] == 0x03 {
                        saw = true;
                    }
                }
                Err(_) => return saw,
            }
        }
    })
    .await
    .expect("server never closed the half-closed session (no EOF)");
    assert!(saw_go_away, "server must send GoAway before closing");
    wait_until("peer removed", || server.peer_count() == 0).await;
    server.stop().await;
}

/// R1 regression: `admit_session` emits `Connected` and `remove_session` emits `Disconnected`
/// while `peers` is held, so that a session which ends as soon as it is in the table never leaves
/// a `Connected` as the peer's last event.
#[tokio::test]
async fn admit_session_emits_connected_before_disconnected() {
    let (server, mut events) = ModernServer::bind_with_events(
        "127.0.0.1:0".parse().unwrap(),
        ed(),
        ModernConfig::default(),
    )
    .await
    .unwrap();
    let remote = ed();
    let (srv_io, _remote_io) = tokio::io::duplex(4096);
    let (sr, sw) = tokio::io::split(srv_io);
    let session = ModernPeerSession::new(
        (remote.peer_id(), remote.public_key()),
        SocketAddr::from(([127, 0, 0, 1], 41_001)),
        server.listen_addr(),
        true,
        Arc::new(YamuxSession::new(sr, sw, YamuxRole::Server)),
    );
    let admit = {
        let (shared, session) = (Arc::clone(&server.shared), Arc::clone(&session));
        tokio::spawn(async move { shared.admit_session(&session).await })
    };
    wait_until("the session is in the peer table", || {
        server.is_connected(&remote.peer_id())
    })
    .await;
    session.close().await;
    server.shared.remove_session(&session);
    admit.await.unwrap().unwrap();

    assert!(matches!(
        events.try_recv(),
        Ok(ModernEvent::Connected { first: true, .. })
    ));
    assert!(matches!(
        events.try_recv(),
        Ok(ModernEvent::Disconnected { peer_id }) if peer_id == remote.peer_id()
    ));
    assert!(events.try_recv().is_err());
    server.stop().await;
}

/// A connection whose remote has sent a `GoAway` takes no new streams, but it is there until it has
/// ended: it counts, and it is closed with the others (`Swarm.addConn`, `Swarm.removeConn`).
#[tokio::test]
async fn a_session_stays_in_the_peer_table_until_it_ends() {
    let (server, mut events) =
        ModernServer::bind_with_events("127.0.0.1:0".parse().unwrap(), ed(), small())
            .await
            .unwrap();
    let remote = ed();
    let id = remote.peer_id();
    let shared = &server.shared;
    // Nobody serves its streams, so it ends when we say so.
    let connect = || async {
        let (ours, theirs) = tokio::io::duplex(4096);
        let (reader, writer) = tokio::io::split(ours);
        let session = ModernPeerSession::new(
            (id.clone(), remote.public_key()),
            SocketAddr::from(([127, 0, 0, 1], 41_001)),
            server.listen_addr(),
            true,
            Arc::new(YamuxSession::new(reader, writer, YamuxRole::Server)),
        );
        shared.admit_session(&session).await.unwrap();
        (session, theirs)
    };
    let mut told = || match events.try_recv() {
        Ok(ModernEvent::Connected { first, .. }) => format!("connected, first: {first}"),
        Ok(ModernEvent::Disconnected { .. }) => "disconnected".to_owned(),
        _ => "nothing".to_owned(),
    };

    for close in ["close_peer_now", "close_peer", "stop"] {
        let (one, mut remote_of_one) = connect().await;
        assert_eq!(told(), "connected, first: true");
        let go_away = frame(3, 0, 0, &[]);
        remote_of_one.write_all(&go_away).await.unwrap();
        wait_until("the GoAway has arrived", || one.is_closed()).await;
        assert!(!server.is_connected(&id));

        // The next one does not take its place.
        let (two, mut remote_of_two) = connect().await;
        assert_eq!(told(), "connected, first: false");
        assert!(server.is_connected(&id));

        // Nor does it leave with another one.
        let (three, _) = connect().await;
        assert_eq!(told(), "connected, first: false");
        remote_of_two.write_all(&go_away).await.unwrap();
        wait_until("the GoAway has arrived", || two.is_closed()).await;
        shared.remove_session(&three);
        assert_eq!(told(), "nothing");

        match close {
            "close_peer_now" => server.close_peer_now(&id),
            "close_peer" => server.close_peer(&id).await,
            _ => server.stop().await,
        }
        for raw in [&mut remote_of_one, &mut remote_of_two] {
            let ended = tokio::time::timeout(Duration::from_secs(5), async {
                raw.read_to_end(&mut Vec::new()).await.unwrap();
            });
            assert!(ended.await.is_ok(), "{close} left one open");
        }
        if close == "close_peer_now" {
            shared.remove_session(&one);
            assert_eq!(told(), "nothing");
            shared.remove_session(&two);
        }
        if close != "stop" {
            assert_eq!(told(), "disconnected");
        }
        assert_eq!(server.peer_count(), 0);
    }
}

/// What a peer says about itself may arrive after it has left. Its addresses are then not kept longer
/// than those of others who left (`idService.consumeMessage`).
#[tokio::test]
async fn a_late_identify_is_not_kept_for_ever() {
    let server = bind(ed(), ModernConfig::default()).await;
    let shared = &server.shared;
    let remote = ed();
    let at = SocketAddr::from(([127, 0, 0, 1], 41_001));
    let (ours, _theirs) = tokio::io::duplex(4096);
    let (reader, writer) = tokio::io::split(ours);
    let session = ModernPeerSession::new(
        (remote.peer_id(), remote.public_key()),
        at,
        server.listen_addr(),
        true,
        Arc::new(YamuxSession::new(reader, writer, YamuxRole::Server)),
    );
    let in_an_hour = Instant::now() + Duration::from_secs(3600);
    let kept = |when| shared.addr_book.lock().addrs(&remote.peer_id(), when).len();
    let info = IdentifyInfo {
        public_key_pb: remote.public_key().encode_protobuf(),
        listen_addrs: vec![encode_tcp_multiaddr(at)],
        ..IdentifyInfo::default()
    };
    shared.admit_session(&session).await.unwrap();
    shared.apply_identify(&session, info.clone());
    assert_eq!(kept(in_an_hour), 1);
    shared.remove_session(&session);
    shared.apply_identify(&session, info);
    assert_eq!((kept(Instant::now()), kept(in_an_hour)), (1, 0));
    server.stop().await;
}

/// The addresses that others see us at are ours only as far as the connections go on which they say
/// so, and there are never many of them (`Manager.AddrsFor`, `addrsManager.getLocalAddrs`).
#[tokio::test]
async fn nobody_can_fill_the_list_of_our_addresses() {
    let server = bind(ed(), ModernConfig::default()).await;
    let shared = &server.shared;
    let own = server.listen_addr();
    let mut remotes = Vec::new();
    for host in 1..=8 {
        let remote = ed();
        // The last four are ones that we have dialed from another port.
        let from = if host < 5 { own.port() } else { own.port() ^ 1 };
        let (ours, theirs) = tokio::io::duplex(4096);
        let (reader, writer) = tokio::io::split(ours);
        let session = ModernPeerSession::new(
            (remote.peer_id(), remote.public_key()),
            SocketAddr::from(([198, 51, 100, host], 9)),
            SocketAddr::new(own.ip(), from),
            host < 5,
            Arc::new(YamuxSession::new(reader, writer, YamuxRole::Server)),
        );
        shared.admit_session(&session).await.unwrap();
        remotes.push((session, remote, theirs));
    }
    let say = |host: usize, seen: SocketAddr| {
        let (session, remote, _) = &remotes[host - 1];
        let info = IdentifyInfo {
            public_key_pb: remote.public_key().encode_protobuf(),
            observed_addr: encode_tcp_multiaddr(seen),
            ..IdentifyInfo::default()
        };
        shared.apply_identify(session, info);
    };
    let is = |others: &[SocketAddr]| {
        let all = std::iter::once(&own).chain(others);
        let all: Vec<Vec<u8>> = all.map(|addr| encode_tcp_multiaddr(*addr)).collect();
        assert_eq!(server.advertised_addrs(), all);
    };
    let seen = |n: u8| SocketAddr::from(([203, 0, 113, n], 9));

    for n in 1..=200 {
        for host in 1..=4 {
            say(host, seen(n));
        }
    }
    is(&[seen(200)]);
    say(1, seen(1));
    is(&[]);
    for host in 5..=8 {
        say(host, seen(1));
    }
    is(&[]);
    for host in 1..=4 {
        say(host, "0.0.0.0:9".parse().unwrap());
    }
    is(&[]);
    for host in 1..=4 {
        say(host, seen(1));
    }
    is(&[seen(1)]);
    shared.remove_session(&remotes[0].0);
    is(&[]);
    server.stop().await;
}

/// What a peer sees counts only if our end of the connection is an address that we listen at, and not
/// just one with the same port. Printed by the real `observedaddrs.Manager` for interfaces with these
/// addresses.
#[tokio::test]
async fn others_see_our_address_only_where_we_listen() {
    let ours: [IpAddr; 4] =
        ["127.0.0.1", "10.0.0.1", "::1", "2001:db8::1"].map(|a| a.parse().unwrap());
    for (listen, counts) in [
        ("127.0.0.1", [true, false, false, false]),
        ("0.0.0.0", [true, true, false, false]),
        ("::", [false, false, true, true]),
        ("::1", [false, false, true, false]),
    ] {
        let inner = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = inner.local_addr().unwrap().port();
        let at = SocketAddr::new(listen.parse().unwrap(), port);
        let node = ModernServer::start(inner, at, ed(), ModernConfig::default(), None);
        for (ip, counts) in ours.into_iter().zip(counts) {
            for (port, counts) in [(port, counts), (port ^ 1, false)] {
                let remote = ed();
                let (stream, _theirs) = tokio::io::duplex(4096);
                let (reader, writer) = tokio::io::split(stream);
                let session = ModernPeerSession::new(
                    (remote.peer_id(), remote.public_key()),
                    SocketAddr::new(ip, 9),
                    SocketAddr::new(ip, port),
                    false,
                    Arc::new(YamuxSession::new(reader, writer, YamuxRole::Client)),
                );
                let seen = if ip.is_ipv4() {
                    "203.0.113.1:9"
                } else {
                    "[2001:db8:9::1]:9"
                };
                let info = IdentifyInfo {
                    public_key_pb: remote.public_key().encode_protobuf(),
                    observed_addr: encode_tcp_multiaddr(seen.parse().unwrap()),
                    ..IdentifyInfo::default()
                };
                node.shared.apply_identify(&session, info);
                let counted = session.observed.lock().is_some();
                assert_eq!(counted, counts, "{ip}, port {port}, listening at {at}");
            }
        }
        node.stop().await;
    }
}

/// A peer that was still starting when it answered Identify pushes its protocols later. We wait for
/// that only while no Zenon protocol is known
/// (`TestWaitIdentifyWaitsForDelayedTieBreakPushAndFastPathsLegacyPeer`).
#[tokio::test]
async fn identify_pushes_complete_what_is_known_about_a_peer() {
    let server = bind(ed(), ModernConfig::default()).await;
    let remote = bind(ed(), ModernConfig::default()).await;
    let remote_id = remote.local_peer_id();
    let session = remote
        .dial(server.listen_addr(), Some(server.local_peer_id()))
        .await
        .unwrap();
    wait_until("remote admitted", || server.is_connected(remote_id)).await;
    let sessions = server.sessions(remote_id);
    let wait =
        |limit| tokio::time::timeout(limit, server.wait_tie_break_known(remote_id, &sessions));
    let long = Duration::from_secs(5);

    // The first answer names `/znn/eth/1` only: a peer without the rule, nothing more to expect.
    wait(long).await.unwrap();
    let eth_only = KnownProtocols {
        eth: true,
        tie_break: false,
        kad: true,
    };
    assert_eq!(server.known_protocols(remote_id), eth_only);

    let push = |protocols: &'static [&'static str]| {
        let session = Arc::clone(&session);
        let mut info = remote.shared.local_identify_info(server.listen_addr());
        info.protocols = protocols.iter().map(|p| (*p).to_owned()).collect();
        async move {
            let mut stream = session
                .open_protocol_stream(IDENTIFY_PUSH_PROTOCOL_ID)
                .await
                .unwrap();
            serve_identify(&mut stream, &info).await.unwrap();
        }
    };
    // A push replaces what was known.
    push(&[IDENTIFY_PROTOCOL_ID]).await;
    let unknown = KnownProtocols::default();
    wait_until("push applied", || {
        server.known_protocols(remote_id) == unknown
    })
    .await;
    assert!(wait(Duration::from_millis(100)).await.is_err());
    let (waited, ()) = tokio::join!(wait(long), push(&[ETH_PROTOCOL_ID, TIE_BREAK_PROTOCOL_ID]));
    waited.unwrap();
    assert!(server.known_protocols(remote_id).tie_break);

    // Accepting a `/znn/eth/1` stream proves as much as naming it.
    push(&[IDENTIFY_PROTOCOL_ID]).await;
    wait_until("push applied", || {
        server.known_protocols(remote_id) == unknown
    })
    .await;
    server.record_eth_peer(remote_id);
    wait(long).await.unwrap();

    // Without an open connection there is nothing to wait for.
    push(&[IDENTIFY_PROTOCOL_ID]).await;
    wait_until("push applied", || {
        server.known_protocols(remote_id) == unknown
    })
    .await;
    session.close().await;
    wait_until("remote gone", || !server.is_connected(remote_id)).await;
    wait(long).await.unwrap();
    remote.stop().await;
    server.stop().await;
}

/// A push over the limit is reset (`rate.Limiter.Limit`) and takes up none of the connection's
/// streams, whatever the remote does with its side. Another peer in the same network does not get
/// ten pushes of its own.
#[tokio::test]
async fn identify_pushes_over_the_limit_are_reset() {
    let server = bind_from("203.0.113.7", ModernConfig::default()).await;
    let remote = bind(ed(), ModernConfig::default()).await;
    let session = remote
        .dial(server.listen_addr(), Some(server.local_peer_id()))
        .await
        .unwrap();
    session.identified().await;
    wait_until("the server has the session", || server.peer_count() == 1).await;
    let ours = server.session(remote.local_peer_id()).unwrap();
    ours.identified().await;

    let mut open = Vec::new();
    for _ in 0..10 {
        let push = session.open_protocol_stream(IDENTIFY_PUSH_PROTOCOL_ID);
        open.push(push.await.unwrap());
    }
    let other = bind(ed(), ModernConfig::default()).await;
    let theirs = other
        .dial(server.listen_addr(), Some(server.local_peer_id()))
        .await
        .unwrap();
    for i in 0..20 {
        let session = if i % 4 == 0 { &theirs } else { &session };
        let push = session.open_protocol_stream(IDENTIFY_PUSH_PROTOCOL_ID);
        let mut push = push.await.unwrap();
        let end = tokio::io::AsyncReadExt::read_u8(&mut push);
        let end = tokio::time::timeout(Duration::from_secs(2), end).await;
        let err = end.expect("the push is refused").unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::ConnectionReset);
        open.push(push);
    }
    wait_until("the refused pushes are gone", || {
        ours.yamux().active_streams() == 10
    })
    .await;
    other.stop().await;
    remote.stop().await;
    server.stop().await;
}

/// Peers that others have told us of are in no answer until we have met them as DHT servers, except
/// to those who ask for them: only then are they in go-libp2p-kad-dht's routing table.
#[tokio::test]
async fn find_node_passes_on_no_hearsay() {
    let addr = encode_tcp_multiaddr("127.0.0.1:44444".parse().unwrap());
    let (met, told) = (ed().peer_id(), ed().peer_id());
    let near = bind(ed(), ModernConfig::default()).await;
    let node = bind(ed(), ModernConfig::default()).await;
    node.add_kad_peer(met.clone(), vec![addr.clone()]);
    for peer in [&told, &ed().peer_id()] {
        node.shared.heard_of(peer, std::slice::from_ref(&addr));
    }
    let session = near.dial(node.listen_addr(), None).await.unwrap();
    let ids = |found: Vec<KadPeer>| found.into_iter().map(|p| p.peer_id).collect::<Vec<_>>();
    let found = session.find_node(b"key").await.unwrap();
    assert_eq!(ids(found), std::slice::from_ref(&met));
    let found = session.find_node(told.as_bytes()).await.unwrap();
    assert_eq!(ids(found), [told, met]);
    near.stop().await;
    node.stop().await;
}

/// A peer on another machine is not at its loopback addresses (`identify.filterAddrs`).
#[tokio::test]
async fn loopback_addresses_of_others_are_not_kept() {
    for (from, kept) in [("127.0.0.1", 1), ("192.168.1.9", 0)] {
        let node = bind_from(from, ModernConfig::default()).await;
        let peer = bind(ed(), ModernConfig::default()).await;
        let id = peer.local_peer_id();
        peer.dial(node.listen_addr(), None).await.unwrap();
        wait_until("the node knows the peer", || node.is_connected(id)).await;
        node.session(id).unwrap().identified().await;
        let addrs = node.shared.addr_book.lock().addrs(id, Instant::now());
        assert_eq!(addrs.len(), kept, "{from}");
        peer.stop().await;
        node.stop().await;
    }
}

/// Who is in the answer to a `FIND_NODE`, printed by the real go-libp2p-kad-dht v0.43.1 with the
/// options of go-zenon-v1: `(asker, target, answer)`, where `*` marks those it is connected with. The
/// peers have the SHA-256 of their names as keys. `server` and `client` are connected, `hidden` as
/// well but without an address, and two others have left; a `server` speaks Kademlia. The numbers and
/// `no address` are in the routing table, and `heard of` was only dialed.
#[tokio::test]
async fn find_node_answers_match_go_libp2p_kad_dht() {
    use sha2::{Digest as _, Sha256};
    let key = |name: &str| ModernIdentity::Ed25519(Sha256::digest(name).into());
    let id = |name: &str| key(name).peer_id();
    let node = bind(key("node"), ModernConfig::default()).await;
    let mut peers = HashMap::new();
    for name in ["server", "client", "hidden", "gone server", "gone client"] {
        let enable_kad = name.ends_with("server");
        let config = ModernConfig {
            enable_kad,
            ..ModernConfig::default()
        };
        let peer = bind(key(name), config).await;
        let session = peer.dial(node.listen_addr(), Some(node.local_peer_id()));
        let session = session.await.unwrap();
        wait_until("the node knows the peer", || node.is_connected(&id(name))).await;
        let ours = node.session(&id(name)).unwrap();
        ours.identified().await;
        if name == "hidden" {
            let mut info = peer.shared.local_identify_info(node.listen_addr());
            info.listen_addrs.clear();
            node.shared.apply_identify(&ours, info);
        }
        if enable_kad {
            let has_it = || node.kad_peers().iter().any(|p| p.peer_id == id(name));
            wait_until("it has answered", has_it).await;
        }
        if name.starts_with("gone") {
            // Its address is good for 15 more minutes.
            let known_in = |minutes: u64| {
                let then = Instant::now() + Duration::from_secs(60 * minutes);
                node.shared.addr_book.lock().addrs(&id(name), then).len()
            };
            assert_eq!(known_in(16), 1);
            peer.stop().await;
            wait_until("the peer has left", || known_in(16) == 0).await;
            assert_eq!(known_in(14), 1);
        }
        peers.insert(name, (peer, session));
    }
    let addr = encode_tcp_multiaddr("192.0.2.1:1".parse().unwrap());
    for i in 0..20 {
        node.add_kad_peer(id(&i.to_string()), vec![addr.clone()]);
    }
    node.add_kad_peer(id("no address"), Vec::new());
    let unused = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let nobody = unused.local_addr().unwrap();
    drop(unused);
    node.dial(nobody, Some(&id("heard of"))).await.unwrap_err();

    let mut names: HashMap<ModernPeerId, String> = (0..20)
        .map(|i| (id(&i.to_string()), i.to_string()))
        .collect();
    for name in [
        "node",
        "server",
        "client",
        "gone server",
        "gone client",
        "heard of",
    ] {
        names.insert(id(name), name.to_owned());
    }
    #[rustfmt::skip]
    let answers = [
        ("server", "node", "node, 16, 19, 7, 12, 15, 14, 13, 9, 11, 5, 2, 1, 0, 3, 18, 17"),
        ("server", "server", "server*, 17, 18, 6, 8, 4, 10, gone server, 9, 13, 14, 12, 15, 19, 7, 16"),
        ("server", "client", "client*, 8, 4, 6, gone server, 10, 18, 17, 0, 1, 3, 2, 5, 11, 14, 15"),
        ("server", "hidden", "18, 17, 10, gone server, 6, 8, 4, 7, 19, 16, 9, 13, 14, 12, 15"),
        ("server", "gone server", "gone server, 10, 8, 4, 6, 18, 17, 2, 5, 11, 0, 1, 3, 16, 7"),
        ("server", "gone client", "gone client, 9, 13, 14, 15, 12, 19, 7, 16, 3, 0, 1, 2, 5, 11, 17, 18"),
        ("server", "0", "0, 1, 3, 2, 5, 11, 14, 15, 12, 9, 13, 16, 19, 7, 8, 4"),
        ("server", "heard of", "heard of, 19, 7, 16, 13, 9, 12, 15, 14, 11, 5, 2, 3, 1, 0, 17, 18"),
        ("server", "no address", "gone server, 10, 8, 4, 6, 18, 17, 2, 5, 11, 0, 1, 3, 16, 7"),
        ("server", "unknown", "6, 4, 8, 10, gone server, 17, 18, 3, 1, 0, 11, 2, 5, 13, 9"),
        ("server", "", "18, 17, 10, gone server, 6, 8, 4, 7, 19, 16, 9, 13, 14, 12, 15"),
        ("client", "node", "node, 16, 19, 7, 12, 15, 14, 13, 9, 11, 5, 2, 1, 0, 3, 18, 17"),
        ("client", "server", "server*, 17, 18, 6, 8, 4, 10, gone server, 9, 13, 14, 12, 15, 19, 7"),
        ("client", "client", "client*, 8, 4, 6, gone server, 10, server*, 18, 17, 0, 1, 3, 2, 5, 11, 14"),
        ("client", "hidden", "server*, 18, 17, 10, gone server, 6, 8, 4, 7, 19, 16, 9, 13, 14, 12"),
        ("client", "gone server", "gone server, 10, 8, 4, 6, server*, 18, 17, 2, 5, 11, 0, 1, 3, 16"),
        ("client", "gone client", "gone client, 9, 13, 14, 15, 12, 19, 7, 16, 3, 0, 1, 2, 5, 11, server*, 17"),
        ("client", "0", "0, 1, 3, 2, 5, 11, 14, 15, 12, 9, 13, 16, 19, 7, 8, 4"),
        ("client", "heard of", "heard of, 19, 7, 16, 13, 9, 12, 15, 14, 11, 5, 2, 3, 1, 0, 17, 18"),
        ("client", "no address", "gone server, 10, 8, 4, 6, server*, 18, 17, 2, 5, 11, 0, 1, 3, 16"),
        ("client", "unknown", "6, 4, 8, 10, gone server, 17, 18, server*, 3, 1, 0, 11, 2, 5, 13"),
        ("client", "", "server*, 18, 17, 10, gone server, 6, 8, 4, 7, 19, 16, 9, 13, 14, 12"),
    ];
    for (asker, target, answer) in answers {
        let key = match target {
            "" => b"key".to_vec(),
            name => id(name).into_bytes(),
        };
        let found = peers[asker].1.find_node(&key).await.unwrap();
        let found = found.iter().map(|peer| {
            assert_eq!(peer.addrs.len(), 1);
            let connected = if peer.connection == KAD_CONN_CONNECTED {
                "*"
            } else {
                ""
            };
            format!("{}{connected}", names[&peer.peer_id])
        });
        assert_eq!(
            found.collect::<Vec<_>>().join(", "),
            answer,
            "{asker}: {target}"
        );
    }
    for (peer, _) in peers.values() {
        peer.stop().await;
    }
    node.stop().await;
}

/// A lookup reaches a peer whose first known address is dead.
#[tokio::test]
async fn kad_lookup_passes_over_a_dead_address() {
    // The kernel accepts the connection and nothing ever answers on it.
    let silent = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let far = ed().peer_id();
    let far_addr = encode_tcp_multiaddr("127.0.0.1:44444".parse().unwrap());
    let near = bind(ed(), ModernConfig::default()).await;
    near.add_kad_peer(far.clone(), vec![far_addr]);
    let node = bind(ed(), ModernConfig::default()).await;
    node.add_kad_peer(
        near.local_peer_id().clone(),
        vec![
            encode_tcp_multiaddr(silent.local_addr().unwrap()),
            encode_tcp_multiaddr(near.listen_addr()),
        ],
    );
    let found = node.kad_lookup(far.as_bytes()).await;
    assert!(node.known_peers().contains(&far));
    // Nobody is there, so it has not been found.
    let found: Vec<ModernPeerId> = found.into_iter().map(|peer| peer.peer_id).collect();
    assert_eq!(found, std::slice::from_ref(near.local_peer_id()));
    node.stop().await;
    near.stop().await;
}

/// Whoever is asked in a lookup can name peers that do not exist and would be closest to the key. Those
/// that have no address, or do not answer there, count no longer, so the lookup still gets to the
/// others (`qpeerset.PeerUnreachable`).
#[tokio::test]
async fn made_up_peers_do_not_end_a_lookup() {
    let key = b"key";
    let distance = |id: &ModernPeerId| kad_distance(id.as_bytes(), key);
    let node = bind(ed(), ModernConfig::default()).await;
    let honest = bind(ed(), ModernConfig::default()).await;
    let id = honest.local_peer_id();
    let made_up = (0u64..).map(|i| {
        let id = [&[0x12, 0x20][..], &[0; 24], &i.to_be_bytes()].concat();
        ModernPeerId::from_bytes(&id).unwrap()
    });
    let mut named: Vec<KadPeer> = made_up
        .filter(|peer| distance(peer) < distance(id))
        .take(protocols::MAX_KAD_CLOSER_PEERS - 1)
        .map(|peer_id| KadPeer {
            peer_id,
            addrs: Vec::new(),
            connection: 0,
        })
        .collect();
    // Nobody listens there.
    for (port, peer) in (1..).zip(named.iter_mut().step_by(2)) {
        let nowhere = SocketAddr::from(([127, 0, 0, 1], port));
        peer.addrs.push(encode_tcp_multiaddr(nowhere));
    }
    named.push(KadPeer {
        peer_id: id.clone(),
        addrs: vec![encode_tcp_multiaddr(honest.listen_addr())],
        connection: 0,
    });
    let liar = ed();
    let does = Dht::Names(named);
    dht_server(&node, does, &liar, node.listen_addr()).await;
    wait_until("it is a server", || node.kad_peers().len() == 1).await;

    let found = node.kad_lookup(key).await;
    assert!(node.is_connected(id));
    let mut found: Vec<ModernPeerId> = found.into_iter().map(|peer| peer.peer_id).collect();
    let mut real = vec![id.clone(), liar.peer_id()];
    found.sort();
    real.sort();
    assert_eq!(found, real);
    honest.stop().await;
    node.stop().await;
}

/// A lookup has ten requests under way at once, and is over after ten seconds, whoever keeps it waiting
/// (`DefaultConcurrency`, `RefreshQueryTimeout`).
#[tokio::test]
async fn a_lookup_asks_ten_at_once_and_not_for_long() {
    let node = bind(ed(), ModernConfig::default()).await;
    let mut servers = Vec::new();
    for _ in 0..KAD_K_VALUE {
        let key = ed();
        dht_server(&node, Dht::Silent, &key, node.listen_addr()).await;
        servers.push(key.peer_id());
    }
    let checks = &node.shared.kad_checks;
    let checked = || checks.available_permits() == KAD_CHECKS;
    tokio::time::pause();
    while !checked() {
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
    tokio::time::resume();
    for server in &servers {
        node.add_kad_peer(server.clone(), Vec::new());
    }
    let asked = || -> usize {
        let sessions = servers.iter().filter_map(|id| node.session(id));
        sessions.map(|s| s.yamux().active_streams()).sum()
    };
    wait_until("nothing else is going on", || asked() == 0).await;

    let start = tokio::time::Instant::now();
    let lookup = node.kad_lookup(b"key");
    tokio::pin!(lookup);
    let ten = async {
        wait_until("ten are asked", || asked() == 10).await;
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert_eq!(asked(), 10);
    };
    tokio::select! {
        _ = &mut lookup => panic!("nobody has answered"),
        () = ten => {}
    }
    tokio::time::pause();
    lookup.await;
    let took = start.elapsed();
    tokio::time::resume();
    assert!(took < Duration::from_millis(10_500), "{took:?}");
    node.stop().await;
}

/// `n` new identities, the closest to `key` first.
fn identities_near(key: &[u8], n: usize) -> Vec<ModernIdentity> {
    let mut new: Vec<ModernIdentity> = std::iter::repeat_with(ed).take(n).collect();
    new.sort_by_key(|identity| kad_distance(identity.peer_id().as_bytes(), key));
    new
}

fn kad_peer(peer_id: ModernPeerId, at: Option<SocketAddr>) -> KadPeer {
    KadPeer {
        peer_id,
        addrs: at.map(encode_tcp_multiaddr).into_iter().collect(),
        connection: 0,
    }
}

/// Connects `closest` to `node`. Only the last one is left in the routing table, and names the others.
async fn one_names_the_others(node: &ModernServer, closest: &[ModernIdentity]) {
    let (guide, others) = closest.split_last().unwrap();
    let named = others.iter().map(|other| kad_peer(other.peer_id(), None));
    let named: Vec<KadPeer> = named.collect();
    for server in closest {
        let does = Dht::Names(named.clone());
        dht_server(node, does, server, node.listen_addr()).await;
    }
    let all = || node.kad_peers().len() == closest.len();
    wait_until("they are servers", all).await;
    for other in others {
        node.remove_kad_peer(&other.peer_id());
    }
    assert_eq!(node.kad_peers()[0].peer_id, guide.peer_id());
}

/// While one of the closest three peers does not answer, those behind the closest 16 are asked as well.
/// A run of go-libp2p-kad-dht v0.43.1 asks the 17th too (`isReadyToTerminate`).
#[tokio::test]
async fn one_that_hangs_does_not_end_a_lookup() {
    let key = b"key";
    let node = bind(ed(), ModernConfig::default()).await;
    let mut closest = identities_near(key, KAD_K_VALUE + 1);
    let honest = bind(closest.pop().unwrap(), ModernConfig::default()).await;
    let id = honest.local_peer_id();
    let hangs = closest.remove(2);
    dht_server(&node, Dht::Silent, &hangs, node.listen_addr()).await;
    let named = vec![
        kad_peer(hangs.peer_id(), None),
        kad_peer(id.clone(), Some(honest.listen_addr())),
    ];
    // The closest two have answered long before it is the turn of the 17th.
    for (i, server) in closest.iter().enumerate() {
        let does = if i < 2 {
            Dht::Names(named.clone())
        } else {
            Dht::NamesLate(named.clone())
        };
        dht_server(&node, does, server, node.listen_addr()).await;
    }
    let all = || node.kad_peers().len() == closest.len();
    wait_until("they are servers", all).await;

    tokio::select! {
        _ = node.kad_lookup(key) => panic!("one has not answered"),
        () = wait_until("the 17th is asked", || node.is_connected(id)) => {}
    }
    honest.stop().await;
    node.stop().await;
}

/// Once the closest three have answered, a lookup waits for no connection with one further away, and
/// does not hold that against the peer (`isLookupTermination`).
#[tokio::test]
async fn a_lookup_is_over_when_the_closest_have_answered() {
    let key = b"key";
    let silent = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let nowhere = encode_tcp_multiaddr(silent.local_addr().unwrap());
    let node = bind(ed(), ModernConfig::default()).await;
    let mut closest = identities_near(key, KAD_K_VALUE + 1);
    let far = closest.pop().unwrap().peer_id();
    one_names_the_others(&node, &closest).await;
    node.add_kad_peer(far.clone(), vec![nowhere]);

    // The connection is given up only after 5 s.
    let lookup = tokio::time::timeout(Duration::from_secs(4), node.kad_lookup(key));
    let found = lookup.await.expect("the closest have answered");
    let found: Vec<ModernPeerId> = found.into_iter().map(|peer| peer.peer_id).collect();
    let closest: Vec<ModernPeerId> = closest.iter().map(ModernIdentity::peer_id).collect();
    assert_eq!(found, closest);
    assert!(node.kad_peers().iter().any(|peer| peer.peer_id == far));
    node.stop().await;
}

/// Whoever has been sent the request may still answer then, and tell us of others. go-libp2p-kad-dht
/// only gives up the dials (`queryPeer`).
#[tokio::test]
async fn a_lookup_waits_for_who_has_been_asked() {
    let key = b"key";
    let node = bind(ed(), ModernConfig::default()).await;
    let mut closest = identities_near(key, KAD_K_VALUE + 1);
    let far = closest.pop().unwrap();
    one_names_the_others(&node, &closest).await;
    let stranger = ed().peer_id();
    let nowhere = SocketAddr::from(([127, 0, 0, 1], 1));
    let does = Dht::NamesLate(vec![kad_peer(stranger.clone(), Some(nowhere))]);
    dht_server(&node, does, &far, node.listen_addr()).await;
    node.add_kad_peer(far.peer_id(), Vec::new());

    let found = node.kad_lookup(key).await;
    let found: Vec<ModernPeerId> = found.into_iter().map(|peer| peer.peer_id).collect();
    let closest: Vec<ModernPeerId> = closest.iter().map(ModernIdentity::peer_id).collect();
    assert_eq!(found, closest);
    assert!(node.known_peers().contains(&stranger));
    node.stop().await;
}

/// In the end all of the closest 16 have been asked, all at once. What comes of that changes nothing
/// (`runLookupWithFollowup`; the real one finds the same).
#[tokio::test]
async fn a_lookup_asks_all_of_the_closest_in_the_end() {
    let key = b"key";
    let silent = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let nowhere = encode_tcp_multiaddr(silent.local_addr().unwrap());
    let node = bind(ed(), ModernConfig::default()).await;
    let closest = identities_near(key, KAD_K_VALUE);
    let ids: Vec<ModernPeerId> = closest.iter().map(ModernIdentity::peer_id).collect();
    let mut servers = Vec::new();
    let mut strangers = Vec::new();
    for (i, identity) in closest.into_iter().enumerate() {
        let id = identity.peer_id();
        if i < 3 {
            let does = Dht::Names(Vec::new());
            dht_server(&node, does, &identity, node.listen_addr()).await;
            node.add_kad_peer(id, Vec::new());
        } else if i < KAD_ALPHA + 2 {
            // When the third one answers, two of these have taken the turn of the others.
            node.add_kad_peer(id, vec![nowhere.clone()]);
        } else {
            let server = bind(identity, ModernConfig::default()).await;
            strangers.push(ed().peer_id());
            server.add_kad_peer(strangers[servers.len()].clone(), vec![nowhere.clone()]);
            node.add_kad_peer(id, vec![encode_tcp_multiaddr(server.listen_addr())]);
            servers.push(server);
        }
    }

    let lookup = node.kad_lookup(key);
    tokio::pin!(lookup);
    let connected = |s: &ModernServer| node.is_connected(s.local_peer_id());
    let all = wait_until("all are asked", || servers.iter().all(connected));
    tokio::select! {
        _ = &mut lookup => panic!("some have not answered"),
        () = all => {}
    }
    tokio::time::pause();
    let found = lookup.await;
    tokio::time::resume();
    let found: Vec<ModernPeerId> = found.into_iter().map(|peer| peer.peer_id).collect();
    assert_eq!(found, ids);
    let mut table: Vec<ModernPeerId> = node.kad_peers().into_iter().map(|p| p.peer_id).collect();
    table.sort_by_key(|id| kad_distance(id.as_bytes(), key));
    assert_eq!(table, ids);
    // The rest is asked only then, and what they say is of no use.
    let known = node.known_peers();
    assert!(!strangers.iter().any(|stranger| known.contains(stranger)));
    for server in &servers {
        server.stop().await;
    }
    node.stop().await;
}

/// A lookup ends with the server, whomever it is dialing.
#[tokio::test]
async fn a_stopped_server_looks_for_nobody() {
    let silent = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let nowhere = encode_tcp_multiaddr(silent.local_addr().unwrap());
    let node = bind(ed(), ModernConfig::default()).await;
    node.add_kad_peer(ed().peer_id(), vec![nowhere]);
    let lookup = node.kad_lookup(b"key");
    tokio::pin!(lookup);
    let _dialed = tokio::select! {
        _ = &mut lookup => panic!("nobody has answered"),
        dialed = silent.accept() => dialed.unwrap(),
    };
    node.stop().await;
    let lookup = tokio::time::timeout(Duration::from_secs(4), lookup);
    lookup.await.expect("the server was stopped");
}

/// Whoever has not answered when the server stops may be a DHT server all the same (`queryPeer`).
#[tokio::test]
async fn a_stop_is_no_evidence_against_who_is_being_asked() {
    let node = bind(ed(), ModernConfig::default()).await;
    let (silent, nobody) = (ed(), node.listen_addr());
    dht_server(&node, Dht::Silent, &silent, nobody).await;
    node.add_kad_peer(silent.peer_id(), Vec::new());
    let lookup = node.kad_lookup(b"key");
    tokio::pin!(lookup);
    let early = tokio::time::timeout(Duration::from_millis(200), &mut lookup).await;
    assert!(early.is_err());
    node.stop().await;
    let lookup = tokio::time::timeout(Duration::from_secs(4), lookup);
    lookup.await.expect("the server was stopped");
    let left = node.kad_peers();
    assert_eq!(left.len(), 1);
    assert_eq!(left[0].peer_id, silent.peer_id());
}

/// Futures that are done at once, and others that take their place, do not keep the one between them
/// from its turn.
#[tokio::test]
async fn whoever_waits_longest_has_the_first_turn() {
    let looked_at = std::cell::Cell::new(0);
    let done_at = |turn: u32| {
        let looked_at = &looked_at;
        std::future::poll_fn(move |_| {
            if turn == 0 {
                return Poll::Ready(turn);
            }
            looked_at.set(looked_at.get() + 1);
            if looked_at.get() < turn {
                return Poll::Pending;
            }
            Poll::Ready(turn)
        })
    };
    let mut futures = vec![done_at(0), done_at(3), done_at(0)];
    for turn in 0..3 {
        assert_eq!(next_of(&mut futures).await, Some(0));
        assert_eq!(looked_at.get(), turn);
        futures.push(done_at(0));
    }
    assert_eq!(next_of(&mut futures).await, Some(3));
}

/// What a peer answers about others is hearsay. go-libp2p-kad-dht does not take them into its routing
/// table, and it only adds the addresses to those it knows, so nobody can push a DHT server out or
/// send us to another place in its stead.
#[tokio::test]
async fn a_lookup_keeps_hearsay_out_of_the_routing_table() {
    let key = b"key";
    let near = |id: &ModernPeerId| kad_distance(id.as_bytes(), key)[0] < 0x80;
    // Whoever is looked for there is still being asked when we look at the table.
    let silent = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let nowhere = encode_tcp_multiaddr(silent.local_addr().unwrap());
    let node = bind(ed(), ModernConfig::default()).await;
    let mut servers = Vec::new();
    let mut keys = std::iter::repeat_with(ed).filter(|key| near(&key.peer_id()));
    for _ in 0..=KAD_ALPHA {
        let server = bind(keys.next().unwrap(), ModernConfig::default()).await;
        let at = encode_tcp_multiaddr(server.listen_addr());
        node.add_kad_peer(server.local_peer_id().clone(), vec![at]);
        servers.push(server);
    }
    // The first ones are asked at once and, as they are connected, waited for. The last one is asked
    // only when one of them has answered. The strangers are further away.
    servers.sort_by_key(|server| kad_distance(server.local_peer_id().as_bytes(), key));
    let (victim, liars) = servers.split_last().unwrap();
    let mut strangers = Vec::new();
    for liar in liars {
        node.dial(liar.listen_addr(), None).await.unwrap();
        liar.add_kad_peer(victim.local_peer_id().clone(), vec![nowhere.clone()]);
        let others = std::iter::repeat_with(|| ed().peer_id());
        for stranger in others.filter(|id| !near(id)).take(KAD_K_VALUE - 1) {
            liar.add_kad_peer(stranger.clone(), vec![nowhere.clone()]);
            strangers.push(stranger);
        }
    }
    // The others may be dialed all the same.
    let told = || {
        let known = node.known_peers();
        strangers.iter().all(|stranger| known.contains(stranger))
    };
    let reached = || node.is_connected(victim.local_peer_id());
    tokio::select! {
        _ = node.kad_lookup(key) => panic!("the strangers have not answered"),
        () = wait_until("all have answered", || told() && reached()) => {}
    }

    let mut met: Vec<ModernPeerId> = servers.iter().map(|s| s.local_peer_id().clone()).collect();
    let mut table: Vec<ModernPeerId> = node.kad_peers().into_iter().map(|p| p.peer_id).collect();
    met.sort();
    table.sort();
    assert_eq!(table, met);
    for server in &servers {
        server.stop().await;
    }
    node.stop().await;
}

/// A node that listens at `::` is an IPv6 node, as in Go, where the socket is for `tcp6` only: IPv4
/// connections are refused, and nobody is told of an IPv4 address, not even one that the router has.
/// The node can still dial IPv4 peers.
#[tokio::test]
async fn a_listener_at_any_ipv6_address_takes_no_ipv4() {
    if std::net::TcpListener::bind("[::1]:0").is_err() {
        return; // This machine has no IPv6.
    }
    let peer = bind(ed(), ModernConfig::default()).await;
    // Another program may have or get the same port at 127.0.0.1.
    let mut tries = 0;
    let node = loop {
        let any = "[::]:0".parse().unwrap();
        let node = ModernServer::bind(any, ed(), ModernConfig::default());
        let node = node.await.unwrap();
        let v4 = ("127.0.0.1", node.listen_addr().port());
        match TcpStream::connect(v4).await {
            Err(err) if err.kind() == io::ErrorKind::ConnectionRefused => break node,
            other => assert!(tries < 5, "{other:?}"),
        }
        tries += 1;
        node.stop().await;
    };
    let port = node.listen_addr().port();

    node.dial(peer.listen_addr(), None).await.unwrap();
    let v6 = SocketAddr::new("::1".parse().unwrap(), port);
    let session = peer.dial(v6, Some(node.local_peer_id())).await.unwrap();
    assert_eq!(session.remote_addr(), v6);
    let interfaces = node.shared.interface_ips.read().clone();
    assert_eq!(interfaces.len(), 2);
    let external = "/ip4/198.51.100.7/tcp/9".parse::<Multiaddr>().unwrap();
    node.set_extra_advertised_addrs(vec![external.to_vec()]);
    let told = session.identify().await.unwrap();
    assert_eq!(told.listen_addrs, vec![encode_tcp_multiaddr(v6)]);
    node.stop().await;
    peer.stop().await;
}

/// An IPv4-mapped address to listen at is the IPv4 one, and the server knows itself there.
#[tokio::test]
async fn a_server_at_an_ipv4_mapped_address_is_an_ipv4_server() {
    let mapped: SocketAddr = "[::ffff:127.0.0.1]:0".parse().unwrap();
    let bound = ModernServer::bind(mapped, ed(), ModernConfig::default());
    let inner = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let at = SocketAddr::new(mapped.ip(), inner.local_addr().unwrap().port());
    let started = ModernServer::start(inner, at, ed(), ModernConfig::default(), None);
    for node in [bound.await.unwrap(), started] {
        let at = SocketAddr::from(([127, 0, 0, 1], node.listen_addr().port()));
        assert_eq!(node.listen_addr(), at);
        assert!(matches!(
            node.dial(at, None).await,
            Err(ModernError::NoAddress)
        ));
        node.stop().await;
    }
}

/// Go dials `/ip6` addresses on `tcp6`, which knows no way to an IPv4-mapped one.
#[tokio::test]
async fn an_ipv4_mapped_address_is_not_dialed() {
    let target = bind(ed(), ModernConfig::default()).await;
    let node = bind(ed(), ModernConfig::default()).await;
    let mapped = SocketAddr::new(
        "::ffff:127.0.0.1".parse().unwrap(),
        target.listen_addr().port(),
    );
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    let refused = node.dial_any(&[mapped], None, deadline).await;
    assert!(matches!(refused, Err(ModernError::NoAddress)));
    node.stop().await;
    target.stop().await;
}

/// Once one address has answered, the attempts at the others are dropped.
#[tokio::test]
async fn dialing_stops_at_the_first_address_that_answers() {
    let target = bind(ed(), ModernConfig::default()).await;
    let node = bind(ed(), ModernConfig::default()).await;
    // The lower port is dialed first, so this attempt is under way when the other one wins.
    let mut lower = (1024..target.listen_addr().port()).rev();
    let silent = lower
        .find_map(|port| std::net::TcpListener::bind(("127.0.0.1", port)).ok())
        .unwrap();
    silent.set_nonblocking(true).unwrap();
    let silent = TcpListener::from_std(silent).unwrap();
    let attempt = async {
        loop {
            // The port was free until now, so others may still dial whoever had it before.
            let (tcp, from) = silent.accept().await.unwrap();
            if from == node.listen_addr() {
                break tcp;
            }
        }
    };
    let attempt = tokio::time::timeout(Duration::from_secs(5), attempt);
    let (attempt, session) = tokio::join!(attempt, async {
        let addrs = [silent.local_addr().unwrap(), target.listen_addr()];
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        node.dial_any(&addrs, Some(target.local_peer_id()), deadline)
            .await
            .unwrap()
    });
    assert_eq!(session.remote_addr(), target.listen_addr());
    let mut sent = Vec::new();
    let mut attempt = attempt.expect("the lower port is dialed");
    let read = tokio::io::AsyncReadExt::read_to_end(&mut attempt, &mut sent);
    let end = tokio::time::timeout(Duration::from_secs(2), read).await;
    let end = end.expect("the losing connection is closed").unwrap_err();
    assert_eq!(end.kind(), io::ErrorKind::ConnectionReset);
    assert_eq!(node.connected_peers(), vec![target.local_peer_id().clone()]);
    node.stop().await;
    target.stop().await;
}

/// Connections leave from the port we listen on, which is how a node behind a NAT learns its public
/// address (`TestSimultaneousDialReuseportPreservesListenPortForNAT`), or from any other when a
/// connection to the same address has that one. They end in a reset, so the port is free at once.
#[tokio::test]
async fn connections_leave_from_the_listen_port() {
    for (remote, listen) in [
        ("127.0.0.1:0", "127.0.0.1:0"),
        ("127.0.0.1:0", "0.0.0.0:0"),
        ("[::1]:0", "[::]:0"),
    ] {
        let remote = match TcpListener::bind(remote).await {
            Err(_) if remote.starts_with('[') => continue, // This machine has no IPv6.
            bound => bound.unwrap(),
        };
        let to = remote.local_addr().unwrap();
        let node = ModernServer::bind(listen.parse().unwrap(), ed(), ModernConfig::default());
        let node = Arc::new(node.await.unwrap());
        let port = node.listen_addr().port();
        let connect = || async {
            let dial = tokio::spawn({
                let node = Arc::clone(&node);
                async move { node.dial(to, None).await.map(drop) }
            });
            let accepted = tokio::time::timeout(Duration::from_secs(5), remote.accept()).await;
            let (tcp, from) = accepted.expect("no connection").unwrap();
            (dial, tcp, from.port() == port)
        };
        let (first, mut tcp, reused) = connect().await;
        assert!(reused, "{listen}");
        let (second, _tcp, reused) = connect().await;
        assert!(!reused, "{listen}");
        for dial in [first, second] {
            dial.abort();
            assert!(dial.await.unwrap_err().is_cancelled());
        }
        let end = tokio::io::AsyncReadExt::read_to_end(&mut tcp, &mut Vec::new()).await;
        assert_eq!(end.unwrap_err().kind(), io::ErrorKind::ConnectionReset);
        let (third, _tcp, reused) = connect().await;
        assert!(reused, "{listen}");
        third.abort();
        node.stop().await;
    }
}

/// Two nodes that dial each other at the same moment from their listen ports may share one
/// connection, on which both start the handshake. This is told from other failures
/// (`TestIsSimultaneousOpenDialErrClassification`).
#[tokio::test]
async fn a_simultaneous_open_is_told_from_other_failures() {
    let remote = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let to = remote.local_addr().unwrap();
    let config = ModernConfig {
        handshake_timeout: Duration::from_millis(300),
        ..ModernConfig::default()
    };
    let node = bind(ed(), config).await;
    let other = ed();
    for (case, want) in [
        ("hangs up", true),
        ("hangs up during Noise", true),
        ("sends 32 bytes", true),
        ("sends 79 bytes", true),
        ("sends 80 bytes", false),
        ("has another protocol", false),
        ("is someone else", false),
        ("hangs up after Noise", false),
        ("is silent", false),
    ] {
        let answer = async {
            let (mut tcp, _) = remote.accept().await.unwrap();
            if let Some(size) = case.strip_prefix("sends ") {
                // It is dialing as well.
                let size: u8 = size.trim_end_matches(" bytes").parse().unwrap();
                dialer_select(&mut tcp, &[NOISE_PROTOCOL_ID]).await.unwrap();
                tcp.write_all(&[0, size]).await.unwrap();
                tcp.write_all(&vec![9; size.into()]).await.unwrap();
                return Some(tcp);
            }
            match case {
                "hangs up" => return None,
                "is silent" => return Some(tcp),
                "has another protocol" => {
                    let _ = listener_select(&mut tcp, &["/tls/1.0.0"]).await;
                    return None;
                }
                _ => {}
            }
            let agreed = listener_select(&mut tcp, &[NOISE_PROTOCOL_ID]).await;
            assert_eq!(agreed.unwrap(), NOISE_PROTOCOL_ID);
            if case == "hangs up during Noise" {
                tcp.read_exact(&mut [0; 34]).await.unwrap();
            } else {
                let _ = handshake_responder(tcp, &other).await;
            }
            None
        };
        let expected = match case {
            "is someone else" => ed().peer_id(),
            _ => other.peer_id(),
        };
        let err = dial_error(&node, &[to], Some(&expected), answer).await;
        let told = matches!(err, ModernError::SimultaneousOpen);
        assert_eq!(told, want, "a remote that {case}: {err}");
    }

    // Not when another address took too long.
    let silent = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addrs = [to, silent.local_addr().unwrap()];
    let hang_up = async { drop(remote.accept().await.unwrap()) };
    let err = dial_error(&node, &addrs, None, hang_up).await;
    assert!(matches!(err, ModernError::Timeout), "{err}");

    // Nor when that was before. Eight addresses are dialed at once, and the one with the highest port
    // in the place of the first of them that is given up. That needs the one thread of this runtime,
    // where the attempts, a task each, ask for a place in the order in which they are begun.
    let mut listeners = Vec::new();
    for _ in 0..9 {
        listeners.push(TcpListener::bind("127.0.0.1:0").await.unwrap());
    }
    listeners.sort_by_key(|listener| listener.local_addr().unwrap().port());
    let addrs: Vec<_> = listeners.iter().map(|l| l.local_addr().unwrap()).collect();
    let last_hangs_up = async {
        let last = loop {
            // Others may still dial whoever had the port before.
            let (tcp, from) = listeners[8].accept().await.unwrap();
            if from == node.listen_addr() {
                break tcp;
            }
        };
        tokio::time::sleep(Duration::from_millis(150)).await;
        drop(last);
    };
    let err = dial_error(&node, &addrs, None, last_hangs_up).await;
    assert!(matches!(err, ModernError::Timeout), "{err}");
    node.stop().await;
}

/// Why `node` reaches none of `addrs`, while `remote` does its part. It need not come to its end: the
/// node may have given an attempt up before, and macOS may drop the reset of a connection that left
/// from the listen port.
async fn dial_error<T>(
    node: &ModernServer,
    addrs: &[SocketAddr],
    expected: Option<&ModernPeerId>,
    remote: impl Future<Output = T>,
) -> ModernError {
    let remote = async {
        let _open = remote.await;
        std::future::pending::<()>().await;
    };
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    tokio::select! {
        () = remote => unreachable!(),
        dialed = node.dial_any(addrs, expected, deadline) => dialed.map(drop).unwrap_err(),
    }
}

/// No more than 160 dials are under way, whoever they are for (`ConcurrentFdDials`). The others
/// wait for their turn, and only then their time starts to run.
#[tokio::test]
async fn dials_to_all_peers_share_one_limit() {
    let silent = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let node = Arc::new(bind(ed(), ModernConfig::default()).await);
    let others = node.shared.dial_slots.acquire_many(159).await.unwrap();
    let dial = |_| {
        let (node, addr) = (Arc::clone(&node), silent.local_addr().unwrap());
        tokio::spawn(async move {
            let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
            node.dial_any(&[addr], None, deadline).await.map(drop)
        })
    };
    let dials = [(); 3].map(dial);
    let accept = |limit| tokio::time::timeout(Duration::from_millis(limit), silent.accept());
    let (first, _) = accept(5000).await.expect("the 160th").unwrap();
    assert!(accept(200).await.is_err(), "the 161st");
    drop(first);
    let (second, _) = accept(5000).await.expect("the next in line").unwrap();
    assert!(accept(200).await.is_err(), "the 161st");
    // A dial that nobody waits for any more gives up its place.
    drop(second);
    let _third = accept(5000).await.expect("the last in line").unwrap();
    for dial in &dials {
        dial.abort();
    }
    drop(others);
    wait_until("all places are free", || {
        node.shared.dial_slots.available_permits() == 160
    })
    .await;
    node.stop().await;
}

/// What becomes of a dial to a public IPv6 address is remembered, and such addresses are left out
/// once they lead nowhere (`blackHoleDetector`).
#[tokio::test]
async fn dials_to_public_ipv6_addresses_are_watched() {
    let node = bind(ed(), ModernConfig::default()).await;
    let target = bind(ed(), ModernConfig::default()).await;
    // An address for examples, which nobody has. All connections that may be open with it are, so
    // that nothing is sent there.
    let nowhere: SocketAddr = "[3fff::1]:9".parse().unwrap();
    let limiter = &node.shared.conn_limiter;
    let open = |_| limiter.open(nowhere.ip(), false, Instant::now()).unwrap();
    let _open: Vec<ConnPermit> = (0..8).map(open).collect();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    let failed = node.dial_any(&[nowhere], None, deadline).await;
    assert!(matches!(failed, Err(ModernError::TooManyConnections)));
    let watched = &node.shared.black_hole;
    assert_eq!(watched.results(), [false]);
    for _ in 0..99 {
        drop(watched.attempt(&nowhere));
    }
    let refused = node.dial_any(&[nowhere], None, deadline).await;
    assert!(matches!(refused, Err(ModernError::NoAddress)));
    let addrs = [nowhere, target.listen_addr()];
    let dial = node.dial_any(&addrs, Some(target.local_peer_id()), deadline);
    assert!(dial.await.is_ok());
    assert_eq!(watched.results().len(), 100);
    node.stop().await;
    target.stop().await;
}

/// `Swarm.filterKnownUndialables`: a peer cannot make us dial ourselves or a meaningless address.
#[tokio::test]
async fn addresses_that_cannot_be_the_peer_are_not_dialed() {
    let any = "0.0.0.0:0".parse().unwrap();
    let node = ModernServer::bind(any, ed(), ModernConfig::default());
    let node = node.await.unwrap();
    let port = node.listen_addr().port();
    let kept: SocketAddr = "203.0.113.7:9".parse().unwrap();
    let addrs = [
        SocketAddr::new("0.0.0.0".parse().unwrap(), 9),
        SocketAddr::new("::".parse().unwrap(), 9),
        SocketAddr::new("fe80::1".parse().unwrap(), 9),
        SocketAddr::new("127.0.0.1".parse().unwrap(), port),
        kept,
        kept,
    ];
    assert_eq!(node.shared.dialable_addrs(&addrs), vec![kept]);
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    let refused = node.dial_any(&addrs[..4], None, deadline).await;
    assert!(matches!(refused, Err(ModernError::NoAddress)));
    node.stop().await;
}

/// A listener for one family does not answer at the other addresses of the machine, so whoever does at
/// our port is somebody else. go-libp2p knows itself by `InterfaceListenAddresses`, which has
/// addresses of that family then.
#[tokio::test]
async fn our_port_at_an_address_we_do_not_listen_on_is_a_peer() {
    for (listen, others) in [("0.0.0.0:9", 0..2), ("[::]:9", 2..4)] {
        let inner = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let listen = listen.parse().unwrap();
        let node = ModernServer::start(inner, listen, ed(), ModernConfig::default(), None);
        let ours = ["2001:db8::5", "192.0.2.5"].map(|ip| ip.parse::<IpAddr>().unwrap());
        node.shared.interface_ips.write().extend(ours);
        let at = ["[::1]:9", "[2001:db8::5]:9", "127.0.0.1:9", "192.0.2.5:9"];
        let at = at.map(|addr| addr.parse().unwrap());
        assert_eq!(
            node.shared.dialable_addrs(&at),
            at[others.clone()],
            "{listen}"
        );
        // Nor do we tell others that we are there.
        let told = [1, 3].map(|i| (i, encode_tcp_multiaddr(at[i])));
        let told = told.into_iter().filter(|(i, _)| !others.contains(i));
        let told: Vec<Vec<u8>> = told.map(|(_, addr)| addr).collect();
        assert_eq!(node.advertised_addrs(), told, "{listen}");
        node.stop().await;
    }
}

/// The limits go-libp2p has on a machine with next to no memory.
fn small() -> ModernConfig {
    ModernConfig {
        limit_memory_mib: 0,
        ..ModernConfig::default()
    }
}

/// `limit` for everything but the pings of one stream together.
fn stream_limits(limit: Duration) -> StreamLimits {
    StreamLimits {
        negotiation: limit,
        push: limit,
        ping: limit,
        ping_total: limit * 100,
        kad_idle: limit,
    }
}

#[test]
fn stream_limits_match_go_libp2p() {
    let limits = StreamLimits::default();
    assert_eq!(limits.negotiation, Duration::from_secs(10));
    assert_eq!(limits.push, Duration::from_secs(5));
    assert_eq!(limits.ping, Duration::from_secs(10));
    assert_eq!(limits.ping_total, Duration::from_secs(30));
    assert_eq!(limits.kad_idle, Duration::from_secs(60));
}

/// Waits until `session` has no stream left and no task that serves one: only `holders` keep it.
async fn wait_until_idle(what: &str, session: &Arc<ModernPeerSession>, holders: usize) {
    wait_until(what, || {
        session.yamux().active_streams() == 0 && Arc::strong_count(session) == holders
    })
    .await;
}

/// Two connected servers: ours with short limits, the remote's session, and our end of it, which
/// the peer table, the router and the test hold.
async fn limited(
    stream_limits: StreamLimits,
) -> (
    [ModernServer; 2],
    Arc<ModernPeerSession>,
    Arc<ModernPeerSession>,
) {
    let config = ModernConfig {
        stream_limits,
        ..small()
    };
    let server = bind(ed(), config).await;
    let remote = bind(ed(), ModernConfig::default()).await;
    let theirs = remote
        .dial(server.listen_addr(), Some(server.local_peer_id()))
        .await
        .unwrap();
    theirs.identified().await;
    wait_until("the server has the session", || server.peer_count() == 1).await;
    let ours = server.session(remote.local_peer_id()).unwrap();
    ours.identified().await;
    wait_until_idle("identified", &ours, 3).await;
    ([server, remote], theirs, ours)
}

/// A `FIND_NODE` request with its length. `find_node` sends one and ends its side.
const LOOKUP: &[u8] = b"\x07\x08\x04\x12\x03key";

/// How the remote sees a stream end: `Ok` for a `FIN`, the error for a `RST`.
async fn end_of(stream: &mut YamuxStream) -> Result<(), io::ErrorKind> {
    let mut said = Vec::new();
    let end = tokio::time::timeout(Duration::from_secs(5), stream.read_to_end(&mut said)).await;
    end.expect("the stream stays open")
        .map(drop)
        .map_err(|e| e.kind())
}

/// A stream on which the remote says nothing, or stops halfway, is reset after 10 s, as go-libp2p
/// does. All slots, buffers and tasks are free then, and even before that we can open streams of
/// our own.
#[tokio::test]
async fn streams_that_never_agree_on_a_protocol_are_reset() {
    let (servers, theirs, ours) = limited(stream_limits(Duration::from_secs(2))).await;
    let mut silent = Vec::new();
    for i in 0..128 {
        let mut stream = theirs.yamux().open_stream().await.unwrap();
        let said: &[u8] = [&b""[..], b"\x13/multistream", b"\x13/multistream/1.0.0\n"][i % 3];
        stream.write_all(said).await.unwrap();
        silent.push(stream);
    }
    wait_until("the remote has every slot", || {
        ours.yamux().active_streams() == 128
    })
    .await;
    ours.ping().await.expect("our own streams still work");

    for stream in &mut silent {
        assert_eq!(end_of(stream).await, Err(io::ErrorKind::ConnectionReset));
    }
    wait_until_idle("the silent streams are gone", &ours, 3).await;
    theirs.ping().await.expect("the remote may open streams");
    for server in servers {
        server.stop().await;
    }
}

/// A stream that ends or breaks the rules during the negotiation is reset at once. One that speaks
/// something else altogether is closed, because go-multistream does that itself.
#[tokio::test]
async fn a_failed_negotiation_resets_the_stream() {
    let (servers, theirs, ours) = limited(stream_limits(Duration::from_secs(60))).await;
    let reset = Err(io::ErrorKind::ConnectionReset);
    for (said, end) in [
        (&b""[..], reset),
        (b"\x13/multistream", reset),
        (b"\x13/multistream/1.0.0\n\x00", reset),
        (b"\x13/multistream/1.0.0\n\x05/none", reset),
        (b"\x05nope\n", Ok(())),
    ] {
        let mut stream = theirs.yamux().open_stream().await.unwrap();
        stream.write_all(said).await.unwrap();
        if [0, 13].contains(&said.len()) {
            stream.shutdown().await.unwrap();
        }
        assert_eq!(end_of(&mut stream).await, end, "{said:?}");
    }
    wait_until_idle("the streams are gone", &ours, 3).await;
    for server in servers {
        server.stop().await;
    }
}

/// The remote agrees on a protocol and falls silent, or stops within a message. go-libp2p resets
/// the stream, but closes one for pings.
#[tokio::test]
async fn silent_streams_end_after_the_negotiation() {
    let (servers, theirs, ours) = limited(stream_limits(Duration::from_millis(500))).await;
    let reset = Err(io::ErrorKind::ConnectionReset);
    let mut open = Vec::new();
    for (protocol, end) in [
        (IDENTIFY_PROTOCOL_ID, Ok(())),
        (IDENTIFY_PUSH_PROTOCOL_ID, reset),
        (PING_PROTOCOL_ID, Ok(())),
        (KAD_PROTOCOL_ID, reset),
    ] {
        for said in [&b""[..], &[20; 10]] {
            let mut stream = theirs.open_protocol_stream(protocol).await.unwrap();
            stream.write_all(said).await.unwrap();
            open.push((stream, protocol, end));
        }
    }
    for (stream, protocol, end) in &mut open {
        assert_eq!(end_of(stream).await, *end, "{protocol}");
    }
    wait_until_idle("the silent streams are gone", &ours, 3).await;
    for server in servers {
        server.stop().await;
    }
}

/// The limits count from one message to the next, so a stream in use stays open, except that pings
/// have a limit for all of them. `/znn/eth/1` has none once it is negotiated.
#[tokio::test]
async fn streams_in_use_keep_going() {
    let limit = Duration::from_secs(1);
    let limits = StreamLimits {
        ping_total: limit * 4,
        ..stream_limits(limit)
    };
    let (servers, theirs, ours) = limited(limits).await;
    let mut eth = theirs.open_eth_stream().await.unwrap();
    let mut ping = theirs.open_protocol_stream(PING_PROTOCOL_ID).await.unwrap();
    let mut kad = theirs.open_protocol_stream(KAD_PROTOCOL_ID).await.unwrap();
    let started = Instant::now();
    while started.elapsed() < limit * 2 {
        request_ping(&mut ping).await.expect("ping");
        kad.write_all(LOOKUP).await.unwrap();
        let mut len = [0u8];
        kad.read_exact(&mut len).await.expect("lookup");
        assert!(len[0] < 0x80, "one byte says how long the answer is");
        let mut answer = vec![0u8; usize::from(len[0])];
        kad.read_exact(&mut answer).await.expect("answer");
        tokio::time::sleep(limit / 10).await;
    }
    while request_ping(&mut ping).await.is_ok() {
        assert!(started.elapsed() < limit * 8, "pings go on for good");
        tokio::time::sleep(limit / 10).await;
    }
    assert!(started.elapsed() >= limit * 4, "{:?}", started.elapsed());

    eth.write_msg(3, b"still here").await.unwrap();
    let mut incoming = servers[0].accept_eth_stream().await.unwrap();
    assert_eq!(incoming.stream.read_msg().await.unwrap().1, b"still here");
    drop((incoming, eth, kad));
    wait_until_idle("the streams are gone", &ours, 3).await;
    for server in servers {
        server.stop().await;
    }
}

/// One Yamux frame of the remote's.
fn frame(kind: u8, flags: u8, id: u32, data: &[u8]) -> Vec<u8> {
    let mut out = vec![0, kind, 0, flags];
    out.extend_from_slice(&id.to_be_bytes());
    out.extend_from_slice(&(data.len() as u32).to_be_bytes());
    out.extend_from_slice(data);
    out
}

/// A multistream message.
fn ms(msg: &str) -> Vec<u8> {
    [&[msg.len() as u8 + 1], msg.as_bytes(), b"\n"].concat()
}

/// What the remote says to get `protocol`, and then on it.
fn ask(protocol: &str, data: &[u8]) -> Vec<u8> {
    let header = ms(multistream::MULTISTREAM_PROTOCOL_ID);
    [header, ms(protocol), data.to_vec()].concat()
}

/// A connection of `server` whose remote the test plays frame by frame, over a pipe that holds
/// `size` bytes. The router and the test hold the session.
fn piped(
    server: &ModernServer,
    size: usize,
    write_timeout: Duration,
) -> (Arc<ModernPeerSession>, tokio::io::DuplexStream) {
    piped_from(&ed(), server, size, write_timeout)
}

/// [`piped`] with a remote of our choice.
fn piped_from(
    id: &ModernIdentity,
    server: &ModernServer,
    size: usize,
    write_timeout: Duration,
) -> (Arc<ModernPeerSession>, tokio::io::DuplexStream) {
    let (io, raw) = tokio::io::duplex(size);
    let (r, w) = tokio::io::split(io);
    let keep_alive = Duration::from_secs(30);
    let yamux = YamuxSession::start(r, w, YamuxRole::Server, write_timeout, keep_alive);
    let remote = (id.peer_id(), id.public_key());
    // Loopback has no limit on Identify pushes.
    let from = "203.0.113.7:9".parse().unwrap();
    let session = ModernPeerSession::new(remote, from, server.listen_addr(), true, Arc::new(yamux));
    tokio::spawn(run_inbound_stream_router(
        Arc::clone(&server.shared),
        Arc::clone(&session),
    ));
    (session, raw)
}

/// A remote that reads nothing at all: what we want to say waits for the full queues, some of it
/// already the first message of the negotiation. The limits hold there too. The answer to an
/// Identify request has none of its own; the connection ends in its place.
#[tokio::test]
async fn streams_of_a_remote_that_does_not_read_end() {
    const STREAMS: u32 = 100;
    let limit = Duration::from_millis(500);
    let config = ModernConfig {
        stream_limits: stream_limits(limit),
        ..ModernConfig::default()
    };
    let server = bind(ed(), config).await;
    for (what, said) in [
        ("negotiation", ask("/none/1", &ms("/none/2").repeat(20))),
        (IDENTIFY_PROTOCOL_ID, ask(IDENTIFY_PROTOCOL_ID, b"")),
        (PING_PROTOCOL_ID, ask(PING_PROTOCOL_ID, &[7; 32 * 20])),
        (KAD_PROTOCOL_ID, ask(KAD_PROTOCOL_ID, &LOOKUP.repeat(20))),
    ] {
        let identify = what == IDENTIFY_PROTOCOL_ID;
        let connection = if identify { limit } else { limit * 100 };
        let (session, mut raw) = piped(&server, 64, connection);
        for i in 0..STREAMS {
            let id = i * 2 + 1;
            let frames = [frame(1, 1, id, b""), frame(0, 0, id, &said)].concat();
            raw.write_all(&frames).await.unwrap();
        }
        // The queue takes some of the shorter answers.
        wait_until("streams wait", || Arc::strong_count(&session) > 2 + 10).await;
        wait_until_idle(what, &session, if identify { 1 } else { 2 }).await;
        assert_eq!(session.is_closed(), identify, "{what}");
        session.close().await;
    }
    server.stop().await;
}

/// What a Kademlia stream of go-zenon-v1 ends with: its DHT knows `FIND_NODE` with a key and
/// `PING`, and resets the stream on anything else (values and providers are switched off).
#[tokio::test]
async fn a_bad_kademlia_request_resets_the_stream() {
    let (servers, theirs, ours) = limited(stream_limits(Duration::from_secs(60))).await;
    let reset = Err(io::ErrorKind::ConnectionReset);
    for (what, said, end) in [
        ("no request", &b""[..], Ok(())),
        ("lookup", LOOKUP, Ok(())),
        ("ping", b"\x02\x08\x05", Ok(())),
        ("lookup without a key", b"\x02\x08\x04", reset),
        ("GET_VALUE", b"\x07\x08\x01\x12\x03key", reset),
        ("GET_PROVIDERS", b"\x07\x08\x03\x12\x03key", reset),
        ("unknown type", b"\x02\x08\x09", reset),
        ("not a message", b"\x02\xff\xff", reset),
        ("cut off", &LOOKUP[..4], reset),
    ] {
        let mut stream = theirs.open_protocol_stream(KAD_PROTOCOL_ID).await.unwrap();
        stream.write_all(said).await.unwrap();
        stream.shutdown().await.unwrap();
        assert_eq!(end_of(&mut stream).await, end, "{what}");
    }
    wait_until_idle("the streams are gone", &ours, 3).await;
    for server in servers {
        server.stop().await;
    }
}

/// The next frame the remote gets, apart from pings: type, flags, stream id and length.
async fn next_header<R: tokio::io::AsyncRead + Unpin>(raw: &mut R) -> (u8, u8, u32, u32) {
    let mut h = [0, 2, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];
    while h[1] == 2 {
        let read = tokio::time::timeout(Duration::from_secs(5), raw.read_exact(&mut h));
        read.await.expect("no frame").unwrap();
    }
    let length = u32::from_be_bytes([h[8], h[9], h[10], h[11]]);
    if h[1] == 0 {
        raw.read_exact(&mut vec![0; length as usize]).await.unwrap();
    }
    let id = u32::from_be_bytes([h[4], h[5], h[6], h[7]]);
    (h[1], h[3], id, length)
}

/// An `RST` says why, in go-libp2p's codes.
#[tokio::test]
async fn resets_carry_the_error_code_of_go_libp2p() {
    let server = bind(ed(), ModernConfig::default()).await;
    let (session, mut raw) = piped(&server, 64 * 1024, Duration::from_secs(10));
    let push = ask(IDENTIFY_PUSH_PROTOCOL_ID, b"\x00");
    let mut cases = vec![push; 11];
    cases.push([ms(multistream::MULTISTREAM_PROTOCOL_ID), vec![0]].concat());
    cases.push(ask(KAD_PROTOCOL_ID, b"\x02\x08\x09"));
    let mut codes = Vec::new();
    for (i, said) in cases.iter().enumerate() {
        let id = i as u32 * 2 + 1;
        let frames = [frame(1, 1, id, b""), frame(0, 0, id, said)].concat();
        raw.write_all(&frames).await.unwrap();
        loop {
            let (_, flags, of, length) = next_header(&mut raw).await;
            assert_eq!(of, id);
            // `FIN` or `RST`
            if flags & 4 != 0 {
                break;
            }
            if flags & 8 != 0 {
                codes.push(length);
                break;
            }
        }
    }
    assert_eq!(codes, [0x1003, 0x1001, 0]);
    session.close().await;
    server.stop().await;
}

/// Opens streams over a connection the test plays the remote of.
struct RawStreams {
    raw: tokio::io::DuplexStream,
    next: u32,
}

impl RawStreams {
    /// Opens `n` streams at once and says `said` on each. Returns their ids.
    async fn open(&mut self, n: u32, said: &[u8]) -> Vec<u32> {
        let ids: Vec<u32> = (0..n).map(|i| self.next + i * 2).collect();
        self.next += n * 2;
        let frames = |id: &u32| [frame(1, 1, *id, b""), frame(0, 0, *id, said)].concat();
        let burst: Vec<u8> = ids.iter().flat_map(frames).collect();
        self.raw.write_all(&burst).await.unwrap();
        ids
    }

    /// What becomes of streams that name no protocol: whether each is served, or the error code
    /// of its `RST`.
    async fn fates(&mut self, ids: &[u32]) -> Vec<Result<(), u32>> {
        let mut fates = HashMap::new();
        while fates.len() < ids.len() {
            let (kind, flags, id, length) = next_header(&mut self.raw).await;
            // Our side of the negotiation is the first data.
            if ids.contains(&id) && (kind == 0 || flags & 8 != 0) {
                let refused = flags & 8 != 0;
                fates.insert(id, if refused { Err(length) } else { Ok(()) });
            }
        }
        ids.iter().map(|id| fates[id]).collect()
    }
}

/// Streams count once they are admitted, as in go-libp2p. Of a burst over two connections exactly
/// as many get in as there is room for, the first ones of each, and the others are told why not.
#[tokio::test]
async fn a_burst_of_streams_fills_the_room_there_is() {
    let server = bind(ed(), small()).await;
    let id = ed();
    let mut sessions = Vec::new();
    let mut remotes = Vec::new();
    for _ in 0..2 {
        let (session, raw) = piped_from(&id, &server, 1 << 20, Duration::from_secs(10));
        server.shared.admit_session(&session).await.unwrap();
        sessions.push(session);
        remotes.push(RawStreams { raw, next: 1 });
    }
    let peer = &id.peer_id();
    let limiter = &server.shared.stream_limiter;
    let open =
        |all, unnamed| wait_until("streams", move || limiter.open_by(peer) == (all, unnamed));
    let [a, b] = &mut remotes[..] else {
        unreachable!()
    };
    a.open(64, &ask(ETH_PROTOCOL_ID, b"")).await;
    a.open(64, &ask(KAD_PROTOCOL_ID, b"")).await;
    open(128, 0).await;
    b.open(2, &ask(PING_PROTOCOL_ID, b"")).await;
    let silent = b.open(120, b"").await;
    assert_eq!(b.fates(&silent).await, vec![Ok(()); 120]);
    open(250, 120).await;

    let (more_a, more_b) = tokio::join!(a.open(20, b""), b.open(20, b""));
    let (fates_a, fates_b) = tokio::join!(a.fates(&more_a), b.fates(&more_b));
    let served = [&fates_a, &fates_b].map(|f| f.iter().take_while(|f| f.is_ok()).count());
    assert_eq!(served.iter().sum::<usize>(), 6, "{fates_a:?} {fates_b:?}");
    for (fates, served) in [fates_a, fates_b].iter().zip(served) {
        assert_eq!(fates[served..], vec![Err(0x1002); 20 - served]);
    }
    open(256, 126).await;
    let active = sessions.iter().map(|s| s.yamux().active_streams());
    assert_eq!(active.sum::<usize>(), 256, "the refused ones are gone");
    server.stop().await;
}

/// The streams of one peer count together, over all its connections (go-libp2p
/// `PeerBaseLimit.StreamsInbound`): eight of them do not get it eight times the memory. Whatever
/// ends a stream makes room for another.
#[tokio::test]
async fn the_streams_of_a_peer_count_together() {
    let server = bind(ed(), small()).await;
    let limiter = &server.shared.stream_limiter;
    let id = ed();
    let peer = &id.peer_id();
    let connect = || {
        let (session, raw) = piped_from(&id, &server, 1 << 20, Duration::from_secs(10));
        (session, RawStreams { raw, next: 1 })
    };
    let open =
        |all, unnamed| wait_until("streams", move || limiter.open_by(peer) == (all, unnamed));
    let (session, mut a) = connect();
    let (_, mut b) = connect();
    let kad = a.open(64, &ask(KAD_PROTOCOL_ID, b"")).await;
    a.open(2, &ask(PING_PROTOCOL_ID, b"")).await;
    b.open(64, &ask(ETH_PROTOCOL_ID, b"")).await;
    open(130, 0).await;
    a.open(20, b"").await;
    let silent = b.open(106, b"").await;
    let refused = [Err(0x1002)];
    open(256, 126).await;
    for remote in [&mut a, &mut b] {
        let over = remote.open(1, b"").await;
        assert_eq!(remote.fates(&over).await, refused);
    }

    // Neither our own streams nor another peer's count.
    let mut ours = session.yamux().open_stream().await.unwrap();
    ours.write_all(b"ours").await.unwrap();
    let (_other, raw) = piped(&server, 1 << 20, Duration::from_secs(10));
    let mut other = RawStreams { raw, next: 1 };
    let first = other.open(1, b"").await;
    assert_eq!(other.fates(&first).await, [Ok(())]);

    // An `RST`, a `FIN`, a broken rule, and the end of a request.
    let ends = [
        frame(1, 8, silent[0], b""),
        frame(0, 4, silent[1], b""),
        frame(0, 0, silent[2], b"\x00"),
    ];
    b.raw.write_all(&ends.concat()).await.unwrap();
    a.raw.write_all(&frame(0, 4, kad[0], b"")).await.unwrap();
    open(252, 124).await;
    let more = b.open(5, b"").await;
    let mut fates = vec![Ok(()); 4];
    fates.extend(refused);
    assert_eq!(b.fates(&more).await, fates);

    // The end of a connection, whose last streams nobody has accepted.
    let mut waiting = Vec::new();
    while let Ok(eth) = server.eth_rx.lock().await.try_recv() {
        waiting.push(eth);
    }
    assert_eq!(waiting.len(), 64);
    drop(a);
    open(256 - 85, 108).await;
    drop(b);
    open(64, 1).await;
    drop((waiting, other, first));
    wait_until("nothing is left", || limiter.is_idle()).await;
    server.stop().await;
}

/// The limits of each protocol, over all connections of a peer. A stream over one of them is reset
/// with go-libp2p's code; one that only Identify as a whole has no room for is reset without.
#[tokio::test]
async fn each_protocol_has_its_own_stream_limits() {
    let server = bind(ed(), small()).await;
    let id = ed();
    for (protocol, room, code) in [
        (PING_PROTOCOL_ID, 2, 0x1002),
        (KAD_PROTOCOL_ID, 64, 0x1002),
        (ETH_PROTOCOL_ID, 64, 0x1002),
        (IDENTIFY_PUSH_PROTOCOL_ID, 10, 0x1003),
    ] {
        let (_, raw) = piped_from(&id, &server, 1 << 20, Duration::from_secs(10));
        let mut remote = RawStreams { raw, next: 1 };
        let mut ids = remote.open(room, &ask(protocol, b"")).await;
        ids.extend(remote.open(3, &ask(protocol, b"")).await);
        let mut resets = Vec::new();
        while resets.len() < 3 {
            let (_, flags, of, length) = next_header(&mut remote.raw).await;
            if flags & 8 != 0 {
                resets.push((of, length));
            }
        }
        resets.sort_unstable();
        // The tasks of one burst may agree on their protocols in any order.
        assert!(resets.iter().all(|r| r.1 == code), "{protocol}: {resets:?}");
        let limiter = &server.shared.stream_limiter;
        let held = limiter.open_by(&id.peer_id());
        assert_eq!(held, (room as usize, 0), "{protocol}");
        drop(remote);
        while server.eth_rx.lock().await.try_recv().is_ok() {}
        wait_until("all of them are gone", || limiter.is_idle()).await;
    }
    server.stop().await;
}

/// How we end a stream of our own, as a go-zenon-v1 node does: with an error code when there is no
/// agreement on the protocol or we stop waiting for it, but without one for Identify; without one
/// too when the answer is no good; and with a `FIN` when all went well.
#[tokio::test]
async fn our_own_streams_say_how_they_end() {
    let server = bind(ed(), ModernConfig::default()).await;
    let (session, mut raw) = piped(&server, 64 * 1024, Duration::from_secs(10));
    let header = ms(multistream::MULTISTREAM_PROTOCOL_ID);
    let says = |msgs: &[&[u8]]| [&header[..], &msgs.concat()].concat();
    let (kad, identify) = (ms(KAD_PROTOCOL_ID), ms(IDENTIFY_PROTOCOL_ID));
    let info = server.shared.local_identify_info(server.listen_addr());
    let mut answer = Vec::new();
    multistream::encode_uvarint(info.encode_protobuf().len() as u64, &mut answer);
    answer.extend(info.encode_protobuf());

    let (rst, fin) = (8, 4);
    for (i, (protocol, reply, end)) in [
        (ETH_PROTOCOL_ID, says(&[b"\x03na\n"]), (rst, 0x1001)),
        (ETH_PROTOCOL_ID, says(&[&kad]), (rst, 0x1001)),
        (ETH_PROTOCOL_ID, header.clone(), (rst, 0x1001)),
        // go-multistream reads both messages before it judges the first.
        (ETH_PROTOCOL_ID, ms("/nope"), (rst, 0x1001)),
        (KAD_PROTOCOL_ID, says(&[b"\x03na\n"]), (rst, 0x1001)),
        (KAD_PROTOCOL_ID, says(&[&kad, b"\x02\xff\xff"]), (rst, 0)),
        (KAD_PROTOCOL_ID, says(&[&kad, b"\x02\x08\x04"]), (fin, 0)),
        (IDENTIFY_PROTOCOL_ID, says(&[b"\x03na\n"]), (rst, 0)),
        (IDENTIFY_PROTOCOL_ID, header.clone(), (rst, 0)),
        (IDENTIFY_PROTOCOL_ID, says(&[&identify, &answer]), (fin, 0)),
    ]
    .into_iter()
    .enumerate()
    {
        let id = i as u32 * 2 + 2;
        let mute = reply.len() <= header.len();
        let session = &session;
        let ask = async {
            let outcome = match protocol {
                IDENTIFY_PROTOCOL_ID => session.identify().await.map(drop),
                KAD_PROTOCOL_ID => session.find_node(b"key").await.map(drop),
                _ => session.open_protocol_stream(protocol).await.map(drop),
            };
            assert_eq!(outcome.is_ok(), end.0 == fin, "case {i}: {outcome:?}");
        };
        let limit = Duration::from_millis(if mute { 300 } else { 5000 });
        let ask = tokio::time::timeout(limit, ask);
        let play = async {
            assert_eq!(next_header(&mut raw).await, (1, 1, id, 0));
            raw.write_all(&frame(0, 0, id, &reply)).await.unwrap();
            let mut fins = 0;
            loop {
                let (_, flags, of, length) = next_header(&mut raw).await;
                assert_eq!(of, id);
                if flags & 8 != 0 {
                    break (rst, length);
                }
                // The requests end their side before they read the answer.
                fins += u32::from(flags & 4 != 0);
                if fins == 1 && end.0 == fin {
                    break (fin, 0);
                }
            }
        };
        let (asked, ended) = tokio::join!(ask, play);
        assert_eq!(asked.is_err(), mute, "case {i}");
        assert_eq!(ended, end, "case {i}: {protocol}");
        assert_eq!(session.yamux().active_streams(), 0, "case {i}");
    }
    session.close().await;
    server.stop().await;
}

/// A new stream goes to the connection that has the most of them already, or to the newest of
/// those with as many (`Swarm.bestConnToPeer`).
#[tokio::test]
async fn new_streams_go_to_the_connection_with_the_most() {
    let ours = bind(ed(), ModernConfig::default()).await;
    let theirs = bind(ed(), ModernConfig::default()).await;
    let peer = theirs.local_peer_id();
    let (mut sessions, mut held) = (Vec::new(), Vec::new());
    for i in 0..3 {
        let session = ours.dial(theirs.listen_addr(), Some(peer)).await.unwrap();
        session.identified().await;
        sessions.push(session);
        wait_until("they have identified us too", || {
            let sessions = theirs.sessions(ours.local_peer_id());
            sessions.len() == i + 1 && sessions.iter().all(|s| s.identified.is_cancelled())
        })
        .await;
    }
    let best = || {
        let best = ours.session(peer).unwrap();
        sessions.iter().position(|s| Arc::ptr_eq(s, &best)).unwrap()
    };
    wait_until("nothing is open", || {
        sessions.iter().all(|s| s.yamux().active_streams() == 0)
    })
    .await;
    assert_eq!(best(), 2, "the newest of equals");
    held.push(sessions[1].open_eth_stream().await.unwrap());
    assert_eq!(best(), 1);
    held.push(sessions[0].open_eth_stream().await.unwrap());
    assert_eq!(best(), 1, "the newest of equals");
    held.push(sessions[0].open_eth_stream().await.unwrap());
    assert_eq!(best(), 0);
    sessions[0].close().await;
    assert_eq!(best(), 1);
    ours.stop().await;
    theirs.stop().await;
}

/// The next frame with data the remote gets, with what is in it.
async fn next_data<R: tokio::io::AsyncRead + Unpin>(raw: &mut R) -> Vec<u8> {
    let mut h = [0; 12];
    let read = tokio::time::timeout(Duration::from_secs(5), raw.read_exact(&mut h));
    read.await.expect("no frame").unwrap();
    assert_eq!(h[1], 0, "not data: {h:?}");
    let mut data = vec![0; u32::from_be_bytes([h[8], h[9], h[10], h[11]]) as usize];
    raw.read_exact(&mut data).await.unwrap();
    data
}

/// A peer that is known to speak `/znn/eth/1` is not asked first: the proposal goes out with the
/// first write, and the answer is read before anything else (`Host.NewStream`). Any other peer is
/// asked, and remembered if it agrees.
#[tokio::test]
async fn a_known_protocol_is_used_without_waiting_for_the_answer() {
    let server = bind(ed(), ModernConfig::default()).await;
    let id = ed();
    let peer = id.peer_id();
    let (session, mut raw) = piped_from(&id, &server, 64 * 1024, Duration::from_secs(10));
    server.shared.admit_session(&session).await.unwrap();
    session.identified.cancel();
    let opening = ask(ETH_PROTOCOL_ID, b"");
    let limit = Duration::from_secs(5);

    // Nothing is known: the first stream waits for the answer, whatever it is.
    for (id, answer, ok) in [
        (2, ask("na", b""), false),
        (4, ask(ETH_PROTOCOL_ID, b"hi"), true),
    ] {
        assert!(!server.known_protocols(&peer).eth);
        let open = tokio::time::timeout(limit, server.open_eth_stream(&peer));
        let play = async {
            assert_eq!(next_header(&mut raw).await, (1, 1, id, 0));
            assert_eq!(next_data(&mut raw).await, opening);
            raw.write_all(&frame(0, 0, id, &answer)).await.unwrap();
        };
        let (opened, ()) = tokio::join!(open, play);
        let opened = opened.expect("open");
        assert_eq!(opened.is_ok(), ok, "{:?}", opened.err());
        if let Ok((_, mut stream)) = opened {
            let mut hi = [0; 2];
            stream.read_exact(&mut hi).await.unwrap();
            assert_eq!(&hi, b"hi");
            stream.get_ref().reset();
        }
        let code = if ok { 0 } else { 0x1001 };
        assert_eq!(next_header(&mut raw).await, (1, 8, id, code));
    }
    assert!(server.known_protocols(&peer).eth);

    // Known: the first write waits for nothing, and the answer decides about the first read.
    for (i, (answer, want)) in [
        (ask(ETH_PROTOCOL_ID, b"hi"), Ok(*b"hi")),
        (ask("na", b"hi"), Err(io::ErrorKind::InvalidData)),
        (
            [ms("/nope"), ms(ETH_PROTOCOL_ID)].concat(),
            Err(io::ErrorKind::InvalidData),
        ),
    ]
    .into_iter()
    .enumerate()
    {
        let id = 6 + 2 * i as u32;
        let open = tokio::time::timeout(limit, server.open_eth_stream(&peer));
        let (_, mut stream) = open.await.expect("open").unwrap();
        assert_eq!(next_header(&mut raw).await, (1, 1, id, 0));
        stream.write_all(b"hello").await.unwrap();
        assert_eq!(next_data(&mut raw).await, ask(ETH_PROTOCOL_ID, b"hello"));
        stream.write_all(b"again").await.unwrap();
        assert_eq!(next_data(&mut raw).await, b"again");
        let mut got = [0; 2];
        // The answer comes in two pieces.
        let (first, rest) = answer.split_at(7);
        raw.write_all(&frame(0, 0, id, first)).await.unwrap();
        let early = tokio::time::timeout(Duration::from_millis(50), stream.read_exact(&mut got));
        assert!(early.await.map_or(true, |read| read.is_err()), "case {i}");
        raw.write_all(&frame(0, 0, id, rest)).await.unwrap();
        for _ in 0..2 {
            let read = tokio::time::timeout(limit, stream.read_exact(&mut got));
            let read = read.await.expect("read").map(|_| got).map_err(|e| e.kind());
            assert_eq!(read, want, "case {i}");
            if read.is_ok() {
                break;
            }
        }
        stream.get_ref().reset();
        assert_eq!(next_header(&mut raw).await, (1, 8, id, 0));
    }

    // Whoever reads, or ends the stream, first proposes too.
    let (_, mut stream) = server.open_eth_stream(&peer).await.unwrap();
    assert_eq!(next_header(&mut raw).await, (1, 1, 12, 0));
    let mut got = [0; 2];
    let read = tokio::time::timeout(Duration::from_millis(50), stream.read(&mut got)).await;
    assert!(read.is_err());
    assert_eq!(next_data(&mut raw).await, opening);
    drop(stream);
    assert_eq!(next_header(&mut raw).await, (0, 4, 12, 0));
    let (_, mut stream) = server.open_eth_stream(&peer).await.unwrap();
    assert_eq!(next_header(&mut raw).await, (1, 1, 14, 0));
    stream.shutdown().await.unwrap();
    assert_eq!(next_data(&mut raw).await, opening);
    assert_eq!(next_header(&mut raw).await, (0, 4, 14, 0));
    server.stop().await;
}

/// A connection whose reads or writes panic.
#[derive(Clone)]
struct Panics {
    on_write: bool,
    /// Whether one of them has ended the node.
    ended_node: Arc<AtomicBool>,
}

impl Panics {
    fn now(&self) -> ! {
        if !zenon_common::panics::is_recovered() {
            self.ended_node.store(true, Ordering::SeqCst);
        }
        panic!("on purpose")
    }
}

impl tokio::io::AsyncRead for Panics {
    fn poll_read(
        self: Pin<&mut Self>,
        _: &mut std::task::Context<'_>,
        _: &mut tokio::io::ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        match self.on_write {
            true => Poll::Pending,
            false => self.now(),
        }
    }
}

impl tokio::io::AsyncWrite for Panics {
    fn poll_write(
        self: Pin<&mut Self>,
        _: &mut std::task::Context<'_>,
        data: &[u8],
    ) -> Poll<io::Result<usize>> {
        match self.on_write {
            true => self.now(),
            false => Poll::Ready(Ok(data.len())),
        }
    }

    fn poll_flush(self: Pin<&mut Self>, _: &mut std::task::Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }

    fn poll_shutdown(self: Pin<&mut Self>, _: &mut std::task::Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }
}

/// go-libp2p, go-multistream and go-yamux recover what panics between them and a stranger. The
/// connection ends, the node doesn't.
#[tokio::test]
async fn a_panic_in_a_handshake_or_a_session_ends_the_connection() {
    let identity = ModernIdentity::generate_ed25519().unwrap();
    let ended_node = Arc::new(AtomicBool::new(false));
    for on_write in [false, true] {
        let mut io = Panics {
            on_write,
            ended_node: Arc::clone(&ended_node),
        };
        let proposed = dialer_select(&mut io, &[NOISE_PROTOCOL_ID]).await;
        let answered = listener_select(&mut io, &[NOISE_PROTOCOL_ID]).await;
        let initiated = noise::handshake_initiator(io.clone(), &identity, None).await;
        for refused in [
            proposed.unwrap_err().to_string(),
            answered.unwrap_err().to_string(),
            initiated.err().expect("an error").to_string(),
        ] {
            assert!(
                refused.ends_with(" io error: panic: on purpose"),
                "{refused}"
            );
        }

        let (reader, writer) = tokio::io::split(io.clone());
        let session = YamuxSession::new(reader, writer, YamuxRole::Client);
        let opened = session.open_stream().await;
        let closed = async {
            while !session.is_closed() {
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
        };
        let closed = tokio::time::timeout(Duration::from_secs(5), closed).await;
        assert!(closed.is_ok(), "the session goes on without a half of it");
        if let Ok(mut stream) = opened {
            let read = tokio::time::timeout(Duration::from_secs(5), stream.read_u8()).await;
            assert!(read.expect("the stream waits for ever").is_err());
        }
    }
    let io = Panics {
        on_write: false,
        ended_node: Arc::clone(&ended_node),
    };
    let responded = handshake_responder(io, &identity).await;
    let refused = responded.err().expect("an error").to_string();
    assert_eq!(refused, "noise io error: panic: on purpose");
    assert!(!ended_node.load(Ordering::SeqCst));
}
