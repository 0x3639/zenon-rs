//! Periodic synchronisation loop, transaction sync loop, session judging, and
//! gossip child admission (`protocol/sync.go`).

use std::collections::HashSet;
use std::sync::Arc;

use parking_lot::Mutex;
use tokio::time::Duration;
use zenon_common::types::Hash;
use zenon_nom::{AccountBlock, Momentum};

use crate::error::Sentinel;
use crate::peer::Peer;

/// Time interval to force syncs, even if few peers are available (`forceSyncCycle`).
pub const FORCE_SYNC_CYCLE: Duration = Duration::from_secs(4);

/// How long a peer whose download session ended without importing anything,
/// while the node stayed below the height the peer advertised, is passed over
/// for download sessions (`unproductivePeerBackoff`).
pub const UNPRODUCTIVE_PEER_BACKOFF: Duration = Duration::from_secs(60);

/// How often the sync worker checks whether the blocks a finished session
/// fetched have been imported (`importDrainPoll`).
pub const IMPORT_DRAIN_POLL: Duration = Duration::from_millis(10);

/// Outcome of a session whose retrieval completed and whose blocks then failed
/// to import (`errSessionImportFailed`).
pub static ERR_SESSION_IMPORT_FAILED: Sentinel = Sentinel::new("session blocks failed to import");

/// Bound on the nodes [`ChildAdmission`] remembers for one head
/// (`childAdmissionCap`).
pub const CHILD_ADMISSION_CAP: usize = 1024;

/// Pending initial transaction sync for a newly connected peer (`txsync`).
pub(crate) struct TxSync {
    pub(crate) peer: Arc<Peer>,
    pub(crate) txs: Vec<AccountBlock>,
}

struct SyncSessionInner {
    origin: String,
    origin_dropped: bool,
    other_dropped: bool,
}

/// Records, while the sync worker runs a session, which peer it is against and
/// which peers the downloader removed meanwhile (`syncSession`). Leaf lock.
pub struct SyncSession {
    inner: Mutex<SyncSessionInner>,
}

impl Default for SyncSession {
    fn default() -> Self {
        Self::new()
    }
}

impl SyncSession {
    pub fn new() -> Self {
        Self {
            inner: Mutex::new(SyncSessionInner {
                origin: String::new(),
                origin_dropped: false,
                other_dropped: false,
            }),
        }
    }

    pub fn begin(&self, origin: &str) {
        let mut inner = self.inner.lock();
        inner.origin.clear();
        inner.origin.push_str(origin);
        inner.origin_dropped = false;
        inner.other_dropped = false;
    }

    pub fn end(&self) {
        self.begin("");
    }

    /// Records that the downloader removed peer `id` (`dropped`).
    pub fn dropped(&self, id: &str) {
        let mut inner = self.inner.lock();
        if inner.origin.is_empty() {
            return;
        }
        if id == inner.origin {
            inner.origin_dropped = true;
        } else {
            inner.other_dropped = true;
        }
    }

    /// Reports `(origin_dropped, other_dropped)` since the session began (`drops`).
    pub fn drops(&self) -> (bool, bool) {
        let inner = self.inner.lock();
        (inner.origin_dropped, inner.other_dropped)
    }
}

struct ChildAdmissionInner {
    parent: Hash,
    nodes: Option<HashSet<String>>,
}

/// Remembers which nodes have had a child of the local head handed to the
/// fetcher while the node was not in sync (`childAdmission`). Leaf lock.
pub struct ChildAdmission {
    inner: Mutex<ChildAdmissionInner>,
}

impl Default for ChildAdmission {
    fn default() -> Self {
        Self::new()
    }
}

impl ChildAdmission {
    pub fn new() -> Self {
        Self {
            inner: Mutex::new(ChildAdmissionInner {
                parent: Hash::ZERO,
                nodes: None,
            }),
        }
    }

    /// Reports whether node `id` may hand over a child of `parent`, and records
    /// it if so (`admit`). `head` reads the current local head.
    pub fn admit<F>(&self, id: &str, parent: Hash, head: F) -> bool
    where
        F: FnOnce() -> Momentum,
    {
        let mut inner = self.inner.lock();
        if head().hash != parent {
            return false;
        }
        if inner.nodes.is_none() || inner.parent != parent {
            inner.parent = parent;
            inner.nodes = Some(HashSet::new());
        }
        let nodes = inner.nodes.as_mut().expect("initialized above");
        if nodes.contains(id) {
            return false;
        }
        if nodes.len() >= CHILD_ADMISSION_CAP {
            return false;
        }
        nodes.insert(id.to_string());
        true
    }
}

mod integrated {
    use std::collections::HashMap;
    use std::sync::atomic::Ordering;
    use std::sync::Arc;

    use rand::Rng;
    use tokio::sync::mpsc;
    use tokio::task::JoinHandle;
    use zenon_common::logs::targets;

    use crate::error::Error;
    use crate::handler::ProtocolManager;
    use crate::interfaces::{SyncInfo, SyncState};
    use crate::peer::Peer;

    use super::{
        TxSync, ERR_SESSION_IMPORT_FAILED, FORCE_SYNC_CYCLE, IMPORT_DRAIN_POLL,
        UNPRODUCTIVE_PEER_BACKOFF,
    };

    /// RAII guard ensuring `session.end()` runs on every return path of
    /// `synchronise` (Go `defer pm.session.end()`).
    struct SessionGuard<'a>(&'a ProtocolManager);

    impl Drop for SessionGuard<'_> {
        fn drop(&mut self) {
            self.0.session.end();
        }
    }

    impl ProtocolManager {
        /// Starts sending all currently pending transactions to `p`
        /// (`syncTransactions`).
        pub(crate) async fn sync_transactions(&self, p: Arc<Peer>) {
            let txs = self.txpool.get_transactions();
            if txs.is_empty() {
                return;
            }
            tokio::select! {
                _ = self.txsync_tx.send(TxSync { peer: p, txs }) => {}
                _ = self.quit_sync.cancelled() => {}
            }
        }

        /// Initial transaction sync loop for new connections (`txsyncLoop`).
        pub(crate) async fn txsync_loop(self: Arc<Self>, mut txsync_rx: mpsc::Receiver<TxSync>) {
            let mut pending: HashMap<String, TxSync> = HashMap::new();
            let mut sending = false;
            let mut active_peer: Option<Arc<Peer>> = None;
            let mut send_task: Option<JoinHandle<()>> = None;
            let (done_tx, mut done_rx) = mpsc::channel::<Result<(), Error>>(1);

            let start_send =
                |s: TxSync,
                 pending: &mut HashMap<String, TxSync>,
                 sending: &mut bool,
                 active_peer: &mut Option<Arc<Peer>>,
                 send_task: &mut Option<JoinHandle<()>>,
                 done_tx: &mpsc::Sender<Result<(), Error>>| {
                    let peer = Arc::clone(&s.peer);
                    let pack_txs = s.txs;
                    pending.remove(&peer.id);
                    tracing::debug!(
                        target: targets::PROTOCOL,
                        peer_id = %peer.p2p.id(),
                        num_blocks = pack_txs.len(),
                        "sending transactions"
                    );
                    *sending = true;
                    *active_peer = Some(Arc::clone(&peer));
                    let tx = done_tx.clone();
                    *send_task = Some(tokio::spawn(async move {
                        let res = peer.send_transactions(&pack_txs).await;
                        let _ = tx.send(res).await;
                    }));
                };

            let pick = |pending: &mut HashMap<String, TxSync>| -> Option<TxSync> {
                if pending.is_empty() {
                    return None;
                }
                let idx = rand::thread_rng().gen_range(0..pending.len());
                let key = pending.keys().nth(idx)?.clone();
                pending.remove(&key)
            };

            loop {
                tokio::select! {
                    biased;
                    _ = self.quit_sync.cancelled() => {
                        if let Some(handle) = send_task.take() {
                            handle.abort();
                            let _ = handle.await;
                        }
                        return;
                    }
                    maybe_s = txsync_rx.recv() => {
                        let Some(s) = maybe_s else { return; };
                        let id = s.peer.id.clone();
                        pending.insert(id.clone(), s);
                        if !sending {
                            if let Some(next) = pending.remove(&id) {
                                start_send(
                                    next,
                                    &mut pending,
                                    &mut sending,
                                    &mut active_peer,
                                    &mut send_task,
                                    &done_tx,
                                );
                            }
                        }
                    }
                    maybe_err = done_rx.recv(), if sending => {
                        sending = false;
                        if let Some(handle) = send_task.take() {
                            let _ = handle.await;
                        }
                        if let Some(Err(err)) = maybe_err {
                            if let Some(p) = active_peer.as_ref() {
                                tracing::info!(
                                    target: targets::PROTOCOL,
                                    peer_id = %p.p2p.id(),
                                    reason = %err,
                                    "tx send failed"
                                );
                                pending.remove(&p.id);
                            }
                        }
                        active_peer = None;
                        if let Some(next) = pick(&mut pending) {
                            start_send(
                                next,
                                &mut pending,
                                &mut sending,
                                &mut active_peer,
                                &mut send_task,
                                &done_tx,
                            );
                        }
                    }
                }
            }
        }

        /// Periodic synchronisation coordinator (`syncer`).
        pub(crate) async fn syncer(
            self: Arc<Self>,
            mut new_peer_rx: mpsc::Receiver<Arc<Peer>>,
            sync_req_rx: mpsc::Receiver<()>,
        ) {
            self.fetcher.start();

            let worker_pm = Arc::clone(&self);
            let worker_handle = tokio::spawn(async move {
                worker_pm.sync_worker(sync_req_rx).await;
            });

            // Match Go `time.NewTicker(forceSyncCycle)`: first tick after interval.
            let mut force_sync = tokio::time::interval_at(
                tokio::time::Instant::now() + FORCE_SYNC_CYCLE,
                FORCE_SYNC_CYCLE,
            );
            force_sync.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);

            loop {
                tokio::select! {
                    biased;
                    _ = self.quit_sync.cancelled() => break,
                    maybe_peer = new_peer_rx.recv() => {
                        if maybe_peer.is_none() {
                            break;
                        }
                        self.request_sync();
                    }
                    _ = force_sync.tick() => {
                        self.request_sync();
                    }
                }
            }

            // Terminate downloader first so any active `synchronise()` in
            // `sync_worker` unblocks promptly, then stop fetcher, then join worker.
            self.downloader.terminate().await;
            self.fetcher.stop().await;
            let _ = worker_handle.await;
        }

        /// Asks the sync worker for a session without waiting (`requestSync`).
        pub(crate) fn request_sync(&self) {
            let _ = self.sync_req_tx.try_send(());
        }

        /// Runs download sessions one at a time (`syncWorker`).
        pub(crate) async fn sync_worker(self: Arc<Self>, mut sync_req_rx: mpsc::Receiver<()>) {
            loop {
                tokio::select! {
                    biased;
                    _ = self.quit_sync.cancelled() => return,
                    res = sync_req_rx.recv() => {
                        if res.is_none() {
                            return;
                        }
                    }
                }
                if self.peers.len() < self.min_peers {
                    continue;
                }
                let peer = self.sync_peer();
                self.synchronise(peer).await;
            }
        }

        /// Computes current [`SyncInfo`] (`syncInfo`).
        pub(crate) fn sync_info_inner(&self) -> SyncInfo {
            let current_height = self.chainman.current_block().height;
            let target_height = self.peers.best_peer().map(|best| best.td()).unwrap_or(0);

            let mut state = if current_height >= target_height {
                SyncState::SyncDone
            } else {
                SyncState::Syncing
            };

            if self.peers.len() < self.min_peers {
                state = SyncState::NotEnoughPeers;
            }

            SyncInfo {
                state,
                current_height,
                target_height,
            }
        }

        /// Selects the peer to synchronise with (`syncPeer`).
        pub(crate) fn sync_peer(&self) -> Option<Arc<Peer>> {
            let eligible = |p: &Peer| !self.unproductive.active(&p.id);
            if self.prefer_waiting.load(Ordering::SeqCst) {
                let local = self.chainman.current_block().height;
                let ahead = |p: &Peer| p.td() > local && eligible(p);
                if let Some(p) = self.peers.least_recently_served_where(ahead) {
                    return Some(p);
                }
            }
            self.peers.best_peer_where(eligible)
        }

        /// Runs one download session against `peer` and judges the outcome
        /// (`synchronise`).
        pub(crate) async fn synchronise(&self, peer: Option<Arc<Peer>>) {
            let Some(peer) = peer else {
                return;
            };
            if self.peers.len() < self.min_peers {
                return;
            }
            if self.unproductive.active(&peer.id) {
                return;
            }
            let td = peer.td();
            let our_height = self.chainman.current_block().height;
            if td <= our_height {
                return;
            }

            tracing::debug!(
                target: targets::PROTOCOL,
                peer_id = %peer.p2p.id(),
                peer_height = td,
                our_height = our_height,
                "syncing"
            );

            let imports = self.progress.import_count();
            let failures = self.progress.failure_count();
            self.session.begin(&peer.id);
            let _session_guard = SessionGuard(self);

            let (attempted, mut err) = self.downloader.synchronise(&peer.id, peer.head(), td).await;
            if !attempted {
                return;
            }
            self.peers.mark_turn(&peer);

            // Retrieval has ended; wait until the blocks the session fetched
            // have been imported or discarded before judging it.
            while self.downloader.import_pending() {
                tokio::select! {
                    biased;
                    _ = self.quit_sync.cancelled() => return,
                    _ = tokio::time::sleep(IMPORT_DRAIN_POLL) => {}
                }
            }
            if err.is_none() && self.progress.failure_count() != failures {
                err = Some(Error::sentinel(&ERR_SESSION_IMPORT_FAILED));
            }
            self.judge_session(&peer.id, td, imports, err.as_ref());
        }

        /// Judges a completed session against `id` (`judgeSession`).
        pub(crate) fn judge_session(&self, id: &str, td: u64, imports: u64, ended: Option<&Error>) {
            if self.progress.import_count() != imports {
                self.prefer_waiting.store(false, Ordering::SeqCst);
                return;
            }
            if self.chainman.current_block().height.saturating_add(1) >= td {
                return;
            }
            self.prefer_waiting.store(true, Ordering::SeqCst);
            let (origin, other) = self.session.drops();
            if other || (ended.is_some() && !origin) {
                tracing::info!(
                    target: targets::PROTOCOL,
                    peer_id = id,
                    peer_height = td,
                    reason = ?ended,
                    other_peer_removed = other,
                    "download session imported nothing, peer not at fault"
                );
                return;
            }
            self.unproductive.add(id);
            tracing::info!(
                target: targets::PROTOCOL,
                peer_id = id,
                peer_height = td,
                period = ?UNPRODUCTIVE_PEER_BACKOFF,
                "passing over peer after a download session that imported nothing"
            );
        }
    }
}
