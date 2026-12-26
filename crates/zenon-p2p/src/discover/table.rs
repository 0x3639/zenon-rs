//! Kademlia routing table and protocol of UDP v4 discovery (go-zenon-v1
//! `internal/p2p/legacy/discv4.go`).
//!
//! A bond is a PONG received from one exact endpoint, IP and UDP port, within the last
//! 24 hours. Only that endpoint is asked for neighbors, answered, or stored as the peer's
//! address. A third party that names another endpoint for a known identity, or a PING that
//! arrives from one, can only cause a probe: the bond moves once the new endpoint answers.
//!
//! What a full bucket does is described in [`super::bucket`].
//!
//! Locking discipline (`OWNERSHIP.tsv` row 34):
//! - The identity store may be read under `buckets` (`buckets` before `NodeDb`); the store never
//!   calls back.
//! - `throttle`, the cache of `networks` and the task group's lock are leaves.
//! - None of these synchronous mutexes is held across `.await`.

use std::collections::HashSet;
use std::future::Future;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use k256::ecdsa::SigningKey;
use tokio::sync::{Mutex as AsyncMutex, Notify, Semaphore};
use tokio::task::JoinHandle;
use tokio::time::{interval_at, Instant};
use zenon_common::cancel::CancellationToken;
use zenon_common::crypto::keccak256;
use zenon_common::logs::targets;
use zenon_common::rand::WyRand;
use zenon_common::sync::Mutex;
use zenon_common::zwarn;

use super::bucket::{Bucket, BUCKET_SIZE};
use super::clock::{Clock, SystemClock};
use super::database::{NodeDb, NodeDbLimits, NODE_DB_NODE_EXPIRATION};
use super::networks::AttachedNetworks;
use super::node::{distcmp, logdist, privkey_id, Node, NodeId};
use super::throttle::Throttle;
use super::udp::{
    decode_packet, expiration, expired, make_endpoint, node_to_rpc, relayed_node, DiscoverError,
    Findnode, Neighbors, Packet, Ping, Pong, RpcEndpoint, RpcNode, UdpConn, UdpTransport,
    FINDNODE_PACKET, MAX_NEIGHBORS, MAX_PACKET_SIZE, NEIGHBORS_PACKET, PING_PACKET, PONG_PACKET,
    RESP_TIMEOUT, VERSION,
};
use crate::legacy::nat::{self, Nat};
use crate::peer_error::P2pError;

/// A lookup asks this many peers per round, one after the other.
pub const ALPHA: usize = 3;
const LOOKUP_ROUNDS: usize = 3;
pub const HASH_BITS: usize = 32 * 8;
pub const N_BUCKETS: usize = HASH_BITS + 1;

/// How long a PONG vouches for its endpoint.
pub(crate) const BOND_EXPIRATION: Duration = NODE_DB_NODE_EXPIRATION;
/// Bounds the bonds this node starts itself.
pub const MAX_BONDING_PING_PONGS: usize = 16;
/// Bounds the probes that other peers' packets start.
pub const MAX_INBOUND_BONDS: usize = 64;
/// Bounds the last entries of full buckets being pinged at a time.
pub const MAX_TAIL_PROBES: usize = 16;
/// How long FINDNODE waits before it is repeated to a peer that just bonded: the peer's own
/// PING may still be on its way, and until our PONG arrives it does not answer.
const FINDNODE_RETRY: Duration = Duration::from_millis(40);

/// How many peers of an earlier run enter the table at the start.
const MAX_STORED_PEERS: usize = 32;
/// How often stale identities are expired.
const EXPIRE_INTERVAL: Duration = Duration::from_secs(60 * 60);
/// How often changes to the identity store are persisted.
const FLUSH_INTERVAL: Duration = Duration::from_secs(5);

/// Lightweight async wait-group tracker for spawned discovery tasks.
#[derive(Default)]
pub(crate) struct TaskCounter {
    count: AtomicUsize,
    zero: Notify,
}

impl TaskCounter {
    pub(crate) fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    pub(crate) fn guard(self: &Arc<Self>) -> TaskGuard {
        self.count.fetch_add(1, Ordering::AcqRel);
        TaskGuard(Arc::clone(self))
    }

    pub(crate) async fn wait(&self) {
        loop {
            let notified = self.zero.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            if self.count.load(Ordering::Acquire) == 0 {
                return;
            }
            notified.await;
        }
    }
}

pub(crate) struct TaskGuard(Arc<TaskCounter>);

impl Drop for TaskGuard {
    fn drop(&mut self) {
        if self.0.count.fetch_sub(1, Ordering::AcqRel) == 1 {
            self.0.zero.notify_waiters();
        }
    }
}

/// The background tasks of one table. Nothing starts once it is closed, so [`wait`](Self::wait)
/// after [`close`](Self::close) covers every task.
struct TaskGroup {
    closing: CancellationToken,
    closed: Mutex<bool>,
    running: Arc<TaskCounter>,
}

impl TaskGroup {
    fn new() -> Self {
        Self {
            closing: CancellationToken::new(),
            closed: Mutex::new(false),
            running: TaskCounter::new(),
        }
    }

    /// Starts `task` unless the group is closed. Never blocks.
    fn spawn(&self, task: impl Future<Output = ()> + Send + 'static) -> bool {
        let closed = self.closed.lock();
        if *closed {
            return false;
        }
        let guard = self.running.guard();
        tokio::spawn(async move {
            let _guard = guard;
            task.await;
        });
        true
    }

    fn is_closed(&self) -> bool {
        *self.closed.lock()
    }

    fn close(&self) {
        *self.closed.lock() = true;
        self.closing.cancel();
    }

    async fn wait(&self) {
        self.running.wait().await;
    }
}

/// What a [`Table`] runs on.
pub(crate) struct Config {
    pub(crate) priv_key: SigningKey,
    pub(crate) conn: Arc<dyn UdpConn>,
    pub(crate) natm: Option<Arc<dyn Nat>>,
    pub(crate) node_db_path: String,
    pub(crate) node_db_limits: NodeDbLimits,
    /// The configured seeds.
    pub(crate) seeds: Vec<Node>,
    pub(crate) networks: AttachedNetworks,
    pub(crate) clock: Arc<dyn Clock>,
}

impl Config {
    pub(crate) fn new(
        priv_key: SigningKey,
        conn: Arc<dyn UdpConn>,
        natm: Option<Arc<dyn Nat>>,
        node_db_path: &str,
    ) -> Self {
        Self {
            priv_key,
            conn,
            natm,
            node_db_path: node_db_path.to_owned(),
            node_db_limits: NodeDbLimits::default(),
            seeds: Vec::new(),
            networks: AttachedNetworks::of_host(),
            clock: Arc::new(SystemClock),
        }
    }
}

/// The records of the NEIGHBORS datagrams that answered one FINDNODE.
#[derive(Default)]
struct Reply {
    /// `None` until the first datagram arrived.
    nodes: Mutex<Option<Vec<Node>>>,
    arrived: Notify,
}

/// UDP v4 discovery: routing table, bonds and packet handlers (`OWNERSHIP.tsv` rows 34 and 35).
pub struct Table {
    buckets: Mutex<Vec<Bucket>>,
    /// The configured seeds, where a lookup starts when the table is empty.
    seeds: Vec<Node>,
    networks: AttachedNetworks,
    throttle: Mutex<Throttle>,
    bond_slots: Semaphore,
    inbound_slots: Arc<Semaphore>,
    tail_probe_slots: Arc<Semaphore>,
    db: Arc<NodeDb>,
    clock: Arc<dyn Clock>,
    udp: UdpTransport,
    self_node: Node,
    /// Our endpoint as PINGs name it.
    endpoint: RpcEndpoint,
    tasks: TaskGroup,
    nat_task: AsyncMutex<Option<JoinHandle<()>>>,
}

impl Table {
    /// Opens the identity store and starts reading packets.
    pub(crate) async fn start(mut cfg: Config) -> Result<Arc<Self>, P2pError> {
        let self_id = privkey_id(&cfg.priv_key);
        cfg.seeds.retain(|n| n.id != self_id);
        // The store is trimmed while it loads, so it has to know the seeds by then.
        let protected: Vec<NodeId> = cfg.seeds.iter().map(|n| n.id).collect();
        let open = |path: &str| {
            let clock = Arc::clone(&cfg.clock);
            NodeDb::open(path, clock, cfg.node_db_limits, &protected)
        };
        let db = open(&cfg.node_db_path).unwrap_or_else(|err| {
            zwarn!(target: targets::P2P, reason = %err, "Failed to open node database; falling back to memory");
            open("").expect("in-memory nodeDB must open")
        });
        for n in &cfg.seeds {
            // A seed is no proof of its endpoint: it never replaces a bond, nor counts as one.
            let _ = db.update_node_if_unbonded(n, BOND_EXPIRATION);
        }

        let mut addr = cfg.conn.local_addr()?;
        let tasks = TaskGroup::new();
        let mut nat_task = None;
        if let Some(natm) = &cfg.natm {
            if !addr.ip().is_loopback() {
                let (natm, closing, port) = (Arc::clone(natm), tasks.closing.clone(), addr.port());
                nat_task = Some(tokio::spawn(async move {
                    nat::map(natm, closing, "udp", port, port, "ethereum discovery").await;
                }));
            }
            if let Ok(external) = natm.external_ip().await {
                addr.set_ip(external);
            }
        }

        let self_ip = match addr.ip() {
            ip if ip.is_unspecified() => IpAddr::V4(Ipv4Addr::LOCALHOST),
            ip => ip,
        };
        let table = Arc::new(Self {
            buckets: Mutex::new((0..N_BUCKETS).map(|_| Bucket::default()).collect()),
            seeds: cfg.seeds,
            networks: cfg.networks,
            throttle: Mutex::new(Throttle::default()),
            bond_slots: Semaphore::new(MAX_BONDING_PING_PONGS),
            inbound_slots: Arc::new(Semaphore::new(MAX_INBOUND_BONDS)),
            tail_probe_slots: Arc::new(Semaphore::new(MAX_TAIL_PROBES)),
            db: Arc::new(db),
            clock: cfg.clock,
            udp: UdpTransport::new(cfg.conn, cfg.priv_key),
            self_node: Node::new(self_id, self_ip, addr.port(), addr.port()),
            endpoint: make_endpoint(addr, addr.port()),
            tasks,
            nat_task: AsyncMutex::new(nat_task),
        });
        table.tasks.spawn(Arc::clone(&table).read_loop());
        table.tasks.spawn(Arc::clone(&table).store_loop());
        Ok(table)
    }

    /// Returns this node's record. On a wildcard socket its IP is the loopback address.
    pub fn self_node(&self) -> &Node {
        &self.self_node
    }

    /// Closes the socket, ends every task and removes the NAT mapping, then closes the identity
    /// store (`Table.Close`).
    pub async fn close(&self) {
        self.tasks.close();
        self.bond_slots.close();
        self.udp.close();
        if let Some(nat_task) = self.nat_task.lock().await.take() {
            let _ = nat_task.await;
        }
        self.tasks.wait().await;
        self.db.close();
    }

    async fn read_loop(self: Arc<Self>) {
        // One byte more than a valid packet, so an oversized datagram is seen as such.
        let mut buf = [0u8; MAX_PACKET_SIZE + 1];
        loop {
            match self.udp.recv_from(&mut buf).await {
                Ok((n, from)) => self.handle_packet(from, &buf[..n]).await,
                Err(_) if self.tasks.is_closed() => return,
                // Receive errors report on single datagrams; only close() ends the loop.
                Err(_) => tokio::task::yield_now().await,
            }
        }
    }

    /// Expires stale identities and persists changes to the identity store.
    async fn store_loop(self: Arc<Self>) {
        let start = Instant::now();
        let mut expire = interval_at(start + EXPIRE_INTERVAL, EXPIRE_INTERVAL);
        let mut flush = interval_at(start + FLUSH_INTERVAL, FLUSH_INTERVAL);
        loop {
            tokio::select! {
                _ = self.tasks.closing.cancelled() => return,
                _ = expire.tick() => {
                    self.expire_nodes();
                }
                _ = flush.tick() => {
                    let db = Arc::clone(&self.db);
                    let _ = tokio::task::spawn_blocking(move || db.flush()).await;
                }
            }
        }
    }

    fn expire_nodes(&self) -> usize {
        let seeds = self.seeds.iter().map(|n| n.id).collect();
        self.db.expire_nodes(NODE_DB_NODE_EXPIRATION, &seeds)
    }

    pub(crate) async fn handle_packet(self: &Arc<Self>, from: SocketAddr, datagram: &[u8]) {
        let Ok((pkt, from_id, mac)) = decode_packet(datagram) else {
            return;
        };
        if from_id == self.self_node.id {
            return;
        }
        let live = |ts| !expired(ts, self.clock.wall());
        match pkt {
            Packet::Ping(req) if req.version >= VERSION && live(req.expiration) => {
                self.handle_ping(&req, from, from_id, mac).await;
            }
            Packet::Findnode(req) if live(req.expiration) => {
                self.handle_findnode(&req, from, from_id).await;
            }
            Packet::Pong(Pong { expiration, .. }) if live(expiration) => {
                self.udp.dispatch_reply(from_id, from, PONG_PACKET, &pkt);
            }
            Packet::Neighbors(Neighbors { expiration, .. }) if live(expiration) => {
                self.udp
                    .dispatch_reply(from_id, from, NEIGHBORS_PACKET, &pkt);
            }
            _ => {}
        }
    }

    /// Answers a PING. Its effects are in place before the PONG leaves, so a sender that sees the
    /// PONG never finds them missing.
    async fn handle_ping(
        self: &Arc<Self>,
        req: &Ping,
        from: SocketAddr,
        from_id: NodeId,
        mac: [u8; 32],
    ) {
        let signed_tcp = match req.from.tcp {
            0 => from.port(),
            tcp => tcp,
        };
        let sender = Node::new(from_id, from.ip(), from.port(), signed_tcp);
        self.throttle
            .lock()
            .note_tcp_claim(&sender, self.clock.now());
        match self.db.bonded_node(from_id, BOND_EXPIRATION) {
            Some((stored, generation)) if stored == sender => {
                self.db.update_last_ping(from_id, self.clock.wall());
                self.db.confirm_peer_tcp(&stored, generation, signed_tcp);
                self.refresh_bonded(&stored, generation);
            }
            // Unknown, or its endpoint changed. The PING may be a replay from a spoofed source, so
            // the sender must answer there first.
            _ => {
                self.probe(sender, true);
            }
        }
        let pong = Pong {
            to: make_endpoint(from, req.from.tcp),
            reply_tok: mac.to_vec(),
            expiration: expiration(self.clock.wall()),
        };
        self.udp.reply(from, PONG_PACKET, &pong).await;
    }

    /// Answers a FINDNODE from an endpoint that holds a bond, within its budget.
    async fn handle_findnode(self: &Arc<Self>, req: &Findnode, from: SocketAddr, from_id: NodeId) {
        if !self
            .db
            .has_bond_with_endpoint(from_id, from.ip(), from.port(), BOND_EXPIRATION)
        {
            self.revalidate_findnode_sender(from_id, from);
            return;
        }
        if !self
            .throttle
            .lock()
            .admit_findnode(from_id, self.clock.now())
        {
            return;
        }
        let target = keccak256(&[&req.target.0]);
        let closest = self.closest(&target, BUCKET_SIZE);
        let nodes: Vec<RpcNode> = closest.iter().map(node_to_rpc).collect();
        let mut chunks: Vec<&[RpcNode]> = nodes.chunks(MAX_NEIGHBORS).collect();
        if chunks.is_empty() {
            // Lets the peer tell an empty table from a lost reply.
            chunks.push(&[]);
        }
        let expiration = expiration(self.clock.wall());
        for chunk in chunks {
            let nodes = chunk.to_vec();
            let reply = Neighbors { nodes, expiration };
            self.udp.reply(from, NEIGHBORS_PACKET, &reply).await;
        }
    }

    /// Probes the unbonded sender of a FINDNODE if its identity holds a bond on the same IP: most
    /// likely a peer whose NAT changed its port. It has no reason to PING first, so silence would
    /// cost it every query until it drops us. Anyone else gets nothing.
    fn revalidate_findnode_sender(self: &Arc<Self>, id: NodeId, from: SocketAddr) {
        let (ip, port) = (from.ip(), from.port());
        if port == 0 || !self.db.has_bond_with_ip(id, ip, BOND_EXPIRATION) {
            return;
        }
        // FINDNODE carries no TCP port.
        let stored = self.db.node(id).filter(|n| n.ip == ip);
        let tcp = stored.map_or(0, |n| n.tcp);
        self.probe(Node::new(id, ip, port, tcp), false);
    }

    /// Starts a PING to `target`, an endpoint claimed for its identity but not verified; its bond
    /// moves there only if it answers. `tcp_confirmed` tells that the identity signed
    /// `target.tcp` itself. One probe per identity may be waiting for its PONG, and
    /// [`MAX_INBOUND_BONDS`] in all; others are dropped. Reports whether a probe started.
    ///
    /// The read loop must stay free to receive the PONG, so probes run as tasks.
    fn probe(self: &Arc<Self>, target: Node, tcp_confirmed: bool) -> bool {
        if self.tasks.is_closed()
            || !self
                .throttle
                .lock()
                .admit_probe(target.id, self.clock.now())
        {
            return false;
        }
        let Ok(slot) = Arc::clone(&self.inbound_slots).try_acquire_owned() else {
            return false;
        };
        let this = Arc::clone(self);
        self.tasks.spawn(async move {
            let _slot = slot;
            let _ = this.ping(&target, tcp_confirmed).await;
        })
    }

    /// Pings `n` and bonds with it if it answers. Returns the stored record and its bond
    /// generation. A bond the store cannot record fails the ping, and `n` is not added.
    pub(crate) async fn ping(
        self: &Arc<Self>,
        n: &Node,
        tcp_confirmed: bool,
    ) -> Result<(Node, u64), DiscoverError> {
        let (ip, sent) = self.ping_pong(n).await?;
        let (stored, generation) = self.commit_bond(n, ip, tcp_confirmed, sent)?;
        self.settle_bond(&stored, generation);
        Ok((stored, generation))
    }

    /// Records the bond a PONG from `ip` earned.
    fn commit_bond(
        &self,
        n: &Node,
        ip: IpAddr,
        tcp_confirmed: bool,
        sent: SystemTime,
    ) -> Result<(Node, u64), DiscoverError> {
        let endpoint = Node::new(n.id, ip, n.udp, n.tcp);
        let bond = self
            .db
            .commit_bond(&endpoint, tcp_confirmed, Some(sent), self.clock.wall())?;
        // Only now that the bond is visible may another PING from the peer start a probe.
        self.throttle.lock().clear_ping(n.id);
        Ok(bond)
    }

    /// Puts a bond just recorded into the table, unless a newer one replaced it meanwhile. If the
    /// store evicted it already, the endpoint still belongs in the table; storing it again would
    /// evict the newer bond that took its place.
    fn settle_bond(self: &Arc<Self>, stored: &Node, generation: u64) {
        if !self.refresh_bonded(stored, generation) {
            self.upsert(stored, || {
                self.db.bonded_node(stored.id, BOND_EXPIRATION).is_none()
            });
        }
        self.apply_tcp_claim(stored, generation);
    }

    /// Applies the TCP port the peer signed from its bonded endpoint while the bond was being
    /// recorded: the same port is confirmed, another one is probed, as for any bonded sender.
    fn apply_tcp_claim(self: &Arc<Self>, stored: &Node, generation: u64) {
        let claim = self.throttle.lock().claimed_tcp(stored, self.clock.now());
        match claim {
            Some(tcp) if tcp == stored.tcp => self.db.confirm_peer_tcp(stored, generation, tcp),
            Some(tcp) => {
                self.probe(Node::new(stored.id, stored.ip, stored.udp, tcp), true);
            }
            None => {}
        }
    }

    /// Sends a PING to `n` and waits for the PONG that echoes its MAC from exactly `n`'s IP and
    /// UDP port. Returns the PONG's source IP and when the PING was sent.
    ///
    /// The port is required because a bond vouches for the whole endpoint; a peer behind a NAT
    /// that rewrites the source port of its replies cannot bond at the port it advertised.
    /// [`DiscoverError::PongTimeout`] means the PING went out and nothing came back.
    async fn ping_pong(&self, n: &Node) -> Result<(IpAddr, SystemTime), DiscoverError> {
        if n.id == self.self_node.id || n.udp == 0 {
            return Err(DiscoverError::InvalidPingTarget);
        }
        let req = Ping {
            version: VERSION,
            from: self.endpoint.clone(),
            to: make_endpoint(n.udp_addr(), n.tcp),
            expiration: expiration(self.clock.wall()),
        };
        let (packet, mac) = self.udp.seal(PING_PACKET, &req)?;
        let to = n.udp_addr();
        let mut pending = self
            .udp
            .register_pending(n.id, PONG_PACKET, move |source, pkt| {
                matches!(pkt, Packet::Pong(pong) if pong.reply_tok == mac)
                    && source.port() == to.port()
                    && (source.ip() == to.ip() || to.ip().is_unspecified())
            });
        self.udp.send(to, &packet).await?;
        let sent = self.clock.wall();
        if self.db.node(n.id).is_none() || !self.db.update_last_ping(n.id, sent) {
            self.throttle.lock().note_ping(n.id, self.clock.now());
        }
        match pending.wait(RESP_TIMEOUT).await {
            Ok(source) => Ok((source.ip(), sent)),
            Err(DiscoverError::Timeout) => Err(DiscoverError::PongTimeout),
            Err(err) => Err(err),
        }
    }

    /// Returns the bonded endpoint to use for `n`'s identity, its bond generation, and whether it
    /// just answered a PING.
    ///
    /// Only a bond with exactly `n`'s UDP endpoint is reused; any other endpoint has to answer
    /// first. A cached bond allows talking to the peer but does not show that it is alive now, so
    /// it never moves an entry to the front of its bucket.
    pub(crate) async fn bond(
        self: &Arc<Self>,
        n: &Node,
    ) -> Result<(Node, u64, bool), DiscoverError> {
        if n.id == self.self_node.id {
            return Err(DiscoverError::InvalidBondTarget);
        }
        if let Some((stored, generation)) = self.db.bonded_node(n.id, BOND_EXPIRATION) {
            if stored.udp_addr() == n.udp_addr() {
                self.append_candidate(&stored, false);
                return Ok((stored, generation, false));
            }
        }
        let slot = self.bond_slots.acquire().await;
        let _slot = slot.map_err(|_| DiscoverError::Closed)?;
        let (stored, generation) = self.ping(n, false).await?;
        Ok((stored, generation, true))
    }

    /// Asks `n` for the nodes it knows closest to `target`, bonding with it first if needed.
    ///
    /// Collection ends once a full bucket of records arrived, accepted or not, at an empty
    /// datagram, or after [`RESP_TIMEOUT`]. Small networks never fill a bucket, so any valid reply
    /// is a success; only silence counts as a failure of the bond the request went to.
    pub(crate) async fn find_node(
        self: &Arc<Self>,
        n: &Node,
        target: NodeId,
    ) -> Result<Vec<Node>, DiscoverError> {
        // The bonded endpoint, not `n`: a relayed record must not direct the request, or the
        // failure of an unanswered one, to a port of its choosing.
        let (peer, generation, fresh) = self.bond(n).await?;
        let to = peer.udp_addr();
        let self_id = self.self_node.id;
        // Read here, not by the matcher: that one runs under a lock, on the read loop.
        let attached = self.networks.get(self.clock.now());
        let reply = Arc::new(Reply::default());
        let collect = Arc::clone(&reply);
        let mut received = 0;
        let mut pending =
            self.udp
                .register_pending(peer.id, NEIGHBORS_PACKET, move |source, pkt| {
                    let Packet::Neighbors(neighbors) = pkt else {
                        return false;
                    };
                    // Requests are keyed by identity only, so a signed reply from any endpoint but
                    // the queried one must not touch them.
                    if source != to {
                        return false;
                    }
                    let mut nodes = collect.nodes.lock();
                    let nodes = nodes.get_or_insert_default();
                    for record in &neighbors.nodes {
                        // What this peer may not name is dropped here, before it can be matched
                        // with a node we know.
                        let Some(node) = relayed_node(to.ip(), record, &attached) else {
                            continue;
                        };
                        if node.id != self_id && nodes.iter().all(|n| n.id != node.id) {
                            nodes.push(node);
                        }
                    }
                    collect.arrived.notify_one();
                    // A full bucket is split into datagrams that may arrive in any order, so count
                    // every record sent, accepted or not. An empty datagram says "that is all".
                    received += neighbors.nodes.len();
                    received >= BUCKET_SIZE || neighbors.nodes.is_empty()
                });

        let req = Findnode {
            target,
            expiration: expiration(self.clock.wall()),
        };
        let (packet, _) = self.udp.seal(FINDNODE_PACKET, &req)?;
        if let Err(err) = self.udp.send(to, &packet).await {
            self.db.record_find_fail(&peer, generation);
            return Err(err);
        }
        if fresh {
            let silent = tokio::select! {
                () = reply.arrived.notified() => false,
                outcome = pending.wait(FINDNODE_RETRY) => outcome == Err(DiscoverError::Timeout),
            };
            if silent {
                let _ = self.udp.send(to, &packet).await;
            }
        }
        match pending.wait(RESP_TIMEOUT).await {
            Ok(_) | Err(DiscoverError::Timeout) => {}
            Err(err) => return Err(err),
        }
        let Some(mut nodes) = reply.nodes.lock().take() else {
            self.db.record_find_fail(&peer, generation);
            return Err(DiscoverError::Timeout);
        };

        self.refresh_bonded(&peer, generation);
        for node in &mut nodes {
            // For a node we hold a bond with, the record is only a rumour: use the endpoint that
            // answered us. Another UDP port on the same IP may mean that the peer moved.
            let Some((stored, _)) = self.db.bonded_node(node.id, BOND_EXPIRATION) else {
                self.append_candidate(node, true);
                continue;
            };
            if node.ip == stored.ip && node.udp != stored.udp {
                self.probe(node.clone(), false);
            }
            self.append_candidate(&stored, false);
            *node = stored;
        }
        Ok(nodes)
    }

    /// Records fresh evidence that `stored`, a bond read at `generation`, is alive. Changes
    /// nothing once the bond has moved on, so a late refresh never brings back an old endpoint.
    /// Reports whether the bond was still current.
    fn refresh_bonded(self: &Arc<Self>, stored: &Node, generation: u64) -> bool {
        self.upsert(stored, || {
            self.db
                .bond_current(stored.id, stored.ip, stored.udp, generation)
        })
    }

    fn bucket_of(&self, n: &Node) -> Option<usize> {
        Some(logdist(&self.self_node.sha, &n.sha)).filter(|&dist| dist > 0)
    }

    /// Moves `n`, an endpoint this node verified, to the front of its bucket, or queues it if the
    /// bucket is full of verified entries and has the last of them pinged. `valid` is checked
    /// under the lock; reports whether it held.
    ///
    /// Never waits for the network: the read loop, which calls this, has to receive the PONG.
    fn upsert(self: &Arc<Self>, n: &Node, valid: impl FnOnce() -> bool) -> bool {
        let Some(dist) = self.bucket_of(n) else {
            return false;
        };
        let bucket = &mut self.buckets.lock()[dist];
        if !valid() {
            return false;
        }
        if bucket.upsert(Arc::new(n.clone())) {
            self.start_tail_probe(dist, bucket, n.id);
        }
        true
    }

    /// Pings the last entry of a full bucket for `newcomer`. One probe runs per bucket and
    /// [`MAX_TAIL_PROBES`] in all; beyond that the newcomer just waits.
    fn start_tail_probe(self: &Arc<Self>, dist: usize, bucket: &mut Bucket, newcomer: NodeId) {
        if self.tasks.is_closed() {
            return;
        }
        let Some(tail) = bucket.probe_target().map(Arc::clone) else {
            return;
        };
        let Ok(slot) = Arc::clone(&self.tail_probe_slots).try_acquire_owned() else {
            return;
        };
        // Read together with the entry: a bond made from here on has a later generation.
        let since = self.db.bond_generation(tail.id);
        let this = Arc::clone(self);
        let started = self.tasks.spawn(async move {
            this.probe_tail(dist, &tail, since).await;
            drop(slot);
        });
        if started {
            bucket.probe_started(newcomer);
        }
    }

    /// Pings `tail` and applies the outcome to the bucket as it is then. Only an unanswered PING
    /// is evidence that a peer is gone; one that could not be sent, or was cut short by
    /// [`close`](Self::close), changes nothing.
    async fn probe_tail(self: &Arc<Self>, dist: usize, tail: &Arc<Node>, since: u64) {
        let outcome = self.ping_tail(tail, since).await;
        let bucket = &mut self.buckets.lock()[dist];
        match outcome {
            Ok(()) => bucket.move_to_front(tail.id),
            Err(DiscoverError::PongTimeout) => bucket.replace(tail, |n| self.is_bonded(n)),
            Err(_) => {}
        }
        bucket.probe_ended();
    }

    /// Pings the table entry `n` and, if it answers, records its bond again: the old one may have
    /// expired. `since` is the generation of its bond when the probe was started.
    ///
    /// The PONG is the older news, and records nothing, if the peer got a new bond after `since`
    /// or its entry was refreshed meanwhile. A bond the store cannot record is no failure: the
    /// peer is alive.
    async fn ping_tail(self: &Arc<Self>, n: &Arc<Node>, since: u64) -> Result<(), DiscoverError> {
        let (ip, sent) = self.ping_pong(n).await?;
        let current = |dist: usize| self.buckets.lock()[dist].holds(n);
        if !self.bucket_of(n).is_some_and(current) {
            return Ok(());
        }
        let endpoint = Node::new(n.id, ip, n.udp, n.tcp);
        let recorded = self
            .db
            .refresh_bond(&endpoint, since, sent, self.clock.wall());
        if let Ok(bond) = recorded {
            self.throttle.lock().clear_ping(n.id);
            if let Some((stored, generation)) = bond {
                self.apply_tcp_claim(&stored, generation);
            }
        }
        Ok(())
    }

    /// Appends `n` to its bucket while there is room, unless nothing can be sent to it. `rumour`
    /// tells that another peer relayed it; otherwise it is the record of a live bond.
    fn append_candidate(&self, n: &Node, rumour: bool) {
        if n.id.is_zero() || n.ip.is_unspecified() || n.udp == 0 {
            return;
        }
        if let Some(dist) = self.bucket_of(n) {
            self.buckets.lock()[dist].append(n, rumour);
        }
    }

    /// Whether exactly `n`'s UDP endpoint holds a bond.
    fn is_bonded(&self, n: &Node) -> bool {
        self.db
            .has_bond_with_endpoint(n.id, n.ip, n.udp, BOND_EXPIRATION)
    }

    /// Returns up to `max` nodes of the table, the closest to `target` first.
    fn closest(&self, target: &[u8; 32], max: usize) -> Vec<Node> {
        let mut nodes: Vec<Arc<Node>> = {
            let buckets = self.buckets.lock();
            buckets.iter().flat_map(Bucket::nodes).cloned().collect()
        };
        nodes.sort_by(|a, b| distcmp(target, &a.sha, &b.sha));
        nodes.iter().take(max).map(|n| (**n).clone()).collect()
    }

    /// Fills up to `max_count` distinct random nodes from the routing table (`Table.ReadRandomNodes`).
    pub fn read_random_nodes(&self, max_count: usize) -> Vec<Node> {
        if max_count == 0 {
            return Vec::new();
        }
        let mut buckets: Vec<Vec<Node>> = {
            let buckets = self.buckets.lock();
            buckets
                .iter()
                .map(|b| b.nodes().map(|n| (**n).clone()).collect::<Vec<_>>())
                .filter(|nodes| !nodes.is_empty())
                .collect()
        };
        if buckets.is_empty() {
            return Vec::new();
        }

        // Fisher-Yates shuffle of non-empty buckets.
        let mut rng = WyRand::from_entropy();
        for i in (1..buckets.len()).rev() {
            let j = rng.next_usize(i);
            buckets.swap(i, j);
        }

        let mut out = Vec::with_capacity(max_count);
        let mut j = 0usize;
        while out.len() < max_count && !buckets.is_empty() {
            let n = buckets[j].remove(0);
            out.push(n);
            if buckets[j].is_empty() {
                buckets.remove(j);
                if !buckets.is_empty() {
                    j %= buckets.len();
                }
            } else {
                j = (j + 1) % buckets.len();
            }
        }
        out
    }

    /// Fills the table at the start: with peers that answered in an earlier run, and with what a
    /// lookup finds that begins at the seeds.
    pub async fn bootstrap(self: &Arc<Self>) {
        for n in self.db.query_seeds(MAX_STORED_PEERS, BOND_EXPIRATION) {
            self.append_candidate(&n, !self.is_bonded(&n));
        }
        self.lookup(self.self_node.id, true).await;
    }

    /// Returns the nodes closest to `target_id` that [`LOOKUP_ROUNDS`] rounds of FINDNODE turn up,
    /// the start set included, whether or not they answered (`DiscoveryV4.Lookup`).
    ///
    /// The start set are the closest nodes of the table or, if it is empty, the configured seeds.
    /// With `from_seeds` it is both, seeds first.
    pub async fn lookup(self: &Arc<Self>, target_id: NodeId, from_seeds: bool) -> Vec<Node> {
        let target = keccak256(&[&target_id.0]);
        let known = self.closest(&target, BUCKET_SIZE);
        let mut candidates = Vec::new();
        if from_seeds || known.is_empty() {
            candidates.clone_from(&self.seeds);
        }
        candidates.extend(known);
        let mut asked = HashSet::new();
        for _ in 0..LOOKUP_ROUNDS {
            let new = candidates.iter().filter(|n| asked.insert(n.id));
            let batch: Vec<Node> = new.take(ALPHA).cloned().collect();
            if batch.is_empty() {
                break;
            }
            for n in &batch {
                if self.tasks.is_closed() {
                    break;
                }
                if let Ok(found) = self.find_node(n, target_id).await {
                    candidates.extend(found);
                }
            }
            candidates.sort_by(|a, b| distcmp(&target, &a.sha, &b.sha));
            candidates.dedup_by_key(|n| n.id);
            candidates.truncate(BUCKET_SIZE);
        }
        candidates
    }
}

#[cfg(test)]
mod tests;
