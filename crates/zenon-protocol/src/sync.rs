//! Sync sessions one after the other, the initial transaction exchange with new peers, and the
//! import of momentums the downloader and the fetcher bring in.

use std::sync::Arc;

use tokio::time::Duration;
use zenon_nom::AccountBlock;

use crate::peer::Peer;

/// How often a node without a running session writes what is left to disk.
pub const IDLE_DRAIN_CYCLE: Duration = Duration::from_secs(4);

/// How often an idle node looks for a peer ahead of it. Anything the downloader learns wakes it
/// earlier.
const SYNC_POLL: Duration = Duration::from_millis(250);

/// Pending initial transaction sync for a newly connected peer (`txsync`).
pub(crate) struct TxSync {
    pub(crate) peer: Arc<Peer>,
    pub(crate) txs: Vec<AccountBlock>,
}

mod integrated {
    use std::collections::hash_map::RandomState;
    use std::collections::HashMap;
    use std::sync::Arc;

    use tokio::sync::mpsc;
    use tokio::task::JoinHandle;
    use zenon_common::logs::targets;
    use zenon_common::rand::WyRand;
    use zenon_common::types::Hash;
    use zenon_common::{zdebug, zinfo, zwarn};
    use zenon_nom::DetailedMomentum;

    use crate::attribution::BatchAttribution;
    use crate::downloader::{ImportFailure, ImportOutcome};
    use crate::error::ProtocolError;
    use crate::handler::ProtocolManager;
    use crate::peer::Peer;

    use super::{TxSync, IDLE_DRAIN_CYCLE, SYNC_POLL};

    impl ProtocolManager {
        /// Starts sending all currently pending transactions to `p` (`syncTransactions`).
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
            let mut pending: HashMap<String, TxSync, RandomState> =
                HashMap::with_hasher(RandomState::new());
            let mut rng = WyRand::from_entropy();
            let mut sending = false;
            let mut active_peer: Option<Arc<Peer>> = None;
            let mut send_task: Option<JoinHandle<()>> = None;
            let (done_tx, mut done_rx) = mpsc::channel::<Result<(), ProtocolError>>(1);

            let start_send =
                |s: TxSync,
                 pending: &mut HashMap<String, TxSync, RandomState>,
                 sending: &mut bool,
                 active_peer: &mut Option<Arc<Peer>>,
                 send_task: &mut Option<JoinHandle<()>>,
                 done_tx: &mpsc::Sender<Result<(), ProtocolError>>| {
                    let peer = Arc::clone(&s.peer);
                    let pack_txs = s.txs;
                    pending.remove(&peer.id);
                    zdebug!(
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

            let pick = |pending: &mut HashMap<String, TxSync, RandomState>,
                        rng: &mut WyRand|
             -> Option<TxSync> {
                if pending.is_empty() {
                    return None;
                }
                let idx = rng.next_usize(pending.len());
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
                                zinfo!(
                                    target: targets::PROTOCOL,
                                    peer_id = %p.p2p.id(),
                                    reason = %err,
                                    "tx send failed"
                                );
                                pending.remove(&p.id);
                            }
                        }
                        active_peer = None;
                        if let Some(next) = pick(&mut pending, &mut rng) {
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

        /// Runs the fetcher and the sync sessions until the manager stops, and writes staged
        /// momentums to disk while no session is running.
        pub(crate) async fn syncer(self: Arc<Self>) {
            self.fetcher.start();
            let sessions = tokio::spawn(Arc::clone(&self).session_loop());

            let mut idle = tokio::time::interval_at(
                tokio::time::Instant::now() + IDLE_DRAIN_CYCLE,
                IDLE_DRAIN_CYCLE,
            );
            idle.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            loop {
                tokio::select! {
                    biased;
                    () = self.quit_sync.cancelled() => break,
                    _ = idle.tick() => {
                        if !self.downloader.synchronising() {
                            self.drain_storage().await;
                        }
                    }
                }
            }

            self.downloader.stop();
            self.fetcher.stop().await;
            let _ = sessions.await;
        }

        /// Syncs with the highest peer ahead of this node, however few peers there are
        /// (`syncLoop`).
        async fn session_loop(self: Arc<Self>) {
            loop {
                tokio::select! {
                    biased;
                    () = self.quit_sync.cancelled() => return,
                    () = self.downloader.woken(SYNC_POLL) => {}
                }
                let Some(peer) = self.downloader.select_sync_peer() else {
                    continue;
                };
                let result = self.downloader.synchronise_with(Arc::clone(&peer)).await;
                self.drain_storage().await;
                match result {
                    Err(err) if !err.is_sync_cancelled() => zwarn!(
                        target: targets::PROTOCOL,
                        peer_id = peer.id(),
                        peer_height = peer.height(),
                        reason = %err,
                        "sync session ended early"
                    ),
                    _ => {}
                }
            }
        }

        /// Writes the momentums staged by the last imports to disk.
        async fn drain_storage(&self) {
            let chain = Arc::clone(&self.chainman);
            if let Ok(Err(err)) = tokio::task::spawn_blocking(move || chain.drain_storage()).await {
                zwarn!(
                    target: targets::PROTOCOL,
                    reason = %err,
                    "failed to drain storage"
                );
            }
        }

        /// Imports a batch a sync session put together, and quarantines the peer a rejected
        /// momentum belongs to.
        pub(crate) fn import_from_download(
            &self,
            attribution: &BatchAttribution,
            momentums: &[Arc<DetailedMomentum>],
        ) -> ImportOutcome {
            for detailed in momentums {
                self.chainman.prefetch_hint(detailed);
            }
            let preverified = self.preverify_batch_sync(momentums);
            let (index, imported, err) = self.chainman.insert_preverified_chain(&preverified);
            let failure = err.map(|err| {
                let culprit = attribution.culprit(momentums, index, &err).cloned();
                if let Some(id) = &culprit {
                    self.reject_peer(id, &err);
                }
                let momentum = momentums
                    .get(index)
                    .map_or(Hash::ZERO, |dm| dm.momentum.hash);
                ImportFailure {
                    err,
                    momentum,
                    culprit,
                }
            });
            ImportOutcome { imported, failure }
        }

        /// Imports one momentum the fetcher was handed.
        pub(crate) fn import_gossiped(
            &self,
            detailed: &Arc<DetailedMomentum>,
        ) -> Result<(), ProtocolError> {
            let preverified = self.preverify_batch_sync(std::slice::from_ref(detailed));
            let (_, _, err) = self.chainman.insert_preverified_chain(&preverified);
            err.map_or(Ok(()), Err)
        }
    }
}
