//! Protocol-level peer wrapper and peer set (`protocol/peer.go`).
//!
//! Uses `std::collections::hash_map::RandomState` (SipHash-1-3, C6) on `PeerSet`, `known_txs`,
//! and `known_blocks` (`LruMap`), `zenon_common::{cancel, sync, rand, logs}`, and zero third-party
//! crates beyond `tokio`.

use std::collections::hash_map::RandomState;
use std::collections::HashMap;
use std::fmt;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use zenon_common::cancel::CancellationToken;
use zenon_common::logs::targets;
use zenon_common::lru::LruMap;
use zenon_common::rand::WyRand;
use zenon_common::sync::{lock_rank, Mutex, RwLock};
use zenon_common::types::Hash;
use zenon_common::zinfo;
use zenon_nom::{
    encode_account_blocks, encode_detailed_momentums, AccountBlock, DetailedMomentum, Momentum,
};
use zenon_p2p::{Msg, MsgReadWriter, Peer as P2pPeer};

use crate::downloader::{MAX_BLOCK_FETCH, MAX_HASH_FETCH};
use crate::error::ProtocolError;
use crate::peer_broadcast::{
    BroadcastMsg, BroadcastQueue, EnqueueResult, MAX_QUEUED_BROADCASTS, MAX_QUEUED_BROADCAST_BYTES,
};
use crate::protocol::{
    encode_hash_list, ErrCode, GetBlockHashesData, GetBlockHashesFromNumberData, StatusData,
    BLOCKS_MSG, BLOCK_HASHES_MSG, GET_BLOCKS_MSG, GET_BLOCK_HASHES_FROM_NUMBER_MSG,
    GET_BLOCK_HASHES_MSG, PROTOCOL_MAX_MSG_SIZE, STATUS_MSG, TX_MSG,
};
use crate::request_budget::{err_resp, RequestBudget};

/// Maximum transaction hashes kept in a peer's known list (`maxKnownTxs`).
pub const MAX_KNOWN_TXS: usize = 32768;
/// Maximum block hashes kept in a peer's known list (`maxKnownBlocks`).
pub const MAX_KNOWN_BLOCKS: usize = 1024;

pub(crate) fn ensure_momentum_wire_cache(m: &mut Momentum) {
    m.ensure_cache();
}

/// Protocol-layer peer state (`protocol.peer`).
///
/// Lock order (`OWNERSHIP.tsv`): `PeerSet.inner` (`L5`) -> `{Peer.head_td, Peer.known_*}` (`L6`).
pub struct Peer {
    pub p2p: Arc<dyn P2pPeer>,
    pub rw: Arc<dyn MsgReadWriter>,
    pub closed: Option<CancellationToken>,
    pub version: u64,
    pub network: u64,
    pub id: String,
    pub(crate) turn: AtomicU64,
    head_td: RwLock<(Hash, u64)>,
    known_txs: Mutex<LruMap<Hash, ()>>,
    known_blocks: Mutex<LruMap<Hash, ()>>,
    budget: Mutex<Option<Arc<RequestBudget>>>,
    pub(crate) broadcasts: Option<Arc<BroadcastQueue>>,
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
            turn: AtomicU64::new(0),
            head_td: RwLock::with_rank((Hash::ZERO, 0), lock_rank::L6),
            known_txs: Mutex::with_rank(LruMap::new(MAX_KNOWN_TXS), lock_rank::L6),
            known_blocks: Mutex::with_rank(LruMap::new(MAX_KNOWN_BLOCKS), lock_rank::L6),
            budget: Mutex::with_rank(Some(budget), lock_rank::L6),
            broadcasts: Some(Arc::new(BroadcastQueue::new(
                MAX_QUEUED_BROADCASTS,
                MAX_QUEUED_BROADCAST_BYTES,
            ))),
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
        self.head_td.read().0
    }

    /// Records a momentum the peer is known to have as its advertised head, unless
    /// it advertised a higher one (`SetHead`).
    pub fn advance_head(&self, hash: Hash, height: u64) {
        let mut head = self.head_td.write();
        if height >= head.1 {
            *head = (hash, height);
        }
    }

    pub fn td(&self) -> u64 {
        self.head_td.read().1
    }

    #[cfg(test)]
    pub(crate) fn set_td(&self, td: u64) {
        self.head_td.write().1 = td;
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

    pub async fn send_transactions(&self, txs: &[AccountBlock]) -> Result<(), ProtocolError> {
        {
            let mut known = self.known_txs.lock();
            for tx in txs {
                known.put(tx.hash, ());
            }
        }
        let payload = encode_account_blocks(txs).map_err(|e| ProtocolError::msg(e.to_string()))?;
        let size = u32::try_from(payload.len())
            .map_err(|_| ProtocolError::msg("encoded TxMsg exceeds u32::MAX"))?;
        self.rw
            .write_msg(Msg::with_declared_size(TX_MSG, size, payload))
            .await
            .map_err(ProtocolError::from)
    }

    pub async fn send_block_hashes(&self, hashes: &[Hash]) -> Result<(), ProtocolError> {
        let payload = encode_hash_list(hashes);
        self.rw
            .write_msg(Msg::from_bytes(BLOCK_HASHES_MSG, payload))
            .await
            .map_err(ProtocolError::from)
    }

    pub async fn send_blocks(&self, blocks: &[Arc<DetailedMomentum>]) -> Result<(), ProtocolError> {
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
        let payload = encode_detailed_momentums(&wire_blocks)
            .map_err(|e| ProtocolError::msg(e.to_string()))?;
        let size = u32::try_from(payload.len())
            .map_err(|_| ProtocolError::msg("encoded BlocksMsg exceeds u32::MAX"))?;
        self.rw
            .write_msg(Msg::with_declared_size(BLOCKS_MSG, size, payload))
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

    pub async fn request_hashes(&self, from: Hash) -> Result<(), ProtocolError> {
        let b = from.as_bytes();
        zinfo!(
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
        self.rw
            .write_msg(Msg::from_bytes(GET_BLOCK_HASHES_MSG, req.rlp_encode()))
            .await
            .map_err(ProtocolError::from)
    }

    pub async fn request_hashes_from_number(
        &self,
        from: u64,
        count: usize,
    ) -> Result<(), ProtocolError> {
        zinfo!(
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
        zinfo!(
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

    pub async fn handshake(&self, td: u64, head: Hash, genesis: Hash) -> Result<(), ProtocolError> {
        let rw = Arc::clone(&self.rw);
        let own = StatusData {
            protocol_version: self.version as u32,
            network_id: self.network as u32,
            td,
            current_block: head,
            genesis_block: genesis,
        };
        let send_task = tokio::spawn(async move {
            rw.write_msg(Msg::from_bytes(STATUS_MSG, own.rlp_encode()))
                .await
                .map_err(ProtocolError::from)
        });

        let mut msg = match self.rw.read_msg().await {
            Ok(m) => m,
            Err(err) => {
                send_task.abort();
                return Err(ProtocolError::from(err));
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
        let raw = msg.read_all();
        let status = match StatusData::rlp_decode(&raw) {
            Ok(s) => s,
            Err(err) => {
                send_task.abort();
                return Err(err_resp(ErrCode::Decode, format!("msg {msg}: {err}")));
            }
        };
        let mismatch = if status.protocol_version != own.protocol_version {
            Some((
                ErrCode::ProtocolVersionMismatch,
                format!("{} (!= {})", status.protocol_version, own.protocol_version),
            ))
        } else if status.network_id != own.network_id {
            Some((
                ErrCode::NetworkIdMismatch,
                format!("{} (!= {})", status.network_id, own.network_id),
            ))
        } else if own.genesis_block != Hash::ZERO && status.genesis_block != own.genesis_block {
            Some((
                ErrCode::GenesisBlockMismatch,
                format!("{} (!= {})", status.genesis_block, own.genesis_block),
            ))
        } else {
            None
        };
        if let Some((code, detail)) = mismatch {
            send_task.abort();
            return Err(err_resp(code, detail));
        }

        {
            let mut ht = self.head_td.write();
            ht.0 = status.current_block;
            ht.1 = status.td;
        }
        match send_task.await {
            Ok(res) => res,
            Err(join_err) => Err(ProtocolError::msg(format!(
                "handshake send panicked: {join_err}"
            ))),
        }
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
    peers: HashMap<String, Arc<Peer>, RandomState>,
    turns: u64,
}

/// Active peers currently participating in the sub-protocol (`protocol.peerSet`, C6 `RandomState`).
pub struct PeerSet {
    inner: RwLock<PeerSetInner>,
}

impl Default for PeerSet {
    fn default() -> Self {
        Self::new()
    }
}

impl PeerSet {
    pub fn new() -> Self {
        Self {
            inner: RwLock::with_rank(
                PeerSetInner {
                    peers: HashMap::with_hasher(RandomState::new()),
                    turns: 0,
                },
                lock_rank::L5,
            ),
        }
    }

    pub fn register(&self, p: Arc<Peer>) -> Result<(), ProtocolError> {
        let mut inner = self.inner.write();
        if inner.peers.contains_key(&p.id) {
            return Err(ProtocolError::AlreadyRegistered);
        }
        inner.turns += 1;
        p.turn.store(inner.turns, Ordering::SeqCst);
        inner.peers.insert(p.id.clone(), p);
        Ok(())
    }

    pub fn unregister(&self, id: &str) -> Result<(), ProtocolError> {
        let mut inner = self.inner.write();
        if inner.peers.remove(id).is_none() {
            return Err(ProtocolError::NotRegistered);
        }
        Ok(())
    }

    pub fn peer(&self, id: &str) -> Option<Arc<Peer>> {
        self.inner.read().peers.get(id).cloned()
    }

    pub fn len(&self) -> usize {
        self.inner.read().peers.len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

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
        let mut rng = WyRand::from_entropy();
        rng.shuffle(&mut list);
        list
    }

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

    pub fn best_peer(&self) -> Option<Arc<Peer>> {
        self.best_peer_where(|_| true)
    }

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

    pub fn mark_turn(&self, p: &Arc<Peer>) {
        let mut inner = self.inner.write();
        if let Some(cur) = inner.peers.get(&p.id) {
            if Arc::ptr_eq(cur, p) {
                inner.turns += 1;
                p.turn.store(inner.turns, Ordering::SeqCst);
            }
        }
    }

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
