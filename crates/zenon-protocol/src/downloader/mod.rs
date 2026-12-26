//! Manual full chain synchronisation (1:1 port of Go `protocol/downloader/`).
//!
//! Uses `zenon_common::{cancel::CancellationToken, sync::{Mutex, RwLock}, logs}`,
//! `std::collections::hash_map::RandomState` (C6), and typed [`ProtocolError`].

pub mod events;
pub mod peer;
pub mod queue;

#[cfg(test)]
mod tests;

use std::collections::hash_map::RandomState;
use std::collections::{HashMap, HashSet, VecDeque};
use std::fmt;
#[cfg(test)]
use std::future::Future;
#[cfg(test)]
use std::pin::Pin;
use std::sync::atomic::{AtomicI32, Ordering};
use std::sync::Arc;

use tokio::sync::mpsc;
use tokio::time::{Duration, Instant, MissedTickBehavior};
use zenon_common::cancel::CancellationToken;
use zenon_common::logs::targets;
use zenon_common::sync::{lock_rank, Mutex, RwLock};
use zenon_common::types::{Hash, HashHeight};
use zenon_common::{zdebug, zerror, zinfo, zwarn};
use zenon_nom::{DetailedMomentum, Momentum};

pub use events::{DoneEvent, FailedEvent, StartEvent};
pub use peer::{AbsoluteHashFetcherFn, BlockFetcherFn, FetchFuture, RelativeHashFetcherFn};
pub use queue::DEFAULT_BLOCK_CACHE_LIMIT;

use crate::clock::{process_exit_fatal_handler, FatalHandler, LocalTaskTracker};
use crate::error::ProtocolError;
use crate::interfaces::InsertChainResult;
use peer::{Peer, PeerSet};
use queue::Queue;

/// Constant to check for new protocol support (`eth61`).
pub const ETH61: i32 = 61;

/// Retained from the upstream downloader (`MinHashFetch`).
pub const MIN_HASH_FETCH: usize = 512;
/// Number of hashes requested per retrieval request (`MaxHashFetch`).
pub const MAX_HASH_FETCH: usize = 512;
/// Maximum number of momentums requested from (and served to) a peer per request (`MaxBlockFetch`).
pub const MAX_BLOCK_FETCH: usize = 128;

pub const DEFAULT_HASH_TTL: Duration = Duration::from_secs(5);
pub const DEFAULT_BLOCK_SOFT_TTL: Duration = Duration::from_secs(3);
pub const DEFAULT_BLOCK_HARD_TTL: Duration = Duration::from_secs(9);
pub const DEFAULT_CROSS_CHECK_CYCLE: Duration = Duration::from_secs(1);
pub const DEFAULT_STALL_TIMEOUT: Duration = Duration::from_secs(36);

pub const DEFAULT_MAX_QUEUED_HASHES: usize = 256 * 1024;
pub const DEFAULT_MAX_BANNED_HASHES: usize = 4096;
pub const DEFAULT_MAX_BLOCK_PROCESS: usize = 256;

/// Per-instance timing and sizing configuration for [`Downloader`].
#[derive(Debug, Clone, Copy)]
pub struct Config {
    pub hash_ttl: Duration,
    pub block_soft_ttl: Duration,
    pub block_hard_ttl: Duration,
    pub cross_check_cycle: Duration,
    pub stall_timeout: Duration,
    pub max_queued_hashes: usize,
    pub max_banned_hashes: usize,
    pub max_block_process: usize,
    pub block_cache_limit: usize,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            hash_ttl: DEFAULT_HASH_TTL,
            block_soft_ttl: DEFAULT_BLOCK_SOFT_TTL,
            block_hard_ttl: DEFAULT_BLOCK_HARD_TTL,
            cross_check_cycle: DEFAULT_CROSS_CHECK_CYCLE,
            stall_timeout: DEFAULT_STALL_TIMEOUT,
            max_queued_hashes: DEFAULT_MAX_QUEUED_HASHES,
            max_banned_hashes: DEFAULT_MAX_BANNED_HASHES,
            max_block_process: DEFAULT_MAX_BLOCK_PROCESS,
            block_cache_limit: DEFAULT_BLOCK_CACHE_LIMIT,
        }
    }
}

pub type HashCheckFn = Arc<dyn Fn(Hash) -> bool + Send + Sync>;
pub type BlockRetrievalFn = Arc<dyn Fn(Hash) -> Option<Arc<DetailedMomentum>> + Send + Sync>;
pub type HeadRetrievalFn = Arc<dyn Fn() -> Momentum + Send + Sync>;
pub type ChainInsertFn = Arc<dyn Fn(&[Arc<DetailedMomentum>]) -> InsertChainResult + Send + Sync>;
pub type PeerDropFn = Arc<dyn Fn(&str) + Send + Sync>;
pub type PeerRejectFn = Arc<dyn Fn(&str, ProtocolError) + Send + Sync>;

#[cfg(test)]
pub(crate) type SynchroniseMockFn =
    Box<dyn Fn(&str, Hash) -> Result<(), ProtocolError> + Send + Sync>;
#[cfg(test)]
pub(crate) type ProcessHookFn =
    Arc<dyn Fn(Vec<Block>) -> Pin<Box<dyn Future<Output = ()> + Send + 'static>> + Send + Sync>;

pub(crate) struct BlockPack {
    pub(crate) peer_id: String,
    pub(crate) blocks: Vec<Arc<DetailedMomentum>>,
}

pub(crate) struct HashPack {
    pub(crate) peer_id: String,
    pub(crate) hashes: Vec<Hash>,
}

#[allow(dead_code)]
pub(crate) struct CrossCheck {
    pub(crate) expire: Instant,
    pub(crate) parent: Hash,
}

#[derive(Clone)]
pub struct Block {
    pub raw_block: Arc<DetailedMomentum>,
    pub origin_peer: String,
    pub(crate) session: Option<Arc<Session>>,
}

impl fmt::Debug for Block {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Block")
            .field("height", &self.raw_block.momentum.height)
            .field("hash", &self.raw_block.momentum.hash)
            .field("origin_peer", &self.origin_peer)
            .field("session_peer", &self.session.as_ref().map(|s| &s.peer))
            .finish()
    }
}

pub(crate) struct Session {
    pub(crate) peer: String,
    head: Mutex<Hash>,
}

impl Session {
    pub(crate) fn new(peer: &str, head: Hash) -> Arc<Self> {
        Arc::new(Self {
            peer: peer.to_string(),
            head: Mutex::with_rank(head, lock_rank::L6),
        })
    }

    pub(crate) fn imported(&self, hash: Hash) {
        *self.head.lock() = hash;
    }

    pub(crate) fn knows_head(&self, hash: Hash) -> bool {
        *self.head.lock() == hash
    }
}

pub(crate) struct ImportState {
    pub(crate) start: Option<Instant>,
    pub(crate) queue: VecDeque<Block>,
    pub(crate) done: usize,
}

pub(crate) struct CancelTokens {
    pub(crate) cancel: Option<CancellationToken>,
    pub(crate) abort: CancellationToken,
    pub(crate) quit: CancellationToken,
}

pub(crate) struct DownloaderInner {
    pub(crate) config: Config,
    pub(crate) queue: Queue,
    pub(crate) peers: PeerSet,
    pub(crate) checks: Mutex<HashMap<Hash, CrossCheck, RandomState>>,
    pub(crate) banned: Mutex<HashSet<Hash, RandomState>>,
    pub(crate) interrupt: AtomicI32,
    pub(crate) import_state: Mutex<ImportState>,

    #[cfg(test)]
    pub(crate) process_hook: Mutex<Option<ProcessHookFn>>,

    pub(crate) has_block: HashCheckFn,
    pub(crate) get_block: BlockRetrievalFn,
    pub(crate) head_block: HeadRetrievalFn,
    pub(crate) insert_chain: ChainInsertFn,
    pub(crate) drop_peer: PeerDropFn,
    pub(crate) reject_peer: Option<PeerRejectFn>,
    pub(crate) fatal: FatalHandler,

    #[cfg(test)]
    pub(crate) synchronise_mock: Mutex<Option<SynchroniseMockFn>>,
    pub(crate) synchronising: AtomicI32,
    pub(crate) processing: AtomicI32,
    pub(crate) notified: AtomicI32,

    pub(crate) hash_tx: mpsc::Sender<HashPack>,
    pub(crate) hash_rx: tokio::sync::Mutex<mpsc::Receiver<HashPack>>,
    pub(crate) block_tx: mpsc::Sender<BlockPack>,
    pub(crate) block_rx: tokio::sync::Mutex<mpsc::Receiver<BlockPack>>,
    pub(crate) process_tx: mpsc::Sender<bool>,
    pub(crate) process_rx: tokio::sync::Mutex<mpsc::Receiver<bool>>,

    pub(crate) cancel_lock: RwLock<CancelTokens>,
    pub(crate) tracker: LocalTaskTracker,
}

/// Performs bulk momentum synchronisation against remote peers (`Downloader`).
pub struct Downloader {
    pub(crate) inner: Arc<DownloaderInner>,
}

impl Downloader {
    pub fn new(
        has_block: HashCheckFn,
        get_block: BlockRetrievalFn,
        head_block: HeadRetrievalFn,
        insert_chain: ChainInsertFn,
        drop_peer: PeerDropFn,
        reject_peer: Option<PeerRejectFn>,
    ) -> Arc<Self> {
        Self::with_config(
            Config::default(),
            has_block,
            get_block,
            head_block,
            insert_chain,
            drop_peer,
            reject_peer,
        )
    }

    pub fn with_config(
        config: Config,
        has_block: HashCheckFn,
        get_block: BlockRetrievalFn,
        head_block: HeadRetrievalFn,
        insert_chain: ChainInsertFn,
        drop_peer: PeerDropFn,
        reject_peer: Option<PeerRejectFn>,
    ) -> Arc<Self> {
        Self::with_config_and_fatal(
            config,
            has_block,
            get_block,
            head_block,
            insert_chain,
            drop_peer,
            reject_peer,
            process_exit_fatal_handler(),
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn with_config_and_fatal(
        config: Config,
        has_block: HashCheckFn,
        get_block: BlockRetrievalFn,
        head_block: HeadRetrievalFn,
        insert_chain: ChainInsertFn,
        drop_peer: PeerDropFn,
        reject_peer: Option<PeerRejectFn>,
        fatal: FatalHandler,
    ) -> Arc<Self> {
        let (hash_tx, hash_rx) = mpsc::channel(1);
        let (block_tx, block_rx) = mpsc::channel(1);
        let (process_tx, process_rx) = mpsc::channel(1);

        Arc::new(Self {
            inner: Arc::new(DownloaderInner {
                queue: Queue::new(config.block_cache_limit),
                peers: PeerSet::new(),
                checks: Mutex::with_rank(HashMap::with_hasher(RandomState::new()), lock_rank::L6),
                banned: Mutex::with_rank(HashSet::with_hasher(RandomState::new()), lock_rank::L6),
                config,
                interrupt: AtomicI32::new(0),
                import_state: Mutex::with_rank(
                    ImportState {
                        start: None,
                        queue: VecDeque::new(),
                        done: 0,
                    },
                    lock_rank::L6,
                ),
                #[cfg(test)]
                process_hook: Mutex::with_rank(None, lock_rank::L6),
                has_block,
                get_block,
                head_block,
                insert_chain,
                drop_peer,
                reject_peer,
                fatal,
                #[cfg(test)]
                synchronise_mock: Mutex::with_rank(None, lock_rank::L6),
                synchronising: AtomicI32::new(0),
                processing: AtomicI32::new(0),
                notified: AtomicI32::new(0),
                hash_tx,
                hash_rx: tokio::sync::Mutex::new(hash_rx),
                block_tx,
                block_rx: tokio::sync::Mutex::new(block_rx),
                process_tx,
                process_rx: tokio::sync::Mutex::new(process_rx),
                cancel_lock: RwLock::with_rank(
                    CancelTokens {
                        cancel: None,
                        abort: CancellationToken::new(),
                        quit: CancellationToken::new(),
                    },
                    lock_rank::L5,
                ),
                tracker: LocalTaskTracker::new(),
            }),
        })
    }

    pub fn stats(&self) -> (usize, usize, usize, Duration) {
        let (pending, cached) = self.inner.queue.size();

        let mut imp = self.inner.import_state.lock();
        while let Some(front) = imp.queue.front() {
            if !(self.inner.has_block)(front.raw_block.momentum.hash) {
                break;
            }
            imp.queue.pop_front();
            imp.done += 1;
        }
        let importing = imp.queue.len();

        let mut estimate = Duration::ZERO;
        if imp.done > 0 {
            let elapsed = imp.start.map_or(Duration::ZERO, |s| s.elapsed());
            let total = (pending + cached + importing) as u128;
            let nanos = (elapsed.as_nanos() / imp.done as u128).saturating_mul(total);
            estimate = Duration::from_nanos(nanos.min(u64::MAX as u128) as u64);
        }
        (pending, cached, importing, estimate)
    }

    pub fn synchronising(&self) -> bool {
        self.inner.synchronising.load(Ordering::SeqCst) > 0
    }

    pub fn processing(&self) -> bool {
        self.inner.processing.load(Ordering::SeqCst) > 0
    }

    pub fn import_pending(&self) -> bool {
        if self.inner.queue.get_head_block().is_some() {
            return true;
        }
        self.processing()
    }

    /// The hashes of `blocks` the running session has queued, cached or handed to
    /// its importer. It imports those itself, so no other importer may take them.
    pub fn claimed(&self, blocks: &[Arc<DetailedMomentum>]) -> HashSet<Hash> {
        self.inner.queue.claimed(blocks)
    }

    pub fn has(&self, hash: Hash) -> bool {
        self.inner.queue.has(hash)
    }

    pub fn register_peer(
        &self,
        id: &str,
        version: i32,
        head: Hash,
        get_rel_hashes: RelativeHashFetcherFn,
        get_abs_hashes: AbsoluteHashFetcherFn,
        get_blocks: BlockFetcherFn,
    ) -> Result<(), ProtocolError> {
        if self.inner.banned.lock().contains(&head) {
            zdebug!(target: targets::PROTOCOL, peer_id = id, "Register rejected, head hash banned");
            return Err(ProtocolError::BannedHead);
        }
        zdebug!(target: targets::PROTOCOL, peer_id = id, "Registering peer");
        let peer = Arc::new(Peer::new(
            id,
            version,
            head,
            get_rel_hashes,
            get_abs_hashes,
            get_blocks,
        ));
        if let Err(err) = self.inner.peers.register(peer) {
            zerror!(target: targets::PROTOCOL, reason = %err, "Register failed");
            return Err(err);
        }
        Ok(())
    }

    pub fn unregister_peer(&self, id: &str) -> Result<(), ProtocolError> {
        zdebug!(target: targets::PROTOCOL, peer_id = id, "Unregistering peer");
        if let Err(err) = self.inner.peers.unregister(id) {
            zerror!(target: targets::PROTOCOL, reason = %err, "Unregister failed");
            return Err(err);
        }
        Ok(())
    }

    pub async fn synchronise(
        &self,
        id: &str,
        head: Hash,
        td: u64,
    ) -> (bool, Option<ProtocolError>) {
        zdebug!(target: targets::PROTOCOL, peer_id = id, head = %head, td = td, "Attempting synchronisation");

        let res = self.inner.synchronise_internal(id, head, td).await;
        let err = res.err();
        let attempted = match &err {
            None => true,
            Some(e) => !matches!(
                e,
                ProtocolError::Busy
                    | ProtocolError::PendingQueue
                    | ProtocolError::UnknownPeer
                    | ProtocolError::DownloaderTerminated
            ),
        };

        if let Some(ref e) = err {
            if let Some(in_flight) = e.stall_no_progress_in_flight() {
                if in_flight == 0 {
                    zinfo!(target: targets::PROTOCOL, peer_id = id, reason = %e, "Removing peer");
                    (self.inner.drop_peer)(id);
                } else {
                    zinfo!(target: targets::PROTOCOL, peer_id = id, reason = %e, "Synchronisation aborted");
                }
                return (attempted, err);
            }
            match e {
                ProtocolError::Busy => {
                    zdebug!(target: targets::PROTOCOL, "Synchronisation already in progress");
                }
                ProtocolError::Timeout
                | ProtocolError::BadPeer
                | ProtocolError::StallingPeer
                | ProtocolError::BannedHead
                | ProtocolError::EmptyHashSet
                | ProtocolError::PeersUnavailable
                | ProtocolError::InvalidChain
                | ProtocolError::CrossCheckFailed => {
                    zinfo!(target: targets::PROTOCOL, peer_id = id, reason = %e, "Removing peer");
                    (self.inner.drop_peer)(id);
                }
                ProtocolError::PendingQueue | ProtocolError::DownloaderTerminated => {
                    zdebug!(target: targets::PROTOCOL, reason = %e, "Synchronisation aborted");
                }
                ProtocolError::StallCacheFull => {
                    zinfo!(target: targets::PROTOCOL, reason = %e, "Synchronisation aborted");
                }
                _ => {
                    zwarn!(target: targets::PROTOCOL, reason = %e, "Synchronisation failed");
                }
            }
        } else {
            zdebug!(target: targets::PROTOCOL, "Synchronisation completed");
        }
        (attempted, err)
    }

    pub async fn deliver_blocks(
        &self,
        id: &str,
        blocks: Vec<Arc<DetailedMomentum>>,
        abort: Option<CancellationToken>,
    ) -> Result<(), ProtocolError> {
        if self.inner.synchronising.load(Ordering::SeqCst) == 0 {
            return Err(ProtocolError::NoSyncActive);
        }
        let cancel = self.inner.cancel_lock.read().cancel.clone();
        let Some(cancel) = cancel else {
            return Err(ProtocolError::NoSyncActive);
        };

        let pack = BlockPack {
            peer_id: id.to_string(),
            blocks,
        };
        tokio::select! {
            res = self.inner.block_tx.send(pack) => {
                res.map_err(|_| ProtocolError::NoSyncActive)
            }
            _ = cancel.cancelled() => Err(ProtocolError::NoSyncActive),
            _ = wait_cancelled(&abort) => Err(ProtocolError::PeerClosed),
        }
    }

    pub async fn deliver_hashes(
        &self,
        id: &str,
        hashes: Vec<Hash>,
        abort: Option<CancellationToken>,
    ) -> Result<(), ProtocolError> {
        if self.inner.synchronising.load(Ordering::SeqCst) == 0 {
            return Err(ProtocolError::NoSyncActive);
        }
        let cancel = self.inner.cancel_lock.read().cancel.clone();
        let Some(cancel) = cancel else {
            return Err(ProtocolError::NoSyncActive);
        };

        let pack = HashPack {
            peer_id: id.to_string(),
            hashes,
        };
        tokio::select! {
            res = self.inner.hash_tx.send(pack) => {
                res.map_err(|_| ProtocolError::NoSyncActive)
            }
            _ = cancel.cancelled() => Err(ProtocolError::NoSyncActive),
            _ = wait_cancelled(&abort) => Err(ProtocolError::PeerClosed),
        }
    }

    pub async fn terminate(&self) {
        self.inner.terminate().await;
    }
}

async fn wait_cancelled(token: &Option<CancellationToken>) {
    match token {
        Some(t) => t.cancelled().await,
        None => std::future::pending().await,
    }
}

fn is_cancelled(token: &Option<CancellationToken>) -> bool {
    token.as_ref().is_some_and(CancellationToken::is_cancelled)
}

struct SyncFlagGuard<'a>(&'a AtomicI32);
impl Drop for SyncFlagGuard<'_> {
    fn drop(&mut self) {
        self.0.store(0, Ordering::SeqCst);
    }
}

struct EndSessionGuard<'a>(&'a DownloaderInner);
impl Drop for EndSessionGuard<'_> {
    fn drop(&mut self) {
        self.0.end_session();
    }
}

struct ProcessGuard<'a>(&'a DownloaderInner);
impl Drop for ProcessGuard<'_> {
    fn drop(&mut self) {
        {
            let mut imp = self.0.import_state.lock();
            imp.queue.clear();
            imp.done = 0;
        }
        self.0.queue.finish_import();
        self.0.processing.store(0, Ordering::SeqCst);
    }
}

impl DownloaderInner {
    pub(crate) fn spawn_peer_fetch(&self, fut: FetchFuture) {
        let tokens = self.cancel_lock.read();
        if tokens.quit.is_cancelled() {
            return;
        }
        let quit = tokens.quit.clone();
        self.tracker.spawn(async move {
            tokio::select! {
                _ = fut => {}
                _ = quit.cancelled() => {}
            }
        });
    }

    pub(crate) fn spawn_process(self: &Arc<Self>) {
        let tokens = self.cancel_lock.read();
        if tokens.quit.is_cancelled() {
            return;
        }
        let inner = Arc::clone(self);
        self.tracker.spawn(async move {
            inner.process().await;
        });
    }

    pub(crate) async fn synchronise_internal(
        self: &Arc<Self>,
        id: &str,
        hash: Hash,
        td: u64,
    ) -> Result<(), ProtocolError> {
        #[cfg(test)]
        {
            let mock = self.synchronise_mock.lock();
            if let Some(ref f) = *mock {
                return f(id, hash);
            }
        }

        if self
            .synchronising
            .compare_exchange(0, 1, Ordering::SeqCst, Ordering::SeqCst)
            .is_err()
        {
            return Err(ProtocolError::Busy);
        }
        let _sync_guard = SyncFlagGuard(&self.synchronising);

        if self.banned.lock().contains(&hash) {
            return Err(ProtocolError::BannedHead);
        }
        if self
            .notified
            .compare_exchange(0, 1, Ordering::SeqCst, Ordering::SeqCst)
            .is_ok()
        {
            zinfo!(target: targets::PROTOCOL, peer_id = id, hash = %hash, td = td, "Block synchronisation started");
        }

        let (_, cached) = self.queue.size();
        if cached > 0 && self.queue.get_head_block().is_some() {
            return Err(ProtocolError::PendingQueue);
        }
        self.queue.reset();
        self.peers.reset();
        self.checks.lock().clear();
        let _ = self.process_rx.lock().await.try_recv();

        {
            let mut tokens = self.cancel_lock.write();
            if self.interrupt.load(Ordering::SeqCst) == 1 {
                return Err(ProtocolError::DownloaderTerminated);
            }
            tokens.cancel = Some(CancellationToken::new());
            tokens.abort = CancellationToken::new();
        }
        let _end_guard = EndSessionGuard(self);

        let Some(p) = self.peers.peer(id) else {
            return Err(ProtocolError::UnknownPeer);
        };
        self.sync_with_peer(p, hash, td).await
    }

    pub(crate) async fn sync_with_peer(
        self: &Arc<Self>,
        p: Arc<Peer>,
        _hash: Hash,
        td: u64,
    ) -> Result<(), ProtocolError> {
        let result = self.sync_with_peer_inner(p, td).await;
        if result.is_err() {
            self.cancel();
        }
        result
    }

    async fn sync_with_peer_inner(
        self: &Arc<Self>,
        p: Arc<Peer>,
        td: u64,
    ) -> Result<(), ProtocolError> {
        zinfo!(target: targets::PROTOCOL, peer_id = %p.id, version = p.version, "Synchronizing with the zenon network");
        let head_hash = (self.head_block)().hash;
        self.queue.set_session(Some(Session::new(&p.id, head_hash)));

        match p.version {
            ETH61 => {
                let number = self.find_ancestor(&p).await?;
                let next_height = number.saturating_add(1);
                let (err_tx, mut err_rx) = mpsc::channel::<Result<(), ProtocolError>>(2);

                let (h_handle, b_handle) = {
                    let tokens = self.cancel_lock.read();
                    if tokens.quit.is_cancelled() {
                        return Err(ProtocolError::DownloaderTerminated);
                    }
                    let d1 = Arc::clone(self);
                    let p1 = Arc::clone(&p);
                    let tx1 = err_tx.clone();
                    let h = self.tracker.spawn(async move {
                        let res = d1.fetch_hashes(&p1, td, next_height).await;
                        let _ = tx1.send(res).await;
                    });

                    let d2 = Arc::clone(self);
                    let tx2 = err_tx;
                    let b = self.tracker.spawn(async move {
                        let res = d2.fetch_blocks(next_height).await;
                        let _ = tx2.send(res).await;
                    });
                    (h, b)
                };

                let first = err_rx
                    .recv()
                    .await
                    .unwrap_or(Err(ProtocolError::CancelBlockFetch));
                if let Err(err) = first {
                    self.cancel();
                    let _ = err_rx.recv().await;
                    let _ = h_handle.await;
                    let _ = b_handle.await;
                    return Err(err);
                }
                zinfo!(target: targets::PROTOCOL, "Synchronization completed");
                let second = err_rx
                    .recv()
                    .await
                    .unwrap_or(Err(ProtocolError::CancelBlockFetch));
                let _ = h_handle.await;
                let _ = b_handle.await;
                second
            }
            _ => {
                zerror!(target: targets::PROTOCOL, version = p.version, "Unsupported zenon protocol");
                Err(ProtocolError::BadPeer)
            }
        }
    }

    pub(crate) fn cancel(&self) {
        {
            let tokens = self.cancel_lock.write();
            if let Some(ref cancel) = tokens.cancel {
                cancel.cancel();
            }
            tokens.abort.cancel();
        }
        self.queue.reset();
    }

    pub(crate) fn end_session(&self) {
        let tokens = self.cancel_lock.write();
        if let Some(ref cancel) = tokens.cancel {
            cancel.cancel();
        }
    }

    pub(crate) async fn terminate(&self) {
        self.interrupt.store(1, Ordering::SeqCst);
        {
            let tokens = self.cancel_lock.write();
            tokens.quit.cancel();
            self.tracker.close();
        }
        self.cancel();
        self.tracker.wait().await;
    }

    pub(crate) async fn find_ancestor(&self, p: &Peer) -> Result<u64, ProtocolError> {
        zinfo!(target: targets::PROTOCOL, peer = %p, "looking for common ancestor");

        let cancel = self.cancel_lock.read().cancel.clone();

        let head = (self.head_block)().height;
        let from = head.saturating_sub(MAX_HASH_FETCH as u64);
        self.spawn_peer_fetch((p.get_abs_hashes)(from, MAX_HASH_FETCH));

        let mut number = 0u64;
        let mut hash = Hash::ZERO;
        let timeout = tokio::time::sleep(self.config.hash_ttl);
        tokio::pin!(timeout);

        let mut hash_rx = self.hash_rx.lock().await;
        let mut block_rx = self.block_rx.lock().await;

        let mut finished = false;
        while !finished {
            tokio::select! {
                _ = wait_cancelled(&cancel) => {
                    return Err(ProtocolError::CancelHashFetch);
                }
                maybe_pack = hash_rx.recv() => {
                    let Some(hash_pack) = maybe_pack else {
                        return Err(ProtocolError::CancelHashFetch);
                    };
                    if hash_pack.peer_id != p.id {
                        zinfo!(target: targets::PROTOCOL, peer_id = %hash_pack.peer_id, "Received hashes from incorrect peer");
                        continue;
                    }
                    let hashes = hash_pack.hashes;
                    if hashes.is_empty() {
                        zinfo!(target: targets::PROTOCOL, peer = %p, "empty head hash set");
                        return Err(ProtocolError::EmptyHashSet);
                    }
                    if hashes.len() > MAX_HASH_FETCH {
                        zinfo!(target: targets::PROTOCOL, peer = %p, num_hashes = hashes.len(), "oversized head hash set");
                        return Err(ProtocolError::BadPeer);
                    }
                    finished = true;
                    for (i, &h) in hashes.iter().enumerate() {
                        if !(self.has_block)(h) {
                            continue;
                        }
                        let Some(detailed) = (self.get_block)(h) else {
                            continue;
                        };
                        let height = detailed.momentum.height;
                        let Some(top) = height.checked_add(i as u64) else {
                            zinfo!(target: targets::PROTOCOL, peer = %p, momentum_height = height, index = i, num_hashes = hashes.len(), from = from, "head hash set outside requested range");
                            return Err(ProtocolError::BadPeer);
                        };
                        let span = (hashes.len() - 1) as u64;
                        let low = if from == 0 { 1 } else { from };
                        let max_top = from.saturating_add(MAX_HASH_FETCH as u64 - 1);
                        if height < low || top > max_top || top < span || top - span < low {
                            zinfo!(target: targets::PROTOCOL, peer = %p, momentum_height = height, index = i, num_hashes = hashes.len(), from = from, "head hash set outside requested range");
                            return Err(ProtocolError::BadPeer);
                        }
                        number = height;
                        hash = h;
                        break;
                    }
                }
                _ = block_rx.recv() => {}
                _ = &mut timeout => {
                    zinfo!(target: targets::PROTOCOL, peer = %p, "head hash timeout");
                    return Err(ProtocolError::Timeout);
                }
            }
        }

        if !hash.is_zero() {
            zinfo!(target: targets::PROTOCOL, peer = %p, number = number, hash_prefix = ?&hash.0[..4], "common ancestor");
            return Ok(number);
        }

        let (mut start, mut end) = (0u64, head);
        while start.saturating_add(1) < end {
            let check = start + (end - start) / 2;

            let timeout = tokio::time::sleep(self.config.hash_ttl);
            tokio::pin!(timeout);
            self.spawn_peer_fetch((p.get_abs_hashes)(check, 1));

            let mut arrived = false;
            while !arrived {
                tokio::select! {
                    _ = wait_cancelled(&cancel) => {
                        return Err(ProtocolError::CancelHashFetch);
                    }
                    maybe_pack = hash_rx.recv() => {
                        let Some(hash_pack) = maybe_pack else {
                            return Err(ProtocolError::CancelHashFetch);
                        };
                        if hash_pack.peer_id != p.id {
                            zinfo!(target: targets::PROTOCOL, peer_id = %hash_pack.peer_id, "Received hashes from incorrect peer");
                            continue;
                        }
                        let hashes = hash_pack.hashes;
                        if hashes.len() != 1 {
                            zinfo!(target: targets::PROTOCOL, peer = %p, num_hashes = hashes.len(), "invalid search hash set");
                            return Err(ProtocolError::BadPeer);
                        }
                        arrived = true;

                        let Some(detailed) = (self.get_block)(hashes[0]) else {
                            end = check;
                            continue;
                        };
                        let block = &detailed.momentum;
                        if block.height != check {
                            zinfo!(target: targets::PROTOCOL, peer = %p, momentum_height = block.height, wanted_height = check, "non requested hash");
                            return Err(ProtocolError::BadPeer);
                        }
                        start = check;
                    }
                    _ = block_rx.recv() => {}
                    _ = &mut timeout => {
                        zinfo!(target: targets::PROTOCOL, peer = %p, "search hash timeout");
                        return Err(ProtocolError::Timeout);
                    }
                }
            }
        }
        Ok(start)
    }

    pub(crate) async fn fetch_hashes(
        &self,
        p: &Peer,
        _td: u64,
        mut from: u64,
    ) -> Result<(), ProtocolError> {
        zinfo!(target: targets::PROTOCOL, peer = %p, from_height = from, "downloading hashes from");

        let cancel = self.cancel_lock.read().cancel.clone();
        let mut hash_rx = self.hash_rx.lock().await;

        let timeout = tokio::time::sleep(Duration::ZERO);
        tokio::pin!(timeout);

        zdebug!(target: targets::PROTOCOL, peer = %p, max_hash_fetch = MAX_HASH_FETCH, from = from, "fetching hashes");
        self.spawn_peer_fetch((p.get_abs_hashes)(from, MAX_HASH_FETCH));
        timeout
            .as_mut()
            .reset(Instant::now() + self.config.hash_ttl);

        loop {
            tokio::select! {
                _ = wait_cancelled(&cancel) => {
                    return Err(ProtocolError::CancelHashFetch);
                }
                maybe_pack = hash_rx.recv() => {
                    let Some(mut hash_pack) = maybe_pack else {
                        return Err(ProtocolError::CancelHashFetch);
                    };
                    if hash_pack.peer_id != p.id {
                        zinfo!(target: targets::PROTOCOL, peer_id = %hash_pack.peer_id, "Received hashes from incorrect peer");
                        continue;
                    }

                    if hash_pack.hashes.len() > MAX_HASH_FETCH {
                        zinfo!(target: targets::PROTOCOL, peer = %p, num_hashes = hash_pack.hashes.len(), "oversized hash set, truncating");
                        let drop_count = hash_pack.hashes.len() - MAX_HASH_FETCH;
                        hash_pack.hashes.drain(..drop_count);
                    }
                    if hash_pack.hashes.is_empty() {
                        zinfo!(target: targets::PROTOCOL, peer = %p, "no available hashes");
                        tokio::select! {
                            _ = self.process_tx.send(false) => {}
                            _ = wait_cancelled(&cancel) => {}
                        }
                        return Ok(());
                    }

                    zdebug!(target: targets::PROTOCOL, peer = %p, num_momentums = hash_pack.hashes.len(), from_height = from, "inserting momentums");
                    let inserts = self.queue.insert(&hash_pack.hashes, true);
                    if inserts.len() != hash_pack.hashes.len() {
                        zinfo!(target: targets::PROTOCOL, peer = %p, "stale hashes");
                        return Err(ProtocolError::BadPeer);
                    }

                    if self.queue.pending() >= self.config.max_queued_hashes {
                        tokio::select! {
                            _ = self.process_tx.send(false) => {}
                            _ = wait_cancelled(&cancel) => {}
                        }
                        return Ok(());
                    }
                    let _ = self.process_tx.try_send(true);

                    from = from.saturating_add(hash_pack.hashes.len() as u64);
                    zdebug!(target: targets::PROTOCOL, peer = %p, max_hash_fetch = MAX_HASH_FETCH, from = from, "fetching hashes");
                    self.spawn_peer_fetch((p.get_abs_hashes)(from, MAX_HASH_FETCH));
                    timeout.as_mut().reset(Instant::now() + self.config.hash_ttl);
                }
                _ = &mut timeout => {
                    zinfo!(target: targets::PROTOCOL, peer = %p, "hash request timed out");
                    return Err(ProtocolError::Timeout);
                }
            }
        }
    }

    pub(crate) async fn fetch_blocks(self: &Arc<Self>, from: u64) -> Result<(), ProtocolError> {
        zinfo!(target: targets::PROTOCOL, from_height = from, "Downloading momentums");

        let cancel = self.cancel_lock.read().cancel.clone();
        let mut block_rx = self.block_rx.lock().await;
        let mut process_rx = self.process_rx.lock().await;

        let tick_period = Duration::from_millis(100);
        let mut ticker = tokio::time::interval_at(Instant::now() + tick_period, tick_period);
        ticker.set_missed_tick_behavior(MissedTickBehavior::Skip);

        let (update_tx, mut update_rx) = mpsc::channel::<()>(1);

        self.queue.prepare(from);
        let mut finished = false;

        let mut last_handover = Instant::now();
        let mut last_offset = self.queue.block_offset();

        let result: Result<(), ProtocolError> = loop {
            tokio::select! {
                _ = wait_cancelled(&cancel) => {
                    break Err(ProtocolError::CancelBlockFetch);
                }
                maybe_pack = block_rx.recv() => {
                    let Some(block_pack) = maybe_pack else {
                        break Err(ProtocolError::CancelBlockFetch);
                    };
                    if let Some(peer) = self.peers.peer(&block_pack.peer_id) {
                        let num_blocks = block_pack.blocks.len();
                        match self.queue.deliver(&block_pack.peer_id, block_pack.blocks) {
                            Ok(()) => {
                                if num_blocks == 0 {
                                    peer.demote();
                                    peer.set_idle(self.config.block_soft_ttl, self.config.block_hard_ttl);
                                    zdebug!(target: targets::PROTOCOL, peer = %peer, "no blocks delivered");
                                } else {
                                    peer.promote();
                                    peer.set_idle(self.config.block_soft_ttl, self.config.block_hard_ttl);
                                    zdebug!(target: targets::PROTOCOL, peer = %peer, num_blocks = num_blocks, "delivered blocks");
                                    self.spawn_process();
                                }
                            }
                            Err(err @ ProtocolError::InvalidChain) => {
                                break Err(err);
                            }
                            Err(ProtocolError::NoFetchesPending) => {
                                // Late, if a request to the peer expired. Otherwise
                                // the session asked it for nothing and the reply
                                // says nothing about it.
                                if peer.is_active() {
                                    peer.demote();
                                    peer.set_idle(self.config.block_soft_ttl, self.config.block_hard_ttl);
                                }
                                zdebug!(target: targets::PROTOCOL, peer = %peer, "out of bound delivery");
                            }
                            Err(ProtocolError::StaleDelivery) => {
                                zdebug!(target: targets::PROTOCOL, peer = %peer, "stale delivery");
                            }
                            Err(err) => {
                                peer.demote();
                                peer.set_idle(self.config.block_soft_ttl, self.config.block_hard_ttl);
                                zdebug!(target: targets::PROTOCOL, peer = %peer, reason = %err, "delivery partially failed");
                                self.spawn_process();
                            }
                        }
                    }
                    let _ = update_tx.try_send(());
                }
                maybe_cont = process_rx.recv() => {
                    let Some(cont) = maybe_cont else {
                        break Err(ProtocolError::CancelBlockFetch);
                    };
                    if !cont {
                        finished = true;
                    }
                    let _ = update_tx.try_send(());
                }
                _ = ticker.tick() => {
                    let _ = update_tx.try_send(());
                }
                _ = update_rx.recv() => {
                    if is_cancelled(&cancel) {
                        break Err(ProtocolError::CancelBlockFetch);
                    }
                    if self.peers.len() == 0 {
                        break Err(ProtocolError::NoPeers);
                    }
                    for pid in self.queue.expire(self.config.block_hard_ttl) {
                        if let Some(peer) = self.peers.peer(&pid) {
                            peer.demote();
                            zdebug!(target: targets::PROTOCOL, peer = %peer, "Block delivery timeout");
                        }
                    }

                    let busy = self.processing.load(Ordering::SeqCst) > 0;
                    let offset = self.queue.block_offset();
                    if offset != last_offset || busy {
                        last_offset = offset;
                        last_handover = Instant::now();
                    } else if (self.queue.pending() > 0 || self.queue.in_flight() > 0)
                        && last_handover.elapsed() > self.config.stall_timeout
                    {
                        let in_flight = self.queue.in_flight();
                        if is_cancelled(&cancel) {
                            break Err(ProtocolError::CancelBlockFetch);
                        }
                        zwarn!(
                            target: targets::PROTOCOL,
                            pending = self.queue.pending(),
                            in_flight = in_flight,
                            "Block download stalled: no progress"
                        );
                        break Err(ProtocolError::StallNoProgress { in_flight });
                    }

                    if self.queue.pending() == 0 {
                        if self.queue.in_flight() == 0 && finished {
                            zinfo!(target: targets::PROTOCOL, "Block fetching completed");
                            break Ok(());
                        }
                        continue;
                    }

                    let space_at_loop = self.queue.reserve_space();
                    for peer in self.peers.idle_peers() {
                        if self.queue.throttle() {
                            break;
                        }
                        let Some(request) = self.queue.reserve(&peer, peer.capacity()) else {
                            continue;
                        };
                        zdebug!(target: targets::PROTOCOL, peer = %peer, num_blocks = request.hashes.len(), "requesting blocks");
                        if peer.fetch(&request, |fut| self.spawn_peer_fetch(fut)).is_err() {
                            zerror!(target: targets::PROTOCOL, peer = %peer, "fetch failed, rescheduling");
                            self.queue.cancel(&request);
                        }
                    }

                    if let Some(err) = self
                        .queue
                        .no_progress(space_at_loop, self.processing.load(Ordering::SeqCst) > 0)
                    {
                        if is_cancelled(&cancel) {
                            break Err(ProtocolError::CancelBlockFetch);
                        }
                        break Err(err);
                    }
                }
            }
        };

        zinfo!(target: targets::PROTOCOL, "Block download terminated");
        result
    }

    pub(crate) async fn process(&self) {
        loop {
            if self
                .processing
                .compare_exchange(0, 1, Ordering::SeqCst, Ordering::SeqCst)
                .is_err()
            {
                return;
            }
            self.process_once().await;
            if self.interrupt.load(Ordering::SeqCst) == 0 && self.queue.get_head_block().is_some() {
                continue;
            }
            return;
        }
    }

    async fn process_once(&self) {
        let _guard = ProcessGuard(self);

        loop {
            let mut blocks = self.queue.take_blocks();
            if blocks.is_empty() {
                return;
            }

            #[cfg(test)]
            {
                let hook = self.process_hook.lock().clone();
                if let Some(hook) = hook {
                    hook(blocks.clone()).await;
                }
            }

            {
                let mut imp = self.import_state.lock();
                imp.start = Some(Instant::now());
                imp.queue = blocks.iter().cloned().collect();
                imp.done = 0;
            }

            zinfo!(
                target: targets::PROTOCOL,
                num_account_blocks = blocks.len(),
                start_height = blocks[0].raw_block.momentum.height,
                end_height = blocks[blocks.len() - 1].raw_block.momentum.height,
                "Inserting side-chain"
            );

            let mut last_deferred_id = HashHeight::ZERO;
            while !blocks.is_empty() {
                if self.interrupt.load(Ordering::SeqCst) == 1 {
                    return;
                }

                let max = blocks.len().min(self.config.max_block_process);
                let raw: Vec<Arc<DetailedMomentum>> = blocks[..max]
                    .iter()
                    .map(|b| Arc::clone(&b.raw_block))
                    .collect();

                let insert_fn = Arc::clone(&self.insert_chain);
                let raw_for_blocking = raw.clone();
                let (index, err) =
                    match tokio::task::spawn_blocking(move || (insert_fn)(&raw_for_blocking)).await
                    {
                        Ok(res) => res,
                        Err(join_err) => {
                            if join_err.is_panic() {
                                (self.fatal)(
                                    "downloader import task panicked",
                                    &ProtocolError::msg(format!(
                                        "downloader insert_chain panicked: {join_err}"
                                    )),
                                );
                            }
                            return;
                        }
                    };

                if let Some(err) = err {
                    if let Some(retry_after) = err.import_deferred_until() {
                        let deferred_id = raw[index].momentum.identifier();
                        if deferred_id != last_deferred_id {
                            last_deferred_id = deferred_id;
                            let (abort, quit) = {
                                let tokens = self.cancel_lock.read();
                                (tokens.abort.clone(), tokens.quit.clone())
                            };
                            let now = Instant::now();
                            if retry_after > now {
                                tokio::select! {
                                    _ = tokio::time::sleep_until(retry_after) => {}
                                    _ = abort.cancelled() => return,
                                    _ = quit.cancelled() => return,
                                }
                            }
                            if self.interrupt.load(Ordering::SeqCst) == 1 {
                                return;
                            }
                            continue;
                        }
                    }
                    zinfo!(
                        target: targets::PROTOCOL,
                        momentum_height = raw[index].momentum.height,
                        reason = %err,
                        "Block import failed"
                    );
                    self.drop_for_import_failure(&blocks[index], &err);
                    self.cancel();
                    return;
                }

                last_deferred_id = HashHeight::ZERO;
                if let Some(ref s) = blocks[max - 1].session {
                    s.imported(raw[max - 1].momentum.hash);
                }
                blocks.drain(..max);
            }
        }
    }

    pub(crate) fn drop_for_import_failure(&self, block: &Block, err: &ProtocolError) {
        if err.is_import_deferred() {
            zinfo!(target: targets::PROTOCOL, reason = %err, "Import deferred locally, not held against a peer");
        } else if err.is_batch_inconclusive() {
            zinfo!(target: targets::PROTOCOL, reason = %err, "Import failure not held against a peer");
        } else if err.is_batch_rejected() {
            self.drop_session_peer(block.session.as_deref(), err);
        } else if err.is_batch_misplaced() {
            if let Some(ref s) = block.session {
                if !s.knows_head((self.head_block)().hash) {
                    zinfo!(
                        target: targets::PROTOCOL,
                        reason = %err,
                        "Import failure not held against a peer, the local chain moved during the session"
                    );
                    return;
                }
            }
            self.drop_session_peer(block.session.as_deref(), err);
        } else {
            if let Some(ref reject) = self.reject_peer {
                reject(&block.origin_peer, err.clone());
            }
            (self.drop_peer)(&block.origin_peer);
        }
    }

    fn drop_session_peer(&self, s: Option<&Session>, err: &ProtocolError) {
        let Some(s) = s else {
            return;
        };
        zinfo!(target: targets::PROTOCOL, peer_id = %s.peer, reason = %err, "Removing peer");
        (self.drop_peer)(&s.peer);
    }
}
