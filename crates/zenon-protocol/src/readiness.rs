//! Producer readiness gate and download import progress tracking
//! (`protocol/readiness.go`).

use tokio::time::{Duration, Instant};
use zenon_common::sync::{lock_rank, Mutex};

use crate::clock::NowFn;

/// How long anything short of an import may keep production blocked
/// (`producerStallWindow`).
pub const PRODUCER_STALL_WINDOW: Duration = Duration::from_secs(60);

struct ProgressInner {
    last_import: Instant,
    imports: u64,
    failures: u64,
}

/// Records the last time a download session imported a batch
/// (`producerProgress`). Leaf `L6` lock.
pub struct ProducerProgress {
    now: NowFn,
    inner: Mutex<ProgressInner>,
}

impl ProducerProgress {
    /// `newProducerProgress`.
    pub fn new(now: NowFn) -> Self {
        let last_import = (now)();
        Self {
            now,
            inner: Mutex::with_rank(
                ProgressInner {
                    last_import,
                    imports: 0,
                    failures: 0,
                },
                lock_rank::L6,
            ),
        }
    }

    /// Records a download import that moved the canonical frontier (`markImport`).
    pub fn mark_import(&self) {
        let now = (self.now)();
        let mut inner = self.inner.lock();
        inner.last_import = now;
        inner.imports += 1;
    }

    /// Records a failed download import (`markFailure`).
    pub fn mark_failure(&self) {
        let mut inner = self.inner.lock();
        inner.failures += 1;
    }

    /// Number of download imports recorded so far (`importCount`).
    pub fn import_count(&self) -> u64 {
        self.inner.lock().imports
    }

    /// Number of failed download imports recorded so far (`failureCount`).
    pub fn failure_count(&self) -> u64 {
        self.inner.lock().failures
    }

    /// Time since the last download import, or since start-up when there has
    /// been none (`idleFor`).
    pub fn idle_for(&self) -> Duration {
        let now = (self.now)();
        let inner = self.inner.lock();
        now.saturating_duration_since(inner.last_import)
    }
}

/// What the readiness predicate reads from the downloader (`importWork`).
pub trait ImportWork: Send + Sync {
    fn synchronising(&self) -> bool;
    fn stats(&self) -> (usize, usize, usize, Duration);
    fn processing(&self) -> bool;
}

mod integrated {
    use std::sync::Arc;

    use tokio::time::Duration;
    use zenon_nom::DetailedMomentum;

    use crate::downloader::Downloader;
    use crate::error::ProtocolError;
    use crate::handler::ProtocolManager;
    use crate::interfaces::{InsertChainResult, SyncState};

    use super::{ImportWork, PRODUCER_STALL_WINDOW};

    impl ImportWork for Downloader {
        fn synchronising(&self) -> bool {
            Downloader::synchronising(self)
        }

        fn stats(&self) -> (usize, usize, usize, Duration) {
            Downloader::stats(self)
        }

        fn processing(&self) -> bool {
            Downloader::processing(self)
        }
    }

    impl ProtocolManager {
        /// Chain insert callback given to the downloader (`insertFromDownload`).
        ///
        /// Drives the live multi-core sync pipeline:
        /// 1. Stage 3: non-blocking MVCC snapshot prefetch hints into `HotStateCache`.
        /// 2. Stage 2: dedicated OS-thread parallel stateless pre-verification (`PreverifyPool`,
        ///    preserving exact Go sentinel precedence).
        /// 3. Stage 4: single-writer `ChainManager::insert_preverified_chain`.
        pub(crate) fn insert_from_download(
            &self,
            momentums: &[Arc<DetailedMomentum>],
        ) -> InsertChainResult {
            let (index, moved, err) = if momentums.is_empty() {
                self.chainman.insert_chain_moved(momentums)
            } else {
                for dm in momentums {
                    self.chainman.prefetch_hint(dm);
                }
                let preverified = self.preverify_batch_sync(momentums);
                self.chainman.insert_preverified_chain(&preverified)
            };
            if moved {
                self.progress.mark_import();
            }
            if err.is_some() {
                self.progress.mark_failure();
            }
            (index, err)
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

        /// Reports whether a pillar on this node may produce for the current
        /// slot (`ReadyToProduce`).
        pub fn ready_to_produce(&self) -> bool {
            self.ready_to_produce_with(self.downloader.as_ref())
        }

        /// `readyToProduce`: evaluates readiness against an [`ImportWork`]
        /// snapshot (used directly by handoff tests).
        pub fn ready_to_produce_with(&self, work: &dyn ImportWork) -> bool {
            let info = self.sync_info();
            if info.state == SyncState::NotEnoughPeers {
                return false;
            }
            let session = work.synchronising();
            // Stats before Processing, in that order (see readiness.go).
            let (_pending, cached, importing, _estimate) = work.stats();
            if importing > 0 {
                return false;
            }
            if work.processing() {
                return false;
            }
            // The window is read after the worker's flag: the worker records an
            // import before it lowers the flag.
            if self.progress.idle_for() >= PRODUCER_STALL_WINDOW {
                return true;
            }
            info.state == SyncState::SyncDone && !session && cached == 0
        }
    }
}
