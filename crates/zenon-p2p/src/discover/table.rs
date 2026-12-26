//! Kademlia-style discovery routing table (`p2p/discover/table.go`).
//!
//! Locking discipline (`OWNERSHIP.tsv` row 34):
//! - `state` (`zenon_common::sync::Mutex<TableState>`) protects buckets, nursery, and hooks.
//! - `bond_state` (`zenon_common::sync::Mutex<BondState>`) protects the in-flight `bonding` map
//!   and the `inbound` permit set.
//! - NEVER hold `state` while acquiring `bond_state` or waiting on `bondslots` / network I/O.
//! - NEVER hold either of these synchronous mutexes across `.await`.

use std::collections::{HashMap, HashSet};
use std::net::SocketAddr;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Instant;

use tokio::sync::{Notify, Semaphore};
use zenon_common::cancel::CancellationToken;
use zenon_common::crypto::keccak256;
use zenon_common::logs::targets;
use zenon_common::rand::WyRand;
use zenon_common::sync::{Mutex, RwLock};
use zenon_common::zwarn;

use super::database::NodeDb;
use super::node::{distcmp, logdist, Node, NodeId};
use super::udp::{DiscoverError, VERSION};
use crate::message::BoxFuture;
use crate::peer_error::P2pError;

pub const ALPHA: usize = 3;
pub const BUCKET_SIZE: usize = 16;
pub const HASH_BITS: usize = 32 * 8;
pub const N_BUCKETS: usize = HASH_BITS + 1;

pub const MAX_BONDING_PING_PONGS: usize = 16;
/// Bounds bonding processes started for unsolicited inbound pings.
pub const MAX_INBOUND_BONDS: usize = 64;
pub const MAX_FINDNODE_FAILURES: usize = 5;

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

/// Transport abstraction implemented by UDP discovery (and test mocks).
pub(crate) trait Transport: Send + Sync {
    fn ping(&self, to_id: NodeId, to_addr: SocketAddr) -> BoxFuture<'_, Result<(), P2pError>>;
    fn waitping(&self, from_id: NodeId) -> BoxFuture<'_, Result<(), P2pError>>;
    fn findnode(
        &self,
        to_id: NodeId,
        to_addr: SocketAddr,
        target: NodeId,
    ) -> BoxFuture<'_, (Vec<Node>, Option<P2pError>)>;
    fn close(&self) -> BoxFuture<'_, ()>;
}

/// A single Kademlia k-bucket, ordered most-recently-active first (`entries[0]`).
#[derive(Default)]
pub(crate) struct Bucket {
    pub(crate) last_lookup: Option<Instant>,
    pub(crate) entries: Vec<Arc<Node>>,
    /// Set while `pingreplace` awaits the replacement ping of `entries[BUCKET_SIZE - 1]`.
    pub(crate) replacing: bool,
}

impl Bucket {
    pub(crate) fn bump(&mut self, n: Arc<Node>) -> bool {
        if let Some(idx) = self.entries.iter().position(|e| e.id == n.id) {
            self.entries.remove(idx);
            self.entries.insert(0, n);
            true
        } else {
            false
        }
    }
}

type NodeAddedHook = Arc<dyn Fn(&Node) + Send + Sync>;

pub(crate) struct TableState {
    pub(crate) buckets: Vec<Bucket>,
    pub(crate) nursery: Vec<Node>,
    pub(crate) node_added_hook: Option<NodeAddedHook>,
}

impl TableState {
    fn insert_front(&mut self, n: Arc<Node>, bucket_idx: usize) -> bool {
        let b = &mut self.buckets[bucket_idx];
        if b.entries.len() >= BUCKET_SIZE {
            return false;
        }
        b.entries.insert(0, Arc::clone(&n));
        if let Some(ref hook) = self.node_added_hook {
            hook(&n);
        }
        true
    }

    pub(crate) fn closest(&self, target: &[u8; 32], nresults: usize) -> NodesByDistance {
        let mut close = NodesByDistance::new(*target);
        for b in &self.buckets {
            for n in &b.entries {
                close.push((**n).clone(), nresults);
            }
        }
        close
    }

    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.buckets.iter().map(|b| b.entries.len()).sum()
    }
}

pub(crate) struct BondProc {
    result: Mutex<Option<(Option<Node>, Option<String>)>>,
    done: Notify,
    is_done: std::sync::atomic::AtomicBool,
}

impl BondProc {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            result: Mutex::new(None),
            done: Notify::new(),
            is_done: std::sync::atomic::AtomicBool::new(false),
        })
    }

    fn finish(&self, node: Option<Node>, err: Option<P2pError>) {
        *self.result.lock() = Some((node, err.map(|e| e.to_string())));
        self.is_done.store(true, Ordering::Release);
        self.done.notify_waiters();
    }

    async fn wait(&self) -> (Option<Node>, Result<(), P2pError>) {
        loop {
            let notified = self.done.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            if self.is_done.load(Ordering::Acquire) {
                let guard = self.result.lock();
                if let Some((ref node, ref err_msg)) = *guard {
                    let res = match err_msg {
                        None => Ok(()),
                        Some(msg) if *msg == DiscoverError::Closed.to_string() => {
                            Err(P2pError::other(DiscoverError::Closed.to_string()))
                        }
                        Some(msg) => Err(P2pError::other(msg.clone())),
                    };
                    return (node.clone(), res);
                }
            }
            notified.await;
        }
    }
}

pub(crate) struct BondState {
    pub(crate) bonding: HashMap<NodeId, Arc<BondProc>>,
    pub(crate) inbound: HashSet<NodeId>,
}

/// Kademlia routing table for legacy devp2p node discovery (`OWNERSHIP.tsv` row 34, `discover.Table`).
pub struct Table {
    pub(crate) state: Mutex<TableState>,
    pub(crate) bond_state: Mutex<BondState>,
    pub(crate) bondslots: Arc<Semaphore>,
    pub(crate) closing: CancellationToken,
    pub(crate) db: Arc<NodeDb>,
    pub(crate) net: RwLock<Arc<dyn Transport>>,
    self_node: Node,
    pub(crate) tasks: Arc<TaskCounter>,
}

impl Table {
    pub(crate) fn new(
        transport: Arc<dyn Transport>,
        our_id: NodeId,
        our_addr: SocketAddr,
        node_db_path: &str,
    ) -> Arc<Self> {
        let db = match NodeDb::open(node_db_path, VERSION as i64, our_id) {
            Ok(db) => db,
            Err(err) => {
                zwarn!(target: targets::P2P, reason = %err, "Failed to open node database; falling back to memory");
                NodeDb::open("", VERSION as i64, our_id).expect("in-memory nodeDB must open")
            }
        };
        let mut buckets = Vec::with_capacity(N_BUCKETS);
        for _ in 0..N_BUCKETS {
            buckets.push(Bucket::default());
        }
        Arc::new(Self {
            state: Mutex::new(TableState {
                buckets,
                nursery: Vec::new(),
                node_added_hook: None,
            }),
            bond_state: Mutex::new(BondState {
                bonding: HashMap::new(),
                inbound: HashSet::new(),
            }),
            bondslots: Arc::new(Semaphore::new(MAX_BONDING_PING_PONGS)),
            closing: CancellationToken::new(),
            db,
            net: RwLock::new(transport),
            self_node: Node::new(our_id, our_addr.ip(), our_addr.port(), our_addr.port()),
            tasks: TaskCounter::new(),
        })
    }

    /// Returns the local node metadata (`Table.Self`).
    pub fn self_node(&self) -> &Node {
        &self.self_node
    }

    /// Fills up to `max_count` distinct random nodes from the routing table (`Table.ReadRandomNodes`).
    pub fn read_random_nodes(&self, max_count: usize) -> Vec<Node> {
        if max_count == 0 {
            return Vec::new();
        }
        let mut buckets: Vec<Vec<Node>> = {
            let st = self.state.lock();
            st.buckets
                .iter()
                .filter(|b| !b.entries.is_empty())
                .map(|b| b.entries.iter().map(|e| (**e).clone()).collect())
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

        let mut out = Vec::new();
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

    /// Terminates the network listener, awaits NAT unmapping, closes the node DB, and unblocks
    /// queued bonding tasks (`Table.Close`).
    pub async fn close(&self) {
        self.closing.cancel();
        let net = self.net.read().clone();
        net.close().await;
        self.db.close();
    }

    /// Sets the bootstrap nursery nodes and performs an initial table refresh (`Table.Bootstrap`).
    pub async fn bootstrap(self: &Arc<Self>, nodes: &[Node]) {
        {
            let mut st = self.state.lock();
            st.nursery = nodes
                .iter()
                .map(|n| Node::new(n.id, n.ip, n.udp, n.tcp))
                .collect();
        }
        self.refresh(false).await;
    }

    /// Performs a Kademlia lookup for nodes close to `target_id` (`Table.Lookup`).
    pub fn lookup(
        self: Arc<Self>,
        target_id: NodeId,
        force_seed: bool,
    ) -> BoxFuture<'static, Vec<Node>> {
        Box::pin(async move {
            let target = keccak256(&[&target_id.0]);
            let mut asked: HashSet<NodeId> = HashSet::new();
            let mut seen: HashSet<NodeId> = HashSet::new();
            asked.insert(self.self_node.id);

            let mut result = {
                let mut st = self.state.lock();
                let bidx = logdist(&self.self_node.sha, &target);
                st.buckets[bidx].last_lookup = Some(Instant::now());
                st.closest(&target, BUCKET_SIZE)
            };

            if result.entries.is_empty() {
                self.refresh(force_seed).await;
                return Vec::new();
            }

            let (reply_tx, mut reply_rx) = tokio::sync::mpsc::channel::<Vec<Node>>(ALPHA);
            let mut pending_queries = 0usize;

            loop {
                for n in &result.entries {
                    if pending_queries >= ALPHA {
                        break;
                    }
                    if asked.insert(n.id) {
                        pending_queries += 1;
                        let tab = Arc::clone(&self);
                        let node = n.clone();
                        let tx = reply_tx.clone();
                        let _guard = self.tasks.guard();
                        tokio::spawn(async move {
                            let _g = _guard;
                            let net = tab.net.read().clone();
                            let (found, err) =
                                net.findnode(node.id, node.udp_addr(), target_id).await;
                            if err.is_some() {
                                let fails = tab.db.find_fails(node.id) + 1;
                                let _ = tab.db.update_find_fails(node.id, fails);
                                if fails >= MAX_FINDNODE_FAILURES {
                                    tab.del(&node);
                                }
                            }
                            let bonded = tab.bondall(&found).await;
                            let _ = tx.send(bonded).await;
                        });
                    }
                }
                if pending_queries == 0 {
                    break;
                }
                if let Some(batch) = reply_rx.recv().await {
                    for n in batch {
                        if seen.insert(n.id) {
                            result.push(n, BUCKET_SIZE);
                        }
                    }
                }
                pending_queries -= 1;
            }
            result.entries
        })
    }

    /// Performs a random lookup to refresh buckets, or seeds the table if empty (`Table.refresh`).
    pub fn refresh(self: &Arc<Self>, force_seed: bool) -> BoxFuture<'_, ()> {
        let this = Arc::clone(self);
        Box::pin(async move {
            let mut seed = {
                let st = this.state.lock();
                !st.buckets.iter().any(|b| !b.entries.is_empty())
            };

            if !seed && !force_seed {
                let mut target = [0u8; 64];
                WyRand::from_entropy().fill_bytes(&mut target);
                let result = Arc::clone(&this).lookup(NodeId(target), !force_seed).await;
                if result.is_empty() {
                    seed = true;
                }
            }

            if seed || force_seed {
                let seeds = this.db.query_seeds(32);
                let mut nodes = {
                    let st = this.state.lock();
                    st.nursery.clone()
                };
                nodes.extend(seeds);

                if nodes.len() > 1 {
                    let mut rng = WyRand::from_entropy();
                    for i in (1..nodes.len()).rev() {
                        let j = rng.next_usize(i);
                        nodes.swap(i, j);
                    }
                }

                let bonded = this.bondall(&nodes).await;
                if !bonded.is_empty() {
                    let _ = Arc::clone(&this)
                        .lookup(this.self_node.id, !force_seed)
                        .await;
                }
            }
        })
    }

    /// Bonds with all given nodes concurrently and returns those that bonded (`Table.bondall`).
    pub async fn bondall(self: &Arc<Self>, nodes: &[Node]) -> Vec<Node> {
        if nodes.is_empty() {
            return Vec::new();
        }
        let (tx, mut rx) = tokio::sync::mpsc::channel(nodes.len());
        for n in nodes {
            let tab = Arc::clone(self);
            let node = n.clone();
            let tx = tx.clone();
            let guard = self.tasks.guard();
            tokio::spawn(async move {
                let _g = guard;
                let (bonded, _) = tab.bond(false, node.id, node.udp_addr(), node.tcp).await;
                let _ = tx.send(bonded).await;
            });
        }
        drop(tx);

        let mut out = Vec::new();
        while let Some(maybe) = rx.recv().await {
            if let Some(n) = maybe {
                out.push(n);
            }
        }
        out
    }

    /// Ensures a bond with `id` at `addr` and inserts it into its bucket (`Table.bond`).
    pub async fn bond(
        &self,
        pinged: bool,
        id: NodeId,
        addr: SocketAddr,
        tcp_port: u16,
    ) -> (Option<Node>, Result<(), P2pError>) {
        let mut node = self.db.node(id);
        let fails = if node.is_some() {
            self.db.find_fails(id)
        } else {
            0
        };

        let mut result = Ok(());
        if node.is_none() || fails > 0 {
            let (proc_arc, is_owner) = {
                let mut bs = self.bond_state.lock();
                if let Some(existing) = bs.bonding.get(&id) {
                    (Arc::clone(existing), false)
                } else {
                    let fresh = BondProc::new();
                    bs.bonding.insert(id, Arc::clone(&fresh));
                    (fresh, true)
                }
            };

            if is_owner {
                self.pingpong(&proc_arc, pinged, id, addr, tcp_port).await;
                self.bond_state.lock().bonding.remove(&id);
            }

            let (bonded_node, bond_res) = proc_arc.wait().await;
            result = bond_res;
            if result.is_ok() {
                node = bonded_node;
            }
        }

        if let Some(ref n) = node {
            let bucket_idx = logdist(&self.self_node.sha, &n.sha);
            self.pingreplace(n, bucket_idx).await;
            let _ = self.db.update_find_fails(id, 0);
        }
        (node, result)
    }

    /// Reserves an inbound bonding permit for `id` (`Table.admitInbound`).
    pub(crate) fn admit_inbound(&self, id: NodeId) -> bool {
        let mut bs = self.bond_state.lock();
        if bs.inbound.contains(&id) || bs.inbound.len() >= MAX_INBOUND_BONDS {
            return false;
        }
        bs.inbound.insert(id);
        true
    }

    /// Releases an inbound bonding permit (`Table.releaseInbound`).
    pub(crate) fn release_inbound(&self, id: NodeId) {
        self.bond_state.lock().inbound.remove(&id);
    }

    async fn pingpong(
        &self,
        w: &BondProc,
        pinged: bool,
        id: NodeId,
        addr: SocketAddr,
        tcp_port: u16,
    ) {
        let _permit = tokio::select! {
            biased;
            _ = self.closing.cancelled() => {
                w.finish(None, Some(P2pError::other(DiscoverError::Closed.to_string())));
                return;
            }
            res = self.bondslots.acquire() => {
                match res {
                    Ok(permit) => permit,
                    Err(_) => {
                        w.finish(None, Some(P2pError::other(DiscoverError::Closed.to_string())));
                        return;
                    }
                }
            }
        };

        if let Err(err) = self.ping(id, addr).await {
            w.finish(None, Some(err));
            return;
        }

        if !pinged {
            let net = self.net.read().clone();
            let _ = net.waitping(id).await;
        }

        let n = Node::new(id, addr.ip(), addr.port(), tcp_port);
        let _ = self.db.update_node(&n);
        w.finish(Some(n), None);
    }

    /// Inserts or promotes `new_node` into bucket `bucket_idx`, pinging the least-recently-active
    /// entry with `self.state` unlocked if the bucket is full (`Table.pingreplace`).
    pub(crate) async fn pingreplace(&self, new_node: &Node, bucket_idx: usize) {
        let new = Arc::new(new_node.clone());

        let oldest = {
            let mut st = self.state.lock();
            if st.buckets[bucket_idx].bump(Arc::clone(&new))
                || st.insert_front(Arc::clone(&new), bucket_idx)
                || st.buckets[bucket_idx].replacing
            {
                return;
            }
            st.buckets[bucket_idx].replacing = true;
            Arc::clone(&st.buckets[bucket_idx].entries[BUCKET_SIZE - 1])
        };

        let ping_res = self.ping(oldest.id, oldest.udp_addr()).await;

        let should_restore = {
            let mut st = self.state.lock();
            st.buckets[bucket_idx].replacing = false;
            if ping_res.is_ok() {
                if !st.buckets[bucket_idx].bump(Arc::clone(&new)) {
                    st.insert_front(Arc::clone(&new), bucket_idx);
                }
                true
            } else {
                if !st.buckets[bucket_idx].bump(Arc::clone(&new))
                    && !st.insert_front(Arc::clone(&new), bucket_idx)
                    && st.buckets[bucket_idx].entries.len() == BUCKET_SIZE
                    && Arc::ptr_eq(&st.buckets[bucket_idx].entries[BUCKET_SIZE - 1], &oldest)
                {
                    st.buckets[bucket_idx].entries.pop();
                    st.buckets[bucket_idx].entries.insert(0, Arc::clone(&new));
                    if let Some(ref hook) = st.node_added_hook {
                        hook(&new);
                    }
                }
                false
            }
        };

        if should_restore {
            let _ = self.db.update_node(&oldest);
        }
    }

    pub(crate) async fn ping(&self, id: NodeId, addr: SocketAddr) -> Result<(), P2pError> {
        let _ = self.db.update_last_ping(id, std::time::SystemTime::now());
        let net = self.net.read().clone();
        net.ping(id, addr).await?;
        let _ = self.db.update_last_pong(id, std::time::SystemTime::now());
        self.db.mark_bonded();
        Ok(())
    }

    pub(crate) fn del(&self, node: &Node) {
        let mut st = self.state.lock();
        let bidx = logdist(&self.self_node.sha, &node.sha);
        st.buckets[bidx].entries.retain(|e| e.id != node.id);
    }

    pub(crate) fn closest_nodes(&self, target: &[u8; 32], nresults: usize) -> Vec<Node> {
        self.state.lock().closest(target, nresults).entries
    }
}

/// List of nodes ordered by ascending XOR distance to `target` (`discover.nodesByDistance`).
pub(crate) struct NodesByDistance {
    pub(crate) entries: Vec<Node>,
    pub(crate) target: [u8; 32],
}

impl NodesByDistance {
    pub(crate) fn new(target: [u8; 32]) -> Self {
        Self {
            entries: Vec::new(),
            target,
        }
    }

    pub(crate) fn push(&mut self, n: Node, max_elems: usize) {
        let ix = self
            .entries
            .partition_point(|e| distcmp(&self.target, &e.sha, &n.sha).is_le());
        if ix < max_elems {
            if self.entries.len() < max_elems {
                self.entries.insert(ix, n);
            } else {
                self.entries.pop();
                self.entries.insert(ix, n);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::net::{IpAddr, Ipv4Addr};
    use std::time::{Duration, SystemTime};

    use tokio::sync::mpsc;

    use super::*;
    use crate::config::generate_key;
    use crate::discover::database::NODE_DB_NODE_EXPIRATION;
    use crate::discover::node::privkey_id;

    fn test_node_id() -> NodeId {
        privkey_id(&generate_key())
    }

    struct HeldPingTransport {
        started: mpsc::Sender<NodeId>,
        release: tokio::sync::Mutex<mpsc::Receiver<Result<(), P2pError>>>,
    }

    impl HeldPingTransport {
        fn new(
            buf: usize,
        ) -> (
            Arc<Self>,
            mpsc::Receiver<NodeId>,
            mpsc::Sender<Result<(), P2pError>>,
        ) {
            let (stx, srx) = mpsc::channel(buf);
            let (rtx, rrx) = mpsc::channel(buf);
            (
                Arc::new(Self {
                    started: stx,
                    release: tokio::sync::Mutex::new(rrx),
                }),
                srx,
                rtx,
            )
        }
    }

    impl Transport for HeldPingTransport {
        fn ping(&self, id: NodeId, _addr: SocketAddr) -> BoxFuture<'_, Result<(), P2pError>> {
            Box::pin(async move {
                let _ = self.started.send(id).await;
                let mut rx = self.release.lock().await;
                rx.recv()
                    .await
                    .unwrap_or_else(|| Err(P2pError::other("closed")))
            })
        }

        fn waitping(&self, _id: NodeId) -> BoxFuture<'_, Result<(), P2pError>> {
            Box::pin(async { Ok(()) })
        }

        fn findnode(
            &self,
            _id: NodeId,
            _addr: SocketAddr,
            _target: NodeId,
        ) -> BoxFuture<'_, (Vec<Node>, Option<P2pError>)> {
            Box::pin(async { (Vec::new(), None) })
        }

        fn close(&self) -> BoxFuture<'_, ()> {
            Box::pin(async {})
        }
    }

    fn full_bucket_entries() -> Vec<Arc<Node>> {
        (0..BUCKET_SIZE as u8)
            .map(|i| {
                Arc::new(Node::new(
                    test_node_id(),
                    IpAddr::V4(Ipv4Addr::new(10, 0, 0, i + 1)),
                    30303,
                    30303,
                ))
            })
            .collect()
    }

    fn bondable_newcomer(tab: &Table) -> (Node, usize, Arc<Node>) {
        let newcomer = Node::new(
            test_node_id(),
            IpAddr::V4(Ipv4Addr::new(10, 0, 1, 1)),
            30303,
            30303,
        );
        tab.db.update_node(&newcomer).unwrap();
        let bidx = logdist(&tab.self_node.sha, &newcomer.sha);
        let oldest = {
            let mut st = tab.state.lock();
            st.buckets[bidx].entries = full_bucket_entries();
            Arc::clone(&st.buckets[bidx].entries[BUCKET_SIZE - 1])
        };
        (newcomer, bidx, oldest)
    }

    fn bucket_ids(tab: &Table, bidx: usize) -> Vec<NodeId> {
        tab.state.lock().buckets[bidx]
            .entries
            .iter()
            .map(|e| e.id)
            .collect()
    }

    fn count_id(ids: &[NodeId], id: NodeId) -> usize {
        ids.iter().filter(|&&x| x == id).count()
    }

    /// The count comes from `Net.MinConnectedPeers`, which has no upper limit.
    #[tokio::test]
    async fn random_nodes_of_any_count() {
        let (tr, _started_rx, _release_tx) = HeldPingTransport::new(1);
        let local = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 30303);
        let tab = Table::new(tr, test_node_id(), local, "");
        tab.state.lock().buckets[0].entries = full_bucket_entries();
        for (count, want) in [(0, 0), (3, 3), (usize::MAX, BUCKET_SIZE)] {
            assert_eq!(tab.read_random_nodes(count).len(), want);
        }
        tab.close().await;
    }

    /// Port of Go `TestPingReplaceRestoresRecordDeletedDuringRefresh`.
    #[tokio::test]
    async fn ping_replace_restores_record_deleted_during_refresh() {
        for answered in [true, false] {
            let (tr, mut started_rx, release_tx) = HeldPingTransport::new(1);
            let tab = Table::new(
                tr,
                test_node_id(),
                SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 30303),
                "",
            );
            tab.db.mark_bonded();

            let (newcomer, bidx, oldest) = bondable_newcomer(&tab);
            let stale = SystemTime::now() - 2 * NODE_DB_NODE_EXPIRATION;
            tab.db.update_node(&oldest).unwrap();
            tab.db.update_last_pong(oldest.id, stale).unwrap();

            let tab_task = Arc::clone(&tab);
            let nc_clone = newcomer.clone();
            let handle = tokio::spawn(async move {
                tab_task.pingreplace(&nc_clone, bidx).await;
            });

            let pinged_id = tokio::time::timeout(Duration::from_secs(5), started_rx.recv())
                .await
                .unwrap()
                .unwrap();
            assert_eq!(pinged_id, oldest.id);

            tab.db.expire_nodes().unwrap();
            assert!(!tab.db.has_entries(oldest.id));

            let outcome = if answered {
                Ok(())
            } else {
                Err(P2pError::other("timeout"))
            };
            release_tx.send(outcome).await.unwrap();
            tokio::time::timeout(Duration::from_secs(5), handle)
                .await
                .unwrap()
                .unwrap();

            if answered {
                assert!(Arc::ptr_eq(
                    &tab.state.lock().buckets[bidx].entries[BUCKET_SIZE - 1],
                    &oldest
                ));
                assert!(tab.db.node(oldest.id).is_some());
                assert!(tab.db.last_pong(oldest.id) > stale);
            } else {
                assert!(!tab.db.has_entries(oldest.id));
                assert_eq!(tab.state.lock().buckets[bidx].entries[0].id, newcomer.id);
            }
            tab.close().await;
        }
    }

    /// Port of Go `TestReplacementRevalidatesBucketAfterPing` (all 8 cases).
    #[tokio::test]
    async fn replacement_revalidates_bucket_after_ping() {
        #[derive(Clone, Copy)]
        enum Case {
            UnchangedEvictsOldest,
            OldestRefreshedKept,
            OldestRefreshedAndLastAgainKept,
            OldestRemovedFreesSlot,
            NewcomerAddedNotDuplicated,
            AnsweredKeepsFull,
            AnsweredAnotherRemovedAdmits,
            AnsweredNewcomerAddedNotDuplicated,
        }

        let cases = [
            (Case::UnchangedEvictsOldest, false),
            (Case::OldestRefreshedKept, false),
            (Case::OldestRefreshedAndLastAgainKept, false),
            (Case::OldestRemovedFreesSlot, false),
            (Case::NewcomerAddedNotDuplicated, false),
            (Case::AnsweredKeepsFull, true),
            (Case::AnsweredAnotherRemovedAdmits, true),
            (Case::AnsweredNewcomerAddedNotDuplicated, true),
        ];

        for (case, answered) in cases {
            let (tr, mut started_rx, release_tx) = HeldPingTransport::new(1);
            let tab = Table::new(
                tr,
                test_node_id(),
                SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 30303),
                "",
            );
            let (newcomer, bidx, oldest) = bondable_newcomer(&tab);

            let tab_c = Arc::clone(&tab);
            let nc_c = newcomer.clone();
            let handle = tokio::spawn(async move {
                let _ = tab_c.bond(false, nc_c.id, nc_c.udp_addr(), nc_c.tcp).await;
            });

            tokio::time::timeout(Duration::from_secs(5), started_rx.recv())
                .await
                .unwrap()
                .unwrap();

            // Table lock MUST NOT be held while ping is outstanding.
            {
                let mut st = tab.state.try_lock().expect("table lock held during ping");
                let b = &mut st.buckets[bidx];
                match case {
                    Case::UnchangedEvictsOldest | Case::AnsweredKeepsFull => {}
                    Case::OldestRefreshedKept => {
                        assert!(b.bump(Arc::new((*oldest).clone())));
                    }
                    Case::OldestRefreshedAndLastAgainKept => {
                        assert!(b.bump(Arc::new((*oldest).clone())));
                        let rest: Vec<Arc<Node>> = b.entries[1..].to_vec();
                        for n in rest {
                            b.bump(Arc::new((*n).clone()));
                        }
                        assert_eq!(b.entries[BUCKET_SIZE - 1].id, oldest.id);
                    }
                    Case::OldestRemovedFreesSlot => {
                        b.entries.pop();
                    }
                    Case::NewcomerAddedNotDuplicated => {
                        b.entries.remove(3);
                        b.entries.insert(0, Arc::new(newcomer.clone()));
                    }
                    Case::AnsweredAnotherRemovedAdmits => {
                        b.entries.remove(3);
                    }
                    Case::AnsweredNewcomerAddedNotDuplicated => {
                        b.entries.remove(4);
                        b.entries.remove(3);
                        b.entries.insert(0, Arc::new(newcomer.clone()));
                    }
                }
            }

            let res = if answered {
                Ok(())
            } else {
                Err(P2pError::other("timeout"))
            };
            release_tx.send(res).await.unwrap();
            tokio::time::timeout(Duration::from_secs(5), handle)
                .await
                .unwrap()
                .unwrap();

            let ids = bucket_ids(&tab, bidx);
            match case {
                Case::UnchangedEvictsOldest | Case::OldestRemovedFreesSlot => {
                    assert_eq!(ids.len(), BUCKET_SIZE);
                    assert_eq!(ids[0], newcomer.id);
                    assert_eq!(count_id(&ids, oldest.id), 0);
                }
                Case::OldestRefreshedKept
                | Case::OldestRefreshedAndLastAgainKept
                | Case::AnsweredKeepsFull => {
                    assert_eq!(ids.len(), BUCKET_SIZE);
                    assert_eq!(count_id(&ids, oldest.id), 1);
                    assert_eq!(count_id(&ids, newcomer.id), 0);
                }
                Case::NewcomerAddedNotDuplicated => {
                    assert_eq!(count_id(&ids, newcomer.id), 1);
                    assert_eq!(count_id(&ids, oldest.id), 1);
                }
                Case::AnsweredAnotherRemovedAdmits => {
                    assert_eq!(ids.len(), BUCKET_SIZE);
                    assert_eq!(ids[0], newcomer.id);
                    assert_eq!(count_id(&ids, oldest.id), 1);
                }
                Case::AnsweredNewcomerAddedNotDuplicated => {
                    assert_eq!(count_id(&ids, newcomer.id), 1);
                    assert_eq!(ids.len(), BUCKET_SIZE - 1);
                    assert_eq!(count_id(&ids, oldest.id), 1);
                }
            }

            tab.close().await;
        }
    }

    /// Port of Go `TestReplacementPingsOneAtATimePerBucket`.
    #[tokio::test]
    async fn replacement_pings_one_at_a_time_per_bucket() {
        let (tr, mut started_rx, release_tx) = HeldPingTransport::new(2);
        let tab = Table::new(
            tr,
            test_node_id(),
            SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 30303),
            "",
        );
        let (first, bidx, oldest) = bondable_newcomer(&tab);
        let second = loop {
            let n = Node::new(
                test_node_id(),
                IpAddr::V4(Ipv4Addr::new(10, 0, 1, 2)),
                30303,
                30303,
            );
            if logdist(&tab.self_node.sha, &n.sha) == bidx {
                tab.db.update_node(&n).unwrap();
                break n;
            }
        };

        let tab1 = Arc::clone(&tab);
        let first_c = first.clone();
        let h1 = tokio::spawn(async move {
            let _ = tab1
                .bond(false, first_c.id, first_c.udp_addr(), first_c.tcp)
                .await;
        });
        tokio::time::timeout(Duration::from_secs(5), started_rx.recv())
            .await
            .unwrap()
            .unwrap();

        // Second newcomer returns immediately without sending a second ping.
        let (_, _) = tokio::time::timeout(
            Duration::from_secs(5),
            tab.bond(false, second.id, second.udp_addr(), second.tcp),
        )
        .await
        .unwrap();
        assert!(started_rx.try_recv().is_err());

        release_tx
            .send(Err(P2pError::other("timeout")))
            .await
            .unwrap();
        tokio::time::timeout(Duration::from_secs(5), h1)
            .await
            .unwrap()
            .unwrap();

        let ids = bucket_ids(&tab, bidx);
        assert_eq!(count_id(&ids, second.id), 0);
        assert_eq!(ids[0], first.id);
        assert_eq!(count_id(&ids, oldest.id), 0);
        tab.close().await;
    }

    /// Port of Go `TestReplacementCanRunAgainAfterOne` & `TestReplacementSeesRefreshWithSamePointer`.
    #[tokio::test]
    async fn replacement_can_run_again_and_sees_same_pointer_refresh() {
        let (tr, mut started_rx, release_tx) = HeldPingTransport::new(1);
        let tab = Table::new(
            tr,
            test_node_id(),
            SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 30303),
            "",
        );
        let (first, bidx, _) = bondable_newcomer(&tab);
        let second = loop {
            let n = Node::new(
                test_node_id(),
                IpAddr::V4(Ipv4Addr::new(10, 0, 1, 2)),
                30303,
                30303,
            );
            if logdist(&tab.self_node.sha, &n.sha) == bidx {
                tab.db.update_node(&n).unwrap();
                break n;
            }
        };

        for newcomer in [&first, &second] {
            let tab_c = Arc::clone(&tab);
            let nc = newcomer.clone();
            let h = tokio::spawn(async move {
                let _ = tab_c.bond(false, nc.id, nc.udp_addr(), nc.tcp).await;
            });
            tokio::time::timeout(Duration::from_secs(5), started_rx.recv())
                .await
                .unwrap()
                .unwrap();
            release_tx
                .send(Err(P2pError::other("timeout")))
                .await
                .unwrap();
            tokio::time::timeout(Duration::from_secs(5), h)
                .await
                .unwrap()
                .unwrap();
        }

        let ids = bucket_ids(&tab, bidx);
        assert_eq!(ids[0], second.id);
        assert_eq!(ids[1], first.id);

        // Same-pointer refresh test:
        let third = loop {
            let n = Node::new(
                test_node_id(),
                IpAddr::V4(Ipv4Addr::new(10, 0, 1, 3)),
                30303,
                30303,
            );
            if logdist(&tab.self_node.sha, &n.sha) == bidx {
                tab.db.update_node(&n).unwrap();
                break n;
            }
        };
        let oldest = Arc::clone(&tab.state.lock().buckets[bidx].entries[BUCKET_SIZE - 1]);
        let tab_c = Arc::clone(&tab);
        let nc = third.clone();
        let h = tokio::spawn(async move {
            let _ = tab_c.bond(false, nc.id, nc.udp_addr(), nc.tcp).await;
        });
        tokio::time::timeout(Duration::from_secs(5), started_rx.recv())
            .await
            .unwrap()
            .unwrap();

        tab.pingreplace(&oldest, bidx).await;
        {
            let mut st = tab.state.lock();
            let b = &mut st.buckets[bidx];
            let rest: Vec<Arc<Node>> = b.entries[1..].to_vec();
            for n in rest {
                b.bump(Arc::new((*n).clone()));
            }
            assert_eq!(b.entries[BUCKET_SIZE - 1].id, oldest.id);
        }
        release_tx
            .send(Err(P2pError::other("timeout")))
            .await
            .unwrap();
        tokio::time::timeout(Duration::from_secs(5), h)
            .await
            .unwrap()
            .unwrap();
        let ids = bucket_ids(&tab, bidx);
        assert_eq!(count_id(&ids, oldest.id), 1);
        assert_eq!(count_id(&ids, third.id), 0);
        assert_eq!(tab.state.lock().len(), BUCKET_SIZE);
        tab.close().await;
    }
}
