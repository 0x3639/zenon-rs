//! Subprotocol manager, streaming RLP `GetBlocksMsg` gatherer, message
//! dispatcher, peer admission/quarantine, and broadcast fan-out
//! (`protocol/handler.go`).

use std::collections::hash_map::RandomState;
use std::collections::HashSet;
use std::sync::Arc;

use zenon_common::rlp::RlpError;
use zenon_common::types::Hash;
use zenon_nom::{encode_detailed_momentum, DetailedMomentum};

use crate::downloader::MAX_BLOCK_FETCH;
use crate::error::ProtocolError;
use crate::protocol::{ErrCode, MAX_BLOCKS_REQUEST, SOFT_RESPONSE_LIMIT};
use crate::request_budget::{err_resp, RequestBudget};

/// Lazy streaming RLP reader over an outer RLP list of 32-byte [`Hash`] items.
#[derive(Debug)]
pub struct RlpListStream<'a> {
    buf: &'a [u8],
    list_remaining: usize,
}

impl<'a> RlpListStream<'a> {
    /// Opens an RLP list from `payload`, enforcing `input_limit` (when non-zero)
    /// just like `go-ethereum/rlp.NewStream(r, uint64(msg.Size))` followed by `Stream.List()`.
    pub fn open(payload: &'a [u8], input_limit: usize) -> Result<Self, RlpError> {
        let data = if input_limit > 0 {
            &payload[..payload.len().min(input_limit)]
        } else {
            payload
        };
        if data.is_empty() {
            return Err(RlpError::UnexpectedEof);
        }
        let b0 = data[0];
        if b0 < 0xc0 {
            return Err(RlpError::ExpectedList);
        }
        let (header_len, list_len_u64) = if b0 <= 0xf7 {
            (1usize, (b0 - 0xc0) as u64)
        } else {
            let len_of_len = (b0 - 0xf7) as usize;
            if data.len() < 1 + len_of_len {
                return Err(RlpError::UnexpectedEof);
            }
            if data[1] == 0 {
                return Err(RlpError::NonCanonicalLength);
            }
            let mut len = 0u64;
            for &b in &data[1..1 + len_of_len] {
                len = (len << 8) | (b as u64);
            }
            if len < 56 {
                return Err(RlpError::NonCanonicalLength);
            }
            (1 + len_of_len, len)
        };
        if input_limit > 0 && list_len_u64 > (input_limit.saturating_sub(header_len)) as u64 {
            return Err(RlpError::UnexpectedEof);
        }
        let list_remaining = usize::try_from(list_len_u64).map_err(|_| RlpError::UnexpectedEof)?;
        Ok(Self {
            buf: &data[header_len..],
            list_remaining,
        })
    }

    /// Decodes the next 32-byte [`Hash`] element from the list.
    pub fn next_hash(&mut self) -> Result<Option<Hash>, RlpError> {
        if self.list_remaining == 0 {
            return Ok(None);
        }
        if self.buf.is_empty() {
            return Err(RlpError::UnexpectedEof);
        }
        let b0 = self.buf[0];
        if b0 >= 0xc0 {
            return Err(RlpError::ExpectedString);
        }
        if b0 != 0xa0 {
            return Err(RlpError::InvalidLength {
                expected: 32,
                got: usize::from(b0.saturating_sub(0x80)),
            });
        }
        const ITEM_LEN: usize = 33;
        if self.list_remaining < ITEM_LEN {
            return Err(RlpError::InvalidLength {
                expected: ITEM_LEN,
                got: self.list_remaining,
            });
        }
        if self.buf.len() < ITEM_LEN {
            return Err(RlpError::UnexpectedEof);
        }
        let hash =
            Hash::from_bytes(&self.buf[1..ITEM_LEN]).map_err(|_| RlpError::InvalidLength {
                expected: 32,
                got: 0,
            })?;
        self.buf = &self.buf[ITEM_LEN..];
        self.list_remaining -= ITEM_LEN;
        Ok(Some(hash))
    }
}

/// Reads hashes lazily from a `GetBlocksMsg` list stream, deduplicates them,
/// and collects blocks until the count or soft reply-size limit is reached
/// (`gatherBlocksForReply`).
pub async fn gather_blocks_for_reply<F>(
    stream: &mut RlpListStream<'_>,
    get_block: F,
) -> (Vec<Arc<DetailedMomentum>>, usize, Option<ProtocolError>)
where
    F: FnMut(Hash) -> Option<Arc<DetailedMomentum>>,
{
    let (blocks, hash_count, _reply_size, err) =
        gather_blocks_for_reply_budgeted(stream, get_block, None).await;
    (blocks, hash_count, err)
}

/// Like [`gather_blocks_for_reply`], charging the peer's request budget (`8x` miss penalty).
pub async fn gather_blocks_for_reply_budgeted<F>(
    stream: &mut RlpListStream<'_>,
    mut get_block: F,
    budget: Option<&RequestBudget>,
) -> (
    Vec<Arc<DetailedMomentum>>,
    usize,
    usize,
    Option<ProtocolError>,
)
where
    F: FnMut(Hash) -> Option<Arc<DetailedMomentum>>,
{
    let mut blocks = Vec::new();
    let mut hash_count = 0usize;
    let mut reply_size = 0usize;
    let mut seen: HashSet<Hash, RandomState> = HashSet::with_hasher(RandomState::new());

    loop {
        if hash_count >= MAX_BLOCKS_REQUEST {
            break;
        }
        let hash = match stream.next_hash() {
            Ok(Some(h)) => h,
            Ok(None) => break,
            Err(derr) => {
                return (
                    Vec::new(),
                    hash_count,
                    0,
                    Some(err_resp(ErrCode::Decode, format!("getBlocks: {derr}"))),
                );
            }
        };
        hash_count += 1;

        if !seen.insert(hash) {
            continue;
        }

        if let Some(b) = budget {
            if let Err(err) = b.admit_lookups(1.0).await {
                return (Vec::new(), hash_count, 0, Some(err));
            }
        }
        let Some(block) = get_block(hash) else {
            if let Some(b) = budget {
                if let Err(err) = b.charge_miss().await {
                    return (Vec::new(), hash_count, 0, Some(err));
                }
            }
            continue;
        };
        let Ok(encoded) = encode_detailed_momentum(&block) else {
            continue;
        };
        reply_size = reply_size.saturating_add(encoded.len());
        blocks.push(block);
        if reply_size > SOFT_RESPONSE_LIMIT {
            break;
        }
        if blocks.len() >= MAX_BLOCK_FETCH {
            break;
        }
    }
    (blocks, hash_count, reply_size, None)
}

mod integrated {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Weak};

    use tokio::sync::mpsc;
    use tokio::task::JoinHandle;
    use zenon_common::cancel::CancellationToken;
    use zenon_common::logs::targets;
    use zenon_common::rlp::{decode_header, RlpError};
    use zenon_common::sync::{lock_rank, Mutex};
    use zenon_common::types::HASH_SIZE;
    use zenon_common::{zdebug, zerror, zinfo};
    use zenon_nom::{
        decode_account_blocks, decode_detailed_momentum, decode_detailed_momentums,
        encode_account_blocks, encode_detailed_momentum, AccountBlock, DetailedMomentum,
    };
    use zenon_p2p::{DiscReason, Msg, MsgReadWriter, P2pError, Peer as P2pPeer, Protocol};

    use crate::clock::{
        process_exit_fatal_handler, tokio_now, FatalHandler, LocalTaskTracker, NowFn,
    };
    use crate::downloader::{
        AbsoluteHashFetcherFn, BlockFetcherFn, Config as DownloaderConfig, Downloader,
        RelativeHashFetcherFn, MAX_HASH_FETCH,
    };
    use crate::error::ProtocolError;
    use crate::fetcher::{Fetcher, FetcherConfig};
    use crate::interfaces::{ChainBridge, ChainManager, SyncInfo, SyncState, TxPool};
    use crate::peer::{ensure_momentum_wire_cache, Peer, PeerSet};
    use crate::peer_broadcast::{BroadcastMsg, EnqueueResult};
    use crate::pipeline::{PreverifyPool, DEFAULT_VK_CACHE_CAP};
    use crate::protocol::{
        decode_hash_list, encode_hash_list, ErrCode, GetBlockHashesData,
        GetBlockHashesFromNumberData, BLOCKS_MSG, BLOCK_HASHES_MSG, GET_BLOCKS_MSG,
        GET_BLOCK_HASHES_FROM_NUMBER_MSG, GET_BLOCK_HASHES_MSG, NEW_BLOCK_HASHES_MSG,
        NEW_BLOCK_MSG, PROTOCOL_LENGTHS, PROTOCOL_MAX_MSG_SIZE, PROTOCOL_VERSIONS, STATUS_MSG,
        TX_MSG,
    };
    use crate::quarantine::{PeerQuarantine, PEER_QUARANTINE_CAP, PEER_QUARANTINE_PERIOD};
    use crate::readiness::ProducerProgress;
    use crate::request_budget::err_resp;
    use crate::sync::{SyncSession, TxSync, UNPRODUCTIVE_PEER_BACKOFF};

    use super::{gather_blocks_for_reply_budgeted, RlpListStream};

    /// Slices the exact first top-level RLP item (string or list) from `raw`,
    /// ignoring any trailing bytes after it (matching Go's `rlp.Stream` / `msg.Decode`).
    fn first_rlp_item(raw: &[u8]) -> Result<&[u8], RlpError> {
        let mut cursor = raw;
        let header = decode_header(&mut cursor)?;
        let header_len = raw.len() - cursor.len();
        let total_len = header_len
            .checked_add(header.payload_len)
            .ok_or(RlpError::UnexpectedEof)?;
        if total_len > raw.len() {
            return Err(RlpError::UnexpectedEof);
        }
        Ok(&raw[..total_len])
    }

    struct PeerTeardownGuard<'a> {
        pm: &'a ProtocolManager,
        peer: Arc<Peer>,
        disarmed: bool,
    }

    impl<'a> PeerTeardownGuard<'a> {
        fn new(pm: &'a ProtocolManager, peer: Arc<Peer>) -> Self {
            Self {
                pm,
                peer,
                disarmed: false,
            }
        }

        async fn finish(mut self) {
            self.disarmed = true;
            self.pm.remove_peer(&self.peer.id);
            self.peer.stop_broadcast().await;
        }
    }

    impl Drop for PeerTeardownGuard<'_> {
        fn drop(&mut self) {
            if !self.disarmed {
                self.pm.remove_peer(&self.peer.id);
                self.peer.cancel_broadcast_sync();
            }
        }
    }

    struct LoopChannels {
        new_peer_rx: Option<mpsc::Receiver<Arc<Peer>>>,
        sync_req_rx: Option<mpsc::Receiver<()>>,
        txsync_rx: Option<mpsc::Receiver<TxSync>>,
        handles: Vec<JoinHandle<()>>,
    }

    /// Drives the eth/61 Zenon subprotocol on top of the p2p server (`protocol.ProtocolManager`).
    pub struct ProtocolManager {
        pub(crate) min_peers: usize,
        pub(crate) txpool: Arc<dyn TxPool>,
        pub(crate) chainman: Arc<dyn ChainManager>,
        pub(crate) downloader: Arc<Downloader>,
        pub(crate) fetcher: Arc<Fetcher>,
        pub(crate) peers: Arc<PeerSet>,
        pub(crate) quarantine: Arc<PeerQuarantine>,
        pub(crate) unproductive: Arc<PeerQuarantine>,
        pub(crate) prefer_waiting: AtomicBool,
        pub(crate) session: SyncSession,
        pub(crate) admission: Mutex<()>,
        pub(crate) progress: Arc<ProducerProgress>,
        pub sub_protocols: Vec<Protocol>,
        pub(crate) new_peer_tx: mpsc::Sender<Arc<Peer>>,
        pub(crate) sync_req_tx: mpsc::Sender<()>,
        pub(crate) txsync_tx: mpsc::Sender<TxSync>,
        pub(crate) quit_sync: CancellationToken,
        pub(crate) preverify_pool: Mutex<Option<PreverifyPool>>,
        loops: Mutex<LoopChannels>,
        stop_mu: tokio::sync::Mutex<bool>,
        quit: AtomicBool,
        tx_tracker: LocalTaskTracker,
        fatal: FatalHandler,
    }

    impl ProtocolManager {
        pub fn new(min_peers: usize, network_id: u64, bridge: Arc<dyn ChainBridge>) -> Arc<Self> {
            Self::new_with_clock_and_fatal(
                min_peers,
                network_id,
                bridge,
                tokio_now(),
                process_exit_fatal_handler(),
            )
        }

        pub fn new_with_clock(
            min_peers: usize,
            network_id: u64,
            bridge: Arc<dyn ChainBridge>,
            now: NowFn,
        ) -> Arc<Self> {
            Self::new_with_clock_and_fatal(
                min_peers,
                network_id,
                bridge,
                now,
                process_exit_fatal_handler(),
            )
        }

        pub fn new_with_clock_and_fatal(
            min_peers: usize,
            network_id: u64,
            bridge: Arc<dyn ChainBridge>,
            now: NowFn,
            fatal: FatalHandler,
        ) -> Arc<Self> {
            let txpool: Arc<dyn TxPool> = Arc::clone(&bridge) as Arc<dyn TxPool>;
            let chainman: Arc<dyn ChainManager> = bridge as Arc<dyn ChainManager>;

            Arc::new_cyclic(|weak: &Weak<ProtocolManager>| {
                let (new_peer_tx, new_peer_rx) = mpsc::channel(1);
                let (sync_req_tx, sync_req_rx) = mpsc::channel(1);
                let (txsync_tx, txsync_rx) = mpsc::channel(1);

                let mut sub_protocols = Vec::with_capacity(PROTOCOL_VERSIONS.len());
                for i in 0..PROTOCOL_VERSIONS.len() {
                    let version = PROTOCOL_VERSIONS[i];
                    let length = PROTOCOL_LENGTHS[i];
                    let pm_weak = Weak::clone(weak);
                    sub_protocols.push(Protocol {
                        name: "eth".to_string(),
                        version: version as u64,
                        length,
                        run: Arc::new(move |p: Arc<dyn P2pPeer>, rw: Arc<dyn MsgReadWriter>| {
                            let pm_weak = Weak::clone(&pm_weak);
                            Box::pin(async move {
                                let Some(pm) = pm_weak.upgrade() else {
                                    return Err(P2pError::other(
                                        ProtocolError::ShuttingDown.to_string(),
                                    ));
                                };
                                let peer = pm.new_peer(version as u64, network_id, p, rw);
                                pm.announce_peer(Arc::clone(&peer))
                                    .await
                                    .map_err(|e| P2pError::other(e.to_string()))?;
                                pm.handle(peer)
                                    .await
                                    .map_err(|e| P2pError::other(e.to_string()))
                            })
                        }),
                    });
                }

                let cm_has = Arc::clone(&chainman);
                let cm_get = Arc::clone(&chainman);
                let cm_head = Arc::clone(&chainman);
                let w_insert = Weak::clone(weak);
                let w_drop = Weak::clone(weak);
                let w_reject = Weak::clone(weak);

                let downloader = Downloader::with_config_and_fatal(
                    DownloaderConfig::default(),
                    Arc::new(move |h| cm_has.has_block(h)),
                    Arc::new(move |h| cm_get.get_block(h)),
                    Arc::new(move || cm_head.current_block()),
                    Arc::new(move |momentums| match w_insert.upgrade() {
                        Some(pm) => pm.insert_from_download(momentums),
                        None => (0, Some(ProtocolError::ShuttingDown)),
                    }),
                    Arc::new(move |id| {
                        if let Some(pm) = w_drop.upgrade() {
                            pm.drop_from_download(id);
                        }
                    }),
                    Some(Arc::new(move |id, err| {
                        if let Some(pm) = w_reject.upgrade() {
                            pm.reject_peer(id, &err);
                        }
                    })),
                    Arc::clone(&fatal),
                );

                let f_head = Arc::clone(&chainman);
                let f_has = Arc::clone(&chainman);
                let w_synced = Weak::clone(weak);
                let w_request = Weak::clone(weak);
                let w_import = Weak::clone(weak);
                let w_failed = Weak::clone(weak);
                let w_bcast = Weak::clone(weak);

                let fetcher = Arc::new(Fetcher::new(FetcherConfig {
                    is_synced: Arc::new(move || {
                        w_synced
                            .upgrade()
                            .is_some_and(|pm| pm.sync_info().state == SyncState::SyncDone)
                    }),
                    current_head: Arc::new(move || {
                        let head = f_head.current_block();
                        (head.hash, head.height)
                    }),
                    has_momentum: Arc::new(move |h| f_has.has_block(h)),
                    request_blocks: Arc::new(move |id, hashes| {
                        let peer = w_request.upgrade().and_then(|pm| pm.peers.peer(id));
                        Box::pin(async move {
                            match peer {
                                Some(p) => p.request_blocks(&hashes).await,
                                None => Err(ProtocolError::NotRegistered),
                            }
                        })
                    }),
                    import_block: Arc::new(move |d| match w_import.upgrade() {
                        Some(pm) => pm.import_gossiped(d),
                        None => Err(ProtocolError::ShuttingDown),
                    }),
                    import_failed: Arc::new(move |id, err| {
                        if let Some(pm) = w_failed.upgrade() {
                            pm.reject_peer(id, err);
                        }
                    }),
                    on_imported: Arc::new(move |d| {
                        if let Some(pm) = w_bcast.upgrade() {
                            pm.broadcast_momentum(d, true);
                        }
                    }),
                    fatal: Arc::clone(&fatal),
                    now: Arc::clone(&now),
                }));

                Self {
                    min_peers,
                    txpool,
                    chainman,
                    downloader,
                    fetcher,
                    peers: Arc::new(PeerSet::new()),
                    quarantine: Arc::new(PeerQuarantine::new(
                        PEER_QUARANTINE_PERIOD,
                        PEER_QUARANTINE_CAP,
                        Arc::clone(&now),
                    )),
                    unproductive: Arc::new(PeerQuarantine::new(
                        UNPRODUCTIVE_PEER_BACKOFF,
                        PEER_QUARANTINE_CAP,
                        Arc::clone(&now),
                    )),
                    prefer_waiting: AtomicBool::new(false),
                    session: SyncSession::new(),
                    admission: Mutex::with_rank((), lock_rank::L4),
                    progress: Arc::new(ProducerProgress::new(now)),
                    sub_protocols,
                    new_peer_tx,
                    sync_req_tx,
                    txsync_tx,
                    quit_sync: CancellationToken::new(),
                    preverify_pool: Mutex::with_rank(None, lock_rank::L6),
                    loops: Mutex::with_rank(
                        LoopChannels {
                            new_peer_rx: Some(new_peer_rx),
                            sync_req_rx: Some(sync_req_rx),
                            txsync_rx: Some(txsync_rx),
                            handles: Vec::new(),
                        },
                        lock_rank::L5,
                    ),
                    stop_mu: tokio::sync::Mutex::new(false),
                    quit: AtomicBool::new(false),
                    tx_tracker: LocalTaskTracker::new(),
                    fatal,
                }
            })
        }

        /// Downloader's import-failure hook (`rejectPeer`).
        ///
        /// Quarantines `id` for BOTH [`ProtocolError::SideChainRejected`] AND C3
        /// [`ProtocolError::UncommittedBody`], while NEVER quarantining on `VmRunPanic`,
        /// `ImportDeferred`, `Batch*`, or store errors.
        pub fn reject_peer(&self, id: &str, err: &ProtocolError) {
            if !err.quarantines_peer() {
                return;
            }
            let Some((momentum, cause)) = err.quarantine_reason() else {
                return;
            };
            let peer = {
                let _guard = self.admission.lock();
                self.quarantine.add(id);
                self.unregister_locked(id)
            };
            zinfo!(
                target: targets::PROTOCOL,
                peer_id = id,
                momentum_identifier = ?momentum,
                reason = %cause,
                period = ?PEER_QUARANTINE_PERIOD,
                "quarantining peer after rejected side-chain"
            );
            if let Some(peer) = peer {
                peer.p2p.disconnect(DiscReason::USELESS_PEER);
            }
        }

        pub fn report_import_failure(&self, id: &str, err: &ProtocolError) {
            self.reject_peer(id, err);
        }

        pub fn quarantined(&self, id: &str) -> bool {
            self.quarantine.active(id)
        }

        pub fn drop_from_download(&self, id: &str) {
            self.session.dropped(id);
            self.remove_peer(id);
        }

        pub fn remove_peer(&self, id: &str) {
            let peer = {
                let _guard = self.admission.lock();
                self.unregister_locked(id)
            };
            let Some(peer) = peer else {
                return;
            };
            zdebug!(target: targets::PROTOCOL, peer_id = id, "removing peer");
            peer.p2p.disconnect(DiscReason::USELESS_PEER);
        }

        fn unregister_locked(&self, id: &str) -> Option<Arc<Peer>> {
            let peer = self.peers.peer(id)?;
            let _ = self.downloader.unregister_peer(id);
            if let Err(err) = self.peers.unregister(id) {
                zerror!(target: targets::PROTOCOL, peer_id = id, reason = %err, "peer removal failed");
            }
            self.fetcher.unregister_peer(id);
            Some(peer)
        }

        pub(crate) fn admit(&self, p: &Arc<Peer>) -> Result<(), ProtocolError> {
            let _guard = self.admission.lock();
            if self.quarantine.active(&p.id) {
                return Err(ProtocolError::PeerQuarantined);
            }
            self.peers.register(Arc::clone(p))?;

            let p_rel = Arc::clone(p);
            let rel: RelativeHashFetcherFn = Arc::new(move |from| {
                let p = Arc::clone(&p_rel);
                Box::pin(async move { p.request_hashes(from).await })
            });
            let p_abs = Arc::clone(p);
            let abs: AbsoluteHashFetcherFn = Arc::new(move |from, count| {
                let p = Arc::clone(&p_abs);
                Box::pin(async move { p.request_hashes_from_number(from, count).await })
            });
            let p_blk = Arc::clone(p);
            let blk: BlockFetcherFn = Arc::new(move |hashes| {
                let p = Arc::clone(&p_blk);
                Box::pin(async move { p.request_blocks(&hashes).await })
            });

            if let Err(err) =
                self.downloader
                    .register_peer(&p.id, p.version as i32, p.head(), rel, abs, blk)
            {
                if let Err(uerr) = self.peers.unregister(&p.id) {
                    zerror!(target: targets::PROTOCOL, peer_id = %p.id, reason = %uerr, "peer removal failed");
                }
                return Err(err);
            }
            Ok(())
        }

        pub fn start(self: &Arc<Self>) {
            let mut loops = self.loops.lock();
            if self.quit.load(Ordering::SeqCst) {
                return;
            }
            if let (Some(new_peer_rx), Some(sync_req_rx)) =
                (loops.new_peer_rx.take(), loops.sync_req_rx.take())
            {
                let pm = Arc::clone(self);
                loops.handles.push(tokio::spawn(async move {
                    pm.syncer(new_peer_rx, sync_req_rx).await;
                }));
            }
            if let Some(txsync_rx) = loops.txsync_rx.take() {
                let pm = Arc::clone(self);
                loops.handles.push(tokio::spawn(async move {
                    pm.txsync_loop(txsync_rx).await;
                }));
            }
        }

        pub(crate) async fn announce_peer(&self, p: Arc<Peer>) -> Result<(), ProtocolError> {
            tokio::select! {
                biased;
                _ = self.quit_sync.cancelled() => Err(ProtocolError::ShuttingDown),
                res = self.new_peer_tx.send(p) => {
                    res.map_err(|_| ProtocolError::ShuttingDown)
                }
            }
        }

        pub async fn stop(&self) {
            let mut stopped = self.stop_mu.lock().await;
            if *stopped {
                return;
            }
            *stopped = true;
            zinfo!(target: targets::PROTOCOL, "Stopping protocol handler...");

            let handles: Vec<JoinHandle<()>> = {
                let mut loops = self.loops.lock();
                self.quit.store(true, Ordering::SeqCst);
                self.quit_sync.cancel();
                std::mem::take(&mut loops.handles)
            };
            if handles.is_empty() {
                self.downloader.terminate().await;
                self.fetcher.stop().await;
            } else {
                for h in handles {
                    let _ = h.await;
                }
            }

            self.tx_tracker.close();
            self.tx_tracker.wait().await;
            if let Some(pool) = self.preverify_pool.lock().take() {
                pool.shutdown();
            }
            if let Err(err) = self.chainman.drain_storage() {
                zenon_common::zwarn!(
                    target: targets::PROTOCOL,
                    reason = %err,
                    "failed to drain storage on protocol handler stop"
                );
            }
            zinfo!(target: targets::PROTOCOL, "Protocol handler stopped");
        }

        pub(crate) fn preverify_batch_sync(
            &self,
            momentums: &[Arc<DetailedMomentum>],
        ) -> Vec<zenon_vm::verifier::PreverifiedMomentum> {
            let mut guard = self.preverify_pool.lock();
            let pool =
                guard.get_or_insert_with(|| PreverifyPool::spawn(0, DEFAULT_VK_CACHE_CAP, 512));
            let items: Vec<(String, DetailedMomentum)> = momentums
                .iter()
                .map(|dm| (String::new(), (**dm).clone()))
                .collect();
            pool.preverify_batch(items)
                .into_iter()
                .map(|out| out.preverified)
                .collect()
        }

        pub fn new_peer(
            &self,
            pv: u64,
            nv: u64,
            p: Arc<dyn P2pPeer>,
            rw: Arc<dyn MsgReadWriter>,
        ) -> Arc<Peer> {
            Arc::new(Peer::new(pv, nv, p, rw))
        }

        pub async fn handle(&self, p: Arc<Peer>) -> Result<(), ProtocolError> {
            if self.quarantine.active(&p.id) {
                zinfo!(
                    target: targets::PROTOCOL,
                    peer_id = %p.id,
                    address = %p.p2p.remote_addr(),
                    "refusing quarantined peer"
                );
                return Err(ProtocolError::PeerQuarantined);
            }
            zinfo!(
                target: targets::PROTOCOL,
                peer_id = %p.id,
                address = %p.p2p.remote_addr(),
                name = %p.p2p.name(),
                "peer connected"
            );

            let (td, head, genesis) = self.chainman.status();
            if let Err(err) = p.handshake(td, head, genesis).await {
                zinfo!(
                    target: targets::PROTOCOL,
                    peer = %p,
                    name = %p.p2p.name(),
                    "handshake failed"
                );
                return Err(err);
            }

            if let Err(err) = self.admit(&p) {
                if err.is_peer_quarantined() {
                    zinfo!(
                        target: targets::PROTOCOL,
                        peer_id = %p.id,
                        address = %p.p2p.remote_addr(),
                        "refusing peer quarantined during handshake"
                    );
                } else {
                    zerror!(
                        target: targets::PROTOCOL,
                        peer_id = %p.id,
                        reason = %err,
                        "peer addition failed"
                    );
                }
                return Err(err);
            }

            let teardown = PeerTeardownGuard::new(self, Arc::clone(&p));
            p.start_broadcast();
            self.sync_transactions(Arc::clone(&p)).await;

            let result = loop {
                if let Err(err) = self.handle_msg(&p).await {
                    zinfo!(
                        target: targets::PROTOCOL,
                        peer_id = %p.id,
                        reason = %err,
                        "message handling failed"
                    );
                    break Err(err);
                }
            };

            teardown.finish().await;
            result
        }

        pub async fn handle_msg(&self, p: &Arc<Peer>) -> Result<(), ProtocolError> {
            let mut msg = p.rw.read_msg().await?;
            if (msg.size as usize) > PROTOCOL_MAX_MSG_SIZE {
                let err = err_resp(
                    ErrCode::MsgTooLarge,
                    format!("{} > {}", msg.size, PROTOCOL_MAX_MSG_SIZE),
                );
                let _ = msg.discard();
                return Err(err);
            }
            let res = self.dispatch_msg(p, &mut msg).await;
            let _ = msg.discard();
            res
        }

        async fn dispatch_msg(&self, p: &Arc<Peer>, msg: &mut Msg) -> Result<(), ProtocolError> {
            match msg.code {
                STATUS_MSG => Err(err_resp(
                    ErrCode::ExtraStatusMsg,
                    "uncontrolled status message",
                )),

                GET_BLOCK_HASHES_MSG => {
                    let raw = msg.read_all();
                    let mut request = GetBlockHashesData::rlp_decode(&raw)
                        .map_err(|err| err_resp(ErrCode::Decode, format!("{msg}: {err}")))?;
                    if request.amount > MAX_HASH_FETCH as u64 {
                        request.amount = MAX_HASH_FETCH as u64;
                    }
                    let budget = p.request_budget();
                    budget.admit_lookups(1.0 + request.amount as f64).await?;
                    let hashes = self
                        .chainman
                        .get_block_hashes_from_hash(request.hash, request.amount)?;
                    if hashes.is_empty() {
                        let b = request.hash.as_bytes();
                        zinfo!(
                            target: targets::PROTOCOL,
                            hash = %format_args!("{:02x}{:02x}{:02x}{:02x}", b[0], b[1], b[2], b[3]),
                            "invalid block hash"
                        );
                    }
                    budget
                        .admit_reply_bytes(hashes.len() * (HASH_SIZE + 1))
                        .await?;
                    p.send_block_hashes(&hashes).await
                }

                GET_BLOCK_HASHES_FROM_NUMBER_MSG => {
                    let raw = msg.read_all();
                    let mut request = GetBlockHashesFromNumberData::rlp_decode(&raw)
                        .map_err(|err| err_resp(ErrCode::Decode, format!("{msg}: {err}")))?;
                    if request.amount > MAX_HASH_FETCH as u64 {
                        request.amount = MAX_HASH_FETCH as u64;
                    }
                    let budget = p.request_budget();
                    budget.admit_lookups(2.0).await?;
                    if request.amount == 0 {
                        return p.send_block_hashes(&[]).await;
                    }
                    let endpoint = request.number.wrapping_add(request.amount).wrapping_sub(1);
                    let mut last = self.chainman.get_block_by_number(endpoint)?;
                    if last.is_none() {
                        budget.admit_lookups(1.0).await?;
                        let frontier = self.chainman.current_block();
                        if frontier.height < request.number {
                            return p.send_block_hashes(&[]).await;
                        }
                        request.amount = (frontier.height - request.number).saturating_add(1);
                        if request.amount > MAX_HASH_FETCH as u64 {
                            request.amount = MAX_HASH_FETCH as u64;
                        }
                        last = Some(frontier);
                    } else if let Some(ref l) = last {
                        if l.height < request.number {
                            return p.send_block_hashes(&[]).await;
                        }
                    }
                    let last = last.expect("set above");
                    budget.admit_lookups(request.amount as f64).await?;
                    let mut hashes = self
                        .chainman
                        .get_block_hashes_from_hash(last.hash, request.amount)?;
                    hashes.reverse();
                    budget
                        .admit_reply_bytes(hashes.len() * (HASH_SIZE + 1))
                        .await?;
                    p.send_block_hashes(&hashes).await
                }

                BLOCK_HASHES_MSG => {
                    let raw = msg.read_all();
                    let hashes = match decode_hash_list(&raw) {
                        Ok(h) => h,
                        Err(_) => return Ok(()),
                    };
                    if let Err(err) = self
                        .downloader
                        .deliver_hashes(&p.id, hashes, p.closed.clone())
                        .await
                    {
                        zdebug!(target: targets::PROTOCOL, reason = %err, "failed to deliver hashes");
                    }
                    Ok(())
                }

                GET_BLOCKS_MSG => {
                    let raw = msg.read_all();
                    let mut stream = RlpListStream::open(&raw, msg.size as usize)
                        .map_err(|err| ProtocolError::msg(err.to_string()))?;
                    let budget = p.request_budget();
                    budget.admit_lookups(1.0).await?;
                    let (blocks, hash_count, reply_size, err) = gather_blocks_for_reply_budgeted(
                        &mut stream,
                        |h| self.chainman.get_block(h),
                        Some(&budget),
                    )
                    .await;
                    if let Some(err) = err {
                        return Err(err);
                    }
                    if blocks.is_empty() && hash_count > 0 {
                        zdebug!(
                            target: targets::PROTOCOL,
                            peer_id = %p.id,
                            count = hash_count,
                            "no blocks found for requested hashes"
                        );
                    }
                    budget.admit_reply_bytes(reply_size).await?;
                    p.send_blocks(&blocks).await
                }

                BLOCKS_MSG => {
                    let raw = msg.read_all();
                    let item = match first_rlp_item(&raw) {
                        Ok(slice) => slice,
                        Err(err) => {
                            zdebug!(target: targets::PROTOCOL, reason = %err, "failed to decode momentum");
                            return Err(ProtocolError::from(err));
                        }
                    };
                    let decoded = match decode_detailed_momentums(item) {
                        Ok(b) => b,
                        Err(err) => {
                            zdebug!(target: targets::PROTOCOL, reason = %err, "failed to decode momentum");
                            return Err(ProtocolError::msg(err.to_string()));
                        }
                    };
                    let blocks: Vec<Arc<DetailedMomentum>> = decoded
                        .into_iter()
                        .map(|mut dm| {
                            ensure_momentum_wire_cache(&mut dm.momentum);
                            Arc::new(dm)
                        })
                        .collect();

                    // The session is offered every reply first and keeps the
                    // momentums it has queued, whoever sent them. Offered to the
                    // fetcher first, the sync origin's replies could be taken by a
                    // peer that merely announced their hashes. What neither asked
                    // `p` for is dropped here.
                    let claimed = self.downloader.claimed(&blocks);
                    if let Err(err) = self
                        .downloader
                        .deliver_blocks(&p.id, blocks.clone(), p.closed.clone())
                        .await
                    {
                        zdebug!(target: targets::PROTOCOL, reason = %err, "failed to deliver blocks");
                    }
                    let (requested, _) = self.fetcher.filter(&p.id, blocks, &claimed);
                    for detailed in requested {
                        let (hash, height) = (detailed.momentum.hash, detailed.momentum.height);
                        p.mark_block(hash);
                        p.advance_head(hash, height);
                        if let Err(refusal) = self.fetcher.enqueue_requested(&p.id, detailed) {
                            zdebug!(target: targets::PROTOCOL, peer_id = %p.id, momentum = height, reason = ?refusal, "fetched momentum not queued");
                        }
                    }
                    Ok(())
                }

                NEW_BLOCK_HASHES_MSG => {
                    let raw = msg.read_all();
                    let mut hashes = match decode_hash_list(&raw) {
                        Ok(h) => h,
                        Err(_) => return Ok(()),
                    };
                    hashes.truncate(MAX_HASH_FETCH);
                    for &hash in &hashes {
                        p.mark_block(hash);
                    }
                    let fetcher = Arc::clone(&self.fetcher);
                    let id = p.id.clone();
                    if let Err(join_err) = self
                        .tx_tracker
                        .spawn_blocking(move || fetcher.notify(&id, &hashes))
                        .await
                    {
                        if join_err.is_panic() {
                            (self.fatal)(
                                "protocol announcement task panicked",
                                &ProtocolError::msg(format!("notify panicked: {join_err}")),
                            );
                        }
                    }
                    Ok(())
                }

                NEW_BLOCK_MSG => {
                    let raw = msg.read_all();
                    let item = first_rlp_item(&raw)
                        .map_err(|err| err_resp(ErrCode::Decode, format!("{msg}: {err}")))?;
                    let mut detailed = decode_detailed_momentum(item)
                        .map_err(|err| err_resp(ErrCode::Decode, format!("{msg}: {err}")))?;
                    ensure_momentum_wire_cache(&mut detailed.momentum);

                    let hash = detailed.momentum.hash;
                    let height = detailed.momentum.height;
                    let prev_hash = detailed.momentum.previous_hash;

                    p.mark_block(hash);
                    p.advance_head(hash, height);

                    let head = self.chainman.current_block();
                    let child = height == head.height.saturating_add(1) && prev_hash == head.hash;
                    if let Err(refusal) = self.fetcher.enqueue(&p.id, Arc::new(detailed)) {
                        zdebug!(target: targets::PROTOCOL, peer_id = %p.id, momentum = height, reason = ?refusal, "gossiped momentum not queued");
                    }
                    if !child && height > head.height {
                        self.request_sync();
                    }
                    Ok(())
                }

                TX_MSG => {
                    let raw = msg.read_all();
                    let item = first_rlp_item(&raw)
                        .map_err(|err| err_resp(ErrCode::Decode, format!("msg {msg}: {err}")))?;
                    let txs = decode_account_blocks(item)
                        .map_err(|err| err_resp(ErrCode::Decode, format!("msg {msg}: {err}")))?;
                    for tx in &txs {
                        p.mark_transaction(tx.hash);
                    }
                    let txpool = Arc::clone(&self.txpool);
                    if let Err(join_err) = self
                        .tx_tracker
                        .spawn_blocking(move || txpool.add_account_blocks(&txs))
                        .await
                    {
                        if join_err.is_panic() {
                            (self.fatal)(
                                "protocol txpool import task panicked",
                                &ProtocolError::msg(format!(
                                    "add_account_blocks panicked: {join_err}"
                                )),
                            );
                        }
                    }
                    Ok(())
                }

                other => Err(err_resp(ErrCode::InvalidMsgCode, format!("{other}"))),
            }
        }

        pub fn broadcast_momentum(&self, detailed: Arc<DetailedMomentum>, propagate: bool) {
            let hash = detailed.momentum.hash;
            let peers = self.peers.peers_without_block(hash);
            let mut announce: &[Arc<Peer>] = &peers;

            if propagate {
                let mut num_peers = peers.len();
                if num_peers > 10 {
                    num_peers = ((num_peers - 10) as f64).sqrt() as usize + 10;
                }
                let transfer = &peers[..num_peers];
                if !transfer.is_empty() {
                    let mut dm = (*detailed).clone();
                    ensure_momentum_wire_cache(&mut dm.momentum);
                    let payload: Arc<[u8]> = match encode_detailed_momentum(&dm) {
                        Ok(b) => b.into(),
                        Err(err) => {
                            zerror!(
                                target: targets::PROTOCOL,
                                momentum_identifier = ?detailed.momentum.identifier(),
                                reason = %err,
                                "failed to encode momentum for propagation"
                            );
                            return;
                        }
                    };
                    let (mut queued, mut dropped) = (0usize, 0usize);
                    for p in transfer {
                        match p.queue_new_momentum(
                            hash,
                            BroadcastMsg::new(NEW_BLOCK_MSG, Arc::clone(&payload)),
                        ) {
                            EnqueueResult::Enqueued => queued += 1,
                            EnqueueResult::QueueFull => {
                                dropped += 1;
                                zdebug!(
                                    target: targets::PROTOCOL,
                                    peer_id = %p.id,
                                    momentum_identifier = ?detailed.momentum.identifier(),
                                    "dropped momentum propagation, broadcast queue full"
                                );
                            }
                            EnqueueResult::QueueClosed => {}
                        }
                    }
                    zinfo!(
                        target: targets::PROTOCOL,
                        num_peers = queued,
                        dropped = dropped,
                        momentum_identifier = ?detailed.momentum.identifier(),
                        "propagated momentum to peers"
                    );
                }
                announce = &peers[num_peers..];
            }

            if self.chainman.has_block(hash) {
                let hashes = vec![hash];
                let payload: Arc<[u8]> = encode_hash_list(&hashes).into();
                let (mut queued, mut dropped) = (0usize, 0usize);
                for p in announce {
                    match p.queue_new_block_hashes(
                        &hashes,
                        BroadcastMsg::new(NEW_BLOCK_HASHES_MSG, Arc::clone(&payload)),
                    ) {
                        EnqueueResult::Enqueued => queued += 1,
                        EnqueueResult::QueueFull => {
                            dropped += 1;
                            zdebug!(
                                target: targets::PROTOCOL,
                                peer_id = %p.id,
                                momentum_identifier = ?detailed.momentum.identifier(),
                                "dropped momentum announcement, broadcast queue full"
                            );
                        }
                        EnqueueResult::QueueClosed => {}
                    }
                }
                zinfo!(
                    target: targets::PROTOCOL,
                    num_peers = queued,
                    dropped = dropped,
                    momentum_identifier = ?detailed.momentum.identifier(),
                    "announced momentum to peers"
                );
            }
        }

        pub fn broadcast_account_block(&self, tx: &AccountBlock) {
            let peers = self.peers.peers_without_tx(tx.hash);
            if peers.is_empty() {
                return;
            }
            let txs = std::slice::from_ref(tx);
            let payload: Arc<[u8]> = match encode_account_blocks(txs) {
                Ok(b) => b.into(),
                Err(err) => {
                    zerror!(
                        target: targets::PROTOCOL,
                        account_block_header = ?tx.header(),
                        reason = %err,
                        "failed to encode account-block for propagation"
                    );
                    return;
                }
            };
            let (mut queued, mut overflowed) = (0usize, 0usize);
            for p in &peers {
                match p.queue_transactions(txs, BroadcastMsg::new(TX_MSG, Arc::clone(&payload))) {
                    EnqueueResult::Enqueued => queued += 1,
                    EnqueueResult::QueueFull => {
                        overflowed += 1;
                        zdebug!(
                            target: targets::PROTOCOL,
                            peer_id = %p.id,
                            account_block_header = ?tx.header(),
                            "broadcast queue full, disconnecting peer"
                        );
                    }
                    EnqueueResult::QueueClosed => {}
                }
            }
            zinfo!(
                target: targets::PROTOCOL,
                num_peers = queued,
                overflowed = overflowed,
                account_block_header = ?tx.header(),
                "propagated account-block to peers"
            );
        }

        pub fn sync_info(&self) -> SyncInfo {
            self.sync_info_inner()
        }

        pub fn peers(&self) -> &Arc<PeerSet> {
            &self.peers
        }

        pub fn downloader(&self) -> &Arc<Downloader> {
            &self.downloader
        }

        pub fn fetcher(&self) -> &Arc<Fetcher> {
            &self.fetcher
        }

        #[cfg(test)]
        pub(crate) fn try_recv_sync_req(&self) -> bool {
            let mut loops = self.loops.lock();
            loops
                .sync_req_rx
                .as_mut()
                .is_some_and(|rx| rx.try_recv().is_ok())
        }

        #[cfg(test)]
        pub(crate) fn try_recv_new_peer(&self) -> Option<Arc<Peer>> {
            let mut loops = self.loops.lock();
            loops.new_peer_rx.as_mut().and_then(|rx| rx.try_recv().ok())
        }
    }
}

pub use integrated::ProtocolManager;
