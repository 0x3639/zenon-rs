//! Manual full chain synchronisation (1:1 port of Go `protocol/downloader/`).

pub mod events;
pub mod peer;
pub mod queue;

#[cfg(test)]
mod tests;

use std::any::Any;
use std::collections::{HashMap, HashSet, VecDeque};
use std::fmt;
use std::sync::atomic::{AtomicI32, Ordering};
use std::sync::Arc;

use futures::future::BoxFuture;
use parking_lot::{Mutex, RwLock};
use tokio::sync::mpsc;
use tokio::time::{Duration, Instant, MissedTickBehavior};
use tokio_util::sync::CancellationToken;
use tokio_util::task::TaskTracker;
use tracing::{debug, error, info, warn};
use zenon_common::types::{Hash, HashHeight};
use zenon_nom::{DetailedMomentum, Momentum};

pub use crate::error::{
    ImportDeferredError, ERR_BATCH_INCONCLUSIVE, ERR_BATCH_MISPLACED, ERR_BATCH_REJECTED,
    ERR_IMPORT_DEFERRED,
};
pub use events::{DoneEvent, FailedEvent, StartEvent};
pub use peer::{
    AbsoluteHashFetcherFn, BlockFetcherFn, RelativeHashFetcherFn, ERR_ALREADY_FETCHING,
    ERR_ALREADY_REGISTERED, ERR_NOT_REGISTERED,
};
pub use queue::{DEFAULT_BLOCK_CACHE_LIMIT, ERR_NO_FETCHES_PENDING, ERR_STALE_DELIVERY};

use crate::clock::{process_exit_fatal_handler, FatalHandler};
use crate::error::{Error, GoError, Sentinel};
use crate::interfaces::InsertChainResult;
use peer::{Peer, PeerSet};
use queue::Queue;

/// Constant to check for new protocol support (`eth61`).
pub const ETH61: i32 = 61;

/// Retained from the upstream downloader but not consulted: short, non-empty
/// batches of fresh hashes are accepted (`MinHashFetch`).
pub const MIN_HASH_FETCH: usize = 512;
/// Number of hashes requested per retrieval request; peers must not be asked
/// for (or answered with) more (`MaxHashFetch`).
pub const MAX_HASH_FETCH: usize = 512;
/// Maximum number of momentums requested from (and served to) a peer per
/// retrieval request (`MaxBlockFetch`).
pub const MAX_BLOCK_FETCH: usize = 128;

/// Default time it takes for a hash request to time out (`hashTTL`).
pub const DEFAULT_HASH_TTL: Duration = Duration::from_secs(5);
/// Default request completion threshold for increasing or decreasing a peer's
/// bandwidth (`blockSoftTTL`).
pub const DEFAULT_BLOCK_SOFT_TTL: Duration = Duration::from_secs(3);
/// Default maximum time allowance before a block request is considered expired
/// (`blockHardTTL = 3 * blockSoftTTL`).
pub const DEFAULT_BLOCK_HARD_TTL: Duration = Duration::from_secs(9);
/// Default period after which to check for expired cross checks
/// (`crossCheckCycle`).
pub const DEFAULT_CROSS_CHECK_CYCLE: Duration = Duration::from_secs(1);
/// Default maximum time the block phase may run without handing blocks to the
/// import worker (`stallTimeout = 4 * blockHardTTL`).
pub const DEFAULT_STALL_TIMEOUT: Duration = Duration::from_secs(36);

/// Default maximum number of hashes to queue for import (`maxQueuedHashes`).
pub const DEFAULT_MAX_QUEUED_HASHES: usize = 256 * 1024;
/// Default number of bannable hashes before phasing old ones out
/// (`maxBannedHashes`).
pub const DEFAULT_MAX_BANNED_HASHES: usize = 4096;
/// Default number of blocks to import at once into the chain
/// (`maxBlockProcess`).
pub const DEFAULT_MAX_BLOCK_PROCESS: usize = 256;

/// Per-instance timing and sizing configuration for [`Downloader`].
///
/// Replaces Go's package-level mutable vars (`hashTTL`, `blockSoftTTL`,
/// `blockHardTTL`, `stallTimeout`, `maxQueuedHashes`, `blockCacheLimit`, etc.)
/// so tests run concurrently without mutating globals.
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

/// Returned by `fetch_blocks` when the session-level no-progress deadline fires
/// (`stallNoProgressError`).
///
/// Carries the number of requests still in flight at the moment the deadline
/// fired: `sync_with_peer` cancels the session on any fetcher error, which
/// resets the queue, so the count cannot be recovered from the queue
/// afterwards. [`Downloader::synchronise`] uses it to decide whether the origin
/// is a sustained withholder (drop) or the peer set is merely slow (cancel the
/// session only).
#[derive(Debug, Clone)]
pub struct StallNoProgressError {
    pub in_flight: usize,
    cause: Error,
}

impl StallNoProgressError {
    /// Creates a new [`StallNoProgressError`] with the captured in-flight count.
    pub fn new(in_flight: usize) -> Self {
        Self {
            in_flight,
            cause: Error::sentinel(&ERR_STALL_NO_PROGRESS),
        }
    }
}

impl fmt::Display for StallNoProgressError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(ERR_STALL_NO_PROGRESS.message())
    }
}

impl GoError for StallNoProgressError {
    fn as_any(&self) -> &dyn Any {
        self
    }

    fn unwrap_err(&self) -> Option<&Error> {
        Some(&self.cause)
    }

    fn is_sentinel(&self, target: &'static Sentinel) -> bool {
        std::ptr::eq(target, &ERR_STALL_NO_PROGRESS)
    }
}

pub static ERR_BUSY: Sentinel = Sentinel::new("busy");
pub static ERR_UNKNOWN_PEER: Sentinel = Sentinel::new("peer is unknown or unhealthy");
pub static ERR_BAD_PEER: Sentinel = Sentinel::new("action from bad peer ignored");
pub static ERR_STALLING_PEER: Sentinel = Sentinel::new("peer is stalling");
pub static ERR_BANNED_HEAD: Sentinel = Sentinel::new("peer head hash already banned");
pub static ERR_NO_PEERS: Sentinel = Sentinel::new("no peers to keep download active");
pub static ERR_PENDING_QUEUE: Sentinel = Sentinel::new("pending items in queue");
pub static ERR_TIMEOUT: Sentinel = Sentinel::new("timeout");
pub static ERR_EMPTY_HASH_SET: Sentinel = Sentinel::new("empty hash set by peer");
pub static ERR_PEERS_UNAVAILABLE: Sentinel =
    Sentinel::new("no peers available or all peers tried for block download process");
pub static ERR_ALREADY_IN_POOL: Sentinel = Sentinel::new("hash already in pool");
pub static ERR_INVALID_CHAIN: Sentinel = Sentinel::new("retrieved hash chain is invalid");
pub static ERR_CROSS_CHECK_FAILED: Sentinel = Sentinel::new("block cross-check failed");
pub static ERR_CANCEL_HASH_FETCH: Sentinel = Sentinel::new("hash fetching canceled (requested)");
pub static ERR_CANCEL_BLOCK_FETCH: Sentinel =
    Sentinel::new("block downloading canceled (requested)");
pub static ERR_NO_SYNC_ACTIVE: Sentinel = Sentinel::new("no sync active");
pub static ERR_TERMINATED: Sentinel = Sentinel::new("downloader terminated");
pub static ERR_STALL_NO_PROGRESS: Sentinel = Sentinel::new("block download stalled: no progress");
/// Ends a session whose block cache is exactly half full behind a missing
/// window head (`errStallCacheFull`).
pub static ERR_STALL_CACHE_FULL: Sentinel =
    Sentinel::new("block download stalled: cache full behind a missing head");
/// Returned to a delivery whose peer shut down while waiting for the session to
/// take the batch (`errPeerClosed`).
pub static ERR_PEER_CLOSED: Sentinel = Sentinel::new("peer closed");

/// Callback for verifying a hash's presence in the local chain (`hashCheckFn`).
pub type HashCheckFn = Arc<dyn Fn(Hash) -> bool + Send + Sync>;
/// Callback for retrieving a block from the local chain (`blockRetrievalFn`).
pub type BlockRetrievalFn = Arc<dyn Fn(Hash) -> Option<Arc<DetailedMomentum>> + Send + Sync>;
/// Callback for retrieving the head block from the local chain (`headRetrievalFn`).
pub type HeadRetrievalFn = Arc<dyn Fn() -> Momentum + Send + Sync>;
/// Callback to insert a batch of blocks into the local chain (`chainInsertFn`).
pub type ChainInsertFn = Arc<dyn Fn(&[Arc<DetailedMomentum>]) -> InsertChainResult + Send + Sync>;
/// Callback for dropping a peer detected as malicious (`peerDropFn`).
pub type PeerDropFn = Arc<dyn Fn(&str) + Send + Sync>;
/// Callback reporting that a batch served by the peer failed to import, with
/// the import error, before the peer is dropped (`peerRejectFn`).
pub type PeerRejectFn = Arc<dyn Fn(&str, Error) + Send + Sync>;

#[cfg(test)]
pub(crate) type SynchroniseMockFn = Box<dyn Fn(&str, Hash) -> Result<(), Error> + Send + Sync>;
#[cfg(test)]
pub(crate) type ProcessHookFn = Arc<dyn Fn(Vec<Block>) -> BoxFuture<'static, ()> + Send + Sync>;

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

/// An origin-tagged blockchain block (`Block`).
///
/// `origin_peer` is the peer that delivered it. `session` is the session that
/// requested it; it is `None` when the block was not delivered inside one.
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

/// What a delivered block keeps of the session that requested it (`session`).
pub(crate) struct Session {
    /// Peer the session synchronises with.
    pub(crate) peer: String,
    /// Local head as the session last knew it (leaf lock).
    head: Mutex<Hash>,
}

impl Session {
    pub(crate) fn new(peer: &str, head: Hash) -> Arc<Self> {
        Arc::new(Self {
            peer: peer.to_string(),
            head: Mutex::new(head),
        })
    }

    /// Records that a batch of the session ending in `hash` was imported.
    pub(crate) fn imported(&self, hash: Hash) {
        *self.head.lock() = hash;
    }

    /// Reports whether `hash` is the local head as the session last knew it.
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
    /// Closed on `cancel` and `end_session`; `None` before the first session.
    pub(crate) cancel: Option<CancellationToken>,
    /// Closed only on explicit `cancel`, not normal `end_session`.
    pub(crate) abort: CancellationToken,
    /// Closed permanently on `terminate`.
    pub(crate) quit: CancellationToken,
}

pub(crate) struct DownloaderInner {
    pub(crate) config: Config,
    pub(crate) queue: Queue,
    pub(crate) peers: PeerSet,
    pub(crate) checks: Mutex<HashMap<Hash, CrossCheck>>,
    pub(crate) banned: Mutex<HashSet<Hash>>,

    /// Atomic boolean to signal termination.
    pub(crate) interrupt: AtomicI32,

    /// Statistics.
    pub(crate) import_state: Mutex<ImportState>,

    #[cfg(test)]
    pub(crate) process_hook: Mutex<Option<ProcessHookFn>>,

    /// Callbacks.
    pub(crate) has_block: HashCheckFn,
    pub(crate) get_block: BlockRetrievalFn,
    pub(crate) head_block: HeadRetrievalFn,
    pub(crate) insert_chain: ChainInsertFn,
    pub(crate) drop_peer: PeerDropFn,
    pub(crate) reject_peer: Option<PeerRejectFn>,
    pub(crate) fatal: FatalHandler,

    /// Status.
    #[cfg(test)]
    pub(crate) synchronise_mock: Mutex<Option<SynchroniseMockFn>>,
    pub(crate) synchronising: AtomicI32,
    pub(crate) processing: AtomicI32,
    pub(crate) notified: AtomicI32,

    /// Channels (1-slot bounded, matching Go's `make(chan ..., 1)`).
    pub(crate) hash_tx: mpsc::Sender<HashPack>,
    pub(crate) hash_rx: tokio::sync::Mutex<mpsc::Receiver<HashPack>>,
    pub(crate) block_tx: mpsc::Sender<BlockPack>,
    pub(crate) block_rx: tokio::sync::Mutex<mpsc::Receiver<BlockPack>>,
    pub(crate) process_tx: mpsc::Sender<bool>,
    pub(crate) process_rx: tokio::sync::Mutex<mpsc::Receiver<bool>>,

    /// Leaf lock protecting `cancel`, `abort`, and `quit` tokens.
    pub(crate) cancel_lock: RwLock<CancelTokens>,

    /// Tracked background tasks (`process` workers + peer fetchers), joined on
    /// `terminate`.
    pub(crate) tracker: TaskTracker,
}

/// Performs bulk momentum synchronisation against a single remote peer at a
/// time (`Downloader`).
pub struct Downloader {
    pub(crate) inner: Arc<DownloaderInner>,
}

impl Downloader {
    /// Creates a new downloader to fetch hashes and blocks from remote peers
    /// (`New`).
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

    /// Creates a new downloader with custom timing/sizing [`Config`].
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

    /// Creates a new downloader with custom [`Config`] and injectable
    /// [`FatalHandler`] invoked if an `insert_chain` blocking task panics.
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
                checks: Mutex::new(HashMap::new()),
                banned: Mutex::new(HashSet::new()),
                config,
                interrupt: AtomicI32::new(0),
                import_state: Mutex::new(ImportState {
                    start: None,
                    queue: VecDeque::new(),
                    done: 0,
                }),
                #[cfg(test)]
                process_hook: Mutex::new(None),
                has_block,
                get_block,
                head_block,
                insert_chain,
                drop_peer,
                reject_peer,
                fatal,
                #[cfg(test)]
                synchronise_mock: Mutex::new(None),
                synchronising: AtomicI32::new(0),
                processing: AtomicI32::new(0),
                notified: AtomicI32::new(0),
                hash_tx,
                hash_rx: tokio::sync::Mutex::new(hash_rx),
                block_tx,
                block_rx: tokio::sync::Mutex::new(block_rx),
                process_tx,
                process_rx: tokio::sync::Mutex::new(process_rx),
                cancel_lock: RwLock::new(CancelTokens {
                    cancel: None,
                    abort: CancellationToken::new(),
                    quit: CancellationToken::new(),
                }),
                tracker: TaskTracker::new(),
            }),
        })
    }

    /// Retrieves the current status of the downloader (`Stats`).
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

    /// Returns whether the downloader is currently retrieving blocks
    /// (`Synchronising`).
    pub fn synchronising(&self) -> bool {
        self.inner.synchronising.load(Ordering::SeqCst) > 0
    }

    /// Returns whether the import worker owns blocks (`Processing`).
    pub fn processing(&self) -> bool {
        self.inner.processing.load(Ordering::SeqCst) > 0
    }

    /// Reports whether blocks a session fetched may still move the chain
    /// (`ImportPending`).
    ///
    /// The head is read before the worker's flag. The worker raises its flag
    /// before it takes the head, so a batch taken between the two reads is seen
    /// by the second.
    pub fn import_pending(&self) -> bool {
        if self.inner.queue.get_head_block().is_some() {
            return true;
        }
        self.processing()
    }

    /// Checks if the downloader knows about a particular hash, meaning that it
    /// is either already downloaded or pending retrieval (`Has`).
    pub fn has(&self, hash: Hash) -> bool {
        self.inner.queue.has(hash)
    }

    /// Injects a new download peer into the set of block sources to be used for
    /// fetching hashes and blocks from (`RegisterPeer`).
    pub fn register_peer(
        &self,
        id: &str,
        version: i32,
        head: Hash,
        get_rel_hashes: RelativeHashFetcherFn,
        get_abs_hashes: AbsoluteHashFetcherFn,
        get_blocks: BlockFetcherFn,
    ) -> Result<(), Error> {
        if self.inner.banned.lock().contains(&head) {
            debug!(peer_id = id, "Register rejected, head hash banned");
            return Err(Error::sentinel(&ERR_BANNED_HEAD));
        }
        debug!(peer_id = id, "Registering peer");
        let peer = Arc::new(Peer::new(
            id,
            version,
            head,
            get_rel_hashes,
            get_abs_hashes,
            get_blocks,
        ));
        if let Err(err) = self.inner.peers.register(peer) {
            error!(reason = %err, "Register failed");
            return Err(err);
        }
        Ok(())
    }

    /// Removes a peer from the known list, preventing any action from the
    /// specified peer (`UnregisterPeer`).
    pub fn unregister_peer(&self, id: &str) -> Result<(), Error> {
        debug!(peer_id = id, "Unregistering peer");
        if let Err(err) = self.inner.peers.unregister(id) {
            error!(reason = %err, "Unregister failed");
            return Err(err);
        }
        Ok(())
    }

    /// Tries to sync up our local block chain with a remote peer
    /// (`Synchronise`).
    ///
    /// Returns `(attempted, err)`.
    pub async fn synchronise(&self, id: &str, head: Hash, td: u64) -> (bool, Option<Error>) {
        debug!(peer_id = id, %head, td, "Attempting synchronisation");

        let res = self.inner.synchronise_internal(id, head, td).await;
        let err = res.err();
        let attempted = match &err {
            None => true,
            Some(e) => {
                !e.is(&ERR_BUSY)
                    && !e.is(&ERR_PENDING_QUEUE)
                    && !e.is(&ERR_UNKNOWN_PEER)
                    && !e.is(&ERR_TERMINATED)
            }
        };

        if let Some(ref e) = err {
            if let Some(stalled) = e.find::<StallNoProgressError>() {
                if stalled.in_flight == 0 {
                    info!(peer_id = id, reason = %e, "Removing peer");
                    (self.inner.drop_peer)(id);
                } else {
                    info!(peer_id = id, reason = %e, "Synchronisation aborted");
                }
                return (attempted, err);
            }
            if e.is(&ERR_BUSY) {
                debug!("Synchronisation already in progress");
            } else if e.is(&ERR_TIMEOUT)
                || e.is(&ERR_BAD_PEER)
                || e.is(&ERR_STALLING_PEER)
                || e.is(&ERR_BANNED_HEAD)
                || e.is(&ERR_EMPTY_HASH_SET)
                || e.is(&ERR_PEERS_UNAVAILABLE)
                || e.is(&ERR_INVALID_CHAIN)
                || e.is(&ERR_CROSS_CHECK_FAILED)
            {
                info!(peer_id = id, reason = %e, "Removing peer");
                (self.inner.drop_peer)(id);
            } else if e.is(&ERR_PENDING_QUEUE) || e.is(&ERR_TERMINATED) {
                debug!(reason = %e, "Synchronisation aborted");
            } else if e.is(&ERR_STALL_CACHE_FULL) {
                info!(reason = %e, "Synchronisation aborted");
            } else {
                warn!(reason = %e, "Synchronisation failed");
            }
        } else {
            debug!("Synchronisation completed");
        }
        (attempted, err)
    }

    /// Injects a new batch of blocks received from a remote node
    /// (`DeliverBlocks`).
    pub async fn deliver_blocks(
        &self,
        id: &str,
        blocks: Vec<Arc<DetailedMomentum>>,
        abort: Option<CancellationToken>,
    ) -> Result<(), Error> {
        if self.inner.synchronising.load(Ordering::SeqCst) == 0 {
            return Err(Error::sentinel(&ERR_NO_SYNC_ACTIVE));
        }
        let cancel = self.inner.cancel_lock.read().cancel.clone();
        let Some(cancel) = cancel else {
            return Err(Error::sentinel(&ERR_NO_SYNC_ACTIVE));
        };

        let pack = BlockPack {
            peer_id: id.to_string(),
            blocks,
        };
        tokio::select! {
            res = self.inner.block_tx.send(pack) => {
                res.map_err(|_| Error::sentinel(&ERR_NO_SYNC_ACTIVE))
            }
            _ = cancel.cancelled() => Err(Error::sentinel(&ERR_NO_SYNC_ACTIVE)),
            _ = wait_cancelled(&abort) => Err(Error::sentinel(&ERR_PEER_CLOSED)),
        }
    }

    /// Injects a new batch of hashes received from a remote node into the
    /// download schedule (`DeliverHashes`).
    pub async fn deliver_hashes(
        &self,
        id: &str,
        hashes: Vec<Hash>,
        abort: Option<CancellationToken>,
    ) -> Result<(), Error> {
        if self.inner.synchronising.load(Ordering::SeqCst) == 0 {
            return Err(Error::sentinel(&ERR_NO_SYNC_ACTIVE));
        }
        let cancel = self.inner.cancel_lock.read().cancel.clone();
        let Some(cancel) = cancel else {
            return Err(Error::sentinel(&ERR_NO_SYNC_ACTIVE));
        };

        let pack = HashPack {
            peer_id: id.to_string(),
            hashes,
        };
        tokio::select! {
            res = self.inner.hash_tx.send(pack) => {
                res.map_err(|_| Error::sentinel(&ERR_NO_SYNC_ACTIVE))
            }
            _ = cancel.cancelled() => Err(Error::sentinel(&ERR_NO_SYNC_ACTIVE)),
            _ = wait_cancelled(&abort) => Err(Error::sentinel(&ERR_PEER_CLOSED)),
        }
    }

    /// Interrupts the downloader, canceling all pending operations and awaiting
    /// all tracked tasks (`Terminate`).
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
        self.0.processing.store(0, Ordering::SeqCst);
    }
}

impl DownloaderInner {
    /// Spawns a peer fetcher future (Go `go p.getAbsHashes(...)` / `go
    /// p.getBlocks(...)`), tracked for `terminate` and raced against `quit`.
    pub(crate) fn spawn_peer_fetch(&self, fut: BoxFuture<'static, Result<(), Error>>) {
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

    /// Spawns an import worker task (Go `d.wg.Add(1); go func() { d.process(); d.wg.Done() }()`).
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
    ) -> Result<(), Error> {
        #[cfg(test)]
        {
            let mock = self.synchronise_mock.lock();
            if let Some(ref f) = *mock {
                return f(id, hash);
            }
        }

        // Make sure only one task is ever allowed past this point at once
        if self
            .synchronising
            .compare_exchange(0, 1, Ordering::SeqCst, Ordering::SeqCst)
            .is_err()
        {
            return Err(Error::sentinel(&ERR_BUSY));
        }
        let _sync_guard = SyncFlagGuard(&self.synchronising);

        // If the head hash is banned, terminate immediately
        if self.banned.lock().contains(&hash) {
            return Err(Error::sentinel(&ERR_BANNED_HEAD));
        }
        // Post a user notification of the sync (only once per session)
        if self
            .notified
            .compare_exchange(0, 1, Ordering::SeqCst, Ordering::SeqCst)
            .is_ok()
        {
            info!(peer_id = id, %hash, td, "Block synchronisation started");
        }

        // Abort if the queue still contains some leftover data
        let (_, cached) = self.queue.size();
        if cached > 0 && self.queue.get_head_block().is_some() {
            return Err(Error::sentinel(&ERR_PENDING_QUEUE));
        }
        // Reset the queue and peer set to clean any internal leftover state
        self.queue.reset();
        self.peers.reset();
        self.checks.lock().clear();
        // A continuation flag the previous run's block fetcher never read
        // would otherwise be the first thing this run's block fetcher sees.
        let _ = self.process_rx.lock().await.try_recv();

        // Create cancel and abort tokens for the new session.
        {
            let mut tokens = self.cancel_lock.write();
            if self.interrupt.load(Ordering::SeqCst) == 1 {
                return Err(Error::sentinel(&ERR_TERMINATED));
            }
            tokens.cancel = Some(CancellationToken::new());
            tokens.abort = CancellationToken::new();
        }
        let _end_guard = EndSessionGuard(self);

        // Retrieve the origin peer and initiate the downloading process
        let Some(p) = self.peers.peer(id) else {
            return Err(Error::sentinel(&ERR_UNKNOWN_PEER));
        };
        self.sync_with_peer(p, hash, td).await
    }

    pub(crate) async fn sync_with_peer(
        self: &Arc<Self>,
        p: Arc<Peer>,
        _hash: Hash,
        td: u64,
    ) -> Result<(), Error> {
        let result = self.sync_with_peer_inner(p, td).await;
        if result.is_err() {
            self.cancel();
        }
        result
    }

    async fn sync_with_peer_inner(self: &Arc<Self>, p: Arc<Peer>, td: u64) -> Result<(), Error> {
        info!(peer_id = %p.id, version = p.version, "Synchronizing with the zenon network");
        let head_hash = (self.head_block)().hash;
        self.queue.set_session(Some(Session::new(&p.id, head_hash)));

        match p.version {
            ETH61 => {
                let number = self.find_ancestor(&p).await?;
                let next_height = number.saturating_add(1);
                let (err_tx, mut err_rx) = mpsc::channel::<Result<(), Error>>(2);

                let (h_handle, b_handle) = {
                    let tokens = self.cancel_lock.read();
                    if tokens.quit.is_cancelled() {
                        return Err(Error::sentinel(&ERR_TERMINATED));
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
                    .unwrap_or_else(|| Err(Error::sentinel(&ERR_CANCEL_BLOCK_FETCH)));
                if let Err(err) = first {
                    self.cancel();
                    let _ = err_rx.recv().await;
                    let _ = h_handle.await;
                    let _ = b_handle.await;
                    return Err(err);
                }
                info!("Synchronization completed");
                let second = err_rx
                    .recv()
                    .await
                    .unwrap_or_else(|| Err(Error::sentinel(&ERR_CANCEL_BLOCK_FETCH)));
                let _ = h_handle.await;
                let _ = b_handle.await;
                second
            }
            _ => {
                error!(version = p.version, "Unsupported zenon protocol");
                Err(Error::sentinel(&ERR_BAD_PEER))
            }
        }
    }

    /// Cancels all operations and resets the queue (`cancel`).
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

    /// Closes the current session's cancel token without resetting the queue,
    /// releasing any delivery still blocked on `hash_tx` or `block_tx`
    /// (`endSession`).
    pub(crate) fn end_session(&self) {
        let tokens = self.cancel_lock.write();
        if let Some(ref cancel) = tokens.cancel {
            cancel.cancel();
        }
    }

    /// Interrupts the downloader, canceling all pending operations and awaiting
    /// tracked tasks (`Terminate`).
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

    /// Tries to locate the common ancestor block of the local chain and a
    /// remote peer's blockchain (`findAncestor`).
    pub(crate) async fn find_ancestor(&self, p: &Peer) -> Result<u64, Error> {
        info!(peer = %p, "looking for common ancestor");

        let cancel = self.cancel_lock.read().cancel.clone();

        // Request our head blocks to short circuit ancestor location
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
                    return Err(Error::sentinel(&ERR_CANCEL_HASH_FETCH));
                }
                maybe_pack = hash_rx.recv() => {
                    let Some(hash_pack) = maybe_pack else {
                        return Err(Error::sentinel(&ERR_CANCEL_HASH_FETCH));
                    };
                    if hash_pack.peer_id != p.id {
                        info!(peer_id = %hash_pack.peer_id, "Received hashes from incorrect peer");
                        continue;
                    }
                    let hashes = hash_pack.hashes;
                    if hashes.is_empty() {
                        info!(peer = %p, "empty head hash set");
                        return Err(Error::sentinel(&ERR_EMPTY_HASH_SET));
                    }
                    if hashes.len() > MAX_HASH_FETCH {
                        info!(peer = %p, num_hashes = hashes.len(), "oversized head hash set");
                        return Err(Error::sentinel(&ERR_BAD_PEER));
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
                            info!(peer = %p, momentum_height = height, index = i, num_hashes = hashes.len(), from, "head hash set outside requested range");
                            return Err(Error::sentinel(&ERR_BAD_PEER));
                        };
                        let span = (hashes.len() - 1) as u64;
                        let low = if from == 0 { 1 } else { from };
                        let max_top = from.saturating_add(MAX_HASH_FETCH as u64 - 1);
                        if height < low || top > max_top || top < span || top - span < low {
                            info!(peer = %p, momentum_height = height, index = i, num_hashes = hashes.len(), from, "head hash set outside requested range");
                            return Err(Error::sentinel(&ERR_BAD_PEER));
                        }
                        number = height;
                        hash = h;
                        break;
                    }
                }
                _ = block_rx.recv() => {
                    // Out of bounds blocks received, ignore them
                }
                _ = &mut timeout => {
                    info!(peer = %p, "head hash timeout");
                    return Err(Error::sentinel(&ERR_TIMEOUT));
                }
            }
        }

        // If the head fetch already found an ancestor, return
        if !hash.is_zero() {
            info!(peer = %p, number, hash_prefix = ?&hash.0[..4], "common ancestor");
            return Ok(number);
        }

        // Ancestor not found, we need to binary search over our chain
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
                        return Err(Error::sentinel(&ERR_CANCEL_HASH_FETCH));
                    }
                    maybe_pack = hash_rx.recv() => {
                        let Some(hash_pack) = maybe_pack else {
                            return Err(Error::sentinel(&ERR_CANCEL_HASH_FETCH));
                        };
                        if hash_pack.peer_id != p.id {
                            info!(peer_id = %hash_pack.peer_id, "Received hashes from incorrect peer");
                            continue;
                        }
                        let hashes = hash_pack.hashes;
                        if hashes.len() != 1 {
                            info!(peer = %p, num_hashes = hashes.len(), "invalid search hash set");
                            return Err(Error::sentinel(&ERR_BAD_PEER));
                        }
                        arrived = true;

                        let Some(detailed) = (self.get_block)(hashes[0]) else {
                            end = check;
                            continue;
                        };
                        let block = &detailed.momentum;
                        if block.height != check {
                            info!(peer = %p, momentum_height = block.height, wanted_height = check, "non requested hash");
                            return Err(Error::sentinel(&ERR_BAD_PEER));
                        }
                        start = check;
                    }
                    _ = block_rx.recv() => {
                        // Out of bounds blocks received, ignore them
                    }
                    _ = &mut timeout => {
                        info!(peer = %p, "search hash timeout");
                        return Err(Error::sentinel(&ERR_TIMEOUT));
                    }
                }
            }
        }
        Ok(start)
    }

    /// Keeps retrieving hashes from the requested number until no more are
    /// returned, potentially throttling on the way (`fetchHashes`).
    pub(crate) async fn fetch_hashes(
        &self,
        p: &Peer,
        _td: u64,
        mut from: u64,
    ) -> Result<(), Error> {
        info!(peer = %p, from_height = from, "downloading hashes from");

        let cancel = self.cancel_lock.read().cancel.clone();
        let mut hash_rx = self.hash_rx.lock().await;

        let timeout = tokio::time::sleep(Duration::ZERO);
        tokio::pin!(timeout);

        // Start pulling hashes, until all are exhausted
        debug!(peer = %p, max_hash_fetch = MAX_HASH_FETCH, from, "fetching hashes");
        self.spawn_peer_fetch((p.get_abs_hashes)(from, MAX_HASH_FETCH));
        timeout
            .as_mut()
            .reset(Instant::now() + self.config.hash_ttl);

        loop {
            tokio::select! {
                _ = wait_cancelled(&cancel) => {
                    return Err(Error::sentinel(&ERR_CANCEL_HASH_FETCH));
                }
                maybe_pack = hash_rx.recv() => {
                    let Some(mut hash_pack) = maybe_pack else {
                        return Err(Error::sentinel(&ERR_CANCEL_HASH_FETCH));
                    };
                    if hash_pack.peer_id != p.id {
                        info!(peer_id = %hash_pack.peer_id, "Received hashes from incorrect peer");
                        continue;
                    }

                    if hash_pack.hashes.len() > MAX_HASH_FETCH {
                        info!(peer = %p, num_hashes = hash_pack.hashes.len(), "oversized hash set, truncating");
                        let drop_count = hash_pack.hashes.len() - MAX_HASH_FETCH;
                        hash_pack.hashes.drain(..drop_count);
                    }
                    if hash_pack.hashes.is_empty() {
                        info!(peer = %p, "no available hashes");
                        tokio::select! {
                            _ = self.process_tx.send(false) => {}
                            _ = wait_cancelled(&cancel) => {}
                        }
                        return Ok(());
                    }

                    debug!(peer = %p, num_momentums = hash_pack.hashes.len(), from_height = from, "inserting momentums");
                    let inserts = self.queue.insert(&hash_pack.hashes, true);
                    if inserts.len() != hash_pack.hashes.len() {
                        info!(peer = %p, "stale hashes");
                        return Err(Error::sentinel(&ERR_BAD_PEER));
                    }

                    if self.queue.pending() >= self.config.max_queued_hashes {
                        tokio::select! {
                            _ = self.process_tx.send(false) => {}
                            _ = wait_cancelled(&cancel) => {}
                        }
                        return Ok(());
                    }
                    let _ = self.process_tx.try_send(true);

                    // Queue not yet full, fetch the next batch
                    from = from.saturating_add(hash_pack.hashes.len() as u64);
                    debug!(peer = %p, max_hash_fetch = MAX_HASH_FETCH, from, "fetching hashes");
                    self.spawn_peer_fetch((p.get_abs_hashes)(from, MAX_HASH_FETCH));
                    timeout.as_mut().reset(Instant::now() + self.config.hash_ttl);
                }
                _ = &mut timeout => {
                    info!(peer = %p, "hash request timed out");
                    return Err(Error::sentinel(&ERR_TIMEOUT));
                }
            }
        }
    }

    /// Iteratively downloads the scheduled hashes, taking any available peers,
    /// reserving a chunk of blocks for each, waiting for delivery and also
    /// periodically checking for timeouts (`fetchBlocks`).
    pub(crate) async fn fetch_blocks(self: &Arc<Self>, from: u64) -> Result<(), Error> {
        info!(from_height = from, "Downloading momentums");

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

        let result: Result<(), Error> = loop {
            tokio::select! {
                _ = wait_cancelled(&cancel) => {
                    break Err(Error::sentinel(&ERR_CANCEL_BLOCK_FETCH));
                }
                maybe_pack = block_rx.recv() => {
                    let Some(block_pack) = maybe_pack else {
                        break Err(Error::sentinel(&ERR_CANCEL_BLOCK_FETCH));
                    };
                    if let Some(peer) = self.peers.peer(&block_pack.peer_id) {
                        let num_blocks = block_pack.blocks.len();
                        match self.queue.deliver(&block_pack.peer_id, block_pack.blocks) {
                            Ok(()) => {
                                if num_blocks == 0 {
                                    peer.demote();
                                    peer.set_idle(self.config.block_soft_ttl, self.config.block_hard_ttl);
                                    debug!(peer = %peer, "no blocks delivered");
                                } else {
                                    peer.promote();
                                    peer.set_idle(self.config.block_soft_ttl, self.config.block_hard_ttl);
                                    debug!(peer = %peer, num_blocks, "delivered blocks");
                                    self.spawn_process();
                                }
                            }
                            Err(err) if err.is(&ERR_INVALID_CHAIN) => {
                                break Err(err);
                            }
                            Err(err) if err.is(&ERR_NO_FETCHES_PENDING) => {
                                peer.demote();
                                peer.set_idle(self.config.block_soft_ttl, self.config.block_hard_ttl);
                                debug!(peer = %peer, "out of bound delivery");
                            }
                            Err(err) if err.is(&ERR_STALE_DELIVERY) => {
                                peer.demote();
                                debug!(peer = %peer, "stale delivery");
                            }
                            Err(err) => {
                                peer.demote();
                                peer.set_idle(self.config.block_soft_ttl, self.config.block_hard_ttl);
                                debug!(peer = %peer, reason = %err, "delivery partially failed");
                                self.spawn_process();
                            }
                        }
                    }
                    let _ = update_tx.try_send(());
                }
                maybe_cont = process_rx.recv() => {
                    let Some(cont) = maybe_cont else {
                        break Err(Error::sentinel(&ERR_CANCEL_BLOCK_FETCH));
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
                        break Err(Error::sentinel(&ERR_CANCEL_BLOCK_FETCH));
                    }
                    if self.peers.len() == 0 {
                        break Err(Error::sentinel(&ERR_NO_PEERS));
                    }
                    for pid in self.queue.expire(self.config.block_hard_ttl) {
                        if let Some(peer) = self.peers.peer(&pid) {
                            peer.demote();
                            debug!(peer = %peer, "Block delivery timeout");
                        }
                    }

                    // Sample processing() before the offset read.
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
                            break Err(Error::sentinel(&ERR_CANCEL_BLOCK_FETCH));
                        }
                        warn!(
                            pending = self.queue.pending(),
                            in_flight,
                            "Block download stalled: no progress"
                        );
                        break Err(Error::new(StallNoProgressError::new(in_flight)));
                    }

                    if self.queue.pending() == 0 {
                        if self.queue.in_flight() == 0 && finished {
                            info!("Block fetching completed");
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
                        debug!(peer = %peer, num_blocks = request.hashes.len(), "requesting blocks");
                        if peer.fetch(&request, |fut| self.spawn_peer_fetch(fut)).is_err() {
                            error!(peer = %peer, "fetch failed, rescheduling");
                            self.queue.cancel(&request);
                        }
                    }

                    if let Some(err) = self
                        .queue
                        .no_progress(space_at_loop, self.processing.load(Ordering::SeqCst) > 0)
                    {
                        if is_cancelled(&cancel) {
                            break Err(Error::sentinel(&ERR_CANCEL_BLOCK_FETCH));
                        }
                        break Err(err);
                    }
                }
            }
        };

        info!("Block download terminated");
        result
    }

    /// Takes blocks from the queue and tries to import them into the chain
    /// (`process`).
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

            // Reset the import statistics
            {
                let mut imp = self.import_state.lock();
                imp.start = Some(Instant::now());
                imp.queue = blocks.iter().cloned().collect();
                imp.done = 0;
            }

            info!(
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
                                    &Error::msg(format!(
                                        "downloader insert_chain panicked: {join_err}"
                                    )),
                                );
                            }
                            return;
                        }
                    };

                if let Some(err) = err {
                    if let Some(deferred) = err.find::<ImportDeferredError>() {
                        let deferred_id = raw[index].momentum.identifier();
                        if deferred_id != last_deferred_id {
                            last_deferred_id = deferred_id;
                            let (abort, quit) = {
                                let tokens = self.cancel_lock.read();
                                (tokens.abort.clone(), tokens.quit.clone())
                            };
                            let now = Instant::now();
                            if deferred.retry_after > now {
                                tokio::select! {
                                    _ = tokio::time::sleep_until(deferred.retry_after) => {}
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
                    info!(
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

    /// Drops the peer an import failure belongs to, if there is one
    /// (`dropForImportFailure`).
    pub(crate) fn drop_for_import_failure(&self, block: &Block, err: &Error) {
        if err.is(&ERR_IMPORT_DEFERRED) {
            info!(reason = %err, "Import deferred locally, not held against a peer");
        } else if err.is(&ERR_BATCH_INCONCLUSIVE) {
            info!(reason = %err, "Import failure not held against a peer");
        } else if err.is(&ERR_BATCH_REJECTED) {
            self.drop_session_peer(block.session.as_deref(), err);
        } else if err.is(&ERR_BATCH_MISPLACED) {
            if let Some(ref s) = block.session {
                if !s.knows_head((self.head_block)().hash) {
                    info!(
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

    /// Drops the peer `s` synchronises with (`dropSessionPeer`).
    fn drop_session_peer(&self, s: Option<&Session>, err: &Error) {
        let Some(s) = s else {
            return;
        };
        info!(peer_id = %s.peer, reason = %err, "Removing peer");
        (self.drop_peer)(&s.peer);
    }
}
