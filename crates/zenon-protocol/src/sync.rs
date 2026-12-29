//! Sync sessions one after the other, and the import of momentums the downloader and the fetcher
//! bring in.

use tokio::time::Duration;

/// How often a node without a running session writes what is left to disk.
pub const IDLE_DRAIN_CYCLE: Duration = Duration::from_secs(4);

/// How often an idle node looks for a peer ahead of it. Anything the downloader learns wakes it
/// earlier.
const SYNC_POLL: Duration = Duration::from_millis(250);

mod integrated {
    use std::sync::Arc;

    use zenon_chain::ChainError;
    use zenon_common::logs::targets;
    use zenon_common::types::Hash;
    use zenon_common::zwarn;
    use zenon_nom::DetailedMomentum;

    use crate::attribution::BatchAttribution;
    use crate::downloader::{ImportFailure, ImportOutcome};
    use crate::error::ProtocolError;
    use crate::handler::ProtocolManager;

    use super::{IDLE_DRAIN_CYCLE, SYNC_POLL};

    impl ProtocolManager {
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
                        if !self.downloader.synchronising() && !self.drain_storage().await {
                            break;
                        }
                    }
                }
            }

            self.downloader.stop();
            self.fetcher.stop().await;
            let _ = sessions.await;
        }

        /// Syncs with the highest peer ahead of this node, however few peers there are
        /// (`syncLoop`). It ends once nothing can be imported any more: the node is on its way
        /// down, and every other session would fail at once.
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
                if let Err(err) = result {
                    if !err.is_sync_cancelled() {
                        zwarn!(
                            target: targets::PROTOCOL,
                            peer_id = peer.id(),
                            peer_height = peer.height(),
                            reason = %err,
                            "sync session ended early"
                        );
                    }
                    if err.chain_error().is_some_and(ChainError::is_fatal_state) {
                        return;
                    }
                }
                if !self.drain_storage().await {
                    return;
                }
            }
        }

        /// Writes the momentums staged by the last imports to disk. Reports whether the chain can
        /// go on. If it is halted, also by somebody else, it has told the node.
        pub(crate) async fn drain_storage(&self) -> bool {
            let chain = Arc::clone(&self.chainman);
            let drained = tokio::task::spawn_blocking(move || chain.drain_storage()).await;
            let Ok(Err(err)) = drained else {
                return true;
            };
            if err.is_canonical_state_uncertain() {
                return false;
            }
            zwarn!(
                target: targets::PROTOCOL,
                reason = %err,
                "failed to drain storage"
            );
            true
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

        /// Imports one momentum the fetcher was handed, by the peer it was `requested` from or by
        /// one that merely passed it on.
        pub(crate) fn import_gossiped(
            &self,
            detailed: &Arc<DetailedMomentum>,
            requested: bool,
        ) -> Result<(), ProtocolError> {
            let preverify = || self.preverify_batch_sync(std::slice::from_ref(detailed));
            if !requested {
                return self.chainman.insert_relayed(detailed, &preverify);
            }
            let (_, _, err) = self.chainman.insert_preverified_chain(&preverify());
            err.map_or(Ok(()), Err)
        }
    }
}
