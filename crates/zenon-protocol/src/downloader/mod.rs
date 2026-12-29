//! Multi-peer windowed momentum sync (port of go-zenon-v1 `internal/protocol/downloader.go`).
//!
//! A session follows the hash list of one peer, its origin. Hashes are asked for in ascending
//! order from the momentum behind the local head, up to [`HEADER_WINDOW_PIPELINES`] windows at
//! once. The momentums behind them are fetched from every healthy peer, lowest first, and handed
//! to the importer in height order. A failure is held against the peer it belongs to: the origin
//! for what its list decides, otherwise whoever delivered the momentum.
//!
//! Lock order (`OWNERSHIP.tsv`): `Downloader.state` is `L5`. Under it only leaf locks are taken
//! (`Peer.head`, `PeerQuarantine`, the clock). Chain reads, imports, requests and disconnects
//! run without it.

mod cache;
mod delivery;
mod schedule;
mod session;
mod stage;
#[cfg(test)]
mod tests;

use std::collections::hash_map::RandomState;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::Arc;

use tokio::sync::Notify;
use tokio::time::{Duration, Instant};
use zenon_common::cancel::CancellationToken;
use zenon_common::logs::targets;
use zenon_common::sync::{lock_rank, Mutex};
use zenon_common::types::Hash;
use zenon_common::zwarn;
use zenon_nom::DetailedMomentum;
use zenon_p2p::BoxFuture;

use self::cache::BlockCache;
pub use self::cache::BLOCK_CACHE_MAX_BYTES;
pub use self::stage::STAGE_MAX_BYTES;
use crate::attribution::BatchAttribution;
use crate::clock::{FatalHandler, NowFn};
use crate::error::ProtocolError;
use crate::interfaces::{SyncInfo, SyncState};
use crate::peer::RelayedMomentum;
use crate::quarantine::PeerQuarantine;

/// Most hashes asked for, or taken from, one hash list message (`MaxHashFetch`).
pub const MAX_HASH_FETCH: usize = 512;
/// Most momentums asked for in one `GetBlocksMsg`, and sent in reply (`MaxBlocksResponse`).
pub const MAX_BLOCK_FETCH: usize = 128;
/// Hash windows in flight at once, however long the origin takes.
pub const MIN_HEADER_WINDOW_PIPELINES: usize = 4;
/// Hash windows in flight at once while the origin answers within [`PROMPT_HASH_REPLY`].
pub const HEADER_WINDOW_PIPELINES: usize = 16;
/// A hash window that takes longer than this waits behind others, or behind momentums.
const PROMPT_HASH_REPLY: Duration = Duration::from_secs(1);
/// Most hashes a session queues.
pub const MAX_QUEUED_HASHES: usize = 262_144;
/// How far ahead of the import cursor hashes are asked for before momentums arrive.
pub const MIN_HEADER_LOOKAHEAD: usize = 8_192;
/// How far ahead of the import cursor hashes are asked for.
pub const HEADER_LOOKAHEAD_CAP: usize = 65_536;
/// Most momentums cached ahead of the importer. They take [`BLOCK_CACHE_MAX_BYTES`] at most.
pub const BLOCK_CACHE_LIMIT: usize = 32_768;
/// Cached momentums above which only the head of the line is fetched.
pub const BLOCK_THROTTLE_THRESHOLD: usize = 16_384;
/// Most momentums in one import.
pub const MAX_BLOCK_PROCESS: usize = 256;
/// Leading positions of the queue that are fetched whatever the cache holds.
pub const HEAD_OF_LINE_PRIORITY_SLOTS: usize = 2 * MAX_BLOCK_PROCESS;
/// Requests a new peer may have in flight.
const DEFAULT_PEER_MAX_INFLIGHT: usize = 2;
/// Requests a fast peer may have in flight.
const MAX_PEER_MAX_INFLIGHT: usize = 4;
/// Batches waiting for the importer.
const IMPORT_PIPELINE_DEPTH: usize = 2;
/// A hash request without a reply for this long is counted as missed.
pub const HASH_TTL: Duration = Duration::from_secs(5);
/// Age at which a block request is sent to a second peer as well.
pub const BLOCK_SOFT_TTL: Duration = Duration::from_secs(3);
/// How far ahead of the importer a block request is late sooner.
const SOON_SLOTS: u64 = 16_384;
/// Of the block requests in flight one in so many may be a second one for the same momentums.
const SECOND_REQUEST_SHARE: usize = 8;
/// Age at which a block request is given up.
pub const BLOCK_HARD_TTL: Duration = Duration::from_secs(9);
/// A session without progress for this long ends.
pub const STALL_TIMEOUT: Duration = Duration::from_secs(36);
/// How long an unproductive peer is passed over.
pub const UNPRODUCTIVE_PEER_BACKOFF: Duration = Duration::from_secs(60);
/// How long a peer is passed over that served a momentum ahead of the local clock
/// (`ImportDeferredCooldown`).
pub const EARLY_MOMENTUM_BACKOFF: Duration = Duration::from_secs(30);
/// Least time between two requests to a peer for a momentum it only relayed.
pub const RELAY_PENDING_BACKOFF: Duration = Duration::from_secs(1);
/// Empty replies after which a peer is not asked for the momentum it relayed any more.
pub const MAX_RELAY_MISSES: usize = 2;
/// How long anything short of an import may keep production blocked.
pub const PRODUCER_STALL_WINDOW: Duration = Duration::from_secs(60);
/// How often a running session looks at its timers.
const SESSION_TICK: Duration = Duration::from_millis(50);

/// What a session needs of a peer (`SyncPeer`).
pub trait SyncPeer: Send + Sync {
    fn id(&self) -> &str;
    /// The height it is known to hold. Called under the state lock.
    fn height(&self) -> u64;
    /// The same with the highest momentum it relayed, which it may not hold.
    fn held_and_relayed(&self) -> (u64, Option<RelayedMomentum>) {
        (self.height(), None)
    }
    /// Asks for the hashes of `count` momentums from height `from` up.
    fn request_hashes(&self, from: u64, count: usize) -> BoxFuture<'_, Result<(), ProtocolError>>;
    fn request_blocks(&self, hashes: Vec<Hash>) -> BoxFuture<'_, Result<(), ProtocolError>>;
}

/// How an import went (`ReorgOutcome` and its error).
#[derive(Debug, Default)]
pub struct ImportOutcome {
    /// The local chain gained momentums of the batch, even if a later one failed.
    pub imported: bool,
    pub failure: Option<ImportFailure>,
}

/// Why an import stopped.
#[derive(Debug)]
pub struct ImportFailure {
    pub err: ProtocolError,
    /// The momentum it stopped at.
    pub momentum: Hash,
    /// The peer that served what failed (`SideChainRejected.OriginPeer`), or `None` when the
    /// failure says nothing about a momentum.
    pub culprit: Option<Arc<str>>,
}

pub type HeightFn = Arc<dyn Fn() -> u64 + Send + Sync>;
pub type HasMomentumFn = Arc<dyn Fn(Hash) -> bool + Send + Sync>;
pub type ImportFn =
    Arc<dyn Fn(&BatchAttribution, &[Arc<DetailedMomentum>]) -> ImportOutcome + Send + Sync>;
pub type PeerDropFn = Arc<dyn Fn(&str) + Send + Sync>;
pub type PeerRejectFn = Arc<dyn Fn(&str, &ProtocolError) + Send + Sync>;

/// What a [`Downloader`] works with (`DownloaderConfig`).
pub struct DownloaderConfig {
    /// Height of the local head.
    pub height: HeightFn,
    /// Reports whether a momentum is on the local chain.
    pub has_momentum: HasMomentumFn,
    /// Imports a batch. Runs on a blocking thread, one batch at a time.
    pub import: ImportFn,
    /// Peers a session never uses.
    pub quarantine: Arc<PeerQuarantine>,
    /// Where the start of a long fork goes when it does not fit in memory, or `None` for the
    /// temporary files of the system. The directory must belong to this node alone.
    pub spill_dir: Option<PathBuf>,
    /// Peers needed before the node counts as connected.
    pub min_peers: usize,
    /// Disconnects a peer a failure belongs to.
    pub drop_peer: PeerDropFn,
    /// Quarantines and disconnects a peer that delivered a forged momentum.
    pub reject_peer: PeerRejectFn,
    /// Called when the node can't go on.
    pub fatal: FatalHandler,
    pub now: NowFn,
}

struct PeerRecord {
    peer: Arc<dyn SyncPeer>,
    /// Passed over until then.
    unproductive_until: Option<Instant>,
    /// Smoothed time from request to reply.
    rtt: Duration,
    /// Momentums asked for per request.
    batch_cap: usize,
    /// Requests it may have in flight.
    max_inflight: usize,
    last_delivered: Option<Instant>,
    /// The relayed momentum it last answered with an empty hash list, and how often it did.
    relay_missed: Option<(Hash, usize)>,
    /// It is not asked for a relayed momentum before then.
    relay_retry_at: Option<Instant>,
}

/// What a session with a peer can aim for (`syncTarget`).
struct SyncTarget {
    /// The height the peer is known to hold.
    held: u64,
    /// The height that completes the session: `held`, or that of `relayed`.
    goal: u64,
    /// The relayed momentum the session is for, if any.
    relayed: Option<Hash>,
}

impl PeerRecord {
    fn new(peer: Arc<dyn SyncPeer>) -> Self {
        Self {
            peer,
            unproductive_until: None,
            rtt: Duration::from_millis(150),
            batch_cap: MAX_BLOCK_FETCH,
            max_inflight: DEFAULT_PEER_MAX_INFLIGHT,
            last_delivered: None,
            relay_missed: None,
            relay_retry_at: None,
        }
    }

    /// What a session with this peer can aim for from the local `height`: nothing, unless the goal
    /// is higher (`syncTargetLocked`).
    ///
    /// The goal is the height the peer is known to hold. Once the node is there, a momentum the
    /// peer merely relayed becomes the goal if the fetcher did not import it: it may belong to
    /// another fork, have been refused or deferred, or be an altered copy of the momentum the peer
    /// holds. The peer may not hold any, see [`Self::relay_miss`].
    fn sync_target(&self, height: u64, now: Instant) -> SyncTarget {
        let (held, relayed) = self.peer.held_and_relayed();
        let relayed = relayed.filter(|r| {
            held <= height
                && r.unimported
                && held.checked_add(1) == Some(r.height)
                && self.relay_retry_at.is_none_or(|at| now >= at)
                && self
                    .relay_missed
                    .is_none_or(|(hash, misses)| hash != r.hash || misses < MAX_RELAY_MISSES)
        });
        SyncTarget {
            held,
            goal: relayed.map_or(held, |r| r.height),
            relayed: relayed.map(|r| r.hash),
        }
    }

    /// Notes that the peer took the time `took` to answer a request for the momentum it relayed
    /// with an empty hash list (`relayMissedLocked`).
    ///
    /// That is no misbehavior, and the peer stays available for everything it is known to hold.
    /// But it is not asked for a relayed momentum again for a while, longer after a slow answer so
    /// that those can't keep the one session busy, and after [`MAX_RELAY_MISSES`] not for this one.
    fn relay_miss(&mut self, hash: Hash, now: Instant, took: Duration) {
        let before = match self.relay_missed {
            Some((missed, misses)) if missed == hash => misses,
            _ => 0,
        };
        self.relay_missed = Some((hash, before + 1));
        self.relay_retry_at = Some(now + RELAY_PENDING_BACKOFF + 10 * took);
    }

    fn backed_off(&self, now: Instant) -> bool {
        self.unproductive_until.is_some_and(|until| now < until)
    }
}

/// A hash window asked for from the origin.
struct HeaderSlot {
    from: u64,
    count: usize,
    sent_at: Instant,
    expired: bool,
}

/// A `GetBlocksMsg` in flight.
struct BlockRequest {
    id: u64,
    hashes: Vec<Hash>,
    sent_at: Instant,
    /// Its missing hashes were offered to a second peer.
    hedged: bool,
    /// It asks for some that were offered so.
    second: bool,
}

/// What a session has queued, asked for and cached.
#[derive(Default)]
struct Window {
    /// Hash windows in the order they were asked for. A peer answers in that order.
    headers: VecDeque<HeaderSlot>,
    /// Queued hashes by height. Drives every fetch and import.
    order: BTreeMap<u64, Hash>,
    /// Exactly the hashes in `order`.
    queued: HashMap<Hash, u64>,
    /// The heights in `order` that can be asked for: not cached, and not on their way unless they
    /// are in `hedge`. Every change of these ends in [`Window::note`].
    wanted: BTreeSet<u64>,
    /// Hashes handed to the importer.
    importing: HashSet<Hash>,
    /// Batches handed to the importer.
    active_imports: usize,
    /// Which request is fetching a hash.
    pending: HashMap<Hash, u64>,
    requests: HashMap<Arc<str>, Vec<BlockRequest>, RandomState>,
    /// Hashes to ask a second peer for, with the slow peer to leave out.
    hedge: HashMap<Hash, Arc<str>>,
    /// Hashes a helper did not have.
    retry_on_origin: HashSet<Hash>,
    cache: BlockCache,
}

struct Session {
    origin: Arc<str>,
    target: u64,
    /// The height the origin is known to hold.
    origin_held: u64,
    /// Start of the next hash window.
    next_header: u64,
    last_progress: Instant,
    /// The look back below the local head counted as progress once.
    overlap_counted: bool,
    origin_rejected: bool,
    /// The origin does not hold the momentum it relayed: the session is over, the peer is kept.
    origin_not_ready: bool,
    origin_gone: bool,
    /// The origin delivered the first momentum of its own list.
    origin_verified: bool,
    /// An unverified origin that had nothing is not asked again before then.
    origin_retry_at: Option<Instant>,
    header_timeouts: usize,
    /// Hash windows it may have in flight.
    header_pipelines: usize,
    window: Window,
}

struct State {
    peers: HashMap<Arc<str>, PeerRecord, RandomState>,
    /// Peers in order of arrival, for taking turns.
    peer_order: Vec<Arc<str>>,
    turn: usize,
    /// Last import by a session, or the start of the wait for one.
    last_sync_progress: Instant,
    session: Option<Session>,
    /// Changes whenever the window of a session is reset.
    generation: u64,
    next_request: u64,
}

impl State {
    fn mark_unproductive(&mut self, id: &str, now: Instant) {
        self.back_off(id, now + UNPRODUCTIVE_PEER_BACKOFF);
    }

    /// Passes `id` over until then, or longer if that was decided before.
    fn back_off(&mut self, id: &str, until: Instant) {
        if let Some(rec) = self.peers.get_mut(id) {
            rec.unproductive_until = rec.unproductive_until.max(Some(until));
        }
    }

    fn reset_window(&mut self) {
        self.generation += 1;
        if let Some(session) = self.session.as_mut() {
            session.window = Window::default();
        }
    }
}

/// Runs sync sessions and answers for the sync state of the node.
pub struct Downloader {
    config: DownloaderConfig,
    state: Mutex<State>,
    /// Wakes the session, or the wait for the next one.
    wake: Notify,
    quit: CancellationToken,
}

impl Downloader {
    pub fn new(config: DownloaderConfig) -> Arc<Self> {
        let now = (config.now)();
        Arc::new(Self {
            config,
            state: Mutex::with_rank(
                State {
                    peers: HashMap::with_hasher(RandomState::new()),
                    peer_order: Vec::new(),
                    turn: 0,
                    last_sync_progress: now,
                    session: None,
                    generation: 0,
                    next_request: 0,
                },
                lock_rank::L5,
            ),
            wake: Notify::new(),
            quit: CancellationToken::new(),
        })
    }

    fn now(&self) -> Instant {
        (self.config.now)()
    }

    /// Deletes what a crashed process left in the spill directory (`Downloader.Start`).
    pub fn remove_stale_files(&self) {
        let Some(dir) = &self.config.spill_dir else {
            return;
        };
        if let Err(err) = stage::remove_stale_files(dir) {
            zwarn!(
                target: targets::PROTOCOL,
                dir = %dir.display(),
                reason = %err,
                "can't remove old files of the downloader"
            );
        }
    }

    /// Ends the running session and lets no other start.
    pub fn stop(&self) {
        self.quit.cancel();
    }

    /// Waits until something changed, `limit` at most.
    pub(crate) async fn woken(&self, limit: Duration) {
        tokio::select! {
            () = self.wake.notified() => {}
            () = tokio::time::sleep(limit) => {}
        }
    }

    /// Adds a peer, or replaces the record of a known one.
    pub fn register_peer(&self, peer: Arc<dyn SyncPeer>) {
        let now = self.now();
        let id: Arc<str> = Arc::from(peer.id());
        {
            let mut state = self.state.lock();
            let before = state.peers.len();
            if !state.peers.contains_key(&id) {
                state.peer_order.push(Arc::clone(&id));
            }
            state.peers.insert(id, PeerRecord::new(peer));
            // Reaching the minimum starts the time to catch up. Peers that arrive while it is
            // met never restart it.
            if before < self.config.min_peers && state.peers.len() >= self.config.min_peers {
                state.last_sync_progress = now;
            }
        }
        self.wake.notify_one();
    }

    /// Removes a peer. What was asked of it can be asked of others at once.
    pub fn unregister_peer(&self, id: &str) {
        {
            let mut state = self.state.lock();
            state.peers.remove(id);
            state.peer_order.retain(|p| &**p != id);
            if state.turn >= state.peer_order.len() {
                state.turn = 0;
            }
            if let Some(session) = state.session.as_mut() {
                session.window.reclaim_requests(id);
                if &*session.origin == id {
                    session.origin_gone = true;
                }
            }
        }
        self.wake.notify_one();
    }

    #[cfg(test)]
    pub(crate) fn has_peer(&self, id: &str) -> bool {
        self.state.lock().peers.contains_key(id)
    }

    /// Reports whether a session is running.
    pub fn synchronising(&self) -> bool {
        self.state.lock().session.is_some()
    }

    /// Reports whether a peer is being passed over.
    pub fn unproductive(&self, id: &str) -> bool {
        let now = self.now();
        let state = self.state.lock();
        state.peers.get(id).is_some_and(|rec| rec.backed_off(now))
    }

    /// Passes `id` over for [`UNPRODUCTIVE_PEER_BACKOFF`].
    pub fn mark_unproductive(&self, id: &str) {
        let now = self.now();
        self.state.lock().mark_unproductive(id, now);
    }

    /// Only heights a peer is known to hold count. A session for a relayed momentum counts once its
    /// origin delivered it, so that relayed momentums nobody holds can't keep a pillar from
    /// producing.
    fn sync_info_locked(&self, state: &State, current_height: u64) -> SyncInfo {
        // A peer passed over for a while still counts: a stall far behind must not look like
        // being in sync. A quarantined one does not.
        let mut target_height = state
            .peers
            .iter()
            .filter(|(id, _)| !self.config.quarantine.active(id))
            .map(|(_, rec)| rec.peer.height())
            .fold(current_height, u64::max);
        let session = state.session.as_ref();
        let session = session.filter(|s| s.target <= s.origin_held);
        if let Some(session) = session {
            target_height = target_height.max(session.target);
        }
        let sync_state = if state.peers.len() < self.config.min_peers {
            SyncState::NotEnoughPeers
        } else if session.is_some() || target_height > current_height {
            SyncState::Syncing
        } else {
            SyncState::SyncDone
        };
        SyncInfo {
            state: sync_state,
            current_height,
            target_height,
        }
    }

    pub fn sync_info(&self) -> SyncInfo {
        let height = (self.config.height)();
        self.sync_info_locked(&self.state.lock(), height)
    }

    /// Reports whether a pillar on this node may produce: when in sync, or when no session
    /// imported anything for [`PRODUCER_STALL_WINDOW`] and none is importing. Gossip never
    /// restarts that window, so a peer advertising a height nobody can serve does not keep a
    /// pillar from producing.
    pub fn ready_to_produce(&self) -> bool {
        let height = (self.config.height)();
        let now = self.now();
        let state = self.state.lock();
        match self.sync_info_locked(&state, height).state {
            SyncState::SyncDone => return true,
            SyncState::NotEnoughPeers => return false,
            SyncState::Unknown | SyncState::Syncing => {}
        }
        let importing = state
            .session
            .as_ref()
            .is_some_and(|s| s.window.active_imports > 0);
        !importing
            && now.saturating_duration_since(state.last_sync_progress) >= PRODUCER_STALL_WINDOW
    }

    /// Picks the peer to sync with: the highest goal above our height, equals taking turns. A peer
    /// known to hold that height goes before one that merely relayed a momentum of it.
    pub fn select_sync_peer(&self) -> Option<Arc<dyn SyncPeer>> {
        let height = (self.config.height)();
        let now = self.now();
        let mut state = self.state.lock();
        let n = state.peer_order.len();
        let mut best: Option<(usize, (u64, u64))> = None;
        for offset in 0..n {
            let index = (state.turn + offset) % n;
            let id = &state.peer_order[index];
            let Some(rec) = state.peers.get(id) else {
                continue;
            };
            if self.config.quarantine.active(id) || rec.backed_off(now) {
                continue;
            }
            let target = rec.sync_target(height, now);
            let theirs = (target.goal, target.held);
            if target.goal > height && best.is_none_or(|(_, b)| theirs > b) {
                best = Some((index, theirs));
            }
        }
        let (index, _) = best?;
        state.turn = (index + 1) % n;
        let id = &state.peer_order[index];
        Some(Arc::clone(&state.peers.get(id)?.peer))
    }
}
