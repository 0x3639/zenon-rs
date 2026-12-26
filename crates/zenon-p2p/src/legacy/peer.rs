//! Legacy devp2p/RLPx peer session, subprotocol muxing, and single-writer keepalive loop
//! (`p2p/legacy/peer.go`).

use std::collections::HashMap;
use std::fmt;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use tokio::sync::{mpsc, Mutex};
use tokio::task::JoinSet;

use zenon_common::cancel::CancellationToken;
use zenon_common::encoding::hex::encode_hex;
use zenon_common::logs::targets;
use zenon_common::rlp::{self, RlpError};
use zenon_common::{zdebug, zerror};

use super::server::Conn;
use crate::discover::{Node, NodeId};
use crate::message::{send_empty_list, Msg, MsgReadWriter, MsgWriter, RlpDecode, RlpEncode};
use crate::peer::{Peer, RemoteAddr};
use crate::peer_error::{decode_disc_reason_lenient, disc_reason_for_error, DiscReason, P2pError};
pub(crate) use crate::protocol::count_matching_protocols;
pub use crate::protocol::ProtoRw;
use crate::protocol::{compute_matched_protocols, Cap, Protocol};

pub const BASE_PROTOCOL_VERSION: u64 = 4;
pub const BASE_PROTOCOL_LENGTH: u64 = 16;
pub const BASE_PROTOCOL_MAX_MSG_SIZE: u32 = 2 * 1024;
pub const PING_INTERVAL: Duration = Duration::from_secs(15);

// devp2p base protocol message codes
pub const HANDSHAKE_MSG: u64 = 0x00;
pub const DISC_MSG: u64 = 0x01;
pub const PING_MSG: u64 = 0x02;
pub const PONG_MSG: u64 = 0x03;
pub const GET_PEERS_MSG: u64 = 0x04;
pub const PEERS_MSG: u64 = 0x05;

/// RLP structure of the devp2p protocol handshake (`legacy.protoHandshake`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProtoHandshake {
    pub version: u64,
    pub name: String,
    pub caps: Vec<Cap>,
    pub listen_port: u64,
    pub id: NodeId,
}

impl RlpEncode for ProtoHandshake {
    fn rlp_encode(&self, out: &mut Vec<u8>) {
        let mut caps_body = Vec::new();
        for cap in &self.caps {
            cap.rlp_encode(&mut caps_body);
        }
        let mut body = Vec::new();
        rlp::encode_u64(self.version, &mut body);
        rlp::encode_bytes(self.name.as_bytes(), &mut body);
        rlp::encode_list_header(caps_body.len(), &mut body);
        body.extend_from_slice(&caps_body);
        rlp::encode_u64(self.listen_port, &mut body);
        self.id.rlp_encode(&mut body);
        rlp::encode_list_header(body.len(), out);
        out.extend_from_slice(&body);
    }
}

/// As go-zenon-v1 `DecodeProtoHandshake`.
impl RlpDecode for ProtoHandshake {
    fn rlp_decode(buf: &mut &[u8]) -> Result<Self, RlpError> {
        let mut payload = rlp::decode_list_payload(buf)?;

        let version = rlp::decode_u64(&mut payload)?;
        // Decode raw RLP bytes lossily rather than rejecting non-UTF-8 Go strings.
        let name_bytes = rlp::decode_bytes(&mut payload)?;
        let name = String::from_utf8_lossy(name_bytes).into_owned();
        let mut caps_buf = rlp::decode_list_payload(&mut payload)?;
        let mut caps = Vec::new();
        while !caps_buf.is_empty() {
            caps.push(Cap::rlp_decode(&mut caps_buf)?);
        }
        let listen_port = rlp::decode_u64(&mut payload)?;
        let id = NodeId::rlp_decode(&mut payload)?;
        // The error itself is not looked at: an ID that is no public key makes the hello malformed.
        if id.pubkey().is_err() {
            return Err(RlpError::NonCanonicalLength);
        }
        // Fields that a later version may add are ignored, but have to be there in full.
        while !payload.is_empty() {
            let extra = rlp::decode_header(&mut payload)?;
            payload = &payload[extra.payload_len..];
        }
        Ok(Self {
            version,
            name,
            caps,
            listen_port,
            id,
        })
    }
}

/// Pongs that may wait for the writer. While there are more pings, nothing else is read.
const PONG_QUEUE: usize = 64;

/// Connected remote peer over legacy devp2p/RLPx (`OWNERSHIP.tsv` row 37, `legacy.Peer`).
pub struct LegacyPeer {
    rw: Arc<Conn>,
    running: HashMap<String, Arc<ProtoRw>>,
    closed: CancellationToken,
    /// Why the session ends. There is room for one error, so the first one counts.
    end_tx: mpsc::Sender<P2pError>,
    end_rx: Mutex<Option<mpsc::Receiver<P2pError>>>,
    pong_tx: mpsc::Sender<()>,
    pong_rx: Mutex<Option<mpsc::Receiver<()>>>,
    /// Optional test channel driving periodic ping ticks instead of `PING_INTERVAL`.
    ping_rx: Mutex<Option<mpsc::Receiver<()>>>,
}

impl fmt::Debug for LegacyPeer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LegacyPeer")
            .field("id", &self.rw.id)
            .field("name", &self.rw.name)
            .field("remote_addr", &self.rw.remote_addr)
            .finish()
    }
}

impl fmt::Display for LegacyPeer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "Peer {} {}",
            encode_hex(&self.rw.id.0[..8]),
            self.rw.remote_addr
        )
    }
}

impl LegacyPeer {
    /// See [`Conn::listener`].
    pub(super) fn listener(&self) -> Option<Node> {
        self.rw.listener()
    }

    pub(crate) fn new(conn: Arc<Conn>, protocols: &[Protocol]) -> Arc<Self> {
        let closed = CancellationToken::new();
        let (end_tx, end_rx) = mpsc::channel(1);
        let (pong_tx, pong_rx) = mpsc::channel(PONG_QUEUE);

        let matched = compute_matched_protocols(protocols, &conn.caps, BASE_PROTOCOL_LENGTH);
        let mut running = HashMap::with_capacity(matched.len());
        let writer: Arc<dyn MsgWriter> = Arc::clone(&conn.transport) as Arc<dyn MsgWriter>;
        for (name, mp) in matched {
            running.insert(
                name,
                ProtoRw::new(
                    mp.protocol,
                    mp.offset,
                    closed.clone(),
                    end_tx.clone(),
                    Arc::clone(&writer),
                ),
            );
        }

        Arc::new(Self {
            rw: conn,
            running,
            closed,
            end_tx,
            end_rx: Mutex::new(Some(end_rx)),
            pong_tx,
            pong_rx: Mutex::new(Some(pong_rx)),
            ping_rx: Mutex::new(None),
        })
    }

    /// Whether the peer dialed us.
    pub fn is_inbound(&self) -> bool {
        self.rw.inbound
    }

    #[cfg(test)]
    pub(crate) async fn set_ping_rx_async(&self, rx: mpsc::Receiver<()>) {
        *self.ping_rx.lock().await = Some(rx);
    }

    fn get_proto(&self, code: u64) -> Option<&Arc<ProtoRw>> {
        self.running
            .values()
            .find(|p| (p.offset..p.offset + p.protocol.length).contains(&code))
    }

    /// Ends the session with this error, unless something else has ended it.
    fn end(&self, err: P2pError) {
        let _ = self.end_tx.try_send(err);
    }

    /// Runs the peer's read loop, single-writer ping/pong loop, and matched subprotocols,
    /// joining ALL tasks before returning the [`DiscReason`] either side gave (`legacyPeer.run`).
    pub async fn run(self: &Arc<Self>) -> DiscReason {
        let mut end_rx = self
            .end_rx
            .lock()
            .await
            .take()
            .expect("LegacyPeer::run called twice");
        let pong_rx = self
            .pong_rx
            .lock()
            .await
            .take()
            .expect("LegacyPeer::run called twice");
        let ping_rx = self.ping_rx.lock().await.take();
        let mut tasks = JoinSet::new();

        let me = Arc::clone(self);
        tasks.spawn(async move {
            let err = me.read_loop().await;
            me.end(err);
        });

        let me = Arc::clone(self);
        tasks.spawn(async move {
            if let Err(err) = me.ping_loop(pong_rx, ping_rx).await {
                me.end(err);
            }
        });

        for proto in self.running.values() {
            let me = Arc::clone(self);
            let run = Arc::clone(&proto.protocol.run);
            let rw = Arc::clone(proto) as Arc<dyn MsgReadWriter>;
            tasks.spawn(async move {
                let peer = Arc::clone(&me) as Arc<dyn Peer>;
                let reason = match run(peer, rw).await {
                    Ok(()) => DiscReason::REQUESTED,
                    Err(err) => {
                        zdebug!(target: targets::P2P, peer = %me, error = %err, "protocol error");
                        disc_reason_for_error(&err)
                    }
                };
                me.end(P2pError::Disc(reason));
            });
        }

        let err = loop {
            tokio::select! {
                biased;
                err = end_rx.recv() => break err.expect("we hold a sender"),
                Some(ended) = tasks.join_next() => {
                    // A task that does not panic says itself why it ends, if that ends the session.
                    let Err(panic) = ended else { continue };
                    zerror!(target: targets::P2P, peer = %self, error = %panic, "peer task panicked");
                    break P2pError::Disc(DiscReason::SUBPROTOCOL_ERROR);
                }
            }
        };
        zdebug!(target: targets::P2P, peer = %self, error = %err, "session ends");
        let (reason, farewell) = match err {
            P2pError::RemoteDisc(reason) => (reason, None),
            P2pError::Disc(reason) => (reason, Some(P2pError::Disc(reason))),
            _ => {
                let reason = DiscReason::NETWORK_ERROR;
                (reason, Some(P2pError::Disc(reason)))
            }
        };
        self.closed.cancel();
        self.rw.transport.close(farewell).await;

        // Join readLoop, pingLoop, and EVERY subprotocol task before returning.
        while tasks.join_next().await.is_some() {}
        reason
    }

    async fn ping_loop(
        &self,
        mut pong_rx: mpsc::Receiver<()>,
        mut custom_ping_rx: Option<mpsc::Receiver<()>>,
    ) -> Result<(), P2pError> {
        let mut interval = if custom_ping_rx.is_none() {
            let mut iv = tokio::time::interval(PING_INTERVAL);
            iv.tick().await; // consume immediate tick
            Some(iv)
        } else {
            None
        };

        loop {
            enum PingEvent {
                Closed,
                PingTick(bool),
                Pong,
            }

            let ev = {
                let tick_fut = async {
                    if let Some(ref mut rx) = custom_ping_rx {
                        rx.recv().await.is_some()
                    } else if let Some(ref mut iv) = interval {
                        iv.tick().await;
                        true
                    } else {
                        std::future::pending::<bool>().await
                    }
                };
                tokio::pin!(tick_fut);

                tokio::select! {
                    _ = self.closed.cancelled() => PingEvent::Closed,
                    fired = &mut tick_fut => PingEvent::PingTick(fired),
                    Some(()) = pong_rx.recv() => PingEvent::Pong,
                }
            };

            match ev {
                PingEvent::Closed => return Ok(()),
                PingEvent::PingTick(false) => {
                    // Custom test ping channel closed; wait only for pongs or close.
                    custom_ping_rx = None;
                }
                PingEvent::PingTick(true) => {
                    send_empty_list(&*self.rw.transport, PING_MSG).await?;
                }
                PingEvent::Pong => {
                    send_empty_list(&*self.rw.transport, PONG_MSG).await?;
                }
            }
        }
    }

    /// Reads until something is wrong, and returns that.
    async fn read_loop(&self) -> P2pError {
        loop {
            let mut msg = match self.rw.transport.read_msg().await {
                Ok(msg) => msg,
                Err(err) => return err,
            };
            msg.received_at = SystemTime::now();
            let handled = tokio::select! {
                biased;
                _ = self.closed.cancelled() => return P2pError::other("shutting down"),
                handled = self.handle(msg) => handled,
            };
            if let Err(err) = handled {
                return err;
            }
        }
    }

    async fn handle(&self, mut msg: Msg) -> Result<(), P2pError> {
        const PROTOCOL_ERROR: P2pError = P2pError::Disc(DiscReason::PROTOCOL_ERROR);
        match msg.code {
            PING_MSG => {
                let _ = self.pong_tx.send(()).await;
                Ok(())
            }
            PONG_MSG => Ok(()),
            DISC_MSG => {
                let reason = decode_disc_reason_lenient(&msg.read_all());
                Err(P2pError::RemoteDisc(reason))
            }
            0..BASE_PROTOCOL_LENGTH => Err(PROTOCOL_ERROR),
            code => {
                let proto = self.get_proto(code).ok_or(PROTOCOL_ERROR)?;
                let _ = proto.in_tx.send(msg).await;
                Ok(())
            }
        }
    }
}

impl Peer for LegacyPeer {
    fn id(&self) -> NodeId {
        self.rw.id
    }

    fn name(&self) -> String {
        self.rw.name.clone()
    }

    fn caps(&self) -> Vec<Cap> {
        self.rw.caps.clone()
    }

    fn remote_addr(&self) -> RemoteAddr {
        self.rw.remote_addr.clone()
    }

    fn disconnect(&self, reason: DiscReason) {
        if !self.closed.is_cancelled() {
            self.end(P2pError::Disc(reason));
        }
    }
}

#[cfg(test)]
mod tests {
    use std::io;
    use std::net::{IpAddr, Ipv4Addr, SocketAddr};
    use std::sync::atomic::{AtomicI32, AtomicU64, Ordering};

    use k256::ecdsa::SigningKey;
    use tokio::io::{DuplexStream, ReadHalf, WriteHalf};
    use tokio::sync::oneshot;
    use zenon_common::sync::Mutex as SyncMutex;

    use super::*;
    use crate::config::generate_key;
    use crate::discover::{privkey_id, Node};
    use crate::legacy::rlpx::Rlpx;
    use crate::legacy::server::Transport;
    use crate::message::{send, BoxFuture, MsgReader};
    use crate::protocol::ProtocolRunFn;

    const TEST_TIMEOUT: Duration = Duration::from_secs(5);

    struct HeldTransport {
        reads_tx: mpsc::Sender<Msg>,
        reads_rx: Mutex<mpsc::Receiver<Msg>>,
        entered_tx: mpsc::Sender<u64>,
        entered_rx: Mutex<mpsc::Receiver<u64>>,
        allow_tx: mpsc::Sender<()>,
        allow_rx: Mutex<mpsc::Receiver<()>>,
        closed: CancellationToken,
        write_err: SyncMutex<Option<String>>,
        inside: AtomicI32,
        max_in: AtomicI32,
    }

    impl HeldTransport {
        fn new() -> Arc<Self> {
            let (reads_tx, reads_rx) = mpsc::channel(1);
            let (entered_tx, entered_rx) = mpsc::channel(1024);
            let (allow_tx, allow_rx) = mpsc::channel(1);
            Arc::new(Self {
                reads_tx,
                reads_rx: Mutex::new(reads_rx),
                entered_tx,
                entered_rx: Mutex::new(entered_rx),
                allow_tx,
                allow_rx: Mutex::new(allow_rx),
                closed: CancellationToken::new(),
                write_err: SyncMutex::new(None),
                inside: AtomicI32::new(0),
                max_in: AtomicI32::new(0),
            })
        }

        async fn deliver(&self, code: u64) {
            tokio::time::timeout(TEST_TIMEOUT, self.reads_tx.send(Msg::empty(code)))
                .await
                .expect("read loop did not accept message")
                .unwrap();
        }

        async fn expect_entry(&self, want: u64) {
            let got = tokio::time::timeout(TEST_TIMEOUT, async {
                self.entered_rx.lock().await.recv().await
            })
            .await
            .expect("no write entered transport")
            .expect("entered channel closed");
            assert_eq!(got, want);
        }

        async fn expect_no_entry(&self) {
            let mut rx = self.entered_rx.lock().await;
            if let Ok(got) = rx.try_recv() {
                panic!("unexpected write {got} entered transport");
            }
        }

        async fn release(&self) {
            tokio::time::timeout(TEST_TIMEOUT, self.allow_tx.send(()))
                .await
                .expect("no write waiting to be released")
                .unwrap();
        }
    }

    impl MsgReader for HeldTransport {
        fn read_msg(&self) -> BoxFuture<'_, Result<Msg, P2pError>> {
            Box::pin(async move {
                let mut rx = self.reads_rx.lock().await;
                tokio::select! {
                    biased;
                    _ = self.closed.cancelled() => {
                        Err(P2pError::Io(io::Error::new(io::ErrorKind::UnexpectedEof, "EOF")))
                    }
                    maybe = rx.recv() => maybe.ok_or_else(|| P2pError::Io(io::Error::new(io::ErrorKind::UnexpectedEof, "EOF"))),
                }
            })
        }
    }

    impl MsgWriter for HeldTransport {
        fn write_msg(&self, msg: Msg) -> BoxFuture<'_, Result<(), P2pError>> {
            Box::pin(async move {
                let n = self.inside.fetch_add(1, Ordering::AcqRel) + 1;
                self.max_in.fetch_max(n, Ordering::AcqRel);
                let _ = self.entered_tx.send(msg.code).await;
                if let Some(ref msg_err) = *self.write_err.lock() {
                    self.inside.fetch_sub(1, Ordering::AcqRel);
                    return Err(P2pError::other(msg_err.clone()));
                }
                let res = {
                    let mut rx = self.allow_rx.lock().await;
                    tokio::select! {
                        biased;
                        _ = self.closed.cancelled() => {
                            Err(P2pError::Io(io::Error::new(io::ErrorKind::BrokenPipe, "closed")))
                        }
                        _ = rx.recv() => Ok(()),
                    }
                };
                self.inside.fetch_sub(1, Ordering::AcqRel);
                res
            })
        }
    }

    impl MsgReadWriter for HeldTransport {}

    impl Transport for HeldTransport {
        fn do_enc_handshake<'a>(
            &'a self,
            _prv: &'a SigningKey,
            _dial_dest: Option<&'a Node>,
        ) -> BoxFuture<'a, Result<NodeId, P2pError>> {
            Box::pin(async { Ok(NodeId::ZERO) })
        }

        fn do_proto_handshake<'a>(
            &'a self,
            _our: &'a ProtoHandshake,
        ) -> BoxFuture<'a, Result<ProtoHandshake, P2pError>> {
            Box::pin(async { Err(P2pError::other("unused")) })
        }

        fn raise_frame_limit(&self) {}

        fn close(&self, _err: Option<P2pError>) -> BoxFuture<'_, ()> {
            self.closed.cancel();
            Box::pin(async {})
        }
    }

    async fn run_test_peer(
        tr: Arc<dyn Transport>,
        ping_rx: Option<mpsc::Receiver<()>>,
        caps: Vec<Cap>,
        protocols: Vec<Protocol>,
    ) -> (Arc<LegacyPeer>, oneshot::Receiver<DiscReason>) {
        let mut id = [0u8; 64];
        id[0] = 1;
        let conn = Arc::new(Conn {
            transport: tr,
            inbound: true,
            id: NodeId(id),
            caps,
            name: "test".into(),
            remote_addr: RemoteAddr::Tcp(SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 30303)),
            listen_port: 0,
        });
        let peer = LegacyPeer::new(conn, &protocols);
        let (_, never_rx) = mpsc::channel(1);
        peer.set_ping_rx_async(ping_rx.unwrap_or(never_rx)).await;
        let (done_tx, done_rx) = oneshot::channel();
        let peer_c = Arc::clone(&peer);
        tokio::spawn(async move {
            let r = peer_c.run().await;
            let _ = done_tx.send(r);
        });
        (peer, done_rx)
    }

    async fn wait_for<F: Fn() -> bool>(cond: F) {
        let deadline = tokio::time::Instant::now() + TEST_TIMEOUT;
        while !cond() {
            assert!(tokio::time::Instant::now() < deadline, "wait_for timed out");
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
    }

    /// The remote side is told the same as when a protocol fails.
    #[tokio::test]
    async fn a_protocol_that_panics_ends_the_session() {
        let runs: [ProtocolRunFn; 2] = [
            Arc::new(|_, _| Box::pin(async { panic!("while it runs") })),
            Arc::new(|_, _| panic!("before it runs")),
        ];
        for run in runs {
            let proto = Protocol {
                name: "tst".into(),
                version: 1,
                length: 1,
                run,
            };
            let caps = vec![Cap::new("tst", 1)];
            let tr = HeldTransport::new();
            let (_, done) = run_test_peer(tr, None, caps, vec![proto]).await;
            let reason = tokio::time::timeout(TEST_TIMEOUT, done).await;
            let reason = reason.expect("session goes on").expect("run panicked");
            assert_eq!(reason, DiscReason::SUBPROTOCOL_ERROR);
        }
    }

    /// Every ping is answered, by one writer. The pongs that wait for it are bounded.
    #[tokio::test]
    async fn pings_are_answered_by_one_writer() {
        let tr = HeldTransport::new();
        let (p, _done) =
            run_test_peer(Arc::clone(&tr) as Arc<dyn Transport>, None, vec![], vec![]).await;

        // One pong is being written, the queue is full, and one more ping waits for it.
        let pings = 1 + 64 + 1;
        for _ in 0..pings {
            tr.deliver(PING_MSG).await;
        }
        tr.expect_entry(PONG_MSG).await;
        // The reader waits too, so just one more message fits into the channel to it.
        tr.deliver(PONG_MSG).await;
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(tr.reads_tx.try_send(Msg::empty(PONG_MSG)).is_err());

        for _ in 1..pings {
            tr.release().await;
            tr.expect_entry(PONG_MSG).await;
        }
        tr.release().await;
        wait_for(|| tr.inside.load(Ordering::Acquire) == 0).await;
        tr.expect_no_entry().await;
        assert_eq!(tr.max_in.load(Ordering::Acquire), 1);

        p.disconnect(DiscReason::QUITTING);
    }

    #[tokio::test]
    async fn ping_tick_while_pongs_are_pending() {
        let tr = HeldTransport::new();
        let (ping_tx, ping_rx) = mpsc::channel(1);
        let (p, _done) = run_test_peer(
            Arc::clone(&tr) as Arc<dyn Transport>,
            Some(ping_rx),
            vec![],
            vec![],
        )
        .await;

        for _ in 0..3 {
            tr.deliver(PING_MSG).await;
        }
        tr.expect_entry(PONG_MSG).await;
        ping_tx.send(()).await.unwrap();
        tr.expect_no_entry().await;

        let mut wrote = Vec::new();
        for _ in 0..3 {
            tr.release().await;
            let entry = async { tr.entered_rx.lock().await.recv().await.unwrap() };
            wrote.push(tokio::time::timeout(TEST_TIMEOUT, entry).await.unwrap());
        }
        tr.release().await;
        wrote.sort_unstable();
        assert_eq!(wrote, [PING_MSG, PONG_MSG, PONG_MSG]);
        wait_for(|| tr.inside.load(Ordering::Acquire) == 0).await;
        assert_eq!(tr.max_in.load(Ordering::Acquire), 1);

        p.disconnect(DiscReason::QUITTING);
    }

    #[tokio::test]
    async fn pong_write_error_and_disconnect_with_pending_pong() {
        {
            let tr = HeldTransport::new();
            *tr.write_err.lock() = Some("write failed".into());
            let (_p, done) =
                run_test_peer(Arc::clone(&tr) as Arc<dyn Transport>, None, vec![], vec![]).await;
            tr.deliver(PING_MSG).await;
            tr.expect_entry(PONG_MSG).await;
            let r = tokio::time::timeout(TEST_TIMEOUT, done)
                .await
                .unwrap()
                .unwrap();
            assert_eq!(r, DiscReason::NETWORK_ERROR);
        }

        {
            let tr = HeldTransport::new();
            let (p, done) =
                run_test_peer(Arc::clone(&tr) as Arc<dyn Transport>, None, vec![], vec![]).await;
            tr.deliver(PING_MSG).await;
            tr.expect_entry(PONG_MSG).await;
            tr.deliver(PING_MSG).await;
            p.disconnect(DiscReason::QUITTING);
            // The first reason counts.
            p.disconnect(DiscReason::REQUESTED);
            let r = tokio::time::timeout(TEST_TIMEOUT, done)
                .await
                .unwrap()
                .unwrap();
            assert_eq!(r, DiscReason::QUITTING);
            wait_for(|| tr.inside.load(Ordering::Acquire) == 0).await;
        }
    }

    /// Port of Go `TestPeerRunJoinsProtocolGoroutines` and `TestProtoRWExposesPeerClose`.
    #[tokio::test]
    async fn peer_run_joins_protocols_and_exposes_closed_token() {
        // 1. Peer::run waits for protocol task to return before returning.
        {
            let tr = HeldTransport::new();
            let gate = CancellationToken::new();
            let at_gate = Arc::new(tokio::sync::Notify::new());
            let returned = Arc::new(AtomicU64::new(0));

            let gate_c = gate.clone();
            let at_gate_c = Arc::clone(&at_gate);
            let ret_c = Arc::clone(&returned);
            let proto = Protocol {
                name: "zen".into(),
                version: 1,
                length: 1,
                run: Arc::new(move |_peer, rw| {
                    let gate = gate_c.clone();
                    let at_gate = Arc::clone(&at_gate_c);
                    let ret = Arc::clone(&ret_c);
                    Box::pin(async move {
                        let res = rw.read_msg().await;
                        at_gate.notify_one();
                        gate.cancelled().await;
                        ret.store(1, Ordering::Release);
                        res.map(|_| ())
                    })
                }),
            };

            let at_fut = at_gate.notified();
            tokio::pin!(at_fut);
            at_fut.as_mut().enable();

            let (p, mut done) = run_test_peer(
                Arc::clone(&tr) as Arc<dyn Transport>,
                None,
                vec![Cap::new("zen", 1)],
                vec![proto],
            )
            .await;

            p.disconnect(DiscReason::QUITTING);
            tokio::time::timeout(TEST_TIMEOUT, at_fut).await.unwrap();
            tokio::time::sleep(Duration::from_millis(80)).await;
            assert!(
                done.try_recv().is_err(),
                "run returned while protocol task was still inside Run"
            );
            gate.cancel();
            let r = tokio::time::timeout(TEST_TIMEOUT, done)
                .await
                .unwrap()
                .unwrap();
            assert_eq!(r, DiscReason::QUITTING);
            assert_eq!(returned.load(Ordering::Acquire), 1);
        }

        // 2. ProtoRw::closed() cancels on peer disconnect.
        {
            let tr = HeldTransport::new();
            let proto = Protocol {
                name: "zen".into(),
                version: 1,
                length: 1,
                run: Arc::new(move |_peer, rw| {
                    Box::pin(async move {
                        let closed = rw.closed().expect("ProtoRw must expose closed token");
                        closed.cancelled().await;
                        Ok(())
                    })
                }),
            };
            let (p, done) = run_test_peer(
                Arc::clone(&tr) as Arc<dyn Transport>,
                None,
                vec![Cap::new("zen", 1)],
                vec![proto],
            )
            .await;
            p.disconnect(DiscReason::QUITTING);
            let r = tokio::time::timeout(TEST_TIMEOUT, done)
                .await
                .unwrap()
                .unwrap();
            assert_eq!(r, DiscReason::QUITTING);
        }

        // 3. A protocol write in progress does not hold up the end.
        {
            let tr = HeldTransport::new();
            let start_write = CancellationToken::new();
            let sw = start_write.clone();
            let proto = Protocol {
                name: "tst".into(),
                version: 1,
                length: 1,
                run: Arc::new(move |_peer, rw| {
                    let sw = sw.clone();
                    Box::pin(async move {
                        sw.cancelled().await;
                        send(&*rw, 0, &"payload".to_string()).await
                    })
                }),
            };
            let (p, done) = run_test_peer(
                Arc::clone(&tr) as Arc<dyn Transport>,
                None,
                vec![Cap::new("tst", 1)],
                vec![proto],
            )
            .await;

            start_write.cancel();
            tr.expect_entry(BASE_PROTOCOL_LENGTH).await;
            p.disconnect(DiscReason::QUITTING);
            let r = tokio::time::timeout(TEST_TIMEOUT, done)
                .await
                .unwrap()
                .unwrap();
            assert_eq!(r, DiscReason::QUITTING);
        }
    }

    type Pipe = Rlpx<ReadHalf<DuplexStream>, WriteHalf<DuplexStream>>;

    /// Two ends past the encryption handshake. Each may write `ahead` bytes the other has not read.
    async fn connected(ahead: usize) -> (Arc<Pipe>, Arc<Pipe>) {
        let (ours, theirs) = tokio::io::duplex(ahead);
        let end = |stream| {
            let (r, w) = tokio::io::split(stream);
            Rlpx::new(r, w)
        };
        let (dialer, listener) = (end(ours), end(theirs));
        let (dialer_key, key) = (generate_key(), generate_key());
        let node = Node::new(privkey_id(&key), Ipv4Addr::LOCALHOST.into(), 0, 1);
        let (dialed, accepted) = tokio::join!(
            dialer.do_enc_handshake(&dialer_key, Some(&node)),
            listener.do_enc_handshake(&key, None)
        );
        dialed.and(accepted).unwrap();
        dialer.raise_frame_limit();
        (dialer, listener)
    }

    /// Port of Go `TestLegacyPeerDisconnectDoesNotStallBehindBlockedWrite`: the remote side stops
    /// reading in the middle of a frame.
    #[tokio::test]
    async fn disconnect_does_not_stall_behind_a_blocked_write() {
        let (transport, remote) = connected(1024).await;

        let (writing_tx, mut writing_rx) = mpsc::channel(1);
        let proto = Protocol {
            name: "tst".into(),
            version: 1,
            length: 1,
            run: Arc::new(move |_, rw| {
                let writing_tx = writing_tx.clone();
                Box::pin(async move {
                    writing_tx.send(()).await.unwrap();
                    rw.write_msg(Msg::from_bytes(0, vec![0; 4096])).await
                })
            }),
        };
        let (peer, done) =
            run_test_peer(transport.clone(), None, vec![proto.cap()], vec![proto]).await;
        writing_rx.recv().await.unwrap();
        tokio::time::sleep(Duration::from_millis(40)).await;

        let start = tokio::time::Instant::now();
        peer.disconnect(DiscReason::QUITTING);
        let reason = tokio::time::timeout(TEST_TIMEOUT, done)
            .await
            .expect("run waits for the write")
            .unwrap();
        assert_eq!(reason, DiscReason::QUITTING);
        assert!(start.elapsed() < Duration::from_secs(1));
        // Both halves of the connection are gone.
        drop(peer);
        assert!(remote.write_msg(Msg::empty(PING_MSG)).await.is_err());
    }

    /// The reason is given only if the remote side takes it at once.
    #[tokio::test]
    async fn close_does_not_wait_long_for_the_remote_side() {
        let (transport, _remote) = connected(600).await;
        // This leaves room for less than a frame.
        let filler = Msg::from_bytes(BASE_PROTOCOL_LENGTH, vec![0; 510]);
        transport.write_msg(filler).await.unwrap();
        let reason = P2pError::Disc(DiscReason::QUITTING);
        tokio::time::timeout(Duration::from_secs(1), transport.close(Some(reason)))
            .await
            .expect("close waits for the remote side");
    }

    #[test]
    fn proto_handshake_decodes_non_utf8_name_and_cap_bytes() {
        let id = privkey_id(&generate_key());
        let bad_name: &[u8] = b"znn\xff\xfe";
        let cap_raw = [0xc4u8, 0x82, 0xff, 0xfe, 0x3d]; // [b"\xff\xfe", 61]
        let mut body = Vec::new();
        rlp::encode_u64(4, &mut body);
        rlp::encode_bytes(bad_name, &mut body);
        rlp::encode_list_header(cap_raw.len(), &mut body);
        body.extend_from_slice(&cap_raw);
        rlp::encode_u64(35995, &mut body);
        id.rlp_encode(&mut body);
        let mut rlp = Vec::new();
        rlp::encode_list_header(body.len(), &mut rlp);
        rlp.extend_from_slice(&body);

        let hs = ProtoHandshake::rlp_decode(&mut rlp.as_slice())
            .expect("non-UTF-8 Go strings in ProtoHandshake must decode cleanly");
        assert_eq!(hs.version, 4);
        assert_eq!(hs.name, "znn\u{FFFD}\u{FFFD}");
        assert_eq!(hs.caps.len(), 1);
        assert_eq!(hs.caps[0].name, "\u{FFFD}\u{FFFD}");
        assert_eq!(hs.caps[0].version, 61);
        assert_eq!(hs.listen_port, 35995);
        assert_eq!(hs.id, id);
    }
}
