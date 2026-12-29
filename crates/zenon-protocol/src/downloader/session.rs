//! One sync session, from the hashes of its origin to the import of their momentums.

use std::collections::VecDeque;
use std::sync::Arc;

use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use tokio::time::Instant;
use zenon_common::cancel::CancellationToken;
use zenon_common::logs::targets;
use zenon_common::types::Hash;
use zenon_common::{zdebug, zinfo};
use zenon_nom::DetailedMomentum;
use zenon_p2p::BoxFuture;

use super::cache::CachedBlock;
use super::schedule::BlockJob;
use super::stage::{Stage, MAX_STAGED};
use super::{
    Downloader, HeaderSlot, ImportFailure, ImportOutcome, PeerRecord, Session, State, SyncPeer,
    Window, EARLY_MOMENTUM_BACKOFF, HASH_TTL, HEADER_LOOKAHEAD_CAP, IMPORT_PIPELINE_DEPTH,
    MAX_BLOCK_PROCESS, MAX_HASH_FETCH, MAX_QUEUED_HASHES, MIN_HEADER_LOOKAHEAD,
    MIN_HEADER_WINDOW_PIPELINES, SESSION_TICK, STALL_TIMEOUT,
};
use crate::attribution::BatchAttribution;
use crate::chain_bridge::MAX_SIDE_CHAIN_ROLLBACK_DEPTH;
use crate::error::ProtocolError;

/// Momentums handed to the importer.
struct Batch {
    attribution: BatchAttribution,
    momentums: Vec<Arc<DetailedMomentum>>,
}

/// Imports the batches of a session one after the other, beside the session. It ends at the
/// first failure, before the batches behind it.
struct Importer {
    batches: mpsc::Sender<Batch>,
    results: mpsc::Receiver<ImportOutcome>,
    stop: CancellationToken,
    task: JoinHandle<()>,
}

impl Importer {
    fn start(downloader: &Arc<Downloader>) -> Self {
        let (batches, mut waiting) = mpsc::channel::<Batch>(IMPORT_PIPELINE_DEPTH);
        let (done, results) = mpsc::channel(IMPORT_PIPELINE_DEPTH + 1);
        let stop = CancellationToken::new();
        let stopped = stop.clone();
        let downloader = Arc::clone(downloader);
        let task = tokio::spawn(async move {
            loop {
                let batch = tokio::select! {
                    biased;
                    () = stopped.cancelled() => return,
                    batch = waiting.recv() => batch,
                };
                let Some(batch) = batch else {
                    return;
                };
                let import = Arc::clone(&downloader.config.import);
                let result = tokio::task::spawn_blocking(move || {
                    import(&batch.attribution, &batch.momentums)
                })
                .await;
                let outcome = match result {
                    Ok(outcome) => outcome,
                    Err(join_err) => {
                        let err =
                            ProtocolError::msg(format!("downloader import panicked: {join_err}"));
                        (downloader.config.fatal)("downloader import panicked", &err);
                        ImportOutcome {
                            imported: false,
                            failure: Some(ImportFailure {
                                err,
                                momentum: Hash::ZERO,
                                culprit: None,
                            }),
                        }
                    }
                };
                // Recorded here, so it is not lost when the session is over already.
                if outcome.imported {
                    downloader.record_sync_progress();
                }
                let failed = outcome.failure.is_some();
                let _ = done.send(outcome).await;
                downloader.wake.notify_one();
                if failed {
                    return;
                }
            }
        });
        Self {
            batches,
            results,
            stop,
            task,
        }
    }

    /// Waits for a running import and drops what was queued behind it.
    async fn stop(mut self) {
        self.stop.cancel();
        self.results.close();
        let _ = (&mut self.task).await;
    }
}

impl Drop for Importer {
    /// Whoever drops a session does not wait for a running import, but nothing follows it.
    fn drop(&mut self) {
        self.stop.cancel();
    }
}

/// Ends the session when it is dropped, however its task ends.
struct SessionGuard(Arc<Downloader>);

impl Drop for SessionGuard {
    fn drop(&mut self) {
        let mut state = self.0.state.lock();
        state.generation += 1;
        state.session = None;
    }
}

/// A hash request to send once the state lock is released.
struct HashJob {
    from: u64,
    count: usize,
}

/// Momentums from the front of the queue.
struct Ready {
    blocks: Vec<CachedBlock>,
    /// More of the origin's chain is still to come.
    more_expected: bool,
}

/// The part of a session only its own task uses.
struct Run {
    downloader: Arc<Downloader>,
    origin: Arc<dyn SyncPeer>,
    started: Instant,
    target: u64,
    /// The relayed momentum the session is for, if any.
    relayed: Option<Hash>,
    importer: Importer,
    /// The batches with the importer, in its order. They are kept until their results are in, so
    /// that an import that is put off can go on where it stopped.
    submitted: VecDeque<Vec<CachedBlock>>,
    /// Nothing is imported before then.
    deferred_until: Option<Instant>,
    /// The momentum the last import was put off at, unless one went well since.
    last_deferred: Option<Hash>,
    /// The start of a fork, taken from the cache but not handed over yet.
    stage: Stage,
    /// The session went back once to look for a fork.
    rewound: bool,
}

impl Downloader {
    /// Records that a session imported something.
    fn record_sync_progress(&self) {
        let now = self.now();
        self.state.lock().last_sync_progress = now;
    }

    /// Reports whether every momentum of `hashes` is on the local chain.
    fn on_chain(&self, hashes: &[Hash]) -> bool {
        hashes.iter().all(|hash| (self.config.has_momentum)(*hash))
    }

    /// Runs one session against `origin`, until the local head reaches the height it was known to
    /// hold at the start, or that of the momentum it relayed.
    pub async fn synchronise_with(
        self: &Arc<Self>,
        origin: Arc<dyn SyncPeer>,
    ) -> Result<(), ProtocolError> {
        let height = (self.config.height)();
        let now = self.now();
        let (target, relayed) = {
            let mut state = self.state.lock();
            let aim = match state.peers.get(origin.id()) {
                Some(rec) => rec.sync_target(height, now),
                None => PeerRecord::new(Arc::clone(&origin)).sync_target(height, now),
            };
            // The height after the target must still be one.
            let target = aim.goal.min(u64::MAX - 1);
            if target <= height {
                return Ok(());
            }
            if state.session.is_some() {
                return Err(ProtocolError::Busy);
            }
            state.generation += 1;
            state.session = Some(Session {
                origin: Arc::from(origin.id()),
                target,
                origin_held: aim.held,
                next_header: height + 1,
                last_progress: now,
                overlap_counted: false,
                origin_rejected: false,
                origin_not_ready: false,
                origin_gone: false,
                origin_verified: false,
                origin_retry_at: None,
                header_timeouts: 0,
                header_pipelines: MIN_HEADER_WINDOW_PIPELINES,
                window: Window::default(),
            });
            (target, aim.relayed)
        };
        // Before the importer, so that one is stopped first.
        let _session = SessionGuard(Arc::clone(self));
        zdebug!(
            target: targets::PROTOCOL,
            peer_id = origin.id(),
            peer_height = target,
            our_height = height,
            "sync session started"
        );
        let mut run = Run {
            downloader: Arc::clone(self),
            origin,
            started: now,
            target,
            relayed,
            importer: Importer::start(self),
            submitted: VecDeque::new(),
            deferred_until: None,
            last_deferred: None,
            stage: Stage::new(self.config.spill_dir.as_deref()),
            rewound: false,
        };
        let result = run.drive().await;
        run.importer.stop().await;
        result
    }
}

impl Run {
    async fn drive(&mut self) -> Result<(), ProtocolError> {
        let downloader = Arc::clone(&self.downloader);
        loop {
            if downloader.quit.is_cancelled() {
                return Err(ProtocolError::SyncCancelled);
            }
            while let Ok(done) = self.importer.results.try_recv() {
                self.settle(done).await?;
            }
            let height = (downloader.config.height)();
            if height >= self.target && self.submitted.is_empty() {
                return Ok(());
            }
            let now = downloader.now();
            if self.deferred_until.is_some_and(|until| now >= until) {
                self.deferred_until = None;
                self.drop_canonical_front();
            }
            if self.origin_not_ready(now) {
                return Ok(());
            }
            self.check_timers(now)?;
            // All planned at once, so what arrives while the requests are sent waits for the next
            // turn, which first looks who delivered it.
            let windows = self.plan_hashes(now)?;
            let (requests, ready) = self.plan_blocks(now)?;
            self.request_hashes(windows).await?;
            self.request_blocks(requests).await?;
            if let Some(ready) = ready {
                // The cache has room again, or the importer has work. Either way ask for more.
                if self.hand_over(ready, height).await? {
                    continue;
                }
            }
            tokio::select! {
                () = downloader.quit.cancelled() => {}
                () = downloader.woken(SESSION_TICK) => {}
            }
        }
    }

    /// Reports whether the origin answered that it does not hold the momentum it relayed, and
    /// takes note of it.
    fn origin_not_ready(&self, now: Instant) -> bool {
        let mut state = self.downloader.state.lock();
        let not_ready = |s: &Session| s.origin_not_ready && !s.origin_rejected;
        if !state.session.as_ref().is_some_and(not_ready) {
            return false;
        }
        if let (Some(rec), Some(hash)) = (state.peers.get_mut(self.origin.id()), self.relayed) {
            rec.relay_miss(hash, now, now.saturating_duration_since(self.started));
        }
        true
    }

    /// Ends the session when its origin is out or nothing moves, and gives up late requests.
    fn check_timers(&self, now: Instant) -> Result<(), ProtocolError> {
        let mut state = self.downloader.state.lock();
        let others = state.peers.len() > 1;
        let Some(session) = state.session.as_mut() else {
            return Err(ProtocolError::SyncCancelled);
        };
        if session.origin_rejected {
            return Err(ProtocolError::SyncOriginRejected);
        }
        let idle = self.submitted.is_empty() && session.window.order.is_empty();
        if session.origin_gone && idle {
            return Err(ProtocolError::SyncStalled);
        }
        if !self.submitted.is_empty() || self.deferred_until.is_some() {
            // Local work is not the origin's delay, nor is waiting for its time.
            session.last_progress = now;
        }
        let mut stalled = now.saturating_duration_since(session.last_progress) >= STALL_TIMEOUT;

        for slot in &mut session.window.headers {
            if !slot.expired && now.saturating_duration_since(slot.sent_at) >= HASH_TTL {
                slot.expired = true;
                session.header_timeouts += 1;
            }
        }
        let unanswered = session
            .window
            .headers
            .front()
            .is_some_and(|slot| now.saturating_duration_since(slot.sent_at) >= 2 * HASH_TTL);
        // Once is enough when all it was asked for is a momentum it relayed.
        let late = if self.target > session.origin_held {
            1
        } else {
            2
        };
        stalled |= idle && (unanswered || session.header_timeouts >= late);
        if stalled {
            // The only peer is better than none.
            if others {
                state.mark_unproductive(self.origin.id(), now);
            }
            return Err(ProtocolError::SyncStalled);
        }
        self.downloader.expire_block_requests(&mut state, now);
        Ok(())
    }

    /// Plans the next hash windows: one until the origin proved it can serve its list, then as
    /// many as fit in flight and ahead of the import.
    fn plan_hashes(&self, now: Instant) -> Result<Vec<HashJob>, ProtocolError> {
        let mut state = self.downloader.state.lock();
        let Some(session) = state.session.as_mut() else {
            return Err(ProtocolError::SyncCancelled);
        };
        let window = &mut session.window;
        let (max_slots, lookahead) = if session.origin_verified {
            // Hashes wait in the line of a slow peer before the momentums do.
            let arriving = window.cache.len() + window.pending.len();
            let lookahead = MIN_HEADER_LOOKAHEAD + 2 * arriving;
            (
                session.header_pipelines,
                lookahead.min(HEADER_LOOKAHEAD_CAP),
            )
        } else {
            (1, MAX_HASH_FETCH)
        };
        let mut ahead =
            window.order.len() + window.headers.iter().map(|slot| slot.count).sum::<usize>();
        let late = window.headers.iter().any(|slot| slot.expired);
        let mut jobs = Vec::new();
        while !session.origin_gone
            && !late
            && window.headers.len() < max_slots
            && session.next_header <= self.target
            && ahead < lookahead.min(MAX_QUEUED_HASHES)
        {
            let from = session.next_header;
            let left = usize::try_from(self.target - from).map_or(usize::MAX, |n| n + 1);
            let count = MAX_HASH_FETCH.min(left);
            window.headers.push_back(HeaderSlot {
                from,
                count,
                sent_at: now,
                expired: false,
            });
            session.next_header += count as u64;
            ahead += count;
            jobs.push(HashJob { from, count });
        }
        Ok(jobs)
    }

    /// Plans the next block requests, and takes the momentums at the front of the queue when the
    /// importer can have them.
    fn plan_blocks(&self, now: Instant) -> Result<(Vec<BlockJob>, Option<Ready>), ProtocolError> {
        let mut state = self.downloader.state.lock();
        let Some(session) = state.session.as_mut() else {
            return Err(ProtocolError::SyncCancelled);
        };
        if !session.origin_verified {
            let window = &session.window;
            session.origin_verified = window
                .order
                .first_key_value()
                .and_then(|(_, hash)| window.cache.get(hash))
                .is_some_and(|cached| cached.deliverer == session.origin);
        }
        let jobs = self
            .downloader
            .schedule_block_fetches(&mut state, &self.origin, now);
        Ok((jobs, self.take_ready(&mut state)))
    }

    fn take_ready(&self, state: &mut State) -> Option<Ready> {
        let session = state.session.as_mut()?;
        // Only this task sends, so a free slot stays free until the batch is sent.
        if self.deferred_until.is_some()
            || self.importer.batches.capacity() == 0
            || (!session.origin_verified && !self.submitted.is_empty())
        {
            return None;
        }
        let window = &mut session.window;
        let blocks = window.take_ready(MAX_BLOCK_PROCESS - self.stage.len());
        let more_expected = !window.order.is_empty()
            || !window.headers.is_empty()
            || session.next_header <= self.target;
        Some(Ready {
            blocks,
            more_expected,
        })
    }

    /// Hands `ready` to the importer, or holds it back. Reports whether there was anything.
    ///
    /// Momentums that end at or below `height`, the local head, can only be the start of a fork,
    /// and one that is not longer than the local branch is refused. They are staged until the
    /// rest arrives, unless nothing more is coming or the fork is too long to be taken anyway.
    async fn hand_over(&mut self, ready: Ready, height: u64) -> Result<bool, ProtocolError> {
        let Ready {
            blocks,
            more_expected,
        } = ready;
        let below_head = blocks.last().is_some_and(|last| last.height <= height);
        if below_head && more_expected && self.stage.len() + blocks.len() <= MAX_STAGED {
            self.with_stage(move |stage| stage.add(blocks)).await?;
            return Ok(true);
        }
        if self.stage.len() == 0 || (blocks.is_empty() && more_expected) {
            return Ok(self.submit(blocks));
        }
        let mut batch = self.with_stage(Stage::take).await?;
        batch.extend(blocks);
        Ok(self.submit(batch))
    }

    /// Runs `work` on the stage, on a blocking thread: it may move megabytes to or from a file.
    async fn with_stage<T: Send + 'static>(
        &mut self,
        work: impl FnOnce(&mut Stage) -> Result<T, ProtocolError> + Send + 'static,
    ) -> Result<T, ProtocolError> {
        let empty = Stage::new(self.downloader.config.spill_dir.as_deref());
        let mut stage = std::mem::replace(&mut self.stage, empty);
        let done = tokio::task::spawn_blocking(move || {
            let result = work(&mut stage);
            (stage, result)
        });
        let (stage, result) = done
            .await
            .map_err(|err| ProtocolError::msg(format!("downloader stage: {err}")))?;
        self.stage = stage;
        result
    }

    /// Asks the origin for hash windows.
    async fn request_hashes(&self, jobs: Vec<HashJob>) -> Result<(), ProtocolError> {
        for job in jobs {
            let sent = self.origin.request_hashes(job.from, job.count);
            if let Err(err) = self.send(sent).await {
                let now = self.downloader.now();
                let mut state = self.downloader.state.lock();
                if let Some(session) = state.session.as_mut() {
                    session.window.headers.retain(|slot| slot.from != job.from);
                    session.next_header = session.next_header.min(job.from);
                }
                if state.peers.len() > 1 {
                    state.mark_unproductive(self.origin.id(), now);
                }
                return Err(err);
            }
        }
        Ok(())
    }

    /// Asks peers for momentums, unless the reply to a hash request was the end of the origin.
    async fn request_blocks(&self, jobs: Vec<BlockJob>) -> Result<(), ProtocolError> {
        {
            let state = self.downloader.state.lock();
            if state.session.as_ref().is_none_or(|s| s.origin_rejected) {
                return Err(ProtocolError::SyncOriginRejected);
            }
        }
        for job in jobs {
            let sent = job.peer.request_blocks(job.hashes);
            if self.send(sent).await.is_err() {
                let id = job.peer.id();
                let now = self.downloader.now();
                let mut state = self.downloader.state.lock();
                if let Some(session) = state.session.as_mut() {
                    if let Some(request) = session.window.take_request(id, job.request) {
                        for hash in &request.hashes {
                            session.window.release_pending(hash, request.id);
                        }
                    }
                }
                if state.peers.len() > 1 {
                    state.mark_unproductive(id, now);
                }
            }
        }
        Ok(())
    }

    async fn send(
        &self,
        request: BoxFuture<'_, Result<(), ProtocolError>>,
    ) -> Result<(), ProtocolError> {
        tokio::select! {
            biased;
            () = self.downloader.quit.cancelled() => Err(ProtocolError::SyncCancelled),
            sent = request => sent,
        }
    }

    /// Hands `ready` to the importer. Reports whether there was anything to hand over.
    fn submit(&mut self, ready: Vec<CachedBlock>) -> bool {
        if ready.is_empty() {
            return false;
        }
        let (momentums, deliverers) = ready
            .iter()
            .map(|block| (Arc::clone(&block.dm), Arc::clone(&block.deliverer)))
            .unzip();
        let batch = Batch {
            attribution: BatchAttribution {
                session: Arc::from(self.origin.id()),
                deliverers,
            },
            momentums,
        };
        // Counted first: the result may be there before this task goes on.
        {
            let mut state = self.downloader.state.lock();
            if let Some(session) = state.session.as_mut() {
                session.window.active_imports += 1;
            }
        }
        self.submitted.push_back(ready);
        // It fails when the importer is gone after a failure whose result is waiting. That result
        // decides about this batch as well.
        let _ = self.importer.batches.try_send(batch);
        true
    }

    /// Takes the result of an import, and ends the session or goes on.
    async fn settle(&mut self, outcome: ImportOutcome) -> Result<(), ProtocolError> {
        let downloader = Arc::clone(&self.downloader);
        // Results come in the order of the batches.
        let batch = self.submitted.pop_front().unwrap_or_default();
        let hashes: Vec<Hash> = batch.iter().map(|block| block.dm.momentum.hash).collect();
        {
            let now = downloader.now();
            let mut state = downloader.state.lock();
            if let Some(session) = state.session.as_mut() {
                let window = &mut session.window;
                window.active_imports = window.active_imports.saturating_sub(1);
                for hash in &hashes {
                    window.importing.remove(hash);
                }
                session.origin_verified |= outcome.imported;
                if outcome.imported || outcome.failure.is_none() {
                    session.last_progress = now;
                }
            }
        }
        let Some(ImportFailure {
            err,
            momentum,
            culprit,
        }) = outcome.failure
        else {
            self.last_deferred = None;
            return Ok(());
        };
        if let Some(until) = err.import_deferred_until() {
            return if self.wait_for_import(batch, momentum, until).await {
                Ok(())
            } else {
                Err(err)
            };
        }
        let origin = self.origin.id();
        if err.is_momentum_early() {
            // Nobody is at fault, but asking again right away would only bring the same momentum.
            let until = downloader.now() + EARLY_MOMENTUM_BACKOFF;
            downloader.state.lock().back_off(origin, until);
            return Err(err);
        }
        let culprit = match culprit {
            Some(id) => id,
            None if err.is_batch_misplaced() => {
                let height = (downloader.config.height)();
                if !self.rewound && height > 1 {
                    self.rewind(height).await;
                    return Ok(());
                }
                // Its hash list leads nowhere the local chain can follow.
                Arc::from(origin)
            }
            // Not longer than the local chain, although the origin advertised a higher one.
            // Unless gossip brought the same momentums meanwhile.
            None if err.is_batch_inconclusive() && !downloader.on_chain(&hashes) => {
                Arc::from(origin)
            }
            // A failure of this node ends the session, and nobody is answerable for it.
            None => return Err(err),
        };
        downloader.drop_peer(&culprit);
        let verdict = if &*culprit == origin {
            ProtocolError::SyncOriginRejected
        } else {
            ProtocolError::SyncPeerRejected
        };
        Err(ProtocolError::wrap(verdict, err.to_string()))
    }

    /// Keeps what an import put off at `momentum` left of `batch`, and everything behind it, to
    /// be imported from `until` on (`handleImportDeferred`).
    ///
    /// Each momentum is waited for once. Reports false when it was put off the last time too, as
    /// it may be forever, when the origin that listed it is gone, or when the start of a fork is
    /// staged, which cannot be put back in line.
    async fn wait_for_import(
        &mut self,
        batch: Vec<CachedBlock>,
        momentum: Hash,
        until: Instant,
    ) -> bool {
        let repeated = self.last_deferred == Some(momentum);
        let origin_gone = {
            let state = self.downloader.state.lock();
            state.session.as_ref().is_none_or(|s| s.origin_gone)
        };
        if repeated || origin_gone || self.stage.len() > 0 {
            zinfo!(
                target: targets::PROTOCOL,
                peer_id = self.origin.id(),
                momentum = %momentum,
                repeated = repeated,
                origin_gone = origin_gone,
                "import is put off, ending the sync session"
            );
            return false;
        }
        self.last_deferred = Some(momentum);
        self.restart_importer().await;
        let on_chain =
            |block: &CachedBlock| (self.downloader.config.has_momentum)(block.dm.momentum.hash);
        let mut left: Vec<CachedBlock> = batch.into_iter().skip_while(on_chain).collect();
        left.extend(self.submitted.drain(..).flatten());
        zinfo!(
            target: targets::PROTOCOL,
            peer_id = self.origin.id(),
            momentum = %momentum,
            kept = left.len(),
            "import is put off, keeping its momentums"
        );
        self.deferred_until = Some(until);
        let now = self.downloader.now();
        let mut state = self.downloader.state.lock();
        if let Some(session) = state.session.as_mut() {
            session.window.active_imports = 0;
            session.window.put_back(left);
            session.last_progress = now;
        }
        true
    }

    /// Drops the front of the queue as far as it is on the local chain: gossip may have brought it
    /// while the session waited (`pruneCanonicalHeadLocked`).
    fn drop_canonical_front(&self) {
        let line: Vec<Hash> = {
            let state = self.downloader.state.lock();
            let Some(session) = state.session.as_ref() else {
                return;
            };
            session.window.order.values().copied().collect()
        };
        let has_momentum = &self.downloader.config.has_momentum;
        let known: Vec<Hash> = line.into_iter().take_while(|h| has_momentum(*h)).collect();
        let mut state = self.downloader.state.lock();
        if let Some(session) = state.session.as_mut() {
            for hash in &known {
                session.window.drop_queued(hash);
            }
        }
    }

    /// Replaces the importer by one without any batches.
    async fn restart_importer(&mut self) {
        let fresh = Importer::start(&self.downloader);
        std::mem::replace(&mut self.importer, fresh).stop().await;
    }

    /// Starts over from the deepest fork the local chain may give up.
    async fn rewind(&mut self, height: u64) {
        self.rewound = true;
        self.restart_importer().await;
        self.submitted.clear();
        self.deferred_until = None;
        self.stage.clear();
        let now = self.downloader.now();
        let mut state = self.downloader.state.lock();
        state.reset_window();
        if let Some(session) = state.session.as_mut() {
            session.origin_verified = false;
            session.header_timeouts = 0;
            session.origin_retry_at = None;
            session.next_header = (height + 1)
                .saturating_sub(MAX_SIDE_CHAIN_ROLLBACK_DEPTH)
                .max(2);
            session.last_progress = now;
        }
    }
}
