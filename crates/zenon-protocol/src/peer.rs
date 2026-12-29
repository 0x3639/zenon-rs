//! Protocol-level peer wrapper and peer set (`protocol/peer.go`).
//!
//! Uses `std::collections::hash_map::RandomState` (SipHash-1-3, C6) on `PeerSet`, `known_txs`,
//! and `known_blocks` (`LruMap`), `zenon_common::{cancel, sync, rand, logs}`, and zero third-party
//! crates beyond `tokio`.

use std::collections::hash_map::RandomState;
use std::collections::HashMap;
use std::fmt;
use std::sync::Arc;

use tokio::time::{timeout, Duration};
use zenon_common::cancel::CancellationToken;
use zenon_common::logs::targets;
use zenon_common::lru::LruMap;
use zenon_common::rand::WyRand;
use zenon_common::sync::{lock_rank, Mutex, RwLock};
use zenon_common::types::Hash;
use zenon_common::zdebug;
use zenon_nom::Momentum;
use zenon_p2p::{BoxFuture, DiscReason, Msg, MsgReadWriter, P2pError, Peer as P2pPeer};

use crate::deferred_txs::DeferredTxs;
use crate::downloader::{SyncPeer, MAX_BLOCK_FETCH};
use crate::error::ProtocolError;
use crate::peer_broadcast::{
    BroadcastMsg, BroadcastQueue, EnqueueResult, MAX_QUEUED_BROADCASTS, MAX_QUEUED_BROADCAST_BYTES,
};
use crate::protocol::{
    encode_hash_list, ErrCode, GetBlockHashesFromNumberData, StatusData, BLOCKS_MSG,
    BLOCK_HASHES_MSG, GET_BLOCKS_MSG, GET_BLOCK_HASHES_FROM_NUMBER_MSG, PROTOCOL_MAX_MSG_SIZE,
    STATUS_MSG,
};
use crate::request_budget::{err_resp, RequestBudget};

/// Maximum transaction hashes kept in a peer's known list (`maxKnownTxs`).
pub const MAX_KNOWN_TXS: usize = 32768;
/// Maximum block hashes kept in a peer's known list (`maxKnownBlocks`).
pub const MAX_KNOWN_BLOCKS: usize = 1024;
/// How long the status exchange may take, sending and receiving together (`StatusTimeout`).
pub const STATUS_TIMEOUT: Duration = Duration::from_secs(5);

pub(crate) fn ensure_momentum_wire_cache(m: &mut Momentum) {
    m.ensure_cache();
}

/// A momentum a peer passed on without being asked (`RelayedMomentum`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RelayedMomentum {
    pub hash: Hash,
    pub height: u64,
    /// The fetcher did not import it, or another one the peer passed on at this height, so only a
    /// sync session can still get the momentum the peer holds there.
    pub unimported: bool,
}

/// What is known about the chain of a peer.
#[derive(Default)]
struct Head {
    /// The highest momentum it is known to hold.
    hash: Hash,
    height: u64,
    /// The highest momentum it passed on, which it may not hold.
    relayed: Option<RelayedMomentum>,
}

/// Protocol-layer peer state (`protocol.peer`).
///
/// Lock order (`OWNERSHIP.tsv`): `PeerSet.peers` (`L5`) -> `{Peer.head, Peer.known_*}` (`L6`).
pub struct Peer {
    pub p2p: Arc<dyn P2pPeer>,
    pub rw: Arc<dyn MsgReadWriter>,
    pub closed: Option<CancellationToken>,
    pub version: u64,
    pub network: u64,
    pub id: String,
    head: RwLock<Head>,
    known_txs: Mutex<LruMap<Hash, ()>>,
    known_blocks: Mutex<LruMap<Hash, ()>>,
    budget: Mutex<Option<Arc<RequestBudget>>>,
    pub(crate) broadcasts: Option<Arc<BroadcastQueue>>,
    /// Its account-blocks that wait for the chain.
    pub(crate) deferred_txs: DeferredTxs,
}

impl Peer {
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
            head: RwLock::with_rank(Head::default(), lock_rank::L6),
            known_txs: Mutex::with_rank(LruMap::new(MAX_KNOWN_TXS), lock_rank::L6),
            known_blocks: Mutex::with_rank(LruMap::new(MAX_KNOWN_BLOCKS), lock_rank::L6),
            budget: Mutex::with_rank(Some(budget), lock_rank::L6),
            broadcasts: Some(Arc::new(BroadcastQueue::new(
                MAX_QUEUED_BROADCASTS,
                MAX_QUEUED_BROADCAST_BYTES,
            ))),
            deferred_txs: DeferredTxs::new(),
        }
    }

    /// Completes once the connection is closed, if it can tell.
    pub(crate) async fn until_closed(&self) {
        match self.closed {
            Some(ref closed) => closed.cancelled().await,
            None => std::future::pending().await,
        }
    }

    pub fn set_request_budget(&self, budget: Option<Arc<RequestBudget>>) {
        *self.budget.lock() = budget;
    }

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

    pub fn head(&self) -> Hash {
        self.head.read().hash
    }

    /// Records a momentum the peer is known to hold as its head, unless it is known to hold a
    /// higher one (`SetHead`).
    pub fn advance_head(&self, hash: Hash, height: u64) {
        let mut head = self.head.write();
        if height >= head.height {
            (head.hash, head.height) = (hash, height);
        }
    }

    /// Records a momentum the peer passed on (`SetRelayed`).
    ///
    /// go-zenon up to v0.0.10 forwards a momentum before importing it, checking only that it holds
    /// the parent. So the peer holds the parent, which becomes its head, but it need not hold the
    /// momentum itself, or ever accept it.
    pub fn set_relayed(&self, momentum: &Momentum) {
        let height = momentum.height;
        let Some(parent) = height.checked_sub(1) else {
            return;
        };
        let mut head = self.head.write();
        if head.relayed.is_none_or(|last| height >= last.height) {
            head.relayed = Some(RelayedMomentum {
                hash: momentum.hash,
                height,
                unimported: head
                    .relayed
                    .is_some_and(|last| last.unimported && last.height == height),
            });
        }
        if parent > head.height {
            (head.hash, head.height) = (momentum.previous_hash, parent);
        }
    }

    /// Records that a momentum of this height that the peer passed on was not imported, unless it
    /// passed on a higher one since (`SetRelayedUnimported`).
    pub fn set_relayed_unimported(&self, height: u64) {
        let mut head = self.head.write();
        if let Some(relayed) = head.relayed.as_mut().filter(|r| r.height == height) {
            relayed.unimported = true;
        }
    }

    /// The height the peer is known to hold.
    pub fn td(&self) -> u64 {
        self.head.read().height
    }

    #[cfg(test)]
    pub(crate) fn set_td(&self, td: u64) {
        self.head.write().height = td;
    }

    pub fn mark_block(&self, hash: Hash) {
        self.known_blocks.lock().put(hash, ());
    }

    pub fn mark_transaction(&self, hash: Hash) {
        self.known_txs.lock().put(hash, ());
    }

    pub fn knows_block(&self, hash: &Hash) -> bool {
        self.known_blocks.lock().contains(hash)
    }

    pub fn knows_tx(&self, hash: &Hash) -> bool {
        self.known_txs.lock().contains(hash)
    }

    /// Makes [`Self::knows_tx`] say no again (`ForgetKnownTx`).
    pub fn forget_transaction(&self, hash: &Hash) {
        self.known_txs.lock().pop(hash);
    }

    pub async fn send_block_hashes(&self, hashes: &[Hash]) -> Result<(), ProtocolError> {
        let payload = encode_hash_list(hashes);
        self.rw
            .write_msg(Msg::from_bytes(BLOCK_HASHES_MSG, payload))
            .await
            .map_err(ProtocolError::from)
    }

    /// Sends an encoded `BlocksMsg`.
    pub async fn send_blocks(&self, payload: Vec<u8>) -> Result<(), ProtocolError> {
        self.rw
            .write_msg(Msg::from_bytes(BLOCKS_MSG, payload))
            .await
            .map_err(ProtocolError::from)
    }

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

    /// Queues the message `m` with the account-blocks `hashes`. The peer only counts as knowing
    /// them if there is room for it (`EnqueueTx`).
    pub fn queue_transactions(&self, hashes: &[Hash], m: BroadcastMsg) -> EnqueueResult {
        self.queue_transactions_with(hashes, |queue| queue.enqueue(m))
    }

    /// The same if the peer has little else to read. Reports whether the message is queued.
    pub(crate) fn offer_transactions(&self, hashes: &[Hash], m: BroadcastMsg) -> bool {
        let queued = self.queue_transactions_with(hashes, |queue| queue.enqueue_if_idle(m));
        queued == EnqueueResult::Enqueued
    }

    fn queue_transactions_with(
        &self,
        hashes: &[Hash],
        enqueue: impl FnOnce(&BroadcastQueue) -> EnqueueResult,
    ) -> EnqueueResult {
        let r = match self.broadcasts.as_ref() {
            Some(q) => enqueue(q),
            None => EnqueueResult::QueueClosed,
        };
        if r == EnqueueResult::Enqueued {
            let mut known = self.known_txs.lock();
            for &hash in hashes {
                known.put(hash, ());
            }
        }
        r
    }

    pub async fn request_hashes_from_number(
        &self,
        from: u64,
        count: usize,
    ) -> Result<(), ProtocolError> {
        zdebug!(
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
        self.rw
            .write_msg(Msg::from_bytes(
                GET_BLOCK_HASHES_FROM_NUMBER_MSG,
                req.rlp_encode(),
            ))
            .await
            .map_err(ProtocolError::from)
    }

    pub async fn request_blocks(&self, mut hashes: &[Hash]) -> Result<(), ProtocolError> {
        zdebug!(
            target: targets::PROTOCOL,
            peer_id = %self.id,
            num_blocks = hashes.len(),
            "fetching"
        );
        while hashes.len() > MAX_BLOCK_FETCH {
            let payload = encode_hash_list(&hashes[..MAX_BLOCK_FETCH]);
            self.rw
                .write_msg(Msg::from_bytes(GET_BLOCKS_MSG, payload))
                .await
                .map_err(ProtocolError::from)?;
            hashes = &hashes[MAX_BLOCK_FETCH..];
        }
        let payload = encode_hash_list(hashes);
        self.rw
            .write_msg(Msg::from_bytes(GET_BLOCKS_MSG, payload))
            .await
            .map_err(ProtocolError::from)
    }

    /// Sends our status and takes the peer's, both within [`STATUS_TIMEOUT`] (`exchangeStatus`).
    /// The peer's is judged once ours is out, so a peer that is refused has our status too.
    pub async fn handshake(&self, td: u64, head: Hash, genesis: Hash) -> Result<(), ProtocolError> {
        let ended = |reason, what: String| {
            ProtocolError::wrap(P2pError::Disc(reason).into(), format!("handshake: {what}"))
        };
        let own = StatusData {
            protocol_version: self.version as u32,
            network_id: self.network as u32,
            td,
            current_block: head,
            genesis_block: genesis,
        };
        let send = async {
            self.rw
                .write_msg(Msg::from_bytes(STATUS_MSG, own.rlp_encode()))
                .await
                .map_err(|err| ended(DiscReason::NETWORK_ERROR, format!("send status: {err}")))
        };
        let receive = async {
            let mut msg = self.rw.read_msg().await.map_err(|err| {
                let reason = match err {
                    P2pError::Disc(reason) => reason,
                    _ => DiscReason::PROTOCOL_ERROR,
                };
                ended(reason, format!("receive status: {err}"))
            })?;
            if msg.code != STATUS_MSG {
                return Err(err_resp(
                    ErrCode::NoStatusMsg,
                    format!("first msg has code {:x} (!= {:x})", msg.code, STATUS_MSG),
                ));
            }
            if (msg.size as usize) > PROTOCOL_MAX_MSG_SIZE {
                return Err(err_resp(
                    ErrCode::MsgTooLarge,
                    format!("{} > {}", msg.size, PROTOCOL_MAX_MSG_SIZE),
                ));
            }
            let raw = msg.read_all();
            StatusData::rlp_decode(&raw)
                .map_err(|err| err_resp(ErrCode::Decode, format!("msg {msg}: {err}")))
        };
        let ((), status) = timeout(STATUS_TIMEOUT, async { tokio::try_join!(send, receive) })
            .await
            .map_err(|_| ended(DiscReason::READ_TIMEOUT, "timed out".into()))??;

        if status.protocol_version != own.protocol_version {
            return Err(err_resp(
                ErrCode::ProtocolVersionMismatch,
                format!("{} (!= {})", status.protocol_version, own.protocol_version),
            ));
        }
        if status.network_id != own.network_id {
            return Err(err_resp(
                ErrCode::NetworkIdMismatch,
                format!("{} (!= {})", status.network_id, own.network_id),
            ));
        }
        if own.genesis_block != Hash::ZERO && status.genesis_block != own.genesis_block {
            return Err(err_resp(
                ErrCode::GenesisBlockMismatch,
                format!("{} (!= {})", status.genesis_block, own.genesis_block),
            ));
        }
        {
            let mut head = self.head.write();
            (head.hash, head.height) = (status.current_block, status.td);
        }
        Ok(())
    }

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

impl SyncPeer for Peer {
    fn id(&self) -> &str {
        &self.id
    }

    fn height(&self) -> u64 {
        self.td()
    }

    fn held_and_relayed(&self) -> (u64, Option<RelayedMomentum>) {
        let head = self.head.read();
        (head.height, head.relayed)
    }

    fn request_hashes(&self, from: u64, count: usize) -> BoxFuture<'_, Result<(), ProtocolError>> {
        Box::pin(self.request_hashes_from_number(from, count))
    }

    fn request_blocks(&self, hashes: Vec<Hash>) -> BoxFuture<'_, Result<(), ProtocolError>> {
        Box::pin(async move { Peer::request_blocks(self, &hashes).await })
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

/// Active peers currently participating in the sub-protocol (`protocol.peerSet`, C6 `RandomState`).
pub struct PeerSet {
    peers: RwLock<HashMap<String, Arc<Peer>, RandomState>>,
}

impl Default for PeerSet {
    fn default() -> Self {
        Self::new()
    }
}

impl PeerSet {
    pub fn new() -> Self {
        Self {
            peers: RwLock::with_rank(HashMap::with_hasher(RandomState::new()), lock_rank::L5),
        }
    }

    pub fn register(&self, p: Arc<Peer>) -> Result<(), ProtocolError> {
        let mut peers = self.peers.write();
        if peers.contains_key(&p.id) {
            return Err(ProtocolError::AlreadyRegistered);
        }
        peers.insert(p.id.clone(), p);
        Ok(())
    }

    pub fn unregister(&self, id: &str) -> Result<(), ProtocolError> {
        if self.peers.write().remove(id).is_none() {
            return Err(ProtocolError::NotRegistered);
        }
        Ok(())
    }

    pub fn peer(&self, id: &str) -> Option<Arc<Peer>> {
        self.peers.read().get(id).cloned()
    }

    pub fn len(&self) -> usize {
        self.peers.read().len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn peers_without_block(&self, hash: Hash) -> Vec<Arc<Peer>> {
        let mut list = {
            let peers = self.peers.read();
            let mut list = Vec::with_capacity(peers.len());
            for p in peers.values() {
                if !p.knows_block(&hash) {
                    list.push(Arc::clone(p));
                }
            }
            list
        };
        let mut rng = WyRand::from_entropy();
        rng.shuffle(&mut list);
        list
    }

    pub fn all(&self) -> Vec<Arc<Peer>> {
        self.peers.read().values().cloned().collect()
    }
}

/// How many of `peers` peers get a new momentum in full; the others only hear of it
/// (`MomentumBroadcastFanout`).
pub(crate) fn broadcast_fanout(peers: usize) -> usize {
    match peers.checked_sub(10) {
        Some(more) => 10 + more.isqrt(),
        None => peers,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use zenon_p2p::discover::NodeId;
    use zenon_p2p::{BoxFuture, Cap, DiscReason, MsgReader, MsgWriter, P2pError, RemoteAddr};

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

    /// `TestProtocolPeerSetRelayed`: a peer that passed on a momentum holds the parent.
    #[test]
    fn passing_on_a_momentum_moves_the_head_to_its_parent() {
        let p = Peer::new(1, 1, Arc::new(StubPeer(NodeId([0; 64]))), Arc::new(PlainRw));
        let hash = |n: u64| Hash::new(&n.to_be_bytes());
        let relay = |height, own, previous| {
            p.set_relayed(&Momentum {
                height,
                hash: hash(own),
                previous_hash: hash(previous),
                ..Momentum::default()
            });
        };
        let expect = |head: u64, last: Option<(u64, u64, bool)>, what: &str| {
            assert_eq!((p.head(), p.td()), (hash(head), head), "{what}");
            let last = last.map(|(own, height, unimported)| RelayedMomentum {
                hash: hash(own),
                height,
                unimported,
            });
            assert_eq!(p.held_and_relayed(), (head, last), "{what}");
        };
        p.advance_head(hash(5), 5);
        relay(0, 9, 0);
        expect(5, None, "height 0");
        relay(6, 6, 50);
        expect(5, Some((6, 6, false)), "child of the head");
        relay(9, 9, 8);
        expect(8, Some((9, 9, false)), "gap");
        relay(3, 3, 2);
        expect(8, Some((9, 9, false)), "older momentum");

        p.set_relayed_unimported(8);
        expect(8, Some((9, 9, false)), "another height was not imported");
        p.set_relayed_unimported(9);
        expect(8, Some((9, 9, true)), "not imported");
        relay(9, 99, 8);
        expect(8, Some((99, 9, true)), "another one of the same height");
        relay(10, 10, 9);
        expect(9, Some((10, 10, false)), "a higher one");
    }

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
