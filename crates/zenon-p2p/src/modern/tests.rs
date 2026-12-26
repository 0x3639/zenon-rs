//! [`ModernServer`] transport tests: loopback protocol suite, peer/IP/Kademlia caps, accept-error
//! retry, half-closed peers, progressive `/znn/eth/1` allocation, and `GoAway` flush.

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
    let ninth = dialer.dial(t1.listen_addr(), Some(t1.local_peer_id()));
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
    for from in ["203.0.113.7", "::ffff:203.0.113.7", "2001:db8:1:200::1"] {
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
            tokio::io::AsyncReadExt::read_to_end(tcp, &mut Vec::new())
                .await
                .unwrap();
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

/// Silent clients from many addresses share one limit of 64 handshakes in progress. It leaves
/// established connections alone.
#[tokio::test]
async fn handshakes_in_progress_are_capped_over_all_addresses() {
    let server = bind(ed(), ModernConfig::default()).await;
    let c = bind(ed(), ModernConfig::default()).await;
    let session = c
        .dial(server.listen_addr(), Some(server.local_peer_id()))
        .await
        .unwrap();
    let mut stallers = Vec::new();
    for _ in 0..64 {
        stallers.push(TcpStream::connect(server.listen_addr()).await.unwrap());
    }
    assert!(!is_refused(&mut stallers[63]).await);
    let mut late = TcpStream::connect(server.listen_addr()).await.unwrap();
    assert!(is_refused(&mut late).await, "a 65th handshake");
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

/// Carry-over: the Kademlia routing table never exceeds `MAX_KAD_PEERS` and `FIND_NODE`
/// answers with at most `k` peers (go-zenon-v1 `DHTBucketSize` = 16), never the one asking.
#[tokio::test]
async fn kademlia_table_is_capped_at_256_and_find_node_returns_k() {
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
    assert_eq!(server.kad_peers().len(), protocols::MAX_KAD_PEERS);
    let client = bind(ed(), ModernConfig::default()).await;
    let session = client
        .dial(server.listen_addr(), Some(server.local_peer_id()))
        .await
        .unwrap();
    let found = session.find_node(ed().peer_id().as_bytes()).await.unwrap();
    assert_eq!(found.len(), 16);

    // Whoever asks is not part of the answer, unless it asks for itself.
    let me = client.local_peer_id().clone();
    server.add_kad_peer(me.clone(), client.advertised_addrs());
    for p in server
        .kad_peers()
        .iter()
        .filter(|p| p.peer_id != me)
        .skip(1)
    {
        server.remove_kad_peer(&p.peer_id);
    }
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
/// streams, whatever the remote does with its side.
#[tokio::test]
async fn identify_pushes_over_the_limit_are_reset() {
    let server = bind(ed(), ModernConfig::default()).await;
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
    for _ in 0..IDENTIFY_PUSH_BURST {
        let push = session.open_protocol_stream(IDENTIFY_PUSH_PROTOCOL_ID);
        open.push(push.await.unwrap());
    }
    for _ in 0..20 {
        let push = session.open_protocol_stream(IDENTIFY_PUSH_PROTOCOL_ID);
        let mut push = push.await.unwrap();
        let end = tokio::io::AsyncReadExt::read_u8(&mut push);
        let end = tokio::time::timeout(Duration::from_secs(2), end).await;
        let err = end.expect("the push is refused").unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::ConnectionReset);
        open.push(push);
    }
    let accepted = IDENTIFY_PUSH_BURST as usize;
    wait_until("the refused pushes are gone", || {
        ours.yamux().active_streams() == accepted
    })
    .await;
    remote.stop().await;
    server.stop().await;
}

/// One connection may push ten times at once, then every 5 s.
#[tokio::test]
async fn identify_pushes_are_rate_limited() {
    let server = bind(ed(), ModernConfig::default()).await;
    let remote = bind(ed(), ModernConfig::default()).await;
    let session = remote
        .dial(server.listen_addr(), Some(server.local_peer_id()))
        .await
        .unwrap();
    let now = Instant::now();
    let allowed = |at: Instant| (0..20).filter(|_| session.take_push(at)).count();
    assert_eq!(allowed(now), 10);
    assert_eq!(allowed(now + IDENTIFY_PUSH_PERIOD), 1);
    assert_eq!(allowed(now + 3 * IDENTIFY_PUSH_PERIOD), 2);
    assert_eq!(allowed(now + 100 * IDENTIFY_PUSH_PERIOD), 10);
    remote.stop().await;
    server.stop().await;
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
    assert!(found.iter().any(|p| p.peer_id == far));
    node.stop().await;
    near.stop().await;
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
    let (mut accepted, session) = tokio::join!(async { silent.accept().await.unwrap().0 }, async {
        let addrs = [silent.local_addr().unwrap(), target.listen_addr()];
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        node.dial_any(&addrs, Some(target.local_peer_id()), deadline)
            .await
            .unwrap()
    });
    assert_eq!(session.remote_addr(), target.listen_addr());
    let mut sent = Vec::new();
    let read = tokio::io::AsyncReadExt::read_to_end(&mut accepted, &mut sent);
    tokio::time::timeout(Duration::from_secs(2), read)
        .await
        .expect("the losing connection is closed")
        .unwrap();
    assert_eq!(node.connected_peers(), vec![target.local_peer_id().clone()]);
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

/// A listener for both families sees IPv4 peers at IPv4-mapped addresses. Everything we keep or tell
/// others has them as IPv4 ones (`manet.FromNetAddr`).
#[tokio::test]
async fn the_addresses_of_an_ipv4_connection_are_ipv4() {
    let any = "[::]:0".parse().unwrap();
    let node = ModernServer::bind(any, ed(), ModernConfig::default());
    let node = node.await.unwrap();
    let at = SocketAddr::from(([127, 0, 0, 1], node.listen_addr().port()));
    let peer = bind(ed(), ModernConfig::default()).await;
    let session = peer.dial(at, Some(node.local_peer_id())).await.unwrap();

    let told = session.identify().await.unwrap();
    assert_eq!(
        told.observed_addr,
        encode_tcp_multiaddr(session.local_addr())
    );
    assert_eq!(told.listen_addrs, vec![encode_tcp_multiaddr(at)]);
    let seen = node.shared.peers.lock()[peer.local_peer_id()][0].clone();
    assert_eq!(seen.remote_addr(), session.local_addr());
    assert_eq!(seen.local_addr(), at);
    // Our own address, so we do not dial it (`filterKnownUndialables`).
    assert!(node.shared.interface_ips.read().contains(&at.ip()));
    node.stop().await;
    peer.stop().await;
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
        ..ModernConfig::default()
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
    for i in 0..256 {
        let mut stream = theirs.yamux().open_stream().await.unwrap();
        let said: &[u8] = [&b""[..], b"\x13/multistream", b"\x13/multistream/1.0.0\n"][i % 3];
        stream.write_all(said).await.unwrap();
        silent.push(stream);
    }
    wait_until("the remote has every slot", || {
        ours.yamux().active_streams() == 256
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

/// A stream that ends or breaks the rules during the negotiation is reset at once.
#[tokio::test]
async fn a_failed_negotiation_resets_the_stream() {
    let (servers, theirs, ours) = limited(stream_limits(Duration::from_secs(60))).await;
    for said in [&b""[..], b"\x13/multistream", b"\x05nope\n"] {
        let mut stream = theirs.yamux().open_stream().await.unwrap();
        stream.write_all(said).await.unwrap();
        if !said.ends_with(b"\n") {
            stream.shutdown().await.unwrap();
        }
        assert_eq!(
            end_of(&mut stream).await,
            Err(io::ErrorKind::ConnectionReset),
            "{said:?}"
        );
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
    let (io, raw) = tokio::io::duplex(size);
    let (r, w) = tokio::io::split(io);
    let yamux = YamuxSession::start(r, w, YamuxRole::Server, write_timeout);
    let id = ed();
    let remote = (id.peer_id(), id.public_key());
    let addr = server.listen_addr();
    let session = ModernPeerSession::new(remote, addr, addr, true, Arc::new(yamux));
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

/// The next frame the remote gets: type, flags, stream id and length.
async fn next_header<R: tokio::io::AsyncRead + Unpin>(raw: &mut R) -> (u8, u8, u32, u32) {
    let mut h = [0u8; 12];
    let read = tokio::time::timeout(Duration::from_secs(5), raw.read_exact(&mut h));
    read.await.expect("no frame").unwrap();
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
    let mut cases = vec![push; IDENTIFY_PUSH_BURST as usize + 1];
    cases.push(ms("/none"));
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

/// The streams of one peer count together, over all its connections (go-libp2p
/// `PeerBaseLimit.StreamsInbound`). Eight connections do not get it eight times the memory.
#[tokio::test]
async fn the_streams_of_a_peer_count_together() {
    let (servers, theirs, ours) = limited(stream_limits(Duration::from_secs(60))).await;
    let [server, remote] = &servers;
    let pid = Some(server.local_peer_id());
    let second = remote.dial(server.listen_addr(), pid).await.unwrap();
    second.identified().await;
    wait_until("two sessions", || {
        let peers = server.shared.peers.lock();
        peers[remote.local_peer_id()].len() == 2
    })
    .await;
    let sessions = server.shared.peers.lock()[remote.local_peer_id()].clone();
    let open = || {
        let streams = sessions.iter().map(|s| s.yamux().active_streams());
        streams.sum::<usize>()
    };
    wait_until("identified", || open() == 0).await;

    let mut first = Vec::new();
    for _ in 0..200 {
        first.push(theirs.yamux().open_stream().await.unwrap());
    }
    wait_until("the first 200", || open() == 200).await;
    let mut more = Vec::new();
    for _ in 0..56 {
        more.push(second.yamux().open_stream().await.unwrap());
    }
    wait_until("the other 56", || open() == 256).await;
    for session in [&theirs, &second] {
        let mut over = session.yamux().open_stream().await.unwrap();
        assert_eq!(end_of(&mut over).await, Err(io::ErrorKind::ConnectionReset));
    }
    assert_eq!(open(), 256);

    // Neither our own streams nor another peer's count.
    ours.ping().await.expect("our own streams");
    let other = bind(ed(), ModernConfig::default()).await;
    let session = other.dial(server.listen_addr(), pid).await.unwrap();
    session.ping().await.expect("another peer");
    drop(first.pop());
    wait_until("room for one", || open() == 255).await;
    second.ping().await.expect("the next stream");
    for server in servers.iter().chain([&other]) {
        server.stop().await;
    }
}
