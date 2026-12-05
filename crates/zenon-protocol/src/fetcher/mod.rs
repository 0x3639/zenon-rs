//! Block announcement based synchronisation (Go `protocol/fetcher`).
//!
//! Uses `zenon_common::{cancel::CancellationToken, rand::WyRand, sync::Mutex, logs}`,
//! `std::collections::hash_map::RandomState` (C6), and [`LocalTaskTracker`].

use std::collections::hash_map::RandomState;
use std::collections::HashMap;
use std::fmt;
use std::future::{pending, Future};
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinHandle;
use tokio::time::{sleep_until, Instant};
use zenon_common::cancel::CancellationToken;
use zenon_common::logs::targets::FETCHER as LOG;
use zenon_common::rand::WyRand;
use zenon_common::sync::{lock_rank, Mutex};
use zenon_common::types::Hash;
use zenon_common::{zdebug, zinfo, zwarn};
use zenon_nom::{DetailedMomentum, Momentum};

use crate::clock::{process_exit_fatal_handler, FatalHandler, LocalTaskTracker};
use crate::error::ProtocolError;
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

const ARRIVE_TIMEOUT: Duration = Duration::from_millis(500);
const GATHER_SLACK: Duration = Duration::from_millis(100);
const FETCH_TIMEOUT: Duration = Duration::from_secs(5);
const MAX_UNCLE_DIST: u64 = 7;
const MAX_QUEUE_DIST: i64 = 32;
pub const HASH_LIMIT: usize = 256;
const BLOCK_LIMIT: i64 = 64;

pub type BlockRetrievalFn = Arc<dyn Fn(Hash) -> Option<Arc<DetailedMomentum>> + Send + Sync>;
pub type BlockRequestFuture =
    Pin<Box<dyn Future<Output = Result<(), ProtocolError>> + Send + 'static>>;
pub type BlockRequesterFn = Arc<dyn Fn(Vec<Hash>) -> BlockRequestFuture + Send + Sync>;
pub type BlockVerifierFn =
    Arc<dyn Fn(&DetailedMomentum) -> Result<(), ProtocolError> + Send + Sync>;
pub type BlockBroadcasterFn = Arc<dyn Fn(Arc<DetailedMomentum>, bool) + Send + Sync>;
pub type ChainHeightFn = Arc<dyn Fn() -> u64 + Send + Sync>;
pub type ChainInsertFn = Arc<dyn Fn(&[Arc<DetailedMomentum>]) -> InsertChainResult + Send + Sync>;
pub type PeerDropFn = Arc<dyn Fn(&str) + Send + Sync>;
pub type PeerRejectFn = Arc<dyn Fn(&str, ProtocolError) + Send + Sync>;

type HashesHook = Arc<dyn Fn(&[Hash]) + Send + Sync>;
type ImportedHook = Arc<dyn Fn(&Momentum) + Send + Sync>;

#[derive(Clone)]
struct Announce {
    hash: Hash,
    time: Instant,
    origin: String,
    fetch: BlockRequesterFn,
}

#[derive(Clone)]
struct Inject {
    origin: String,
    detailed: Arc<DetailedMomentum>,
}

struct FilterRequest {
    peer: String,
    blocks: Vec<Arc<DetailedMomentum>>,
    reply: oneshot::Sender<Vec<Arc<DetailedMomentum>>>,
}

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

#[derive(Clone, Default)]
pub(crate) struct Hooks {
    fetching: Option<HashesHook>,
    expired: Option<HashesHook>,
    imported: Option<ImportedHook>,
}

struct Shared {
    get_block: BlockRetrievalFn,
    verify_block: BlockVerifierFn,
    broadcast_block: BlockBroadcasterFn,
    chain_height: ChainHeightFn,
    insert_chain: ChainInsertFn,
    #[allow(dead_code)]
    drop_peer: PeerDropFn,
    reject_peer: Option<PeerRejectFn>,
    fatal: FatalHandler,
    hooks: Hooks,
    quit: CancellationToken,
    tracker: LocalTaskTracker,
    done: mpsc::UnboundedSender<Hash>,
}

struct DoneNotice<'a> {
    done: &'a mpsc::UnboundedSender<Hash>,
    hash: Hash,
}

impl Drop for DoneNotice<'_> {
    fn drop(&mut self) {
        let _ = self.done.send(self.hash);
    }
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

impl Shared {
    fn insert(self: &Arc<Self>, peer: String, detailed: Arc<DetailedMomentum>) {
        let momentum = &detailed.momentum;
        zinfo!(target: LOG, peer = %peer, momentum = momentum.height, hash = %Short(momentum.hash), "Peer importing momentum");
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
                        &ProtocolError::msg(format!("fetcher import panicked: {join_err}")),
                    );
                }
            }
        });
    }

    fn import(self: &Arc<Self>, peer: &str, detailed: Arc<DetailedMomentum>) {
        let momentum = &detailed.momentum;
        let hash = momentum.hash;

        if (self.get_block)(momentum.previous_hash).is_none() {
            return;
        }
        if let Err(err) = (self.verify_block)(&detailed) {
            zinfo!(target: LOG, peer = %peer, momentum = momentum.height, hash = %Short(hash), reason = %err, "momentum verification failed");
            return;
        }
        if let (_, Some(err)) = (self.insert_chain)(std::slice::from_ref(&detailed)) {
            zwarn!(target: LOG, peer = %peer, momentum = momentum.height, hash = %Short(hash), reason = %err, "momentum import failed");
            if let Some(reject) = &self.reject_peer {
                reject(peer, err);
            }
            return;
        }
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
                        &ProtocolError::msg(format!("fetcher broadcast panicked: {join_err}")),
                    );
                }
            }
        });

        if let Some(hook) = &self.hooks.imported {
            hook(momentum);
        }
    }
}

struct State {
    shared: Arc<Shared>,
    announces: HashMap<String, i64, RandomState>,
    announced: HashMap<Hash, Vec<Announce>, RandomState>,
    fetching: HashMap<Hash, Announce, RandomState>,
    oldest_fetch: Option<Instant>,
    queue: Prque<Inject>,
    queues: HashMap<String, i64, RandomState>,
    queued: HashMap<Hash, Inject, RandomState>,
    rng: WyRand,
}

struct Channels {
    notify: mpsc::Receiver<Handoff<Announce>>,
    inject: mpsc::Receiver<Handoff<Inject>>,
    filter: mpsc::Receiver<FilterRequest>,
    done: mpsc::UnboundedReceiver<Hash>,
}

enum Slot {
    Idle(Box<State>, Channels),
    Running(JoinHandle<State>),
    Stopping,
    #[cfg_attr(not(test), allow(dead_code))]
    Stopped(Option<Box<State>>),
}

pub struct Fetcher {
    shared: Arc<Shared>,
    notify: mpsc::Sender<Handoff<Announce>>,
    inject: mpsc::Sender<Handoff<Inject>>,
    filter: mpsc::Sender<FilterRequest>,
    slot: Mutex<Slot>,
}

async fn timer(deadline: Option<Instant>) {
    match deadline {
        Some(at) => sleep_until(at).await,
        None => pending().await,
    }
}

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
            tracker: LocalTaskTracker::new(),
            done: done_tx,
        });
        let state = State {
            shared: Arc::clone(&shared),
            announces: HashMap::with_hasher(RandomState::new()),
            announced: HashMap::with_hasher(RandomState::new()),
            fetching: HashMap::with_hasher(RandomState::new()),
            oldest_fetch: None,
            queue: Prque::new(),
            queues: HashMap::with_hasher(RandomState::new()),
            queued: HashMap::with_hasher(RandomState::new()),
            rng: WyRand::from_entropy(),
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
            slot: Mutex::with_rank(Slot::Idle(Box::new(state), channels), lock_rank::L5),
        }
    }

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

    pub async fn notify(
        &self,
        peer: &str,
        hash: Hash,
        time: Instant,
        fetcher: BlockRequesterFn,
    ) -> Result<(), ProtocolError> {
        let block = Announce {
            hash,
            time,
            origin: peer.to_owned(),
            fetch: fetcher,
        };
        if handoff(&self.notify, block, &self.shared.quit).await {
            Ok(())
        } else {
            Err(ProtocolError::Terminated)
        }
    }

    pub async fn enqueue(
        &self,
        peer: &str,
        block: Arc<DetailedMomentum>,
    ) -> Result<(), ProtocolError> {
        let op = Inject {
            origin: peer.to_owned(),
            detailed: block,
        };
        if handoff(&self.inject, op, &self.shared.quit).await {
            Ok(())
        } else {
            Err(ProtocolError::Terminated)
        }
    }

    pub async fn filter(
        &self,
        peer: &str,
        blocks: Vec<Arc<DetailedMomentum>>,
    ) -> Vec<Arc<DetailedMomentum>> {
        let quit = &self.shared.quit;
        if quit.is_cancelled() {
            return Vec::new();
        }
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
        tokio::select! {
            biased;
            blocks = reply_rx => blocks.unwrap_or_default(),
            () = quit.cancelled() => Vec::new(),
        }
    }

    #[cfg(test)]
    fn insert(&self, peer: &str, detailed: Arc<DetailedMomentum>) {
        self.shared.insert(peer.to_owned(), detailed);
    }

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
        self.shared.quit.cancel();
    }
}

impl State {
    async fn run(mut self, mut ch: Channels) -> State {
        let shared = Arc::clone(&self.shared);
        let quit = shared.quit.clone();
        let mut fetch: Option<Instant> = None;
        let mut expire: Option<Instant> = None;
        loop {
            self.sweep_expired();
            if let Some(oldest) = self.oldest_fetch {
                expire = Some(oldest + FETCH_TIMEOUT + Duration::from_nanos(1));
            }
            let height = (shared.chain_height)();
            while let Some(op) = self.queue.pop_item() {
                let momentum = &op.detailed.momentum;
                let number = momentum.height;
                if number > height.wrapping_add(1) {
                    let priority = -(number as f32);
                    self.queue.push(op, priority);
                    break;
                }
                let hash = momentum.hash;
                if number.wrapping_add(MAX_UNCLE_DIST) < height
                    || (shared.get_block)(hash).is_some()
                {
                    self.forget_block(hash);
                    continue;
                }
                shared.insert(op.origin, op.detailed);
            }
            tokio::select! {
                () = quit.cancelled() => {
                    return self;
                }
                Some(notification) = ch.notify.recv() => {
                    let notification = notification.take();
                    self.release_expired(&notification.origin);
                    let count = self.announces.get(&notification.origin).copied().unwrap_or(0) + 1;
                    if count > HASH_LIMIT as i64 {
                        zinfo!(target: LOG, peer = %notification.origin, hash_limit = HASH_LIMIT, "Peer exceeded outstanding announces");
                        continue;
                    }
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
                    let op = op.take();
                    self.enqueue(&op.origin, op.detailed);
                }
                Some(hash) = ch.done.recv() => {
                    self.forget_hash(hash);
                    self.forget_block(hash);
                }
                () = timer(fetch) => {
                    fetch = None;
                    self.fetch_due();
                    self.reschedule(&mut fetch);
                }
                () = timer(expire) => {
                    expire = None;
                }
                Some(req) = ch.filter.recv() => {
                    let FilterRequest { peer, blocks, reply } = req;
                    let mut explicit = Vec::new();
                    let mut download = Vec::new();
                    for detailed in blocks {
                        let hash = detailed.momentum.hash;
                        if self.fetching.contains_key(&hash) && !self.queued.contains_key(&hash) {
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
                    for block in explicit {
                        if self.fetching.contains_key(&block.momentum.hash) {
                            self.enqueue(&peer, block);
                        }
                    }
                }
            }
        }
    }

    fn fetch_due(&mut self) {
        let mut request: HashMap<String, Vec<Hash>, RandomState> =
            HashMap::with_hasher(RandomState::new());

        let hashes: Vec<Hash> = self.announced.keys().copied().collect();
        for hash in hashes {
            let Some(announces) = self.announced.get(&hash) else {
                continue;
            };
            if Instant::now().saturating_duration_since(announces[0].time)
                > ARRIVE_TIMEOUT - GATHER_SLACK
            {
                let pick = self.rng.next_usize(announces.len());
                let announce = announces[pick].clone();
                self.forget_hash(hash);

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
        for (peer, hashes) in request {
            if !hashes.is_empty() {
                zdebug!(target: LOG, peer = %peer, count = hashes.len(), first_hash = %Short(hashes[0]), "fetching");
            }
            let fetcher = Arc::clone(&self.fetching[&hashes[0]].fetch);
            let shared = Arc::clone(&self.shared);
            self.shared.tracker.spawn(async move {
                if let Some(hook) = &shared.hooks.fetching {
                    hook(&hashes);
                }
                tokio::select! {
                    _ = fetcher(hashes) => {}
                    () = shared.quit.cancelled() => {}
                }
            });
        }
    }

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

    fn reschedule(&self, fetch: &mut Option<Instant>) {
        if self.announced.is_empty() {
            return;
        }
        let mut earliest = Instant::now();
        for announces in self.announced.values() {
            if earliest > announces[0].time {
                earliest = announces[0].time;
            }
        }
        *fetch = Some(earliest + ARRIVE_TIMEOUT);
    }

    fn enqueue(&mut self, peer: &str, detailed: Arc<DetailedMomentum>) {
        let block = &detailed.momentum;
        let hash = block.hash;

        let count = self.queues.get(peer).copied().unwrap_or(0) + 1;
        if count > BLOCK_LIMIT {
            zinfo!(target: LOG, peer = %peer, momentum = block.height, hash = %Short(hash), exceeded_allowance = BLOCK_LIMIT, "Peer discarded block");
            return;
        }
        let dist = (block.height as i64).wrapping_sub((self.shared.chain_height)() as i64);
        if dist < -(MAX_UNCLE_DIST as i64) || dist > MAX_QUEUE_DIST {
            zinfo!(target: LOG, peer = %peer, momentum = block.height, hash = %Short(hash), distance = dist, "Peer discarded block");
            return;
        }
        if !self.queued.contains_key(&hash) {
            let height = block.height;
            let op = Inject {
                origin: peer.to_owned(),
                detailed: Arc::clone(&detailed),
            };
            self.queues.insert(peer.to_owned(), count);
            self.queued.insert(hash, op.clone());
            self.queue.push(op, -(height as f32));

            zdebug!(target: LOG, peer = %peer, momentum = height, hash = %Short(hash), total = self.queue.size(), "Peer queued block");
        }
    }

    fn forget_hash(&mut self, hash: Hash) {
        if let Some(announces) = self.announced.remove(&hash) {
            for announce in &announces {
                release(&mut self.announces, &announce.origin);
            }
        }
        if let Some(announce) = self.fetching.remove(&hash) {
            release(&mut self.announces, &announce.origin);
        }
    }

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

fn release(announces: &mut HashMap<String, i64, RandomState>, origin: &str) {
    let count = announces.entry(origin.to_owned()).or_insert(0);
    *count -= 1;
    if *count <= 0 {
        announces.remove(origin);
    }
}
