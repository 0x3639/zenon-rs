//! Protocol-level peer wrapper and peer set (`protocol/peer.go`).

use std::collections::HashMap;
use std::fmt;
use std::num::NonZeroUsize;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use bytes::Bytes;
use lru::LruCache;
use parking_lot::{Mutex, RwLock};
use rand::seq::SliceRandom;
use tokio_util::sync::CancellationToken;
use zenon_common::logs::targets;
use zenon_common::types::Hash;
use zenon_nom::{
    encode_account_blocks, encode_detailed_momentums, AccountBlock, DetailedMomentum, Momentum,
};
use zenon_p2p::{send, Msg, MsgReadWriter, Peer as P2pPeer};

use crate::downloader::{MAX_BLOCK_FETCH, MAX_HASH_FETCH};
use crate::error::{Error, Sentinel};
use crate::peer_broadcast::{
    BroadcastMsg, BroadcastQueue, EnqueueResult, MAX_QUEUED_BROADCASTS, MAX_QUEUED_BROADCAST_BYTES,
};
use crate::protocol::{
    ErrCode, GetBlockHashesData, GetBlockHashesFromNumberData, StatusData, BLOCKS_MSG,
    BLOCK_HASHES_MSG, GET_BLOCKS_MSG, GET_BLOCK_HASHES_FROM_NUMBER_MSG, GET_BLOCK_HASHES_MSG,
    PROTOCOL_MAX_MSG_SIZE, STATUS_MSG, TX_MSG,
};
use crate::request_budget::{err_resp, RequestBudget};

/// `errAlreadyRegistered`.
pub static ERR_ALREADY_REGISTERED: Sentinel = Sentinel::new("peer is already registered");
/// `errNotRegistered`.
pub static ERR_NOT_REGISTERED: Sentinel = Sentinel::new("peer is not registered");

/// Maximum transaction hashes kept in a peer's known list (`maxKnownTxs`).
pub const MAX_KNOWN_TXS: usize = 32768;
/// Maximum block hashes kept in a peer's known list (`maxKnownBlocks`).
pub const MAX_KNOWN_BLOCKS: usize = 1024;

/// Populates derived cached fields (`Timestamp` from `TimestampUnix`),
/// matching Go `chain/nom/momentum.go:EnsureCache` without mutating
/// `timestamp_unix`.
pub(crate) fn ensure_momentum_wire_cache(m: &mut Momentum) {
    m.ensure_cache();
}

/// Protocol-layer peer state (`protocol.peer`).
///
/// Lock order (`OWNERSHIP.tsv`): `PeerSet.lock` -> `{Peer.head_td, Peer.known_*, unproductive.mu}`.
pub struct Peer {
    pub p2p: Arc<dyn P2pPeer>,
    pub rw: Arc<dyn MsgReadWriter>,
    /// Transport peer-close signal when the message stream exposes one.
    pub closed: Option<CancellationToken>,
    pub version: u64,
    pub network: u64,
    pub id: String,
    /// Orders peers by when they were last served (`peer.turn`). Guarded by
    /// `PeerSet.lock`, stored atomically so reads inside `PeerSet` are cheap.
    pub(crate) turn: AtomicU64,
    head_td: RwLock<(Hash, u64)>,
    known_txs: Mutex<LruCache<Hash, ()>>,
    known_blocks: Mutex<LruCache<Hash, ()>>,
    /// Per-connection request pacing budget. Guarded by a leaf lock so tests
    /// can inject custom budgets or let it initialize lazily on first use.
    budget: Mutex<Option<Arc<RequestBudget>>>,
    /// Bounded outbound broadcast queue (`peer_broadcast.go`).
    pub(crate) broadcasts: Option<Arc<BroadcastQueue>>,
}

impl Peer {
    /// `newPeer`.
    pub fn new(
        version: u64,
        network: u64,
        p: Arc<dyn P2pPeer>,
        rw: Arc<dyn MsgReadWriter>,
    ) -> Self {
        let id = p.id().to_string();
        let closed = rw.closed();
        let budget = Arc::new(RequestBudget::new_default(id.clone(), closed.clone()));
        Self {
            p2p: p,
            rw,
            closed,
            version,
            network,
            id,
            turn: AtomicU64::new(0),
            head_td: RwLock::new((Hash::ZERO, 0)),
            known_txs: Mutex::new(LruCache::new(NonZeroUsize::new(MAX_KNOWN_TXS).unwrap())),
            known_blocks: Mutex::new(LruCache::new(NonZeroUsize::new(MAX_KNOWN_BLOCKS).unwrap())),
            budget: Mutex::new(Some(budget)),
            broadcasts: Some(Arc::new(BroadcastQueue::new(
                MAX_QUEUED_BROADCASTS,
                MAX_QUEUED_BROADCAST_BYTES,
            ))),
        }
    }

    /// Replaces this peer's request budget (tests).
    pub fn set_request_budget(&self, budget: Option<Arc<RequestBudget>>) {
        *self.budget.lock() = budget;
    }

    /// Creates a peer with a custom broadcast queue capacity (tests).
    #[cfg(test)]
    pub(crate) fn with_broadcast_queue(
        version: u64,
        network: u64,
        p: Arc<dyn P2pPeer>,
        rw: Arc<dyn MsgReadWriter>,
        queue: Option<Arc<BroadcastQueue>>,
    ) -> Self {
        let mut peer = Self::new(version, network, p, rw);
        peer.broadcasts = queue;
        peer
    }

    /// Current head hash (`Head`).
    pub fn head(&self) -> Hash {
        self.head_td.read().0
    }

    /// Updates the head hash (`SetHead`).
    pub fn set_head(&self, hash: Hash) {
        self.head_td.write().0 = hash;
    }

    /// Current total difficulty / frontier height (`Td`).
    pub fn td(&self) -> u64 {
        self.head_td.read().1
    }

    /// Updates total difficulty (`SetTd`).
    pub fn set_td(&self, td: u64) {
        self.head_td.write().1 = td;
    }

    /// Marks a block hash as known to this peer (`MarkBlock`).
    pub fn mark_block(&self, hash: Hash) {
        self.known_blocks.lock().put(hash, ());
    }

    /// Marks a transaction hash as known to this peer (`MarkTransaction`).
    pub fn mark_transaction(&self, hash: Hash) {
        self.known_txs.lock().put(hash, ());
    }

    /// Reports whether `hash` is in the peer's known-blocks LRU.
    pub fn knows_block(&self, hash: &Hash) -> bool {
        self.known_blocks.lock().contains(hash)
    }

    /// Reports whether `hash` is in the peer's known-txs LRU.
    pub fn knows_tx(&self, hash: &Hash) -> bool {
        self.known_txs.lock().contains(hash)
    }

    /// Sends transactions and marks their hashes known (`SendTransactions`).
    pub async fn send_transactions(&self, txs: &[AccountBlock]) -> Result<(), Error> {
        {
            let mut known = self.known_txs.lock();
            for tx in txs {
                known.put(tx.hash, ());
            }
        }
        let payload = encode_account_blocks(txs).map_err(Error::foreign)?;
        let size = u32::try_from(payload.len())
            .map_err(|_| Error::msg("encoded TxMsg exceeds u32::MAX"))?;
        self.rw
            .write_msg(Msg::with_declared_size(TX_MSG, size, Bytes::from(payload)))
            .await
            .map_err(Error::from)
    }

    /// Sends a batch of known hashes (`SendBlockHashes`).
    pub async fn send_block_hashes(&self, hashes: &[Hash]) -> Result<(), Error> {
        send(&*self.rw, BLOCK_HASHES_MSG, &hashes.to_vec())
            .await
            .map_err(Error::from)
    }

    /// Sends a batch of blocks (`SendBlocks`).
    ///
    /// Strips `Content` and `AccountBlocks` from genesis momentum (height 1) on
    /// the wire, matching Go `peer.SendBlocks` without mutating the shared
    /// `Arc<DetailedMomentum>`.
    pub async fn send_blocks(&self, blocks: &[Arc<DetailedMomentum>]) -> Result<(), Error> {
        let mut wire_blocks = Vec::with_capacity(blocks.len());
        for block in blocks {
            let mut dm = (**block).clone();
            ensure_momentum_wire_cache(&mut dm.momentum);
            if dm.momentum.height == 1 {
                dm.momentum.content = Default::default();
                dm.account_blocks.clear();
            }
            wire_blocks.push(dm);
        }
        let payload = encode_detailed_momentums(&wire_blocks).map_err(Error::foreign)?;
        let size = u32::try_from(payload.len())
            .map_err(|_| Error::msg("encoded BlocksMsg exceeds u32::MAX"))?;
        self.rw
            .write_msg(Msg::with_declared_size(
                BLOCKS_MSG,
                size,
                Bytes::from(payload),
            ))
            .await
            .map_err(Error::from)
    }

    /// Queues a `NewBlockHashesMsg` broadcast (`QueueNewBlockHashes`). Marks
    /// hashes known only if enqueued.
    pub fn queue_new_block_hashes(&self, hashes: &[Hash], m: BroadcastMsg) -> EnqueueResult {
        let r = match self.broadcasts.as_ref() {
            Some(q) => q.enqueue(m),
            None => EnqueueResult::QueueClosed,
        };
        if r == EnqueueResult::Enqueued {
            let mut known = self.known_blocks.lock();
            for &hash in hashes {
                known.put(hash, ());
            }
        }
        r
    }

    /// Queues a `NewBlockMsg` broadcast (`QueueNewMomentum`). Marks hash known
    /// only if enqueued.
    pub fn queue_new_momentum(&self, hash: Hash, m: BroadcastMsg) -> EnqueueResult {
        let r = match self.broadcasts.as_ref() {
            Some(q) => q.enqueue(m),
            None => EnqueueResult::QueueClosed,
        };
        if r == EnqueueResult::Enqueued {
            self.known_blocks.lock().put(hash, ());
        }
        r
    }

    /// Queues a `TxMsg` broadcast (`QueueTransactions`). Marks hashes known if
    /// enqueued; disconnects the peer on `QueueFull`.
    pub fn queue_transactions(&self, txs: &[AccountBlock], m: BroadcastMsg) -> EnqueueResult {
        let r = match self.broadcasts.as_ref() {
            Some(q) => q.enqueue(m),
            None => EnqueueResult::QueueClosed,
        };
        match r {
            EnqueueResult::Enqueued => {
                let mut known = self.known_txs.lock();
                for tx in txs {
                    known.put(tx.hash, ());
                }
            }
            EnqueueResult::QueueFull => {
                self.request_disconnect();
            }
            EnqueueResult::QueueClosed => {}
        }
        r
    }

    /// Fetches a batch of hashes starting at `from`, going towards genesis
    /// (`RequestHashes`).
    pub async fn request_hashes(&self, from: Hash) -> Result<(), Error> {
        let b = from.as_bytes();
        tracing::info!(
            target: targets::PROTOCOL,
            peer_id = %self.id,
            max_fetch = MAX_HASH_FETCH,
            from = %format_args!("{:02x}{:02x}{:02x}{:02x}", b[0], b[1], b[2], b[3]),
            "fetching hashes"
        );
        let req = GetBlockHashesData {
            hash: from,
            amount: MAX_HASH_FETCH as u64,
        };
        send(&*self.rw, GET_BLOCK_HASHES_MSG, &req)
            .await
            .map_err(Error::from)
    }

    /// Fetches a batch of hashes starting at block `from`, going upwards
    /// (`RequestHashesFromNumber`).
    pub async fn request_hashes_from_number(&self, from: u64, count: usize) -> Result<(), Error> {
        tracing::info!(
            target: targets::PROTOCOL,
            peer_id = %self.id,
            num_fetch = count,
            from = from,
            "fetching hashes"
        );
        let req = GetBlockHashesFromNumberData {
            number: from,
            amount: count as u64,
        };
        send(&*self.rw, GET_BLOCK_HASHES_FROM_NUMBER_MSG, &req)
            .await
            .map_err(Error::from)
    }

    /// Fetches blocks for `hashes`, splitting batches larger than
    /// `downloader::MAX_BLOCK_FETCH` (`RequestBlocks`).
    pub async fn request_blocks(&self, mut hashes: &[Hash]) -> Result<(), Error> {
        tracing::info!(
            target: targets::PROTOCOL,
            peer_id = %self.id,
            num_blocks = hashes.len(),
            "fetching"
        );
        while hashes.len() > MAX_BLOCK_FETCH {
            let chunk = hashes[..MAX_BLOCK_FETCH].to_vec();
            send(&*self.rw, GET_BLOCKS_MSG, &chunk)
                .await
                .map_err(Error::from)?;
            hashes = &hashes[MAX_BLOCK_FETCH..];
        }
        let tail = hashes.to_vec();
        send(&*self.rw, GET_BLOCKS_MSG, &tail)
            .await
            .map_err(Error::from)
    }

    /// Executes the eth protocol status handshake (`Handshake`).
    pub async fn handshake(&self, td: u64, head: Hash, genesis: Hash) -> Result<(), Error> {
        // Send out own handshake concurrently so synchronous pipes cannot deadlock.
        let rw = Arc::clone(&self.rw);
        let own = StatusData {
            protocol_version: self.version as u32,
            network_id: self.network as u32,
            td,
            current_block: head,
            genesis_block: genesis,
        };
        let send_task =
            tokio::spawn(async move { send(&*rw, STATUS_MSG, &own).await.map_err(Error::from) });

        // Retrieve the remote status message.
        let mut msg = match self.rw.read_msg().await {
            Ok(m) => m,
            Err(err) => {
                send_task.abort();
                return Err(Error::from(err));
            }
        };
        if msg.code != STATUS_MSG {
            send_task.abort();
            return Err(err_resp(
                ErrCode::NoStatusMsg,
                format!("first msg has code {:x} (!= {:x})", msg.code, STATUS_MSG),
            ));
        }
        if (msg.size as usize) > PROTOCOL_MAX_MSG_SIZE {
            send_task.abort();
            return Err(err_resp(
                ErrCode::MsgTooLarge,
                format!("{} > {}", msg.size, PROTOCOL_MAX_MSG_SIZE),
            ));
        }
        let status: StatusData = match msg.decode() {
            Ok(s) => s,
            Err(err) => {
                send_task.abort();
                return Err(err_resp(ErrCode::Decode, format!("msg {msg}: {err}")));
            }
        };
        if status.genesis_block != genesis {
            send_task.abort();
            return Err(err_resp(
                ErrCode::GenesisBlockMismatch,
                format!("{} (!= {})", status.genesis_block, genesis),
            ));
        }
        if u64::from(status.network_id) != self.network {
            send_task.abort();
            return Err(err_resp(
                ErrCode::NetworkIdMismatch,
                format!("{} (!= {})", status.network_id, self.network),
            ));
        }
        if u64::from(status.protocol_version) != self.version {
            send_task.abort();
            return Err(err_resp(
                ErrCode::ProtocolVersionMismatch,
                format!("{} (!= {})", status.protocol_version, self.version),
            ));
        }

        // Configure the remote peer, and sanity check our handshake send too.
        {
            let mut ht = self.head_td.write();
            ht.0 = status.current_block;
            ht.1 = status.td;
        }
        match send_task.await {
            Ok(res) => res,
            Err(join_err) => Err(Error::msg(format!("handshake send panicked: {join_err}"))),
        }
    }

    /// Returns the peer's request budget, creating the default one on first use
    /// (`requestBudget`).
    pub fn request_budget(&self) -> Arc<RequestBudget> {
        let mut guard = self.budget.lock();
        if let Some(b) = guard.as_ref() {
            return Arc::clone(b);
        }
        let b = Arc::new(RequestBudget::new_default(
            self.id.clone(),
            self.closed.clone(),
        ));
        *guard = Some(Arc::clone(&b));
        b
    }
}

impl fmt::Display for Peer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Peer {} [eth/{:2}]", self.id, self.version)
    }
}

impl fmt::Debug for Peer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Peer")
            .field("id", &self.id)
            .field("version", &self.version)
            .finish()
    }
}

struct PeerSetInner {
    peers: HashMap<String, Arc<Peer>>,
    /// Last turn stamp given out (see `Peer.turn`).
    turns: u64,
}

/// Active peers currently participating in the sub-protocol (`protocol.peerSet`).
///
/// Lock order: `PeerSet.inner` -> `{Peer.head_td, Peer.known_*, unproductive.mu}`.
pub struct PeerSet {
    inner: RwLock<PeerSetInner>,
}

impl Default for PeerSet {
    fn default() -> Self {
        Self::new()
    }
}

impl PeerSet {
    /// `newPeerSet`.
    pub fn new() -> Self {
        Self {
            inner: RwLock::new(PeerSetInner {
                peers: HashMap::new(),
                turns: 0,
            }),
        }
    }

    /// Injects a new peer, or returns [`ERR_ALREADY_REGISTERED`] (`Register`).
    pub fn register(&self, p: Arc<Peer>) -> Result<(), Error> {
        let mut inner = self.inner.write();
        if inner.peers.contains_key(&p.id) {
            return Err(Error::sentinel(&ERR_ALREADY_REGISTERED));
        }
        inner.turns += 1;
        p.turn.store(inner.turns, Ordering::SeqCst);
        inner.peers.insert(p.id.clone(), p);
        Ok(())
    }

    /// Removes a peer, or returns [`ERR_NOT_REGISTERED`] (`Unregister`).
    pub fn unregister(&self, id: &str) -> Result<(), Error> {
        let mut inner = self.inner.write();
        if inner.peers.remove(id).is_none() {
            return Err(Error::sentinel(&ERR_NOT_REGISTERED));
        }
        Ok(())
    }

    /// Retrieves the registered peer with `id` (`Peer`).
    pub fn peer(&self, id: &str) -> Option<Arc<Peer>> {
        self.inner.read().peers.get(id).cloned()
    }

    /// Number of registered peers (`Len`).
    pub fn len(&self) -> usize {
        self.inner.read().peers.len()
    }

    /// Reports whether no peers are registered.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Lists peers that do not have `hash` in their known blocks
    /// (`PeersWithoutBlock`). Shuffled to match Go's randomized map iteration
    /// so full momentum propagation rotates across peers on every broadcast.
    pub fn peers_without_block(&self, hash: Hash) -> Vec<Arc<Peer>> {
        let mut list = {
            let inner = self.inner.read();
            let mut list = Vec::with_capacity(inner.peers.len());
            for p in inner.peers.values() {
                if !p.knows_block(&hash) {
                    list.push(Arc::clone(p));
                }
            }
            list
        };
        list.shuffle(&mut rand::thread_rng());
        list
    }

    /// Lists peers that do not have `hash` in their known transactions
    /// (`PeersWithoutTx`).
    pub fn peers_without_tx(&self, hash: Hash) -> Vec<Arc<Peer>> {
        let inner = self.inner.read();
        let mut list = Vec::with_capacity(inner.peers.len());
        for p in inner.peers.values() {
            if !p.knows_tx(&hash) {
                list.push(Arc::clone(p));
            }
        }
        list
    }

    /// Known peer with the highest total difficulty (`BestPeer`).
    pub fn best_peer(&self) -> Option<Arc<Peer>> {
        self.best_peer_where(|_| true)
    }

    /// Peer with highest total difficulty among those `eligible` accepts; on
    /// equal height, the one with the lowest `turn` (`bestPeerWhere`).
    pub fn best_peer_where<F>(&self, eligible: F) -> Option<Arc<Peer>>
    where
        F: Fn(&Peer) -> bool,
    {
        let inner = self.inner.read();
        let mut best: Option<(&Arc<Peer>, u64, u64)> = None;
        for p in inner.peers.values() {
            if !eligible(p) {
                continue;
            }
            let td = p.td();
            let turn = p.turn.load(Ordering::SeqCst);
            let better = match best {
                None => true,
                Some((_, best_td, best_turn)) => {
                    best_td < td || (best_td == td && turn < best_turn)
                }
            };
            if better {
                best = Some((p, td, turn));
            }
        }
        best.map(|(p, _, _)| Arc::clone(p))
    }

    /// Stamps `p` as served now, behind every waiting peer (`markTurn`).
    /// No-op if `p` is no longer the registered connection for its id.
    pub fn mark_turn(&self, p: &Arc<Peer>) {
        let mut inner = self.inner.write();
        if let Some(cur) = inner.peers.get(&p.id) {
            if Arc::ptr_eq(cur, p) {
                inner.turns += 1;
                p.turn.store(inner.turns, Ordering::SeqCst);
            }
        }
    }

    /// Among peers `eligible` accepts, the one with the smallest `turn`
    /// (`leastRecentlyServedWhere`).
    pub fn least_recently_served_where<F>(&self, eligible: F) -> Option<Arc<Peer>>
    where
        F: Fn(&Peer) -> bool,
    {
        let inner = self.inner.read();
        let mut waiting: Option<(&Arc<Peer>, u64)> = None;
        for p in inner.peers.values() {
            if !eligible(p) {
                continue;
            }
            let turn = p.turn.load(Ordering::SeqCst);
            if waiting.is_none_or(|(_, wt)| turn < wt) {
                waiting = Some((p, turn));
            }
        }
        waiting.map(|(p, _)| Arc::clone(p))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures::future::BoxFuture;
    use zenon_p2p::discover::NodeId;
    use zenon_p2p::{Cap, DiscReason, MsgReader, MsgWriter, P2pError, RemoteAddr};

    #[derive(Debug)]
    struct StubPeer(NodeId);

    impl fmt::Display for StubPeer {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            write!(f, "stub")
        }
    }

    impl P2pPeer for StubPeer {
        fn id(&self) -> NodeId {
            self.0
        }
        fn name(&self) -> String {
            "stub".into()
        }
        fn caps(&self) -> Vec<Cap> {
            Vec::new()
        }
        fn remote_addr(&self) -> RemoteAddr {
            RemoteAddr::Custom {
                network: "tcp".into(),
                addr: "0.0.0.0:0".into(),
            }
        }
        fn disconnect(&self, _reason: DiscReason) {}
    }

    struct PlainRw;

    impl MsgReader for PlainRw {
        fn read_msg(&self) -> BoxFuture<'_, Result<Msg, P2pError>> {
            Box::pin(async { Ok(Msg::empty(0)) })
        }
    }
    impl MsgWriter for PlainRw {
        fn write_msg(&self, _msg: Msg) -> BoxFuture<'_, Result<(), P2pError>> {
            Box::pin(async { Ok(()) })
        }
    }
    impl MsgReadWriter for PlainRw {}

    struct ClosingRw(CancellationToken);

    impl MsgReader for ClosingRw {
        fn read_msg(&self) -> BoxFuture<'_, Result<Msg, P2pError>> {
            Box::pin(async { Ok(Msg::empty(0)) })
        }
    }
    impl MsgWriter for ClosingRw {
        fn write_msg(&self, _msg: Msg) -> BoxFuture<'_, Result<(), P2pError>> {
            Box::pin(async { Ok(()) })
        }
    }
    impl MsgReadWriter for ClosingRw {
        fn closed(&self) -> Option<CancellationToken> {
            Some(self.0.clone())
        }
    }

    /// `TestNewPeerCarriesTransportCloseSignal` (`peer_close_test.go`).
    #[test]
    fn new_peer_carries_transport_close_signal() {
        let mut raw = [0u8; 64];
        raw[0] = 1;
        let p2p: Arc<dyn P2pPeer> = Arc::new(StubPeer(NodeId(raw)));
        let tok = CancellationToken::new();
        let p = Peer::new(1, 1, Arc::clone(&p2p), Arc::new(ClosingRw(tok.clone())));
        assert!(
            p.closed.is_some(),
            "peer does not carry stream close signal"
        );
        tok.cancel();
        assert!(
            p.closed.as_ref().unwrap().is_cancelled(),
            "peer close signal is not linked to stream token"
        );
        let q = Peer::new(1, 1, p2p, Arc::new(PlainRw));
        assert!(
            q.closed.is_none(),
            "peer carries a close signal its stream does not expose"
        );
    }
}
