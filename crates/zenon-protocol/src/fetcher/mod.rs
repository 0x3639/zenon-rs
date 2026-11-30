//! Block announcement based synchronisation (Go `protocol/fetcher`).
//!
//! 1:1 port of `protocol/fetcher/fetcher.go`. The Go event loop goroutine and
//! its unbuffered `notify` / `inject` / `filter` / `done` / `quit` channels
//! become a single actor task that owns every announce, fetch and import-queue
//! table; the public entry points hand their requests to it over mpsc command
//! channels and wait for the actor to take them (Go's unbuffered send). No
//! lock guards the tables: only the actor touches them while it runs. Imports,
//! broadcasts and block requests run as tracked tasks; [`Fetcher::stop`]
//! cancels `quit` and joins the actor and every task it started.

use std::collections::HashMap;
use std::fmt;
use std::future::pending;
use std::sync::Arc;
use std::time::Duration;

use futures::future::BoxFuture;
use parking_lot::Mutex;
use rand::Rng;
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinHandle;
use tokio::time::{sleep_until, Instant};
use tokio_util::sync::CancellationToken;
use tokio_util::task::TaskTracker;
use tracing::{debug, info, warn};
use zenon_common::logs::targets::FETCHER as LOG;
use zenon_common::types::Hash;
use zenon_nom::{DetailedMomentum, Momentum};

use crate::clock::{process_exit_fatal_handler, FatalHandler};
use crate::error::{Error, Sentinel};
use crate::interfaces::InsertChainResult;
use crate::prque::Prque;

#[cfg(test)]
mod reject_hook_tests;
#[cfg(test)]
mod stop_tests;
#[cfg(test)]
mod test_util;
#[cfg(test)]
mod tests;

/// Time allowance before an announced block is explicitly requested.
const ARRIVE_TIMEOUT: Duration = Duration::from_millis(500);
/// Interval used to collate almost-expired announces with fetches.
const GATHER_SLACK: Duration = Duration::from_millis(100);
/// Maximum alloted time to return an explicitly requested block.
const FETCH_TIMEOUT: Duration = Duration::from_secs(5);
/// Maximum allowed backward distance from the chain head.
const MAX_UNCLE_DIST: u64 = 7;
/// Maximum allowed distance from the chain head to queue.
const MAX_QUEUE_DIST: i64 = 32;
/// Maximum number of unique blocks a peer may have announced; also the largest
/// batch one fetch request names (Go `HashLimit`).
pub const HASH_LIMIT: usize = 256;
/// Maximum number of unique blocks a peer may have delivered.
const BLOCK_LIMIT: i64 = 64;

/// Returned by the entry points once the fetcher has been stopped (Go
/// `errTerminated`).
pub static ERR_TERMINATED: Sentinel = Sentinel::new("terminated");

/// Retrieves a block from the local chain (Go `blockRetrievalFn`).
pub type BlockRetrievalFn = Arc<dyn Fn(Hash) -> Option<Arc<DetailedMomentum>> + Send + Sync>;

/// Sends a block retrieval request (Go `blockRequesterFn`). The returned
/// future performs the network I/O; the fetcher runs it as a tracked task.
pub type BlockRequesterFn =
    Arc<dyn Fn(Vec<Hash>) -> BoxFuture<'static, Result<(), Error>> + Send + Sync>;

/// Runs structural pre-checks on a detailed momentum before propagation
/// (Go `blockVerifierFn`); signature and producer verification happen later
/// during insertion. A momentum that fails is discarded and the peer that
/// delivered it is not penalised.
pub type BlockVerifierFn = Arc<dyn Fn(&DetailedMomentum) -> Result<(), Error> + Send + Sync>;

/// Broadcasts a block to connected peers (Go `blockBroadcasterFn`).
pub type BlockBroadcasterFn = Arc<dyn Fn(Arc<DetailedMomentum>, bool) + Send + Sync>;

/// Retrieves the current chain height (Go `chainHeightFn`).
pub type ChainHeightFn = Arc<dyn Fn() -> u64 + Send + Sync>;

/// Inserts a batch of blocks into the local chain (Go `chainInsertFn`).
pub type ChainInsertFn = Arc<dyn Fn(&[Arc<DetailedMomentum>]) -> InsertChainResult + Send + Sync>;

/// Drops a peer detected as malicious (Go `peerDropFn`).
pub type PeerDropFn = Arc<dyn Fn(&str) + Send + Sync>;

/// Reports that a momentum served by the peer failed to import, with the
/// import error (Go `peerRejectFn`). Optional.
pub type PeerRejectFn = Arc<dyn Fn(&str, Error) + Send + Sync>;

/// Testing hook receiving a batch of hashes (Go `func([]types.Hash)`).
type HashesHook = Arc<dyn Fn(&[Hash]) + Send + Sync>;

/// Testing hook receiving an imported momentum (Go `func(*nom.Momentum)`).
type ImportedHook = Arc<dyn Fn(&Momentum) + Send + Sync>;

/// The hash notification of the availability of a new block in the network
/// (Go `announce`).
#[derive(Clone)]
struct Announce {
    /// Hash of the block being announced.
    hash: Hash,
    /// Timestamp of the announcement.
    time: Instant,
    /// Peer originating the notification.
    origin: String,
    /// Fetcher function to retrieve the block.
    fetch: BlockRequesterFn,
}

/// A scheduled import operation (Go `inject`).
#[derive(Clone)]
struct Inject {
    origin: String,
    detailed: Arc<DetailedMomentum>,
}

/// Blocks delivered by a peer, handed to the actor for filtering (Go
/// `filterRequest`). `peer` identifies the peer that actually sent them, so
/// explicit fetches are attributed to it rather than to whoever announced the
/// hash.
struct FilterRequest {
    peer: String,
    blocks: Vec<Arc<DetailedMomentum>>,
    reply: oneshot::Sender<Vec<Arc<DetailedMomentum>>>,
}

/// An item handed to the actor over an unbuffered Go channel: the sender is
/// released once the actor has taken it.
struct Handoff<T> {
    item: T,
    taken: oneshot::Sender<()>,
}

impl<T> Handoff<T> {
    fn take(self) -> T {
        let _ = self.taken.send(());
        self.item
    }
}

/// Testing hooks (Go `fetchingHook`, `expiredHook`, `importedHook`).
#[derive(Clone, Default)]
pub(crate) struct Hooks {
    /// Called upon starting a block fetch.
    fetching: Option<HashesHook>,
    /// Called after timed-out fetches are swept.
    expired: Option<HashesHook>,
    /// Called upon successful block import.
    imported: Option<ImportedHook>,
}

/// Callbacks, hooks and lifecycle handles shared by the actor and the tasks it
/// starts.
struct Shared {
    /// Retrieves a block from the local chain.
    get_block: BlockRetrievalFn,
    /// Runs the structural pre-check on a momentum before import.
    verify_block: BlockVerifierFn,
    /// Broadcasts a block to connected peers.
    broadcast_block: BlockBroadcasterFn,
    /// Retrieves the current chain's height.
    chain_height: ChainHeightFn,
    /// Injects a batch of blocks into the chain.
    insert_chain: ChainInsertFn,
    /// Drops a peer for misbehaving; no fetcher path calls it at present (as
    /// in Go, it is accepted and kept for the constructor's contract).
    #[allow(dead_code)]
    drop_peer: PeerDropFn,
    /// Reports an import failure attributed to a peer (optional).
    reject_peer: Option<PeerRejectFn>,
    /// Invoked if an import task panics (fail-closed, never swallow).
    fatal: FatalHandler,
    hooks: Hooks,
    /// Go `quit`.
    quit: CancellationToken,
    /// Go `wg`: the actor, imports, broadcasts and block requests.
    tracker: TaskTracker,
    /// Go `done`: completion notices of imports.
    done: mpsc::UnboundedSender<Hash>,
}

/// Sends the import's completion notice when dropped, so it is delivered on
/// every exit path (Go `defer`).
struct DoneNotice<'a> {
    done: &'a mpsc::UnboundedSender<Hash>,
    hash: Hash,
}

impl Drop for DoneNotice<'_> {
    fn drop(&mut self) {
        // Once the actor has exited nobody takes the notice; it is not waited
        // for.
        let _ = self.done.send(self.hash);
    }
}

/// First four bytes of a hash, for logs (Go `hash[:4]`).
struct Short(Hash);

impl fmt::Display for Short {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for b in &self.0 .0[..4] {
            write!(f, "{b:02x}")?;
        }
        Ok(())
    }
}

impl Shared {
    /// Runs a block insertion into the chain on a tracked blocking task (Go
    /// `insert`). The whole import, from the parent lookup to the broadcast,
    /// is accounted on the tracker before the task starts, so `stop` waits
    /// for it wherever it is.
    fn insert(self: &Arc<Self>, peer: String, detailed: Arc<DetailedMomentum>) {
        let momentum = &detailed.momentum;
        info!(target: LOG, peer = %peer, momentum = momentum.height, hash = %Short(momentum.hash), "Peer importing momentum");
        let shared = Arc::clone(self);
        self.tracker.spawn(async move {
            let shared_blocking = Arc::clone(&shared);
            let res = tokio::task::spawn_blocking(move || {
                let _done = DoneNotice {
                    done: &shared_blocking.done,
                    hash: detailed.momentum.hash,
                };
                shared_blocking.import(&peer, detailed);
            })
            .await;
            if let Err(join_err) = res {
                if join_err.is_panic() {
                    (shared.fatal)(
                        "fetcher import task panicked",
                        &Error::msg(format!("fetcher import panicked: {join_err}")),
                    );
                }
            }
        });
    }

    /// The body of an import task.
    fn import(self: &Arc<Self>, peer: &str, detailed: Arc<DetailedMomentum>) {
        let momentum = &detailed.momentum;
        let hash = momentum.hash;

        // If the parent's unknown, abort insertion
        if (self.get_block)(momentum.previous_hash).is_none() {
            return;
        }
        // Run the structural pre-check before import. A momentum that fails
        // it is discarded here, so it is neither imported nor broadcast. The
        // peer that delivered it is not dropped: it is usually relaying the
        // momentum, nodes of earlier releases relay before they validate, and
        // nothing the pre-check reads tells a momentum the deliverer altered
        // from one it passed on unchanged. The timestamp verdict also depends
        // on the local clock, so the same momentum can pass moments later.
        // The per-peer queue allowance bounds how many deliveries from one
        // peer are being checked at a time.
        if let Err(err) = (self.verify_block)(&detailed) {
            info!(target: LOG, peer = %peer, momentum = momentum.height, hash = %Short(hash), reason = %err, "momentum verification failed");
            return;
        }
        // Run the actual import and log any issues
        if let (_, Some(err)) = (self.insert_chain)(std::slice::from_ref(&detailed)) {
            warn!(target: LOG, peer = %peer, momentum = momentum.height, hash = %Short(hash), reason = %err, "momentum import failed");
            if let Some(reject) = &self.reject_peer {
                reject(peer, err);
            }
            return;
        }
        // If import succeeded, broadcast the momentum
        let shared = Arc::clone(self);
        let block = Arc::clone(&detailed);
        self.tracker.spawn(async move {
            let shared_blocking = Arc::clone(&shared);
            let res = tokio::task::spawn_blocking(move || {
                (shared_blocking.broadcast_block)(block, true);
            })
            .await;
            if let Err(join_err) = res {
                if join_err.is_panic() {
                    (shared.fatal)(
                        "fetcher broadcast task panicked",
                        &Error::msg(format!("fetcher broadcast panicked: {join_err}")),
                    );
                }
            }
        });

        // Invoke the testing hook if needed
        if let Some(hook) = &self.hooks.imported {
            hook(momentum);
        }
    }
}

/// The tables owned by the actor (the stateful half of Go `Fetcher`).
struct State {
    shared: Arc<Shared>,

    // Announce states
    /// Per peer announce counts to prevent memory exhaustion.
    announces: HashMap<String, i64>,
    /// Announced blocks, scheduled for fetching.
    announced: HashMap<Hash, Vec<Announce>>,
    /// Announced blocks, currently fetching.
    fetching: HashMap<Hash, Announce>,
    /// Announce time of the oldest pending fetch as of the last sweep, `None`
    /// when none.
    oldest_fetch: Option<Instant>,

    // Block cache
    /// Queue containing the import operations (block number sorted).
    queue: Prque<Inject>,
    /// Per peer block counts to prevent memory exhaustion.
    queues: HashMap<String, i64>,
    /// Set of already queued blocks (to dedup imports).
    queued: HashMap<Hash, Inject>,
}

/// The receiving ends of the actor's command channels.
struct Channels {
    notify: mpsc::Receiver<Handoff<Announce>>,
    inject: mpsc::Receiver<Handoff<Inject>>,
    filter: mpsc::Receiver<FilterRequest>,
    done: mpsc::UnboundedReceiver<Hash>,
}

/// Where the actor's tables currently live.
enum Slot {
    /// Not started: the tables and channels wait for `start`.
    Idle(Box<State>, Channels),
    /// Owned by the running actor.
    Running(JoinHandle<State>),
    /// `stop` is joining the actor.
    Stopping,
    /// The actor has exited and handed its tables back (inspected by tests).
    #[cfg_attr(not(test), allow(dead_code))]
    Stopped(Option<Box<State>>),
}

/// Accumulates block announcements from various peers and schedules them for
/// retrieval (Go `Fetcher`).
pub struct Fetcher {
    shared: Arc<Shared>,
    notify: mpsc::Sender<Handoff<Announce>>,
    inject: mpsc::Sender<Handoff<Inject>>,
    filter: mpsc::Sender<FilterRequest>,
    slot: Mutex<Slot>,
}

/// Sleeps until `deadline`, or forever when the timer is not armed.
async fn timer(deadline: Option<Instant>) {
    match deadline {
        Some(at) => sleep_until(at).await,
        None => pending().await,
    }
}

/// Hands `item` to the actor over a Go unbuffered channel: returns true once
/// the actor has taken it, false if `quit` closes first.
async fn handoff<T>(tx: &mpsc::Sender<Handoff<T>>, item: T, quit: &CancellationToken) -> bool {
    if quit.is_cancelled() {
        return false;
    }
    let (taken_tx, taken_rx) = oneshot::channel();
    let msg = Handoff {
        item,
        taken: taken_tx,
    };
    tokio::select! {
        biased;
        () = quit.cancelled() => return false,
        sent = tx.send(msg) => {
            if sent.is_err() {
                return false;
            }
        }
    }
    tokio::select! {
        biased;
        taken = taken_rx => taken.is_ok(),
        () = quit.cancelled() => false,
    }
}

impl Fetcher {
    /// Creates a block fetcher to retrieve blocks based on hash announcements
    /// (Go `New`).
    pub fn new(
        get_block: BlockRetrievalFn,
        verify_block: BlockVerifierFn,
        broadcast_block: BlockBroadcasterFn,
        chain_height: ChainHeightFn,
        insert_chain: ChainInsertFn,
        drop_peer: PeerDropFn,
        reject_peer: Option<PeerRejectFn>,
    ) -> Self {
        Self::new_with_fatal(
            get_block,
            verify_block,
            broadcast_block,
            chain_height,
            insert_chain,
            drop_peer,
            reject_peer,
            process_exit_fatal_handler(),
        )
    }

    /// Creates a block fetcher with an injectable [`FatalHandler`] invoked if
    /// an import task panics.
    #[allow(clippy::too_many_arguments)]
    pub fn new_with_fatal(
        get_block: BlockRetrievalFn,
        verify_block: BlockVerifierFn,
        broadcast_block: BlockBroadcasterFn,
        chain_height: ChainHeightFn,
        insert_chain: ChainInsertFn,
        drop_peer: PeerDropFn,
        reject_peer: Option<PeerRejectFn>,
        fatal: FatalHandler,
    ) -> Self {
        Self::with_hooks_and_fatal(
            get_block,
            verify_block,
            broadcast_block,
            chain_height,
            insert_chain,
            drop_peer,
            reject_peer,
            Hooks::default(),
            fatal,
        )
    }

    #[allow(clippy::too_many_arguments)]
    #[cfg(test)]
    pub(crate) fn with_hooks(
        get_block: BlockRetrievalFn,
        verify_block: BlockVerifierFn,
        broadcast_block: BlockBroadcasterFn,
        chain_height: ChainHeightFn,
        insert_chain: ChainInsertFn,
        drop_peer: PeerDropFn,
        reject_peer: Option<PeerRejectFn>,
        hooks: Hooks,
    ) -> Self {
        Self::with_hooks_and_fatal(
            get_block,
            verify_block,
            broadcast_block,
            chain_height,
            insert_chain,
            drop_peer,
            reject_peer,
            hooks,
            process_exit_fatal_handler(),
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn with_hooks_and_fatal(
        get_block: BlockRetrievalFn,
        verify_block: BlockVerifierFn,
        broadcast_block: BlockBroadcasterFn,
        chain_height: ChainHeightFn,
        insert_chain: ChainInsertFn,
        drop_peer: PeerDropFn,
        reject_peer: Option<PeerRejectFn>,
        hooks: Hooks,
        fatal: FatalHandler,
    ) -> Self {
        let (notify_tx, notify_rx) = mpsc::channel(1);
        let (inject_tx, inject_rx) = mpsc::channel(1);
        let (filter_tx, filter_rx) = mpsc::channel(1);
        let (done_tx, done_rx) = mpsc::unbounded_channel();
        let shared = Arc::new(Shared {
            get_block,
            verify_block,
            broadcast_block,
            chain_height,
            insert_chain,
            drop_peer,
            reject_peer,
            fatal,
            hooks,
            quit: CancellationToken::new(),
            tracker: TaskTracker::new(),
            done: done_tx,
        });
        let state = State {
            shared: Arc::clone(&shared),
            announces: HashMap::new(),
            announced: HashMap::new(),
            fetching: HashMap::new(),
            oldest_fetch: None,
            queue: Prque::new(),
            queues: HashMap::new(),
            queued: HashMap::new(),
        };
        let channels = Channels {
            notify: notify_rx,
            inject: inject_rx,
            filter: filter_rx,
            done: done_rx,
        };
        Self {
            shared,
            notify: notify_tx,
            inject: inject_tx,
            filter: filter_tx,
            slot: Mutex::new(Slot::Idle(Box::new(state), channels)),
        }
    }

    /// Boots up the announcement based synchroniser, accepting and processing
    /// hash notifications and block fetches until termination is requested
    /// (Go `Start`). Must be called within a tokio runtime; later calls do
    /// nothing.
    pub fn start(&self) {
        let mut slot = self.slot.lock();
        if self.shared.quit.is_cancelled() {
            return;
        }
        if !matches!(*slot, Slot::Idle(..)) {
            return;
        }
        let Slot::Idle(state, channels) = std::mem::replace(&mut *slot, Slot::Stopping) else {
            unreachable!("slot checked to be idle under the lock");
        };
        let handle = self.shared.tracker.spawn(state.run(channels));
        *slot = Slot::Running(handle);
    }

    /// Terminates the announcement based synchroniser and returns once the
    /// event loop and every task it started (imports, broadcasts and block
    /// requests) have finished (Go `Stop`). Imports are accounted on the
    /// tracker by the loop before they are spawned, so a loop joined here
    /// cannot leave one behind; an import that completes after the loop has
    /// exited does not block on its completion notice. Idempotent.
    pub async fn stop(&self) {
        let handle = {
            let mut slot = self.slot.lock();
            self.shared.quit.cancel();
            self.shared.tracker.close();
            if matches!(*slot, Slot::Running(_)) {
                match std::mem::replace(&mut *slot, Slot::Stopping) {
                    Slot::Running(handle) => Some(handle),
                    _ => unreachable!("slot checked to be running under the lock"),
                }
            } else {
                None
            }
        };
        if let Some(handle) = handle {
            let state = match handle.await {
                Ok(state) => Some(Box::new(state)),
                Err(err) if err.is_panic() => std::panic::resume_unwind(err.into_panic()),
                Err(_) => None,
            };
            *self.slot.lock() = Slot::Stopped(state);
        }
        self.shared.tracker.wait().await;
    }

    /// Announces the potential availability of a new block in the network
    /// (Go `Notify`).
    pub async fn notify(
        &self,
        peer: &str,
        hash: Hash,
        time: Instant,
        fetcher: BlockRequesterFn,
    ) -> Result<(), Error> {
        let block = Announce {
            hash,
            time,
            origin: peer.to_owned(),
            fetch: fetcher,
        };
        if handoff(&self.notify, block, &self.shared.quit).await {
            Ok(())
        } else {
            Err(Error::sentinel(&ERR_TERMINATED))
        }
    }

    /// Tries to fill gaps in the fetcher's future import queue (Go `Enqueue`).
    pub async fn enqueue(&self, peer: &str, block: Arc<DetailedMomentum>) -> Result<(), Error> {
        let op = Inject {
            origin: peer.to_owned(),
            detailed: block,
        };
        if handoff(&self.inject, op, &self.shared.quit).await {
            Ok(())
        } else {
            Err(Error::sentinel(&ERR_TERMINATED))
        }
    }

    /// Extracts all the blocks that were explicitly requested by the fetcher,
    /// returning those that should be handled differently (Go `Filter`).
    /// `peer` identifies the connection the blocks actually arrived on, so
    /// that explicit fetches are attributed - and any misbehaving sender
    /// penalized - correctly, regardless of which peer originally announced
    /// the hash. Returns an empty list (Go `nil`) once stopped.
    pub async fn filter(
        &self,
        peer: &str,
        blocks: Vec<Arc<DetailedMomentum>>,
    ) -> Vec<Arc<DetailedMomentum>> {
        let quit = &self.shared.quit;
        if quit.is_cancelled() {
            return Vec::new();
        }
        // Send the filter request, with the block list, to the fetcher
        let (reply_tx, reply_rx) = oneshot::channel();
        let req = FilterRequest {
            peer: peer.to_owned(),
            blocks,
            reply: reply_tx,
        };
        tokio::select! {
            biased;
            () = quit.cancelled() => return Vec::new(),
            sent = self.filter.send(req) => {
                if sent.is_err() {
                    return Vec::new();
                }
            }
        }
        // Retrieve the blocks remaining after filtering
        tokio::select! {
            biased;
            blocks = reply_rx => blocks.unwrap_or_default(),
            () = quit.cancelled() => Vec::new(),
        }
    }

    /// Runs an import directly (Go tests call `f.insert`).
    #[cfg(test)]
    fn insert(&self, peer: &str, detailed: Arc<DetailedMomentum>) {
        self.shared.insert(peer.to_owned(), detailed);
    }

    /// Gives a test the actor's tables while the actor is not running (before
    /// `start` or after `stop`).
    #[cfg(test)]
    fn with_state<R>(&self, f: impl FnOnce(&mut State) -> R) -> R {
        let mut slot = self.slot.lock();
        match &mut *slot {
            Slot::Idle(state, _) | Slot::Stopped(Some(state)) => f(state),
            Slot::Running(_) | Slot::Stopping | Slot::Stopped(None) => {
                panic!("the fetcher's tables are owned by its running actor")
            }
        }
    }
}

impl Drop for Fetcher {
    fn drop(&mut self) {
        // A fetcher dropped without `stop` must not leave its actor running.
        self.shared.quit.cancel();
    }
}

impl State {
    /// The main fetcher loop, checking and processing various notification
    /// events (Go `loop`). Returns the tables once `quit` closes.
    async fn run(mut self, mut ch: Channels) -> State {
        let shared = Arc::clone(&self.shared);
        let quit = shared.quit.clone();
        // Iterate the block fetching until a quit is requested
        let mut fetch: Option<Instant> = None;
        let mut expire: Option<Instant> = None;
        loop {
            // Clean up any expired block fetches. Expired entries still count
            // against their peer's announce allowance, so the sweep must also
            // run when nothing else wakes the loop: arm a timer for the oldest
            // surviving fetch so the allowance is released on time. Adding 1ns
            // ensures `elapsed > FETCH_TIMEOUT` holds strictly even under
            // tokio's paused clock where `sleep_until` wakes at the exact
            // deadline.
            self.sweep_expired();
            if let Some(oldest) = self.oldest_fetch {
                expire = Some(oldest + FETCH_TIMEOUT + Duration::from_nanos(1));
            }
            // Import any queued blocks that could potentially fit
            let height = (shared.chain_height)();
            while let Some(op) = self.queue.pop_item() {
                let momentum = &op.detailed.momentum;

                // If too high up the chain or phase, continue later
                let number = momentum.height;
                if number > height.wrapping_add(1) {
                    let priority = -(number as f32);
                    self.queue.push(op, priority);
                    break;
                }
                // Otherwise if fresh and still unknown, try and import
                let hash = momentum.hash;
                if number.wrapping_add(MAX_UNCLE_DIST) < height
                    || (shared.get_block)(hash).is_some()
                {
                    self.forget_block(hash);
                    continue;
                }
                shared.insert(op.origin, op.detailed);
            }
            // Wait for an outside event to occur
            tokio::select! {
                () = quit.cancelled() => {
                    // Fetcher terminating, abort all operations
                    return self;
                }

                Some(notification) = ch.notify.recv() => {
                    let notification = notification.take();
                    // A block was announced, make sure the peer isn't DOSing
                    // us. Release fetches that timed out since the last sweep
                    // first, so a peer at its limit is judged on live entries
                    // only.
                    self.release_expired(&notification.origin);
                    let count = self.announces.get(&notification.origin).copied().unwrap_or(0) + 1;
                    if count > HASH_LIMIT as i64 {
                        info!(target: LOG, peer = %notification.origin, hash_limit = HASH_LIMIT, "Peer exceeded outstanding announces");
                        continue;
                    }
                    // All is well, schedule the announce if block's not yet
                    // downloading
                    if self.fetching.contains_key(&notification.hash) {
                        continue;
                    }
                    self.announces.insert(notification.origin.clone(), count);
                    self.announced.entry(notification.hash).or_default().push(notification);
                    if self.announced.len() == 1 {
                        self.reschedule(&mut fetch);
                    }
                }

                Some(op) = ch.inject.recv() => {
                    // A direct block insertion was requested, try and fill any
                    // pending gaps
                    let op = op.take();
                    self.enqueue(&op.origin, op.detailed);
                }

                Some(hash) = ch.done.recv() => {
                    // A pending import finished, remove all traces of the
                    // notification
                    self.forget_hash(hash);
                    self.forget_block(hash);
                }

                () = timer(fetch) => {
                    fetch = None;
                    self.fetch_due();
                    // Schedule the next fetch if blocks are still pending
                    self.reschedule(&mut fetch);
                }

                () = timer(expire) => {
                    // The oldest fetch has timed out; the sweep at the top of
                    // the loop removes it and releases the peer's allowance.
                    expire = None;
                }

                Some(req) = ch.filter.recv() => {
                    // Blocks arrived, extract any explicit fetches, return all
                    // else
                    let FilterRequest { peer, blocks, reply } = req;
                    let mut explicit = Vec::new();
                    let mut download = Vec::new();
                    for detailed in blocks {
                        let hash = detailed.momentum.hash;

                        // Filter explicitly requested blocks from hash
                        // announcements
                        if self.fetching.contains_key(&hash) && !self.queued.contains_key(&hash) {
                            // Discard if already imported by other means
                            if (shared.get_block)(hash).is_none() {
                                explicit.push(detailed);
                            } else {
                                self.forget_hash(hash);
                            }
                        } else {
                            download.push(detailed);
                        }
                    }

                    if reply.send(download).is_err() && quit.is_cancelled() {
                        return self;
                    }
                    // Schedule the retrieved blocks for ordered import,
                    // attributing them to the peer that actually delivered
                    // them rather than the peer that announced the hash.
                    for block in explicit {
                        if self.fetching.contains_key(&block.momentum.hash) {
                            self.enqueue(&peer, block);
                        }
                    }
                }
            }
        }
    }

    /// At least one block's timer ran out: moves every announce older than
    /// the arrival allowance to fetching and sends out the block requests.
    fn fetch_due(&mut self) {
        let mut request: HashMap<String, Vec<Hash>> = HashMap::new();
        let mut rng = rand::thread_rng();

        let hashes: Vec<Hash> = self.announced.keys().copied().collect();
        for hash in hashes {
            let Some(announces) = self.announced.get(&hash) else {
                continue;
            };
            if Instant::now().saturating_duration_since(announces[0].time)
                > ARRIVE_TIMEOUT - GATHER_SLACK
            {
                // Pick a random peer to retrieve from, reset all others
                let announce = announces[rng.gen_range(0..announces.len())].clone();
                self.forget_hash(hash);

                // If the block still didn't arrive, queue for fetching. The
                // fetching entry is outstanding work for the chosen peer, so
                // count it again: forget_hash just released the announce and
                // will release this entry when the fetch completes or times
                // out.
                if (self.shared.get_block)(hash).is_none() {
                    request
                        .entry(announce.origin.clone())
                        .or_default()
                        .push(hash);
                    *self.announces.entry(announce.origin.clone()).or_insert(0) += 1;
                    self.fetching.insert(hash, announce);
                }
            }
        }
        // Send out all block requests
        for (peer, hashes) in request {
            if !hashes.is_empty() {
                // Log a summary rather than the whole list.
                debug!(target: LOG, peer = %peer, count = hashes.len(), first_hash = %Short(hashes[0]), "fetching");
            }
            // Create a closure of the fetch and schedule it on a new task
            let fetcher = Arc::clone(&self.fetching[&hashes[0]].fetch);
            let shared = Arc::clone(&self.shared);
            self.shared.tracker.spawn(async move {
                if let Some(hook) = &shared.hooks.fetching {
                    hook(&hashes);
                }
                // The request's outcome is not consulted (Go ignores it);
                // a request still in flight at stop is abandoned.
                tokio::select! {
                    _ = fetcher(hashes) => {}
                    () = shared.quit.cancelled() => {}
                }
            });
        }
    }

    /// Forgets every pending fetch older than the fetch timeout, records the
    /// announce time of the oldest survivor for the expiry timer and for
    /// admission, and reports the expired hashes to the test hook (Go
    /// `sweepExpired`).
    fn sweep_expired(&mut self) {
        let mut expired = Vec::new();
        self.oldest_fetch = None;
        let pending: Vec<(Hash, Instant)> =
            self.fetching.iter().map(|(h, a)| (*h, a.time)).collect();
        for (hash, time) in pending {
            if Instant::now().saturating_duration_since(time) > FETCH_TIMEOUT {
                self.forget_hash(hash);
                if self.shared.hooks.expired.is_some() {
                    expired.push(hash);
                }
            } else if self.oldest_fetch.is_none_or(|oldest| time < oldest) {
                self.oldest_fetch = Some(time);
            }
        }
        if !expired.is_empty() {
            if let Some(hook) = &self.shared.hooks.expired {
                hook(&expired);
            }
        }
    }

    /// Sweeps timed-out fetches when `peer` is at its announce allowance and
    /// the oldest pending fetch has passed its timeout since the last sweep
    /// (Go `releaseExpired`). The sweep runs before the loop blocks in select,
    /// so when the timeout passes while the loop is blocked and a notification
    /// is selected ahead of the expiry timer, the peer would otherwise be
    /// judged against fetches that have already timed out. The sweep only
    /// runs when something has actually expired, and each fetch expires once,
    /// so a peer at its limit cannot make refused announces cost repeated
    /// walks of the table.
    fn release_expired(&mut self, peer: &str) {
        let count = self.announces.get(peer).copied().unwrap_or(0);
        let Some(oldest) = self.oldest_fetch else {
            return;
        };
        if count < HASH_LIMIT as i64
            || Instant::now().saturating_duration_since(oldest) <= FETCH_TIMEOUT
        {
            return;
        }
        self.sweep_expired();
    }

    /// Resets the fetch timer to the next announce timeout (Go `reschedule`).
    fn reschedule(&self, fetch: &mut Option<Instant>) {
        // Short circuit if no blocks are announced
        if self.announced.is_empty() {
            return;
        }
        // Otherwise find the earliest expiring announcement
        let mut earliest = Instant::now();
        for announces in self.announced.values() {
            if earliest > announces[0].time {
                earliest = announces[0].time;
            }
        }
        // Go `fetch.Reset(arriveTimeout - time.Since(earliest))`.
        *fetch = Some(earliest + ARRIVE_TIMEOUT);
    }

    /// Schedules a new future import operation, if the block to be imported
    /// has not yet been seen (Go `enqueue`).
    fn enqueue(&mut self, peer: &str, detailed: Arc<DetailedMomentum>) {
        let block = &detailed.momentum;
        let hash = block.hash;

        // Ensure the peer isn't DOSing us
        let count = self.queues.get(peer).copied().unwrap_or(0) + 1;
        if count > BLOCK_LIMIT {
            info!(target: LOG, peer = %peer, momentum = block.height, hash = %Short(hash), exceeded_allowance = BLOCK_LIMIT, "Peer discarded block");
            return;
        }
        // Discard any past or too distant blocks
        let dist = (block.height as i64).wrapping_sub((self.shared.chain_height)() as i64);
        if dist < -(MAX_UNCLE_DIST as i64) || dist > MAX_QUEUE_DIST {
            info!(target: LOG, peer = %peer, momentum = block.height, hash = %Short(hash), distance = dist, "Peer discarded block");
            return;
        }
        // Schedule the block for future importing
        if !self.queued.contains_key(&hash) {
            let height = block.height;
            let op = Inject {
                origin: peer.to_owned(),
                detailed: Arc::clone(&detailed),
            };
            self.queues.insert(peer.to_owned(), count);
            self.queued.insert(hash, op.clone());
            self.queue.push(op, -(height as f32));

            debug!(target: LOG, peer = %peer, momentum = height, hash = %Short(hash), total = self.queue.size(), "Peer queued block");
        }
    }

    /// Removes all traces of a block announcement from the internal state
    /// (Go `forgetHash`).
    fn forget_hash(&mut self, hash: Hash) {
        // Remove all pending announces and decrement DOS counters. A counter
        // that reaches zero is dropped rather than kept, so it can never sit
        // below zero and grant a peer extra announces.
        if let Some(announces) = self.announced.remove(&hash) {
            for announce in &announces {
                release(&mut self.announces, &announce.origin);
            }
        }

        // Remove any pending fetches and decrement the DOS counters
        if let Some(announce) = self.fetching.remove(&hash) {
            release(&mut self.announces, &announce.origin);
        }
    }

    /// Removes all traces of a queued block from the internal state (Go
    /// `forgetBlock`).
    fn forget_block(&mut self, hash: Hash) {
        if let Some(insert) = self.queued.remove(&hash) {
            let count = self.queues.entry(insert.origin.clone()).or_insert(0);
            *count -= 1;
            if *count == 0 {
                self.queues.remove(&insert.origin);
            }
        }
    }
}

/// Decrements a peer's announce counter, dropping it once it reaches zero (Go
/// `f.announces[origin]--; if <= 0 { delete }`).
fn release(announces: &mut HashMap<String, i64>, origin: &str) {
    let count = announces.entry(origin.to_owned()).or_insert(0);
    *count -= 1;
    if *count <= 0 {
        announces.remove(origin);
    }
}
