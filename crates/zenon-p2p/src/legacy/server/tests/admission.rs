//! Accepting connections. Test names in the comments are those of go-zenon-v1
//! `internal/p2p/legacy`.

use std::sync::atomic::AtomicUsize;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::task::JoinHandle;

use super::*;

/// Decides what the n-th accept is: an error or, by the address it returns, where the connection
/// seems to come from.
type Script = Arc<dyn Fn(usize) -> io::Result<IpAddr> + Send + Sync>;

/// A listener of which a test controls the errors and origins.
struct FakeListener {
    inner: TcpListener,
    script: Script,
    accepts: Arc<AtomicUsize>,
}

impl InboundListener for FakeListener {
    async fn accept_conn(&mut self) -> io::Result<(TcpStream, SocketAddr)> {
        let n = self.accepts.load(Ordering::SeqCst);
        let ip = match (self.script)(n) {
            Ok(ip) => ip,
            Err(err) => {
                self.accepts.fetch_add(1, Ordering::SeqCst);
                return Err(err);
            }
        };
        let (stream, from) = self.inner.accept().await?;
        self.accepts.fetch_add(1, Ordering::SeqCst);
        Ok((stream, SocketAddr::new(ip, from.port())))
    }
}

/// A server that also accepts connections from anywhere, at `addr`.
struct Door {
    srv: Arc<LegacyServer>,
    addr: SocketAddr,
    accepts: Arc<AtomicUsize>,
}

impl Door {
    async fn open(
        cfg: LegacyServerConfig,
        script: impl Fn(usize) -> io::Result<IpAddr> + Send + Sync + 'static,
    ) -> Self {
        let srv = started(cfg).await;
        let inner = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = inner.local_addr().unwrap();
        let accepts = Arc::new(AtomicUsize::new(0));
        let listener = FakeListener {
            inner,
            script: Arc::new(script),
            accepts: Arc::clone(&accepts),
        };
        let running = srv.running().unwrap();
        running
            .tasks
            .spawn(Arc::clone(&running).accept_loop(listener));
        Self { srv, addr, accepts }
    }

    /// Connects and does nothing. Returns once the server accepted the connection.
    async fn knock(&self) -> TcpStream {
        let before = self.accepts.load(Ordering::SeqCst);
        let stream = TcpStream::connect(self.addr).await.unwrap();
        let accepted = || self.accepts.load(Ordering::SeqCst) > before;
        wait_until("connection accepted", accepted).await;
        stream
    }

    /// The handshakes under way, the connections waiting, and what each origin has of both.
    fn pending(&self) -> (usize, usize, HashMap<IpAddr, usize>) {
        let running = self.srv.running.read().clone().unwrap();
        let gate = &running.admission;
        let used = |s: &Semaphore| self.srv.cfg.max_pending_peers - s.available_permits();
        let by_origin = gate.by_origin.lock().clone();
        (used(&gate.slots), used(&gate.places), by_origin)
    }

    /// Connects as `id` and returns why the server turned the peer away, or the connection if it
    /// did not.
    async fn join(&self, id: &SigningKey) -> Result<Client, DiscReason> {
        let before = self.srv.peer_count();
        let client = handshake_with(&self.node(), id, vec![]).await.unwrap();
        let mut first = Box::pin(client.read_msg());
        let admitted = wait_until("peer admitted", || self.srv.peer_count() > before);
        tokio::select! {
            () = admitted => {}
            first = &mut first => {
                let mut msg = first.unwrap();
                assert_eq!(msg.code, DISC_MSG);
                return Err(decode_disc_reason(&msg.read_all()).unwrap());
            }
        }
        drop(first);
        Ok(client)
    }

    /// Lets a new peer dial the server.
    async fn visitor(&self) -> Arc<LegacyServer> {
        let peer = started(config()).await;
        peer.add_peer(self.node());
        peer
    }

    fn node(&self) -> Node {
        let id = self.srv.self_node().id;
        Node::new(id, self.addr.ip(), 0, self.addr.port())
    }
}

/// Too many open files, or a peer that gave up before it was accepted.
#[tokio::test]
async fn accept_errors_do_not_end_the_listener() {
    const ERRORS: usize = 3;
    let localhost = IpAddr::V4(Ipv4Addr::LOCALHOST);
    let door = Door::open(config(), move |n| match n {
        0..ERRORS => Err(io::Error::other("injected EMFILE")),
        _ => Ok(localhost),
    })
    .await;
    let peer = started(config()).await;
    peer.add_peer(door.node());
    wait_until("peer admitted", || door.srv.peer_count() == 1).await;
    assert_eq!(door.accepts.load(Ordering::SeqCst), ERRORS + 1);
    peer.stop_server().await;
    door.srv.stop_server().await;
}

/// Resolves to the time since `start` at which the server closed the connection.
fn watch(mut stream: TcpStream, start: Instant) -> JoinHandle<Duration> {
    tokio::spawn(async move {
        let mut buf = [0; 1024];
        while matches!(stream.read(&mut buf).await, Ok(n) if n > 0) {}
        start.elapsed()
    })
}

fn closed(watched: &[JoinHandle<Duration>]) -> usize {
    watched.iter().filter(|w| w.is_finished()).count()
}

fn v4(last: usize) -> IpAddr {
    IpAddr::V4(Ipv4Addr::new(198, 51, 100, last.try_into().unwrap()))
}

fn origins(of: &[(IpAddr, usize)]) -> HashMap<IpAddr, usize> {
    of.iter().copied().collect()
}

/// A connection was closed `after` it had used up `budget`, not much later.
fn assert_budget(after: Duration, budget: Duration) {
    let late = budget + Duration::from_secs(1);
    assert!((budget..late).contains(&after), "closed after {after:?}");
}

async fn idle_sockets_do_not_keep_others_out(attacker: IpAddr) {
    const BUDGET: Duration = Duration::from_secs(2);
    let cfg = LegacyServerConfig {
        max_pending_peers: 10,
        handshake_timeout: BUDGET,
        ..config()
    };
    // Ten connections of the attacker, three of others, and again the attacker.
    let from = move |n| {
        if (10..13).contains(&n) {
            v4(n)
        } else {
            attacker
        }
    };
    let door = Door::open(cfg, move |n| Ok(from(n))).await;
    let start = Instant::now();
    let mut idle = Vec::new();
    for _ in 0..10 {
        idle.push(watch(door.knock().await, start));
    }
    wait_until("the excess closed", || closed(&idle) == 8).await;
    tokio::time::sleep(QUIET).await;
    let of_attacker = (2, 0, origins(&[(attacker, 2)]));
    assert_eq!(door.pending(), of_attacker);

    let mut peers = Vec::new();
    for _ in 0..3 {
        peers.push(door.visitor().await);
    }
    let admitted = || door.srv.peer_count() == 3 && door.pending() == of_attacker;
    wait_until("peers admitted", admitted).await;
    assert_eq!(closed(&idle), 8, "the others had to wait");
    for w in idle {
        let after = w.await.unwrap();
        if after >= BUDGET / 2 {
            assert_budget(after, BUDGET);
        }
    }
    let over = || door.pending() == (0, 0, origins(&[]));
    wait_until("shares given back", over).await;
    let _again = (door.knock().await, door.knock().await);
    assert_eq!(door.pending(), of_attacker);
    assert_eq!(door.srv.peer_count(), 3);
    door.srv.stop_server().await;
    for p in peers {
        p.stop_server().await;
    }
}

/// Port of `TestLegacyInboundIdleSocketsFromOneIPCannotStarveOtherPeers` and
/// `TestLegacyInboundPrivateAndLinkLocalSourcesAreCapped`.
#[tokio::test]
async fn idle_sockets_of_one_origin_do_not_keep_others_out() {
    let attack = |ip: &str| idle_sockets_do_not_keep_others_out(ip.parse().unwrap());
    tokio::join!(
        attack("203.0.113.66"),
        attack("192.168.1.20"),
        attack("fe80::"),
    );
}

/// Port of `TestLegacyInboundHandshakeDeadlineBoundsSlowPeersWithoutLeaks`: one deadline for
/// both handshakes, whatever the client does.
#[tokio::test]
async fn slow_clients_are_cut_at_the_deadline() {
    const BUDGET: Duration = Duration::from_millis(600);
    let key = generate_key();
    let cfg = LegacyServerConfig {
        private_key: Some(key.clone()),
        handshake_timeout: BUDGET,
        ..config()
    };
    let door = Door::open(cfg, |n| Ok(v4(n))).await;
    let start = Instant::now();
    let idle = watch(door.knock().await, start);
    let (mut read, mut write) = door.knock().await.into_split();
    let trickle = tokio::spawn(async move {
        while write.write_all(&[4]).await.is_ok() {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    });
    let trickling = tokio::spawn(async move {
        while matches!(read.read(&mut [0; 64]).await, Ok(n) if n > 0) {}
        start.elapsed()
    });
    let half_way = new_rlpx_tcp(door.knock().await);
    let server = door.node();
    half_way
        .do_enc_handshake(&generate_key(), Some(&server))
        .await
        .unwrap();
    let half_way = tokio::spawn(async move {
        while half_way.read_msg().await.is_ok() {}
        start.elapsed()
    });
    assert_eq!(door.pending().0, 3);
    for client in [idle, trickling, half_way] {
        assert_budget(client.await.unwrap(), BUDGET);
    }
    trickle.await.unwrap();
    let over = || door.pending() == (0, 0, origins(&[]));
    wait_until("slots released", over).await;

    // The deadline ends with the handshakes.
    let peer = door.visitor().await;
    wait_until("peer admitted", || door.srv.peer_count() == 1).await;
    tokio::time::sleep(BUDGET + QUIET).await;
    assert_eq!((door.srv.peer_count(), peer.peer_count()), (1, 1));
    peer.stop_server().await;
    door.srv.stop_server().await;
}

/// Port of `TestLegacyInboundLoopbackExemptAndAdmittedPeersReleaseSlots`.
#[tokio::test]
async fn loopback_is_not_bounded_and_peers_hold_no_slot() {
    let cfg = LegacyServerConfig {
        max_pending_peers: 6,
        ..config()
    };
    let door = Door::open(cfg, |_| Ok(IpAddr::V4(Ipv4Addr::LOCALHOST))).await;
    let mut idle = Vec::new();
    for _ in 0..5 {
        idle.push(door.knock().await);
    }
    assert_eq!(door.pending(), (5, 0, origins(&[])));
    // One slot is left for four peers.
    let mut peers = Vec::new();
    for _ in 0..4 {
        peers.push(door.visitor().await);
    }
    let admitted = || door.srv.peer_count() == 4 && door.pending().0 == 5;
    wait_until("peers admitted", admitted).await;
    drop(idle);
    wait_until("slots released", || door.pending().0 == 0).await;
    assert_eq!(door.srv.peer_count(), 4);
    door.srv.stop_server().await;
    for p in peers {
        p.stop_server().await;
    }
}

/// Port of `TestLegacyInboundQueuesForPendingSlotInsteadOfDropping`.
#[tokio::test]
async fn a_connection_waits_for_a_slot() {
    let cfg = LegacyServerConfig {
        max_pending_peers: 2,
        ..config()
    };
    let door = Door::open(cfg, |n| Ok(v4(n))).await;
    let first = door.knock().await;
    let _second = door.knock().await;
    let peer = door.visitor().await;
    let all = origins(&[(v4(0), 1), (v4(1), 1), (v4(2), 1)]);
    let queued = || door.pending() == (2, 1, all.clone());
    wait_until("peer queued", queued).await;
    tokio::time::sleep(QUIET).await;
    assert_eq!(door.srv.peer_count(), 0);
    drop(first);
    let admitted = || door.srv.peer_count() == 1;
    wait_until("peer admitted", admitted).await;
    let rest = || door.pending() == (1, 0, origins(&[(v4(1), 1)]));
    wait_until("slot released", rest).await;
    door.srv.stop_server().await;
    peer.stop_server().await;
}

/// Port of `TestLegacyInboundStopWithConnectionQueuedForSlot`.
#[tokio::test]
async fn stop_closes_connections_that_wait_for_a_slot() {
    let cfg = LegacyServerConfig {
        max_pending_peers: 2,
        ..config()
    };
    let door = Door::open(cfg, |n| Ok(v4(n))).await;
    let start = Instant::now();
    let mut idle = Vec::new();
    for _ in 0..3 {
        idle.push(watch(door.knock().await, start));
    }
    assert_eq!(door.pending().1, 1);
    let quickly = HANDSHAKE_TIMEOUT / 5;
    let stop = timeout(quickly, door.srv.stop_server());
    stop.await.expect("stop waited for a handshake");
    for w in idle {
        timeout(TEST_TIMEOUT, w).await.unwrap().unwrap();
    }
    assert_eq!(door.pending(), (0, 0, origins(&[])));
}

/// Port of `TestLegacyInboundAcceptLoopNeverBlocksWhenPoolSaturated`.
#[tokio::test]
async fn a_full_server_closes_connections_at_once() {
    const BUDGET: Duration = Duration::from_secs(1);
    // The first two get the slots and the next two wait. Then one address is back, and one finds
    // the queue full.
    const ORDER: [usize; 6] = [1, 2, 3, 4, 1, 5];
    let cfg = LegacyServerConfig {
        max_pending_peers: 2,
        handshake_timeout: BUDGET,
        ..config()
    };
    let door = Door::open(cfg, |n| Ok(v4(ORDER[n]))).await;
    let mut held = Vec::new();
    for _ in 0..4 {
        let start = Instant::now();
        held.push(watch(door.knock().await, start));
    }
    let full = (2, 2, (1..=4).map(|n| (v4(n), 1)).collect());
    assert_eq!(door.pending(), full);
    for _ in 0..2 {
        let start = Instant::now();
        let after = watch(door.knock().await, start).await.unwrap();
        assert!(after < BUDGET / 2, "closed after {after:?}");
        assert_eq!(door.pending(), full);
    }
    // Waiting for a slot does not extend the deadline.
    for w in held {
        assert_budget(w.await.unwrap(), BUDGET);
    }
    let over = || door.pending() == (0, 0, origins(&[]));
    wait_until("shares given back", over).await;
    door.srv.stop_server().await;
}

/// Port of `TestLegacyServerOutboundSlotReservationAndPerIPCap`, parts 1 and 2.
#[tokio::test]
async fn inbound_peers_leave_room_for_outbound_ones() {
    let cfg = LegacyServerConfig {
        min_peers: 2,
        max_peers: 4,
        ..config()
    };
    let door = Door::open(cfg, |n| Ok(v4(n))).await;
    let _first = door.join(&generate_key()).await.unwrap();
    let _second = door.join(&generate_key()).await.unwrap();
    let third = door.join(&generate_key()).await;
    assert_eq!(third.err(), Some(DiscReason::TOO_MANY_PEERS));
    let mut dialed = Vec::new();
    for n in 3..=4 {
        let node = started(config()).await;
        door.srv.add_peer(node.self_node());
        dialed.push(node);
        wait_until("node dialed", || door.srv.peer_count() == n).await;
    }
    // Nor do we dial more than there is room for.
    let key = generate_key();
    let fifth = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = fifth.local_addr().unwrap();
    let node = Node::new(privkey_id(&key), addr.ip(), 0, addr.port());
    door.srv.add_peer(node);
    let fifth = new_rlpx_tcp(fifth.accept().await.unwrap().0);
    fifth.do_enc_handshake(&key, None).await.unwrap();
    let hello = make_proto_handshake(&key, BASE_PROTOCOL_VERSION, "fifth", vec![]);
    fifth.do_proto_handshake(&hello).await.unwrap();
    let mut refusal = fifth.read_msg().await.unwrap();
    assert_eq!(refusal.code, DISC_MSG);
    let reason = decode_disc_reason(&refusal.read_all());
    assert_eq!(reason, Ok(DiscReason::TOO_MANY_PEERS));
    door.srv.stop_server().await;
    for n in dialed {
        n.stop_server().await;
    }

    let cfg = LegacyServerConfig {
        max_peers: 1,
        ..config()
    };
    let door = Door::open(cfg, |n| Ok(v4(n))).await;
    let _only = door.join(&generate_key()).await.unwrap();
    door.srv.stop_server().await;
}

/// The same, part 3.
#[tokio::test]
async fn inbound_peers_of_one_address_are_bounded() {
    const MAX: usize = 16;
    let door = |from: &'static str, other: &'static str| async move {
        let from = move |n| if n == MAX + 1 { other } else { from };
        Door::open(config(), move |n| Ok(from(n).parse().unwrap())).await
    };
    let public = async |ip, neighbour| {
        let door = door(ip, neighbour).await;
        let mut peers = Vec::new();
        for _ in 0..MAX {
            peers.push(door.join(&generate_key()).await.unwrap());
        }
        let refused = door.join(&generate_key()).await;
        assert_eq!(refused.err(), Some(DiscReason::TOO_MANY_PEERS));
        peers.push(door.join(&generate_key()).await.unwrap());
        // A peer that leaves makes room for another one.
        peers.remove(0).close(None).await;
        wait_until("peer removed", || door.srv.peer_count() == MAX).await;
        let _next = door.join(&generate_key()).await.unwrap();
        door.srv.stop_server().await;
    };
    let private = async |ip| {
        let door = door(ip, ip).await;
        let mut peers = Vec::new();
        for _ in 0..=MAX {
            peers.push(door.join(&generate_key()).await.unwrap());
        }
        door.srv.stop_server().await;
    };
    tokio::join!(
        public("203.0.113.66", "203.0.113.67"),
        public("2001:db8::1", "2001:db8::2"),
        private("127.0.0.1"),
        private("192.168.1.20"),
        private("169.254.10.10"),
        private("fe80::5"),
        private("fd12:3456:789a:1::5"),
    );
}
