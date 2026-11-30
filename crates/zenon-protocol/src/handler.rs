//! Subprotocol manager, streaming RLP `GetBlocksMsg` gatherer, message
//! dispatcher, peer admission/quarantine, and broadcast fan-out
//! (`protocol/handler.go`).

use std::collections::HashSet;
use std::sync::Arc;

use zenon_common::types::Hash;
use zenon_nom::{encode_detailed_momentum, DetailedMomentum};

use crate::downloader::MAX_BLOCK_FETCH;
use crate::error::{Error, Sentinel};
use crate::protocol::{ErrCode, MAX_BLOCKS_REQUEST, SOFT_RESPONSE_LIMIT};
use crate::request_budget::{err_resp, RequestBudget};

/// Returned to a protocol task that connects after `Stop` has quit the syncer
/// (`errShuttingDown`).
pub static ERR_SHUTTING_DOWN: Sentinel = Sentinel::new("protocol manager shutting down");

/// Lazy streaming RLP reader over an outer RLP list of 32-byte [`Hash`] items.
///
/// `alloy-rlp` has no streaming `rlp.Stream` type, so this parses the outer RLP
/// list header by hand and decodes one hash per call to [`Self::next_hash`],
/// stopping lazily at `MAX_BLOCKS_REQUEST`, `SOFT_RESPONSE_LIMIT`, or
/// `MAX_BLOCK_FETCH` without reading or decoding the rest of the payload.
#[derive(Debug)]
pub struct RlpListStream<'a> {
    buf: &'a [u8],
    list_remaining: usize,
}

impl<'a> RlpListStream<'a> {
    /// Opens an RLP list from `payload`, enforcing `input_limit` (when non-zero)
    /// just like `go-ethereum/rlp.NewStream(r, uint64(msg.Size))` followed by
    /// `Stream.List()`.
    pub fn open(payload: &'a [u8], input_limit: usize) -> Result<Self, alloy_rlp::Error> {
        let data = if input_limit > 0 {
            &payload[..payload.len().min(input_limit)]
        } else {
            payload
        };
        if data.is_empty() {
            return Err(alloy_rlp::Error::InputTooShort);
        }
        let b0 = data[0];
        if b0 < 0xc0 {
            return Err(alloy_rlp::Error::UnexpectedString);
        }
        let (header_len, list_len_u64) = if b0 <= 0xf7 {
            (1usize, (b0 - 0xc0) as u64)
        } else {
            let len_of_len = (b0 - 0xf7) as usize;
            if data.len() < 1 + len_of_len {
                return Err(alloy_rlp::Error::InputTooShort);
            }
            if data[1] == 0 {
                return Err(alloy_rlp::Error::LeadingZero);
            }
            let mut len = 0u64;
            for &b in &data[1..1 + len_of_len] {
                len = (len << 8) | (b as u64);
            }
            if len < 56 {
                return Err(alloy_rlp::Error::NonCanonicalSize);
            }
            (1 + len_of_len, len)
        };
        if input_limit > 0 && list_len_u64 > (input_limit.saturating_sub(header_len)) as u64 {
            return Err(alloy_rlp::Error::InputTooShort);
        }
        let list_remaining =
            usize::try_from(list_len_u64).map_err(|_| alloy_rlp::Error::InputTooShort)?;
        Ok(Self {
            buf: &data[header_len..],
            list_remaining,
        })
    }

    /// Decodes the next 32-byte [`Hash`] element from the list.
    ///
    /// Returns `Ok(None)` at end-of-list (equivalent to `rlp.EOL`).
    pub fn next_hash(&mut self) -> Result<Option<Hash>, alloy_rlp::Error> {
        if self.list_remaining == 0 {
            return Ok(None);
        }
        if self.buf.is_empty() {
            return Err(alloy_rlp::Error::InputTooShort);
        }
        let b0 = self.buf[0];
        if b0 >= 0xc0 {
            return Err(alloy_rlp::Error::UnexpectedList);
        }
        // A canonical 32-byte RLP string always starts with 0x80 + 32 = 0xa0.
        if b0 != 0xa0 {
            return Err(alloy_rlp::Error::UnexpectedLength);
        }
        const ITEM_LEN: usize = 33;
        if self.list_remaining < ITEM_LEN {
            return Err(alloy_rlp::Error::ListLengthMismatch {
                expected: self.list_remaining,
                got: ITEM_LEN,
            });
        }
        if self.buf.len() < ITEM_LEN {
            return Err(alloy_rlp::Error::InputTooShort);
        }
        let hash = Hash::from_bytes(&self.buf[1..ITEM_LEN])
            .map_err(|_| alloy_rlp::Error::UnexpectedLength)?;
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
) -> (Vec<Arc<DetailedMomentum>>, usize, Option<Error>)
where
    F: FnMut(Hash) -> Option<Arc<DetailedMomentum>>,
{
    let (blocks, hash_count, _reply_size, err) =
        gather_blocks_for_reply_budgeted(stream, get_block, None).await;
    (blocks, hash_count, err)
}

/// Like [`gather_blocks_for_reply`], charging the peer's request budget: one
/// lookup unit per unique hash before it is looked up, and the miss remainder
/// after a lookup finds nothing (`gatherBlocksForReplyBudgeted`).
pub async fn gather_blocks_for_reply_budgeted<F>(
    stream: &mut RlpListStream<'_>,
    mut get_block: F,
    budget: Option<&RequestBudget>,
) -> (Vec<Arc<DetailedMomentum>>, usize, usize, Option<Error>)
where
    F: FnMut(Hash) -> Option<Arc<DetailedMomentum>>,
{
    let mut blocks = Vec::new();
    let mut hash_count = 0usize;
    let mut reply_size = 0usize;
    let mut seen: HashSet<Hash> = HashSet::new();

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

        // Skip duplicates: counted toward MAX_BLOCKS_REQUEST above, but
        // redundant lookup and budget charge are skipped (issue #124).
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
        // Include the block, then stop if the reply has grown past the soft
        // limit (at least one block is always returned).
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

    use alloy_rlp::Encodable;
    use bytes::Bytes;
    use parking_lot::Mutex;
    use tokio::sync::mpsc;
    use tokio::task::JoinHandle;
    use tokio_util::sync::CancellationToken;
    use tokio_util::task::TaskTracker;
    use zenon_common::logs::targets;
    use zenon_common::types::{Hash, HASH_SIZE};
    use zenon_nom::{
        decode_account_blocks, decode_detailed_momentum, decode_detailed_momentums,
        encode_account_blocks, encode_detailed_momentum, AccountBlock, DetailedMomentum,
    };
    use zenon_p2p::{DiscReason, Msg, MsgReadWriter, P2pError, Peer as P2pPeer, Protocol};

    use crate::clock::{process_exit_fatal_handler, tokio_now, FatalHandler, NowFn};
    use crate::downloader::{
        AbsoluteHashFetcherFn, BlockFetcherFn, Config as DownloaderConfig, Downloader,
        RelativeHashFetcherFn, MAX_HASH_FETCH,
    };
    use crate::error::Error;
    use crate::fetcher::{BlockRequesterFn, Fetcher};
    use crate::interfaces::{ChainBridge, ChainManager, SyncInfo, SyncState, TxPool};
    use crate::peer::{ensure_momentum_wire_cache, Peer, PeerSet};
    use crate::peer_broadcast::{BroadcastMsg, EnqueueResult};
    use crate::protocol::{
        ErrCode, GetBlockHashesData, GetBlockHashesFromNumberData, BLOCKS_MSG, BLOCK_HASHES_MSG,
        GET_BLOCKS_MSG, GET_BLOCK_HASHES_FROM_NUMBER_MSG, GET_BLOCK_HASHES_MSG,
        NEW_BLOCK_HASHES_MSG, NEW_BLOCK_MSG, PROTOCOL_LENGTHS, PROTOCOL_MAX_MSG_SIZE,
        PROTOCOL_VERSIONS, STATUS_MSG, TX_MSG,
    };
    use crate::quarantine::{
        PeerQuarantine, ERR_PEER_QUARANTINED, PEER_QUARANTINE_CAP, PEER_QUARANTINE_PERIOD,
    };
    use crate::readiness::ProducerProgress;
    use crate::request_budget::err_resp;
    use crate::sidechain_rejection::SideChainRejected;
    use crate::sync::{ChildAdmission, SyncSession, TxSync, UNPRODUCTIVE_PEER_BACKOFF};

    use super::{gather_blocks_for_reply_budgeted, RlpListStream, ERR_SHUTTING_DOWN};

    /// Slices the exact first top-level RLP item (string or list) from `raw`,
    /// ignoring any trailing bytes after it (matching Go's `rlp.Stream` /
    /// `msg.Decode` behavior).
    fn first_rlp_item(raw: &[u8]) -> Result<&[u8], alloy_rlp::Error> {
        let mut cursor = raw;
        let header = alloy_rlp::Header::decode(&mut cursor)?;
        let header_len = raw.len() - cursor.len();
        let total_len = header_len
            .checked_add(header.payload_length)
            .ok_or(alloy_rlp::Error::InputTooShort)?;
        if total_len > raw.len() {
            return Err(alloy_rlp::Error::InputTooShort);
        }
        Ok(&raw[..total_len])
    }

    /// RAII teardown guard for an admitted peer in [`ProtocolManager::handle`],
    /// matching Go's `defer p.stopBroadcast(); defer pm.removePeer(p.id)` so a
    /// panic or task cancellation always unregisters the peer and stops its
    /// broadcast loop cleanly.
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

    /// Drives the eth/61 Zenon subprotocol on top of the p2p server
    /// (`protocol.ProtocolManager`).
    ///
    /// Lock order (`OWNERSHIP.tsv`):
    /// `admission` -> `{quarantine.mu, peers.lock, downloader.peers.lock}`;
    /// ALWAYS drop `admission` BEFORE calling `peer.p2p.disconnect(...)`.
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
        pub(crate) gossip_children: ChildAdmission,
        pub(crate) admission: Mutex<()>,
        pub(crate) progress: Arc<ProducerProgress>,

        pub sub_protocols: Vec<Protocol>,

        pub(crate) new_peer_tx: mpsc::Sender<Arc<Peer>>,
        pub(crate) sync_req_tx: mpsc::Sender<()>,
        pub(crate) txsync_tx: mpsc::Sender<TxSync>,
        pub(crate) quit_sync: CancellationToken,

        loops: Mutex<LoopChannels>,
        stop_mu: tokio::sync::Mutex<bool>,
        quit: AtomicBool,

        tx_tracker: TaskTracker,
        fatal: FatalHandler,
    }

    impl ProtocolManager {
        /// `NewProtocolManager` using the default tokio clock and production
        /// fail-closed [`FatalHandler`].
        pub fn new(min_peers: usize, network_id: u64, bridge: Arc<dyn ChainBridge>) -> Arc<Self> {
            Self::new_with_clock_and_fatal(
                min_peers,
                network_id,
                bridge,
                tokio_now(),
                process_exit_fatal_handler(),
            )
        }

        /// `NewProtocolManager` with an injected monotonic clock (used by
        /// deterministic readiness/quarantine/backoff tests).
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

        /// `NewProtocolManager` with an injected monotonic clock and
        /// [`FatalHandler`] routed to the downloader, fetcher, and txpool
        /// import panic paths.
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
                                    return Err(P2pError::other(ERR_SHUTTING_DOWN.message()));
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

                // Downloader callbacks (weak refs prevent Arc cycles).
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
                        None => (0, Some(Error::sentinel(&ERR_SHUTTING_DOWN))),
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

                // Fetcher callbacks (no rejectPeer hook — see handler.go:149).
                let f_get = Arc::clone(&chainman);
                let f_verify = Arc::clone(&chainman);
                let f_height = Arc::clone(&chainman);
                let f_insert = Arc::clone(&chainman);
                let w_bcast = Weak::clone(weak);
                let w_rm = Weak::clone(weak);

                let fetcher = Arc::new(Fetcher::new_with_fatal(
                    Arc::new(move |h| f_get.get_block(h)),
                    Arc::new(move |d| f_verify.verify_momentum(d)),
                    Arc::new(move |d, propagate| {
                        if let Some(pm) = w_bcast.upgrade() {
                            pm.broadcast_momentum(d, propagate);
                        }
                    }),
                    Arc::new(move || f_height.current_block().height),
                    Arc::new(move |momentums| f_insert.insert_chain(momentums)),
                    Arc::new(move |id| {
                        if let Some(pm) = w_rm.upgrade() {
                            pm.remove_peer(id);
                        }
                    }),
                    None,
                    Arc::clone(&fatal),
                ));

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
                    gossip_children: ChildAdmission::new(),
                    admission: Mutex::new(()),
                    progress: Arc::new(ProducerProgress::new(now)),
                    sub_protocols,
                    new_peer_tx,
                    sync_req_tx,
                    txsync_tx,
                    quit_sync: CancellationToken::new(),
                    loops: Mutex::new(LoopChannels {
                        new_peer_rx: Some(new_peer_rx),
                        sync_req_rx: Some(sync_req_rx),
                        txsync_rx: Some(txsync_rx),
                        handles: Vec::new(),
                    }),
                    stop_mu: tokio::sync::Mutex::new(false),
                    quit: AtomicBool::new(false),
                    tx_tracker: TaskTracker::new(),
                    fatal,
                }
            })
        }

        /// Downloader's import-failure hook (`rejectPeer`).
        ///
        /// Lock order: acquires `admission`, updates `quarantine` and unregisters
        /// peer, drops `admission` BEFORE disconnecting.
        pub fn reject_peer(&self, id: &str, err: &Error) {
            let Some(rejected) = err.find::<SideChainRejected>() else {
                return;
            };
            let peer = {
                let _guard = self.admission.lock();
                self.quarantine.add(id);
                self.unregister_locked(id)
            };
            tracing::info!(
                target: targets::PROTOCOL,
                peer_id = id,
                momentum_identifier = ?rejected.momentum,
                reason = %rejected.cause,
                period = ?PEER_QUARANTINE_PERIOD,
                "quarantining peer after rejected side-chain"
            );
            if let Some(peer) = peer {
                peer.p2p.disconnect(DiscReason::USELESS_PEER);
            }
        }

        /// Exposes `reject_peer` for tests (`export_test.go:ReportImportFailure`).
        pub fn report_import_failure(&self, id: &str, err: &Error) {
            self.reject_peer(id, err);
        }

        /// Reports whether `id` is quarantined (`export_test.go:Quarantined`).
        pub fn quarantined(&self, id: &str) -> bool {
            self.quarantine.active(id)
        }

        /// Downloader's peer drop hook (`dropFromDownload`).
        pub fn drop_from_download(&self, id: &str) {
            self.session.dropped(id);
            self.remove_peer(id);
        }

        /// Unregisters and disconnects `id` (`removePeer`).
        ///
        /// Always drops `admission` before calling `disconnect`.
        pub fn remove_peer(&self, id: &str) {
            let peer = {
                let _guard = self.admission.lock();
                self.unregister_locked(id)
            };
            let Some(peer) = peer else {
                return;
            };
            tracing::debug!(target: targets::PROTOCOL, peer_id = id, "removing peer");
            peer.p2p.disconnect(DiscReason::USELESS_PEER);
        }

        /// Caller holds `self.admission`. Removes the peer from both the
        /// downloader and peer set (`unregister`).
        fn unregister_locked(&self, id: &str) -> Option<Arc<Peer>> {
            let peer = self.peers.peer(id)?;
            let _ = self.downloader.unregister_peer(id);
            if let Err(err) = self.peers.unregister(id) {
                tracing::error!(target: targets::PROTOCOL, peer_id = id, reason = %err, "peer removal failed");
            }
            Some(peer)
        }

        /// Registers `p` with the peer set and downloader under `admission`
        /// (`admit`).
        pub(crate) fn admit(&self, p: &Arc<Peer>) -> Result<(), Error> {
            let _guard = self.admission.lock();
            if self.quarantine.active(&p.id) {
                return Err(Error::sentinel(&ERR_PEER_QUARANTINED));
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
                    tracing::error!(target: targets::PROTOCOL, peer_id = %p.id, reason = %uerr, "peer removal failed");
                }
                return Err(err);
            }
            Ok(())
        }

        /// Launches the background sync and transaction-sync loops (`Start`).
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

        /// Hands a freshly connected peer to the syncer (`announcePeer`).
        pub(crate) async fn announce_peer(&self, p: Arc<Peer>) -> Result<(), Error> {
            tokio::select! {
                biased;
                _ = self.quit_sync.cancelled() => Err(Error::sentinel(&ERR_SHUTTING_DOWN)),
                res = self.new_peer_tx.send(p) => {
                    res.map_err(|_| Error::sentinel(&ERR_SHUTTING_DOWN))
                }
            }
        }

        /// Terminates the sync loops and waits for in-flight download and
        /// processing work to drain. Idempotent (`Stop`).
        pub async fn stop(&self) {
            let mut stopped = self.stop_mu.lock().await;
            if *stopped {
                return;
            }
            *stopped = true;
            tracing::info!(target: targets::PROTOCOL, "Stopping protocol handler...");

            let handles: Vec<JoinHandle<()>> = {
                let mut loops = self.loops.lock();
                self.quit.store(true, Ordering::SeqCst);
                self.quit_sync.cancel();
                std::mem::take(&mut loops.handles)
            };
            if handles.is_empty() {
                // Start() was never called; still terminate downloader & fetcher cleanly.
                self.downloader.terminate().await;
                self.fetcher.stop().await;
            } else {
                for h in handles {
                    let _ = h.await;
                }
            }

            // Wait for any in-flight TxMsg pool insertions.
            self.tx_tracker.close();
            self.tx_tracker.wait().await;
            tracing::info!(target: targets::PROTOCOL, "Protocol handler stopped");
        }

        /// Wraps a p2p peer and message stream (`newPeer`).
        pub fn new_peer(
            &self,
            pv: u64,
            nv: u64,
            p: Arc<dyn P2pPeer>,
            rw: Arc<dyn MsgReadWriter>,
        ) -> Arc<Peer> {
            Arc::new(Peer::new(pv, nv, p, rw))
        }

        /// Manages the full lifecycle of an eth peer (`handle`).
        pub async fn handle(&self, p: Arc<Peer>) -> Result<(), Error> {
            if self.quarantine.active(&p.id) {
                tracing::info!(
                    target: targets::PROTOCOL,
                    peer_id = %p.id,
                    address = %p.p2p.remote_addr(),
                    "refusing quarantined peer"
                );
                return Err(Error::sentinel(&ERR_PEER_QUARANTINED));
            }
            tracing::info!(
                target: targets::PROTOCOL,
                peer_id = %p.id,
                address = %p.p2p.remote_addr(),
                name = %p.p2p.name(),
                "peer connected"
            );

            // Execute the Ethereum handshake
            let (td, head, genesis) = self.chainman.status();
            if let Err(err) = p.handshake(td, head, genesis).await {
                tracing::info!(
                    target: targets::PROTOCOL,
                    peer = %p,
                    name = %p.p2p.name(),
                    "handshake failed"
                );
                return Err(err);
            }

            // Register the peer locally and in the downloader.
            if let Err(err) = self.admit(&p) {
                if err.is(&ERR_PEER_QUARANTINED) {
                    tracing::info!(
                        target: targets::PROTOCOL,
                        peer_id = %p.id,
                        address = %p.p2p.remote_addr(),
                        "refusing peer quarantined during handshake"
                    );
                } else {
                    tracing::error!(
                        target: targets::PROTOCOL,
                        peer_id = %p.id,
                        reason = %err,
                        "peer addition failed"
                    );
                }
                return Err(err);
            }

            // Start the peer's broadcast writer and arm RAII teardown so
            // panic, task cancellation, or normal error exit all unregister
            // the peer and tear down its broadcast writer (Go reversed defers).
            let teardown = PeerTeardownGuard::new(self, Arc::clone(&p));
            p.start_broadcast();
            self.sync_transactions(Arc::clone(&p)).await;

            let result = loop {
                if let Err(err) = self.handle_msg(&p).await {
                    tracing::info!(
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

        /// Reads and dispatches one inbound message from `p` (`handleMsg`).
        pub async fn handle_msg(&self, p: &Arc<Peer>) -> Result<(), Error> {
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

        async fn dispatch_msg(&self, p: &Arc<Peer>, msg: &mut Msg) -> Result<(), Error> {
            match msg.code {
                STATUS_MSG => Err(err_resp(
                    ErrCode::ExtraStatusMsg,
                    "uncontrolled status message",
                )),

                GET_BLOCK_HASHES_MSG => {
                    let mut request: GetBlockHashesData = msg
                        .decode()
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
                        tracing::info!(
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
                    let mut request: GetBlockHashesFromNumberData = msg
                        .decode()
                        .map_err(|err| err_resp(ErrCode::Decode, format!("{msg}: {err}")))?;
                    if request.amount > MAX_HASH_FETCH as u64 {
                        request.amount = MAX_HASH_FETCH as u64;
                    }
                    let budget = p.request_budget();
                    budget.admit_lookups(2.0).await?;
                    if request.amount == 0 {
                        return p.send_block_hashes(&[]).await;
                    }
                    // Preserve Go's uint64 wrapping arithmetic (pinned by
                    // TestGetBlockHashesFromNumber_BoundsRecomputedAmount "addition-wrap").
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
                    let raw = msg.payload.read_all();
                    let mut slice = raw.as_ref();
                    let hashes: Vec<Hash> = match alloy_rlp::Decodable::decode(&mut slice) {
                        Ok(h) => h,
                        Err(_) => return Ok(()),
                    };
                    if let Err(err) = self
                        .downloader
                        .deliver_hashes(&p.id, hashes, p.closed.clone())
                        .await
                    {
                        tracing::debug!(target: targets::PROTOCOL, reason = %err, "failed to deliver hashes");
                    }
                    Ok(())
                }

                GET_BLOCKS_MSG => {
                    let raw = msg.payload.read_all();
                    let mut stream = RlpListStream::open(&raw, msg.size as usize)
                        .map_err(|err| Error::msg(err.to_string()))?;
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
                        tracing::debug!(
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
                    let raw = msg.payload.read_all();
                    let item = match first_rlp_item(&raw) {
                        Ok(slice) => slice,
                        Err(err) => {
                            tracing::debug!(target: targets::PROTOCOL, reason = %err, "failed to decode momentum");
                            return Err(Error::foreign(err));
                        }
                    };
                    let decoded = match decode_detailed_momentums(item) {
                        Ok(b) => b,
                        Err(err) => {
                            tracing::debug!(target: targets::PROTOCOL, reason = %err, "failed to decode momentum");
                            return Err(Error::foreign(err));
                        }
                    };
                    let blocks: Vec<Arc<DetailedMomentum>> = decoded
                        .into_iter()
                        .map(|mut dm| {
                            ensure_momentum_wire_cache(&mut dm.momentum);
                            Arc::new(dm)
                        })
                        .collect();

                    let remaining = self.fetcher.filter(&p.id, blocks).await;
                    if !remaining.is_empty() {
                        if let Err(err) = self
                            .downloader
                            .deliver_blocks(&p.id, remaining, p.closed.clone())
                            .await
                        {
                            tracing::debug!(target: targets::PROTOCOL, reason = %err, "failed to deliver blocks");
                        }
                    }
                    Ok(())
                }

                NEW_BLOCK_HASHES_MSG => {
                    let raw = msg.payload.read_all();
                    let mut slice = raw.as_ref();
                    let hashes: Vec<Hash> = match alloy_rlp::Decodable::decode(&mut slice) {
                        Ok(h) => h,
                        Err(_) => return Ok(()),
                    };
                    for &hash in &hashes {
                        p.mark_block(hash);
                        p.set_head(hash);
                    }
                    let unknown: Vec<Hash> = hashes
                        .into_iter()
                        .filter(|h| !self.chainman.has_block(*h))
                        .collect();
                    for hash in unknown {
                        let p_req = Arc::clone(p);
                        let requester: BlockRequesterFn = Arc::new(move |req_hashes| {
                            let p = Arc::clone(&p_req);
                            Box::pin(async move { p.request_blocks(&req_hashes).await })
                        });
                        let _ = self
                            .fetcher
                            .notify(&p.id, hash, tokio::time::Instant::now(), requester)
                            .await;
                    }
                    Ok(())
                }

                NEW_BLOCK_MSG => {
                    let raw = msg.payload.read_all();
                    let item = first_rlp_item(&raw)
                        .map_err(|err| err_resp(ErrCode::Decode, format!("{msg}: {err}")))?;
                    let mut detailed = decode_detailed_momentum(item)
                        .map_err(|err| err_resp(ErrCode::Decode, format!("{msg}: {err}")))?;
                    ensure_momentum_wire_cache(&mut detailed.momentum);

                    let hash = detailed.momentum.hash;
                    let height = detailed.momentum.height;
                    let prev_hash = detailed.momentum.previous_hash;

                    p.mark_block(hash);
                    p.set_head(hash);

                    let head = self.chainman.current_block();
                    let child = height == head.height.saturating_add(1) && prev_hash == head.hash;
                    let mut enqueue = self.sync_info().state == SyncState::SyncDone;
                    if !enqueue && child && !self.downloader.processing() {
                        enqueue = self
                            .gossip_children
                            .admit(&p.id, head.hash, || self.chainman.current_block());
                    }
                    if enqueue {
                        let _ = self.fetcher.enqueue(&p.id, Arc::new(detailed)).await;
                    }
                    if height > p.td() {
                        p.set_td(height);
                    }
                    if !child && height > head.height {
                        self.request_sync();
                    }
                    Ok(())
                }

                TX_MSG => {
                    let raw = msg.payload.read_all();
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
                                &Error::msg(format!("add_account_blocks panicked: {join_err}")),
                            );
                        }
                    }
                    Ok(())
                }

                other => Err(err_resp(ErrCode::InvalidMsgCode, format!("{other}"))),
            }
        }

        /// Propagates a momentum to a subset of peers and/or announces its hash
        /// (`BroadcastMomentum`).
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
                    let payload = match encode_detailed_momentum(&dm) {
                        Ok(b) => Bytes::from(b),
                        Err(err) => {
                            tracing::error!(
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
                            BroadcastMsg::new(NEW_BLOCK_MSG, payload.clone()),
                        ) {
                            EnqueueResult::Enqueued => queued += 1,
                            EnqueueResult::QueueFull => {
                                dropped += 1;
                                tracing::debug!(
                                    target: targets::PROTOCOL,
                                    peer_id = %p.id,
                                    momentum_identifier = ?detailed.momentum.identifier(),
                                    "dropped momentum propagation, broadcast queue full"
                                );
                            }
                            EnqueueResult::QueueClosed => {}
                        }
                    }
                    tracing::info!(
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
                let mut buf = Vec::with_capacity(hashes.length());
                hashes.encode(&mut buf);
                let payload = Bytes::from(buf);
                let (mut queued, mut dropped) = (0usize, 0usize);
                for p in announce {
                    match p.queue_new_block_hashes(
                        &hashes,
                        BroadcastMsg::new(NEW_BLOCK_HASHES_MSG, payload.clone()),
                    ) {
                        EnqueueResult::Enqueued => queued += 1,
                        EnqueueResult::QueueFull => {
                            dropped += 1;
                            tracing::debug!(
                                target: targets::PROTOCOL,
                                peer_id = %p.id,
                                momentum_identifier = ?detailed.momentum.identifier(),
                                "dropped momentum announcement, broadcast queue full"
                            );
                        }
                        EnqueueResult::QueueClosed => {}
                    }
                }
                tracing::info!(
                    target: targets::PROTOCOL,
                    num_peers = queued,
                    dropped = dropped,
                    momentum_identifier = ?detailed.momentum.identifier(),
                    "announced momentum to peers"
                );
            }
        }

        /// Propagates an account block to all peers not known to have it
        /// (`BroadcastAccountBlock`).
        pub fn broadcast_account_block(&self, tx: &AccountBlock) {
            let peers = self.peers.peers_without_tx(tx.hash);
            if peers.is_empty() {
                return;
            }
            let txs = std::slice::from_ref(tx);
            let payload = match encode_account_blocks(txs) {
                Ok(b) => Bytes::from(b),
                Err(err) => {
                    tracing::error!(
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
                match p.queue_transactions(txs, BroadcastMsg::new(TX_MSG, payload.clone())) {
                    EnqueueResult::Enqueued => queued += 1,
                    EnqueueResult::QueueFull => {
                        overflowed += 1;
                        tracing::debug!(
                            target: targets::PROTOCOL,
                            peer_id = %p.id,
                            account_block_header = ?tx.header(),
                            "broadcast queue full, disconnecting peer"
                        );
                    }
                    EnqueueResult::QueueClosed => {}
                }
            }
            tracing::info!(
                target: targets::PROTOCOL,
                num_peers = queued,
                overflowed = overflowed,
                account_block_header = ?tx.header(),
                "propagated account-block to peers"
            );
        }

        /// Reports current sync state and frontier/target heights (`SyncInfo`).
        pub fn sync_info(&self) -> SyncInfo {
            self.sync_info_inner()
        }

        /// Accessor for the peer set (used by node/RPC/tests).
        pub fn peers(&self) -> &Arc<PeerSet> {
            &self.peers
        }

        /// Accessor for the downloader (used by tests).
        pub fn downloader(&self) -> &Arc<Downloader> {
            &self.downloader
        }

        /// Accessor for the fetcher (used by tests).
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
