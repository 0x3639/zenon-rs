//! Tip momentum admission and announcement fetching (go-zenon-v1 `internal/protocol/fetcher.go`).
//!
//! - A gossiped momentum is queued for import only when the node is in sync or
//!   the momentum is a direct child of the current head, one child per
//!   (peer, parent), [`MAX_RELAYED_PER_PEER`] per peer, [`QUEUE_CAP`] in total. The peer may
//!   have passed it on without looking at it, so a rejection is held against nobody.
//! - An announced hash is requested from one announcer at a time. When that
//!   announcer cannot be written to, does not answer in time or disconnects, the
//!   next of up to [`MAX_ANNOUNCERS_PER_HASH`] announcers is asked.
//! - Replies go through [`Fetcher::filter`] after the downloader took the
//!   momentums of its sync session.

use std::collections::hash_map::RandomState;
use std::collections::{HashMap, HashSet, VecDeque};
use std::fmt;
use std::future::{ready, Future};
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use tokio::sync::Notify;
use tokio::time::{interval_at, Instant, MissedTickBehavior};
use zenon_common::cancel::CancellationToken;
use zenon_common::logs::targets::FETCHER as LOG;
use zenon_common::sync::{lock_rank, Mutex};
use zenon_common::types::Hash;
use zenon_common::{zdebug, zinfo};
use zenon_nom::{DetailedMomentum, Momentum};

use crate::clock::{FatalHandler, LocalTaskTracker, NowFn};
use crate::downloader::{MAX_BLOCK_FETCH, MAX_HASH_FETCH};
use crate::error::ProtocolError;

#[cfg(test)]
mod notify_tests;
#[cfg(test)]
mod relay_tests;
#[cfg(test)]
mod retry_tests;
#[cfg(test)]
mod send_tests;
#[cfg(test)]
mod stop_tests;
#[cfg(test)]
mod test_util;
#[cfg(test)]
mod tests;

/// Momentums waiting for import, over all peers (`FetcherQueueCap`).
pub const QUEUE_CAP: usize = 1024;
/// Queued children of one parent per peer (`FetcherMaxChildrenPerPeer`).
const MAX_CHILDREN_PER_PEER: usize = 1;
/// Gossiped momentums queued per peer (`FetcherMaxRelayedPerPeer`): as many peers as a node has
/// cannot fill the queue with them.
const MAX_RELAYED_PER_PEER: usize = 16;
/// Hashes one peer may be the current or an alternate announcer of
/// (`FetcherMaxAnnouncesPerPeer`).
pub const MAX_ANNOUNCES_PER_PEER: usize = 256;
/// Bounds both halves of a request: the transport must accept it within this
/// time of the hashes being assigned to the peer, and the peer must answer
/// within it of the transport accepting (`FetcherAnnounceFetchTimeout`).
pub const FETCH_TIMEOUT: Duration = Duration::from_secs(5);
/// Distinct peers remembered per hash: the first announcer and up to four
/// alternates (`FetcherMaxAnnouncersPerHash`).
pub const MAX_ANNOUNCERS_PER_HASH: usize = 5;
/// Hashes per request. Equal to the number of blocks an honest peer returns, so
/// its count cap never cuts a request short (`FetcherMaxRequestBatch`).
pub const MAX_REQUEST_BATCH: usize = MAX_BLOCK_FETCH;
/// Follow-up requests to one announcer for one hash after partial replies
/// (`FetcherMaxPartialResends`).
const MAX_PARTIAL_RESENDS: usize = 8;
/// Tasks writing requests. A peer is written to by one of them at a time, so a
/// slow peer holds up at most one (`FetcherMaxConcurrentSends`).
const MAX_CONCURRENT_SENDS: usize = 4;
/// Momentums imported between two checks for expired requests
/// (`fetcherImportBatch`).
const IMPORT_BATCH: usize = 16;
/// How often expired requests are looked for.
const EXPIRY_INTERVAL: Duration = Duration::from_secs(1);

type PeerId = Arc<str>;

pub type RequestFuture = Pin<Box<dyn Future<Output = Result<(), ProtocolError>> + Send + 'static>>;
pub type RequestBlocksFn = Arc<dyn Fn(&str, Vec<Hash>) -> RequestFuture + Send + Sync>;
pub type ImportFn =
    Arc<dyn Fn(&Arc<DetailedMomentum>, bool) -> Result<(), ProtocolError> + Send + Sync>;
pub type ImportFailedFn = Arc<dyn Fn(&str, &ProtocolError) + Send + Sync>;
pub type RelayFailedFn = Arc<dyn Fn(&str, &Momentum, &ProtocolError) + Send + Sync>;

/// What the fetcher needs from the rest of the node (`FetcherConfig`).
pub struct FetcherConfig {
    /// Whether the node is in sync.
    pub is_synced: Arc<dyn Fn() -> bool + Send + Sync>,
    /// The canonical frontier's hash and height.
    pub current_head: Arc<dyn Fn() -> (Hash, u64) + Send + Sync>,
    /// Whether a hash is canonical.
    pub has_momentum: Arc<dyn Fn(Hash) -> bool + Send + Sync>,
    /// Asks a peer for at most [`MAX_REQUEST_BATCH`] momentums.
    pub request_blocks: RequestBlocksFn,
    /// Imports one momentum, and is told whether a peer was asked for it. If not, a
    /// peer merely passed it on, and nobody answers for it.
    pub import_block: ImportFn,
    /// Told of every failed import of a requested momentum with the peer that
    /// delivered it. It decides whether the failure is that peer's fault.
    pub import_failed: ImportFailedFn,
    /// Told of every failed import of any other momentum with the peer that passed
    /// it on, which is not at fault (`OnRelayFailed`).
    pub relay_failed: RelayFailedFn,
    /// Called after a clean import, with no lock held.
    pub on_imported: Arc<dyn Fn(Arc<DetailedMomentum>) + Send + Sync>,
    pub fatal: FatalHandler,
    pub now: NowFn,
}

/// Why a momentum was not queued.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refusal {
    /// It is canonical already.
    Canonical,
    /// The node is syncing and the momentum is not a child of its head.
    NotSynced,
    AlreadyQueued,
    QueueFull,
    /// The peer has a child of the same parent queued.
    ChildCap,
    /// The peer has [`MAX_RELAYED_PER_PEER`] momentums queued it was not asked for.
    RelayCap,
}

struct Fetched {
    origin: PeerId,
    detailed: Arc<DetailedMomentum>,
    /// It answers a request to `origin`. Otherwise `origin` only passed it on.
    requested: bool,
}

/// An entry of `State::queued_by_hash`.
struct Queued {
    height: u64,
    /// See [`Fetched::requested`].
    requested: bool,
}

/// Where the request for a tracked hash stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FetchState {
    /// Waits for a sender.
    Queued,
    /// A sender is writing it.
    Sending,
    /// The transport accepted it; the reply is due.
    InFlight,
}

/// One request the transport accepted, hashes in request order. It lets a reply
/// that answers part of it be told apart from one that answers none of it.
struct Request {
    peer: PeerId,
    hashes: Vec<Hash>,
}

/// One announced hash while it is fetched (`announceEntry`).
///
/// `peers` lists the distinct announcers in announcement order. `peers[..next]`
/// have been asked, `peers[next - 1]` is the current announcer, and
/// `peers[next..]` are alternates waiting their turn. The current announcer and
/// the alternates each hold one unit of their [`MAX_ANNOUNCES_PER_PEER`]
/// allowance. Replaced peers hold none and stay listed only so they cannot
/// rejoin.
///
/// `id` never repeats and `attempt` grows with every scheduled request. A sender
/// carries both, so the outcome of a write that was overtaken by a delivery, an
/// expiry or a newer request for the same hash is recognised as stale.
struct Entry {
    id: u64,
    attempt: u32,
    peers: Vec<PeerId>,
    next: usize,
    state: FetchState,
    /// When the request was scheduled, or accepted once it is in flight.
    since: Instant,
    resends: usize,
    /// The in-flight request carrying the hash, and its position in it.
    request: Option<(Arc<Request>, usize)>,
}

impl Entry {
    fn current(&self) -> &PeerId {
        &self.peers[self.next - 1]
    }

    fn has_alternate(&self) -> bool {
        self.next < self.peers.len()
    }

    fn lists(&self, peer: &str) -> bool {
        self.peers.iter().any(|p| &**p == peer)
    }

    /// Whether the hash was requested from `peer`. An alternate still waiting
    /// its turn was not asked.
    fn asked(&self, peer: &str) -> bool {
        self.peers[..self.next].iter().any(|p| &**p == peer)
    }

    fn remove_alternate(&mut self, peer: &str) -> bool {
        match self.peers[self.next..].iter().position(|p| &**p == peer) {
            Some(i) => {
                self.peers.remove(self.next + i);
                true
            }
            None => false,
        }
    }

    fn expired(&self, now: Instant) -> bool {
        now.saturating_duration_since(self.since) >= FETCH_TIMEOUT
    }
}

/// A hash waiting to be requested, with the generation it was scheduled for.
#[derive(Clone, Copy)]
struct SendItem {
    hash: Hash,
    id: u64,
    attempt: u32,
}

impl SendItem {
    fn matches(&self, entry: Option<&Entry>) -> bool {
        entry.is_some_and(|e| e.id == self.id && e.attempt == self.attempt)
    }
}

/// One peer's requests waiting to be written. Stale items are skipped when taken
/// and compacted away before the queue can pass twice the peer's allowance.
#[derive(Default)]
struct PeerSends {
    items: VecDeque<SendItem>,
    /// A sender is writing to the peer.
    claimed: bool,
    /// The peer waits in `State::send_order`.
    listed: bool,
}

struct State {
    queued: VecDeque<Fetched>,
    /// Every queued momentum and the one being imported.
    queued_by_hash: HashMap<Hash, Queued, RandomState>,
    children: HashMap<(PeerId, Hash), usize, RandomState>,
    /// Per peer, the queued momentums it was not asked for.
    relayed: HashMap<PeerId, usize, RandomState>,
    announces: HashMap<Hash, Entry, RandomState>,
    /// Per peer, the tracked hashes it is the current or an alternate announcer of.
    announces_by_peer: HashMap<PeerId, usize, RandomState>,
    next_entry_id: u64,
    /// At or before the `since` of every tracked entry; an early value costs at
    /// most one extra sweep.
    oldest_since: Option<Instant>,
    sends: HashMap<PeerId, PeerSends, RandomState>,
    /// Peers with waiting requests that no sender claimed, oldest first.
    send_order: VecDeque<PeerId>,
    started: bool,
    stopped: bool,
}

struct Inner {
    cfg: FetcherConfig,
    state: Mutex<State>,
    import_wake: Notify,
    send_wake: Notify,
    quit: CancellationToken,
    tracker: LocalTaskTracker,
}

/// Admits gossiped momentums and fetches announced ones. See the module docs.
pub struct Fetcher {
    inner: Arc<Inner>,
}

struct Short(Hash);

impl fmt::Display for Short {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for b in &self.0 .0[..4] {
            write!(f, "{b:02x}")?;
        }
        Ok(())
    }
}

impl Fetcher {
    pub fn new(cfg: FetcherConfig) -> Self {
        Self {
            inner: Arc::new(Inner {
                cfg,
                state: Mutex::with_rank(State::new(), lock_rank::L5),
                import_wake: Notify::new(),
                send_wake: Notify::new(),
                quit: CancellationToken::new(),
                tracker: LocalTaskTracker::new(),
            }),
        }
    }

    /// Starts the import loop and the request senders. Requests scheduled before
    /// are written then.
    pub fn start(&self) {
        let inner = &self.inner;
        {
            let mut s = inner.state.lock();
            if s.stopped || s.started {
                return;
            }
            s.started = true;
        }
        inner.tracker.spawn(Arc::clone(inner).import_loop());
        for _ in 0..MAX_CONCURRENT_SENDS {
            inner.tracker.spawn(Arc::clone(inner).sender());
        }
    }

    /// Stops the fetcher for good and waits for an import in progress. Nothing is
    /// recorded or requested any more once this was called.
    pub async fn stop(&self) {
        self.inner.state.lock().stopped = true;
        self.inner.quit.cancel();
        self.inner.tracker.close();
        self.inner.tracker.wait().await;
    }

    /// Queues a gossiped momentum if the node is in sync or it is a direct child
    /// of the head.
    pub fn enqueue(&self, origin: &str, detailed: Arc<DetailedMomentum>) -> Result<(), Refusal> {
        self.inner.enqueue(origin, detailed, false)
    }

    /// [`Fetcher::enqueue`] for a momentum [`Fetcher::filter`] returned as
    /// requested. While the node syncs it is also admitted as the child of a
    /// queued momentum, so a reply carrying several consecutive ones is imported
    /// whole when they are fed in the order `filter` returns them.
    pub fn enqueue_requested(
        &self,
        origin: &str,
        detailed: Arc<DetailedMomentum>,
    ) -> Result<(), Refusal> {
        self.inner.enqueue(origin, detailed, true)
    }

    /// Handles an announcement of `hashes` by `peer` and returns how many were
    /// newly scheduled for request from it.
    ///
    /// A hash already being fetched from another peer is not requested again;
    /// `peer` becomes an alternate for it. Work is bounded: only the first
    /// [`MAX_HASH_FETCH`] hashes are looked at. Store lookups are the expensive
    /// step, so they run last, at most one per free unit of the peer's allowance
    /// and round, and never under the lock. Rounds go on while hashes are left and
    /// the peer has allowance.
    ///
    /// Blocks on store reads: call it off the reactor.
    pub fn notify(&self, peer: &str, hashes: &[Hash]) -> usize {
        self.inner.notify(peer, hashes)
    }

    /// Splits a reply from `origin`. Momentums answering a request the fetcher
    /// made to `origin` come back first, one per hash and lowest height first, to
    /// be handed to [`Fetcher::enqueue_requested`]. The others come back second:
    /// nobody asked `origin` for them, so they must not be imported.
    ///
    /// `claimed` are the hashes of the reply the downloader's session keeps. They
    /// are in neither part and stop being tracked. The downloader must see a reply
    /// first: a peer announcing hashes a syncing node is about to download could
    /// otherwise divert the sync peer's replies from the session.
    ///
    /// Hashes behind the last one a partial reply answered are requested from
    /// `origin` again, at most [`MAX_PARTIAL_RESENDS`] times each. Hashes skipped
    /// before that point stay in flight until they time out.
    pub fn filter(
        &self,
        origin: &str,
        blocks: Vec<Arc<DetailedMomentum>>,
        claimed: &HashSet<Hash>,
    ) -> (Vec<Arc<DetailedMomentum>>, Vec<Arc<DetailedMomentum>>) {
        self.inner.filter(origin, blocks, claimed)
    }

    /// Releases everything `peer` holds. Hashes requested from it go to their
    /// next announcer at once. Call it when the peer disconnects.
    pub fn unregister_peer(&self, peer: &str) {
        self.inner.unregister_peer(peer);
    }
}

impl Drop for Fetcher {
    fn drop(&mut self) {
        self.inner.quit.cancel();
    }
}

/// Takes the imported momentum out of `State::queued_by_hash` however its import
/// ends, unless a requested copy of it is still queued.
struct ImportGuard<'a> {
    inner: &'a Inner,
    hash: Hash,
    requested: bool,
}

impl Drop for ImportGuard<'_> {
    fn drop(&mut self) {
        let queued = &mut self.inner.state.lock().queued_by_hash;
        let same = |q: &Queued| q.requested == self.requested;
        if queued.get(&self.hash).is_some_and(same) {
            queued.remove(&self.hash);
        }
    }
}

impl Inner {
    fn enqueue(
        &self,
        origin: &str,
        detailed: Arc<DetailedMomentum>,
        requested: bool,
    ) -> Result<(), Refusal> {
        let m = &detailed.momentum;
        let (hash, height, parent) = (m.hash, m.height, m.previous_hash);
        if (self.cfg.has_momentum)(hash) {
            self.state.lock().forget(&hash);
            return Err(Refusal::Canonical);
        }

        // The queued parent is looked for before the head is read: a parent that
        // leaves the queue has been imported by the time the head is read.
        let queued_child = requested
            && self
                .state
                .lock()
                .queued_by_hash
                .get(&parent)
                .is_some_and(|q| q.height.checked_add(1) == Some(height));
        if !queued_child && !(self.cfg.is_synced)() {
            let (head, head_height) = (self.cfg.current_head)();
            if parent != head || head_height.checked_add(1) != Some(height) {
                return Err(Refusal::NotSynced);
            }
        }

        {
            let mut guard = self.state.lock();
            let s = &mut *guard;
            // A requested momentum is queued behind a gossiped one of the same hash, which may
            // be an altered copy of it.
            let twice = |q: &Queued| q.requested || !requested;
            if s.queued_by_hash.get(&hash).is_some_and(twice) {
                return Err(Refusal::AlreadyQueued);
            }
            if s.queued.len() >= QUEUE_CAP {
                return Err(Refusal::QueueFull);
            }
            let origin: PeerId = origin.into();
            let key = (Arc::clone(&origin), parent);
            if s.children.get(&key).copied().unwrap_or(0) >= MAX_CHILDREN_PER_PEER {
                return Err(Refusal::ChildCap);
            }
            if !requested {
                let relayed = s.relayed.entry(Arc::clone(&origin)).or_insert(0);
                if *relayed >= MAX_RELAYED_PER_PEER {
                    return Err(Refusal::RelayCap);
                }
                *relayed += 1;
            }
            *s.children.entry(key).or_insert(0) += 1;
            s.queued_by_hash.insert(hash, Queued { height, requested });
            s.queued.push_back(Fetched {
                origin,
                detailed,
                requested,
            });
            if requested {
                // The fetch of an announced momentum goes on beside a gossiped copy, until one
                // is imported.
                s.forget(&hash);
            }
        }
        self.import_wake.notify_one();
        Ok(())
    }

    fn notify(&self, peer: &str, hashes: &[Hash]) -> usize {
        let hashes = &hashes[..hashes.len().min(MAX_HASH_FETCH)];
        let peer: PeerId = peer.into();
        // Entries this call created, and entries it added `peer` to.
        let mut created: Vec<SendItem> = Vec::new();
        let mut joined: Vec<SendItem> = Vec::new();
        let mut seen: HashSet<Hash, RandomState> = HashSet::default();
        let mut next = 0;
        while next < hashes.len() {
            // Cheap filtering first, up to one candidate per free unit.
            let mut candidates = Vec::new();
            {
                let now = (self.cfg.now)();
                let mut s = self.state.lock();
                if s.stopped {
                    s.undo_notify(&peer, &created, &joined, now);
                    return 0;
                }
                s.release_expired(&peer, now);
                let room = MAX_ANNOUNCES_PER_PEER - s.announced_by(&peer);
                while candidates.len() < room && next < hashes.len() {
                    let hash = hashes[next];
                    next += 1;
                    if hash != Hash::ZERO && s.announceable(&peer, &hash, now) && seen.insert(hash)
                    {
                        candidates.push(hash);
                    }
                }
            }
            if candidates.is_empty() {
                break;
            }

            // The store is read without the lock.
            let candidates: Vec<(Hash, bool)> = candidates
                .into_iter()
                .map(|hash| (hash, (self.cfg.has_momentum)(hash)))
                .collect();

            // Record, against whatever changed meanwhile.
            let now = (self.cfg.now)();
            let mut s = self.state.lock();
            if s.stopped {
                s.undo_notify(&peer, &created, &joined, now);
                return 0;
            }
            for (hash, canonical) in candidates {
                if canonical {
                    s.forget(&hash);
                    continue;
                }
                if !s.announceable(&peer, &hash, now) {
                    continue;
                }
                if s.announced_by(&peer) >= MAX_ANNOUNCES_PER_PEER {
                    s.release_expired(&peer, now);
                    if s.announced_by(&peer) >= MAX_ANNOUNCES_PER_PEER {
                        break;
                    }
                    // The sweep may have moved the hash on to `peer`.
                    if !s.announceable(&peer, &hash, now) {
                        continue;
                    }
                }
                *s.announces_by_peer.entry(Arc::clone(&peer)).or_insert(0) += 1;
                if let Some(entry) = s.announces.get_mut(&hash) {
                    entry.peers.push(Arc::clone(&peer));
                    joined.push(SendItem {
                        hash,
                        id: entry.id,
                        attempt: entry.attempt,
                    });
                } else {
                    created.push(s.track(hash, Arc::clone(&peer), now));
                }
            }
        }

        self.kick_sends();
        let s = self.state.lock();
        created
            .iter()
            .filter(|item| {
                s.announces
                    .get(&item.hash)
                    .is_some_and(|e| e.id == item.id && *e.current() == peer)
            })
            .count()
    }

    fn filter(
        &self,
        origin: &str,
        blocks: Vec<Arc<DetailedMomentum>>,
        claimed: &HashSet<Hash>,
    ) -> (Vec<Arc<DetailedMomentum>>, Vec<Arc<DetailedMomentum>>) {
        let now = (self.cfg.now)();
        let mut requested = Vec::new();
        let mut rest = Vec::new();
        {
            let mut s = self.state.lock();
            let mut got: HashSet<Hash, RandomState> = HashSet::default();
            // The requests this reply answers, each with the last position answered.
            let mut answered: Vec<(Arc<Request>, usize)> = Vec::new();
            for detailed in blocks {
                let hash = detailed.momentum.hash;
                let taken = claimed.contains(&hash);
                let entry = match s.announces.get(&hash) {
                    Some(entry) if taken || entry.asked(origin) => entry,
                    _ => {
                        if !taken {
                            rest.push(detailed);
                        }
                        continue;
                    }
                };
                if !got.insert(hash) {
                    continue;
                }
                if let Some((request, i)) = &entry.request {
                    if &*request.peer == origin {
                        match answered.iter_mut().find(|(r, _)| Arc::ptr_eq(r, request)) {
                            Some((_, last)) => *last = (*last).max(*i),
                            None => answered.push((Arc::clone(request), *i)),
                        }
                    }
                }
                if taken {
                    s.forget(&hash);
                } else {
                    requested.push(detailed);
                }
            }
            for (request, last) in answered {
                for hash in &request.hashes[last + 1..] {
                    if got.contains(hash) {
                        continue;
                    }
                    let Some(entry) = s.announces.get_mut(hash) else {
                        continue;
                    };
                    if !matches!(&entry.request, Some((r, _)) if Arc::ptr_eq(r, &request)) {
                        continue;
                    }
                    if entry.resends < MAX_PARTIAL_RESENDS {
                        entry.resends += 1;
                        s.schedule(hash, now);
                    } else {
                        s.advance(hash, now);
                    }
                }
            }
        }
        self.kick_sends();
        requested.sort_by_key(|d| d.momentum.height);
        (requested, rest)
    }

    fn unregister_peer(&self, peer: &str) {
        let now = (self.cfg.now)();
        {
            let mut s = self.state.lock();
            if s.announced_by(peer) > 0 {
                let mut asked = Vec::new();
                for (hash, entry) in &mut s.announces {
                    if &**entry.current() == peer {
                        asked.push((entry.id, *hash));
                    } else {
                        entry.remove_alternate(peer);
                    }
                }
                asked.sort_unstable_by_key(|(id, _)| *id);
                for (_, hash) in asked {
                    s.advance(&hash, now);
                }
            }
            s.announces_by_peer.remove(peer);
            if let Some((id, _)) = s.sends.get_key_value(peer) {
                let id = Arc::clone(id);
                if let Some(sends) = s.sends.get_mut(&id) {
                    sends.items.clear();
                }
                s.relist(&id);
            }
        }
        self.kick_sends();
    }

    /// Gives up on requests that were not accepted or answered in time. Each hash
    /// goes to its next announcer, and is forgotten when there is none or it
    /// became canonical by other means.
    fn prune_expired(&self) {
        let now = (self.cfg.now)();
        let mut retry = Vec::new();
        {
            let mut s = self.state.lock();
            let mut spent = Vec::new();
            let mut oldest = None;
            for (hash, entry) in &s.announces {
                let expired = entry.expired(now);
                if expired && !entry.has_alternate() {
                    spent.push(*hash);
                    continue;
                }
                oldest = earliest(oldest, entry.since);
                if expired {
                    retry.push(SendItem {
                        hash: *hash,
                        id: entry.id,
                        attempt: entry.attempt,
                    });
                }
            }
            s.oldest_since = oldest;
            for hash in spent {
                s.forget(&hash);
            }
        }
        if retry.is_empty() {
            return;
        }
        retry.sort_unstable_by_key(|item| item.id);
        let retry: Vec<(SendItem, bool)> = retry
            .into_iter()
            .map(|item| (item, (self.cfg.has_momentum)(item.hash)))
            .collect();
        {
            let mut s = self.state.lock();
            for (item, canonical) in retry {
                if !item.matches(s.announces.get(&item.hash)) {
                    // Delivered, failed over or requested again meanwhile.
                    continue;
                }
                if canonical {
                    s.forget(&item.hash);
                } else {
                    s.advance(&item.hash, now);
                }
            }
        }
        self.kick_sends();
    }

    /// Wakes a sender if a request waits for one.
    fn kick_sends(&self) {
        let pending = {
            let s = self.state.lock();
            !s.stopped && !s.send_order.is_empty()
        };
        if pending {
            self.send_wake.notify_one();
        }
    }

    /// Writes waiting requests until none is left that this task may take.
    async fn drain_sends(&self) {
        loop {
            let (batch, more) = {
                let mut s = self.state.lock();
                (s.take_send(), !s.send_order.is_empty())
            };
            let Some((peer, batch)) = batch else {
                return;
            };
            if more {
                // Another sender can write to the next peer meanwhile.
                self.send_wake.notify_one();
            }
            let hashes: Vec<Hash> = batch.iter().map(|item| item.hash).collect();
            zdebug!(target: LOG, peer = %peer, count = hashes.len(), first_hash = %Short(hashes[0]), "fetching");
            let result = tokio::select! {
                biased;
                () = self.quit.cancelled() => return,
                result = (self.cfg.request_blocks)(&peer, hashes.clone()) => result,
            };
            let now = (self.cfg.now)();
            self.state
                .lock()
                .finish_send(&peer, &batch, hashes, result.is_ok(), now);
        }
    }

    async fn sender(self: Arc<Self>) {
        loop {
            self.drain_sends().await;
            tokio::select! {
                biased;
                () = self.quit.cancelled() => return,
                () = self.send_wake.notified() => {}
            }
        }
    }

    /// Imports queued momentums and expires requests. At most [`IMPORT_BATCH`]
    /// imports run between two expiry checks, so a long import queue delays a
    /// failover by one batch at most.
    async fn import_loop(self: Arc<Self>) {
        let mut ticker = interval_at(Instant::now() + EXPIRY_INTERVAL, EXPIRY_INTERVAL);
        ticker.set_missed_tick_behavior(MissedTickBehavior::Delay);
        loop {
            for _ in 0..IMPORT_BATCH {
                if self.quit.is_cancelled() {
                    return;
                }
                let Some(item) = self.state.lock().pop_next() else {
                    break;
                };
                let inner = Arc::clone(&self);
                self.run_blocking("import", move || inner.import_one(item))
                    .await;
            }
            let idle = self.state.lock().queued.is_empty();
            tokio::select! {
                biased;
                () = self.quit.cancelled() => return,
                _ = ticker.tick() => {
                    let inner = Arc::clone(&self);
                    self.run_blocking("expiry", move || inner.prune_expired()).await;
                }
                () = self.import_wake.notified(), if idle => {}
                () = ready(()), if !idle => {}
            }
        }
    }

    async fn run_blocking(&self, what: &str, f: impl FnOnce() + Send + 'static) {
        if let Err(err) = tokio::task::spawn_blocking(f).await {
            if err.is_panic() {
                (self.cfg.fatal)(
                    &format!("fetcher {what} task panicked"),
                    &ProtocolError::msg(format!("fetcher {what} panicked: {err}")),
                );
            }
        }
    }

    /// Imports one momentum. A failure is reported as the fault of a peer only if that peer was
    /// asked for the momentum: go-zenon up to v0.0.10 forwards one before validating it, so
    /// whoever passed it on is usually honest, and never provably who made it.
    fn import_one(&self, item: Fetched) {
        let Fetched {
            origin,
            detailed,
            requested,
        } = item;
        let (hash, height) = (detailed.momentum.hash, detailed.momentum.height);
        let _guard = ImportGuard {
            inner: self,
            hash,
            requested,
        };
        if requested && (self.cfg.has_momentum)(hash) {
            // Imported while it was queued, usually from the gossiped copy before it.
            return;
        }
        zdebug!(target: LOG, peer = %origin, momentum = height, hash = %Short(hash), "Peer importing momentum");
        if let Err(err) = (self.cfg.import_block)(&detailed, requested) {
            if requested {
                zinfo!(target: LOG, peer = %origin, momentum = height, hash = %Short(hash), reason = %err, "momentum import failed");
                (self.cfg.import_failed)(&origin, &err);
            } else {
                zdebug!(target: LOG, peer = %origin, momentum = height, hash = %Short(hash), reason = %err, "relayed momentum not imported");
                (self.cfg.relay_failed)(&origin, &detailed.momentum, &err);
            }
            return;
        }
        self.state.lock().forget(&hash);
        (self.cfg.on_imported)(detailed);
    }
}

/// Takes one off the count at `key`, and the entry with the last one.
fn count_down<K: Eq + std::hash::Hash>(counts: &mut HashMap<K, usize, RandomState>, key: &K) {
    if let Some(n) = counts.get_mut(key) {
        *n -= 1;
        if *n == 0 {
            counts.remove(key);
        }
    }
}

fn earliest(a: Option<Instant>, b: Instant) -> Option<Instant> {
    Some(a.map_or(b, |a| a.min(b)))
}

impl State {
    fn new() -> Self {
        Self {
            queued: VecDeque::new(),
            queued_by_hash: HashMap::default(),
            children: HashMap::default(),
            relayed: HashMap::default(),
            announces: HashMap::default(),
            announces_by_peer: HashMap::default(),
            next_entry_id: 0,
            oldest_since: None,
            sends: HashMap::default(),
            send_order: VecDeque::new(),
            started: false,
            stopped: false,
        }
    }

    fn announced_by(&self, peer: &str) -> usize {
        self.announces_by_peer.get(peer).copied().unwrap_or(0)
    }

    /// Takes the oldest queued momentum. It stays in `queued_by_hash` until its
    /// import ends, so it is neither queued twice nor lost as a parent.
    fn pop_next(&mut self) -> Option<Fetched> {
        let item = self.queued.pop_front()?;
        let origin = Arc::clone(&item.origin);
        if !item.requested {
            count_down(&mut self.relayed, &origin);
        }
        let key = (origin, item.detailed.momentum.previous_hash);
        count_down(&mut self.children, &key);
        Some(item)
    }

    /// Starts tracking `hash` with `peer`, whose allowance unit is taken already,
    /// as its only announcer.
    fn track(&mut self, hash: Hash, peer: PeerId, now: Instant) -> SendItem {
        self.next_entry_id += 1;
        let id = self.next_entry_id;
        self.announces.insert(
            hash,
            Entry {
                id,
                attempt: 0,
                peers: vec![peer],
                next: 1,
                state: FetchState::Queued,
                since: now,
                resends: 0,
                request: None,
            },
        );
        self.oldest_since = earliest(self.oldest_since, now);
        self.schedule(&hash, now);
        SendItem {
            hash,
            id,
            attempt: 1,
        }
    }

    /// Whether `peer` announcing `hash` may record anything. A request past its
    /// timeout that was not swept yet is handed on or forgotten first, so it
    /// neither keeps the hash from a later announcer nor holds a stale place.
    fn announceable(&mut self, peer: &str, hash: &Hash, now: Instant) -> bool {
        if self.queued_by_hash.get(hash).is_some_and(|q| q.requested) {
            return false;
        }
        let Some(entry) = self.announces.get(hash) else {
            return true;
        };
        if entry.expired(now) && !self.advance(hash, now) {
            return true;
        }
        let entry = &self.announces[hash];
        !entry.lists(peer) && entry.peers.len() < MAX_ANNOUNCERS_PER_HASH
    }

    /// Sweeps expired requests when `peer` is at its allowance, so it is judged
    /// on live entries only. The sweep runs only when something may have expired:
    /// refused announcements must not make every call walk the table.
    fn release_expired(&mut self, peer: &str, now: Instant) {
        let due = self
            .oldest_since
            .is_some_and(|at| now.saturating_duration_since(at) >= FETCH_TIMEOUT);
        if self.announced_by(peer) < MAX_ANNOUNCES_PER_PEER || !due {
            return;
        }
        let mut expired = Vec::new();
        let mut oldest = None;
        for (hash, entry) in &self.announces {
            if entry.expired(now) {
                expired.push((entry.id, *hash));
            } else {
                oldest = earliest(oldest, entry.since);
            }
        }
        expired.sort_unstable_by_key(|(id, _)| *id);
        for (_, hash) in expired {
            if self.advance(&hash, now) {
                oldest = earliest(oldest, now);
            }
        }
        self.oldest_since = oldest;
    }

    /// Takes back what a `notify` that [`Fetcher::stop`] overtook recorded. Entries
    /// that moved on since are left alone.
    fn undo_notify(
        &mut self,
        peer: &PeerId,
        created: &[SendItem],
        joined: &[SendItem],
        now: Instant,
    ) {
        for item in joined {
            let Some(entry) = self.announces.get_mut(&item.hash) else {
                continue;
            };
            if entry.id != item.id {
                continue;
            }
            if entry.remove_alternate(peer) {
                self.release(peer);
            } else if entry.current() == peer {
                self.advance(&item.hash, now);
            }
        }
        for item in created {
            if item.matches(self.announces.get(&item.hash)) {
                self.advance(&item.hash, now);
            }
        }
    }

    /// Returns one unit of `peer`'s allowance.
    fn release(&mut self, peer: &str) {
        if let Some(n) = self.announces_by_peer.get_mut(peer) {
            *n -= 1;
            if *n == 0 {
                self.announces_by_peer.remove(peer);
            }
        }
    }

    /// Stops tracking `hash`. Requests still queued for it become stale.
    fn forget(&mut self, hash: &Hash) {
        if let Some(entry) = self.announces.remove(hash) {
            for peer in &entry.peers[entry.next - 1..] {
                self.release(peer);
            }
        }
    }

    /// Gives up on the current announcer of `hash` and schedules a request to the
    /// next one. Forgets the hash and returns false when none is left.
    fn advance(&mut self, hash: &Hash, now: Instant) -> bool {
        let Some(entry) = self.announces.get_mut(hash) else {
            return false;
        };
        if !entry.has_alternate() {
            self.forget(hash);
            return false;
        }
        let replaced = Arc::clone(entry.current());
        entry.next += 1;
        entry.resends = 0;
        self.release(&replaced);
        self.schedule(hash, now);
        true
    }

    /// Queues a new request for `hash` to its current announcer. Any earlier one
    /// becomes stale.
    fn schedule(&mut self, hash: &Hash, now: Instant) {
        let Some(entry) = self.announces.get_mut(hash) else {
            return;
        };
        entry.attempt += 1;
        entry.state = FetchState::Queued;
        entry.since = now;
        entry.request = None;
        let item = SendItem {
            hash: *hash,
            id: entry.id,
            attempt: entry.attempt,
        };
        let peer = Arc::clone(entry.current());
        let sends = self.sends.entry(Arc::clone(&peer)).or_default();
        if sends.items.len() >= 2 * MAX_ANNOUNCES_PER_PEER {
            let announces = &self.announces;
            sends.items.retain(|item| {
                let entry = announces.get(&item.hash);
                item.matches(entry) && entry.is_some_and(|e| e.state == FetchState::Queued)
            });
        }
        sends.items.push_back(item);
        self.relist(&peer);
    }

    /// Lists `peer` for a sender when it has waiting requests and none, and drops
    /// its queue once it is empty and unused.
    fn relist(&mut self, peer: &PeerId) {
        let Some(sends) = self.sends.get_mut(peer) else {
            return;
        };
        if sends.claimed || sends.listed {
            return;
        }
        if sends.items.is_empty() {
            self.sends.remove(peer);
        } else if !self.stopped {
            sends.listed = true;
            self.send_order.push_back(Arc::clone(peer));
        }
    }

    /// Claims the oldest listed peer and up to [`MAX_REQUEST_BATCH`] of its
    /// waiting hashes that are still current.
    fn take_send(&mut self) -> Option<(PeerId, Vec<SendItem>)> {
        while !self.stopped {
            let peer = self.send_order.pop_front()?;
            let Some(sends) = self.sends.get_mut(&peer) else {
                continue;
            };
            sends.listed = false;
            let mut batch = Vec::new();
            while batch.len() < MAX_REQUEST_BATCH {
                let Some(item) = sends.items.pop_front() else {
                    break;
                };
                if let Some(entry) = self.announces.get_mut(&item.hash) {
                    if item.matches(Some(&*entry)) && entry.state == FetchState::Queued {
                        entry.state = FetchState::Sending;
                        batch.push(item);
                    }
                }
            }
            if batch.is_empty() {
                self.relist(&peer);
                continue;
            }
            sends.claimed = true;
            return Some((peer, batch));
        }
        None
    }

    /// Applies the outcome of writing `batch` to `peer`. Items whose entry moved
    /// on meanwhile are left alone, so a late error cannot cancel a newer request.
    /// The peer's time to answer starts now; after an error each hash goes to its
    /// next announcer.
    fn finish_send(
        &mut self,
        peer: &PeerId,
        batch: &[SendItem],
        hashes: Vec<Hash>,
        sent: bool,
        now: Instant,
    ) {
        let request = Arc::new(Request {
            peer: Arc::clone(peer),
            hashes,
        });
        for (i, item) in batch.iter().enumerate() {
            let Some(entry) = self.announces.get_mut(&item.hash) else {
                continue;
            };
            if !item.matches(Some(&*entry)) || entry.state != FetchState::Sending {
                continue;
            }
            if sent {
                entry.state = FetchState::InFlight;
                entry.since = now;
                entry.request = Some((Arc::clone(&request), i));
            } else {
                self.advance(&item.hash, now);
            }
        }
        if let Some(sends) = self.sends.get_mut(peer) {
            sends.claimed = false;
        }
        self.relist(peer);
    }
}
