//! A scripted network for discovery tests: the table under test runs on a fake socket and a clock
//! that only the test moves, and its peers are keys that sign whatever the test needs.

use std::collections::{HashMap, HashSet};
use std::io;
use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use k256::ecdsa::SigningKey;
use tokio::sync::{mpsc, watch, Mutex as AsyncMutex};
use zenon_common::cancel::CancellationToken;
use zenon_common::encoding::hex::decode_hex;
use zenon_common::math::U256;
use zenon_common::sync::Mutex;

use super::clock::{Clock, TestClock};
use super::node::{must_hex_id, normalize_ip, privkey_id, Node, NodeId};
use super::udp::{
    decode_packet, encode_packet, expiration, make_endpoint, Packet, Pong, RpcNode, UdpConn,
    PING_PACKET, PONG_PACKET,
};
use crate::config::generate_key;
use crate::message::{BoxFuture, RlpEncode};

/// Bounds every wait for an event that must happen.
pub(crate) const PATIENCE: Duration = Duration::from_secs(5);

pub(crate) fn addr(s: &str) -> SocketAddr {
    let addr: SocketAddr = s.parse().unwrap();
    SocketAddr::new(normalize_ip(addr.ip()), addr.port())
}

pub(crate) fn random_id() -> NodeId {
    privkey_id(&generate_key())
}

/// A discovery identity at one UDP endpoint.
#[derive(Clone)]
pub(crate) struct Peer {
    pub(crate) key: SigningKey,
    pub(crate) addr: SocketAddr,
}

impl Peer {
    pub(crate) fn new(at: &str) -> Self {
        Self {
            key: generate_key(),
            addr: addr(at),
        }
    }

    /// The same identity at another endpoint.
    pub(crate) fn at(&self, at: &str) -> Self {
        Self {
            key: self.key.clone(),
            addr: addr(at),
        }
    }

    pub(crate) fn id(&self) -> NodeId {
        privkey_id(&self.key)
    }

    /// The peer's record with TCP port `tcp`.
    pub(crate) fn node(&self, tcp: u16) -> Node {
        Node::new(self.id(), self.addr.ip(), self.addr.port(), tcp)
    }
}

/// One datagram the table sent.
#[derive(Debug)]
pub(crate) struct Sent {
    pub(crate) to: SocketAddr,
    pub(crate) pkt: Packet,
    pub(crate) mac: [u8; 32],
}

/// Source and content, or a receive error.
type Incoming = io::Result<(SocketAddr, Vec<u8>)>;

/// The table's socket. Datagrams it sends are recorded, and PINGs to an answering peer come back
/// as PONGs.
pub(crate) struct FakeConn {
    local: SocketAddr,
    clock: Arc<TestClock>,
    closed: CancellationToken,
    inbox: mpsc::UnboundedSender<Incoming>,
    incoming: AsyncMutex<mpsc::UnboundedReceiver<Incoming>>,
    outbox: mpsc::UnboundedSender<Sent>,
    outgoing: AsyncMutex<mpsc::UnboundedReceiver<Sent>>,
    log: Mutex<Vec<(SocketAddr, u8)>>,
    answering: Mutex<HashMap<SocketAddr, SigningKey>>,
    held: watch::Sender<HashSet<SocketAddr>>,
    unreachable: Mutex<HashSet<SocketAddr>>,
}

impl FakeConn {
    pub(crate) fn new(local: SocketAddr, clock: Arc<TestClock>) -> Arc<Self> {
        let (inbox, incoming) = mpsc::unbounded_channel();
        let (outbox, outgoing) = mpsc::unbounded_channel();
        Arc::new(Self {
            local,
            clock,
            closed: CancellationToken::new(),
            inbox,
            incoming: AsyncMutex::new(incoming),
            outbox,
            outgoing: AsyncMutex::new(outgoing),
            log: Mutex::default(),
            answering: Mutex::default(),
            held: watch::Sender::default(),
            unreachable: Mutex::default(),
        })
    }

    /// Queues a datagram, or a receive error, for the read loop.
    pub(crate) fn push(&self, item: Incoming) {
        self.inbox.send(item).unwrap();
    }

    /// Makes `peer` answer every PING sent to its endpoint.
    pub(crate) fn answer(&self, peer: &Peer) {
        self.answering.lock().insert(peer.addr, peer.key.clone());
    }

    /// Makes the peer at `at` stop answering.
    pub(crate) fn silence(&self, at: SocketAddr) {
        self.answering.lock().remove(&at);
    }

    /// Keeps datagrams to `at` from finishing until [`release`](Self::release), so a request to
    /// it is under way for as long as the test needs.
    pub(crate) fn hold(&self, at: SocketAddr) {
        self.held.send_if_modified(|held| held.insert(at));
    }

    pub(crate) fn release(&self, at: SocketAddr) {
        self.held.send_if_modified(|held| held.remove(&at));
    }

    /// Makes sending to `at` fail on this host.
    pub(crate) fn fail_sends_to(&self, at: SocketAddr) {
        self.unreachable.lock().insert(at);
    }

    /// Returns the next datagram the table sent.
    pub(crate) async fn sent(&self) -> Sent {
        let next = async { self.outgoing.lock().await.recv().await.unwrap() };
        tokio::time::timeout(PATIENCE, next)
            .await
            .expect("no datagram sent")
    }

    /// Returns the datagrams sent and not yet looked at.
    pub(crate) fn drain(&self) -> Vec<Sent> {
        let mut outgoing = self.outgoing.try_lock().unwrap();
        std::iter::from_fn(|| outgoing.try_recv().ok()).collect()
    }

    /// The types of all packets sent to `to` so far.
    pub(crate) fn types_to(&self, to: SocketAddr) -> Vec<u8> {
        let log = self.log.lock();
        log.iter().filter(|s| s.0 == to).map(|s| s.1).collect()
    }

    /// Number of packets of one type sent so far.
    pub(crate) fn count(&self, ptype: u8) -> usize {
        self.log.lock().iter().filter(|s| s.1 == ptype).count()
    }
}

impl UdpConn for FakeConn {
    fn recv_from<'a>(
        &'a self,
        buf: &'a mut [u8],
    ) -> BoxFuture<'a, Result<(usize, SocketAddr), io::Error>> {
        Box::pin(async move {
            let mut incoming = self.incoming.lock().await;
            let item = tokio::select! {
                biased;
                _ = self.closed.cancelled() => return Err(io::ErrorKind::BrokenPipe.into()),
                item = incoming.recv() => item.unwrap(),
            };
            let (from, data) = item?;
            let n = data.len().min(buf.len());
            buf[..n].copy_from_slice(&data[..n]);
            Ok((n, from))
        })
    }

    fn send_to<'a>(
        &'a self,
        buf: &'a [u8],
        to: SocketAddr,
    ) -> BoxFuture<'a, Result<usize, io::Error>> {
        Box::pin(async move {
            if self.closed.is_cancelled() {
                return Err(io::ErrorKind::BrokenPipe.into());
            }
            let (pkt, _, mac) = decode_packet(buf).unwrap();
            let ptype = buf[super::udp::HEAD_SIZE];
            self.log.lock().push((to, ptype));
            let _ = self.outbox.send(Sent { to, pkt, mac });
            if self.unreachable.lock().contains(&to) {
                return Err(io::ErrorKind::HostUnreachable.into());
            }
            let mut held = self.held.subscribe();
            tokio::select! {
                _ = self.closed.cancelled() => return Err(io::ErrorKind::BrokenPipe.into()),
                _ = held.wait_for(|held| !held.contains(&to)) => {}
            }
            let key = self.answering.lock().get(&to).cloned();
            if let (PING_PACKET, Some(key)) = (ptype, key) {
                let pong = pong(self.local, mac, &self.clock);
                self.push(Ok((to, encode_packet(&key, PONG_PACKET, &pong).unwrap())));
            }
            Ok(buf.len())
        })
    }

    fn local_addr(&self) -> io::Result<SocketAddr> {
        Ok(self.local)
    }

    fn close(&self) {
        self.closed.cancel();
    }
}

/// The PONG that answers the PING with MAC `mac`.
pub(crate) fn pong(to: SocketAddr, mac: [u8; 32], clock: &TestClock) -> Pong {
    Pong {
        to: make_endpoint(to, 0),
        reply_tok: mac.to_vec(),
        expiration: expiration(clock.wall()),
    }
}

pub(crate) fn sign<T: RlpEncode>(peer: &Peer, ptype: u8, payload: &T) -> Vec<u8> {
    encode_packet(&peer.key, ptype, payload).unwrap()
}

pub(crate) fn ip(s: &str) -> IpAddr {
    s.parse().unwrap()
}

/// The wire form of an IP literal: 4 bytes for IPv4, 16 for IPv6 and IPv4-mapped IPv6.
pub(crate) fn ip_wire(s: &str) -> Vec<u8> {
    match ip(s) {
        IpAddr::V4(v4) => v4.octets().to_vec(),
        IpAddr::V6(v6) => v6.octets().to_vec(),
    }
}

/// A fresh identity's record as a NEIGHBORS datagram carries it.
pub(crate) fn record(ip: Vec<u8>, udp: u16) -> RpcNode {
    RpcNode {
        ip,
        udp,
        tcp: udp,
        id: random_id(),
    }
}

/// `n` records on distinct globally routable addresses, which every sender may relay.
pub(crate) fn public_records(n: usize) -> Vec<RpcNode> {
    (0..n)
        .map(|i| record(vec![8, 20, i as u8, 1], 30303))
        .collect()
}

/// An identity whose coordinates are not a point on the curve.
pub(crate) fn off_curve_id() -> NodeId {
    let mut id = [0; 64];
    (id[31], id[63]) = (1, 1);
    NodeId(id)
}

/// Points on the curve with one coordinate encoded as itself plus the field prime.
pub(crate) fn non_canonical_ids() -> [NodeId; 2] {
    let p_bytes =
        decode_hex("FFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFEFFFFFC2F").unwrap();
    let p = U256::from_be_slice(&p_bytes).unwrap();
    let mut ids = [
        must_hex_id(
            "0000000000000000000000000000000000000000000000000000000000000001\
             4218f20ae6c646b363db68605822fb14264ca8d2587fdd6fbc750d587e76a7ee",
        ),
        must_hex_id(
            "1fe1e5ef3fceb5c135ab7741333ce5a6e80d68167653f6b2b24bcbcfaaaff507\
             0000000000000000000000000000000000000000000000000000000000000001",
        ),
    ];
    for (i, id) in ids.iter_mut().enumerate() {
        let slice = &mut id.0[i * 32..(i + 1) * 32];
        let v = U256::from_be_slice(slice).unwrap().checked_add(p).unwrap();
        v.to_be_bytes_into(slice);
    }
    ids
}
