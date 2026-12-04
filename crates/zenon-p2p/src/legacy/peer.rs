//! Legacy devp2p/RLPx peer session, subprotocol muxing, and single-writer keepalive loop
//! (`p2p/legacy/peer.go`).

use std::collections::HashMap;
use std::fmt;
use std::io;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use tokio::sync::{mpsc, Mutex};
use tokio::task::JoinSet;

use zenon_common::cancel::CancellationToken;
use zenon_common::encoding::hex::encode_hex;
use zenon_common::logs::targets;
use zenon_common::rlp::{self, RlpError};
use zenon_common::zdebug;

use super::server::{Conn, ConnFlag};
use crate::discover::NodeId;
use crate::message::{send_empty_list, Msg, MsgReadWriter, MsgWriter, RlpDecode, RlpEncode};
use crate::peer::{Peer, RemoteAddr};
use crate::peer_error::{
    decode_disc_reason_lenient, disc_reason_for_error, DiscReason, P2pError, PeerError,
    PeerErrorCode,
};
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
        if !payload.is_empty() {
            return Err(RlpError::TrailingBytes);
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

/// Connected remote peer over legacy devp2p/RLPx (`OWNERSHIP.tsv` row 37, `legacy.Peer`).
pub struct LegacyPeer {
    rw: Arc<Conn>,
    running: HashMap<String, Arc<ProtoRw>>,
    closed: CancellationToken,
    disc_tx: mpsc::Sender<DiscReason>,
    disc_rx: Mutex<Option<mpsc::Receiver<DiscReason>>>,
    proto_err_tx: mpsc::Sender<P2pError>,
    proto_err_rx: Mutex<Option<mpsc::Receiver<P2pError>>>,
    werr_rx: Mutex<Option<mpsc::Receiver<P2pError>>>,
    /// Coalesces multiple incoming pings into at most one pending pong reply (`cap = 1`).
    pong_pending_tx: mpsc::Sender<()>,
    pong_pending_rx: Mutex<Option<mpsc::Receiver<()>>>,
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
    pub(crate) fn new(conn: Arc<Conn>, protocols: &[Protocol]) -> Arc<Self> {
        let closed = CancellationToken::new();
        let (werr_tx, werr_rx) = mpsc::channel(1);
        let (disc_tx, disc_rx) = mpsc::channel(1);
        let (pong_pending_tx, pong_pending_rx) = mpsc::channel(1);

        let matched = compute_matched_protocols(protocols, &conn.caps, BASE_PROTOCOL_LENGTH);
        let proto_err_cap = matched.len() + 2;
        let (proto_err_tx, proto_err_rx) = mpsc::channel(proto_err_cap);

        let mut running = HashMap::with_capacity(matched.len());
        let writer: Arc<dyn MsgWriter> = Arc::clone(&conn.transport) as Arc<dyn MsgWriter>;
        for (name, mp) in matched {
            running.insert(
                name,
                ProtoRw::new(
                    mp.protocol,
                    mp.offset,
                    closed.clone(),
                    werr_tx.clone(),
                    Arc::clone(&writer),
                ),
            );
        }

        Arc::new(Self {
            rw: conn,
            running,
            closed,
            disc_tx,
            disc_rx: Mutex::new(Some(disc_rx)),
            proto_err_tx,
            proto_err_rx: Mutex::new(Some(proto_err_rx)),
            werr_rx: Mutex::new(Some(werr_rx)),
            pong_pending_tx,
            pong_pending_rx: Mutex::new(Some(pong_pending_rx)),
            ping_rx: Mutex::new(None),
        })
    }

    pub(crate) fn is_flag(&self, flag: ConnFlag) -> bool {
        self.rw.is(flag)
    }

    pub fn local_addr(&self) -> RemoteAddr {
        self.rw.local_addr.clone()
    }

    #[cfg(test)]
    pub(crate) async fn set_ping_rx_async(&self, rx: mpsc::Receiver<()>) {
        *self.ping_rx.lock().await = Some(rx);
    }

    #[cfg(test)]
    pub(crate) fn has_pending_pong(&self) -> bool {
        self.pong_pending_tx.capacity() == 0
    }

    fn get_proto(&self, code: u64) -> Result<Arc<ProtoRw>, P2pError> {
        for proto in self.running.values() {
            if code >= proto.offset && code < proto.offset + proto.protocol.length {
                return Ok(Arc::clone(proto));
            }
        }
        Err(P2pError::Peer(PeerError::new(
            PeerErrorCode::InvalidMsgCode,
            code.to_string(),
        )))
    }

    /// Runs the peer's read loop, single-writer ping/pong loop, and matched subprotocols,
    /// joining ALL tasks before returning the final [`DiscReason`] (`Peer.run`).
    pub async fn run(self: &Arc<Self>) -> DiscReason {
        let mut disc_rx = self
            .disc_rx
            .lock()
            .await
            .take()
            .expect("LegacyPeer::run called twice");
        let mut proto_err_rx = self
            .proto_err_rx
            .lock()
            .await
            .take()
            .expect("LegacyPeer::run called twice");
        let mut werr_rx = self
            .werr_rx
            .lock()
            .await
            .take()
            .expect("LegacyPeer::run called twice");
        let pong_pending_rx = self
            .pong_pending_rx
            .lock()
            .await
            .take()
            .expect("LegacyPeer::run called twice");
        let ping_rx = self.ping_rx.lock().await.take();

        let (read_err_tx, mut read_err_rx) = mpsc::channel::<P2pError>(1);
        let mut tasks = JoinSet::new();

        // Spawn readLoop
        {
            let me = Arc::clone(self);
            tasks.spawn(async move {
                me.read_loop(read_err_tx).await;
            });
        }

        // Spawn single-writer pingLoop
        {
            let me = Arc::clone(self);
            tasks.spawn(async move {
                me.ping_loop(pong_pending_rx, ping_rx).await;
            });
        }

        // Spawn matched protocol handlers
        for proto in self.running.values() {
            let me = Arc::clone(self);
            let proto_rw = Arc::clone(proto);
            let run_fn = Arc::clone(&proto.protocol.run);
            let proto_err_tx = self.proto_err_tx.clone();
            tasks.spawn(async move {
                let res = (run_fn)(
                    Arc::clone(&me) as Arc<dyn Peer>,
                    Arc::clone(&proto_rw) as Arc<dyn MsgReadWriter>,
                )
                .await;
                let err = match res {
                    Ok(()) => P2pError::other("protocol returned"),
                    Err(e) => e,
                };
                let _ = proto_err_tx.send(err).await;
            });
        }

        let mut requested = false;
        let mut reason;

        tokio::select! {
            Some(err) = werr_rx.recv() => {
                zdebug!(target: targets::P2P, peer = %self, error = %err, "write error");
                reason = DiscReason::NETWORK_ERROR;
            }
            Some(err) = read_err_rx.recv() => {
                match err {
                    P2pError::Disc(r) => {
                        zdebug!(target: targets::P2P, peer = %self, reason = %r, "remote requested disconnect");
                        requested = true;
                        reason = r;
                    }
                    other => {
                        zdebug!(target: targets::P2P, peer = %self, error = %other, "read error");
                        reason = DiscReason::NETWORK_ERROR;
                    }
                }
            }
            Some(err) = proto_err_rx.recv() => {
                reason = disc_reason_for_error(&err);
                zdebug!(target: targets::P2P, peer = %self, error = %err, reason = %reason, "protocol error");
            }
            Some(r) = disc_rx.recv() => {
                zdebug!(target: targets::P2P, peer = %self, reason = %r, "locally requested disconnect");
                reason = r;
            }
        }

        self.rw.transport.close(Some(P2pError::Disc(reason))).await;
        self.closed.cancel();

        // Join readLoop, pingLoop, and EVERY subprotocol task before returning.
        while tasks.join_next().await.is_some() {}

        if requested {
            reason = DiscReason::REQUESTED;
        }
        reason
    }

    async fn ping_loop(
        &self,
        mut pong_pending_rx: mpsc::Receiver<()>,
        mut custom_ping_rx: Option<mpsc::Receiver<()>>,
    ) {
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
                    Some(()) = pong_pending_rx.recv() => PingEvent::Pong,
                }
            };

            match ev {
                PingEvent::Closed => return,
                PingEvent::PingTick(false) => {
                    // Custom test ping channel closed; wait only for pongs or close.
                    custom_ping_rx = None;
                }
                PingEvent::PingTick(true) => {
                    if let Err(err) = send_empty_list(&*self.rw.transport, PING_MSG).await {
                        let _ = self.proto_err_tx.send(err).await;
                        return;
                    }
                }
                PingEvent::Pong => {
                    if let Err(err) = send_empty_list(&*self.rw.transport, PONG_MSG).await {
                        let _ = self.proto_err_tx.send(err).await;
                        return;
                    }
                }
            }
        }
    }

    async fn read_loop(&self, errc: mpsc::Sender<P2pError>) {
        loop {
            let mut msg = match self.rw.transport.read_msg().await {
                Ok(m) => m,
                Err(err) => {
                    let _ = errc.send(err).await;
                    return;
                }
            };
            msg.received_at = SystemTime::now();
            if let Err(err) = self.handle(msg).await {
                let _ = errc.send(err).await;
                return;
            }
        }
    }

    async fn handle(&self, mut msg: Msg) -> Result<(), P2pError> {
        if msg.code == PING_MSG {
            let _ = msg.discard();
            // Coalesce into at most one pending pong reply.
            let _ = self.pong_pending_tx.try_send(());
            return Ok(());
        }
        if msg.code == DISC_MSG {
            let raw = msg.read_all();
            let reason = decode_disc_reason_lenient(&raw);
            return Err(P2pError::Disc(reason));
        }
        if msg.code < BASE_PROTOCOL_LENGTH {
            return msg.discard();
        }
        let proto = self
            .get_proto(msg.code)
            .map_err(|_| P2pError::other(format!("msg code out of range: {}", msg.code)))?;
        tokio::select! {
            biased;
            _ = self.closed.cancelled() => {
                Err(P2pError::Io(io::Error::new(io::ErrorKind::UnexpectedEof, "EOF")))
            }
            res = proto.in_tx.send(msg) => {
                res.map_err(|_| P2pError::Io(io::Error::new(io::ErrorKind::UnexpectedEof, "EOF")))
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
            let _ = self.disc_tx.try_send(reason);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::net::{IpAddr, Ipv4Addr, SocketAddr};
    use std::sync::atomic::{AtomicI32, AtomicU64, Ordering};

    use k256::ecdsa::SigningKey;
    use tokio::sync::oneshot;
    use zenon_common::sync::Mutex as SyncMutex;

    use super::*;
    use crate::discover::Node;
    use crate::legacy::server::Transport;
    use crate::message::{send, BoxFuture, MsgReader};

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
            flags: ConnFlag::INBOUND,
            id: NodeId(id),
            caps,
            name: "test".into(),
            remote_addr: RemoteAddr::Tcp(SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 30303)),
            local_addr: RemoteAddr::Tcp(SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 30304)),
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

    /// Port of Go `TestPingsAreAnsweredByOneWriter` (`p2p/legacy/peer_test.go`).
    #[tokio::test]
    async fn pings_are_answered_by_one_writer() {
        let tr = HeldTransport::new();
        let (p, _done) =
            run_test_peer(Arc::clone(&tr) as Arc<dyn Transport>, None, vec![], vec![]).await;

        tr.deliver(PING_MSG).await;
        tr.expect_entry(PONG_MSG).await;

        for _ in 0..200 {
            tr.deliver(PING_MSG).await;
        }
        tr.deliver(GET_PEERS_MSG).await; // barrier
        tr.deliver(GET_PEERS_MSG).await; // ensure previous handled

        assert_eq!(tr.max_in.load(Ordering::Acquire), 1);
        tr.expect_no_entry().await;
        assert!(p.has_pending_pong());

        tr.release().await;
        tr.expect_entry(PONG_MSG).await;
        assert!(!p.has_pending_pong());
        tr.release().await;
        wait_for(|| tr.inside.load(Ordering::Acquire) == 0).await;
        tr.expect_no_entry().await;

        tr.deliver(PING_MSG).await;
        tr.expect_entry(PONG_MSG).await;
        tr.release().await;
        wait_for(|| tr.inside.load(Ordering::Acquire) == 0).await;
        assert_eq!(tr.max_in.load(Ordering::Acquire), 1);

        p.disconnect(DiscReason::QUITTING);
    }

    /// Port of Go `TestPingTickWhilePongIsPending` (`p2p/legacy/peer_test.go`).
    #[tokio::test]
    async fn ping_tick_while_pong_is_pending() {
        let tr = HeldTransport::new();
        let (ping_tx, ping_rx) = mpsc::channel(1);
        let (p, _done) = run_test_peer(
            Arc::clone(&tr) as Arc<dyn Transport>,
            Some(ping_rx),
            vec![],
            vec![],
        )
        .await;

        tr.deliver(PING_MSG).await;
        tr.expect_entry(PONG_MSG).await;
        tr.deliver(PING_MSG).await;
        tr.deliver(PING_MSG).await;
        tr.deliver(GET_PEERS_MSG).await;
        tr.deliver(GET_PEERS_MSG).await;
        assert!(p.has_pending_pong());

        ping_tx.send(()).await.unwrap();
        tr.expect_no_entry().await;

        tr.release().await;
        let mut wrote = Vec::new();
        for _ in 0..2 {
            let code = tokio::time::timeout(TEST_TIMEOUT, async {
                tr.entered_rx.lock().await.recv().await.unwrap()
            })
            .await
            .unwrap();
            wrote.push(code);
            tr.release().await;
        }
        assert!(
            wrote == [PING_MSG, PONG_MSG] || wrote == [PONG_MSG, PING_MSG],
            "wrote={wrote:?}"
        );
        wait_for(|| tr.inside.load(Ordering::Acquire) == 0).await;
        assert_eq!(tr.max_in.load(Ordering::Acquire), 1);

        p.disconnect(DiscReason::QUITTING);
    }

    /// Port of Go `TestPongWriteErrorClosesPeer` and `TestDisconnectWithPendingPong`.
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
            assert_eq!(r, DiscReason::SUBPROTOCOL_ERROR);
        }

        {
            let tr = HeldTransport::new();
            let (p, done) =
                run_test_peer(Arc::clone(&tr) as Arc<dyn Transport>, None, vec![], vec![]).await;
            tr.deliver(PING_MSG).await;
            tr.expect_entry(PONG_MSG).await;
            tr.deliver(PING_MSG).await;
            tr.deliver(GET_PEERS_MSG).await;
            p.disconnect(DiscReason::QUITTING);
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

        // 3. Protocol write queues behind transport write lock before close.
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

    struct LockedTransport {
        write_mu: Mutex<()>,
        requested: std::sync::atomic::AtomicUsize,
        in_tx: mpsc::Sender<Msg>,
        in_rx: Mutex<mpsc::Receiver<Msg>>,
        entered_tx: mpsc::UnboundedSender<u64>,
        entered_rx: Mutex<mpsc::UnboundedReceiver<u64>>,
        expire_tx: mpsc::Sender<()>,
        expire_rx: Mutex<mpsc::Receiver<()>>,
        closing: tokio::sync::Notify,
        closed: CancellationToken,
    }

    impl LockedTransport {
        fn new() -> Arc<Self> {
            let (in_tx, in_rx) = mpsc::channel(16);
            let (entered_tx, entered_rx) = mpsc::unbounded_channel();
            let (expire_tx, expire_rx) = mpsc::channel(16);
            Arc::new(Self {
                write_mu: Mutex::new(()),
                requested: std::sync::atomic::AtomicUsize::new(0),
                in_tx,
                in_rx: Mutex::new(in_rx),
                entered_tx,
                entered_rx: Mutex::new(entered_rx),
                expire_tx,
                expire_rx: Mutex::new(expire_rx),
                closing: tokio::sync::Notify::new(),
                closed: CancellationToken::new(),
            })
        }
    }

    impl MsgReader for LockedTransport {
        fn read_msg(&self) -> BoxFuture<'_, Result<Msg, P2pError>> {
            Box::pin(async move {
                let mut rx = self.in_rx.lock().await;
                tokio::select! {
                    biased;
                    _ = self.closed.cancelled() => Err(P2pError::Other("EOF".into())),
                    m = rx.recv() => m.ok_or_else(|| P2pError::Other("EOF".into())),
                }
            })
        }
    }

    impl MsgWriter for LockedTransport {
        fn write_msg(&self, msg: Msg) -> BoxFuture<'_, Result<(), P2pError>> {
            Box::pin(async move {
                self.requested.fetch_add(1, Ordering::AcqRel);
                let _g = self.write_mu.lock().await;
                if self.closed.is_cancelled() {
                    return Err(P2pError::Other("closed".into()));
                }
                let _ = self.entered_tx.send(msg.code);
                let _ = self.expire_rx.lock().await.recv().await;
                Err(P2pError::Other("write expired".into()))
            })
        }
    }

    impl MsgReadWriter for LockedTransport {}

    impl Transport for LockedTransport {
        fn do_enc_handshake<'a>(
            &'a self,
            _prv: &'a k256::ecdsa::SigningKey,
            _dial_dest: Option<&'a crate::discover::Node>,
        ) -> BoxFuture<'a, Result<NodeId, P2pError>> {
            Box::pin(async { Ok(NodeId::ZERO) })
        }

        fn do_proto_handshake<'a>(
            &'a self,
            our: &'a ProtoHandshake,
        ) -> BoxFuture<'a, Result<ProtoHandshake, P2pError>> {
            let h = our.clone();
            Box::pin(async move { Ok(h) })
        }

        fn raise_frame_limit(&self) {}

        fn close(&self, _err: Option<P2pError>) -> BoxFuture<'_, ()> {
            Box::pin(async move {
                self.closing.notify_waiters();
                self.requested.fetch_add(1, Ordering::AcqRel);
                let _g = self.write_mu.lock().await;
                self.closed.cancel();
            })
        }
    }

    /// Port of Go `TestDisconnectWaitsForWritesAheadOfClose` (`p2p/legacy/peer_test.go`).
    #[tokio::test]
    async fn disconnect_waits_for_writes_ahead_of_close() {
        let tr = LockedTransport::new();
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
        let (p, mut done) = run_test_peer(
            Arc::clone(&tr) as Arc<dyn Transport>,
            None,
            vec![proto.cap()],
            vec![proto],
        )
        .await;

        // 1. A pong holds the transport write lock.
        tr.in_tx.send(Msg::empty(PING_MSG)).await.unwrap();
        let code = tokio::time::timeout(TEST_TIMEOUT, tr.entered_rx.lock().await.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(code, PONG_MSG);

        // 2. A protocol write queues behind it on the write lock.
        start_write.cancel();
        let deadline = tokio::time::Instant::now() + TEST_TIMEOUT;
        while tr.requested.load(Ordering::Acquire) < 2 {
            assert!(tokio::time::Instant::now() < deadline);
            tokio::time::sleep(Duration::from_millis(5)).await;
        }

        // 3. Disconnect triggers close(), queuing 3rd on the write lock.
        let closing_fut = tr.closing.notified();
        tokio::pin!(closing_fut);
        closing_fut.as_mut().enable();
        p.disconnect(DiscReason::QUITTING);
        tokio::time::timeout(TEST_TIMEOUT, closing_fut)
            .await
            .expect("run did not call close after Disconnect");
        let deadline = tokio::time::Instant::now() + TEST_TIMEOUT;
        while tr.requested.load(Ordering::Acquire) < 3 {
            assert!(tokio::time::Instant::now() < deadline);
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert!(
            done.try_recv().is_err(),
            "run returned before writes expired"
        );

        // 4. Expire pong -> protocol write acquires lock; run still waiting.
        tr.expire_tx.send(()).await.unwrap();
        let code = tokio::time::timeout(TEST_TIMEOUT, tr.entered_rx.lock().await.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(code, BASE_PROTOCOL_LENGTH);
        assert!(
            done.try_recv().is_err(),
            "run returned before protocol write expired"
        );

        // 5. Expire protocol write -> close takes lock, closes transport, run returns QUITTING.
        tr.expire_tx.send(()).await.unwrap();
        let reason = tokio::time::timeout(TEST_TIMEOUT, done)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(reason, DiscReason::QUITTING);
        assert!(tr.closed.is_cancelled());
        assert!(tr.entered_rx.lock().await.try_recv().is_err());
    }

    #[test]
    fn proto_handshake_decodes_non_utf8_name_and_cap_bytes() {
        let id = NodeId([0x11u8; 64]);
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
