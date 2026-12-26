//! Accepting connections. Test names in the comments are those of go-zenon-v1
//! `internal/p2p/legacy`.

use std::sync::atomic::AtomicUsize;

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
