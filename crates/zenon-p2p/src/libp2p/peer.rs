//! Libp2p peer session, subprotocol muxing, and single-writer keepalive loop
//! (`p2p/libp2p/peer.go`).

use std::collections::HashMap;
use std::fmt;
use std::io;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

use bytes::Bytes;
use futures::future::BoxFuture;
use libp2p::{Multiaddr, PeerId};
use tokio::sync::{mpsc, Mutex};
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;

use super::stream_rw::StreamRw;
use crate::discover::NodeId;
use crate::legacy::peer::{
    ProtoHandshake, BASE_PROTOCOL_LENGTH, BASE_PROTOCOL_MAX_MSG_SIZE, BASE_PROTOCOL_VERSION,
    DISC_MSG, HANDSHAKE_MSG, PING_MSG, PONG_MSG,
};
use crate::message::{send_empty_list, Msg, MsgReadWriter, MsgReader, MsgWriter};
use crate::peer::{Peer, RemoteAddr};
use crate::peer_error::{
    decode_disc_reason_lenient, disc_reason_for_error, encode_disc_reason, DiscReason, P2pError,
    PeerError, PeerErrorCode,
};
use crate::protocol::{sort_caps_by_name_and_version, Cap, Protocol};

pub const LIBP2P_BASE_PROTOCOL_VERSION: u64 = BASE_PROTOCOL_VERSION;
pub const LIBP2P_BASE_PROTOCOL_LENGTH: u64 = BASE_PROTOCOL_LENGTH;
pub const LIBP2P_BASE_PROTOCOL_MAX_MSG_SIZE: u32 = BASE_PROTOCOL_MAX_MSG_SIZE;
pub const PING_INTERVAL: Duration = Duration::from_secs(15);
pub const DISC_WRITE_TIMEOUT: Duration = Duration::from_secs(1);

pub type Libp2pProtoHandshake = ProtoHandshake;

/// Connection state backing a [`Libp2pPeer`] (`libp2p.peerConn`).
pub struct PeerConn {
    pub rw: Option<Arc<StreamRw>>,
    pub id: NodeId,
    pub caps: Vec<Cap>,
    pub name: String,
    pub remote_peer: Option<PeerId>,
    pub remote_addr: RemoteAddr,
    pub local_addr: RemoteAddr,
}

impl PeerConn {
    /// Clean disconnect writes `discMsg` under `DISC_WRITE_TIMEOUT` (cutting short any stalled
    /// write via `limit_write_deadline`) and half-closes; unclean disconnect resets immediately.
    pub async fn close(&self, reason: DiscReason) {
        let Some(ref rw) = self.rw else {
            return;
        };
        if reason != DiscReason::NETWORK_ERROR {
            rw.limit_write_deadline(Instant::now() + DISC_WRITE_TIMEOUT);
            let payload = encode_disc_reason(reason);
            let _ = rw
                .write_msg(Msg::from_bytes(DISC_MSG, Bytes::from(payload)))
                .await;
            rw.close_graceful().await;
            return;
        }
        rw.reset_and_drop().await;
    }
}

/// Multiplexed subprotocol message stream (`libp2p.protoRW`).
pub struct ProtoRw {
    protocol: Protocol,
    in_tx: mpsc::Sender<Msg>,
    in_rx: Mutex<mpsc::Receiver<Msg>>,
    closed: CancellationToken,
    wstart_rx: Arc<Mutex<mpsc::Receiver<()>>>,
    werr_tx: mpsc::Sender<Result<(), P2pError>>,
    offset: u64,
    w: Arc<dyn MsgWriter>,
}

impl MsgWriter for ProtoRw {
    fn write_msg(&self, mut msg: Msg) -> BoxFuture<'_, Result<(), P2pError>> {
        Box::pin(async move {
            if msg.code >= self.protocol.length {
                return Err(P2pError::Peer(PeerError::new(
                    PeerErrorCode::InvalidMsgCode,
                    "not handled",
                )));
            }
            msg.code += self.offset;
            let got_token = {
                let mut rx = self.wstart_rx.lock().await;
                tokio::select! {
                    biased;
                    _ = self.closed.cancelled() => false,
                    tok = rx.recv() => tok.is_some(),
                }
            };
            if !got_token {
                return Err(P2pError::other("shutting down"));
            }
            let res = self.w.write_msg(msg).await;
            let report = match &res {
                Ok(()) => Ok(()),
                Err(e) => Err(P2pError::other(e.to_string())),
            };
            let _ = self.werr_tx.send(report).await;
            res
        })
    }
}

impl MsgReader for ProtoRw {
    fn read_msg(&self) -> BoxFuture<'_, Result<Msg, P2pError>> {
        Box::pin(async move {
            let mut rx = self.in_rx.lock().await;
            tokio::select! {
                biased;
                _ = self.closed.cancelled() => {
                    Err(P2pError::Io(io::Error::new(io::ErrorKind::UnexpectedEof, "EOF")))
                }
                maybe = rx.recv() => match maybe {
                    Some(mut msg) => {
                        msg.code -= self.offset;
                        Ok(msg)
                    }
                    None => Err(P2pError::Io(io::Error::new(io::ErrorKind::UnexpectedEof, "EOF"))),
                }
            }
        })
    }
}

impl MsgReadWriter for ProtoRw {
    fn closed(&self) -> Option<CancellationToken> {
        Some(self.closed.clone())
    }
}

pub(crate) fn count_matching_protocols(protocols: &[Protocol], caps: &[Cap]) -> usize {
    let mut n = 0;
    for cap in caps {
        for proto in protocols {
            if proto.name == cap.name && proto.version == cap.version {
                n += 1;
            }
        }
    }
    n
}

struct MatchedProto {
    protocol: Protocol,
    offset: u64,
}

fn compute_matched_protocols(
    protocols: &[Protocol],
    caps: &[Cap],
) -> HashMap<String, MatchedProto> {
    let mut sorted = caps.to_vec();
    sort_caps_by_name_and_version(&mut sorted);
    let mut offset = LIBP2P_BASE_PROTOCOL_LENGTH;
    let mut result: HashMap<String, MatchedProto> = HashMap::new();

    'outer: for cap in &sorted {
        for proto in protocols {
            if proto.name == cap.name && proto.version == cap.version {
                if let Some(old) = result.get(&cap.name) {
                    offset -= old.protocol.length;
                }
                result.insert(
                    cap.name.clone(),
                    MatchedProto {
                        protocol: proto.clone(),
                        offset,
                    },
                );
                offset += proto.length;
                continue 'outer;
            }
        }
    }
    result
}

/// Connected remote peer over libp2p `/znn/eth/1` (`OWNERSHIP.tsv` row 39, `libp2p.Peer`).
pub struct Libp2pPeer {
    rw: PeerConn,
    running: HashMap<String, Arc<ProtoRw>>,
    closed: CancellationToken,
    disc_tx: mpsc::Sender<DiscReason>,
    disc_rx: Mutex<Option<mpsc::Receiver<DiscReason>>>,
    proto_err_tx: mpsc::Sender<P2pError>,
    proto_err_rx: Mutex<Option<mpsc::Receiver<P2pError>>>,
    wstart_tx: mpsc::Sender<()>,
    werr_rx: Mutex<Option<mpsc::Receiver<Result<(), P2pError>>>>,
    pong_pending_tx: mpsc::Sender<()>,
    pong_pending_rx: Mutex<Option<mpsc::Receiver<()>>>,
    ping_rx: Mutex<Option<mpsc::Receiver<()>>>,
    pub(crate) inbound: bool,
    pub(crate) origin_group: String,
    pub(crate) origin_addr: Option<Multiaddr>,
}

impl fmt::Debug for Libp2pPeer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Libp2pPeer")
            .field("id", &self.rw.id)
            .field("name", &self.rw.name)
            .field("remote_peer", &self.rw.remote_peer)
            .field("inbound", &self.inbound)
            .finish()
    }
}

impl fmt::Display for Libp2pPeer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "Peer {} {}",
            hex::encode(&self.rw.id.0[..8]),
            self.rw.remote_addr
        )
    }
}

impl Libp2pPeer {
    /// Creates a synthetic test peer with no live stream (`libp2p.NewPeer`).
    pub fn new_test(id: NodeId, name: impl Into<String>, mut caps: Vec<Cap>) -> Arc<Self> {
        sort_caps_by_name_and_version(&mut caps);
        let closed = CancellationToken::new();
        closed.cancel();
        let (disc_tx, disc_rx) = mpsc::channel(1);
        let (proto_err_tx, proto_err_rx) = mpsc::channel(1);
        let (wstart_tx, _) = mpsc::channel(1);
        let (_, werr_rx) = mpsc::channel(1);
        let (pong_pending_tx, pong_pending_rx) = mpsc::channel(1);
        Arc::new(Self {
            rw: PeerConn {
                rw: None,
                id,
                caps,
                name: name.into(),
                remote_peer: None,
                remote_addr: RemoteAddr::Custom {
                    network: "libp2p".into(),
                    addr: String::new(),
                },
                local_addr: RemoteAddr::Custom {
                    network: "libp2p".into(),
                    addr: String::new(),
                },
            },
            running: HashMap::new(),
            closed,
            disc_tx,
            disc_rx: Mutex::new(Some(disc_rx)),
            proto_err_tx,
            proto_err_rx: Mutex::new(Some(proto_err_rx)),
            wstart_tx,
            werr_rx: Mutex::new(Some(werr_rx)),
            pong_pending_tx,
            pong_pending_rx: Mutex::new(Some(pong_pending_rx)),
            ping_rx: Mutex::new(None),
            inbound: false,
            origin_group: String::new(),
            origin_addr: None,
        })
    }

    /// Creates a live peer backed by a [`StreamRw`] (`newPeerFromStream`).
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn from_stream(
        rw: Arc<StreamRw>,
        id: NodeId,
        mut caps: Vec<Cap>,
        name: String,
        protocols: &[Protocol],
        inbound: bool,
        origin_group: String,
    ) -> Arc<Self> {
        sort_caps_by_name_and_version(&mut caps);
        let meta = rw.meta().clone();
        let remote_addr = match meta.remote_addr.clone() {
            Some(ma) => RemoteAddr::Multiaddr(ma),
            None => RemoteAddr::Custom {
                network: "libp2p".into(),
                addr: String::new(),
            },
        };
        let local_addr = match meta.local_addr.clone() {
            Some(ma) => RemoteAddr::Multiaddr(ma),
            None => RemoteAddr::Custom {
                network: "libp2p".into(),
                addr: String::new(),
            },
        };

        let closed = CancellationToken::new();
        let (wstart_tx, wstart_rx) = mpsc::channel(1);
        let wstart_rx = Arc::new(Mutex::new(wstart_rx));
        let (werr_tx, werr_rx) = mpsc::channel(1);
        let (disc_tx, disc_rx) = mpsc::channel(1);
        let (pong_pending_tx, pong_pending_rx) = mpsc::channel(1);

        let matched = compute_matched_protocols(protocols, &caps);
        let (proto_err_tx, proto_err_rx) = mpsc::channel(matched.len() + 2);
        let writer: Arc<dyn MsgWriter> = Arc::clone(&rw) as Arc<dyn MsgWriter>;
        let mut running = HashMap::with_capacity(matched.len());
        for (pname, mp) in matched {
            let (in_tx, in_rx) = mpsc::channel(1);
            running.insert(
                pname,
                Arc::new(ProtoRw {
                    protocol: mp.protocol,
                    in_tx,
                    in_rx: Mutex::new(in_rx),
                    closed: closed.clone(),
                    wstart_rx: Arc::clone(&wstart_rx),
                    werr_tx: werr_tx.clone(),
                    offset: mp.offset,
                    w: Arc::clone(&writer),
                }),
            );
        }

        Arc::new(Self {
            rw: PeerConn {
                rw: Some(rw),
                id,
                caps,
                name,
                remote_peer: meta.remote_peer,
                remote_addr,
                local_addr,
            },
            running,
            closed,
            disc_tx,
            disc_rx: Mutex::new(Some(disc_rx)),
            proto_err_tx,
            proto_err_rx: Mutex::new(Some(proto_err_rx)),
            wstart_tx,
            werr_rx: Mutex::new(Some(werr_rx)),
            pong_pending_tx,
            pong_pending_rx: Mutex::new(Some(pong_pending_rx)),
            ping_rx: Mutex::new(None),
            inbound,
            origin_group,
            origin_addr: meta.remote_addr,
        })
    }

    pub fn remote_peer_id(&self) -> Option<PeerId> {
        self.rw.remote_peer
    }

    pub fn remote_peer_id_string(&self) -> String {
        self.rw
            .remote_peer
            .map(|p| p.to_string())
            .unwrap_or_default()
    }

    pub fn local_addr(&self) -> RemoteAddr {
        self.rw.local_addr.clone()
    }

    #[cfg(test)]
    pub(crate) async fn set_ping_rx(&self, rx: mpsc::Receiver<()>) {
        *self.ping_rx.lock().await = Some(rx);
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

    /// Runs the read loop, single-writer ping/pong loop, and matched subprotocols, joining all
    /// tasks before returning (`libp2p.Peer.run`).
    pub async fn run(self: &Arc<Self>) -> DiscReason {
        let mut disc_rx = self
            .disc_rx
            .lock()
            .await
            .take()
            .expect("Libp2pPeer::run called twice");
        let mut proto_err_rx = self
            .proto_err_rx
            .lock()
            .await
            .take()
            .expect("Libp2pPeer::run called twice");
        let mut werr_rx = self
            .werr_rx
            .lock()
            .await
            .take()
            .expect("Libp2pPeer::run called twice");
        let pong_pending_rx = self
            .pong_pending_rx
            .lock()
            .await
            .take()
            .expect("Libp2pPeer::run called twice");
        let ping_rx = self.ping_rx.lock().await.take();

        let (read_err_tx, mut read_err_rx) = mpsc::channel::<P2pError>(1);
        let mut tasks = JoinSet::new();

        {
            let me = Arc::clone(self);
            tasks.spawn(async move {
                me.read_loop(read_err_tx).await;
            });
        }
        {
            let me = Arc::clone(self);
            tasks.spawn(async move {
                me.ping_loop(pong_pending_rx, ping_rx).await;
            });
        }

        let _ = self.wstart_tx.send(()).await;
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

        loop {
            tokio::select! {
                Some(wres) = werr_rx.recv() => {
                    match wres {
                        Ok(()) => {
                            let _ = self.wstart_tx.send(()).await;
                        }
                        Err(err) => {
                            tracing::debug!(peer = %self, error = %err, "write error");
                            reason = DiscReason::NETWORK_ERROR;
                            break;
                        }
                    }
                }
                Some(err) = read_err_rx.recv() => {
                    match err {
                        P2pError::Disc(r) => {
                            tracing::debug!(peer = %self, reason = %r, "remote requested disconnect");
                            requested = true;
                            reason = r;
                        }
                        other => {
                            tracing::debug!(peer = %self, error = %other, "read error");
                            reason = DiscReason::NETWORK_ERROR;
                        }
                    }
                    break;
                }
                Some(err) = proto_err_rx.recv() => {
                    reason = disc_reason_for_error(&err);
                    tracing::debug!(peer = %self, error = %err, %reason, "protocol error");
                    break;
                }
                Some(r) = disc_rx.recv() => {
                    tracing::debug!(peer = %self, reason = %r, "locally requested disconnect");
                    reason = r;
                    break;
                }
            }
        }

        self.rw.close(reason).await;
        self.closed.cancel();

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
        let Some(ref rw) = self.rw.rw else {
            return;
        };
        let mut interval = if custom_ping_rx.is_none() {
            let mut iv = tokio::time::interval(PING_INTERVAL);
            iv.tick().await;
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
                    custom_ping_rx = None;
                }
                PingEvent::PingTick(true) => {
                    if let Err(err) = send_empty_list(&**rw, PING_MSG).await {
                        let _ = self.proto_err_tx.send(err).await;
                        return;
                    }
                }
                PingEvent::Pong => {
                    if let Err(err) = send_empty_list(&**rw, PONG_MSG).await {
                        let _ = self.proto_err_tx.send(err).await;
                        return;
                    }
                }
            }
        }
    }

    async fn read_loop(&self, errc: mpsc::Sender<P2pError>) {
        let Some(ref rw) = self.rw.rw else {
            let _ = errc
                .send(P2pError::Io(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "EOF",
                )))
                .await;
            return;
        };
        loop {
            let mut msg = match rw.read_msg().await {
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
            let _ = self.pong_pending_tx.try_send(());
            return Ok(());
        }
        if msg.code == DISC_MSG {
            let raw = msg.read_all();
            let reason = decode_disc_reason_lenient(&raw);
            return Err(P2pError::Disc(reason));
        }
        if msg.code < LIBP2P_BASE_PROTOCOL_LENGTH {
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

impl Peer for Libp2pPeer {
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

/// Keeps `HANDSHAKE_MSG` exported for protocol handshake callers.
pub const LIBP2P_HANDSHAKE_MSG: u64 = HANDSHAKE_MSG;
pub const LIBP2P_DISC_MSG: u64 = DISC_MSG;

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicU32, Ordering};

    use tokio::sync::oneshot;

    use super::*;
    use crate::libp2p::stream_rw::{StreamMeta, TokioCompatStream};
    use crate::message::send;

    const TEST_TIMEOUT: Duration = Duration::from_secs(5);

    /// Port of Go `peer_lifecycle_test.go` and `peer_pong_test.go`.
    #[tokio::test]
    async fn peer_run_joins_protocols_exposes_closed_and_coalesces_pongs() {
        // 1. Peer::run waits for protocol handler cleanup before returning, and ProtoRw exposes closed().
        {
            let (c1, c2) = tokio::io::duplex(4096);
            let rw1 = StreamRw::new(TokioCompatStream(c1), StreamMeta::default());
            let _rw2 = StreamRw::new(TokioCompatStream(c2), StreamMeta::default());

            let at_gate = Arc::new(tokio::sync::Notify::new());
            let gate = CancellationToken::new();
            let returned = Arc::new(AtomicU32::new(0));

            let at_c = Arc::clone(&at_gate);
            let gate_c = gate.clone();
            let ret_c = Arc::clone(&returned);

            let proto = Protocol {
                name: "zen".into(),
                version: 1,
                length: 1,
                run: Arc::new(move |_peer, rw| {
                    let at = Arc::clone(&at_c);
                    let g = gate_c.clone();
                    let r = Arc::clone(&ret_c);
                    Box::pin(async move {
                        let closed = rw.closed().expect("ProtoRw must expose closed token");
                        closed.cancelled().await;
                        at.notify_one();
                        g.cancelled().await;
                        r.store(1, Ordering::Release);
                        Ok(())
                    })
                }),
            };

            let at_fut = at_gate.notified();
            tokio::pin!(at_fut);
            at_fut.as_mut().enable();

            let mut id = [0u8; 64];
            id[0] = 9;
            let peer = Libp2pPeer::from_stream(
                rw1,
                NodeId(id),
                vec![Cap::new("zen", 1)],
                "test".into(),
                &[proto],
                false,
                String::new(),
            );
            let (_, never_rx) = mpsc::channel(1);
            peer.set_ping_rx(never_rx).await;

            let (done_tx, mut done_rx) = oneshot::channel();
            let peer_c = Arc::clone(&peer);
            tokio::spawn(async move {
                let _ = done_tx.send(peer_c.run().await);
            });

            peer.disconnect(DiscReason::QUITTING);
            tokio::time::timeout(TEST_TIMEOUT, at_fut).await.unwrap();
            tokio::time::sleep(Duration::from_millis(80)).await;
            assert!(
                done_rx.try_recv().is_err(),
                "peer.run returned before protocol handler exited"
            );

            gate.cancel();
            let reason = tokio::time::timeout(TEST_TIMEOUT, done_rx)
                .await
                .unwrap()
                .unwrap();
            assert_eq!(reason, DiscReason::QUITTING);
            assert_eq!(returned.load(Ordering::Acquire), 1);
        }

        // 2. Clean disconnect sends discMsg over `/znn/eth/1`; incoming pings produce pongMsg.
        {
            let (c1, c2) = tokio::io::duplex(4096);
            let rw1 = StreamRw::new(TokioCompatStream(c1), StreamMeta::default());
            let rw2 = StreamRw::new(TokioCompatStream(c2), StreamMeta::default());

            let mut id = [0u8; 64];
            id[0] = 3;
            let peer = Libp2pPeer::from_stream(
                rw1,
                NodeId(id),
                vec![],
                "test".into(),
                &[],
                false,
                String::new(),
            );
            let (_, never_rx) = mpsc::channel(1);
            peer.set_ping_rx(never_rx).await;

            let peer_c = Arc::clone(&peer);
            let h = tokio::spawn(async move { peer_c.run().await });

            // Send ping from remote end -> expect pong back.
            send_empty_list(&*rw2, PING_MSG).await.unwrap();
            let pong = tokio::time::timeout(TEST_TIMEOUT, rw2.read_msg())
                .await
                .unwrap()
                .unwrap();
            assert_eq!(pong.code, PONG_MSG);

            // Disconnect cleanly -> remote receives discMsg with QUITTING.
            peer.disconnect(DiscReason::QUITTING);
            let mut disc = tokio::time::timeout(TEST_TIMEOUT, rw2.read_msg())
                .await
                .unwrap()
                .unwrap();
            assert_eq!(disc.code, DISC_MSG);
            assert_eq!(
                crate::peer_error::decode_disc_reason(&disc.read_all()).unwrap(),
                DiscReason::QUITTING
            );
            assert_eq!(h.await.unwrap(), DiscReason::QUITTING);
        }

        // Keep `send` import exercised cleanly
        let (a, b) = tokio::io::duplex(256);
        let rwa = StreamRw::new(TokioCompatStream(a), StreamMeta::default());
        let rwb = StreamRw::new(TokioCompatStream(b), StreamMeta::default());
        let (w, r) = tokio::join!(send(&*rwa, 16, &"ok".to_string()), rwb.read_msg());
        w.unwrap();
        let mut m = r.unwrap();
        assert_eq!(m.decode::<String>().unwrap(), "ok");
    }

    struct DropFlagReader {
        rx: mpsc::Receiver<Vec<u8>>,
        buf: Vec<u8>,
        pos: usize,
        dropped: Arc<std::sync::atomic::AtomicBool>,
    }

    impl Drop for DropFlagReader {
        fn drop(&mut self) {
            self.dropped.store(true, Ordering::Release);
        }
    }

    impl futures::AsyncRead for DropFlagReader {
        fn poll_read(
            mut self: std::pin::Pin<&mut Self>,
            cx: &mut std::task::Context<'_>,
            out: &mut [u8],
        ) -> std::task::Poll<io::Result<usize>> {
            if self.pos < self.buf.len() {
                let n = (self.buf.len() - self.pos).min(out.len());
                out[..n].copy_from_slice(&self.buf[self.pos..self.pos + n]);
                self.pos += n;
                return std::task::Poll::Ready(Ok(n));
            }
            match self.rx.poll_recv(cx) {
                std::task::Poll::Pending => std::task::Poll::Pending,
                std::task::Poll::Ready(None) => std::task::Poll::Ready(Ok(0)),
                std::task::Poll::Ready(Some(chunk)) => {
                    self.buf = chunk;
                    self.pos = 0;
                    let n = self.buf.len().min(out.len());
                    out[..n].copy_from_slice(&self.buf[..n]);
                    self.pos = n;
                    std::task::Poll::Ready(Ok(n))
                }
            }
        }
    }

    struct StalledWriter {
        entered: Arc<tokio::sync::Notify>,
        dropped: Arc<std::sync::atomic::AtomicBool>,
        stall_write: bool,
        stall_close: bool,
    }

    impl Drop for StalledWriter {
        fn drop(&mut self) {
            self.dropped.store(true, Ordering::Release);
        }
    }

    impl futures::AsyncWrite for StalledWriter {
        fn poll_write(
            self: std::pin::Pin<&mut Self>,
            _cx: &mut std::task::Context<'_>,
            buf: &[u8],
        ) -> std::task::Poll<io::Result<usize>> {
            self.entered.notify_waiters();
            if self.stall_write {
                std::task::Poll::Pending
            } else {
                std::task::Poll::Ready(Ok(buf.len()))
            }
        }

        fn poll_flush(
            self: std::pin::Pin<&mut Self>,
            _cx: &mut std::task::Context<'_>,
        ) -> std::task::Poll<io::Result<()>> {
            std::task::Poll::Ready(Ok(()))
        }

        fn poll_close(
            self: std::pin::Pin<&mut Self>,
            _cx: &mut std::task::Context<'_>,
        ) -> std::task::Poll<io::Result<()>> {
            if self.stall_close {
                std::task::Poll::Pending
            } else {
                std::task::Poll::Ready(Ok(()))
            }
        }
    }

    /// Ports Go `TestDisconnectWriteHonoursDiscWriteTimeout`,
    /// `TestDisconnectDeadlineCutsShortStalledWrite` (including stalled `poll_close`),
    /// and verifies unclean `NETWORK_ERROR` reset drops both underlying stream halves.
    #[tokio::test]
    async fn disconnect_write_honours_disc_write_timeout_and_drops_stream() {
        // 1. Clean disconnect against stalled poll_write + stalled poll_close finishes in ~DISC_WRITE_TIMEOUT.
        {
            let (_tx, rx) = mpsc::channel(4);
            let r_dropped = Arc::new(std::sync::atomic::AtomicBool::new(false));
            let w_dropped = Arc::new(std::sync::atomic::AtomicBool::new(false));
            let entered = Arc::new(tokio::sync::Notify::new());
            let rw = StreamRw::from_parts(
                Box::new(DropFlagReader {
                    rx,
                    buf: Vec::new(),
                    pos: 0,
                    dropped: Arc::clone(&r_dropped),
                }),
                Box::new(StalledWriter {
                    entered: Arc::clone(&entered),
                    dropped: Arc::clone(&w_dropped),
                    stall_write: true,
                    stall_close: true,
                }),
                StreamMeta::default(),
            );
            let peer = Libp2pPeer::from_stream(
                rw,
                NodeId([11u8; 64]),
                vec![],
                "stalled".into(),
                &[],
                false,
                String::new(),
            );
            let (_, never_rx) = mpsc::channel(1);
            peer.set_ping_rx(never_rx).await;

            let entered_fut = entered.notified();
            tokio::pin!(entered_fut);
            entered_fut.as_mut().enable();

            let peer_c = Arc::clone(&peer);
            let h = tokio::spawn(async move { peer_c.run().await });

            let start = Instant::now();
            peer.disconnect(DiscReason::QUITTING);
            tokio::time::timeout(TEST_TIMEOUT, entered_fut)
                .await
                .expect("disc write never entered");

            let limit = DISC_WRITE_TIMEOUT + Duration::from_secs(1);
            let reason = tokio::time::timeout(limit, h)
                .await
                .expect("clean disconnect hung past DISC_WRITE_TIMEOUT")
                .unwrap();
            assert_eq!(reason, DiscReason::QUITTING);
            assert!(
                start.elapsed() < limit,
                "elapsed {:?} >= limit {:?}",
                start.elapsed(),
                limit
            );
            assert!(r_dropped.load(Ordering::Acquire), "reader not dropped");
            assert!(w_dropped.load(Ordering::Acquire), "writer not dropped");
        }

        // 2. Stalled pong holding wmu (20s timeout) + stalled poll_close is cut short to ~DISC_WRITE_TIMEOUT.
        {
            let (tx, rx) = mpsc::channel(4);
            let r_dropped = Arc::new(std::sync::atomic::AtomicBool::new(false));
            let w_dropped = Arc::new(std::sync::atomic::AtomicBool::new(false));
            let entered = Arc::new(tokio::sync::Notify::new());
            let rw = StreamRw::from_parts(
                Box::new(DropFlagReader {
                    rx,
                    buf: Vec::new(),
                    pos: 0,
                    dropped: Arc::clone(&r_dropped),
                }),
                Box::new(StalledWriter {
                    entered: Arc::clone(&entered),
                    dropped: Arc::clone(&w_dropped),
                    stall_write: true,
                    stall_close: true,
                }),
                StreamMeta::default(),
            );
            let peer = Libp2pPeer::from_stream(
                rw,
                NodeId([12u8; 64]),
                vec![],
                "stalled-pong".into(),
                &[],
                false,
                String::new(),
            );
            let (_, never_rx) = mpsc::channel(1);
            peer.set_ping_rx(never_rx).await;

            let entered_fut = entered.notified();
            tokio::pin!(entered_fut);
            entered_fut.as_mut().enable();

            let peer_c = Arc::clone(&peer);
            let h = tokio::spawn(async move { peer_c.run().await });

            // Deliver a framed pingMsg `[be_u32(2) || be_u32(1) || 0xc0]` so pong stalls on wmu.
            let mut frame = Vec::with_capacity(9);
            frame.extend_from_slice(&(PING_MSG as u32).to_be_bytes());
            frame.extend_from_slice(&1u32.to_be_bytes());
            frame.push(0xc0);
            tx.send(frame).await.unwrap();
            tokio::time::timeout(TEST_TIMEOUT, entered_fut)
                .await
                .expect("pong write never entered");

            let start = Instant::now();
            peer.disconnect(DiscReason::QUITTING);
            let limit = DISC_WRITE_TIMEOUT + Duration::from_secs(1);
            let reason = tokio::time::timeout(limit, h)
                .await
                .expect("stalled pong + disc hung past DISC_WRITE_TIMEOUT")
                .unwrap();
            assert_eq!(reason, DiscReason::QUITTING);
            assert!(start.elapsed() < limit);
            assert!(r_dropped.load(Ordering::Acquire));
            assert!(w_dropped.load(Ordering::Acquire));
        }

        // 3. Unclean NETWORK_ERROR immediately resets & drops both halves even while Arc<Libp2pPeer> lives.
        {
            let (_tx, rx) = mpsc::channel(4);
            let r_dropped = Arc::new(std::sync::atomic::AtomicBool::new(false));
            let w_dropped = Arc::new(std::sync::atomic::AtomicBool::new(false));
            let entered = Arc::new(tokio::sync::Notify::new());
            let rw = StreamRw::from_parts(
                Box::new(DropFlagReader {
                    rx,
                    buf: Vec::new(),
                    pos: 0,
                    dropped: Arc::clone(&r_dropped),
                }),
                Box::new(StalledWriter {
                    entered,
                    dropped: Arc::clone(&w_dropped),
                    stall_write: true,
                    stall_close: true,
                }),
                StreamMeta::default(),
            );
            let peer = Libp2pPeer::from_stream(
                rw,
                NodeId([13u8; 64]),
                vec![],
                "unclean".into(),
                &[],
                false,
                String::new(),
            );
            let (_, never_rx) = mpsc::channel(1);
            peer.set_ping_rx(never_rx).await;

            let peer_c = Arc::clone(&peer);
            let h = tokio::spawn(async move { peer_c.run().await });

            peer.disconnect(DiscReason::NETWORK_ERROR);
            let reason = tokio::time::timeout(Duration::from_secs(1), h)
                .await
                .expect("unclean reset hung")
                .unwrap();
            assert_eq!(reason, DiscReason::NETWORK_ERROR);
            // `peer` Arc is still alive here; underlying reader & writer MUST already be dropped!
            assert!(r_dropped.load(Ordering::Acquire));
            assert!(w_dropped.load(Ordering::Acquire));
        }
    }
}
